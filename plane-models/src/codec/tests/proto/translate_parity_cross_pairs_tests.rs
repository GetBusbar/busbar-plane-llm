// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-protocol TRANSLATE-PATH byte-parity goldens for the OTHER high-traffic dialect pairs.

use super::translate_parity_golden_tests::check_golden;
use serde_json::{json, Value};

/// The lane wire model stamped on the egress request (mirrors `rewrite_model_if_needed`); shared with
/// the sibling file's convention.
const LANE_MODEL: &str = "gpt-4o-mini";
/// Fixed epoch handed to `prepare_for_ingress` for the synthesized `created` boundary signal.
const FIXED_NOW: u64 = 1_752_000_000;

struct FixedResponsesClock;

impl crate::codec::cells::CodecHost for FixedResponsesClock {
    fn fill_entropy(&self, bytes: &mut [u8]) -> bool {
        crate::codec::test_host::HOST.fill_entropy(bytes)
    }

    fn wall_clock_now(&self) -> Option<u64> {
        Some(FIXED_NOW)
    }
}

/// The production REQUEST translate steps for an arbitrary `ingress`→`egress` lane, byte-for-byte.
fn translate_request(ingress: &'static str, egress: &str, body: &str) -> Vec<u8> {
    let ingress_p = crate::codec::proto_codec::protocol_for(ingress).expect("ingress protocol");
    let egress_p = crate::codec::proto_codec::protocol_for(egress).expect("egress protocol");
    let v: Value = crate::codec::json::legacy::parse(body.as_bytes()).expect("valid corpus JSON");
    let mut req = ingress_p.reader().read_request(&v).expect("reads");
    crate::codec::chat_handle::chat_prepare_for_egress(
        &mut req,
        &crate::codec::egress_prep::EgressPrep {
            ingress_audio_translation: false,
            thought_signature_fill: false,
            ingress_protocol: ingress,
            egress_requires_max_tokens: egress_p.decl().is_some_and(|d| d.requires_max_tokens),
            lane_default_max_tokens: None,
            global_default_max_tokens: 4096,
            reasoning_allowed: true,
            reasoning_budgets: crate::codec::ir::REASONING_BUDGET_DEFAULTS,
            prompt_caching_allowed: true,
            cache_control_cap: None,
            egress_shape: Default::default(),
            lane_caps: Default::default(),
        },
    );
    let mut out = egress_p
        .writer()
        .write_request(crate::codec::test_host::HOST, &req);
    crate::codec::json::legacy::strip_router_shim_keys(&mut out, egress);
    egress_p
        .writer()
        .rewrite_model_if_needed(&mut out, LANE_MODEL);
    crate::codec::json::legacy::to_vec(&out).expect("serializes")
}

