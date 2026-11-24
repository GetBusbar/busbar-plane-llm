// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The model a cross-protocol answer reports when the far end's answer names none (Cohere v2 chat,
//! Bedrock Converse, Gemini without `modelVersion`), through the production reply seam.
//!
//! Every test builds `Arrived` and `Lane` and drives `Reply`, so the gate at the reply's whole and
//! relay construction sites runs. The reported model is the name the caller sent and nothing else:
//! never the lane's configured name, its upstream model, an ARN, an account id or a fine-tune id. A
//! model the far end names itself passes through unchanged. Within one dialect the answer reports
//! only what the far end said.

use crate::common;

use crate::common::tree::{self, json, JsonValueTrait, Value};
use crate::exchange::arrive::{Arrived, PathModel};
use crate::exchange::attempt::StreamIntent;
use crate::exchange::reply::{At, Reply, ReplyCtx};
use crate::exchange::shaping::Lane;
use crate::sdk::operation::OpVerb;
use common::SevensHost;

const BEDROCK_ARN: &str =
    "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/abc123";
const FINE_TUNE: &str = "0f3e9c2a-7d41-4b8e-9a55-1c2d3e4f5a6b-ft";

fn chat_request(dialect: &str, model: &str, stream: bool) -> Value {
    match dialect {
        "anthropic" => json!({"model": model, "max_tokens": 64, "stream": stream,
            "messages": [{"role": "user", "content": "hi"}]}),
        "responses" => json!({"model": model, "stream": stream, "input": "hi"}),
        "gemini" => json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
        "bedrock" => json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}]}),
        _ => json!({"model": model, "stream": stream,
            "messages": [{"role": "user", "content": "hi"}]}),
    }
}

fn arrived(dialect: &'static str, asked: &str, stream: bool, json_array: bool) -> Arrived {
    let request = chat_request(dialect, asked, stream);
    Arrived {
        dialect,
        operation: OpVerb::CHAT,
        model: asked.to_string(),
        content_type: "application/json".into(),
        body: tree::bytes(&request).into(),
        parsed: Some(tree::shared(&request)),
        path: String::new(),
        query: None,
        adhoc_provider: None,
        path_model: matches!(dialect, "gemini" | "bedrock").then_some(PathModel {
            stream,
            json_array,
            model_not_found_version: None,
        }),
    }
}

fn lane(dialect: &'static str, model: &str, upstream_model: Option<&str>) -> Lane {
    Lane {
        model: model.to_string(),
        provider: "provider".into(),
        dialect,
        path: None,
        path_base: None,
        options: Vec::new(),
        upstream_model: upstream_model.map(str::to_string),
        default_max_tokens: None,
        context_max: None,
        reasoning: false,
        prompt_caching: false,
        caps: Default::default(),
        error_map: Default::default(),
        statics: &[],
        invoke: false,
    }
}

/// How the caller asked and how the far end answered.
#[derive(Clone, Copy)]
struct Ask {
    wants_stream: bool,
    far_stream: bool,
    json_array: bool,
}

const WHOLE: Ask = Ask {
    wants_stream: false,
    far_stream: false,
    json_array: false,
};
const STREAM: Ask = Ask {
    wants_stream: true,
    far_stream: true,
    json_array: false,
};
const STREAM_WHOLE_ANSWER: Ask = Ask {
    wants_stream: true,
    far_stream: false,
    json_array: false,
};
const ARRAY_WHOLE_ANSWER: Ask = Ask {
    wants_stream: true,
    far_stream: false,
    json_array: true,
};

/// The caller's bytes for `far`, through `Reply` built over `arrived` and `lane`.
fn reply(arrived: &Arrived, lane: &Lane, ask: Ask, far: &[u8]) -> Vec<u8> {
    let ctx = ReplyCtx {
        arrived,
        lane,
        intent: StreamIntent {
            wants_stream: ask.wants_stream,
            client_include_usage: true,
        },
        caller_owned: false,
        translate_cap: 1024 * 1024,
    };
    let content_type: &[u8] = match (ask.far_stream, lane.dialect) {
        (true, "bedrock") => b"application/vnd.amazon.eventstream",
        (true, _) => b"text/event-stream",
        (false, _) => b"application/json",
    };
    let mut reply = Reply::new(&SevensHost, &ctx, 200, &[(b"content-type", content_type)]);
    let mut out = Vec::new();
    let chunks: Vec<&[u8]> = far.chunks(7).collect();
    let count = chunks.len();
    for (index, bytes) in chunks.into_iter().enumerate() {
        let piece = reply.feed(&SevensHost, &ctx, bytes, index + 1 == count, At::default());
        out.extend_from_slice(&piece.bytes);
        if index + 1 == count {
            assert!(piece.done);
        }
    }
    out
}

