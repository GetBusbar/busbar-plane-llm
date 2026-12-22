// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-dialect float-encoded usage counts and leaf-operation billing regressions.
//!
//! Covers buffered responses, streaming terminal frames, and truncated-tail recovery across
//! Anthropic, Bedrock, Gemini, OpenAI Chat, and OpenAI Responses, plus Imagen, Whisper, and
//! Gemini/OpenAI leaf-op usage billing and echoes.

use crate::codec::ir::{IrStreamEvent, IrUsage, StreamDecodeState};
use crate::codec::proto_codec::protocol_for;
use crate::codec::test_host::HOST;
use busbar_plugin_sdk::billing::Billing;
use busbar_plugin_sdk::count::Count;
use serde_json::{json, Value};

fn read_buffered(dialect: &str, body: &Value) -> IrUsage {
    protocol_for(dialect)
        .unwrap()
        .reader()
        .read_response(HOST, body)
        .unwrap_or_else(|e| panic!("{dialect}: read_response: {e:?}"))
        .usage
}

fn read_stream_usage(dialect: &str, frames: &[(&str, Value)]) -> IrUsage {
    let reader_proto = protocol_for(dialect).unwrap();
    let reader = reader_proto.reader();
    let mut state = StreamDecodeState::default();
    let mut found = None;
    for (event_type, data) in frames {
        for ev in reader.read_response_events(HOST, event_type, data, &mut state) {
            match ev {
                IrStreamEvent::MessageStart {
                    usage: Some(usage), ..
                }
                | IrStreamEvent::MessageDelta { usage, .. } => found = Some(usage),
                _ => {}
            }
        }
    }
    found.unwrap_or_else(|| panic!("{dialect}: stream must emit usage"))
}

#[test]
fn chat_buffered_float_usage_counts_survive_as_integers() {
    let cases = [
        (
            "anthropic",
            json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-3-5-sonnet",
                "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
                "usage": {
                    "input_tokens": 10.0, "output_tokens": 27.0,
                    "cache_creation_input_tokens": 7.0, "cache_read_input_tokens": 3.0,
                    "cache_creation": {"ephemeral_5m_input_tokens": 4.0, "ephemeral_1h_input_tokens": 3.0},
                    "server_tool_use": {"web_search_requests": 2.0},
                    "output_tokens_details": {"thinking_tokens": 6.0}
                }
            }),
            (10, 27, Some(3), Some(7)),
        ),
        (
            "bedrock",
            json!({
                "output": {"message": {"role": "assistant", "content": [{"text": "hi"}]}},
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 10.0, "outputTokens": 27.0,
                    "cacheReadInputTokens": 3.0, "cacheWriteInputTokens": 7.0
                }
            }),
            (10, 27, Some(3), Some(7)),
        ),
        (
            "gemini",
            json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
                "usageMetadata": {
                    "promptTokenCount": 18.0, "candidatesTokenCount": 89.0,
                    "thoughtsTokenCount": 83.0, "toolUsePromptTokenCount": 32.0,
                    "cachedContentTokenCount": 5.0, "totalTokenCount": 222.0
                }
            }),
            (13, 172, Some(5), None),
        ),
        (
            "openai",
            json!({
                "id": "chatcmpl-float10", "object": "chat.completion", "created": 1u64, "model": "gpt-4o",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
                "usage": {
                    "prompt_tokens": 1000.0, "completion_tokens": 50.0,
                    "prompt_tokens_details": {"cached_tokens": 200.0, "audio_tokens": 3.0},
                    "completion_tokens_details": {
                        "reasoning_tokens": 400.0, "audio_tokens": 7.0,
                        "accepted_prediction_tokens": 11.0, "rejected_prediction_tokens": 2.0
                    }
                }
            }),
            (800, 50, Some(200), None),
        ),
        (
            "responses",
            json!({
                "id": "resp_float1", "object": "response", "created_at": 1_700_000_000_u64,
                "status": "completed", "model": "gpt-4o",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hi"}]}],
                "usage": {
                    "input_tokens": 1000.0, "output_tokens": 50.0,
                    "input_tokens_details": {"cached_tokens": 200.0},
                    "output_tokens_details": {"reasoning_tokens": 400.0}
                }
            }),
            (800, 50, Some(200), None),
        ),
    ];

    for (dialect, body, want) in &cases {
        let u = read_buffered(dialect, body);
        assert_eq!(
            (
                u.input_tokens,
                u.output_tokens,
                u.cache_read_input_tokens,
                u.cache_creation_input_tokens,
            ),
            *want,
            "{dialect}"
        );
        match *dialect {
            "anthropic" => {
                assert_eq!(u.detail.cache_creation_5m_input_tokens, Some(4));
                assert_eq!(u.detail.cache_creation_1h_input_tokens, Some(3));
                assert_eq!(u.detail.web_search_requests, Some(2));
                assert_eq!(u.detail.reasoning_tokens, Some(6));
            }
            "gemini" => {
                assert_eq!(u.detail.reasoning_tokens, Some(83));
                assert_eq!(u.detail.tool_use_prompt_tokens, Some(32));
            }
            "openai" => {
                assert_eq!(u.detail.reasoning_tokens, Some(400));
                assert_eq!(u.detail.input_audio_tokens, Some(3));
                assert_eq!(u.detail.output_audio_tokens, Some(7));
                assert_eq!(u.detail.accepted_prediction_tokens, Some(11));
                assert_eq!(u.detail.rejected_prediction_tokens, Some(2));
            }
            "responses" => assert_eq!(u.detail.reasoning_tokens, Some(400)),
            _ => {}
        }
    }
}

