// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Opt-in projection exercised through the admitted native image and MIN-3 PlanePort.

use serde_json::{json, Value};

use super::native::{port, route, Flight, Told as CapturedReq, ANTHROPIC_HEAD, CANONICAL, JSON};
use busbar_plugin_sdk::plane::RQ_PROJECT;

/// The fixed non-content marker shown in place of opaque provider-encrypted reasoning.
const MARKER: &str = "[busbar:redacted_reasoning]";

/// Where each dialect's request is posted, and what its body needs beside the content.
fn target(dialect: &str, mut v: Value) -> (&'static str, Value) {
    let obj = v.as_object_mut().expect("a JSON object body");
    match dialect {
        "anthropic" => {
            obj.entry("model").or_insert(json!("m0"));
            obj.entry("max_tokens").or_insert(json!(16));
            ("/v1/messages", v)
        }
        "openai" => {
            obj.entry("model").or_insert(json!("m0"));
            ("/v1/chat/completions", v)
        }
        "responses" => {
            obj.entry("model").or_insert(json!("m0"));
            ("/v1/responses", v)
        }
        "gemini" => ("/v1beta/models/m0:generateContent", v),
        "bedrock" => ("/model/m0/converse", v),
        "cohere" => {
            obj.entry("model").or_insert(json!("m0"));
            ("/v2/chat", v)
        }
        other => panic!("no target for {other}"),
    }
}

/// What a `prompt: ro` base policy is shown of `v` posted in `dialect`; `None` when the request
/// never reached the hooks.
fn shown(dialect: &str, v: Value) -> Option<CapturedReq> {
    let (path, body) = target(dialect, v);
    let route = match dialect {
        "anthropic" => route::MESSAGES,
        "openai" => route::CHAT,
        "responses" => route::RESPONSES,
        "gemini" => route::GEMINI_BETA,
        "bedrock" => route::BEDROCK,
        "cohere" => route::COHERE,
        other => panic!("no route for {other}"),
    };
    let flight = Flight::open_flags(
        &port(CANONICAL),
        route,
        "POST",
        path,
        if dialect == "anthropic" {
            ANTHROPIC_HEAD
        } else {
            JSON
        },
        &serde_json::to_vec(&body).expect("body serializes"),
        RQ_PROJECT,
    );
    let captured = flight.told.clone();
    let _ = flight.end();
    captured.conversation.as_ref()?;
    Some(captured)
}

/// [`shown`], when the request must reach the hooks.
fn seen(dialect: &str, v: Value) -> CapturedReq {
    shown(dialect, v).unwrap_or_else(|| panic!("the hook was shown the {dialect} request"))
}

fn prompt(c: &CapturedReq) -> (Option<String>, Vec<(String, String)>) {
    let conversation = c
        .conversation
        .as_ref()
        .expect("RQ_PROJECT emits a conversation");
    (
        conversation
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_owned),
        conversation["messages"]
            .as_array()
            .expect("projected messages")
            .iter()
            .map(|turn| {
                (
                    turn["role"].as_str().expect("role").to_owned(),
                    turn["content"].as_str().expect("text").to_owned(),
                )
            })
            .collect(),
    )
}

fn turns(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(r, t)| (r.to_string(), t.to_string()))
        .collect()
}

#[test]
fn prompt_projection_flattens_string_and_block_content() {
    let c = seen(
        "anthropic",
        json!({
            "system": "be brief",
            "messages": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "part one"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                    {"type": "text", "text": "part two"}
                ]}
            ]
        }),
    );
    let (system, messages) = prompt(&c);
    assert_eq!(system.as_deref(), Some("be brief"));
    assert_eq!(
        messages,
        turns(&[("user", "hello"), ("assistant", "part one\npart two")])
    );
}

#[test]
fn prompt_projection_system_blocks_and_absent() {
    let c = seen(
        "anthropic",
        json!({
            "system": [{"type": "text", "text": "sys a"}, {"type": "text", "text": "sys b"}],
            "messages": [{"role": "user", "content": "hi"}]
        }),
    );
    assert_eq!(prompt(&c).0.as_deref(), Some("sys a\nsys b"));

    let c = seen(
        "anthropic",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
    );
    assert_eq!(prompt(&c).0, None);
}

