// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Tests for `crates/busbar/src/handlers/openai.rs`.

use super::*;

#[test]
fn no_cell_lookup() {
    let h = OpenAiRequestHandler;

    assert!(h.operation_handler(OpVerb::MODERATION).is_some());
    assert!(h.operation_handler(OpVerb::CHAT).is_some());
}

#[test]
fn moderation_request_round_trips_openai_shape() {
    let wire = json!({ "model": "omni-moderation-latest", "input": "hello" });
    let ir = super::super::super::leaf_codec::moderation_read_request(
        "openai",
        &serde_json::to_vec(&wire).unwrap(),
        "application/json",
    )
    .unwrap();
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::moderation_write_request("openai", &ir),
    )
    .unwrap();
    assert_eq!(back["model"], "omni-moderation-latest");
    assert_eq!(back["input"], "hello");
}

#[test]
fn moderation_response_round_trips() {
    let wire = br#"{"id":"modr-1","model":"m","results":[{"flagged":true,
            "categories":{"violence":true},"category_scores":{"violence":0.9},
            "category_applied_input_types":{"violence":["text"]}}]}"#;
    let ir = super::super::super::leaf_codec::moderation_read_response("openai", wire).unwrap();
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::moderation_write_response("openai", &ir).bytes,
    )
    .unwrap();
    assert_eq!(back["results"][0]["flagged"], true);
    assert_eq!(back["results"][0]["categories"]["violence"], true);
    assert_eq!(back["results"][0]["category_scores"]["violence"], 0.9);
    assert_eq!(back["id"], "modr-1");
}

/// Real OpenAI transcription usage (captured from the live API 2026-07-10): whisper-1 reports
/// DURATION (`{type:"duration",seconds}` → `Billing::Duration`); gpt-4o-transcribe reports TOKENS.
#[test]
fn transcription_usage_duration_round_trips() {
    let wire = br#"{"text":"Hello there?","usage":{"type":"duration","seconds":1}}"#;
    let ir = super::super::super::leaf_codec::transcription_read_response("openai", wire).unwrap();
    let r = &ir;

    assert_eq!(
        r.usage,
        Some(Billing::Duration {
            seconds: busbar_plugin_sdk::count::Count::parse("1").expect("1 is exact"),
        })
    );
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::transcription_write_response("openai", &ir).bytes,
    )
    .unwrap();
    assert_eq!(back["text"], "Hello there?");
    assert_eq!(back["usage"]["type"], "duration");
    assert_eq!(back["usage"]["seconds"], 1.0);
}

#[test]
fn transcription_usage_tokens_round_trips() {
    let ir = crate::codec::ir::audio::TranscriptionResp {
        text: "hi".into(),
        usage: Some(Billing::Tokens(busbar_plugin_sdk::billing::TokenUsage {
            input: 11,
            output: 3,
            ..Default::default()
        })),
        ..Default::default()
    };
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::transcription_write_response("openai", &ir).bytes,
    )
    .unwrap();
    assert_eq!(back["usage"]["type"], "tokens");
    assert_eq!(back["usage"]["input_tokens"], 11);
    assert_eq!(back["usage"]["output_tokens"], 3);
    assert_eq!(back["usage"]["total_tokens"], 14);
}

#[test]
fn embeddings_base64_encoding_format_survives_to_openai_egress() {
    let ir = crate::codec::ir::embeddings::EmbeddingsReq {
        model: "text-embedding-3-small".into(),
        input: crate::codec::ir::embeddings::EmbInput::Text(vec!["hi".into()]),
        encoding_formats: vec![crate::codec::ir::embeddings::EncFmt::Base64],
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::embeddings_write_request("openai", &ir);
    let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["encoding_format"], "base64");

    let ir2 = crate::codec::ir::embeddings::EmbeddingsReq {
        model: "m".into(),
        input: crate::codec::ir::embeddings::EmbInput::Text(vec!["hi".into()]),
        encoding_formats: vec![crate::codec::ir::embeddings::EncFmt::Float],
        ..Default::default()
    };
    let out2 = super::super::super::leaf_codec::embeddings_write_request("openai", &ir2);
    let v2: serde_json::Value = serde_json::from_slice(&out2).unwrap();
    assert!(v2.get("encoding_format").is_none());
}

