// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Bedrock Blob deltas form one opaque Anthropic redacted-thinking block at the source stop.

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

use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::{BTreeMap, VecDeque};
use std::mem::size_of;

use super::{
    read_content_block_index, reader::STREAM_REDACTED_DELTA, ET_CONTENT_BLOCK_DELTA,
    ET_CONTENT_BLOCK_START, ET_CONTENT_BLOCK_STOP, ET_MESSAGE_STOP, ET_METADATA, REASONING_CONTENT,
    REDACTED_CONTENT,
};
use crate::codec::{
    ir::{IrBlockMeta, IrBlockOrigin, IrDelta, IrStreamEvent, StreamDecodeState},
    keys,
};

pub(crate) enum RedactedStreamError {
    Ambiguous,
    Interleaved,
    Limit,
    Incomplete,
}

impl RedactedStreamError {
    pub(crate) fn detail(&self) -> &'static str {
        match self {
            Self::Ambiguous => "ambiguous Bedrock redacted reasoning fragments",
            Self::Interleaved => {
                "Bedrock redacted reasoning blocks interleaved before contentBlockStop"
            }
            Self::Limit => "Bedrock redacted reasoning staging limit exceeded",
            Self::Incomplete => "Bedrock redacted reasoning block ended before contentBlockStop",
        }
    }
}

use RedactedStreamError::{Ambiguous, Incomplete, Interleaved, Limit};

enum Blob {
    Opaque(String),
    Joined(Vec<u8>),
}

impl Blob {
    fn capacity(&self) -> usize {
        match self {
            Self::Opaque(text) => text.capacity(),
            Self::Joined(bytes) => bytes.capacity(),
        }
    }
}

pub(crate) struct RedactedStream {
    pub(crate) cap: usize,
    pending: VecDeque<(usize, Blob)>,
    /// Each staged block's arrival number by its source index: its slot in `pending` is that
    /// number less `finished` (an index, not a scan of the staged blocks).
    slots: BTreeMap<usize, usize>,
    /// Blocks staged so far.
    staged: usize,
    /// Blocks finished (taken off the front of `pending`) so far.
    finished: usize,
    ended: bool,
}

impl Default for RedactedStream {
    fn default() -> Self {
        Self {
            cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
            pending: VecDeque::new(),
            slots: BTreeMap::new(),
            staged: 0,
            finished: 0,
            ended: false,
        }
    }
}

impl RedactedStream {
    pub(crate) fn incomplete(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Intercept just the wire frames that belong to the redacted block. Other blocks retain
    /// the standard Bedrock reader's lifecycle, including its independent text and tool stops.
    /// `true`: the frame is the staging's, its events (possibly none) appended to `out`; `false`:
    /// the standard reader reads it.
    pub(crate) fn read<'a, J: crate::codec::wire::Json<'a>>(
        &mut self,
        event_type: &str,
        data: J,
        state: &mut StreamDecodeState,
        open_blocks: &BTreeMap<usize, bool>,
        out: &mut Vec<IrStreamEvent>,
    ) -> Result<bool, RedactedStreamError> {
        match event_type {
            ET_MESSAGE_STOP | ET_METADATA => {
                self.ended = true;
                if self.incomplete() {
                    return Err(Incomplete);
                }
                return Ok(false);
            }
            ET_CONTENT_BLOCK_START | ET_CONTENT_BLOCK_DELTA | ET_CONTENT_BLOCK_STOP => {}
            _ => return Ok(false),
        }
        let Some(index) = read_content_block_index(data) else {
            return Ok(false); // The normal reader reports the invalid index.
        };
        let pending = self.slots.get(&index).map(|staged| staged - self.finished);
        let origin = state
            .block_origins
            .get(&index)
            .and_then(|origin| origin.source);
        let closed = origin.is_some_and(|source| std::ptr::eq(source, &STREAM_REDACTED_DELTA));

        if event_type == ET_CONTENT_BLOCK_STOP {
            if let Some(slot) = pending {
                // A redacted start is written at its stop. Give earlier visible and staged
                // blocks their own source stops before opening a later redacted block.
                if slot != 0 || !open_blocks.is_empty() {
                    return Err(Interleaved);
                }
                let data = self.finish_first_block()?;
                state
                    .block_origins
                    .insert(index, IrBlockOrigin::at(&STREAM_REDACTED_DELTA));
                out.push(IrStreamEvent::BlockStart {
                    index,
                    block: IrBlockMeta::RedactedThinking,
                    refusal: false,
                });
                out.push(IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::RedactedReasoningDelta(data),
                });
                out.push(IrStreamEvent::BlockStop { index });
                return Ok(true);
            }
            return Ok(closed || self.incomplete() && !open_blocks.contains_key(&index));
        }

        if event_type == ET_CONTENT_BLOCK_DELTA {
            let fragment = data
                .member(keys::DELTA)
                .filter(|delta| delta.kind() == crate::codec::wire::Kind::Object)
                .and_then(|delta| {
                    let reasoning = delta
                        .member(REASONING_CONTENT)
                        .filter(|r| r.kind() == crate::codec::wire::Kind::Object)?;
                    let fragment = reasoning.member(REDACTED_CONTENT)?;
                    let (mut delta_members, mut reasoning_members) = (0usize, 0usize);
                    delta.members(|_, _| delta_members += 1);
                    reasoning.members(|_, _| reasoning_members += 1);
                    Some((fragment, delta_members == 1 && reasoning_members == 1))
                });
            if let Some((fragment, unique_variant)) = fragment {
                if self.ended || origin.is_some() || !unique_variant {
                    return Err(Ambiguous);
                }
                if state.started {
                    let text = fragment.text().ok_or(Ambiguous)?;
                    self.push(index, pending, &text)?;
                }
                return Ok(true);
            }
        }

        if pending.is_some() || closed {
            return Err(Ambiguous);
        }
        if self.incomplete() && !open_blocks.contains_key(&index) {
            return Err(Interleaved);
        }
        Ok(false)
    }