#[test]
fn prompt_projection_keeps_empty_entries_aligned() {
    let c = seen(
        "anthropic",
        json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
                ]},
                {"role": "assistant", "content": "second turn"}
            ]
        }),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages.len(), 2, "media-only entries must not vanish");
    assert_eq!(messages[0].0, "user");
    assert_eq!(messages[0].1, "", "media-only turn reads as empty text");
    assert_eq!(
        messages[1],
        ("assistant".to_string(), "second turn".to_string())
    );
    assert_eq!(c.message_count, 2);
}

#[test]
fn system_text_chars_counts_block_arrays() {
    let c = seen(
        "anthropic",
        json!({
            "system": [{"type": "text", "text": "abcde"}, {"type": "text", "text": "fgh"}],
            "messages": [{"role": "user", "content": ""}]
        }),
    );
    assert_eq!(c.total_chars, 8);
    assert_eq!(prompt(&c).0.as_deref(), Some("abcde\nfgh"));

    let c = seen(
        "anthropic",
        json!({"system": "plain", "messages": [{"role": "user", "content": ""}]}),
    );
    assert_eq!(c.total_chars, 5);
}

#[test]
fn prompt_projection_reads_gemini_contents() {
    let c = seen(
        "gemini",
        json!({
            "systemInstruction": {"parts": [{"text": "be brief"}]},
            "contents": [
                {"role": "user", "parts": [{"text": "hello"}]},
                {"role": "model", "parts": [
                    {"text": "part one"},
                    {"inlineData": {"mimeType": "image/png", "data": "AAAA"}},
                    {"text": "part two"}
                ]}
            ]
        }),
    );
    let (system, messages) = prompt(&c);
    assert_eq!(system.as_deref(), Some("be brief"));
    assert_eq!(
        messages,
        turns(&[("user", "hello"), ("assistant", "part one\npart two")])
    );
    assert_eq!(c.message_count, 2);
    assert_eq!(c.total_chars, 8 + 5 + 16);
}

#[test]
fn prompt_projection_reads_responses_input() {
    let c = seen(
        "responses",
        json!({
            "instructions": "be brief",
            "input": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": [{"type": "output_text", "text": "hi there"}]}
            ]
        }),
    );
    let (system, messages) = prompt(&c);
    assert_eq!(system.as_deref(), Some("be brief"));
    assert_eq!(
        messages,
        turns(&[("user", "hello"), ("assistant", "hi there")])
    );
    assert_eq!(c.message_count, 2);

    let c = seen("responses", json!({"input": "just a question"}));
    assert_eq!(prompt(&c).1, turns(&[("user", "just a question")]));
    assert_eq!(c.message_count, 1);
    assert_eq!(c.total_chars, 15);

    let c = seen(
        "responses",
        json!({
            "input": [
                {"type": "input_text", "text": "hello"},
                {"type": "output_text", "text": "hi back"}
            ]
        }),
    );
    assert_eq!(
        prompt(&c).1,
        turns(&[("user", "hello"), ("assistant", "hi back")]),
        "top-level input_text/output_text items must project with inferred roles, not blank"
    );
    assert_eq!(c.message_count, 2);
    assert_eq!(c.total_chars, 12);
}

#[test]
fn max_tokens_signal_is_dialect_aware_for_responses() {
    let c = seen(
        "responses",
        json!({"input": "hi", "max_output_tokens": 4096}),
    );
    assert_eq!(c.max_tokens, Some(4096));

    let c = seen(
        "responses",
        json!({"input": "hi", "max_tokens": 999, "max_output_tokens": 4096}),
    );
    assert_eq!(c.max_tokens, Some(4096));

    let c = seen(
        "anthropic",
        json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": 512}),
    );
    assert_eq!(c.max_tokens, Some(512));
    let c = seen(
        "gemini",
        json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}], "max_tokens": 512}),
    );
    assert_eq!(c.max_tokens, Some(512));

    let c = seen(
        "openai",
        json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": u64::MAX}),
    );
    assert_eq!(c.max_tokens, Some(u32::MAX));
}