/// A caller of `ingress` asking `asked`, answered by `far` over `lane`.
fn ask(ingress: &'static str, asked: &str, lane: &Lane, ask: Ask, far: &[u8]) -> Vec<u8> {
    let arrived = arrived(ingress, asked, ask.wants_stream, ask.json_array);
    reply(&arrived, lane, ask, far)
}

/// The JSON objects of an SSE body (frames that are not JSON, like `[DONE]`, are skipped).
fn frames(body: &[u8]) -> Vec<Value> {
    std::str::from_utf8(body)
        .unwrap()
        .replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|frame| {
            let (_, data) = crate::codec::dialect::parse_sse_frame(frame.as_bytes())?;
            tree::try_read(data.as_bytes())
        })
        .collect()
}

fn whole(body: &[u8]) -> Value {
    tree::try_read(body).unwrap_or_else(|| panic!("not JSON: {}", String::from_utf8_lossy(body)))
}

/// The model a whole answer in `ingress` reports.
fn whole_model(ingress: &str, body: &[u8]) -> Option<String> {
    let v = whole(body);
    let key = if ingress == "gemini" {
        "modelVersion"
    } else {
        "model"
    };
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

fn assert_absent(body: &[u8], secrets: &[&str], what: &str) {
    let text = String::from_utf8_lossy(body);
    for secret in secrets {
        assert!(
            !text.contains(secret),
            "{what}: the answer discloses {secret:?}: {text}"
        );
    }
}

fn sse(events: &[(&str, Value)]) -> Vec<u8> {
    events
        .iter()
        .map(|(name, body)| format!("event: {name}\ndata: {body}\n\n"))
        .collect::<String>()
        .into_bytes()
}

fn cohere_whole() -> Vec<u8> {
    tree::bytes(&json!({
        "id": "c-1",
        "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Hi"}]},
        "usage": {"billed_units": {"input_tokens": 3, "output_tokens": 2},
            "tokens": {"input_tokens": 3, "output_tokens": 2}}
    }))
}

fn cohere_stream() -> Vec<u8> {
    sse(&[
        (
            "message-start",
            json!({"id": "c-1", "type": "message-start",
                "delta": {"message": {"role": "assistant", "content": []}}}),
        ),
        (
            "content-start",
            json!({"type": "content-start", "index": 0,
                "delta": {"message": {"content": {"type": "text", "text": ""}}}}),
        ),
        (
            "content-delta",
            json!({"type": "content-delta", "index": 0,
                "delta": {"message": {"content": {"text": "Hi"}}}}),
        ),
        ("content-end", json!({"type": "content-end", "index": 0})),
        (
            "message-end",
            json!({"type": "message-end", "delta": {"finish_reason": "COMPLETE",
                "usage": {"billed_units": {"input_tokens": 3, "output_tokens": 2},
                    "tokens": {"input_tokens": 3, "output_tokens": 2}}}}),
        ),
    ])
}

/// A Cohere stream that fails before any message start.
fn cohere_failed_stream() -> Vec<u8> {
    sse(&[(
        "message-end",
        json!({"type": "message-end", "delta": {"finish_reason": "ERROR",
            "usage": {"billed_units": {"input_tokens": 3, "output_tokens": 0},
                "tokens": {"input_tokens": 3, "output_tokens": 0}}}}),
    )])
}

fn bedrock_whole() -> Vec<u8> {
    tree::bytes(&json!({
        "output": {"message": {"role": "assistant", "content": [{"text": "Hi"}]}},
        "stopReason": "end_turn",
        "usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5},
        "metrics": {"latencyMs": 10}
    }))
}

fn bedrock_stream() -> Vec<u8> {
    let mut out = Vec::new();
    for (event, payload) in [
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"text": "Hi"}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        ("messageStop", json!({"stopReason": "end_turn"})),
        (
            "metadata",
            json!({"usage": {"inputTokens": 3, "outputTokens": 2, "totalTokens": 5},
                "metrics": {"latencyMs": 10}}),
        ),
    ] {
        out.extend(crate::codec::eventstream::encode_frame(
            event,
            &tree::bytes(&payload),
        ));
    }
    out
}

