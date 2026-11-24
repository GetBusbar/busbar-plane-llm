//! Gemini response field and service tier mapping.

use super::super::proto_codec::protocol_for;
use crate::codec::ir::{IrBlock, IrStreamEvent, StreamDecodeState};
use serde_json::{json, Value};

fn read(body: &serde_json::Value) -> crate::codec::ir::IrResponse {
    protocol_for("gemini")
        .unwrap()
        .reader()
        .read_response(crate::codec::test_host::HOST, body)
        .expect("reads")
}

fn answer() -> serde_json::Value {
    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "hi"}]},
                           "finishReason": "STOP", "index": 0}],
           "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 4,
                             "totalTokenCount": 14}})
}

#[test]
fn grounding_chunks_read_as_a_web_search_record_and_write_back() {
    let mut body = answer();
    body["candidates"][0]["groundingMetadata"] = json!({"groundingChunks": [
        {"web": {"uri": "https://a.example/x", "title": "A"}}]});
    let resp = read(&body);
    assert!(
        matches!(&resp.content[0], IrBlock::HostedToolRecord { results, .. }
            if results.len() == 1 && results[0].url == "https://a.example/x"),
        "{:?}",
        resp.content
    );
    let out = protocol_for("gemini")
        .unwrap()
        .writer()
        .write_response(crate::codec::test_host::HOST, &resp);
    assert_eq!(
        out["candidates"][0]["groundingMetadata"]["groundingChunks"][0]["web"]["uri"],
        "https://a.example/x",
        "{out}"
    );
}

#[test]
fn safety_ratings_read_as_verdicts_without_their_probability() {
    let mut body = answer();
    body["candidates"][0]["safetyRatings"] = json!([
        {"category": "HARM_CATEGORY_HARASSMENT", "probability": "HIGH", "blocked": true},
        {"category": "HARM_CATEGORY_HATE_SPEECH", "probability": "NEGLIGIBLE"}]);
    let resp = read(&body);
    assert_eq!(resp.safety.len(), 2);
    assert!(resp.safety[0].blocked && resp.safety[0].flagged);
    assert!(!resp.safety[1].flagged);
    let out = protocol_for("gemini")
        .unwrap()
        .writer()
        .write_response(crate::codec::test_host::HOST, &resp);
    let ratings = &out["candidates"][0]["safetyRatings"];
    assert_eq!(ratings[0]["category"], "HARM_CATEGORY_HARASSMENT");
    assert_eq!(
        ratings[0]["probability"], "HARM_PROBABILITY_UNSPECIFIED",
        "{out}"
    );
}

#[test]
fn gemini_usage_details_round_trip_in_buffered_and_streamed_answers() {
    let mut body = answer();
    let details = [
        ("serviceTier", json!("priority")),
        (
            "promptTokensDetails",
            json!([
            {"modality": "TEXT", "tokenCount": 7}, {"modality": "IMAGE", "tokenCount": 3}]),
        ),
        (
            "candidatesTokensDetails",
            json!([{"modality": "AUDIO", "tokenCount": 4}]),
        ),
        (
            "cacheTokensDetails",
            json!([{"modality": "VIDEO", "tokenCount": 1}]),
        ),
    ];
    for (field, value) in &details {
        body["usageMetadata"][*field].clone_from(value);
    }
    let resp = read(&body);
    let gemini = protocol_for("gemini").unwrap();
    let buffered = gemini
        .writer()
        .write_response(crate::codec::test_host::HOST, &resp);
    let events = gemini.reader().read_response_events(
        crate::codec::test_host::HOST,
        "",
        &body,
        &mut StreamDecodeState::default(),
    );
    let streamed = gemini_usage_frame(&events);
    for written in [buffered, streamed] {
        for (field, expected) in &details {
            assert_eq!(&written["usageMetadata"][*field], expected, "{written}");
        }
    }
}

fn gemini_usage_frame(events: &[IrStreamEvent]) -> Value {
    let terminal = events
        .iter()
        .find(|event| matches!(event, IrStreamEvent::MessageDelta { .. }))
        .expect("usage event");
    protocol_for("gemini")
        .unwrap()
        .writer()
        .write_response_event(crate::codec::test_host::HOST, terminal)
        .expect("Gemini writes the usage frame")
        .1
}

#[test]
fn openai_served_tier_and_usage_modality_translate_to_gemini() {
    let mut body = json!({
        "id": "chatcmpl-x", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
            "finish_reason": "stop"}],
        "service_tier": "default",
        "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14,
            "prompt_tokens_details": {"text_tokens": 7, "audio_tokens": 3}}
    });
    let host = crate::codec::test_host::HOST;
    let openai = protocol_for("openai").unwrap();
    let resp = openai
        .reader()
        .read_response(host, &body)
        .expect("OpenAI response");
    let buffered = protocol_for("gemini")
        .unwrap()
        .writer()
        .write_response(host, &resp);
    body["object"] = json!("chat.completion.chunk");
    body["choices"] = json!([{"index": 0, "delta": {"content": "hi"}, "finish_reason": "stop"}]);
    let events =
        openai
            .reader()
            .read_response_events(host, "", &body, &mut StreamDecodeState::default());
    for written in [buffered, gemini_usage_frame(&events)] {
        assert_eq!(written["usageMetadata"]["serviceTier"], "standard");
        assert_eq!(
            written["usageMetadata"]["promptTokensDetails"],
            json!([
            {"modality": "TEXT", "tokenCount": 7}, {"modality": "AUDIO", "tokenCount": 3}])
        );
    }
}

#[test]
fn gemini_served_tiers_translate_to_the_openai_vocabulary() {
    for (tier, expected) in [
        ("standard", Some("default")),
        ("unspecified", Some("default")),
        ("flex", Some("flex")),
        ("priority", Some("priority")),
        ("unrecognized", None),
    ] {
        let mut body = answer();
        body["usageMetadata"]["serviceTier"] = json!(tier);
        let output = protocol_for("openai")
            .unwrap()
            .writer()
            .write_response(crate::codec::test_host::HOST, &read(&body));
        assert_eq!(output.get("service_tier").and_then(Value::as_str), expected);
    }
}