#[test]
fn prompt_projection_reads_bedrock_messages() {
    let c = seen(
        "bedrock",
        json!({
            "system": [{"text": "sys"}],
            "messages": [
                {"role": "user", "content": [{"text": "hello"}, {"text": "again"}]}
            ]
        }),
    );
    let (system, messages) = prompt(&c);
    assert_eq!(system.as_deref(), Some("sys"));
    assert_eq!(messages[0].1, "hello\nagain");
    assert_eq!(c.message_count, 1);
    assert_eq!(c.total_chars, 3 + 10);
}

fn user_of(c: &CapturedReq) -> Option<String> {
    c.end_user.clone()
}

#[test]
fn body_end_user_reads_both_dialects() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let c = seen("openai", json!({"user": "alice", "messages": hi}));
    assert_eq!(user_of(&c).as_deref(), Some("alice"));
    let c = seen(
        "anthropic",
        json!({"metadata": {"user_id": "bob"}, "messages": hi}),
    );
    assert_eq!(user_of(&c).as_deref(), Some("bob"));
    let c = seen("anthropic", json!({"messages": hi}));
    assert_eq!(user_of(&c), None);
}

/// One assistant turn carrying `block`, in `dialect`'s own conversation shape.
fn assistant_turn(dialect: &str, block: Value) -> Value {
    match dialect {
        "responses" => json!({"input": [block]}),
        "gemini" => json!({"contents": [{"role": "model", "parts": [block]}]}),
        _ => json!({"messages": [{"role": "assistant", "content": [block]}]}),
    }
}

#[test]
fn prompt_projection_sees_anthropic_thinking_text() {
    let c = seen(
        "anthropic",
        assistant_turn(
            "anthropic",
            json!({"type": "thinking", "thinking": "SMUGGLED", "signature": "sig"}),
        ),
    );
    assert_eq!(prompt(&c).1, turns(&[("assistant", "SMUGGLED")]));
}

#[test]
fn prompt_projection_sees_bedrock_reasoning_text() {
    let c = seen(
        "bedrock",
        assistant_turn(
            "bedrock",
            json!({"reasoningContent": {"reasoningText": {"text": "SMUGGLED", "signature": "sig-xyz"}}}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages, turns(&[("assistant", "SMUGGLED")]));
    assert!(!messages[0].1.contains("sig-xyz"));
}

#[test]
fn prompt_projection_sees_responses_reasoning_summary_only() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "SMUGGLED"}]}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].1, "SMUGGLED");
}

#[test]
fn prompt_projection_marks_anthropic_redacted_thinking() {
    let c = seen(
        "anthropic",
        assistant_turn(
            "anthropic",
            json!({"type": "redacted_thinking", "data": "OPAQUE_CIPHERTEXT_BYTES"}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages, turns(&[("assistant", MARKER)]));
    assert!(!messages[0].1.contains("OPAQUE_CIPHERTEXT_BYTES"));
}

#[test]
fn prompt_projection_marks_bedrock_redacted_content() {
    let c = seen(
        "bedrock",
        assistant_turn(
            "bedrock",
            json!({"reasoningContent": {"redactedContent": "OPAQUE_CIPHERTEXT_BYTES"}}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages, turns(&[("assistant", MARKER)]));
    assert!(!messages[0].1.contains("OPAQUE_CIPHERTEXT_BYTES"));
}

#[test]
fn prompt_projection_marks_responses_encrypted_content_only_reasoning() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "encrypted_content": "OPAQUE_BLOB_XYZ"}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages, turns(&[("assistant", MARKER)]));
    assert!(!messages[0].1.contains("OPAQUE_BLOB_XYZ"));
}

#[test]
fn prompt_projection_and_total_chars_mark_responses_reasoning_with_empty_content_array() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "content": [], "encrypted_content": "OPAQUE_BLOB_XYZ"}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages, turns(&[("assistant", MARKER)]));
    assert!(!messages[0].1.contains("OPAQUE_BLOB_XYZ"));
    assert_eq!(
        c.total_chars,
        MARKER.chars().count(),
        "the size signal counts the marker's length, not silently 0"
    );
}

#[test]
fn block_text_responses_reasoning_rejects_malformed_encrypted_content() {
    for blob in [json!(""), json!(123)] {
        let c = seen(
            "responses",
            json!({"input": [
                {"type": "reasoning", "encrypted_content": blob},
                {"role": "user", "content": "q"}
            ]}),
        );
        assert!(
            prompt(&c).1.iter().all(|(_, t)| !t.contains(MARKER)),
            "{blob}: a malformed encrypted_content must not read as opaque content"
        );
    }
}

