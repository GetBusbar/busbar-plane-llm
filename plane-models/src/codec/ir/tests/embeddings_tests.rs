// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Tests for `crates/busbar/src/ir/embeddings.rs`.

use super::*;

#[test]
fn response_carries_multiple_typed_vectors_losslessly() {
    let mut item = EmbeddingItem {
        index: 0,
        ..Default::default()
    };
    item.vectors
        .insert(EncFmt::Float, VectorData::Float(vec![0.1, 0.2]));
    item.vectors
        .insert(EncFmt::Int8, VectorData::Int(vec![1, 2]));

    assert_eq!(item.vectors.len(), 2);
    assert!(matches!(item.vectors[&EncFmt::Int8], VectorData::Int(_)));
}

#[test]
fn target_native_embedding_roles_take_precedence() {
    let mut req = EmbeddingsReq {
        model: "embed-v4".into(),
        input_type: Some("search_document".into()),
        task_type: Some("RETRIEVAL_QUERY".into()),
        origin: EmbeddingsOrigin::Gemini {
            mixed_task_types: false,
            mixed_dimensions: false,
        },
        ..Default::default()
    };
    assert_eq!(req.cohere_input_type(), Some("search_document"));
    req.origin = EmbeddingsOrigin::Cohere {
        invalid_encoding: false,
    };
    assert_eq!(req.gemini_task_type(), Some("RETRIEVAL_QUERY"));
}

#[test]
fn billing_maps_token_usage_or_none() {
    let resp = EmbeddingsResp {
        usage: Some(TokenUsage {
            input: 11,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(matches!(resp.billing(), Some(Billing::Tokens(_))));
    assert!(EmbeddingsResp::default().billing().is_none());
}

use crate::sdk::ir::facts::IrFacts;

use crate::codec::test_host::screened;

#[test]
fn embeddings_projects_input_strings_and_title_as_screenable_text() {
    let req = EmbeddingsReq {
        model: "embed-v4".into(),
        input: EmbInput::Text(vec!["first input".into(), "second input".into()]),
        title: Some("doc title".into()),
        ..Default::default()
    };

    assert_eq!(
        screened(&req.content()),
        vec!["first input", "second input", "doc title"]
    );

    let shape = req.shape();
    assert_eq!(
        shape.text_chars,
        ("first input".len() + "second input".len() + "doc title".len())
    );
    assert_eq!(shape.system_chars, 0);
    assert!(!shape.has_tools);
    assert_eq!(shape.max_tokens, None);
}

#[test]
fn embeddings_title_is_screened_when_present() {
    let req = EmbeddingsReq {
        title: Some("SECRET-TITLE".into()),
        ..Default::default()
    };
    assert!(screened(&req.content()).iter().any(|t| t == "SECRET-TITLE"));
}
