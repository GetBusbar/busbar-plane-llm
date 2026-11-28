// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;
use crate::codec::egress_prep::LaneCaps;
use crate::codec::ir::prompt_cache::{BREAKPOINT, OPTIONS, RETENTION};
use crate::common::tree::{self, json, Value};
use crate::exchange::{
    arrive::arrive,
    attempt,
    reply::{At, Reply, ReplyCtx},
    shaping::Shaping,
};

const HOST: &dyn crate::codec::cells::CodecHost = crate::codec::test_host::HOST;

fn settings(required: bool) -> Value {
    json!({
        "providers":{"p":{"protocol":"responses","model_capabilities":[
            {"models":["cache-v1"],"responses_cache_ttl":required},
            {"models":["*"],"responses_cache_ttl":false}
        ]},"other":{"protocol":"openai"}},
        "models":{"selected":{"provider":"p","upstream_model":"cache-v1"},
            "legacy":{"provider":"p","upstream_model":"cache-v0"},"other":{"provider":"other"}}
    })
}

fn request() -> Value {
    json!({"model":"selected", "input":[{"role":"user","content":[{
        "type":"input_text","text":"hello", "prompt_cache_breakpoint":{"mode":"explicit","ttl":"12h"}
    }]}], "prompt_cache_options":{"mode":"explicit","ttl":"30m","prewarm":false}})
}

#[test]
fn cache_capability_matches_the_configured_upstream_version() {
    let shape = Shaping::from_settings(&tree::shared(&settings(true))).unwrap();
    assert!(shape.lane("selected").unwrap().caps.responses_cache_ttl);
    assert!(!shape.lane("legacy").unwrap().caps.responses_cache_ttl);
    assert!(!shape.lane("other").unwrap().caps.responses_cache_ttl);
    let mut bad = settings(true);
    bad["models"]["selected"]["protocol"] = json!("openai");
    assert!(Shaping::from_settings(&tree::shared(&bad))
        .unwrap_err()
        .contains("responses_cache_ttl"));
    bad = settings(true);
    bad["providers"]["p"]["model_capabilities"][0]["responses_cache_ttl"] = json!("yes");
    assert!(Shaping::from_settings(&tree::shared(&bad)).is_err());
}

#[test]
fn declared_native_controls_preserve_lifetimes_breakpoints_and_prewarm() {
    let shape = Shaping::from_settings(&tree::shared(&settings(true))).unwrap();
    let body = request();
    let bytes = body.to_string();
    let arrival = arrive("POST", "/v1/responses", &[], bytes.as_bytes(), &()).unwrap();
    let result = attempt::build(HOST, &arrival, &[], &shape, "selected", "selected").unwrap();
    let mut expected = body;
    expected["model"] = json!("cache-v1");
    assert_eq!(tree::read(&result.body), expected);
}

#[test]
fn native_and_cross_protocol_attempts_refuse_unsupported_cache_controls() {
    let body = request().to_string();
    let arrival = arrive("POST", "/v1/responses", &[], body.as_bytes(), &()).unwrap();
    for (required, member) in [(false, "selected"), (true, "legacy"), (true, "other")] {
        let shape = Shaping::from_settings(&tree::shared(&settings(required))).unwrap();
        let failure = attempt::build(HOST, &arrival, &[], &shape, member, member).unwrap_err();
        assert_eq!(failure.status, 400, "{member}");
        assert!(failure.message.contains("cache"));
    }
}

