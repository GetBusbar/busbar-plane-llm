// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! FLOAT-ENCODED USAGE COUNTS, PROVEN THROUGH `read_count_u64`.

use super::*;
use crate::codec::ir::StreamDecodeState;

/// THE TRUNCATED-STREAM RECOVERY PATH. `recover_truncated_usage` parses the trailing `usageMetadata`
#[test]
fn recover_truncated_usage_reads_float_encoded_counts() {
    let reader = GeminiReader;
    let tail = br#"{"usageMetadata":{"promptTokenCount":1000.0,"candidatesTokenCount":50.0,"thoughtsTokenCount":4000.0,"toolUsePromptTokenCount":32.0,"cachedContentTokenCount":200.0,"totalTokenCount":5082.0}}"#;
    let usage = reader
        .recover_truncated_usage(tail)
        .expect("usageMetadata tail must be recoverable");
    assert_eq!(
        usage.input, 800,
        "promptTokenCount(1000.0) - cachedContentTokenCount(200.0); toolUsePromptTokenCount(32.0) is \
         its own class, never input; every term float-spelled"
    );
    assert_eq!(
        usage.output, 4050,
        "candidatesTokenCount(50.0) + thoughtsTokenCount(4000.0), both float-spelled"
    );
    assert_eq!(
        usage.cache_read,
        Some(200),
        "cachedContentTokenCount(200.0) must read as 200, not None/0"
    );
}

/// THE BUFFERED PATH. A native, non-streamed `generateContent` response with every usage field
/// float-spelled must bill and attribute exactly as the integer-spelled twin would.
#[test]
fn buffered_read_response_reads_float_encoded_counts() {
    let body = serde_json::json!({
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "hi"}]},
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 18.0,
            "candidatesTokenCount": 89.0,
            "thoughtsTokenCount": 83.0,
            "toolUsePromptTokenCount": 32.0,
            "cachedContentTokenCount": 5.0,
            "totalTokenCount": 222.0
        }
    });
    let ir = GeminiReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("read_response");
    assert_eq!(
        ir.usage.input_tokens, 13,
        "18.0 - 5.0(cached); the 32.0 tool-use term is its own class, every term float-spelled"
    );
    assert_eq!(
        ir.usage.output_tokens, 172,
        "89.0(candidates) + 83.0(thoughts), both float-spelled"
    );
    assert_eq!(ir.usage.cache_read_input_tokens, Some(5));
    assert_eq!(
        ir.usage.detail.reasoning_tokens,
        Some(83),
        "the reasoning sub-bucket must also survive a float-spelled thoughtsTokenCount"
    );
    assert_eq!(
        ir.usage.detail.tool_use_prompt_tokens,
        Some(32),
        "the tool-use attribution sub-bucket must also survive a float-spelled term"
    );
}