#[test]
fn req_openai_to_responses_preserves_literal_number_marker_schema_const() {
    for key in [
        "$serde_json::private::Number",
        r"\u0024serde_json::private::Number",
        r"$serde_json::private::Num\u0062er",
    ] {
        // Start with actual caller bytes, then take the production parse -> IR -> writer ->
        // serialize path. Constructing a Value::Object directly would miss the ingress bug.
        let body = format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}}],"tools":[{{"type":"function","function":{{"name":"f","parameters":{{"type":"object","properties":{{"x":{{"const":{{"{key}":"27"}}}},"n":{{"const":27.0000000000000001}},"large":{{"const":9007199254740993}}}}}}}}}}]}}"#
        );
        let wire = translate_request("openai", "responses", &body);
        let text = std::str::from_utf8(&wire).unwrap();
        assert!(text.contains(r#""x":{"const":{"$serde_json::private::Number":"27"}}"#));
        assert!(text.contains(r#""n":{"const":27.0000000000000001}"#));
        assert!(text.contains(r#""large":{"const":9007199254740993}"#));
        let output: Value = crate::codec::json::legacy::parse(&wire).unwrap();
        let constant = output
            .pointer("/tools/0/parameters/properties/x/const")
            .unwrap();
        assert!(constant.is_object());
        assert_eq!(constant["$serde_json::private::Number"], "27");
    }
}

/// Shape-assert an ingress-synthesized id at `obj[key]` (`<prefix><base62 tail>`) and normalize it to
/// a fixed token, so everything else is compared byte-exact.
fn normalize_id(obj: &mut serde_json::Map<String, Value>, key: &str, prefix: &str) {
    if let Some(id) = obj.get(key).and_then(Value::as_str).map(str::to_owned) {
        assert!(
            id.starts_with(prefix)
                && id.len() > prefix.len()
                && id.as_bytes()[prefix.len()..]
                    .iter()
                    .all(u8::is_ascii_alphanumeric),
            "ingress-synthesized id at `{key}` must be `{prefix}<base62>`, got {id:?}"
        );
        obj.insert(key.to_string(), json!(format!("{prefix}NORMALIZED")));
    }
}

/// Normalize the Cohere response writer's synthesized `id`. Unlike the other ingress writers'
/// `<prefix><base62>` tokens, the Cohere writer mints a bare RFC-4122 UUIDv4 (`synthesize_cohere_id`
/// in `busbar-llm/src/cohere/mod.rs`): an 8-4-4-4-12 lowercase-hex string with the version nibble
/// forced to `4` and the variant nibble in `{8,9,a,b}`.
fn normalize_cohere_id(obj: &mut serde_json::Map<String, Value>) {
    if let Some(id) = obj.get("id").and_then(Value::as_str).map(str::to_owned) {
        let b = id.as_bytes();
        let is_hex = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
        assert!(
            id.len() == 36
                && b[8] == b'-'
                && b[13] == b'-'
                && b[18] == b'-'
                && b[23] == b'-'
                && b[14] == b'4'
                && matches!(b[19], b'8' | b'9' | b'a' | b'b')
                && b.iter()
                    .enumerate()
                    .all(|(i, &c)| matches!(i, 8 | 13 | 18 | 23) || is_hex(c)),
            "ingress-synthesized cohere id must be a bare UUIDv4 (8-4-4-4-12 lowercase hex), got {id:?}"
        );
        obj.insert(
            "id".to_string(),
            json!("00000000-0000-4000-8000-000000000000"),
        );
    }
}

/// Normalize whatever id(s) the given `ingress` response writer synthesizes. The sibling file's
/// anthropic case is `msg_01<24 base62>`; the others are their own native shapes.
fn normalize_ingress_ids(ingress: &str, out: &mut Value) {
    let Some(obj) = out.as_object_mut() else {
        return;
    };
    match ingress {
        "anthropic" => normalize_id(obj, "id", "msg_01"),
        "openai" => normalize_id(obj, "id", "chatcmpl-"),

        "cohere" => normalize_cohere_id(obj),

        "gemini" => normalize_id(obj, "responseId", ""),
        "responses" => {
            normalize_id(obj, "id", "resp_");

            if let Some(items) = obj.get_mut("output").and_then(Value::as_array_mut) {
                for item in items {
                    let Some(item_obj) = item.as_object_mut() else {
                        continue;
                    };
                    let Some(id) = item_obj
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                    else {
                        continue;
                    };
                    let prefix = ["msg_", "fc_", "rs_"]
                        .into_iter()
                        .find(|p| id.starts_with(p))
                        .unwrap_or_else(|| {
                            panic!("responses output item id has an unexpected prefix: {id:?}")
                        });
                    assert!(
                        id.len() > prefix.len()
                            && id.as_bytes()[prefix.len()..]
                                .iter()
                                .all(u8::is_ascii_alphanumeric),
                        "responses item id must be `{prefix}<base62>`, got {id:?}"
                    );
                    item_obj.insert("id".to_string(), json!(format!("{prefix}NORMALIZED")));
                }
            }
        }

        _ => {}
    }
}

/// The production RESPONSE translate steps for an arbitrary `egress`→`ingress` lane, byte-for-byte,
/// with the ingress writer's synthesized id(s) normalized.
fn translate_response(egress: &str, ingress: &'static str, body: &str) -> Vec<u8> {
    let egress_p = crate::codec::proto_codec::protocol_for(egress).expect("egress protocol");
    let ingress_p = crate::codec::proto_codec::protocol_for(ingress).expect("ingress protocol");
    let v: Value = crate::codec::json::legacy::parse(body.as_bytes()).expect("valid corpus JSON");
    let mut resp = egress_p
        .reader()
        .read_response(crate::codec::test_host::HOST, &v)
        .expect("reads");
    crate::codec::chat_handle::chat_prepare_for_ingress(&mut resp, ingress, FIXED_NOW).unwrap();
    let host: &dyn crate::codec::cells::CodecHost = if ingress == "responses" {
        &FixedResponsesClock
    } else {
        crate::codec::test_host::HOST
    };
    let mut out = ingress_p.writer().write_response(host, &resp);
    ingress_p
        .writer()
        .inject_response_metrics(&mut out, Some(123));
    normalize_ingress_ids(ingress, &mut out);
    crate::codec::json::legacy::to_vec(&out).expect("serializes")
}

/// OpenAI Chat REQUEST bodies (client=openai): plain, sampling+system+tools+strict, attachments.
const OPENAI_REQUEST_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"model":"gpt-4o-mini","messages":[{"role":"user","content":"Hello, world"}]}"#,
    ),
    (
        "tools",
        r#"{"model":"gpt-4o","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"Weather in Paris?"}],"temperature":0.5,"top_p":0.9,"max_tokens":128,"stop":["END"],"stream":true,"tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"strict":true}}],"tool_choice":"auto"}"#,
    ),
    (
        "attachments",
        r#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"text","text":"transcribe this"},{"type":"input_audio","input_audio":{"data":"AAA","format":"wav"}},{"type":"file","file":{"file_data":"data:application/pdf;base64,JVBERi0=","filename":"spec.pdf"}}]}]}"#,
    ),
];

/// Gemini REQUEST bodies (client=gemini): plain, system+config+tools, non-image inline data.
const GEMINI_REQUEST_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"contents":[{"role":"user","parts":[{"text":"Hello, world"}]}]}"#,
    ),
    (
        "tools",
        r#"{"systemInstruction":{"parts":[{"text":"be brief"}]},"contents":[{"role":"user","parts":[{"text":"Weather in Paris?"}]}],"generationConfig":{"temperature":0.5,"topP":0.9,"maxOutputTokens":128,"stopSequences":["END"]},"tools":[{"functionDeclarations":[{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}}}]}]}"#,
    ),
    (
        "inline_data",
        r#"{"contents":[{"role":"user","parts":[{"text":"Describe these."},{"inlineData":{"mimeType":"image/png","data":"aGVsbG8="}},{"inlineData":{"mimeType":"application/pdf","data":"JVBERi0="}}]}]}"#,
    ),
];