fn gemini_answer(model_version: Option<&str>) -> Value {
    let mut v = json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "Hi"}]},
            "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}
    });
    if let Some(m) = model_version {
        v["modelVersion"] = json!(m);
    }
    v
}

fn gemini_whole(model_version: Option<&str>) -> Vec<u8> {
    tree::bytes(&gemini_answer(model_version))
}

fn gemini_stream(model_version: Option<&str>) -> Vec<u8> {
    format!("data: {}\r\n\r\n", gemini_answer(model_version)).into_bytes()
}

fn cohere_lane() -> Lane {
    lane("cohere", "team-alias", Some("command-r-plus"))
}

const COHERE_SECRETS: &[&str] = &["command-r-plus"];

/// Anthropic caller, Cohere far end with no model: the whole answer and `message_start` report the
/// name the caller sent (was `""`).
#[test]
fn cohere_answer_reports_the_asked_model_to_an_anthropic_caller() {
    let lane = cohere_lane();
    let body = ask("anthropic", "team-alias", &lane, WHOLE, &cohere_whole());
    assert_eq!(
        whole_model("anthropic", &body).as_deref(),
        Some("team-alias")
    );
    assert_absent(&body, COHERE_SECRETS, "anthropic whole");

    let body = ask("anthropic", "team-alias", &lane, STREAM, &cohere_stream());
    let start = frames(&body)
        .into_iter()
        .find(|f| f["type"] == "message_start")
        .expect("a message_start");
    assert_eq!(start["message"]["model"], "team-alias");
    assert_absent(&body, COHERE_SECRETS, "anthropic stream");
}

/// OpenAI Chat caller, Cohere far end: the whole answer and every chunk, the usage trailer included,
/// report the name the caller sent (was `gpt-4o`).
#[test]
fn cohere_answer_reports_the_asked_model_to_an_openai_chat_caller() {
    let lane = cohere_lane();
    let body = ask("openai", "team-alias", &lane, WHOLE, &cohere_whole());
    assert_eq!(whole_model("openai", &body).as_deref(), Some("team-alias"));
    assert_absent(&body, COHERE_SECRETS, "openai whole");

    let body = ask("openai", "team-alias", &lane, STREAM, &cohere_stream());
    let chunks = frames(&body);
    assert!(chunks.len() >= 2, "{}", String::from_utf8_lossy(&body));
    assert!(
        chunks.iter().any(|c| !c["usage"].is_null()),
        "an include_usage trailer: {}",
        String::from_utf8_lossy(&body)
    );
    for chunk in &chunks {
        assert_eq!(chunk["model"], "team-alias", "{chunk}");
    }
    assert_absent(&body, COHERE_SECRETS, "openai stream");
}

/// OpenAI Responses caller, Cohere far end: the whole answer, `response.created` and
/// `response.completed` report the name the caller sent (was `gpt-4o`).
#[test]
fn cohere_answer_reports_the_asked_model_to_a_responses_caller() {
    let lane = cohere_lane();
    let body = ask("responses", "team-alias", &lane, WHOLE, &cohere_whole());
    assert_eq!(
        whole_model("responses", &body).as_deref(),
        Some("team-alias")
    );
    assert_absent(&body, COHERE_SECRETS, "responses whole");

    let body = ask("responses", "team-alias", &lane, STREAM, &cohere_stream());
    let events = frames(&body);
    for kind in ["response.created", "response.completed"] {
        let event = events
            .iter()
            .find(|e| e["type"] == kind)
            .unwrap_or_else(|| panic!("{kind}: {}", String::from_utf8_lossy(&body)));
        assert_eq!(event["response"]["model"], "team-alias", "{kind}");
    }
    assert_absent(&body, COHERE_SECRETS, "responses stream");
}

/// A Cohere stream that fails before any message start: `response.failed` reports the name the
/// caller sent (was `gpt-4o`).
#[test]
fn a_responses_stream_failed_before_message_start_reports_the_asked_model() {
    let lane = cohere_lane();
    let body = ask(
        "responses",
        "team-alias",
        &lane,
        STREAM,
        &cohere_failed_stream(),
    );
    let events = frames(&body);
    let failed = events
        .iter()
        .find(|e| e["type"] == "response.failed")
        .unwrap_or_else(|| panic!("response.failed: {}", String::from_utf8_lossy(&body)));
    assert_eq!(failed["response"]["model"], "team-alias");
    assert_absent(&body, COHERE_SECRETS, "responses failed stream");
}

