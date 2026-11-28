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
use busbar_plugin_sdk::billing::TokenUsage;
use busbar_plugin_sdk::count::Count;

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

fn chat_usage_chunk(usage: &Value, finish: bool) -> String {
    let choices = if finish {
        json!([{"index": 0, "delta": {}, "finish_reason": "stop"}])
    } else {
        json!([])
    };
    let chunk = json!({
        "id": "chatcmpl-cache", "object": "chat.completion.chunk", "created": 1, "model": "gpt-5.6",
        "choices": choices, "usage": usage
    });
    format!("data: {chunk}\n\n")
}

#[test]
fn a_fresh_chat_prompt_replaces_omitted_or_zero_cache_slices() {
    for (initial_details, corrected_details, explicit_zero) in [
        (json!({"cached_tokens": 2}), None, false),
        (
            json!({"cached_tokens": 1, "cache_write_tokens": 1}),
            None,
            false,
        ),
        (
            json!({"cached_tokens": 0, "cache_write_tokens": 2,
            "cache_write_tokens_details": {"ttl_30m_tokens": 1, "ttl_12h_tokens": 1}}),
            None,
            false,
        ),
        (
            json!({"cached_tokens": 2}),
            Some(json!({"cached_tokens": 0, "cache_write_tokens": 0})),
            true,
        ),
    ] {
        let (mut initial, _) = spelled(5, initial_details, 1);
        initial["total_tokens"] = json!(6);
        let mut corrected = json!({"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7});
        if let Some(details) = corrected_details {
            corrected["prompt_tokens_details"] = details;
        }
        for native in [false, true] {
            let mut stream = if native {
                StreamTranslate::new_same_proto("openai")
            } else {
                StreamTranslate::new("responses", "openai")
            }
            .expect("stream");
            let first = chat_usage_chunk(&initial, true);
            let mut wire = stream.feed(HOST, first.as_bytes());
            let original = stream.usage().unwrap().to_token_usage();
            assert_eq!(original.input, 3);
            assert_eq!(original.output, 1);
            assert_eq!(
                original.cache_read.unwrap_or(0) + original.cache_creation.unwrap_or(0),
                2
            );

            let trailer = chat_usage_chunk(&corrected, false);
            wire.extend(stream.feed(HOST, format!("{trailer}data: [DONE]\n\n").as_bytes()));
            wire.extend(stream.finish(HOST));
            let revised = stream.usage().unwrap().to_token_usage();
            let expected_zero = explicit_zero.then_some(0);
            assert_eq!(
                (
                    revised.input,
                    revised.output,
                    revised.cache_read,
                    revised.cache_creation
                ),
                (5, 2, expected_zero, expected_zero),
                "{revised:?}"
            );
            let mut classes = vec![("input", 5), ("output", 2)];
            if explicit_zero {
                classes.extend([("cache_read", 0), ("cache_write", 0)]);
            }
            assert_eq!(revised.exact_counts, exact(&classes));
            assert!(revised.refused_counts.is_empty());
            if !native {
                let complete = sse_json(&wire)
                    .find(|frame| frame["type"] == "response.completed")
                    .expect("translated Responses completion");
                let usage = &complete["response"]["usage"];
                assert_eq!(usage["input_tokens"], 5);
                assert_eq!(usage["output_tokens"], 2);
                assert_eq!(usage["total_tokens"], 7);
                assert_eq!(usage["input_tokens_details"]["cached_tokens"], 0);
                assert_eq!(usage["input_tokens_details"]["cache_write_tokens"], 0);
            }
        }
    }
}

#[test]
fn sparse_chat_usage_keeps_the_last_inclusive_prompt_and_reslices_explicit_cache_counts() {
    for (details, expected_input, expected_cache) in [
        (None, 3, 2),
        (Some(json!({"cached_tokens": 0})), 5, 0),
        (Some(json!({"cached_tokens": 4})), 1, 4),
    ] {
        let mut stream = StreamTranslate::new("gemini", "openai").expect("stream");
        let (mut initial, _) = spelled(5, json!({"cached_tokens": 2}), 1);
        initial["total_tokens"] = json!(6);
        stream.feed(HOST, chat_usage_chunk(&initial, false).as_bytes());
        let mut corrected = json!({"completion_tokens": 2, "total_tokens": 7});
        if let Some(details) = details {
            corrected["prompt_tokens_details"] = details;
        }
        let mut wire = stream.feed(HOST, chat_usage_chunk(&corrected, true).as_bytes());
        wire.extend(stream.finish(HOST));
        let terminal = sse_json(&wire)
            .find(|frame| frame["candidates"][0]["finishReason"] == "STOP")
            .expect("translated Gemini completion");
        let usage = &terminal["usageMetadata"];
        assert_eq!(usage["promptTokenCount"], 5);
        assert_eq!(usage["cachedContentTokenCount"], expected_cache);
        assert_eq!(usage["candidatesTokenCount"], 2);
        assert_eq!(usage["totalTokenCount"], 7);
        let accounting = stream.usage().unwrap().to_token_usage();
        assert_eq!(
            accounting.exact_counts,
            exact(&[
                ("input", expected_input),
                ("cache_read", expected_cache),
                ("output", 2)
            ])
        );
        assert_eq!(
            (accounting.input, accounting.cache_read, accounting.output),
            (expected_input, Some(expected_cache), 2)
        );
    }
}

#[test]
fn an_unproven_ttl_partition_cannot_bill_writes_on_any_read_path() {
    for (prompt, details, expected) in [
        (
            None,
            json!({"cached_tokens": 2, "cache_write_tokens": 3,
                "cache_write_tokens_details": {"ttl_30m_tokens": 1, "ttl_12h_tokens": 2}}),
            exact(&[("output", 1), ("cache_read", 2)]),
        ),
        (
            Some(5),
            json!({"cache_write_tokens": 3,
                "cache_write_tokens_details": {"ttl_30m_tokens": 1, "ttl_12h_tokens": 2}}),
            exact(&[("output", 1)]),
        ),
    ] {
        let mut chat = json!({"prompt_tokens_details": details, "completion_tokens": 1});
        let mut responses = json!({"input_tokens_details": details, "output_tokens": 1});
        if let Some(prompt) = prompt {
            chat["prompt_tokens"] = json!(prompt);
            responses["input_tokens"] = json!(prompt);
        }
        for (path, observed) in observe_every_path(&chat, &responses) {
            assert_eq!(observed.billing.exact_counts, expected, "{path}");
            assert!(
                observed.billing.refused_counts.iter().any(|reason| reason
                    .contains("requires an inclusive prompt and explicit cached tokens")),
                "{path}"
            );
            if let Some(public) = observed.public {
                let (input, output) = if path.starts_with("chat") {
                    ("prompt_tokens", "completion_tokens")
                } else {
                    ("input_tokens", "output_tokens")
                };
                assert_public_output_only(&public, input, output, 1);
            }
        }
    }
}

#[test]
fn a_sparse_ttl_partition_waits_for_explicit_read_evidence() {
    let initial = json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6});
    let aggregate = json!({"completion_tokens": 2, "total_tokens": 7,
        "prompt_tokens_details": {"cache_write_tokens": 2}});
    let mut partition = aggregate.clone();
    partition["prompt_tokens_details"]["cache_write_tokens_details"] =
        json!({"ttl_30m_tokens": 1, "ttl_12h_tokens": 1});
    for native in [false, true] {
        for (update, add_read) in [(&aggregate, false), (&partition, false), (&partition, true)] {
            let mut stream = if native {
                StreamTranslate::new_same_proto("openai")
            } else {
                StreamTranslate::new("responses", "openai")
            }
            .expect("stream");
            stream.set_client_include_usage(true);
            let mut wire = stream.feed(HOST, chat_usage_chunk(&initial, true).as_bytes());
            wire.extend(stream.feed(HOST, chat_usage_chunk(update, false).as_bytes()));
            let interim = stream.usage().unwrap().to_token_usage();
            if update == &aggregate {
                assert_eq!(
                    interim.exact_counts,
                    exact(&[("input", 3), ("cache_write", 2), ("output", 2),])
                );
                assert!(interim.refused_counts.is_empty(), "{interim:?}");
            } else {
                assert_eq!(interim.exact_counts, exact(&[("output", 2)]));
                assert!(!interim.refused_counts.is_empty(), "{interim:?}");
            }
            if add_read {
                let zero = json!({"completion_tokens": 2, "total_tokens": 7,
                    "prompt_tokens_details": {"cached_tokens": 0}});
                wire.extend(stream.feed(HOST, chat_usage_chunk(&zero, false).as_bytes()));
            }
            wire.extend(stream.finish(HOST));
            let final_usage = stream.usage().unwrap().to_token_usage();
            if add_read {
                assert_eq!(
                    final_usage.exact_counts,
                    exact(&[
                        ("input", 3),
                        ("cache_read", 0),
                        ("cache_write_30m", 1),
                        ("cache_write_12h", 1),
                        ("output", 2),
                    ])
                );
                assert!(final_usage.refused_counts.is_empty(), "{final_usage:?}");
            } else {
                assert_eq!(final_usage.exact_counts, interim.exact_counts);
            }
            assert!(final_usage.residual_units.is_empty());
            if !native {
                let terminal = sse_json(&wire)
                    .find(|frame| frame["type"] == "response.completed")
                    .unwrap();
                let usage = &terminal["response"]["usage"];
                if update == &aggregate || add_read {
                    assert_eq!(usage["input_tokens"], 5);
                    assert_eq!(usage["total_tokens"], 7);
                    assert_eq!(usage["output_tokens"], 2);
                } else {
                    assert_public_output_only(usage, "input_tokens", "output_tokens", 2);
                    assert!(usage["input_tokens_details"]
                        .get("cache_write_tokens_details")
                        .is_none());
                }
            }
        }
    }
}

