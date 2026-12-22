// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Audio IRs, two opposite operations in one module:

use crate::codec::framework::MediaBlob;
use crate::codec::ir::StatedTokenTotal;
use crate::sdk::ir::SourceScopedExtra;
use busbar_plugin_sdk::billing::{Billing, TokenUsage};

/// A word with start/end offsets (seconds).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Word {
    pub word: String,
    pub start: f64,
    pub end: f64,
}

/// A transcription segment (verbose_json / diarized).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Segment {
    pub id: i64,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub avg_logprob: Option<f64>,
    pub no_speech_prob: Option<f64>,
    pub compression_ratio: Option<f64>,
    pub speaker: Option<String>,
}

/// Transcription request IR. `audio` is `Option` only so `Default` derives; a real request always
/// carries it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TranscriptionReq {
    pub audio: Option<MediaBlob>,
    pub model: String,
    pub source_language: Option<String>,
    /// `None` = transcribe; `Some("en")` (or other) = TRANSLATE — folds `/audio/translations` in.
    pub target_language: Option<String>,
    pub prompt: Option<String>,
    pub response_format: Option<String>,
    pub temperature: Option<f32>,
    pub extra: SourceScopedExtra,
}

/// The transcription family's walk, this IR's answer to [`crate::sdk::ir::facts::IrFacts`]. The
/// audio blob is binary and unscreenable: one [`crate::sdk::ir::facts::ContentItem::Opaque`]
/// (present, never silently empty).
impl crate::sdk::ir::facts::IrFacts for TranscriptionReq {
    fn end_user(&self) -> Option<&str> {
        None
    }

    fn shape(&self) -> crate::sdk::ir::facts::Shape {
        super::one_turn_shape(self)
    }

    fn content(&self) -> Vec<crate::sdk::ir::facts::ContentItem<'_>> {
        use crate::sdk::ir::facts::{ContentItem, Slot, OPAQUE_CONTENT_MARKER};
        use std::borrow::Cow;
        let mut out = Vec::new();
        if self.audio.is_some() {
            out.push(ContentItem::Opaque {
                author: "user",
                slot: Slot::Turn(0),
                label: "audio",
                marker: OPAQUE_CONTENT_MARKER,
            });
        }
        if let Some(prompt) = &self.prompt {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(prompt.as_str()),
            });
        }
        out
    }
}

/// Transcription response IR.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TranscriptionResp {
    pub text: String,
    pub detected_language: Option<String>,
    pub duration_seconds: Option<f64>,
    pub segments: Vec<Segment>,
    pub words: Vec<Word>,
    /// The response format the body was delivered in, so a writer reproduces the wire shape the caller
    /// asked for. OpenAI serves `text`/`srt`/`vtt` as a raw `text/plain` body, so a reader that parsed
    /// a non-JSON body records it here and the writer re-emits `text/plain` instead of JSON-wrapping.
    /// `None`/`json`/`verbose_json` mean the JSON envelope.
    pub response_format: Option<String>,
    /// `Duration{seconds}` (whisper-1) | `Tokens` (gpt-4o-transcribe) — model-dependent.
    pub usage: Option<Billing>,
    /// Whether a prompt constituent was refused. None means the producer supplied only billing.
    pub prompt_counts_refused: Option<bool>,
    /// The source's stated token total, kept independently of the billed itemized counts.
    pub stated_token_total: StatedTokenTotal,
    pub extra: SourceScopedExtra,
}

impl TranscriptionResp {
    pub fn billing(&self) -> Option<Billing> {
        self.usage.clone()
    }

    /// The prompt a Gemini caller reads (`promptTokenCount`): input plus the cache classes. Gemini
    /// states the tool-use term in its own field, never inside the prompt.
    pub(crate) fn wire_input_tokens(&self, tokens: &TokenUsage) -> crate::codec::wire::NumOut {
        self.wire_prompt(tokens, &["input", "cache_read", "cache_write"], 0)
    }

