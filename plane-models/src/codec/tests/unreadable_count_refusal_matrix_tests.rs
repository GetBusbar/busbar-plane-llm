// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-dialect matrix for unreadable billed-count refusals: stringified/wrong-typed counts
//! refuse independently while readable sibling counts remain billable across buffered responses,
//! streaming frames, truncated-tail recovery, and leaf embeddings/rerank handlers.

use crate::codec::ir::{IrStreamEvent, StreamDecodeState};
use crate::codec::proto_codec::protocol_for;
use crate::codec::test_host::HOST;
use busbar_plugin_sdk::billing::TokenUsage;
use busbar_plugin_sdk::count::Count;
use serde_json::{json, Value};

fn response_body(dialect: &str, usage: Value) -> Value {
    match dialect {
        "anthropic" => json!({
            "role": "assistant", "content": [{"type": "text", "text": "hi"}],
            "stop_reason": "end_turn", "usage": usage
        }),
        "bedrock" => json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "hi"}]}},
            "stopReason": "end_turn", "usage": usage
        }),
        "cohere" => json!({
            "id": "c1", "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
            "finish_reason": "COMPLETE", "usage": usage
        }),
        "gemini" => json!({
            "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
            "usageMetadata": usage
        }),
        "openai" => json!({
            "id": "c", "object": "chat.completion", "model": "gpt-4o",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
            "usage": usage
        }),
        "responses" => json!({
            "id": "resp_1", "object": "response", "created_at": 1_700_000_000_u64,
            "status": "completed", "model": "gpt-4o",
            "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hi"}]}],
            "usage": usage
        }),
        other => panic!("unknown dialect {other}"),
    }
}

fn stream_events(dialect: &str, frames: &[(&str, Value)]) -> Vec<IrStreamEvent> {
    let reader_proto = protocol_for(dialect).unwrap();
    let reader = reader_proto.reader();
    let mut state = StreamDecodeState::default();
    let mut last = Vec::new();
    for (event_type, data) in frames {
        last = reader.read_response_events(HOST, event_type, data, &mut state);
    }
    last
}

fn delta_usage(events: &[IrStreamEvent]) -> Option<TokenUsage> {
    events.iter().find_map(|e| match e {
        IrStreamEvent::MessageStart {
            usage: Some(usage), ..
        }
        | IrStreamEvent::MessageDelta { usage, .. } => Some(usage.to_token_usage()),
        _ => None,
    })
}

#[test]
fn buffered_stringified_and_absent_counts_refuse_independently_across_all_dialects() {
    let stringified = [
        (
            "anthropic",
            json!({"input_tokens": "1500", "output_tokens": 9}),
            (0, 9),
            false,
        ),
        (
            "bedrock",
            json!({"inputTokens": "1500", "outputTokens": 9, "totalTokens": 1509}),
            (0, 9),
            true,
        ),
        (
            "cohere",
            json!({"tokens": {"input_tokens": "1500", "output_tokens": 9}}),
            (0, 9),
            false,
        ),
        (
            "cohere",
            json!({"billed_units": {"input_tokens": "1500"}}),
            (0, 0),
            false,
        ),
        (
            "gemini",
            json!({"promptTokenCount": "1500", "candidatesTokenCount": 9}),
            (0, 9),
            false,
        ),
        (
            "gemini",
            json!({"promptTokenCount": 10, "thoughtsTokenCount": "400"}),
            (10, 0),
            false,
        ),
        (
            "openai",
            json!({"prompt_tokens": "1500", "completion_tokens": 9}),
            (0, 9),
            false,
        ),
        (
            "responses",
            json!({"input_tokens": "1500", "output_tokens": 9, "total_tokens": 1509}),
            (0, 9),
            true,
        ),
    ];
    for (dialect, usage, want, check_no_note) in stringified {
        let ir = protocol_for(dialect)
            .unwrap()
            .reader()
            .read_response(HOST, &response_body(dialect, usage))
            .unwrap_or_else(|e| panic!("{dialect}: {e:?}"));
        let t = ir.usage.to_token_usage();
        assert_eq!((t.input, t.output), want, "{dialect}");
        if check_no_note {
            assert_eq!(ir.usage.detail.usage_identity_note, None, "{dialect}");
        }
    }

    let absent = [
        ("anthropic", json!({"output_tokens": 9})),
        ("bedrock", json!({"outputTokens": 9})),
        ("cohere", json!({"tokens": {"output_tokens": 9}})),
        ("gemini", json!({"candidatesTokenCount": 9})),
        ("openai", json!({"completion_tokens": 9})),
        ("responses", json!({"output_tokens": 9})),
    ];
    for (dialect, usage) in absent {
        let ir = protocol_for(dialect)
            .unwrap()
            .reader()
            .read_response(HOST, &response_body(dialect, usage))
            .unwrap_or_else(|e| panic!("{dialect}: {e:?}"));
        assert_eq!(
            (ir.usage.input_tokens, ir.usage.output_tokens),
            (0, 9),
            "{dialect}"
        );
    }
}

