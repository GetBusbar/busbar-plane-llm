// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OUTPUT-GATE (pm/OUTPUT-GATE-DESIGN.md sections 2.4, 3, 5): what a unit an output gate screens ANSWERED,
//! as the models plane states it (OUTPUT, of D_OUTPUT_CONTENT_TYPE), through the production reply seam.
//!
//! The document is built from the answer's IR (assistant text, refusal text, tool call names and
//! arguments), never from dialect bytes: on a same-dialect relay and across dialects alike. A unit no output
//! gate screens keeps nothing, and its caller's bytes are the same either way.

use crate::common::tree::{self, json, Value};
use crate::common::SevensHost;
use crate::exchange::arrive::Arrived;
use crate::exchange::attempt::StreamIntent;
use crate::exchange::reply::{At, Reply, ReplyCtx};
use crate::exchange::shaping::Lane;
use crate::sdk::operation::OpVerb;

fn arrived(dialect: &'static str) -> Arrived {
    let request = json!({"model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}]});
    Arrived {
        dialect,
        operation: OpVerb::CHAT,
        model: "m".to_string(),
        content_type: "application/json".into(),
        body: tree::bytes(&request).into(),
        parsed: Some(tree::shared(&request)),
        dom: Default::default(),
        path: String::new(),
        query: None,
        adhoc_provider: None,
        path_model: None,
    }
}

fn lane(dialect: &'static str) -> Lane {
    Lane {
        model: "m".to_string(),
        provider: "provider".into(),
        dialect,
        path: None,
        path_base: None,
        options: Vec::new(),
        upstream_model: None,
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

/// The caller's bytes and the OUTPUT document of `far`, a whole answer of `egress` to a caller of
/// `ingress`; `screened` = core set RQ_OUTPUT on the unit.
fn answer(
    ingress: &'static str,
    egress: &'static str,
    far: &Value,
    screened: bool,
) -> (Vec<u8>, Option<Vec<u8>>) {
    let (arrived, lane) = (arrived(ingress), lane(egress));
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane: &lane,
        intent: StreamIntent {
            wants_stream: false,
            client_include_usage: false,
        },
        caller_owned: false,
        translate_cap: 1024 * 1024,
    };
    let mut reply = Reply::new(
        &SevensHost,
        &ctx,
        200,
        &[(b"content-type", b"application/json")],
    );
    if screened {
        reply.keep_output();
    }
    let body = tree::bytes(far);
    let piece = reply.feed(&SevensHost, &ctx, &body, true, At::default());
    assert!(piece.done, "a whole answer ends in one piece");
    let caller = piece.bytes.into_owned();
    (caller, reply.take_output())
}

/// The document of an answer with text and one tool call, in key order.
const TOOL_CALL_DOCUMENT: &[u8] =
    br#"{"refusal":"","text":"the answer is 42","tool_calls":[{"arguments":{"q":"secret"},"name":"lookup"}]}"#;

fn openai_answer() -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": "the answer is 42",
            "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "lookup", "arguments": "{\"q\":\"secret\"}"}}]}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
    })
}

/// SAME-DIALECT RELAY: the caller reads the far end's answer, and the output gate still reads it from the
/// IR: the assistant text, and each tool call's name and parsed arguments.
#[test]
fn a_same_dialect_answer_states_its_output_from_the_ir() {
    let (caller, output) = answer("openai", "openai", &openai_answer(), true);
    assert_eq!(output.as_deref(), Some(TOOL_CALL_DOCUMENT));
    // The caller's bytes do not depend on the gate (byte-identical path).
    let (unscreened, _) = answer("openai", "openai", &openai_answer(), false);
    assert_eq!(caller, unscreened);
}

/// ACROSS DIALECTS: an Anthropic far end answering an OpenAI caller states the same document.
#[test]
fn a_translated_answer_states_its_output_from_the_ir() {
    let far = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "stop_reason": "tool_use", "stop_sequence": null,
        "content": [
            {"type": "text", "text": "the answer is 42"},
            {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": "secret"}}
        ],
        "usage": {"input_tokens": 3, "output_tokens": 5}
    });
    let (_, output) = answer("openai", "anthropic", &far, true);
    assert_eq!(output.as_deref(), Some(TOOL_CALL_DOCUMENT));
}

/// The model's refusal is stated apart from its text, so a policy can tell the two apart.
#[test]
fn a_refusal_is_stated_as_refusal_text() {
    let far = json!({
        "id": "chatcmpl-2", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "finish_reason": "stop", "message": {
            "role": "assistant", "content": null, "refusal": "I cannot help with that"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 5, "total_tokens": 8}
    });
    let (_, output) = answer("openai", "openai", &far, true);
    assert_eq!(
        output.as_deref(),
        Some(&br#"{"refusal":"I cannot help with that","text":"","tool_calls":[]}"#[..])
    );
}

/// ZERO COST (design section 5): a unit no output gate screens builds and keeps no document.
#[test]
fn an_unscreened_unit_keeps_no_output() {
    let (_, output) = answer("openai", "openai", &openai_answer(), false);
    assert_eq!(output, None);
}
