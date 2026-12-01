// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A SAME-DIALECT RE-STREAM KEEPS THE FAR END'S IDENTITY (UPG-A16 follow-up). A caller that asked
//! to stream, answered by a far end of its own dialect with one whole JSON body, reads that answer
//! re-emitted as its own stream (A16). The stream carries the far end's message/completion id, its
//! `created`/`created_at` and its tool ids verbatim, as the non-stream and the relayed-stream paths
//! of the same dialect do. A cross-dialect re-stream still carries the caller-dialect identity the
//! writer mints (the controls T6/T6b).

use crate::common::tree::{self, json, JsonValueTrait, Value};
use crate::exchange::reply::whole::{translate, WholeCtx, WholeEnd};
use crate::sdk::operation::OpVerb;

/// The caller's own request, in its dialect, asking to stream.
fn request(ingress: &str) -> Value {
    match ingress {
        "gemini" => json!({"contents": [{"role": "user", "parts": [{"text": "ping"}]}]}),
        "cohere" => json!({"model": "m", "stream": true,
            "messages": [{"role": "user", "content": "ping"}]}),
        "responses" => json!({"model": "m", "stream": true, "input": "ping"}),
        _ => json!({"model": "m", "stream": true, "max_tokens": 16,
            "messages": [{"role": "user", "content": "ping"}]}),
    }
}

/// Run the far end's whole answer `body` (`egress`) through the whole-answer seam for a caller of
/// `ingress` that asked to stream; the JSON payload of every SSE `data:` frame the caller reads.
fn restream(ingress: &str, egress: &str, body: &Value) -> Vec<Value> {
    let req = request(ingress);
    let req_doc = crate::codec::proto_codec::DocBuf::of_tree(&tree::shared(&req));
    let ctx = WholeCtx {
        ingress,
        egress,
        operation: OpVerb::CHAT,
        model: "",
        wants_stream: true,
        json_array: false,
        request: req_doc.doc(),
        now_s: 1_700_000_000,
        elapsed_ms: None,
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
        keeps_output: false,
    };
    let bytes = tree::bytes(body);
    let w = translate(crate::codec::test_host::HOST, &ctx, 200, &bytes);
    assert_eq!(
        w.end,
        WholeEnd::Delivered,
        "{egress} -> {ingress}: the whole answer is delivered"
    );
    assert!(
        w.synthesized,
        "{egress} -> {ingress}: the caller reads a stream synthesized from the whole answer"
    );
    let text = String::from_utf8(w.answer.body).expect("an SSE stream is UTF-8");
    let frames: Vec<Value> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty() && *data != "[DONE]")
        .map(tree::read_str)
        .collect();
    assert!(
        !frames.is_empty(),
        "{egress} -> {ingress}: the stream has frames: {text}"
    );
    frames
}

/// The first frame whose `type` is `ty`.
fn frame_of<'a>(frames: &'a [Value], ty: &str) -> &'a Value {
    frames
        .iter()
        .find(|f| f["type"] == ty)
        .unwrap_or_else(|| panic!("a `{ty}` frame: {frames:?}"))
}

/// The OpenAI chat chunks of a stream.
fn chunks(frames: &[Value]) -> Vec<&Value> {
    let chunks: Vec<&Value> = frames
        .iter()
        .filter(|f| f["object"] == "chat.completion.chunk")
        .collect();
    assert!(!chunks.is_empty(), "the stream has chat chunks: {frames:?}");
    chunks
}

fn anthropic_body(content: Value, stop_reason: &str) -> Value {
    json!({"id": "msg_oracle", "type": "message", "role": "assistant", "model": "m-anthropic",
        "content": content, "stop_reason": stop_reason, "stop_sequence": null,
        "usage": {"input_tokens": 11, "output_tokens": 7}})
}

/// T1: the golden upstream `msg_oracle` reaches the caller's `message_start`.
#[test]
fn anthropic_restream_keeps_upstream_message_id() {
    let body = anthropic_body(
        json!([{"type": "text", "text": "oracle-marker"}]),
        "end_turn",
    );
    let frames = restream("anthropic", "anthropic", &body);
    assert_eq!(
        frame_of(&frames, "message_start")["message"]["id"],
        "msg_oracle",
        "the far end's message id rides through: {frames:?}"
    );
}

/// T2: every chunk carries the far end's `chatcmpl-oracle` and its `created: 0`.
#[test]
fn openai_restream_keeps_completion_id_and_created() {
    let body = json!({"id": "chatcmpl-oracle", "object": "chat.completion", "created": 0,
        "model": "m-openai-chat",
        "choices": [{"index": 0, "finish_reason": "stop", "logprobs": null,
            "message": {"role": "assistant", "content": "oracle-marker", "refusal": null}}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}});
    let frames = restream("openai", "openai", &body);
    for chunk in chunks(&frames) {
        assert_eq!(
            chunk["id"], "chatcmpl-oracle",
            "the far end's completion id rides through: {chunk}"
        );
        assert_eq!(
            chunk["created"], 0,
            "the far end's created rides through: {chunk}"
        );
    }
}

