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

use crate::codec::drops::{self, Direction, Seam};
use crate::codec::proto_codec::RewriteOutcome;
use crate::codec::registry::{
    MAX_COMPLETION_TOKENS_SENTINEL, PROTO_BEDROCK, PROTO_OPENAI, PROTO_RESPONSES,
};
use crate::codec::wire::stage::wipe_string;
use crate::codec::wire::Raw;
use crate::sdk::ir::facts::{ContentItem, IrFacts, Shape, Slot};
use crate::sdk::operation::OpVerb;

use super::arrive::Arrived;
use super::attempt::stream_intent;
use super::{decl, handler_of};
use crate::codec::translate::TranslateCodec;

use crate::codec::ir::projection as raw;
pub(crate) use raw::max_tokens_for;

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

impl HookView {
    /// Wipe and empty every text of the prompt this view holds: the system field, each turn's text and
    /// the end user. The counts stand.
    pub(crate) fn wipe(&mut self) {
        for text in self.system.iter_mut().chain(self.end_user.iter_mut()) {
            wipe_string(text);
        }
        for (_, text) in &mut self.turns {
            wipe_string(text);
        }
    }
}

/// A view held while it is shown to core, its texts wiped on every path out of the call. A guard beside
/// [`HookView`] rather than its own `Drop`, which would forbid moving a field out of a view.
pub(crate) struct Shown(pub(crate) HookView);

impl Drop for Shown {
    fn drop(&mut self) {
        self.0.wipe();
    }
}

/// The operation's reader refused the body.
struct Unreadable;

/// The facts one read shows, and whether every prompt item was normalized ordinary text.
type ProjectionFacts = (Box<dyn IrFacts + Send + Sync>, bool);

/// [`read_facts`] as one attempt in the arrival's own dialect: a member the reader drops from many
/// items of one body warns once for its path, not once for each item.
fn facts(arrived: &Arrived) -> Result<Option<ProjectionFacts>, Unreadable> {
    let seam = Seam {
        direction: Direction::Request,
        ingress: arrived.dialect,
        egress: arrived.dialect,
    };
    drops::scope(seam, || read_facts(arrived)).0
}

