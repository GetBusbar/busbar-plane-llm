// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The chat IR's projection: [`IrRequest::facts_snapshot`] and its `project` walk. The neutral
//! `IrFacts` trait and `Shape`/`ContentItem`/`Slot` stay in `crate::sdk::ir::facts`.
//! Structured content (tool arguments, structured tool-result members) is projected as canonical
//! text in custody ([`SecretJson`], `DataRef::Text`), never as a tree borrowed from the IR, so the
//! projection is owned and the snapshot is the one projection of a chat request.

use super::{IrBlock, IrRequest, IrRole};
use crate::sdk::ir::facts::{
    ContentItem, DataRef, IrFacts, Shape, Slot, LABEL_JSON, LABEL_REASONING, OPAQUE_CONTENT_MARKER,
};
use crate::sdk::operation::OpVerb;
use crate::sdk::secret_json::SecretJson;
use busbar_contract::secure::SecureVec;
use std::borrow::Cow;

// Own only the projection. Opaque media and provider carry never enter a facts snapshot.
struct FactsSnapshot {
    stream: bool,
    user: Option<String>,
    shape: Shape,
    items: Vec<OwnedItem>,
}

/// One projected item, owned by the snapshot that shows it.
pub(crate) enum OwnedItem {
    Text {
        author: &'static str,
        slot: Slot,
        text: String,
    },
    Data {
        author: &'static str,
        slot: Slot,
        label: String,
        value: SecretJson,
    },
    Opaque {
        author: &'static str,
        slot: Slot,
        label: &'static str,
        marker: &'static str,
    },
}

impl OwnedItem {
    fn borrowed(&self) -> ContentItem<'_> {
        match self {
            Self::Text { author, slot, text } => ContentItem::Text {
                author,
                slot: *slot,
                text: Cow::Borrowed(text),
            },
            Self::Data {
                author,
                slot,
                label,
                value,
            } => ContentItem::Data {
                author,
                slot: *slot,
                label,
                value: DataRef::Text(value),
            },
            Self::Opaque {
                author,
                slot,
                label,
                marker,
            } => ContentItem::Opaque {
                author,
                slot: *slot,
                label,
                marker,
            },
        }
    }
}

/// A structured payload as projected content: its canonical text taken into custody (written
/// straight into a `SecureVec`, so no plain copy of it is made). A payload that cannot be taken in
/// (one nested past the contract's bound, or an allocation refused) cannot be read, so it is shown
/// as the marker that stands for unreadable content, never as its bytes.
fn data(author: &'static str, slot: Slot, label: &str, value: &serde_json::Value) -> OwnedItem {
    let mut text = SecureVec::new();
    let written = serde_json::to_writer(&mut text, value).is_ok();
    held(author, slot, label, written.then_some(text))
}

/// [`data`] over pass-through text the IR holds: its bytes are copied as they are.
fn data_raw(
    author: &'static str,
    slot: Slot,
    label: &str,
    value: &crate::codec::json::RawJson,
) -> OwnedItem {
    let mut text = SecureVec::new();
    let written = std::io::Write::write_all(&mut text, value.canon().bytes()).is_ok();
    held(author, slot, label, written.then_some(text))
}

/// The item for written JSON `text`, or the unreadable-content marker.
fn held(author: &'static str, slot: Slot, label: &str, text: Option<SecureVec>) -> OwnedItem {
    match text.and_then(|text| SecretJson::from_secure(text).ok()) {
        Some(value) => OwnedItem::Data {
            author,
            slot,
            label: label.to_owned(),
            value,
        },
        None => OwnedItem::Opaque {
            author,
            slot,
            label: LABEL_JSON,
            marker: OPAQUE_CONTENT_MARKER,
        },
    }
}

impl IrRequest {
    pub(crate) fn facts_snapshot(&self) -> impl IrFacts + Send + Sync + use<> {
        FactsSnapshot {
            stream: self.stream,
            user: self.user.clone(),
            shape: Shape {
                turn_count: self.messages.len() + self.system_turns_folded,
                has_tools: !self.tools.is_empty() || !self.hosted_tools.is_empty(),
                tool_count: self.tools.len() + self.hosted_tools.len(),
                max_tokens: self.max_tokens,
                ..Shape::EMPTY
            },
            items: project(self),
        }
    }
}

impl IrFacts for FactsSnapshot {
    fn verb(&self) -> OpVerb {
        OpVerb::CHAT
    }
    fn wants_stream(&self) -> bool {
        self.stream
    }
    fn end_user(&self) -> Option<&str> {
        self.user.as_deref()
    }
    fn shape(&self) -> Shape {
        let mut shape = self.shape;
        (shape.text_chars, shape.system_chars) = Shape::counts_over(&self.content());
        shape
    }
    fn content(&self) -> Vec<ContentItem<'_>> {
        self.items.iter().map(OwnedItem::borrowed).collect()
    }
}

