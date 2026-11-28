//! Unreadable billed counts are refused independently while readable counts remain billable.

use super::*;

fn response(usage: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": "resp_1",
        "object": OBJ_RESPONSE,
        "created_at": 1_700_000_000_u64,
        "status": STATUS_COMPLETED,
        "model": "gpt-4o",
        "output": [{
            "type": ITEM_TYPE_MESSAGE,
            "role": "assistant",
            "content": [{"type": CONTENT_TYPE_OUTPUT_TEXT, "text": "hi"}]
        }],
        "usage": usage
    })
}

#[test]
fn buffered_response_refuses_a_stringified_count_and_bills_the_readable_ones() {
    let ir = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &response(serde_json::json!({"input_tokens": "1500", "output_tokens": 9, "total_tokens": 1509})),
        )
        .expect("an unreadable count refuses itself, never the answer");
    assert_eq!((ir.usage.input_tokens, ir.usage.output_tokens), (0, 9));
    assert_eq!(
        ir.usage.detail.usage_identity_note, None,
        "no stated-total gap prices the refused count back in"
    );
}

#[test]
fn buffered_response_with_an_absent_count_still_reads_as_zero() {
    let ir = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &response(serde_json::json!({"output_tokens": 9})),
        )
        .expect("an absent count is zero");
    assert_eq!(ir.usage.input_tokens, 0);
    assert_eq!(ir.usage.output_tokens, 9);
}

/// The (input, output) a `response.completed` terminal's events carry, and the events.
fn completed_tokens(usage: serde_json::Value) -> (Option<(u64, u64)>, Vec<IrStreamEvent>) {
    let mut state = crate::codec::ir::StreamDecodeState::default();
    let completed = serde_json::json!({
        "response": {"status": STATUS_COMPLETED, "usage": usage}
    });
    let ev = ResponsesReader.read_response_events(
        crate::codec::test_host::HOST,
        EVT_RESPONSE_COMPLETED,
        &completed,
        &mut state,
    );
    let tokens = ev.iter().find_map(|e| match e {
        IrStreamEvent::MessageDelta { usage, .. } => {
            Some((usage.input_tokens, usage.output_tokens))
        }
        _ => None,
    });
    (tokens, ev)
}

#[test]
fn streaming_terminal_refuses_a_stringified_count_and_bills_the_readable_ones() {
    let (tokens, ev) =
        completed_tokens(serde_json::json!({"input_tokens": 10, "output_tokens": "9"}));
    assert!(
        !ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))),
        "an unreadable count refuses itself, never the stream; got {ev:?}"
    );
    assert_eq!(tokens, Some((10, 0)), "{ev:?}");
}

#[test]
fn truncated_recovery_refuses_a_stringified_count_and_recovers_the_readable_ones() {
    let tail = br#"{"usage":{"input_tokens":"1500","output_tokens":9}}"#;
    let u = ResponsesReader
        .recover_truncated_usage(tail)
        .expect("the readable counts recover");
    assert_eq!((u.input, u.output), (0, 9));
    let tail = br#"{"usage":{"output_tokens":9}}"#;
    let u = ResponsesReader
        .recover_truncated_usage(tail)
        .expect("an absent count still recovers");
    assert_eq!((u.input, u.output), (0, 9));
}

// The normalized input is total minus cache. An unreadable cache operand makes that
// derived class unknown; it must never turn the full prompt into uncached billing.
fn assert_refused_cache_preserves_output(usage: &busbar_plugin_sdk::billing::TokenUsage) {
    assert_eq!(
        usage.exact_counts,
        Some(
            [(
                "output".to_owned(),
                busbar_plugin_sdk::count::Count::parse("9").unwrap()
            )]
            .into()
        )
    );
    assert!(!usage.refused_counts.is_empty());
    assert_eq!(usage.output, 9);
}

#[test]
fn buffered_response_refuses_an_unreadable_cache_count_on_its_own() {
    let ir = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &response(serde_json::json!({
                "input_tokens": 100, "output_tokens": 9,
                "input_tokens_details": {"cached_tokens": "40"}
            })),
        )
        .expect("a refused cache count never refuses the answer");
    assert_eq!(ir.usage.cache_read_input_tokens, None);
    assert_refused_cache_preserves_output(&ir.usage.to_token_usage());
}