/// The facts the operation's reader reads off `arrived`; `Ok(None)` when there is no reader or no
/// body to read.
fn read_facts(arrived: &Arrived) -> Result<Option<ProjectionFacts>, Unreadable> {
    let Some(handler) = handler_of(arrived) else {
        return Ok(None);
    };
    let doc = arrived.doc().filter(|doc| doc.raw().is_object());
    // The neutral facts walk intentionally omits media. Determine completeness on the concrete
    // normalized chat IR before taking that projection, using the same protocol reader once.
    if arrived.operation == OpVerb::CHAT {
        if let Some(doc) = doc {
            let value = doc.raw();
            if let Some(read) = crate::codec::proto_codec::with_reader(arrived.dialect, |reader| {
                reader.read_request_doc(doc).map(|request| {
                    use crate::codec::ir::{IrBlock, IrRole};
                    let complete = request.tools.is_empty()
                        && request.hosted_tools.is_empty()
                        && request.extra.keys().all(|key| {
                            (arrived.dialect == PROTO_OPENAI
                                && key == MAX_COMPLETION_TOKENS_SENTINEL
                                && value.member(key).is_none())
                                || (arrived.dialect == PROTO_RESPONSES && key == "model")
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
                            .all(|g| g.unmodelled(value).is_empty())
                        && !has_non_text_responses_input(arrived.dialect, value);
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
    let read = match doc {
        Some(doc) => handler.read_facts_doc(doc),
        None if arrived.body.is_empty() => return Ok(None),

        None => handler.read_facts(&arrived.body, &arrived.content_type),
    };
    read.map(|facts| Some((facts, false)))
        .map_err(|_| Unreadable)
}

/// Check the wire items as well as the normalized blocks. Structured items such as reasoning
/// with an empty summary can disappear entirely during normalization.
fn has_non_text_responses_input(dialect: &str, value: Raw<'_>) -> bool {
    if dialect != PROTO_RESPONSES {
        return false;
    }
    let Some(input) = value.member("input") else {
        return false;
    };
    if !input.is_array() {
        return false;
    }
    input.elems().any(|item| {
        if !item.is_object() {
            return true;
        }
        let [ty, role] = item.pick(["type", "role"]);
        if let Some(ty) = ty {
            let Some(ty) = ty.str() else {
                return true;
            };
            if !ty.is("message") {
                return !ty.is("input_text") && !ty.is("output_text");
            }
        }
        !role.and_then(Raw::str).is_some_and(|r| {
            r.is("user") || r.is("assistant") || r.is("system") || r.is("developer")
        })
    })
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

/// The prompt view of `ir`: the system slot's text, and one `(role, text)` entry per turn written
/// onto `turns` (the view's own list, empty on entry).
fn prompt(
    ir: &dyn IrFacts,
    has_tools: bool,
    turns: &mut Vec<(String, String)>,
) -> (Option<String>, bool) {
    let mut system = None;
    let mut complete = !has_tools;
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
                    // The role is written straight into the turn's own slot.
                    turns.push((String::new(), String::new()));
                    if let Some((role, _)) = turns.last_mut() {
                        role.push_str(item.author());
                    }
                }
                // Terminate each piece while building the final turn text. Even an empty
                // piece contributes its separator; unvisited gaps remain empty.
                let text = &mut turns[i].1;
                text.push_str(&piece);
                text.push('\n');
            }
        }
    }
    for (_, text) in turns.iter_mut() {
        // Only the final terminator is extra. Earlier ones separate the pieces,
        // including empty pieces and pieces that already end in a newline.
        let _ = text.pop();
    }
    (system.filter(|s| !s.is_empty()), complete)
}

fn declared_tool_count(body: Raw<'_>, dialect: &str) -> usize {
    use crate::codec::keys::{TOOLS, TOOL_CONFIG};
    if dialect == PROTO_BEDROCK {
        return body.at(&[TOOL_CONFIG, TOOLS]).map_or(0, |entries| {
            entries
                .elems()
                .filter(|entry| {
                    ["toolSpec", "systemTool"]
                        .iter()
                        .any(|key| entry.member(key).is_some_and(Raw::is_object))
                })
                .count()
        });
    }
    body.member(TOOLS).map_or(0, |tools| tools.elems().count())
}

/// Project one arrival for the hooks. Never fails.
#[must_use]
pub fn project(arrived: &Arrived) -> HookView {
    let body = arrived.intent_view();
    let stream = handler_of(arrived)
        .map(|h| stream_intent(h, body).wants_stream)
        .unwrap_or(false);
    let max_tokens = body.and_then(|v| max_tokens_for(v, arrived.dialect));
    let declared = body.map_or(0, |body| declared_tool_count(body, arrived.dialect));
    let read = match facts(arrived) {
        Ok(read) => read,

        Err(Unreadable) => {
            let raw = raw::raw_view_doc(arrived.doc(), arrived.dialect);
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
    let mut view = from_ir(&*ir, normalized_complete, stream);
    view.text_complete &= declared == 0;
    view.tool_count = view.tool_count.max(declared);
    view.max_tokens = max_tokens;
    view
}

/// Project a normalized request using the same conversation and shape for every hook.
pub(crate) fn from_ir(ir: &dyn IrFacts, normalized_complete: bool, stream: bool) -> HookView {
    let shape = ir.shape();
    // The turns are written straight into the view that carries them.
    let mut view = HookView::default();
    let (system, complete) = prompt(ir, shape.has_tools, &mut view.turns);
    view.text_complete = normalized_complete && complete && view.turns.len() == shape.turn_count;
    view.turn_count = shape.turn_count;
    view.text_chars = shape.text_chars;
    view.tool_count = shape.tool_count.max(usize::from(shape.has_tools));
    view.max_tokens = shape.max_tokens;
    view.stream = stream;
    view.system = system;
    view.end_user = ir.end_user().map(String::from);
    view
}

/// Apply a request-stage hook's rewrite to `arrived` in its own dialect: the dialect frames the
/// rewrite's messages (and tools) into its conversation container.
#[cfg(test)]
pub fn apply_rewrite(arrived: &mut Arrived, rewrite: &[u8]) -> Option<bytes::Bytes> {
    apply_rewrite_keeping(arrived, rewrite).map(|(bytes, _)| bytes)
}

/// [`apply_rewrite`], handing back the body it replaced (so a caller that may undo the rewrite keeps
/// the prior request without copying it). The hook's reply `{messages, tools}` is read where it
/// lies; the rewritten body is written as bytes and becomes the arrival's body, its tree (if a
/// reader still bridges) read from them on first need. `None` leaves `arrived` as it was.
pub fn apply_rewrite_keeping(
    arrived: &mut Arrived,
    rewrite: &[u8],
) -> Option<(bytes::Bytes, bytes::Bytes)> {
    let reply = crate::codec::proto_codec::serde_document(rewrite)?;
    let [messages, tools] = reply.pick([
        crate::describe::REWRITE_MESSAGES,
        crate::describe::REWRITE_TOOLS,
    ]);
    if !messages.is_some_and(|items| items.is_array() && items.elems().next().is_some()) {
        return None;
    }
    let dialect = decl(arrived.dialect).and_then(|d| d.dialect())?;
    let doc = arrived.doc()?;
    // The rewritten body is written on the thread's stage, then copied once into the bytes the
    // arrival keeps. `None`: refused; `Some(None)`: unchanged.
    let written = crate::codec::wire::stage::with_stage(|out| {
        match dialect.rewrite_ingress_body_into(doc, messages, tools, out) {
            RewriteOutcome::Refused => None,
            RewriteOutcome::Unchanged => Some(None),
            RewriteOutcome::Written => Some(Some(bytes::Bytes::copy_from_slice(out))),
        }
    })?;
    match written {
        None => Some((arrived.body.clone(), arrived.body.clone())),
        Some(bytes) => {
            let prior = arrived.replace_body(bytes.clone());
            Some((bytes, prior))
        }
    }
}
