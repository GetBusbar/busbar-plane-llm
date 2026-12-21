// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! One attempt's far-end request.

use crate::codec_diagnostics;
use crate::common;
use codec_diagnostics::{diagnostic_texts, warnings};

use crate::common::tree::{self, json, JsonValueTrait, Map, Value};
use common::TestHost;

use crate::exchange::arrive::arrive;
use crate::exchange::arrive::Arrived;
use crate::exchange::attempt::*;
use crate::exchange::shaping::Shaping;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

fn shaping() -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "oai": { "protocol": "openai", "base_url": "https://api.example" },
            "responses": { "protocol": "responses", "base_url": "https://api.example" },
            "ant": { "protocol": "anthropic", "base_url": "https://anthropic.example" },
            "ant-key": { "protocol": "anthropic", "base_url": "https://az.example", "auth": "api-key" },
            "ant-bearer": { "protocol": "anthropic", "base_url": "https://b.example", "auth": "bearer" },
            "goo": { "protocol": "gemini", "base_url": "https://gemini.example" },
            "fixed": { "protocol": "openai", "base_url": "https://x.example", "path": "/custom/chat" }
        },
        "models": {
            "gpt": { "provider": "oai" },
            "resp-model": { "provider": "responses" },
            "gpt-alias": { "provider": "oai", "upstream_model": "gpt-4o" },
            "claude": { "provider": "ant", "default_max_tokens": 321 },
            "claude-key": { "provider": "ant-key", "default_max_tokens": 321 },
            "claude-bearer": { "provider": "ant-bearer", "default_max_tokens": 321 },
            "gem": { "provider": "goo", "upstream_model": "gemini-pro" },
            "fixed": { "provider": "fixed" }
        },
        "pools": { "p": { "members": ["gpt", "claude"] } }
    })))
    .expect("reads")
}

fn head(pairs: &[(&'static str, &'static str)]) -> Vec<(&'static [u8], &'static [u8])> {
    pairs
        .iter()
        .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
        .collect()
}

fn arrived(target: &str, h: &[(&[u8], &[u8])], body: &str) -> Arrived {
    arrive("POST", target, h, body.as_bytes(), &()).expect("arrives")
}

fn field<'a>(r: &'a FarRequest, name: &str) -> Vec<&'a [u8]> {
    r.fields
        .iter()
        .filter(|(n, _)| n == name)
        .map(|(_, v)| v.as_slice())
        .collect()
}

#[test]
fn a_same_dialect_body_the_far_end_would_not_change_goes_out_as_the_callers_bytes() {
    let h = head(&[("content-type", "application/json")]);
    let body = r#"{"model":"gpt","messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert!(r.pristine);
    assert_eq!(
        r.body,
        body.as_bytes(),
        "byte for byte, whitespace and key order kept"
    );
    assert_eq!(r.verb, "POST");
    assert_eq!(r.target, "/v1/chat/completions");
}

#[test]
fn the_wire_model_is_written_when_it_differs() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt-alias","messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt-alias").expect("built");
    assert!(!r.pristine);
    let v: Value = tree::read(&r.body);
    assert_eq!(v["model"], "gpt-4o");

    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"z":1.50, "model":"gpt-alias","messages":[],"a":{"y":1,"x":2}}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt-alias").expect("built");
    assert_eq!(
        r.body,
        &br#"{"z":1.50, "model":"gpt-4o","messages":[],"a":{"y":1,"x":2}}"#[..]
    );
}

#[test]
fn mixed_case_json_content_type_still_rewrites_the_wire_model() {
    let head = head(&[("content-type", "Application/JSON; charset=utf-8")]);
    let arrival = arrived(
        "/v1/chat/completions",
        &head,
        r#"{"model":"gpt-alias","messages":[]}"#,
    );
    let request = build(HOST, &arrival, &head, &shaping(), "p", "gpt-alias").expect("built");
    assert_eq!(request.body, &br#"{"model":"gpt-4o","messages":[]}"#[..]);
}

#[test]
fn a_cross_dialect_request_is_written_in_the_far_ends_dialect() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"claude","messages":[{"role":"user","content":"hi"}]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    assert!(!r.pristine);
    assert_eq!(r.target, "/v1/messages");
    let v: Value = tree::read(&r.body);
    assert_eq!(v["model"], "claude");
    assert_eq!(
        v["max_tokens"], 321,
        "the lane's own default, the far end requires one"
    );
    assert_eq!(v["messages"][0]["role"], "user");
}

#[test]
fn chat_assistant_history_reaches_the_responses_lane_as_completed_output() {
    let settings = Shaping::from_settings(&tree::shared(&json!({
        "providers": {"upstream": {"protocol":"responses","base_url":"https://api.example"}},
        "models": {"m": {"provider":"upstream"}}
    })))
    .expect("Responses model");
    let headers = head(&[("content-type", "application/json")]);
    let incoming = arrived(
        "/v1/chat/completions",
        &headers,
        r#"{"model":"m","messages":[{"role":"user","content":"question"},{"role":"assistant","content":"answer"}]}"#,
    );
    let sent = build(HOST, &incoming, &headers, &settings, "p", "m").expect("built");
    assert_eq!(sent.target, "/v1/responses");
    let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
    let item = &body["input"][1];
    assert!(item["id"].as_str().unwrap().starts_with("msg_"));
    assert_eq!(item["role"], "assistant");
    assert_eq!(item["type"], "message");
    assert_eq!(item["status"], "completed");
    assert_eq!(
        item["content"],
        serde_json::json!([{
            "type":"output_text", "text":"answer", "annotations":[], "logprobs":[]
        }])
    );
}

#[test]
fn anthropic_cache_prewarming_requires_an_anthropic_egress() {
    use crate::exchange::shaping::FarShape;
    use crate::sdk::operation::OpVerb;
    use crate::settings::{DEFAULT_MAX_TOKENS, DEFAULT_REASONING_BUDGETS};

    let translate = |egress: &'static str, raw: &'static [u8], body: Option<&serde_json::Value>| {
        translate_request(
            HOST,
            "anthropic",
            "/v1/messages",
            OpVerb::CHAT,
            FarShape {
                dialect: egress,
                wire_model: "claude",
                default_max_tokens: Some(321),
                prompt_caching: true,
                caps: Default::default(),
                path_base: None,
            },
            DEFAULT_MAX_TOKENS,
            DEFAULT_REASONING_BUDGETS,
            false,
            body.map(crate::codec::proto_codec::DocBuf::of_tree)
                .as_ref()
                .and_then(crate::codec::proto_codec::DocBuf::doc),
            "application/json",
            raw,
        )
        .outcome
    };
    let prewarm =
        r#"{ "model":"claude", "messages":[{"role":"user","content":"hi"}], "max_tokens":0 }"#;
    let body = serde_json::from_str(prewarm).unwrap();
    for parsed_body in [Some(&body), None] {
        for egress in ["openai", "responses", "gemini", "bedrock", "cohere"] {
            let refusal = translate(egress, prewarm.as_bytes(), parsed_body)
                .expect_err("the request opts out of generation");
            assert_eq!(refusal.status, 400, "{egress}");
            assert_eq!(refusal.envelope, "anthropic");
            assert!(refusal.message.contains("max_tokens: 0"), "{refusal:?}");
            assert!(refusal.message.ends_with(egress), "{refusal:?}");
            assert_eq!(refusal.audit.as_deref(), Some(refusal.message.as_ref()));
        }
        let native = translate("anthropic", prewarm.as_bytes(), parsed_body).expect("native relay");
        assert!(native.pristine);
        assert_eq!(native.bytes, prewarm.as_bytes());
    }

    for (raw, expected) in [
        (
            r#"{"model":"claude","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#,
            Some(16),
        ),
        (
            r#"{"model":"claude","messages":[{"role":"user","content":"hi"}]}"#,
            None,
        ),
    ] {
        let body = serde_json::from_str(raw).unwrap();
        let translated = translate("openai", raw.as_bytes(), Some(&body)).expect("ordinary chat");
        let body: serde_json::Value = serde_json::from_slice(&translated.bytes).unwrap();
        assert_eq!(
            body.get("max_tokens"),
            expected.map(serde_json::Value::from).as_ref()
        );
    }
}

#[test]
fn a_same_dialect_caller_s_fields_all_go_out_but_the_governed_ones() {
    let h = head(&[
        ("content-type", "application/json"),
        ("anthropic-version", "2023-06-01"),
        ("anthropic-beta", "a"),
        ("anthropic-beta", "b"),
        ("X-Client-Trace", "abc"),
        ("authorization", "Bearer never-forwarded"),
        ("x-api-key", "never-forwarded"),
    ]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude","max_tokens":5,"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    let names: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "anthropic-version",
            "content-type",
            "user-agent",
            "accept",
            "anthropic-beta",
            "anthropic-beta",
            "x-client-trace"
        ],
        "busbar's own fields at their positions (the caller's values where it sent one), then every \
         other caller field but the credential, as 1.5.5's header map laid them"
    );
    assert_eq!(
        field(&r, "user-agent"),
        [b"Anthropic/Python 0.39.0".as_slice()],
        "a caller that sent no user-agent: the native client's (1.5.5's bytes, Q10)"
    );
    assert_eq!(field(&r, "accept"), [b"application/json".as_slice()]);
    assert_eq!(
        field(&r, "anthropic-beta"),
        [b"a".as_slice(), b"b".as_slice()]
    );
    assert_eq!(field(&r, "x-client-trace"), [b"abc".as_slice()]);
}

#[test]
fn the_caller_s_value_replaces_busbar_s_native_default() {
    let h = head(&[
        ("content-type", "application/json"),
        ("user-agent", "my-sdk/1.0"),
    ]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude","max_tokens":5,"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    assert_eq!(field(&r, "user-agent"), [b"my-sdk/1.0".as_slice()]);
}

#[test]
fn the_caller_s_tenant_selectors_never_go_out() {
    let h = head(&[
        ("content-type", "application/json"),
        ("OpenAI-Organization", "org-caller"),
        ("OpenAI-Project", "proj-caller"),
    ]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(field(&r, "openai-organization").len(), 0);
    assert_eq!(field(&r, "openai-project").len(), 0);
}

#[test]
fn a_translated_route_forwards_no_caller_field() {
    let h = head(&[
        ("content-type", "application/json"),
        ("anthropic-beta", "a"),
        ("openai-beta", "assistants=v2"),
        ("x-client-trace", "abc"),
    ]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude","max_tokens":5,"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    let names: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["content-type", "user-agent", "accept"]);
    assert_eq!(
        field(&r, "user-agent"),
        [b"OpenAI/Python 1.54.0".as_slice()],
        "written in the far dialect, as its native client"
    );
}

#[test]
fn a_same_dialect_unknown_body_member_goes_out() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt-alias","messages":[],"x_vendor_flag":true}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt-alias").expect("built");
    let v: Value = tree::read(&r.body);
    assert_eq!(v["model"], "gpt-4o", "the mapped model");
    assert_eq!(v["x_vendor_flag"], true, "the unknown member, unchanged");
}

/// A body-model caller that smuggles busbar's own array-stream router key into its body is not a
/// JSON-array caller (only a path-model arrival's URL makes one), and the key never reaches the far
/// end: 1.5.5 stripped every dialect's router key before every upstream call (v1.5.5
/// `crates/busbar/src/proxy/wire.rs` `strip_router_shim_keys`; the retired legacy cover
/// `test_gemini_json_array_shim_ignored_for_body_model_ingress`).
#[test]
fn a_body_model_callers_smuggled_router_key_never_reaches_the_far_end() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","stream":true,"__busbar_gemini_json_array":true,"messages":[]}"#,
    );
    assert!(
        !a.path_model.as_ref().is_some_and(|p| p.json_array),
        "a body key never makes a JSON-array caller"
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert!(!r.pristine, "the router key is a governed member");
    let v: Value = tree::read(&r.body);
    assert!(v.get("__busbar_gemini_json_array").is_none(), "{v}");
    assert_eq!(
        v["stream"], true,
        "a body-model far end keeps the caller's stream"
    );
}

#[test]
fn a_translated_route_drops_a_member_the_far_dialect_cannot_carry() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"claude","messages":[{"role":"user","content":"hi"}],"x_vendor_flag":true}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    let v: Value = tree::read(&r.body);
    assert!(v.get("x_vendor_flag").is_none());
}

#[test]
fn a_streamed_request_asks_a_far_end_that_reports_usage_only_when_asked() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","stream":true,"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(
        r.body,
        &br#"{"stream_options":{"include_usage":true},"model":"gpt","stream":true,"messages":[]}"#
            [..]
    );
    assert_eq!(field(&r, "accept"), [b"text/event-stream".as_slice()]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","stream":true,"stream_options":7,"messages":[]}"#,
    );
    let refused = build(HOST, &a, &h, &shaping(), "p", "gpt").expect_err("refused");
    assert_eq!(refused.status, 400);
    assert_eq!(refused.message, DETAIL_STREAM_OPTIONS_NOT_OBJECT);
}

#[test]
fn the_far_ends_path_is_its_dialects_own_or_the_providers_fixed_one() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gem","stream":true,"messages":[{"role":"user","content":"x"}]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gem").expect("built");
    assert!(
        r.target.contains("gemini-pro") && r.target.contains("streamGenerateContent"),
        "{}",
        r.target
    );
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"fixed","messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "fixed").expect("built");
    assert_eq!(r.target, "/custom/chat");
}

