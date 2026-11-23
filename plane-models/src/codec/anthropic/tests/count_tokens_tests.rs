// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `POST /v1/messages/count_tokens`: the request is read as Anthropic's own (its `model` names the
//! pool), sent only to an Anthropic member at that member's count path with its wire model, refused
//! in the Anthropic error shape when the member cannot count, and its answer relayed byte for byte
//! with no usage (Anthropic does not bill a count; nothing here invents one).

use super::*;
use crate::codec::cells::RequestHandler;
use crate::codec::protocol::KIND_INVALID_REQUEST;
use crate::common::tree::{self, json, JsonValueTrait, Value};
use crate::common::TestHost;
use crate::exchange::arrive::{arrive, Arrived, Decline};
use crate::exchange::attempt::{build, stream_intent};
use crate::exchange::reply::{At, Reply, ReplyCtx, Units, Verdict};
use crate::exchange::shaping::Shaping;

const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

const COUNT_PATH: &str = "/v1/messages/count_tokens";

const HEAD: &[(&[u8], &[u8])] = &[
    ("content-type".as_bytes(), "application/json".as_bytes()),
    ("anthropic-version".as_bytes(), "2023-06-01".as_bytes()),
    (
        "anthropic-beta".as_bytes(),
        "token-counting-2024-11-01".as_bytes(),
    ),
];

/// A count request as the Anthropic SDK writes it: no `max_tokens`, odd spacing and key order kept.
const BODY: &str =
    r#"{"messages": [{"role":"user","content":"hello"}], "model":"claude", "system":"be brief"}"#;

fn shaping() -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "ant": { "protocol": "anthropic", "base_url": "https://anthropic.example" },
            "oai": { "protocol": "openai", "base_url": "https://api.example" },
            "vertex": {
                "protocol": "anthropic",
                "base_url": "https://vertex.example",
                "path_base": "/v1/projects/p/locations/l/publishers/anthropic/models"
            },
            "fixed": { "protocol": "anthropic", "base_url": "https://x.example", "path": "/gw/messages" }
        },
        "models": {
            "claude": { "provider": "ant", "upstream_model": "claude-wire" },
            "gpt": { "provider": "oai" },
            "claude-vertex": { "provider": "vertex" },
            "claude-fixed": { "provider": "fixed" }
        },
        "pools": { "p": { "members": ["gpt", "claude"] } }
    })))
    .expect("reads")
}

fn arrived(body: &str) -> Arrived {
    arrive("POST", COUNT_PATH, HEAD, body.as_bytes(), &()).expect("a count arrives")
}

#[test]
fn count_tokens_resolves_to_its_own_operation_beside_messages() {
    let h = AnthropicRequestHandler;
    let op = h
        .resolve_operation(COUNT_PATH, b"")
        .expect("the count path names an operation");
    assert_eq!(op.name(), "count_tokens");
    assert!(h.operation_handler(op).is_some(), "Anthropic serves it");
    assert_eq!(h.resolve_operation("/v1/messages", b""), Some(OpVerb::CHAT));
    for path in [
        "/v1/messages/count_tokens/x",
        "/v1/messages/count",
        "/v1/count_tokens",
    ] {
        assert_eq!(h.resolve_operation(path, b""), None, "{path}");
    }
}

#[test]
fn count_tokens_requires_a_model_and_answers_in_the_anthropic_shape() {
    let refused = arrive(
        "POST",
        COUNT_PATH,
        HEAD,
        br#"{"messages":[{"role":"user","content":"hi"}]}"#,
        &(),
    )
    .expect_err("no model is no count");
    assert_eq!(refused.why, Decline::MissingModel);
    assert_eq!(refused.status, 400);
    assert_eq!(refused.envelope, "anthropic");
    assert_eq!(refused.kind, KIND_INVALID_REQUEST);

    let a = arrived(BODY);
    assert_eq!(a.dialect, "anthropic");
    assert_eq!(a.operation.name(), "count_tokens");
    assert_eq!(
        a.model, "claude",
        "the body's model names the pool or model core walks"
    );
}

#[test]
fn count_tokens_goes_to_the_members_count_path_with_its_wire_model() {
    let a = arrived(BODY);
    let r = build(HOST, &a, HEAD, &shaping(), "p", "claude").expect("an Anthropic member counts");
    assert_eq!(r.verb, "POST");
    assert_eq!(r.target, COUNT_PATH, "the member's own count path");
    assert!(r.dropped_controls.is_empty());
    assert_eq!(
        r.body,
        BODY.replace(r#""model":"claude""#, r#""model":"claude-wire""#)
            .as_bytes(),
        "only the model is rewritten; every other byte is the caller's"
    );
    let sent: Value = tree::read(&r.body);
    assert!(sent["max_tokens"].is_null(), "nothing is added");
    assert_eq!(sent["model"], "claude-wire");
    let beta: Vec<&[u8]> = r
        .fields
        .iter()
        .filter(|(n, _)| n == "anthropic-beta")
        .map(|(_, v)| v.as_slice())
        .collect();
    assert_eq!(
        beta,
        [&b"token-counting-2024-11-01"[..]],
        "the caller's beta is relayed"
    );
}

#[test]
fn count_tokens_is_refused_400_where_the_member_cannot_count() {
    let a = arrived(BODY);
    let shaping = shaping();
    for member in ["gpt", "claude-vertex", "claude-fixed"] {
        let refused = build(HOST, &a, HEAD, &shaping, "p", member)
            .expect_err("no count is sent where the member cannot count");
        assert_eq!(refused.status, 400, "{member}");
        assert_eq!(refused.envelope, "anthropic", "{member}");
        assert_eq!(refused.kind, KIND_INVALID_REQUEST, "{member}");
        assert!(
            refused.message.contains("no member that counts tokens"),
            "{member}: {}",
            refused.message
        );
        assert!(
            !refused.message.contains(member),
            "the member is named only in the audit row"
        );
        assert!(refused.audit.is_some(), "{member}: the refusal is audited");
    }
}

#[test]
fn count_tokens_answer_is_relayed_byte_exact_with_no_usage() {
    let a = arrived(BODY);
    let shaping = shaping();
    let lane = shaping.lane("claude").expect("a lane");
    let handler = crate::exchange::handler_of(&a).expect("the count's cell");
    let ctx = ReplyCtx {
        arrived: &a,
        lane,
        intent: stream_intent(handler, a.parsed.as_ref()),
        caller_owned: false,
        translate_cap: shaping.translate_cap(),
    };
    assert!(!ctx.intent.wants_stream, "a count never streams");
    let far: &[u8] = br#"{"input_tokens": 2095}"#;
    let head: &[(&[u8], &[u8])] = &[("content-type".as_bytes(), "application/json".as_bytes())];
    let mut reply = Reply::new(HOST, &ctx, 200, head);
    let piece = reply.feed(HOST, &ctx, far, true, At::default());
    assert_eq!(piece.verdict, Verdict::Ok);
    assert!(piece.fault.is_none());
    assert!(piece.done);
    assert_eq!(piece.head.as_ref().map(|h| h.status), Some(200));
    assert_eq!(&piece.bytes[..], far, "the provider's count, byte for byte");
    assert_eq!(piece.units, Units::default(), "a count reports no usage");
}