fn responses_body() -> Value {
    json!({"id": "resp_oracle", "object": "response", "created_at": 0, "status": "completed",
        "model": "m-openai-responses",
        "output": [{"type": "message", "id": "msg_oracle", "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": "oracle-marker", "annotations": []}]}],
        "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}})
}

/// T3: `response.created` carries the far end's `resp_oracle` and its `created_at: 0`.
#[test]
fn responses_restream_keeps_response_id_and_created_at() {
    let frames = restream("responses", "responses", &responses_body());
    let created = &frame_of(&frames, "response.created")["response"];
    assert_eq!(
        created["id"], "resp_oracle",
        "the far end's response id rides through: {created}"
    );
    assert_eq!(
        created["created_at"], 0,
        "the far end's created_at rides through: {created}"
    );
}

/// T4: `message-start` carries the far end's `cohere-oracle`.
#[test]
fn cohere_restream_keeps_upstream_id() {
    let body = json!({"id": "cohere-oracle", "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "oracle-marker"}]},
        "usage": {"billed_units": {"input_tokens": 11, "output_tokens": 7},
            "tokens": {"input_tokens": 11, "output_tokens": 7}}});
    let frames = restream("cohere", "cohere", &body);
    assert_eq!(
        frame_of(&frames, "message-start")["id"],
        "cohere-oracle",
        "the far end's id rides through: {frames:?}"
    );
}

/// T4b: the first frame carries the far end's `responseId`.
#[test]
fn gemini_restream_keeps_response_id() {
    let body = json!({"candidates": [{"content": {"role": "model",
            "parts": [{"text": "oracle-marker"}]}, "finishReason": "STOP", "index": 0}],
        "modelVersion": "m-gemini", "responseId": "gem-oracle",
        "usageMetadata": {"promptTokenCount": 11, "candidatesTokenCount": 7,
            "totalTokenCount": 18}});
    let frames = restream("gemini", "gemini", &body);
    assert_eq!(
        frames[0]["responseId"], "gem-oracle",
        "the far end's responseId rides through: {frames:?}"
    );
}

/// T5: a same-dialect tool id is the far end's own, with no cross-protocol reshape.
#[test]
fn anthropic_restream_keeps_tool_use_id() {
    let body = anthropic_body(
        json!([{"type": "tool_use", "id": "toolu_oracle", "name": "lookup",
            "input": {"q": "x"}}]),
        "tool_use",
    );
    let frames = restream("anthropic", "anthropic", &body);
    let block = frames
        .iter()
        .filter(|f| f["type"] == "content_block_start")
        .map(|f| &f["content_block"])
        .find(|b| b["type"] == "tool_use")
        .unwrap_or_else(|| panic!("a tool_use block start: {frames:?}"));
    assert_eq!(
        block["id"], "toolu_oracle",
        "the far end's tool id rides through unreshaped: {block}"
    );
    assert!(
        !block["id"].as_str().unwrap_or_default().contains("bb1"),
        "no cross-protocol marker on a same-dialect tool id: {block}"
    );
}

/// T6 (control): a cross-dialect re-stream does not carry the far end's `created_at: 0`, and mints
/// the caller-dialect completion id.
#[test]
fn cross_protocol_restream_does_not_keep_upstream_created() {
    let frames = restream("openai", "responses", &responses_body());
    let chunks = chunks(&frames);
    assert_ne!(
        chunks[0]["created"], 0,
        "the far end's created does not cross dialects: {}",
        chunks[0]
    );
    for chunk in chunks {
        let id = chunk["id"].as_str().unwrap_or_default();
        assert!(
            id.starts_with("chatcmpl-") && id != "resp_oracle",
            "the caller-dialect completion id is minted: {chunk}"
        );
    }
}

/// T6b (control): a cross-dialect re-stream mints the caller's identity, reshapes the tool id, and
/// stamps `created` from the clock rather than keeping the prepared `now_s`.
#[test]
fn cross_protocol_restream_still_mints_ingress_identity() {
    let body = anthropic_body(
        json!([{"type": "tool_use", "id": "toolu_oracle", "name": "lookup",
            "input": {"q": "x"}}]),
        "tool_use",
    );
    let frames = restream("openai", "anthropic", &body);
    let chunks = chunks(&frames);
    for chunk in &chunks {
        let id = chunk["id"].as_str().unwrap_or_default();
        assert!(
            id.starts_with("chatcmpl-") && id != "msg_oracle",
            "the caller-dialect completion id is minted: {chunk}"
        );
    }
    let created = chunks[0]["created"].as_u64().unwrap_or_default();
    assert!(
        created > 1_700_000_000,
        "created is stamped from the clock, not the prepared now_s: {}",
        chunks[0]
    );
    let tool_id = chunks
        .iter()
        .find_map(|c| c["choices"][0]["delta"]["tool_calls"][0]["id"].as_str())
        .unwrap_or_else(|| panic!("a tool call id: {chunks:?}"));
    assert!(
        tool_id.starts_with("call_bb1"),
        "the far end's tool id is reshaped to the caller's dialect: {tool_id}"
    );
}
