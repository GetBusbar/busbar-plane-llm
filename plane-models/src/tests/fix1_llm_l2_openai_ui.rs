// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The OpenAI Chat, OpenAI Responses and UI message stream codecs: where a chunk ends a stream,
//! which choice it belongs to, how a replayed turn is grouped, what a stream is charged and billed
//! for, and what a request may cost to read.

use std::fmt::Write as _;
use std::mem::size_of;
use std::time::{Duration, Instant};

use busbar_plugin_sdk::upstream::StatusClass;
use serde_json::{json, Value};

use crate::codec::ir::{
    IrBlock, IrBlockMeta, IrCitation, IrDelta, IrFileLocation, IrRequest, IrResponse, IrRole,
    IrStopReason, IrStreamEvent, IrUsage, StreamDecodeState,
};
use crate::codec::proto_codec::{dom_count, protocol_for, DocBuf};
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::registry::{PROTO_ANTHROPIC, PROTO_OPENAI, PROTO_RESPONSES};
use crate::codec::test_host::HOST;
use crate::codec_diagnostics::{diagnostic_texts, warnings, with_default};

/// The caller dialect of the UI message stream.
const UI_MESSAGE_STREAM: &str = "ui-message-stream";

/// The events `dialect` reads from one stream frame.
fn read_frame(
    dialect: &str,
    event: &str,
    data: &Value,
    state: &mut StreamDecodeState,
) -> Vec<IrStreamEvent> {
    protocol_for(dialect)
        .expect("the dialect is registered")
        .reader()
        .read_response_events(HOST, event, data, state)
}

/// The events of these Chat chunks, read in order through one stream's state.
pub(crate) fn read_chat(chunks: &[Value]) -> Vec<IrStreamEvent> {
    let mut state = StreamDecodeState::default();
    chunks
        .iter()
        .flat_map(|chunk| read_frame(PROTO_OPENAI, "", chunk, &mut state))
        .collect()
}

/// The request `dialect` reads from `body`.
pub(crate) fn read_request(dialect: &str, body: &Value) -> IrRequest {
    protocol_for(dialect)
        .expect("the dialect is registered")
        .reader()
        .read_request(body)
        .expect("the request is readable")
}

/// A Responses request with these `input` items.
pub(crate) fn read_input(items: &Value) -> IrRequest {
    read_request(PROTO_RESPONSES, &json!({"model": "m", "input": items}))
}

/// One Chat chunk with this single choice.
pub(crate) fn chunk(index: u64, delta: &Value, finish_reason: &Value) -> Value {
    json!({
        "id": "chatcmpl-l2",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "m",
        "choices": [{"index": index, "delta": delta, "finish_reason": finish_reason}]
    })
}

/// The bytes the caller of `ingress` is sent for these far end SSE frames.
pub(crate) fn translate(
    ingress: &str,
    egress: &str,
    frames: &[String],
) -> (StreamTranslate, Vec<u8>) {
    let mut stream = StreamTranslate::new(ingress, egress).expect("a crossing");
    let mut wire = Vec::new();
    for frame in frames {
        wire.extend(stream.feed(HOST, frame.as_bytes()));
    }
    wire.extend(stream.finish(HOST));
    (stream, wire)
}

/// An unnamed SSE frame, as Chat sends them.
pub(crate) fn data_frame(data: &Value) -> String {
    format!("data: {data}\n\n")
}

/// A named SSE frame whose event is its data's `type`.
fn named_frame(data: &Value) -> String {
    let event = data["type"].as_str().expect("the frame states its type");
    format!("event: {event}\ndata: {data}\n\n")
}

/// Every JSON `data:` payload of an SSE stream.
fn payloads(wire: &[u8]) -> Vec<Value> {
    std::str::from_utf8(wire)
        .expect("the caller's stream is UTF-8")
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).expect("one JSON document"))
        .collect()
}

/// How many of these payloads are of this `type`.
pub(crate) fn count_type(payloads: &[Value], kind: &str) -> usize {
    payloads.iter().filter(|p| p["type"] == kind).count()
}

