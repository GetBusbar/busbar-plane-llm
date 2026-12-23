// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plugin's wire, byte for byte: the golden transcript (`wire_golden.txt`) of every crossing core makes into this
//! image, and the image must answer exactly it. A changed byte fails here with the transcript.
//!
//! What is recorded (three instances: no settings, `{}`, and [`CONFIG`]):
//!
//! - **The dialect grid.** Seven dialects, each as an ingress (the caller's) and as an egress (the member's):
//!   openai chat, responses, anthropic, bedrock converse, bedrock invoke, gemini and cohere. Every ingress is
//!   recorded against the two egresses after it in that order and so every egress from the two ingresses before
//!   it (14 pairs, no same-dialect pair), each in four shapes: `plain`, `tool` (the caller declares a tool and the
//!   member calls it), `stream` (the caller streams; the member's native stream arrives in three pieces, the first
//!   one whole frame, the second cut seven bytes into the next frame) and `error` (the member's 400 in its own
//!   envelope). The bodies are the codec's golden corpora (`plane-models/src/codec/tests/proto`), model `m1`.
//! - **Features.** Citations (Cohere's, Gemini's grounding), logprobs, a Bedrock guardrail intervention, and
//!   reasoning both ways (an anthropic thinking ask, an openai reasoning effort; thinking, reasoning_content,
//!   reasoningContent and reasoning-token answers).
//! - **Operations.** Embeddings (openai, cohere), rerank, image generation, speech, a multipart transcription
//!   whose model the member rewrites, native Interactions (a create through its run, record and commit) and its
//!   recovery poll.
//! - **Core's walk.** The request flags RQ_AFFINITY, RQ_PROJECT and RQ_OUTPUT; a pool named by a caller; the admin
//!   pools view answered on core's P_SET; the webhook receiver, signed and unsigned (and switched off); a 429's
//!   Retry-After and the failover after it; a size refusal's W_NEEDS; a stream cut after its first bytes then
//!   exhausted; a refused request; a rewrite; probes; rendered refusals and catalog.

mod golden;

use busbar_plugin_sdk::fail::refused;
use busbar_plugin_sdk::plane::{
    self as wire, tag as ptag, CommittedRec, LookupHit, MemberSetAns, RefusalRec, WorkAns,
    FROM_CORE, FROM_UPSTREAM, P_BODY, P_COMMITTED, P_END, P_ERROR, P_EXHAUSTED, P_HEAD, P_LOOKUP,
    P_SET, P_WORK,
};
use busbar_plugin_sdk::records::{tag, Reply, U32Rec, Writer};
use golden::{Member, Op, Request};

const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";
const EVENTSTREAM: &str = "application/vnd.amazon.eventstream";

/// The third instance's settings: two pools over three models, the webhook receiver switched on and one model
/// opted into native Interactions.
const CONFIG: &[u8] = br#"{"format":5,"models":{"m1":{"provider":"p1"},"m2":{"provider":"p1"},"gem":{"provider":"p2"}},"fast":{"members":["m1","m2"]},"smart":{"members":["m2"]},"webhooks":{"openai_responses":true},"interactions":{"models":{"gem":{"account_namespace":"acct","pricing_modes":["standard"]}}}}"#;

fn head(status: u32, content_type: &str, fields: &[(&str, &str)]) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        tag::H_STATUS,
        &U32Rec {
            value: status,
            _r: 0,
        },
    )
    .expect("status");
    r.put_pair(tag::PAIR, "content-type", content_type.as_bytes())
        .expect("pair");
    for (name, value) in fields {
        r.put_pair(tag::PAIR, name, value.as_bytes()).expect("pair");
    }
    r.as_bytes().to_vec()
}

fn refusal(status: u32, code: u32, text: &str) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod_tail(ptag::REFUSAL, &RefusalRec { status, code }, text.as_bytes())
        .expect("refusal");
    r.as_bytes().to_vec()
}

fn members(names: &[&str]) -> Vec<u8> {
    let mut r = Reply::new();
    for name in names {
        r.put_text(ptag::CAT_MEMBER, name).expect("member");
    }
    r.as_bytes().to_vec()
}

/// Core's WORK_ANS (P_WORK): done, in `state`, naming `reference` and, for a WORK_FIND, its `target`.
fn work_ans(state: u32, reference: &str, target: Option<&str>) -> Vec<u8> {
    let mut nested = Reply::new();
    nested.put_text(ptag::WK_REF, reference).expect("ref");
    if let Some(target) = target {
        nested.put_text(ptag::WK_TARGET, target).expect("target");
    }
    let mut r = Reply::new();
    r.put_pod_tail(
        ptag::WORK_ANS,
        &WorkAns {
            check: 1,
            status: 0,
            state,
            _r: 0,
        },
        nested.as_bytes(),
    )
    .expect("work");
    r.as_bytes().to_vec()
}

/// Core's one LOOKUP_HIT (P_LOOKUP) of the first lookup: `key` holds `value`.
fn lookup_hit(key: &str, value: &str) -> Vec<u8> {
    let mut tail = key.as_bytes().to_vec();
    tail.extend_from_slice(value.as_bytes());
    let mut r = Reply::new();
    r.put_pod_tail(
        ptag::LOOKUP_HIT,
        &LookupHit {
            lookup: 0,
            key_len: u32::try_from(key.len()).expect("a short key"),
        },
        &tail,
    )
    .expect("hit");
    r.as_bytes().to_vec()
}

/// Core's COMMITTED (P_COMMITTED): the commit `check` applied.
fn committed(check: u32) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        ptag::COMMITTED,
        &CommittedRec {
            check,
            outcome: busbar_plugin_sdk::records::commit::APPLIED,
            failed: 0,
            status: 0,
        },
    )
    .expect("committed");
    r.as_bytes().to_vec()
}

/// Core's MEMBER_SET_HEALTH_ANS records (P_SET), in intent order: (check, status, usable, inflight, trips).
fn set_health(answers: &[(u32, u32, u32, u64, u64)]) -> Vec<u8> {
    let mut r = Reply::new();
    for &(check, status, usable, inflight, trip_count) in answers {
        r.put_pod(
            ptag::MEMBER_SET_HEALTH_ANS,
            &MemberSetAns {
                check,
                status,
                usable,
                _r: 0,
                inflight,
                trip_count,
            },
        )
        .expect("set health");
    }
    r.as_bytes().to_vec()
}

