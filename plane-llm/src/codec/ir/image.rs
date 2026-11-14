// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Image-generation IR, cross-protocol across OpenAI, Gemini, Bedrock. One operation with an `op`

use crate::codec::framework::ImageOutput;
use busbar_contract::billing::{Billing, TokenUsage};
use busbar_contract::ir::SourceScopedExtra;

/// Which image operation. Support is non-uniform per model → unsupported `(op, model)` = 404.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageOp {
    #[default]
    Generate,
    /// No egress writer emits anything but `/v1/images/generations`, so nothing constructs this yet; kept so the IR can express an edit.
    #[allow(dead_code)]
    Edit,
    /// Nothing constructs this in production yet; kept for the same reason as `Edit`.
    #[cfg_attr(not(test), allow(dead_code))]
    Variation,
}

/// Explicit pixel geometry (OpenAI string `"1024x1024"`/`"auto"`, Titan/SDXL width/height ints).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSize {
    Wh { width: u32, height: u32 },
    Auto,
}

/// Image request IR — superset of common cross-provider fields; exotic knobs ride `extra`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImageReq {
    pub op: ImageOp,
    pub model: String,
    pub prompt: Option<String>,
    pub negative_prompt: Option<String>,
    pub n: Option<u32>,

    pub size: Option<ImageSize>,
    pub aspect_ratio: Option<String>,
    pub image_size_tier: Option<String>,

    pub quality: Option<String>,
    pub style: Option<String>,
    pub response_format: Option<String>,
    pub output_format: Option<String>,
    pub output_compression: Option<u8>,

    pub seed: Option<u64>,
    pub guidance_scale: Option<f32>,
    pub steps: Option<u32>,
    pub background: Option<String>,

    pub input_images: Vec<String>,
    pub mask: Option<String>,
    pub mask_prompt: Option<String>,
    pub strength: Option<f32>,

    pub person_generation: Option<String>,
    pub moderation: Option<String>,
    pub add_watermark: Option<bool>,
    pub output_uri: Option<String>,
    pub user: Option<String>,
    /// SDXL weighted prompts; if non-empty, overrides `prompt`.
    pub weighted_prompts: Vec<(String, f32)>,
    pub extra: SourceScopedExtra,
}

/// The image family's walk, this IR's answer to [`busbar_contract::ir::facts::IrFacts`]. A struct has
/// no field exhaustiveness check, so every caller-text field is enumerated by hand and the
/// `image_projection_covers_every_text_field` test fails if a new `String` field lacks a projection
/// decision.
impl busbar_contract::ir::facts::IrFacts for ImageReq {
    fn verb(&self) -> busbar_contract::operation::OpVerb {
        busbar_contract::operation::OpVerb::IMAGE
    }

    fn wants_stream(&self) -> bool {
        false
    }

    fn end_user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    fn shape(&self) -> busbar_contract::ir::facts::Shape {
        super::one_turn_shape(self)
    }

    fn content(&self) -> Vec<busbar_contract::ir::facts::ContentItem<'_>> {
        use busbar_contract::ir::facts::{ContentItem, Slot, OPAQUE_CONTENT_MARKER};
        use std::borrow::Cow;
        let mut out = Vec::new();
        if let Some(p) = &self.prompt {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(p.as_str()),
            });
        }
        if let Some(p) = &self.negative_prompt {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(p.as_str()),
            });
        }
        if let Some(p) = &self.mask_prompt {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(p.as_str()),
            });
        }
        for (p, _weight) in &self.weighted_prompts {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(p.as_str()),
            });
        }
        for _ in &self.input_images {
            out.push(ContentItem::Opaque {
                author: "user",
                slot: Slot::Turn(0),
                label: "image",
                marker: OPAQUE_CONTENT_MARKER,
            });
        }
        if self.mask.is_some() {
            out.push(ContentItem::Opaque {
                author: "user",
                slot: Slot::Turn(0),
                label: "mask",
                marker: OPAQUE_CONTENT_MARKER,
            });
        }
        out
    }
}

/// For per-image providers that return no usage object: what the gateway billed, from request params
/// (priced by 1.3). Complements `usage` (token-metered models).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CostBasis {
    pub count: u32,
    pub size: Option<String>,
    pub quality: Option<String>,
}

/// Image response IR.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ImageResp {
    pub created: Option<u64>,
    pub images: Vec<ImageOutput>,
    /// The token counts a token-priced image model reported (gpt-image-1 `usage`), billed as
    /// `input` / `output` tokens; a present unreadable count is refused (`refused_counts`), never
    /// read as 0. `None` for a per-image answer, whose charge is [`Self::cost_basis`].
    pub usage: Option<TokenUsage>,
    pub cost_basis: Option<CostBasis>,
    pub warnings: Vec<String>,
    pub extra: SourceScopedExtra,
}

impl ImageResp {
    /// Billing projection. An answer reporting token usage (gpt-image-1) is billed as `input` /
    /// `output` tokens, refusing a present unreadable count; otherwise the image count is billed
    /// per image. The reader decides the basis: it sets `cost_basis` only when `usage` is `None`,
    /// so an image is never billed both ways.
    pub fn billing(&self) -> Option<Billing> {
        match &self.usage {
            Some(u) => Some(Billing::Tokens(u.clone())),
            None => self.cost_basis.as_ref().map(|cb| Billing::Images {
                count: cb.count,
                size: cb.size.clone(),
                quality: cb.quality.clone(),
            }),
        }
    }
}

#[cfg(test)]
#[path = "tests/image_tests.rs"]
mod tests;