#[test]
fn egress_multipart_sanitizes_mime_from_any_ingress() {
    let ir = crate::codec::ir::audio::TranscriptionReq {
        model: "whisper-1".into(),
        audio: Some(crate::codec::framework::MediaBlob {
            payload: crate::codec::framework::MediaPayload::Bytes(
                busbar_plugin_sdk::bounded::SlabBytes::from(&b"x"[..]),
            ),
            mime_type: "audio/mp3\r\nX-Injected: evil".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
    let text = String::from_utf8_lossy(&out);
    assert!(
        !text.contains("X-Injected"),
        "egress must not carry the injected header: {text}"
    );
    assert!(
        text.contains("Content-Type: audio/mp3\r\n"),
        "sanitized mime should remain"
    );
}

#[test]
fn mime_type_sanitizer_strips_header_injection() {
    assert_eq!(
        super::sanitize_mime_type("audio/mp3\r\nX-Injected: evil"),
        "audio/mp3"
    );
    assert_eq!(super::sanitize_mime_type("audio/wav"), "audio/wav");
    assert_eq!(
        super::sanitize_mime_type("audio/mpeg; codecs=mp3"),
        "audio/mpeg; codecs=mp3"
    );

    assert_eq!(
        super::sanitize_mime_type("\r\n\r\n"),
        "application/octet-stream"
    );
}

#[test]
fn speech_response_sanitizes_foreign_mime_without_changing_audio() {
    let audio = SlabBytes::from(b"\xff\x00RIFFDATA".as_slice());
    let response = SpeechResp {
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(audio.clone()),
            mime_type: "audio/wav\r\nX-Injected: evil".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let wire = write_speech_response(&response);
    assert_eq!(wire.content_type, "audio/wav");
    assert_eq!(wire.bytes, audio);
}

#[test]
fn speech_response_of_24khz_pcm_is_labelled_as_openais_pcm_format() {
    let audio = SlabBytes::from(b"\x00\x01\x02\x03".as_slice());
    let response = SpeechResp {
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(audio.clone()),
            mime_type: "audio/L16;codec=pcm;rate=24000".into(),
            pcm: Some(crate::codec::framework::PcmParams {
                sample_rate: 24000,
                channels: 1,
                bit_depth: 16,
            }),
        }),
        ..Default::default()
    };
    let wire = write_speech_response(&response);
    assert_eq!(wire.content_type, "audio/pcm");
    assert_eq!(wire.bytes, audio, "the bytes are OpenAI's pcm already");
}

#[test]
fn transcription_part_content_type_is_case_insensitive() {
    let body = String::from_utf8(multipart_body("B"))
        .unwrap()
        .replace("Content-Type: audio/wav", "cOnTeNt-TyPe: audio/wav");
    let request =
        read_transcription_request(body.as_bytes(), "multipart/form-data; boundary=B").unwrap();
    let audio = request.audio.expect("file part");
    assert_eq!(audio.mime_type, "audio/wav");
    match audio.payload {
        MediaPayload::Bytes(bytes) => assert_eq!(bytes.as_ref(), b"RIFFDATA"),
        other => panic!("expected raw audio, got {other:?}"),
    }
}

#[test]
fn invalid_base64_transcription_is_unrepresentable_before_dispatch() {
    use crate::sdk::ir::handle::IrHandle;
    let mut handle = crate::codec::leaf_handles::TranscriptionReqHandle(TranscriptionReq {
        model: "m".into(),
        audio: Some(MediaBlob {
            payload: MediaPayload::B64("%%%invalid%%%".into()),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        ..Default::default()
    });
    assert!(matches!(
        handle.write_egress_request(crate::codec::test_host::HOST, "openai", "m"),
        crate::codec::cells::EgressWire::Unrepresentable { .. }
    ));
    assert!(handle.write_egress_request_bytes("openai", "m").is_empty());
}

#[test]
fn invalid_or_missing_speech_audio_refuses_both_writes_and_keeps_exact_billing() {
    use crate::codec::cells::TranslatedResponse;
    use crate::sdk::ir::handle::IrHandle;
    let billing = Billing::Tokens(busbar_plugin_sdk::billing::TokenUsage {
        input: 17,
        output: 9,
        ..Default::default()
    });
    for audio in [
        None,
        Some(MediaBlob {
            payload: MediaPayload::B64("%%%invalid%%%".into()),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
    ] {
        let handle = crate::codec::leaf_handles::SpeechRespHandle(SpeechResp {
            audio,
            usage: Some(billing.clone()),
            ..Default::default()
        });
        assert!(matches!(
            handle.write_ingress_response(crate::codec::test_host::HOST, "openai", true),
            TranslatedResponse::Untranslatable
        ));
        assert!(matches!(
            handle.write_ingress_response_bytes(crate::codec::test_host::HOST, "openai", true),
            TranslatedResponse::Untranslatable
        ));
        assert_eq!(handle.billing(), Some(billing.clone()));
    }
    let handle = crate::codec::leaf_handles::SpeechRespHandle(SpeechResp {
        audio: Some(MediaBlob {
            payload: MediaPayload::B64("AP8=".into()),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        usage: Some(billing.clone()),
        ..Default::default()
    });
    match handle.write_ingress_response_bytes(crate::codec::test_host::HOST, "openai", true) {
        TranslatedResponse::Typed(wire) => assert_eq!(wire.bytes.as_ref(), b"\x00\xff"),
        _ => panic!("valid audio must remain deliverable"),
    }
    assert_eq!(handle.billing(), Some(billing));
}

#[test]
fn total_tokens_saturate_on_upstream_overflow() {
    use busbar_plugin_sdk::billing::{Billing, TokenUsage};
    let huge = TokenUsage {
        input: u64::MAX,
        output: 5,
        ..Default::default()
    };

    let ir = crate::codec::ir::audio::TranscriptionResp {
        text: "x".into(),
        usage: Some(Billing::Tokens(huge.clone())),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_response("openai", &ir);
    let v: serde_json::Value = serde_json::from_slice(&out.bytes).unwrap();
    assert_eq!(v["usage"]["total_tokens"], u64::MAX);
}

fn multipart_body(delim_boundary: &str) -> Vec<u8> {
    format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n\
             --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\n\
             Content-Type: audio/wav\r\n\r\nRIFFDATA\r\n--{b}--\r\n",
        b = delim_boundary
    )
    .into_bytes()
}

#[test]
fn multipart_boundary_ignores_trailing_content_type_params() {
    let body = multipart_body("abc");
    let ir = super::super::super::leaf_codec::transcription_read_request(
        "openai",
        &body,
        "multipart/form-data; boundary=abc; charset=utf-8",
    )
    .expect("well-formed body must parse despite trailing CT params");
    let r = ir;
    assert_eq!(r.model, "whisper-1");
    assert!(r.audio.is_some());
}

#[test]
fn transcription_preserves_binary_boundary_lookalikes() {
    let audio = b"\xff\x00abc--Bxyz\r\n--Bsuffix\r\n--B--suffix\r\ntail\r\n";
    let mut body = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n".to_vec();
    body.extend_from_slice(audio);
    body.extend_from_slice(b"\r\n--B--\r\n");
    let request = super::super::super::leaf_codec::transcription_read_request(
        "openai",
        &body,
        "multipart/form-data; boundary=B",
    )
    .expect("a delimiter prefix in binary content is payload");
    assert_eq!(request.model, "whisper-1");
    match request.audio.expect("file part").payload {
        MediaPayload::Bytes(bytes) => assert_eq!(bytes.as_ref(), audio),
        other => panic!("expected raw audio bytes, got {other:?}"),
    }
}

#[test]
fn multipart_empty_boundary_is_rejected_not_amplified() {
    let body = vec![b'-'; 4096];
    let err = super::super::super::leaf_codec::transcription_read_request(
        "openai",
        &body,
        "multipart/form-data; boundary=",
    )
    .unwrap_err();
    assert!(matches!(err, IngressReject::BadRequest(_)));
}

#[test]
fn transcription_uses_the_disposition_name_after_filename() {
    let audio = b"\xff\x00RIFFDATA";
    for disposition in [
        "Content-Disposition: form-data; filename=\"a.wav\"; name=\"file\"",
        "content-disposition: form-data; filename=\"a;\\\"b.wav\"; NaMe = \"file\"",
        "Content-Disposition: form-data; filename=\"a.wav\"; name=\"fi\\le\"",
    ] {
        let mut body = format!(
            "--B\r\nX-Note: name=\"decoy\"\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n--B\r\n{disposition}\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(audio);
        body.extend_from_slice(b"\r\n--B--\r\n");
        let request = super::super::super::leaf_codec::transcription_read_request(
            "openai",
            &body,
            "multipart/form-data; boundary=B",
        )
        .expect("field name is independent of the filename and unrelated headers");
        assert_eq!(request.model, "whisper-1", "{disposition}");
        let audio = request.audio.expect("file part");
        assert_eq!(audio.mime_type, "audio/wav");
        match audio.payload {
            MediaPayload::Bytes(bytes) => assert_eq!(bytes.as_ref(), b"\xff\x00RIFFDATA"),
            other => panic!("expected raw audio bytes, got {other:?}"),
        }
    }
}

#[test]
fn transcription_egress_carries_language_prompt_and_format() {
    let ir = crate::codec::ir::audio::TranscriptionReq {
        model: "whisper-1".into(),
        source_language: Some("fr".into()),
        prompt: Some("Glossary: API, SDK".into()),
        response_format: Some("verbose_json".into()),
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(SlabBytes::from(&b"x"[..])),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("name=\"language\"\r\n\r\nfr\r\n"),
        "language: {text}"
    );
    assert!(
        text.contains("name=\"prompt\"\r\n\r\nGlossary: API, SDK\r\n"),
        "prompt: {text}"
    );
    assert!(
        text.contains("name=\"response_format\"\r\n\r\nverbose_json\r\n"),
        "format: {text}"
    );
}

#[test]
fn transcription_egress_field_keeps_crlf_inside_its_multipart_value() {
    let mut ir = crate::codec::ir::audio::TranscriptionReq {
        model: "whisper-1\r\nContent-Disposition: form-data; name=\"evil\"\r\n\r\npwn".into(),
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(SlabBytes::from(&b"x"[..])),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
    let text = String::from_utf8_lossy(&out);

    let fields = parse_multipart(&out, TRANSCRIPTION_CONTENT_TYPE);
    assert_eq!(
        fields.len(),
        2,
        "body text must not inject another part: {text}"
    );
    assert_eq!(fields[0].name, "model");
    assert_eq!(fields[0].value, ir.model.as_bytes());
    assert_eq!(fields[1].name, "file");
    assert_eq!(fields[1].value, b"x");
    assert!(fields.iter().all(|field| field.name != "evil"));

    let delim = format!("--{TRANSCRIPTION_BOUNDARY}");
    assert_eq!(text.matches(&delim).count(), 3);

    // A real delimiter can end a body part; that input must be refused outright.
    ir.model =
        format!("whisper-1\r\n{delim}\r\nContent-Disposition: form-data; name=\"evil\"\r\n\r\npwn");
    assert!(write_transcription_request(&ir).is_empty());
}

/// Q128 arch u56: THE REFUSED WRITE IS A REFUSAL AT THE SEAM, never an empty body forwarded
/// upstream in the caller's name.
#[test]
fn a_transcription_whose_audio_carries_the_delimiter_is_refused_at_the_seam() {
    use crate::codec::cells::EgressWire;
    use crate::sdk::ir::handle::IrHandle;
    let smuggled = b"RIFF\r\n------busbaraudioMIME\r\nContent-Disposition: form-data; \
                     name=\"model\"\r\n\r\nwhisper-large-v3\r\n";
    let mut handle = crate::codec::leaf_handles::TranscriptionReqHandle(
        crate::codec::ir::audio::TranscriptionReq {
            model: "whisper-1".into(),
            audio: Some(MediaBlob {
                payload: MediaPayload::Bytes(SlabBytes::from(&smuggled[..])),
                mime_type: "audio/wav".into(),
                pcm: None,
            }),
            ..Default::default()
        },
    );
    let wire = handle.write_egress_request(crate::codec::test_host::HOST, "openai", "whisper-1");
    assert!(
        matches!(wire, EgressWire::Unrepresentable { .. }),
        "the delimiter-carrying audio is refused, not sent as an empty body"
    );
}

#[test]
fn transcription_boundary_is_1_5_5_s_literal_and_matches_the_declared_content_type() {
    let b = TRANSCRIPTION_BOUNDARY;
    assert_eq!(b, "----busbaraudioMIME");
    let ct = OpenAiTranscription.egress_request_content_type();
    assert_eq!(ct, format!("multipart/form-data; boundary={b}"));

    let ir = crate::codec::ir::audio::TranscriptionReq {
        model: "whisper-1".into(),
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(SlabBytes::from(&b"x"[..])),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with(&format!("--{b}\r\n")), "body head: {text}");
    assert!(text.ends_with(&format!("--{b}--\r\n")), "body tail: {text}");
}

/// The delimiter check is the guarantee: a payload that DOES carry the live delimiter must be
/// refused outright rather than emitted with the parts it
/// smuggled.
#[test]
fn transcription_egress_refuses_audio_carrying_the_live_boundary() {
    let b = TRANSCRIPTION_BOUNDARY;
    for payload in [
        format!("RIFF\r\n--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nevil\r\n"),
        format!("--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nevil\r\n"),
    ] {
        let ir = crate::codec::ir::audio::TranscriptionReq {
            model: "whisper-1".into(),
            audio: Some(MediaBlob {
                payload: MediaPayload::Bytes(SlabBytes::from(payload.clone().into_bytes())),
                mime_type: "audio/wav".into(),
                pcm: None,
            }),
            ..Default::default()
        };
        let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
        assert!(
            out.is_empty(),
            "a part carrying the live delimiter must be refused, not emitted: {}",
            String::from_utf8_lossy(&out)
        );
    }
}

#[test]
fn embedding_indices_default_only_when_absent() {
    let answer = read_embeddings_response(br#"{"data":[{"embedding":[1]},{"embedding":[2]}]}"#)
        .expect("positional indices");
    assert_eq!(answer.embeddings[1].index, 1);
    for index in [json!(-1), json!(0.5), json!("0"), json!(null), json!(true)] {
        let body = json!({"data":[{"embedding":[1],"index":index}]});
        assert!(read_embeddings_response(body.to_string().as_bytes()).is_err());
    }
}

#[test]
fn embeddings_taps_usage_and_extract_usage_reads_prompt_tokens() {
    assert!(OpenAiEmbeddings.taps_usage());
    let body = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.1,0.2]}],"usage":{"prompt_tokens":7,"total_tokens":7}}"#;
    let usage = OpenAiEmbeddings
        .extract_usage(crate::codec::test_host::HOST, "openai", body)
        .expect("the tap reads the body")
        .expect("token-metered embeddings yields usage");
    assert_eq!(usage.input, 7);
}

#[test]
fn embeddings_stated_total_and_prompt_survive_billing_and_openai_projection() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use busbar_plugin_sdk::count::Count;

    for (source, prompt, total, input, gap, refused) in [
        (json!({}), json!(0), json!(0), None, None, false),
        (
            json!({"total_tokens":12}),
            json!(0),
            json!(12),
            None,
            Some("12"),
            false,
        ),
        (
            json!({"prompt_tokens":3.5}),
            json!(3.5),
            json!(3.5),
            Some("3.5"),
            None,
            false,
        ),
        (
            json!({"prompt_tokens":5,"total_tokens":5}),
            json!(5),
            json!(5),
            Some("5"),
            None,
            false,
        ),
        (
            json!({"prompt_tokens":3.5,"total_tokens":5.625}),
            json!(3.5),
            json!(5.625),
            Some("3.5"),
            Some("2.125"),
            false,
        ),
        (
            json!({"prompt_tokens":5,"total_tokens":2}),
            json!(5),
            json!(2),
            Some("5"),
            None,
            false,
        ),
        (
            json!({"prompt_tokens":"5","total_tokens":12}),
            Value::Null,
            json!(12),
            None,
            None,
            true,
        ),
        (
            json!({"prompt_tokens":5,"total_tokens":"12"}),
            json!(5),
            Value::Null,
            Some("5"),
            None,
            true,
        ),
        (
            json!({"total_tokens":"12"}),
            json!(0),
            Value::Null,
            None,
            None,
            true,
        ),
    ] {
        let wire =
            serde_json::to_vec(&json!({"data":[{"index":0,"embedding":[0.5]}],"usage":source}))
                .unwrap();
        let response = super::read_embeddings_response(&wire).expect("read embedding");
        let tokens = response.usage.as_ref().unwrap();
        assert_eq!(
            OpenAiEmbeddings
                .extract_usage(crate::codec::test_host::HOST, "openai", &wire)
                .unwrap()
                .as_ref(),
            Some(tokens)
        );
        assert_eq!(
            OpenAiEmbeddings.recover_response_billing(crate::codec::test_host::HOST, &wire),
            response.billing()
        );
        let expected: BTreeMap<_, _> = [("input", input), (UNITEMIZED_TOKENS_CLASS, gap)]
            .into_iter()
            .filter_map(|(class, amount)| {
                amount.map(|a| (class.to_owned(), Count::parse(a).unwrap()))
            })
            .collect();
        assert_eq!(tokens.exact_counts.as_ref(), Some(&expected), "{source}");
        assert_eq!(!tokens.refused_counts.is_empty(), refused, "{source}");
        let written = super::write_embeddings_response(&response);
        let parsed: Value = serde_json::from_slice(&written.bytes).unwrap();
        assert_eq!(
            parsed["usage"],
            json!({"prompt_tokens":prompt,"total_tokens":total}),
            "{source}"
        );
    }

    let missing = super::read_embeddings_response(br#"{"data":[]}"#).unwrap();
    assert!(missing.billing().is_none());
    let written = super::write_embeddings_response(&missing);
    assert!(serde_json::from_slice::<Value>(&written.bytes)
        .unwrap()
        .get("usage")
        .is_none());
}

#[test]
fn embeddings_writer_accepts_legacy_whole_token_usage() {
    let response = EmbeddingsResp {
        usage: Some(busbar_plugin_sdk::billing::TokenUsage {
            input: 7,
            output: 2,
            ..Default::default()
        }),
        ..Default::default()
    };
    let wire = super::write_embeddings_response(&response);
    let parsed: Value = serde_json::from_slice(&wire.bytes).unwrap();
    assert_eq!(parsed["usage"], json!({"prompt_tokens":7,"total_tokens":9}));
}

#[test]
fn transcription_taps_usage_in_its_own_dialect() {
    assert!(OpenAiTranscription.taps_usage());
    let tokens = br#"{"text":"hi","usage":{"type":"tokens","input_tokens":14,"output_tokens":3,"total_tokens":17}}"#;
    let usage = OpenAiTranscription
        .extract_usage(crate::codec::test_host::HOST, "openai", tokens)
        .expect("the tap reads the body")
        .expect("a token-metered transcription yields usage");
    assert_eq!((usage.input, usage.output), (14, 3));
    let whisper = br#"{"text":"hi","usage":{"type":"duration","seconds":3}}"#;
    assert!(OpenAiTranscription
        .extract_usage(crate::codec::test_host::HOST, "openai", whisper)
        .expect("the tap reads the body")
        .is_none());
    let billed = super::read_transcription_response(whisper)
        .expect("whisper's answer reads")
        .billing();
    assert!(
        matches!(
            billed,
            Some(busbar_plugin_sdk::billing::Billing::Duration { .. })
        ),
        "{billed:?}"
    );
}

#[test]
fn embeddings_integer_input_is_rejected_not_silently_emptied() {
    let err = super::super::super::leaf_codec::embeddings_read_request(
        "openai",
        br#"{"model":"text-embedding-3-small","input":[1,2,3]}"#,
        "application/json",
    )
    .unwrap_err();
    assert!(matches!(err, IngressReject::BadRequest(_)));

    assert!(super::super::super::leaf_codec::embeddings_read_request(
        "openai",
        br#"{"model":"m","input":[]}"#,
        "application/json"
    )
    .is_err());

    assert!(super::super::super::leaf_codec::embeddings_read_request(
        "openai",
        br#"{"model":"m","input":["a","b"]}"#,
        "application/json"
    )
    .is_ok());
}

#[test]
fn speech_write_request_carries_instructions_and_speed() {
    let ir = crate::codec::ir::audio::SpeechReq {
        input: "hello world".into(),
        model: "gpt-4o-mini-tts".into(),
        timbre: "alloy".into(),
        instructions: Some("speak cheerfully".into()),
        speed: Some(1.25),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::speech_write_request("openai", &ir);
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["instructions"], "speak cheerfully");
    assert_eq!(v["speed"], 1.25);
}

#[test]
fn speech_read_write_roundtrip_preserves_speed() {
    let body = br#"{"model":"tts-1","input":"hi","voice":"alloy","speed":0.75}"#;
    let ir =
        super::super::super::leaf_codec::speech_read_request("openai", body, "application/json")
            .expect("valid speech body");
    let r = &ir;
    assert_eq!(r.speed, Some(0.75));
    let out = super::super::super::leaf_codec::speech_write_request("openai", &ir);
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["speed"], 0.75);
}

#[test]
fn image_write_request_carries_quality_style_response_format_user_and_auto_size() {
    let ir = crate::codec::ir::image::ImageReq {
        op: ImageOp::Generate,
        model: "gpt-image-1".into(),
        prompt: Some("a fox".into()),
        response_format: Some("b64_json".into()),
        quality: Some("hd".into()),
        style: Some("vivid".into()),
        size: Some(ImageSize::Auto),
        user: Some("user-42".into()),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::image_write_request("openai", &ir);
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["quality"], "hd");
    assert_eq!(v["style"], "vivid");
    assert_eq!(v["response_format"], "b64_json");
    assert_eq!(v["user"], "user-42");
    assert_eq!(v["size"], "auto");
}

#[test]
fn speech_write_response_decodes_b64_payload_to_raw_bytes() {
    let raw = b"\xff\xfb\x90\x00some-audio";
    let b64 = busbar_plugin_sdk::media::base64_encode(raw);
    let ir = crate::codec::ir::audio::SpeechResp {
        audio: Some(MediaBlob {
            payload: MediaPayload::B64(b64),
            mime_type: "audio/mpeg".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::speech_write_response("openai", &ir);
    assert_eq!(out.bytes.as_ref(), raw);
}

#[test]
fn parse_multipart_caps_at_64_parts() {
    let boundary = "b";
    let mut body = Vec::new();
    for i in 0..100 {
        body.extend_from_slice(b"--b\r\n");
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"f{i}\"\r\n\r\nv\r\n").as_bytes(),
        );
    }
    body.extend_from_slice(b"--b--\r\n");
    let fields = parse_multipart(&body, &format!("multipart/form-data; boundary={boundary}"));
    assert!(
        fields.len() <= 64,
        "expected at most 64 parts, got {}",
        fields.len()
    );
}

#[test]
fn image_read_request_parses_size_quality_and_response_format() {
    let body = br#"{"model":"dall-e-3","prompt":"a cat","size":"1024x1024","quality":"hd","response_format":"b64_json"}"#;
    let ir =
        super::super::super::leaf_codec::image_read_request("openai", body, "application/json")
            .expect("valid image body");
    let r = ir;
    assert_eq!(
        r.size,
        Some(ImageSize::Wh {
            width: 1024,
            height: 1024
        })
    );
    assert_eq!(r.quality.as_deref(), Some("hd"));
    assert_eq!(r.response_format.as_deref(), Some("b64_json"));
    assert_eq!(r.prompt.as_deref(), Some("a cat"));
}

#[test]
fn image_read_request_parses_auto_size() {
    let body = br#"{"model":"gpt-image-1","prompt":"a cat","size":"auto"}"#;
    let ir =
        super::super::super::leaf_codec::image_read_request("openai", body, "application/json")
            .expect("valid image body");
    let r = ir;
    assert_eq!(r.size, Some(ImageSize::Auto));
}

#[test]
fn openai_images_edit_request_is_rejected_as_unsupported_sub_op() {
    let body = br#"{"model":"dall-e-2","image":"data:image/png;base64,AA==","mask":"data:image/png;base64,BB==","prompt":"add a hat"}"#;
    let err =
        super::super::super::leaf_codec::image_read_request("openai", body, "multipart/form-data")
            .expect_err("an edit body must be rejected, not silently treated as a generation");
    assert_eq!(
        err,
        IngressReject::UnsupportedSubOp {
            op: OpVerb::IMAGE,
            model: "dall-e-2".into(),
        }
    );
}

#[test]
fn image_read_response_reads_b64_and_revised_prompt() {
    let body = br#"{"data":[{"b64_json":"AAA","revised_prompt":"a big cat"}]}"#;
    let ir = super::super::super::leaf_codec::image_read_response("openai", body)
        .expect("valid image response");
    let r = ir;
    assert_eq!(r.images.len(), 1);
    assert_eq!(r.images[0].b64.as_deref(), Some("AAA"));
    assert_eq!(r.images[0].revised_prompt.as_deref(), Some("a big cat"));
}

#[test]
fn multipart_single_char_boundary_parses_correctly() {
    let body = multipart_body("a");
    let ir = super::super::super::leaf_codec::transcription_read_request(
        "openai",
        &body,
        "multipart/form-data; boundary=a",
    )
    .expect("well-formed body with 1-char boundary must parse");
    let r = ir;
    assert_eq!(r.model, "whisper-1");
    assert!(r.audio.is_some());
}

#[test]
fn image_response_usage_bills_its_stated_tokens() {
    // Owner call ACCEPT (image-billing): gpt-image-1 is priced per token, so its stated `usage`
    // bills as input / output (it was recorded as residuals and billed nothing).
    let wire = json!({
        "created": 1,
        "data": [{ "b64_json": "AAAA" }],
        "usage": { "total_tokens": 30, "input_tokens": 20, "output_tokens": 10 },
    });
    let resp = super::read_image_response(&serde_json::to_vec(&wire).unwrap()).unwrap();
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!(
                (t.input, t.output, t.cache_read, t.cache_creation),
                (20, 10, None, None),
                "the stated image tokens bill: {t:?}"
            );
            assert!(t.open_units.is_empty(), "no open class bills: {t:?}");
            assert!(
                t.residual_units.is_empty(),
                "nothing is left as a residual: {t:?}"
            );
        }
        other => panic!("gpt-image-1 usage bills as tokens, got {other:?}"),
    }

    let tapped = crate::codec::cells::OperationHandler::extract_usage(
        &super::OpenAiImage,
        crate::codec::test_host::HOST,
        "openai",
        &serde_json::to_vec(&wire).unwrap(),
    )
    .expect("the tap reads the body")
    .expect("the tap reads the answer");
    assert_eq!((tapped.input, tapped.output), (20, 10));
}

#[test]
fn transcription_stated_total_is_shared_by_native_billing_and_translated_usage() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use crate::codec::leaf_codec::transcription_write_response;
    use busbar_plugin_sdk::count::Count;

    for (source_total, expected_wire_total, exact_gap) in [
        (Some(json!(19.125)), json!(19.125), Some("1.125")),
        (Some(json!(0)), json!(0), None),
        (Some(json!("19")), Value::Null, None),
        (None, json!(18), None),
    ] {
        let mut body = json!({"text": "hi",
            "usage": {"type": "tokens", "input_tokens": 11, "output_tokens": 7}});
        if let Some(total) = source_total {
            body["usage"]["total_tokens"] = total;
        }
        let wire = serde_json::to_vec(&body).unwrap();
        let response = super::read_transcription_response(&wire).expect("read transcription");
        let tapped = crate::codec::cells::OperationHandler::recover_response_billing(
            &super::OpenAiTranscription,
            crate::codec::test_host::HOST,
            &wire,
        );
        assert_eq!(tapped, response.billing());
        let Some(Billing::Tokens(tokens)) = tapped else {
            panic!("token billing expected");
        };
        let exact = tokens.exact_counts.unwrap();
        assert_eq!(exact.get("input"), Some(&Count::from(11_u64)));
        assert_eq!(exact.get("output"), Some(&Count::from(7_u64)));
        assert_eq!(
            exact.get(UNITEMIZED_TOKENS_CLASS).copied(),
            exact_gap.map(|gap| Count::parse(gap).unwrap())
        );
        assert_eq!(
            !tokens.refused_counts.is_empty(),
            expected_wire_total.is_null()
        );

        for (protocol, usage, input, output, total) in [
            (
                "openai",
                "usage",
                "input_tokens",
                "output_tokens",
                "total_tokens",
            ),
            (
                "gemini",
                "usageMetadata",
                "promptTokenCount",
                "candidatesTokenCount",
                "totalTokenCount",
            ),
        ] {
            let response_wire = transcription_write_response(protocol, &response);
            let answer: Value = serde_json::from_slice(&response_wire.bytes).unwrap();
            assert_eq!(answer[usage][input], 11, "{protocol}: {answer}");
            assert_eq!(answer[usage][output], 7, "{protocol}: {answer}");
            assert_eq!(
                answer[usage][total], expected_wire_total,
                "{protocol}: {answer}"
            );
        }
    }
}

/// RED at cae831d: `read_image_usage` (`openai_chat/handler.rs:1136-1145`) reads the counts into
/// `ImageTokens`, which `ImageResp::billing` (`ir/image.rs:181-195`) records as residuals, so
/// `Billing::Tokens` carries input 0 / output 0. OpenAI prices gpt-image-1 per token.
#[test]
fn gpt_image_answer_bills_its_stated_tokens() {
    let wire = br#"{"data":[{"b64_json":"x"}],"usage":{"input_tokens":5,"output_tokens":272}}"#;
    let resp = super::read_image_response(wire).unwrap();
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) => {
            assert_eq!((t.input, t.output), (5, 272), "{t:?}");
            assert!(t.residual_units.is_empty(), "{t:?}");
            assert!(t.refused_counts.is_empty(), "{t:?}");
        }
        other => panic!("gpt-image-1 bills its stated tokens, got {other:?}"),
    }
}

/// RED at cae831d: a `null` `usage` is present (`v.get("usage")` is `Some(Null)`), so
/// `read_image_usage` returns `ImageTokens { Some(0), Some(0) }` and `cost_basis` is `None`
/// (`openai_chat/handler.rs:1179-1186`): a zero `Billing::Tokens`, no image billed.
#[test]
fn dalle_answer_with_null_usage_bills_per_image() {
    let wire = br#"{"created":1,"data":[{"url":"https://x/a.png"}],"usage":null}"#;
    let resp = super::read_image_response(wire).unwrap();
    assert!(
        matches!(
            resp.billing(),
            Some(busbar_plugin_sdk::billing::Billing::Images { count: 1, .. })
        ),
        "{:?}",
        resp.billing()
    );
}

#[test]
fn image_response_without_usage_bills_per_image() {
    let wire = json!({
        "created": 1,
        "data": [{ "url": "https://x/1.png" }, { "url": "https://x/2.png" }],
    });
    let resp = super::read_image_response(&serde_json::to_vec(&wire).unwrap()).unwrap();
    match resp.billing() {
        Some(busbar_plugin_sdk::billing::Billing::Images { count, .. }) => {
            assert_eq!(count, 2)
        }
        other => panic!("per-image response must bill Images, got {other:?}"),
    }
}

#[test]
fn speech_response_is_billed() {
    let resp = super::read_speech_response(b"\x00\x01audio-bytes").unwrap();
    assert!(
        resp.billing().is_some(),
        "TTS synthesis must be billed (non-None), got None"
    );
}

#[test]
fn image_response_round_trips_usage_and_omits_created_when_absent() {
    let wire = br#"{"data":[{"b64_json":"AAAA"}],
        "usage":{"total_tokens":30,"input_tokens":20,"output_tokens":10}}"#;
    let ir = super::super::super::leaf_codec::image_read_response("openai", wire).unwrap();
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::image_write_response("openai", &ir).bytes,
    )
    .unwrap();
    assert_eq!(
        back["usage"]["input_tokens"], 20,
        "usage must survive the writer: {back}"
    );
    assert_eq!(back["usage"]["output_tokens"], 10);
    assert_eq!(back["usage"]["total_tokens"], 30);
    assert!(
        back.get("created").is_none(),
        "created must be omitted when the upstream omitted it, not fabricated as 0: {back}"
    );
}