    fn remaining(&self) -> usize {
        let mut remaining = self
            .cap
            .saturating_sub(self.pending.capacity() * size_of::<(usize, Blob)>());
        for (_, blob) in &self.pending {
            remaining = remaining.saturating_sub(blob.capacity());
        }
        remaining
    }

    fn push(
        &mut self,
        index: usize,
        pending: Option<usize>,
        fragment: &str,
    ) -> Result<(), RedactedStreamError> {
        let remaining = self.remaining();
        let Some(slot) = pending else {
            let free = remaining.checked_sub(fragment.len()).ok_or(Limit)?;
            let needed = self.pending.len() + 1;
            reserve(&mut self.pending, needed, free)?;
            // The fragment is copied once, straight into its staged slot (sized exactly).
            self.pending
                .push_back((index, Blob::Opaque(String::with_capacity(fragment.len()))));
            if let Some((_, Blob::Opaque(text))) = self.pending.back_mut() {
                text.push_str(fragment);
            }
            self.slots.insert(index, self.staged);
            self.staged += 1;
            return Ok(());
        };

        // Each complete JSON Blob has its own Base64 boundary. Preserve the original string
        // until a second fragment proves we need to decode, including legacy opaque strings.
        let blob = &mut self.pending[slot].1;
        let estimate = base64::decoded_len_estimate(fragment.len());
        match blob {
            Blob::Opaque(first) => {
                let needed = base64::decoded_len_estimate(first.len())
                    .checked_add(estimate)
                    .ok_or(Limit)?;
                // The joined bytes are decoded straight into the staged slot. A refusal below
                // ends the stream and drops the staging, so the slot's partial state is unread.
                let first = std::mem::take(first);
                *blob = Blob::Joined(Vec::new());
                if let Blob::Joined(bytes) = blob {
                    reserve(bytes, needed, remaining)?;
                    STANDARD
                        .decode_vec(first.as_bytes(), bytes)
                        .map_err(|_| Ambiguous)?;
                    STANDARD
                        .decode_vec(fragment, bytes)
                        .map_err(|_| Ambiguous)?;
                }
            }
            Blob::Joined(bytes) => {
                let needed = bytes.len().checked_add(estimate).ok_or(Limit)?;
                reserve(bytes, needed, remaining)?;
                STANDARD
                    .decode_vec(fragment, bytes)
                    .map_err(|_| Ambiguous)?;
            }
        }
        Ok(())
    }

    fn finish_first_block(&mut self) -> Result<String, RedactedStreamError> {
        let (source, blob) = self.pending.pop_front().ok_or(Incomplete)?;
        self.slots.remove(&source);
        self.finished += 1;
        if self.pending.is_empty() {
            self.pending = VecDeque::new();
        }
        match blob {
            Blob::Opaque(text) => Ok(text),
            Blob::Joined(bytes) => {
                let encoded = base64::encoded_len(bytes.len(), true).ok_or(Limit)?;
                if encoded > self.remaining().saturating_sub(bytes.capacity()) {
                    return Err(Limit);
                }
                Ok(STANDARD.encode(bytes))
            }
        }
    }
}

/// Charge vector capacity, including spare items, before reserving heap storage. Grow
/// geometrically within the available budget so arbitrarily small fragments stay amortized.
fn reserve<B: Growable>(
    buffer: &mut B,
    needed: usize,
    remaining: usize,
) -> Result<(), RedactedStreamError> {
    let current = buffer.room();
    if needed > current {
        let maximum = current.saturating_add(remaining / B::ITEM);
        if needed > maximum {
            return Err(Limit);
        }
        let target = needed.max(current.saturating_mul(2).min(maximum));
        buffer
            .grow_exact(target - buffer.held())
            .map_err(|_| Limit)?;
    }
    Ok(())
}

/// A growable buffer `reserve` charges against the stream's byte budget.
trait Growable {
    /// Bytes one item holds.
    const ITEM: usize;
    /// Items the buffer has room for.
    fn room(&self) -> usize;
    /// Items the buffer holds.
    fn held(&self) -> usize;
    /// Make room for `extra` more items.
    fn grow_exact(&mut self, extra: usize) -> Result<(), std::collections::TryReserveError>;
}

impl<T> Growable for Vec<T> {
    const ITEM: usize = size_of::<T>();
    fn room(&self) -> usize {
        self.capacity()
    }
    fn held(&self) -> usize {
        self.len()
    }
    fn grow_exact(&mut self, extra: usize) -> Result<(), std::collections::TryReserveError> {
        self.try_reserve_exact(extra)
    }
}

impl<T> Growable for VecDeque<T> {
    const ITEM: usize = size_of::<T>();
    fn room(&self) -> usize {
        self.capacity()
    }
    fn held(&self) -> usize {
        self.len()
    }
    fn grow_exact(&mut self, extra: usize) -> Result<(), std::collections::TryReserveError> {
        self.try_reserve_exact(extra)
    }
}
