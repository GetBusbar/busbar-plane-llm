// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A path-model arrival (Gemini `:generateContent`, Bedrock Converse) is read by the one validating
//! span scan: the door builds no JSON tree of the caller's body, takes a body that already states
//! what its URL states, and records the member index of the bytes it keeps.

use crate::common::tree::{self, json, Value};
use crate::exchange::arrive::{
    arrive, arrive_kept, copy_count, dom_count, scan, splice_path_facts, Arrived, Decline,
};
use crate::exchange::attempt::{build, intent_of};
use crate::exchange::shaping::Shaping;

const JSON_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

const GEMINI_BODY: &[u8] = br#"{ "contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"temperature":1.50,"maxOutputTokens":9007199254740993} }"#;

const CONVERSE_BODY: &[u8] = br#"{ "messages":[{"role":"user","content":[{"text":"hi"}]}],"inferenceConfig":{"temperature":1.50,"maxTokens":9007199254740993} }"#;

const CLAUDE_ON_BEDROCK: &str = "anthropic.claude-3-5-sonnet-20241022-v2:0";

/// Gemini's array-stream key, the one a stream asked for without `alt=sse` carries.
fn shim_key() -> &'static str {
    crate::codec::DECLS
        .iter()
        .find_map(|d| d.array_stream_shim_key)
        .expect("one dialect declares its array-stream key")
}

/// `body` arrives at `target`, with the count of trees the door built of it.
fn arrive_counted(target: &str, body: &[u8]) -> (Arrived, usize) {
    dom_count::reset();
    let arrived = arrive("POST", target, JSON_HEAD, body, &())
        .unwrap_or_else(|d| panic!("{target}: refused {d:?}"));
    (arrived, dom_count::builds())
}

/// Assert the door built and holds no tree of `body`, and that its facts are the URL's.
fn arrives_without_a_tree(target: &str, body: &[u8], model: &str, stream: bool) {
    let (arrived, builds) = arrive_counted(target, body);
    assert_eq!(builds, 0, "{target}: the door built a tree of the body");
    assert!(!arrived.has_dom_tree(), "{target}: the door holds a tree");
    assert!(arrived.is_json(), "{target}");
    assert_eq!(arrived.model, model, "{target}");
    assert_eq!(intent_of(&arrived).wants_stream, stream, "{target}");
    let kept: Value = tree::read(&arrived.body);
    assert_eq!(kept["model"], model, "{target}");
    assert_eq!(kept["stream"], stream, "{target}");
}

#[test]
fn a_gemini_arrival_builds_no_tree() {
    for (target, stream) in [
        ("/v1beta/models/gemini-2.5-pro:generateContent", false),
        ("/v1beta/models/gemini-2.5-pro:streamGenerateContent", true),
        (
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
            true,
        ),
        ("/v1/models/gemini-2.5-pro:generateContent", false),
    ] {
        arrives_without_a_tree(target, GEMINI_BODY, "gemini-2.5-pro", stream);
    }
}

#[test]
fn a_bedrock_converse_arrival_builds_no_tree() {
    for (action, stream) in [("converse", false), ("converse-stream", true)] {
        for id in [
            "anthropic.claude-3-5-sonnet-20241022-v2:0",
            "anthropic.claude-3-5-sonnet-20241022-v2%3A0",
        ] {
            let target = format!("/model/{id}/{action}");
            arrives_without_a_tree(&target, CONVERSE_BODY, CLAUDE_ON_BEDROCK, stream);
        }
    }
}

