// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Gemini writer states thinking as Google's ADDITIVE `thoughtsTokenCount`, beside a
//! `candidatesTokenCount` that counts only the answer (ai.google.dev `UsageMetadata`: total =
//! prompt + candidates + thoughts + toolUsePrompt). It is the inverse of this plane's own Gemini
//! reader (`usage.rs`: Output = candidates + thoughts, Reasoning = thoughts).

use super::*;
use crate::codec::ir::{IrStreamEvent, IrUsage, IrUsageDetail};
use crate::codec_diagnostics::warnings;
use busbar_plugin_sdk::count::Count;
use serde_json::{json, Value};

fn native(usage: Value) -> Value {
    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "42"}]},
        "finishReason": "STOP"}], "usageMetadata": usage})
}

/// The buffered and the streamed `usageMetadata` the writer states for `usage`.
fn written(usage: &IrUsage) -> (Value, Value) {
    let mut resp = GeminiReader
        .read_response(
            crate::codec::test_host::HOST,
            &native(json!({"promptTokenCount": 1, "candidatesTokenCount": 1})),
        )
        .expect("read_response");
    resp.usage = usage.clone();
    let (buffered_writer, stream_writer) = (GeminiWriter::new(), GeminiWriter::new());
    let buffered = buffered_writer.write_response(crate::codec::test_host::HOST, &resp)
        ["usageMetadata"]
        .clone();
    let (_, frame) = stream_writer
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::MessageDelta {
                stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
                stop_sequence: None,
                usage: usage.clone(),
                stop_detail: None,
            },
        )
        .expect("terminal frame");
    (buffered, frame["usageMetadata"].clone())
}

fn read(usage: Value) -> IrUsage {
    GeminiReader
        .read_response(crate::codec::test_host::HOST, &native(usage))
        .expect("read_response")
        .usage
}

/// RED (caa30d9878): a native Gemini usage block, read and written back, lost its thinking term —
/// candidates 5 + thoughts 40 came back as candidates 45 with no `thoughtsTokenCount`.
#[test]
fn a_native_gemini_usage_block_round_trips_its_thoughts() {
    let usage = read(json!({"promptTokenCount": 10, "candidatesTokenCount": 5,
        "thoughtsTokenCount": 40, "totalTokenCount": 55}));
    assert_eq!(
        (usage.output_tokens, usage.detail.reasoning_tokens),
        (45, Some(40))
    );
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["candidatesTokenCount"], json!(5), "{um}");
        assert_eq!(um["thoughtsTokenCount"], json!(40), "{um}");
        assert_eq!(um["promptTokenCount"], json!(10), "{um}");
    }
    let (_, streamed) = written(&usage);
    assert_eq!(streamed["totalTokenCount"], json!(55), "{streamed}");
}

/// The exact path keeps a fractional output exact: 45.5 output with 40 reasoning is 5.5 + 40.
#[test]
fn an_exact_fractional_output_splits_exactly() {
    let usage = IrUsage {
        output_tokens: 45,
        detail: IrUsageDetail {
            reasoning_tokens: Some(40),
            exact_counts: Some(
                [("output".to_owned(), Count::from_micros(45_500_000))]
                    .into_iter()
                    .collect(),
            ),
            ..Default::default()
        },
        ..Default::default()
    };
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["candidatesTokenCount"].to_string(), "5.5", "{um}");
        assert_eq!(um["thoughtsTokenCount"], json!(40), "{um}");
    }
}

