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
