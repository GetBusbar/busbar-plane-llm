// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Refusals, rendered, against the previous release's recorded answers (the shadow oracle's golden
//! cells, read here and never written): the status, the JSON body and the head field names.

use crate::common;

use common::SevensHost;
use std::path::PathBuf;

use crate::exchange::arrive::envelope_for;
use crate::exchange::refuse::{kernel_refusal, Rendered};
use crate::refusal::reason;
use serde_json::Value;

fn golden() -> PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("BUSBAR_CHECKOUT").expect(
            "BUSBAR_CHECKOUT is unset: busbar's tree at .busbar-ref (plugin CI exports it)",
        ),
    )
    .join("testing/shadow-oracle/golden/1.5.5/cells")
}

fn recorded(cell: &str) -> Value {
    let path = golden().join(format!("{cell}.json"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).expect("a recording is JSON")
}

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &SevensHost;

/// The answer 1.6.0 owes for `cell`: the recording, with the owner-accepted differences applied.
fn owed(cell: &str) -> Value {
    let mut want = recorded(cell);

    if cell == "llm__anthropic__anthropic__request__over_budget_total" {
        want["body"]["json"]["error"]["type"] = Value::String("billing_error".into());
    }
    want
}

/// The owed answer's status, body and head-field names (content-length is the transport's).
fn assert_matches(cell: &str, r: &Rendered) {
    let want = owed(cell);
    assert_matches_answer(cell, r, &want);
}

fn assert_matches_answer(cell: &str, r: &Rendered, want: &Value) {
    assert_eq!(
        u64::from(r.status),
        want["status"].as_u64().expect("status"),
        "{cell}: status"
    );
    let mut body: Value = serde_json::from_slice(&r.body).expect("the rendered body is JSON");

    if let Some(id) = body.get_mut("request_id") {
        *id = Value::String("<ID>".into());
    }
    assert_eq!(body, want["body"]["json"], "{cell}: body");
    let mut have: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    let mut rec: Vec<&str> = want["headers"]
        .as_object()
        .expect("headers")
        .keys()
        .map(String::as_str)
        .filter(|n| *n != "content-length")
        .collect();
    have.sort_unstable();
    rec.sort_unstable();
    assert_eq!(have, rec, "{cell}: head field names");
    let ct = r
        .fields
        .iter()
        .find(|(n, _)| n == "content-type")
        .map(|(_, v)| v.as_slice());
    assert_eq!(ct, Some(b"application/json".as_slice()), "{cell}");
}

const SIX: [&str; 6] = [
    "anthropic",
    "openai",
    "gemini",
    "bedrock",
    "responses",
    "cohere",
];

fn target_of(dialect: &str) -> &'static str {
    match dialect {
        "anthropic" => "/v1/messages",
        "openai" => "/v1/chat/completions",
        "gemini" => "/v1beta/models/gemini-pro:generateContent",
        "bedrock" => "/model/m/converse",
        "responses" => "/v1/responses",
        _ => "/v2/chat",
    }
}

#[test]
fn an_unauthenticated_caller_reads_its_paths_dialect_in_vendor_terms() {
    for d in SIX {
        let cell = format!("llm__{d}__{d}__request__unauthenticated");
        let status = recorded(&cell)["status"].as_u64().expect("status") as u16;

        let envelope = envelope_for(target_of(d));
        assert_eq!(envelope, d, "the path rule names {d}");
        let r = kernel_refusal(
            HOST,
            envelope,
            reason::UNAUTHENTICATED,
            status,
            "unauthenticated",
            0,
        );
        assert_matches(&cell, &r);
    }
}

#[test]
fn a_blocked_limit_reads_the_kernels_text_with_its_retry_advice() {
    for d in SIX {
        for (cond, code) in [
            ("over_budget", 6),
            ("over_budget_total", reason::OVER_BUDGET),
        ] {
            let cell = format!("llm__{d}__{d}__request__{cond}");
            let rec = owed(&cell);
            let status = rec["status"].as_u64().expect("status") as u16;
            let text = if cond == "over_budget" {
                "Rate limit exceeded (group 'broke': requests per day). Please retry after the indicated time."
            } else {
                "You have exceeded your current quota (group 'broke-quota' budget per day exhausted). Please check your plan and billing details."
            };
            let r = kernel_refusal(HOST, d, code, status, text, 30);
            assert_matches(&cell, &r);
        }
    }
}

