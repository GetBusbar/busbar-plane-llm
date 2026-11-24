// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::codec::{drops, proto_codec::protocol_for, test_host::HOST};
use crate::codec_diagnostics::{diagnostic_texts, warnings};
use crate::common::tree::{self, json, JsonValueTrait};

#[test]
fn gemini_document_only_user_turn_has_required_cohere_content() {
    let gemini = protocol_for("gemini").unwrap();
    let cohere = protocol_for("cohere").unwrap();
    let request = gemini
        .reader()
        .read_request(&tree::shared(&json!({
            "contents": [{"role": "user", "parts": [
                {"inlineData": {"mimeType": "text/plain", "data": "aGVsbG8="}}
            ]}]
        })))
        .unwrap();
    let out = tree::own(&cohere.writer().write_request(HOST, &request));
    assert_eq!(out["messages"], json!([{"role": "user", "content": []}]));
    assert_eq!(out["documents"], json!([{"data": {"text": "hello"}}]));
}

#[test]
fn gemini_assistant_image_is_dropped_and_user_image_reaches_cohere() {
    let gemini = protocol_for("gemini").unwrap();
    let cohere = protocol_for("cohere").unwrap();
    let request = gemini
        .reader()
        .read_request(&tree::shared(&json!({
            "contents": [
                {"role": "user", "parts": [
                    {"inlineData": {"mimeType": "image/png", "data": "AA=="}}
                ]},
                {"role": "model", "parts": [
                    {"text": "before"},
                    {"inlineData": {"mimeType": "image/png", "data": "AQ=="}},
                    {"text": "after"}
                ]},
                {"role": "user", "parts": [{"text": "continue"}]}
            ]
        })))
        .unwrap();
    let (capture, subscriber) = warnings();
    let (out, paths) = tracing::dispatcher::with_default(&subscriber, || {
        drops::scope(
            drops::Seam {
                direction: drops::Direction::Request,
                ingress: "gemini",
                egress: "cohere",
            },
            || cohere.writer().write_request(HOST, &request),
        )
    });
    let out = tree::own(&out);
    assert_eq!(
        out["messages"],
        json!([
            {"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}
            ]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "before"},
                {"type": "text", "text": "after"}
            ]},
            {"role": "user", "content": "continue"}
        ])
    );
    assert_eq!(paths, ["contents[].parts[]"]);
    assert!(diagnostic_texts(&capture)
        .iter()
        .any(|message| message.contains("image content is allowed only in user messages")));
}

#[test]
fn bedrock_tool_result_text_and_document_keep_their_order_in_cohere() {
    let bedrock = protocol_for("bedrock").unwrap();
    let cohere = protocol_for("cohere").unwrap();
    let request = bedrock
        .reader()
        .read_request(&tree::shared(&json!({
            "messages": [
                {"role": "user", "content": [{"text": "look it up"}]},
                {"role": "assistant", "content": [
                    {"toolUse": {"toolUseId": "lookup1", "name": "lookup", "input": {}}}
                ]},
                {"role": "user", "content": [
                    {"toolResult": {"toolUseId": "lookup1", "content": [
                        {"text": "before "},
                        {"text": "the document"},
                        {"document": {"format": "txt", "name": "report", "source": {"bytes": "aGVsbG8="}}},
                        {"text": "after the document"}
                    ]}}
                ]}
            ]
        })))
        .unwrap();
    let out = tree::own(&cohere.writer().write_request(HOST, &request));
    assert_eq!(
        out["messages"][2],
        json!({"role": "tool", "tool_call_id": "lookup1", "content": [
            {"type": "text", "text": "before the document"},
            {"type": "document", "document": {"data": {"text": "hello", "title": "report"}}},
            {"type": "text", "text": "after the document"}
        ]})
    );
    assert!(out["documents"].is_null());
}

#[test]
fn opaque_cohere_tool_result_document_keeps_its_native_shape() {
    let cohere = protocol_for("cohere").unwrap();
    let tool_message = json!({"role": "tool", "tool_call_id": "lookup1", "content": [
        {"type": "document", "document": {"id": "opaque"}}
    ]});
    let request = cohere
        .reader()
        .read_request(&tree::shared(&json!({
            "model": "command-r",
            "messages": [
                {"role": "user", "content": "look it up"},
                {"role": "assistant", "tool_calls": [
                    {"id": "lookup1", "type": "function", "function": {"name": "lookup", "arguments": "{}"}}
                ]},
                tool_message.clone()
            ]
        })))
        .unwrap();
    let out = tree::own(&cohere.writer().write_request(HOST, &request));
    assert_eq!(out["messages"][2], tool_message);
}