#[test]
fn malformed_or_unknown_controls_never_silently_degrade() {
    let caps = LaneCaps {
        responses_cache_ttl: true,
        ..Default::default()
    };
    for options in [
        json!({"ttl":"24h"}),
        json!({"ttl":null}),
        json!({"mode":"auto"}),
        json!({"prewarm":1}),
        json!({"unknown":true}),
        json!(null),
    ] {
        let mut body = request();
        body[OPTIONS] = options;
        assert!(
            validate_request_bytes(
                "responses",
                "responses",
                caps,
                Some(crate::codec::wire::document(&tree::bytes(&body)).expect("a JSON document")),
                &[]
            )
            .is_err(),
            "{body}"
        );
    }
    for point in [
        json!({"mode":"implicit"}),
        json!({"ttl":"12h"}),
        json!({"mode":"explicit","ttl":"1h"}),
        json!(null),
    ] {
        let mut body = request();
        body["input"][0]["content"][0][BREAKPOINT] = point;
        assert!(
            validate_request_bytes(
                "responses",
                "responses",
                caps,
                Some(crate::codec::wire::document(&tree::bytes(&body)).expect("a JSON document")),
                &[]
            )
            .is_err(),
            "{body}"
        );
    }
    // The spec: `prompt_cache_retention` (a maximum) and `prompt_cache_options.ttl` (a minimum)
    // "are independent and do not interact", so a TTL model takes both; a value outside the
    // retention enum is still refused.
    let mut body = request();
    body[RETENTION] = json!("24h");
    assert!(validate_request_bytes(
        "responses",
        "responses",
        caps,
        Some(crate::codec::wire::document(&tree::bytes(&body)).expect("a JSON document")),
        &[]
    )
    .is_ok());
    body[RETENTION] = json!("forever");
    assert!(validate_request_bytes(
        "responses",
        "responses",
        caps,
        Some(crate::codec::wire::document(&tree::bytes(&body)).expect("a JSON document")),
        &[]
    )
    .is_err());
    let schema = json!({"tools":[{"type":"function","parameters":{"properties":{"prompt_cache_breakpoint":{"type":"string"}}}}]});
    assert!(validate_request_bytes(
        "responses",
        "openai",
        LaneCaps::NONE,
        Some(crate::codec::wire::document(&tree::bytes(&schema)).expect("a JSON document")),
        &[]
    )
    .is_ok());
    let retention = json!({"prompt_cache_retention":"24h"});
    assert!(validate_request_bytes(
        "responses",
        "responses",
        LaneCaps::NONE,
        Some(crate::codec::wire::document(&tree::bytes(&retention)).expect("a JSON document")),
        &[]
    )
    .is_ok());
    // Across dialects a retention policy is dropped at the seam with a warn (protocols.md): it
    // bounds how long a prefix is kept, never what a write is billed at.
    assert!(validate_request_bytes(
        "responses",
        "openai",
        LaneCaps::NONE,
        Some(crate::codec::wire::document(&tree::bytes(&retention)).expect("a JSON document")),
        &[]
    )
    .is_ok());
}

/// The openai-python v3.56.0 all-params chat body's cache members, plus a 30m content breakpoint.
fn chat_request() -> Value {
    json!({"model":"other", "messages":[{"role":"user","content":[{
        "type":"text","text":"hello", "prompt_cache_breakpoint":{"mode":"explicit","ttl":"30m"}
    }]}], "prompt_cache_key":"prompt-cache-key-1234",
        "prompt_cache_options":{"mode":"implicit","ttl":"30m"}, "prompt_cache_retention":"in_memory"})
}

#[test]
fn same_protocol_chat_carries_spec_valid_cache_controls_unchanged() {
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    let body = chat_request();
    let bytes = body.to_string();
    let arrival = arrive("POST", "/v1/chat/completions", &[], bytes.as_bytes(), &()).unwrap();
    let result = attempt::build(HOST, &arrival, &[], &shape, "other", "other").unwrap();
    let sent = tree::read(&result.body);
    let mut expected = body;
    expected["model"] = sent["model"].clone();
    assert_eq!(sent, expected);
    assert!(
        result.dropped_controls.is_empty(),
        "{:?}",
        result.dropped_controls
    );
}

#[test]
fn same_protocol_responses_carries_every_spec_valid_cache_control() {
    // The openai-python v3.56.0 all-params Responses cache members, on a TTL lane and on a lane
    // that declares no partition (30m is the default lifetime: asking for it bills as asking for
    // nothing).
    let body = json!({"model":"selected", "input":"hello", "prompt_cache_key":"prompt-cache-key-1234",
        "prompt_cache_options":{"comparison_response_id":"resp_123","mode":"implicit","prewarm":true,"ttl":"30m"},
        "prompt_cache_retention":"in_memory"});
    let bytes = body.to_string();
    let arrival = arrive("POST", "/v1/responses", &[], bytes.as_bytes(), &()).unwrap();
    for required in [true, false] {
        let shape = Shaping::from_settings(&tree::shared(&settings(required))).unwrap();
        let result = attempt::build(HOST, &arrival, &[], &shape, "selected", "selected").unwrap();
        let mut expected = body.clone();
        expected["model"] = json!("cache-v1");
        assert_eq!(tree::read(&result.body), expected, "required={required}");
    }
}

