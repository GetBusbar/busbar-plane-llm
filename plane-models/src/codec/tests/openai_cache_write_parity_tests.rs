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
use crate::codec::openai_chat::{OpenAiReader, OpenAiWriter};
use crate::codec::openai_responses::{ResponsesReader, ResponsesWriter};
use crate::codec::proto_codec::{ProtocolReader, ProtocolWriter};
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::test_host::HOST;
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

struct ObservedUsage {
    billing: TokenUsage,
    public: Option<serde_json::Value>,
}

fn buffered_usage(
    reader: &dyn ProtocolReader,
    writer: &dyn ProtocolWriter,
    body: &Value,
) -> ObservedUsage {
    let ir = reader
        .read_response(HOST, &tree::shared(body))
        .expect("buffered response parses");
    let answer = writer.write_response(HOST, &ir);
    ObservedUsage {
        billing: ir.usage.to_token_usage(),
        public: Some(answer.get("usage").expect("buffered usage").clone()),
    }
}

fn streamed_usage(
    reader: &dyn ProtocolReader,
    writer: &dyn ProtocolWriter,
    event_type: &str,
    frame: &Value,
    usage_path: &str,
) -> ObservedUsage {
    let event = reader
        .read_response_events(
            HOST,
            event_type,
            &tree::shared(frame),
            &mut StreamDecodeState::default(),
        )
        .into_iter()
        .find(|event| matches!(event, IrStreamEvent::MessageDelta { .. }))
        .expect("stream usage emits a MessageDelta");
    let IrStreamEvent::MessageDelta { usage, .. } = &event else {
        unreachable!();
    };
    let public = writer
        .write_response_events(HOST, &event)
        .into_iter()
        .find_map(|(_, frame)| frame.pointer(usage_path).cloned())
        .expect("stream writer emits usage");
    ObservedUsage {
        billing: usage.to_token_usage(),
        public: Some(public),
    }
}

fn recovered_usage(reader: &dyn ProtocolReader, usage: &Value) -> ObservedUsage {
    let tail = json!({ "usage": usage }).to_string();
    ObservedUsage {
        billing: reader
            .recover_truncated_usage(tail.as_bytes())
            .expect("the trailing usage recovers"),
        public: None,
    }
}

/// Every path of both dialects, labelled. Recovered usage is billed without a public response.
fn observe_every_path(chat: &Value, responses: &Value) -> [(&'static str, ObservedUsage); 6] {
    let chat_answer = json!({
        "id": "chatcmpl-cw", "object": "chat.completion", "created": 1u64, "model": "gpt-5.6",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": chat
    });
    let chat_chunk = json!({
        "id": "chatcmpl-cw", "object": "chat.completion.chunk", "created": 1u64, "model": "gpt-5.6",
        "choices": [], "usage": chat
    });
    let responses_answer = json!({
        "id": "resp_cw", "object": "response", "created_at": 1u64, "status": "completed",
        "model": "gpt-5.6", "output": [], "usage": responses
    });
    let responses_completed = json!({ "response": responses_answer });
    let chat_writer = OpenAiWriter::new();
    let responses_writer = ResponsesWriter::new();
    [
        (
            "chat buffered",
            buffered_usage(&OpenAiReader, &chat_writer, &chat_answer),
        ),
        (
            "chat streamed",
            streamed_usage(&OpenAiReader, &chat_writer, "", &chat_chunk, "/usage"),
        ),
        ("chat recovered", recovered_usage(&OpenAiReader, chat)),
        (
            "responses buffered",
            buffered_usage(&ResponsesReader, &responses_writer, &responses_answer),
        ),
        (
            "responses streamed",
            streamed_usage(
                &ResponsesReader,
                &responses_writer,
                "response.completed",
                &responses_completed,
                "/response/usage",
            ),
        ),
        (
            "responses recovered",
            recovered_usage(&ResponsesReader, responses),
        ),
    ]
}

fn every_path(chat: &Value, responses: &Value) -> [(&'static str, TokenUsage); 6] {
    observe_every_path(chat, responses).map(|(path, observed)| (path, observed.billing))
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

fn assert_output_only(t: &TokenUsage, output: u64, case: &str) {
    assert!(
        t.refused_counts
            .iter()
            .any(|reason| reason.contains("cached + cache-write tokens exceed the prompt total")),
        "{case}: {:?}",
        t.refused_counts
    );
    assert_eq!(t.exact_counts, exact(&[("output", output)]), "{case}");
    assert_eq!(
        (t.input, t.cache_read, t.cache_creation, t.output),
        (0, None, None, output),
        "{case}"
    );
    assert!(
        t.open_units.is_empty() && t.residual_units.is_empty(),
        "{case}: {t:?}"
    );
}

fn assert_public_output_only(
    usage: &serde_json::Value,
    input_key: &str,
    output_key: &str,
    output: u64,
) {
    assert_eq!(
        usage.get(input_key),
        Some(&serde_json::Value::Null),
        "{usage}"
    );
    assert_eq!(
        usage.get("total_tokens"),
        Some(&serde_json::Value::Null),
        "{usage}"
    );
    assert_eq!(
        usage.get(output_key).and_then(serde_json::Value::as_u64),
        Some(output),
        "{usage}"
    );
}

#[test]
fn known_cache_reads_above_the_prompt_refuse_input_even_without_known_writes() {
    for details in [
        json!({"cached_tokens": 9}),
        json!({"cached_tokens": 9, "cache_write_tokens": null}),
        json!({"cached_tokens": 9, "cache_write_tokens": 0}),
        json!({"cached_tokens": 9, "cache_write_tokens": "0"}),
    ] {
        let (mut chat, mut responses) = spelled(5, details.clone(), 2);
        chat["total_tokens"] = json!(7);
        responses["total_tokens"] = json!(7);
        for (path, observed) in observe_every_path(&chat, &responses) {
            assert_output_only(&observed.billing, 2, &format!("{path}: {details}"));
            if let Some(public) = observed.public {
                let (input, output) = if path.starts_with("chat") {
                    ("prompt_tokens", "completion_tokens")
                } else {
                    ("input_tokens", "output_tokens")
                };
                assert_public_output_only(&public, input, output, 2);
            }
        }
    }
}

fn sse_json(wire: &[u8]) -> impl Iterator<Item = serde_json::Value> + '_ {
    std::str::from_utf8(wire)
        .expect("SSE is UTF-8")
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).expect("an SSE data object is JSON"))
}