/// One SSE frame.
fn sse(event: Option<&str>, data: &str) -> Vec<u8> {
    match event {
        Some(event) => format!("event: {event}\ndata: {data}\n\n").into_bytes(),
        None => format!("data: {data}\n\n").into_bytes(),
    }
}

/// CRC-32/ISO-HDLC, the event stream's checksum.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xEDB8_8320
            };
        }
    }
    !crc
}

/// One AWS event-stream frame of `event` carrying the JSON `payload`.
fn es_frame(event: &str, payload: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [
        (":event-type", event),
        (":content-type", JSON),
        (":message-type", "event"),
    ] {
        headers.push(u8::try_from(name.len()).expect("a short name"));
        headers.extend_from_slice(name.as_bytes());
        headers.push(7);
        headers.extend_from_slice(
            &u16::try_from(value.len())
                .expect("a short value")
                .to_be_bytes(),
        );
        headers.extend_from_slice(value.as_bytes());
    }
    let total = 12 + headers.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&u32::try_from(total).expect("a small frame").to_be_bytes());
    frame.extend_from_slice(
        &u32::try_from(headers.len())
            .expect("small headers")
            .to_be_bytes(),
    );
    let prelude = crc32(&frame);
    frame.extend_from_slice(&prelude.to_be_bytes());
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload.as_bytes());
    let message = crc32(&frame);
    frame.extend_from_slice(&message.to_be_bytes());
    frame
}

/// One InvokeModelWithResponseStream `chunk` frame carrying an anthropic stream event.
fn invoke_chunk(event: &str) -> Vec<u8> {
    let payload = format!(
        r#"{{"bytes":"{}"}}"#,
        busbar_plugin_sdk::media::base64_encode(event.as_bytes())
    );
    es_frame("chunk", &payload)
}

