// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The exact bytes of the Cohere embed and rerank bodies this dialect writes (busbar-plane-llm#13, the
//! lane plan's rule 3: a byte test of today's output before the writer changes). The float vectors are
//! `f32`s written as `f32`s (the shortest text that reads back as the same `f32`), members in key order.

use super::handler::{
    write_embeddings_request, write_embeddings_response, write_rerank_request,
    write_rerank_response,
};
use crate::codec::ir::embeddings::{
    EmbInput, EmbeddingItem, EmbeddingsReq, EmbeddingsResp, EncFmt, VectorData,
};
use crate::codec::ir::rerank::{RerankReq, RerankResp, RerankResult};

#[test]
fn an_embed_response_writes_float_vectors_as_f32s_and_integer_vectors_as_integers() {
    let mut item = EmbeddingItem {
        index: 0,
        ..Default::default()
    };
    item.vectors.insert(
        EncFmt::Float,
        VectorData::Float(vec![0.1, 0.25, -1.5e-7, 3.4028235e38, 0.0, 1.0]),
    );
    item.vectors
        .insert(EncFmt::Int8, VectorData::Int(vec![-128, 0, 127]));
    let response = EmbeddingsResp {
        id: Some("e1".into()),
        embeddings: vec![item],
        ..Default::default()
    };
    let wire = write_embeddings_response(&response);
    assert_eq!(
        String::from_utf8(wire.bytes.to_vec()).unwrap(),
        r#"{"embeddings":{"float":[[0.1,0.25,-1.5e-7,3.4028235e+38,0.0,1.0]],"int8":[[-128,0,127]]},"id":"e1","response_type":"embeddings_by_type"}"#
    );
}

#[test]
fn an_embed_request_and_a_rerank_request_write_their_members_in_key_order() {
    let request = EmbeddingsReq {
        model: "embed-v4".into(),
        input: EmbInput::Text(vec!["a".into(), "b".into()]),
        input_type: Some("search_query".into()),
        dimensions: Some(256),
        truncate: Some("END".into()),
        encoding_formats: vec![EncFmt::Float, EncFmt::Base64],
        ..Default::default()
    };
    assert_eq!(
        String::from_utf8(write_embeddings_request(&request).to_vec()).unwrap(),
        r#"{"embedding_types":["float","base64"],"input_type":"search_query","model":"embed-v4","output_dimension":256,"texts":["a","b"],"truncate":"END"}"#
    );
    let rerank = RerankReq {
        model: "rerank-v3".into(),
        query: "q".into(),
        documents: vec!["d1".into(), "d2".into()],
        top_n: Some(1),
        max_tokens_per_doc: Some(512),
        return_documents: Some(true),
        ..Default::default()
    };
    assert_eq!(
        String::from_utf8(write_rerank_request(&rerank).to_vec()).unwrap(),
        r#"{"documents":["d1","d2"],"max_tokens_per_doc":512,"model":"rerank-v3","query":"q","return_documents":true,"top_n":1}"#
    );
}

#[test]
fn a_rerank_response_writes_its_results_in_key_order() {
    let response = RerankResp {
        id: Some("r1".into()),
        results: vec![RerankResult {
            index: 1,
            relevance_score: 0.5,
            document: Some("d2".into()),
        }],
        search_units: Some(1),
        ..Default::default()
    };
    assert_eq!(
        String::from_utf8(write_rerank_response(&response).bytes.to_vec()).unwrap(),
        r#"{"id":"r1","meta":{"billed_units":{"search_units":1}},"results":[{"document":{"text":"d2"},"index":1,"relevance_score":0.5}]}"#
    );
}

