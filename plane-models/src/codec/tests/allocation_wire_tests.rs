// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;
use crate::common::tree::{self, json};

#[test]
fn multipart_model_is_stamped_and_matches_the_bytes_path() {
    use crate::codec::framework::{MediaBlob, MediaPayload};
    let request = TranscriptionReq {
        model: "original".into(),
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(SlabBytes::from(&b"audio"[..])),
            mime_type: "audio/wav".into(),
            pcm: None,
        }),
        ..Default::default()
    };
    let mut value_handle = TranscriptionReqHandle(request.clone());
    let mut bytes_handle = TranscriptionReqHandle(request);
    let expected = bytes_handle.write_egress_request_bytes("openai", "routed");
    match value_handle.write_egress_request(crate::codec::test_host::HOST, "openai", "routed") {
        EgressWire::Bytes(actual) => assert_eq!(actual.as_ref(), expected.as_ref()),
        _ => panic!("expected multipart bytes"),
    }
}

#[test]
fn leaf_request_echo_reads_only_the_fields_it_needs_without_building_a_tree() {
    let raw =
        crate::codec::wire::document(br#"{"response_format":"te\u0078t","requests":[{},{}]}"#)
            .unwrap();
    let tree = std::sync::OnceLock::new();
    let doc = crate::codec::proto_codec::Doc::new(raw, &tree);
    ImageRespHandle(ImageResp::default()).apply_request_echo_doc("openai", doc);
    let mut transcription = TranscriptionRespHandle(TranscriptionResp::default());
    transcription.apply_request_echo_doc("openai", doc);
    assert_eq!(transcription.0.response_format.as_deref(), Some("text"));
    let mut embeddings = EmbeddingsRespHandle(EmbeddingsResp::default());
    embeddings.apply_request_echo_doc("gemini", doc);
    assert_eq!(embeddings.0.batch_count, Some(2));
    assert!(tree.get().is_none());
}

#[test]
fn json_string_serialization_preserves_unicode_and_escaping() {
    let value = json!({"text": "é\n\"\\😀".repeat(8192)});
    let string = crate::codec::json::legacy::to_string(&value).unwrap();
    assert_eq!(
        string.as_bytes(),
        crate::codec::json::legacy::to_vec(&value).unwrap()
    );
    assert_eq!(tree::read_str(&string), value);
}