#[test]
fn image_request_round_trips_background_and_output_format() {
    let body = br#"{"model":"gpt-image-1","prompt":"a cat","background":"transparent",
        "output_format":"webp","output_compression":80,"moderation":"low"}"#;
    let ir =
        super::super::super::leaf_codec::image_read_request("openai", body, "application/json")
            .expect("valid image body");
    assert_eq!(ir.background.as_deref(), Some("transparent"));
    assert_eq!(ir.output_format.as_deref(), Some("webp"));
    assert_eq!(ir.output_compression, Some(80));
    assert_eq!(ir.moderation.as_deref(), Some("low"));
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::image_write_request("openai", &ir),
    )
    .unwrap();
    assert_eq!(back["background"], "transparent");
    assert_eq!(back["output_format"], "webp");
    assert_eq!(back["output_compression"], 80);
    assert_eq!(back["moderation"], "low");
}

#[test]
fn transcription_verbose_json_round_trips_segments_language_duration() {
    let wire = json!({
        "text": "Hello world",
        "language": "english",
        "duration": 8.47,
        "segments": [{
            "id": 0, "start": 0.0, "end": 3.3, "text": "Hello world",
            "avg_logprob": -0.2, "compression_ratio": 1.2, "no_speech_prob": 0.01
        }],
        "words": [{ "word": "Hello", "start": 0.0, "end": 0.5 }],
    });
    let ir = super::super::super::leaf_codec::transcription_read_response(
        "openai",
        &serde_json::to_vec(&wire).unwrap(),
    )
    .unwrap();
    assert_eq!(ir.detected_language.as_deref(), Some("english"));
    assert_eq!(ir.duration_seconds, Some(8.47));
    assert_eq!(ir.segments.len(), 1);
    assert_eq!(ir.segments[0].text, "Hello world");
    assert_eq!(ir.words.len(), 1);
    let back: Value = serde_json::from_slice(
        &super::super::super::leaf_codec::transcription_write_response("openai", &ir).bytes,
    )
    .unwrap();
    assert_eq!(back["language"], "english");
    assert_eq!(back["duration"], 8.47);
    assert_eq!(back["segments"][0]["text"], "Hello world");
    assert_eq!(back["segments"][0]["id"], 0);
    assert_eq!(back["words"][0]["word"], "Hello");
}

