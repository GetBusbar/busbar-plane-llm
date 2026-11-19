//! A refusal wears the dialect's own shape.

use crate::common;

use common::SevensHost;

/// The six dialects, and the request target that names each.
const DIALECTS: &[&str] = &[
    "anthropic",
    "openai",
    "gemini",
    "bedrock",
    "responses",
    "cohere",
];

/// Drop the minted identifier from an envelope, so two envelopes can be compared on everything else.
fn without_minted_id(bytes: &[u8]) -> String {
    let Ok(mut value) = crate::codec::json::legacy::parse::<serde_json::Value>(bytes) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    if let Some(obj) = value.as_object_mut() {
        obj.remove("request_id");
    }
    crate::codec::json::legacy::to_string(&value)
        .unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned())
}

/// The dialect codec of the dialect named `name`.
fn dialect_codec(name: &str) -> &'static dyn crate::codec::protocol::DialectCodec {
    crate::codec::DECLS
        .iter()
        .find(|d| d.name == name)
        .and_then(|d| d.dialect())
        .unwrap_or_else(|| panic!("{name} declares a dialect codec"))
}

/// The constant-entropy handle the rendered-refusal tests hand the exchange and the codecs.
const SEVENS: &dyn crate::codec::cells::CodecHost = &SevensHost;

/// An operator's spend cap follows the caller's contract, independently of the core default.
/// These are renderer inputs, not evidence that a live policy or listener produced the refusal.
#[test]
fn configured_spend_caps_have_native_status_and_body_without_invented_retry() {
    use crate::exchange::refuse::core_refusal;
    use busbar_plugin_abi::fail::refused;

    for (dialect, status) in [
        ("anthropic", 400),
        ("openai", 429),
        ("responses", 429),
        ("gemini", 429),
        ("cohere", 402),
        ("bedrock", 400),
    ] {
        let result = core_refusal(
            SEVENS,
            dialect,
            refused::R_BUDGET,
            402,
            "budget exhausted",
            0,
        );
        assert_eq!(result.status, status, "{dialect}");
        assert_eq!(head_value(&result.fields, "retry-after"), None, "{dialect}");
        let body: serde_json::Value =
            crate::codec::json::legacy::parse(&result.body).expect("JSON refusal");
        match dialect {
            "anthropic" => {
                assert_eq!(body["error"]["type"], "invalid_request_error");
                assert_eq!(body["error"]["message"], "budget exhausted");
                assert_eq!(
                    head_value(&result.fields, "request-id"),
                    body["request_id"].as_str().map(str::as_bytes)
                );
            }
            "openai" | "responses" => {
                assert_eq!(body["error"]["type"], "insufficient_quota");
                assert_eq!(body["error"]["code"], "insufficient_quota");
                assert_eq!(body["error"]["message"], "budget exhausted");
            }
            "gemini" => {
                assert_eq!(body["error"]["status"], "RESOURCE_EXHAUSTED");
                assert_eq!(body["error"]["code"], 429);
                assert_eq!(body["error"]["message"], "budget exhausted");
            }
            "bedrock" => {
                assert_eq!(body["__type"], "ServiceQuotaExceededException");
                assert_eq!(body["message"], "budget exhausted");
                assert_eq!(
                    head_value(&result.fields, "x-amzn-errortype"),
                    Some(b"ServiceQuotaExceededException".as_slice())
                );
            }
            _ => assert_eq!(body["message"], "budget exhausted"),
        }
        let throttle = core_refusal(
            SEVENS,
            dialect,
            refused::R_RATE_LIMITED,
            429,
            "rate limit exceeded",
            30,
        );
        assert_eq!(throttle.status, 429, "{dialect}");
        assert_eq!(
            head_value(&throttle.fields, "retry-after"),
            Some(b"30".as_slice()),
            "{dialect}"
        );
    }
}

#[test]
fn anthropic_upstream_billing_error_remains_distinct_from_a_local_spend_cap() {
    use crate::codec::protocol::KIND_INSUFFICIENT_QUOTA;
    let body = dialect_codec("anthropic").write_error(
        SEVENS,
        402,
        KIND_INSUFFICIENT_QUOTA,
        "billing failed",
    );
    assert_eq!(body["error"]["type"], "billing_error");
    assert_eq!(body["error"]["message"], "billing failed");
}

/// The value of the head field `name` (compared without case), if the refusal carries one.
fn head_value<'a>(fields: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_slice())
}

/// LEGACY `crates/busbar-llm/src/engine/tests/ingress_indistinguishability_tests.rs::test_anthropic_ingress_error_request_id_header_matches_body`
#[test]
fn test_anthropic_ingress_error_request_id_header_matches_body() {
    use crate::codec::protocol::KIND_INVALID_REQUEST;
    use crate::exchange::refuse::render;
    let rendered = render(
        SEVENS,
        "anthropic",
        400,
        KIND_INVALID_REQUEST,
        "bad json",
        0,
    );
    let header_rid = std::str::from_utf8(
        head_value(&rendered.fields, "request-id")
            .expect("anthropic error must carry a request-id header"),
    )
    .expect("the request id is text")
    .to_string();
    assert!(
        header_rid.starts_with("req_"),
        "request-id header carries the Anthropic req_ shape; got {header_rid}"
    );
    let body: serde_json::Value =
        crate::codec::json::legacy::parse(&rendered.body).expect("a refusal is a document");
    assert_eq!(
        body["request_id"].as_str(),
        Some(header_rid.as_str()),
        "the request-id header MUST equal the body request_id so they agree"
    );
    for dialect in DIALECTS.iter().filter(|d| **d != "anthropic") {
        let other = render(SEVENS, dialect, 400, KIND_INVALID_REQUEST, "bad json", 0);
        assert_eq!(
            head_value(&other.fields, "request-id"),
            None,
            "a {dialect} refusal carries no Anthropic request-id field"
        );
    }
}

