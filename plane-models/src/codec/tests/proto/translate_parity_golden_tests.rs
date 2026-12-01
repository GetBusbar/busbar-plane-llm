// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-protocol translated-JSON goldens (anthropic ingress ⇄ openai egress).
//!
//! The original golden files remain evidence of the pre-optimization translate pipeline. These
//! tests require the same JSON types, members, string values, array ordering and exact numbers.
//! Semantically, whitespace, object-key order, equivalent string escapes and equal decimal spellings may differ;
//! since #13 F1 each golden is also asserted byte for byte (they are exactly what the writers write today).
//! Numeric comparison never rounds through binary floating point; an unclassifiable difference
//! fails with a diagnostic. Unmodified relay, signatures and framing have separate byte tests.
//!
//! The harness replays the same step list the production seams run:
//!   * REQUEST  (`translate_request_cross_protocol`, JSON branch): parse → anthropic
//!     `read_request` → `IrReq::prepare_for_egress` → openai `write_request` →
//!     `strip_router_shim_keys` → `rewrite_model_if_needed` → `crate::codec::json::legacy::to_vec`.
//!   * RESPONSE (proxy engine buffered cross-protocol branch): parse → openai `read_response` →
//!     `IrResp::prepare_for_ingress` → anthropic `write_response` → `inject_response_metrics` →
//!     `crate::codec::json::legacy::to_vec`.
//!
//! The one nondeterministic output field — the anthropic writer's synthesized `id`
//! (`msg_01<24 base62>`) on the response side — is shape-asserted and then NORMALIZED to a fixed
//! token before comparison; every other value and required field remains checked.
//!
//! Regenerating goldens (ONLY for an intentional wire-shape change):
//!   `BUSBAR_BLESS_GOLDEN=1 cargo test -p busbar translate_parity_golden` then commit the diff.

#[path = "semantic_json.rs"]
mod semantic_json;

/// The lane wire model stamped on the egress request (mirrors `rewrite_model_if_needed`).
const LANE_MODEL: &str = "gpt-4o-mini";
/// Fixed epoch for `prepare_for_ingress` so the synthesized `created` boundary signal (unused by
/// the anthropic writer, but part of the IR contract) is deterministic.
const FIXED_NOW: u64 = 1_752_000_000;
/// Fixed 24-char base62 token substituted for the synthesized anthropic message id.
const FIXED_ID: &str = "msg_01GOLDENGOLDENGOLDENGOLD";

fn golden_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/tests/proto/golden")
}

/// Bless mode requires the EXACT value `1`, not mere presence. Under `var_os(..).is_some()` even
/// `BUSBAR_BLESS_GOLDEN=0` or `=false` — the spellings a reader uses to turn the flag OFF — put the
/// whole golden suite into rewrite mode, where every test executes zero assertions AND overwrites
/// the committed goldens with whatever the current translate path emits.
fn bless() -> bool {
    std::env::var("BUSBAR_BLESS_GOLDEN").is_ok_and(|v| v == "1")
}

/// Compare `actual` to the committed golden `name`, or rewrite the golden in bless mode.
pub(super) fn check_golden(name: &str, actual: &[u8]) {
    let path = golden_dir().join(name);
    if bless() {
        std::fs::create_dir_all(golden_dir()).expect("create golden dir");
        std::fs::write(&path, actual).expect("write golden");
        return;
    }
    let expected = std::fs::read(&path)
        .unwrap_or_else(|e| panic!("missing golden {name} ({e}); run with BUSBAR_BLESS_GOLDEN=1"));
    if let Err(classification) = semantic_json::compare(&expected, actual) {
        panic!(
            "translate output drifted from golden {name}: {classification}\n--- golden ---\n{}\n--- actual ---\n{}",
            String::from_utf8_lossy(&expected),
            String::from_utf8_lossy(actual),
        );
    }
    // Exact bytes too (busbar-plane-llm#13 F1): every golden is byte-identical to what its translate
    // path writes today (measured on all 118 at f4e9378), so this pins what the semantic comparison
    // lets move: member order at every depth and every number's spelling through each dialect's
    // writer. A lane that rewrites a writer (borrowed structs written in declaration order, the
    // facade's writer) cannot change a byte unnoticed; a deliberate wire change re-blesses.
    assert!(
        expected == actual,
        "translate output bytes moved for {name} (semantically equal)\n--- golden ---\n{}\n--- actual ---\n{}",
        String::from_utf8_lossy(&expected),
        String::from_utf8_lossy(actual),
    );
}