#[test]
fn prompt_projection_responses_reasoning_prefers_text_over_encrypted_content() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({
                "type": "reasoning",
                "content": [{"type": "reasoning_text", "text": "VISIBLE"}],
                "encrypted_content": "ENC_BLOB_123"
            }),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].1, "VISIBLE");
    assert!(!messages[0].1.contains(MARKER));
    assert!(!messages[0].1.contains("ENC_BLOB_123"));
}

#[test]
fn responses_single_part_reasoning_text_borrows() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "content": [{"type": "reasoning_text", "text": "one part"}]}),
        ),
    );
    assert_eq!(prompt(&c).1[0].1, "one part");
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "just a summary"}]}),
        ),
    );
    assert_eq!(prompt(&c).1[0].1, "just a summary");
}

#[test]
fn responses_multi_part_reasoning_text_concatenates() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({
                "type": "reasoning",
                "content": [
                    {"type": "reasoning_text", "text": "first "},
                    {"type": "reasoning_text", "text": "second "}
                ],
                "summary": [{"type": "summary_text", "text": "third"}]
            }),
        ),
    );
    assert_eq!(prompt(&c).1[0].1, "first second third");
}

#[test]
fn prompt_projection_attributes_responses_reasoning_to_assistant() {
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "content": [{"type": "reasoning_text", "text": "chain of thought"}]}),
        ),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].0, "assistant");
}

#[test]
fn prompt_projection_mixed_text_and_thinking_turn_joins_both() {
    let c = seen(
        "anthropic",
        json!({
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "text", "text": "visible answer"},
                    {"type": "thinking", "thinking": "SMUGGLED", "signature": "sig"}
                ]}
            ]
        }),
    );
    assert_eq!(prompt(&c).1[0].1, "visible answer\nSMUGGLED");
}

#[test]
fn prompt_projection_gemini_thought_part_still_projects() {
    let c = seen(
        "gemini",
        json!({
            "contents": [
                {"role": "model", "parts": [
                    {"text": "the answer", "thought": false},
                    {"text": "reasoning about it", "thought": true, "thoughtSignature": "sig"}
                ]}
            ]
        }),
    );
    assert_eq!(prompt(&c).1[0].1, "the answer\nreasoning about it");
}

#[test]
fn total_text_chars_counts_reasoning_text() {
    let c = seen(
        "anthropic",
        assistant_turn(
            "anthropic",
            json!({"type": "thinking", "thinking": "12345"}),
        ),
    );
    assert_eq!(c.total_chars, 5);
    let c = seen(
        "bedrock",
        assistant_turn(
            "bedrock",
            json!({"reasoningContent": {"reasoningText": {"text": "1234567"}}}),
        ),
    );
    assert_eq!(c.total_chars, 7);
    let c = seen(
        "responses",
        assistant_turn(
            "responses",
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "123"}]}),
        ),
    );
    assert_eq!(c.total_chars, 3);
}

#[test]
fn size_signal_and_projection_agree_on_reasoning() {
    let c = seen(
        "anthropic",
        json!({
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "text", "text": "visible"},
                    {"type": "thinking", "thinking": "hidden reasoning"}
                ]},
                {"role": "assistant", "content": [
                    {"type": "redacted_thinking", "data": "opaque"}
                ]}
            ]
        }),
    );
    let projected: usize = prompt(&c).1.iter().map(|(_, t)| t.chars().count()).sum();

    assert_eq!(projected, c.total_chars + 1);
}