/// The text these events stream, joined.
fn streamed_text(events: &[IrStreamEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            IrStreamEvent::BlockDelta {
                delta: IrDelta::TextDelta(text),
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// How often these events end the message.
fn message_stops(events: &[IrStreamEvent]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, IrStreamEvent::MessageStop))
        .count()
}

/// The stop reasons these events state.
pub(crate) fn stop_reasons(events: &[IrStreamEvent]) -> Vec<IrStopReason> {
    events
        .iter()
        .filter_map(|event| match event {
            IrStreamEvent::MessageDelta { stop_reason, .. } => *stop_reason,
            _ => None,
        })
        .collect()
}

/// Whether an event reports `output` output tokens without stopping the message.
fn reports_usage_without_a_stop(events: &[IrStreamEvent], output: u64) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            IrStreamEvent::MessageDelta {
                stop_reason: None,
                usage,
                ..
            } if usage.output_tokens == output
        )
    })
}

/// The event that opens a written stream.
fn message_start() -> IrStreamEvent {
    IrStreamEvent::MessageStart {
        role: IrRole::Assistant,
        usage: None,
        id: None,
        created: None,
        model: Some(String::from("m")),
    }
}

// ---- An empty `finish_reason` is no finish (068, 148) ----

#[test]
fn an_empty_finish_reason_does_not_close_the_callers_stream() {
    let frames = [
        data_frame(&chunk(0, &json!({"content": "one"}), &json!(""))),
        data_frame(&chunk(0, &json!({"content": "two"}), &json!(""))),
        data_frame(&chunk(0, &json!({}), &json!("stop"))),
        String::from("data: [DONE]\n\n"),
    ];
    let (_, wire) = translate(PROTO_ANTHROPIC, PROTO_OPENAI, &frames);
    let sent = payloads(&wire);
    let text: String = sent
        .iter()
        .filter_map(|p| p["delta"]["text"].as_str())
        .collect();
    assert_eq!(text, "onetwo", "{sent:?}");
    assert_eq!(count_type(&sent, "message_stop"), 1, "{sent:?}");
}

#[test]
fn an_empty_finish_reason_reads_as_no_stop() {
    let events = read_chat(&[
        chunk(0, &json!({"content": "Hel"}), &json!("")),
        chunk(0, &json!({"content": "lo"}), &json!("stop")),
    ]);
    assert_eq!(streamed_text(&events), "Hello", "{events:?}");
    assert_eq!(message_stops(&events), 1, "{events:?}");
    assert!(
        matches!(events.last(), Some(IrStreamEvent::MessageStop)),
        "the stop follows the last text: {events:?}"
    );
    assert_eq!(stop_reasons(&events), [IrStopReason::EndTurn], "{events:?}");
}

#[test]
fn a_chunk_with_an_empty_finish_reason_still_reports_its_usage() {
    let mut reporting = chunk(0, &json!({"content": "Hel"}), &json!(""));
    reporting["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4});
    let events = read_chat(&[reporting]);
    assert!(reports_usage_without_a_stop(&events, 1), "{events:?}");
    assert_eq!(message_stops(&events), 0, "{events:?}");
}

// ---- A buffered citation is charged every string it owns (071) ----

/// Whether a Responses stream writer capped at `cap` bytes accepts this citation.
fn accepts_citation(cap: usize, citation: &IrCitation) -> bool {
    let responses = protocol_for(PROTO_RESPONSES).expect("the dialect is registered");
    let writer = responses.writer();
    writer.set_translate_cap(cap);
    let text_block = IrStreamEvent::BlockStart {
        index: 0,
        block: IrBlockMeta::Text,
        refusal: false,
    };
    for event in [message_start(), text_block] {
        writer
            .try_write_response_events(HOST, &event)
            .expect("the stream opens");
    }
    let cited = IrStreamEvent::BlockDelta {
        index: 0,
        delta: IrDelta::CitationsDelta(vec![citation.clone()]),
    };
    writer.try_write_response_events(HOST, &cited).is_ok()
}

#[test]
fn a_file_citation_is_charged_its_file_id_and_filename() {
    let citation = IrCitation {
        file: Some(IrFileLocation {
            file_id: Some("f".repeat(1_000)),
            filename: Some("n".repeat(500)),
            index: None,
        }),
        ..Default::default()
    };
    let weight = size_of::<IrCitation>() + 1_500;
    assert!(accepts_citation(weight, &citation), "its own weight fits");
    assert!(
        !accepts_citation(weight - 1, &citation),
        "1,500 bytes of file identity were buffered uncharged"
    );
}

#[test]
fn a_web_citation_is_charged_its_domain() {
    let citation = IrCitation {
        domain: Some("d".repeat(700)),
        ..Default::default()
    };
    let weight = size_of::<IrCitation>() + 700;
    assert!(accepts_citation(weight, &citation), "its own weight fits");
    assert!(
        !accepts_citation(weight - 1, &citation),
        "a 700 byte domain was buffered uncharged"
    );
}

// ---- The caller's own faults are not the far end's (072) ----

/// The class a Responses stream error with this code is read as.
pub(crate) fn class_of_code(code: &str) -> StatusClass {
    let data = json!({"type": "error", "code": code, "message": "refused"});
    let events = read_frame(
        PROTO_RESPONSES,
        "error",
        &data,
        &mut StreamDecodeState::default(),
    );
    match events.first() {
        Some(IrStreamEvent::Error(error)) => error.class,
        other => panic!("{code} was not read as an error: {other:?}"),
    }
}

#[test]
fn a_policy_or_image_fetch_refusal_is_a_client_error() {
    for code in [
        "bio_policy",
        "failed_to_download_image",
        "image_content_policy_violation",
        "image_file_not_found",
        "misalignment_policy_violation",
    ] {
        assert_eq!(class_of_code(code), StatusClass::ClientError, "{code}");
    }
}

// ---- A terminal event without a `status` means what it is named (073) ----

/// The events of one terminal Responses frame holding this `response`.
pub(crate) fn read_terminal(event: &str, response: &Value) -> Vec<IrStreamEvent> {
    let data = json!({"type": event, "response": response});
    read_frame(
        PROTO_RESPONSES,
        event,
        &data,
        &mut StreamDecodeState::default(),
    )
}

#[test]
fn a_failed_event_without_a_status_is_an_error() {
    let events = read_terminal(
        "response.failed",
        &json!({"error": {"code": "server_error"}}),
    );
    match events.first() {
        Some(IrStreamEvent::Error(error)) => {
            assert_eq!(error.provider_signal.as_deref(), Some("server_error"));
        }
        other => panic!("a failed response was read as {other:?}"),
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, IrStreamEvent::MessageDelta { .. })),
        "a failure states no stop reason: {events:?}"
    );
}

