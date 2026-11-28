// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! UNITS-COUNT-DRIFT C2/C3 (binding, A-33a): THE COUNT EXCEPTIONS. For one wire usage per protocol
//! the two releases judged by the drift note (pm/designs/UNITS-COUNT-DRIFT.md) disagree on, the
//! counts 1.6.0 ledgers (this plane's real readers, the exact class map it states to core) are
//! compared class by class with the counts the v1.5.5 reader took from the same bytes. The set of
//! (protocol, class) cells that differ must EQUAL [`COUNT_EXCEPTIONS`]: a new drift fails, and so does
//! an exception that no longer differs.
//!
//! v1.5.5 readers (engine tag v1.5.5):
//! - gemini `crates/busbar/src/proto/gemini/mod.rs` `gemini_usage`: input = promptTokenCount -
//!   cachedContentTokenCount, cache_read = cachedContentTokenCount, output = candidatesTokenCount +
//!   thoughtsTokenCount; `toolUsePromptTokenCount` is never read.
//! - cohere chat `crates/busbar/src/proto/cohere/reader.rs` (buffered, ~966): input =
//!   tokens.input_tokens, output = tokens.output_tokens; `billed_units` is not read on chat
//!   (search_units only on embed/rerank; classifications nowhere).

use crate::codec::proto_codec::Protocol;
use std::collections::BTreeMap;

/// The (protocol, class) cells 1.6.0 counts differently from 1.5.5 for the same traffic, each kept by
/// ruling, with why.
const COUNT_EXCEPTIONS: &[(&str, &str, &str)] = &[
    (
        "gemini",
        "tool_use_prompt_tokens",
        "its own price-optional class (COUNT-DRIFT C1): metered, unpriced by default, so the bill is \
         1.5.5's; input stays 1.5.5's count",
    ),
    (
        "cohere",
        "input",
        "billed_units.input_tokens, what Cohere invoices (docs.cohere.com/reference/chat)",
    ),
    (
        "cohere",
        "output",
        "billed_units.output_tokens, what Cohere invoices",
    ),
    (
        "cohere",
        "search_units",
        "chat billed_units.search_units: 1.5.5 read it on embed/rerank only (C3)",
    ),
    (
        "cohere",
        "classifications",
        "chat billed_units.classifications: 1.5.5 read none; its own price-optional class (C3), \
         unpriced it bills nothing",
    ),
];

/// The whole-number class map a ledgered usage states (every count here is a whole number).
fn counted(t: &busbar_plugin_sdk::billing::TokenUsage) -> BTreeMap<String, u64> {
    assert!(t.refused_counts.is_empty(), "{t:?}");
    t.exact_counts
        .as_ref()
        .expect("an exact producer")
        .iter()
        .map(|(class, n)| {
            assert_eq!(n.micros() % 1_000_000, 0, "{class}: whole");
            (
                class.clone(),
                u64::try_from(n.micros() / 1_000_000).expect("small fixture"),
            )
        })
        .filter(|(_, n)| *n != 0)
        .collect()
}

fn gemini_1_6() -> BTreeMap<String, u64> {
    let body = serde_json::json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": 120,
            "cachedContentTokenCount": 20,
            "candidatesTokenCount": 30,
            "thoughtsTokenCount": 10,
            "toolUsePromptTokenCount": 32,
            "totalTokenCount": 192
        }
    });
    let ir = Protocol::gemini()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read");
    counted(&ir.usage.to_token_usage())
}

/// v1.5.5 `gemini_usage` on the same `usageMetadata`.
const GEMINI_1_5_5: &[(&str, u64)] = &[("input", 100), ("cache_read", 20), ("output", 40)];

fn cohere_1_6() -> BTreeMap<String, u64> {
    let body = serde_json::json!({
        "id": "c1",
        "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
        "usage": {
            "billed_units": {
                "input_tokens": 8,
                "output_tokens": 5,
                "search_units": 1,
                "classifications": 2
            },
            "tokens": {"input_tokens": 12, "output_tokens": 6}
        }
    });
    let ir = Protocol::cohere()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read");
    counted(&ir.usage.to_token_usage())
}

/// v1.5.5 cohere chat on the same `usage`.
const COHERE_1_5_5: &[(&str, u64)] = &[("input", 12), ("output", 6)];

#[test]
fn the_counts_that_differ_from_1_5_5_are_exactly_the_count_exceptions() {
    let mut differ: Vec<(String, String)> = Vec::new();
    for (protocol, now, then) in [
        ("gemini", gemini_1_6(), GEMINI_1_5_5),
        ("cohere", cohere_1_6(), COHERE_1_5_5),
    ] {
        let then: BTreeMap<String, u64> = then
            .iter()
            .map(|&(class, n)| (class.to_owned(), n))
            .collect();
        let classes: std::collections::BTreeSet<&String> = now.keys().chain(then.keys()).collect();
        for class in classes {
            if now.get(class) != then.get(class) {
                differ.push((protocol.to_owned(), class.clone()));
            }
        }
    }
    let mut want: Vec<(String, String)> = COUNT_EXCEPTIONS
        .iter()
        .map(|&(protocol, class, _)| (protocol.to_owned(), class.to_owned()))
        .collect();
    differ.sort();
    want.sort();
    assert_eq!(
        differ, want,
        "the (protocol, class) cells 1.6.0 counts differently from 1.5.5 must equal COUNT_EXCEPTIONS"
    );
}

/// THE NAMED GEMINI GOLDEN: with `toolUsePromptTokenCount` present, every price-required class
/// counts what 1.5.5 counted; the tool-use tokens are only in their own class.
#[test]
fn a_gemini_turn_with_tool_use_tokens_counts_input_output_and_cache_as_1_5_5() {
    let now = gemini_1_6();
    for &(class, n) in GEMINI_1_5_5 {
        assert_eq!(now.get(class), Some(&n), "{class}: {now:?}");
    }
    assert_eq!(now.get("tool_use_prompt_tokens"), Some(&32), "{now:?}");
    assert_eq!(now.len(), GEMINI_1_5_5.len() + 1, "{now:?}");
}