fn assert_stream_output_only(stream: &StreamTranslate, output: u64) {
    assert!(!stream.aborted());
    assert!(
        stream.terminal_error().is_none(),
        "{:?}",
        stream.terminal_error()
    );
    let usage = stream.usage().expect("the stream retains provider usage");
    assert!(usage.detail.usage_identity_note.is_none(), "{usage:?}");
    assert_output_only(&usage.to_token_usage(), output, "final stream billing");
}

#[test]
fn chat_trailing_cache_refusal_replaces_prior_billing_and_responses_public_usage() {
    let (mut initial, _) = spelled(5, json!({"cached_tokens": 2}), 1);
    initial["total_tokens"] = json!(10);
    let finish = json!({
        "id": "chatcmpl-cache", "object": "chat.completion.chunk", "created": 1, "model": "gpt-5.6",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": initial
    });
    for corrected_output in [2, 0] {
        let mut stream =
            StreamTranslate::new("responses", "openai").expect("cross-protocol stream");
        let mut wire = stream.feed(HOST, format!("data: {finish}\n\n").as_bytes());
        let before = stream
            .usage()
            .expect("the first report is folded before the trailer");
        assert_eq!(
            before.detail.exact_counts,
            exact(&[
                ("input", 3),
                ("cache_read", 2),
                ("output", 1),
                ("unitemized_tokens", 4)
            ])
        );
        assert_eq!(
            before.detail.usage_identity_note.as_ref().map(|note| (
                note.reported_total,
                note.summed_total,
                note.unaccounted
            )),
            Some((10, 6, 4))
        );
        let (mut corrected, _) = spelled(5, json!({"cached_tokens": 9}), corrected_output);
        corrected["total_tokens"] = json!(5 + corrected_output);
        let trailer = json!({
            "id": "chatcmpl-cache", "object": "chat.completion.chunk", "created": 1, "model": "gpt-5.6",
            "choices": [], "usage": corrected
        });
        wire.extend(stream.feed(
            HOST,
            format!("data: {trailer}\n\ndata: [DONE]\n\n").as_bytes(),
        ));
        wire.extend(stream.finish(HOST));

        assert_stream_output_only(&stream, corrected_output);
        let complete = sse_json(&wire)
            .find(|frame| frame["type"] == "response.completed")
            .expect("translated terminal Responses event");
        assert_public_output_only(
            &complete["response"]["usage"],
            "input_tokens",
            "output_tokens",
            corrected_output,
        );
    }
}

#[test]
fn responses_terminal_cache_refusal_reaches_chat_public_usage() {
    // Responses carries usage on one terminal event. A second terminal cannot exercise a
    // correction in the Chat-facing stream, which closes on the first.
    let created = json!({"type": "response.created", "response": {
        "id": "resp_cache", "object": "response", "created_at": 1, "model": "gpt-5.6",
        "status": "in_progress", "output": [], "usage": null
    }});
    for reported_output in [2, 0] {
        let mut stream =
            StreamTranslate::new("openai", "responses").expect("cross-protocol stream");
        stream.set_client_include_usage(true);
        let mut wire = stream.feed(
            HOST,
            format!("event: response.created\ndata: {created}\n\n").as_bytes(),
        );
        let (_, mut usage) = spelled(5, json!({"cached_tokens": 9}), reported_output);
        usage["total_tokens"] = json!(5 + reported_output);
        let completed = json!({"type": "response.completed", "response": {
            "id": "resp_cache", "object": "response", "created_at": 1, "model": "gpt-5.6",
            "status": "completed", "output": [], "usage": usage
        }});
        wire.extend(stream.feed(
            HOST,
            format!("event: response.completed\ndata: {completed}\n\n").as_bytes(),
        ));
        wire.extend(stream.finish(HOST));

        assert_stream_output_only(&stream, reported_output);
        let trailer = sse_json(&wire)
            .find(|frame| frame.get("usage").is_some_and(serde_json::Value::is_object))
            .expect("translated trailing Chat usage");
        assert_public_output_only(
            &trailer["usage"],
            "prompt_tokens",
            "completion_tokens",
            reported_output,
        );
    }
}

#[test]
fn known_cache_reads_at_or_below_the_prompt_preserve_valid_billing_without_writes() {
    for reads in [4, 5] {
        for details in [
            json!({"cached_tokens": reads}),
            json!({"cached_tokens": reads, "cache_write_tokens": null}),
        ] {
            let (chat, responses) = spelled(5, details, 2);
            for (path, t) in every_path(&chat, &responses) {
                assert!(t.refused_counts.is_empty(), "{path}: {t:?}");
                assert_eq!(
                    t.exact_counts,
                    exact(&[("input", 5 - reads), ("cache_read", reads), ("output", 2)]),
                    "{path}"
                );
                assert_eq!(t.cache_creation, None, "{path}");
            }
        }
    }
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