/// Gemini caller, Cohere far end: `modelVersion` names the model the caller sent (was absent).
#[test]
fn cohere_answer_reports_the_asked_model_to_a_gemini_caller() {
    let lane = cohere_lane();
    let body = ask("gemini", "team-alias", &lane, WHOLE, &cohere_whole());
    assert_eq!(whole_model("gemini", &body).as_deref(), Some("team-alias"));
    assert_absent(&body, COHERE_SECRETS, "gemini whole");

    let body = ask("gemini", "team-alias", &lane, STREAM, &cohere_stream());
    let first = frames(&body).into_iter().next().expect("a first frame");
    assert_eq!(first["modelVersion"], "team-alias");
    assert_absent(&body, COHERE_SECRETS, "gemini stream");
}

/// Bedrock far end behind an application-inference-profile ARN: every caller is told the name it
/// sent, and no part of the ARN reaches it.
#[test]
fn bedrock_answer_reports_the_asked_model_and_never_the_arn() {
    let lane = lane("bedrock", "claude-team", Some(BEDROCK_ARN));
    let secrets = ["arn:", "123456789012", "abc123"];
    for ingress in ["anthropic", "openai", "responses", "gemini", "cohere"] {
        let body = ask(ingress, "claude-team", &lane, WHOLE, &bedrock_whole());
        assert_eq!(
            whole_model(ingress, &body).as_deref(),
            Some("claude-team"),
            "{ingress} whole: {}",
            String::from_utf8_lossy(&body)
        );
        assert_absent(&body, &secrets, ingress);
    }

    let body = ask("anthropic", "claude-team", &lane, STREAM, &bedrock_stream());
    let start = frames(&body)
        .into_iter()
        .find(|f| f["type"] == "message_start")
        .unwrap_or_else(|| panic!("message_start: {}", String::from_utf8_lossy(&body)));
    assert_eq!(start["message"]["model"], "claude-team");
    assert_absent(&body, &secrets, "anthropic stream");
}

/// A Cohere fine-tune behind the lane: the caller is told the name it sent, never the fine-tune id.
#[test]
fn a_fine_tune_id_never_reaches_the_caller() {
    let lane = lane("cohere", "support-alias", Some(FINE_TUNE));
    for ingress in ["anthropic", "openai"] {
        let body = ask(ingress, "support-bot", &lane, WHOLE, &cohere_whole());
        assert_eq!(
            whole_model(ingress, &body).as_deref(),
            Some("support-bot"),
            "{ingress}"
        );
        assert_absent(&body, &["-ft", "0f3e9c2a"], ingress);
    }
}

/// Over a pool the caller is told the pool name it sent, not the member that served.
#[test]
fn a_pool_answer_reports_the_pool_name_not_the_member() {
    let lane = cohere_lane();
    let body = ask("anthropic", "pool-a", &lane, WHOLE, &cohere_whole());
    assert_eq!(whole_model("anthropic", &body).as_deref(), Some("pool-a"));
    assert_absent(&body, &["team-alias", "command-r-plus"], "pool");
}

/// FILL-ONLY: a model the far end names itself passes through unchanged across protocols.
#[test]
fn a_model_the_far_end_names_passes_through_unchanged() {
    let lane = lane("gemini", "g-alias", Some("gemini-internal"));
    let body = ask(
        "anthropic",
        "g-alias",
        &lane,
        WHOLE,
        &gemini_whole(Some("gemini-x-001")),
    );
    assert_eq!(
        whole_model("anthropic", &body).as_deref(),
        Some("gemini-x-001")
    );

    let body = ask(
        "anthropic",
        "g-alias",
        &lane,
        STREAM,
        &gemini_stream(Some("gemini-x-001")),
    );
    let start = frames(&body)
        .into_iter()
        .find(|f| f["type"] == "message_start")
        .unwrap_or_else(|| panic!("message_start: {}", String::from_utf8_lossy(&body)));
    assert_eq!(start["message"]["model"], "gemini-x-001");
}