const ANTHROPIC_EVENTS: [(&str, &str); 6] = [
    (
        "message_start",
        r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m1","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":12,"output_tokens":1}}}"#,
    ),
    (
        "content_block_start",
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
    ),
    (
        "content_block_delta",
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello there!"}}"#,
    ),
    (
        "content_block_stop",
        r#"{"type":"content_block_stop","index":0}"#,
    ),
    (
        "message_delta",
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":4}}"#,
    ),
    ("message_stop", r#"{"type":"message_stop"}"#),
];

fn openai_frames() -> Vec<Vec<u8>> {
    vec![
        sse(
            None,
            r#"{"id":"chatcmpl-abc123","object":"chat.completion.chunk","created":1752000000,"model":"m1","choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"finish_reason":null}]}"#,
        ),
        sse(
            None,
            r#"{"id":"chatcmpl-abc123","object":"chat.completion.chunk","created":1752000000,"model":"m1","choices":[{"index":0,"delta":{"content":" there!"},"finish_reason":null}]}"#,
        ),
        sse(
            None,
            r#"{"id":"chatcmpl-abc123","object":"chat.completion.chunk","created":1752000000,"model":"m1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ),
        sse(
            None,
            r#"{"id":"chatcmpl-abc123","object":"chat.completion.chunk","created":1752000000,"model":"m1","choices":[],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
        ),
        b"data: [DONE]\n\n".to_vec(),
    ]
}

fn responses_frames() -> Vec<Vec<u8>> {
    let item = r#"{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello there!","annotations":[]}]}"#;
    vec![
        sse(
            Some("response.created"),
            r#"{"type":"response.created","sequence_number":0,"response":{"id":"resp_1","object":"response","created_at":1752000000,"model":"m1","status":"in_progress","error":null,"output":[],"usage":null}}"#,
        ),
        sse(
            Some("response.output_item.added"),
            r#"{"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":{"type":"message","id":"msg_1","role":"assistant","status":"in_progress","content":[]}}"#,
        ),
        sse(
            Some("response.output_text.delta"),
            r#"{"type":"response.output_text.delta","sequence_number":2,"output_index":0,"content_index":0,"item_id":"msg_1","delta":"Hello there!"}"#,
        ),
        sse(
            Some("response.output_item.done"),
            &format!(
                r#"{{"type":"response.output_item.done","sequence_number":3,"output_index":0,"item":{item}}}"#
            ),
        ),
        sse(
            Some("response.completed"),
            &format!(
                r#"{{"type":"response.completed","sequence_number":4,"response":{{"id":"resp_1","object":"response","created_at":1752000000,"model":"m1","status":"completed","error":null,"output":[{item}],"usage":{{"input_tokens":12,"input_tokens_details":{{"cached_tokens":0}},"output_tokens":4,"output_tokens_details":{{"reasoning_tokens":0}},"total_tokens":16}}}}}}"#
            ),
        ),
    ]
}

fn anthropic_frames() -> Vec<Vec<u8>> {
    ANTHROPIC_EVENTS
        .iter()
        .map(|(event, data)| sse(Some(event), data))
        .collect()
}

fn bedrock_frames() -> Vec<Vec<u8>> {
    vec![
        es_frame("messageStart", r#"{"role":"assistant"}"#),
        es_frame(
            "contentBlockDelta",
            r#"{"delta":{"text":"Hello there!"},"contentBlockIndex":0}"#,
        ),
        es_frame("contentBlockStop", r#"{"contentBlockIndex":0}"#),
        es_frame("messageStop", r#"{"stopReason":"end_turn"}"#),
        es_frame(
            "metadata",
            r#"{"usage":{"inputTokens":12,"outputTokens":4,"totalTokens":16},"metrics":{"latencyMs":12}}"#,
        ),
    ]
}

fn invoke_frames() -> Vec<Vec<u8>> {
    ANTHROPIC_EVENTS
        .iter()
        .map(|(_, data)| invoke_chunk(data))
        .collect()
}

fn gemini_frames() -> Vec<Vec<u8>> {
    vec![
        sse(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Hello"}]},"index":0}],"modelVersion":"m1"}"#,
        ),
        sse(
            None,
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":" there!"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":4,"totalTokenCount":16},"modelVersion":"m1"}"#,
        ),
    ]
}

fn cohere_frames() -> Vec<Vec<u8>> {
    vec![
        sse(
            Some("message-start"),
            r#"{"id":"c1","type":"message-start","delta":{"message":{"role":"assistant","content":[]}}}"#,
        ),
        sse(
            Some("content-start"),
            r#"{"type":"content-start","index":0,"delta":{"message":{"content":{"type":"text","text":""}}}}"#,
        ),
        sse(
            Some("content-delta"),
            r#"{"type":"content-delta","index":0,"delta":{"message":{"content":{"text":"Hello there!"}}}}"#,
        ),
        sse(Some("content-end"), r#"{"type":"content-end","index":0}"#),
        sse(
            Some("message-end"),
            r#"{"type":"message-end","delta":{"finish_reason":"COMPLETE","usage":{"billed_units":{"input_tokens":12,"output_tokens":4},"tokens":{"input_tokens":12,"output_tokens":4}}}}"#,
        ),
    ]
}

/// One dialect: how a caller speaks it (its routes and request bodies) and how a member answers in it.
struct Dialect {
    name: &'static str,
    route: u32,
    path: &'static str,
    stream_route: u32,
    stream_path: &'static str,
    stream_query: &'static str,
    plain: &'static str,
    tools: &'static str,
    stream: &'static str,
    protocol: &'static str,
    upstream: &'static str,
    reply: &'static str,
    tool_reply: &'static str,
    error: &'static str,
    error_fields: &'static [(&'static str, &'static str)],
    stream_type: &'static str,
    frames: fn() -> Vec<Vec<u8>>,
}

const OPENAI_ERROR: &str =
    r#"{"error":{"message":"bad things","type":"invalid_request_error","param":null,"code":null}}"#;
const BEDROCK_ERROR: &str = r#"{"message":"bad things"}"#;
const BEDROCK_ERROR_FIELDS: &[(&str, &str)] = &[("x-amzn-errortype", "ValidationException")];
const ANTHROPIC_PLAIN_REPLY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Hello there!"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":7,"cache_read_input_tokens":3,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":3}}}"#;
const ANTHROPIC_TOOL_REPLY: &str = r#"{"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Checking."},{"type":"tool_use","id":"toolu_01AAA","name":"get_weather","input":{"city":"Paris"}}],"stop_reason":"tool_use","usage":{"input_tokens":50,"output_tokens":20}}"#;

/// The grid's dialects, in ring order: each ingress meets the next two as egresses.
static DIALECTS: [Dialect; 7] = [
    Dialect {
        name: "openai",
        route: 2,
        path: "/v1/chat/completions",
        stream_route: 2,
        stream_path: "/v1/chat/completions",
        stream_query: "",
        plain: r#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}]}"#,
        tools: r#"{"model":"m1","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"Weather in Paris?"}],"temperature":0.5,"top_p":0.9,"max_tokens":128,"stop":["END"],"tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"strict":true}}],"tool_choice":"auto"}"#,
        stream: r#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}],"stream":true}"#,
        protocol: "openai",
        upstream: "o",
        reply: r#"{"id":"chatcmpl-abc123","object":"chat.completion","created":1752000000,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":"Hello there!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
        tool_reply: r#"{"id":"chatcmpl-def456","object":"chat.completion","created":1752000001,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_XYZ","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":50,"completion_tokens":20,"total_tokens":70}}"#,
        error: OPENAI_ERROR,
        error_fields: &[],
        stream_type: SSE,
        frames: openai_frames,
    },
    Dialect {
        name: "responses",
        route: 3,
        path: "/v1/responses",
        stream_route: 3,
        stream_path: "/v1/responses",
        stream_query: "",
        plain: r#"{"model":"m1","input":"Hello, world"}"#,
        tools: r#"{"model":"m1","input":[{"role":"user","content":[{"type":"input_text","text":"Weather in Paris?"}]}],"tools":[{"type":"function","name":"get_weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}},"strict":true}]}"#,
        stream: r#"{"model":"m1","input":"Hello, world","stream":true}"#,
        protocol: "responses",
        upstream: "r",
        reply: r#"{"id":"resp_1","object":"response","created_at":1752000000,"model":"gpt-4.1","status":"completed","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello there!","annotations":[]}]}],"usage":{"input_tokens":12,"output_tokens":4,"total_tokens":16}}"#,
        tool_reply: r#"{"id":"resp_3","object":"response","created_at":1752000002,"model":"gpt-4.1","status":"completed","output":[{"type":"function_call","id":"fc_1","call_id":"call_XYZ","name":"get_weather","arguments":"{\"city\":\"Paris\"}"}],"usage":{"input_tokens":50,"output_tokens":20,"total_tokens":70}}"#,
        error: OPENAI_ERROR,
        error_fields: &[],
        stream_type: SSE,
        frames: responses_frames,
    },
    Dialect {
        name: "anthropic",
        route: 1,
        path: "/v1/messages",
        stream_route: 1,
        stream_path: "/v1/messages",
        stream_query: "",
        plain: r#"{"model":"m1","max_tokens":256,"messages":[{"role":"user","content":"Hello, world"}]}"#,
        tools: r#"{"model":"m1","max_tokens":2048,"tools":[{"name":"get_weather","description":"Get weather","input_schema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"cache_control":{"type":"ephemeral"}}],"tool_choice":{"type":"tool","name":"get_weather","disable_parallel_tool_use":true},"messages":[{"role":"user","content":"Weather in Paris?"}]}"#,
        stream: r#"{"model":"m1","max_tokens":256,"stream":true,"messages":[{"role":"user","content":"Hello, world"}]}"#,
        protocol: "anthropic",
        upstream: "a",
        reply: ANTHROPIC_PLAIN_REPLY,
        tool_reply: ANTHROPIC_TOOL_REPLY,
        error: r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad things"}}"#,
        error_fields: &[],
        stream_type: SSE,
        frames: anthropic_frames,
    },
    Dialect {
        name: "bedrock",
        route: 28,
        path: "/model/m1/converse",
        stream_route: 29,
        stream_path: "/model/m1/converse-stream",
        stream_query: "",
        plain: r#"{"messages":[{"role":"user","content":[{"text":"Hello, world"}]}]}"#,
        tools: r#"{"system":[{"text":"be brief"}],"messages":[{"role":"user","content":[{"text":"Weather in Paris?"}]}],"inferenceConfig":{"maxTokens":128,"temperature":0.5,"topP":0.9,"stopSequences":["END"]},"toolConfig":{"tools":[{"toolSpec":{"name":"get_weather","description":"Get weather","inputSchema":{"json":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}}],"toolChoice":{"auto":{}}}}"#,
        stream: r#"{"messages":[{"role":"user","content":[{"text":"Hello, world"}]}]}"#,
        protocol: "bedrock",
        upstream: "b",
        reply: r#"{"output":{"message":{"role":"assistant","content":[{"text":"Hello there!"}]}},"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":5,"totalTokens":15}}"#,
        tool_reply: r#"{"output":{"message":{"role":"assistant","content":[{"text":"Let me check."},{"toolUse":{"toolUseId":"tu_1","name":"get_weather","input":{"city":"SF"}}}]}},"stopReason":"tool_use","usage":{"inputTokens":42,"outputTokens":15,"totalTokens":57}}"#,
        error: BEDROCK_ERROR,
        error_fields: BEDROCK_ERROR_FIELDS,
        stream_type: EVENTSTREAM,
        frames: bedrock_frames,
    },
    Dialect {
        name: "invoke",
        route: 7,
        path: "/model/m1/invoke",
        stream_route: 30,
        stream_path: "/model/m1/invoke-with-response-stream",
        stream_query: "",
        plain: r#"{"anthropic_version":"bedrock-2023-05-31","max_tokens":256,"messages":[{"role":"user","content":"Hello, world"}]}"#,
        tools: r#"{"anthropic_version":"bedrock-2023-05-31","max_tokens":2048,"tools":[{"name":"get_weather","description":"Get weather","input_schema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}],"tool_choice":{"type":"auto"},"messages":[{"role":"user","content":"Weather in Paris?"}]}"#,
        stream: r#"{"anthropic_version":"bedrock-2023-05-31","max_tokens":256,"messages":[{"role":"user","content":"Hello, world"}]}"#,
        protocol: "bedrock-invoke",
        upstream: "bi",
        reply: ANTHROPIC_PLAIN_REPLY,
        tool_reply: ANTHROPIC_TOOL_REPLY,
        error: BEDROCK_ERROR,
        error_fields: BEDROCK_ERROR_FIELDS,
        stream_type: EVENTSTREAM,
        frames: invoke_frames,
    },
    Dialect {
        name: "gemini",
        route: 5,
        path: "/v1beta/models/m1:generateContent",
        stream_route: 5,
        stream_path: "/v1beta/models/m1:streamGenerateContent",
        stream_query: "alt=sse",
        plain: r#"{"contents":[{"role":"user","parts":[{"text":"Hello, world"}]}]}"#,
        tools: r#"{"systemInstruction":{"parts":[{"text":"be brief"}]},"contents":[{"role":"user","parts":[{"text":"Weather in Paris?"}]}],"generationConfig":{"temperature":0.5,"topP":0.9,"maxOutputTokens":128,"stopSequences":["END"]},"tools":[{"functionDeclarations":[{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}}}]}]}"#,
        stream: r#"{"contents":[{"role":"user","parts":[{"text":"Hello, world"}]}]}"#,
        protocol: "gemini",
        upstream: "g",
        reply: r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Hello there!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":4,"totalTokenCount":16}}"#,
        tool_reply: r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"get_weather","args":{"city":"Paris"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":20,"totalTokenCount":70}}"#,
        error: r#"{"error":{"code":400,"message":"bad things","status":"INVALID_ARGUMENT"}}"#,
        error_fields: &[],
        stream_type: SSE,
        frames: gemini_frames,
    },
    Dialect {
        name: "cohere",
        route: 4,
        path: "/v2/chat",
        stream_route: 4,
        stream_path: "/v2/chat",
        stream_query: "",
        plain: r#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}]}"#,
        tools: r#"{"model":"m1","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"Weather in Paris?"}],"temperature":0.5,"p":0.9,"k":40,"max_tokens":128,"stop_sequences":["END"],"tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}],"tool_choice":"REQUIRED"}"#,
        stream: r#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}],"stream":true}"#,
        protocol: "cohere",
        upstream: "c",
        reply: r#"{"id":"c1","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"Hello there!"}]},"usage":{"tokens":{"input_tokens":10,"output_tokens":5},"billed_units":{"input_tokens":10,"output_tokens":5,"search_units":2}}}"#,
        tool_reply: r#"{"id":"c2","finish_reason":"TOOL_CALL","message":{"role":"assistant","content":[{"type":"text","text":"hello"},{"type":"tool_use","id":"t1","name":"get_weather","input":{"location":"SF"}}]},"usage":{"tokens":{"input_tokens":10,"output_tokens":5}}}"#,
        error: r#"{"message":"bad things"}"#,
        error_fields: &[],
        stream_type: SSE,
        frames: cohere_frames,
    },
];

/// A caller's POST of `body` on `route` at `path`, a credential holder's, as JSON.
fn post(route: u32, path: &str, body: &str) -> Request {
    Request {
        route,
        flags: 0,
        auth: wire::CALLER_HOLDER,
        method: "POST",
        path: path.to_owned(),
        query: String::new(),
        headers: vec![("content-type", JSON.as_bytes().to_vec())],
        body: body.as_bytes().to_vec(),
        work: String::new(),
    }
}

/// The member `upstream`, speaking `protocol`, sent model `m1`.
fn member(protocol: &'static str, upstream: &'static str) -> Member {
    Member {
        attempt: 1,
        protocol,
        member: "m1".to_owned(),
        upstream,
        provider: "{}",
        params: Vec::new(),
    }
}

impl Dialect {
    fn ask(&self, body: &str) -> Request {
        post(self.route, self.path, body)
    }

    fn ask_stream(&self) -> Request {
        Request {
            query: self.stream_query.to_owned(),
            ..post(self.stream_route, self.stream_path, self.stream)
        }
    }

    fn member(&self) -> Member {
        member(self.protocol, self.upstream)
    }
}

/// One whole exchange: the request, one attempt on `m`, the member's head and its body in `body` pieces (the last
/// one ends it), then `end`.
fn exchange(
    req: Request,
    m: Member,
    status: u32,
    content_type: &str,
    fields: &[(&str, &str)],
    body: &[Vec<u8>],
) -> Vec<Op> {
    let mut ops = vec![
        Op::Request(req),
        Op::Upstream(m),
        Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(status, content_type, fields)),
    ];
    ops.extend(far_body(body));
    ops.push(Op::End);
    ops
}

/// The member's body pieces, the last one ending it.
fn far_body(body: &[Vec<u8>]) -> Vec<Op> {
    let last = body.len().saturating_sub(1);
    body.iter()
        .enumerate()
        .map(|(n, piece)| {
            let flags = if n == last { P_BODY | P_END } else { P_BODY };
            Op::Piece(FROM_UPSTREAM, 0, flags, piece.clone())
        })
        .collect()
}

/// A whole JSON answer of 200 in one piece.
fn ok_json(req: Request, m: Member, reply: &str) -> Vec<Op> {
    exchange(req, m, 200, JSON, &[], &[reply.as_bytes().to_vec()])
}

/// A stream in three pieces: its first frame whole, then seven bytes of the next frame, then the rest.
fn split(frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let first = frames.first().cloned().unwrap_or_default();
    let rest = frames.get(1..).unwrap_or_default().concat();
    let cut = rest.len().min(7);
    vec![first, rest[..cut].to_vec(), rest[cut..].to_vec()]
}

/// The grid: every ingress against the two egresses after it in ring order, in all four shapes.
fn grid() -> Vec<(String, Vec<Op>)> {
    let mut out = Vec::new();
    for (i, ingress) in DIALECTS.iter().enumerate() {
        for step in 1..=2 {
            let egress = &DIALECTS[(i + step) % DIALECTS.len()];
            let pair = format!("{}_to_{}", ingress.name, egress.name);
            out.push((
                format!("{pair}.plain"),
                ok_json(ingress.ask(ingress.plain), egress.member(), egress.reply),
            ));
            out.push((
                format!("{pair}.tool"),
                ok_json(
                    ingress.ask(ingress.tools),
                    egress.member(),
                    egress.tool_reply,
                ),
            ));
            out.push((
                format!("{pair}.stream"),
                exchange(
                    ingress.ask_stream(),
                    egress.member(),
                    200,
                    egress.stream_type,
                    &[],
                    &split(&(egress.frames)()),
                ),
            ));
            out.push((
                format!("{pair}.error"),
                exchange(
                    ingress.ask(ingress.plain),
                    egress.member(),
                    400,
                    JSON,
                    egress.error_fields,
                    &[egress.error.as_bytes().to_vec()],
                ),
            ));
        }
    }
    out
}

const OPENAI: usize = 0;
const RESPONSES: usize = 1;
const ANTHROPIC: usize = 2;
const BEDROCK: usize = 3;
const GEMINI: usize = 5;
const COHERE: usize = 6;

/// A member with the route parameters `params`.
fn with_params(m: Member, params: &[(&'static str, &str)]) -> Member {
    Member {
        params: params
            .iter()
            .map(|(n, v)| (*n, v.as_bytes().to_vec()))
            .collect(),
        ..m
    }
}

/// Citations, logprobs, a guardrail intervention and reasoning.
fn features() -> Vec<(String, Vec<Op>)> {
    let d = &DIALECTS;
    let chat = || d[OPENAI].ask(d[OPENAI].plain);
    let messages = || d[ANTHROPIC].ask(d[ANTHROPIC].plain);
    let cohere_citations = r#"{"id":"c4","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"Paris is the capital."}],"citations":[{"start":0,"end":5,"text":"Paris","sources":[{"type":"document","id":"d1","document":{"title":"Atlas","url":"https://atlas"}}]}]}}"#;
    let gemini_grounding = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Paris is the capital."}]},"finishReason":"STOP","groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://atlas","title":"Atlas"}}],"groundingSupports":[{"segment":{"startIndex":0,"endIndex":5,"text":"Paris"},"groundingChunkIndices":[0]}]}}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":5,"thoughtsTokenCount":7,"totalTokenCount":21}}"#;
    let logprobs_ask = r#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}],"logprobs":true,"top_logprobs":1}"#;
    let openai_logprobs = r#"{"id":"chatcmpl-lp1","object":"chat.completion","created":1752000000,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"Hello","refusal":null},"logprobs":{"content":[{"token":"Hello","logprob":-0.25,"bytes":[72,101,108,108,111],"top_logprobs":[{"token":"Hello","logprob":-0.25,"bytes":[72,101,108,108,111]}]}],"refusal":null},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":1,"total_tokens":13}}"#;
    let gemini_logprobs = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Hello"}]},"finishReason":"STOP","avgLogprobs":-0.25,"logprobsResult":{"topCandidates":[{"candidates":[{"token":"Hello","logProbability":-0.25}]}],"chosenCandidates":[{"token":"Hello","logProbability":-0.25}]}}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":1,"totalTokenCount":13}}"#;
    let guardrail = r#"{"output":{"message":{"role":"assistant","content":[{"text":"Sorry, the model cannot answer this question."}]}},"stopReason":"guardrail_intervened","usage":{"inputTokens":10,"outputTokens":5,"totalTokens":15},"trace":{"guardrail":{"inputAssessment":{"g1":{"contentPolicy":{"filters":[{"type":"HATE","confidence":"HIGH","action":"BLOCKED","detected":true}]},"invocationMetrics":{"usage":{"contentPolicyUnits":1,"topicPolicyUnits":0}}}}}}}"#;
    let reasoning = &[("reasoning", "true")];
    let effort_ask = r#"{"model":"m1","messages":[{"role":"user","content":"What is 6 times 7?"}],"reasoning_effort":"low"}"#;
    let thinking_ask = r#"{"model":"m1","max_tokens":8192,"top_k":40,"thinking":{"type":"enabled","budget_tokens":2048},"metadata":{"user_id":"user-1234"},"messages":[{"role":"user","content":"Think hard about prime numbers."}]}"#;
    let anthropic_thinking = r#"{"id":"msg_3","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"thinking","thinking":"Let me think about this","signature":"sig-abc"},{"type":"text","text":"42"}],"stop_reason":"end_turn","usage":{"input_tokens":9,"output_tokens":33}}"#;
    let openai_reasoning = r#"{"id":"chatcmpl-jkl012","object":"chat.completion","created":1752000003,"model":"deepseek-r1","choices":[{"index":0,"message":{"role":"assistant","reasoning_content":"Let me think...","content":"42"},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":33,"total_tokens":42}}"#;
    let bedrock_reasoning = r#"{"output":{"message":{"role":"assistant","content":[{"reasoningContent":{"reasoningText":{"text":"Let me think about this","signature":"sig-abc"}}},{"text":"42"}]}},"stopReason":"max_tokens","usage":{"inputTokens":9,"outputTokens":33,"totalTokens":42}}"#;
    let responses_reasoning = r#"{"id":"resp_2","object":"response","created_at":1752000001,"model":"o3","status":"completed","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"42","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":20,"total_tokens":30,"output_tokens_details":{"reasoning_tokens":12}}}"#;
    vec![
        (
            "citations_cohere_to_openai".to_owned(),
            ok_json(chat(), d[COHERE].member(), cohere_citations),
        ),
        (
            "citations_cohere_to_anthropic".to_owned(),
            ok_json(messages(), d[COHERE].member(), cohere_citations),
        ),
        (
            "grounding_gemini_to_openai".to_owned(),
            ok_json(chat(), d[GEMINI].member(), gemini_grounding),
        ),
        (
            "grounding_gemini_to_anthropic".to_owned(),
            ok_json(messages(), d[GEMINI].member(), gemini_grounding),
        ),
        (
            "logprobs_openai_to_openai".to_owned(),
            ok_json(
                d[OPENAI].ask(logprobs_ask),
                d[OPENAI].member(),
                openai_logprobs,
            ),
        ),
        (
            "logprobs_openai_to_gemini".to_owned(),
            ok_json(
                d[OPENAI].ask(logprobs_ask),
                d[GEMINI].member(),
                gemini_logprobs,
            ),
        ),
        (
            "guardrail_bedrock_to_openai".to_owned(),
            ok_json(chat(), d[BEDROCK].member(), guardrail),
        ),
        (
            "guardrail_bedrock_to_bedrock".to_owned(),
            ok_json(
                d[BEDROCK].ask(d[BEDROCK].plain),
                d[BEDROCK].member(),
                guardrail,
            ),
        ),
        (
            "reasoning_effort_openai_to_anthropic".to_owned(),
            ok_json(
                d[OPENAI].ask(effort_ask),
                with_params(d[ANTHROPIC].member(), reasoning),
                anthropic_thinking,
            ),
        ),
        (
            "thinking_anthropic_to_openai".to_owned(),
            ok_json(
                d[ANTHROPIC].ask(thinking_ask),
                with_params(d[OPENAI].member(), reasoning),
                openai_reasoning,
            ),
        ),
        (
            "reasoning_bedrock_to_anthropic".to_owned(),
            ok_json(messages(), d[BEDROCK].member(), bedrock_reasoning),
        ),
        (
            "reasoning_responses_to_openai".to_owned(),
            ok_json(chat(), d[RESPONSES].member(), responses_reasoning),
        ),
    ]
}

/// The operations beside chat.
fn operations() -> Vec<(String, Vec<Op>)> {
    let d = &DIALECTS;
    let boundary = "golden-boundary";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"hello.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\x24\x00\x00\x00WAVEfmt \r\n--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n--{boundary}--\r\n"
    );
    let transcription = Request {
        headers: vec![(
            "content-type",
            format!("multipart/form-data; boundary={boundary}").into_bytes(),
        )],
        ..post(20, "/v1/audio/transcriptions", &multipart)
    };
    let whisper = Member {
        member: "whisper-1".to_owned(),
        ..d[OPENAI].member()
    };
    let speech = b"ID3\x04\x00\x00\x00\x00\x00\x00golden-mp3-frames".to_vec();
    vec![
        (
            "embeddings_openai".to_owned(),
            ok_json(
                post(
                    17,
                    "/v1/embeddings",
                    r#"{"model":"m1","input":"Hello, world"}"#,
                ),
                d[OPENAI].member(),
                r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.125,-0.5,0.25]}],"model":"m1","usage":{"prompt_tokens":3,"total_tokens":3}}"#,
            ),
        ),
        (
            "embeddings_cohere".to_owned(),
            ok_json(
                post(
                    23,
                    "/v2/embed",
                    r#"{"model":"m1","texts":["Hello, world"],"input_type":"search_document","embedding_types":["float"]}"#,
                ),
                d[COHERE].member(),
                r#"{"id":"e1","embeddings":{"float":[[0.125,-0.5,0.25]]},"texts":["Hello, world"],"meta":{"api_version":{"version":"2"},"billed_units":{"input_tokens":3}}}"#,
            ),
        ),
        (
            "rerank_cohere".to_owned(),
            ok_json(
                post(
                    24,
                    "/v2/rerank",
                    r#"{"model":"m1","query":"capital of France","documents":["Berlin is in Germany.","Paris is the capital of France."],"top_n":1}"#,
                ),
                d[COHERE].member(),
                r#"{"id":"rr1","results":[{"index":1,"relevance_score":0.98}],"meta":{"api_version":{"version":"2"},"billed_units":{"search_units":1}}}"#,
            ),
        ),
        (
            "image_openai".to_owned(),
            ok_json(
                post(
                    19,
                    "/v1/images/generations",
                    r#"{"model":"m1","prompt":"a lighthouse at dusk","n":1,"size":"256x256","response_format":"b64_json"}"#,
                ),
                d[OPENAI].member(),
                r#"{"created":1752000000,"data":[{"b64_json":"aGVsbG8="}],"usage":{"total_tokens":20,"input_tokens":10,"output_tokens":10,"input_tokens_details":{"text_tokens":10,"image_tokens":0}}}"#,
            ),
        ),
        (
            "speech_openai".to_owned(),
            exchange(
                post(
                    22,
                    "/v1/audio/speech",
                    r#"{"model":"m1","input":"Hello, world","voice":"alloy","response_format":"mp3"}"#,
                ),
                d[OPENAI].member(),
                200,
                "audio/mpeg",
                &[],
                &[speech],
            ),
        ),
        (
            "transcription_multipart_model_rewrite".to_owned(),
            ok_json(transcription, whisper, r#"{"text":"Hello, world"}"#),
        ),
    ]
}