/// OpenAI Responses REQUEST bodies (client=responses): plain string input, tools+strict, input_file.
const RESPONSES_REQUEST_CORPUS: &[(&str, &str)] = &[
    ("plain", r#"{"model":"gpt-4.1","input":"Hello, world"}"#),
    (
        "tools",
        r#"{"model":"gpt-4.1","input":[{"role":"user","content":[{"type":"input_text","text":"Weather in Paris?"}]}],"tools":[{"type":"function","name":"get_weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}},"strict":true}]}"#,
    ),
    (
        "input_file",
        r#"{"model":"gpt-4.1","input":[{"role":"user","content":[{"type":"input_text","text":"read this"},{"type":"input_file","file_data":"data:application/pdf;base64,JVBERi0=","filename":"spec.pdf"}]}]}"#,
    ),
];

/// Gemini RESPONSE bodies (backend=gemini): plain, functionCall, reasoning(thoughts), grounding.
const GEMINI_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Hello there!"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":4,"totalTokenCount":16}}"#,
    ),
    (
        "function_call",
        r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"get_weather","args":{"city":"Paris"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":20,"totalTokenCount":70}}"#,
    ),
    (
        "grounding",
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Paris is the capital."}]},"finishReason":"STOP","groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://atlas","title":"Atlas"}}],"groundingSupports":[{"segment":{"startIndex":0,"endIndex":5,"text":"Paris"},"groundingChunkIndices":[0]}]}}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":5,"thoughtsTokenCount":7,"totalTokenCount":21}}"#,
    ),
];