#[test]
fn streaming_stringified_counts_refuse_independently_across_all_dialects() {
    type StreamCase<'a> = (&'a str, Vec<(&'a str, Value)>, (u64, u64));
    let cases: [StreamCase<'_>; 7] = [
        (
            "anthropic",
            vec![(
                "message_start",
                json!({"type": "message_start", "message": {"id": "m", "role": "assistant", "usage": {"input_tokens": "1500", "output_tokens": 1}}}),
            )],
            (0, 1),
        ),
        (
            "anthropic",
            vec![(
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": "9"}}),
            )],
            (0, 0),
        ),
        (
            "bedrock",
            vec![
                ("", json!({"type": "messageStop", "stopReason": "end_turn"})),
                (
                    "",
                    json!({"type": "metadata", "usage": {"inputTokens": 5, "outputTokens": "27"}}),
                ),
            ],
            (5, 0),
        ),
        (
            "cohere",
            vec![(
                "",
                json!({"type": "message-end", "delta": {"finish_reason": "COMPLETE", "usage": {"tokens": {"input_tokens": 10, "output_tokens": "5"}}}}),
            )],
            (10, 0),
        ),
        (
            "gemini",
            vec![(
                "",
                response_body(
                    "gemini",
                    json!({"promptTokenCount": 18, "candidatesTokenCount": "89"}),
                ),
            )],
            (18, 0),
        ),
        (
            "openai",
            vec![(
                "",
                json!({"id": "c", "object": "chat.completion.chunk", "model": "gpt-4o", "choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": "9"}}),
            )],
            (10, 0),
        ),
        (
            "responses",
            vec![(
                "response.completed",
                json!({"response": {"status": "completed", "usage": {"input_tokens": 10, "output_tokens": "9"}}}),
            )],
            (10, 0),
        ),
    ];

    for (dialect, frames, want) in &cases {
        let ev = stream_events(dialect, frames);
        assert!(
            !ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))),
            "{dialect}: unreadable count must not fail stream: {ev:?}"
        );
        let u = delta_usage(&ev).unwrap_or_else(|| panic!("{dialect}: missing usage: {ev:?}"));
        assert_eq!((u.input, u.output), *want, "{dialect}: {ev:?}");
    }
}

#[test]
fn truncated_recovery_stringified_and_absent_counts_recover_across_all_dialects() {
    let cases: [(&str, &[u8], &[u8]); 6] = [
        (
            "anthropic",
            br#"{"usage":{"input_tokens":"1500","output_tokens":9}}"#,
            br#"{"usage":{"output_tokens":9}}"#,
        ),
        (
            "bedrock",
            br#"{"usage":{"inputTokens":"1500","outputTokens":9}}"#,
            br#"{"usage":{"outputTokens":9}}"#,
        ),
        (
            "cohere",
            br#"{"usage":{"tokens":{"input_tokens":"1500","output_tokens":9}}}"#,
            br#"{"usage":{"tokens":{"output_tokens":9}}}"#,
        ),
        (
            "gemini",
            br#"{"usageMetadata":{"promptTokenCount":"1500","candidatesTokenCount":9}}"#,
            br#"{"usageMetadata":{"candidatesTokenCount":9}}"#,
        ),
        (
            "openai",
            br#"{"usage":{"prompt_tokens":"1500","completion_tokens":9}}"#,
            br#"{"usage":{"completion_tokens":9}}"#,
        ),
        (
            "responses",
            br#"{"usage":{"input_tokens":"1500","output_tokens":9}}"#,
            br#"{"usage":{"output_tokens":9}}"#,
        ),
    ];
    for (dialect, stringified, absent) in cases {
        let reader_proto = protocol_for(dialect).unwrap();
        let reader = reader_proto.reader();
        for tail in [stringified, absent] {
            let u = reader
                .recover_truncated_usage(tail)
                .unwrap_or_else(|| panic!("{dialect}: tail must recover"));
            assert_eq!((u.input, u.output), (0, 9), "{dialect}");
        }
    }
}

