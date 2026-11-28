// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A Cohere turn ledgers what Cohere invoices. `billed_units.{input,output}_tokens` is "the number
//! of billed input tokens" (docs.cohere.com/reference/chat), and Cohere prices only billed input
//! and output (docs.cohere.com/docs/how-does-cohere-pricing-work): on a billed turn the ledgered
//! prompt is the billed input, and `cached_tokens` is not ledgered. A billed member that is absent
//! falls back to its raw `tokens` count, warned; one that is present and unreadable is refused,
//! never replaced by the raw count. Every case runs on all four read paths.

use super::*;
use busbar_plugin_sdk::billing::TokenUsage;
use busbar_plugin_sdk::count::Count;
use serde_json::json;

fn body(usage: &serde_json::Value) -> serde_json::Value {
    json!({
        "id": "c1",
        "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
        "usage": usage
    })
}

/// The buffered read of a response carrying `usage`.
fn buffered(usage: &serde_json::Value) -> TokenUsage {
    CohereReader
        .read_response(crate::codec::test_host::HOST, &body(usage))
        .expect("read")
        .usage
        .to_token_usage()
}

/// The stream tap of a same-dialect stream whose `message-end` carries `usage`.
fn streamed(usage: &serde_json::Value) -> TokenUsage {
    let mut t = crate::codec::proto_stream::StreamTranslate::new_same_proto("cohere")
        .expect("same-proto translator");
    let end = json!({
        "type": "message-end",
        "delta": {"finish_reason": "COMPLETE", "usage": usage}
    });
    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"data: {\"type\":\"message-start\",\"id\":\"m\"}\n\n",
    );
    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"hi\"}}}}\n\n",
    );
    let _ = t.feed(
        crate::codec::test_host::HOST,
        format!("data: {end}\n\n").as_bytes(),
    );
    let _ = t.finish(crate::codec::test_host::HOST);
    t.usage().expect("the tap captured usage").to_token_usage()
}

/// The recovery of a parsed response body's `usage`.
fn recovered(usage: &serde_json::Value) -> TokenUsage {
    CohereReader
        .recover_response_usage(&body(usage))
        .expect("the usage is recoverable")
}

/// The recovery of a truncated body's trailing `usage`.
fn truncated(usage: &serde_json::Value) -> TokenUsage {
    CohereReader
        .recover_truncated_usage(body(usage).to_string().as_bytes())
        .expect("the trailing usage is recoverable")
}

type Path = (&'static str, fn(&serde_json::Value) -> TokenUsage);

const PATHS: [Path; 4] = [
    ("buffered", buffered),
    ("stream", streamed),
    ("recover_response_usage", recovered),
    ("recover_truncated_usage", truncated),
];

fn exact(counts: &[(&str, u64)]) -> std::collections::BTreeMap<String, Count> {
    counts
        .iter()
        .map(|&(class, n)| (class.to_owned(), Count::from(n)))
        .collect()
}

fn tiers(counts: &[(&str, u64)]) -> std::collections::BTreeMap<String, u64> {
    counts
        .iter()
        .map(|&(class, n)| (class.to_owned(), n))
        .collect()
}

/// Every path ledgers exactly `want` (the exact map and the tier units), refusing nothing.
fn assert_ledgers(usage: &serde_json::Value, want: &[(&str, u64)]) {
    for (path, read) in PATHS {
        let t = read(usage);
        assert_eq!(t.exact_counts, Some(exact(want)), "{path}: {t:?}");
        assert_eq!(
            crate::codec::usage_census::tier_usage(&t).usage_units,
            tiers(want),
            "{path}: {t:?}"
        );
        assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
    }
}

/// Counts every warning the usage seam emits.
struct UsageWarnings(std::sync::Arc<std::sync::atomic::AtomicUsize>);
impl tracing::Subscriber for UsageWarnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target().ends_with("::codec::usage_count") {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Every path ledgers exactly `want` and the usage seam warns exactly once (the raw fallback).
fn assert_ledgers_with_one_fallback_warn(usage: &serde_json::Value, want: &[(&str, u64)]) {
    for (path, read) in PATHS {
        let warnings = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let t = tracing::subscriber::with_default(UsageWarnings(warnings.clone()), || read(usage));
        assert_eq!(t.exact_counts, Some(exact(want)), "{path}: {t:?}");
        assert_eq!(
            crate::codec::usage_census::tier_usage(&t).usage_units,
            tiers(want),
            "{path}: {t:?}"
        );
        assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
        assert_eq!(
            warnings.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "{path}: an absent billed member falls back to its raw count with one warning"
        );
    }
}

/// Test 1: no cache. tokens {1000,100}, billed {940,90}: the billed counts are ledgered.
#[test]
fn a_billed_turn_ledgers_billed_units_not_raw_tokens() {
    assert_ledgers(
        &json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "billed_units": {"input_tokens": 940, "output_tokens": 90}
        }),
        &[("input", 940), ("output", 90)],
    );
}