#[test]
fn an_incomplete_event_without_a_status_keeps_its_reason() {
    let events = read_terminal(
        "response.incomplete",
        &json!({"incomplete_details": {"reason": "max_output_tokens"}}),
    );
    assert_eq!(
        stop_reasons(&events),
        [IrStopReason::MaxTokens],
        "{events:?}"
    );
}

// ---- A terminal frame refused for its content is still billed (075) ----

#[test]
fn a_terminal_frame_over_the_part_cap_still_reports_its_usage() {
    let parts: Vec<Value> = (0..129)
        .map(|at| json!({"type": "refusal", "refusal": format!("no {at}")}))
        .collect();
    let frame = named_frame(&json!({
        "type": "response.completed",
        "response": {
            "id": "resp_l2",
            "status": "completed",
            "model": "m",
            "output": [{
                "type": "message",
                "id": "msg_l2",
                "status": "completed",
                "role": "assistant",
                "content": parts
            }],
            "usage": {"input_tokens": 9, "output_tokens": 4, "total_tokens": 13}
        }
    }));
    let (stream, _) = translate(PROTO_ANTHROPIC, PROTO_RESPONSES, &[frame]);
    let billed = stream
        .usage()
        .map(|usage| (usage.input_tokens, usage.output_tokens));
    assert_eq!(billed, Some((9, 4)), "the reported work was lost");
}

// ---- A malformed domain allowlist does not become no allowlist (076) ----

/// A Responses request offering a web search with this `filters.allowed_domains`.
pub(crate) fn search_allowing(domains: &Value) -> IrRequest {
    read_request(
        PROTO_RESPONSES,
        &json!({
            "model": "m",
            "input": "hi",
            "tools": [{"type": "web_search", "filters": {"allowed_domains": domains}}]
        }),
    )
}

#[test]
fn a_malformed_domain_allowlist_is_not_read_as_an_open_search() {
    for domains in [
        json!("example.com"),
        json!([1]),
        json!(["example.com", null]),
    ] {
        let request = search_allowing(&domains);
        assert!(
            request.hosted_tools.is_empty(),
            "{domains} was read as {:?}",
            request.hosted_tools
        );
        assert!(
            request
                .tools
                .first()
                .is_some_and(|tool| tool.hosted.is_some()),
            "{domains}: the tool is kept as the caller wrote it"
        );
    }
}

// ---- A tool called with no arguments was called with `{}` (088) ----