#[test]
fn chat_stream_float_usage_counts_survive_as_integers() {
    let ant_start = read_stream_usage(
        "anthropic",
        &[(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_1", "role": "assistant", "model": "claude-x",
                    "usage": {
                        "input_tokens": 27.0, "output_tokens": 9.0,
                        "cache_creation_input_tokens": 4.0, "cache_read_input_tokens": 3.0
                    }
                }
            }),
        )],
    );
    assert_eq!(
        (
            ant_start.input_tokens,
            ant_start.output_tokens,
            ant_start.cache_creation_input_tokens,
            ant_start.cache_read_input_tokens
        ),
        (27, 9, Some(4), Some(3))
    );

    let ant_tiers = read_stream_usage(
        "anthropic",
        &[(
            "message_start",
            json!({
                "type": "message_start",
                "message": {
                    "id": "msg_1", "role": "assistant", "model": "claude-x",
                    "usage": {
                        "input_tokens": 1, "output_tokens": 1,
                        "cache_creation": {"ephemeral_5m_input_tokens": 4.0, "ephemeral_1h_input_tokens": 3.0}
                    }
                }
            }),
        )],
    );
    assert_eq!(ant_tiers.detail.cache_creation_5m_input_tokens, Some(4));
    assert_eq!(ant_tiers.detail.cache_creation_1h_input_tokens, Some(3));

    let ant_delta = read_stream_usage(
        "anthropic",
        &[(
            "message_delta",
            json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": {
                    "input_tokens": 5.0, "output_tokens": 27.0,
                    "cache_creation_input_tokens": 8.0, "cache_read_input_tokens": 6.0
                }
            }),
        )],
    );
    assert_eq!(
        (
            ant_delta.input_tokens,
            ant_delta.output_tokens,
            ant_delta.cache_creation_input_tokens,
            ant_delta.cache_read_input_tokens
        ),
        (5, 27, Some(8), Some(6))
    );

    let bedrock = read_stream_usage(
        "bedrock",
        &[
            ("", json!({"type": "messageStop", "stopReason": "end_turn"})),
            (
                "",
                json!({
                    "type": "metadata",
                    "usage": {
                        "inputTokens": 5.0, "outputTokens": 27.0,
                        "cacheWriteInputTokens": 8.0, "cacheReadInputTokens": 6.0
                    }
                }),
            ),
        ],
    );
    assert_eq!(
        (
            bedrock.input_tokens,
            bedrock.output_tokens,
            bedrock.cache_creation_input_tokens,
            bedrock.cache_read_input_tokens
        ),
        (5, 27, Some(8), Some(6))
    );

    let gemini = read_stream_usage(
        "gemini",
        &[(
            "",
            json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
                "usageMetadata": {
                    "promptTokenCount": 18.0, "candidatesTokenCount": 89.0,
                    "thoughtsTokenCount": 83.0, "toolUsePromptTokenCount": 32.0,
                    "cachedContentTokenCount": 5.0, "totalTokenCount": 222.0
                }
            }),
        )],
    );
    assert_eq!(
        (
            gemini.input_tokens,
            gemini.output_tokens,
            gemini.cache_read_input_tokens
        ),
        (13, 172, Some(5))
    );

    let openai = read_stream_usage(
        "openai",
        &[(
            "",
            json!({
                "id": "chatcmpl-float9", "object": "chat.completion.chunk", "created": 1u64, "model": "gpt-4o",
                "choices": [],
                "usage": {
                    "prompt_tokens": 1000.0, "completion_tokens": 50.0,
                    "prompt_tokens_details": {"cached_tokens": 200.0, "audio_tokens": 3.0},
                    "completion_tokens_details": {
                        "reasoning_tokens": 400.0, "audio_tokens": 7.0,
                        "accepted_prediction_tokens": 11.0, "rejected_prediction_tokens": 2.0
                    }
                }
            }),
        )],
    );
    assert_eq!(
        (
            openai.input_tokens,
            openai.output_tokens,
            openai.cache_read_input_tokens,
            openai.detail.reasoning_tokens,
            openai.detail.input_audio_tokens,
            openai.detail.output_audio_tokens,
            openai.detail.accepted_prediction_tokens,
            openai.detail.rejected_prediction_tokens,
        ),
        (
            800,
            50,
            Some(200),
            Some(400),
            Some(3),
            Some(7),
            Some(11),
            Some(2)
        )
    );

    let responses = read_stream_usage(
        "responses",
        &[(
            "response.completed",
            json!({
                "response": {
                    "status": "completed",
                    "usage": {
                        "input_tokens": 1000.0, "output_tokens": 50.0,
                        "input_tokens_details": {"cached_tokens": 200.0},
                        "output_tokens_details": {"reasoning_tokens": 400.0}
                    }
                }
            }),
        )],
    );
    assert_eq!(
        (
            responses.input_tokens,
            responses.output_tokens,
            responses.cache_read_input_tokens,
            responses.detail.reasoning_tokens,
        ),
        (800, 50, Some(200), Some(400))
    );
}