#[test]
fn fresh_inclusive_usage_retires_the_old_prompt_refusal() {
    for native in [false, true] {
        for invalid in [json!(6), json!("6")] {
            let mut stream = if native {
                StreamTranslate::new_same_proto("openai")
            } else {
                StreamTranslate::new("responses", "openai")
            }
            .expect("stream");
            let initial = json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6,
                "prompt_tokens_details": {"cached_tokens": invalid}});
            let mut wire = stream.feed(HOST, chat_usage_chunk(&initial, true).as_bytes());
            assert!(!stream.usage().unwrap().detail.refused_counts.is_empty());
            let corrected = json!({"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7});
            wire.extend(stream.feed(HOST, chat_usage_chunk(&corrected, false).as_bytes()));
            wire.extend(stream.finish(HOST));
            let settled = stream.usage().unwrap().to_token_usage();
            assert_eq!(settled.exact_counts, exact(&[("input", 5), ("output", 2)]));
            assert!(settled.refused_counts.is_empty(), "{settled:?}");
            if !native {
                let terminal = sse_json(&wire)
                    .find(|frame| frame["type"] == "response.completed")
                    .unwrap();
                let usage = &terminal["response"]["usage"];
                assert_eq!(usage["input_tokens"], 5);
                assert_eq!(usage["output_tokens"], 2);
                assert_eq!(usage["total_tokens"], 7);
            }
        }
    }
}