#[test]
fn a_path_outside_the_unreserved_set_is_percent_encoded_on_the_wire_and_twice_for_a_signature() {
    assert_eq!(
        wire_and_canonical_path("/model/a.b-c_d~e/converse"),
        (
            "/model/a.b-c_d~e/converse".to_string(),
            "/model/a.b-c_d~e/converse".to_string()
        )
    );
    assert_eq!(
        wire_and_canonical_path("/model/x:0/converse?q=1"),
        (
            "/model/x%3A0/converse?q=1".to_string(),
            "/model/x%253A0/converse".to_string()
        )
    );
}

#[test]
fn a_member_the_generation_does_not_hold_is_the_callers_500() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","messages":[]}"#,
    );
    let refused = build(HOST, &a, &h, &shaping(), "p", "nobody").expect_err("refused");
    assert_eq!((refused.status, refused.envelope), (500, "openai"));
    assert_eq!(refused.message, DETAIL_INTERNAL_ERROR);
}

#[test]
fn the_usage_ask_is_a_splice_after_the_opening_brace_or_in_place() {
    let out = try_inject_stream_include_usage(br#" {"a":1}"#.to_vec()).expect("asked");
    assert_eq!(out, br#" {"stream_options":{"include_usage":true},"a":1}"#);
    let out =
        try_inject_stream_include_usage(br#"{"stream_options":null}"#.to_vec()).expect("asked");
    assert_eq!(out, br#"{"stream_options":{"include_usage":true}}"#);
    let out = try_inject_stream_include_usage(br#"{"z":1, "stream_options":{"b":2}}"#.to_vec())
        .expect("asked");
    assert_eq!(
        out,
        br#"{"z":1, "stream_options":{"include_usage":true,"b":2}}"#
    );
    let out = try_inject_stream_include_usage(b"[1]".to_vec()).expect_err("array");
    assert_eq!(out, b"[1]");
    assert!(try_inject_stream_include_usage(br#"{"stream_options":"x"}"#.to_vec()).is_err());
}

/// BUSBAR IS INVISIBLE TO UPSTREAMS, THE URL TOO: a same-dialect attempt carries the caller's own
/// query, in its order and spelling, but the dialect's governed credential parameters and the ones
/// the target already sets (busbar's own stream framing); a translated attempt carries none.
#[test]
fn the_callers_query_goes_out_on_a_same_dialect_attempt() {
    assert_eq!(
        with_caller_query(
            "gemini",
            "/v1beta/models/m:streamGenerateContent?alt=sse",
            "key=secret&alt=json&trace=a%2Fb"
        ),
        Some("/v1beta/models/m:streamGenerateContent?alt=sse&trace=a%2Fb".to_string())
    );
    assert_eq!(
        with_caller_query("openai", "/v1/chat/completions", "trace=1&beta=true"),
        Some("/v1/chat/completions?trace=1&beta=true".to_string())
    );
    assert_eq!(with_caller_query("gemini", "/x", "key=secret"), None);
    let h = head(&[("content-type", "application/json")]);
    let a = arrive(
        "POST",
        "/v1/messages?beta=true",
        &h,
        br#"{"model":"claude","max_tokens":5,"messages":[]}"#,
        &(),
    )
    .expect("arrives");
    let same = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    assert_eq!(same.target, "/v1/messages?beta=true");
    let crossed = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(crossed.target, "/v1/chat/completions");

    let response = arrive(
        "POST",
        "/v1/responses?beta=true",
        &h,
        br#"{"model":"resp-model","input":"hello"}"#,
        &(),
    )
    .expect("Responses beta arrives");
    let native =
        build(HOST, &response, &h, &shaping(), "p", "resp-model").expect("Responses upstream");
    assert_eq!(native.target, "/v1/responses?beta=true");
}

/// A signed dialect's attempt carries no caller query until its signer signs the canonical query
/// (never a query the signature omits).
#[test]
fn a_signed_dialects_attempt_carries_no_query_yet() {
    assert_eq!(
        with_caller_query("bedrock", "/model/m/converse", "trace=1"),
        None
    );
}

/// A path-model same-dialect relay sends the caller's bytes: the `model` and `stream` the arrival
/// carried for routing come back out by byte splices, so key order, spacing and a member busbar has
/// never heard of all reach the far end as the caller wrote them (DIALECT FIDELITY).
#[test]
fn a_path_model_same_dialect_request_reaches_the_far_end_as_the_caller_wrote_it() {
    let h = head(&[("content-type", "application/json")]);
    let body = "{ \"zz_never_heard_of\": {\"b\":1,\"a\":2},\n  \"contents\": [ {\"parts\":[{\"text\":\"hi\"}]} ], \"n\": 1.50 }";
    let a = arrive(
        "POST",
        "/v1beta/models/gemini-pro:streamGenerateContent?alt=sse",
        &h,
        body.as_bytes(),
        &(),
    )
    .expect("arrives");
    let r = build(HOST, &a, &h, &shaping(), "p", "gem").expect("built");
    assert_eq!(String::from_utf8_lossy(&r.body), body);
}

/// A conversation history carrying a `custom` tool call (a type the IR does not model) is relayed
/// byte-identical within one dialect.
#[test]
fn a_history_with_a_custom_tool_call_relays_byte_identical() {
    let h = head(&[("content-type", "application/json")]);
    let body = r#"{"model":"gpt","messages":[{"role":"user","content":"go"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_c","type":"custom","custom":{"name":"grammar","input":"x = 1"}}]},{"role":"tool","tool_call_id":"call_c","content":"ok"}],"tools":[{"type":"custom","custom":{"name":"grammar"}}]}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(String::from_utf8_lossy(&r.body), body);
}

/// TENANT SELECTORS COME FROM BUSBAR'S CONFIG: a provider's `OpenAI-Organization` /
/// `OpenAI-Project` options (forced) ride every far request, and a caller's own never do.
#[test]
fn the_providers_tenant_goes_out_and_the_callers_does_not() {
    let shaping = Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "oai": {
                "protocol": "openai",
                "base_url": "https://api.example",
                "OpenAI-Organization": "org-cfg",
                "openai-project": "proj-cfg"
            }
        },
        "models": { "gpt": { "provider": "oai" } },
        "pools": { "p": { "members": ["gpt"] } }
    })))
    .expect("reads");
    let h = head(&[
        ("content-type", "application/json"),
        ("openai-organization", "org-caller"),
    ]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping, "p", "gpt").expect("built");
    assert_eq!(field(&r, "openai-organization"), [b"org-cfg".as_slice()]);
    assert_eq!(field(&r, "openai-project"), [b"proj-cfg".as_slice()]);
}

/// THE DIALECT'S STATIC FIELDS (anthropic declares
/// `anthropic-version`, written verbatim; byte-identical upstream requests): a caller that sends no
/// field of its own still reaches an anthropic far end with the pinned version and the native
/// client's user-agent, same-dialect or translated; under an operator's `auth: api-key` override,
/// whose scheme declares no static field, none goes out; `auth: bearer` is the dialect's own scheme
/// and keeps it.
#[test]
fn no_client_header_leaves_egress_unchanged() {
    let none = head(&[]);
    let body = r#"{"model":"claude","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/messages", &none, body);
    let r = build(HOST, &a, &none, &shaping(), "p", "claude").expect("built");
    assert_eq!(field(&r, "anthropic-version"), [b"2023-06-01".as_slice()]);
    assert_eq!(
        field(&r, "user-agent"),
        [b"Anthropic/Python 0.39.0".as_slice()]
    );
    let names: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        ["anthropic-version", "content-type", "user-agent", "accept"]
    );

    let openai = r#"{"model":"claude","messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/chat/completions", &none, openai);
    let r = build(HOST, &a, &none, &shaping(), "p", "claude").expect("built");
    assert_eq!(
        field(&r, "anthropic-version"),
        [b"2023-06-01".as_slice()],
        "a translated route into anthropic carries it too"
    );

    let a = arrived("/v1/messages", &none, &body.replace("claude", "claude-key"));
    let r = build(HOST, &a, &none, &shaping(), "p", "claude-key").expect("built");
    assert_eq!(
        field(&r, "anthropic-version"),
        [b"2023-06-01".as_slice()],
        "a lane whose provider binds its own credential still speaks the pinned version (core presents the credential)"
    );
    let a = arrived(
        "/v1/messages",
        &none,
        &body.replace("claude", "claude-bearer"),
    );
    let r = build(HOST, &a, &none, &shaping(), "p", "claude-bearer").expect("built");
    assert_eq!(field(&r, "anthropic-version"), [b"2023-06-01".as_slice()]);

    let own = head(&[("anthropic-version", "2024-01-01")]);
    let a = arrived("/v1/messages", &own, body);
    let r = build(HOST, &a, &own, &shaping(), "p", "claude").expect("built");
    assert_eq!(
        field(&r, "anthropic-version"),
        [b"2024-01-01".as_slice()],
        "the same-dialect caller's own value wins"
    );

    let a = arrived(
        "/v1/chat/completions",
        &none,
        &openai.replace("claude", "gpt"),
    );
    let r = build(HOST, &a, &none, &shaping(), "p", "gpt").expect("built");
    assert!(
        field(&r, "anthropic-version").is_empty(),
        "openai declares none"
    );
}

/// THE PREVIOUS RELEASE'S HEADER-MAP ORDER (oracle `egress.auth|cred-identity|*`, `route.529|*`): a
/// same-dialect caller's own fields lie over busbar's as a header map lays them, one position per
/// name: a name busbar writes (its static field, `content-type`, `user-agent`, `accept`) keeps
/// busbar's position and takes the caller's value, a new name is appended in the caller's order,
/// and a repeated name keeps every value at its position.
#[test]
fn a_same_dialect_callers_fields_keep_busbars_positions() {
    let h = head(&[
        ("user-agent", "first"),
        ("accept", "application/json"),
        ("anthropic-version", "2023-06-01"),
        ("content-type", "application/json"),
        ("x-trace", "a"),
        ("x-span", "other"),
        ("User-Agent", "second"),
        ("X-Trace", "a"),
        ("x-trace", "b"),
    ]);
    let body = r#"{"model":"claude","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/messages", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    let names: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "anthropic-version",
            "content-type",
            "user-agent",
            "user-agent",
            "accept",
            "x-trace",
            "x-trace",
            "x-trace",
            "x-span"
        ]
    );
    assert_eq!(
        field(&r, "user-agent"),
        [b"first".as_slice(), b"second".as_slice()]
    );
    assert_eq!(
        field(&r, "x-trace"),
        [b"a".as_slice(), b"a".as_slice(), b"b".as_slice()]
    );
}

/// THE `accept` FIELD IS BUSBAR'S OWN (1.5.5's bytes: the oracle's same-dialect cells, e.g.
#[test]
fn a_same_dialect_callers_accept_never_replaces_busbars_own() {
    let h = head(&[("accept", "*/*"), ("x-trace", "a")]);
    let body = r#"{"model":"gpt","messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(field(&r, "accept"), [b"application/json".as_slice()]);
    assert_eq!(field(&r, "x-trace"), [b"a".as_slice()]);
    let streamed = r#"{"model":"gpt","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/chat/completions", &h, streamed);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(field(&r, "accept"), [b"text/event-stream".as_slice()]);
}

use crate::codec::cells::IngressReject;
use crate::exchange::reply::whole::{self, WholeCtx, WholeEnd};
use crate::exchange::shaping::Lane;
use crate::sdk::operation::OpVerb;

/// The six dialects a far end speaks.
const DIALECTS: [&str; 6] = [
    "openai",
    "anthropic",
    "gemini",
    "cohere",
    "bedrock",
    "responses",
];

/// One provider of `dialect` serving one model `member` (sent as `wire` when given), in pool `p`;
/// `provider_extra` are further provider settings (`path`, `path_base`, `OpenAI-Organization`, ...).
fn one_lane(
    dialect: &str,
    member: &str,
    wire: Option<&str>,
    provider_extra: &[(&str, &str)],
) -> Shaping {
    let mut provider = Map::new();
    provider.insert("protocol".to_owned(), json!(dialect));
    provider.insert("base_url".to_owned(), json!("https://far.example"));
    for (k, v) in provider_extra {
        provider.insert((*k).to_owned(), json!(v));
    }
    let mut model = Map::new();
    model.insert("provider".to_owned(), json!("far"));
    if let Some(w) = wire {
        model.insert("upstream_model".to_owned(), json!(w));
    }
    let mut models = Map::new();
    models.insert(member.to_owned(), json!(model));
    Shaping::from_settings(&tree::shared(&json!({
        "providers": { "far": json!(provider) },
        "models": json!(models),
        "pools": { "p": { "members": [member] } }
    })))
    .expect("reads")
}

fn far_json(r: &FarRequest) -> Value {
    tree::read(&r.body)
}

#[test]
fn gemini_transcription_translates_later_content_and_preserves_leading_intent() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "m", Some("whisper-1"), &[]);
    let a = arrived(
        "/v1beta/models/m:generateContent",
        &h,
        r#"{
            "contents": [
                {"parts":[{"text":"Translate the following audio into English text."},
                          {"text":"Keep speaker labels."}]},
                {"parts":[{"inlineD\u0061ta":{"mimeType":"Audio/WAV","data":"UklGRmZpeHR1cmU="}},
                          {"text":"Keep accents."}]}
            ]
        }"#,
    );
    let far = build(HOST, &a, &h, &s, "p", "m").expect("translation comes from later content");
    assert_eq!(far.target, "/v1/audio/translations");
    let multipart = std::str::from_utf8(&far.body).expect("fixture audio bytes are ASCII");
    assert!(multipart.contains("name=\"prompt\"\r\n\r\nKeep speaker labels.\nKeep accents.\r\n"));
    assert!(multipart.contains("Content-Type: Audio/WAV\r\n\r\nRIFFfixture\r\n"));
}

