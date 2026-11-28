// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! FLOAT-ENCODED USAGE COUNTS, PROVEN THROUGH `read_count_u64`.

use super::*;
use crate::codec::ir::StreamDecodeState;

/// THE TRUNCATED-STREAM RECOVERY PATH. `recover_truncated_usage` parses the trailing `usage` object
/// independently of the main streaming/buffered decode, so it needed its own proof.
#[test]
fn recover_truncated_usage_reads_float_encoded_counts() {
    let reader = OpenAiReader;
    let tail = br#"{"usage":{"prompt_tokens":1000.0,"completion_tokens":50.0,"prompt_tokens_details":{"cached_tokens":200.0}}}"#;
    let usage = reader
        .recover_truncated_usage(tail)
        .expect("usage tail must be recoverable");
    assert_eq!(
        usage.input, 800,
        "prompt_tokens(1000.0) - cached_tokens(200.0), both float-spelled"
    );
    assert_eq!(usage.output, 50, "completion_tokens(50.0), float-spelled");
    assert_eq!(usage.cache_read, Some(200));
}

/// THE STREAMING PATH: a `stream_options: {include_usage: true}` trailing usage-only chunk
/// (`choices: []`, a real top-level `usage` object) with EVERY field float-spelled, including the
/// reasoning/audio/predicted-output sub-buckets.
#[test]
fn streaming_trailing_usage_chunk_reads_float_encoded_counts() {
    let reader = OpenAiReader;
    let mut state = StreamDecodeState::default();
    let chunk = serde_json::json!({
        "id": "chatcmpl-float9",
        "object": OBJ_CHUNK,
        "created": 1u64,
        "model": "gpt-4o",
        "choices": [],
        "usage": {
            "prompt_tokens": 1000.0,
            "completion_tokens": 50.0,
            "prompt_tokens_details": {"cached_tokens": 200.0, "audio_tokens": 3.0},
            "completion_tokens_details": {
                "reasoning_tokens": 400.0,
                "audio_tokens": 7.0,
                "accepted_prediction_tokens": 11.0,
                "rejected_prediction_tokens": 2.0
            }
        }
    });
    let events = reader.read_response_events(crate::codec::test_host::HOST, "", &chunk, &mut state);
    let usage = events
        .into_iter()
        .find_map(|e| match e {
            crate::codec::ir::IrStreamEvent::MessageDelta { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("the trailing usage-only chunk must emit a MessageDelta carrying usage");
    assert_eq!(
        usage.input_tokens, 800,
        "prompt_tokens(1000.0) - cached_tokens(200.0), streamed trailer, both float-spelled"
    );
    assert_eq!(
        usage.output_tokens, 50,
        "completion_tokens(50.0), streamed trailer"
    );
    assert_eq!(usage.cache_read_input_tokens, Some(200));
    assert_eq!(usage.detail.reasoning_tokens, Some(400));
    assert_eq!(usage.detail.input_audio_tokens, Some(3));
    assert_eq!(usage.detail.output_audio_tokens, Some(7));
    assert_eq!(usage.detail.accepted_prediction_tokens, Some(11));
    assert_eq!(usage.detail.rejected_prediction_tokens, Some(2));
}

/// THE BUFFERED PATH. The identical float-spelled usage object on a non-streamed `chat.completion`
#[test]
fn buffered_read_response_reads_float_encoded_counts() {
    let body = serde_json::json!({
        "id": "chatcmpl-float10",
        "object": "chat.completion",
        "created": 1u64,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "hi"},
            "finish_reason": FINISH_STOP
        }],
        "usage": {
            "prompt_tokens": 1000.0,
            "completion_tokens": 50.0,
            "prompt_tokens_details": {"cached_tokens": 200.0, "audio_tokens": 3.0},
            "completion_tokens_details": {
                "reasoning_tokens": 400.0,
                "audio_tokens": 7.0,
                "accepted_prediction_tokens": 11.0,
                "rejected_prediction_tokens": 2.0
            }
        }
    });
    let ir = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read_response");
    assert_eq!(
        ir.usage.input_tokens, 800,
        "prompt_tokens(1000.0) - cached_tokens(200.0), buffered, both float-spelled"
    );
    assert_eq!(
        ir.usage.output_tokens, 50,
        "completion_tokens(50.0), buffered"
    );
    assert_eq!(ir.usage.cache_read_input_tokens, Some(200));
    assert_eq!(ir.usage.detail.reasoning_tokens, Some(400));
    assert_eq!(ir.usage.detail.input_audio_tokens, Some(3));
    assert_eq!(ir.usage.detail.output_audio_tokens, Some(7));
    assert_eq!(ir.usage.detail.accepted_prediction_tokens, Some(11));
    assert_eq!(ir.usage.detail.rejected_prediction_tokens, Some(2));
}