#[test]
fn a_sparse_chat_read_correction_restores_the_inclusive_prompt_and_current_write_report() {
    for native in [false, true] {
        for ttl in [false, true] {
            for malformed_read in [false, true] {
                let mut stream = if native {
                    StreamTranslate::new_same_proto("openai")
                } else {
                    StreamTranslate::new("responses", "openai")
                }
                .expect("stream");
                stream.set_client_include_usage(true);
                let mut initial = json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6,
                    "prompt_tokens_details": {"cached_tokens": 2, "cache_write_tokens": 1}});
                let write = if ttl {
                    initial["prompt_tokens_details"]["cache_write_tokens_details"] =
                        json!({"ttl_30m_tokens": 1, "ttl_12h_tokens": 0});
                    vec![("cache_write_30m", 1), ("cache_write_12h", 0)]
                } else {
                    vec![("cache_write", 1)]
                };
                let mut wire = stream.feed(HOST, chat_usage_chunk(&initial, true).as_bytes());
                let mut initial_classes = vec![("input", 2), ("cache_read", 2), ("output", 1)];
                initial_classes.extend_from_slice(&write);
                assert_eq!(
                    stream.usage().unwrap().detail.exact_counts,
                    exact(&initial_classes)
                );

                let cached = if malformed_read { json!("6") } else { json!(6) };
                let bad = json!({"prompt_tokens_details": {"cached_tokens": cached}});
                wire.extend(stream.feed(HOST, chat_usage_chunk(&bad, false).as_bytes()));
                let refused = stream.usage().unwrap().to_token_usage();
                let mut expected = vec![("output", 1)];
                if malformed_read && !ttl {
                    expected.extend_from_slice(&write);
                }
                assert_eq!(refused.exact_counts, exact(&expected), "{refused:?}");
                assert!(!refused.refused_counts.is_empty());

                let corrected = json!({"completion_tokens": 2, "total_tokens": 7,
                    "prompt_tokens_details": {"cached_tokens": 1}});
                wire.extend(stream.feed(HOST, chat_usage_chunk(&corrected, false).as_bytes()));
                wire.extend(stream.finish(HOST));
                let reported = stream.usage().unwrap();
                let billed = reported.to_token_usage();
                let mut expected = vec![("input", 3), ("cache_read", 1), ("output", 2)];
                expected.extend_from_slice(&write);
                assert_eq!(billed.exact_counts, exact(&expected), "{billed:?}");
                assert_eq!(
                    (billed.input, billed.cache_read, billed.cache_creation),
                    (3, Some(1), Some(1))
                );
                assert!(billed.refused_counts.is_empty(), "{billed:?}");
                assert!(reported.detail.usage_identity_note.is_none());
                if !native {
                    let terminal = sse_json(&wire)
                        .find(|frame| frame["type"] == "response.completed")
                        .unwrap();
                    let usage = &terminal["response"]["usage"];
                    assert_eq!(usage["input_tokens"], 5);
                    assert_eq!(usage["output_tokens"], 2);
                    assert_eq!(usage["total_tokens"], 7);
                    assert_eq!(usage["input_tokens_details"]["cached_tokens"], 1);
                    assert_eq!(usage["input_tokens_details"]["cache_write_tokens"], 1);
                    if ttl {
                        assert_eq!(
                            usage["input_tokens_details"]["cache_write_tokens_details"]
                                ["ttl_30m_tokens"],
                            1
                        );
                        assert_eq!(
                            usage["input_tokens_details"]["cache_write_tokens_details"]
                                ["ttl_12h_tokens"],
                            0
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn an_explicit_chat_total_correction_retires_the_old_total_refusal_independently() {
    for native in [false, true] {
        for explicit_total in [false, true] {
            let mut stream = if native {
                StreamTranslate::new_same_proto("openai")
            } else {
                StreamTranslate::new("responses", "openai")
            }
            .expect("stream");
            let initial = json!({"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": "bad",
                "prompt_tokens_details": {"cached_tokens": 6}});
            let mut wire = stream.feed(HOST, chat_usage_chunk(&initial, true).as_bytes());
            assert_eq!(stream.usage().unwrap().detail.refused_counts.len(), 2);
            let mut corrected = json!({"prompt_tokens": 5, "completion_tokens": 2});
            if explicit_total {
                corrected["total_tokens"] = json!(7);
            }
            wire.extend(stream.feed(HOST, chat_usage_chunk(&corrected, false).as_bytes()));
            wire.extend(stream.finish(HOST));
            let usage = stream.usage().unwrap();
            let billed = usage.to_token_usage();
            assert_eq!(billed.exact_counts, exact(&[("input", 5), ("output", 2)]));
            assert!(usage.detail.usage_identity_note.is_none());
            if explicit_total {
                assert!(billed.refused_counts.is_empty(), "{billed:?}");
            } else {
                assert_eq!(billed.refused_counts.len(), 1, "{billed:?}");
                assert!(
                    billed.refused_counts[0].contains("stated total"),
                    "{billed:?}"
                );
            }
            if !native {
                let terminal = sse_json(&wire)
                    .find(|frame| frame["type"] == "response.completed")
                    .unwrap();
                let usage = &terminal["response"]["usage"];
                assert_eq!(usage["output_tokens"], 2);
                if explicit_total {
                    assert_eq!(usage["input_tokens"], 5);
                    assert_eq!(usage["total_tokens"], 7);
                } else {
                    assert_eq!(usage.get("total_tokens"), Some(&serde_json::Value::Null));
                }
            }
        }
    }
}

#[test]
fn a_prompt_only_correction_preserves_independent_unresolved_refusals() {
    let initial = json!({"prompt_tokens": 5, "completion_tokens": "unreadable",
        "total_tokens": "unreadable", "prompt_tokens_details": {"cached_tokens": 6}});
    let corrected = json!({"prompt_tokens": 5});
    for native in [false, true] {
        let mut stream = if native {
            StreamTranslate::new_same_proto("openai")
        } else {
            StreamTranslate::new("responses", "openai")
        }
        .expect("stream");
        let mut wire = stream.feed(HOST, chat_usage_chunk(&initial, true).as_bytes());
        wire.extend(stream.feed(HOST, chat_usage_chunk(&corrected, false).as_bytes()));
        wire.extend(stream.finish(HOST));
        let usage = stream.usage().unwrap();
        assert!(usage.detail.token_count_refusals.output);
        assert_eq!(
            usage.detail.stated_token_total,
            crate::codec::ir::StatedTokenTotal::Refused
        );
        let settled = usage.to_token_usage();
        assert_eq!(settled.exact_counts, exact(&[("input", 5)]));
        assert_eq!(settled.refused_counts.len(), 2, "{settled:?}");
        assert!(settled
            .refused_counts
            .iter()
            .any(|reason| reason.contains("completion_tokens")));
        assert!(settled
            .refused_counts
            .iter()
            .any(|reason| reason.contains("stated total")));
        if !native {
            let terminal = sse_json(&wire)
                .find(|frame| frame["type"] == "response.completed")
                .unwrap();
            let usage = &terminal["response"]["usage"];
            assert_eq!(usage.get("total_tokens"), Some(&serde_json::Value::Null));
            assert_eq!(usage.get("output_tokens"), Some(&serde_json::Value::Null));
        }
    }
}

#[test]
fn a_sparse_ttl_partition_is_resliced_against_the_chat_prompt() {
    let mut stream = StreamTranslate::new("gemini", "openai").expect("stream");
    let (mut initial, _) = spelled(5, json!({"cached_tokens": 2}), 1);
    initial["total_tokens"] = json!(6);
    stream.feed(HOST, chat_usage_chunk(&initial, false).as_bytes());
    let update = json!({"completion_tokens": 2, "total_tokens": 7,
        "prompt_tokens_details": {"cache_write_tokens": 2,
            "cache_write_tokens_details": {"ttl_30m_tokens": 1, "ttl_12h_tokens": 1}}});
    let mut wire = stream.feed(HOST, chat_usage_chunk(&update, true).as_bytes());
    wire.extend(stream.finish(HOST));
    let terminal = sse_json(&wire)
        .find(|frame| frame["candidates"][0]["finishReason"] == "STOP")
        .expect("translated Gemini completion");
    assert_eq!(terminal["usageMetadata"]["promptTokenCount"], 5);
    assert_eq!(terminal["usageMetadata"]["totalTokenCount"], 7);
    let usage = stream.usage().unwrap().to_token_usage();
    assert_eq!(
        usage.exact_counts,
        exact(&[
            ("input", 1),
            ("cache_read", 2),
            ("cache_write_30m", 1),
            ("cache_write_12h", 1),
            ("output", 2)
        ])
    );
}

#[test]
fn a_zero_inclusive_prompt_replaces_earlier_chat_cache_usage() {
    let mut stream = StreamTranslate::new("gemini", "openai").expect("stream");
    let (initial, _) = spelled(5, json!({"cached_tokens": 2, "cache_write_tokens": 1}), 1);
    stream.feed(HOST, chat_usage_chunk(&initial, false).as_bytes());
    let update = json!({"prompt_tokens": 0, "completion_tokens": 2, "total_tokens": 2});
    let mut wire = stream.feed(HOST, chat_usage_chunk(&update, true).as_bytes());
    wire.extend(stream.finish(HOST));
    let terminal = sse_json(&wire)
        .find(|frame| frame["candidates"][0]["finishReason"] == "STOP")
        .expect("translated Gemini completion");
    let usage = &terminal["usageMetadata"];
    assert_eq!(usage["promptTokenCount"], 0);
    assert!(usage.get("cachedContentTokenCount").is_none());
    assert_eq!(usage["totalTokenCount"], 2);
    let billed = stream.usage().unwrap().to_token_usage();
    assert_eq!(billed.exact_counts, exact(&[("input", 0), ("output", 2)]));
    assert_eq!(
        (billed.input, billed.cache_read, billed.cache_creation),
        (0, None, None)
    );
}

#[test]
fn a_sparse_chat_cache_correction_cannot_exceed_the_last_inclusive_prompt() {
    let mut stream = StreamTranslate::new("gemini", "openai").expect("stream");
    let (mut original, _) = spelled(5, json!({"cached_tokens": 2}), 1);
    original["total_tokens"] = json!(6);
    stream.feed(HOST, chat_usage_chunk(&original, false).as_bytes());
    let corrected = json!({"completion_tokens": 2, "total_tokens": 7,
        "prompt_tokens_details": {"cached_tokens": 6}});
    let mut wire = stream.feed(HOST, chat_usage_chunk(&corrected, true).as_bytes());
    wire.extend(stream.finish(HOST));
    let terminal = sse_json(&wire)
        .find(|frame| frame["candidates"][0]["finishReason"] == "STOP")
        .expect("translated Gemini completion");
    let usage = &terminal["usageMetadata"];
    for name in [
        "promptTokenCount",
        "totalTokenCount",
        "cachedContentTokenCount",
    ] {
        assert_eq!(usage.get(name), Some(&serde_json::Value::Null));
    }
    assert_eq!(usage["candidatesTokenCount"], 2);
    assert_stream_output_only(&stream, 2);
}

#[test]
fn responses_keeps_its_single_terminal_usage_with_omitted_or_zero_cache() {
    for explicit_zero in [false, true] {
        let mut usage = json!({"input_tokens": 5, "output_tokens": 2, "total_tokens": 7});
        if explicit_zero {
            usage["input_tokens_details"] = json!({"cached_tokens": 0, "cache_write_tokens": 0});
        }
        let created = json!({"type": "response.created", "response": {
            "id": "resp_cache", "object": "response", "model": "gpt-5.6",
            "status": "in_progress", "created_at": 1, "output": [], "usage": null
        }});
        let completed = json!({"type": "response.completed", "response": {
            "id": "resp_cache", "object": "response", "model": "gpt-5.6",
            "status": "completed", "created_at": 1, "output": [], "usage": usage
        }});
        let mut stream = StreamTranslate::new("openai", "responses").expect("stream");
        stream.set_client_include_usage(true);
        let mut wire = stream.feed(
            HOST,
            format!("event: response.created\ndata: {created}\n\n").as_bytes(),
        );
        wire.extend(stream.feed(
            HOST,
            format!("event: response.completed\ndata: {completed}\n\n").as_bytes(),
        ));
        wire.extend(stream.finish(HOST));
        let trailer = sse_json(&wire)
            .find(|frame| frame.get("usage").is_some_and(serde_json::Value::is_object))
            .expect("translated Chat usage trailer");
        assert_eq!(trailer["usage"]["prompt_tokens"], 5);
        assert_eq!(trailer["usage"]["completion_tokens"], 2);
        assert_eq!(trailer["usage"]["total_tokens"], 7);
        let settled = stream.usage().unwrap().to_token_usage();
        let mut classes = vec![("input", 5), ("output", 2)];
        if explicit_zero {
            classes.extend([("cache_read", 0), ("cache_write", 0)]);
        }
        assert_eq!(settled.exact_counts, exact(&classes));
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