/// A refused output count stays `null`; the thinking term is still stated.
#[test]
fn a_refused_output_keeps_null_candidates_and_states_thoughts() {
    let usage = IrUsage {
        detail: IrUsageDetail {
            reasoning_tokens: Some(40),
            exact_counts: Some(Default::default()),
            refused_counts: vec!["candidatesTokenCount unreadable".into()],
            token_count_refusals: crate::codec::ir::TokenCountRefusals {
                output: true,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["candidatesTokenCount"], Value::Null, "{um}");
        assert_eq!(um["thoughtsTokenCount"], json!(40), "{um}");
    }
}

#[test]
fn responses_cache_ttl_partition_contributes_to_gemini_prompt_total() {
    let body = json!({"id": "resp_1", "model": "m", "status": "completed", "output": [],
        "usage": {
            "input_tokens": 12.25, "output_tokens": 2, "total_tokens": 14.25,
            "input_tokens_details": {
                "cached_tokens": 3, "cache_write_tokens": 7.25,
                "cache_write_tokens_details": {"ttl_30m_tokens": 3.25, "ttl_12h_tokens": 4}
            }
        }
    });
    let response = super::super::proto_codec::Protocol::responses()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read Responses usage");
    assert!(response.usage.detail.refused_counts.is_empty());
    assert!(!response
        .usage
        .detail
        .exact_counts
        .as_ref()
        .unwrap()
        .contains_key("cache_write"));
    for um in <[Value; 2]>::from(written(&response.usage)) {
        assert_eq!(um["promptTokenCount"].to_string(), "12.25", "{um}");
        assert_eq!(um["cachedContentTokenCount"], 3, "{um}");
    }
    let (_, streamed) = written(&response.usage);
    assert_eq!(streamed["totalTokenCount"].to_string(), "14.25");
}

#[test]
fn gemini_prompt_keeps_fractional_tool_use_in_its_own_bucket() {
    let usage = read(
        json!({"promptTokenCount": 3.5, "cachedContentTokenCount": 1.25,
        "candidatesTokenCount": 2, "toolUsePromptTokenCount": 2.25, "totalTokenCount": 7.75}),
    );
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["promptTokenCount"].to_string(), "3.5", "{um}");
        assert_eq!(um["toolUsePromptTokenCount"].to_string(), "2.25", "{um}");
    }
}

#[test]
fn gemini_prompt_distinguishes_refused_input_and_absent_counts() {
    for (wire, expected) in [
        (
            json!({"promptTokenCount": "unknown", "candidatesTokenCount": 2,
            "cachedContentTokenCount": 1}),
            Value::Null,
        ),
        (json!({"candidatesTokenCount": 2}), json!(0)),
        (
            json!({"promptTokenCount": 4, "candidatesTokenCount": "unknown"}),
            json!(4),
        ),
    ] {
        let usage = read(wire);
        for um in <[Value; 2]>::from(written(&usage)) {
            assert_eq!(um["promptTokenCount"], expected, "{um}");
        }
    }
}

#[test]
fn openai_refused_input_stays_null_on_gemini_egress() {
    let body = json!({
        "id": "chatcmpl-x", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
            "finish_reason": "stop"}],
        "usage": {"prompt_tokens": "unknown", "completion_tokens": 2}
    });
    let response = super::super::proto_codec::Protocol::openai()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read OpenAI response");
    assert!(!response.usage.detail.refused_counts.is_empty());
    for um in <[Value; 2]>::from(written(&response.usage)) {
        assert_eq!(um["promptTokenCount"], Value::Null, "{um}");
        assert_eq!(um["candidatesTokenCount"], 2, "{um}");
    }
}

#[test]
fn malformed_openai_stated_total_does_not_hide_valid_itemized_counts() {
    let body = json!({
        "id": "chatcmpl-x", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
            "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": "19"}
    });
    let response = super::super::proto_codec::Protocol::openai()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read OpenAI response");
    let gemini = super::super::proto_codec::Protocol::gemini();
    let buffered = gemini
        .writer()
        .write_response(crate::codec::test_host::HOST, &response);
    let (_, streamed) = written(&response.usage);
    for um in [&buffered["usageMetadata"], &streamed] {
        assert_eq!(um["promptTokenCount"], 11, "{um}");
        assert_eq!(um["candidatesTokenCount"], 7, "{um}");
        assert!(
            um.get("totalTokenCount").is_some_and(Value::is_null),
            "{um}"
        );
    }
    assert_eq!(
        billed_rows(&response.usage.to_token_usage()),
        vec![("input", 11), ("output", 7)]
    );
}

