// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::codec::cells::RequestHandler;
use serde_json::Value;
use std::sync::LazyLock;

use super::{detect as detect_protocol, residual as residual_dialect_for_path};

static FIXTURE: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("linked_protocols.json"))
        .expect("the original root linked-protocols fixture is JSON")
});

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .expect("an array")
        .iter()
        .map(|s| s.as_str().expect("a string"))
        .collect()
}

fn headers(v: &Value) -> Vec<(&[u8], &[u8])> {
    v.as_array()
        .expect("header pairs")
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().expect("name").as_bytes(),
                pair[1].as_str().expect("value").as_bytes(),
            )
        })
        .collect()
}

fn request_handler(proto: &str) -> Option<&'static dyn RequestHandler> {
    crate::exchange::decl(proto).and_then(|decl| decl.handler)
}

#[test]
fn resolver_table() {
    for case in FIXTURE["resolver"].as_array().expect("resolver") {
        let path = case[0].as_str().expect("path");
        let got = detect_protocol(path, &headers(&case[1])).and_then(|proto| {
            request_handler(proto)
                .and_then(|rh| rh.resolve_operation(path, b""))
                .map(|op| (proto, op.name()))
        });
        let want = case[2]
            .as_array()
            .map(|w| (w[0].as_str().expect("proto"), w[1].as_str().expect("verb")));
        assert_eq!(got, want, "path {path:?} headers {}", case[1]);
    }
    for case in FIXTURE["body_resolver"].as_array().expect("body_resolver") {
        let (path, body) = (
            case[0].as_str().expect("path"),
            case[1].as_str().expect("body"),
        );
        let proto = detect_protocol(path, &Vec::new()).expect(path);
        assert_eq!(
            proto,
            case[2][0].as_str().expect("proto"),
            "protocol for {path:?}"
        );
        let op = request_handler(proto)
            .and_then(|rh| rh.resolve_operation(path, body.as_bytes()))
            .expect(path);
        assert_eq!(
            op.name(),
            case[2][1].as_str().expect("verb"),
            "operation for {path:?}"
        );
    }
}

#[test]
fn mandatory_header_beats_path_ordering() {
    let case = &FIXTURE["mandatory_header"];
    let p = detect_protocol(case[0].as_str().expect("path"), &headers(&case[1])).unwrap();
    assert_eq!(p, case[2].as_str().expect("proto"));
}

#[test]
fn test_residual_dialect_colon_model_id_is_openai_not_gemini() {
    for case in FIXTURE["residual"].as_array().expect("residual") {
        let path = case[0].as_str().expect("path");
        assert_eq!(
            residual_dialect_for_path(path),
            case[1].as_str(),
            "residual classification of {path:?}"
        );
    }
}

#[test]
fn test_residual_dialect_names_none_rather_than_defaulting_to_openai() {
    let live = &FIXTURE["residual_live"];
    assert_eq!(
        residual_dialect_for_path(live[0].as_str().expect("path")),
        live[1].as_str(),
        "the residual fold must be live, or the `None` assertions below prove nothing"
    );
    for path in strs(&FIXTURE["residual_none"]) {
        assert_eq!(
            residual_dialect_for_path(path),
            None,
            "`{path}` names no dialect — the classifier must say so, not name a default"
        );
    }
}

#[test]
fn workspace_release_profile_sets_fat_lto_and_single_cgu() {
    let manifest = include_str!("../../../../../Cargo.toml");
    let section = manifest
        .split_once("[profile.release]")
        .map(|(_, rest)| rest)
        .expect("workspace Cargo.toml must declare [profile.release]");
    assert!(section.contains("opt-level = 3"), "missing opt-level = 3");
    assert!(section.contains("lto = \"fat\""), "missing lto = \"fat\"");
    assert!(
        section.contains("codegen-units = 1"),
        "missing codegen-units = 1"
    );
}

