// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Permanent 36-pair `(inbound, outbound)` dialect quirk and edge-case matrix across all six
//! provider protocols (`openai`, `responses`, `anthropic`, `gemini`, `bedrock`, `cohere`).
//!
//! Exercises the full sans-I/O exchange pipeline (`arrive -> attempt::build -> Reply::new ->
//! Reply::feed / Reply::cut`) with deterministic host entropy and clock so every pair is verified
//! for:
//! 1. Non-streaming chat with system/developer prompts, multi-turn history, sampling controls,
//!    multi-byte UTF-8, usage accounting, and stop-reason mapping.
//! 2. Parallel tool calls, deeply nested JSON arguments (Unicode, escapes, empty objects,
//!    large integers, exponent and negative-zero lexemes), tool results, and tool-choice modes.
//! 3. Reasoning/thinking blocks and multimodal inline base64 PNG image parts.
//! 4. Streaming SSE and AWS EventStream translation under adversarial chunk splits (frame-by-frame,
//!    7-byte splits across UTF-8/JSON/SSE/EventStream boundaries, and single mega-chunk) asserting
//!    byte-for-byte output, status, usage, and fault equivalence across every chunking.
//! 5. Negative and error paths: malformed JSON requests, native upstream 4xx/5xx error envelopes,
//!    unsupported extra parameters, mid-stream transport cut/cancel, and mid-stream in-band error
//!    frames.

use crate::codec::cells::{CodecHost, TRANSLATE_BODY_MAX_BYTES_DEFAULT};
use crate::codec::eventstream::{
    drain_frames_checked, encode_exception_frame, encode_frame, DrainStatus,
};
use crate::common::tree::{self, json, Value};
use crate::exchange::arrive::arrive;
use crate::exchange::attempt::{build, intent_of};
use crate::exchange::reply::{At, Fault, Reply, ReplyCtx, UsageUpdate};
use crate::exchange::shaping::Shaping;
use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

/// Deterministic codec host so synthesized ids and timestamps stay identical across runs.
struct FixedHost;

impl CodecHost for FixedHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }

    fn wall_clock_now(&self) -> Option<u64> {
        Some(1_752_000_000)
    }
}

const HOST: &dyn CodecHost = &FixedHost;

const AT: At = At {
    now_s: 1_752_000_000,
    elapsed_ms: Some(12),
};

const JSON_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
const SSE_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"text/event-stream")];
const EVENTSTREAM_HEAD: &[(&[u8], &[u8])] =
    &[(b"content-type", b"application/vnd.amazon.eventstream")];

const PNG_1X1_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialect {
    OpenAi,
    Responses,
    Anthropic,
    Gemini,
    Bedrock,
    Cohere,
}

const ALL_DIALECTS: [Dialect; 6] = [
    Dialect::OpenAi,
    Dialect::Responses,
    Dialect::Anthropic,
    Dialect::Gemini,
    Dialect::Bedrock,
    Dialect::Cohere,
];

impl Dialect {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Responses => "responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Bedrock => "bedrock",
            Self::Cohere => "cohere",
        }
    }

    fn pool(self) -> &'static str {
        match self {
            Self::OpenAi => "pool-openai",
            Self::Responses => "pool-responses",
            Self::Anthropic => "pool-anthropic",
            Self::Gemini => "pool-gemini",
            Self::Bedrock => "pool-bedrock",
            Self::Cohere => "pool-cohere",
        }
    }

    fn member(self) -> &'static str {
        match self {
            Self::OpenAi => "gpt-4o",
            Self::Responses => "gpt-4.1",
            Self::Anthropic => "claude-sonnet",
            Self::Gemini => "gemini-2.5-pro",
            Self::Bedrock => "anthropic.claude-3-5",
            Self::Cohere => "command-a",
        }
    }

    fn path(self, pool: &str, stream: bool) -> String {
        match self {
            Self::OpenAi => "/v1/chat/completions".to_owned(),
            Self::Responses => "/v1/responses".to_owned(),
            Self::Anthropic => "/v1/messages".to_owned(),
            Self::Gemini => {
                if stream {
                    format!("/v1beta/models/{pool}:streamGenerateContent?alt=sse")
                } else {
                    format!("/v1beta/models/{pool}:generateContent")
                }
            }
            Self::Bedrock => {
                if stream {
                    format!("/model/{pool}/converse-stream")
                } else {
                    format!("/model/{pool}/converse")
                }
            }
            Self::Cohere => "/v2/chat".to_owned(),
        }
    }

    fn stream_head(self) -> &'static [(&'static [u8], &'static [u8])] {
        match self {
            Self::Bedrock => EVENTSTREAM_HEAD,
            _ => SSE_HEAD,
        }
    }
}

fn shaping() -> Shaping {
    shaping_with(false)
}

/// One provider, model and pool per dialect; `reasoning` is every model's declared capability.
fn shaping_with(reasoning: bool) -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "oai": { "protocol": "openai", "base_url": "https://openai.invalid" },
            "resp": { "protocol": "responses", "base_url": "https://responses.invalid" },
            "ant": { "protocol": "anthropic", "base_url": "https://anthropic.invalid" },
            "gem": { "protocol": "gemini", "base_url": "https://gemini.invalid" },
            "bed": { "protocol": "bedrock", "base_url": "https://bedrock.invalid" },
            "coh": { "protocol": "cohere", "base_url": "https://cohere.invalid" }
        },
        "models": {
            "gpt-4o": { "provider": "oai", "reasoning": reasoning },
            "gpt-4.1": { "provider": "resp", "reasoning": reasoning },
            "claude-sonnet": {
                "provider": "ant", "default_max_tokens": 256, "reasoning": reasoning
            },
            "gemini-2.5-pro": { "provider": "gem", "reasoning": reasoning },
            "anthropic.claude-3-5": { "provider": "bed", "reasoning": reasoning },
            "command-a": { "provider": "coh", "reasoning": reasoning }
        },
        "pools": {
            "pool-openai": { "members": ["gpt-4o"] },
            "pool-responses": { "members": ["gpt-4.1"] },
            "pool-anthropic": { "members": ["claude-sonnet"] },
            "pool-gemini": { "members": ["gemini-2.5-pro"] },
            "pool-bedrock": { "members": ["anthropic.claude-3-5"] },
            "pool-cohere": { "members": ["command-a"] }
        }
    })))
    .expect("shaping parses")
}

#[derive(Debug, PartialEq, Eq)]
struct ExchangeResult {
    sent_path: String,
    sent_body: Vec<u8>,
    status: u16,
    content_type: Option<String>,
    answered: Vec<u8>,
    tokens_in: u64,
    tokens_out: u64,
    cache_read: u64,
    cache_write: u64,
    usage_update: UsageUpdate,
    fault: Option<Fault>,
    done: bool,
}

type HeadPairs = Vec<(&'static [u8], &'static [u8])>;

fn run_exchange(
    shaping: &Shaping,
    pair: (Dialect, Dialect),
    stream: bool,
    req_body: &[u8],
    far_status: u16,
    far_head: &[(&[u8], &[u8])],
    far_chunks: &[&[u8]],
) -> ExchangeResult {
    let (inbound, outbound) = pair;
    let path = inbound.path(outbound.pool(), stream);
    let arrived = arrive("POST", &path, JSON_HEAD, req_body, shaping).unwrap_or_else(|e| {
        panic!(
            "arrive failed for {} -> {} (stream={stream}): {e:?}",
            inbound.name(),
            outbound.name()
        )
    });
    assert_eq!(arrived.dialect, inbound.name());

    let far = build(
        HOST,
        &arrived,
        JSON_HEAD,
        shaping,
        outbound.pool(),
        outbound.member(),
    )
    .unwrap_or_else(|e| {
        panic!(
            "attempt::build failed for {} -> {} (stream={stream}): {e:?}",
            inbound.name(),
            outbound.name()
        )
    });
    assert!(
        !far.body.is_empty(),
        "outbound request body must not be empty"
    );

    let lane = shaping.lane(outbound.member()).expect("member lane");
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane,
        intent: intent_of(&arrived),
        caller_owned: false,
        translate_cap: TRANSLATE_BODY_MAX_BYTES_DEFAULT,
    };

    let mut reply = Reply::new(HOST, &ctx, far_status, far_head);
    let mut status = 0;
    let mut content_type = None;
    let mut answered = Vec::new();
    let mut tokens_in = 0;
    let mut tokens_out = 0;
    let mut cache_read = 0;
    let mut cache_write = 0;
    let mut usage_update = UsageUpdate::Retain;
    let mut fault = None;
    let mut done = false;

    for (idx, chunk) in far_chunks.iter().enumerate() {
        let last = idx + 1 == far_chunks.len();
        let piece = reply.feed(HOST, &ctx, chunk, last, AT);
        if let Some(head) = piece.head.as_ref() {
            status = head.status;
            content_type = head
                .fields
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .and_then(|(_, v)| std::str::from_utf8(v).ok())
                .map(str::to_owned);
        }
        answered.extend_from_slice(&piece.bytes);
        if piece.done {
            done = true;
            tokens_in = piece.units.tokens_in;
            tokens_out = piece.units.tokens_out;
            cache_read = piece.units.cache_read;
            cache_write = piece.units.cache_write;
            usage_update = piece.usage_update;
            fault = piece.fault;
        }
    }

    ExchangeResult {
        sent_path: far.target,
        sent_body: far.body.to_vec(),
        status,
        content_type,
        answered,
        tokens_in,
        tokens_out,
        cache_read,
        cache_write,
        usage_update,
        fault,
        done,
    }
}

fn plain_request(d: Dialect, pool: &str, stream: bool) -> Vec<u8> {
    match d {
        Dialect::OpenAi => {
            let extra = if stream {
                r#","stream":true,"stream_options":{"include_usage":true}"#
            } else {
                r#","stream":false"#
            };
            format!(
                r#"{{"model":"{pool}","messages":[{{"role":"developer","content":"Be concise."}},{{"role":"user","content":"Hello café 🚀"}},{{"role":"assistant","content":"Hi there!"}},{{"role":"user","content":"Summarize."}}],"max_tokens":128,"temperature":0.5,"top_p":0.9,"stop":["DONE"]{extra}}}"#
            )
            .into_bytes()
        }
        Dialect::Responses => format!(
            r#"{{"model":"{pool}","instructions":"Be concise.","input":[{{"role":"user","content":[{{"type":"input_text","text":"Hello café 🚀"}}]}},{{"role":"assistant","content":[{{"type":"output_text","text":"Hi there!"}}]}},{{"role":"user","content":[{{"type":"input_text","text":"Summarize."}}]}}],"max_output_tokens":128,"temperature":0.5,"top_p":0.9,"stream":{stream}}}"#
        )
        .into_bytes(),
        Dialect::Anthropic => format!(
            r#"{{"model":"{pool}","system":"Be concise.","messages":[{{"role":"user","content":"Hello café 🚀"}},{{"role":"assistant","content":"Hi there!"}},{{"role":"user","content":"Summarize."}}],"max_tokens":128,"temperature":0.5,"top_p":0.9,"stop_sequences":["DONE"],"stream":{stream}}}"#
        )
        .into_bytes(),
        Dialect::Gemini => {
            r#"{"systemInstruction":{"parts":[{"text":"Be concise."}]},"contents":[{"role":"user","parts":[{"text":"Hello café 🚀"}]},{"role":"model","parts":[{"text":"Hi there!"}]},{"role":"user","parts":[{"text":"Summarize."}]}],"generationConfig":{"maxOutputTokens":128,"temperature":0.5,"topP":0.9,"stopSequences":["DONE"]}}"#
                .as_bytes()
                .to_vec()
        }
        Dialect::Bedrock => {
            r#"{"system":[{"text":"Be concise."}],"messages":[{"role":"user","content":[{"text":"Hello café 🚀"}]},{"role":"assistant","content":[{"text":"Hi there!"}]},{"role":"user","content":[{"text":"Summarize."}]}],"inferenceConfig":{"maxTokens":128,"temperature":0.5,"topP":0.9,"stopSequences":["DONE"]}}"#
                .as_bytes()
                .to_vec()
        }
        Dialect::Cohere => format!(
            r#"{{"model":"{pool}","messages":[{{"role":"system","content":"Be concise."}},{{"role":"user","content":"Hello café 🚀"}},{{"role":"assistant","content":"Hi there!"}},{{"role":"user","content":"Summarize."}}],"max_tokens":128,"temperature":0.5,"p":0.9,"stop_sequences":["DONE"],"stream":{stream}}}"#
        )
        .into_bytes(),
    }
}

