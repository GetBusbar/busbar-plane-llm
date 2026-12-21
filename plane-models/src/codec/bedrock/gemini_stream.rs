// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Gemini can attach citations after closing a text block. ConverseStream requires those deltas
//! before its single block stop and emits blocks sequentially.

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use crate::codec::ir::{IrBlockMeta, IrDelta, IrStopReason, IrStreamEvent};
use std::mem::size_of;

#[derive(Default)]
pub(crate) struct StagedBlock {
    pub(crate) start: Option<(IrBlockMeta, bool)>,
    pub(crate) deltas: Vec<IrDelta>,
}

pub(crate) struct GeminiStream {
    pub(crate) cap: usize,
    first_text: Option<usize>,
    used: usize,
    // Gemini allocates monotonically increasing indices in block appearance order. Slots start
    // at first_text. A gap (for example dropped media) consumes capacity but emits no wire block.
    blocks: Option<Vec<StagedBlock>>,
    stop_reason: Option<IrStopReason>,
}

impl Default for GeminiStream {
    fn default() -> Self {
        Self {
            cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
            first_text: None,
            used: 0,
            blocks: None,
            stop_reason: None,
        }
    }
}

impl GeminiStream {
    /// Keep the initial text streaming. After its IR stop, hold that stop and the following
    /// blocks until EOF so detached citations can still be placed inside their own block.
    pub(crate) fn stage(&mut self, mut event: IrStreamEvent) -> Result<Option<IrStreamEvent>, ()> {
        // Gemini can send citations after finishReason, including a first citation-only block.
        match &event {
            IrStreamEvent::MessageDelta {
                stop_reason: Some(reason),
                ..
            } => {
                self.stop_reason.get_or_insert(*reason);
                return Ok(None);
            }
            IrStreamEvent::MessageStop => return Ok(None),
            _ => {}
        }
        if self.blocks.is_none() {
            match &event {
                IrStreamEvent::BlockStart {
                    index,
                    block: IrBlockMeta::Text,
                    ..
                } => {
                    self.first_text.get_or_insert(*index);
                }
                IrStreamEvent::BlockStop { index } if self.first_text == Some(*index) => {
                    self.blocks = Some(Vec::new());
                }
                _ => {}
            }
        }
        let Some(blocks) = &mut self.blocks else {
            return Ok(Some(event));
        };

        let (index, event_bytes) = match &mut event {
            IrStreamEvent::BlockStart { index, block, .. } => {
                let payload = match block {
                    IrBlockMeta::ToolUse { id, name } => {
                        id.capacity().saturating_add(name.capacity())
                    }
                    _ => 0,
                };
                (*index, size_of::<IrBlockMeta>().saturating_add(payload))
            }
            IrStreamEvent::BlockDelta { index, delta } => {
                let payload = match delta {
                    IrDelta::TextDelta(text)
                    | IrDelta::ThinkingDelta(text)
                    | IrDelta::InputJsonDelta(text)
                    | IrDelta::SignatureDelta(text)
                    | IrDelta::RedactedReasoningDelta(text) => text.capacity(),
                    IrDelta::CitationsDelta(citations) => {
                        let mut bytes = citations
                            .capacity()
                            .saturating_mul(size_of::<crate::codec::ir::IrCitation>());
                        for citation in citations {
                            // Only Bedrock's neutral projection fields are needed on replay.
                            citation.raw = None;
                            citation.encrypted_index = None;
                            citation.file = None;
                            // The tag weighs its text: an owned one was allocated exactly so.
                            bytes =
                                bytes.saturating_add(citation.kind.as_deref().map_or(0, str::len));
                            for text in [
                                &citation.cited_text,
                                &citation.title,
                                &citation.url,
                                &citation.domain,
                            ]
                            .into_iter()
                            .flatten()
                            {
                                bytes = bytes.saturating_add(text.capacity());
                            }
                        }
                        bytes
                    }
                    // Bedrock's writer drops these without creating a frame. Let it report any
                    // loss immediately, without retaining the unsupported payload.
                    IrDelta::LogprobsDelta(_) | IrDelta::MediaDelta(_) => return Ok(Some(event)),
                };
                // Allow for spare allocation in the block's delta vector as well as its elements.
                (
                    *index,
                    size_of::<IrDelta>()
                        .saturating_mul(4)
                        .saturating_add(payload),
                )
            }
            IrStreamEvent::BlockStop { index } => (*index, size_of::<usize>()),
            _ => return Ok(Some(event)),
        };

        let first = self.first_text.unwrap_or_default();
        let Some(slot) = index.checked_sub(first) else {
            // A tool preceding the first text block was already written and stopped.
            return Ok(Some(event));
        };
        let required = slot.checked_add(1).ok_or(())?;
        let block_bytes = required
            .saturating_sub(blocks.len())
            .saturating_mul(size_of::<StagedBlock>().saturating_mul(4));
        // Charge for every staged event, including empty deltas and lifecycle events, and the
        // slots held in the growing vector.
        self.used = self
            .used
            .checked_add(event_bytes.saturating_add(block_bytes))
            .filter(|used| *used <= self.cap)
            .ok_or(())?;

        if required > blocks.len() {
            blocks.resize_with(required, StagedBlock::default);
        }
        let block = &mut blocks[slot];
        match event {
            IrStreamEvent::BlockStart {
                block: meta,
                refusal,
                ..
            } => {
                block.start = Some((meta, refusal));
            }
            IrStreamEvent::BlockDelta { delta, .. } => block.deltas.push(delta),
            // Every staged block is closed once at flush, even when upstream omitted its stop.
            _ => {}
        }
        Ok(None)
    }

    pub(crate) fn finish(self) -> (usize, Vec<StagedBlock>, Option<IrStopReason>) {
        (
            self.first_text.unwrap_or_default(),
            self.blocks.unwrap_or_default(),
            self.stop_reason,
        )
    }
}