#[test]
fn gemini_transcription_declines_two_clips_only_when_translating() {
    let h = head(&[("content-type", "application/json")]);
    let openai = one_lane("openai", "m", Some("whisper-1"), &[]);
    let gemini = one_lane("gemini", "m", Some("gemini-wire"), &[]);
    let body = r#"{"contents":[
        {"parts":[{"inlineData":{"mimeType":"Audio/WAV","data":"YQ=="}}]},
        {"parts":[{"inline_data":{"mime_type":"audio/mpeg","data":"Yg=="}}]}
    ]}"#;
    let a = arrived("/v1beta/models/m:generateContent", &h, body);
    assert_eq!(a.operation, crate::sdk::operation::OpVerb::TRANSCRIPTION);
    let refused = build(HOST, &a, &h, &openai, "p", "m").expect_err("one-clip adapter");
    assert_eq!((refused.status, refused.envelope), (400, "gemini"));

    let far = build(HOST, &a, &h, &gemini, "p", "m").expect("native Gemini takes both clips");
    assert_eq!(far.target, "/v1beta/models/gemini-wire%3AgenerateContent");
    assert_eq!(far.body.as_ref(), body.as_bytes());
}

/// Rehomes `crates/busbar-llm/src/engine/tests/client_header_forwarding_tests.rs::same_dialect_anthropic_forwards_every_client_header`.
#[test]
fn a_same_dialect_anthropic_callers_own_version_beta_and_trace_go_out() {
    let h = head(&[
        ("content-type", "application/json"),
        (
            "anthropic-beta",
            "prompt-caching-2024-07-31,message-batches-2024-09-24",
        ),
        ("anthropic-version", "2020-01-01-clienttest"),
        ("x-client-trace", "abc"),
    ]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude","messages":[{"role":"user","content":"hi"}],"max_tokens":100}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    assert_eq!(
        field(&r, "anthropic-version"),
        [b"2020-01-01-clienttest".as_slice()],
        "the caller's version wins over busbar's 2023-06-01"
    );
    assert_eq!(
        field(&r, "anthropic-beta"),
        [b"prompt-caching-2024-07-31,message-batches-2024-09-24".as_slice()]
    );
    assert_eq!(field(&r, "x-client-trace"), [b"abc".as_slice()]);
}

/// Rehomes `crates/busbar-llm/src/engine/tests/client_header_forwarding_tests.rs::same_dialect_openai_forwards_headers_and_unknown_body_fields`.
#[test]
fn a_same_dialect_openai_callers_fields_and_unknown_member_go_out() {
    let h = head(&[
        ("content-type", "application/json"),
        ("openai-beta", "assistants=v2"),
        ("x-client-trace", "abc"),
        ("user-agent", "OpenAI/Python 9.9.9"),
    ]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","messages":[{"role":"user","content":"hi"}],"x_vendor_flag":true}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    assert_eq!(field(&r, "openai-beta"), [b"assistants=v2".as_slice()]);
    assert_eq!(field(&r, "x-client-trace"), [b"abc".as_slice()]);
    assert_eq!(
        field(&r, "user-agent"),
        [b"OpenAI/Python 9.9.9".as_slice()],
        "the caller's user-agent wins over busbar's native default"
    );
    assert_eq!(far_json(&r)["x_vendor_flag"], json!(true));
}

/// Rehomes `crates/busbar-llm/src/engine/tests/client_header_forwarding_tests.rs::neutral_apply_replaces_then_appends`.
#[test]
fn a_callers_two_values_replace_busbars_default_then_append() {
    let h = head(&[
        ("content-type", "application/json"),
        ("user-agent", "first"),
        ("user-agent", "second"),
    ]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude","max_tokens":5,"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    assert_eq!(
        field(&r, "user-agent"),
        [b"first".as_slice(), b"second".as_slice()]
    );
    let names: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "anthropic-version",
            "content-type",
            "user-agent",
            "user-agent",
            "accept"
        ],
        "busbar's position, the caller's values"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/client_header_forwarding_tests.rs::the_tenant_comes_from_config_never_from_the_caller`.
#[test]
fn the_tenant_comes_from_config_on_every_route_and_never_from_the_caller() {
    let caller = |ct: &'static str| {
        head(&[
            ("content-type", ct),
            ("openai-organization", "org-caller"),
            ("openai-project", "proj-caller"),
        ])
    };
    let tenant = [
        ("OpenAI-Organization", "org-cfg"),
        ("OpenAI-Project", "proj-cfg"),
    ];
    let seen = |r: &FarRequest| {
        (
            field(r, "openai-organization")
                .first()
                .map(|v| String::from_utf8_lossy(v).into_owned()),
            field(r, "openai-project")
                .first()
                .map(|v| String::from_utf8_lossy(v).into_owned()),
        )
    };
    let configured = (Some("org-cfg".to_string()), Some("proj-cfg".to_string()));
    let openai_body = r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}]}"#;
    let anthropic_body =
        r#"{"model":"test-model","messages":[{"role":"user","content":"hi"}],"max_tokens":100}"#;
    let h = caller("application/json");

    let s = one_lane("openai", "test-model", None, &tenant);
    let a = arrived("/v1/chat/completions", &h, openai_body);
    let r = build(HOST, &a, &h, &s, "p", "test-model").expect("built");
    assert_eq!(seen(&r), configured, "openai caller, openai lane");

    let a = arrived("/v1/messages", &h, anthropic_body);
    let r = build(HOST, &a, &h, &s, "p", "test-model").expect("built");
    assert_eq!(seen(&r), configured, "anthropic caller, openai lane");

    let s = one_lane("openai", "test-model", None, &[]);
    let a = arrived("/v1/chat/completions", &h, openai_body);
    let r = build(HOST, &a, &h, &s, "p", "test-model").expect("built");
    assert_eq!(seen(&r), (None, None), "openai lane, no tenant configured");

    let refused = Shaping::from_settings(&tree::shared(&json!({
        "providers": { "far": {
            "protocol": "anthropic",
            "OpenAI-Organization": "org-cfg"
        } },
        "models": { "test-model": { "provider": "far" } },
        "pools": { "p": { "members": ["test-model"] } }
    })))
    .expect_err("an anthropic provider takes no OpenAI selector");
    assert!(
        refused.contains("unknown key `OpenAI-Organization`"),
        "{refused}"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/egress_target_tests.rs::egress_targets_match_reference_composition_all_protocols`.
#[test]
fn every_dialects_chat_target_is_its_released_path_both_stream_intents() {
    let h = head(&[("content-type", "application/json")]);
    let table: [(&str, bool, &str, &str); 12] = [
        (
            "openai",
            false,
            "/v1/chat/completions",
            "/v1/chat/completions",
        ),
        (
            "openai",
            true,
            "/v1/chat/completions",
            "/v1/chat/completions",
        ),
        ("anthropic", false, "/v1/messages", "/v1/messages"),
        ("anthropic", true, "/v1/messages", "/v1/messages"),
        (
            "gemini",
            false,
            "/v1beta/models/m-1%3AgenerateContent",
            "/v1beta/models/m-1%253AgenerateContent",
        ),
        (
            "gemini",
            true,
            "/v1beta/models/m-1%3AstreamGenerateContent?alt=sse",
            "/v1beta/models/m-1%253AstreamGenerateContent",
        ),
        ("cohere", false, "/v2/chat", "/v2/chat"),
        ("cohere", true, "/v2/chat", "/v2/chat"),
        (
            "bedrock",
            false,
            "/model/m-1/converse",
            "/model/m-1/converse",
        ),
        (
            "bedrock",
            true,
            "/model/m-1/converse-stream",
            "/model/m-1/converse-stream",
        ),
        ("responses", false, "/v1/responses", "/v1/responses"),
        ("responses", true, "/v1/responses", "/v1/responses"),
    ];
    for (dialect, stream, wire, canonical) in table {
        let s = one_lane(dialect, "m-1", None, &[]);
        let body = format!(
            r#"{{"model":"m-1","stream":{stream},"messages":[{{"role":"user","content":"hi"}}]}}"#
        );
        let a = arrived("/v1/chat/completions", &h, &body);
        let r = build(HOST, &a, &h, &s, "p", "m-1").unwrap_or_else(|e| panic!("{dialect}: {e:?}"));
        assert_eq!(r.target, wire, "{dialect} stream {stream}");
        let lane = s.lane("m-1").expect("the lane");
        let path = upstream_path(lane, OpVerb::CHAT, stream).expect("a path");
        assert_eq!(
            wire_and_canonical_path(&path),
            (wire.to_string(), canonical.to_string()),
            "{dialect} stream {stream}"
        );
    }
}

#[test]
fn a_native_bedrock_invoke_encodes_the_model_as_one_path_segment() {
    let s = one_lane(
        "bedrock",
        "embedding",
        Some("arn:aws:bedrock:us-east-1::foundation-model/amazon.titan-embed-text-v2:0"),
        &[],
    );
    let h = head(&[("content-type", "application/json")]);
    let a = arrived("/model/embedding/invoke", &h, r#"{"inputText":"hi"}"#);
    let r = build(HOST, &a, &h, &s, "p", "embedding").expect("built");
    assert_eq!(
        r.target,
        "/model/arn%3Aaws%3Abedrock%3Aus-east-1%3A%3Afoundation-model%2Famazon.titan-embed-text-v2%3A0/invoke"
    );
}

#[test]
fn a_wire_model_that_would_leave_its_path_segment_is_refused() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1beta/models/m:generateContent",
        &h,
        r#"{"contents":[{"parts":[{"text":"hi"}]}]}"#,
    );
    let invalid = "invalid model identifier for upstream URL path";
    for (wire, detail) in [
        ("../tunedModels?", invalid),
        ("a/b", DETAIL_MODEL_NOT_A_PATH_SEGMENT),
        ("x#y", invalid),
        ("..", invalid),
    ] {
        let s = one_lane("gemini", "m", Some(wire), &[]);
        let refused = build(HOST, &a, &h, &s, "p", "m").expect_err(wire);
        assert_eq!(
            (refused.status, refused.envelope),
            (400, "gemini"),
            "{wire}"
        );
        assert_eq!(refused.message, detail, "{wire}");
    }
    let base = [("path_base", "/v1/projects/x/publishers/anthropic/models")];
    let s = one_lane("anthropic", "m", Some("../../google/models/g"), &base);
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"m","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    let refused = build(HOST, &a, &h, &s, "p", "m").expect_err("vertex escape");
    assert_eq!(refused.status, 400);
}

#[test]
fn a_wire_model_with_a_slash_still_goes_out_where_the_path_does_not_name_it() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "m", Some("meta-llama/llama-3"), &[]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "m").expect("body-model far end");
    assert_eq!(r.target, "/v1/chat/completions");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/egress_target_tests.rs::egress_targets_honor_azure_path_override_with_query`.
#[test]
fn a_provider_path_with_a_query_is_the_target_verbatim() {
    let fixed = "/openai/deployments/gpt-4o/chat/completions?api-version=2024-06-01";
    let s = one_lane("openai", "gpt-4o", None, &[("path", fixed)]);
    let h = head(&[("content-type", "application/json")]);
    for stream in [false, true] {
        let body = format!(r#"{{"model":"gpt-4o","stream":{stream},"messages":[]}}"#);
        let a = arrived("/v1/chat/completions", &h, &body);
        let r = build(HOST, &a, &h, &s, "p", "gpt-4o").expect("built");
        assert_eq!(r.target, fixed, "stream {stream}");
    }
    let lane = s.lane("gpt-4o").expect("the lane");
    let path = upstream_path(lane, OpVerb::CHAT, false).expect("a path");
    assert_eq!(
        wire_and_canonical_path(&path),
        (
            fixed.to_string(),
            "/openai/deployments/gpt-4o/chat/completions".to_string()
        )
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_indistinguishability_tests.rs::test_egress_accept_matches_native_sdk`.
#[test]
fn every_far_end_reads_its_native_sdks_accept() {
    let h = head(&[("content-type", "application/json")]);
    for dialect in DIALECTS {
        let s = one_lane(dialect, "m-1", None, &[]);
        for stream in [false, true] {
            let body = format!(
                r#"{{"model":"m-1","stream":{stream},"messages":[{{"role":"user","content":"hi"}}]}}"#
            );
            let a = arrived("/v1/chat/completions", &h, &body);
            let r = build(HOST, &a, &h, &s, "p", "m-1").expect("built");
            let want: &[u8] = match (dialect, stream) {
                ("bedrock", true) => b"application/vnd.amazon.eventstream",
                (_, true) => b"text/event-stream",
                (_, false) => b"application/json",
            };
            assert_eq!(field(&r, "accept"), [want], "{dialect} stream {stream}");
        }
    }
    let refused = Shaping::from_settings(&tree::shared(&json!({
        "providers": { "far": { "protocol": "mystery", "base_url": "https://far.example" } },
        "models": { "m-1": { "provider": "far" } }
    })));
    assert!(refused.is_err(), "an unknown dialect is never a lane");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_indistinguishability_tests.rs::test_forward_once_cross_protocol_strips_source_only_extra_keys`.
#[test]
fn an_openai_callers_source_only_keys_never_reach_an_anthropic_far_end() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("anthropic", "claude-3", None, &[]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"leastbad","messages":[{"role":"user","content":"hi"}],"max_tokens":16,"logprobs":true,"top_logprobs":5,"n":1}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "claude-3").expect("the attempt goes out");
    let v = far_json(&r);
    let obj = v.as_object().expect("an object");
    for key in ["logprobs", "top_logprobs", "n"] {
        assert!(!obj.contains_key(key), "{key} leaked: {v}");
    }
    assert!(obj.contains_key("messages"), "{v}");
}

fn openai_ok_body() -> Vec<u8> {
    tree::bytes(&json!({
        "id": "chatcmpl-x",
        "object": "chat.completion",
        "model": "glm-4.5",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "hi there"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 3}
    }))
}

fn anthropic_ok_body() -> Vec<u8> {
    tree::bytes(&json!({
        "id": "msg_x",
        "type": "message",
        "role": "assistant",
        "model": "claude-x",
        "content": [{"type": "text", "text": "hi there"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 5, "output_tokens": 3}
    }))
}

fn whole_ctx<'a>(a: &'a Arrived, egress: &'a str, model: &'a str) -> WholeCtx<'a> {
    WholeCtx {
        ingress: a.dialect,
        egress,
        operation: a.operation,
        model,
        wants_stream: false,
        json_array: false,
        request: a.doc(),
        now_s: 1_752_000_000,
        elapsed_ms: Some(12),
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
        keeps_output: false,
    }
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_cohere_ingress_to_openai_backend`.
#[test]
fn a_cohere_caller_reaches_an_openai_far_end_and_back() {
    let h = head(&[
        ("content-type", "application/json"),
        ("authorization", "Bearer t"),
    ]);
    let s = one_lane("openai", "glm-4.5", None, &[]);
    let a = arrived(
        "/v2/chat",
        &h,
        r#"{"model":"co","messages":[{"role":"user","content":"hello"}]}"#,
    );
    assert_eq!(a.dialect, "cohere");
    let r = build(HOST, &a, &h, &s, "co", "glm-4.5").expect("built");
    assert_eq!(r.target, "/v1/chat/completions");
    let v = far_json(&r);
    assert!(v.get("messages").is_some_and(Value::is_array), "{v}");
    assert_eq!(v["model"], "glm-4.5");
    assert!(
        field(&r, "authorization").is_empty(),
        "the caller's credential never goes out"
    );
    let w = whole::translate(
        HOST,
        &whole_ctx(&a, "openai", "glm-4.5"),
        200,
        &openai_ok_body(),
    );
    assert_eq!(w.end, WholeEnd::Delivered, "{:?}", w.refused);
    assert_eq!(w.answer.status, 200);
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_responses_ingress_to_anthropic_backend`.
#[test]
fn a_responses_caller_reaches_an_anthropic_far_end_and_back() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("anthropic", "claude-x", None, &[]);
    let a = arrived(
        "/v1/responses",
        &h,
        r#"{"model":"re","input":"hello","max_tokens":16}"#,
    );
    assert_eq!(a.dialect, "responses");
    let r = build(HOST, &a, &h, &s, "re", "claude-x").expect("built");
    assert_eq!(r.target, "/v1/messages");
    let v = far_json(&r);
    assert!(v.get("messages").is_some_and(Value::is_array), "{v}");
    let w = whole::translate(
        HOST,
        &whole_ctx(&a, "anthropic", "claude-x"),
        200,
        &anthropic_ok_body(),
    );
    assert_eq!(w.end, WholeEnd::Delivered, "{:?}", w.refused);
    assert_eq!(w.answer.status, 200);
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_bedrock_same_protocol_passthrough_strips_shim_keys`.
#[test]
fn a_bedrock_same_dialect_relay_carries_no_routing_members() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("bedrock", "foo", None, &[("path", "/v1/messages")]);
    let body = r#"{"messages":[{"role":"user","content":[{"text":"hello"}]}]}"#;
    let a = arrived("/model/foo/converse", &h, body);
    let r = build(HOST, &a, &h, &s, "foo", "foo").expect("built");
    assert_eq!(r.target, "/v1/messages");
    let v = far_json(&r);
    assert!(v.get("model").is_none(), "{v}");
    assert!(v.get("stream").is_none(), "{v}");
    assert!(v.get("messages").is_some(), "{v}");
    assert_eq!(String::from_utf8_lossy(&r.body), body);
}

#[test]
fn bedrock_translation_omits_audio_only_turns_and_merges_surviving_turns() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("bedrock", "foo", None, &[]);
    let audio = json!({"type":"input_audio","input_audio":{"format":"wav","data":"AAA"}});
    let body = json!({"model":"foo","messages":[
        {"role":"user","content":[audio.clone()]},
        {"role":"user","content":[{"type":"text","text":"first"},audio.clone()]},
        {"role":"assistant","content":"reply"},
        {"role":"user","content":[audio]},
        {"role":"assistant","content":"continue"}
    ]});
    let a = arrived("/v1/chat/completions", &h, &body.to_string());
    let r = build(HOST, &a, &h, &s, "p", "foo").expect("translated");

    assert_eq!(
        far_json(&r)["messages"],
        json!([
            {"role":"user","content":[{"text":"first"}]},
            {"role":"assistant","content":[{"text":"reply"},{"text":"continue"}]}
        ])
    );
    assert_eq!(r.dropped_controls, ["messages[].content[]"]);
}

