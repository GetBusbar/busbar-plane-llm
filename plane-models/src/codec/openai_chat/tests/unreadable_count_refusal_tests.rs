//! Unreadable billed counts are refused independently while readable counts remain billable.

use super::*;

#[test]
fn buffered_response_refuses_a_stringified_count_and_bills_the_readable_ones() {
    let body = serde_json::json!({
        "id": "c", "object": "chat.completion", "model": "gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": "1500", "completion_tokens": 9}
    });
    let ir = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("an unreadable count refuses itself, never the answer");
    assert_eq!(
        (ir.usage.input_tokens, ir.usage.output_tokens),
        (0, 9),
        "the refused prompt_tokens bills nothing; completion_tokens bills as stated"
    );
}

#[test]
fn buffered_response_with_an_absent_count_still_reads_as_zero() {
    let body = serde_json::json!({
        "id": "c", "object": "chat.completion", "model": "gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": {"completion_tokens": 9}
    });
    let ir = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("an absent count is zero");
    assert_eq!(ir.usage.input_tokens, 0);
    assert_eq!(ir.usage.output_tokens, 9);
}

#[test]
fn streaming_usage_chunk_refuses_a_stringified_count_and_bills_the_readable_ones() {
    let mut state = crate::codec::ir::StreamDecodeState::default();
    let chunk = serde_json::json!({
        "id": "c", "object": "chat.completion.chunk", "model": "gpt-4o",
        "choices": [],
        "usage": {"prompt_tokens": 10, "completion_tokens": "9"}
    });
    let ev =
        OpenAiReader.read_response_events(crate::codec::test_host::HOST, "", &chunk, &mut state);
    assert!(
        !ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))),
        "an unreadable count refuses itself, never the stream; got {ev:?}"
    );
    let streamed = ev
        .iter()
        .find_map(|e| match e {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the usage chunk carries its readable usage: {ev:?}"));
    assert_eq!(
        (streamed.input, streamed.output),
        (10, 0),
        "prompt_tokens bills as stated; the refused completion_tokens bills nothing"
    );
}

#[test]
fn truncated_recovery_refuses_a_stringified_count_and_recovers_the_readable_ones() {
    let tail = br#"{"usage":{"prompt_tokens":"1500","completion_tokens":9}}"#;
    let u = OpenAiReader
        .recover_truncated_usage(tail)
        .expect("the readable counts recover");
    assert_eq!((u.input, u.output), (0, 9));
    let tail = br#"{"usage":{"completion_tokens":9}}"#;
    let u = OpenAiReader
        .recover_truncated_usage(tail)
        .expect("an absent count still recovers");
    assert_eq!((u.input, u.output), (0, 9));
}

fn chat_body(usage: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": "c", "object": "chat.completion", "model": "gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": usage
    })
}