fn plain_response(d: Dialect) -> Vec<u8> {
    match d {
        Dialect::OpenAi => r#"{"id":"chatcmpl-m36","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"Summary café 🚀"},"finish_reason":"stop"}],"usage":{"prompt_tokens":17,"completion_tokens":9,"total_tokens":26}}"#.as_bytes().to_vec(),
        Dialect::Responses => r#"{"id":"resp_m36","object":"response","created_at":1752000000,"status":"completed","model":"gpt-4.1","output":[{"id":"msg_m36","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Summary café 🚀","annotations":[]}]}],"usage":{"input_tokens":17,"output_tokens":9,"total_tokens":26}}"#.as_bytes().to_vec(),
        Dialect::Anthropic => r#"{"id":"msg_01M36AAAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"text","text":"Summary café 🚀"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":17,"output_tokens":9}}"#.as_bytes().to_vec(),
        Dialect::Gemini => r#"{"responseId":"gem_m36","candidates":[{"content":{"role":"model","parts":[{"text":"Summary café 🚀"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":17,"candidatesTokenCount":9,"totalTokenCount":26}}"#.as_bytes().to_vec(),
        Dialect::Bedrock => r#"{"output":{"message":{"role":"assistant","content":[{"text":"Summary café 🚀"}]}},"stopReason":"end_turn","usage":{"inputTokens":17,"outputTokens":9,"totalTokens":26},"metrics":{"latencyMs":12}}"#.as_bytes().to_vec(),
        Dialect::Cohere => r#"{"id":"coh-m36","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"Summary café 🚀"}]},"usage":{"billed_units":{"input_tokens":17,"output_tokens":9},"tokens":{"input_tokens":17,"output_tokens":9}}}"#.as_bytes().to_vec(),
    }
}

#[derive(Clone, Copy)]
enum ChoiceMode {
    Auto,
    None,
    Required,
    Named,
}

fn tools_request(d: Dialect, pool: &str, choice: ChoiceMode, stream: bool) -> Vec<u8> {
    // Nested JSON arguments covering Unicode, escaped quotes/backslashes, empty object, large int,
    // scientific notation, and negative zero.
    let nested_args_json = r#"{"loc":{"city":"Montréal","coords":[45.5,-73.5]},"empty":{},"escaped":"q\"s\\","big":9007199254740993,"exp":1e2,"neg_zero":-0}"#;
    let nested_args_str = serde_json::to_string(nested_args_json).expect("string escape");

    match d {
        Dialect::OpenAi => {
            let tc = match choice {
                ChoiceMode::Auto => r#""auto""#,
                ChoiceMode::None => r#""none""#,
                ChoiceMode::Required => r#""required""#,
                ChoiceMode::Named => r#"{"type":"function","function":{"name":"get_weather"}}"#,
            };
            let stream_opts = if stream {
                r#","stream":true,"stream_options":{"include_usage":true}"#
            } else {
                r#","stream":false"#
            };
            format!(
                r#"{{"model":"{pool}","messages":[{{"role":"user","content":"Weather and time?"}},{{"role":"assistant","content":"Checking.","tool_calls":[{{"id":"call_w1","type":"function","function":{{"name":"get_weather","arguments":{nested_args_str}}}}},{{"id":"call_t2","type":"function","function":{{"name":"get_time","arguments":"{{}}"}}}}]}},{{"role":"tool","tool_call_id":"call_w1","content":"18C sunny"}},{{"role":"tool","tool_call_id":"call_t2","content":"12:00 UTC"}}],"tools":[{{"type":"function","function":{{"name":"get_weather","description":"Get weather","parameters":{{"type":"object","properties":{{"loc":{{"type":"object"}}}},"required":["loc"]}}}}}},{{"type":"function","function":{{"name":"get_time","description":"Get time","parameters":{{"type":"object","properties":{{}}}}}}}}],"tool_choice":{tc}{stream_opts}}}"#
            )
            .into_bytes()
        }
        Dialect::Responses => {
            let tc = match choice {
                ChoiceMode::Auto => r#""auto""#,
                ChoiceMode::None => r#""none""#,
                ChoiceMode::Required => r#""required""#,
                ChoiceMode::Named => r#"{"type":"function","name":"get_weather"}"#,
            };
            format!(
                r#"{{"model":"{pool}","input":[{{"role":"user","content":[{{"type":"input_text","text":"Weather and time?"}}]}},{{"type":"function_call","call_id":"call_w1","name":"get_weather","arguments":{nested_args_str}}},{{"type":"function_call","call_id":"call_t2","name":"get_time","arguments":"{{}}"}},{{"type":"function_call_output","call_id":"call_w1","output":"18C sunny"}},{{"type":"function_call_output","call_id":"call_t2","output":"12:00 UTC"}}],"tools":[{{"type":"function","name":"get_weather","description":"Get weather","parameters":{{"type":"object","properties":{{"loc":{{"type":"object"}}}},"required":["loc"]}}}},{{"type":"function","name":"get_time","description":"Get time","parameters":{{"type":"object","properties":{{}}}}}}],"tool_choice":{tc},"stream":{stream}}}"#
            )
            .into_bytes()
        }
        Dialect::Anthropic => {
            let tc = match choice {
                ChoiceMode::Auto => r#"{"type":"auto"}"#,
                ChoiceMode::None => r#"{"type":"none"}"#,
                ChoiceMode::Required => r#"{"type":"any"}"#,
                ChoiceMode::Named => r#"{"type":"tool","name":"get_weather"}"#,
            };
            format!(
                r#"{{"model":"{pool}","max_tokens":256,"messages":[{{"role":"user","content":"Weather and time?"}},{{"role":"assistant","content":[{{"type":"text","text":"Checking."}},{{"type":"tool_use","id":"toolu_01W1","name":"get_weather","input":{nested_args_json}}},{{"type":"tool_use","id":"toolu_01T2","name":"get_time","input":{{}}}}]}},{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_01W1","content":"18C sunny"}},{{"type":"tool_result","tool_use_id":"toolu_01T2","content":"12:00 UTC","is_error":true}}]}}],"tools":[{{"name":"get_weather","description":"Get weather","input_schema":{{"type":"object","properties":{{"loc":{{"type":"object"}}}},"required":["loc"]}}}},{{"name":"get_time","description":"Get time","input_schema":{{"type":"object","properties":{{}}}}}}],"tool_choice":{tc},"stream":{stream}}}"#
            )
            .into_bytes()
        }
        Dialect::Gemini => {
            let tc = match choice {
                ChoiceMode::Auto => r#"{"functionCallingConfig":{"mode":"AUTO"}}"#,
                ChoiceMode::None => r#"{"functionCallingConfig":{"mode":"NONE"}}"#,
                ChoiceMode::Required => r#"{"functionCallingConfig":{"mode":"ANY"}}"#,
                ChoiceMode::Named => {
                    r#"{"functionCallingConfig":{"mode":"ANY","allowedFunctionNames":["get_weather"]}}"#
                }
            };
            format!(
                r#"{{"contents":[{{"role":"user","parts":[{{"text":"Weather and time?"}}]}},{{"role":"model","parts":[{{"text":"Checking."}},{{"functionCall":{{"id":"call_w1","name":"get_weather","args":{nested_args_json}}}}},{{"functionCall":{{"id":"call_t2","name":"get_time","args":{{}}}}}}]}},{{"role":"user","parts":[{{"functionResponse":{{"id":"call_w1","name":"get_weather","response":{{"output":"18C sunny"}}}}}},{{"functionResponse":{{"id":"call_t2","name":"get_time","response":{{"error":"12:00 UTC"}}}}}}]}}],"tools":[{{"functionDeclarations":[{{"name":"get_weather","description":"Get weather","parameters":{{"type":"OBJECT","properties":{{"loc":{{"type":"OBJECT"}}}},"required":["loc"]}}}},{{"name":"get_time","description":"Get time","parameters":{{"type":"OBJECT","properties":{{}}}}}}]}}],"toolConfig":{tc}}}"#
            )
            .into_bytes()
        }
        Dialect::Bedrock => {
            let tc = match choice {
                ChoiceMode::Auto => r#","toolChoice":{"auto":{}}"#,
                // Bedrock Converse has no native "none" toolChoice; omit toolChoice in that case.
                ChoiceMode::None => "",
                ChoiceMode::Required => r#","toolChoice":{"any":{}}"#,
                ChoiceMode::Named => r#","toolChoice":{"tool":{"name":"get_weather"}}"#,
            };
            format!(
                r#"{{"messages":[{{"role":"user","content":[{{"text":"Weather and time?"}}]}},{{"role":"assistant","content":[{{"text":"Checking."}},{{"toolUse":{{"toolUseId":"tooluse_w1","name":"get_weather","input":{nested_args_json}}}}},{{"toolUse":{{"toolUseId":"tooluse_t2","name":"get_time","input":{{}}}}}}]}},{{"role":"user","content":[{{"toolResult":{{"toolUseId":"tooluse_w1","status":"success","content":[{{"text":"18C sunny"}}]}}}},{{"toolResult":{{"toolUseId":"tooluse_t2","status":"error","content":[{{"text":"12:00 UTC"}}]}}}},{{"text":"Continue."}}]}}],"toolConfig":{{"tools":[{{"toolSpec":{{"name":"get_weather","description":"Get weather","inputSchema":{{"json":{{"type":"object","properties":{{"loc":{{"type":"object"}}}},"required":["loc"]}}}}}}}},{{"toolSpec":{{"name":"get_time","description":"Get time","inputSchema":{{"json":{{"type":"object","properties":{{}}}}}}}}}}]{tc}}}}}"#
            )
            .into_bytes()
        }
        Dialect::Cohere => {
            let tc = match choice {
                ChoiceMode::Auto => r#""AUTO""#,
                ChoiceMode::None => r#""NONE""#,
                ChoiceMode::Required | ChoiceMode::Named => r#""REQUIRED""#,
            };
            format!(
                r#"{{"model":"{pool}","messages":[{{"role":"user","content":"Weather and time?"}},{{"role":"assistant","content":"Checking.","tool_calls":[{{"id":"call_w1","type":"function","function":{{"name":"get_weather","arguments":{nested_args_str}}}}},{{"id":"call_t2","type":"function","function":{{"name":"get_time","arguments":"{{}}"}}}}]}},{{"role":"tool","tool_call_id":"call_w1","content":"18C sunny"}},{{"role":"tool","tool_call_id":"call_t2","content":"12:00 UTC"}}],"tools":[{{"type":"function","function":{{"name":"get_weather","description":"Get weather","parameters":{{"type":"object","properties":{{"loc":{{"type":"object"}}}},"required":["loc"]}}}}}},{{"type":"function","function":{{"name":"get_time","description":"Get time","parameters":{{"type":"object","properties":{{}}}}}}}}],"tool_choice":{tc},"stream":{stream}}}"#
            )
            .into_bytes()
        }
    }
}

fn parallel_tool_response(d: Dialect) -> Vec<u8> {
    let args_json = r#"{"loc":{"city":"Montréal"},"empty":{}}"#;
    let args_str = serde_json::to_string(args_json).expect("string escape");
    match d {
        Dialect::OpenAi => format!(
            r#"{{"id":"chatcmpl-tools","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{{"index":0,"message":{{"role":"assistant","content":"Checking.","tool_calls":[{{"id":"call_a1","type":"function","function":{{"name":"get_weather","arguments":{args_str}}}}},{{"id":"call_b2","type":"function","function":{{"name":"get_time","arguments":"{{}}"}}}}]}},"finish_reason":"tool_calls"}}],"usage":{{"prompt_tokens":31,"completion_tokens":19,"total_tokens":50}}}}"#
        )
        .into_bytes(),
        Dialect::Responses => format!(
            r#"{{"id":"resp_tools","object":"response","created_at":1752000000,"status":"completed","model":"gpt-4.1","output":[{{"id":"msg_t1","type":"message","role":"assistant","status":"completed","content":[{{"type":"output_text","text":"Checking.","annotations":[]}}]}},{{"id":"fc_a1","type":"function_call","status":"completed","call_id":"call_a1","name":"get_weather","arguments":{args_str}}},{{"id":"fc_b2","type":"function_call","status":"completed","call_id":"call_b2","name":"get_time","arguments":"{{}}"}}],"usage":{{"input_tokens":31,"output_tokens":19,"total_tokens":50}}}}"#
        )
        .into_bytes(),
        Dialect::Anthropic => format!(
            r#"{{"id":"msg_01TOOLSAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{{"type":"text","text":"Checking."}},{{"type":"tool_use","id":"toolu_01A1","name":"get_weather","input":{args_json}}},{{"type":"tool_use","id":"toolu_01B2","name":"get_time","input":{{}}}}],"stop_reason":"tool_use","stop_sequence":null,"usage":{{"input_tokens":31,"output_tokens":19}}}}"#
        )
        .into_bytes(),
        Dialect::Gemini => format!(
            r#"{{"responseId":"gem_tools","candidates":[{{"content":{{"role":"model","parts":[{{"text":"Checking."}},{{"functionCall":{{"id":"call_a1","name":"get_weather","args":{args_json}}}}},{{"functionCall":{{"id":"call_b2","name":"get_time","args":{{}}}}}}]}},"finishReason":"STOP","index":0}}],"usageMetadata":{{"promptTokenCount":31,"candidatesTokenCount":19,"totalTokenCount":50}}}}"#
        )
        .into_bytes(),
        Dialect::Bedrock => format!(
            r#"{{"output":{{"message":{{"role":"assistant","content":[{{"text":"Checking."}},{{"toolUse":{{"toolUseId":"tooluse_a1","name":"get_weather","input":{args_json}}}}},{{"toolUse":{{"toolUseId":"tooluse_b2","name":"get_time","input":{{}}}}}}]}}}},"stopReason":"tool_use","usage":{{"inputTokens":31,"outputTokens":19,"totalTokens":50}},"metrics":{{"latencyMs":12}}}}"#
        )
        .into_bytes(),
        Dialect::Cohere => format!(
            r#"{{"id":"coh-tools","finish_reason":"TOOL_CALL","message":{{"role":"assistant","content":[{{"type":"text","text":"Checking."}}],"tool_calls":[{{"id":"call_a1","type":"function","function":{{"name":"get_weather","arguments":{args_str}}}}},{{"id":"call_b2","type":"function","function":{{"name":"get_time","arguments":"{{}}"}}}}]}},"usage":{{"billed_units":{{"input_tokens":31,"output_tokens":19}},"tokens":{{"input_tokens":31,"output_tokens":19}}}}}}"#
        )
        .into_bytes(),
    }
}