#[test]
fn a_12h_lifetime_without_a_declared_partition_is_refused_on_chat() {
    // Chat usage reports one aggregate write count: a 12h write could only settle at the
    // aggregate rate, a tier the upstream did not report.
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    let mut point = chat_request();
    point["messages"][0]["content"][0][BREAKPOINT]["ttl"] = json!("12h");
    let mut option = chat_request();
    option[OPTIONS]["ttl"] = json!("12h");
    for body in [point, option] {
        let bytes = body.to_string();
        let arrival = arrive("POST", "/v1/chat/completions", &[], bytes.as_bytes(), &()).unwrap();
        let failure = attempt::build(HOST, &arrival, &[], &shape, "other", "other").unwrap_err();
        assert_eq!(failure.status, 400, "{body}");
        assert!(failure.message.contains("cache"), "{}", failure.message);
    }
}

/// A Responses body whose cache controls a chat lane cannot express, none of them an opt-out.
fn crossing_request() -> Value {
    json!({"model":"other", "input":[{"role":"user","content":[{
        "type":"input_text","text":"hello", "prompt_cache_breakpoint":{"mode":"explicit","ttl":"12h"}
    }]}], "prompt_cache_options":{"comparison_response_id":"resp_123","mode":"implicit","ttl":"12h"},
        "prompt_cache_retention":"in_memory"})
}

#[test]
fn cross_protocol_cache_controls_are_dropped_with_a_warning() {
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    let bytes = crossing_request().to_string();
    let arrival = arrive("POST", "/v1/responses", &[], bytes.as_bytes(), &()).unwrap();
    let result = attempt::build(HOST, &arrival, &[], &shape, "other", "other").unwrap();
    let sent = String::from_utf8(result.body.to_vec()).unwrap();
    for name in [OPTIONS, RETENTION, BREAKPOINT] {
        assert!(!sent.contains(name), "{name} reached the chat lane: {sent}");
    }
    for name in [OPTIONS, RETENTION] {
        assert!(
            result
                .dropped_controls
                .iter()
                .any(|path| path.contains(name)),
            "{name} dropped silently: {:?}",
            result.dropped_controls
        );
    }
}

#[test]
fn cross_protocol_cache_opt_outs_are_refused_not_dropped() {
    // Dropping either would make the far end bill what the request opted out of: generated
    // output (prewarm), or an implicit cache write (explicit mode).
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    for (key, value) in [("prewarm", json!(true)), ("mode", json!("explicit"))] {
        let mut body = crossing_request();
        body[OPTIONS][key] = value;
        let bytes = body.to_string();
        let arrival = arrive("POST", "/v1/responses", &[], bytes.as_bytes(), &()).unwrap();
        let failure = attempt::build(HOST, &arrival, &[], &shape, "other", "other").unwrap_err();
        assert_eq!(failure.status, 400, "{key}");
        assert!(failure.message.contains(key), "{}", failure.message);
    }
}

#[test]
fn a_dropped_cache_control_produces_no_cache_tier_charge() {
    // The 12h lifetime is dropped on the way to the chat lane; the reply is billed exactly as the
    // upstream reported it, and no 30m/12h tier the upstream did not report is ever priced.
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    let bytes = crossing_request().to_string();
    let arrival = arrive("POST", "/v1/responses", &[], bytes.as_bytes(), &()).unwrap();
    attempt::build(HOST, &arrival, &[], &shape, "other", "other").unwrap();
    let ctx = ReplyCtx {
        arrived: &arrival,
        lane: shape.lane("other").unwrap(),
        intent: attempt::StreamIntent::default(),
        caller_owned: false,
        translate_cap: 65536,
    };
    let mut reply = Reply::new(HOST, &ctx, 200, &[(b"content-type", b"application/json")]);
    let wire = json!({"id":"chatcmpl-cache", "object":"chat.completion", "created":1, "model":"other",
        "choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":100,"completion_tokens":7,"total_tokens":107,
            "prompt_tokens_details":{"cached_tokens":30,"cache_write_tokens":20}}})
    .to_string();
    let result = reply.feed(HOST, &ctx, wire.as_bytes(), true, At::default());
    assert!(
        result.units.refused_counts.is_empty(),
        "{:?}",
        result.units.refused_counts
    );
    let counts = result.units.exact_counts.as_ref().unwrap();
    for (class, count) in [
        ("input", "50"),
        ("cache_read", "30"),
        ("cache_write", "20"),
        ("output", "7"),
    ] {
        assert_eq!(
            counts.get(class).map(ToString::to_string).as_deref(),
            Some(count),
            "{class}: {counts:?}"
        );
    }
    for tier in [
        crate::codec::ir::open_class::CACHE_WRITE_30M_CLASS,
        crate::codec::ir::open_class::CACHE_WRITE_12H_CLASS,
    ] {
        assert!(!counts.contains_key(tier), "{tier}: {counts:?}");
    }
}

