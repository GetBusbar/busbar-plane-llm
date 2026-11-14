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

use busbar_contract::abi::plane::PROJECT_REWRITE_NOT_APPLICABLE;
use busbar_contract::hooks::RewriteReply;
use busbar_contract::ir::facts::{ContentItem, IrFacts, Shape, Slot};
use busbar_contract::operation::OpVerb;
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
    /// The request declares tools.
    pub has_tools: bool,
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

/// The output-cap signal: the dialect's cap key (`max_output_tokens` for responses, `max_tokens` for
/// every other) off the caller's body, saturated.
#[must_use]
pub fn max_tokens_for(v: &Value, dialect: &str) -> Option<u32> {
    let key = if dialect == RESPONSES {
        "max_output_tokens"
    } else {
        "max_tokens"
    };
    v.get(key)
        .or_else(|| {
            if dialect == "openai" {
                v.get("max_completion_tokens")
            } else {
                None
            }
        })
        .and_then(Value::as_u64)
        .or_else(|| {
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
                        && request.extra.is_empty()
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

/// One bucket's pieces joined with a newline.
fn join(pieces: Vec<String>) -> Option<String> {
    match pieces.len() {
        0 => None,
        1 => pieces.into_iter().next(),
        _ => Some(pieces.join("\n")),
    }
}

/// The prompt view of `ir`: the system slot's text, and one `(role, text)` entry per turn.
fn prompt(ir: &dyn IrFacts) -> (Option<String>, Vec<(String, String)>, bool) {
    let mut system: Vec<String> = Vec::new();
    let mut turns: Vec<(&'static str, Vec<String>)> = Vec::new();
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
        let piece = match &item {
            ContentItem::Text { text, .. } => text.to_string(),
            other => other.screenable_text().into_owned(),
        };
        match item.slot() {
            Slot::System => system.push(piece),
            slot => {
                let i = slot.turn_index().unwrap_or(0);
                while turns.len() <= i {
                    turns.push((item.author(), Vec::new()));
                }
                turns[i].1.push(piece);
            }
        }
    }
    (
        join(system).filter(|s| !s.is_empty()),
        turns
            .into_iter()
            .map(|(role, pieces)| (role.to_string(), join(pieces).unwrap_or_default()))
            .collect(),
        complete,
    )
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
                has_tools: raw.has_tools,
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
            has_tools: shape.has_tools,
            max_tokens,
            stream,
            ..HookView::default()
        };
    };
    let shape = ir.shape();
    let (system, turns, complete) = prompt(&*ir);
    HookView {
        text_complete: normalized_complete && complete && turns.len() == shape.turn_count,
        turn_count: shape.turn_count,
        text_chars: shape.text_chars,
        has_tools: shape.has_tools,
        max_tokens,
        stream,
        system,
        turns,
        end_user: ir.end_user().map(str::to_string),
    }
}

/// A rewrite as it crosses: the hook's `{messages, tools}`.
fn read_rewrite(rewrite: &[u8]) -> Option<RewriteReply> {
    let v: Value = serde_json::from_slice(rewrite).ok()?;
    let list = |k: &str| {
        v.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    Some(RewriteReply {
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

    let mut set = Vec::new();
    for (key, value) in obj.iter() {
        if before.get(key) != Some(value) {
            set.push((key.as_str(), crate::codec::json::to_vec(value).ok()?));
        }
    }
    let mut edits: Vec<spans::Edit<'_>> = set
        .iter()
        .map(|(key, raw)| spans::Edit::Set(key, raw.as_slice().into()))
        .collect();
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

/// The plane's word on a rewrite it did not apply, in the `project` answer's view flags:
#[must_use]
pub fn rewrite_flags(arrived: &Arrived, rewrite: &[u8], applied: bool) -> u32 {
    if rewrite.is_empty() || applied || arrived.operation == OpVerb::CHAT {
        return 0;
    }
    PROJECT_REWRITE_NOT_APPLICABLE
}