#[test]
fn chat_truncated_recovery_float_usage_counts_survive_as_integers() {
    type UsageExpect = (u64, u64, Option<u64>, Option<u64>);
    let cases: [(&str, &[u8], UsageExpect); 5] = [
        (
            "anthropic",
            br#"{"usage":{"input_tokens":27.0,"output_tokens":9.0,"cache_creation_input_tokens":4.0,"cache_read_input_tokens":3.0}}"#,
            (27, 9, Some(3), Some(4)),
        ),
        (
            "bedrock",
            br#"{"usage":{"inputTokens":27.0,"outputTokens":9.0,"cacheWriteInputTokens":4.0,"cacheReadInputTokens":3.0}}"#,
            (27, 9, Some(3), Some(4)),
        ),
        (
            "gemini",
            br#"{"usageMetadata":{"promptTokenCount":1000.0,"candidatesTokenCount":50.0,"thoughtsTokenCount":4000.0,"toolUsePromptTokenCount":32.0,"cachedContentTokenCount":200.0,"totalTokenCount":5082.0}}"#,
            (800, 4050, Some(200), None),
        ),
        (
            "openai",
            br#"{"usage":{"prompt_tokens":1000.0,"completion_tokens":50.0,"prompt_tokens_details":{"cached_tokens":200.0}}}"#,
            (800, 50, Some(200), None),
        ),
        (
            "responses",
            br#"{"usage":{"input_tokens":1000.0,"output_tokens":50.0,"input_tokens_details":{"cached_tokens":200.0}}}"#,
            (800, 50, Some(200), None),
        ),
    ];

    for (dialect, tail, want) in cases {
        let u = protocol_for(dialect)
            .unwrap()
            .reader()
            .recover_truncated_usage(tail)
            .unwrap_or_else(|| panic!("{dialect}: usage tail must recover"));
        assert_eq!(
            (u.input, u.output, u.cache_read, u.cache_creation),
            want,
            "{dialect}"
        );
    }
}

#[test]
fn gemini_additive_sum_reconciles_with_single_float_term() {
    let body = json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]}, "finishReason": "STOP"}],
        "usageMetadata": {
            "promptTokenCount": 18, "candidatesTokenCount": 89,
            "thoughtsTokenCount": 83.0, "toolUsePromptTokenCount": 32,
            "totalTokenCount": 222
        }
    });
    let u = read_buffered("gemini", &body);
    assert_eq!((u.input_tokens, u.output_tokens), (18, 172));
    assert_eq!(
        u.billable_tokens() + u.detail.tool_use_prompt_tokens.unwrap_or(0),
        222
    );
    assert_eq!(u.detail.usage_identity_note, None);
}