#[test]
fn every_known_protocol_has_a_declared_reasoning_wire_shape() {
    let rows: Vec<(&str, Option<Value>, Option<&str>)> = vec![
        (
            "anthropic",
            Some(json!({"type": "thinking", "thinking": "W"})),
            Some("W"),
        ),
        (
            "anthropic",
            Some(json!({"type": "redacted_thinking", "data": "b64"})),
            None,
        ),
        (
            "bedrock",
            Some(json!({"reasoningContent": {"reasoningText": {"text": "W"}}})),
            Some("W"),
        ),
        (
            "bedrock",
            Some(json!({"reasoningContent": {"redactedContent": "b64"}})),
            None,
        ),
        (
            "responses",
            Some(json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "W"}]})),
            Some("W"),
        ),
        (
            "responses",
            Some(json!({"type": "reasoning", "encrypted_content": "OPAQUE_BLOB"})),
            None,
        ),
        // No dialect-specific reasoning shape: the generic text probe covers it.
        ("gemini", None, None),
        ("openai", None, None),
        ("cohere", None, None),
        // MIN-3 also declares the outbound InvokeModel envelope. It carries Anthropic's
        // body and reasoning shape, covered by the two Anthropic rows above.
        ("bedrock-invoke", None, None),
    ];
    let dialects: Vec<String> = port(CANONICAL)
        .protocols()
        .iter()
        .map(ToString::to_string)
        .collect();
    let dialects: Vec<&str> = dialects.iter().map(String::as_str).collect();
    for d in &dialects {
        assert!(
            rows.iter().any(|(p, _, _)| p == d),
            "dialect '{d}' has no row in this witness table — declare its reasoning wire shape"
        );
    }
    assert_eq!(
        rows.iter()
            .map(|(p, _, _)| *p)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        dialects.len(),
        "witness table covers a different dialect set than the plane's"
    );
    for (dialect, sample, text) in rows {
        let Some(sample) = sample else { continue };
        let c = seen(dialect, assistant_turn(dialect, sample));
        let shown = prompt(&c).1;
        let turn = &shown.last().expect("the reasoning turn is shown").1;
        match text {
            Some(needle) => assert!(turn.contains(needle), "{dialect}: {turn:?}"),
            None => assert_eq!(turn, MARKER, "{dialect}"),
        }
    }
}