#[test]
fn buffered_response_cache_counts_absent_null_and_readable_still_read() {
    let ir = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &response(serde_json::json!({
                "input_tokens": 100, "output_tokens": 9,
                "input_tokens_details": {"cached_tokens": null}
            })),
        )
        .expect("a null cache count is absence");
    assert_eq!(ir.usage.cache_read_input_tokens, None);
    assert_eq!(ir.usage.cache_creation_input_tokens, None);
    let ir = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &response(serde_json::json!({
                "input_tokens": 100, "output_tokens": 9,
                "input_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 20}
            })),
        )
        .expect("readable cache counts read");
    assert_eq!(ir.usage.cache_read_input_tokens, Some(30));

    assert_eq!(ir.usage.cache_creation_input_tokens, Some(20));
    assert_eq!(ir.usage.input_tokens, 50);
}

#[test]
fn streaming_terminal_refuses_an_unreadable_cache_count_on_its_own() {
    let (tokens, ev) = completed_tokens(serde_json::json!({
        "input_tokens": 100, "output_tokens": 9, "input_tokens_details": {"cached_tokens": "40"}
    }));
    assert!(
        !ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))),
        "a refused cache count never refuses the stream; got {ev:?}"
    );
    assert_eq!(tokens, Some((0, 9)), "{ev:?}");
    let usage = ev
        .iter()
        .find_map(|event| match event {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
            _ => None,
        })
        .expect("terminal carries the refusal and readable output");
    assert_refused_cache_preserves_output(&usage);
}

/// Cache-write counts retain their tier; an unreadable slice also refuses dependent uncached input.
#[test]
fn cache_write_tokens_keep_their_own_tier_on_every_path() {
    for spelling in [
        serde_json::json!(40),
        serde_json::json!("40"),
        serde_json::Value::Null,
    ] {
        let expected = if spelling.is_number() {
            (60, 9, Some(40))
        } else if spelling.is_null() {
            (100, 9, None)
        } else {
            (0, 9, None)
        };
        let refused = spelling.is_string();
        let usage = serde_json::json!({
            "input_tokens": 100, "output_tokens": 9,
            "input_tokens_details": {"cache_write_tokens": spelling}
        });
        let ir = ResponsesReader
            .read_response(crate::codec::test_host::HOST, &response(usage.clone()))
            .expect("the cache-write slice never refuses the answer");
        let t = ir.usage.to_token_usage();
        assert_eq!((t.input, t.output, t.cache_creation), expected);
        let mut state = crate::codec::ir::StreamDecodeState::default();
        let completed = serde_json::json!({
            "response": {"status": STATUS_COMPLETED, "usage": usage}
        });
        let ev = ResponsesReader.read_response_events(
            crate::codec::test_host::HOST,
            EVT_RESPONSE_COMPLETED,
            &completed,
            &mut state,
        );
        let streamed = ev
            .iter()
            .find_map(|e| match e {
                IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the terminal carries its usage: {ev:?}"));
        assert_eq!(
            (streamed.input, streamed.output, streamed.cache_creation),
            expected
        );
        let tail = format!(r#"{{"usage":{usage}}}"#);
        let recovered = ResponsesReader
            .recover_truncated_usage(tail.as_bytes())
            .expect("the usage recovers");
        assert_eq!(
            (recovered.input, recovered.output, recovered.cache_creation),
            expected
        );
        for observed in [&t, &streamed, &recovered] {
            if refused {
                assert_refused_cache_preserves_output(observed);
            } else if spelling.is_null() {
                // `null` is absence: nothing is subtracted and no write is ledgered.
                assert!(observed.refused_counts.is_empty());
                assert_eq!(
                    observed.exact_counts,
                    Some(
                        [
                            (
                                "input".to_owned(),
                                busbar_plugin_sdk::count::Count::parse("100").unwrap()
                            ),
                            (
                                "output".to_owned(),
                                busbar_plugin_sdk::count::Count::parse("9").unwrap()
                            ),
                        ]
                        .into()
                    )
                );
            } else {
                assert!(observed.refused_counts.is_empty());
                assert_eq!(
                    observed.exact_counts,
                    Some(
                        [
                            (
                                "input".to_owned(),
                                busbar_plugin_sdk::count::Count::parse("60").unwrap()
                            ),
                            (
                                "output".to_owned(),
                                busbar_plugin_sdk::count::Count::parse("9").unwrap()
                            ),
                            (
                                "cache_write".to_owned(),
                                busbar_plugin_sdk::count::Count::parse("40").unwrap()
                            ),
                        ]
                        .into()
                    )
                );
            }
        }
    }
}
