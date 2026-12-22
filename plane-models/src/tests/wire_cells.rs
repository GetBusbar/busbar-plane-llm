// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE 196 `llm.wire` CELLS the shadow oracle replayed (`tests/fixtures/wire-cells/cells.json`, provenance in
//! the README beside it), checked against this plane's own codec. One cell is (ingress dialect, egress
//! dialect, outcome); the fixtures are the oracle's `ping` request and its mock's `oracle-marker` answer
//! (11 input, 7 output tokens), as the published 1.5.5 recorded them.
//!
//! What each outcome asserts:
//! - the `ok*` outcomes: the ingress dialect's `ping` request, read and written as the egress dialect's request,
//!   still carries `ping`; the egress dialect's answer, read and written as the ingress dialect's answer, still
//!   carries `oracle-marker` and the 11 / 7 billed tokens;
//! - `malformed`: bytes that are not one JSON document are refused by the plane's JSON seam, and the ingress
//!   dialect renders the native 400;
//! - `unauthenticated`, `out_of_scope`, `over_budget`, `over_budget_total`: the ingress dialect renders its
//!   native 401, 403, 429 envelope carrying the refusal's words;
//! - `upstream_down`: the egress dialect's 503 is read as a 503 and the ingress dialect renders its native
//!   envelope for it;
//! - `stream_upstream_error`, `stream_upstream_cut`: the ingress dialect renders its native error envelope (the
//!   body a cut stream is closed with).
//!
//! The streamed outcomes (`ok_stream*`) also drive the stream path per cell: the live ones feed the egress
//! dialect's stream events through `StreamTranslate` and read the ingress stream back (text, terminal event,
//! 11 / 7 billed, on the translator's billing usage too); the `whole_answer` ones re-emit the egress whole
//! body as the ingress stream; the `array` ones close the gemini ingress stream as a JSON array.

use crate::codec::dialect::{parse_sse_frame, write_sse_frame, SSE_DONE_SENTINEL};
use crate::codec::ir::{IrDelta, IrStreamEvent, StreamDecodeState};
use crate::codec::proto_codec::{protocol_for, Protocol, StreamFraming};
use crate::codec::proto_stream::{response_to_ir_events, StreamTranslate};
use crate::codec::protocol::find_frame_terminator;
use crate::codec::protocol::{
    KIND_API_ERROR, KIND_AUTHENTICATION, KIND_INVALID_REQUEST, KIND_OVERLOADED, KIND_PERMISSION,
    KIND_RATE_LIMIT,
};
use crate::codec::test_host::HOST;
use crate::common::tree::{self, json};
use http::StatusCode;

const CELLS: &str = include_str!("../../tests/fixtures/wire-cells/cells.json");

/// The `ping` request a client of `dialect` sends.
fn ping_request(dialect: &str) -> serde_json::Value {
    tree::shared(&match dialect {
        "anthropic" => {
            json!({"max_tokens": 64, "messages": [{"content": "ping", "role": "user"}], "model": "m"})
        }
        "openai" => json!({"messages": [{"content": "ping", "role": "user"}], "model": "m"}),
        "responses" => json!({"input": "ping", "model": "m"}),
        "gemini" => json!({"contents": [{"parts": [{"text": "ping"}], "role": "user"}]}),
        "bedrock" => json!({"messages": [{"content": [{"text": "ping"}], "role": "user"}]}),
        "cohere" => json!({"messages": [{"content": "ping", "role": "user"}], "model": "m"}),
        other => panic!("no ping request for dialect {other}"),
    })
}