#[test]
fn every_member_down_reads_the_overloaded_answer() {
    for d in SIX {
        let cell = format!("llm__{d}__{d}__request__upstream_down");
        let r = kernel_refusal(
            HOST,
            d,
            reason::DESTINATION_UNREACHABLE,
            503,
            "The service is temporarily overloaded. Please retry shortly.",
            2,
        );
        assert_matches(&cell, &r);
    }
}

#[test]
fn a_model_no_rate_prices_reads_the_kernels_no_rate_text() {
    let cell = "http.crosscut__unknown-path__openai-suffix";
    let r = kernel_refusal(
        HOST,
        "openai",
        reason::NO_RATE,
        400,
        "no configured rate for model 'nope'",
        0,
    );
    assert_matches(cell, &r);
}

/// A model that names no pool and no configured model: 1.5.5 answered the dialect's not-found
/// envelope, 404, with its model-not-found sentence (1.5.5 `native_ingress`, the destination miss).
#[test]
fn a_model_that_resolves_to_no_destination_reads_the_not_found_answer() {
    let message = crate::exchange::refuse::model_not_found("nope", None);
    assert_eq!(
        message,
        "The model 'nope' does not exist or you do not have access to it."
    );
    let r = kernel_refusal(HOST, "openai", reason::NO_DESTINATION, 404, &message, 0);
    let mut want = recorded("http.crosscut__unknown-path__bare");
    want["body"]["json"]["error"]["message"] = Value::String(message.clone());
    assert_eq!(r.status, 404);
    let body: Value = serde_json::from_slice(&r.body).expect("the rendered body is JSON");
    assert_eq!(body, want["body"]["json"]);

    assert_eq!(
        crate::exchange::refuse::model_not_found("m", Some("models/m is not found")),
        "models/m is not found"
    );
}

fn arrival_refusal(
    method: &str,
    target: &str,
    headers: &[(&'static str, &'static str)],
    body: &[u8],
) -> Rendered {
    let h: Vec<(&[u8], &[u8])> = headers
        .iter()
        .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
        .collect();
    let d = crate::exchange::arrive::arrive(method, target, &h, body, &())
        .expect_err("the arrival is refused");
    crate::exchange::refuse::declined(HOST, &d)
}

#[test]
fn a_path_no_dialect_serves_reads_the_routers_not_found_in_the_paths_envelope() {
    for (cell, path, headers) in [
        (
            "http.crosscut__unknown-path__bare",
            "/definitely/unknown",
            &[][..],
        ),
        (
            "http.crosscut__unknown-path__anthropic-header",
            "/whatever",
            &[("anthropic-version", "2023-06-01")][..],
        ),
        (
            "http.crosscut__unknown-path__anthropic-beta",
            "/whatever",
            &[("anthropic-beta", "x")][..],
        ),
    ] {
        assert_matches(cell, &arrival_refusal("POST", path, headers, b"{}"));
    }
}

#[test]
fn a_dialect_path_hit_with_another_method_reads_the_405() {
    let rendered = arrival_refusal("GET", "/v1/messages", &[], b"");
    assert_eq!(
        rendered
            .fields
            .iter()
            .find(|(name, _)| name == "allow")
            .map(|(_, value)| value.as_slice()),
        Some(b"POST".as_slice())
    );
    let cell = "http.crosscut__wrong-method__GET-messages";
    let mut want = owed(cell);
    // Arrival knows the route's method; the generic kernel-refusal renderer does not.
    // Keep this required advertisement local to the route-aware refusal's answer.
    want["headers"]["allow"] = Value::String("POST".into());
    assert_matches_answer(cell, &rendered, &want);
}

#[test]
fn an_unparseable_body_reads_the_dialects_400() {
    for d in SIX {
        let cell = format!("llm__{d}__{d}__request__malformed");
        let r = arrival_refusal(
            "POST",
            target_of(d),
            &[("content-type", "application/json")],
            b"{not json",
        );
        assert_matches(&cell, &r);
    }
}

use crate::exchange::arrive::{Decline, Declined};
use crate::exchange::refuse::{declined, model_not_found, render};
use busbar_contract::abi::plane::RefusalCode;

/// The google.rpc status word 1.5.5's gemini envelope paired with a status.
fn grpc(status: u16) -> &'static str {
    match status {
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        _ => "INVALID_ARGUMENT",
    }
}

/// The AWS exception 1.5.5's bedrock envelope named for a kind.
fn aws(kind: &str) -> &'static str {
    match kind {
        "not_found_error" => "ResourceNotFoundException",
        "permission_error" | "authentication_error" => "AccessDeniedException",
        "rate_limit_error" => "ThrottlingException",
        "insufficient_quota" => "ServiceQuotaExceededException",
        _ => "ValidationException",
    }
}