    /// The `input_tokens` an OpenAI caller reads. OpenAI has no field for a far end's tool-use
    /// prompt term, so it rides inside the caller's input (OPENAI_PROMPT_TOKEN_CLASSES), and
    /// input + output == total for the caller. Caller-visible only: the ledger keeps the class.
    pub(crate) fn wire_openai_input_tokens(
        &self,
        tokens: &TokenUsage,
    ) -> crate::codec::wire::NumOut {
        let tool_use = tokens
            .open_units
            .get(crate::codec::ir::open_class::TOOL_USE_PROMPT_TOKENS_CLASS)
            .copied()
            .unwrap_or(0);
        self.wire_prompt(
            tokens,
            crate::codec::ir::OPENAI_PROMPT_TOKEN_CLASSES,
            tool_use,
        )
    }

    fn wire_prompt(
        &self,
        tokens: &TokenUsage,
        classes: &[&str],
        extra: u64,
    ) -> crate::codec::wire::NumOut {
        if self
            .prompt_counts_refused
            .unwrap_or(!tokens.refused_counts.is_empty())
        {
            return crate::codec::wire::NumOut::Null;
        }
        crate::codec::usage_count::wire_known_token_sum_out(
            tokens,
            classes,
            tokens
                .input
                .saturating_add(tokens.cache_read.unwrap_or(0))
                .saturating_add(tokens.cache_creation.unwrap_or(0))
                .saturating_add(extra),
        )
    }

    pub(crate) fn wire_total_tokens(&self, tokens: &TokenUsage) -> crate::codec::wire::NumOut {
        self.stated_token_total.wire_total_out(tokens)
    }
}

/// Speech request IR.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpeechReq {
    pub input: String,
    pub model: String,
    /// The provider's speaker id: OpenAI's `voice` member, Gemini's `prebuiltVoiceConfig.voiceName`.
    pub timbre: String,
    /// The audio format asked for: a constant a reader names (Gemini's `pcm`) is borrowed, never copied.
    pub response_format: Option<std::borrow::Cow<'static, str>>,
    pub speed: Option<f32>,
    pub instructions: Option<String>,
    pub speakers: Vec<(String, String)>,
    pub extra: SourceScopedExtra,
}

impl SpeechReq {
    /// The TTS request-seam meter. TTS bills by input size (tts-1/-hd: characters), knowable only here:
    pub fn billing(&self) -> Option<Billing> {
        Some(Billing::Characters {
            count: self.input.chars().count() as u64,
        })
    }
}

/// The speech family's walk, this IR's answer to [`crate::sdk::ir::facts::IrFacts`]. Every caller
/// free-text field is a [`crate::sdk::ir::facts::ContentItem::Text`]: the `input`, the
/// `instructions` style prompt (folded into the spoken-input prompt on Gemini), and each multi-speaker name.
impl crate::sdk::ir::facts::IrFacts for SpeechReq {
    fn end_user(&self) -> Option<&str> {
        None
    }

    fn shape(&self) -> crate::sdk::ir::facts::Shape {
        super::one_turn_shape(self)
    }

    fn content(&self) -> Vec<crate::sdk::ir::facts::ContentItem<'_>> {
        use crate::sdk::ir::facts::{ContentItem, Slot};
        use std::borrow::Cow;
        let mut out = Vec::new();
        out.push(ContentItem::Text {
            author: "user",
            slot: Slot::Turn(0),
            text: Cow::Borrowed(self.input.as_str()),
        });
        if let Some(instructions) = &self.instructions {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(instructions.as_str()),
            });
        }
        for (name, _timbre) in &self.speakers {
            out.push(ContentItem::Text {
                author: "user",
                slot: Slot::Turn(0),
                text: Cow::Borrowed(name.as_str()),
            });
        }
        out
    }
}

/// Speech response IR (binary audio out).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpeechResp {
    pub audio: Option<MediaBlob>,
    /// `Characters{count}` (tts-1) | `Tokens` (gpt-4o-mini-tts) — model-dependent.
    pub usage: Option<Billing>,
    pub extra: SourceScopedExtra,
}

impl SpeechResp {
    pub fn billing(&self) -> Option<Billing> {
        self.usage.clone()
    }
}

#[cfg(test)]
#[path = "tests/audio_tests.rs"]
mod tests;
