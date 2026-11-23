// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The hook view of a body the operation's reader refuses, read off the raw body. The projection
//! never fails: a turn whose role no reader knows (`role: "wizard"`) is screened under its own
//! role and the request goes on.

use std::borrow::Cow;

use crate::sdk::ir::facts::{ContentItem, IrFacts, Shape, Slot, OPAQUE_CONTENT_MARKER};
use serde_json::Value;

use crate::codec::keys;

/// The one-turn plain text profile, borrowed from the request where its strings permit it.
pub(crate) struct TextPrompt<'a> {
    pub input: Cow<'a, str>,
    pub system: Option<Cow<'a, str>>,
    pub max_tokens: Option<u32>,
}

impl IrFacts for TextPrompt<'_> {
    fn end_user(&self) -> Option<&str> {
        None
    }

    fn shape(&self) -> Shape {
        let system_chars = self
            .system
            .as_deref()
            .map_or(0, |text| text.chars().count());
        Shape {
            turn_count: 1,
            text_chars: system_chars + self.input.chars().count(),
            system_chars,
            max_tokens: self.max_tokens,
            ..Shape::EMPTY
        }
    }

    fn content(&self) -> Vec<ContentItem<'_>> {
        let mut items = Vec::with_capacity(1 + usize::from(self.system.is_some()));
        if let Some(text) = self.system.as_deref() {
            items.push(ContentItem::Text {
                author: "system",
                slot: Slot::System,
                text: Cow::Borrowed(text),
            });
        }
        items.push(ContentItem::Text {
            author: "user",
            slot: Slot::Turn(0),
            text: Cow::Borrowed(&self.input),
        });
        items
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turns {
    Messages,
    Input,
    Contents,
}

/// The raw-body grammar used when a request cannot be decoded into a full chat IR.
pub(crate) struct Projection {
    pub turns: Turns,
    pub block: fn(&Value) -> BlockText<'_>,
    pub cap: &'static str,
    pub alternate_cap: Option<&'static str>,
    pub nested_cap: Option<&'static str>,
}

pub(crate) const MESSAGES: Projection = Projection {
    turns: Turns::Messages,
    block: generic_block_text,
    cap: "max_tokens",
    alternate_cap: None,
    nested_cap: None,
};

fn grammar(name: &str) -> &'static Projection {
    crate::codec::decl_of(name).map_or(&MESSAGES, |d| &d.projection)
}

pub(crate) fn max_tokens_for(v: &Value, dialect: &str) -> Option<u32> {
    let grammar = grammar(dialect);
    v.get(grammar.cap)
        .or_else(|| grammar.alternate_cap.and_then(|key| v.get(key)))
        .and_then(Value::as_u64)
        .or_else(|| {
            grammar
                .nested_cap
                .and_then(|p| v.pointer(p))
                .and_then(Value::as_u64)
        })
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// What the raw body shows a hook.
pub(crate) struct RawView {
    pub(crate) turn_count: usize,
    pub(crate) text_chars: usize,
    pub(crate) has_tools: bool,
    pub(crate) system: Option<String>,
    pub(crate) turns: Vec<(String, String)>,
    pub(crate) end_user: Option<String>,
}

/// A block's screenable text.
pub(crate) enum BlockText<'a> {
    Text(Cow<'a, str>),
    Redacted,
    None,
}

impl<'a> BlockText<'a> {
    fn chars(&self) -> usize {
        match self {
            BlockText::Text(t) => t.chars().count(),
            BlockText::Redacted => OPAQUE_CONTENT_MARKER.chars().count(),
            BlockText::None => 0,
        }
    }

    fn text(self) -> Option<Cow<'a, str>> {
        match self {
            BlockText::Text(t) => Some(t),
            BlockText::Redacted => Some(Cow::Borrowed(OPAQUE_CONTENT_MARKER)),
            BlockText::None => None,
        }
    }
}

/// The body's conversation-turn array: `contents` (gemini), a list `input` (responses), else
/// `messages`.
fn conversation_turns<'a>(v: &'a Value, dialect: &Projection) -> Option<&'a Vec<Value>> {
    let key = match dialect.turns {
        Turns::Contents => "contents",
        Turns::Input => keys::INPUT,
        _ => keys::MESSAGES,
    };
    v.get(key).and_then(Value::as_array)
}

/// The turn count; a responses bare-string `input` is one turn.
fn turn_count(v: &Value, dialect: &Projection) -> usize {
    match conversation_turns(v, dialect) {
        Some(turns) => turns.len(),
        None => usize::from(
            dialect.turns == Turns::Input && v.get(keys::INPUT).and_then(Value::as_str).is_some(),
        ),
    }
}

/// A block carrying a plain `text` string.
pub(crate) fn generic_block_text(b: &Value) -> BlockText<'_> {
    match b.get(keys::TEXT).and_then(Value::as_str) {
        Some(t) => BlockText::Text(Cow::Borrowed(t)),
        None => BlockText::None,
    }
}

/// Append readable pieces directly to their final prompt string, retaining empty pieces' separators.
fn append_pieces(out: &mut String, pieces: impl Iterator<Item = impl AsRef<str>>) {
    for (index, piece) in pieces.enumerate() {
        if index != 0 {
            out.push('\n');
        }
        out.push_str(piece.as_ref());
    }
}