#[test]
fn non_object_responses_usage_refuses_both_gemini_counts() {
    let body = json!({"id": "resp_1", "model": "m", "status": "completed", "output": [],
        "usage": ["unknown"]});
    let response = super::super::proto_codec::Protocol::responses()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read Responses response");
    let gemini = super::super::proto_codec::Protocol::gemini();
    let buffered = gemini
        .writer()
        .write_response(crate::codec::test_host::HOST, &response);
    let (_, streamed) = written(&response.usage);
    for um in [&buffered["usageMetadata"], &streamed] {
        for field in [
            "promptTokenCount",
            "candidatesTokenCount",
            "totalTokenCount",
        ] {
            assert!(um.get(field).is_some_and(Value::is_null), "{um}");
        }
    }
    assert!(billed_rows(&response.usage.to_token_usage()).is_empty());
}

fn openai_usage_frame(
    translation: &mut crate::codec::proto_stream::StreamTranslate,
    usage: Value,
    terminal: bool,
) -> Value {
    let choices = if terminal {
        json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])
    } else {
        json!([])
    };
    let body = json!({"id": "chatcmpl-x", "object": "chat.completion.chunk",
        "model": "m", "choices": choices, "usage": usage});
    let frame = format!("data: {body}\n\n");
    let mut frames = translation.feed(crate::codec::test_host::HOST, frame.as_bytes());
    if terminal {
        // A Gemini caller's terminal usage is folded and written once, at the stream's end
        // (`StreamFraming::folds_terminal_usage`), as every live stream reaches it.
        frames.extend(translation.finish(crate::codec::test_host::HOST));
    }
    std::str::from_utf8(&frames)
        .expect("UTF-8 SSE")
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .find_map(|mut frame| frame.as_object_mut()?.remove("usageMetadata"))
        .expect("translated usage")
}

#[test]
fn openai_stream_total_refusal_persists_until_a_readable_total_arrives() {
    for (input, output) in [(11, 7), (0, 0)] {
        use crate::codec::proto_stream::StreamTranslate;

        let mut translation = StreamTranslate::new("gemini", "openai").expect("translator");
        let mut source = json!({"prompt_tokens": input, "completion_tokens": output,
            "total_tokens": "unknown"});
        let refused = openai_usage_frame(&mut translation, source.clone(), false);
        source.as_object_mut().unwrap().remove("total_tokens");
        let absent = openai_usage_frame(&mut translation, source.clone(), false);
        for usage in [refused, absent] {
            assert_eq!(usage["promptTokenCount"], input);
            assert_eq!(usage["candidatesTokenCount"], output);
            assert!(usage.get("totalTokenCount").is_some_and(Value::is_null));
        }
        // The refusal persists while no readable total has arrived ...
        let before = translation.usage().expect("usage before the repair");
        assert!(
            !before.detail.refused_counts.is_empty(),
            "the unreadable total stays refused: {before:?}"
        );
        source["total_tokens"] = json!(input + output);
        let repaired = openai_usage_frame(&mut translation, source, true);
        assert_eq!(repaired["totalTokenCount"], input + output);
        // ... and clears once one does: the counts were readable throughout, so the stated
        // cumulative total supersedes the refusal (91e91b32 clears openai_total_refusal).
        let billed = translation.usage().unwrap();
        assert_eq!(billed.detail.usage_identity_note, None);
        assert!(
            billed.detail.refused_counts.is_empty(),
            "the readable total clears the refusal: {billed:?}"
        );
    }
}

