// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OUTPUT-GATE (pm/OUTPUT-GATE-DESIGN.md sections 2.4, 3, 5): what a unit an output gate screens ANSWERED,
//! as the models plane states it (OUTPUT, of D_OUTPUT_CONTENT_TYPE), through the production reply seam.
//!
//! The document is built from the answer's IR (assistant text, refusal text, tool call names and
//! arguments), never from dialect bytes: on a same-dialect relay and across dialects alike. A unit no output
//! gate screens keeps nothing.

use crate::common::tree::{self, json, JsonValueTrait as _, Value};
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
        path: String::new(),
        query: None,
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
    (caller, reply.take_output().map(|entry| entry.bytes))
}

/// One entry of the OUTPUT JSON text sequence (RFC 7464): RS, the JSON object, LF.
fn entry(json: &[u8]) -> Vec<u8> {
    let mut entry = vec![0x1E];
    entry.extend_from_slice(json);
    entry.push(b'\n');
    entry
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
    assert_eq!(output, Some(entry(TOOL_CALL_DOCUMENT)));
    // The ungated relay preserves the upstream bytes. The gated writer delivers the same
    // assistant content and tool arguments it projected for the gate.
    let (unscreened, _) = answer("openai", "openai", &openai_answer(), false);
    assert_eq!(unscreened, tree::bytes(&openai_answer()));
    let (_, delivered) = answer("openai", "openai", &tree::read(caller), true);
    assert_eq!(delivered, Some(entry(TOOL_CALL_DOCUMENT)));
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
    assert_eq!(output, Some(entry(TOOL_CALL_DOCUMENT)));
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
        output,
        Some(entry(
            br#"{"refusal":"I cannot help with that","text":"","tool_calls":[]}"#
        ))
    );
}

/// ZERO COST (design section 5): a unit no output gate screens builds and keeps no document.
#[test]
fn an_unscreened_unit_keeps_no_output() {
    let (_, output) = answer("openai", "openai", &openai_answer(), false);
    assert_eq!(output, None);
}

/// The caller's bytes of a streamed answer of `egress` to a streaming caller of `ingress`, fed one far-end
/// frame per piece, and the OUTPUT the plane states with each piece (one per piece that carries client
/// records or the END, as `write_piece` writes it: `None` there is a piece that states no OUTPUT).
fn streamed(
    ingress: &'static str,
    egress: &'static str,
    frames: &[&str],
    screened: bool,
) -> (Vec<u8>, Vec<Option<Vec<u8>>>) {
    let (arrived, lane) = (arrived(ingress), lane(egress));
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane: &lane,
        intent: StreamIntent {
            wants_stream: true,
            client_include_usage: true,
        },
        caller_owned: false,
        translate_cap: 1024 * 1024,
    };
    let mut reply = Reply::new(
        &SevensHost,
        &ctx,
        200,
        &[(b"content-type", b"text/event-stream")],
    );
    if screened {
        reply.keep_output();
    }
    let (mut caller, mut stated) = (Vec::new(), Vec::new());
    let pieces = frames.iter().map(|f| (f.as_bytes(), false));
    for (bytes, last) in pieces.chain([(&b""[..], true)]) {
        let piece = reply.feed(&SevensHost, &ctx, bytes, last, At::default());
        assert_eq!(piece.done, last, "the stream ends with its last piece only");
        if !piece.bytes.is_empty() || piece.done {
            caller.extend_from_slice(&piece.bytes);
            stated.push(reply.take_output().map(|entry| entry.bytes));
        }
    }
    (caller, stated)
}

/// The facts a window of OUTPUT entries states, read as core reads a window (their concatenation, one JSON
/// text sequence): the text, the refusal text, and each tool call delta (name, argument text).
fn window_facts(stated: &[Option<Vec<u8>>]) -> (String, String, Vec<(String, String)>) {
    let window: Vec<u8> = stated.iter().flatten().flatten().copied().collect();
    let (mut text, mut refusal, mut calls) = (String::new(), String::new(), Vec::new());
    let mut entries = window.split(|b| *b == 0x1E);
    assert_eq!(entries.next(), Some(&[][..]), "the sequence opens with RS");
    for e in entries {
        let json = e.strip_suffix(b"\n").expect("every entry ends with LF");
        let doc = tree::read(json);
        let str_at = |path: &str| {
            tree::at(&doc, path)
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        };
        text.push_str(&str_at("/text").expect("text"));
        refusal.push_str(&str_at("/refusal").expect("refusal"));
        for i in 0.. {
            let Some(name) = str_at(&format!("/tool_calls/{i}/name")) else {
                break;
            };
            let arguments = str_at(&format!("/tool_calls/{i}/arguments")).expect("arguments");
            calls.push((name, arguments));
        }
    }
    (text, refusal, calls)
}