fn multimodal_thinking_request(d: Dialect, pool: &str) -> Vec<u8> {
    let data_url = format!("data:image/png;base64,{PNG_1X1_BASE64}");
    match d {
        Dialect::OpenAi => format!(
            r#"{{"model":"{pool}","messages":[{{"role":"user","content":[{{"type":"text","text":"Describe this image."}},{{"type":"image_url","image_url":{{"url":"{data_url}"}}}}]}}],"reasoning_effort":"medium","max_tokens":256}}"#
        )
        .into_bytes(),
        Dialect::Responses => format!(
            r#"{{"model":"{pool}","input":[{{"role":"user","content":[{{"type":"input_text","text":"Describe this image."}},{{"type":"input_image","image_url":"{data_url}"}}]}}],"reasoning":{{"effort":"medium"}},"max_output_tokens":256}}"#
        )
        .into_bytes(),
        Dialect::Anthropic => format!(
            r#"{{"model":"{pool}","max_tokens":2048,"thinking":{{"type":"enabled","budget_tokens":1024}},"messages":[{{"role":"user","content":[{{"type":"text","text":"Describe this image."}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"{PNG_1X1_BASE64}"}}}}]}}]}}"#
        )
        .into_bytes(),
        Dialect::Gemini => format!(
            r#"{{"contents":[{{"role":"user","parts":[{{"text":"Describe this image."}},{{"inlineData":{{"mimeType":"image/png","data":"{PNG_1X1_BASE64}"}}}}]}}],"generationConfig":{{"thinkingConfig":{{"thinkingBudget":1024}}}}}}"#
        )
        .into_bytes(),
        Dialect::Bedrock => format!(
            r#"{{"messages":[{{"role":"user","content":[{{"text":"Describe this image."}},{{"image":{{"format":"png","source":{{"bytes":"{PNG_1X1_BASE64}"}}}}}}]}}],"inferenceConfig":{{"maxTokens":2048}}}}"#
        )
        .into_bytes(),
        Dialect::Cohere => format!(
            r#"{{"model":"{pool}","messages":[{{"role":"user","content":[{{"type":"text","text":"Describe this image."}},{{"type":"image_url","image_url":{{"url":"{data_url}"}}}}]}}],"max_tokens":256}}"#
        )
        .into_bytes(),
    }
}

fn thinking_response(d: Dialect) -> Vec<u8> {
    match d {
        Dialect::OpenAi => r#"{"id":"chatcmpl-think","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","reasoning_content":"Step 1: check pixel.","content":"It is a 1x1 PNG café 🚀."},"finish_reason":"stop"}],"usage":{"prompt_tokens":25,"completion_tokens":14,"total_tokens":39}}"#.as_bytes().to_vec(),
        Dialect::Responses => r#"{"id":"resp_think","object":"response","created_at":1752000000,"status":"completed","model":"gpt-4.1","output":[{"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"Step 1: check pixel."}]},{"id":"msg_1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"It is a 1x1 PNG café 🚀.","annotations":[]}]}],"usage":{"input_tokens":25,"output_tokens":14,"total_tokens":39}}"#.as_bytes().to_vec(),
        Dialect::Anthropic => r#"{"id":"msg_01THINKAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"thinking","thinking":"Step 1: check pixel.","signature":"sig_abc123"},{"type":"text","text":"It is a 1x1 PNG café 🚀."}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":25,"output_tokens":14}}"#.as_bytes().to_vec(),
        Dialect::Gemini => r#"{"responseId":"gem_think","candidates":[{"content":{"role":"model","parts":[{"thought":true,"text":"Step 1: check pixel."},{"text":"It is a 1x1 PNG café 🚀."}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":25,"candidatesTokenCount":14,"totalTokenCount":39}}"#.as_bytes().to_vec(),
        Dialect::Bedrock => r#"{"output":{"message":{"role":"assistant","content":[{"reasoningContent":{"reasoningText":{"text":"Step 1: check pixel.","signature":"sig_abc123"}}},{"text":"It is a 1x1 PNG café 🚀."}]}},"stopReason":"end_turn","usage":{"inputTokens":25,"outputTokens":14,"totalTokens":39},"metrics":{"latencyMs":12}}"#.as_bytes().to_vec(),
        Dialect::Cohere => r#"{"id":"coh-think","finish_reason":"COMPLETE","message":{"role":"assistant","tool_plan":"Step 1: check pixel.","content":[{"type":"text","text":"It is a 1x1 PNG café 🚀."}]},"usage":{"billed_units":{"input_tokens":25,"output_tokens":14},"tokens":{"input_tokens":25,"output_tokens":14}}}"#.as_bytes().to_vec(),
    }
}

/// `bytes` as a plain JSON tree the assertions can point into and take members out of.
fn plain_json(bytes: &[u8]) -> serde_json::Value {
    serde_json::from_slice(bytes).expect("valid JSON")
}

/// The tool choice `outbound` must receive for `choice` as [`tools_request`] spells it for
/// `inbound`, or `None` where the request must state none.
fn expected_tool_choice(
    inbound: Dialect,
    outbound: Dialect,
    choice: ChoiceMode,
) -> Option<serde_json::Value> {
    use serde_json::json;
    let choice = match (inbound, choice) {
        // Bedrock has no "none" spelling, so its request states no choice at all.
        (Dialect::Bedrock, ChoiceMode::None) => return None,
        // Cohere's "AUTO" reads as its default: only its own relay repeats it.
        (Dialect::Cohere, ChoiceMode::Auto) if outbound != Dialect::Cohere => return None,
        // Cohere cannot name one tool, so its named request is a required one.
        (Dialect::Cohere, ChoiceMode::Named) => ChoiceMode::Required,
        (_, choice) => choice,
    };
    match outbound {
        Dialect::OpenAi | Dialect::Responses => Some(match choice {
            ChoiceMode::Auto => json!("auto"),
            ChoiceMode::None => json!("none"),
            ChoiceMode::Required => json!("required"),
            ChoiceMode::Named if outbound == Dialect::OpenAi => {
                json!({"type": "function", "function": {"name": "get_weather"}})
            }
            ChoiceMode::Named => json!({"type": "function", "name": "get_weather"}),
        }),
        Dialect::Anthropic => Some(match choice {
            ChoiceMode::Auto => json!({"type": "auto"}),
            ChoiceMode::None => json!({"type": "none"}),
            ChoiceMode::Required => json!({"type": "any"}),
            ChoiceMode::Named => json!({"type": "tool", "name": "get_weather"}),
        }),
        Dialect::Gemini => Some(match choice {
            ChoiceMode::Auto => json!({"mode": "AUTO"}),
            ChoiceMode::None => json!({"mode": "NONE"}),
            ChoiceMode::Required => json!({"mode": "ANY"}),
            ChoiceMode::Named => json!({"mode": "ANY", "allowedFunctionNames": ["get_weather"]}),
        }),
        Dialect::Bedrock => match choice {
            ChoiceMode::Auto => Some(json!({"auto": {}})),
            ChoiceMode::None => None,
            ChoiceMode::Required => Some(json!({"any": {}})),
            ChoiceMode::Named => Some(json!({"tool": {"name": "get_weather"}})),
        },
        Dialect::Cohere => match choice {
            ChoiceMode::Auto => (inbound == Dialect::Cohere).then(|| json!("AUTO")),
            ChoiceMode::None => Some(json!("NONE")),
            ChoiceMode::Required | ChoiceMode::Named => Some(json!("REQUIRED")),
        },
    }
}

/// The reasoning ask `outbound` must receive for [`multimodal_thinking_request`] of `inbound` on a
/// lane that reasons, or `None` where the request must state none.
fn expected_reasoning_ask(inbound: Dialect, outbound: Dialect) -> Option<serde_json::Value> {
    use serde_json::json;
    let (effort, budget) = match inbound {
        Dialect::OpenAi | Dialect::Responses => ("medium", 8192),
        Dialect::Anthropic | Dialect::Gemini => ("low", 1024),
        // These two requests ask for no reasoning.
        Dialect::Bedrock | Dialect::Cohere => return None,
    };
    match outbound {
        Dialect::OpenAi | Dialect::Responses => Some(json!(effort)),
        // The caller's own ask, relayed as written.
        Dialect::Anthropic if inbound == outbound => {
            Some(json!({"type": "enabled", "budget_tokens": budget}))
        }
        Dialect::Gemini if inbound == outbound => Some(json!({"thinkingBudget": budget})),
        Dialect::Gemini => Some(json!({"includeThoughts": true, "thinkingBudget": budget})),
        Dialect::Cohere => Some(json!({"type": "enabled", "token_budget": budget})),
        // The translated 256-token answer has no room for the 1024-token minimum budget, and the
        // Bedrock lane states no thinking field of its own.
        Dialect::Anthropic | Dialect::Bedrock => None,
    }
}

/// The text `pick` finds in each entry of `list`, joined.
fn joined(
    list: Option<&serde_json::Value>,
    pick: impl Fn(&serde_json::Value) -> Option<&str>,
) -> String {
    list.and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(pick)
        .collect()
}

/// The text of `entry[field]` when `entry` is of type `kind`.
fn typed<'a>(entry: &'a serde_json::Value, kind: &str, field: &str) -> Option<&'a str> {
    if entry.get("type").and_then(serde_json::Value::as_str) == Some(kind) {
        entry.get(field).and_then(serde_json::Value::as_str)
    } else {
        None
    }
}

/// The items of type `kind` in a Responses answer.
fn output_items<'a>(
    answer: &'a serde_json::Value,
    kind: &'a str,
) -> impl Iterator<Item = &'a serde_json::Value> {
    answer
        .get("output")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |item| item.get("type").and_then(serde_json::Value::as_str) == Some(kind))
}

