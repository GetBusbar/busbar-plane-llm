//! The hook projection, sans I/O: what a hook is shown of an arrival, and a request-stage hook's
//! rewrite applied to the arrival in its own dialect.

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

use crate::sdk::ir::facts::{ContentItem, IrFacts, Shape, Slot};
use crate::sdk::operation::OpVerb;
use serde_json::Value;

use super::arrive::Arrived;
use super::attempt::stream_intent;
use super::{decl, handler_of};
use crate::codec::translate::TranslateCodec;
use busbar_contract::spans;

#[path = "project_raw.rs"]
mod raw;

/// The dialect whose output cap is read under `max_output_tokens`.
const RESPONSES: &str = "responses";

/// What a hook is shown of one arrival.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookView {
    /// Every prompt item was normalized ordinary text; no opaque, tool or structured item omitted.
    pub text_complete: bool,
    /// The wire turn count.
    pub turn_count: usize,
    /// The screenable text's characters, system included.
    pub text_chars: usize,
    /// Number of declared tools visible to request hooks.
    pub tool_count: usize,
    /// The caller's output cap, saturated.
    pub max_tokens: Option<u32>,
    /// The caller asked for a stream.
    pub stream: bool,
    /// The dialect's own system field, flattened; `None` when empty or absent.
    pub system: Option<String>,
    /// One `(role, text)` entry per wire turn, in request order.
    pub turns: Vec<(String, String)>,
    /// The end user, as the dialect spells it.
    pub end_user: Option<String>,
}

/// The operation's reader refused the body.
struct Unreadable;

/// The dialect that spells its cap inside a nested config object, and where.
const BEDROCK: &str = "bedrock";
const BEDROCK_CAP: &str = "/inferenceConfig/maxTokens";

/// The caller's output cap, read with the dialect's field precedence and saturated for projection.
#[must_use]
pub fn max_tokens_for(v: &Value, dialect: &str) -> Option<u32> {
    let key = if dialect == RESPONSES {
        "max_output_tokens"
    } else {
        "max_tokens"
    };
    let cap = if dialect == "openai" {
        v.as_object()
            .and_then(crate::codec::openai_chat::output_cap)
            .map(|(_, limit)| limit)
    } else {
        v.get(key).and_then(Value::as_u64)
    };
    cap.or_else(|| {
        if dialect == BEDROCK {
            v.pointer(BEDROCK_CAP).and_then(Value::as_u64)
        } else if dialect == "gemini" {
            v.pointer("/generationConfig/maxOutputTokens")
                .and_then(Value::as_u64)
        } else {
            None
        }
    })
    .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
}

/// The facts the operation's reader reads off `arrived`; `Ok(None)` when there is no reader or no
/// body to read.
type ProjectionFacts = (Box<dyn IrFacts + Send + Sync>, bool);

fn facts(arrived: &Arrived) -> Result<Option<ProjectionFacts>, Unreadable> {
    let Some(handler) = handler_of(arrived) else {
        return Ok(None);
    };
    // The neutral facts walk intentionally omits media. Determine completeness on the concrete
    // normalized chat IR before taking that projection, using the same protocol reader once.
    if arrived.operation == OpVerb::CHAT {
        if let Some(value) = arrived.parsed.as_ref().filter(|v| v.is_object()) {
            if let Some(read) = crate::codec::proto_codec::with_reader(arrived.dialect, |reader| {
                reader.read_request(value).map(|request| {
                    use crate::codec::ir::{IrBlock, IrRole};
                    let complete = request.tools.is_empty()
                        && request.hosted_tools.is_empty()
                        && request.extra.keys().all(|key| {
                            arrived.dialect == "openai"
                                && key == crate::codec::openai_chat::MAX_COMPLETION_TOKENS_SENTINEL
                                && value.get(key).is_none()
                        })
                        && request
                            .system
                            .iter()
                            .all(|b| matches!(b, IrBlock::Text { .. }))
                        && request.messages.iter().all(|m| {
                            m.role != IrRole::Tool
                                && m.content.iter().all(|b| matches!(b, IrBlock::Text { .. }))
                        })
                        && reader
                            .grammar()
                            .request_blocks
                            .iter()
                            .all(|g| g.unmodelled(value).is_empty());
                    (
                        Box::new(request.facts_snapshot()) as Box<dyn IrFacts + Send + Sync>,
                        complete,
                    )
                })
            }) {
                return read.map(Some).map_err(|_| Unreadable);
            }
        }
    }
    let read = match &arrived.parsed {
        Some(v) if v.is_object() => handler.read_facts_value(v),
        _ if arrived.body.is_empty() => return Ok(None),

        _ => handler.read_facts(&arrived.body, &arrived.content_type),
    };
    read.map(|facts| Some((facts, false)))
        .map_err(|_| Unreadable)
}

