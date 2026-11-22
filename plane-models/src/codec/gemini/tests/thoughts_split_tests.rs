// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Gemini writer states thinking as Google's ADDITIVE `thoughtsTokenCount`, beside a
//! `candidatesTokenCount` that counts only the answer (ai.google.dev `UsageMetadata`: total =
//! prompt + candidates + thoughts + toolUsePrompt). It is the inverse of this plane's own Gemini
//! reader (`usage.rs`: Output = candidates + thoughts, Reasoning = thoughts).

use super::*;
use crate::codec::ir::{IrStreamEvent, IrUsage, IrUsageDetail};
use crate::codec_diagnostics::warnings;
use busbar_contract::Count;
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
            ..Default::default()
        },
        ..Default::default()
    };
    for um in <[Value; 2]>::from(written(&usage)) {
        assert_eq!(um["candidatesTokenCount"], Value::Null, "{um}");
        assert_eq!(um["thoughtsTokenCount"], json!(40), "{um}");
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
    let (buffered, streamed) = tracing::dispatcher::with_default(&sub, || written(&usage));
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
    let usage = tracing::dispatcher::with_default(&sub, || {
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