#[test]
fn gemini_leaf_image_and_transcription_usage_regressions() {
    for wire in [
        &br#"{"predictions":[{"bytesBase64Encoded":"aGk="}],"usageMetadata":{"promptTokenCount":"27","candidatesTokenCount":5}}"#[..],
        &br#"{"predictions":[{"bytesBase64Encoded":"aGk="}],"usageMetadata":{"promptTokenCount":27.0,"candidatesTokenCount":5}}"#[..],
    ] {
        let (cap, subscriber) = crate::codec_diagnostics::warnings();
        let resp = crate::codec_diagnostics::with_default(&subscriber, || {
            crate::codec::gemini::handler::read_image_response(wire)
        })
        .expect("imagen answer served");
        assert_eq!(resp.images.len(), 1);
        assert_eq!(resp.usage, None);
        assert!(matches!(resp.billing(), Some(Billing::Images { count: 1, .. })));
        assert_eq!(
            crate::codec_diagnostics::diagnostic_texts(&cap)
                .iter()
                .filter(|e| e.contains("usageMetadata on an Imagen :predict answer is not a billing basis"))
                .count(),
            1
        );
        let written: Value = serde_json::from_slice(
            &crate::codec::gemini::handler::write_image_response(&resp).bytes,
        )
        .unwrap();
        assert!(written.get("usageMetadata").is_none(), "{written}");
    }

    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":[],"candidatesTokenCount":5}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire).expect("reads");
    assert_eq!(resp.text, "hi");
    assert!(matches!(resp.billing(), Some(Billing::Tokens(t)) if (t.input, t.output) == (0, 5)));

    let full = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":40,"cachedContentTokenCount":8,"toolUsePromptTokenCount":3,"totalTokenCount":68}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(full).expect("reads");
    assert_eq!(resp.text, "hi");
    let Some(Billing::Tokens(t)) = resp.billing() else {
        panic!("expected token billing");
    };
    assert_eq!(
        (t.input, t.output, t.cache_read, t.cache_creation),
        (12, 45, Some(8), None)
    );
    assert!(t.residual_units.is_empty() && t.refused_counts.is_empty());
    assert_eq!(
        t.exact_counts,
        Some(std::collections::BTreeMap::from([
            ("cache_read".to_string(), Count::from(8u64)),
            ("input".to_string(), Count::from(12u64)),
            ("output".to_string(), Count::from(45u64)),
            ("tool_use_prompt_tokens".to_string(), Count::from(3u64)),
        ]))
    );

    let gem_echo: Value = serde_json::from_slice(
        &crate::codec::leaf_codec::transcription_write_response("gemini", &resp).bytes,
    )
    .unwrap();
    assert_eq!(
        gem_echo["usageMetadata"],
        json!({"promptTokenCount": 20, "cachedContentTokenCount": 8, "candidatesTokenCount": 45, "totalTokenCount": 68})
    );
    let oai_echo: Value = serde_json::from_slice(
        &crate::codec::leaf_codec::transcription_write_response("openai", &resp).bytes,
    )
    .unwrap();
    assert_eq!(
        oai_echo["usage"],
        json!({"type": "tokens", "input_tokens": 23, "output_tokens": 45, "total_tokens": 68})
    );

    let bad_thoughts = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":"40","cachedContentTokenCount":0}}"#;
    let resp =
        crate::codec::gemini::handler::read_transcription_response(bad_thoughts).expect("reads");
    assert_eq!(resp.text, "hi");
    let Some(Billing::Tokens(t)) = resp.billing() else {
        panic!("expected token billing");
    };
    assert_eq!((t.input, t.output), (20, 0));
    assert!(t
        .refused_counts
        .iter()
        .any(|r| r.contains("thoughtsTokenCount")));
    assert!(!t
        .exact_counts
        .as_ref()
        .is_some_and(|e| e.contains_key("output")));
    assert!(t.residual_units.is_empty());

    let absent = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":27}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(absent).expect("reads");
    assert!(matches!(resp.billing(), Some(Billing::Tokens(t)) if (t.input, t.output) == (27, 0)));
    crate::codec::gemini::handler::read_transcription_response(
        br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#,
    )
    .expect("usageMetadata-less reads");

    for (input, output, prompt, candidates) in [
        (json!(5), json!("unknown"), json!(5), Value::Null),
        (json!("unknown"), json!(2), Value::Null, json!(2)),
    ] {
        let source = json!({"text": "hi", "usage": {"type": "tokens", "input_tokens": input, "output_tokens": output}});
        let response = crate::codec::leaf_codec::transcription_read_response(
            "openai",
            source.to_string().as_bytes(),
        )
        .expect("reads");
        let wire = crate::codec::leaf_codec::transcription_write_response("gemini", &response);
        let v: Value = serde_json::from_slice(&wire.bytes).expect("valid JSON");
        assert_eq!(v["usageMetadata"]["promptTokenCount"], prompt);
        assert_eq!(v["usageMetadata"]["candidatesTokenCount"], candidates);
        assert_eq!(v["usageMetadata"]["totalTokenCount"], Value::Null);
    }
}

