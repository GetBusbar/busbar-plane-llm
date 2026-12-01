// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Titan/Bedrock InvokeModel writers preserve the v1.5.5 wire members:
//!   * embeddings: `inputText` and `dimensions` (v1.5.5 `handlers/bedrock.rs:196-228`);
//!   * image: `taskType`, `textToImageParams.text`, `imageGenerationConfig.numberOfImages`
//!     (v1.5.5 `handlers/bedrock.rs:121-131`);
//!   * rerank: `query`, `documents`, `api_version`, `top_n` (v1.5.5 `handlers/bedrock.rs:311-324`),
//!     and the answer `results[].{index,relevance_score}` plus `id` (`:334-348`).
//!
//! Every other member the IR carries (`normalize`, a negative prompt, a seed, a guidance scale, a
//! size, a quality tier, `return_documents`, a ranked `document`) is dropped with a warn. Carrying
//! them put new bytes on the far end's wire: an OpenAI `quality: "hd"` is off Titan's vocabulary
//! (`standard|premium`), so a request 1.5.5 served could come back a 400. The readers still read
//! them, so nothing a caller sends is refused.

use super::*;
use crate::codec_diagnostics::{diagnostic_texts, warnings, DiagnosticEvents};
use serde_json::Value;

/// Run `write` under a warn capture: the wire it wrote, parsed, and the capture.
fn written(write: impl FnOnce() -> Vec<u8>) -> (Value, DiagnosticEvents) {
    let (cap, cap_subscriber) = warnings();
    let bytes = tracing::dispatcher::with_default(&cap_subscriber, write);
    (serde_json::from_slice(&bytes).unwrap(), cap)
}

#[test]
fn titan_embeddings_writer_drops_normalize_as_1_5_5_did() {
    let req = EmbeddingsReq {
        input: EmbInput::Text(vec!["hello".to_string()]),
        dimensions: Some(256),
        normalize: Some(false),
        ..Default::default()
    };
    let (v, cap) = written(|| write_embeddings_request(&req).to_vec());
    assert_eq!(
        v,
        serde_json::json!({"inputText": "hello", "dimensions": 256}),
        "exactly v1.5.5's members: {v}"
    );
    assert!(
        diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("dropping `normalize`")),
        "the drop is warned: {:?}",
        diagnostic_texts(&cap)
    );
}

#[test]
fn titan_embeddings_writer_omits_normalize_when_absent() {
    let req = EmbeddingsReq {
        input: EmbInput::Text(vec!["hello".to_string()]),
        ..Default::default()
    };
    let (v, cap) = written(|| write_embeddings_request(&req).to_vec());
    assert!(
        v.get("normalize").is_none(),
        "an unset normalize must not be fabricated on the wire: {v}"
    );
    assert!(
        !diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("dropping")),
        "nothing dropped, nothing warned: {:?}",
        diagnostic_texts(&cap)
    );
}

#[test]
fn titan_image_writer_sends_only_the_1_5_5_members() {
    let req = crate::codec::ir::image::ImageReq {
        prompt: Some("a red bus".to_string()),
        negative_prompt: Some("blurry".to_string()),
        n: Some(2),
        seed: Some(1234),
        guidance_scale: Some(7.5),
        size: Some(crate::codec::ir::image::ImageSize::Wh {
            width: 1024,
            height: 1024,
        }),
        quality: Some("hd".to_string()),
        ..Default::default()
    };
    let (v, cap) = written(|| write_image_request(&req).to_vec());
    assert_eq!(
        v,
        serde_json::json!({
            "taskType": "TEXT_IMAGE",
            "textToImageParams": {"text": "a red bus"},
            "imageGenerationConfig": {"numberOfImages": 2}
        }),
        "exactly v1.5.5's members: {v}"
    );
    for name in [
        "negative_prompt",
        "seed",
        "guidance_scale",
        "size",
        "quality",
    ] {
        assert!(
            diagnostic_texts(&cap)
                .iter()
                .any(|event| event.contains(&format!("dropping `{name}`"))),
            "the `{name}` drop is warned: {:?}",
            diagnostic_texts(&cap)
        );
    }
}