/// The answer text a caller of `d` reads, reasoning excluded.
fn visible_text(d: Dialect, answer: &serde_json::Value) -> String {
    match d {
        Dialect::OpenAi => answer
            .pointer("/choices/0/message/content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Dialect::Responses => output_items(answer, "message")
            .map(|item| {
                joined(item.get("content"), |part| {
                    typed(part, "output_text", "text")
                })
            })
            .collect(),
        Dialect::Anthropic => joined(answer.get("content"), |part| typed(part, "text", "text")),
        Dialect::Gemini => joined(answer.pointer("/candidates/0/content/parts"), |part| {
            if part.get("thought") == Some(&serde_json::Value::Bool(true)) {
                None
            } else {
                part.get("text").and_then(serde_json::Value::as_str)
            }
        }),
        Dialect::Bedrock => joined(answer.pointer("/output/message/content"), |part| {
            part.get("text").and_then(serde_json::Value::as_str)
        }),
        Dialect::Cohere => joined(answer.pointer("/message/content"), |part| {
            typed(part, "text", "text")
        }),
    }
}

/// The reasoning a caller of `d` reads from the dialect's own carrier.
fn reasoning_text(d: Dialect, answer: &serde_json::Value) -> String {
    match d {
        Dialect::OpenAi => answer
            .pointer("/choices/0/message/reasoning_content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        Dialect::Responses => output_items(answer, "reasoning")
            .map(|item| {
                let full = joined(item.get("content"), |part| {
                    typed(part, "reasoning_text", "text")
                });
                if full.is_empty() {
                    joined(item.get("summary"), |part| {
                        typed(part, "summary_text", "text")
                    })
                } else {
                    full
                }
            })
            .collect(),
        Dialect::Anthropic => joined(answer.get("content"), |part| {
            typed(part, "thinking", "thinking")
        }),
        Dialect::Gemini => joined(answer.pointer("/candidates/0/content/parts"), |part| {
            if part.get("thought") == Some(&serde_json::Value::Bool(true)) {
                part.get("text").and_then(serde_json::Value::as_str)
            } else {
                None
            }
        }),
        Dialect::Bedrock => joined(answer.pointer("/output/message/content"), |part| {
            part.pointer("/reasoningContent/reasoningText/text")
                .and_then(serde_json::Value::as_str)
        }),
        Dialect::Cohere => {
            let blocks = joined(answer.pointer("/message/content"), |part| {
                typed(part, "thinking", "thinking")
            });
            if blocks.is_empty() {
                answer
                    .pointer("/message/tool_plan")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                blocks
            }
        }
    }
}

/// Upstream streaming payload (text + UTF-8 + parallel split-arg tool calls + final usage + stop)
/// as individual frames for each of the 6 outbound protocols.
fn rich_stream_frames(d: Dialect) -> Vec<Vec<u8>> {
    match d {
        Dialect::OpenAi => vec![
            b"data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\n".to_vec(),
            "data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo café 🚀\"},\"finish_reason\":null}]}\n\n".as_bytes().to_vec(),
            b"data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_s1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]},\"finish_reason\":null}]}\n\n".to_vec(),
            "data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Montréal\\\",\\\"n\\\":42}\"}}]},\"finish_reason\":null}]}\n\n".as_bytes().to_vec(),
            b"data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_s2\",\"type\":\"function\",\"function\":{\"name\":\"get_time\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n".to_vec(),
            b"data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_vec(),
            b"data: {\"id\":\"chatcmpl-s1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":17,\"completion_tokens\":9,\"total_tokens\":26}}\n\n".to_vec(),
            b"data: [DONE]\n\n".to_vec(),
        ],
        Dialect::Responses => vec![
            b"event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_s1\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"in_progress\",\"model\":\"gpt-4.1\",\"output\":[]}}\n\n".to_vec(),
            b"event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":1,\"output_index\":0,\"item\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"in_progress\",\"content\":[]}}\n\n".to_vec(),
            b"event: response.content_part.added\ndata: {\"type\":\"response.content_part.added\",\"sequence_number\":2,\"item_id\":\"msg_s1\",\"output_index\":0,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"\",\"annotations\":[]}}\n\n".to_vec(),
            b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":3,\"item_id\":\"msg_s1\",\"output_index\":0,\"content_index\":0,\"delta\":\"Hel\"}\n\n".to_vec(),
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":4,\"item_id\":\"msg_s1\",\"output_index\":0,\"content_index\":0,\"delta\":\"lo café 🚀\"}\n\n".as_bytes().to_vec(),
            "event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"sequence_number\":5,\"item_id\":\"msg_s1\",\"output_index\":0,\"content_index\":0,\"text\":\"Hello café 🚀\"}\n\n".as_bytes().to_vec(),
            b"event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":6,\"output_index\":0,\"item\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}}\n\n".to_vec(),
            b"event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":7,\"output_index\":1,\"item\":{\"id\":\"fc_s1\",\"type\":\"function_call\",\"status\":\"in_progress\",\"call_id\":\"call_s1\",\"name\":\"get_weather\",\"arguments\":\"\"}}\n\n".to_vec(),
            b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"sequence_number\":8,\"item_id\":\"fc_s1\",\"output_index\":1,\"delta\":\"{\\\"city\\\":\"}\n\n".to_vec(),
            "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"sequence_number\":9,\"item_id\":\"fc_s1\",\"output_index\":1,\"delta\":\"\\\"Montréal\\\",\\\"n\\\":42}\"}\n\n".as_bytes().to_vec(),
            "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"sequence_number\":10,\"item_id\":\"fc_s1\",\"output_index\":1,\"arguments\":\"{\\\"city\\\":\\\"Montréal\\\",\\\"n\\\":42}\"}\n\n".as_bytes().to_vec(),
            b"event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":11,\"output_index\":1,\"item\":{\"id\":\"fc_s1\",\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_s1\",\"name\":\"get_weather\",\"arguments\":\"{}\"}}\n\n".to_vec(),
            b"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":12,\"response\":{\"id\":\"resp_s1\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"completed\",\"model\":\"gpt-4.1\",\"output\":[],\"usage\":{\"input_tokens\":17,\"output_tokens\":9,\"total_tokens\":26}}}\n\n".to_vec(),
        ],
        Dialect::Anthropic => vec![
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01S1AAAAAAAAAAAAAAAAAAAAAA\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":17,\"output_tokens\":1}}}\n\n".to_vec(),
            b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_vec(),
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n".to_vec(),
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo café 🚀\"}}\n\n".as_bytes().to_vec(),
            b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_vec(),
            b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01S1\",\"name\":\"get_weather\",\"input\":{}}}\n\n".to_vec(),
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\"}}\n\n".to_vec(),
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"Montréal\\\",\\\"n\\\":42}\"}}\n\n".as_bytes().to_vec(),
            b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n".to_vec(),
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":9}}\n\n".to_vec(),
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec(),
        ],
        Dialect::Gemini => vec![
            b"data: {\"responseId\":\"gem_s1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hel\"}]},\"index\":0}]}\n\n".to_vec(),
            "data: {\"responseId\":\"gem_s1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"lo café 🚀\"}]},\"index\":0}]}\n\n".as_bytes().to_vec(),
            "data: {\"responseId\":\"gem_s1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"call_g1\",\"name\":\"get_weather\",\"args\":{\"city\":\"Montréal\",\"n\":42}}},{\"functionCall\":{\"id\":\"call_g2\",\"name\":\"get_time\",\"args\":{}}}]},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":17,\"candidatesTokenCount\":9,\"totalTokenCount\":26}}\n\n".as_bytes().to_vec(),
        ],
        Dialect::Bedrock => vec![
            encode_frame("messageStart", br#"{"role":"assistant"}"#),
            encode_frame(
                "contentBlockDelta",
                br#"{"contentBlockIndex":0,"delta":{"text":"Hel"}}"#,
            ),
            encode_frame(
                "contentBlockDelta",
                "{\"contentBlockIndex\":0,\"delta\":{\"text\":\"lo café 🚀\"}}".as_bytes(),
            ),
            encode_frame("contentBlockStop", br#"{"contentBlockIndex":0}"#),
            encode_frame(
                "contentBlockStart",
                br#"{"contentBlockIndex":1,"start":{"toolUse":{"toolUseId":"tooluse_s1","name":"get_weather"}}}"#,
            ),
            encode_frame(
                "contentBlockDelta",
                br#"{"contentBlockIndex":1,"delta":{"toolUse":{"input":"{\"city\":"}}}"#,
            ),
            encode_frame(
                "contentBlockDelta",
                "{\"contentBlockIndex\":1,\"delta\":{\"toolUse\":{\"input\":\"\\\"Montréal\\\",\\\"n\\\":42}\"}}}".as_bytes(),
            ),
            encode_frame("contentBlockStop", br#"{"contentBlockIndex":1}"#),
            encode_frame("messageStop", br#"{"stopReason":"tool_use"}"#),
            encode_frame(
                "metadata",
                br#"{"usage":{"inputTokens":17,"outputTokens":9,"totalTokens":26},"metrics":{"latencyMs":12}}"#,
            ),
        ],
        Dialect::Cohere => vec![
            b"event: message-start\ndata: {\"type\":\"message-start\",\"id\":\"coh-s1\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[]}}}\n\n".to_vec(),
            b"event: content-start\ndata: {\"type\":\"content-start\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"type\":\"text\",\"text\":\"\"}}}}\n\n".to_vec(),
            b"event: content-delta\ndata: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"Hel\"}}}}\n\n".to_vec(),
            "event: content-delta\ndata: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"lo café 🚀\"}}}}\n\n".as_bytes().to_vec(),
            b"event: content-end\ndata: {\"type\":\"content-end\",\"index\":0}\n\n".to_vec(),
            b"event: tool-call-start\ndata: {\"type\":\"tool-call-start\",\"index\":1,\"delta\":{\"message\":{\"tool_calls\":{\"id\":\"call_c1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}}}}\n\n".to_vec(),
            "event: tool-call-delta\ndata: {\"type\":\"tool-call-delta\",\"index\":1,\"delta\":{\"message\":{\"tool_calls\":{\"function\":{\"arguments\":\"\\\"Montréal\\\",\\\"n\\\":42}\"}}}}} \n\n".as_bytes().to_vec(),
            b"event: tool-call-end\ndata: {\"type\":\"tool-call-end\",\"index\":1}\n\n".to_vec(),
            b"event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"TOOL_CALL\",\"usage\":{\"billed_units\":{\"input_tokens\":17,\"output_tokens\":9},\"tokens\":{\"input_tokens\":17,\"output_tokens\":9}}}}\n\n".to_vec(),
        ],
    }
}

/// Native upstream error body and headers for each outbound dialect.
fn upstream_error_payload(d: Dialect, status: u16) -> (HeadPairs, Vec<u8>) {
    match d {
        Dialect::OpenAi | Dialect::Responses => {
            let (ty, code) = match status {
                400 => ("invalid_request_error", "bad_param"),
                401 => ("authentication_error", "invalid_api_key"),
                429 => ("rate_limit_error", "rate_limit_exceeded"),
                _ => ("server_error", "internal_error"),
            };
            (
                vec![(b"content-type", b"application/json")],
                format!(
                    r#"{{"error":{{"message":"upstream failure {status}","type":"{ty}","code":"{code}"}}}}"#
                )
                .into_bytes(),
            )
        }
        Dialect::Anthropic => {
            let ty = match status {
                400 => "invalid_request_error",
                401 => "authentication_error",
                429 => "rate_limit_error",
                529 => "overloaded_error",
                _ => "api_error",
            };
            (
                vec![
                    (b"content-type", b"application/json"),
                    (b"request-id", b"req_ant_err"),
                ],
                format!(
                    r#"{{"type":"error","error":{{"type":"{ty}","message":"upstream failure {status}"}}}}"#
                )
                .into_bytes(),
            )
        }
        Dialect::Gemini => {
            let grpc = match status {
                400 => "INVALID_ARGUMENT",
                401 => "UNAUTHENTICATED",
                429 => "RESOURCE_EXHAUSTED",
                _ => "INTERNAL",
            };
            (
                vec![(b"content-type", b"application/json")],
                format!(
                    r#"{{"error":{{"code":{status},"message":"upstream failure {status}","status":"{grpc}"}}}}"#
                )
                .into_bytes(),
            )
        }
        Dialect::Bedrock => {
            let err_type: &'static [u8] = match status {
                400 => b"ValidationException",
                401 => b"AccessDeniedException",
                429 => b"ThrottlingException",
                _ => b"InternalServerException",
            };
            (
                vec![
                    (b"content-type", b"application/json"),
                    (b"x-amzn-errortype", err_type),
                    (b"x-amzn-requestid", b"amzn-req-err"),
                ],
                format!(r#"{{"message":"upstream failure {status}"}}"#).into_bytes(),
            )
        }
        Dialect::Cohere => {
            let et = match status {
                400 => "invalid_request_error",
                401 => "unauthorized",
                429 => "too_many_requests",
                _ => "internal_server_error",
            };
            (
                vec![(b"content-type", b"application/json")],
                format!(r#"{{"message":"upstream failure {status}","error_type":"{et}"}}"#)
                    .into_bytes(),
            )
        }
    }
}

/// Mid-stream frames ending in an in-band provider error (or Cohere payable `ERROR` finish).
fn mid_stream_error_frames(d: Dialect) -> (Vec<Vec<u8>>, bool) {
    // Returns (frames, expects_refund).
    match d {
        Dialect::OpenAi => (
            vec![
                b"data: {\"id\":\"chatcmpl-e1\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"partial\"},\"finish_reason\":null}]}\n\n".to_vec(),
                b"data: {\"error\":{\"message\":\"upstream boom\",\"type\":\"server_error\",\"code\":\"internal_error\"}}\n\n".to_vec(),
            ],
            true,
        ),
        Dialect::Responses => (
            vec![
                b"event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_e1\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"in_progress\",\"model\":\"gpt-4.1\",\"output\":[]}}\n\n".to_vec(),
                b"event: response.failed\ndata: {\"type\":\"response.failed\",\"sequence_number\":1,\"response\":{\"id\":\"resp_e1\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"failed\",\"model\":\"gpt-4.1\",\"output\":[],\"error\":{\"code\":\"server_error\",\"message\":\"upstream boom\"},\"usage\":{\"input_tokens\":10,\"output_tokens\":4,\"total_tokens\":14}}}\n\n".to_vec(),
            ],
            true,
        ),
        Dialect::Anthropic => (
            vec![
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01E1AAAAAAAAAAAAAAAAAAAAAA\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n".to_vec(),
                b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"upstream boom\"}}\n\n".to_vec(),
            ],
            true,
        ),
        Dialect::Gemini => (
            vec![
                b"data: {\"responseId\":\"gem_e1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"partial\"}]},\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":4,\"totalTokenCount\":14}}\n\n".to_vec(),
                b"data: {\"error\":{\"code\":500,\"message\":\"upstream boom\",\"status\":\"INTERNAL\"}}\n\n".to_vec(),
            ],
            true,
        ),
        Dialect::Bedrock => (
            vec![
                encode_frame("messageStart", br#"{"role":"assistant"}"#),
                encode_frame(
                    "contentBlockDelta",
                    br#"{"contentBlockIndex":0,"delta":{"text":"partial"}}"#,
                ),
                encode_exception_frame("InternalServerException", "upstream boom"),
            ],
            true,
        ),
        Dialect::Cohere => (
            // Cohere signals stream generation failure via finish_reason:"ERROR" (payable).
            vec![
                b"event: message-start\ndata: {\"type\":\"message-start\",\"id\":\"coh-e1\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[]}}}\n\n".to_vec(),
                b"event: content-delta\ndata: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"partial\"}}}}\n\n".to_vec(),
                b"event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"ERROR\",\"usage\":{\"billed_units\":{\"input_tokens\":10,\"output_tokens\":4},\"tokens\":{\"input_tokens\":10,\"output_tokens\":4}}}}\n\n".to_vec(),
            ],
            false,
        ),
    }
}

/// Validate that emitted streaming bytes are well-formed for `inbound` (EventStream binary frames
/// with valid CRCs for Bedrock, or valid SSE with valid JSON data payloads for the other 5).
fn assert_valid_stream_wire(inbound: Dialect, bytes: &[u8], context: &str) {
    assert!(!bytes.is_empty(), "{context}: emitted stream is empty");
    if inbound == Dialect::Bedrock {
        let mut buf = bytes.to_vec();
        let (frames, status, _) = drain_frames_checked(&mut buf, None);
        assert_eq!(
            status,
            DrainStatus::Ok,
            "{context}: invalid EventStream prelude"
        );
        assert!(
            buf.is_empty(),
            "{context}: trailing incomplete EventStream bytes ({} left)",
            buf.len()
        );
        assert!(
            !frames.is_empty(),
            "{context}: zero EventStream frames emitted"
        );
        for (ev, payload) in &frames {
            if !payload.is_empty() {
                let parsed = tree::try_read(payload);
                assert!(
                    parsed.is_some(),
                    "{context}: EventStream frame {ev:?} payload is not valid JSON: {:?}",
                    String::from_utf8_lossy(payload)
                );
            }
        }
    } else {
        let text = std::str::from_utf8(bytes)
            .unwrap_or_else(|e| panic!("{context}: SSE output is not valid UTF-8: {e}"));
        let mut data_frames = 0usize;
        let mut saw_done = false;
        for block in text.split("\n\n").filter(|b| !b.trim().is_empty()) {
            let mut data_lines = Vec::new();
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start());
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let payload = data_lines.join("\n");
            if payload == "[DONE]" {
                saw_done = true;
                continue;
            }
            let parsed = tree::try_read(payload.as_bytes());
            assert!(
                parsed.is_some(),
                "{context}: SSE frame payload is not valid JSON: {payload}"
            );
            data_frames += 1;
        }
        assert!(data_frames > 0, "{context}: zero JSON SSE frames emitted");
        if inbound == Dialect::OpenAi {
            assert!(
                saw_done,
                "{context}: OpenAI Chat SSE stream must terminate with [DONE]"
            );
        }
    }
}

#[test]
fn matrix_36_non_stream_chat_system_sampling_and_utf8() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = plain_request(inbound, outbound.pool(), false);
            let resp = plain_response(outbound);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[&resp],
            );

            assert!(res.done, "{pair}: exchange did not complete");
            assert!(!res.sent_path.is_empty(), "{pair}: empty upstream path");
            assert!(res.content_type.is_some(), "{pair}: missing content-type");
            assert_eq!(res.status, 200, "{pair}: expected HTTP 200");
            assert!(
                res.fault.is_none(),
                "{pair}: unexpected fault {:?}",
                res.fault
            );
            assert_eq!(res.tokens_in, 17, "{pair}: tokens_in");
            assert_eq!(res.tokens_out, 9, "{pair}: tokens_out");

            // Outbound request must be valid JSON and carry the user prompt & system prompt.
            let sent: Value = tree::read(&res.sent_body);
            let sent_text = sent.to_string();
            assert!(
                sent_text.contains("Hello café 🚀"),
                "{pair}: outbound request dropped UTF-8 user text: {sent_text}"
            );
            assert!(
                sent_text.contains("Be concise."),
                "{pair}: outbound request dropped system/developer prompt: {sent_text}"
            );
            if inbound == outbound {
                // Same-dialect passthrough keeps upstream response verbatim.
                assert_eq!(res.answered, resp, "{pair}: same-dialect answer changed");
            } else {
                let ans: Value = tree::read(&res.answered);
                let ans_text = ans.to_string();
                assert!(
                    ans_text.contains("Summary café 🚀"),
                    "{pair}: translated answer dropped UTF-8 text: {ans_text}"
                );
            }
        }
    }
}

#[test]
fn matrix_36_parallel_tools_nested_args_and_tool_choices() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            for (choice_name, choice) in [
                ("auto", ChoiceMode::Auto),
                ("none", ChoiceMode::None),
                ("required", ChoiceMode::Required),
                ("named", ChoiceMode::Named),
            ] {
                let pair = format!("{}->{}[{choice_name}]", inbound.name(), outbound.name());
                let req = tools_request(inbound, outbound.pool(), choice, false);
                let resp = parallel_tool_response(outbound);
                let res = run_exchange(
                    &shaping,
                    (inbound, outbound),
                    false,
                    &req,
                    200,
                    JSON_HEAD,
                    &[&resp],
                );

                assert!(res.done, "{pair}: exchange did not complete");
                assert_eq!(res.status, 200, "{pair}: expected HTTP 200");
                assert!(
                    res.fault.is_none(),
                    "{pair}: unexpected fault {:?}",
                    res.fault
                );
                assert_eq!(res.tokens_in, 31, "{pair}: tokens_in");
                assert_eq!(res.tokens_out, 19, "{pair}: tokens_out");

                let sent: Value = tree::read(&res.sent_body);
                let sent_str = sent.to_string();
                assert!(
                    sent_str.contains("get_weather") && sent_str.contains("get_time"),
                    "{pair}: outbound request dropped tool definitions/calls: {sent_str}"
                );
                assert!(
                    sent_str.contains("Montréal"),
                    "{pair}: outbound request dropped nested Unicode tool arg: {sent_str}"
                );
                assert!(
                    sent_str.contains("9007199254740993"),
                    "{pair}: outbound request corrupted 53-bit+ integer in tool args: {sent_str}"
                );
                assert!(
                    sent_str.contains("18C sunny"),
                    "{pair}: outbound request dropped tool result: {sent_str}"
                );
                assert!(
                    sent_str.contains("12:00 UTC"),
                    "{pair}: outbound request dropped the second tool result: {sent_str}"
                );

                // The raw bytes, not the reparsed tree: number lexemes must survive as written.
                let raw = String::from_utf8_lossy(&res.sent_body);
                assert!(
                    raw.contains(":1e2") && raw.contains(":-0"),
                    "{pair}: outbound request rewrote a tool-argument number lexeme: {raw}"
                );

                let mut sent = plain_json(&res.sent_body);
                let choice_at = match outbound {
                    Dialect::OpenAi | Dialect::Responses | Dialect::Anthropic | Dialect::Cohere => {
                        "/tool_choice"
                    }
                    Dialect::Gemini => "/toolConfig/functionCallingConfig",
                    Dialect::Bedrock => "/toolConfig/toolChoice",
                };
                assert_eq!(
                    sent.pointer(choice_at),
                    expected_tool_choice(inbound, outbound, choice).as_ref(),
                    "{pair}: tool choice at {choice_at}: {sent_str}"
                );

                // Without the definitions and the choice, only the history can name the tools.
                let members = sent.as_object_mut().expect("request object");
                for definitions in ["tools", "toolConfig", "tool_choice"] {
                    members.remove(definitions);
                }
                let history = sent.to_string();
                assert!(
                    history.contains("get_weather") && history.contains("get_time"),
                    "{pair}: outbound request dropped a historical tool call: {history}"
                );

                let ans: Value = tree::read(&res.answered);
                let ans_str = ans.to_string();
                assert!(
                    ans_str.contains("get_weather") && ans_str.contains("get_time"),
                    "{pair}: response dropped parallel tool calls: {ans_str}"
                );
                assert!(
                    ans_str.contains("Montréal"),
                    "{pair}: response dropped nested Unicode tool call arg: {ans_str}"
                );
            }
        }
    }
}