/// THE STREAMING PATH. The identical float-spelled `usageMetadata` on the terminal `finishReason`
#[test]
fn streaming_terminal_reads_float_encoded_counts() {
    let reader = GeminiReader;
    let mut state = StreamDecodeState::default();
    let chunk = serde_json::json!({
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "hi"}]},
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 18.0,
            "candidatesTokenCount": 89.0,
            "thoughtsTokenCount": 83.0,
            "toolUsePromptTokenCount": 32.0,
            "cachedContentTokenCount": 5.0,
            "totalTokenCount": 222.0
        }
    });
    let events = reader.read_response_events(crate::codec::test_host::HOST, "", &chunk, &mut state);
    let usage = events
        .into_iter()
        .find_map(|e| match e {
            crate::codec::ir::IrStreamEvent::MessageDelta { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("a finishReason chunk must emit a MessageDelta carrying usage");
    assert_eq!(
        usage.input_tokens, 13,
        "18.0 - 5.0(cached), streamed terminal, every term float-spelled; tool-use apart"
    );
    assert_eq!(
        usage.output_tokens, 172,
        "89.0(candidates) + 83.0(thoughts), streamed terminal, both float-spelled"
    );
    assert_eq!(usage.cache_read_input_tokens, Some(5));
}

/// THE ADDITIVE SUM, WITH EXACTLY ONE TERM FLOAT-SPELLED. `gemini_usage` sums four terms into the
/// billed total, and `gemini_usage_identity_note` cross-checks that sum against Google's own stated
/// `totalTokenCount`.
#[test]
fn additive_sum_is_correct_when_exactly_one_term_is_float_spelled() {
    let usage_metadata = serde_json::json!({
        "usageMetadata": {
            "promptTokenCount": 18,
            "candidatesTokenCount": 89,
            "thoughtsTokenCount": 83.0,
            "toolUsePromptTokenCount": 32,
            "totalTokenCount": 222
        }
    });
    let u = gemini_usage(&usage_metadata);
    assert_eq!(
        u.output_tokens, 172,
        "89(candidates, int) + 83.0(thoughts, FLOAT) must equal 172, not 89"
    );
    assert_eq!(
        u.input_tokens, 18,
        "18(prompt, int): the 32 tool-use tokens are their own class, never input"
    );
    assert_eq!(
        u.billable_tokens() + u.detail.tool_use_prompt_tokens.unwrap_or(0),
        222,
        "the four token classes and the tool-use class reach Google's own stated total even though \
         one term of the sum was float-spelled"
    );
    assert_eq!(
        u.detail.usage_identity_note, None,
        "a correctly-read float term must reconcile against totalTokenCount and raise no \
         discrepancy — a stale float read would make this look like an UNMODELLED counter (a \
         false positive) rather than the parse bug it actually is"
    );
}

/// AN IMAGEN ANSWER'S `usageMetadata` IS NEVER A BILLING BASIS, READABLE OR NOT: THE ANSWER IS
/// SERVED AND BILLED PER IMAGE. Owner call ACCEPT (image-billing): the counts were recorded as
/// residual tokens (an unreadable one as unknown); now they are ignored and logged once.
#[test]
fn an_imagen_usage_metadata_is_ignored_and_the_answer_billed_per_image() {
    for wire in [
        &br#"{"predictions":[{"bytesBase64Encoded":"aGk="}],"usageMetadata":{"promptTokenCount":"27","candidatesTokenCount":5}}"#[..],
        &br#"{"predictions":[{"bytesBase64Encoded":"aGk="}],"usageMetadata":{"promptTokenCount":27.0,"candidatesTokenCount":5}}"#[..],
    ] {
        let (cap, subscriber) = crate::codec_diagnostics::warnings();
        let resp = tracing::dispatcher::with_default(&subscriber, || {
            crate::codec::gemini::handler::read_image_response(wire)
        })
        .expect("the answer is served whatever its usageMetadata said");
        assert_eq!(resp.images.len(), 1, "the image is served");
        assert_eq!(resp.usage, None, "usageMetadata is not read for billing");
        assert!(
            matches!(
                resp.billing(),
                Some(busbar_plugin_sdk::billing::Billing::Images { count: 1, .. })
            ),
            "{:?}",
            resp.billing()
        );
        assert_eq!(
            crate::codec_diagnostics::diagnostic_texts(&cap)
                .iter()
                .filter(|e| e.contains(
                    "usageMetadata on an Imagen :predict answer is not a billing basis"
                ))
                .count(),
            1,
            "the ignored member is noted once"
        );
        let written: serde_json::Value = serde_json::from_slice(
            &crate::codec::gemini::handler::write_image_response(&resp).bytes,
        )
        .unwrap();
        assert!(
            written.get("usageMetadata").is_none(),
            "the Imagen body is `{{predictions}}` alone, as in 1.5.5; no usage (and so no 0) is written: {written}"
        );
    }
}

/// THE TRANSCRIPTION READER REFUSES AN UNREADABLE BILLED COUNT ON ITS OWN (LLM3#6) — reached on
/// both seams (the cross-protocol translate and the same-protocol usage tap).
#[test]
fn an_unreadable_transcription_count_refuses_itself_and_the_transcript_is_served() {
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":[],"candidatesTokenCount":5}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire)
        .expect("an unreadable count refuses itself, never the transcript");
    assert_eq!(resp.text, "hi");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!((t.input, t.output), (0, 5));
        }
        other => panic!("expected token billing, got {other:?}"),
    }
}

/// THE TRANSCRIPTION READER BILLS EVERY `usageMetadata` COUNT UNDER ITS OWN CLASS, through the one
/// dialect table the chat path uses (`gemini::usage::USAGE`): thinking is output (Google prices output
/// "including thinking tokens"), the cached slice inside `promptTokenCount` is a cache read, and the
/// tool-use prompt tokens are their own price-optional class (UNITS-COUNT-DRIFT C1), never input. Nothing is
/// left as an unbilled residual.
#[test]
fn transcription_bills_thoughts_as_output_cached_as_cache_read_and_tool_use_as_its_own_class() {
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":40,"cachedContentTokenCount":8,"toolUsePromptTokenCount":3,"totalTokenCount":68}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire).expect("reads");
    assert_eq!(resp.text, "hi");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!(
                (t.input, t.output),
                (12, 45),
                "input = prompt - cached; output = candidates + thoughts"
            );
            assert_eq!((t.cache_read, t.cache_creation), (Some(8), None));
            assert!(
                t.residual_units.is_empty(),
                "every reported count is billed, none left residual: {:?}",
                t.residual_units
            );
            assert!(t.refused_counts.is_empty(), "{:?}", t.refused_counts);
            assert_eq!(
                t.exact_counts,
                Some(std::collections::BTreeMap::from([
                    (
                        "cache_read".to_string(),
                        busbar_plugin_sdk::count::Count::from(8u64)
                    ),
                    (
                        "input".to_string(),
                        busbar_plugin_sdk::count::Count::from(12u64)
                    ),
                    (
                        "output".to_string(),
                        busbar_plugin_sdk::count::Count::from(45u64)
                    ),
                    (
                        "tool_use_prompt_tokens".to_string(),
                        busbar_plugin_sdk::count::Count::from(3u64),
                    ),
                ]))
            );
        }
        other => panic!("expected token billing, got {other:?}"),
    }
}