/// 1.5.5's refusal body, spelled out per dialect (the shapes of the recorded `malformed` and
/// pool-refusal cells); a dialect the plane does not hold reads the agnostic envelope.
fn native(dialect: &str, status: u16, kind: &str, message: &str) -> Value {
    match dialect {
        "openai" | "responses" => serde_json::json!({
            "error": { "code": null, "message": message, "param": null, "type": kind }
        }),
        "cohere" => serde_json::json!({ "message": message }),
        "gemini" => serde_json::json!({
            "error": { "code": status, "message": message, "status": grpc(status) }
        }),
        "bedrock" => serde_json::json!({ "__type": aws(kind), "message": message }),
        "anthropic" => serde_json::json!({
            "error": { "message": message, "type": kind },
            "request_id": "<ID>",
            "type": "error"
        }),
        _ => serde_json::json!({ "error": { "message": message, "type": kind } }),
    }
}

/// The head field names 1.5.5's refusal carried per dialect (content-length is the transport's).
fn native_names(dialect: &str) -> Vec<&'static str> {
    match dialect {
        "bedrock" => vec!["content-type", "x-amzn-errortype", "x-amzn-requestid"],
        "anthropic" => vec!["content-type", "request-id"],
        _ => vec!["content-type"],
    }
}

fn body_of(r: &Rendered) -> Value {
    let mut body: Value = serde_json::from_slice(&r.body).expect("the rendered body is JSON");
    if let Some(id) = body.get_mut("request_id") {
        *id = Value::String("<ID>".into());
    }
    body
}

fn names_of(r: &Rendered) -> Vec<&str> {
    let mut have: Vec<&str> = r.fields.iter().map(|(n, _)| n.as_str()).collect();
    have.sort_unstable();
    have
}

fn value_of<'a>(r: &'a Rendered, name: &str) -> Option<&'a str> {
    r.fields
        .iter()
        .find(|(n, _)| n == name)
        .and_then(|(_, v)| std::str::from_utf8(v).ok())
}

/// The rendered refusal is 1.5.5's: the status, the body and the head field names, literally.
fn assert_native(dialect: &str, r: &Rendered, status: u16, kind: &str, message: &str) {
    assert_eq!(r.status, status, "{dialect}: status");
    assert_eq!(
        body_of(r),
        native(dialect, status, kind, message),
        "{dialect}: body"
    );
    assert_eq!(
        names_of(r),
        native_names(dialect),
        "{dialect}: head field names"
    );
    assert_eq!(
        value_of(r, "content-type"),
        Some("application/json"),
        "{dialect}"
    );
    if dialect == "bedrock" {
        assert_eq!(
            value_of(r, "x-amzn-errortype"),
            Some(aws(kind)),
            "{dialect}"
        );
    }
}

/// The message a rendered refusal carries, wherever its dialect puts it.
fn message_in(dialect: &str, body: &Value) -> Option<String> {
    let at = match dialect {
        "cohere" | "bedrock" => body.get("message"),
        _ => body.pointer("/error/message"),
    };
    at.and_then(Value::as_str).map(str::to_string)
}