#[test]
fn matrix_36_thinking_and_multimodal_images() {
    // Reasoning lanes: a lane that does not declare the capability has the ask cleared.
    let shaping = shaping_with(true);
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = multimodal_thinking_request(inbound, outbound.pool());
            let resp = thinking_response(outbound);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[&resp],
            );

            assert!(res.done, "{pair}: exchange did not complete");
            assert!(!res.sent_path.is_empty(), "{pair}: empty upstream path");
            assert!(res.content_type.is_some(), "{pair}: missing content-type");
            assert_eq!(res.status, 200, "{pair}: expected HTTP 200");
            assert!(
                res.fault.is_none(),
                "{pair}: unexpected fault {:?}",
                res.fault
            );
            assert_eq!(res.tokens_in, 25, "{pair}: tokens_in");
            assert_eq!(res.tokens_out, 14, "{pair}: tokens_out");

            let sent: Value = tree::read(&res.sent_body);
            let sent_str = sent.to_string();
            assert!(
                sent_str.contains("Describe this image."),
                "{pair}: outbound request dropped prompt text: {sent_str}"
            );
            assert!(
                sent_str.contains(PNG_1X1_BASE64),
                "{pair}: outbound request dropped base64 PNG image data: {sent_str}"
            );

            let ask_at = match outbound {
                Dialect::OpenAi => "/reasoning_effort",
                Dialect::Responses => "/reasoning/effort",
                Dialect::Anthropic | Dialect::Cohere => "/thinking",
                Dialect::Gemini => "/generationConfig/thinkingConfig",
                Dialect::Bedrock => "/additionalModelRequestFields/thinking",
            };
            assert_eq!(
                plain_json(&res.sent_body).pointer(ask_at),
                expected_reasoning_ask(inbound, outbound).as_ref(),
                "{pair}: reasoning ask at {ask_at}: {sent_str}"
            );

            let ans = plain_json(&res.answered);
            assert_eq!(
                visible_text(inbound, &ans),
                "It is a 1x1 PNG café 🚀.",
                "{pair}: visible text after the thinking block: {ans}"
            );
            // Chat Completions has no standard reasoning member, so a translated answer has none.
            let expected_reasoning = if inbound == Dialect::OpenAi && outbound != Dialect::OpenAi {
                assert!(
                    !ans.to_string().contains("Step 1"),
                    "{pair}: reasoning leaked into the answer: {ans}"
                );
                ""
            } else {
                "Step 1: check pixel."
            };
            assert_eq!(
                reasoning_text(inbound, &ans),
                expected_reasoning,
                "{pair}: reasoning in its native carrier: {ans}"
            );
        }
    }
}

#[test]
fn matrix_36_streaming_adversarial_chunk_splits_are_byte_identical() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = plain_request(inbound, outbound.pool(), true);
            let frames = rich_stream_frames(outbound);
            let frame_slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();

            let mut whole = Vec::new();
            for f in &frames {
                whole.extend_from_slice(f);
            }
            // Adversarial 7-byte chunks split right through UTF-8 codepoints ("café 🚀"),
            // JSON keys/values, SSE "data: " / "\n\n" delimiters, and EventStream headers/CRCs.
            let small_chunks: Vec<&[u8]> = whole.chunks(7).collect();

            let by_frame = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &req,
                200,
                outbound.stream_head(),
                &frame_slices,
            );
            let by_7b = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &req,
                200,
                outbound.stream_head(),
                &small_chunks,
            );
            let by_mega = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &req,
                200,
                outbound.stream_head(),
                &[whole.as_slice()],
            );

            assert!(by_frame.done, "{pair}: stream did not finish");
            assert_eq!(by_frame.status, 200, "{pair}: stream status");
            assert!(
                by_frame.fault.is_none(),
                "{pair}: unexpected stream fault {:?}",
                by_frame.fault
            );
            assert_eq!(by_frame.tokens_in, 17, "{pair}: stream tokens_in");
            assert_eq!(by_frame.tokens_out, 9, "{pair}: stream tokens_out");

            assert_eq!(
                by_frame, by_7b,
                "{pair}: 7-byte adversarial chunk split diverged from frame-by-frame delivery"
            );
            assert_eq!(
                by_frame, by_mega,
                "{pair}: single mega-chunk delivery diverged from frame-by-frame delivery"
            );

            assert_valid_stream_wire(inbound, &by_frame.answered, &pair);

            let out_lossy = String::from_utf8_lossy(&by_frame.answered);
            assert!(
                out_lossy.contains("get_weather"),
                "{pair}: translated stream dropped streamed tool call: {out_lossy}"
            );
            assert!(
                out_lossy.contains("Montréal"),
                "{pair}: translated stream corrupted UTF-8 in split tool args: {out_lossy}"
            );
        }
    }
}