/// Anthropic RESPONSE bodies (backend=anthropic): plain+full usage, tool_use, thinking.
const ANTHROPIC_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Hello there!"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":5,"cache_creation_input_tokens":7,"cache_read_input_tokens":3,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":3}}}"#,
    ),
    (
        "tool_use",
        r#"{"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Checking."},{"type":"tool_use","id":"toolu_01AAA","name":"get_weather","input":{"city":"Paris"}}],"stop_reason":"tool_use","usage":{"input_tokens":50,"output_tokens":20}}"#,
    ),
    (
        "thinking",
        r#"{"id":"msg_3","type":"message","role":"assistant","model":"claude-sonnet-4","content":[{"type":"thinking","thinking":"Let me think about this","signature":"sig-abc"},{"type":"text","text":"42"}],"stop_reason":"end_turn","usage":{"input_tokens":9,"output_tokens":33}}"#,
    ),
];

/// OpenAI Responses RESPONSE bodies (backend=responses): plain, reasoning usage, function_call.
const RESPONSES_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"id":"resp_1","object":"response","created_at":1752000000,"model":"gpt-4.1","status":"completed","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"Hello there!","annotations":[]}]}],"usage":{"input_tokens":12,"output_tokens":4,"total_tokens":16}}"#,
    ),
    (
        "reasoning",
        r#"{"id":"resp_2","object":"response","created_at":1752000001,"model":"o3","status":"completed","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"42","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":20,"total_tokens":30,"output_tokens_details":{"reasoning_tokens":12}}}"#,
    ),
    (
        "function_call",
        r#"{"id":"resp_3","object":"response","created_at":1752000002,"model":"gpt-4.1","status":"completed","output":[{"type":"function_call","id":"fc_1","call_id":"call_XYZ","name":"get_weather","arguments":"{\"city\":\"Paris\"}"}],"usage":{"input_tokens":50,"output_tokens":20,"total_tokens":70}}"#,
    ),
];

/// Bedrock Converse REQUEST bodies (client=bedrock): plain, system+inferenceConfig+toolConfig,
/// image/document/video attachments.
const BEDROCK_REQUEST_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"messages":[{"role":"user","content":[{"text":"Hello, world"}]}]}"#,
    ),
    (
        "tools",
        r#"{"system":[{"text":"be brief"}],"messages":[{"role":"user","content":[{"text":"Weather in Paris?"}]}],"inferenceConfig":{"maxTokens":128,"temperature":0.5,"topP":0.9,"stopSequences":["END"]},"toolConfig":{"tools":[{"toolSpec":{"name":"get_weather","description":"Get weather","inputSchema":{"json":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}}],"toolChoice":{"auto":{}}}}"#,
    ),
    (
        "attachments",
        r#"{"messages":[{"role":"user","content":[{"text":"read this"},{"image":{"format":"png","source":{"bytes":"aGVsbG8="}}},{"document":{"format":"pdf","name":"spec","source":{"bytes":"JVBERi0="}}},{"video":{"format":"mp4","source":{"bytes":"VVV"}}}]}]}"#,
    ),
];