/// Rehomes `crates/busbar-llm/src/engine/tests/auth_native_envelope_tests.rs::test_vendor_auth_failure_message_is_plausible_per_proto`.
#[test]
fn an_authentication_refusal_reads_each_vendors_own_sentence() {
    for (dialect, status, sentence) in [
        ("anthropic", 401, "invalid x-api-key"),
        ("openai", 401, "Incorrect API key provided."),
        ("responses", 401, "Incorrect API key provided."),
        (
            "gemini",
            400,
            "API key not valid. Please pass a valid API key.",
        ),
        ("cohere", 401, "invalid api token"),
        ("some-future-proto", 401, "authentication failed"),
    ] {
        let r = kernel_refusal(
            HOST,
            dialect,
            reason::UNAUTHENTICATED,
            status,
            "unauthenticated",
            0,
        );
        assert_eq!(r.status, status, "{dialect}");
        assert_eq!(
            message_in(dialect, &body_of(&r)).as_deref(),
            Some(sentence),
            "{dialect}"
        );
    }
    let r = kernel_refusal(
        HOST,
        "bedrock",
        reason::UNAUTHENTICATED,
        403,
        "unauthenticated",
        0,
    );
    let body = body_of(&r);
    assert_eq!(body["__type"], "AccessDeniedException");
    assert_eq!(
        body.get("message")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        "",
        "bedrock carries no sentence of its own"
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_indistinguishability_tests.rs::test_ingress_error_bedrock_amzn_headers`.
#[test]
fn a_bedrock_throttle_carries_both_amzn_fields_and_an_openai_refusal_neither() {
    for r in [
        render(HOST, "bedrock", 429, "rate_limit_error", "slow down", 0),
        kernel_refusal(
            HOST,
            "bedrock",
            RefusalCode::RateLimited.code(),
            429,
            "slow down",
            0,
        ),
    ] {
        assert!(value_of(&r, "x-amzn-requestid").is_some());
        assert_eq!(
            value_of(&r, "x-amzn-errortype"),
            Some("ThrottlingException")
        );
        assert_eq!(body_of(&r)["__type"], "ThrottlingException");
    }
    let r = render(HOST, "openai", 400, "invalid_request_error", "x", 0);
    assert!(value_of(&r, "x-amzn-requestid").is_none());
    assert!(value_of(&r, "x-amzn-errortype").is_none());
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_bedrock_ingress_error_has_amzn_headers`.
#[test]
fn a_bedrock_not_found_carries_a_uuid_request_id_and_its_exception() {
    let r = render(
        HOST,
        "bedrock",
        404,
        "not_found_error",
        "The model 'x' does not exist or you do not have access to it.",
        0,
    );
    let id = value_of(&r, "x-amzn-requestid").expect("x-amzn-requestid");
    let groups: Vec<usize> = id.split('-').map(str::len).collect();
    assert_eq!(groups, [8, 4, 4, 4, 12], "{id}");
    assert!(
        id.chars()
            .all(|ch| ch == '-' || ch.is_ascii_digit() || ('a'..='f').contains(&ch)),
        "{id}"
    );
    assert_eq!(
        value_of(&r, "x-amzn-errortype"),
        Some("ResourceNotFoundException")
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_bedrock_errortype_header_matches_body_and_others_omit`.
#[test]
fn a_bedrock_refusals_errortype_is_its_body_type_for_every_kind() {
    for (kind, status, code, expected) in [
        (
            "invalid_request_error",
            400,
            RefusalCode::NoRate.code(),
            "ValidationException",
        ),
        (
            "rate_limit_error",
            429,
            RefusalCode::RateLimited.code(),
            "ThrottlingException",
        ),
        (
            "permission_error",
            403,
            RefusalCode::PoolNotPermitted.code(),
            "AccessDeniedException",
        ),
        (
            "insufficient_quota",
            400,
            RefusalCode::OverBudget.code(),
            "ServiceQuotaExceededException",
        ),
    ] {
        for r in [
            render(HOST, "bedrock", status, kind, "m", 0),
            kernel_refusal(HOST, "bedrock", code, status, "m", 0),
        ] {
            assert_eq!(value_of(&r, "x-amzn-errortype"), Some(expected), "{kind}");
            assert_eq!(body_of(&r)["__type"], expected, "{kind}");
        }
    }
    let r = render(HOST, "openai", 404, "not_found_error", "m", 0);
    assert!(value_of(&r, "x-amzn-requestid").is_none());
    assert!(value_of(&r, "x-amzn-errortype").is_none());
}

/// The kernel answers a model that names no pool and no configured model with its class default
/// (`NotFound`, 404: a policy refusal, never a server fault), which this plane does not restate.
fn no_destination_status() -> u16 {
    assert!(
        !crate::refusal::REFUSAL_STATUSES
            .iter()
            .any(|r| r.reason == reason::NO_DESTINATION),
        "the no-destination status is the kernel's class default, not a row"
    );
    assert_eq!(
        busbar_contract::abi::plane::reason_of(reason::NO_DESTINATION)
            .map(busbar_contract::abi::plane::class_of),
        Some(busbar_contract::abi::plane::RefusalClass::NotFound)
    );
    404
}

/// The kernel's no-destination refusal for an arrival, in its dialect's words.
fn unknown_model(target: &str, body: &[u8]) -> (String, Rendered) {
    let h: Vec<(&[u8], &[u8])> = vec![(b"content-type".as_slice(), b"application/json".as_slice())];
    let a = crate::exchange::arrive::arrive("POST", target, &h, body, &())
        .expect("the arrival is read");
    let shaped = a
        .path_model
        .as_ref()
        .and_then(|p| p.model_not_found_message(&a.model));
    let message = model_not_found(&a.model, shaped.as_deref());
    let r = kernel_refusal(
        HOST,
        a.dialect,
        reason::NO_DESTINATION,
        no_destination_status(),
        &message,
        0,
    );
    (message, r)
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_gemini_unknown_model_404_native_shape`.
#[test]
fn a_gemini_unknown_model_reads_gemini_not_found() {
    let (message, r) = unknown_model(
        "/v1beta/models/no-such:generateContent",
        br#"{"contents":[]}"#,
    );
    assert_eq!(
        message,
        "models/no-such is not found for API version v1beta, or is not supported for the task you are trying to perform."
    );
    assert_native("gemini", &r, 404, "not_found_error", &message);
    assert_eq!(body_of(&r)["error"]["status"], "NOT_FOUND");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_bedrock_unknown_model_404_native_shape`.
#[test]
fn a_bedrock_unknown_model_reads_resource_not_found() {
    let (message, r) = unknown_model("/model/no-such/converse", br#"{"messages":[]}"#);
    assert_eq!(
        message,
        "The model 'no-such' does not exist or you do not have access to it."
    );
    assert_native("bedrock", &r, 404, "not_found_error", &message);
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_cohere_unknown_model_404_native_shape`.
#[test]
fn a_cohere_unknown_model_reads_coheres_not_found() {
    let (message, r) = unknown_model("/v2/chat", br#"{"model":"no-such-model","messages":[]}"#);
    assert_eq!(
        message,
        "The model 'no-such-model' does not exist or you do not have access to it."
    );
    assert_native("cohere", &r, 404, "not_found_error", &message);
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_responses_unknown_model_404_native_shape`.
#[test]
fn a_responses_unknown_model_reads_not_found_error() {
    let (message, r) = unknown_model(
        "/v1/responses",
        br#"{"model":"no-such-model","input":"hi"}"#,
    );
    assert_native("responses", &r, 404, "not_found_error", &message);
    assert_eq!(body_of(&r)["error"]["type"], "not_found_error");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_no_client_error_message_carries_router_prefix`.
#[test]
fn no_refusal_body_carries_the_router_prefix() {
    let json = [("content-type", "application/json")];
    let mut bodies: Vec<(String, Rendered)> = Vec::new();
    for (target, body) in [
        ("/v1/chat/completions", &b"not json{"[..]),
        ("/v1/chat/completions", &br#"{"messages":[]}"#[..]),
        ("/v1beta/models/gemini-flash", &b"{}"[..]),
        ("/v1beta/models/foo:countTokens", &br#"{"contents":[]}"#[..]),
        ("/v1beta/models/foo:generateContent", &b"[1,2]"[..]),
        ("/model/foo/converse", &b"[1,2]"[..]),
    ] {
        bodies.push((
            target.to_string(),
            arrival_refusal("POST", target, &json, body),
        ));
    }
    for (target, body) in [
        (
            "/v1/chat/completions",
            &br#"{"model":"no-such","messages":[]}"#[..],
        ),
        ("/v2/chat", &br#"{"model":"no-such","messages":[]}"#[..]),
        ("/v1/responses", &br#"{"model":"no-such","input":"hi"}"#[..]),
        (
            "/v1beta/models/no-such:generateContent",
            &br#"{"contents":[]}"#[..],
        ),
        ("/model/no-such/converse", &br#"{"messages":[]}"#[..]),
        (
            "/no-such/v1/messages",
            &br#"{"model":"no-such","messages":[],"max_tokens":16}"#[..],
        ),
    ] {
        bodies.push((target.to_string(), unknown_model(target, body).1));
    }
    assert_eq!(bodies.len(), 12, "every legacy case");
    for (target, r) in bodies {
        let text = String::from_utf8_lossy(&r.body);
        assert!(!text.contains("router:"), "{target} ({}): {text}", r.status);
    }
}

/// The kernel's pool refusal (the key may not reach the pool it named), as a dialect renders it.
fn pool_not_permitted(dialect: &str) -> Rendered {
    kernel_refusal(
        HOST,
        dialect,
        RefusalCode::PoolNotPermitted.code(),
        403,
        "Your API key does not have permission to access this resource.",
        0,
    )
}

const NOT_PERMITTED: &str = "Your API key does not have permission to access this resource.";

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_governance_pool_acl_403_cohere_native_envelope`.
#[test]
fn a_cohere_pool_refusal_reads_coheres_403() {
    assert_native(
        "cohere",
        &pool_not_permitted("cohere"),
        403,
        "permission_error",
        NOT_PERMITTED,
    );
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_governance_pool_acl_403_responses_native_envelope`.
#[test]
fn a_responses_pool_refusal_reads_permission_error() {
    let r = pool_not_permitted("responses");
    assert_native("responses", &r, 403, "permission_error", NOT_PERMITTED);
    assert_eq!(body_of(&r)["error"]["type"], "permission_error");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_governance_pool_acl_403_openai_native_envelope`.
#[test]
fn an_openai_pool_refusal_reads_permission_error() {
    let r = pool_not_permitted("openai");
    assert_native("openai", &r, 403, "permission_error", NOT_PERMITTED);
    assert_eq!(body_of(&r)["error"]["type"], "permission_error");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_governance_pool_acl_403_gemini_native_envelope`.
#[test]
fn a_gemini_pool_refusal_reads_permission_denied() {
    let r = pool_not_permitted("gemini");
    assert_native("gemini", &r, 403, "permission_error", NOT_PERMITTED);
    assert_eq!(body_of(&r)["error"]["code"], 403);
    assert_eq!(body_of(&r)["error"]["status"], "PERMISSION_DENIED");
}

/// Rehomes `crates/busbar-llm/src/engine/tests/ingress_integration_tests.rs::test_governance_pool_acl_403_bedrock_native_envelope`.
#[test]
fn a_bedrock_pool_refusal_reads_access_denied() {
    let r = pool_not_permitted("bedrock");
    assert_native("bedrock", &r, 403, "permission_error", NOT_PERMITTED);
    assert_eq!(
        value_of(&r, "x-amzn-errortype"),
        Some("AccessDeniedException")
    );
    assert!(value_of(&r, "x-amzn-requestid").is_some());
}

/// Every dialect, as the arrival refusals are rendered in.
const SIX_AND_NONE: [&str; 7] = [
    "anthropic",
    "openai",
    "gemini",
    "bedrock",
    "responses",
    "cohere",
    "no-such-protocol",
];

fn refusal_in(
    envelope: &'static str,
    why: Decline,
    status: u16,
    kind: &'static str,
    message: &'static str,
) -> Rendered {
    declined(
        HOST,
        &Declined {
            why,
            status,
            envelope,
            kind,
            message: message.into(),
            entry: None,
        },
    )
}

/// Rehomes `crates/busbar-llm/src/unit/tests/arrival.rs::a_non_object_body_refuses_with_the_live_arms_bytes`.
#[test]
fn a_non_object_body_reads_the_released_400_in_every_dialect() {
    let json = [("content-type", "application/json")];
    for body in [&b"[]"[..], &b"\"a string\""[..], &b"7"[..]] {
        for (dialect, target) in [
            ("gemini", "/v1beta/models/m:generateContent"),
            ("bedrock", "/model/m/converse"),
        ] {
            let h: Vec<(&[u8], &[u8])> = json
                .iter()
                .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
                .collect();
            let d = crate::exchange::arrive::arrive("POST", target, &h, body, &())
                .expect_err("refused");
            assert_eq!(d.why, Decline::NotAnObject, "{dialect}");
            assert_native(
                dialect,
                &arrival_refusal("POST", target, &json, body),
                400,
                "invalid_request_error",
                "Request body must be a JSON object.",
            );
        }
    }
    for dialect in SIX {
        assert_native(
            dialect,
            &refusal_in(
                dialect,
                Decline::NotAnObject,
                400,
                "invalid_request_error",
                "Request body must be a JSON object.",
            ),
            400,
            "invalid_request_error",
            "Request body must be a JSON object.",
        );
    }
}

/// Rehomes `crates/busbar-llm/src/unit/tests/arrival.rs::the_reserialize_guard_renders_the_live_arms_bytes`.
#[test]
fn the_reserialize_guard_reads_the_released_400_in_every_dialect() {
    for dialect in SIX {
        assert_native(
            dialect,
            &refusal_in(
                dialect,
                Decline::Reserialize,
                400,
                "invalid_request_error",
                "The request body could not be processed.",
            ),
            400,
            "invalid_request_error",
            "The request body could not be processed.",
        );
    }
}

// Exhaustive production-enum match: a new reason must be assigned a family here,
// so the rendering fixtures cannot silently claim coverage of an unchanged closed set.
fn refusal_family(why: Decline) -> &'static str {
    match why {
        Decline::BodyParse | Decline::NotAnObject | Decline::Reserialize => "arrival-body",
        Decline::UnsupportedOperation | Decline::MissingModel => "decode",
        Decline::NoResource
        | Decline::PathNotFound
        | Decline::InvokeBody
        | Decline::ProviderMismatch
        | Decline::MethodNotAllowed
        | Decline::WebhookBody => "other",
    }
}

/// Rehomes `crates/busbar-llm/src/unit/tests/arrival.rs::every_arrival_refusal_renders_through_audit_to_the_legacy_bytes`.
#[test]
fn every_arrival_refusal_reads_the_released_bytes_in_every_dialect_and_none() {
    let cases = [
        (
            Decline::BodyParse,
            "We could not parse the JSON body of your request.",
        ),
        (Decline::NotAnObject, "Request body must be a JSON object."),
        (
            Decline::Reserialize,
            "The request body could not be processed.",
        ),
    ];
    for dialect in SIX_AND_NONE {
        for (why, message) in cases {
            assert_eq!(refusal_family(why), "arrival-body");
            let r = refusal_in(dialect, why, 400, "invalid_request_error", message);
            assert_native(dialect, &r, 400, "invalid_request_error", message);
        }
    }
}

/// Rehomes `crates/busbar-llm/src/unit/tests/arrival.rs::a_refusal_renders_even_with_no_dialect_registered`.
#[test]
fn a_parse_refusal_renders_for_a_dialect_the_plane_does_not_hold() {
    let r = refusal_in(
        "no-such-protocol",
        Decline::BodyParse,
        400,
        "invalid_request_error",
        "We could not parse the JSON body of your request.",
    );
    assert_eq!(r.status, 400);
    assert!(!r.body.is_empty());
    assert_eq!(
        body_of(&r),
        serde_json::json!({ "error": {
            "message": "We could not parse the JSON body of your request.",
            "type": "invalid_request_error"
        }})
    );
}

/// Rehomes `crates/busbar-llm/src/unit/tests/decode.rs::the_missing_model_refusal_carries_the_live_arms_bytes`.
#[test]
fn the_missing_model_refusal_reads_the_released_bytes_in_every_dialect() {
    let json = [("content-type", "application/json")];
    let message = "Missing required parameter: 'model'.";
    for dialect in ["anthropic", "openai", "responses", "cohere"] {
        let r = arrival_refusal("POST", target_of(dialect), &json, br#"{"messages":[]}"#);
        assert_native(dialect, &r, 400, "invalid_request_error", message);
    }
    for dialect in SIX {
        let r = refusal_in(
            dialect,
            Decline::MissingModel,
            400,
            "invalid_request_error",
            message,
        );
        assert_native(dialect, &r, 400, "invalid_request_error", message);
    }
}

/// Rehomes `crates/busbar-llm/src/unit/tests/decode.rs::every_decode_refusal_renders_through_audit_to_the_legacy_bytes`.
#[test]
fn every_decode_refusal_reads_the_released_bytes_in_every_dialect_and_none() {
    let cases = [
        (
            Decline::UnsupportedOperation,
            404,
            "not_found_error",
            "This protocol does not support that operation.",
        ),
        (
            Decline::UnsupportedOperation,
            404,
            "not_found_error",
            "This endpoint does not support that operation.",
        ),
        (
            Decline::MissingModel,
            400,
            "invalid_request_error",
            "Missing required parameter: 'model'.",
        ),
    ];
    for dialect in SIX_AND_NONE {
        for (why, status, kind, message) in cases {
            assert_eq!(refusal_family(why), "decode");
            let r = refusal_in(dialect, why, status, kind, message);
            assert_native(dialect, &r, status, kind, message);
        }
    }
}

/// THE KERNEL-SHAPED REFUSALS, RENDERED BY THE PLANE: the kernel
/// decides the reason, the status and the words — a method no route at the path takes
/// (`MethodNotAllowed`, 405), a body over the cap (`BodyTooLarge`, 413) — and the plane renders the
/// body in the dialect its path rule reads off the target, byte for byte the previous release's
/// recorded answer.
#[test]
fn the_kernels_method_and_size_refusals_read_as_the_previous_release_answered() {
    use busbar_contract::abi::plane::reason_code;
    use busbar_contract::caps::ReasonCode;
    const METHOD: &str = "method not allowed for this resource";
    const OVERSIZED: &str = "request body exceeds the maximum allowed size";
    for (cell, target, reason, status, text) in [
        (
            "http.crosscut__wrong-method__GET-messages",
            "/v1/messages",
            ReasonCode::MethodNotAllowed,
            405,
            METHOD,
        ),
        (
            "http.crosscut__413__anthropic",
            "/v1/messages",
            ReasonCode::BodyTooLarge,
            413,
            OVERSIZED,
        ),
        (
            "http.crosscut__413__openai",
            "/v1/chat/completions",
            ReasonCode::BodyTooLarge,
            413,
            OVERSIZED,
        ),
        (
            "http.crosscut__413__gemini-path",
            "/v1beta/models/m-gemini:generateContent",
            ReasonCode::BodyTooLarge,
            413,
            OVERSIZED,
        ),
    ] {
        let r = kernel_refusal(
            HOST,
            envelope_for(target),
            reason_code(reason),
            status,
            text,
            0,
        );
        assert_matches(cell, &r);
        assert!(
            !String::from_utf8_lossy(&r.body).contains(reason.as_str()),
            "{cell}: the kernel's words, not the reason's"
        );
    }
}

/// EVERY DIALECT, AS THE PREVIOUS RELEASE'S KERNEL WROTE IT: the
/// previous release answered these three refusals with the dialect's own error writer over
/// `(status, kind, message)` — 405 `invalid_request` "method not allowed for this resource", 413
/// `request_too_large` "request body exceeds the maximum allowed size", and a handler panic's 500
/// `api_error` "internal error".
#[test]
fn the_kernels_refusals_are_the_previous_releases_writing_in_every_dialect() {
    use crate::codec::protocol::{KIND_API_ERROR, KIND_INVALID_REQUEST, KIND_REQUEST_TOO_LARGE};
    use crate::exchange::refuse::render;
    use busbar_contract::abi::plane::reason_code;
    use busbar_contract::caps::ReasonCode;
    for d in SIX {
        for (reason, status, kind, text) in [
            (
                ReasonCode::MethodNotAllowed,
                405,
                KIND_INVALID_REQUEST,
                "method not allowed for this resource",
            ),
            (
                ReasonCode::BodyTooLarge,
                413,
                KIND_REQUEST_TOO_LARGE,
                "request body exceeds the maximum allowed size",
            ),
            (ReasonCode::Internal, 500, KIND_API_ERROR, "internal error"),
        ] {
            let by_reason = kernel_refusal(HOST, d, reason_code(reason), status, text, 0);
            let as_written = render(HOST, d, status, kind, text, 0);
            assert_eq!(by_reason, as_written, "{d} {reason}");
        }
    }
}

#[test]
fn authentication_before_arrival_uses_the_paths_declared_status() {
    for (dialect, expected) in [
        ("gemini", 400),
        ("bedrock", 403),
        ("openai", 401),
        ("anthropic", 401),
        ("responses", 401),
        ("cohere", 401),
        ("some-future-proto", 401),
    ] {
        let envelope = if dialect == "some-future-proto" {
            dialect
        } else {
            envelope_for(target_of(dialect))
        };
        let rendered = kernel_refusal(
            HOST,
            envelope,
            reason::UNAUTHENTICATED,
            401,
            "unauthenticated",
            0,
        );
        assert_eq!(rendered.status, expected, "{dialect}");
        if dialect == "gemini" {
            let body = body_of(&rendered);
            assert_eq!(body["error"]["code"], 400);
            assert_eq!(body["error"]["status"], "INVALID_ARGUMENT");
            assert_eq!(
                body["error"]["message"],
                "API key not valid. Please pass a valid API key."
            );
        }
    }
}

#[test]
fn authentication_status_fallback_does_not_replace_other_refusal_statuses() {
    for dialect in ["gemini", "openai", "anthropic"] {
        let frozen = kernel_refusal(HOST, dialect, reason::GROUP_FROZEN, 403, "group frozen", 0);
        assert_eq!(
            frozen.status, 403,
            "{dialect}: a non-authentication refusal is unchanged"
        );
        let challenge = kernel_refusal(
            HOST,
            dialect,
            reason::CHALLENGE_EXHAUSTED,
            503,
            "challenge exhausted",
            0,
        );
        assert_eq!(
            challenge.status, 503,
            "{dialect}: the host's challenge status remains selected"
        );
    }
    for dialect in ["openai", "anthropic", "some-future-proto"] {
        let explicit = kernel_refusal(
            HOST,
            dialect,
            reason::UNAUTHENTICATED,
            418,
            "unauthenticated",
            0,
        );
        assert_eq!(
            explicit.status, 418,
            "{dialect}: no declared override replaces the host fallback"
        );
    }
}