#[test]
fn matrix_36_negative_malformed_requests_and_upstream_error_envelopes() {
    let shaping = shaping();

    // 1. Malformed JSON inbound requests for every dialect must refuse cleanly with 400.
    for inbound in ALL_DIALECTS {
        let path = inbound.path(inbound.pool(), false);
        let declined = arrive("POST", &path, JSON_HEAD, b"{\"broken\":", &shaping)
            .expect_err("malformed JSON must be declined");
        assert_eq!(
            declined.status,
            400,
            "{}: malformed JSON should return 400",
            inbound.name()
        );
        assert_eq!(declined.envelope, inbound.name());
    }

    // 2. Native upstream 400, 401, 429, 500 error envelopes across all 36 pairs.
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let req = plain_request(inbound, outbound.pool(), false);
            for (far_status, expected_disp, expected_class) in [
                (400, Disposition::ClientFault, StatusClass::ClientError),
                (401, Disposition::HardDown, StatusClass::Auth),
                (429, Disposition::TransientUpstream, StatusClass::RateLimit),
                (
                    500,
                    Disposition::TransientUpstream,
                    StatusClass::ServerError,
                ),
            ] {
                let pair = format!("{}->{}[{far_status}]", inbound.name(), outbound.name());
                let (far_head, far_body) = upstream_error_payload(outbound, far_status);
                let res = run_exchange(
                    &shaping,
                    (inbound, outbound),
                    false,
                    &req,
                    far_status,
                    &far_head,
                    &[&far_body],
                );
                assert!(res.done, "{pair}: error reply did not finish");
                assert_eq!(res.tokens_in, 0, "{pair}: error must not bill input tokens");
                assert_eq!(
                    res.tokens_out, 0,
                    "{pair}: error must not bill output tokens"
                );
                let err_val = tree::try_read(&res.answered).unwrap_or_else(|| {
                    panic!(
                        "{pair}: error envelope is not valid JSON: {:?}",
                        String::from_utf8_lossy(&res.answered)
                    )
                });
                assert!(
                    err_val.is_object(),
                    "{pair}: error envelope must be a JSON object"
                );
                assert_eq!(
                    res.fault,
                    Some(Fault::Judged {
                        disposition: expected_disp,
                        class: Some(expected_class),
                    }),
                    "{pair}: unexpected fault classification"
                );
                if far_status == 401 {
                    // Deployment credential failure renders the ingress dialect's native auth
                    // refusal status and generic message, never leaking the upstream error body.
                    let expected_auth_status = match inbound {
                        Dialect::Bedrock => 403,
                        Dialect::Gemini => 400,
                        Dialect::OpenAi
                        | Dialect::Responses
                        | Dialect::Anthropic
                        | Dialect::Cohere => 401,
                    };
                    assert_eq!(
                        res.status, expected_auth_status,
                        "{pair}: deployment 401 must surface as ingress native auth status"
                    );
                    let err_text = String::from_utf8_lossy(&res.answered);
                    assert!(
                        !err_text.contains("upstream failure 401"),
                        "{pair}: deployment 401 must not leak upstream error message: {err_text}"
                    );
                } else {
                    assert_eq!(res.status, far_status, "{pair}: status mismatch");
                }
            }
        }
    }
}

#[test]
fn matrix_36_mid_stream_cancel_and_in_band_provider_errors() {
    let shaping = shaping();

    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = plain_request(inbound, outbound.pool(), true);

            // A. Mid-stream transport cut after partial text + open tool delta (before terminal).
            {
                let path = inbound.path(outbound.pool(), true);
                let arrived = arrive("POST", &path, JSON_HEAD, &req, &shaping).expect("arrive");
                let _far = build(
                    HOST,
                    &arrived,
                    JSON_HEAD,
                    &shaping,
                    outbound.pool(),
                    outbound.member(),
                )
                .expect("build");
                let lane = shaping.lane(outbound.member()).expect("lane");
                let ctx = ReplyCtx {
                    arrived: &arrived,
                    lane,
                    intent: intent_of(&arrived),
                    caller_owned: false,
                    translate_cap: TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                };
                let frames = rich_stream_frames(outbound);
                let mut reply = Reply::new(HOST, &ctx, 200, outbound.stream_head());
                // Feed up to and including the first tool-argument fragment, then cut transport.
                // Gemini sends a tool call whole and only in its terminal frame, so its stream is
                // cut after the partial text instead.
                let fed_frames = match outbound {
                    Dialect::OpenAi => 3,
                    Dialect::Responses => 9,
                    Dialect::Anthropic => 7,
                    Dialect::Gemini => 2,
                    Dialect::Bedrock | Dialect::Cohere => 6,
                };
                assert!(
                    fed_frames < frames.len(),
                    "{pair}: the cut must be mid-stream"
                );
                let mut fed = Vec::new();
                for frame in frames.iter().take(fed_frames) {
                    let piece = reply.feed(HOST, &ctx, frame, false, AT);
                    assert!(!piece.done, "{pair}: should not finish before cut");
                    fed.extend_from_slice(&piece.bytes);
                }
                let fed = String::from_utf8_lossy(&fed);
                assert!(
                    fed.contains("Hel"),
                    "{pair}: partial text must reach the caller before the cut: {fed}"
                );
                // A Gemini caller receives a functionCall only once its arguments are complete.
                if outbound != Dialect::Gemini && inbound != Dialect::Gemini {
                    assert!(
                        fed.contains("get_weather"),
                        "{pair}: the open tool call must reach the caller before the cut: {fed}"
                    );
                }
                let cut_piece = reply.cut(HOST, &ctx, true);
                let closing = String::from_utf8_lossy(&cut_piece.bytes);
                // Cohere states a failed stream as its own message-end; the others carry an error.
                let expected_closing = if inbound == Dialect::Cohere {
                    r#""finish_reason":"ERROR""#
                } else {
                    crate::codec::framework::STREAM_ABORT_DETAIL
                };
                assert!(
                    closing.contains(expected_closing),
                    "{pair}: the cut must tell the caller the stream failed \
                     ({expected_closing}): {closing}"
                );
                assert!(cut_piece.done, "{pair}: cut must complete reply");
                assert!(
                    matches!(cut_piece.fault, Some(Fault::Transient(_))),
                    "{pair}: transport cut must record transient fault, got {:?}",
                    cut_piece.fault
                );
                assert_eq!(
                    cut_piece.usage_update,
                    UsageUpdate::Retain,
                    "{pair}: transport cut must retain observed usage"
                );
            }

            // B. Mid-stream in-band provider error frame across all 36 pairs.
            {
                let (err_frames, expects_refund) = mid_stream_error_frames(outbound);
                let err_slices: Vec<&[u8]> = err_frames.iter().map(Vec::as_slice).collect();
                let res = run_exchange(
                    &shaping,
                    (inbound, outbound),
                    true,
                    &req,
                    200,
                    outbound.stream_head(),
                    &err_slices,
                );
                assert!(res.done, "{pair}: in-band error stream must finish");
                assert!(
                    res.fault.is_some(),
                    "{pair}: in-band error stream must record a fault"
                );
                if expects_refund {
                    assert_eq!(
                        res.usage_update,
                        UsageUpdate::Refund,
                        "{pair}: in-band provider error must refund usage"
                    );
                    assert_eq!(res.tokens_in, 0, "{pair}: refunded input tokens");
                    assert_eq!(res.tokens_out, 0, "{pair}: refunded output tokens");
                } else {
                    // Cohere finish_reason:"ERROR" is a payable generation failure.
                    assert_eq!(
                        res.tokens_in, 10,
                        "{pair}: Cohere ERROR generation failure retains input tokens"
                    );
                    assert_eq!(
                        res.tokens_out, 4,
                        "{pair}: Cohere ERROR generation failure retains output tokens"
                    );
                }
            }
        }
    }
}

#[test]
fn matrix_36_unsupported_extra_parameters_are_handled_cleanly() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            // Inject an unmodeled vendor-specific extra field into each dialect's valid request.
            let mut req_val: serde_json::Value =
                serde_json::from_slice(&plain_request(inbound, outbound.pool(), false))
                    .expect("valid json");
            req_val
                .as_object_mut()
                .expect("object")
                .insert("x_vendor_custom_flag".to_owned(), serde_json::json!(true));
            let req = serde_json::to_vec(&req_val).expect("serialize");
            let resp = plain_response(outbound);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[&resp],
            );
            assert!(
                res.done,
                "{pair}: extra parameter exchange did not complete"
            );
            assert_eq!(res.status, 200, "{pair}: extra parameter status");
            assert!(
                res.fault.is_none(),
                "{pair}: unexpected fault {:?}",
                res.fault
            );
            assert!(
                tree::try_read(&res.sent_body).is_some(),
                "{pair}: outbound request is invalid JSON"
            );
            assert!(
                tree::try_read(&res.answered).is_some(),
                "{pair}: answered response is invalid JSON"
            );
        }
    }
}

/// Tool-only responses (no text block at all) across all 6 outbound dialects.
fn tool_only_response(d: Dialect) -> Vec<u8> {
    match d {
        Dialect::OpenAi => br#"{"id":"chatcmpl-to","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_only1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":15,"completion_tokens":8,"total_tokens":23}}"#.to_vec(),
        Dialect::Responses => br#"{"id":"resp_to","object":"response","created_at":1752000000,"status":"completed","model":"gpt-4.1","output":[{"id":"fc_only1","type":"function_call","status":"completed","call_id":"call_only1","name":"get_weather","arguments":"{\"city\":\"Paris\"}"}],"usage":{"input_tokens":15,"output_tokens":8,"total_tokens":23}}"#.to_vec(),
        Dialect::Anthropic => br#"{"id":"msg_01TOAAAAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"tool_use","id":"toolu_01ONLY","name":"get_weather","input":{"city":"Paris"}}],"stop_reason":"tool_use","stop_sequence":null,"usage":{"input_tokens":15,"output_tokens":8}}"#.to_vec(),
        Dialect::Gemini => br#"{"responseId":"gem_to","candidates":[{"content":{"role":"model","parts":[{"functionCall":{"id":"call_only1","name":"get_weather","args":{"city":"Paris"}}}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":15,"candidatesTokenCount":8,"totalTokenCount":23}}"#.to_vec(),
        Dialect::Bedrock => br#"{"output":{"message":{"role":"assistant","content":[{"toolUse":{"toolUseId":"tooluse_only1","name":"get_weather","input":{"city":"Paris"}}}]}},"stopReason":"tool_use","usage":{"inputTokens":15,"outputTokens":8,"totalTokens":23},"metrics":{"latencyMs":12}}"#.to_vec(),
        Dialect::Cohere => br#"{"id":"coh-to","finish_reason":"TOOL_CALL","message":{"role":"assistant","content":[],"tool_calls":[{"id":"call_only1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]},"usage":{"billed_units":{"input_tokens":15,"output_tokens":8},"tokens":{"input_tokens":15,"output_tokens":8}}}"#.to_vec(),
    }
}