/// Cohere v2 chat REQUEST bodies (client=cohere): plain, sampling+system+tools+tool_choice,
/// tool-result document.
const COHERE_REQUEST_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"model":"command-r","messages":[{"role":"user","content":"Hello, world"}]}"#,
    ),
    (
        "tools",
        r#"{"model":"command-r-plus","messages":[{"role":"system","content":"be brief"},{"role":"user","content":"Weather in Paris?"}],"temperature":0.5,"p":0.9,"k":40,"max_tokens":128,"stop_sequences":["END"],"tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}],"tool_choice":"REQUIRED"}"#,
    ),
    (
        "tool_result_document",
        r#"{"model":"command-r","messages":[{"role":"user","content":"q"},{"role":"assistant","tool_calls":[{"id":"t1","type":"function","function":{"name":"s","arguments":"{}"}}]},{"role":"tool","tool_call_id":"t1","content":[{"type":"document","document":{"id":"d1","data":{"t":"x"}}}]}]}"#,
    ),
];

/// Bedrock Converse RESPONSE bodies (backend=bedrock): plain+usage, tool_use, reasoningContent. The
/// buffered reader decodes `text`/`toolUse`/`reasoningContent`/`image` blocks and a `stopReason`;
/// adapted from `test_read_response_decode` / `test_read_write_response_roundtrip`.
const BEDROCK_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"output":{"message":{"role":"assistant","content":[{"text":"Hello there!"}]}},"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":5,"totalTokens":15}}"#,
    ),
    (
        "tool_use",
        r#"{"output":{"message":{"role":"assistant","content":[{"text":"Let me check."},{"toolUse":{"toolUseId":"tu_1","name":"get_weather","input":{"city":"SF"}}}]}},"stopReason":"tool_use","usage":{"inputTokens":42,"outputTokens":15,"totalTokens":57}}"#,
    ),
    (
        "reasoning",
        r#"{"output":{"message":{"role":"assistant","content":[{"reasoningContent":{"reasoningText":{"text":"Let me think about this","signature":"sig-abc"}}},{"text":"42"}]}},"stopReason":"max_tokens","usage":{"inputTokens":9,"outputTokens":33,"totalTokens":42}}"#,
    ),
];

/// Cohere v2 chat RESPONSE bodies (backend=cohere): plain+search_units usage, tool_use, tool_plan
/// (reasoning), citations.
const COHERE_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"id":"c1","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"Hello there!"}]},"usage":{"tokens":{"input_tokens":10,"output_tokens":5},"billed_units":{"input_tokens":10,"output_tokens":5,"search_units":2}}}"#,
    ),
    (
        "tool_use",
        r#"{"id":"c2","finish_reason":"TOOL_CALL","message":{"role":"assistant","content":[{"type":"text","text":"hello"}],"tool_calls":[{"id":"t1","type":"function","function":{"name":"get_weather","arguments":"{\"location\":\"SF\"}"}}]},"usage":{"tokens":{"input_tokens":10,"output_tokens":5}}}"#,
    ),
    (
        "tool_plan",
        r#"{"id":"c3","finish_reason":"COMPLETE","message":{"role":"assistant","tool_plan":"I will search for it","content":[{"type":"text","text":"hi"}]}}"#,
    ),
    (
        "citations",
        r#"{"id":"c4","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"Paris is the capital."}],"citations":[{"start":0,"end":5,"text":"Paris","sources":[{"type":"document","id":"d1","document":{"title":"Atlas","url":"https://atlas"}}]}]}}"#,
    ),
];

