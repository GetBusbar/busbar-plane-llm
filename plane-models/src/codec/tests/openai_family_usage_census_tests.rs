// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Every OpenAI Chat and Responses usage count declared in its pinned wire lock is ledgered,
//! a declared slice, or the checked stated total (unitemized remainder ledgered as
//! `unitemized_tokens`).

use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
use crate::codec::ir::{IrStreamEvent, IrUsage, StreamDecodeState};
use crate::codec::proto_codec::protocol_for;
use crate::codec::test_host::HOST;
use crate::codec::usage_census::{bump, ledgered, lock_counts, slot};
use crate::codec_diagnostics::{diagnostic_texts, warnings};
use busbar_plugin_sdk::billing::TokenUsage;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug)]
enum Class {
    Ledgered(i64, i64, i64, i64),
    SliceOf(&'static str),
    StatedTotal,
}

const OPENAI_COUNT_CLASSES: &[(&str, Class)] = &[
    ("prompt_tokens", Class::Ledgered(1, 0, 0, 0)),
    (
        "prompt_tokens_details.cached_tokens",
        Class::Ledgered(-1, 1, 0, 0),
    ),
    (
        "prompt_tokens_details.cache_write_tokens",
        Class::Ledgered(-1, 0, 1, 0),
    ),
    (
        "prompt_tokens_details.audio_tokens",
        Class::SliceOf("prompt_tokens"),
    ),
    (
        "prompt_tokens_details.image_tokens",
        Class::SliceOf("prompt_tokens"),
    ),
    (
        "prompt_tokens_details.text_tokens",
        Class::SliceOf("prompt_tokens"),
    ),
    ("completion_tokens", Class::Ledgered(0, 0, 0, 1)),
    (
        "completion_tokens_details.reasoning_tokens",
        Class::SliceOf("completion_tokens"),
    ),
    (
        "completion_tokens_details.audio_tokens",
        Class::SliceOf("completion_tokens"),
    ),
    (
        "completion_tokens_details.text_tokens",
        Class::SliceOf("completion_tokens"),
    ),
    (
        "completion_tokens_details.accepted_prediction_tokens",
        Class::SliceOf("completion_tokens"),
    ),
    (
        "completion_tokens_details.rejected_prediction_tokens",
        Class::SliceOf("completion_tokens"),
    ),
    ("total_tokens", Class::StatedTotal),
];

const RESPONSES_COUNT_CLASSES: &[(&str, Class)] = &[
    ("input_tokens", Class::Ledgered(1, 0, 0, 0)),
    (
        "input_tokens_details.cached_tokens",
        Class::Ledgered(-1, 1, 0, 0),
    ),
    (
        "input_tokens_details.cache_write_tokens",
        Class::Ledgered(-1, 0, 1, 0),
    ),
    ("output_tokens", Class::Ledgered(0, 0, 0, 1)),
    (
        "output_tokens_details.reasoning_tokens",
        Class::SliceOf("output_tokens"),
    ),
    ("total_tokens", Class::StatedTotal),
];

type Units = (i64, i64, i64, i64);
type Note = Option<(u64, u64, i64)>;

fn units(u: &TokenUsage) -> Units {
    let n = |x: u64| i64::try_from(x).expect("small fixture");
    (
        n(u.input),
        n(u.cache_read.unwrap_or(0)),
        n(u.cache_creation.unwrap_or(0)),
        n(u.output),
    )
}

fn unitemized(u: &TokenUsage) -> u64 {
    let l = ledgered(u);
    u64::try_from(l[slot(UNITEMIZED_TOKENS_CLASS)]).expect("a count")
}

fn note_of(u: &IrUsage) -> Note {
    u.detail
        .usage_identity_note
        .as_ref()
        .map(|n| (n.reported_total, n.summed_total, n.unaccounted))
}

fn read_all_paths(dialect: &str, usage: &Value) -> [(Units, Note, u64); 3] {
    let reader_proto = protocol_for(dialect).unwrap();
    let reader = reader_proto.reader();
    let (body, event_type, stream_frame) = if dialect == "openai" {
        (
            json!({
                "id": "chatcmpl-census", "object": "chat.completion", "created": 1u64, "model": "gpt-4o",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
                "usage": usage
            }),
            "",
            json!({
                "id": "chatcmpl-census", "object": "chat.completion.chunk", "created": 1u64, "model": "gpt-4o",
                "choices": [], "usage": usage
            }),
        )
    } else {
        (
            json!({
                "id": "resp_census", "object": "response", "created_at": 1_700_000_000_u64,
                "status": "completed", "model": "gpt-4o",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hi"}]}],
                "usage": usage
            }),
            "response.completed",
            json!({"response": {"status": "completed", "usage": usage}}),
        )
    };
    let buffered = reader.read_response(HOST, &body).expect("read").usage;
    let streamed = reader
        .read_response_events(
            HOST,
            event_type,
            &stream_frame,
            &mut StreamDecodeState::default(),
        )
        .into_iter()
        .find_map(|e| match e {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("stream frame emits a MessageDelta");
    let recovered = reader
        .recover_truncated_usage(body.to_string().as_bytes())
        .expect("trailing usage is recoverable");
    let bt = buffered.to_token_usage();
    let st = streamed.to_token_usage();
    [
        (units(&bt), note_of(&buffered), unitemized(&bt)),
        (units(&st), note_of(&streamed), unitemized(&st)),
        (units(&recovered), None, unitemized(&recovered)),
    ]
}

#[test]
fn every_openai_family_usage_count_in_the_wire_lock_is_ledgered_or_a_declared_slice() {
    let dialects = [
        (
            "openai",
            OPENAI_COUNT_CLASSES,
            true,
            json!({"prompt_tokens": 1000, "completion_tokens": 100, "total_tokens": 1100}),
        ),
        (
            "responses",
            RESPONSES_COUNT_CLASSES,
            false,
            json!({"input_tokens": 1000, "output_tokens": 100, "total_tokens": 1100}),
        ),
    ];

    for (dialect, table, check_stream_lock, base) in dialects {
        let counts = lock_counts(dialect, "response", "usage.");
        if check_stream_lock {
            let mut streamed = lock_counts(dialect, "stream", "usage.");
            let mut sorted = counts.clone();
            sorted.sort();
            streamed.sort();
            assert_eq!(
                sorted, streamed,
                "{dialect}: stream counts match response counts"
            );
        }
        assert_eq!(
            counts.len(),
            table.len(),
            "{dialect}: wire lock counts {counts:?} each need one class"
        );
        let before = read_all_paths(dialect, &base);
        for (path, (_, note, _)) in ["buffered", "streamed", "truncated"].iter().zip(&before) {
            assert_eq!(*note, None, "{dialect}/{path}: base usage reconciles");
        }
        for field in &counts {
            let class = table
                .iter()
                .find(|(f, _)| f == field)
                .map(|(_, c)| *c)
                .unwrap_or_else(|| panic!("{dialect}: `usage.{field}` has no class"));
            let mut usage = base.clone();
            bump(&mut usage, field, 7);
            let (moved, gap, remainder) = match class {
                Class::Ledgered(di, dc, dw, dout) => {
                    let adds = u64::try_from(di + dc + dw + dout).expect("non-negative");
                    bump(&mut usage, "total_tokens", 7 * adds);
                    ((7 * di, 7 * dc, 7 * dw, 7 * dout), None, 0)
                }
                Class::SliceOf(parent) => {
                    assert!(
                        table
                            .iter()
                            .any(|(f, c)| *f == parent && matches!(c, Class::Ledgered(..))),
                        "{dialect}: `{field}` slice of `{parent}` must be ledgered"
                    );
                    ((0, 0, 0, 0), None, 0)
                }
                Class::StatedTotal => ((0, 0, 0, 0), Some((1107, 1100, 7)), 7),
            };
            let after = read_all_paths(dialect, &usage);
            for (path, ((b, _, br), (a, note, ar))) in ["buffered", "streamed", "truncated"]
                .iter()
                .zip(before.iter().zip(after.iter()))
            {
                assert_eq!(
                    (a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3),
                    moved,
                    "{dialect}/{path}: 7 more `{field}`"
                );
                assert_eq!(ar - br, remainder, "{dialect}/{path}: 7 more `{field}`");
                if *path != "truncated" {
                    assert_eq!(*note, gap, "{dialect}/{path}: 7 more `{field}`");
                }
            }
        }
    }
}

#[test]
fn openai_family_total_above_ledgered_classes_ledgers_unitemized_tokens() {
    let cases = [
        (
            "openai",
            json!({
                "prompt_tokens": 10, "completion_tokens": 5,
                "completion_tokens_details": {"reasoning_tokens": 20}, "total_tokens": 35
            }),
        ),
        (
            "responses",
            json!({
                "input_tokens": 10, "output_tokens": 5,
                "output_tokens_details": {"reasoning_tokens": 20}, "total_tokens": 35
            }),
        ),
    ];

    for (dialect, usage) in cases {
        let (cap, subscriber) = warnings();
        let read =
            crate::codec_diagnostics::with_default(&subscriber, || read_all_paths(dialect, &usage));
        for (path, (u, note, remainder)) in ["buffered", "streamed"].iter().zip(&read) {
            assert_eq!(*u, (10, 0, 0, 5), "{dialect}/{path}");
            assert_eq!(*note, Some((35, 15, 20)), "{dialect}/{path}");
            assert_eq!(*remainder, 20, "{dialect}/{path}");
        }
        assert_eq!(read[2].0, (10, 0, 0, 5), "{dialect}/truncated");
        let logs = diagnostic_texts(&cap);
        assert!(
            logs.iter().any(|e| e.contains("usage does not reconcile"))
                && logs.iter().any(|e| e.contains("unaccounted=20")),
            "{dialect}: gap must be WARN-logged: {logs:?}"
        );
    }
}
