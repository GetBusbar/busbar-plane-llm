// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OPENAI CACHE WRITES LEDGER UNDER THEIR OWN CLASS ON CHAT AS ON RESPONSES (owner LEDGER-100:
//! every count a provider reports is ledgered under its own class).
//!
//! OpenAI's prompt-caching guide makes `cached_tokens` and `cache_write_tokens` disjoint slices of
//! the prompt total and bills a write at its own rate ("Cache-write pricing is not an additive
//! fee: input tokens use the uncached-input, cached-input, or cache-write rate"). The Chat wire
//! lock declares `usage.prompt_tokens_details.cache_write_tokens`, so Chat and Responses must
//! ledger the same answer the same way, on the buffered, streamed and truncated-recovery paths.

use crate::codec::ir::{IrStreamEvent, StreamDecodeState};
use crate::codec::openai_chat::OpenAiReader;
use crate::codec::openai_responses::ResponsesReader;
use crate::codec::proto_codec::ProtocolReader;
use crate::common::tree::{self, json, Value};
use busbar_contract::billing::TokenUsage;
use busbar_contract::Count;

/// The usage one OpenAI answer reports, spelled for Chat (`prompt_tokens`) and Responses
/// (`input_tokens`) from one set of figures. `details` is the cache detail object.
fn spelled(prompt: u64, details: Value, out: u64) -> (Value, Value) {
    (
        json!({
            "prompt_tokens": prompt, "completion_tokens": out,
            "prompt_tokens_details": details
        }),
        json!({
            "input_tokens": prompt, "output_tokens": out,
            "input_tokens_details": details
        }),
    )
}

/// The Chat usage on the buffered, streamed and truncated-recovery paths.
fn chat_paths(usage: &Value) -> [TokenUsage; 3] {
    let body = json!({
        "id": "chatcmpl-cw", "object": "chat.completion", "created": 1u64, "model": "gpt-5.6",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": usage
    });
    let buffered = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("chat parses")
        .usage
        .to_token_usage();
    let chunk = json!({
        "id": "chatcmpl-cw", "object": "chat.completion.chunk", "created": 1u64, "model": "gpt-5.6",
        "choices": [], "usage": usage
    });
    let streamed = OpenAiReader
        .read_response_events(
            crate::codec::test_host::HOST,
            "",
            &tree::shared(&chunk),
            &mut StreamDecodeState::default(),
        )
        .into_iter()
        .find_map(|e| match e {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
            _ => None,
        })
        .expect("the usage chunk emits a MessageDelta");
    let tail = json!({ "usage": usage }).to_string();
    let recovered = OpenAiReader
        .recover_truncated_usage(tail.as_bytes())
        .expect("the trailing usage recovers");
    [buffered, streamed, recovered]
}

/// The Responses usage on the buffered, streamed and truncated-recovery paths.
fn responses_paths(usage: &Value) -> [TokenUsage; 3] {
    let body = json!({
        "id": "resp_cw", "object": "response", "created_at": 1u64, "status": "completed",
        "model": "gpt-5.6", "output": [], "usage": usage
    });
    let buffered = ResponsesReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("responses parses")
        .usage
        .to_token_usage();
    let streamed = ResponsesReader
        .read_response_events(
            crate::codec::test_host::HOST,
            "response.completed",
            &tree::shared(&json!({ "response": body })),
            &mut StreamDecodeState::default(),
        )
        .into_iter()
        .find_map(|e| match e {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
            _ => None,
        })
        .expect("the terminal emits a MessageDelta");
    let tail = json!({ "usage": usage }).to_string();
    let recovered = ResponsesReader
        .recover_truncated_usage(tail.as_bytes())
        .expect("the trailing usage recovers");
    [buffered, streamed, recovered]
}

/// Every path of both dialects, labelled.
fn every_path(chat: &Value, responses: &Value) -> Vec<(&'static str, TokenUsage)> {
    let [cb, cs, cr] = chat_paths(chat);
    let [rb, rs, rr] = responses_paths(responses);
    vec![
        ("chat buffered", cb),
        ("chat streamed", cs),
        ("chat recovered", cr),
        ("responses buffered", rb),
        ("responses streamed", rs),
        ("responses recovered", rr),
    ]
}

fn exact(classes: &[(&str, u64)]) -> Option<std::collections::BTreeMap<String, Count>> {
    Some(
        classes
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Count::from(*v)))
            .collect(),
    )
}

/// One answer: 100 prompt tokens, 30 cached reads, 20 cache writes, 9 out. Both dialects ledger
/// input 50, cache_read 30, cache_write 20 on every path (RED before the fix: Chat ledgered input
/// 70 and no cache write).
#[test]
fn openai_chat_and_responses_ledger_the_same_cache_write() {
    let (chat, responses) = spelled(
        100,
        json!({"cached_tokens": 30, "cache_write_tokens": 20}),
        9,
    );
    for (path, t) in every_path(&chat, &responses) {
        assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
        assert_eq!(
            (t.input, t.cache_read, t.cache_creation, t.output),
            (50, Some(30), Some(20), 9),
            "{path}: the write is split from the input"
        );
        assert_eq!(
            t.exact_counts,
            exact(&[
                ("input", 50),
                ("output", 9),
                ("cache_read", 30),
                ("cache_write", 20)
            ]),
            "{path}: every class is ledgered on its own"
        );
    }
}

