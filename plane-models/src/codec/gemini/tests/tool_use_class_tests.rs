// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! UNITS-COUNT-DRIFT C1 (binding, A-33a): Gemini `toolUsePromptTokenCount` is its OWN declared class,
//! `tool_use_prompt_tokens`, metered and price-optional (unpriced it costs nothing). It is never added
//! to `input` (1.5.5 counted input = prompt - cached and never read the field), never folded into the
//! `tokens` sum, and never left over as `unitemized_tokens` (that would bill it a second way). The
//! plane states the count it read; the price comes only from the operator's rate (LEDGER-PLANE-DECIDES).

use super::super::proto_codec::Protocol;
use busbar_plugin_sdk::count::Count;
use std::collections::BTreeMap;

/// The recorded Vertex grounding turn: prompt 18, candidates 89 + thoughts 83, tool-use 32, total 222.
const RESP_GROUNDING: &str =
    include_str!("../../tests/proto/golden/vendor/resp_g2g_vertex_grounding.json");

/// The plane's own class word for the tool-use prompt count.
const TOOL_USE: &str = "tool_use_prompt_tokens";

fn exact(want: &[(&str, u64)]) -> BTreeMap<String, Count> {
    want.iter()
        .map(|&(class, n)| (class.to_owned(), Count::from(n)))
        .collect()
}

/// The LEDGER rows the plane states for a ledgered usage, as `(class, total_micros)`.
fn stated(t: &busbar_plugin_sdk::billing::TokenUsage) -> Vec<(&'static str, u64)> {
    let units = crate::exchange::reply::Units::of(Some(t), BTreeMap::new());
    crate::plane::usage_rows(&units)
        .iter()
        .map(|r| (r.class, r.total_micros))
        .collect()
}

/// THE GEMINI GOLDEN. A grounded turn ledgers input = prompt - cached (18, the 1.5.5 count), output
/// 172, and the 32 tool-use tokens under their own class; nothing under `unitemized_tokens`, on the
/// buffered and the truncated path alike, and the plane states exactly those rows.
#[test]
fn a_grounded_turn_ledgers_the_tool_use_count_as_its_own_class_and_input_as_1_5_5() {
    let want = exact(&[("input", 18), ("output", 172), (TOOL_USE, 32)]);
    let v: serde_json::Value = serde_json::from_str(RESP_GROUNDING).expect("parses");
    let ir = Protocol::gemini()
        .reader()
        .read_response(crate::codec::test_host::HOST, &v)
        .expect("read");
    assert_eq!(
        ir.usage.input_tokens, 18,
        "input never carries the tool-use term"
    );
    assert_eq!(
        ir.usage.detail.usage_identity_note, None,
        "the four stated terms are all ledgered, so Google's total closes with no gap"
    );
    let buffered = ir.usage.to_token_usage();
    let truncated = Protocol::gemini()
        .reader()
        .recover_truncated_usage(RESP_GROUNDING.as_bytes())
        .expect("the trailing usageMetadata is recoverable");
    for (path, t) in [("buffered", buffered), ("truncated", truncated)] {
        assert_eq!(t.exact_counts.as_ref(), Some(&want), "{path}: {t:?}");
        assert_eq!(t.input, 18, "{path}: the legacy input projection");
        assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
        let rows = stated(&t);
        assert!(
            rows.contains(&("input", 18_000_000)) && rows.contains(&(TOOL_USE, 32_000_000)),
            "{path}: the plane states input 18 and its tool-use class 32: {rows:?}"
        );
        assert!(
            !rows.iter().any(|r| r.0 == "unitemized_tokens"),
            "{path}: the tool-use count is never ledgered a second way: {rows:?}"
        );
    }
}

/// A cached prefix and thinking beside the tool-use term: input is exactly 1.5.5's
/// `promptTokenCount - cachedContentTokenCount`, the tool-use count stands alone.
#[test]
fn a_tool_use_count_beside_a_cache_hit_leaves_input_at_the_1_5_5_count() {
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
    let t = Protocol::gemini()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read")
        .usage
        .to_token_usage();
    assert_eq!(
        t.exact_counts,
        Some(exact(&[
            ("input", 100),
            ("cache_read", 20),
            ("output", 40),
            (TOOL_USE, 32)
        ])),
        "{t:?}"
    );
}

/// An unreadable tool-use count refuses its own class only: input and output are still ledgered as
/// read, and the refusal is recorded (never a floor, never an estimate).
#[test]
fn an_unreadable_tool_use_count_refuses_only_its_own_class() {
    let body = serde_json::json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": 10,
            "candidatesTokenCount": 5,
            "toolUsePromptTokenCount": "lots"
        }
    });
    let t = Protocol::gemini()
        .reader()
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read")
        .usage
        .to_token_usage();
    assert_eq!(
        t.exact_counts,
        Some(exact(&[("input", 10), ("output", 5)])),
        "{t:?}"
    );
    assert!(
        !t.refused_counts.is_empty(),
        "the refusal is recorded: {t:?}"
    );
}

/// AN OPENAI CALLER'S PROMPT CARRIES THE TOOL-USE TERM (reviewer 1, B1 on 160607). OpenAI Chat and
/// Responses have no field for Gemini's tool-use prompt count, so the writers keep it inside the
/// caller's `prompt_tokens` / `input_tokens` and the caller's arithmetic closes (prompt + output ==
/// total). Caller-visible only: the ledger keeps input 18 and tool_use_prompt_tokens 32 apart.
#[test]
fn an_openai_caller_reads_the_tool_use_term_inside_its_prompt() {
    let v: serde_json::Value = serde_json::from_str(RESP_GROUNDING).expect("parses");
    let ir = Protocol::gemini()
        .reader()
        .read_response(crate::codec::test_host::HOST, &v)
        .expect("read");
    assert_eq!(ir.usage.input_tokens, 18, "the ledger is unchanged");
    let chat = Protocol::openai()
        .writer()
        .try_write_response(crate::codec::test_host::HOST, &ir)
        .expect("chat answer");
    assert_eq!(chat["usage"]["prompt_tokens"], 50, "{chat}");
    assert_eq!(chat["usage"]["completion_tokens"], 172, "{chat}");
    assert_eq!(chat["usage"]["total_tokens"], 222, "{chat}");
    let responses = Protocol::responses()
        .writer()
        .try_write_response(crate::codec::test_host::HOST, &ir)
        .expect("responses answer");
    assert_eq!(responses["usage"]["input_tokens"], 50, "{responses}");
    assert_eq!(responses["usage"]["output_tokens"], 172, "{responses}");
    assert_eq!(responses["usage"]["total_tokens"], 222, "{responses}");
}