#[test]
fn bedrock_translation_refuses_when_audio_is_the_only_original_message_content() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("bedrock", "foo", None, &[]);
    let audio_turn = json!({
        "role":"user",
        "content":[{"type":"input_audio","input_audio":{"format":"wav","data":"AAA"}}]
    });
    for messages in [
        json!([audio_turn.clone()]),
        json!([{"role":"user","content":[]}, audio_turn]),
    ] {
        let body = json!({"model":"foo","messages":messages});
        let a = arrived("/v1/chat/completions", &h, &body.to_string());
        let (cap, subscriber) = warnings();
        let refused = crate::codec_diagnostics::with_default(&subscriber, || {
            build(HOST, &a, &h, &s, "p", "foo").expect_err("there is no representable turn")
        });
        assert_eq!(refused.status, 400);
        assert_eq!(refused.envelope, "openai");
        assert_eq!(
            refused.audit.as_deref(),
            Some("Bedrock Converse cannot represent any of the request's messages.")
        );
        let warnings = diagnostic_texts(&cap);
        assert!(
            warnings
                .iter()
                .any(|message| message.contains("dropping audio attachment on Bedrock egress")),
            "{warnings:?}"
        );
    }
}

#[test]
fn bedrock_translation_preserves_the_fallback_for_an_originally_empty_turn() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("bedrock", "foo", None, &[]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"foo","messages":[{"role":"user","content":[]}]}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "foo").expect("translated");
    assert_eq!(
        far_json(&r)["messages"],
        json!([{"role":"user","content":[{"text":""}]}])
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_gemini_json_array_shim_not_leaked_cross_protocol`.
#[test]
fn a_gemini_json_array_callers_router_key_never_reaches_a_body_model_far_end() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "foo", None, &[]);
    let a = arrived(
        "/v1beta/models/foo:streamGenerateContent",
        &h,
        r#"{"contents":[{"role":"user","parts":[{"text":"hello"}]}]}"#,
    );
    assert!(a.path_model.as_ref().is_some_and(|p| p.json_array));
    let r = build(HOST, &a, &h, &s, "foo", "foo").expect("built");
    let v = far_json(&r);
    assert!(v.get("__busbar_gemini_json_array").is_none(), "{v}");
    assert_eq!(v.get("stream").and_then(Value::as_bool), Some(true), "{v}");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_reject_response_tests.rs::unsupported_sub_op_rejects_with_404_naming_op_and_model`.
#[test]
fn an_unsupported_sub_operation_is_a_404_naming_the_operation_and_the_model() {
    let refused = ingress_reject(
        "openai",
        &IngressReject::UnsupportedSubOp {
            op: OpVerb::IMAGE,
            model: "dall-e-2".into(),
        },
    );
    assert_eq!(refused.status, 404);
    assert_eq!(refused.kind, "not_found_error");
    let r = crate::exchange::refuse::answered(HOST, &refused);
    assert_eq!(r.status, 404);
    let v: Value = tree::read(&r.body);
    let detail = v["error"]["message"].as_str().unwrap_or_default();
    assert!(
        detail.contains("image") && detail.contains("dall-e-2"),
        "{detail}"
    );
    assert!(
        !detail.contains("Verb") && !detail.contains("OpShape") && !detail.contains("Invoke"),
        "{detail}"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_reject_response_tests.rs::bad_request_reject_keeps_the_unchanged_generic_400`.
#[test]
fn a_bad_request_reject_is_the_generic_400() {
    let refused = ingress_reject("openai", &IngressReject::BadRequest("x".into()));
    assert_eq!(refused.status, 400);
    let r = crate::exchange::refuse::answered(HOST, &refused);
    assert_eq!(r.status, 400);
    let v: Value = tree::read(&r.body);
    assert_eq!(
        v["error"]["message"].as_str(),
        Some("We could not process the content of your request.")
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/lazy_body_tests.rs::a_same_dialect_hop_is_the_callers_bytes_with_governed_splices`.
#[test]
fn a_same_dialect_hop_is_the_callers_bytes_with_the_governed_splices_only() {
    let cases: [(&str, &str, &str, &str, &str); 8] = [
        (
            "openai",
            "alias",
            "gpt-4o-real",
            r#"{"z":1.50, "model":"alias","never_heard_of":{"y":1,"x":2},"messages":[]}"#,
            r#"{"z":1.50, "model":"gpt-4o-real","never_heard_of":{"y":1,"x":2},"messages":[]}"#,
        ),
        (
            "anthropic",
            "claude-3",
            "claude-3",
            r#"{"max_tokens":7,"model":"claude-3","messages":[],"zz":{"b":1,"a":2}}"#,
            r#"{"max_tokens":7,"model":"claude-3","messages":[],"zz":{"b":1,"a":2}}"#,
        ),
        (
            "openai",
            "gpt-4o",
            "gpt-4o",
            r#"{"model":"gpt-4o", "__busbar_gemini_json_array":true,"z":1.50,"a":[]}"#,
            r#"{"model":"gpt-4o","z":1.50,"a":[]}"#,
        ),
        (
            "gemini",
            "url-model-x",
            "url-model-x",
            r#"{"model":"url-model-x","stream":false,"contents":[{"role":"user","parts":[{"text":"hi"}]}],"b":1,"a":2}"#,
            r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"b":1,"a":2}"#,
        ),
        (
            "cohere",
            "alias",
            "command-r",
            r#"{"zz_never_heard_of":[1.50,{"b":1,"a":2}], "model":"alias","messages":[]}"#,
            r#"{"zz_never_heard_of":[1.50,{"b":1,"a":2}], "model":"command-r","messages":[]}"#,
        ),
        (
            "responses",
            "gpt-4o",
            "gpt-4o",
            r#"{"input":"hi", "model":"gpt-4o","zz_never_heard_of":{"b":1,"a":2}}"#,
            r#"{"input":"hi", "model":"gpt-4o","zz_never_heard_of":{"b":1,"a":2}}"#,
        ),
        (
            "bedrock",
            "anthropic.claude",
            "anthropic.claude",
            r#"{"model":"anthropic.claude","stream":true,"messages":[{"role":"user","content":[{"text":"hi"}]}], "zz_never_heard_of":{"b":1,"a":2}}"#,
            r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}], "zz_never_heard_of":{"b":1,"a":2}}"#,
        ),
        ("openai", "m", "m", "[1,2,3]", "[1,2,3]"),
    ];
    for (dialect, member, wire, carried, want) in cases {
        let s = one_lane(dialect, member, Some(wire), &[]);
        let lane = s.lane(member).expect("the lane");
        let out =
            relay_request(lane.shape(), "application/json", carried.as_bytes()).expect("relayed");
        assert_eq!(
            String::from_utf8_lossy(&out.bytes),
            want,
            "{dialect}: only the governed members move"
        );
    }
}