/// AN UNREADABLE IMAGE COUNT IS REFUSED, LIKE EVERY OTHER BILLED COUNT: NEVER SERVED AS 0.
/// Owner call ACCEPT (image-billing): gpt-image-1 counts are billed, so a present unreadable one
/// is refused (it was recorded as unknown and the answer served).
#[test]
fn an_unreadable_image_count_is_refused_and_names_its_field() {
    let wire = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":"27","output_tokens":5}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(wire)
        .expect("the body reads; the refusal rides its usage");
    assert_eq!(resp.images.len(), 1);
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!(t.refused_counts.len(), 1, "{t:?}");
            assert!(
                t.refused_counts[0]
                    .contains("usage field `input_tokens` is present but is not a count"),
                "the unreadable field is named: {t:?}"
            );
            assert_eq!(t.output, 5, "the readable count is read");
            assert!(t.residual_units.is_empty(), "{t:?}");
        }
        other => panic!("expected a refused token line, got {other:?}"),
    }
    assert!(
        resp.cost_basis.is_none(),
        "no per-image charge beside the tokens"
    );
    let written: serde_json::Value = serde_json::from_slice(
        &crate::codec::openai_chat::handler::write_image_response(&resp).bytes,
    )
    .unwrap();
    assert_eq!(
        written.pointer("/usage/input_tokens"),
        Some(&serde_json::Value::Null),
        "no 0 is written for it: {written}"
    );
    assert_eq!(
        written.pointer("/usage/total_tokens"),
        Some(&serde_json::Value::Null),
        "nor a total that would include it"
    );
    assert_eq!(
        written.pointer("/usage/output_tokens"),
        Some(&serde_json::json!(5))
    );

    let ok = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":27.0,"output_tokens":5}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(ok)
        .expect("a float-spelled count reads");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!((t.input, t.output), (27, 5));
            assert!(t.refused_counts.is_empty(), "{t:?}");
        }
        other => panic!("expected the stated tokens, got {other:?}"),
    }
}

/// THE BUFFERED EMBEDDINGS READER REFUSES AN UNREADABLE BILLED COUNT ON ITS OWN (LLM3#6): it bills
/// nothing and the vectors are served, v1.5.5's `.and_then(Value::as_u64).unwrap_or(0)` figure
/// (v1.5.5 `handlers/openai.rs:586`).
#[test]
fn an_unreadable_embeddings_count_refuses_itself_and_the_answer_is_served() {
    let wire = br#"{"model":"m","data":[{"index":0,"embedding":[0.1]}],"usage":{"prompt_tokens":{"n":27}}}"#;
    let resp = crate::codec::openai_chat::handler::read_embeddings_response(wire)
        .expect("an unreadable count refuses itself, never the answer");
    assert_eq!(
        resp.usage.map(|u| u.input),
        Some(0),
        "the refused count bills nothing"
    );
    assert_eq!(resp.embeddings.len(), 1, "the vectors are served");
}

#[test]
fn an_unreadable_transcription_count_refuses_itself_and_the_transcript_is_served() {
    use busbar_plugin_sdk::billing::Billing;
    use busbar_plugin_sdk::count::Count;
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
            .expect("an unreadable count refuses itself, never the transcript");
        assert_eq!(r.text, "hi");
        let Some(Billing::Tokens(usage)) = r.usage else {
            panic!("valid sibling counts and the refusal must remain token-metered");
        };
        assert_eq!(
            usage.exact_counts,
            Some([(kept_class.to_owned(), Count::parse(kept).unwrap())].into())
        );
        assert_eq!(usage.refused_counts.len(), 1);
        assert!(usage.refused_counts[0].contains(refused));
    }
}