/// A gemini Content object's `parts[].text`, joined by newlines.
fn parts_text(c: &Value) -> String {
    let mut text = String::new();
    if let Some(parts) = c.get("parts").and_then(Value::as_array) {
        append_pieces(
            &mut text,
            parts
                .iter()
                .filter_map(|p| p.get(keys::TEXT).and_then(Value::as_str)),
        );
    }
    text
}

/// A gemini Content object's `parts[].text` characters.
fn parts_text_chars(c: &Value) -> usize {
    c.get("parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get(keys::TEXT).and_then(Value::as_str))
                .map(|t| t.chars().count())
                .sum()
        })
        .unwrap_or(0)
}

/// A content value: a bare string, or blocks whose texts join by newline.
fn flatten_content(c: Option<&Value>, dialect: &Projection) -> String {
    match c {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            append_pieces(
                &mut text,
                blocks.iter().filter_map(|b| (dialect.block)(b).text()),
            );
            text
        }
        _ => String::new(),
    }
}

/// The system prompt's characters.
fn system_text_chars(v: &Value, dialect: &Projection) -> usize {
    match dialect.turns {
        Turns::Contents => v.get("systemInstruction").map_or(0, parts_text_chars),
        Turns::Input => v
            .get(keys::INSTRUCTIONS)
            .and_then(Value::as_str)
            .map_or(0, |s| s.chars().count()),
        _ => match v.get(keys::SYSTEM) {
            Some(Value::String(s)) => s.chars().count(),
            Some(Value::Array(blocks)) => blocks.iter().map(|b| (dialect.block)(b).chars()).sum(),
            _ => 0,
        },
    }
}

/// Whether a responses item is a reasoning item.
fn is_reasoning_item(m: &Value) -> bool {
    m.get(keys::TYPE).and_then(Value::as_str) == Some(keys::REASONING)
}

/// The system prompt and every turn's characters.
fn total_text_chars(v: &Value, dialect: &Projection, system_chars: usize) -> usize {
    let mut total = system_chars;
    if let Some(turns) = conversation_turns(v, dialect) {
        for m in turns {
            if dialect.turns == Turns::Contents {
                total += parts_text_chars(m);
                continue;
            }
            if dialect.turns == Turns::Input && is_reasoning_item(m) {
                total += (dialect.block)(m).chars();
                continue;
            }
            match m.get(keys::CONTENT) {
                Some(Value::String(s)) => total += s.chars().count(),
                Some(Value::Array(blocks)) => {
                    total += blocks
                        .iter()
                        .map(|b| (dialect.block)(b).chars())
                        .sum::<usize>();
                }
                _ if dialect.turns == Turns::Input => total += (dialect.block)(m).chars(),
                _ => {}
            }
        }
    } else if dialect.turns == Turns::Input {
        if let Some(s) = v.get(keys::INPUT).and_then(Value::as_str) {
            total += s.chars().count();
        }
    }
    total
}

/// The end user: `user`, then `metadata.user_id`; empty is none.
fn body_end_user(v: &Value) -> Option<String> {
    v.get(keys::USER)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            v.get(keys::METADATA)
                .and_then(|m| m.get("user_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
}

/// One turn's `(role, text)`, every turn kept (a turn with nothing readable reads empty).
fn turn(m: &Value, dialect: &Projection) -> (String, String) {
    let text = if dialect.turns == Turns::Contents {
        parts_text(m)
    } else if dialect.turns == Turns::Input
        && (is_reasoning_item(m) || m.get(keys::CONTENT).is_none())
    {
        (dialect.block)(m)
            .text()
            .map(Cow::into_owned)
            .unwrap_or_default()
    } else {
        flatten_content(m.get(keys::CONTENT), dialect)
    };
    let role = match m.get(keys::ROLE).and_then(Value::as_str) {
        Some(keys::MODEL) if dialect.turns == Turns::Contents => keys::ASSISTANT,
        Some(role) => role,
        None if dialect.turns == Turns::Input => match m.get(keys::TYPE).and_then(Value::as_str) {
            Some(keys::OUTPUT_TEXT | keys::REASONING | keys::FUNCTION_CALL) => keys::ASSISTANT,
            _ => keys::USER,
        },
        None => "",
    };
    (role.to_string(), text)
}

/// The raw view of `v` (`Value::Null` for a body that is no JSON object: the empty view).
pub(crate) fn raw_view(v: &Value, dialect: &str) -> RawView {
    let dialect = grammar(dialect);
    let system_chars = system_text_chars(v, dialect);
    let system = match dialect.turns {
        Turns::Contents => v.get("systemInstruction").map(parts_text),
        Turns::Input => v
            .get(keys::INSTRUCTIONS)
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => v
            .get(keys::SYSTEM)
            .map(|s| flatten_content(Some(s), dialect)),
    }
    .filter(|s| !s.is_empty());
    let turns = match conversation_turns(v, dialect) {
        Some(turns) => turns.iter().map(|m| turn(m, dialect)).collect(),
        None if dialect.turns == Turns::Input => v
            .get(keys::INPUT)
            .and_then(Value::as_str)
            .map(|s| vec![(keys::USER.to_string(), s.to_string())])
            .unwrap_or_default(),
        None => Vec::new(),
    };
    RawView {
        turn_count: turn_count(v, dialect),
        text_chars: total_text_chars(v, dialect, system_chars),
        has_tools: v
            .get(keys::TOOLS)
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()),
        system,
        turns,
        end_user: body_end_user(v),
    }
}