/// The UI stream of an Anthropic answer whose one tool call streams these arguments.
pub(crate) fn ui_call_stream(partial_json: &str) -> Vec<Value> {
    let frames = [
        json!({"type": "message_start", "message": {
            "id": "msg_l2", "type": "message", "role": "assistant", "model": "claude",
            "content": [], "usage": {"input_tokens": 1, "output_tokens": 1}
        }}),
        json!({"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": "c", "name": "weather", "input": {}
        }}),
        json!({"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": partial_json
        }}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {
            "stop_reason": "tool_use", "stop_sequence": null
        }, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ];
    let frames: Vec<String> = frames.iter().map(named_frame).collect();
    let (_, wire) = translate(UI_MESSAGE_STREAM, PROTO_ANTHROPIC, &frames);
    payloads(&wire)
}

#[test]
fn a_tool_call_without_arguments_is_available_with_an_empty_input() {
    let sent = ui_call_stream("");
    let call = sent
        .iter()
        .find(|p| p["type"] == "tool-input-available")
        .unwrap_or_else(|| panic!("the call was never made available: {sent:?}"));
    assert_eq!(call["toolName"], "weather");
    assert_eq!(call["input"], json!({}));
    assert_eq!(count_type(&sent, "tool-input-error"), 0, "{sent:?}");
}

// ---- The items of one assistant turn are one message (144) ----

/// A replayed function call item.
pub(crate) fn function_call(call_id: &str) -> Value {
    json!({"type": "function_call", "call_id": call_id, "name": "lookup", "arguments": "{}"})
}

#[test]
fn a_replayed_turn_of_parallel_calls_is_one_assistant_message() {
    let mut request = read_input(&json!([
        {"type": "message", "role": "user", "content": "hi"},
        {"type": "reasoning", "summary": [{"type": "summary_text", "text": "think"}]},
        function_call("c1"),
        function_call("c2"),
        {"type": "function_call_output", "call_id": "c1", "output": "one"},
        {"type": "function_call_output", "call_id": "c2", "output": "two"}
    ]));
    assert_eq!(request.messages.len(), 4, "{:?}", request.messages);
    let turn = &request.messages[1];
    assert_eq!(turn.role, IrRole::Assistant);
    assert!(
        matches!(
            turn.content.as_slice(),
            [
                IrBlock::Thinking { .. },
                IrBlock::ToolUse { .. },
                IrBlock::ToolUse { .. }
            ]
        ),
        "{turn:?}"
    );
    assert_eq!(
        request.block_origins.messages[1].len(),
        3,
        "one origin per block"
    );

    request.extra.clear();
    let wire = protocol_for(PROTO_OPENAI)
        .expect("the dialect is registered")
        .writer()
        .write_request(HOST, &request);
    let turns: Vec<&Value> = wire["messages"]
        .as_array()
        .expect("a Chat request has messages")
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect();
    assert_eq!(turns.len(), 1, "{wire}");
    let calls = turns[0]["tool_calls"].as_array().map(Vec::len);
    assert_eq!(calls, Some(2), "{wire}");
}

// ---- Only choice 0 is the caller's answer (145) ----

#[test]
fn another_choices_chunks_neither_speak_nor_stop_for_choice_zero() {
    let mut stop = chunk(1, &json!({}), &json!("stop"));
    stop["usage"] = json!({"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7});
    let events = read_chat(&[
        chunk(0, &json!({"content": "A"}), &Value::Null),
        chunk(1, &json!({"content": "B"}), &Value::Null),
        stop,
    ]);
    assert_eq!(streamed_text(&events), "A", "{events:?}");
    assert_eq!(message_stops(&events), 0, "{events:?}");
    assert!(
        reports_usage_without_a_stop(&events, 4),
        "the chunk's usage is the request's, whichever choice it rides on: {events:?}"
    );
}

#[test]
fn a_dropped_choice_on_its_own_chunk_is_warned_of_once() {
    let (events, handle) = warnings();
    with_default(&handle, || {
        read_chat(&[
            chunk(0, &json!({"content": "A"}), &Value::Null),
            chunk(1, &json!({"content": "B"}), &Value::Null),
            chunk(1, &json!({"content": "C"}), &Value::Null),
        ])
    });
    let texts = diagnostic_texts(&events);
    let warned = texts.iter().filter(|text| text.contains("choice")).count();
    assert_eq!(warned, 1, "{texts:?}");
}

// ---- An answer that calls tools stopped to call them (147) ----

/// A Chat `tool_calls` list of one call.
pub(crate) fn tool_calls() -> Value {
    json!([{
        "index": 0,
        "id": "call_l2",
        "type": "function",
        "function": {"name": "lookup", "arguments": "{}"}
    }])
}

/// The stop reason of a whole Chat answer that calls a tool and finishes for `finish_reason`.
pub(crate) fn whole_stop(finish_reason: &str) -> Option<IrStopReason> {
    let body = json!({
        "id": "chatcmpl-l2",
        "object": "chat.completion",
        "created": 1,
        "model": "m",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": null, "tool_calls": tool_calls()},
            "finish_reason": finish_reason
        }],
        "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
    });
    protocol_for(PROTO_OPENAI)
        .expect("the dialect is registered")
        .reader()
        .read_response(HOST, &body)
        .expect("the answer is readable")
        .stop_reason
}