/// Core's walk: the request flags, a Retry-After failover, a size refusal's need, a cut stream then exhausted.
fn walk() -> Vec<(String, Vec<Op>)> {
    let d = &DIALECTS;
    let affinity = Request {
        flags: wire::RQ_AFFINITY,
        ..d[ANTHROPIC].ask(r#"{"model":"m1","max_tokens":256,"system":"You are terse.","messages":[{"role":"user","content":"Hello, world"}]}"#)
    };
    let project = Request {
        flags: wire::RQ_PROJECT,
        ..d[OPENAI].ask(d[OPENAI].tools)
    };
    let output = Request {
        flags: wire::RQ_OUTPUT,
        ..d[OPENAI].ask(d[OPENAI].plain)
    };
    let all = Request {
        flags: wire::RQ_AFFINITY | wire::RQ_PROJECT | wire::RQ_OUTPUT,
        ..d[ANTHROPIC].ask(r#"{"model":"m1","max_tokens":256,"system":"You are terse.","messages":[{"role":"user","content":"Hello, world"}]}"#)
    };
    let rate_limited = r#"{"error":{"message":"slow down","type":"rate_limit_error","param":null,"code":"rate_limit_exceeded"}}"#;
    let too_long = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 9000 tokens > 8192 maximum"}}"#;
    let frames = openai_frames();
    let anthropic = anthropic_frames();
    vec![
        (
            "flag_affinity".to_owned(),
            ok_json(affinity, d[ANTHROPIC].member(), ANTHROPIC_PLAIN_REPLY),
        ),
        (
            "flag_project".to_owned(),
            ok_json(project, d[OPENAI].member(), d[OPENAI].tool_reply),
        ),
        (
            "flag_output".to_owned(),
            ok_json(output, d[OPENAI].member(), d[OPENAI].reply),
        ),
        (
            "flag_all_to_gemini".to_owned(),
            ok_json(all, d[GEMINI].member(), d[GEMINI].reply),
        ),
        (
            "retry_after_429_then_failover".to_owned(),
            vec![
                Op::Request(d[ANTHROPIC].ask(d[ANTHROPIC].plain)),
                Op::Upstream(d[OPENAI].member()),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_HEAD,
                    head(429, JSON, &[("retry-after", "7")]),
                ),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    rate_limited.as_bytes().to_vec(),
                ),
                Op::Upstream(Member {
                    attempt: 2,
                    ..d[ANTHROPIC].member()
                }),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, JSON, &[])),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    ANTHROPIC_PLAIN_REPLY.as_bytes().to_vec(),
                ),
                Op::End,
            ],
        ),
        (
            "size_decline_needs_larger_window".to_owned(),
            vec![
                Op::Request(d[OPENAI].ask(d[OPENAI].plain)),
                Op::Upstream(with_params(
                    d[ANTHROPIC].member(),
                    &[("context_max", "8192")],
                )),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(400, JSON, &[])),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    too_long.as_bytes().to_vec(),
                ),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_EXHAUSTED,
                    refusal(503, 0, "no member can take this request"),
                ),
                Op::End,
            ],
        ),
        (
            "openai_stream_cut_after_partial_then_exhausted".to_owned(),
            vec![
                Op::Request(d[OPENAI].ask_stream()),
                Op::Upstream(d[OPENAI].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, SSE, &[])),
                Op::Piece(FROM_UPSTREAM, 0, P_BODY, frames[..2].concat()),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_ERROR,
                    refusal(502, 0, "upstream connection reset"),
                ),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_EXHAUSTED,
                    refusal(502, 0, "every member failed"),
                ),
                Op::End,
            ],
        ),
        (
            "anthropic_stream_cut_after_partial_then_exhausted".to_owned(),
            vec![
                Op::Request(d[ANTHROPIC].ask_stream()),
                Op::Upstream(d[ANTHROPIC].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, SSE, &[])),
                Op::Piece(FROM_UPSTREAM, 0, P_BODY, anthropic[..3].concat()),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_ERROR,
                    refusal(502, 0, "upstream connection reset"),
                ),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_EXHAUSTED,
                    refusal(502, 0, "every member failed"),
                ),
                Op::End,
            ],
        ),
    ]
}

