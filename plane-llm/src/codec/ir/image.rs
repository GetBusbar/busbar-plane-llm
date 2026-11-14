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
    #[expect(
        dead_code,
        reason = "the IR can express an edit before any writer emits one"
    )]
    Edit,
    /// Nothing constructs this in production yet; kept for the same reason as `Edit`.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the IR can express a variation before any writer emits one"
        )
    )]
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
    pub usage: Option<ImageTokens>,
    pub cost_basis: Option<CostBasis>,
    pub warnings: Vec<String>,
    pub extra: SourceScopedExtra,
}

/// The token counts an image answer reported (gpt-image-1 `usage`, a Gemini image model's
/// `usageMetadata`), recorded and never billed (see [`ImageResp::billing`]). `None` is unknown: a
/// count this build cannot read is left out of the record, never written as 0, and never refuses the
/// answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageTokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
}

/// The residual key an image answer's reported INPUT token count is recorded under.
pub const IMAGE_INPUT_TOKENS_RESIDUAL: &str = "image.input_tokens";
/// The residual key an image answer's reported OUTPUT token count is recorded under.
pub const IMAGE_OUTPUT_TOKENS_RESIDUAL: &str = "image.output_tokens";

impl ImageResp {
    /// Billing projection. An answer reporting token usage (gpt-image-1, a Gemini image model) bills
    /// no token: its counts are recorded on [`TokenUsage::residual_units`] (the settle's one
    /// `usage.residual` audit row), never on the four billed tiers.
    pub fn billing(&self) -> Option<Billing> {
        if let Some(u) = &self.usage {
            let mut residual_units = std::collections::BTreeMap::new();
            for (class, n) in [
                (IMAGE_INPUT_TOKENS_RESIDUAL, u.input),
                (IMAGE_OUTPUT_TOKENS_RESIDUAL, u.output),
            ] {
                if let Some(n) = n.filter(|n| *n != 0) {
                    residual_units.insert(class.to_string(), n);
                }
            }
            Some(Billing::Tokens(TokenUsage {
                residual_units,
                ..Default::default()
            }))
        } else {
            self.cost_basis.as_ref().map(|cb| Billing::Images {
                count: cb.count,
                size: cb.size.clone(),
                quality: cb.quality.clone(),
            })
        }
    }
}

#[cfg(test)]
#[path = "tests/image_tests.rs"]
mod tests;