/// SAME PROTOCOL, unchanged: a Gemini caller answered by a Gemini far end with no `modelVersion`
/// is told none, whole, streamed, and on the wants-stream path answered whole (SSE and JSON array).
#[test]
fn a_same_protocol_gemini_answer_reports_only_what_the_far_end_said() {
    let lane = lane("gemini", "g-alias", Some("gemini-internal"));
    for (what, shape, far) in [
        ("whole", WHOLE, gemini_whole(None)),
        ("stream", STREAM, gemini_stream(None)),
        (
            "stream, whole answer",
            STREAM_WHOLE_ANSWER,
            gemini_whole(None),
        ),
        (
            "array stream, whole answer",
            ARRAY_WHOLE_ANSWER,
            gemini_whole(None),
        ),
    ] {
        let body = ask("gemini", "g-alias", &lane, shape, &far);
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("modelVersion"), "{what}: {text}");
        assert!(!text.contains("g-alias"), "{what}: {text}");
    }
}

/// SAME PROTOCOL, unchanged: Cohere and Bedrock answers reach a caller of their own dialect byte
/// for byte.
#[test]
fn a_same_protocol_answer_with_no_model_is_relayed_byte_for_byte() {
    for (dialect, whole_far, stream_far) in [
        ("cohere", cohere_whole(), cohere_stream()),
        ("bedrock", bedrock_whole(), bedrock_stream()),
    ] {
        let lane = lane(dialect, "team-alias", Some("upstream-x"));
        let body = ask(dialect, "team-alias", &lane, WHOLE, &whole_far);
        assert_eq!(body, whole_far, "{dialect} whole");
        let body = ask(dialect, "team-alias", &lane, STREAM, &stream_far);
        assert_eq!(body, stream_far, "{dialect} stream");
    }
}

/// UNIT: a same-protocol translator ignores a reported model; a `MessageStart` with no model is
/// re-emitted byte for byte.
#[test]
fn a_same_protocol_translator_ignores_the_reported_model() {
    use crate::codec::proto_stream::StreamTranslate;
    let host = crate::codec::test_host::HOST;
    let far = cohere_stream();
    let run = |reported: Option<&str>| {
        let mut t = StreamTranslate::new_same_proto("cohere").expect("a cohere translator");
        if let Some(model) = reported {
            t.set_reported_model(model);
        }
        let mut out = t.feed(host, &far);
        out.extend(t.finish(host));
        out
    };
    let reported = run(Some("team-alias"));
    assert_eq!(reported, run(None));
    assert_eq!(reported, far);
}

/// UNIT: a Responses writer told the reported model names it on a `response.failed` written before
/// any `MessageStart` (was `gpt-4o`).
#[test]
fn a_responses_writer_names_the_reported_model_on_an_early_failure() {
    use crate::codec::ir::IrStreamEvent;
    use crate::codec::openai_responses::ResponsesWriter;
    use crate::codec::proto_codec::ProtocolWriter;
    use crate::codec::protocol::IrError;
    let writer = ResponsesWriter;
    writer.set_reported_model("team-alias");
    let (name, frame) = writer
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::Error(IrError {
                class: busbar_contract::upstream::StatusClass::ServerError,
                provider_signal: None,
                retry_after: None,
            }),
        )
        .expect("a response.failed frame");
    assert_eq!(name, "response.failed");
    assert_eq!(frame["response"]["model"], "team-alias");
}