#[test]
fn arrival_scan_fuses_l17_04_uniqueness_for_escaped_nested_and_wide_objects() {
    let headers: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

    let clean = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    let arrived = super::arrive("POST", "/v1/chat/completions", headers, clean, &())
        .expect("clean request arrives");
    assert_eq!(
        arrived.dom.unique.get(),
        Some(&true),
        "arrival scan must compute L17-04 uniqueness in one pass"
    );
    assert!(arrived.unique_json());

    // Escaped duplicate key at top level ("model" vs "mod\u0065l").
    let escaped_dup = br#"{"model":"gpt-4o","mod\u0065l":"gpt-4o","messages":[]}"#;
    let arrived = super::arrive("POST", "/v1/chat/completions", headers, escaped_dup, &())
        .expect("escaped duplicate JSON still parses as RFC 8259");
    assert_eq!(arrived.dom.unique.get(), Some(&false));
    assert!(!arrived.unique_json());

    // Surrogate-pair escaped key colliding with literal UTF-8 emoji in a nested object.
    let surrogate_dup =
        "{\"model\":\"gpt-4o\",\"meta\":{\"\u{1F600}\":1,\"\\uD83D\\uDE00\":2}}".as_bytes();
    let arrived = super::arrive("POST", "/v1/chat/completions", headers, surrogate_dup, &())
        .expect("surrogate duplicate JSON arrives");
    assert_eq!(arrived.dom.unique.get(), Some(&false));
    assert!(!arrived.unique_json());

    // Wide object (> 16 keys, spills to BTreeSet): unique vs duplicate past index 16.
    let mut wide_unique = String::from(r#"{"model":"gpt-4o""#);
    for i in 0..24 {
        wide_unique.push_str(&format!(r#","k{i}":{i}"#));
    }
    wide_unique.push('}');
    let arrived = super::arrive(
        "POST",
        "/v1/chat/completions",
        headers,
        wide_unique.as_bytes(),
        &(),
    )
    .expect("wide unique object arrives");
    assert_eq!(arrived.dom.unique.get(), Some(&true));

    let mut wide_dup = String::from(r#"{"model":"gpt-4o""#);
    for i in 0..20 {
        wide_dup.push_str(&format!(r#","k{i}":{i}"#));
    }
    wide_dup.push_str(r#","k\u00319":999}"#);
    let arrived = super::arrive(
        "POST",
        "/v1/chat/completions",
        headers,
        wide_dup.as_bytes(),
        &(),
    )
    .expect("wide duplicate object arrives");
    assert_eq!(arrived.dom.unique.get(), Some(&false));
    assert!(!arrived.unique_json());
}

#[test]
fn arrival_interns_common_paths_and_content_types_without_allocation() {
    use std::borrow::Cow;

    let headers: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let body = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    let arrived = super::arrive("POST", "/v1/chat/completions", headers, body, &())
        .expect("chat arrival succeeds");
    assert!(matches!(
        arrived.path,
        Cow::Borrowed("/v1/chat/completions")
    ));
    assert!(matches!(
        arrived.content_type,
        Cow::Borrowed("application/json")
    ));

    let empty = super::Arrived::empty();
    assert!(matches!(empty.path, Cow::Borrowed("")));
    assert!(matches!(empty.content_type, Cow::Borrowed("")));
}

#[test]
fn detect_higher_priority_headers_outrank_chat_completions_path() {
    let path = "/v1/chat/completions";
    assert_eq!(detect_protocol(path, &[]), Some("openai"));
    assert_eq!(
        detect_protocol(path, &[(b"authorization", b"Bearer sk-test")]),
        Some("openai")
    );
    assert_eq!(
        detect_protocol(
            path,
            &[
                (b"authorization", b"AWS4-HMAC-SHA256 Credential=x"),
                (b"anthropic-version", b"2023-06-01"),
                (b"x-goog-api-key", b"g"),
                (b"x-api-key", b"a"),
            ]
        ),
        Some("bedrock")
    );
    assert_eq!(
        detect_protocol(
            path,
            &[
                (b"x-api-key", b"a"),
                (b"x-goog-api-key", b"g"),
                (b"anthropic-version", b"2023-06-01"),
            ]
        ),
        Some("anthropic")
    );
    assert_eq!(
        detect_protocol(path, &[(b"anthropic-beta", b"prompt-caching-2024-07-31")]),
        Some("anthropic")
    );
    assert_eq!(
        detect_protocol(path, &[(b"x-api-key", b"a"), (b"x-goog-api-key", b"g")]),
        Some("gemini")
    );
    assert_eq!(
        detect_protocol(path, &[(b"x-api-key", b"a")]),
        Some("anthropic")
    );
    // Invalid control byte in the first authorization header is skipped, matching head_field.
    assert_eq!(
        detect_protocol(
            path,
            &[
                (b"authorization", b"bad\r\nheader"),
                (b"authorization", b"AWS4-HMAC-SHA256 Credential=x"),
            ]
        ),
        Some("bedrock")
    );
    // Valid non-SigV4 authorization header first wins over a later SigV4 header, matching head_field.
    assert_eq!(
        detect_protocol(
            path,
            &[
                (b"authorization", b"Bearer sk-test"),
                (b"authorization", b"AWS4-HMAC-SHA256 Credential=x"),
            ]
        ),
        Some("openai")
    );
}