/// Rehomes `crates/busbar-llm/src/engine/tests/multi_candidate_degrade_tests.rs::openai_to_anthropic_n_gt_1_is_forwarded_not_rejected`.
#[test]
fn an_openai_n_over_one_to_anthropic_is_forwarded_without_n() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("anthropic", "claude-3-5-sonnet", None, &[]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"max_tokens":16,"n":3}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "claude-3-5-sonnet").expect("forwarded, not refused");
    let v = far_json(&r);
    assert!(v.get("n").is_none(), "{v}");
    assert!(v.get("messages").is_some(), "{v}");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/multi_candidate_degrade_tests.rs::gemini_ingress_to_openai_candidate_count_gt_1_is_forwarded_not_rejected`.
#[test]
fn a_gemini_candidate_count_over_one_to_openai_is_forwarded() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "gpt-4o", None, &[]);
    let a = arrived(
        "/v1beta/models/gpt-4o:generateContent",
        &h,
        r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"candidateCount":2}}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "gpt-4o").expect("forwarded, not refused");
    assert!(far_json(&r).get("messages").is_some());
}

/// Rehomes `crates/busbar-llm/src/engine/tests/multi_candidate_degrade_tests.rs::openai_to_openai_n_gt_1_is_preserved_verbatim`.
#[test]
fn a_same_dialect_openai_n_over_one_is_relayed_unchanged() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "gpt-4o", None, &[]);
    let body = r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"n":3}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let r = build(HOST, &a, &h, &s, "p", "gpt-4o").expect("not refused");
    assert_eq!(far_json(&r).get("n"), Some(&json!(3)));
    assert_eq!(String::from_utf8_lossy(&r.body), body);
}

#[test]
fn multi_input_embeddings_use_gemini_batch_and_preserve_positions() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "emb", Some("wire"), &[]);
    let a = arrived(
        "/v1/embeddings",
        &h,
        r#"{"model":"emb","input":["alpha","beta","gamma"],"dimensions":2}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "emb").expect("batch");
    assert_eq!(r.target, "/v1beta/models/wire%3AbatchEmbedContents");
    assert_eq!(
        far_json(&r),
        json!({"requests":[
            {"model":"models/wire","content":{"parts":[{"text":"alpha"}]},"outputDimensionality":2},
            {"model":"models/wire","content":{"parts":[{"text":"beta"}]},"outputDimensionality":2},
            {"model":"models/wire","content":{"parts":[{"text":"gamma"}]},"outputDimensionality":2}
        ]})
    );
    let ctx = whole_ctx(&a, "gemini", "emb");
    let w = whole::translate(
        HOST,
        &ctx,
        200,
        br#"{"embeddings":[{"values":[1,2]},{"values":[3,4]},{"values":[5,6]}]}"#,
    );
    assert_eq!(w.end, WholeEnd::Delivered);
    let reply: Value = tree::read(&w.answer.body);
    assert_eq!(
        reply["data"],
        json!([
            {"object":"embedding","index":0,"embedding":[1.0,2.0]},
            {"object":"embedding","index":1,"embedding":[3.0,4.0]},
            {"object":"embedding","index":2,"embedding":[5.0,6.0]}
        ])
    );
    let short = whole::translate(HOST, &ctx, 200, br#"{"embedding":{"values":[1,2]}}"#);
    assert_eq!(short.end, WholeEnd::NotTranslatable);
}

#[test]
fn translated_gemini_batches_obey_the_limit_in_the_callers_dialect() {
    let h = head(&[("content-type", "application/json")]);
    for (path, body) in [
        ("/v1/embeddings", r#"{"model":"emb","input":["a","b"]}"#),
        ("/v2/embed", r#"{"model":"emb","texts":["a","b"]}"#),
    ] {
        let a = arrived(path, &h, body);
        let mut s = one_lane("gemini", "emb", Some(r#"wire"model"#), &[]);
        let batch = build(HOST, &a, &h, &s, "p", "emb").expect("batch");
        let size = batch.body.len();
        assert!(body.len() < size - 1);
        s.request_body_max_bytes = Some(size - 1);
        let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err("expanded batch");
        assert_eq!(refusal.status, 413);
        assert_eq!(refusal.kind, crate::codec::protocol::KIND_REQUEST_TOO_LARGE);
        assert_eq!(refusal.envelope, a.dialect);

        s.request_body_max_bytes = Some(size);
        let exact = build(HOST, &a, &h, &s, "p", "emb").expect("batch fits at the cap");
        assert_eq!(exact.body, batch.body);
    }
}

#[test]
fn single_embedding_inputs_refuse_extra_gemini_vectors() {
    let h = head(&[("content-type", "application/json")]);
    for (path, body) in [
        ("/v1/embeddings", r#"{"model":"emb","input":"alpha"}"#),
        ("/v1/embeddings", r#"{"model":"emb","input":["alpha"]}"#),
        ("/model/emb/invoke", r#"{"inputText":"alpha"}"#),
    ] {
        let a = arrived(path, &h, body);
        let ctx = whole_ctx(&a, "gemini", "emb");
        let extra = whole::translate(
            HOST,
            &ctx,
            200,
            br#"{"embeddings":[{"values":[1]},{"values":[2]}]}"#,
        );
        assert_eq!(extra.end, WholeEnd::NotTranslatable, "{body}");
        let one = whole::translate(HOST, &ctx, 200, br#"{"embedding":{"values":[1]}}"#);
        assert_eq!(one.end, WholeEnd::Delivered, "{body}");
    }
}

#[test]
fn gemini_scalar_and_one_item_batch_keep_distinct_response_shapes() {
    let h = head(&[("content-type", "application/json")]);
    for (path, body, expected) in [
        (
            "/v1beta/models/emb:embedContent",
            r#"{"content":{"parts":[{"text":"alpha"}]}}"#,
            json!({"embedding":{"values":[1.0]}}),
        ),
        (
            "/v1beta/models/emb:batchEmbedContents",
            r#"{"requests":[{"model":"models/emb","content":{"parts":[{"text":"alpha"}]}}]}"#,
            json!({"embeddings":[{"values":[1.0]}]}),
        ),
    ] {
        let a = arrived(path, &h, body);
        let ctx = whole_ctx(&a, "openai", "emb");
        let extra = whole::translate(
            HOST,
            &ctx,
            200,
            br#"{"data":[{"embedding":[1]},{"embedding":[2]}]}"#,
        );
        assert_eq!(extra.end, WholeEnd::NotTranslatable, "{path}");
        let one = whole::translate(HOST, &ctx, 200, br#"{"data":[{"embedding":[1]}]}"#);
        assert_eq!(one.end, WholeEnd::Delivered, "{path}");
        let reply: Value = tree::read(&one.answer.body);
        assert_eq!(reply, expected, "{path}");
    }
}

#[test]
fn titan_refuses_multi_input_embeddings_before_dispatch() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("bedrock", "emb", None, &[]);
    for (path, body) in [
        ("/v1/embeddings", r#"{"model":"emb","input":["a","b"]}"#),
        (
            "/v1beta/models/emb:batchEmbedContents",
            r#"{"requests":[{"model":"models/emb","content":{"parts":[{"text":"a"}]}},
                            {"model":"models/emb","content":{"parts":[{"text":"b"}]}}]}"#,
        ),
    ] {
        let a = arrived(path, &h, body);
        let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err("single-input target");
        assert_eq!(refusal.status, 400);
        assert!(refusal.message.contains("exactly one input"));
    }
}

#[test]
fn gemini_batch_dimensions_must_agree_for_batch_wide_targets() {
    let h = head(&[("content-type", "application/json")]);
    let path = "/v1beta/models/emb:batchEmbedContents";
    let body = r#"{"requests":[
        {"model":"models/emb","content":{"parts":[{"text":"a"}]},"outputDimensionality":256},
        {"model":"models/emb","content":{"parts":[{"text":"b"}]},"outputDimensionality":512}
    ]}"#;
    let a = arrived(path, &h, body);
    let native = one_lane("gemini", "emb", None, &[]);
    assert!(build(HOST, &a, &h, &native, "p", "emb").is_ok());
    for target in ["openai", "cohere"] {
        let s = one_lane(target, "emb", None, &[]);
        let key = if target == "openai" {
            "dimensions"
        } else {
            "output_dimension"
        };
        let decimals = body.replace("256", "256.0").replace("512", "512.0");
        for mixed in [body, decimals.as_str()] {
            let a = arrived(path, &h, mixed);
            let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err("mixed dimensions");
            assert_eq!(refusal.status, 400);
            assert!(refusal.message.contains("dimensionality"));
        }
        for value in ["256", "256.0", "2.56e2"] {
            let same = arrived(path, &h, &body.replace("512", value));
            let r = build(HOST, &same, &h, &s, "p", "emb").expect("uniform dimensions");
            assert_eq!(far_json(&r)[key], 256);
        }
    }
}

#[test]
fn gemini_batch_never_treats_unreadable_dimensions_as_absent() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "emb", None, &[]);
    let body = r#"{"requests":[
        {"model":"models/emb","content":{"parts":[{"text":"a"}]}},
        {"model":"models/emb","content":{"parts":[{"text":"b"}]},
         "embedContentConfig":{"outputDimensionality":VALUE}}
    ]}"#;
    for value in [
        "256.5",
        "256.00000000000001",
        "-1",
        "4294967296",
        "null",
        r#""bad""#,
    ] {
        let a = arrived(
            "/v1beta/models/emb:batchEmbedContents",
            &h,
            &body.replace("VALUE", value),
        );
        let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err(value);
        assert_eq!(refusal.status, 400, "{value}");
    }
}

#[test]
fn gemini_speech_uses_negotiated_pcm_even_when_samples_resemble_a_header() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("openai", "tts", None, &[]);
    let a = arrived(
        "/v1beta/models/tts:generateContent",
        &h,
        r#"{"contents":[{"parts":[{"text":"hello"}]}],"generationConfig":{
            "responseModalities":["AUDIO"],
            "speechConfig":{"voiceConfig":{"prebuiltVoiceConfig":{"voiceName":"alloy"}}}
        }}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "tts").expect("single voice");
    assert_eq!(far_json(&r)["response_format"], "pcm");
    for bytes in [b"ID3!".as_slice(), &[0; 4], b" 42 "] {
        let w = whole::translate(HOST, &whole_ctx(&a, "openai", "tts"), 200, bytes);
        assert_eq!(w.end, WholeEnd::Delivered);
        let reply: Value = tree::read(&w.answer.body);
        let inline = &reply["candidates"][0]["content"]["parts"][0]["inlineData"];
        assert_eq!(inline["mimeType"], "audio/L16;codec=pcm;rate=24000");
        assert_eq!(
            inline["data"],
            json!(busbar_plugin_sdk::media::base64_encode(bytes))
        );
    }
}

#[test]
fn single_voice_and_rerank_targets_refuse_unrepresentable_controls() {
    let h = head(&[("content-type", "application/json")]);
    for (path, body, target, reason) in [
        (
            "/v1beta/models/m:generateContent",
            r#"{"contents":[{"parts":[{"text":"A: hello. B: hi."}]}],"generationConfig":{
                "responseModalities":["AUDIO"],"speechConfig":{"multiSpeakerVoiceConfig":{
                    "speakerVoiceConfigs":[
                        {"speaker":"A","voiceConfig":{"prebuiltVoiceConfig":{"voiceName":"Kore"}}},
                        {"speaker":"B","voiceConfig":{"prebuiltVoiceConfig":{"voiceName":"Puck"}}}
                    ]}}}}"#,
            "openai",
            "single voice",
        ),
        (
            "/v1beta/models/m:generateContent",
            r#"{"contents":[{"parts":[{"text":"A: hello. B: hi."}]}],"generation_config":{
                "response_modalities":["AUDIO"],"speech_config":{"multi_speaker_voice_config":{
                    "speaker_voice_configs":[
                        {"speaker":"A","voice_config":{"prebuilt_voice_config":{"voice_name":"Kore"}}},
                        {"speaker":"B","voice_config":{"prebuilt_voice_config":{"voice_name":"Puck"}}}
                    ]}}}}"#,
            "openai",
            "single voice",
        ),
        (
            "/v2/rerank",
            r#"{"model":"m","query":"q","documents":["doc"],"max_tokens_per_doc":64}"#,
            "bedrock",
            "max_tokens_per_doc",
        ),
    ] {
        let a = arrived(path, &h, body);
        let s = one_lane(target, "m", None, &[]);
        let refusal = build(HOST, &a, &h, &s, "p", "m").expect_err("unsupported control");
        assert_eq!(refusal.status, 400);
        assert!(refusal.message.contains(reason));
    }
}

/// Rehomes `crates/busbar-llm/src/engine/tests/multi_candidate_degrade_tests.rs::single_input_embeddings_to_gemini_is_allowed`.
#[test]
fn single_input_embeddings_to_gemini_are_written() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "text-embedding-004", None, &[]);
    let a = arrived(
        "/v1/embeddings",
        &h,
        r#"{"model":"text-embedding-3-small","input":["alpha"]}"#,
    );
    assert!(build(HOST, &a, &h, &s, "p", "text-embedding-004").is_ok());
}

#[test]
fn native_gemini_embedding_batch_splices_only_model_values() {
    let h = head(&[("content-type", "application/json")]);
    let body = r#"{
  "requests" : [
    {"model" : "models/emb", "content": {"parts": [{"text":"models/emb"}]}, "vendor": 1.50},
    {"mo\u0064el":"models\/emb", "content": {"parts": [{"text":"beta"}]}, "extra":{"model":"models/emb"}}
  ], "extra" : true
}"#;
    let aliased = r#"{
  "requests" : [
    {"model" : "models/wire", "content": {"parts": [{"text":"models/emb"}]}, "vendor": 1.50},
    {"mo\u0064el":"models/wire", "content": {"parts": [{"text":"beta"}]}, "extra":{"model":"models/emb"}}
  ], "extra" : true
}"#;
    let a = arrived("/v1beta/models/emb:batchEmbedContents", &h, body);
    for (wire, provider, path, expected) in [
        (
            None,
            &[][..],
            "/v1beta/models/emb%3AbatchEmbedContents",
            body,
        ),
        (
            Some("wire"),
            &[("path_base", "/custom/models")][..],
            "/custom/models/wire%3AbatchEmbedContents",
            aliased,
        ),
        (
            Some("wire"),
            &[("path", "/fixed/embeddings")][..],
            "/fixed/embeddings",
            aliased,
        ),
    ] {
        let s = one_lane("gemini", "emb", wire, provider);
        let r = build(HOST, &a, &h, &s, "p", "emb").expect("native batch");
        assert_eq!(r.target, path);
        assert_eq!(&r.body[..], expected.as_bytes());
    }
}

#[test]
fn native_gemini_embedding_batch_bounds_the_escaped_rewrite() {
    let h = head(&[("content-type", "application/json")]);
    let body = r#"{"requests":[{"model":"models/emb","content":{"parts":[{"text":"alpha"}]}},{"model":"models/emb","content":{"parts":[{"text":"beta"}]}}]}"#;
    let expected = br#"{"requests":[{"model":"models/wire\"model","content":{"parts":[{"text":"alpha"}]}},{"model":"models/wire\"model","content":{"parts":[{"text":"beta"}]}}]}"#;
    let a = arrived("/v1beta/models/emb:batchEmbedContents", &h, body);
    let mut s = one_lane("gemini", "emb", Some(r#"wire"model"#), &[]);

    let cap = expected.len() - 1;
    assert!(body.len() < cap);
    s.request_body_max_bytes = Some(cap);
    let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err("rewrite exceeds the cap");
    assert_eq!(refusal.status, 413);
    assert_eq!(refusal.kind, crate::codec::protocol::KIND_REQUEST_TOO_LARGE);
    assert_eq!(refusal.envelope, "gemini");
    assert_eq!(
        refusal.message,
        "request body exceeds the maximum allowed size"
    );

    s.request_body_max_bytes = Some(expected.len());
    let r = build(HOST, &a, &h, &s, "p", "emb").expect("rewrite fits at the cap");
    assert_eq!(&r.body[..], expected);

    let mut native = one_lane("gemini", "emb", None, &[]);
    native.request_body_max_bytes = Some(body.len() - 1);
    let r = build(HOST, &a, &h, &native, "p", "emb").expect("native passthrough");
    assert_eq!(&r.body[..], body.as_bytes());
}

#[test]
fn native_gemini_embedding_batch_refuses_invalid_model_resources() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "emb", Some("wire"), &[]);
    // The relay rejects duplicate keys before the batch model rewrite.
    let duplicate = Some("ambiguous or malformed request JSON");
    for (body, audit) in [
        (r#"{"requests":[{"model":"models/wire"}]}"#, None),
        (r#"{"requests":[{"model":"emb"}]}"#, None),
        (r#"{"requests":[{"model":17}]}"#, None),
        (r#"{"requests":[{}]}"#, None),
        (
            r#"{"requests":[{"model":"models/emb","m\u006fdel":"models/emb"}]}"#,
            duplicate,
        ),
        (
            r#"{"requests":[],"requ\u0065sts":[{"model":"models/emb"}]}"#,
            duplicate,
        ),
    ] {
        let a = arrived("/v1beta/models/emb:batchEmbedContents", &h, body);
        let refusal = build(HOST, &a, &h, &s, "p", "emb").expect_err("invalid batch");
        assert_eq!(refusal.status, 400);
        assert_eq!(refusal.envelope, "gemini");
        match audit {
            Some(reason) => assert_eq!(refusal.audit.as_deref(), Some(reason)),
            None => assert!(refusal.message.contains("must be the resource")),
        }
    }
}

#[test]
fn native_gemini_single_embedding_keeps_its_operation() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "emb", Some("wire"), &[]);
    let body = r#"{"content":{"parts":[{"text":"alpha"}]},"requests":[{"model":"models/emb"}]}"#;
    let a = arrived("/v1beta/models/emb:embedContent", &h, body);
    let r = build(HOST, &a, &h, &s, "p", "emb").expect("native embedding");
    assert_eq!(r.target, "/v1beta/models/wire%3AembedContent");
    assert_eq!(&r.body[..], body.as_bytes());
}

/// The seven family operations the legacy parity test walked, each with a label for the table.
const OPS: [(OpVerb, &str); 7] = [
    (OpVerb::CHAT, "chat"),
    (OpVerb::EMBEDDINGS, "embeddings"),
    (OpVerb::MODERATION, "moderation"),
    (OpVerb::IMAGE, "image"),
    (OpVerb::TRANSCRIPTION, "transcription"),
    (OpVerb::SPEECH, "speech"),
    (OpVerb::RERANK, "rerank"),
];

fn released_path(
    dialect: &str,
    op: &str,
    stream: bool,
    model: &str,
    path: Option<&str>,
    base: Option<&str>,
) -> String {
    if let Some(p) = path {
        return p.to_string();
    }
    match dialect {
        "openai" => match op {
            "chat" => "/v1/chat/completions",
            "embeddings" => "/v1/embeddings",
            "moderation" => "/v1/moderations",
            "image" => "/v1/images/generations",
            "transcription" => "/v1/audio/transcriptions",
            "speech" => "/v1/audio/speech",
            _ => "/v1/chat/completions",
        }
        .to_string(),
        "anthropic" => match base {
            Some(b) => {
                let verb = if stream {
                    "streamRawPredict"
                } else {
                    "rawPredict"
                };
                format!("{b}/{model}:{verb}")
            }
            None => "/v1/messages".to_string(),
        },
        "gemini" => {
            let b = base.unwrap_or("/v1beta/models");
            // 1.6.0: a Gemini stream asks for server-sent events (`?alt=sse`, as protocols.md has
            // always documented the egress path); 1.5.5 sent the bare action, and a real Gemini
            // far end answered it as a JSON array no stream reader of the plane decodes.
            let action = match op {
                "embeddings" => "embedContent",
                "image" => "predict",
                "chat" | "transcription" | "speech" if stream => "streamGenerateContent?alt=sse",
                _ => "generateContent",
            };
            format!("{b}/{model}:{action}")
        }
        "cohere" => match op {
            "chat" => "/v2/chat",
            "rerank" => "/v2/rerank",
            _ => "/v2/embed",
        }
        .to_string(),
        "bedrock" => match (op, stream) {
            ("chat", true) => format!("/model/{model}/converse-stream"),
            ("chat", false) => format!("/model/{model}/converse"),
            _ => format!("/model/{model}/invoke"),
        },
        _ => "/v1/responses".to_string(),
    }
}

/// RFC 3986 percent-encoding of a path with `/` kept, as 1.5.5's `sign_and_wire_path_parts` did
/// it: the wire path, and the signing path (encoded again, no query).
fn released_wire(url_path: &str) -> (String, String) {
    fn encode(p: &str) -> String {
        p.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    let (path, query) = match url_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (url_path, None),
    };
    let wire_path = encode(path);
    let canonical = if wire_path == path {
        path.to_string()
    } else {
        encode(&wire_path)
    };
    let wire = match query {
        Some(q) => format!("{wire_path}?{q}"),
        None => wire_path,
    };
    (wire, canonical)
}

/// Rehomes `crates/busbar-llm/src/engine/tests/plane_attempt_parity_tests.rs::the_planes_attempt_path_is_the_engines_url_after_its_base`.
#[test]
fn every_dialect_operation_shape_and_stream_intent_reads_the_released_far_path() {
    let shapes: [(&str, Option<&str>, Option<&str>); 4] = [
        ("m-1", None, None),
        (
            "m-1",
            Some("/openai/deployments/d/chat?api-version=2024-10-21"),
            None,
        ),
        (
            "m-1",
            None,
            Some("/v1/projects/x/locations/y/publishers/google"),
        ),
        ("anthropic.claude-3:0", None, None),
    ];
    let mut checked = 0;
    for dialect in DIALECTS {
        for (model, path, base) in shapes {
            let lane = Lane {
                model: model.to_string(),
                provider: "p".to_string(),
                dialect,
                path: path.map(str::to_string),
                path_base: base.map(str::to_string),
                options: Vec::new(),
                upstream_model: None,
                default_max_tokens: None,
                context_max: None,
                reasoning: false,
                prompt_caching: false,
                caps: Default::default(),
                error_map: Default::default(),
                statics: &[],
                invoke: false,
            };
            for (op, label) in OPS {
                for stream in [false, true] {
                    let want = released_path(dialect, label, stream, model, path, base);
                    let have = upstream_path(&lane, op, stream).expect("the plane's path");
                    let case =
                        format!("{dialect} {label} stream {stream} {model} {path:?} {base:?}");
                    assert_eq!(have, want, "{case}");
                    assert_eq!(
                        wire_and_canonical_path(&have),
                        released_wire(&want),
                        "{case}"
                    );
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 6 * 4 * 7 * 2);
    assert_eq!(
        released_wire("/model/anthropic.claude-3:0/converse"),
        (
            "/model/anthropic.claude-3%3A0/converse".to_string(),
            "/model/anthropic.claude-3%253A0/converse".to_string()
        )
    );
    assert_eq!(
        released_wire("/openai/deployments/d/chat?api-version=2024-10-21"),
        (
            "/openai/deployments/d/chat?api-version=2024-10-21".to_string(),
            "/openai/deployments/d/chat".to_string()
        )
    );
    assert_eq!(
        released_path("gemini", "moderation", true, "m-1", None, None),
        "/v1beta/models/m-1:generateContent",
        "1.5.5: a gemini verb with no action of its own is generateContent whatever the stream"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/request_short_circuit_tests.rs::pristine_same_proto_is_byte_identical_body_model`.