#[test]
fn a_streamed_tool_call_that_finishes_with_stop_is_a_tool_use() {
    let events = read_chat(&[
        chunk(0, &json!({"tool_calls": tool_calls()}), &Value::Null),
        chunk(0, &json!({}), &json!("stop")),
    ]);
    assert_eq!(stop_reasons(&events), [IrStopReason::ToolUse], "{events:?}");
}

#[test]
fn a_whole_tool_call_that_finishes_with_stop_is_a_tool_use() {
    assert_eq!(whole_stop("stop"), Some(IrStopReason::ToolUse));
}

// ---- Pairing legacy function results is linear in the history (155) ----

/// The calls, and as many results, of the histories timed below.
const LEGACY_TURNS: usize = 12_000;

/// What a loaded machine may add to one timed read.
const SLACK: Duration = Duration::from_millis(250);

/// A Chat request replaying `LEGACY_TURNS` legacy calls, then as many copies of `result`.
fn legacy_history(result: &str) -> String {
    let mut body = String::from(r#"{"model":"m","messages":[{"role":"user","content":"hi"}"#);
    for _ in 0..LEGACY_TURNS {
        body.push_str(
            r#",{"role":"assistant","content":null,"function_call":{"name":"a_legacy_function_with_a_long_shared_name_a","arguments":"{}"}}"#,
        );
    }
    for _ in 0..LEGACY_TURNS {
        write!(body, ",{result}").expect("written");
    }
    body.push_str("]}");
    body
}

/// How long the Chat reader takes over `body`.
fn chat_read_time(body: &str) -> Duration {
    let chat = protocol_for(PROTO_OPENAI).expect("the dialect is registered");
    let start = Instant::now();
    let request = chat.reader().read_request_body(body.as_bytes());
    let took = start.elapsed();
    assert!(request.is_ok(), "the history is readable");
    took
}

/// The control has the same shape and size, but its results name their call by id, so no call is
/// searched for.
#[test]
fn unmatched_legacy_results_do_not_rescan_every_earlier_call() {
    let searched = legacy_history(
        r#"{"role":"function","name":"a_legacy_function_with_a_long_shared_name_b","content":"r"}"#,
    );
    let control = legacy_history(
        r#"{"role":"tool","tool_call_id":"a_legacy_function_with_a_long_shared_na","content":"r"}"#,
    );
    let mut seen = Vec::new();
    let bounded = (0..3).any(|_| {
        let linear = chat_read_time(&control);
        let took = chat_read_time(&searched);
        seen.push((linear, took));
        took < linear * 2 + SLACK
    });
    assert!(
        bounded,
        "{LEGACY_TURNS} unmatched results cost a scan each (control, searched): {seen:?}"
    );
}

// ---- Late system items are warned of once per request (159) ----

/// How many late system item warnings reading these `input` items raises.
fn late_system_warnings(items: Vec<Value>) -> usize {
    let items = Value::from(items);
    let (events, handle) = warnings();
    with_default(&handle, || read_input(&items));
    diagnostic_texts(&events)
        .iter()
        .filter(|text| text.contains("appeared AFTER an earlier"))
        .count()
}

#[test]
fn fifty_late_system_items_raise_one_warning() {
    let mut items = vec![json!({"role": "user", "content": "hi"})];
    items.extend((0..50).map(|_| json!({"role": "system", "content": "x"})));
    assert_eq!(late_system_warnings(items), 1);
}

#[test]
fn typed_and_untyped_late_system_items_share_one_warning() {
    let mut items = vec![json!({"role": "user", "content": "hi"})];
    for _ in 0..25 {
        items.push(json!({"type": "message", "role": "developer", "content": "x"}));
        items.push(json!({"role": "system", "content": "x"}));
    }
    assert_eq!(late_system_warnings(items), 1);
}

// ---- The request echo is read where the request lies (169) ----

#[test]
fn the_responses_request_echo_builds_no_tree_of_the_request() {
    let body = json!({
        "model": "m",
        "instructions": "be brief",
        "metadata": {"k": "v"},
        "input": "p".repeat(256 * 1024)
    });
    let request = DocBuf::new(body.to_string().into_bytes());
    let doc = request.doc().expect("one JSON document");
    let responses = protocol_for(PROTO_RESPONSES).expect("the dialect is registered");
    let writer = responses.writer();

    dom_count::reset();
    writer.set_request_echo_doc(doc);
    let builds = dom_count::builds();

    let opened = writer.write_response_events(HOST, &message_start());
    let response = opened
        .iter()
        .find(|(event, _)| event == "response.created")
        .map(|(_, data)| &data["response"])
        .expect("the stream opens with response.created");
    assert_eq!(response["instructions"], "be brief");
    assert_eq!(response["metadata"], json!({"k": "v"}));
    assert!(response.get("input").is_none(), "the prompt is not echoed");
    assert_eq!(builds, 0, "the echo built a tree of the whole request");
}

// ---- An empty `content` beside reasoning is not an answer (187) ----

#[test]
fn an_empty_content_beside_reasoning_does_not_split_the_thinking_block() {
    let thought = |text: &str| json!({"reasoning_content": text, "content": ""});
    let frames = [
        data_frame(&chunk(0, &thought("a"), &Value::Null)),
        data_frame(&chunk(0, &thought("b"), &Value::Null)),
        data_frame(&chunk(0, &json!({}), &json!("stop"))),
        String::from("data: [DONE]\n\n"),
    ];
    let (_, wire) = translate(PROTO_ANTHROPIC, PROTO_OPENAI, &frames);
    let sent = payloads(&wire);
    let opened: Vec<&Value> = sent
        .iter()
        .filter(|p| p["content_block"]["type"] == "thinking")
        .map(|p| &p["index"])
        .collect();
    assert_eq!(opened.len(), 1, "{sent:?}");
    let thoughts: Vec<(&Value, &str)> = sent
        .iter()
        .filter_map(|p| Some((&p["index"], p["delta"]["thinking"].as_str()?)))
        .collect();
    assert_eq!(
        thoughts,
        [(opened[0], "a"), (opened[0], "b")],
        "both thoughts are in the one block: {sent:?}"
    );
}

// ---- A cache write is reported to a Chat caller (188) ----

/// The cache write a Chat `usage` object states.
fn stated_cache_write(usage: &Value) -> Option<u64> {
    usage["prompt_tokens_details"]["cache_write_tokens"].as_u64()
}

/// A usage whose only cache activity is a write of 7 tokens.
fn cache_write_usage() -> IrUsage {
    IrUsage {
        input_tokens: 3,
        output_tokens: 4,
        cache_creation_input_tokens: Some(7),
        ..Default::default()
    }
}

#[test]
fn a_whole_chat_answer_states_its_cache_write() {
    let answer = IrResponse {
        content: vec![IrBlock::text("ok")],
        stop_reason: Some(IrStopReason::EndTurn),
        usage: cache_write_usage(),
        ..Default::default()
    };
    let wire = protocol_for(PROTO_OPENAI)
        .expect("the dialect is registered")
        .writer()
        .write_response(HOST, &answer);
    assert_eq!(stated_cache_write(&wire["usage"]), Some(7), "{wire}");
}

#[test]
fn a_streamed_chat_answer_states_its_cache_write() {
    let finish = IrStreamEvent::MessageDelta {
        stop_reason: Some(IrStopReason::EndTurn),
        stop_sequence: None,
        stop_detail: None,
        usage: cache_write_usage(),
    };
    let chunks = protocol_for(PROTO_OPENAI)
        .expect("the dialect is registered")
        .writer()
        .write_response_events(HOST, &finish);
    let stated: Vec<u64> = chunks
        .iter()
        .filter_map(|(_, data)| stated_cache_write(&data["usage"]))
        .collect();
    assert_eq!(stated, [7], "{chunks:?}");
}

// ---- A null item `type` is an absent one (192) ----

#[test]
fn an_input_item_with_a_null_type_is_read_as_a_message() {
    let request = read_input(&json!([{"type": null, "role": "user", "content": "hi"}]));
    assert_eq!(request.messages.len(), 1, "the caller's turn was dropped");
    assert_eq!(request.messages[0].role, IrRole::User);
    assert_eq!(request.messages[0].content, [IrBlock::text("hi")]);
}