fn response(split: bool) -> Value {
    let mut body = json!({"id":"resp-cache", "object":"response", "status":"completed", "model":"legacy-forged", "created_at":1,
        "output":[],"usage":{"input_tokens":100,"output_tokens":7,"total_tokens":107,
        "input_tokens_details":{"cached_tokens":30,"cache_write_tokens":20}}});
    if split {
        body["usage"]["input_tokens_details"]["cache_write_tokens_details"] =
            json!({"ttl_30m_tokens":0,"ttl_12h_tokens":20});
    }
    body
}

#[test]
fn required_split_is_pinned_to_lane_on_native_and_translated_replies() {
    for (required, split, translated) in [
        (true, false, false),
        (true, true, false),
        (false, false, false),
        (true, false, true),
    ] {
        let shape = Shaping::from_settings(&tree::shared(&settings(required))).unwrap();
        let path = if translated {
            "/v1/chat/completions"
        } else {
            "/v1/responses"
        };
        let arrival = arrive(
            "POST",
            path,
            &[],
            br#"{"model":"selected","input":"hi","messages":[{"role":"user","content":"hi"}]}"#,
            &(),
        )
        .unwrap();
        let ctx = ReplyCtx {
            arrived: &arrival,
            lane: shape.lane("selected").unwrap(),
            intent: attempt::StreamIntent::default(),
            caller_owned: false,
            translate_cap: 65536,
        };
        let mut reply = Reply::new(HOST, &ctx, 200, &[(b"content-type", b"application/json")]);
        let wire = response(split).to_string();
        let result = reply.feed(HOST, &ctx, wire.as_bytes(), true, At::default());
        let counts = result.units.exact_counts.as_ref().unwrap();
        assert_eq!(counts.get("output").unwrap().to_string(), "7");
        if required && !split {
            assert!(!result.units.refused_counts.is_empty());
            assert!(!counts.contains_key("input") && !counts.contains_key("cache_write"));
        } else {
            assert!(
                result.units.refused_counts.is_empty(),
                "{:?}",
                result.units.refused_counts
            );
        }
        if !translated {
            assert_eq!(result.bytes.as_ref(), wire.as_bytes());
        }
    }
}

#[test]
fn streamed_and_cut_replies_cannot_settle_an_unattributed_aggregate() {
    for cut in [false, true] {
        let shape = Shaping::from_settings(&tree::shared(&settings(true))).unwrap();
        let arrival = arrive(
            "POST",
            "/v1/responses",
            &[],
            br#"{"model":"selected","input":"hi","stream":true}"#,
            &(),
        )
        .unwrap();
        let ctx = ReplyCtx {
            arrived: &arrival,
            lane: shape.lane("selected").unwrap(),
            intent: attempt::StreamIntent {
                wants_stream: true,
                client_include_usage: false,
            },
            caller_owned: false,
            translate_cap: 65536,
        };
        let mut reply = Reply::new(HOST, &ctx, 200, &[(b"content-type", b"text/event-stream")]);
        let event = format!(
            "event: response.completed\ndata: {}\n\n",
            json!({"type":"response.completed","response":response(false)})
        );
        let first = reply.feed(HOST, &ctx, event.as_bytes(), false, At::default());
        assert!(!first
            .units
            .exact_counts
            .as_ref()
            .is_some_and(|counts| counts.contains_key("cache_write")));
        let result = if cut {
            reply.cut(HOST, &ctx, true)
        } else {
            reply.feed(HOST, &ctx, b"", true, At::default())
        };
        assert!(!result.units.refused_counts.is_empty(), "cut={cut}");
        assert!(!result
            .units
            .exact_counts
            .as_ref()
            .unwrap()
            .contains_key("cache_write"));
    }
}

#[test]
fn escaped_control_names_cannot_bypass_native_validation() {
    let wire = br#"{"model":"selected","input":"hi","prompt_cache_\u006fptions":{"ttl":"12h"}}"#;
    assert!(validate_request_bytes("responses", "responses", LaneCaps::NONE, None, wire).is_err());
    let shape = Shaping::from_settings(&tree::shared(&settings(false))).unwrap();
    let arrival = arrive("POST", "/v1/responses", &[], wire, &()).unwrap();
    assert_eq!(
        attempt::build(HOST, &arrival, &[], &shape, "selected", "selected")
            .unwrap_err()
            .status,
        400
    );
}
