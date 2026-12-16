// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-dialect request input-hardening matrix: present-but-wrong-typed top-level containers,
//! message contents, tool-call ids, tools arrays, and stateful knobs reject with `ClientError` +
//! `SIGNAL_IR_PARSE`, while absent/empty/valid shapes remain lenient across all six dialects.

use crate::codec::framework::SIGNAL_IR_PARSE;
use crate::codec::ir::{IrBlock, IrRequest};
use crate::codec::proto_codec::protocol_for;
use crate::codec::protocol::IrError;
use busbar_plugin_sdk::upstream::StatusClass;
use serde_json::{json, Value};

fn read(dialect: &str, body: &Value) -> Result<IrRequest, IrError> {
    protocol_for(dialect).unwrap().reader().read_request(body)
}

fn assert_ir_parse_reject(dialect: &str, body: &Value, ctx: &str) {
    let err = read(dialect, body).expect_err(ctx);
    assert_eq!(
        err.class,
        StatusClass::ClientError,
        "{dialect}: {ctx}: must be a client 400"
    );
    assert_eq!(
        err.provider_signal.as_deref(),
        Some(SIGNAL_IR_PARSE),
        "{dialect}: {ctx}: must carry the ir_parse signal"
    );
}

#[test]
fn wrong_typed_request_fields_reject_with_ir_parse_across_all_dialects() {
    let cases = [
        (
            "anthropic",
            "present non-array messages",
            vec![
                json!({"model": "x", "max_tokens": 16, "messages": "nope"}),
                json!({"model": "x", "max_tokens": 16, "messages": 7}),
                json!({"model": "x", "max_tokens": 16, "messages": {"a": 1}}),
            ],
        ),
        (
            "anthropic",
            "present wrong-typed per-message content",
            vec![
                json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user", "content": 5}]}),
                json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user", "content": {"a": 1}}]}),
                json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user", "content": true}]}),
            ],
        ),
        (
            "anthropic",
            "tool_use with no usable id",
            vec![
                json!({"model": "x", "max_tokens": 16, "messages": [{"role": "assistant", "content": [{"type": "tool_use", "name": "f", "input": {}}]}]}),
                json!({"model": "x", "max_tokens": 16, "messages": [{"role": "assistant", "content": [{"type": "tool_use", "id": "", "name": "f", "input": {}}]}]}),
            ],
        ),
        (
            "anthropic",
            "present wrong-typed tools",
            vec![
                json!({"model": "x", "max_tokens": 16, "messages": [], "tools": {"a": 1}}),
                json!({"model": "x", "max_tokens": 16, "messages": [], "tools": "nope"}),
                json!({"model": "x", "max_tokens": 16, "messages": [], "tools": 7}),
            ],
        ),
        (
            "bedrock",
            "present non-array messages",
            vec![
                json!({"messages": "nope"}),
                json!({"messages": 7}),
                json!({"messages": {"a": 1}}),
            ],
        ),
        (
            "bedrock",
            "present non-array content",
            vec![
                json!({"messages": [{"role": "user", "content": "hi"}]}),
                json!({"messages": [{"role": "user", "content": 5}]}),
                json!({"messages": [{"role": "user", "content": {"text": "hi"}}]}),
            ],
        ),
        (
            "bedrock",
            "toolUse with no usable toolUseId",
            vec![
                json!({"messages": [{"role": "assistant", "content": [{"toolUse": {"name": "f", "input": {}}}]}]}),
                json!({"messages": [{"role": "assistant", "content": [{"toolUse": {"toolUseId": "", "name": "f", "input": {}}}]}]}),
            ],
        ),
        (
            "cohere",
            "present non-array messages",
            vec![
                json!({"model": "x", "messages": "nope"}),
                json!({"model": "x", "messages": 7}),
                json!({"model": "x", "messages": {"a": 1}}),
            ],
        ),
        (
            "cohere",
            "present wrong-typed per-message content",
            vec![
                json!({"model": "x", "messages": [{"role": "user", "content": 5}]}),
                json!({"model": "x", "messages": [{"role": "user", "content": {"a": 1}}]}),
                json!({"model": "x", "messages": [{"role": "user", "content": true}]}),
            ],
        ),
        (
            "cohere",
            "tool_call with no usable id",
            vec![
                json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
                json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"id": "", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
            ],
        ),
        (
            "gemini",
            "present non-array contents",
            vec![
                json!({"contents": "nope"}),
                json!({"contents": 7}),
                json!({"contents": {"a": 1}}),
            ],
        ),
        (
            "gemini",
            "present non-array parts",
            vec![
                json!({"contents": [{"role": "user", "parts": "hi"}]}),
                json!({"contents": [{"role": "user", "parts": 5}]}),
                json!({"contents": [{"role": "user", "parts": {"text": "hi"}}]}),
            ],
        ),
        (
            "openai",
            "present non-array messages",
            vec![
                json!({"model": "x", "messages": "not-an-array"}),
                json!({"model": "x", "messages": 42}),
                json!({"model": "x", "messages": {"a": 1}}),
            ],
        ),
        (
            "openai",
            "present wrong-typed per-message content",
            vec![
                json!({"model": "x", "messages": [{"role": "user", "content": 5}]}),
                json!({"model": "x", "messages": [{"role": "user", "content": {"a": 1}}]}),
                json!({"model": "x", "messages": [{"role": "user", "content": true}]}),
            ],
        ),
        (
            "openai",
            "tool_call with no usable id",
            vec![
                json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
                json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"id": "", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
            ],
        ),
        (
            "openai",
            "present wrong-typed tools",
            vec![
                json!({"model": "x", "messages": [], "tools": {"a": 1}}),
                json!({"model": "x", "messages": [], "tools": "nope"}),
                json!({"model": "x", "messages": [], "tools": 7}),
            ],
        ),
        (
            "responses",
            "present non-string/non-array input",
            vec![
                json!({"model": "x", "input": 42}),
                json!({"model": "x", "input": {"a": 1}}),
                json!({"model": "x", "input": true}),
            ],
        ),
        (
            "responses",
            "present wrong-typed message content",
            vec![
                json!({"model": "x", "input": [{"type": "message", "role": "user", "content": 5}]}),
                json!({"model": "x", "input": [{"type": "message", "role": "user", "content": {"a": 1}}]}),
                json!({"model": "x", "input": [{"role": "user", "content": 9}]}),
            ],
        ),
        (
            "responses",
            "function_call with no usable call_id",
            vec![
                json!({"model": "x", "input": [{"type": "function_call", "name": "f", "arguments": "{}"}]}),
                json!({"model": "x", "input": [{"type": "function_call", "call_id": "", "name": "f", "arguments": "{}"}]}),
            ],
        ),
        (
            "responses",
            "present wrong-typed tools",
            vec![
                json!({"model": "x", "input": "hi", "tools": {"a": 1}}),
                json!({"model": "x", "input": "hi", "tools": "nope"}),
                json!({"model": "x", "input": "hi", "tools": 7}),
            ],
        ),
        (
            "responses",
            "present non-string previous_response_id",
            vec![
                json!({"model": "x", "input": "hi", "previous_response_id": 5}),
                json!({"model": "x", "input": "hi", "previous_response_id": true}),
                json!({"model": "x", "input": "hi", "previous_response_id": {"id": "resp_1"}}),
                json!({"model": "x", "input": "hi", "previous_response_id": ["resp_1"]}),
            ],
        ),
        (
            "responses",
            "present non-bool store",
            vec![
                json!({"model": "x", "input": "hi", "store": "yes"}),
                json!({"model": "x", "input": "hi", "store": 1}),
                json!({"model": "x", "input": "hi", "store": {"enabled": true}}),
            ],
        ),
    ];

    for (dialect, ctx, bodies) in &cases {
        for bad in bodies {
            assert_ir_parse_reject(dialect, bad, ctx);
        }
    }
}