fn assert_refused_cache_preserves_output(usage: &TokenUsage) {
    assert_eq!(
        usage.exact_counts,
        Some([("output".to_owned(), Count::parse("9").unwrap())].into())
    );
    assert!(!usage.refused_counts.is_empty());
    assert_eq!(usage.output, 9);
}

#[test]
fn openai_and_responses_cache_slices_refuse_and_preserve_tiers_on_every_path() {
    let n = |s: &str| Count::parse(s).unwrap();
    for dialect in ["openai", "responses"] {
        let reader_proto = protocol_for(dialect).unwrap();
        let reader = reader_proto.reader();
        for spelling in [json!(40), json!("40"), Value::Null] {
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
            let usage = if dialect == "openai" {
                json!({"prompt_tokens": 100, "completion_tokens": 9, "prompt_tokens_details": {"cache_write_tokens": spelling}})
            } else {
                json!({"input_tokens": 100, "output_tokens": 9, "input_tokens_details": {"cache_write_tokens": spelling}})
            };
            let buffered = reader
                .read_response(HOST, &response_body(dialect, usage.clone()))
                .expect("reads")
                .usage
                .to_token_usage();
            let frame = if dialect == "openai" {
                (
                    "",
                    json!({"id": "c", "object": "chat.completion.chunk", "model": "gpt-4o", "choices": [], "usage": usage}),
                )
            } else {
                (
                    "response.completed",
                    json!({"response": {"status": "completed", "usage": usage}}),
                )
            };
            let streamed = delta_usage(&stream_events(dialect, &[frame])).expect("stream usage");
            let recovered = reader
                .recover_truncated_usage(format!(r#"{{"usage":{usage}}}"#).as_bytes())
                .expect("recovers");
            for observed in [&buffered, &streamed, &recovered] {
                assert_eq!(
                    (observed.input, observed.output, observed.cache_creation),
                    expected
                );
                assert_eq!(observed.exact_counts, exact, "{dialect}: {spelling}");
                assert_eq!(
                    !observed.refused_counts.is_empty(),
                    refused,
                    "{dialect}: {spelling}"
                );
            }
        }
    }

    // Responses `cached_tokens` unreadable / null / readable across buffered and streaming.
    let resp_reader_proto = protocol_for("responses").unwrap();
    let resp_reader = resp_reader_proto.reader();
    let bad_cache = json!({"input_tokens": 100, "output_tokens": 9, "input_tokens_details": {"cached_tokens": "40"}});
    let ir = resp_reader
        .read_response(HOST, &response_body("responses", bad_cache.clone()))
        .expect("reads");
    assert_eq!(ir.usage.cache_read_input_tokens, None);
    assert_refused_cache_preserves_output(&ir.usage.to_token_usage());

    let ev = stream_events(
        "responses",
        &[(
            "response.completed",
            json!({"response": {"status": "completed", "usage": bad_cache}}),
        )],
    );
    assert!(!ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))));
    let streamed = delta_usage(&ev).expect("stream usage");
    assert_eq!((streamed.input, streamed.output), (0, 9));
    assert_refused_cache_preserves_output(&streamed);

    let null_cache = resp_reader
        .read_response(
            HOST,
            &response_body("responses", json!({"input_tokens": 100, "output_tokens": 9, "input_tokens_details": {"cached_tokens": null}})),
        )
        .expect("reads");
    assert_eq!(
        (
            null_cache.usage.cache_read_input_tokens,
            null_cache.usage.cache_creation_input_tokens
        ),
        (None, None)
    );

    let good_cache = resp_reader
        .read_response(
            HOST,
            &response_body("responses", json!({"input_tokens": 100, "output_tokens": 9, "input_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 20}})),
        )
        .expect("reads");
    assert_eq!(
        (
            good_cache.usage.input_tokens,
            good_cache.usage.cache_read_input_tokens,
            good_cache.usage.cache_creation_input_tokens
        ),
        (50, Some(30), Some(20))
    );
}

#[test]
fn anthropic_bedrock_and_cohere_detail_and_cache_refusals_stay_independent() {
    // Anthropic: cache_creation 5m/1h, server_tool_use, cache_read/cache_creation totals.
    let ant_proto = protocol_for("anthropic").unwrap();
    let ant = ant_proto.reader();
    let ant_details = [
        json!({"input_tokens": 5, "output_tokens": 9, "cache_creation_input_tokens": 40, "cache_creation": {"ephemeral_5m_input_tokens": "40", "ephemeral_1h_input_tokens": 0}}),
        json!({"input_tokens": 5, "output_tokens": 9, "cache_creation_input_tokens": 40, "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": "40"}}),
        json!({"input_tokens": 5, "output_tokens": 9, "server_tool_use": {"web_search_requests": "2"}}),
    ];
    for usage in &ant_details {
        let ir = ant
            .read_response(HOST, &response_body("anthropic", usage.clone()))
            .unwrap();
        assert_eq!((ir.usage.input_tokens, ir.usage.output_tokens), (5, 9));
        for (val, count) in [
            (
                usage.pointer("/cache_creation/ephemeral_5m_input_tokens"),
                ir.usage.detail.cache_creation_5m_input_tokens,
            ),
            (
                usage.pointer("/cache_creation/ephemeral_1h_input_tokens"),
                ir.usage.detail.cache_creation_1h_input_tokens,
            ),
            (
                usage.pointer("/server_tool_use/web_search_requests"),
                ir.usage.detail.web_search_requests,
            ),
        ] {
            if val.is_some_and(Value::is_string) {
                assert_eq!(count, None, "{usage}");
            }
        }
        for frame in [
            (
                "message_start",
                json!({"type": "message_start", "message": {"id": "m", "role": "assistant", "usage": usage}}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": usage}),
            ),
        ] {
            let u = delta_usage(&stream_events("anthropic", &[frame])).expect("usage");
            assert_eq!((u.input, u.output), (5, 9));
        }
        let rec = ant
            .recover_truncated_usage(format!("{{\"usage\":{usage}}}").as_bytes())
            .unwrap();
        assert_eq!((rec.input, rec.output), (5, 9));
        assert!(!rec.open_units.contains_key("search_units"));
        assert_eq!(
            rec.cache_creation,
            usage["cache_creation_input_tokens"].as_u64()
        );
    }
    for field in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
        let mut usage = json!({"input_tokens": 5, "output_tokens": 9, "cache_read_input_tokens": 11, "cache_creation_input_tokens": 13});
        usage[field] = json!("1500");
        let want = if field == "cache_read_input_tokens" {
            (None, Some(13))
        } else {
            (Some(11), None)
        };
        let buf = ant
            .read_response(HOST, &response_body("anthropic", usage.clone()))
            .unwrap()
            .usage
            .to_token_usage();
        let s1 = delta_usage(&stream_events(
            "anthropic",
            &[(
                "message_start",
                json!({"type": "message_start", "message": {"role": "assistant", "usage": usage}}),
            )],
        ))
        .unwrap();
        let s2 = delta_usage(&stream_events(
            "anthropic",
            &[(
                "message_delta",
                json!({"type": "message_delta", "delta": {}, "usage": usage}),
            )],
        ))
        .unwrap();
        let rec = ant
            .recover_truncated_usage(format!("{{\"usage\":{usage}}}").as_bytes())
            .unwrap();
        for u in [buf, s1, s2, rec] {
            assert_eq!((u.input, u.output), (5, 9));
            assert_eq!((u.cache_read, u.cache_creation), want);
        }
    }
    let ant_ok = ant
        .read_response(
            HOST,
            &response_body(
                "anthropic",
                json!({"input_tokens": 5, "output_tokens": 9, "cache_creation_input_tokens": 40,
                       "cache_creation": {"ephemeral_5m_input_tokens": 40, "ephemeral_1h_input_tokens": null},
                       "server_tool_use": {"web_search_requests": 2}}),
            ),
        )
        .unwrap();
    assert_eq!(ant_ok.usage.detail.cache_creation_5m_input_tokens, Some(40));
    assert_eq!(ant_ok.usage.detail.cache_creation_1h_input_tokens, None);
    assert_eq!(ant_ok.usage.detail.web_search_requests, Some(2));

    // Bedrock: cacheRead/cacheWrite/cacheDetails across buffered, stream, truncated.
    let bed_proto = protocol_for("bedrock").unwrap();
    let bed = bed_proto.reader();
    for usage in [
        json!({"inputTokens": 5, "outputTokens": 9, "cacheReadInputTokens": "40"}),
        json!({"inputTokens": 5, "outputTokens": 9, "cacheWriteInputTokens": "40"}),
        json!({"inputTokens": 5, "outputTokens": 9, "cacheWriteInputTokens": 40, "cacheDetails": [{"ttl": "5m", "inputTokens": "40"}]}),
    ] {
        let ir = bed
            .read_response(HOST, &response_body("bedrock", usage.clone()))
            .unwrap();
        assert_eq!((ir.usage.input_tokens, ir.usage.output_tokens), (5, 9));
        assert_eq!(ir.usage.cache_read_input_tokens, None);
        assert_eq!(ir.usage.detail.cache_creation_5m_input_tokens, None);
    }
    let bed_ok = bed
        .read_response(
            HOST,
            &response_body(
                "bedrock",
                json!({"inputTokens": 5, "outputTokens": 9, "cacheReadInputTokens": null, "cacheWriteInputTokens": 60,
                       "cacheDetails": [{"ttl": "1h", "inputTokens": 20}, {"ttl": "5m", "inputTokens": 40}, {"ttl": "5m"}, {"ttl": "9d", "inputTokens": "not a tier this build prices"}]}),
            ),
        )
        .unwrap();
    assert_eq!(
        (
            bed_ok.usage.cache_read_input_tokens,
            bed_ok.usage.cache_creation_input_tokens,
            bed_ok.usage.detail.cache_creation_5m_input_tokens,
            bed_ok.usage.detail.cache_creation_1h_input_tokens
        ),
        (None, Some(60), Some(40), Some(20))
    );
    for usage in [
        json!({"inputTokens": 5, "outputTokens": 9, "cacheReadInputTokens": "40"}),
        json!({"inputTokens": 5, "outputTokens": 9, "cacheDetails": [{"ttl": "1h", "inputTokens": "40"}]}),
    ] {
        let ev = stream_events(
            "bedrock",
            &[
                ("", json!({"type": "messageStop", "stopReason": "end_turn"})),
                ("", json!({"type": "metadata", "usage": usage})),
            ],
        );
        assert!(!ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))));
        let u = delta_usage(&ev).unwrap();
        assert_eq!((u.input, u.output), (5, 9));
    }
    let bed_rec = bed
        .recover_truncated_usage(br#"{"usage":{"inputTokens":5,"outputTokens":9,"cacheDetails":[{"ttl":"5m","inputTokens":"40"}]}}"#)
        .unwrap();
    assert_eq!((bed_rec.input, bed_rec.output), (5, 9));

    // Cohere: billed_units.{search_units, classifications}.
    let coh_proto = protocol_for("cohere").unwrap();
    let coh = coh_proto.reader();
    for field in ["search_units", "classifications"] {
        let usage = json!({"tokens": {"input_tokens": 10, "output_tokens": 5}, "billed_units": {field: "3"}});
        let ir = coh
            .read_response(HOST, &response_body("cohere", usage.clone()))
            .unwrap();
        assert_eq!(
            (
                ir.usage.detail.search_units,
                ir.usage.detail.billed_classifications
            ),
            (None, None)
        );
        let t = ir.usage.to_token_usage();
        assert_eq!((t.input, t.output), (10, 5));

        let ev = stream_events(
            "cohere",
            &[(
                "",
                json!({"type": "message-end", "delta": {"finish_reason": "COMPLETE", "usage": usage}}),
            )],
        );
        assert!(!ev.iter().any(|e| matches!(e, IrStreamEvent::Error(_))));
        let st = delta_usage(&ev).unwrap();
        assert_eq!((st.input, st.output), (10, 5));

        let rec = coh
            .recover_truncated_usage(
                format!(r#"{{"usage":{{"tokens":{{"input_tokens":10,"output_tokens":5}},"billed_units":{{"{field}":"3"}}}}}}"#).as_bytes(),
            )
            .unwrap();
        assert_eq!((rec.input, rec.output), (10, 5));

        let null_ir = coh
            .read_response(
                HOST,
                &response_body("cohere", json!({"tokens": {"input_tokens": 10, "output_tokens": 5}, "billed_units": {field: null}})),
            )
            .unwrap();
        assert_eq!(
            (
                null_ir.usage.detail.search_units,
                null_ir.usage.detail.billed_classifications
            ),
            (None, None)
        );
    }
    let coh_ok = coh
        .read_response(
            HOST,
            &response_body("cohere", json!({"tokens": {"input_tokens": 10, "output_tokens": 5}, "billed_units": {"search_units": 3.0, "classifications": 2}})),
        )
        .unwrap();
    assert_eq!(
        (
            coh_ok.usage.detail.search_units,
            coh_ok.usage.detail.billed_classifications
        ),
        (Some(3), Some(2))
    );
    let coh_null_rec = coh
        .recover_truncated_usage(br#"{"usage":{"tokens":{"input_tokens":10,"output_tokens":5},"billed_units":{"search_units":null}}}"#)
        .unwrap();
    assert_eq!((coh_null_rec.input, coh_null_rec.output), (10, 5));
}

#[test]
fn leaf_embeddings_and_rerank_refuse_unreadable_counts_independently() {
    type EmbFn = fn(
        &[u8],
    ) -> Result<
        crate::codec::ir::embeddings::EmbeddingsResp,
        crate::codec::cells::CodecError,
    >;
    type EmbCase<'a> = (&'a str, EmbFn, fn(&str) -> String, &'a str);
    let emb_cases: [EmbCase<'_>; 3] = [
        (
            "bedrock",
            crate::codec::bedrock::handler::read_embeddings_response,
            |n| format!(r#"{{"embedding":[0.1],"inputTextTokenCount":{n}}}"#),
            "inputTextTokenCount",
        ),
        (
            "cohere",
            crate::codec::cohere::handler::read_embeddings_response,
            |n| {
                format!(
                    r#"{{"id":"e1","embeddings":{{"float":[[0.1]]}},"meta":{{"billed_units":{{"input_tokens":{n}}}}}}}"#
                )
            },
            "input_tokens",
        ),
        (
            "gemini",
            crate::codec::gemini::handler::read_embeddings_response,
            |n| {
                format!(
                    r#"{{"embedding":{{"values":[0.1]}},"usageMetadata":{{"promptTokenCount":{n}}}}}"#
                )
            },
            "promptTokenCount",
        ),
    ];
    for (dialect, read_fn, wire, field_name) in emb_cases {
        let served = read_fn(wire(r#""1500""#).as_bytes()).expect("served");
        let usage = served.usage.as_ref().expect("explicit refusal");
        assert_eq!(usage.exact_counts, Some(Default::default()), "{dialect}");
        assert_eq!(usage.refused_counts.len(), 1, "{dialect}");
        assert!(usage.refused_counts[0].contains(field_name), "{dialect}");
        assert_eq!(served.embeddings.len(), 1, "{dialect}");
        assert_eq!(
            read_fn(wire("1500").as_bytes())
                .unwrap()
                .usage
                .map(|u| u.input),
            Some(1500)
        );
        let absent = read_fn(wire("null").as_bytes())
            .unwrap()
            .usage
            .expect("exact map");
        assert_eq!(absent.exact_counts, Some(Default::default()));
        assert!(absent.refused_counts.is_empty());
    }

    type RerankFn =
        fn(&[u8]) -> Result<crate::codec::ir::rerank::RerankResp, crate::codec::cells::CodecError>;
    type RerankCase<'a> = (&'a str, RerankFn, fn(&str) -> String, bool);
    let rerank_cases: [RerankCase<'_>; 2] = [
        (
            "bedrock",
            crate::codec::bedrock::handler::read_rerank_response,
            |su| {
                format!(
                    r#"{{"id":"r1","results":[{{"index":0,"relevance_score":0.5}}],"meta":{{"billed_units":{{"search_units":{su}}}}}}}"#
                )
            },
            false,
        ),
        (
            "cohere",
            crate::codec::cohere::handler::read_rerank_response,
            |su| {
                format!(
                    r#"{{"id":"r1","results":[],"meta":{{"billed_units":{{"search_units":{su}}}}}}}"#
                )
            },
            true,
        ),
    ];
    for (dialect, read_fn, wire, check_null) in rerank_cases {
        let served = read_fn(wire(r#""3""#).as_bytes()).expect("served");
        assert_eq!(served.search_units, None, "{dialect}");
        if dialect == "bedrock" {
            assert_eq!(served.results.len(), 1);
        } else {
            assert_eq!(served.id.as_deref(), Some("r1"));
        }
        assert_eq!(read_fn(wire("3").as_bytes()).unwrap().search_units, Some(3));
        if check_null {
            assert_eq!(read_fn(wire("null").as_bytes()).unwrap().search_units, None);
        }
    }
}