#[test]
fn openai_stream_clears_derived_usage_when_a_total_or_its_input_becomes_unusable() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use crate::codec::proto_stream::StreamTranslate;

    for (unusable, expected) in [
        (
            json!({"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": "7",
                "prompt_tokens_details": {"cached_tokens": 2}}),
            vec![("input", 3), ("output", 2), ("cache_read", 2)],
        ),
        (
            json!({"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7,
                "prompt_tokens_details": {"cached_tokens": 9, "cache_write_tokens": 0}}),
            vec![("output", 2)],
        ),
    ] {
        let mut translation = StreamTranslate::new("gemini", "openai").expect("translator");
        let initial = json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 10,
            "prompt_tokens_details": {"cached_tokens": 2}});
        openai_usage_frame(&mut translation, initial, false);
        let before = translation.usage().unwrap();
        assert!(before.detail.usage_identity_note.is_some());
        assert!(billed_rows(&before.to_token_usage()).contains(&(UNITEMIZED_TOKENS_CLASS, 4)));

        let wire = openai_usage_frame(&mut translation, unusable, true);
        assert!(wire.get("totalTokenCount").is_some_and(Value::is_null));
        let after = translation.usage().unwrap();
        assert_eq!(after.detail.usage_identity_note, None);
        assert_eq!(billed_rows(&after.to_token_usage()), expected);
        assert!(!after
            .to_token_usage()
            .open_units
            .contains_key(UNITEMIZED_TOKENS_CLASS));
    }
}

#[test]
fn anthropic_cache_count_refusals_leave_the_gemini_prompt_unknown() {
    for (source, prompt, candidates) in [
        (
            json!({"cache_read_input_tokens": "unknown", "cache_creation_input_tokens": 3}),
            Value::Null,
            json!(2),
        ),
        (
            json!({"cache_read_input_tokens": 4, "cache_creation_input_tokens": "unknown"}),
            Value::Null,
            json!(2),
        ),
        (
            json!({"cache_read_input_tokens": 4, "cache_creation_input_tokens": 3,
            "output_tokens": "unknown"}),
            json!(12),
            Value::Null,
        ),
        (json!({"output_tokens": "unknown"}), json!(5), Value::Null),
    ] {
        let mut body = json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 5, "output_tokens": 2}
        });
        body["usage"]
            .as_object_mut()
            .unwrap()
            .extend(source.as_object().unwrap().clone());
        let response = super::super::proto_codec::Protocol::anthropic()
            .reader()
            .read_response(crate::codec::test_host::HOST, &body)
            .expect("read Anthropic response");
        assert!(!response.usage.detail.refused_counts.is_empty());
        for um in <[Value; 2]>::from(written(&response.usage)) {
            assert_eq!(um["promptTokenCount"], prompt, "{um}");
            assert_eq!(um["candidatesTokenCount"], candidates, "{um}");
        }
    }
}

#[test]
fn anthropic_stream_updates_each_prompt_count_independently() {
    for (start, intermediate, terminal, expected) in [
        (
            json!({"input_tokens": "unknown"}),
            None,
            json!({"input_tokens": 5}),
            json!(5),
        ),
        (
            json!({"input_tokens": "unknown"}),
            Some(json!({"input_tokens": 5})),
            json!({}),
            json!(5),
        ),
        (
            json!({"input_tokens": 5, "cache_read_input_tokens": "unknown"}),
            None,
            json!({"input_tokens": 8}),
            Value::Null,
        ),
        (
            json!({"input_tokens": 5, "cache_read_input_tokens": "unknown"}),
            None,
            json!({"cache_read_input_tokens": 3}),
            json!(8),
        ),
        (
            json!({"input_tokens": 5, "cache_creation_input_tokens": "unknown"}),
            None,
            json!({"cache_read_input_tokens": 3}),
            Value::Null,
        ),
        (
            json!({"input_tokens": 5, "cache_creation_input_tokens": "unknown"}),
            None,
            json!({"cache_creation_input_tokens": 0}),
            json!(5),
        ),
        (
            json!({"input_tokens": 5, "cache_read_input_tokens": 3}),
            None,
            json!({"cache_read_input_tokens": "unknown"}),
            Value::Null,
        ),
    ] {
        let (gemini, _) = anthropic_gemini_usage(start, intermediate, terminal);
        assert_eq!(gemini["promptTokenCount"], expected, "{gemini}");
    }
}