/// The `oracle-marker` answer a far end of `dialect` returns.
fn marker_answer(dialect: &str) -> serde_json::Value {
    tree::shared(&match dialect {
        "anthropic" => json!({"content": [{"text": "oracle-marker", "type": "text"}],
            "id": "msg_oracle", "model": "m", "role": "assistant", "stop_reason": "end_turn",
            "type": "message", "usage": {"input_tokens": 11, "output_tokens": 7}}),
        "openai" => json!({"choices": [{"finish_reason": "stop", "index": 0,
            "message": {"content": "oracle-marker", "role": "assistant"}}],
            "created": 0, "id": "chatcmpl-oracle", "model": "m", "object": "chat.completion",
            "usage": {"completion_tokens": 7, "prompt_tokens": 11, "total_tokens": 18}}),
        "responses" => {
            json!({"created_at": 0, "id": "resp_oracle", "model": "m", "object": "response",
            "output": [{"content": [{"annotations": [], "text": "oracle-marker", "type": "output_text"}],
                "id": "msg_oracle", "role": "assistant", "status": "completed", "type": "message"}],
            "status": "completed",
            "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}})
        }
        "gemini" => {
            json!({"candidates": [{"content": {"parts": [{"text": "oracle-marker"}], "role": "model"},
            "finishReason": "STOP", "index": 0}], "modelVersion": "m",
            "usageMetadata": {"candidatesTokenCount": 7, "promptTokenCount": 11, "totalTokenCount": 18}})
        }
        "bedrock" => {
            json!({"metrics": {}, "output": {"message": {"content": [{"text": "oracle-marker"}],
            "role": "assistant"}}, "stopReason": "end_turn",
            "usage": {"inputTokens": 11, "outputTokens": 7, "totalTokens": 18}})
        }
        "cohere" => json!({"finish_reason": "COMPLETE", "id": "cohere-oracle",
            "message": {"content": [{"text": "oracle-marker", "type": "text"}], "role": "assistant"},
            "usage": {"billed_units": {"input_tokens": 11, "output_tokens": 7},
                "tokens": {"input_tokens": 11, "output_tokens": 7}}}),
        other => panic!("no answer for dialect {other}"),
    })
}

/// The dialect's native 503 body, as the oracle's mock sent it.
fn overloaded_body(dialect: &str) -> Vec<u8> {
    let text = "The service is temporarily overloaded. Please retry shortly.";
    let body = match dialect {
        "anthropic" => {
            json!({"error": {"message": text, "type": "overloaded_error"}, "type": "error"})
        }
        "openai" | "responses" => {
            json!({"error": {"code": null, "message": text, "param": null, "type": "server_error"}})
        }
        "gemini" => json!({"error": {"code": 503, "message": text, "status": "UNAVAILABLE"}}),
        "bedrock" => json!({"__type": "ServiceUnavailableException", "message": text}),
        "cohere" => json!({"message": text}),
        other => panic!("no 503 body for dialect {other}"),
    };
    tree::shared(&body).to_string().into_bytes()
}

/// The request seam a cross-protocol hop runs: ingress reader, egress preparation, egress writer.
fn request_hop(ingress: &str, egress: &str, body: &serde_json::Value) -> Result<String, String> {
    let mut req = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .reader()
        .read_request(body)
        .map_err(|e| format!("{ingress} request refused: {e:?}"))?;
    crate::codec::chat_handle::chat_prepare_for_egress(
        &mut req,
        &crate::codec::egress_prep::EgressPrep {
            ingress_audio_translation: false,
            thought_signature_fill: false,
            ingress_protocol: "x",
            egress_requires_max_tokens: false,
            lane_default_max_tokens: None,
            global_default_max_tokens: 4096,
            reasoning_allowed: true,
            reasoning_budgets: crate::codec::ir::REASONING_BUDGET_DEFAULTS,
            prompt_caching_allowed: true,
            cache_control_cap: None,
            egress_shape: Default::default(),
            lane_caps: Default::default(),
        },
    );
    Ok(protocol_for(egress)
        .ok_or("egress dialect not registered")?
        .writer()
        .write_request(HOST, &req)
        .to_string())
}

/// The answer seam: egress reader, ingress writer; the written answer and the IR usage read on the way.
fn answer_hop(
    ingress: &str,
    egress: &str,
    answer: &serde_json::Value,
) -> Result<(String, u64, u64), String> {
    let ir = protocol_for(egress)
        .ok_or("egress dialect not registered")?
        .reader()
        .read_response(HOST, answer)
        .map_err(|e| format!("{egress} answer refused: {e:?}"))?;
    let written = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .writer()
        .try_write_response(HOST, &ir)
        .map_err(|e| format!("{ingress} answer not writable: {e:?}"))?;
    Ok((
        written.to_string(),
        ir.usage.input_tokens,
        ir.usage.output_tokens,
    ))
}

fn expect(what: &str, text: &str, needle: &str) -> Result<(), String> {
    if text.contains(needle) {
        Ok(())
    } else {
        Err(format!("{what} lacks `{needle}`: {text}"))
    }
}

/// Where `dialect` names an error's type in its envelope, and its own word there for busbar's `kind`.
/// `None` for Cohere, whose envelope is a message and nothing else.
fn native_type(dialect: &str, kind: &str) -> Result<Option<(&'static str, &'static str)>, String> {
    let (at, column) = match dialect {
        "anthropic" => ("/error/type", 0),
        "openai" => ("/error/type", 1),
        "responses" => ("/error/type", 2),
        "gemini" => ("/error/status", 3),
        "bedrock" => ("/__type", 4),
        "cohere" => return Ok(None),
        other => return Err(format!("no error envelope for dialect {other}")),
    };
    let words: [&'static str; 5] = match kind {
        KIND_INVALID_REQUEST => [
            "invalid_request_error",
            "invalid_request_error",
            "invalid_request_error",
            "INVALID_ARGUMENT",
            "ValidationException",
        ],
        KIND_AUTHENTICATION => [
            "authentication_error",
            "authentication_error",
            "authentication_error",
            "UNAUTHENTICATED",
            "AccessDeniedException",
        ],
        KIND_PERMISSION => [
            "permission_error",
            "permission_error",
            "permission_error",
            "PERMISSION_DENIED",
            "AccessDeniedException",
        ],
        KIND_RATE_LIMIT => [
            "rate_limit_error",
            "rate_limit_error",
            "rate_limit_error",
            "RESOURCE_EXHAUSTED",
            "ThrottlingException",
        ],
        KIND_OVERLOADED => [
            "overloaded_error",
            "server_error",
            "server_error",
            "UNAVAILABLE",
            "ServiceUnavailableException",
        ],
        KIND_API_ERROR => [
            "api_error",
            "api_error",
            "server_error",
            "INTERNAL",
            "InternalServerException",
        ],
        other => return Err(format!("no native word for error kind {other}")),
    };
    Ok(Some((at, words[column])))
}

/// The ingress dialect's native error envelope for `status`/`kind`, which must carry `message` and
/// name the dialect's own error type where that dialect's clients read it.
fn envelope(ingress: &str, status: u16, kind: &str, message: &str) -> Result<(), String> {
    let written = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .writer()
        .write_error(HOST, status, kind, message);
    let what = format!("{ingress} {status} envelope");
    expect(&what, &written.to_string(), message)?;
    match native_type(ingress, kind)? {
        Some((at, word)) => {
            let named = written.pointer(at).and_then(serde_json::Value::as_str);
            if named != Some(word) {
                return Err(format!(
                    "{what} names {named:?} at {at}, not {word}: {written}"
                ));
            }
        }
        None => {
            let named = written.get("message").and_then(serde_json::Value::as_str);
            if named != Some(message) {
                return Err(format!("{what} has message {named:?}: {written}"));
            }
        }
    }
    if ingress == "gemini" {
        let code = written
            .pointer("/error/code")
            .and_then(serde_json::Value::as_u64);
        if code != Some(u64::from(status)) {
            return Err(format!("{what} has code {code:?}: {written}"));
        }
    }
    Ok(())
}

fn ok_cell(ingress: &str, egress: &str) -> Result<(), String> {
    let request = request_hop(ingress, egress, &ping_request(ingress))?;
    expect(&format!("{ingress}->{egress} request"), &request, "ping")?;
    let (answer, input, output) = answer_hop(ingress, egress, &marker_answer(egress))?;
    expect(
        &format!("{egress}->{ingress} answer"),
        &answer,
        "oracle-marker",
    )?;
    if (input, output) != (11, 7) {
        return Err(format!(
            "{egress}->{ingress} billed {input}/{output}, not 11/7"
        ));
    }
    // The counts the caller is told, read back from the written answer with the caller's own reader.
    let written: serde_json::Value =
        serde_json::from_str(&answer).map_err(|e| format!("{ingress} answer is not JSON: {e}"))?;
    let told = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .reader()
        .read_response(HOST, &written)
        .map_err(|e| format!("{ingress} cannot read its own answer: {e:?}"))?
        .usage;
    if (told.input_tokens, told.output_tokens) != (11, 7) {
        return Err(format!(
            "{egress}->{ingress} answer states {}/{}, not 11/7: {answer}",
            told.input_tokens, told.output_tokens
        ));
    }
    Ok(())
}

/// Wire bytes of `events` as `proto`'s own writer and framing seams emit them (SSE, or AWS event-stream).
fn events_as_wire(proto: &Protocol, events: &[IrStreamEvent]) -> Vec<u8> {
    let is_es = proto.decl().is_some_and(|d| d.ingress_is_eventstream);
    let mut framing = proto.writer().new_stream_framing();
    framing.set_client_include_usage(true);
    let mut out = Vec::new();
    let mut emit = |framing: &mut dyn StreamFraming, et: &str, data: tree::Value| {
        let mut chunk = tree::shared(&data);
        let trailing = framing.on_egress_chunk(&mut chunk);
        for part in std::iter::once(chunk).chain(trailing) {
            if is_es {
                out.extend_from_slice(&crate::codec::eventstream::encode_frame(
                    et,
                    &tree::bytes(&tree::own(&part)),
                ));
            } else {
                write_sse_frame(&mut out, et, &part);
            }
        }
    };
    let mut final_usage = None;
    for ev in events {
        if let IrStreamEvent::MessageDelta {
            stop_reason, usage, ..
        } = ev
        {
            final_usage = Some(usage);
            if !framing.emit_message_delta(stop_reason.is_some()) {
                continue;
            }
        }
        if let Some((et, data)) = proto.writer().write_response_event(HOST, ev) {
            emit(framing.as_mut(), &et, tree::own(&data));
        }
    }
    if let Some(flush) = framing.on_finish(final_usage) {
        if let Some((et, data)) = proto.writer().write_response_event(HOST, &flush) {
            emit(framing.as_mut(), &et, tree::own(&data));
        }
    }
    out
}

/// Read stream frames `(event type, json)` through `proto`'s own reader into IR events.
fn read_frames(proto: &Protocol, frames: Vec<(String, tree::Value)>) -> Vec<IrStreamEvent> {
    let mut state = StreamDecodeState::default();
    let mut decoded = Vec::new();
    for (et, mut data) in frames {
        if !et.is_empty() {
            if let Some(obj) = data.as_object_mut() {
                obj.entry("type").or_insert_with(|| json!(et.clone()));
            }
        }
        decoded.extend(proto.reader().read_response_events(
            HOST,
            &et,
            &tree::shared(&data),
            &mut state,
        ));
    }
    decoded
}

/// Split wire bytes into `(event type, json)` frames: AWS event-stream or SSE.
fn wire_frames(is_es: bool, bytes: &[u8]) -> Vec<(String, tree::Value)> {
    if is_es {
        let mut buf = bytes.to_vec();
        return crate::codec::eventstream::drain_frames_checked(&mut buf, None)
            .0
            .into_iter()
            .filter_map(|(et, payload)| tree::try_read(&payload).map(|d| (et, d)))
            .collect();
    }
    let mut frames = Vec::new();
    let mut consumed = 0usize;
    while let Some((rel, term_len)) = find_frame_terminator(&bytes[consumed..]) {
        let end = consumed + rel + term_len;
        let frame = &bytes[consumed..end];
        consumed = end;
        let Some((et, data)) = parse_sse_frame(frame) else {
            continue;
        };
        if data.is_empty() || data == SSE_DONE_SENTINEL {
            continue;
        }
        if let Some(d) = tree::try_read(data.as_bytes()) {
            frames.push((et.to_string(), d));
        }
    }
    frames
}

/// What the caller's stream must carry: the marker text once, a terminal event, 11 / 7 billed tokens.
fn check_stream(what: &str, events: &[IrStreamEvent]) -> Result<(), String> {
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            IrStreamEvent::BlockDelta {
                delta: IrDelta::TextDelta(t),
                ..
            } => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if text != "oracle-marker" {
        return Err(format!("{what} streamed text {text:?}, not oracle-marker"));
    }
    let terminal = events.iter().any(|e| {
        matches!(e, IrStreamEvent::MessageStop)
            || matches!(
                e,
                IrStreamEvent::MessageDelta {
                    stop_reason: Some(_),
                    ..
                }
            )
    });
    if !terminal {
        return Err(format!("{what} stream has no terminal event"));
    }
    let (mut input, mut output) = (0u64, 0u64);
    for e in events {
        let usage = match e {
            IrStreamEvent::MessageStart { usage: Some(u), .. } => u,
            IrStreamEvent::MessageDelta { usage, .. } => usage,
            _ => continue,
        };
        input = input.max(usage.input_tokens);
        output = output.max(usage.output_tokens);
    }
    if (input, output) != (11, 7) {
        return Err(format!("{what} stream carries {input}/{output}, not 11/7"));
    }
    Ok(())
}

/// The streamed outcomes, per cell: the egress dialect's answer as its own stream events (live) or as one
/// whole body (`whole`), through the production translation seam to the ingress dialect's stream.
fn stream_cell(ingress: &str, egress: &str, whole: bool, array: bool) -> Result<(), String> {
    let what = format!("{egress}->{ingress} stream");
    let ingress_proto = protocol_for(ingress).ok_or("ingress dialect not registered")?;
    let egress_proto = protocol_for(egress).ok_or("egress dialect not registered")?;
    let mut ir = egress_proto
        .reader()
        .read_response(HOST, &marker_answer(egress))
        .map_err(|e| format!("{egress} answer refused: {e:?}"))?;
    // The caller opted into streamed usage (an OpenAI stream carries none otherwise).
    ir.request_echo = Some(serde_json::json!({"stream_options": {"include_usage": true}}));
    let ingress_es = ingress_proto
        .decl()
        .is_some_and(|d| d.ingress_is_eventstream);
    let mut billed = None;
    let out = if whole {
        let cap = crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT;
        let wrapped = ingress_proto
            .writer()
            .wrap_buffered_as_stream(HOST, &ir, None);
        let bytes = wrapped.or_else(|| {
            if ingress == egress {
                StreamTranslate::resynthesize_own_answer(HOST, ingress, &ir, cap)
            } else {
                StreamTranslate::synthesize_from_response(HOST, ingress, &ir, cap)
            }
        });
        bytes.ok_or_else(|| format!("{what}: the whole answer cannot be re-emitted as a stream"))?
    } else {
        let wire = events_as_wire(&egress_proto, &response_to_ir_events(&ir));
        let mut st = if ingress == egress {
            StreamTranslate::new_same_proto(ingress)
        } else {
            StreamTranslate::new(ingress, egress)
        }
        .ok_or_else(|| format!("{what}: no translator"))?;
        st.set_client_include_usage(true);
        let mut out = st.feed(HOST, &wire);
        out.extend_from_slice(&st.finish(HOST));
        if st.aborted() {
            return Err(format!("{what}: translator aborted"));
        }
        billed = st.usage().map(|u| (u.input_tokens, u.output_tokens));
        out
    };
    if !whole && billed != Some((11, 7)) {
        return Err(format!("{what}: billed {billed:?}, not 11/7"));
    }
    let frames = if array {
        let mut framer = ingress_proto
            .writer()
            .make_array_stream_framer()
            .ok_or("the ingress dialect has no JSON-array framer")?;
        let mut arr = Vec::new();
        framer.feed(&out, &mut arr);
        framer.finish_for_translate(false, &mut arr);
        let doc = tree::try_read(&arr).ok_or("the array stream is not one JSON document")?;
        let items = doc.as_array().ok_or("the array stream is not an array")?;
        items.iter().map(|d| (String::new(), d.clone())).collect()
    } else {
        wire_frames(ingress_es, &out)
    };
    check_stream(&what, &read_frames(&ingress_proto, frames))
}

/// The cells with their own fixture: what the cell's `why` says its ordinary `ping` cannot reach.
fn special_cell(outcome: &str, ingress: &str, egress: &str) -> Result<(), String> {
    match outcome {
        // A `cachePoint` ahead of a native `document`: the position index spaces must not disagree.
        "ok_cachepoint_document" => {
            let body = tree::shared(&json!({"messages": [{"role": "user", "content": [
                {"cachePoint": {"type": "default"}},
                {"document": {"format": "txt", "name": "d", "source": {"bytes": "cGluZw=="}}},
                {"text": "ping"}]}]}));
            let out = request_hop(ingress, egress, &body)?;
            expect("bedrock request", &out, "document")?;
            expect("bedrock request", &out, "ping")
        }
        // The Vertex tool-use prompt term beside `promptTokenCount` is its own class, not input.
        "ok_tool_use_tokens" => {
            let answer = tree::shared(
                &json!({"candidates": [{"content": {"parts": [{"text": "oracle-marker"}],
                "role": "model"}, "finishReason": "STOP", "index": 0}],
                "usageMetadata": {"candidatesTokenCount": 7, "promptTokenCount": 18,
                    "toolUsePromptTokenCount": 32, "totalTokenCount": 57}}),
            );
            let (out, input, _) = answer_hop(ingress, egress, &answer)?;
            expect("gemini answer", &out, "oracle-marker")?;
            // UNITS-COUNT-DRIFT C1 (A-33a): input stays the 1.5.5 count; the tool-use term is its own
            // class beside the prompt, which the Gemini writer states back beside it.
            if input != 18 {
                return Err(format!("billed input {input}, not the 1.5.5 count 18"));
            }
            let ledgered = protocol_for(egress)
                .ok_or("egress dialect not registered")?
                .reader()
                .read_response(HOST, &answer)
                .map_err(|e| format!("{egress} answer refused: {e:?}"))?
                .usage
                .to_token_usage()
                .exact_counts
                .and_then(|exact| exact.get("tool_use_prompt_tokens").copied());
            if ledgered != Some(busbar_plugin_sdk::count::Count::from(32_u64)) {
                return Err(format!(
                    "ledgered tool_use_prompt_tokens {ledgered:?}, not 32"
                ));
            }
            // The count the ingress dialect writes back: Gemini states it beside the prompt.
            let written: serde_json::Value = serde_json::from_str(&out)
                .map_err(|e| format!("{ingress} answer is not JSON: {e}"))?;
            let stated = match ingress {
                "gemini" => written["usageMetadata"]["toolUsePromptTokenCount"].clone(),
                other => return Err(format!("no written tool-use count for {other}")),
            };
            if stated != 32 {
                return Err(format!("{ingress} answer states tool-use {stated}, not 32"));
            }
            Ok(())
        }
        // A URL citation on the answer's text survives the answer seam.
        "ok_citation" => {
            let answer = tree::shared(
                &json!({"id": "resp_oracle", "model": "m", "object": "response",
                "output": [{"content": [{"annotations": [{"type": "url_citation",
                    "url": "https://example.com/a", "title": "t", "start_index": 0, "end_index": 6}],
                    "text": "oracle-marker", "type": "output_text"}],
                    "id": "msg_oracle", "role": "assistant", "status": "completed", "type": "message"}],
                "status": "completed",
                "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}}),
            );
            let (out, _, _) = answer_hop(ingress, egress, &answer)?;
            expect("responses answer", &out, "https://example.com/a")
        }
        other => Err(format!("outcome {other} has no fixture")),
    }
}

fn check(cell: &tree::Value) -> Result<(), String> {
    let text = |k: &str| cell.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let ingress = text("ingress_dialect").ok_or("no ingress_dialect")?;
    let egress = text("egress_dialect").ok_or("no egress_dialect")?;
    let outcome = text("outcome").ok_or("no outcome")?;
    if text("op").as_deref() != Some("chat") {
        return Err("op is not chat".to_owned());
    }
    match outcome.as_str() {
        "ok" => ok_cell(&ingress, &egress),
        "ok_stream"
        | "ok_stream_whole_answer"
        | "ok_stream_array"
        | "ok_stream_array_whole_answer" => {
            ok_cell(&ingress, &egress)?;
            stream_cell(
                &ingress,
                &egress,
                outcome.ends_with("whole_answer"),
                outcome.starts_with("ok_stream_array"),
            )
        }
        "ok_cachepoint_document" | "ok_tool_use_tokens" | "ok_citation" => {
            special_cell(&outcome, &ingress, &egress)
        }
        "malformed" => {
            if crate::codec::json::parse::<tree::Value>(b"{\"model\": ").is_ok() {
                return Err("truncated JSON was read as a document".to_owned());
            }
            envelope(
                &ingress,
                400,
                KIND_INVALID_REQUEST,
                "We could not parse the JSON body of your request.",
            )
        }
        "unauthenticated" => envelope(&ingress, 401, KIND_AUTHENTICATION, "invalid credential"),
        "out_of_scope" => envelope(&ingress, 403, KIND_PERMISSION, "credential lacks the scope"),
        "over_budget" | "over_budget_total" => envelope(
            &ingress,
            429,
            KIND_RATE_LIMIT,
            "budget exhausted for bucket group:oracle@day",
        ),
        "upstream_down" => {
            let raw = protocol_for(&egress)
                .ok_or("egress dialect not registered")?
                .reader()
                .extract_error(StatusCode::SERVICE_UNAVAILABLE, &overloaded_body(&egress));
            if raw.http_status != 503 {
                return Err(format!("{egress} 503 read as {}", raw.http_status));
            }
            envelope(
                &ingress,
                503,
                KIND_OVERLOADED,
                "The service is temporarily overloaded.",
            )
        }
        "stream_upstream_error" | "stream_upstream_cut" => envelope(
            &ingress,
            502,
            KIND_API_ERROR,
            "the upstream failed part way through the stream",
        ),
        other => Err(format!("outcome {other} is not known to this test")),
    }
}

#[test]
fn wire_cells_the_196_llm_wire_cells_hold_against_the_codec() {
    let doc = tree::read_str(CELLS);
    let cells = doc
        .get("cells")
        .and_then(|c| c.as_array())
        .expect("cells array");
    let mut checked = 0usize;
    let mut failed = Vec::new();
    for cell in cells {
        assert_eq!(
            cell.get("family").and_then(|v| v.as_str()),
            Some("llm.wire")
        );
        let id = cell
            .get("id")
            .and_then(|v| v.as_str())
            .expect("cell id")
            .to_owned();
        checked += 1;
        if let Err(why) = check(cell) {
            failed.push(format!("{id}: {why}"));
        }
    }
    println!(
        "wire_cells: {checked} cells checked, {} failed",
        failed.len()
    );
    for f in &failed {
        println!("wire_cells FAIL {f}");
    }
    assert_eq!(checked, 196, "the cells counted");
    assert!(
        failed.is_empty(),
        "{} of {checked} cells fail:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