#[test]
fn a_refused_path_model_body_builds_no_tree() {
    for target in ["/v1beta/models/m:generateContent", "/model/m/converse"] {
        for (body, why) in [
            (b"{ not json".as_slice(), Decline::BodyParse),
            (b"", Decline::BodyParse),
            (br#"{"a":"\ud800"}"#, Decline::BodyParse),
            (b"[1]", Decline::NotAnObject),
            (br#""model""#, Decline::NotAnObject),
            (b"null", Decline::NotAnObject),
        ] {
            dom_count::reset();
            let refused = arrive("POST", target, JSON_HEAD, body, &()).expect_err("refused");
            let shown = String::from_utf8_lossy(body);
            assert_eq!((refused.why, refused.status), (why, 400), "{shown}");
            assert_eq!(dom_count::builds(), 0, "{target}: {shown}");
        }
    }
}

/// A body that already states every fact its URL states needs no edit: it is taken, and the memory
/// core lent is kept as it is.
#[test]
fn a_body_that_states_its_urls_facts_is_accepted_and_kept_as_lent() {
    let array_stream = format!(
        r#"{{"contents":[],"model":"cheap","stream":true,"{}":true}}"#,
        shim_key()
    );
    for (target, body, stream) in [
        (
            "/v1beta/models/cheap:generateContent",
            r#"{"model":"cheap","stream":false,"contents":[]}"#,
            false,
        ),
        (
            "/v1beta/models/cheap:streamGenerateContent?alt=sse",
            r#"{"contents":[], "stream" : true , "model" : "cheap"}"#,
            true,
        ),
        (
            "/v1beta/models/cheap:streamGenerateContent",
            array_stream.as_str(),
            true,
        ),
        (
            "/model/cheap/converse",
            r#"{"model":"cheap","stream":false,"messages":[]}"#,
            false,
        ),
        (
            "/model/cheap/converse-stream",
            r#"{"mod\u0065l":"ch\u0065ap","stream":true,"messages":[]}"#,
            true,
        ),
    ] {
        let lent = bytes::Bytes::copy_from_slice(body.as_bytes());
        copy_count::reset();
        dom_count::reset();
        let arrived = arrive_kept("POST", target, JSON_HEAD, lent.clone(), &())
            .unwrap_or_else(|d| panic!("{target} {body}: refused {d:?}"));
        assert_eq!(arrived.model, "cheap", "{target}");
        assert_eq!(intent_of(&arrived).wants_stream, stream, "{target}");
        assert_eq!(arrived.body, lent, "{target}: the caller's bytes stand");
        assert_eq!(
            arrived.body.as_ptr(),
            lent.as_ptr(),
            "{target}: the arrival keeps the lent memory itself"
        );
        assert_eq!(copy_count::copies(), 0, "{target}: the door copied it");
        assert_eq!(dom_count::builds(), 0, "{target}: the door built a tree");

        let (borrowed, _) = arrive_counted(target, body.as_bytes());
        assert_eq!(&borrowed.body[..], body.as_bytes(), "{target}: borrowed");
    }
}

/// The URL decides: a member that agrees stays, one that is absent, contradicts the URL or is of
/// another type is written, and nothing of it is a refusal.
#[test]
fn the_urls_facts_are_written_over_whatever_the_body_states() {
    for target in [
        "/v1beta/models/cheap:generateContent",
        "/model/cheap/converse",
    ] {
        for body in [
            r#"{"model":"cheap","x":1}"#,
            r#"{"stream":false,"x":1}"#,
            r#"{"model":"expensive","stream":false,"x":1}"#,
            r#"{"model":"cheap","stream":true,"x":1}"#,
            r#"{"model":7,"stream":"no","x":1}"#,
            r#"{"model":null,"stream":null,"x":1}"#,
            r#"{"model":"cheap","stream":false,"mod\u0065l":"expensive","x":1}"#,
            r#"{"model":"expensive","stream":false,"model":"cheap","x":1}"#,
            r#"{"model":{"a":1,"a":2},"x":1}"#,
        ] {
            let (arrived, builds) = arrive_counted(target, body.as_bytes());
            assert_eq!(arrived.model, "cheap", "{target} {body}");
            assert_eq!(builds, 0, "{target} {body}");
            let kept = String::from_utf8_lossy(&arrived.body);
            assert!(!kept.contains("expensive"), "{target}: {kept}");
            let kept: Value = tree::read(&arrived.body);
            assert_eq!(kept["model"], "cheap", "{target} {body}");
            assert_eq!(kept["stream"], false, "{target} {body}");
            assert_eq!(kept["x"], 1, "{target} {body}");
        }
    }
}

/// The recorded member index is the one a scan of the kept bytes reads, so no later reader scans
/// them again; and the kept bytes are the member edits of [`splice_path_facts`].
#[test]
fn the_kept_index_is_the_scan_of_the_kept_bytes() {
    for (target, model, stream, shim) in [
        ("/v1beta/models/m:generateContent", "m", false, false),
        ("/v1beta/models/m:streamGenerateContent", "m", true, true),
        (
            "/v1beta/models/a%22b%5C:generateContent",
            "a\"b\\",
            false,
            false,
        ),
        ("/model/m%C3%A9/converse-stream", "m\u{e9}", true, false),
    ] {
        for body in [
            "{}",
            " { } ",
            "\n{ \"a\" : 1 , \"b\" : [ {\"c\":\"d\"} ] }\t",
            r#"{"a":{"k":1,"k":2}}"#,
            r#"{"a":1,"a":2}"#,
            r#"{"prompt_cache_options":{"ttl":"30m"}}"#,
            r#"{"m\u006fdels":1,"streams":2}"#,
            r#"{"model":{"a":1,"a":2},"x":1}"#,
            r#"{"x":1,"stream":null}"#,
        ] {
            let (arrived, _) = arrive_counted(target, body.as_bytes());
            let spliced = splice_path_facts(body.as_bytes(), model, stream, shim.then(shim_key))
                .expect("the body lacks a fact");
            assert_eq!(arrived.body, spliced, "{target} {body}");
            let scanned = scan::validate_and_index(&arrived.body);
            assert!(scanned.is_some(), "{target} {body}: one JSON document");
            assert_eq!(arrived.scan_index(), scanned.as_ref(), "{target} {body}");
            assert_eq!(
                arrived
                    .top_member("model")
                    .and_then(|m| m.str())
                    .map(|s| s.is(model)),
                Some(true),
                "{target} {body}"
            );
        }
    }
}

/// One `dialect` far end serving pool member `cheap` as `wire`.
fn cheap_lane(dialect: &str) -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": { "far": { "protocol": dialect, "base_url": "https://far.example" } },
        "models": { "cheap": { "provider": "far", "upstream_model": "wire" } },
        "pools": { "p": { "members": ["cheap"] } }
    })))
    .expect("reads")
}