fn anthropic_gemini_usage(
    start: Value,
    intermediate: Option<Value>,
    terminal: Value,
) -> (Value, busbar_plugin_sdk::billing::TokenUsage) {
    use crate::codec::proto_stream::StreamTranslate;

    let start = json!({"type": "message_start",
        "message": {"role": "assistant", "usage": start}});
    let mut backend_frames = vec![("message_start", start)];
    if let Some(intermediate) = intermediate {
        backend_frames.push((
            "message_delta",
            json!({
                "type": "message_delta", "delta": {}, "usage": intermediate
            }),
        ));
    }
    backend_frames.push((
        "message_delta",
        json!({"type": "message_delta",
        "delta": {"stop_reason": "end_turn"}, "usage": terminal}),
    ));
    backend_frames.push(("message_stop", json!({"type": "message_stop"})));

    let mut translation = StreamTranslate::new("gemini", "anthropic").expect("translator");
    let host = crate::codec::test_host::HOST;
    let mut frames = Vec::new();
    for (event, body) in backend_frames {
        let sse = format!("event: {event}\ndata: {body}\n\n");
        frames.extend(translation.feed(host, sse.as_bytes()));
    }
    frames.extend(translation.finish(host));
    let wire = String::from_utf8(frames).expect("UTF-8 SSE");
    let terminal = wire
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .rfind(|frame| frame["candidates"][0]["finishReason"] == "STOP")
        .expect("Gemini terminal frame");
    let billed = translation.usage().expect("stream usage").to_token_usage();
    (terminal["usageMetadata"].clone(), billed)
}

fn billed_rows(usage: &busbar_plugin_sdk::billing::TokenUsage) -> Vec<(&'static str, u64)> {
    let usage = crate::exchange::reply::Units::of(Some(usage), Default::default());
    crate::plane::usage_rows(&usage)
        .into_iter()
        .map(|row| (row.class, row.total_micros / crate::ledger::MICROS))
        .collect()
}

#[test]
fn anthropic_cache_refusal_displaces_known_cache_in_wire_and_billing() {
    let start = json!({"input_tokens": 5, "cache_read_input_tokens": 3});
    let (wire, billed) = anthropic_gemini_usage(
        start,
        Some(json!({"cache_read_input_tokens": "unknown"})),
        json!({"output_tokens": 2}),
    );
    assert_eq!(
        wire,
        json!({"promptTokenCount": null, "cachedContentTokenCount": null,
        "candidatesTokenCount": 2, "totalTokenCount": null})
    );
    assert_eq!(
        (billed.input, billed.cache_read, billed.output),
        (5, None, 2)
    );
    assert_eq!(billed_rows(&billed), vec![("input", 5), ("output", 2)]);
    let exact = billed.exact_counts.unwrap();
    assert_eq!(exact.get("input"), Some(&Count::from(5_u64)));
    assert_eq!(exact.get("output"), Some(&Count::from(2_u64)));
    assert!(!exact.contains_key("cache_read"));
    assert!(!billed.refused_counts.is_empty());
}