/// Append one borrowed piece to its final prompt string. An empty first piece still counts
/// as a piece, so a later piece retains the same newline as the wire's block sequence.
fn append_piece(out: &mut Option<String>, piece: &str) {
    if let Some(text) = out {
        text.push('\n');
        text.push_str(piece);
    } else {
        out.get_or_insert_with(String::new).push_str(piece);
    }
}

/// The prompt view of `ir`: the system slot's text, and one `(role, text)` entry per turn.
fn prompt(ir: &dyn IrFacts) -> (Option<String>, Vec<(String, String)>, bool) {
    let mut system = None;
    let mut turns: Vec<(String, String)> = Vec::new();
    let mut complete = !ir.shape().has_tools;
    for item in ir.content() {
        complete &= matches!(
            &item,
            ContentItem::Text {
                slot: Slot::System | Slot::Turn(_),
                author: "system" | "developer" | "user" | "assistant",
                ..
            }
        );
        let piece = item.screenable_text();
        match item.slot() {
            Slot::System => append_piece(&mut system, &piece),
            slot => {
                let i = slot.turn_index().unwrap_or(0);
                while turns.len() <= i {
                    turns.push((item.author().to_string(), String::new()));
                }
                // Terminate each piece while building the final turn text. Even an empty
                // piece contributes its separator; unvisited gaps remain empty.
                let text = &mut turns[i].1;
                text.push_str(&piece);
                text.push('\n');
            }
        }
    }
    for (_, text) in &mut turns {
        // Only the final terminator is extra. Earlier ones separate the pieces,
        // including empty pieces and pieces that already end in a newline.
        let _ = text.pop();
    }
    (system.filter(|s| !s.is_empty()), turns, complete)
}