/// Test 2: a cache hit smaller than the billed input is inside it: no cache read is ledgered.
#[test]
fn a_billed_turns_cache_hit_below_the_billed_input_ledgers_no_cache_read() {
    let usage = json!({
        "tokens": {"input_tokens": 1000, "output_tokens": 100},
        "billed_units": {"input_tokens": 940, "output_tokens": 90},
        "cached_tokens": 50
    });
    assert_ledgers(&usage, &[("input", 940), ("output", 90)]);
    let ir = CohereReader
        .read_response(crate::codec::test_host::HOST, &body(&usage))
        .expect("read");
    assert_eq!(ir.usage.cache_read_input_tokens, None, "{ir:?}");
}

/// Test 3: Cohere's own reference shape, a cache hit above the billed input (raw 71, billed 5,
/// cached 60). The ledgered prompt is the 5 Cohere invoices, never 60 cache-read tokens.
#[test]
fn a_billed_turns_cache_hit_above_the_billed_input_ledgers_only_the_billed_prompt() {
    let usage = json!({
        "tokens": {"input_tokens": 71, "output_tokens": 418},
        "billed_units": {"input_tokens": 5, "output_tokens": 418},
        "cached_tokens": 60
    });
    assert_ledgers(&usage, &[("input", 5), ("output", 418)]);
    for (path, read) in PATHS {
        let t = read(&usage);
        assert_eq!(
            t.input + t.cache_read.unwrap_or(0) + t.cache_creation.unwrap_or(0),
            5,
            "{path}: the ledgered prompt total is the billed input: {t:?}"
        );
    }
}

/// Test 4a: only the billed input is reported. It is ledgered (no cache split); the output falls
/// back to its raw count with one warning.
#[test]
fn an_absent_billed_output_falls_back_to_the_raw_output_with_a_warning() {
    assert_ledgers_with_one_fallback_warn(
        &json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "billed_units": {"input_tokens": 940},
            "cached_tokens": 50
        }),
        &[("input", 940), ("output", 100)],
    );
}

/// Test 4b: only the billed output is reported. The input falls back to the raw input, split
/// around the raw-space cache hit as before, with one warning.
#[test]
fn an_absent_billed_input_falls_back_to_the_raw_cache_split_with_a_warning() {
    assert_ledgers_with_one_fallback_warn(
        &json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "billed_units": {"output_tokens": 90},
            "cached_tokens": 50
        }),
        &[("input", 950), ("cache_read", 50), ("output", 90)],
    );
}

/// Test 4c: an unreadable billed input is refused and never replaced by the raw input.
#[test]
fn an_unreadable_billed_input_is_refused_never_replaced_by_the_raw_count() {
    let usage = json!({
        "tokens": {"input_tokens": 1000, "output_tokens": 100},
        "billed_units": {"input_tokens": "x", "output_tokens": 90},
        "cached_tokens": 50
    });
    for (path, read) in PATHS {
        let t = read(&usage);
        assert_eq!(
            t.exact_counts,
            Some(exact(&[("output", 90)])),
            "{path}: {t:?}"
        );
        assert!(!t.refused_counts.is_empty(), "{path}: {t:?}");
        assert_eq!(
            crate::codec::usage_count::wire_token_total(&t),
            serde_json::Value::Null,
            "{path}: a refused count leaves no total: {t:?}"
        );
    }
}

/// Test 4d: on a billed turn `cached_tokens` is not a metered quantity, so an unreadable one is
/// not read and refuses nothing.
#[test]
fn an_unreadable_cache_hit_on_a_billed_turn_refuses_nothing() {
    assert_ledgers(
        &json!({
            "tokens": {"input_tokens": 1000, "output_tokens": 100},
            "billed_units": {"input_tokens": 940, "output_tokens": 90},
            "cached_tokens": "x"
        }),
        &[("input", 940), ("output", 90)],
    );
}