/// The Cohere `tool_use` corpus entry must reach every ingress as a tool call: a golden recorded
/// from a body whose call the reader never saw pins the loss of the call, not its translation.
#[test]
fn cohere_tool_use_corpus_carries_its_tool_call_to_every_ingress() {
    let (_, body) = COHERE_RESPONSE_CORPUS
        .iter()
        .find(|(name, _)| *name == "tool_use")
        .expect("the cohere corpus has a tool_use entry");
    let mut lost = Vec::new();
    for ingress in ["anthropic", "bedrock", "openai"] {
        let out = translate_response("cohere", ingress, body);
        let text = String::from_utf8(out).expect("utf8 JSON");
        if !text.contains("get_weather") {
            lost.push(format!("{ingress}: {text}"));
        }
    }
    assert!(
        lost.is_empty(),
        "the cohere tool_use corpus entry loses its tool call:\n{}",
        lost.join("\n")
    );
}

/// OpenAI Chat RESPONSE bodies (backend=openai) for the `resp_o2b`/`resp_o2c` writer lanes: plain,
/// tool_calls, reasoning_content.
const OPENAI_RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "plain",
        r#"{"id":"chatcmpl-abc123","object":"chat.completion","created":1752000000,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":"Hello there!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
    ),
    (
        "tool_calls",
        r#"{"id":"chatcmpl-def456","object":"chat.completion","created":1752000001,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_XYZ","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":50,"completion_tokens":20,"total_tokens":70}}"#,
    ),
    (
        "reasoning",
        r#"{"id":"chatcmpl-jkl012","object":"chat.completion","created":1752000003,"model":"deepseek-r1","choices":[{"index":0,"message":{"role":"assistant","reasoning_content":"Let me think...","content":"42"},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":33,"total_tokens":42}}"#,
    ),
];

/// The anthropic REQUEST corpus is already vetted in the sibling file; reuse it verbatim for the
/// `a2g` lane rather than duplicate it.
use super::translate_parity_golden_tests::REQUEST_CORPUS as ANTHROPIC_REQUEST_CORPUS;

#[test]
fn req_anthropic_to_gemini() {
    for (name, body) in ANTHROPIC_REQUEST_CORPUS {
        let stem = name.strip_prefix("req_a2o_").expect("sibling naming");
        let out = translate_request("anthropic", "gemini", body);
        check_golden(&format!("req_a2g_{stem}"), &out);
    }
}

#[test]
fn req_openai_to_gemini() {
    for (name, body) in OPENAI_REQUEST_CORPUS {
        let out = translate_request("openai", "gemini", body);
        check_golden(&format!("req_o2g_{name}.json"), &out);
    }
}

#[test]
fn req_openai_to_responses() {
    for (name, body) in OPENAI_REQUEST_CORPUS {
        let out = translate_request("openai", "responses", body);
        check_golden(&format!("req_o2r_{name}.json"), &out);
    }
}

#[test]
fn req_responses_to_anthropic() {
    for (name, body) in RESPONSES_REQUEST_CORPUS {
        let out = translate_request("responses", "anthropic", body);
        check_golden(&format!("req_r2a_{name}.json"), &out);
    }
}

#[test]
fn req_gemini_to_responses() {
    for (name, body) in GEMINI_REQUEST_CORPUS {
        let out = translate_request("gemini", "responses", body);
        check_golden(&format!("req_g2r_{name}.json"), &out);
    }
}

#[test]
fn resp_gemini_to_anthropic() {
    for (name, body) in GEMINI_RESPONSE_CORPUS {
        let out = translate_response("gemini", "anthropic", body);
        check_golden(&format!("resp_g2a_{name}.json"), &out);
    }
}

#[test]
fn resp_gemini_to_openai() {
    for (name, body) in GEMINI_RESPONSE_CORPUS {
        let out = translate_response("gemini", "openai", body);
        check_golden(&format!("resp_g2o_{name}.json"), &out);
    }
}

#[test]
fn resp_anthropic_to_responses() {
    for (name, body) in ANTHROPIC_RESPONSE_CORPUS {
        let out = translate_response("anthropic", "responses", body);
        check_golden(&format!("resp_a2r_{name}.json"), &out);
    }
}