fn declared_tool_count(body: &Value, dialect: &str) -> usize {
    if dialect == BEDROCK {
        return body
            .get(crate::codec::keys::TOOL_CONFIG)
            .and_then(|config| config.get(crate::codec::keys::TOOLS))
            .and_then(Value::as_array)
            .map_or(0, |entries| {
                entries
                    .iter()
                    .filter(|entry| {
                        ["toolSpec", "systemTool"]
                            .iter()
                            .any(|key| entry.get(*key).is_some_and(Value::is_object))
                    })
                    .count()
            });
    }
    body.get(crate::codec::keys::TOOLS)
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

/// Project one arrival for the hooks. Never fails.
#[must_use]
pub fn project(arrived: &Arrived) -> HookView {
    let stream = handler_of(arrived)
        .map(|h| stream_intent(h, arrived.parsed.as_ref()).wants_stream)
        .unwrap_or(false);
    let max_tokens = arrived
        .parsed
        .as_ref()
        .and_then(|v| max_tokens_for(v, arrived.dialect));
    let declared = arrived
        .parsed
        .as_ref()
        .map_or(0, |body| declared_tool_count(body, arrived.dialect));
    let read = match facts(arrived) {
        Ok(read) => read,

        Err(Unreadable) => {
            let null = Value::Null;
            let v = arrived
                .parsed
                .as_ref()
                .filter(|v| v.is_object())
                .unwrap_or(&null);
            let raw = raw::raw_view(v, arrived.dialect);
            return HookView {
                text_complete: false,
                turn_count: raw.turn_count,
                text_chars: raw.text_chars,
                tool_count: declared,
                max_tokens,
                stream,
                system: raw.system,
                turns: raw.turns,
                end_user: raw.end_user,
            };
        }
    };
    let Some((ir, normalized_complete)) = read else {
        let shape = Shape::EMPTY;
        return HookView {
            turn_count: shape.turn_count,
            text_chars: shape.text_chars,
            tool_count: declared.max(usize::from(shape.has_tools)),
            max_tokens,
            stream,
            ..HookView::default()
        };
    };
    let shape = ir.shape();
    let (system, turns, complete) = prompt(&*ir);
    HookView {
        text_complete: declared == 0
            && normalized_complete
            && complete
            && turns.len() == shape.turn_count,
        turn_count: shape.turn_count,
        text_chars: shape.text_chars,
        tool_count: declared.max(usize::from(shape.has_tools)),
        max_tokens,
        stream,
        system,
        turns,
        end_user: ir.end_user().map(str::to_string),
    }
}

/// A request-stage rewrite as it crosses (the plane's own content document: `{messages, tools}`).
struct Rewrite {
    messages: Vec<Value>,
    tools: Vec<Value>,
}

/// A rewrite as it crosses: the hook's `{messages, tools}`.
fn read_rewrite(rewrite: &[u8]) -> Option<Rewrite> {
    let mut v: Value = serde_json::from_slice(rewrite).ok()?;
    let mut list = |k: &str| match v.get_mut(k).map(Value::take) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    Some(Rewrite {
        messages: list("messages"),
        tools: list("tools"),
    })
}

/// Apply a request-stage hook's rewrite to `arrived` in its own dialect: the dialect frames the
/// rewrite's messages (and tools) into its conversation container.
#[cfg(test)]
pub fn apply_rewrite(arrived: &mut Arrived, rewrite: &[u8]) -> Option<bytes::Bytes> {
    apply_rewrite_keeping(arrived, rewrite).map(|(bytes, _)| bytes)
}

/// [`apply_rewrite`], handing back the parsed body it replaced (so a caller that may undo the
/// rewrite keeps the prior request without copying it). `None` leaves `arrived` as it was.
pub fn apply_rewrite_keeping(
    arrived: &mut Arrived,
    rewrite: &[u8],
) -> Option<(bytes::Bytes, Option<Value>)> {
    let reply = read_rewrite(rewrite)?;
    if reply.messages.is_empty() {
        return None;
    }
    let dialect = decl(arrived.dialect).and_then(|d| d.dialect())?;
    let before = arrived.parsed.as_ref()?.as_object()?;
    let mut v = arrived.parsed.clone()?;
    let obj = v.as_object_mut()?;
    if !dialect.apply_rewrite_to_ingress_body(obj, &reply.messages, &reply.tools) {
        return None;
    }

    let mut edits = Vec::new();
    for (key, value) in obj.iter() {
        if before.get(key) != Some(value) {
            edits.push(spans::Edit::Set(
                key.as_str(),
                crate::codec::json::legacy::to_vec(value).ok()?.into(),
            ));
        }
    }
    edits.extend(
        before
            .keys()
            .filter(|key| !obj.contains_key(key.as_str()))
            .map(|key| spans::Edit::Remove(key.as_str())),
    );

    let bytes: bytes::Bytes = if edits.is_empty() {
        arrived.body.clone()
    } else {
        spans::apply_top(&arrived.body, &edits)?.into()
    };
    arrived.body = bytes.clone();
    let prior = arrived.parsed.replace(v);
    Some((bytes, prior))
}