/// The facts the stream answered: "the answer is 42", and one call of `lookup` with `{"q":"secret"}`,
/// its name stated with each of its argument deltas.
fn assert_tool_call_facts(stated: &[Option<Vec<u8>>]) {
    assert!(
        stated.iter().all(Option::is_some),
        "every piece that carries client records or the END states OUTPUT: {stated:?}"
    );
    let (text, refusal, calls) = window_facts(stated);
    assert_eq!(text, "the answer is 42");
    assert_eq!(refusal, "");
    assert!(!calls.is_empty(), "the tool call is stated");
    assert!(calls.iter().all(|(name, _)| name == "lookup"), "{calls:?}");
    let arguments: String = calls.iter().map(|(_, a)| a.as_str()).collect();
    assert_eq!(arguments, r#"{"q":"secret"}"#);
}

const OPENAI_FRAMES: &[&str] = &[
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"the answer\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" is 42\"},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"q\\\":\"}}]},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"secret\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
    "data: [DONE]\n\n",
];

/// SAME-DIALECT SSE (design section 3, streamed text): the plane relays the far end's frames and still
/// states, with each piece, the facts those frames carried, read from the IR: concatenated, the window
/// states the text and the tool call (name, argument text). The ungated relay preserves its frames.
#[test]
fn a_same_dialect_stream_states_its_output_delta_with_each_piece() {
    let (caller, stated) = streamed("openai", "openai", OPENAI_FRAMES, true);
    assert_tool_call_facts(&stated);
    let (unscreened, none) = streamed("openai", "openai", OPENAI_FRAMES, false);
    assert_eq!(
        std::str::from_utf8(&unscreened).unwrap(),
        OPENAI_FRAMES.concat()
    );
    let mut text = String::new();
    let mut arguments = String::new();
    let mut names = Vec::new();
    for data in std::str::from_utf8(&caller)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
    {
        if data == "[DONE]" {
            continue;
        }
        let doc = tree::read(data);
        if let Some(fragment) = tree::at(&doc, "/choices/0/delta/content").and_then(|v| v.as_str())
        {
            text.push_str(fragment);
        }
        if let Some(function) = tree::at(&doc, "/choices/0/delta/tool_calls/0/function") {
            if let Some(name) = tree::at(function, "/name").and_then(|v| v.as_str()) {
                names.push(name.to_owned());
            }
            if let Some(fragment) = tree::at(function, "/arguments").and_then(|v| v.as_str()) {
                arguments.push_str(fragment);
            }
        }
    }
    assert_eq!(text, "the answer is 42");
    assert_eq!(names, ["lookup"]);
    assert_eq!(arguments, r#"{"q":"secret"}"#);
    assert!(
        none.iter().all(Option::is_none),
        "an unscreened stream keeps nothing"
    );
}

/// ACROSS DIALECTS: an Anthropic stream relayed to an OpenAI caller states the same facts.
#[test]
fn a_translated_stream_states_its_output_delta_with_each_piece() {
    let frames = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"the answer\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" is 42\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"lookup\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"secret\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ];
    let (caller, stated) = streamed("openai", "anthropic", &frames, true);
    assert_tool_call_facts(&stated);
    let (unscreened, none) = streamed("openai", "anthropic", &frames, false);
    assert_eq!(caller, unscreened);
    assert!(
        none.iter().all(Option::is_none),
        "an unscreened stream keeps nothing"
    );
}

#[test]
fn thinking_text_reaches_the_output_gate() {
    let far = json!({"id":"msg_1","type":"message","role":"assistant","model":"m",
        "content":[{"type":"thinking","thinking":"screen this reasoning","signature":"sig"}],
        "stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}});
    let (_, output) = answer("anthropic", "anthropic", &far, true);
    let bytes = output.expect("plaintext reasoning is screenable");
    let doc = tree::read(&bytes[1..bytes.len() - 1]);
    assert_eq!(
        tree::at(&doc, "/thinking").and_then(|v| v.as_str()),
        Some("screen this reasoning")
    );
}

#[test]
fn an_image_is_never_an_empty_screened_document() {
    let far = json!({"id":"msg_1","type":"message","role":"assistant","model":"m",
        "content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGVsbG8="}}],
        "stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}});
    let (_, output) = answer("anthropic", "anthropic", &far, true);
    assert_eq!(output, None, "unscreenable media must state unread output");
}

#[test]
fn an_unmodelled_same_dialect_frame_is_unread() {
    let (_, output) = streamed("anthropic", "anthropic", &[
        "event: future_content\ndata: {\"type\":\"future_content\",\"secret\":\"not in the IR\"}\n\n"
    ], true);
    assert_eq!(
        output,
        vec![None],
        "unknown content must state unread output"
    );
}