/// Tool-only streaming frames (no text block) across all 6 outbound dialects.
fn tool_only_stream_frames(d: Dialect) -> Vec<Vec<u8>> {
    match d {
        Dialect::OpenAi => vec![
            b"data: {\"id\":\"chatcmpl-tos\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_tos1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\"}}]},\"finish_reason\":null}]}\n\n".to_vec(),
            b"data: {\"id\":\"chatcmpl-tos\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Paris\\\"}\"}}]},\"finish_reason\":null}]}\n\n".to_vec(),
            b"data: {\"id\":\"chatcmpl-tos\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n".to_vec(),
            b"data: {\"id\":\"chatcmpl-tos\",\"object\":\"chat.completion.chunk\",\"created\":1752000000,\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":15,\"completion_tokens\":8,\"total_tokens\":23}}\n\n".to_vec(),
            b"data: [DONE]\n\n".to_vec(),
        ],
        Dialect::Responses => vec![
            b"event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_tos\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"in_progress\",\"model\":\"gpt-4.1\",\"output\":[]}}\n\n".to_vec(),
            b"event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":1,\"output_index\":0,\"item\":{\"id\":\"fc_tos1\",\"type\":\"function_call\",\"status\":\"in_progress\",\"call_id\":\"call_tos1\",\"name\":\"get_weather\",\"arguments\":\"\"}}\n\n".to_vec(),
            b"event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"sequence_number\":2,\"item_id\":\"fc_tos1\",\"output_index\":0,\"delta\":\"{\\\"city\\\":\\\"Paris\\\"}\"}\n\n".to_vec(),
            b"event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"sequence_number\":3,\"item_id\":\"fc_tos1\",\"output_index\":0,\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}\n\n".to_vec(),
            b"event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":4,\"output_index\":0,\"item\":{\"id\":\"fc_tos1\",\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_tos1\",\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}}\n\n".to_vec(),
            b"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":5,\"response\":{\"id\":\"resp_tos\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"completed\",\"model\":\"gpt-4.1\",\"output\":[],\"usage\":{\"input_tokens\":15,\"output_tokens\":8,\"total_tokens\":23}}}\n\n".to_vec(),
        ],
        Dialect::Anthropic => vec![
            b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01TOSAAAAAAAAAAAAAAAAAAAAA\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":15,\"output_tokens\":1}}}\n\n".to_vec(),
            b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_01TOS\",\"name\":\"get_weather\",\"input\":{}}}\n\n".to_vec(),
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\\\"Paris\\\"}\"}}\n\n".to_vec(),
            b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_vec(),
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":8}}\n\n".to_vec(),
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec(),
        ],
        Dialect::Gemini => vec![
            b"data: {\"responseId\":\"gem_tos\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"call_tos1\",\"name\":\"get_weather\",\"args\":{\"city\":\"Paris\"}}}]},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":15,\"candidatesTokenCount\":8,\"totalTokenCount\":23}}\n\n".to_vec(),
        ],
        Dialect::Bedrock => vec![
            encode_frame("messageStart", br#"{"role":"assistant"}"#),
            encode_frame(
                "contentBlockStart",
                br#"{"contentBlockIndex":0,"start":{"toolUse":{"toolUseId":"tooluse_tos1","name":"get_weather"}}}"#,
            ),
            encode_frame(
                "contentBlockDelta",
                br#"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"city\":\"Paris\"}"}}}"#,
            ),
            encode_frame("contentBlockStop", br#"{"contentBlockIndex":0}"#),
            encode_frame("messageStop", br#"{"stopReason":"tool_use"}"#),
            encode_frame(
                "metadata",
                br#"{"usage":{"inputTokens":15,"outputTokens":8,"totalTokens":23},"metrics":{"latencyMs":12}}"#,
            ),
        ],
        Dialect::Cohere => vec![
            b"event: message-start\ndata: {\"type\":\"message-start\",\"id\":\"coh-tos\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[]}}}\n\n".to_vec(),
            b"event: tool-call-start\ndata: {\"type\":\"tool-call-start\",\"index\":0,\"delta\":{\"message\":{\"tool_calls\":{\"id\":\"call_tos1\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"city\\\":\\\"Paris\\\"}\"}}}}}\n\n".to_vec(),
            b"event: tool-call-end\ndata: {\"type\":\"tool-call-end\",\"index\":0}\n\n".to_vec(),
            b"event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"TOOL_CALL\",\"usage\":{\"billed_units\":{\"input_tokens\":15,\"output_tokens\":8},\"tokens\":{\"input_tokens\":15,\"output_tokens\":8}}}}\n\n".to_vec(),
        ],
    }
}

#[test]
fn matrix_36_tool_only_responses_buffered_and_streaming() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());

            // Buffered tool-only response.
            let req = tools_request(inbound, outbound.pool(), ChoiceMode::Auto, false);
            let resp = tool_only_response(outbound);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[&resp],
            );
            assert!(res.done, "{pair}: buffered tool-only did not finish");
            assert_eq!(res.status, 200, "{pair}: buffered tool-only status");
            assert!(res.fault.is_none(), "{pair}: fault {:?}", res.fault);
            assert_eq!(res.tokens_in, 15, "{pair}: buffered tool-only tokens_in");
            assert_eq!(res.tokens_out, 8, "{pair}: buffered tool-only tokens_out");
            let ans_str = tree::read(&res.answered).to_string();
            assert!(
                ans_str.contains("get_weather") && ans_str.contains("Paris"),
                "{pair}: buffered tool-only dropped tool call: {ans_str}"
            );

            // Streaming tool-only response under 5-byte adversarial splits.
            let sreq = tools_request(inbound, outbound.pool(), ChoiceMode::Auto, true);
            let frames = tool_only_stream_frames(outbound);
            let slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
            let mut whole = Vec::new();
            for f in &frames {
                whole.extend_from_slice(f);
            }
            let split5: Vec<&[u8]> = whole.chunks(5).collect();
            let by_frame = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &sreq,
                200,
                outbound.stream_head(),
                &slices,
            );
            let by_5 = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &sreq,
                200,
                outbound.stream_head(),
                &split5,
            );
            assert_eq!(
                by_frame, by_5,
                "{pair}: tool-only 5-byte split diverged from frame-by-frame"
            );
            assert!(by_frame.done && by_frame.fault.is_none());
            assert_eq!(by_frame.tokens_in, 15, "{pair}: stream tool-only tokens_in");
            assert_eq!(
                by_frame.tokens_out, 8,
                "{pair}: stream tool-only tokens_out"
            );
            assert_valid_stream_wire(inbound, &by_frame.answered, &pair);
            let out_lossy = String::from_utf8_lossy(&by_frame.answered);
            assert!(
                out_lossy.contains("get_weather") && out_lossy.contains("Paris"),
                "{pair}: stream tool-only dropped tool call: {out_lossy}"
            );
        }
    }
}

fn max_tokens_response(d: Dialect) -> Vec<u8> {
    match d {
        Dialect::OpenAi => br#"{"id":"chatcmpl-mt","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"cut off"},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":128,"total_tokens":138}}"#.to_vec(),
        Dialect::Responses => br#"{"id":"resp_mt","object":"response","created_at":1752000000,"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"model":"gpt-4.1","output":[{"id":"msg_mt","type":"message","role":"assistant","status":"incomplete","content":[{"type":"output_text","text":"cut off","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":128,"total_tokens":138}}"#.to_vec(),
        Dialect::Anthropic => br#"{"id":"msg_01MTAAAAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"text","text":"cut off"}],"stop_reason":"max_tokens","stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":128}}"#.to_vec(),
        Dialect::Gemini => br#"{"responseId":"gem_mt","candidates":[{"content":{"role":"model","parts":[{"text":"cut off"}]},"finishReason":"MAX_TOKENS","index":0}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":128,"totalTokenCount":138}}"#.to_vec(),
        Dialect::Bedrock => br#"{"output":{"message":{"role":"assistant","content":[{"text":"cut off"}]}},"stopReason":"max_tokens","usage":{"inputTokens":10,"outputTokens":128,"totalTokens":138},"metrics":{"latencyMs":12}}"#.to_vec(),
        Dialect::Cohere => br#"{"id":"coh-mt","finish_reason":"MAX_TOKENS","message":{"role":"assistant","content":[{"type":"text","text":"cut off"}]},"usage":{"billed_units":{"input_tokens":10,"output_tokens":128},"tokens":{"input_tokens":10,"output_tokens":128}}}"#.to_vec(),
    }
}

#[test]
fn matrix_36_stop_reason_max_tokens_mapping() {
    let shaping = shaping();
    for inbound in ALL_DIALECTS {
        let expected_token = match inbound {
            Dialect::OpenAi => "\"length\"",
            Dialect::Responses => "\"max_output_tokens\"",
            Dialect::Anthropic | Dialect::Bedrock => "\"max_tokens\"",
            Dialect::Gemini | Dialect::Cohere => "\"MAX_TOKENS\"",
        };
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = plain_request(inbound, outbound.pool(), false);
            let resp = max_tokens_response(outbound);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[&resp],
            );
            assert!(res.done && res.fault.is_none(), "{pair}: failed");
            assert_eq!(res.tokens_in, 10, "{pair}: tokens_in");
            assert_eq!(res.tokens_out, 128, "{pair}: tokens_out");
            let ans = String::from_utf8_lossy(&res.answered);
            assert!(
                ans.contains(expected_token),
                "{pair}: expected max-tokens stop token {expected_token} in {ans}"
            );
        }
    }
}

#[test]
fn matrix_36_cached_token_usage_accounting() {
    let shaping = shaping();
    // Each outbound reports 20 total prompt tokens of which 12 are cache reads (8 uncached input)
    // and 6 output tokens, respecting each protocol's inclusive vs exclusive prompt semantics.
    let cached_responses: [(Dialect, &[u8]); 5] = [
        (
            Dialect::OpenAi,
            br#"{"id":"chatcmpl-c","object":"chat.completion","created":1752000000,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"cached"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":6,"total_tokens":26,"prompt_tokens_details":{"cached_tokens":12}}}"#,
        ),
        (
            Dialect::Responses,
            br#"{"id":"resp_c","object":"response","created_at":1752000000,"status":"completed","model":"gpt-4.1","output":[{"id":"msg_c","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"cached","annotations":[]}]}],"usage":{"input_tokens":20,"input_tokens_details":{"cached_tokens":12},"output_tokens":6,"total_tokens":26}}"#,
        ),
        (
            Dialect::Anthropic,
            br#"{"id":"msg_01CAAAAAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"text","text":"cached"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":8,"cache_read_input_tokens":12,"cache_creation_input_tokens":5,"output_tokens":6}}"#,
        ),
        (
            Dialect::Gemini,
            br#"{"responseId":"gem_c","candidates":[{"content":{"role":"model","parts":[{"text":"cached"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":20,"cachedContentTokenCount":12,"candidatesTokenCount":6,"totalTokenCount":26}}"#,
        ),
        (
            Dialect::Bedrock,
            br#"{"output":{"message":{"role":"assistant","content":[{"text":"cached"}]}},"stopReason":"end_turn","usage":{"inputTokens":8,"cacheReadInputTokens":12,"cacheWriteInputTokens":5,"outputTokens":6,"totalTokens":26},"metrics":{"latencyMs":12}}"#,
        ),
    ];

    for inbound in ALL_DIALECTS {
        for (outbound, resp) in cached_responses {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let req = plain_request(inbound, outbound.pool(), false);
            let res = run_exchange(
                &shaping,
                (inbound, outbound),
                false,
                &req,
                200,
                JSON_HEAD,
                &[resp],
            );
            assert!(res.done && res.fault.is_none(), "{pair}: failed");
            assert_eq!(res.tokens_in, 8, "{pair}: uncached input tokens");
            assert_eq!(res.tokens_out, 6, "{pair}: output tokens");
            assert_eq!(res.cache_read, 12, "{pair}: cache_read tokens");
            if matches!(outbound, Dialect::Anthropic | Dialect::Bedrock) {
                assert_eq!(res.cache_write, 5, "{pair}: cache_write tokens");
            }
        }
    }
}

#[test]
fn matrix_36_one_byte_adversarial_split_and_stream_options_injection() {
    let shaping = shaping();

    // 1. Feed every single byte individually across all 36 pairs on tool-only streams.
    for inbound in ALL_DIALECTS {
        for outbound in ALL_DIALECTS {
            let pair = format!("{}->{}", inbound.name(), outbound.name());
            let sreq = plain_request(inbound, outbound.pool(), true);
            let frames = tool_only_stream_frames(outbound);
            let frame_slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
            let mut whole = Vec::new();
            for f in &frames {
                whole.extend_from_slice(f);
            }
            let one_byte: Vec<&[u8]> = whole.chunks(1).collect();

            let by_frame = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &sreq,
                200,
                outbound.stream_head(),
                &frame_slices,
            );
            let by_1b = run_exchange(
                &shaping,
                (inbound, outbound),
                true,
                &sreq,
                200,
                outbound.stream_head(),
                &one_byte,
            );
            assert_eq!(
                by_frame, by_1b,
                "{pair}: 1-byte streaming split diverged from frame-by-frame"
            );
        }
    }

    // 2. OpenAI Chat inbound without stream_options: same-dialect relay injects
    //    `stream_options.include_usage: true` upstream and strips the usage-only chunk from caller.
    let oai_no_opts =
        br#"{"model":"pool-openai","messages":[{"role":"user","content":"hi"}],"stream":true}"#;
    let frames = tool_only_stream_frames(Dialect::OpenAi);
    let slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
    let res = run_exchange(
        &shaping,
        (Dialect::OpenAi, Dialect::OpenAi),
        true,
        oai_no_opts,
        200,
        SSE_HEAD,
        &slices,
    );
    assert!(res.done && res.fault.is_none());
    let sent_str = String::from_utf8_lossy(&res.sent_body);
    assert!(
        sent_str.contains("include_usage"),
        "OpenAI same-dialect relay must inject stream_options.include_usage: {sent_str}"
    );
    assert_eq!(res.tokens_in, 15, "injected usage must still be billed");
    assert_eq!(res.tokens_out, 8, "injected usage must still be billed");
    let ans_str = String::from_utf8_lossy(&res.answered);
    assert!(
        !ans_str.contains("\"prompt_tokens\""),
        "injected usage-only chunk must be stripped when caller did not opt in: {ans_str}"
    );
}