/// The scenarios kept from the first recording: a same-dialect relay, a 429 then exhausted, a rewrite, a refused
/// request, a probe and the sessionless renders.
fn basics() -> Vec<(String, Vec<Op>)> {
    let d = &DIALECTS;
    let chat = || {
        post(
            2,
            "/v1/chat/completions",
            r#"{"model":"m1","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#,
        )
    };
    let messages = || {
        post(
            1,
            "/v1/messages",
            r#"{"model":"m1","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
        )
    };
    vec![
        (
            "chat_to_openai".to_owned(),
            ok_json(
                chat(),
                d[OPENAI].member(),
                r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}"#,
            ),
        ),
        (
            "messages_to_openai_429_then_exhausted".to_owned(),
            vec![
                Op::Request(messages()),
                Op::Upstream(d[OPENAI].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(429, JSON, &[])),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    br#"{"error":{"message":"slow down","type":"rate_limit_error"}}"#.to_vec(),
                ),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_EXHAUSTED,
                    refusal(429, 0, "every member is busy"),
                ),
                Op::End,
            ],
        ),
        (
            "chat_rewrite".to_owned(),
            vec![
                Op::Request(chat()),
                Op::Rewrite(br#"{"messages":[{"role":"user","content":"hello there"}]}"#.to_vec()),
                Op::Upstream(d[OPENAI].member()),
                Op::End,
            ],
        ),
        (
            "chat_not_json".to_owned(),
            vec![
                Op::Request(post(2, "/v1/chat/completions", "{not json")),
                Op::End,
            ],
        ),
        (
            "probe_openai".to_owned(),
            vec![
                Op::Probe(d[OPENAI].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, JSON, &[])),
                Op::End,
            ],
        ),
        (
            "probe_bedrock".to_owned(),
            vec![
                Op::Probe(d[BEDROCK].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(503, JSON, &[])),
                Op::End,
            ],
        ),
        (
            "probe_gemini".to_owned(),
            vec![
                Op::Probe(d[GEMINI].member()),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, JSON, &[])),
                Op::End,
            ],
        ),
        (
            "webhook_switched_off".to_owned(),
            vec![Op::Request(webhook(wire::CALLER_SIGNED)), Op::End],
        ),
        (
            "render".to_owned(),
            vec![
                Op::Render(chat(), wire::RENDER_REFUSAL, refusal(403, 0, "not for you")),
                Op::Render(messages(), wire::RENDER_REFUSAL, refusal(402, 0, "budget")),
                Op::Render(
                    Request {
                        method: "GET",
                        body: Vec::new(),
                        ..post(8, "/v1/models", "")
                    },
                    wire::RENDER_CATALOG,
                    members(&["m1", "m2"]),
                ),
            ],
        ),
    ]
}