#[test]
fn titan_image_writer_omits_unset_optional_params() {
    let req = crate::codec::ir::image::ImageReq {
        prompt: Some("a red bus".to_string()),
        ..Default::default()
    };
    let (v, cap) = written(|| write_image_request(&req).to_vec());
    assert!(v["textToImageParams"].get("negativeText").is_none(), "{v}");
    assert!(v["imageGenerationConfig"].get("seed").is_none(), "{v}");
    assert!(v["imageGenerationConfig"].get("cfgScale").is_none(), "{v}");
    assert!(
        !diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("dropping")),
        "nothing dropped, nothing warned: {:?}",
        diagnostic_texts(&cap)
    );
}

#[test]
fn bedrock_rerank_writer_drops_return_documents_as_1_5_5_did() {
    let req = crate::codec::ir::rerank::RerankReq {
        model: String::new(),
        query: "q".into(),
        documents: vec!["a".into(), "b".into()],
        top_n: Some(1),
        return_documents: Some(true),
        ..Default::default()
    };
    let (v, cap) = written(|| write_rerank_request(&req).to_vec());
    assert_eq!(
        v,
        serde_json::json!({"query": "q", "documents": ["a", "b"], "api_version": 2, "top_n": 1}),
        "exactly v1.5.5's members: {v}"
    );
    assert!(
        diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("dropping `return_documents`")),
        "the drop is warned: {:?}",
        diagnostic_texts(&cap)
    );

    let body = br#"{"query":"q","documents":["a"],"return_documents":true}"#;
    let back = read_rerank_request(body, "application/json").expect("read");
    assert_eq!(back.return_documents, Some(true));
}

#[test]
fn bedrock_rerank_answer_echoes_no_document_as_1_5_5_did() {
    let resp = crate::codec::ir::rerank::RerankResp {
        id: Some("r1".into()),
        results: vec![crate::codec::ir::rerank::RerankResult {
            index: 1,
            relevance_score: 0.5,
            document: Some("b".into()),
        }],
        ..Default::default()
    };
    let (v, cap) = written(|| write_rerank_response(&resp).bytes.to_vec());
    assert_eq!(
        v,
        serde_json::json!({"results": [{"index": 1, "relevance_score": 0.5}], "id": "r1"}),
        "exactly v1.5.5's members: {v}"
    );
    assert!(
        diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("dropping `document`")),
        "the drop is warned: {:?}",
        diagnostic_texts(&cap)
    );
}

#[test]
fn bedrock_image_oversize_geometry_does_not_wrap() {
    let body = serde_json::json!({
        "textToImageParams": { "text": "a bus" },
        "imageGenerationConfig": { "width": 4294967297u64, "height": 512 },
    });
    let ir =
        read_image_request(&serde_json::to_vec(&body).unwrap(), "application/json").expect("read");
    assert_eq!(
        ir.size, None,
        "an out-of-u32-range width must drop the geometry, not wrap to 1px: {:?}",
        ir.size
    );

    let body_ok = serde_json::json!({
        "textToImageParams": { "text": "a bus" },
        "imageGenerationConfig": { "width": 1024, "height": 768 },
    });
    let ir_ok = read_image_request(&serde_json::to_vec(&body_ok).unwrap(), "application/json")
        .expect("read");
    assert_eq!(
        ir_ok.size,
        Some(crate::codec::ir::image::ImageSize::Wh {
            width: 1024,
            height: 768
        }),
        "in-range geometry must parse unchanged"
    );
}