#[test]
fn native_gemini_buffered_array_mode_wraps_only_objects_without_rewriting_bytes() {
    let object = format!(
        " \n{{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"{}\"}}]}}}}],\"usageMetadata\":{{\"promptTokenCount\":9,\"candidatesTokenCount\":3}}}} \n",
        "x".repeat(512)
    );
    let array = format!(" \n[ {object} ] \n");
    let empty_array = " \n[ ] \n";
    let headers: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let request = br#"{"contents":[{"parts":[{"text":"hi"}]}]}"#;
    for (target, array_mode) in [
        ("/v1beta/models/caller-alias:streamGenerateContent", true),
        ("/v1beta/models/caller-alias:generateContent", false),
    ] {
        let arrived = crate::exchange::arrive::arrive("POST", target, headers, request, &())
            .expect("native Gemini arrival");
        assert_eq!(arrived.model, "caller-alias");
        let lane = lane("gemini", "private-alias", Some("private-wire-model"));
        for body in [object.as_bytes(), array.as_bytes(), empty_array.as_bytes()] {
            for cap in [128, 4096] {
                for chunk in [1, 7, body.len()] {
                    let ctx = ReplyCtx {
                        arrived: &arrived,
                        lane: &lane,
                        intent: StreamIntent {
                            wants_stream: array_mode,
                            client_include_usage: false,
                        },
                        caller_owned: false,
                        translate_cap: cap,
                    };
                    let length = body.len().to_string();
                    let head: &[(&[u8], &[u8])] = &[
                        (b"content-type", b"application/json"),
                        (b"content-length", length.as_bytes()),
                        (b"etag", b"original"),
                        (b"content-digest", b"upstream"),
                        (b"repr-digest", b"upstream"),
                        (b"digest", b"upstream"),
                        (b"content-md5", b"upstream"),
                        (b"x-request-id", b"native-id"),
                    ];
                    let check_head = |head: &crate::exchange::reply::Head| {
                        assert_eq!(head.status, 201);
                        for key in [
                            "etag",
                            "content-digest",
                            "repr-digest",
                            "digest",
                            "content-md5",
                        ] {
                            assert_eq!(
                                head.fields.iter().any(|(n, _)| n.eq_ignore_ascii_case(key)),
                                !array_mode,
                                "{key}"
                            );
                        }
                        assert!(head
                            .fields
                            .iter()
                            .any(|(n, _)| n.eq_ignore_ascii_case("x-request-id")));
                        if array_mode {
                            assert!(!head
                                .fields
                                .iter()
                                .any(|(n, _)| n.eq_ignore_ascii_case("content-length")));
                        }
                    };
                    let mut reply = Reply::new(&SevensHost, &ctx, 201, head);
                    let mut out = Vec::new();
                    let mut heads = 0;
                    for bytes in body.chunks(chunk) {
                        let piece = reply.feed(&SevensHost, &ctx, bytes, false, At::default());
                        if let Some(head) = piece.head {
                            heads += 1;
                            check_head(&head);
                        }
                        out.extend_from_slice(&piece.bytes);
                    }
                    let end = reply.feed(&SevensHost, &ctx, &[], true, At::default());
                    if let Some(head) = &end.head {
                        heads += 1;
                        check_head(head);
                    }
                    assert!(end.done);
                    out.extend_from_slice(&end.bytes);
                    assert_eq!(heads, 1);
                    let mut expected = body.to_vec();
                    if array_mode && body == object.as_bytes() {
                        let first = expected.iter().position(|b| *b == b'{').unwrap();
                        expected.insert(first, b'[');
                        expected.push(b']');
                    }
                    assert_eq!(out, expected, "{target}, cap={cap}, chunk={chunk}");
                    if body == object.as_bytes() {
                        assert_eq!((end.units.tokens_in, end.units.tokens_out), (9, 3));
                        assert!(end.fault.is_none());
                    }
                    let decoded: Value = tree::read(&out);
                    if array_mode {
                        assert!(decoded.is_array());
                    }
                    assert_absent(&out, &["private-alias", "private-wire-model"], target);
                }
            }
        }
    }
}

#[test]
fn native_gemini_live_array_mode_remains_an_array_and_http_errors_remain_native() {
    let lane = lane("gemini", "alias", Some("private-model"));
    let streamed = ask(
        "gemini",
        "alias",
        &lane,
        Ask {
            json_array: true,
            ..STREAM
        },
        &gemini_stream(Some("served-model")),
    );
    let array: Value = tree::read(&streamed);
    assert!(array.is_array());
    assert_eq!(array[0]["modelVersion"], "served-model");
    assert_eq!(
        array[0]["candidates"][0]["content"]["parts"][0]["text"],
        "Hi"
    );

    let arrived = arrived("gemini", "alias", true, true);
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane: &lane,
        intent: StreamIntent {
            wants_stream: true,
            client_include_usage: false,
        },
        caller_owned: false,
        translate_cap: 4096,
    };
    let body = br#"{ "error": { "code":400, "status":"INVALID_ARGUMENT", "message":"invalid" } }"#;
    let mut reply = Reply::new(
        &SevensHost,
        &ctx,
        400,
        &[(b"content-type", b"application/json")],
    );
    let end = reply.feed(&SevensHost, &ctx, body, true, At::default());
    assert_eq!(end.head.unwrap().status, 400);
    assert_eq!(end.bytes.as_ref(), body);
    assert_eq!((end.units.tokens_in, end.units.tokens_out), (0, 0));
}