#[test]
fn resp_responses_to_openai() {
    for (name, body) in RESPONSES_RESPONSE_CORPUS {
        let out = translate_response("responses", "openai", body);
        check_golden(&format!("resp_r2o_{name}.json"), &out);
    }
}

#[test]
fn resp_responses_to_gemini() {
    for (name, body) in RESPONSES_RESPONSE_CORPUS {
        let out = translate_response("responses", "gemini", body);
        check_golden(&format!("resp_r2g_{name}.json"), &out);
    }
}

#[test]
fn req_bedrock_to_anthropic() {
    for (name, body) in BEDROCK_REQUEST_CORPUS {
        let out = translate_request("bedrock", "anthropic", body);
        check_golden(&format!("req_b2a_{name}.json"), &out);
    }
}

#[test]
fn req_bedrock_to_openai() {
    for (name, body) in BEDROCK_REQUEST_CORPUS {
        let out = translate_request("bedrock", "openai", body);
        check_golden(&format!("req_b2o_{name}.json"), &out);
    }
}

#[test]
fn req_bedrock_to_cohere() {
    for (name, body) in BEDROCK_REQUEST_CORPUS {
        let out = translate_request("bedrock", "cohere", body);
        check_golden(&format!("req_b2c_{name}.json"), &out);
    }
}

#[test]
fn req_cohere_to_anthropic() {
    for (name, body) in COHERE_REQUEST_CORPUS {
        let out = translate_request("cohere", "anthropic", body);
        check_golden(&format!("req_c2a_{name}.json"), &out);
    }
}

#[test]
fn req_cohere_to_openai() {
    for (name, body) in COHERE_REQUEST_CORPUS {
        let out = translate_request("cohere", "openai", body);
        check_golden(&format!("req_c2o_{name}.json"), &out);
    }
}

#[test]
fn req_cohere_to_bedrock() {
    for (name, body) in COHERE_REQUEST_CORPUS {
        let out = translate_request("cohere", "bedrock", body);
        check_golden(&format!("req_c2b_{name}.json"), &out);
    }
}

#[test]
fn req_anthropic_to_bedrock() {
    for (name, body) in ANTHROPIC_REQUEST_CORPUS {
        let stem = name.strip_prefix("req_a2o_").expect("sibling naming");
        let out = translate_request("anthropic", "bedrock", body);
        check_golden(&format!("req_a2b_{stem}"), &out);
    }
}

#[test]
fn req_anthropic_to_cohere() {
    for (name, body) in ANTHROPIC_REQUEST_CORPUS {
        let stem = name.strip_prefix("req_a2o_").expect("sibling naming");
        let out = translate_request("anthropic", "cohere", body);
        check_golden(&format!("req_a2c_{stem}"), &out);
    }
}

#[test]
fn req_openai_to_bedrock() {
    for (name, body) in OPENAI_REQUEST_CORPUS {
        let out = translate_request("openai", "bedrock", body);
        check_golden(&format!("req_o2b_{name}.json"), &out);
    }
}

#[test]
fn req_openai_to_cohere() {
    for (name, body) in OPENAI_REQUEST_CORPUS {
        let out = translate_request("openai", "cohere", body);
        check_golden(&format!("req_o2c_{name}.json"), &out);
    }
}

#[test]
fn resp_bedrock_to_anthropic() {
    for (name, body) in BEDROCK_RESPONSE_CORPUS {
        let out = translate_response("bedrock", "anthropic", body);
        check_golden(&format!("resp_b2a_{name}.json"), &out);
    }
}

#[test]
fn resp_bedrock_to_openai() {
    for (name, body) in BEDROCK_RESPONSE_CORPUS {
        let out = translate_response("bedrock", "openai", body);
        check_golden(&format!("resp_b2o_{name}.json"), &out);
    }
}

#[test]
fn resp_bedrock_to_cohere() {
    for (name, body) in BEDROCK_RESPONSE_CORPUS {
        let out = translate_response("bedrock", "cohere", body);
        check_golden(&format!("resp_b2c_{name}.json"), &out);
    }
}