/// LEGACY `crates/busbar-llm/src/unit/tests/audit.rs::every_refusal_class_renders_byte_identically_on_both_paths`
#[test]
fn every_refusal_class_renders_byte_identically_on_both_paths() {
    use crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH;
    use crate::codec::protocol::{
        KIND_AUTHENTICATION, KIND_INSUFFICIENT_QUOTA, KIND_INVALID_REQUEST, KIND_NOT_FOUND,
        KIND_PERMISSION, KIND_RATE_LIMIT, KIND_REQUEST_TOO_LARGE,
    };
    use crate::exchange::refuse::render;

    let classes: [(&str, u16, &str, &str, u32); 8] = [
        (
            "unauth",
            401,
            KIND_AUTHENTICATION,
            "Invalid API key provided.",
            0,
        ),
        (
            "wrong-scope",
            403,
            KIND_PERMISSION,
            "Your API key does not have permission to use pool 'p'.",
            0,
        ),
        (
            "over-budget",
            429,
            KIND_INSUFFICIENT_QUOTA,
            "You have exceeded your current quota (group 'bgrp' budget per total exhausted). \
             Please check your plan and billing details.",
            0,
        ),
        (
            "rate-limit",
            429,
            KIND_RATE_LIMIT,
            "Rate limit exceeded (group 'g': requests per minute). Please retry after the \
             indicated time.",
            30,
        ),
        (
            "unpriced",
            400,
            KIND_INVALID_REQUEST,
            "no configured rate for model 'm'",
            0,
        ),
        (
            "no-pool",
            404,
            KIND_NOT_FOUND,
            "The model 'm' does not exist or you do not have access to it.",
            0,
        ),
        (
            "oversize-body",
            413,
            KIND_REQUEST_TOO_LARGE,
            "Request body is too large.",
            0,
        ),
        (
            "context-overflow",
            400,
            PROVIDER_CODE_CONTEXT_LENGTH,
            "prompt is too long: 300000 tokens > 200000 maximum",
            0,
        ),
    ];
    assert_eq!(classes.len(), 8, "every refusal class stays in the table");
    assert_eq!(PROVIDER_CODE_CONTEXT_LENGTH, "context_length_exceeded");
    for (name, status, kind, message, retry) in classes {
        for dialect in DIALECTS {
            let codec = dialect_codec(dialect);
            let rendered = render(SEVENS, dialect, status, kind, message, retry);
            assert_eq!(
                rendered.status, status,
                "{name}/{dialect} wears its own status"
            );
            assert!(
                !rendered.body.is_empty(),
                "{name}/{dialect} renders an envelope, not an empty body"
            );

            let own = crate::codec::json::legacy::to_vec(
                &codec.write_error(SEVENS, status, kind, message),
            )
            .expect("the envelope serializes");
            assert_eq!(
                without_minted_id(&rendered.body),
                without_minted_id(&own),
                "{name} on the {dialect} wire is not the dialect's own envelope"
            );

            let sent: serde_json::Value =
                crate::codec::json::legacy::parse(&rendered.body).expect("a refusal is a document");
            let mut head = vec![("content-type".to_string(), b"application/json".to_vec())];
            head.extend(codec.error_response_fields(SEVENS, kind, &sent));
            if retry != 0 {
                head.push(("retry-after".to_string(), b"30".to_vec()));
            }
            assert_eq!(
                rendered.fields, head,
                "{name} on the {dialect} wire carries other head fields than its own"
            );
            assert_eq!(
                head_value(&rendered.fields, "retry-after"),
                (name == "rate-limit").then_some(b"30".as_slice()),
                "{name}/{dialect}: only the rolling window advises a wait, and it is 30 seconds"
            );
        }
    }

    let over = render(SEVENS, "openai", 429, KIND_INSUFFICIENT_QUOTA, "quota", 0);
    let over: serde_json::Value =
        crate::codec::json::legacy::parse(&over.body).expect("a document");
    assert_eq!(over["error"]["type"], "insufficient_quota");
    assert_eq!(over["error"]["code"], "insufficient_quota");
    let ctx = render(
        SEVENS,
        "openai",
        400,
        PROVIDER_CODE_CONTEXT_LENGTH,
        "too long",
        0,
    );
    let ctx: serde_json::Value = crate::codec::json::legacy::parse(&ctx.body).expect("a document");
    assert_eq!(ctx["error"]["type"], "invalid_request_error");
    let no_pool = render(SEVENS, "openai", 404, KIND_NOT_FOUND, "no pool", 0);
    assert_eq!(no_pool.status, 404);
}