#[test]
fn reordered_dense_mixed_encoding_batch_preserves_exact_bytes_with_an_injected_id() {
    let mut second = EmbeddingItem {
        index: 1,
        ..Default::default()
    };
    second
        .vectors
        .insert(EncFmt::Float, VectorData::Float(vec![0.1, -1.5e-7]));
    second
        .vectors
        .insert(EncFmt::Base64, VectorData::Base64("AACAPw==".into()));
    second
        .vectors
        .insert(EncFmt::Int8, VectorData::Int(vec![-128, 127]));
    let mut first = EmbeddingItem {
        index: 0,
        ..Default::default()
    };
    first
        .vectors
        .insert(EncFmt::Float, VectorData::Float(vec![0.25, 0.0]));
    first
        .vectors
        .insert(EncFmt::Base64, VectorData::Base64("AAAAAA==".into()));
    first
        .vectors
        .insert(EncFmt::Int8, VectorData::Int(vec![0, 1]));
    let response = EmbeddingsResp {
        embeddings: vec![second, first],
        input_echo: Some(vec!["first".into(), "second".into()]),
        ..Default::default()
    };
    let wire = super::handler::write_embeddings_response_with_id(&response, Some("minted"));
    assert_eq!(
        std::str::from_utf8(&wire.bytes).unwrap(),
        r#"{"embeddings":{"base64":["AAAAAA==","AACAPw=="],"float":[[0.25,0.0],[0.1,-1.5e-7]],"int8":[[0,1],[-128,127]]},"id":"minted","response_type":"embeddings_by_type","texts":["first","second"]}"#
    );
    assert!(response.id.is_none());
    assert_eq!(
        response.embeddings[0].index, 1,
        "serialization must not reorder the borrowed IR"
    );
    let mut response = response;
    response.id = Some("native".into());
    assert_eq!(
        super::handler::write_embeddings_response_with_id(&response, Some("ignored")).bytes,
        write_embeddings_response(&response).bytes
    );
}

#[test]
fn embedding_leaf_mints_only_a_missing_cohere_id_and_preserves_entropy_fallback() {
    use crate::codec::cells::{CodecHost, TranslatedResponse};
    use crate::codec::leaf_handles::EmbeddingsRespHandle;
    use crate::sdk::ir::handle::IrHandle;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Host {
        available: bool,
        draws: AtomicUsize,
    }
    impl CodecHost for Host {
        fn fill_entropy(&self, out: &mut [u8]) -> bool {
            self.draws.fetch_add(1, Ordering::Relaxed);
            out.fill(42);
            self.available
        }
        fn wall_clock_now(&self) -> Option<u64> {
            None
        }
    }
    let mut item = EmbeddingItem {
        index: 0,
        ..Default::default()
    };
    item.vectors
        .insert(EncFmt::Float, VectorData::Float(vec![0.1, 0.25]));
    let handle = EmbeddingsRespHandle(EmbeddingsResp {
        embeddings: vec![item],
        ..Default::default()
    });
    for available in [false, true] {
        let host = Host {
            available,
            draws: AtomicUsize::new(0),
        };
        let TranslatedResponse::Typed(wire) =
            handle.write_ingress_response_bytes(&host, "cohere", true)
        else {
            panic!("typed embedding response")
        };
        assert_eq!(host.draws.load(Ordering::Relaxed), 1);
        let body: serde_json::Value = serde_json::from_slice(&wire.bytes).unwrap();
        assert_eq!(body.get("id").is_some(), available);
        assert!(std::str::from_utf8(&wire.bytes)
            .unwrap()
            .contains("[0.1,0.25]"));
        if !available {
            assert_eq!(wire.bytes, write_embeddings_response(&handle.0).bytes);
        }
        assert!(handle.0.id.is_none());
    }
    let host = Host {
        available: true,
        draws: AtomicUsize::new(0),
    };
    handle.write_ingress_response_bytes(&host, "openai", true);
    assert_eq!(
        host.draws.load(Ordering::Relaxed),
        0,
        "other protocols keep their normal dispatch"
    );
    let mut handle = handle;
    handle.0.id = Some("native".into());
    handle.write_ingress_response_bytes(&host, "cohere", true);
    assert_eq!(
        host.draws.load(Ordering::Relaxed),
        0,
        "native identity must not draw entropy"
    );
}