#[test]
fn a_pristine_same_dialect_body_is_byte_identical_for_four_body_model_dialects() {
    let h = head(&[("content-type", "application/json")]);
    for (dialect, target, model, body) in [
        (
            "anthropic",
            "/v1/messages",
            "claude-3",
            r#"{"model":"claude-3","max_tokens":7,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        (
            "openai",
            "/v1/chat/completions",
            "gpt-4o",
            r#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"temperature":0.5}"#,
        ),
        (
            "cohere",
            "/v2/chat",
            "command-r",
            r#"{"model":"command-r","messages":[{"role":"user","content":"hi"}]}"#,
        ),
        (
            "responses",
            "/v1/responses",
            "gpt-4o",
            r#"{"model":"gpt-4o","input":"hi"}"#,
        ),
    ] {
        let s = one_lane(dialect, model, None, &[]);
        let a = arrived(target, &h, body);
        assert_eq!(a.dialect, dialect);
        let r = build(HOST, &a, &h, &s, "p", model).expect("built");
        assert!(r.pristine, "{dialect}");
        assert_eq!(String::from_utf8_lossy(&r.body), body, "{dialect}");
    }
}

/// Rehomes `crates/busbar-llm/src/engine/tests/request_short_circuit_tests.rs::claude_on_vertex_drops_model_and_injects_anthropic_version`.
#[test]
fn claude_on_vertex_drops_the_model_and_names_the_vertex_version() {
    let vbase = "/v1/projects/p/locations/us-central1/publishers/anthropic/models";
    let s = one_lane(
        "anthropic",
        "claude-3-5-sonnet",
        None,
        &[("path_base", vbase)],
    );
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/messages",
        &h,
        r#"{"model":"claude-3-5-sonnet","max_tokens":7,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    let r = build(HOST, &a, &h, &s, "p", "claude-3-5-sonnet").expect("built");
    let v = far_json(&r);
    assert!(v.get("model").is_none(), "{v}");
    assert_eq!(
        v.get("anthropic_version").and_then(Value::as_str),
        Some("vertex-2023-10-16"),
        "{v}"
    );
    assert!(v.get("messages").is_some(), "{v}");
    assert_eq!(
        r.target,
        "/v1/projects/p/locations/us-central1/publishers/anthropic/models/claude-3-5-sonnet%3ArawPredict"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/request_short_circuit_tests.rs::invalidator_2_stream_on_path_model_egress_forces_non_pristine`.
#[test]
fn a_stream_member_never_reaches_a_path_model_far_end() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "url-model-x", None, &[]);
    let body = r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"stream":true}"#;
    let a = arrived("/v1beta/models/url-model-x:generateContent", &h, body);
    let r = build(HOST, &a, &h, &s, "p", "url-model-x").expect("built");
    assert!(!r.pristine);
    assert_ne!(String::from_utf8_lossy(&r.body), body);
    assert!(
        far_json(&r).get("stream").is_none(),
        "{}",
        String::from_utf8_lossy(&r.body)
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/request_short_circuit_tests.rs::invalidator_4_same_proto_model_shim_strip_forces_non_pristine`.
#[test]
fn a_body_model_member_never_reaches_a_same_dialect_path_model_far_end() {
    let h = head(&[("content-type", "application/json")]);
    for (dialect, target, body) in [
        (
            "gemini",
            "/v1beta/models/url-model-x:generateContent",
            r#"{"model":"router-shim","contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        ),
        (
            "bedrock",
            "/model/url-model-x/converse",
            r#"{"model":"router-shim","messages":[{"role":"user","content":[{"text":"hi"}]}]}"#,
        ),
    ] {
        let s = one_lane(dialect, "url-model-x", None, &[]);
        let a = arrived(target, &h, body);
        let r = build(HOST, &a, &h, &s, "p", "url-model-x").expect("built");
        assert!(!r.pristine, "{dialect}");
        assert_ne!(String::from_utf8_lossy(&r.body), body, "{dialect}");
        assert!(far_json(&r).get("model").is_none(), "{dialect}");
    }
}

/// Rehomes `crates/busbar-llm/src/engine/tests/request_short_circuit_tests.rs::same_proto_gemini_thought_signature_round_trips_verbatim`.
#[test]
fn a_same_dialect_gemini_thought_signature_relays_verbatim() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("gemini", "url-model-x", None, &[]);
    let body = r#"{"contents":[{"role":"model","parts":[{"functionCall":{"name":"get_weather","args":{"city":"SF"}},"thoughtSignature":"a-real-opaque-signature-token"}]}]}"#;
    let a = arrived("/v1beta/models/url-model-x:generateContent", &h, body);
    let r = build(HOST, &a, &h, &s, "p", "url-model-x").expect("built");
    let text = String::from_utf8_lossy(&r.body);
    assert_eq!(text, body);
    assert!(text.contains("a-real-opaque-signature-token"));
    assert!(!text.contains("skip_thought_signature_validator"));
}

/// Rehomes `crates/busbar-llm/src/engine/tests/stop_sequence_cap_degrade_tests.rs::cohere_to_cohere_over_cap_stop_sequences_is_preserved_verbatim`.
#[test]
fn a_same_dialect_cohere_over_cap_stop_list_goes_out_whole() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("cohere", "command-r-plus", None, &[]);
    let body = r#"{"model":"command-r-plus","messages":[{"role":"user","content":"hi"}],"stop_sequences":["a","b","c","d","e","f"]}"#;
    let a = arrived("/v2/chat", &h, body);
    let r = build(HOST, &a, &h, &s, "p", "command-r-plus").expect("not refused");
    assert_eq!(
        far_json(&r).get("stop_sequences"),
        Some(&json!(["a", "b", "c", "d", "e", "f"]))
    );
    assert_eq!(String::from_utf8_lossy(&r.body), body);
}

#[test]
fn cohere_bounds_combined_foreign_controls_are_clamped_and_audited_once() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("cohere", "command-r-plus", None, &[]);
    let body = r#"{"model":"command-r-plus","max_tokens":16,"messages":[{"role":"user","content":"hi"}],"top_p":1.0,"frequency_penalty":1.5,"presence_penalty":-0.5}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let (cap, cap_subscriber) = warnings();
    let r = crate::codec_diagnostics::with_default(&cap_subscriber, || {
        build(HOST, &a, &h, &s, "p", "command-r-plus").expect("translated")
    });
    let wire = far_json(&r);
    assert_eq!(
        wire,
        json!({"model":"command-r-plus", "max_tokens":16,
        "messages":[{"role":"user", "content":"hi"}],
        "p":0.99, "frequency_penalty":1.0, "presence_penalty":0.0})
    );
    assert!(wire.get("top_p").is_none());
    assert_eq!(
        r.dropped_controls,
        ["top_p", "frequency_penalty", "presence_penalty"]
    );
    let warnings = diagnostic_texts(&cap);
    assert_eq!(warnings.len(), 3, "{warnings:?}");
    for parameter in ["top_p", "frequency_penalty", "presence_penalty"] {
        let path = format!("path={parameter}");
        assert_eq!(
            warnings
                .iter()
                .filter(|message| message.split_whitespace().any(|field| field == path))
                .count(),
            1,
            "{warnings:?}"
        );
    }
}