#[test]
fn matrix_36_json_edge_cases_escaped_keys_duplicates_and_depth_129() {
    let shaping = shaping();

    // 1. Depth-129 request body must be declined with 400 on every inbound dialect.
    let mut deep_129 = String::from(r#"{"model":"pool-openai","x":"#);
    for _ in 0..128 {
        deep_129.push('[');
    }
    deep_129.push('0');
    for _ in 0..128 {
        deep_129.push(']');
    }
    deep_129.push('}');
    for inbound in ALL_DIALECTS {
        let path = inbound.path(inbound.pool(), false);
        let err = arrive("POST", &path, JSON_HEAD, deep_129.as_bytes(), &shaping)
            .expect_err("depth 129 must be refused");
        assert_eq!(err.status, 400, "{}: depth 129 status", inbound.name());
    }

    // 2. Escaped top-level key (`\u006dodel`) resolves model cleanly and translates to all 6 targets.
    for outbound in ALL_DIALECTS {
        let pair = format!("openai->{}[escaped model key]", outbound.name());
        let pool = outbound.pool();
        let escaped_oai =
            format!(r#"{{"\u006dodel":"{pool}","messages":[{{"role":"user","content":"hi"}}]}}"#);
        let resp = plain_response(outbound);
        let res = run_exchange(
            &shaping,
            (Dialect::OpenAi, outbound),
            false,
            escaped_oai.as_bytes(),
            200,
            JSON_HEAD,
            &[&resp],
        );
        assert!(
            res.done && res.status == 200 && res.fault.is_none(),
            "{pair}: exchange failed"
        );

        let raw = String::from_utf8_lossy(&res.sent_body);
        assert!(
            !raw.contains(pool) && !res.sent_path.contains(pool),
            "{pair}: the caller's pool name reached the upstream: {} {raw}",
            res.sent_path
        );
        let escaped_keys = raw.matches(r#""\u006dodel""#).count();
        if outbound != Dialect::OpenAi {
            // The same-dialect relay replaces only the value and keeps the caller's key spelling.
            assert_eq!(escaped_keys, 0, "{pair}: escaped key survived: {raw}");
        }
        let model_keys = raw.matches(r#""model""#).count() + escaped_keys;
        let sent = plain_json(&res.sent_body);
        match outbound {
            Dialect::OpenAi | Dialect::Responses | Dialect::Anthropic | Dialect::Cohere => {
                assert_eq!(
                    sent.get("model").and_then(serde_json::Value::as_str),
                    Some(outbound.member()),
                    "{pair}: upstream model"
                );
                assert_eq!(model_keys, 1, "{pair}: exactly one model member: {raw}");
            }
            Dialect::Gemini => {
                assert!(
                    res.sent_path.contains(outbound.member()),
                    "{pair}: upstream path must name the model: {}",
                    res.sent_path
                );
                if let Some(model) = sent.get("model").and_then(serde_json::Value::as_str) {
                    assert_eq!(model, outbound.member(), "{pair}: upstream model");
                }
            }
            Dialect::Bedrock => {
                assert!(
                    res.sent_path.contains(outbound.member()),
                    "{pair}: upstream path must name the model: {}",
                    res.sent_path
                );
                assert_eq!(model_keys, 0, "{pair}: model belongs in the path: {raw}");
            }
        }
    }

    // 3. Governed-key duplicate shadow on same-dialect OpenAI relay must be refused cleanly.
    let shadowed = br#"{"model":"pool-openai","stream":true,"messages":[{"role":"user","content":"hi"}],"stream":false}"#;
    let arrived = arrive(
        "POST",
        "/v1/chat/completions",
        JSON_HEAD,
        shadowed,
        &shaping,
    )
    .expect("arrival accepts syntactically valid JSON");
    let built = build(HOST, &arrived, JSON_HEAD, &shaping, "pool-openai", "gpt-4o");
    assert!(
        built.is_err(),
        "shadowed governed key `stream` must be refused on same-dialect relay"
    );
}

/// Build a raw AWS EventStream exception frame with arbitrary payload bytes (for testing modeled
/// non-object payloads like `null`/`[]` and unknown exceptions with non-JSON payloads).
fn raw_eventstream_exception(exception_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, val) in [
        (":exception-type", exception_type),
        (":content-type", "application/json"),
        (":message-type", "exception"),
    ] {
        headers.push(u8::try_from(name.len()).expect("header name len"));
        headers.extend_from_slice(name.as_bytes());
        headers.push(7); // string header type
        headers.extend_from_slice(&u16::try_from(val.len()).expect("val len").to_be_bytes());
        headers.extend_from_slice(val.as_bytes());
    }
    let headers_len = u32::try_from(headers.len()).expect("headers len");
    let total_len = 12u32 + headers_len + u32::try_from(payload.len()).expect("payload len") + 4;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_be_bytes());
    out.extend_from_slice(&headers_len.to_be_bytes());
    let prelude_crc = crc32fast::hash(&out[..8]);
    out.extend_from_slice(&prelude_crc.to_be_bytes());
    out.extend_from_slice(&headers);
    out.extend_from_slice(payload);
    let msg_crc = crc32fast::hash(&out);
    out.extend_from_slice(&msg_crc.to_be_bytes());
    out
}

#[test]
fn matrix_caller_dialects_12_pairs_streaming_with_adversarial_splits() {
    let shaping = shaping();
    let agui_body = include_bytes!("../codec/ag_ui/run.json");
    let ui_body = include_bytes!("../codec/ui_message_stream/chat.json");

    for outbound in ALL_DIALECTS {
        let frames = rich_stream_frames(outbound);
        let frame_slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
        let mut whole = Vec::new();
        for f in &frames {
            whole.extend_from_slice(f);
        }
        let split7: Vec<&[u8]> = whole.chunks(7).collect();

        for (caller_name, path, body) in [
            (
                "ag-ui",
                format!("/v1/ag-ui/{}", outbound.pool()),
                agui_body.as_slice(),
            ),
            (
                "ui-message-stream",
                format!("/v1/ui-message-stream/{}", outbound.pool()),
                ui_body.as_slice(),
            ),
        ] {
            let pair = format!("{caller_name}->{}", outbound.name());
            let run = |chunks: &[&[u8]]| {
                let arrived = arrive("POST", &path, JSON_HEAD, body, &shaping)
                    .unwrap_or_else(|e| panic!("{pair}: arrive failed: {e:?}"));
                let _far = build(
                    HOST,
                    &arrived,
                    JSON_HEAD,
                    &shaping,
                    outbound.pool(),
                    outbound.member(),
                )
                .unwrap_or_else(|e| panic!("{pair}: build failed: {e:?}"));
                let lane = shaping.lane(outbound.member()).expect("lane");
                let ctx = ReplyCtx {
                    arrived: &arrived,
                    lane,
                    intent: intent_of(&arrived),
                    caller_owned: false,
                    translate_cap: TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                };
                let mut reply = Reply::new(HOST, &ctx, 200, outbound.stream_head());
                let mut out = Vec::new();
                let mut tokens = (0, 0);
                let mut done = false;
                for (i, ch) in chunks.iter().enumerate() {
                    let last = i + 1 == chunks.len();
                    let p = reply.feed(HOST, &ctx, ch, last, AT);
                    out.extend_from_slice(&p.bytes);
                    if p.done {
                        done = true;
                        assert!(p.fault.is_none(), "{pair}: unexpected fault {:?}", p.fault);
                        tokens = (p.units.tokens_in, p.units.tokens_out);
                    }
                }
                assert!(done, "{pair}: did not finish");
                (out, tokens)
            };

            let (by_frame, t1) = run(&frame_slices);
            let (by_7b, t2) = run(&split7);
            assert_eq!(by_frame, by_7b, "{pair}: 7-byte split diverged");
            assert_eq!(t1, (17, 9), "{pair}: billing tokens");
            assert_eq!(t1, t2);
            let wire = std::str::from_utf8(&by_frame).expect("caller SSE is UTF-8");
            assert!(
                wire.contains("get_weather"),
                "{pair}: caller stream dropped tool call: {wire}"
            );

            if caller_name == "ag-ui" {
                let input: agui_sdk::RunAgentInput =
                    serde_json::from_slice(agui_body).expect("ag-ui input");
                let mut verifier = agui_sdk::pipeline::verify::ProducerVerifier::for_input(&input);
                for line in wire.lines().filter_map(|l| l.strip_prefix("data: ")) {
                    let ev: agui_sdk::Event = serde_json::from_str(line)
                        .unwrap_or_else(|e| panic!("{pair}: invalid AG-UI event {line}: {e}"));
                    verifier.check(&ev).unwrap_or_else(|e| {
                        panic!("{pair}: ProducerVerifier rejected {line}: {e:?}")
                    });
                }
            } else {
                assert!(
                    wire.ends_with("data: [DONE]\n\n"),
                    "{pair}: ui-message-stream must end with [DONE]"
                );
            }
        }
    }
}

#[test]
fn matrix_subtle_protocol_quirks_accounting_and_eventstream_dispatch() {
    let shaping = shaping();

    // 1. Anthropic buffered cross-dialect crossing uses LastWins for duplicate usage ((2,1)->(9,9)).
    let ant_dup = br#"{"id":"msg_01DUPAAAAAAAAAAAAAAAAAAAAA","type":"message","role":"assistant","model":"claude-sonnet","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":2,"output_tokens":1},"usage":{"input_tokens":9,"output_tokens":9}}"#;
    let req = plain_request(Dialect::OpenAi, Dialect::Anthropic.pool(), false);
    let res = run_exchange(
        &shaping,
        (Dialect::OpenAi, Dialect::Anthropic),
        false,
        &req,
        200,
        JSON_HEAD,
        &[ant_dup],
    );
    assert!(res.done && res.status == 200 && res.fault.is_none());
    assert_eq!(
        (res.tokens_in, res.tokens_out),
        (9, 9),
        "Anthropic buffered crossing must settle LastWins (9, 9)"
    );

    // 2. Bedrock modeled exception with valid non-object JSON (`null`) emits no IR error and
    //    preserves subsequent billable metadata (5, 2); unknown exception with non-JSON payload is
    //    skipped BEFORE JSON validation without aborting billing!
    for (label, extra_frame) in [
        (
            "modeled null",
            raw_eventstream_exception("validationException", b"null"),
        ),
        (
            "unknown non-json",
            raw_eventstream_exception("internalFailure", b"not JSON"),
        ),
    ] {
        let frames = [
            encode_frame("messageStart", br#"{"role":"assistant"}"#),
            encode_frame(
                "contentBlockDelta",
                br#"{"contentBlockIndex":0,"delta":{"text":"ok"}}"#,
            ),
            extra_frame,
            encode_frame("contentBlockStop", br#"{"contentBlockIndex":0}"#),
            encode_frame("messageStop", br#"{"stopReason":"end_turn"}"#),
            encode_frame(
                "metadata",
                br#"{"usage":{"inputTokens":5,"outputTokens":2,"totalTokens":7}}"#,
            ),
        ];
        let slices: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
        for inbound in [Dialect::Bedrock, Dialect::OpenAi] {
            let sreq = plain_request(inbound, Dialect::Bedrock.pool(), true);
            let res = run_exchange(
                &shaping,
                (inbound, Dialect::Bedrock),
                true,
                &sreq,
                200,
                EVENTSTREAM_HEAD,
                &slices,
            );
            assert!(
                res.done && res.fault.is_none(),
                "bedrock {label} -> {} should complete without fault, got {:?}",
                inbound.name(),
                res.fault
            );
            assert_eq!(
                (res.tokens_in, res.tokens_out),
                (5, 2),
                "bedrock {label} -> {} must preserve billable metadata",
                inbound.name()
            );
        }
    }

    // 3. Cohere finish_reason:"ERROR" seals settled billing usage at the first message-end (7,3);
    // trailing post-terminal message-end frames must not overwrite settled usage.
    let coh_drain = [
        b"event: message-start\ndata: {\"type\":\"message-start\",\"id\":\"coh-d\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[]}}}\n\n".as_slice(),
        b"event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"ERROR\",\"usage\":{\"billed_units\":{\"input_tokens\":7,\"output_tokens\":3}}}}\n\n".as_slice(),
        b"event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"ERROR\",\"usage\":{\"billed_units\":{\"input_tokens\":7,\"output_tokens\":5}}}}\n\n".as_slice(),
    ];
    for inbound in [Dialect::Cohere, Dialect::OpenAi] {
        let sreq = plain_request(inbound, Dialect::Cohere.pool(), true);
        let res = run_exchange(
            &shaping,
            (inbound, Dialect::Cohere),
            true,
            &sreq,
            200,
            SSE_HEAD,
            &coh_drain,
        );
        assert!(res.done && res.fault.is_some());
        assert_eq!(
            (res.tokens_in, res.tokens_out),
            (7, 3),
            "Cohere ERROR terminal -> {} must seal settled message-end counts against post-terminal mutation",
            inbound.name()
        );
    }

    // 4. Responses single `"response"` with harmless duplicate `metadata` still bills (7, 3).
    let resp_dup_meta = [
        b"event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_dm\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"in_progress\",\"model\":\"gpt-4.1\",\"output\":[]}}\n\n".as_slice(),
        b"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":1,\"response\":{\"id\":\"resp_dm\",\"object\":\"response\",\"created_at\":1752000000,\"status\":\"completed\",\"model\":\"gpt-4.1\",\"metadata\":{\"a\":1,\"a\":2},\"output\":[{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\",\"annotations\":[]}]}],\"usage\":{\"input_tokens\":7,\"output_tokens\":3,\"total_tokens\":10}}}\n\n".as_slice(),
    ];
    for inbound in [Dialect::Responses, Dialect::Anthropic] {
        let sreq = plain_request(inbound, Dialect::Responses.pool(), true);
        let res = run_exchange(
            &shaping,
            (inbound, Dialect::Responses),
            true,
            &sreq,
            200,
            SSE_HEAD,
            &resp_dup_meta,
        );
        assert!(res.done && res.fault.is_none());
        assert_eq!(
            (res.tokens_in, res.tokens_out),
            (7, 3),
            "Responses duplicate metadata -> {} must preserve (7, 3) billing",
            inbound.name()
        );
    }
}