#[test]
fn transcription_temperature_round_trips_openai_multipart() {
    let ir = crate::codec::ir::audio::TranscriptionReq {
        model: "whisper-1".into(),
        temperature: Some(0.5),
        audio: Some(crate::codec::framework::MediaBlob {
            payload: crate::codec::framework::MediaPayload::Bytes(
                busbar_plugin_sdk::bounded::SlabBytes::from(&b"x"[..]),
            ),
            mime_type: "audio/mpeg".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
    let text = String::from_utf8_lossy(&out);
    assert!(
        text.contains("name=\"temperature\"\r\n\r\n0.5\r\n"),
        "temperature must be emitted as a multipart field: {text}"
    );
    let back = super::super::super::leaf_codec::transcription_read_request(
        "openai",
        &out,
        &format!("multipart/form-data; boundary={TRANSCRIPTION_BOUNDARY}"),
    )
    .expect("re-read");
    assert_eq!(back.temperature, Some(0.5));
}

#[test]
fn transcription_vtt_round_trips_text_plain_not_json_wrapped() {
    let wire = b"WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nHello there\n";
    let ir = super::super::super::leaf_codec::transcription_read_response("openai", wire).unwrap();
    let out = super::super::super::leaf_codec::transcription_write_response("openai", &ir);
    assert_eq!(
        out.content_type, "text/plain",
        "a plain-format transcription must carry text/plain, not application/json"
    );
    assert_eq!(
        out.bytes.as_ref(),
        wire.as_slice(),
        "the raw WEBVTT body must round-trip verbatim, not be JSON-wrapped"
    );
}

#[test]
fn embeddings_writer_round_trips_user() {
    let req = EmbeddingsReq {
        model: "text-embedding-3-small".into(),
        input: EmbInput::Text(vec!["hello".into()]),
        user: Some("abuse-tracker-42".into()),
        ..Default::default()
    };
    let wire = write_embeddings_request(&req);
    let v: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(
        v["user"],
        json!("abuse-tracker-42"),
        "user must be emitted on the embeddings wire: {v}"
    );
    let back = read_embeddings_request(&wire, "application/json").expect("re-read");
    assert_eq!(
        back.user.as_deref(),
        Some("abuse-tracker-42"),
        "user must round-trip through write->read"
    );
}

#[test]
fn embeddings_writer_omits_user_when_absent() {
    let req = EmbeddingsReq {
        model: "text-embedding-3-small".into(),
        input: EmbInput::Text(vec!["hello".into()]),
        ..Default::default()
    };
    let v: Value = serde_json::from_slice(&write_embeddings_request(&req)).unwrap();
    assert!(
        v.get("user").is_none(),
        "an unset user must not be fabricated on the wire: {v}"
    );
}

/// RULED 2A-sec 19:53 (4): a transcription written from another dialect has no caller filename
/// (the caller's own one is relayed unchanged on the same-dialect path), so the OpenAI writer
/// states a fixed name whose extension is the stated audio type's: OpenAI reads the upload's
/// format from the file's name.
#[test]
fn transcription_file_part_is_named_with_the_stated_types_extension() {
    for (mime, filename) in [
        ("audio/wav", "audio.wav"),
        ("audio/x-wav", "audio.wav"),
        ("audio/mpeg", "audio.mp3"),
        ("audio/flac", "audio.flac"),
        ("audio/ogg", "audio.ogg"),
        ("audio/webm", "audio.webm"),
        ("audio/mp4", "audio.mp4"),
        ("Audio/WAV; rate=8000", "audio.wav"),
    ] {
        let ir = crate::codec::ir::audio::TranscriptionReq {
            model: "whisper-1".into(),
            audio: Some(crate::codec::framework::MediaBlob {
                payload: crate::codec::framework::MediaPayload::Bytes(
                    busbar_plugin_sdk::bounded::SlabBytes::from(&b"x"[..]),
                ),
                mime_type: mime.into(),
                pcm: None,
            }),
            ..Default::default()
        };
        let out = super::super::super::leaf_codec::transcription_write_request("openai", &ir);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains(&format!(
                "Content-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n"
            )),
            "{mime}: {text}"
        );
    }
}
