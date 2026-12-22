// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Request facts for hooks. The text profile exposes its typed prompt directly. A chat request
//! its reader refuses still exposes the screenable portions of its raw body.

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
    pub block: fn(BlockNode<'_>) -> BlockText<'_>,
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

/// The caller's output cap, saturated, read off the request (its checked document, or a tree).
pub(crate) fn max_tokens_for<'a, J: crate::codec::wire::Json<'a>>(
    v: J,
    dialect: &str,
) -> Option<u32> {
    let grammar = grammar(dialect);
    v.member(grammar.cap)
        .filter(|value| value.kind() != crate::codec::wire::Kind::Null)
        .or_else(|| grammar.alternate_cap.and_then(|key| v.member(key)))
        .and_then(J::as_u64)
        .or_else(|| {
            grammar
                .nested_cap
                .and_then(|p| pointer(v, p))
                .and_then(J::as_u64)
        })
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The member a JSON pointer of plain object member names (`/a/b`) names.
fn pointer<'a, J: crate::codec::wire::Json<'a>>(v: J, path: &str) -> Option<J> {
    let mut at = v;
    for key in path.split('/').skip(1) {
        at = at.member(key)?;
    }
    Some(at)
}

/// What the raw body shows a hook.
pub(crate) struct RawView {
    pub(crate) turn_count: usize,
    pub(crate) text_chars: usize,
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
pub(crate) fn generic_block_text(b: BlockNode<'_>) -> BlockText<'_> {
    use crate::codec::wire::Json;
    match b.member(keys::TEXT).and_then(Json::text) {
        Some(t) => BlockText::Text(t),
        None => BlockText::None,
    }
}

/// One content block of a raw body as a dialect's [`Projection::block`] reads it: a view read
/// through [`crate::codec::wire::Json`], so the dialect's reader names no tree type. (Today the
/// raw view walks the body's serde tree, so the view is over a node of it.)
#[derive(Clone, Copy)]
pub(crate) struct BlockNode<'a>(&'a Value);

impl<'a> BlockNode<'a> {
    /// Bridge for a block reader not yet written over the view: the node itself.
    pub(crate) fn tree(self) -> &'a Value {
        self.0
    }
}

impl<'a> crate::codec::wire::Json<'a> for BlockNode<'a> {
    type Elems = std::iter::Map<std::slice::Iter<'a, Value>, fn(&'a Value) -> BlockNode<'a>>;

    fn kind(self) -> crate::codec::wire::Kind {
        crate::codec::wire::Json::kind(self.0)
    }

    fn member(self, key: &str) -> Option<Self> {
        crate::codec::wire::Json::member(self.0, key).map(BlockNode)
    }

    fn elems(self) -> Self::Elems {
        crate::codec::wire::Json::elems(self.0).map(BlockNode as fn(&'a Value) -> BlockNode<'a>)
    }

    fn as_bool(self) -> Option<bool> {
        crate::codec::wire::Json::as_bool(self.0)
    }

    fn as_u64(self) -> Option<u64> {
        crate::codec::wire::Json::as_u64(self.0)
    }

    fn as_i64(self) -> Option<i64> {
        crate::codec::wire::Json::as_i64(self.0)
    }

    fn as_f64(self) -> Option<f64> {
        crate::codec::wire::Json::as_f64(self.0)
    }

    fn lexeme<R>(self, read: impl FnOnce(&str) -> R) -> Option<R> {
        crate::codec::wire::Json::lexeme(self.0, read)
    }

    fn text_is(self, want: &str) -> bool {
        crate::codec::wire::Json::text_is(self.0, want)
    }

    fn text(self) -> Option<Cow<'a, str>> {
        crate::codec::wire::Json::text(self.0)
    }

    fn string(self) -> Option<String> {
        crate::codec::wire::Json::string(self.0)
    }

    fn members(self, mut each: impl FnMut(Cow<'a, str>, Self)) -> bool {
        crate::codec::wire::Json::members(self.0, |key, value| each(key, BlockNode(value)))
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
                blocks
                    .iter()
                    .filter_map(|b| (dialect.block)(BlockNode(b)).text()),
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
            Some(Value::Array(blocks)) => blocks
                .iter()
                .map(|b| (dialect.block)(BlockNode(b)).chars())
                .sum(),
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
                total += (dialect.block)(BlockNode(m)).chars();
                continue;
            }
            match m.get(keys::CONTENT) {
                Some(Value::String(s)) => total += s.chars().count(),
                Some(Value::Array(blocks)) => {
                    total += blocks
                        .iter()
                        .map(|b| (dialect.block)(BlockNode(b)).chars())
                        .sum::<usize>();
                }
                _ if dialect.turns == Turns::Input => {
                    total += (dialect.block)(BlockNode(m)).chars()
                }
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
        && (is_reasoning_item(m)
            || !matches!(
                m.get(keys::CONTENT),
                Some(Value::String(_) | Value::Array(_))
            ))
    {
        (dialect.block)(BlockNode(m))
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
        system,
        turns,
        end_user: body_end_user(v),
    }
}

/// [`raw_view`] of the caller's checked document, over its shared bridge tree (the projection a hook
/// is shown when the operation's reader refuses the body; `None` or a body that is no object: the
/// empty view).
#[cold]
#[inline(never)]
pub(crate) fn raw_view_doc(
    doc: Option<crate::codec::proto_codec::Doc<'_>>,
    dialect: &str,
) -> RawView {
    let null = Value::Null;
    let v = doc
        .and_then(crate::codec::proto_codec::Doc::tree)
        .filter(|v| v.is_object())
        .unwrap_or(&null);
    raw_view(v, dialect)
}