/// AN ABSENT COUNT IS STILL ZERO, AND A RESPONSE WITH NO USAGE OBJECT STILL READS.
#[test]
fn an_absent_count_still_reads_as_zero_and_no_usage_object_still_reads() {
    let wire = br#"{"data":[{"b64_json":"aGk="}],"usage":{"input_tokens":27}}"#;
    let resp = crate::codec::openai_chat::handler::read_image_response(wire)
        .expect("absent output_tokens reads");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            // Owner call ACCEPT (image-billing): the stated count bills (it was a residual).
            assert_eq!((t.input, t.output), (27, 0), "an absent count is zero");
            assert!(t.residual_units.is_empty(), "{t:?}");
        }
        other => panic!("expected the stated tokens, got {other:?}"),
    }

    let wire = br#"{"data":[{"b64_json":"aGk="}]}"#;
    crate::codec::openai_chat::handler::read_image_response(wire)
        .expect("a usage-less image response reads");
}

/// A WHISPER DURATION READS EXACTLY, AND ECHOES BACK THE BYTES IT ARRIVED AS.
#[test]
fn a_whisper_duration_reads_exactly_and_echoes_the_same_bytes() {
    let wire = br#"{"text":"hi","usage":{"type":"duration","seconds":12.1}}"#;
    let r = crate::codec::openai_chat::handler::read_transcription_response(wire)
        .expect("a duration usage reads");
    match &r.usage {
        Some(busbar_plugin_sdk::billing::Billing::Duration { seconds }) => {
            assert_eq!(seconds.micros(), 12_100_000, "held as an exact decimal");
            assert_eq!(seconds.to_decimal_string(), "12.1");
        }
        other => panic!("expected a duration, got {other:?}"),
    }

    let wb = crate::codec::leaf_codec::transcription_write_response("openai", &r);
    let v: serde_json::Value = serde_json::from_slice(&wb.bytes).expect("valid json");
    assert_eq!(v["usage"]["type"], "duration");
    assert_eq!(v["usage"]["seconds"], serde_json::json!(12.1));
    assert!(
        String::from_utf8_lossy(&wb.bytes).contains("\"seconds\":12.1"),
        "the wire bytes are unchanged: {}",
        String::from_utf8_lossy(&wb.bytes)
    );
}

/// A DURATION FINER THAN THE SCALE REFUSES RATHER THAN BEING ROUNDED (#81).
#[test]
fn a_duration_finer_than_the_scale_refuses_rather_than_being_rounded() {
    let wire = br#"{"text":"hi","usage":{"type":"duration","seconds":2.7755575615628914}}"#;
    let err = crate::codec::openai_chat::handler::read_transcription_response(wire)
        .expect_err("a seventh decimal place does not fit the scale");
    assert!(
        format!("{err:?}").contains("seconds"),
        "the refusal names the field: {err:?}"
    );
}

/// AN ABSENT OR NULL DURATION IS STILL NOT A BILLING, exactly as before.
#[test]
fn an_absent_duration_is_still_not_a_billing() {
    let wire = br#"{"text":"hi","usage":{"type":"duration"}}"#;
    let r = crate::codec::openai_chat::handler::read_transcription_response(wire).expect("reads");
    assert_eq!(r.usage, None, "no seconds means no duration billing");
}

/// A GEMINI TRANSCRIPTION ECHOED TO AN OPENAI-SHAPED CALLER ADDS UP. The Gemini reader ledgers the
/// uncached input (prompt - cached, the 1.5.5 count), the cache read, the thinking-inclusive output
/// and the tool-use term as its own class (A-33a). The OpenAI writer keeps cached tokens and the
/// tool-use term inside `input_tokens` (OpenAI has no other field for either, as the chat writer's
/// `prompt_tokens`), so `input_tokens + output_tokens == total_tokens`. 23 = prompt 20 + toolUse 3.
/// This is caller-visible only: the ledger keeps input 12, cache 8, tool_use_prompt_tokens 3.
#[test]
fn gemini_transcription_echo_to_openai_counts_cached_inside_input_tokens() {
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":40,"cachedContentTokenCount":8,"toolUsePromptTokenCount":3,"totalTokenCount":68}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire).expect("reads");
    let wb = crate::codec::leaf_codec::transcription_write_response("openai", &resp);
    let v: serde_json::Value = serde_json::from_slice(&wb.bytes).expect("valid json");
    assert_eq!(
        v["usage"],
        serde_json::json!({
            "type": "tokens",
            "input_tokens": 23,
            "output_tokens": 45,
            "total_tokens": 68,
        })
    );
    let n = |k: &str| v["usage"][k].as_u64().expect("a whole count");
    assert_eq!(n("input_tokens") + n("output_tokens"), n("total_tokens"));
}