/// A TTL partition of the write meters by TTL on Chat exactly as on Responses; a present but
/// unusable partition refuses the input side rather than falling back to the aggregate tier.
#[test]
fn openai_chat_cache_write_partition_matches_responses() {
    let (chat, responses) = spelled(
        100,
        json!({
            "cached_tokens": 30, "cache_write_tokens": 20,
            "cache_write_tokens_details": {"ttl_30m_tokens": 8, "ttl_12h_tokens": 12}
        }),
        9,
    );
    for (path, t) in every_path(&chat, &responses) {
        assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
        assert_eq!(
            t.exact_counts,
            exact(&[
                ("input", 50),
                ("output", 9),
                ("cache_read", 30),
                ("cache_write_30m", 8),
                ("cache_write_12h", 12)
            ]),
            "{path}: a consistent partition meters by TTL and drops the aggregate"
        );
    }

    for split in [
        json!(null),
        json!({"ttl_30m_tokens": 8}),
        json!({"ttl_30m_tokens": 8, "ttl_12h_tokens": 13}),
    ] {
        let (chat, responses) = spelled(
            100,
            json!({
                "cached_tokens": 30, "cache_write_tokens": 20,
                "cache_write_tokens_details": split
            }),
            9,
        );
        for (path, t) in every_path(&chat, &responses) {
            assert!(
                !t.refused_counts.is_empty(),
                "{path}: partition {split} must refuse: {t:?}"
            );
            assert_eq!(
                t.exact_counts,
                exact(&[("output", 9)]),
                "{path}: partition {split} leaves only the output billable"
            );
            assert_eq!(t.output, 9, "{path}");
        }
    }
}

/// Reads plus writes above the stated total is a provider accounting error: the input side is
/// refused (audited through `refused_counts`) instead of flooring input at 0 and ledgering more
/// than the provider stated.
#[test]
fn openai_cache_reads_plus_writes_over_total_refuse() {
    let refused = |prompt: u64, details: Value, out: u64| {
        let (chat, responses) = spelled(prompt, details.clone(), out);
        for (path, t) in every_path(&chat, &responses) {
            assert!(
                !t.refused_counts.is_empty(),
                "{path}: {details} over {prompt} must refuse: {t:?}"
            );
            let dialect = if path.starts_with("chat") {
                "OpenAI Chat"
            } else {
                "Responses"
            };
            assert!(
                t.refused_counts.iter().any(|r| r.contains(dialect)
                    && r.contains("cached + cache-write tokens exceed the prompt total")),
                "{path}: the refusal names the dialect and the reason: {:?}",
                t.refused_counts
            );
            assert_eq!(t.exact_counts, exact(&[("output", out)]), "{path}");
            assert_eq!(
                (t.input, t.cache_read, t.cache_creation, t.output),
                (0, None, None, out),
                "{path}"
            );
        }
    };
    refused(
        100,
        json!({"cached_tokens": 70, "cache_write_tokens": 40}),
        9,
    );
    // On-top shape: writes reported beyond the prompt total.
    refused(
        10,
        json!({"cached_tokens": 0, "cache_write_tokens": 1000}),
        2,
    );

    let metered = |prompt: u64, details: Value, out: u64, want: &[(&str, u64)]| {
        let (chat, responses) = spelled(prompt, details.clone(), out);
        for (path, t) in every_path(&chat, &responses) {
            assert!(t.refused_counts.is_empty(), "{path}: {details}: {t:?}");
            assert_eq!(t.exact_counts, exact(want), "{path}: {details}");
        }
    };
    // Writes with no `cached_tokens` (OpenAI omits a zero detail): absent reads count as 0.
    metered(
        100,
        json!({"cache_write_tokens": 20}),
        9,
        &[("input", 80), ("output", 9), ("cache_write", 20)],
    );
    // OpenRouter's documented usage-accounting example: 194 prompt, 0 cached, 100 written.
    metered(
        194,
        json!({"cached_tokens": 0, "cache_write_tokens": 100}),
        2,
        &[
            ("input", 94),
            ("output", 2),
            ("cache_read", 0),
            ("cache_write", 100),
        ],
    );
}

/// The Chat answer's TTL partition crosses the cross-protocol seam: the drop walk names neither
/// path (RED before the fix: both were unmapped on Chat).
#[test]
fn openai_chat_cache_write_partition_is_carried_not_dropped() {
    let carried =
        crate::codec::proto_codec::with_reader("openai", |r| r.grammar().response_carried)
            .flatten()
            .expect("the Chat answer map");
    let body = json!({
        "usage": {
            "prompt_tokens": 100, "completion_tokens": 9, "total_tokens": 109,
            "prompt_tokens_details": {
                "cached_tokens": 30, "cache_write_tokens": 20,
                "cache_write_tokens_details": {"ttl_30m_tokens": 8, "ttl_12h_tokens": 12}
            }
        }
    });
    assert!(
        carried.unmapped("", &tree::shared(&body)).is_empty(),
        "the partition is carried, never dropped: {:?}",
        carried.unmapped("", &tree::shared(&body))
    );
    for path in [
        "usage.prompt_tokens_details.cache_write_tokens_details.ttl_30m_tokens",
        "usage.prompt_tokens_details.cache_write_tokens_details.ttl_12h_tokens",
    ] {
        assert!(!carried.names_path(path), "{path} is carried");
    }
}