#[test]
fn apply_rewrite_to_body_echoes_redacted_marker_as_visible_text() {
    let body = json!({
        "model": "m0",
        "max_tokens": 16,
        "messages": [
            {"role": "assistant", "content": [
                {"type": "redacted_thinking", "data": "OPAQUE_CIPHERTEXT_BYTES"}
            ]}
        ]
    });
    let c = seen("anthropic", body.clone());
    assert_eq!(prompt(&c).1[0].1, MARKER);

    let mut flight = Flight::open_flags(
        &port(CANONICAL),
        route::MESSAGES,
        "POST",
        "/v1/messages",
        ANTHROPIC_HEAD,
        &serde_json::to_vec(&body).expect("body JSON"),
        RQ_PROJECT,
    );
    flight.rewrite(
        &serde_json::to_vec(&json!({"messages": [{"role": "assistant", "content": MARKER}]}))
            .expect("rewrite JSON"),
    );
    let attempt = flight.upstream(0, "anthropic", "m0", "m0", "{}");
    let sent: Value = serde_json::from_slice(
        attempt
            .up_body
            .as_ref()
            .expect("the rewritten request was dispatched"),
    )
    .expect("the far end's body is JSON");
    let _ = flight.end();
    let msgs = sent["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["content"].as_str(), Some(MARKER));
    assert!(!sent.to_string().contains("OPAQUE_CIPHERTEXT_BYTES"));
}

/// LEGACY `crates/busbar-llm/src/engine/tests/hook_opt_in_projection_tests.rs::max_tokens_signal_is_dialect_aware_for_responses`
#[test]
fn max_tokens_signal_reads_the_bedrock_inference_config() {
    let c = seen(
        "bedrock",
        json!({
            "inferenceConfig": {"maxTokens": 128},
            "messages": [{"role": "user", "content": [{"text": "hello"}]}]
        }),
    );
    assert_eq!(c.max_tokens, Some(128));
}

/// LEGACY `crates/busbar-llm/src/engine/tests/hook_opt_in_projection_tests.rs::responses_reasoning_reader_rejects_malformed_encrypted_content`
#[test]
fn responses_reasoning_reader_rejects_malformed_encrypted_content() {
    let c = seen(
        "responses",
        json!({"input": [{"type": "reasoning", "encrypted_content": ""}]}),
    );
    let (_, messages) = prompt(&c);
    assert!(
        messages.iter().all(|(_, text)| text.is_empty()),
        "an item carrying neither text nor a usable blob contributes no content: {messages:?}"
    );
}

/// LEGACY `crates/busbar-llm/src/engine/tests/hook_opt_in_projection_tests.rs::size_signal_and_projection_agree_on_tool_role_content`
#[test]
fn size_signal_and_projection_agree_on_tool_role_content() {
    let c = seen(
        "openai",
        json!({
            "messages": [
                {"role": "user", "content": "run it"},
                {"role": "assistant", "content": null,
                 "tool_calls": [{"id": "c1", "type": "function",
                                 "function": {"name": "f", "arguments": "{\"q\":\"x\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "TOOL RESULT PAYLOAD"}
            ]
        }),
    );
    let (_, messages) = prompt(&c);
    assert_eq!(messages.len(), 3, "no turn is dropped");
    assert_eq!(
        messages[2],
        ("tool".to_string(), "TOOL RESULT PAYLOAD".to_string())
    );
    assert!(
        messages[1].1.contains("\"q\""),
        "the tool call's ARGUMENTS are projected: {:?}",
        messages[1].1
    );
    let projected: usize = messages.iter().map(|(_, t)| t.chars().count()).sum();
    assert_eq!(
        projected, c.total_chars,
        "SIZE signal and CONTENT projection must agree on a tool-role turn"
    );

    let c = seen(
        "openai",
        json!({
            "messages": [{"role": "tool", "tool_call_id": "c1",
                          "content": [{"type": "text", "text": "TOOL RESULT PAYLOAD"}]}]
        }),
    );
    assert_eq!(prompt(&c).1[0].1, "TOOL RESULT PAYLOAD");
    assert_eq!(c.total_chars, 19);
}

/// LEGACY `crates/busbar-llm/src/engine/tests/hook_opt_in_projection_tests.rs::hook_content_uncapped_by_default_and_omits_whole_when_opted_in`,
/// its plane half. The projection is UNLIMITED: a 200,000-character turn reaches the hook in full,
/// byte for byte, and the size signal reports the same real total. The opt-in half (an operator cap
/// that omitted over-cap content whole) has no 1.6.0 surface: core refuses `limits.hook_content_max_bytes`
/// as an unknown key, so no deployment can narrow the projection, and any cut here is a fail-open
/// regression of the grant.
#[test]
fn hook_content_is_uncapped_and_its_size_signal_is_the_real_total() {
    let big = "x".repeat(200_000);
    for dialect in ["openai", "anthropic"] {
        let c = seen(
            dialect,
            json!({"messages": [{"role": "user", "content": big}]}),
        );
        let (system, messages) = prompt(&c);
        assert_eq!(system, None, "{dialect}: no system was sent");
        assert_eq!(
            messages.len(),
            1,
            "{dialect}: the body is projected in FULL, never omitted"
        );
        assert_eq!(messages[0].0, "user");
        assert_eq!(
            messages[0].1.chars().count(),
            200_000,
            "{dialect}: content sent uncapped"
        );
        assert!(
            messages[0].1 == big,
            "{dialect}: the projected content is the caller's exact text"
        );
        assert_eq!(
            c.total_chars, 200_000,
            "{dialect}: the size signal reports the real total"
        );
        assert_eq!(c.message_count, 1, "{dialect}: one wire turn");
    }
}

// Kernel grant delivery and access-amendment assertions require a real kernel session: core runs
// the hooks (busbar-kernel plane_driver/port_hooks), so they are proven there, not on this port.

/// LEGACY `crates/busbar-llm/src/engine/tests/lazy_body_tests.rs::ensure_ir_reads_the_body_through_the_ingress_reader`
#[test]
fn ensure_ir_reads_the_body_through_the_ingress_reader() {
    let c = seen(
        "openai",
        json!({"messages": [
            {"role": "system", "content": "be terse"},
            {"role": "user", "content": "hi"}
        ]}),
    );
    let (system, messages) = prompt(&c);
    assert_eq!(c.message_count, 2, "the system turn counts as a wire turn");
    assert_eq!(
        system, None,
        "an in-band system turn is a turn, not the system field"
    );
    assert_eq!(messages, turns(&[("system", "be terse"), ("user", "hi")]));
    assert_eq!(c.total_chars, "be terse".len() + "hi".len());
}