/// The InvokeModel writers serialize borrowed IR straight to bytes; each body is byte-for-byte the
/// one the sorted-map JSON tree they replace wrote (member order, number spelling, null usage).
#[test]
fn invoke_writers_write_the_tree_bytes() {
    let tree = |v: Value| serde_json::to_vec(&v).unwrap();

    let image = crate::codec::ir::image::ImageReq {
        prompt: Some("a \"bus\"".into()),
        n: Some(3),
        ..Default::default()
    };
    assert_eq!(
        write_image_request(&image).to_vec(),
        tree(serde_json::json!({
            "taskType": "TEXT_IMAGE",
            "textToImageParams": { "text": "a \"bus\"" },
            "imageGenerationConfig": { "numberOfImages": 3 },
        }))
    );
    let bare = crate::codec::ir::image::ImageReq::default();
    assert_eq!(
        write_image_request(&bare).to_vec(),
        tree(serde_json::json!({
            "taskType": "TEXT_IMAGE",
            "textToImageParams": { "text": "" },
            "imageGenerationConfig": { "numberOfImages": 1 },
        }))
    );

    let images = crate::codec::ir::image::ImageResp {
        images: vec![
            crate::codec::framework::ImageOutput {
                b64: Some("QUJD".into()),
                ..Default::default()
            },
            crate::codec::framework::ImageOutput {
                url: Some("https://x".into()),
                ..Default::default()
            },
            crate::codec::framework::ImageOutput {
                b64: Some("REVG".into()),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert_eq!(
        write_image_response(&images).bytes.to_vec(),
        tree(serde_json::json!({ "images": ["QUJD", "REVG"] }))
    );

    for dimensions in [None, Some(256)] {
        let req = EmbeddingsReq {
            input: EmbInput::Text(vec!["héllo".to_string(), "b".to_string()]),
            dimensions,
            ..Default::default()
        };
        let mut want = serde_json::json!({ "inputText": "héllo" });
        if let Some(d) = dimensions {
            want["dimensions"] = serde_json::json!(d);
        }
        assert_eq!(write_embeddings_request(&req).to_vec(), tree(want));
    }

    let floats = vec![0.1f32, -1.5, 3.0e-8, f32::MAX, f32::NAN, 0.0];
    let mut item = EmbeddingItem::default();
    item.vectors
        .insert(EncFmt::Float, VectorData::Float(floats.clone()));
    let usages = [
        None,
        Some(busbar_plugin_sdk::billing::TokenUsage {
            input: 7,
            ..Default::default()
        }),
        Some(busbar_plugin_sdk::billing::TokenUsage {
            exact_counts: Some(Default::default()),
            refused_counts: vec!["input".into()],
            ..Default::default()
        }),
    ];
    for usage in usages {
        let resp = EmbeddingsResp {
            embeddings: vec![item.clone()],
            usage: usage.clone(),
            ..Default::default()
        };
        let mut want = serde_json::json!({ "embedding": floats });
        if let Some(u) = &usage {
            want["inputTextTokenCount"] =
                crate::codec::usage_count::wire_token_count(u, "input", u.input);
        }
        assert_eq!(write_embeddings_response(&resp).bytes.to_vec(), tree(want));
    }
    assert_eq!(
        write_embeddings_response(&EmbeddingsResp::default())
            .bytes
            .to_vec(),
        tree(serde_json::json!({ "embedding": Vec::<f32>::new() }))
    );

    for top_n in [None, Some(2)] {
        let req = crate::codec::ir::rerank::RerankReq {
            query: "q".into(),
            documents: vec!["a".into(), "b\n".into()],
            top_n,
            ..Default::default()
        };
        let mut want = serde_json::json!({
            "query": "q",
            "documents": ["a", "b\n"],
            "api_version": 2,
        });
        if let Some(n) = top_n {
            want["top_n"] = serde_json::json!(n);
        }
        assert_eq!(write_rerank_request(&req).to_vec(), tree(want));
    }

    for id in [None, Some("r1")] {
        let resp = crate::codec::ir::rerank::RerankResp {
            id: id.map(Into::into),
            results: vec![
                crate::codec::ir::rerank::RerankResult {
                    index: 1,
                    relevance_score: 0.123456789012345,
                    document: None,
                },
                crate::codec::ir::rerank::RerankResult {
                    index: 0,
                    relevance_score: f64::INFINITY,
                    document: None,
                },
            ],
            ..Default::default()
        };
        let mut want = serde_json::json!({
            "results": [
                {"index": 1, "relevance_score": 0.123456789012345},
                {"index": 0, "relevance_score": f64::INFINITY},
            ],
        });
        if let Some(id) = id {
            want["id"] = serde_json::json!(id);
        }
        assert_eq!(write_rerank_response(&resp).bytes.to_vec(), tree(want));
    }
}