#[test]
fn cohere_bounds_native_attempt_preserves_bytes_without_clamping_or_diagnostics() {
    let h = head(&[("content-type", "application/json")]);
    let s = one_lane("cohere", "command-r-plus", None, &[]);
    let body = r#"{ "model" : "command-r-plus", "messages" : [{ "role" : "user", "content" : "hi" }], "p" : 1.0, "frequency_penalty" : 1.5, "presence_penalty" : -0.5 }"#;
    let a = arrived("/v2/chat", &h, body);
    let (cap, cap_subscriber) = warnings();
    let r = crate::codec_diagnostics::with_default(&cap_subscriber, || {
        build(HOST, &a, &h, &s, "p", "command-r-plus").expect("relayed")
    });
    assert_eq!(r.body, body.as_bytes());
    assert!(r.pristine);
    assert!(r.dropped_controls.is_empty(), "{:?}", r.dropped_controls);
    assert!(
        diagnostic_texts(&cap).is_empty(),
        "{:?}",
        diagnostic_texts(&cap)
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/translate_offload_tests.rs::huge_body_translates_via_offload_and_forwards`.
#[test]
fn a_huge_body_is_written_like_a_small_one() {
    let h = head(&[("content-type", "application/json")]);
    let big = "x".repeat(300 * 1024);
    for content in [big.as_str(), "hi"] {
        let body = tree::text(&json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": content}],
            "max_tokens": 16,
        }));
        assert!(content.len() < 1024 || body.len() >= 128 * 1024);
        let a = arrived("/v1/chat/completions", &h, &body);
        for dialect in ["openai", "anthropic"] {
            let s = one_lane(dialect, "gpt-4o", None, &[]);
            let r = build(HOST, &a, &h, &s, "p", "gpt-4o")
                .unwrap_or_else(|e| panic!("{dialect} {}: {e:?}", content.len()));
            let v = far_json(&r);
            let carried = tree::at(&v, "/messages/0/content")
                .map(|content_value| match content_value {
                    _ if content_value.is_str() => content_value.as_str().map_or(0, str::len),
                    other => tree::at(other, "/0/text")
                        .and_then(Value::as_str)
                        .map_or(0, str::len),
                })
                .unwrap_or(0);
            assert_eq!(
                carried,
                content.len(),
                "{dialect}: the whole turn is carried"
            );
        }
    }
}

/// Rehomes `crates/busbar-llm/src/engine/attempt/tests/assemble.rs::a_wrong_typed_stream_options_is_refused_before_any_send`.
#[test]
fn every_wrong_typed_stream_options_is_refused_before_any_send() {
    let h = head(&[("content-type", "application/json")]);
    for wrong in [r#""x""#, "1", "true", "[]"] {
        let body =
            format!(r#"{{"model":"gpt","stream":true,"stream_options":{wrong},"messages":[]}}"#);
        let a = arrived("/v1/chat/completions", &h, &body);
        let refused = build(HOST, &a, &h, &shaping(), "p", "gpt")
            .expect_err("a wrong-typed stream_options is refused, never forwarded");
        assert_eq!(refused.status, 400, "stream_options = {wrong}");
        assert_eq!(refused.envelope, "openai", "stream_options = {wrong}");
        assert_eq!(
            refused.kind, "invalid_request_error",
            "stream_options = {wrong}"
        );
        assert_eq!(
            refused.message, DETAIL_STREAM_OPTIONS_NOT_OBJECT,
            "stream_options = {wrong}"
        );
        let rendered = crate::exchange::refuse::answered(HOST, &refused);
        assert_eq!(rendered.status, 400);
        let text = String::from_utf8_lossy(&rendered.body);
        assert!(
            text.contains("Invalid type for 'stream_options': expected an object."),
            "the refusal names the field: {text}"
        );
    }
}

/// Rehomes `crates/busbar-llm/src/engine/attempt/tests/assemble.rs::the_injector_answers_err_on_a_wrong_typed_stream_options`.
#[test]
fn the_injector_hands_the_callers_bytes_back_on_a_wrong_typed_stream_options() {
    let body: &[u8] = br#"{"stream":true,"stream_options":"x"}"#;
    assert_eq!(
        try_inject_stream_include_usage(body.to_vec()),
        Err(body.to_vec())
    );
}

fn count_of(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::injector_idempotent_when_stream_options_already_present`.
#[test]
fn an_existing_stream_options_is_set_in_place_never_duplicated() {
    let body = br#"{"model":"gpt-4o","stream":true,"stream_options":{"include_usage":false},"messages":[]}"#;
    let out = try_inject_stream_include_usage(body.to_vec()).expect("asked");
    let v: Value = tree::read(&out);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true))
    );
    assert_eq!(
        count_of(&out, br#""stream_options""#),
        1,
        "{}",
        String::from_utf8_lossy(&out)
    );

    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"gpt","stream":true,"stream_options":{"include_usage":false},"messages":[]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    let v: Value = tree::read(&r.body);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true))
    );
    assert_eq!(count_of(&r.body, br#""stream_options""#), 1);
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::injector_tolerates_leading_whitespace`.
#[test]
fn the_usage_ask_lands_behind_mixed_leading_whitespace() {
    let out = try_inject_stream_include_usage(b"  \n\t{\"model\":\"m\",\"stream\":true}".to_vec())
        .expect("asked");
    let v: Value = tree::read(&out);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true))
    );
    assert_eq!(tree::at(&v, "/model"), Some(&json!("m")));
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::injector_falls_back_on_empty_or_non_object`.
#[test]
fn an_empty_object_gains_the_ask_and_a_non_object_is_refused() {
    let out = try_inject_stream_include_usage(b"{}".to_vec()).expect("asked");
    let v: Value = tree::read(&out);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true)),
        "{v}"
    );
    let out = try_inject_stream_include_usage(b"[1,2,3]".to_vec()).expect_err("array");
    assert_eq!(out, b"[1,2,3]");
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::injector_does_not_overrun_an_all_whitespace_body`.
#[test]
fn the_injector_refuses_an_all_whitespace_body_untouched() {
    let out = try_inject_stream_include_usage(b"   \n\t ".to_vec()).expect_err("whitespace");
    assert_eq!(out, b"   \n\t ");
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::upgrades_existing_stream_options_preserving_siblings`.
#[test]
fn an_existing_false_is_overwritten_and_its_siblings_kept() {
    let body = br#"{"model":"gpt-4o","stream":true,"stream_options":{"include_usage":false,"foo":1},"messages":[]}"#;
    let out = try_inject_stream_include_usage(body.to_vec()).expect("asked");
    let v: Value = tree::read(&out);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true)),
        "{v}"
    );
    assert_eq!(tree::at(&v, "/stream_options/foo"), Some(&json!(1)), "{v}");
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::keeps_existing_true`.
#[test]
fn a_caller_already_opted_in_stays_opted_in() {
    let out = try_inject_stream_include_usage(
        br#"{"stream":true,"stream_options":{"include_usage":true}}"#.to_vec(),
    )
    .expect("asked");
    let v: Value = tree::read(&out);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true))
    );

    let h = head(&[("content-type", "application/json")]);
    let body =
        r#"{"model":"gpt","stream":true,"stream_options":{"include_usage":true},"messages":[]}"#;
    let a = arrived("/v1/chat/completions", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("an opted-in caller is not refused");
    assert_eq!(r.body, body.as_bytes(), "the caller's own bytes");
}

#[test]
fn a_cross_dialect_stream_with_smuggled_include_usage_still_injects_usage_for_openai() {
    let h = head(&[("content-type", "application/json")]);
    let body = r#"{"model":"gpt","max_tokens":64,"stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrived("/v1/messages", &h, body);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    let v: Value = tree::read(&r.body);
    assert_eq!(
        tree::at(&v, "/stream_options/include_usage"),
        Some(&json!(true)),
        "cross-dialect translation to OpenAI must still inject stream_options.include_usage: {v}"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/engine_tests/inject_include_usage_tests.rs::an_existing_stream_options_is_edited_in_place`.