#[test]
fn resp_cohere_to_anthropic() {
    for (name, body) in COHERE_RESPONSE_CORPUS {
        let out = translate_response("cohere", "anthropic", body);
        check_golden(&format!("resp_c2a_{name}.json"), &out);
    }
}

#[test]
fn resp_cohere_to_openai() {
    for (name, body) in COHERE_RESPONSE_CORPUS {
        let out = translate_response("cohere", "openai", body);
        check_golden(&format!("resp_c2o_{name}.json"), &out);
    }
}

#[test]
fn resp_cohere_to_bedrock() {
    for (name, body) in COHERE_RESPONSE_CORPUS {
        let out = translate_response("cohere", "bedrock", body);
        check_golden(&format!("resp_c2b_{name}.json"), &out);
    }
}

#[test]
fn resp_anthropic_to_bedrock() {
    for (name, body) in ANTHROPIC_RESPONSE_CORPUS {
        let out = translate_response("anthropic", "bedrock", body);
        check_golden(&format!("resp_a2b_{name}.json"), &out);
    }
}

#[test]
fn resp_anthropic_to_cohere() {
    for (name, body) in ANTHROPIC_RESPONSE_CORPUS {
        let out = translate_response("anthropic", "cohere", body);
        check_golden(&format!("resp_a2c_{name}.json"), &out);
    }
}

#[test]
fn resp_openai_to_bedrock() {
    for (name, body) in OPENAI_RESPONSE_CORPUS {
        let out = translate_response("openai", "bedrock", body);
        check_golden(&format!("resp_o2b_{name}.json"), &out);
    }
}

#[test]
fn resp_openai_to_cohere() {
    for (name, body) in OPENAI_RESPONSE_CORPUS {
        let out = translate_response("openai", "cohere", body);
        check_golden(&format!("resp_o2c_{name}.json"), &out);
    }
}

#[test]
fn bedrock_tool_history_restores_legacy_and_compact_ids_for_openai() {
    let foreign = "a".repeat(27);
    let authored = format!("tooluse_.{foreign}");
    let compact = format!("tooluse_bb1.{foreign}");
    let long_native = format!("tooluse_{}", "x".repeat(48));
    let sources = [
        "call_short",
        "call_01234567890123456789012",
        "call/01234567890123456789012",
        &foreign,
        &authored,
        &compact,
        &long_native,
    ];
    let mut calls = Vec::new();
    let mut results = Vec::new();
    let mut wire_ids = std::collections::BTreeSet::new();
    for source in sources {
        let mut native = source.to_string();
        crate::codec::proto_codec::ToolIdRemap::default()
            .remap_id("bedrock", &mut native)
            .unwrap();
        if source == foreign {
            assert_eq!(native, compact);
        } else if source == authored || source == long_native {
            // These are ordinary native IDs that may also have arrived via native relay.
            assert_eq!(native, source);
        }
        assert!(wire_ids.insert(native.clone()));
        calls.push(json!({"toolUse":{"toolUseId":native,"name":"lookup","input":{}}}));
        results.push(json!({"toolResult":{"toolUseId":native,"content":[{"text":"ok"}]}}));
    }
    let request = json!({"messages":[{"role":"user","content":[{"text":"lookup"}]},
        {"role":"assistant","content":calls},{"role":"user","content":results}]});
    let wire = translate_request("bedrock", "openai", &request.to_string());
    let decoded: Value = serde_json::from_slice(&wire).unwrap();
    for (index, source) in sources.iter().enumerate() {
        assert_eq!(
            decoded["messages"][1]["tool_calls"][index]["id"].as_str(),
            Some(*source)
        );
        assert_eq!(
            decoded["messages"][2 + index]["tool_call_id"].as_str(),
            Some(*source)
        );
    }
}