#[test]
fn lenient_absent_empty_and_valid_request_shapes_parse_across_all_dialects() {
    let empty_msg_cases = [
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": []}),
        ),
        ("bedrock", json!({"messages": []})),
        ("cohere", json!({"model": "x", "messages": []})),
        ("gemini", json!({"contents": []})),
        ("openai", json!({"model": "x", "messages": []})),
    ];
    for (dialect, body) in empty_msg_cases {
        let ir = read(dialect, &body).unwrap_or_else(|e| panic!("{dialect}: empty msgs: {e:?}"));
        assert!(ir.messages.is_empty(), "{dialect}");
    }

    let ok_cases = [
        ("anthropic", json!({"model": "x", "max_tokens": 16})),
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]}),
        ),
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": [{"role": "user"}]}),
        ),
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": [], "tools": []}),
        ),
        ("bedrock", json!({})),
        (
            "bedrock",
            json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}]}),
        ),
        ("bedrock", json!({"messages": [{"role": "user"}]})),
        (
            "cohere",
            json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "cohere",
            json!({"model": "x", "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]}),
        ),
        ("gemini", json!({})),
        (
            "gemini",
            json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
        ),
        ("gemini", json!({"contents": [{"role": "user"}]})),
        ("openai", json!({"model": "x"})),
        (
            "openai",
            json!({"model": "x", "messages": [], "future_key": {"x": 1}}),
        ),
        (
            "openai",
            json!({"model": "x", "messages": [{"role": "user", "content": "hi"}]}),
        ),
        (
            "openai",
            json!({"model": "x", "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]}),
        ),
        (
            "openai",
            json!({"model": "x", "messages": [{"role": "assistant", "content": Value::Null, "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
        ),
        ("openai", json!({"model": "x", "messages": [], "tools": []})),
        ("responses", json!({"model": "x", "input": "hi"})),
        ("responses", json!({"model": "x", "input": []})),
        (
            "responses",
            json!({"model": "x", "instructions": "be nice", "input": Value::Null}),
        ),
        (
            "responses",
            json!({"model": "x", "input": [{"type": "message", "role": "user", "content": "hi"}]}),
        ),
        (
            "responses",
            json!({"model": "x", "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
        ),
        (
            "responses",
            json!({"model": "x", "input": "hi", "tools": []}),
        ),
        (
            "responses",
            json!({"model": "x", "input": "hi", "previous_response_id": Value::Null, "store": Value::Null}),
        ),
        (
            "responses",
            json!({"model": "x", "input": "hi", "previous_response_id": "resp_abc123", "store": false}),
        ),
    ];
    for (dialect, body) in ok_cases {
        read(dialect, &body).unwrap_or_else(|e| panic!("{dialect}: {body}: {e:?}"));
    }
}

#[test]
fn valid_tool_use_ids_are_carried_verbatim_or_synthesized_for_gemini() {
    let exact_cases = [
        (
            "anthropic",
            json!({"model": "x", "max_tokens": 16, "messages": [{"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "f", "input": {}}]}]}),
            "toolu_1",
        ),
        (
            "bedrock",
            json!({"messages": [{"role": "assistant", "content": [{"toolUse": {"toolUseId": "tu_1", "name": "f", "input": {}}}]}]}),
            "tu_1",
        ),
        (
            "cohere",
            json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"id": "call_abc", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
            "call_abc",
        ),
        (
            "openai",
            json!({"model": "x", "messages": [{"role": "assistant", "tool_calls": [{"id": "call_abc", "type": "function", "function": {"name": "f", "arguments": "{}"}}]}]}),
            "call_abc",
        ),
        (
            "responses",
            json!({"model": "x", "input": [{"type": "function_call", "call_id": "call_abc", "name": "f", "arguments": "{}"}]}),
            "call_abc",
        ),
    ];
    for (dialect, body, want_id) in exact_cases {
        let ir = read(dialect, &body).unwrap_or_else(|e| panic!("{dialect}: {e:?}"));
        let has_id = ir
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .any(|b| matches!(b, IrBlock::ToolUse { id, .. } if id == want_id));
        assert!(has_id, "{dialect}: expected ToolUse id {want_id}");
    }

    let gemini_ir = read(
        "gemini",
        &json!({"contents": [{"role": "model", "parts": [{"functionCall": {"name": "get_weather", "args": {"city": "Paris"}}}]}]}),
    )
    .expect("a Gemini functionCall (no wire id) must still parse");
    let non_empty_id = gemini_ir
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .any(|b| matches!(b, IrBlock::ToolUse { id, .. } if !id.is_empty()));
    assert!(
        non_empty_id,
        "the synthesized tool_use id must be non-empty"
    );
}