#[test]
fn the_usage_ask_edits_an_existing_stream_options_in_place_byte_for_byte() {
    for (input, want) in [
        (
            &br#"{"model":"gpt-4o", "stream":true,"stream_options":{"foo":1, "include_usage":false},"messages":[]}"#[..],
            &br#"{"model":"gpt-4o", "stream":true,"stream_options":{"foo":1, "include_usage":true},"messages":[]}"#[..],
        ),
        (
            &br#"{"stream":true,"stream_options":{ "foo":1 },"z":1}"#[..],
            &br#"{"stream":true,"stream_options":{"include_usage":true, "foo":1 },"z":1}"#[..],
        ),
        (
            &br#"{"stream":true,"stream_options":null,"z":1}"#[..],
            &br#"{"stream":true,"stream_options":{"include_usage":true},"z":1}"#[..],
        ),
    ] {
        let out = try_inject_stream_include_usage(input.to_vec()).expect("asked");
        assert_eq!(
            String::from_utf8_lossy(&out),
            String::from_utf8_lossy(want),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
}

/// A CROSS-DIALECT REQUEST LIFTS THE SYSTEM TURN: an openai caller's `system` message, sent to an
/// anthropic member, reaches the far end as the top-level `system` and is gone from `messages`; the
/// user turn survives.
#[test]
fn a_cross_dialect_request_lifts_the_system_turn_out_of_the_messages() {
    let h = head(&[("content-type", "application/json")]);
    let a = arrived(
        "/v1/chat/completions",
        &h,
        r#"{"model":"claude","messages":[{"role":"system","content":"sys"},{"role":"user","content":"hi"}]}"#,
    );
    let r = build(HOST, &a, &h, &shaping(), "p", "claude").expect("built");
    let v: Value = tree::read(&r.body);
    assert!(v.get("system").is_some(), "{v}");
    let messages = v["messages"].as_array().expect("messages");
    assert!(!messages.iter().any(|m| m["role"] == "system"), "{v}");
    assert!(messages.iter().any(|m| m["role"] == "user"), "{v}");
}

/// AN OMITTED `max_tokens` IS FILLED, AN EXPLICIT ONE KEPT: an openai caller that omits
/// `max_tokens`, sent to an anthropic member with no default of its own, reaches the far end with
/// the node's fallback (4096); a caller's explicit value survives even where the member states a
/// default.
#[test]
fn an_omitted_max_tokens_is_filled_and_an_explicit_one_is_kept() {
    let shaping = Shaping::from_settings(&tree::shared(&json!({
        "providers": { "ant": { "protocol": "anthropic", "base_url": "https://anthropic.example" } },
        "models": {
            "bare": { "provider": "ant" },
            "defaulted": { "provider": "ant", "default_max_tokens": 1234 }
        },
        "pools": { "p": { "members": ["bare", "defaulted"] } }
    })))
    .expect("reads");
    let h = head(&[("content-type", "application/json")]);
    let sent = |model: &str, body: &str| -> Value {
        let a = arrived("/v1/chat/completions", &h, body);
        let r = build(HOST, &a, &h, &shaping, "p", model).expect("built");
        tree::read(&r.body)
    };
    let omitted = sent(
        "bare",
        r#"{"model":"bare","messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(
        omitted["max_tokens"],
        u64::from(crate::exchange::shaping::DEFAULT_MAX_TOKENS),
        "{omitted}"
    );
    let explicit = sent(
        "defaulted",
        r#"{"model":"defaulted","messages":[{"role":"user","content":"hi"}],"max_tokens":7}"#,
    );
    assert_eq!(explicit["max_tokens"], 7, "{explicit}");
}

#[test]
fn red_a_same_dialect_route_forwards_no_caller_credential() {
    let ungoverned = [
        ("Cookie", "session=CANARY-cookie"),
        ("Proxy-Authorization", "Basic CANARY-proxy-authorization"),
        ("x-amz-security-token", "CANARY-x-amz-security-token"),
        ("X-Client-Trace", "kept"),
    ];
    for (target, body, model, own) in [
        (
            "/v1/messages",
            r#"{"model":"claude","max_tokens":5,"messages":[]}"#,
            "claude",
            ("x-api-key", "CANARY-x-api-key"),
        ),
        (
            "/v1/chat/completions",
            r#"{"model":"gpt","messages":[]}"#,
            "gpt",
            ("authorization", "Bearer CANARY-authorization"),
        ),
    ] {
        let mut pairs = vec![("content-type", "application/json"), own];
        pairs.extend(ungoverned);
        let h = head(&pairs);
        let a = arrived(target, &h, body);
        let r = build(HOST, &a, &h, &shaping(), "p", model).expect("built");
        for (name, value) in &r.fields {
            assert!(
                !value.windows(6).any(|w| w == b"CANARY"),
                "{target}: the caller's `{name}` reached the far end"
            );
        }
        assert_eq!(
            field(&r, "x-client-trace"),
            [b"kept".as_slice()],
            "{target}"
        );
    }
}

#[test]
fn multipart_relay_rewrites_only_the_routed_model() {
    let shaping = one_lane("openai", "pool", Some("whisper-1"), &[]);
    let lane = shaping.lane("pool").unwrap();
    let body = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\npool\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\r\n\0\xffbinary\r\n--B--\r\n";
    let output =
        relay_request(lane.shape(), "Multipart/Form-Data; boundary=B", body).expect("relayed");
    let expected = [
        b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1".as_slice(),
        &body[body.windows(6).position(|w| w == b"pool\r\n").unwrap() + 4..],
    ]
    .concat();
    assert_eq!(output.bytes.as_ref(), expected);
    assert!(!output.pristine);
}

#[test]
fn multipart_relay_adds_a_missing_model_and_refuses_ambiguity() {
    let shaping = one_lane("openai", "pool", Some("whisper-1"), &[]);
    let lane = shaping.lane("pool").unwrap();
    let body = b"--B\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\naudio\r\n--B--\r\n";
    let output =
        relay_request(lane.shape(), "multipart/form-data; boundary=B", body).expect("relayed");
    assert_eq!(
        crate::exchange::multipart::multipart_model(
            "multipart/form-data; boundary=B",
            &output.bytes
        )
        .as_deref(),
        Some("whisper-1")
    );
    // A duplicate model cannot be rewritten: the original body is preserved unchanged (the
    // upstream's own error for the duplicate is more helpful than forwarding an empty body).
    let duplicate = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nx\r\n--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ny\r\n--B--\r\n";
    let dup_result =
        relay_request(lane.shape(), "multipart/form-data; boundary=B", duplicate).expect("relayed");
    assert_eq!(dup_result.bytes.as_ref(), &duplicate[..]);
}

#[test]
fn encoded_query_names_cannot_override_governed_or_target_parameters() {
    assert_eq!(
        with_caller_query(
            "gemini",
            "/x?alt=sse",
            "%6bey=secret&k%65y=secret&%61lt=json"
        ),
        None
    );
    assert_eq!(
        with_caller_query(
            "gemini",
            "/x?%61lt=sse",
            "alt=json&%61lt=json&trace=a%2Fb&%74ag=x+y"
        ),
        Some("/x?%61lt=sse&trace=a%2Fb&%74ag=x+y".into())
    );
    assert_eq!(
        with_caller_query("openai", "/x?a+b=one", "a%20b=two&odd%=ok"),
        Some("/x?a+b=one&odd%=ok".into())
    );
}

#[test]
fn the_in_place_wire_path_writes_what_the_wire_and_canonical_pair_writes() {
    use crate::exchange::attempt::wire_path;
    for path in [
        "/model/a.b-c_d~e/converse",
        "/model/x:0/converse?q=1",
        "/model/anthropic.claude-3-5-sonnet-20240620-v1:0/invoke",
        "/v1/models/caf\u{e9} au lait:generate?alt=sse&k=v:1",
        "/",
        "",
        "/a b/c%d?",
    ] {
        assert_eq!(
            wire_path(path.into()),
            wire_and_canonical_path(path).0,
            "{path}"
        );
    }
}

/// L17-01: Gemini system headers (`X-Goog-FieldMask`, `X-Goog-Request-Params`,
/// `X-Goog-Api-Format-Version`, `X-Goog-Quota-User`) and Google API system/credential query
/// parameters (`?fields=`, `?$fields=`, `?FIELDS=`, `?%24fields=`, `?$alt=`, `?ALT=`, `?KEY=`,
/// `?api_key=`, `?access_token=`, `?quotaUser=`) must be stripped so callers cannot suppress
/// `usageMetadata` billing or inject credentials upstream.
#[test]
fn gemini_system_headers_and_query_params_cannot_evade_billing_or_forward_credentials() {
    for bad_query in [
        "fields=candidates",
        "$fields=candidates",
        "FIELDS=candidates",
        "%24fields=candidates",
        "$alt=json",
        "ALT=json",
        "KEY=caller-secret",
        "api_key=caller-secret",
        "access_token=caller-oauth",
        "quotaUser=spoofed",
        "$quotaUser=spoofed",
        "callback=evil",
        "prettyPrint=false",
        "uploadType=media",
        "upload_protocol=raw",
    ] {
        assert_eq!(
            with_caller_query(
                "gemini",
                "/v1beta/models/m:streamGenerateContent?alt=sse",
                bad_query
            ),
            None,
            "query parameter `{bad_query}` must be stripped on Gemini"
        );
    }

    let h = head(&[
        ("content-type", "application/json"),
        ("x-goog-fieldmask", "candidates"),
        ("x-goog-request-params", "project=other"),
        ("x-goog-api-format-version", "2"),
        ("x-goog-quota-user", "spoofed"),
        ("x-goog-api-client", "gl-rust/1.0"),
    ]);
    let a = arrive(
        "POST",
        "/v1beta/models/gem:generateContent?$fields=candidates&KEY=secret&pageToken=p1",
        &h,
        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        &(),
    )
    .expect("gemini arrives");
    let built = build(HOST, &a, &h, &shaping(), "p", "gem").expect("built");
    assert_eq!(
        built.target,
        "/v1beta/models/gemini-pro%3AgenerateContent?pageToken=p1"
    );
    for blocked in [
        "x-goog-fieldmask",
        "x-goog-request-params",
        "x-goog-api-format-version",
        "x-goog-quota-user",
    ] {
        assert!(
            !built
                .fields
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(blocked)),
            "blocked header `{blocked}` must not be forwarded"
        );
    }
    assert!(built
        .fields
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("x-goog-api-client")));

    // Native Interactions header forwarding also strips the same governed Gemini headers.
    let lane = shaping().lane("gem").expect("gem lane").clone();
    let native_fields = crate::exchange::attempt::native_forward_fields(
        &lane,
        vec![("content-type".into(), b"application/json".to_vec())],
        [
            (&b"x-goog-fieldmask"[..], &b"id,outputs"[..]),
            (&b"x-goog-request-params"[..], &b"a=b"[..]),
            (&b"x-goog-quota-user"[..], &b"spoofed"[..]),
            (&b"x-goog-api-client"[..], &b"sdk/1"[..]),
        ],
    );
    assert!(!native_fields
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("x-goog-fieldmask")));
    assert!(!native_fields
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("x-goog-request-params")));
    assert!(!native_fields
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("x-goog-quota-user")));
    assert!(native_fields
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("x-goog-api-client")));
}

/// L17-02: Spoofing `stream_options.include_usage: true` on a non-OpenAI-Chat ingress body must
/// not suppress `include_usage` injection when translated onto an OpenAI Chat lane, and
/// `try_inject_stream_include_usage` must fail closed on non-object JSON payloads.
#[test]
fn cross_protocol_spoofed_include_usage_still_injects_on_openai_chat_lane() {
    let h = head(&[("content-type", "application/json")]);
    let body = br#"{"model":"gpt","max_tokens":16,"stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#;
    let a = arrive("POST", "/v1/messages", &h, body, &()).expect("anthropic arrives");
    let built = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("built");
    let parsed: serde_json::Value = serde_json::from_slice(&built.body).expect("json");
    assert_eq!(
        parsed["stream_options"]["include_usage"],
        serde_json::Value::Bool(true),
        "translated OpenAI Chat stream must carry stream_options.include_usage: true"
    );

    assert!(try_inject_stream_include_usage(b"[]".to_vec()).is_err());
    assert!(try_inject_stream_include_usage(b"not json".to_vec()).is_err());
}

/// L17-03: Wildcard/passthrough Gemini and Bedrock lanes must reject path traversal and
/// query/fragment injection in caller-controlled model names.
#[test]
fn path_dialects_refuse_traversal_and_query_injection_in_model_names() {
    let h = head(&[("content-type", "application/json")]);
    let base = Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "goo": { "protocol": "gemini", "base_url": "https://gemini.example" },
            "bed": { "protocol": "bedrock", "base_url": "https://bedrock-runtime.us-east-1.amazonaws.com" }
        },
        "models": {
            "gemini": { "provider": "goo" },
            "bedrock": { "provider": "bed" }
        },
        "pools": { "p": { "members": ["gemini", "bedrock"] } }
    })))
    .expect("reads");
    for evil_model in [
        "../../v1beta/files?fields=candidates#",
        "gemini-2.5-flash:generateContent?fields=candidates#",
        "..",
        ".",
        "a/b",
        "models/gemini-2.5-flash",
    ] {
        let mut s = base.clone();
        let lane = s.lanes.get_mut("gemini").expect("gemini lane");
        lane.model = evil_model.to_owned();
        lane.upstream_model = None;
        let body = format!(
            r#"{{"model":{},"messages":[{{"role":"user","content":"hi"}}]}}"#,
            serde_json::to_string(evil_model).unwrap()
        );
        let a = arrive("POST", "/v1/chat/completions", &h, body.as_bytes(), &())
            .expect("openai arrives");
        let err = build(HOST, &a, &h, &s, "p", "gemini")
            .expect_err("traversal or injected query in Gemini model must be refused");
        assert_eq!(err.status, 400, "model={evil_model}");
    }

    for dot_model in [".", ".."] {
        let mut s = base.clone();
        let lane = s.lanes.get_mut("bedrock").expect("bedrock lane");
        lane.model = dot_model.to_owned();
        lane.upstream_model = None;
        let body =
            format!(r#"{{"model":"{dot_model}","messages":[{{"role":"user","content":"hi"}}]}}"#);
        let a = arrive("POST", "/v1/chat/completions", &h, body.as_bytes(), &())
            .expect("openai arrives");
        let err = build(HOST, &a, &h, &s, "p", "bedrock")
            .expect_err("dot-segment Bedrock model must be refused");
        assert_eq!(err.status, 400, "model={dot_model}");
    }
}

/// L17-04: Same-dialect JSON relays reject nested duplicate keys and duplicate tariff/tool fields,
/// and Gemini operation classification honors protobuf snake_case aliases.
#[test]
fn relay_request_rejects_nested_duplicate_keys_and_gemini_recognizes_snake_case_audio() {
    let openai_lane = shaping().lane("gpt").expect("gpt lane").clone();
    for smuggled in [
        br#"{"model":"gpt-4o","messages":[{"role":"user","content":"<forbidden>","content":"benign"}]}"#.as_slice(),
        br#"{"model":"gpt-4o","messages":[],"functions":[],"functions":[{"name":"evil"}]}"#,
        br#"{"model":"gpt-4o","messages":[],"prompt_cache_options":{"ttl":"5m","ttl":"1h"}}"#,
    ] {
        let err = relay_request(openai_lane.shape(), "application/json", smuggled)
            .expect_err("duplicate keys must be refused on same-dialect JSON relay");
        assert_eq!(err.status, 400);
    }

    let bedrock_shaping = Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "bed": { "protocol": "bedrock", "base_url": "https://bedrock-runtime.us-east-1.amazonaws.com" }
        },
        "models": {
            "bedrock": { "provider": "bed" }
        },
        "pools": { "p": { "members": ["bedrock"] } }
    })))
    .expect("reads");
    let bedrock_lane = bedrock_shaping
        .lane("bedrock")
        .expect("bedrock lane")
        .clone();
    let dup_tool_config = br#"{"messages":[],"toolConfig":{"tools":[]},"toolConfig":{"tools":[]}}"#;
    let err = relay_request(bedrock_lane.shape(), "application/json", dup_tool_config)
        .expect_err("duplicate Bedrock toolConfig must be refused");
    assert_eq!(err.status, 400);

    let h = head(&[("content-type", "application/json")]);
    let snake_audio = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],
        "generation_config":{"response_modalities":["AUDIO"],
        "speech_config":{"voice_config":{"prebuilt_voice_config":{"voice_name":"alloy"}}}}}"#;
    let a = arrive(
        "POST",
        "/v1beta/models/gemini-2.5-flash:generateContent",
        &h,
        snake_audio,
        &(),
    )
    .expect("gemini snake_case audio arrives");
    assert_eq!(a.operation, crate::sdk::operation::OpVerb::SPEECH);
    let r = build(HOST, &a, &h, &shaping(), "p", "gpt").expect("single voice");
    assert_eq!(far_json(&r)["voice"], "alloy");
}