/// The production REQUEST translate steps for the anthropic→openai lane, byte-for-byte.
fn translate_request_a2o(body: &str) -> Vec<u8> {
    let anthropic =
        crate::codec::proto_codec::protocol_for("anthropic").expect("anthropic protocol");
    let openai = crate::codec::proto_codec::protocol_for("openai").expect("openai protocol");
    let v: serde_json::Value =
        crate::codec::json::legacy::parse(body.as_bytes()).expect("valid corpus JSON");
    let ir = anthropic.reader().read_request(&v).expect("reads");
    let mut req = ir;
    crate::codec::chat_handle::chat_prepare_for_egress(
        &mut req,
        &crate::codec::egress_prep::EgressPrep {
            ingress_audio_translation: false,
            thought_signature_fill: false,
            ingress_protocol: "anthropic",
            egress_requires_max_tokens: openai.decl().is_some_and(|d| d.requires_max_tokens),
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
    let ir = req;
    let mut out = openai
        .writer()
        .write_request(crate::codec::test_host::HOST, &ir);
    crate::codec::json::legacy::strip_router_shim_keys(&mut out, "openai");
    openai
        .writer()
        .rewrite_model_if_needed(&mut out, LANE_MODEL);
    crate::codec::json::legacy::to_vec(&out).expect("serializes")
}

/// The production RESPONSE translate steps for the openai→anthropic lane, byte-for-byte, with the
/// synthesized `id` normalized to `FIXED_ID` after a shape assertion.
fn translate_response_o2a(body: &str) -> Vec<u8> {
    let anthropic =
        crate::codec::proto_codec::protocol_for("anthropic").expect("anthropic protocol");
    let openai = crate::codec::proto_codec::protocol_for("openai").expect("openai protocol");
    let v: serde_json::Value =
        crate::codec::json::legacy::parse(body.as_bytes()).expect("valid corpus JSON");
    let ir = openai
        .reader()
        .read_response(crate::codec::test_host::HOST, &v)
        .expect("reads");
    let mut resp = ir;
    crate::codec::chat_handle::chat_prepare_for_ingress(&mut resp, "anthropic", FIXED_NOW).unwrap();
    let ir = resp;
    let mut out = anthropic
        .writer()
        .write_response(crate::codec::test_host::HOST, &ir);
    anthropic
        .writer()
        .inject_response_metrics(&mut out, Some(123));

    let obj = out.as_object_mut().expect("response object");
    let id = obj
        .get("id")
        .and_then(|i| i.as_str())
        .expect("id present")
        .to_string();
    assert!(
        id.starts_with("msg_01")
            && id.len() == 30
            && id.as_bytes()[6..].iter().all(|b| b.is_ascii_alphanumeric()),
        "synthesized anthropic id must keep the native msg_01<24 base62> shape, got {id:?}"
    );
    obj.insert("id".to_string(), serde_json::json!(FIXED_ID));
    crate::codec::json::legacy::to_vec(&out).expect("serializes")
}

/// Corpus of representative anthropic REQUEST bodies (the ingress dialect): plain chat, multi-turn
/// with sampling controls, system array + cache breakpoints + images, tool use round-trip, thinking
/// ask + metadata carry, unmodeled extras (cleared cross-protocol), and degenerate content shapes.
pub const REQUEST_CORPUS: &[(&str, &str)] = &[
    (
        "req_a2o_plain.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":256,"messages":[{"role":"user","content":"Hello, world"}]}"#,
    ),
    (
        "req_a2o_multi_turn.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":1024,"temperature":0.7,"top_p":0.9,"stop_sequences":["END","STOP"],"stream":true,"system":"You are terse.","messages":[{"role":"user","content":"What is 2+2?"},{"role":"assistant","content":"4"},{"role":"user","content":[{"type":"text","text":"And squared?"}]}]}"#,
    ),
    (
        "req_a2o_system_array_images.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":512,"system":[{"type":"text","text":"Be helpful.","cache_control":{"type":"ephemeral"}},{"type":"text","text":"Cite sources."}],"messages":[{"role":"user","content":[{"type":"text","text":"Describe these."},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8="}},{"type":"image","source":{"type":"url","url":"https://example.com/cat.png"}}]}]}"#,
    ),
    (
        "req_a2o_tools.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":2048,"tools":[{"name":"get_weather","description":"Get weather","input_schema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]},"cache_control":{"type":"ephemeral"}}],"tool_choice":{"type":"tool","name":"get_weather","disable_parallel_tool_use":true},"messages":[{"role":"user","content":"Weather in Paris?"},{"role":"assistant","content":[{"type":"text","text":"Checking."},{"type":"tool_use","id":"toolu_01AAA","name":"get_weather","input":{"city":"Paris"}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01AAA","content":[{"type":"text","text":"18C "},{"type":"text","text":"sunny"}]}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01AAA","content":"plain string result","is_error":true}]}]}"#,
    ),
    (
        "req_a2o_thinking_metadata.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":8192,"top_k":40,"stream":true,"thinking":{"type":"enabled","budget_tokens":2048},"metadata":{"user_id":"user-1234"},"messages":[{"role":"user","content":"Think hard about prime numbers."}]}"#,
    ),
    (
        "req_a2o_extras_cleared.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":128,"service_tier":"auto","top_secret_extension":{"a":[1,2,3]},"messages":[{"role":"user","content":"hi"}]}"#,
    ),
    (
        "req_a2o_degenerate.json",
        r#"{"model":"claude-sonnet-4-20250514","max_tokens":64,"messages":[{"role":"assistant","content":""},{"role":"user","content":[{"type":"document","title":"x"},{"type":"text","text":"escape\" \\ ✓\nnewline"}]},{"role":"system","content":"late system turn"}]}"#,
    ),
];

/// Corpus of representative openai RESPONSE bodies (the egress dialect): plain completion,
/// tool_calls, cached usage details, reasoning content, multi-part array content, and a
/// usage-less/minimal body.
const RESPONSE_CORPUS: &[(&str, &str)] = &[
    (
        "resp_o2a_plain.json",
        r#"{"id":"chatcmpl-abc123","object":"chat.completion","created":1752000000,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":"Hello there!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16}}"#,
    ),
    (
        "resp_o2a_tool_calls.json",
        r#"{"id":"chatcmpl-def456","object":"chat.completion","created":1752000001,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_XYZ","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"Paris\"}"}},{"id":"call_ZZZ","type":"function","function":{"name":"get_time","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":50,"completion_tokens":20,"total_tokens":70}}"#,
    ),
    (
        "resp_o2a_cached_usage.json",
        r#"{"id":"chatcmpl-ghi789","object":"chat.completion","created":1752000002,"model":"gpt-4o-mini","system_fingerprint":"fp_44709d6fcb","choices":[{"index":0,"message":{"role":"assistant","content":"Cached reply"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"prompt_tokens_details":{"cached_tokens":80}}}"#,
    ),
    (
        "resp_o2a_reasoning.json",
        r#"{"id":"chatcmpl-jkl012","object":"chat.completion","created":1752000003,"model":"deepseek-r1","choices":[{"index":0,"message":{"role":"assistant","reasoning_content":"Let me think...","content":"42"},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":33,"total_tokens":42}}"#,
    ),
    (
        "resp_o2a_multipart.json",
        r#"{"id":"chatcmpl-mno345","object":"chat.completion","created":1752000004,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":[{"type":"text","text":"part one "},{"type":"text","text":"part two"},{"type":"refusal","refusal":"no thanks"}]},"finish_reason":"length"}],"usage":{"prompt_tokens":7,"completion_tokens":7,"total_tokens":14}}"#,
    ),
    (
        "resp_o2a_minimal.json",
        r#"{"id":"chatcmpl-pqr678","object":"chat.completion","created":1752000005,"model":"gpt-4o-mini","choices":[{"index":0,"message":{"role":"assistant","content":"ok \"quoted\" ✓"},"finish_reason":"stop"}]}"#,
    ),
];

#[test]
fn translate_parity_golden_request_anthropic_to_openai() {
    for (name, body) in REQUEST_CORPUS {
        let actual = translate_request_a2o(body);
        check_golden(name, &actual);
    }
}

#[test]
fn translate_parity_golden_response_openai_to_anthropic() {
    for (name, body) in RESPONSE_CORPUS {
        let actual = translate_response_o2a(body);
        check_golden(name, &actual);
    }
}

/// The original v1.5.5 corpus used malformed string arguments on its second call. An Anthropic
/// tool input is an object, so that original body is a conversion refusal, not a success golden.
#[test]
fn malformed_openai_tool_arguments_refuse_anthropic_conversion_without_inventing_input() {
    let valid = RESPONSE_CORPUS
        .iter()
        .find(|(name, _)| *name == "resp_o2a_tool_calls.json")
        .unwrap()
        .1;
    let mut body: serde_json::Value = serde_json::from_str(valid).unwrap();
    body["choices"][0]["message"]["tool_calls"][1]["function"]["arguments"] =
        serde_json::json!("not json");
    let openai = crate::codec::proto_codec::protocol_for("openai").unwrap();
    let anthropic = crate::codec::proto_codec::protocol_for("anthropic").unwrap();
    let mut ir = openai
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .unwrap();
    crate::codec::chat_handle::chat_prepare_for_ingress(&mut ir, "anthropic", FIXED_NOW).unwrap();
    let error = anthropic
        .writer()
        .try_write_response(crate::codec::test_host::HOST, &ir)
        .unwrap_err();
    assert_eq!(
        error.provider_signal.as_deref(),
        Some("Anthropic tool input must be a JSON object")
    );
    assert_eq!((ir.usage.input_tokens, ir.usage.output_tokens), (50, 20));
    let refused = anthropic
        .writer()
        .write_response(crate::codec::test_host::HOST, &ir);
    assert_eq!(refused["type"], "error", "{refused}");
    assert_eq!(refused["error"]["type"], "api_error", "{refused}");
    assert_eq!(
        refused["error"]["message"],
        "Anthropic tool input must be a JSON object"
    );
    assert!(
        refused.get("content").is_none() && refused.get("id").is_none(),
        "{refused}"
    );
}