#[test]
fn anthropic_zero_counts_replace_refused_cache_and_previously_known_input() {
    let start = json!({"input_tokens": 5, "cache_read_input_tokens": 3});
    let (wire, billed) = anthropic_gemini_usage(
        start,
        Some(json!({"cache_read_input_tokens": "unknown"})),
        json!({"input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 2}),
    );
    assert_eq!(
        wire,
        json!({"promptTokenCount": 0, "cachedContentTokenCount": 0,
        "candidatesTokenCount": 2, "totalTokenCount": 2})
    );
    assert_eq!(
        (billed.input, billed.cache_read, billed.output),
        (0, Some(0), 2)
    );
    assert_eq!(
        billed_rows(&billed),
        vec![("input", 0), ("output", 2), ("cache_read", 0)]
    );
    let exact = billed.exact_counts.unwrap();
    assert_eq!(exact.get("input"), Some(&Count::ZERO));
    assert_eq!(exact.get("cache_read"), Some(&Count::ZERO));
    assert_eq!(exact.get("output"), Some(&Count::from(2_u64)));
}

#[test]
fn anthropic_input_and_cache_write_refusals_displace_prior_charges() {
    let start = json!({"input_tokens": 5, "cache_read_input_tokens": 3,
        "cache_creation_input_tokens": 4});
    let (wire, billed) = anthropic_gemini_usage(
        start,
        None,
        json!({"input_tokens": "unknown", "cache_creation_input_tokens": "unknown", "output_tokens": 2}),
    );
    assert_eq!(
        wire,
        json!({"promptTokenCount": null, "cachedContentTokenCount": 3,
        "candidatesTokenCount": 2, "totalTokenCount": null})
    );
    assert_eq!(
        (
            billed.input,
            billed.cache_read,
            billed.cache_creation,
            billed.output
        ),
        (0, Some(3), None, 2)
    );
    assert_eq!(billed_rows(&billed), vec![("output", 2), ("cache_read", 3)]);
    let exact = billed.exact_counts.unwrap();
    assert_eq!(exact.get("cache_read"), Some(&Count::from(3_u64)));
    assert_eq!(exact.get("output"), Some(&Count::from(2_u64)));
    assert!(!exact.contains_key("input") && !exact.contains_key("cache_write"));
}

#[test]
fn exact_tool_use_is_never_subtracted_from_the_prompt() {
    // The tool-use term is its own class beside the prompt (UNITS-COUNT-DRIFT C1), never inside
    // input: writing it back never takes it out of input or the cached prompt tokens.
    let mut usage = read(json!({"promptTokenCount": 10, "cachedContentTokenCount": 8,
        "candidatesTokenCount": 2}));
    usage.detail.exact_tool_use_prompt_tokens = Some(Count::from(3_u64));
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["promptTokenCount"], 10, "{um}");
        assert_eq!(um["cachedContentTokenCount"], 8, "{um}");
        assert_eq!(um["toolUsePromptTokenCount"], 3, "{um}");
    }
}

/// Reasoning above output: no split is written, so the block stays additive and a Gemini reader
/// (this plane's own included) reads back exactly the output held — never `output + reasoning`.
#[test]
fn reasoning_above_output_writes_no_split_and_warns_once() {
    let usage = IrUsage {
        input_tokens: 3,
        output_tokens: 10,
        detail: IrUsageDetail {
            reasoning_tokens: Some(40),
            ..Default::default()
        },
        ..Default::default()
    };
    let before = usage.to_token_usage();
    let (cap, sub) = warnings();
    let (buffered, streamed) = crate::codec_diagnostics::with_default(&sub, || written(&usage));
    for um in [&buffered, &streamed] {
        assert_eq!(um["candidatesTokenCount"], json!(10), "{um}");
        assert!(um.get("thoughtsTokenCount").is_none(), "{um}");
    }
    let split_warns = cap
        .lock()
        .unwrap()
        .iter()
        .filter(|d| d.message.starts_with("usage reasoning exceeds output"))
        .count();
    assert_eq!(
        split_warns, 2,
        "one warn per written block (buffered, streamed)"
    );
    assert_eq!(usage.to_token_usage(), before, "billing is untouched");
    assert!(usage.detail.usage_identity_note.is_none());

    let back = read(streamed);
    assert_eq!(back.output_tokens, 10);
    assert!(back.detail.usage_identity_note.is_none(), "{back:?}");
    assert_eq!(back.to_token_usage().open_units, before.open_units);
}

/// A fractional reasoning count is kept out of the split at the reader, which says so once; the
/// writer then states the whole output as candidates and no thoughts.
#[test]
fn fractional_reasoning_is_noted_at_the_reader_and_not_split() {
    let (cap, sub) = warnings();
    let usage = crate::codec_diagnostics::with_default(&sub, || {
        read(json!({"promptTokenCount": 10, "candidatesTokenCount": 5,
            "thoughtsTokenCount": 40.5, "totalTokenCount": 55.5}))
    });
    assert_eq!(usage.detail.reasoning_tokens, None);
    let noted = cap
        .lock()
        .unwrap()
        .iter()
        .filter(|d| {
            d.message
                .starts_with("reasoning count is not a whole number")
        })
        .count();
    assert_eq!(noted, 1);
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["candidatesTokenCount"].to_string(), "45.5", "{um}");
        assert!(um.get("thoughtsTokenCount").is_none(), "{um}");
    }
}