#[test]
fn openai_leaf_image_embeddings_and_transcription_usage_regressions() {
    let wire = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":"27","output_tokens":5}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(wire).expect("reads");
    assert_eq!(resp.images.len(), 1);
    let Some(Billing::Tokens(t)) = resp.billing() else {
        panic!("expected token billing");
    };
    assert_eq!(t.refused_counts.len(), 1);
    assert!(
        t.refused_counts[0].contains("usage field `input_tokens` is present but is not a count")
    );
    assert_eq!(t.output, 5);
    assert!(t.residual_units.is_empty() && resp.cost_basis.is_none());
    let written: Value = serde_json::from_slice(
        &crate::codec::openai_chat::handler::write_image_response(&resp).bytes,
    )
    .unwrap();
    assert_eq!(written.pointer("/usage/input_tokens"), Some(&Value::Null));
    assert_eq!(written.pointer("/usage/total_tokens"), Some(&Value::Null));
    assert_eq!(written.pointer("/usage/output_tokens"), Some(&json!(5)));

    let ok = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":27.0,"output_tokens":5}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(ok).expect("reads");
    assert!(
        matches!(resp.billing(), Some(Billing::Tokens(t)) if (t.input, t.output) == (27, 5) && t.refused_counts.is_empty())
    );

    let absent = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":27}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(absent).expect("reads");
    assert!(
        matches!(resp.billing(), Some(Billing::Tokens(t)) if (t.input, t.output) == (27, 0) && t.residual_units.is_empty())
    );
    crate::codec::openai_chat::handler::read_image_response(br#"{"data":[{"b64_json":"aGk="}]}"#)
        .expect("usage-less reads");

    let emb = crate::codec::openai_chat::handler::read_embeddings_response(
        br#"{"model":"m","data":[{"index":0,"embedding":[0.1]}],"usage":{"prompt_tokens":{"n":27}}}"#,
    )
    .expect("reads");
    assert_eq!(emb.usage.map(|u| u.input), Some(0));
    assert_eq!(emb.embeddings.len(), 1);

    for (reported, kept_class, kept, refused) in [
        (
            r#""input_tokens":"12","output_tokens":5"#,
            "output",
            "5",
            "input_tokens",
        ),
        (
            r#""input_tokens":12,"output_tokens":"5""#,
            "input",
            "12",
            "output_tokens",
        ),
    ] {
        let wire = format!(r#"{{"text":"hi","usage":{{"type":"tokens",{reported}}}}}"#);
        let r = crate::codec::openai_chat::handler::read_transcription_response(wire.as_bytes())
            .expect("reads");
        assert_eq!(r.text, "hi");
        let Some(Billing::Tokens(usage)) = r.usage else {
            panic!("expected token-metered usage");
        };
        assert_eq!(
            usage.exact_counts,
            Some([(kept_class.to_owned(), Count::parse(kept).unwrap())].into())
        );
        assert_eq!(usage.refused_counts.len(), 1);
        assert!(usage.refused_counts[0].contains(refused));
    }

    let dur = crate::codec::openai_chat::handler::read_transcription_response(
        br#"{"text":"hi","usage":{"type":"duration","seconds":12.1}}"#,
    )
    .expect("duration reads");
    let Some(Billing::Duration { seconds }) = &dur.usage else {
        panic!("expected duration billing");
    };
    assert_eq!(seconds.micros(), 12_100_000);
    assert_eq!(seconds.to_decimal_string(), "12.1");
    let wb = crate::codec::leaf_codec::transcription_write_response("openai", &dur);
    let v: Value = serde_json::from_slice(&wb.bytes).unwrap();
    assert_eq!(v["usage"]["type"], "duration");
    assert_eq!(v["usage"]["seconds"], json!(12.1));
    assert!(String::from_utf8_lossy(&wb.bytes).contains("\"seconds\":12.1"));

    let err = crate::codec::openai_chat::handler::read_transcription_response(
        br#"{"text":"hi","usage":{"type":"duration","seconds":2.7755575615628914}}"#,
    )
    .expect_err("7th decimal place refuses");
    assert!(format!("{err:?}").contains("seconds"));

    let no_sec = crate::codec::openai_chat::handler::read_transcription_response(
        br#"{"text":"hi","usage":{"type":"duration"}}"#,
    )
    .expect("reads");
    assert_eq!(no_sec.usage, None);
}
