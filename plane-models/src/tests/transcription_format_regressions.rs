//! Request format custody through the multipart arrival, actual attempt and whole reply.

use crate::codec::cells::CodecHost;
use crate::common::tree::{self, json};
use crate::exchange::{
    arrive::arrive,
    attempt::{build, StreamIntent},
    reply::{At, Reply, ReplyCtx},
    shaping::Shaping,
};

struct Host;
impl CodecHost for Host {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }
    fn wall_clock_now(&self) -> Option<u64> {
        Some(1_700_000_000)
    }
}

const CONTENT_TYPE: &[u8] = b"multipart/form-data; boundary=fixture";

fn multipart(format: &str) -> Vec<u8> {
    format!("--fixture\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nmodel\r\n\
        --fixture\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\n{format}\r\n\
        --fixture\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFfixture\r\n\
        --fixture--\r\n").into_bytes()
}

fn shaping(protocol: &str) -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({"providers":{"provider":{"protocol":protocol,"base_url":"https://provider.invalid"}},
        "models":{"model":{"provider":"provider"}}}))).unwrap()
}

#[test]
fn a_native_text_format_survives_a_gemini_transcription_reply() {
    let shaping = shaping("gemini");
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", CONTENT_TYPE)];
    for text in [
        "hello",
        "42",
        "true",
        "null",
        "\"hello\"",
        " {\"text\":\"literal\"} ",
    ] {
        let body = multipart("text");
        let arrived = arrive("POST", "/v1/audio/transcriptions", caller, &body, &shaping).unwrap();
        assert!(
            !arrived.is_json(),
            "the native request is multipart, not a JSON echo"
        );
        let attempt = build(&Host, &arrived, caller, &shaping, "", "model").unwrap();
        assert!(!attempt.body.is_empty());
        let ctx = ReplyCtx {
            arrived: &arrived,
            lane: shaping.lane("model").unwrap(),
            intent: StreamIntent::default(),
            caller_owned: false,
            translate_cap: 4096,
        };
        let far = tree::bytes(
            &json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}],
            "usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}),
        );
        let mut reply = Reply::new(&Host, &ctx, 200, &[(b"content-type", b"application/json")]);
        let piece = reply.feed(&Host, &ctx, &far, true, At::default());
        let head = piece.head.unwrap();
        assert_eq!(head.status, 200);
        assert!(head
            .fields
            .iter()
            .any(|(name, value)| name == "content-type" && value == b"text/plain"));
        assert_eq!(piece.bytes.as_ref(), text.as_bytes());
        assert_eq!((piece.units.tokens_in, piece.units.tokens_out), (9, 3));
    }
}

#[test]
fn timestamped_formats_are_refused_before_a_foreign_transcription_attempt() {
    let shaping = shaping("gemini");
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", CONTENT_TYPE)];
    for format in ["srt", "vtt"] {
        let body = multipart(format);
        let arrived = arrive("POST", "/v1/audio/transcriptions", caller, &body, &shaping).unwrap();
        let refused = build(&Host, &arrived, caller, &shaping, "", "model").unwrap_err();
        assert_eq!(refused.status, 400);
        assert!(refused
            .message
            .contains("timestamped output is unavailable"));
    }
}

#[test]
fn native_timestamped_requests_relay_without_the_foreign_format_guard() {
    let shaping = shaping("openai");
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", CONTENT_TYPE)];
    for format in ["srt", "vtt"] {
        let body = multipart(format);
        let arrived = arrive("POST", "/v1/audio/transcriptions", caller, &body, &shaping).unwrap();
        let attempt = build(&Host, &arrived, caller, &shaping, "", "model").unwrap();
        assert_eq!(attempt.body, body);
    }
}

#[test]
fn format_echo_uses_the_same_bounded_named_fields_as_transcription_decoding() {
    let shaping = shaping("gemini");
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", CONTENT_TYPE)];
    for (early, late, expected_type, expected_body) in [
        ("text", "json", "application/json", "{\"text\":\"hello\"}"),
        ("json", "text", "text/plain", "hello"),
    ] {
        let mut over = multipart(early);
        over.truncate(over.len() - b"--fixture--\r\n".len());
        for index in 0..61 {
            over.extend_from_slice(format!("--fixture\r\nContent-Disposition: form-data; name=\"extra{index}\"\r\n\r\nx\r\n").as_bytes());
        }
        over.extend_from_slice(format!("--fixture\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\n{late}\r\n--fixture--\r\n").as_bytes());
        let arrived = arrive("POST", "/v1/audio/transcriptions", caller, &over, &shaping).unwrap();
        let err = build(&Host, &arrived, caller, &shaping, "", "model").unwrap_err();
        assert_eq!(err.status, 400);

        let mut at_cap = multipart(early);
        at_cap.truncate(at_cap.len() - b"--fixture--\r\n".len());
        for index in 0..60 {
            at_cap.extend_from_slice(format!("--fixture\r\nContent-Disposition: form-data; name=\"extra{index}\"\r\n\r\nx\r\n").as_bytes());
        }
        at_cap.extend_from_slice(format!("--fixture\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\n{late}\r\n--fixture--\r\n").as_bytes());
        let arrived = arrive(
            "POST",
            "/v1/audio/transcriptions",
            caller,
            &at_cap,
            &shaping,
        )
        .unwrap();
        build(&Host, &arrived, caller, &shaping, "", "model").unwrap();
        let ctx = ReplyCtx {
            arrived: &arrived,
            lane: shaping.lane("model").unwrap(),
            intent: StreamIntent::default(),
            caller_owned: false,
            translate_cap: 4096,
        };
        let far = br#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hello"}]}}]}"#;
        let mut reply = Reply::new(&Host, &ctx, 200, &[(b"content-type", b"application/json")]);
        let piece = reply.feed(&Host, &ctx, far, true, At::default());
        assert!(piece
            .head
            .unwrap()
            .fields
            .iter()
            .any(|(name, value)| name == "content-type" && value == expected_type.as_bytes()));
        assert_eq!(piece.bytes.as_ref(), expected_body.as_bytes());
    }
}

/// A Gemini caller's JSON transcription crossing to an OpenAI far end is written as OpenAI's
/// documented `multipart/form-data` request (`POST /audio/transcriptions`: `file` is a binary part,
/// `model` a text part), and the head says so: the body is not the caller's JSON, so the caller's
/// JSON content type must not be written for it.
#[test]
fn a_gemini_transcription_reaches_an_openai_far_end_as_multipart_form_data() {
    let shaping = shaping("openai");
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let body = tree::bytes(&json!({"contents":[{"role":"user","parts":[
        {"inlineData":{"mimeType":"audio/wav","data":"UklGRg=="}}]}]}));
    let arrived = arrive(
        "POST",
        "/v1beta/models/model:generateContent",
        caller,
        &body,
        &shaping,
    )
    .unwrap();
    let far = build(&Host, &arrived, caller, &shaping, "", "model").unwrap();
    let content_type = far
        .fields
        .iter()
        .find(|(name, _)| name == "content-type")
        .map(|(_, value)| String::from_utf8_lossy(value).into_owned())
        .expect("the far request states a content type");
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "content type {content_type}"
    );
    let text = String::from_utf8_lossy(&far.body).into_owned();
    assert!(text.contains("name=\"file\""), "body {text}");
    assert!(text.contains("Content-Type: audio/wav"), "body {text}");
    assert!(text.contains("name=\"model\""), "body {text}");
}