/// AN UNREADABLE `thoughtsTokenCount` IS REFUSED, NOT SILENTLY LEFT OFF: the output slot it feeds is
/// refused (never read as the candidates count alone), the refusal is recorded, and the transcript is
/// still served (LLM3#6; AGREED §1, refuse rather than default open).
#[test]
fn an_unreadable_transcription_thoughts_count_refuses_the_output_slot_and_the_transcript_is_served()
{
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":"40","cachedContentTokenCount":0}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire)
        .expect("an unreadable count refuses itself, never the transcript");
    assert_eq!(resp.text, "hi");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!(
                (t.input, t.output),
                (20, 0),
                "the output slot is refused, not billed as 5"
            );
            assert!(
                t.refused_counts
                    .iter()
                    .any(|r| r.contains("thoughtsTokenCount")),
                "the refusal names the count: {:?}",
                t.refused_counts
            );
            assert!(
                !t.exact_counts
                    .as_ref()
                    .is_some_and(|e| e.contains_key("output")),
                "a refused slot has no exact count: {:?}",
                t.exact_counts
            );
            assert!(t.residual_units.is_empty(), "{:?}", t.residual_units);
        }
        other => panic!("expected token billing, got {other:?}"),
    }
}

/// AN ABSENT COUNT IS STILL ZERO, AND A RESPONSE WITH NO `usageMetadata` STILL READS.
#[test]
fn an_absent_count_still_reads_as_zero_and_no_usage_object_still_reads() {
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":27}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire)
        .expect("absent candidatesTokenCount reads");
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!(t.input, 27);
            assert_eq!(t.output, 0, "an absent count is zero, exactly as before");
        }
        other => panic!("expected token billing, got {other:?}"),
    }
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#;
    crate::codec::gemini::handler::read_transcription_response(wire)
        .expect("a usageMetadata-less response reads");
}

/// THE GEMINI TRANSCRIPTION ECHO ADDS UP. The reader puts the cached slice in `cache_read` and the
/// thinking in `output`; the writer folds the cache back into `promptTokenCount` (Google's own
/// convention), echoes `cachedContentTokenCount`, and carries thinking inside `candidatesTokenCount`,
/// as the chat echo does. `promptTokenCount` is 20 = input 12 + cached 8: the tool-use tokens are their
/// own class, never input, so the echo never folds them into the prompt.
#[test]
fn gemini_transcription_echo_counts_cached_inside_prompt_and_thinking_inside_candidates() {
    let wire = br#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":40,"cachedContentTokenCount":8,"toolUsePromptTokenCount":3,"totalTokenCount":68}}"#;
    let resp = crate::codec::gemini::handler::read_transcription_response(wire).expect("reads");
    let wb = crate::codec::leaf_codec::transcription_write_response("gemini", &resp);
    let v: serde_json::Value = serde_json::from_slice(&wb.bytes).expect("valid json");
    assert_eq!(
        v["usageMetadata"],
        serde_json::json!({
            "promptTokenCount": 20,
            "cachedContentTokenCount": 8,
            "candidatesTokenCount": 45,
            "totalTokenCount": 68,
        })
    );
}

#[test]
fn openai_transcription_usage_keeps_independent_counts_on_gemini_egress() {
    use crate::codec::leaf_codec::{transcription_read_response, transcription_write_response};
    use serde_json::{json, Value};

    for (input, output, prompt, candidates) in [
        (json!(5), json!("unknown"), json!(5), Value::Null),
        (json!("unknown"), json!(2), Value::Null, json!(2)),
    ] {
        let source = json!({"text": "hi",
            "usage": {"type": "tokens", "input_tokens": input, "output_tokens": output}});
        let response =
            transcription_read_response("openai", source.to_string().as_bytes()).expect("reads");
        let wire = transcription_write_response("gemini", &response);
        let value: Value = serde_json::from_slice(&wire.bytes).expect("valid JSON");
        assert_eq!(value["usageMetadata"]["promptTokenCount"], prompt);
        assert_eq!(value["usageMetadata"]["candidatesTokenCount"], candidates);
        assert_eq!(value["usageMetadata"]["totalTokenCount"], Value::Null);
    }
}