/// A delivery to the OpenAI Responses webhook receiver, admitted as `auth`.
fn webhook(auth: u32) -> Request {
    Request {
        auth,
        ..post(
            11,
            "/v1/llm/webhooks/openai",
            r#"{"id":"evt_1","object":"event","created_at":1752000000,"type":"response.completed","data":{"id":"resp_1"}}"#,
        )
    }
}

/// The intent of the recovered run (64 lower-case hex digits).
const INTENT: &str = "abababababababababababababababababababababababababababababababab";

/// The [`CONFIG`] instance's scenarios: a pool, the admin views, the webhook receiver and native Interactions.
fn configured() -> Vec<(String, Vec<Op>)> {
    let d = &DIALECTS;
    let admin = |route: u32, path: &str| Request {
        method: "GET",
        headers: Vec::new(),
        body: Vec::new(),
        ..post(route, path, "")
    };
    let gem = Member {
        member: "gem".to_owned(),
        ..d[GEMINI].member()
    };
    let snapshot = r#"{"id":"interaction-1","model":"gem","status":"completed","outputs":[{"type":"text","text":"Hello there!"}],"usage":{"total_input_tokens":12,"total_cached_tokens":0,"total_output_tokens":4,"total_thought_tokens":0,"total_tool_use_tokens":0,"total_tokens":16,"input_tokens_by_modality":[{"modality":"text","tokens":12}]}}"#;
    let record = format!(
        r#"{{"v":2,"model":"gem","upstream":"g","wire_model":"gem","account_namespace":"acct","pricing_mode":"standard","work":"run-1","id":"interaction-1","intent":"{INTENT}","content":"bound","state":"live"}}"#
    );
    let poll = format!("/_busbar/llm/interactions/{INTENT}");
    let publish = || {
        vec![
            Op::Piece(FROM_CORE, 0, P_LOOKUP, Vec::new()),
            Op::Piece(FROM_CORE, 0, P_COMMITTED, committed(3)),
            Op::Piece(FROM_CORE, 0, P_LOOKUP, Vec::new()),
            Op::Piece(FROM_CORE, 0, P_COMMITTED, committed(3)),
        ]
    };
    let mut create = vec![
        Op::Request(post(
            12,
            "/v1beta/interactions",
            r#"{"model":"gem","input":"Hello, world"}"#,
        )),
        Op::Piece(
            FROM_CORE,
            0,
            P_WORK,
            work_ans(wire::WORK_LIVE, "run-1", None),
        ),
        Op::Upstream(gem.clone()),
        Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, JSON, &[])),
        Op::Piece(
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            snapshot.as_bytes().to_vec(),
        ),
    ];
    create.extend(publish());
    create.push(Op::End);
    let mut recovery = vec![
        Op::Request(Request {
            flags: wire::RQ_RECOVERY,
            work: "run-1".to_owned(),
            ..admin(14, &poll)
        }),
        Op::Piece(
            FROM_CORE,
            0,
            P_WORK,
            work_ans(wire::WORK_LIVE, "run-1", Some(&poll)),
        ),
        Op::Piece(
            FROM_CORE,
            0,
            P_LOOKUP,
            lookup_hit(&format!("in/{INTENT}"), &record),
        ),
        Op::Upstream(gem),
        Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, JSON, &[])),
        Op::Piece(
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            snapshot.as_bytes().to_vec(),
        ),
    ];
    recovery.extend(publish());
    recovery.push(Op::End);
    vec![
        (
            "pool_fast_to_member_m1".to_owned(),
            ok_json(
                d[OPENAI].ask(
                    r#"{"model":"fast","messages":[{"role":"user","content":"Hello, world"}]}"#,
                ),
                d[OPENAI].member(),
                d[OPENAI].reply,
            ),
        ),
        (
            "admin_pools_p_set".to_owned(),
            vec![
                Op::Request(admin(25, "/pools")),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_SET,
                    set_health(&[(0, 0, 1, 3, 0), (1, refused::R_NOT_FOUND, 0, 0, 0)]),
                ),
                Op::End,
            ],
        ),
        (
            "admin_models".to_owned(),
            vec![Op::Request(admin(26, "/models")), Op::End],
        ),
        (
            "webhook_signed".to_owned(),
            vec![Op::Request(webhook(wire::CALLER_SIGNED)), Op::End],
        ),
        (
            "webhook_unsigned".to_owned(),
            vec![Op::Request(webhook(wire::CALLER_ANYONE)), Op::End],
        ),
        ("interactions_create".to_owned(), create),
        ("interactions_recovery".to_owned(), recovery),
    ]
}