/// The projection: walk one chat-family IR request into the flat, ordered, protocol-blind item
/// stream.
pub(crate) fn project(req: &IrRequest) -> Vec<OwnedItem> {
    let mut out = Vec::new();
    if req.system_folds.is_empty() {
        walk(
            &req.system,
            author_of(IrRole::System),
            None,
            Slot::System,
            &mut out,
        );
        for (i, m) in req.messages.iter().enumerate() {
            turn(&m.content, author_of(m.role), i, &mut out);
        }
        return out;
    }

    let len = req.system.len();
    let clamp = |r: &std::ops::Range<usize>| r.start.min(len)..r.end.min(len);
    // Sort only coverage ranges; the original folds retain their conversation order below.
    let mut ranges: Vec<_> = req.system_folds.iter().map(|f| clamp(&f.blocks)).collect();
    ranges.sort_by_key(|r| r.start);
    let mut ranges = ranges.into_iter().peekable();
    let mut covered_until = 0;
    for (b, block) in req.system.iter().enumerate() {
        while let Some(range) = ranges.next_if(|r| r.start <= b) {
            if range.start < range.end {
                covered_until = covered_until.max(range.end);
            }
        }
        if b >= covered_until {
            walk(
                std::slice::from_ref(block),
                author_of(IrRole::System),
                None,
                Slot::System,
                &mut out,
            );
        }
    }
    let mut folds = req.system_folds.iter().peekable();
    let mut t = 0;
    for i in 0..=req.messages.len() {
        while let Some(f) = folds.next_if(|f| f.before <= i) {
            let blocks = req.system.get(clamp(&f.blocks)).unwrap_or_default();
            turn(blocks, f.role.as_str(), t, &mut out);
            t += 1;
        }
        if let Some(m) = req.messages.get(i) {
            turn(&m.content, author_of(m.role), t, &mut out);
            t += 1;
        }
    }
    out
}

/// One conversation turn at index `i`, under the empty-turn rule (see [`project`]).
fn turn(blocks: &[IrBlock], author: &'static str, i: usize, out: &mut Vec<OwnedItem>) {
    let before = out.len();
    walk(blocks, author, Some(i), Slot::Turn(i), out);
    if out.len() == before {
        out.push(OwnedItem::Text {
            author,
            slot: Slot::Turn(i),
            text: String::new(),
        });
    }
}

/// The LLM family's author label for a chat role, the exact strings the hook wire has carried. The
/// one place `IrRole` becomes the neutral opaque label, with the walk, not the neutral gate that
/// reads it.
fn author_of(role: IrRole) -> &'static str {
    match role {
        IrRole::System => "system",
        IrRole::User => "user",
        IrRole::Assistant => "assistant",
        IrRole::Tool => "tool",
    }
}

/// One level of the block walk. `turn` is `None` for the system slot, where a tool call or result
/// has no turn to be attributed to and keeps the slot it was reached through.
fn walk(
    blocks: &[IrBlock],
    author: &'static str,
    turn: Option<usize>,
    slot: Slot,
    out: &mut Vec<OwnedItem>,
) {
    for b in blocks {
        match b {
            IrBlock::Text { text, .. } => out.push(OwnedItem::Text {
                author,
                slot,
                text: text.clone(),
            }),
            IrBlock::Thinking { text, .. } => {
                if b.is_opaque() {
                    out.push(OwnedItem::Opaque {
                        author,
                        slot,
                        label: LABEL_REASONING,
                        marker: OPAQUE_CONTENT_MARKER,
                    });
                } else {
                    out.push(OwnedItem::Text {
                        author,
                        slot,
                        text: text.clone(),
                    });
                }
            }
            IrBlock::ToolUse { name, input, .. } => out.push(data_raw(
                author,
                turn.map_or(slot, Slot::ToolArgs),
                name,
                input,
            )),
            IrBlock::ToolResult { content, .. } => walk(
                content,
                author,
                turn,
                turn.map_or(slot, Slot::ToolResult),
                out,
            ),

            IrBlock::Image { .. } | IrBlock::Media { .. } => {}

            IrBlock::HostedToolRecord { .. } => {}
            IrBlock::Json(v) => out.push(data(author, slot, LABEL_JSON, v)),
        }
    }
}

#[cfg(test)]
#[path = "tests/facts_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/allocation_work_tests.rs"]
mod allocation_work_tests;