/// The cache-write slice keeps its own tier on every path (owner LEDGER-100: every reported count
/// is ledgered under its own class; OpenAI bills a write at its own rate, not inside the input).
/// An unreadable slice refuses the input it would be subtracted from, as on Responses; a `null`
/// slice is absence.
#[test]
fn cache_write_tokens_keep_their_own_tier_on_every_path() {
    let n = |s: &str| busbar_contract::Count::parse(s).unwrap();
    for spelling in [
        serde_json::json!(40),
        serde_json::json!("40"),
        serde_json::Value::Null,
    ] {
        let (expected, exact, refused): (_, Option<std::collections::BTreeMap<_, _>>, _) =
            if spelling.is_number() {
                (
                    (60, 9, Some(40)),
                    Some(
                        [
                            ("input".to_owned(), n("60")),
                            ("output".to_owned(), n("9")),
                            ("cache_write".to_owned(), n("40")),
                        ]
                        .into(),
                    ),
                    false,
                )
            } else if spelling.is_null() {
                (
                    (100, 9, None),
                    Some(
                        [
                            ("input".to_owned(), n("100")),
                            ("output".to_owned(), n("9")),
                        ]
                        .into(),
                    ),
                    false,
                )
            } else {
                (
                    (0, 9, None),
                    Some([("output".to_owned(), n("9"))].into()),
                    true,
                )
            };
        let usage = serde_json::json!({
            "prompt_tokens": 100, "completion_tokens": 9,
            "prompt_tokens_details": {"cache_write_tokens": spelling}
        });
        let ir = OpenAiReader
            .read_response(crate::codec::test_host::HOST, &chat_body(usage.clone()))
            .expect("the cache-write slice never refuses the answer");
        let t = ir.usage.to_token_usage();
        assert_eq!((t.input, t.output, t.cache_creation), expected);

        let mut state = crate::codec::ir::StreamDecodeState::default();
        let chunk = serde_json::json!({
            "id": "c", "object": "chat.completion.chunk", "model": "gpt-4o",
            "choices": [],
            "usage": usage
        });
        let ev = OpenAiReader.read_response_events(
            crate::codec::test_host::HOST,
            "",
            &chunk,
            &mut state,
        );
        let streamed = ev
            .iter()
            .find_map(|e| match e {
                IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the usage chunk carries its usage: {ev:?}"));
        assert_eq!(
            (streamed.input, streamed.output, streamed.cache_creation),
            expected
        );

        let tail = format!(r#"{{"usage":{usage}}}"#);
        let recovered = OpenAiReader
            .recover_truncated_usage(tail.as_bytes())
            .expect("the usage recovers");
        assert_eq!(
            (recovered.input, recovered.output, recovered.cache_creation),
            expected
        );
        for observed in [&t, &streamed, &recovered] {
            assert_eq!(observed.exact_counts, exact, "{spelling}");
            assert_eq!(
                !observed.refused_counts.is_empty(),
                refused,
                "{spelling}: {:?}",
                observed.refused_counts
            );
        }
    }
}

#[test]
fn cache_write_attribution_round_trips_buffered_and_streamed_chat_output() {
    let host = crate::codec::test_host::HOST;
    for wire_usage in [
        serde_json::json!({"prompt_tokens":100,"completion_tokens":9,
            "prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30,"audio_tokens":4,"text_tokens":90,"image_tokens":6}}),
        serde_json::json!({"prompt_tokens":0,"completion_tokens":0}),
        serde_json::json!({"prompt_tokens":0,"completion_tokens":0,
            "prompt_tokens_details":{"cache_write_tokens":0}}),
        serde_json::from_str(r#"{"prompt_tokens":18446744073709551646,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":18446744073709551616}}"#).unwrap(),
        serde_json::json!({"prompt_tokens":100,"completion_tokens":9,
            "prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30,
                "cache_write_tokens_details":{"ttl_30m_tokens":0,"ttl_12h_tokens":30}}}),
        serde_json::json!({"prompt_tokens":100,"completion_tokens":9,
            "prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30,
                "cache_write_tokens_details":{"ttl_30m_tokens":10.125,"ttl_12h_tokens":19.875}}}),
    ] {
        let response = OpenAiReader.read_response(host, &chat_body(wire_usage.clone())).unwrap();
        assert!(response.usage.detail.refused_counts.is_empty());
        let buffered = openai_writer().write_response(host, &response);
        let (_, streamed) = openai_writer().write_response_event(host, &IrStreamEvent::MessageDelta {
            stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
            stop_sequence: None,
            usage: response.usage.clone(),
            stop_detail: None,
        }).expect("usage frame");
        for output in [&buffered, &streamed] {
            assert_eq!(output["usage"]["prompt_tokens"], wire_usage["prompt_tokens"]);
            for key in ["cached_tokens", "cache_write_tokens", "cache_write_tokens_details"] {
                assert_eq!(
                    output["usage"]["prompt_tokens_details"].get(key),
                    wire_usage["prompt_tokens_details"].get(key),
                    "{key}: {output}"
                );
            }
        }
        for key in ["audio_tokens", "text_tokens", "image_tokens"] {
            assert_eq!(buffered["usage"]["prompt_tokens_details"].get(key),
                wire_usage["prompt_tokens_details"].get(key));
        }
        let reread = OpenAiReader.read_response(host, &buffered).unwrap();
        let events = OpenAiReader.read_response_events(host, "", &streamed,
            &mut crate::codec::ir::StreamDecodeState::default());
        let streamed_usage = events.iter().find_map(|event| match event {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage),
            _ => None,
        }).expect("reread usage");
        for usage in [&reread.usage, streamed_usage] {
            assert_eq!(usage.detail.exact_counts, response.usage.detail.exact_counts);
            assert_eq!(usage.input_tokens, response.usage.input_tokens);
            assert_eq!(usage.cache_read_input_tokens, response.usage.cache_read_input_tokens);
            assert_eq!(usage.cache_creation_input_tokens, response.usage.cache_creation_input_tokens);
            assert!(usage.detail.refused_counts.is_empty());
        }
    }
}

#[test]
fn legacy_cache_write_zero_is_reported_without_inventing_absent_writes() {
    let host = crate::codec::test_host::HOST;
    for writes in [None, Some(0), Some(30)] {
        let response = crate::codec::ir::IrResponse {
            usage: crate::codec::ir::IrUsage {
                cache_creation_input_tokens: writes,
                ..Default::default()
            },
            ..Default::default()
        };
        let buffered = openai_writer().write_response(host, &response);
        let (_, streamed) = openai_writer()
            .write_response_event(
                host,
                &IrStreamEvent::MessageDelta {
                    stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
                    stop_sequence: None,
                    usage: response.usage,
                    stop_detail: None,
                },
            )
            .expect("terminal frame");
        for output in [&buffered, &streamed] {
            assert_eq!(
                output["usage"]["prompt_tokens_details"]
                    .get("cache_write_tokens")
                    .and_then(serde_json::Value::as_u64),
                writes
            );
        }
    }
}