#[test]
fn the_wire_is_the_recorded_golden() {
    let plugin = &busbar_plane_models_plugin::PLUGIN;
    let mut scenarios = basics();
    scenarios.extend(grid());
    scenarios.extend(features());
    scenarios.extend(operations());
    scenarios.extend(walk());
    let mut log = golden::plane(plugin, b"", &scenarios);
    log += &golden::plane(plugin, b"{}", &[]);
    log += &golden::plane(plugin, CONFIG, &configured());
    let expected = std::hint::black_box(include_str!("wire_golden.txt"));
    #[cfg(feature = "answer-slab")]
    assert!(
        log == expected,
        "the wire moved; this image answers:\n<<<GOLDEN\n{log}GOLDEN>>>"
    );
    #[cfg(not(feature = "answer-slab"))]
    {
        // Under --no-default-features, describe omits the 8-byte D_ANSWER_SLAB (01d1) item.
        let mut legacy = String::with_capacity(expected.len());
        for line in expected.lines() {
            if line == "describe.item5 01d1 8 d101000000000000" {
                continue;
            }
            if line == "describe 0 36256 items=296" {
                legacy.push_str("describe 0 36248 items=295\n");
                continue;
            }
            if let Some(rest) = line.strip_prefix("describe.item") {
                if let Some((num, tail)) = rest.split_once(' ') {
                    if let Ok(idx) = num.parse::<usize>() {
                        if idx > 5 {
                            use std::fmt::Write as _;
                            let _ = writeln!(legacy, "describe.item{} {tail}", idx - 1);
                            continue;
                        }
                    }
                }
            }
            legacy.push_str(line);
            legacy.push('\n');
        }
        assert!(
            log == legacy,
            "the wire moved; this image answers:\n<<<GOLDEN\n{log}GOLDEN>>>"
        );
    }
}
