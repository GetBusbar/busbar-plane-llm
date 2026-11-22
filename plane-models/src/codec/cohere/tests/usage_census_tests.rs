// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cohere billed usage counts and their classes.

use super::*;
use crate::codec::usage_census::{
    at, bump, class_of, ledgered, lock_counts, moved, slot, Ledgered, CR, IN, NONE, OUT,
};

/// Which turn a count is measured on: one that reports the `billed_units` bucket beside the raw
/// `tokens`, or one that reports the raw `tokens` alone. A billed turn ledgers `billed_units`, the
/// counts Cohere invoices; a raw turn ledgers its raw `tokens`, less the cache hit.
#[derive(Clone, Copy)]
enum Turn {
    /// Raw `tokens`, the cache hit and every `billed_units` count.
    Billed,
    /// Raw `tokens` and the cache hit only.
    Raw,
}

/// What each Cohere `usage` count IS, as the move one more of it makes on the ledgered units
/// (the four token tiers and every open class), and the turn it is measured on.
const COHERE_COUNT_CLASSES: &[(&str, (Turn, Ledgered))] = &[
    ("tokens.input_tokens", (Turn::Raw, at(IN, 1))),
    ("tokens.output_tokens", (Turn::Raw, at(OUT, 1))),
    (
        "cached_tokens",
        (Turn::Raw, {
            let mut movement = at(IN, -1);
            movement[CR] = 1;
            movement
        }),
    ),
    ("billed_units.input_tokens", (Turn::Billed, at(IN, 1))),
    ("billed_units.output_tokens", (Turn::Billed, at(OUT, 1))),
    (
        "billed_units.search_units",
        (Turn::Billed, at(slot("search_units"), 1)),
    ),
    (
        "billed_units.classifications",
        (Turn::Billed, at(slot("classifications"), 1)),
    ),
];

/// The raw and cache counts of a BILLED turn: each moves nothing, because `billed_units` is the
/// whole invoiced quantity there (Cohere prices no cache tier). The pin that a raw or cache count
/// can never add to a billed turn.
const COHERE_BILLED_TURN_RAW_COUNTS: &[(&str, Ledgered)] = &[
    ("tokens.input_tokens", NONE),
    ("tokens.output_tokens", NONE),
    ("cached_tokens", NONE),
];

fn base_usage(turn: Turn) -> serde_json::Value {
    match turn {
        Turn::Billed => serde_json::json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "cached_tokens": 50,
            "billed_units": {"input_tokens": 940, "output_tokens": 90,
                             "search_units": 2, "classifications": 1}
        }),
        Turn::Raw => serde_json::json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "cached_tokens": 50
        }),
    }
}

/// The buffered read and the truncated-body recovery of one response carrying `usage`.
fn buffered_and_truncated(usage: &serde_json::Value) -> [Ledgered; 2] {
    let body = serde_json::json!({
        "id": "c1",
        "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
        "usage": usage
    });
    let buffered = CohereReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read")
        .usage
        .to_token_usage();
    let recovered = CohereReader
        .recover_truncated_usage(body.to_string().as_bytes())
        .expect("the trailing usage is recoverable");
    [ledgered(&buffered), ledgered(&recovered)]
}

/// The stream tap of a same-dialect stream whose `message-end` carries `usage`.
fn streamed(usage: &serde_json::Value) -> Ledgered {
    let mut t = crate::codec::proto_stream::StreamTranslate::new_same_proto("cohere")
        .expect("same-proto translator");
    let end = serde_json::json!({
        "type": "message-end",
        "delta": {"finish_reason": "COMPLETE", "usage": usage}
    });
    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"data: {\"type\":\"message-start\",\"id\":\"m\"}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"hi\"}}}}\n\n",
    );
    let _ = t.feed(
        crate::codec::test_host::HOST,
        format!("data: {end}\n\n").as_bytes(),
    );
    let _ = t.finish(crate::codec::test_host::HOST);
    ledgered(&t.usage().expect("the tap captured usage").to_token_usage())
}

#[test]
fn every_usage_count_in_the_wire_lock_is_ledgered_in_its_class() {
    let response = lock_counts("cohere", "response", "usage.");
    assert_eq!(
        response.len(),
        COHERE_COUNT_CLASSES.len(),
        "the lock's usage counts {response:?} each need exactly one class"
    );
    for field in &response {
        let (turn, class) = class_of(COHERE_COUNT_CLASSES, field, "usage");
        let before = buffered_and_truncated(&base_usage(turn));
        let mut usage = base_usage(turn);
        bump(&mut usage, field, 7);
        let after = buffered_and_truncated(&usage);
        for (path, (a, b)) in ["buffered", "truncated"]
            .iter()
            .zip(after.iter().zip(before.iter()))
        {
            assert_eq!(
                moved(*a, *b),
                class.map(|c| 7 * c),
                "{path}: 7 more `usage.{field}` must move (input, output, cache read, cache write, \
                 every open class) by its class"
            );
        }
    }

    let stream = lock_counts("cohere", "stream", "type=message-end.delta.usage.");
    assert_eq!(
        stream.len(),
        COHERE_COUNT_CLASSES.len(),
        "the stream lock's usage counts {stream:?} each need exactly one class"
    );
    for field in &stream {
        let (turn, class) = class_of(COHERE_COUNT_CLASSES, field, "message-end.delta.usage");
        let before = streamed(&base_usage(turn));
        let mut usage = base_usage(turn);
        bump(&mut usage, field, 7);
        assert_eq!(
            moved(streamed(&usage), before),
            class.map(|c| 7 * c),
            "stream: 7 more `message-end.delta.usage.{field}` must move (input, output, cache read, \
             cache write, every open class) by its class"
        );
    }
}

/// On a billed turn, 7 more raw `tokens` or `cached_tokens` move nothing on any read path.
#[test]
fn a_billed_turns_raw_and_cache_counts_never_move_the_ledger() {
    for &(field, class) in COHERE_BILLED_TURN_RAW_COUNTS {
        let before = buffered_and_truncated(&base_usage(Turn::Billed));
        let stream_before = streamed(&base_usage(Turn::Billed));
        let mut usage = base_usage(Turn::Billed);
        bump(&mut usage, field, 7);
        let after = buffered_and_truncated(&usage);
        for (path, (a, b)) in ["buffered", "truncated"]
            .iter()
            .zip(after.iter().zip(before.iter()))
        {
            assert_eq!(moved(*a, *b), class, "{path}: billed turn `usage.{field}`");
        }
        assert_eq!(
            moved(streamed(&usage), stream_before),
            class,
            "stream: billed turn `usage.{field}`"
        );
    }
}

/// A chat's billed search units reach the ledger as `search_units` and its billed classifications
/// as `classifications`, one line each, on every read path (owner LEDGER-100).
#[test]
fn chat_search_units_and_classifications_each_ledger_one_line() {
    let usage = base_usage(Turn::Billed);
    let [buffered, truncated] = buffered_and_truncated(&usage);
    let streamed = streamed(&usage);
    for (path, l) in [
        ("buffered", buffered),
        ("truncated", truncated),
        ("stream", streamed),
    ] {
        assert_eq!(
            l[slot("search_units")],
            2,
            "{path}: 2 search units ledgered"
        );
        assert_eq!(
            l[slot("classifications")],
            1,
            "{path}: 1 classification ledgered"
        );
        let lines = l[4..].iter().filter(|n| **n != 0).count();
        assert_eq!(lines, 2, "{path}: one line per open class: {l:?}");
    }
}
