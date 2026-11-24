// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Embeddings IR, cross-protocol across OpenAI, Cohere, Gemini, Bedrock (not Anthropic: no embeddings
//! API).

use crate::sdk::ir::SourceScopedExtra;
use busbar_contract::billing::{Billing, TokenUsage};
use std::collections::BTreeMap;

/// Output vector encoding. Also the KEY into [`EmbeddingItem::vectors`], so multi-encoding responses
/// are lossless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EncFmt {
    Float,
    Base64,
    Int8,
    Uint8,
    Binary,
    Ubinary,
}

/// One vector's data in a given encoding.
#[derive(Debug, Clone, PartialEq)]
pub enum VectorData {
    Float(Vec<f32>),
    Int(Vec<i32>),
    Base64(String),
}

/// The input to embed: text only. Readers refuse token-array and image input, so the IR carries
/// no such variant; anything exotic (Cohere v2 `inputs` mixed content) rides `extra`.
#[derive(Debug, Clone, PartialEq)]
pub enum EmbInput {
    Text(Vec<String>),
}

impl Default for EmbInput {
    fn default() -> Self {
        EmbInput::Text(Vec::new())
    }
}

/// Ingress information needed to check whether an embeddings request can cross a dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmbeddingsOrigin {
    #[default]
    Other,
    Gemini {
        mixed_task_types: bool,
    },
    Cohere {
        invalid_encoding: bool,
    },
}

const GEMINI_COHERE_ROLES: &[(&str, &str)] = &[
    ("RETRIEVAL_QUERY", "search_query"),
    ("RETRIEVAL_DOCUMENT", "search_document"),
    ("CLASSIFICATION", "classification"),
    ("CLUSTERING", "clustering"),
];

/// Embeddings request IR — the superset over all four providers.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmbeddingsReq {
    pub model: String,
    pub input: EmbInput,
    pub input_type: Option<String>,
    pub task_type: Option<String>,
    pub origin: EmbeddingsOrigin,
    pub title: Option<String>,
    pub dimensions: Option<u32>,
    pub encoding_formats: Vec<EncFmt>,
    pub truncate: Option<String>,
    pub max_tokens: Option<u32>,
    pub normalize: Option<bool>,
    pub user: Option<String>,
    pub priority: Option<i32>,
    pub extra: SourceScopedExtra,
}

impl EmbeddingsReq {
    pub(crate) fn cohere_input_type(&self) -> Option<&str> {
        self.input_type.as_deref().or_else(|| {
            if !matches!(self.origin, EmbeddingsOrigin::Gemini { .. }) {
                return None;
            }
            let role = self.task_type.as_deref()?;
            GEMINI_COHERE_ROLES
                .iter()
                .find_map(|&(gemini, cohere)| (gemini == role).then_some(cohere))
        })
    }

    pub(crate) fn gemini_task_type(&self) -> Option<&str> {
        self.task_type.as_deref().or_else(|| {
            if !matches!(self.origin, EmbeddingsOrigin::Cohere { .. }) {
                return None;
            }
            let role = self.input_type.as_deref()?;
            GEMINI_COHERE_ROLES
                .iter()
                .find_map(|&(gemini, cohere)| (cohere == role).then_some(gemini))
        })
    }
}

/// The embeddings family's walk, this IR's answer to [`crate::sdk::ir::facts::IrFacts`], the
/// family-blind seam the shared pipeline (hook/gate/tap) reads a request through.
impl crate::sdk::ir::facts::IrFacts for EmbeddingsReq {
    fn end_user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    fn shape(&self) -> crate::sdk::ir::facts::Shape {
        super::one_turn_shape(self)
    }

    fn content(&self) -> Vec<crate::sdk::ir::facts::ContentItem<'_>> {
        use crate::sdk::ir::facts::{ContentItem, Slot};
        use std::borrow::Cow;
        let mut out = Vec::new();
        let EmbInput::Text(strings) = &self.input;
        for s in strings {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(s.as_str()),
            });
        }

        if let Some(title) = &self.title {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(title.as_str()),
            });
        }
        out
    }
}

/// One embedding, positionally aligned to the request input at `index`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmbeddingItem {
    pub index: usize,
    /// Keyed by encoding — the losslessness crux (multi-encoding responses keep every vector).
    pub vectors: BTreeMap<EncFmt, VectorData>,
    pub shape: Option<Vec<u32>>,
}

/// Embeddings response IR.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmbeddingsResp {
    pub id: Option<String>,
    pub model: Option<String>,
    pub object_kind: Option<String>,
    pub embeddings: Vec<EmbeddingItem>,
    pub input_echo: Option<Vec<String>>,
    /// Original Gemini `:batchEmbedContents` request count. The response must contain one
    /// embedding per request, in request order.
    pub gemini_batch_count: Option<usize>,
    pub usage: Option<TokenUsage>,
    /// The source's stated token total, independent of its itemized prompt.
    pub stated_token_total: crate::codec::ir::StatedTokenTotal,
    /// Whether the reported prompt count was unreadable. None means only billing was supplied.
    pub prompt_count_refused: Option<bool>,
    pub extra: SourceScopedExtra,
}

impl EmbeddingsResp {
    /// Billing projection: embeddings are token-metered (input tokens; Bedrock returns none → `None`).
    pub fn billing(&self) -> Option<Billing> {
        self.usage.clone().map(Billing::Tokens)
    }
}

#[cfg(test)]
#[path = "tests/embeddings_tests.rs"]
mod tests;