/// A same-dialect forward builds no tree from the door to the wire, and the far end is sent the
/// caller's bytes less the members its URL carries.
#[test]
fn a_same_dialect_path_model_forward_builds_no_tree() {
    for (dialect, target, body, sent) in [
        (
            "gemini",
            "/v1beta/models/cheap:generateContent",
            GEMINI_BODY,
            GEMINI_BODY,
        ),
        (
            "gemini",
            "/v1beta/models/cheap:streamGenerateContent",
            GEMINI_BODY,
            GEMINI_BODY,
        ),
        (
            "gemini",
            "/v1beta/models/cheap:generateContent",
            br#"{"model":"cheap","stream":false,"contents":[]}"#,
            br#"{"contents":[]}"#,
        ),
        (
            "bedrock",
            "/model/cheap/converse",
            CONVERSE_BODY,
            CONVERSE_BODY,
        ),
        (
            "bedrock",
            "/model/cheap/converse",
            br#"{"model":"cheap","stream":false,"messages":[]}"#,
            br#"{"messages":[]}"#,
        ),
    ] {
        let shaping = cheap_lane(dialect);
        dom_count::reset();
        let arrived = arrive("POST", target, JSON_HEAD, body, &())
            .unwrap_or_else(|d| panic!("{target}: refused {d:?}"));
        let host = crate::codec::test_host::HOST;
        let far = build(host, &arrived, JSON_HEAD, &shaping, "p", "cheap").expect("built");
        assert_eq!(dom_count::builds(), 0, "{target}: the forward built a tree");
        assert_eq!(
            String::from_utf8_lossy(&far.body),
            String::from_utf8_lossy(sent),
            "{target}"
        );
        assert!(far.target.contains("wire"), "{target}: {}", far.target);
    }
}
