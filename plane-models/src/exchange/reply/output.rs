//! OUTPUT-GATE: the models plane's OUTPUT document, what an attempt ANSWERED as an output gate reads it.
//!
//! Built from the answer's IR ([`IrResponse`], or the [`IrStreamEvent`]s of a stream), never from dialect
//! bytes, on a same-dialect relay too (the owner's IR rule): the assistant text, the refusal text and every
//! tool call (name, arguments). Only a unit whose request carried RQ_OUTPUT keeps it; every other unit
//! builds nothing.
//!
//! The document is a JSON text sequence (RFC 7464): each entry is RS, one JSON object, LF. A whole answer
//! states one entry with its END. A streamed answer states one entry with every answer that carries client
//! records, the facts of those records (the delta since its last entry); core gates a window as the
//! concatenation of its entries, which is itself a sequence of this type.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::codec::ir::{IrBlock, IrBlockMeta, IrDelta, IrResponse, IrStreamEvent};

/// The name of the output document this plane states as OUTPUT (describe D_OUTPUT_CONTENT_TYPE): a JSON
/// text sequence of [`Document`] entries.
pub const CONTENT_TYPE: &str = "llm.output+json-seq";

/// RFC 7464 record separator, the start of every sequence entry.
const RS: u8 = 0x1E;

/// One entry, borrowed from the IR; members in key order (the plane's JSON writer orders them).
#[derive(Serialize)]
struct Document<'a, A: Serialize> {
    /// The model's refusal text, its refusal blocks (or deltas) in order.
    refusal: &'a str,
    /// The assistant's answered text, its text blocks (or deltas) in order.
    text: &'a str,
    /// The tool calls the model asked for, in order.
    tool_calls: Vec<ToolCall<'a, A>>,
}

/// One tool call the model asked for: its name and its arguments (a whole answer's parsed arguments; a
/// stream's argument text, the delta it stated since the last entry).
#[derive(Serialize)]
struct ToolCall<'a, A: Serialize> {
    arguments: &'a A,
    name: &'a str,
}

/// `doc` as one sequence entry (RS, the JSON object, LF); `None` when it cannot be serialized: the plane
/// then states no OUTPUT, and core's output gate refuses the answer (fail closed).
fn entry<A: Serialize>(doc: &Document<'_, A>) -> Option<Vec<u8>> {
    let mut out = vec![RS];
    crate::codec::json::legacy::write_into(&mut out, doc);
    (out.len() > 1).then(|| {
        out.push(b'\n');
        out
    })
}

/// The OUTPUT document of one whole answer, one entry:
/// `RS {"refusal": .., "text": .., "tool_calls": [{"arguments": .., "name": ..}]} LF`.
#[must_use]
pub fn document(ir: &IrResponse) -> Option<Vec<u8>> {
    let (mut refusal, mut text) = (String::new(), String::new());
    let mut tool_calls = Vec::new();
    for block in &ir.content {
        match block {
            IrBlock::Text {
                text: t,
                refusal: true,
                ..
            } => refusal.push_str(t),
            IrBlock::Text { text: t, .. } => text.push_str(t),
            IrBlock::ToolUse { name, input, .. } => tool_calls.push(ToolCall {
                arguments: input,
                name,
            }),
            _ => {}
        }
    }
    entry(&Document {
        refusal: &refusal,
        text: &text,
        tool_calls,
    })
}

/// What an open stream block states.
#[derive(Debug)]
enum Block {
    Text,
    Refusal,
    /// A tool call, by name.
    Tool(String),
    /// Reasoning, media: not part of the output document (as in a whole answer).
    Other,
}

/// One tool call's facts since the last entry: the stream block it is, its name, its argument text.
#[derive(Debug)]
struct CallDelta {
    index: usize,
    name: String,
    arguments: String,
}

/// OUTPUT-GATE, a streamed answer: the facts its IR events stated since the last entry, kept only on a unit
/// an output gate screens. Allocate, use, release: each [`StreamFacts::take_entry`] hands the delta on and
/// keeps only the open blocks' kinds (a tool block's name, stated again with each of its argument deltas so
/// a window reads alone).
#[derive(Debug, Default)]
pub struct StreamFacts {
    blocks: BTreeMap<usize, Block>,
    refusal: String,
    text: String,
    calls: Vec<CallDelta>,
}

impl StreamFacts {
    /// Read one IR event of the answer.
    pub fn observe(&mut self, ev: &IrStreamEvent) {
        match ev {
            IrStreamEvent::BlockStart {
                index,
                block,
                refusal,
            } => {
                let kind = match block {
                    IrBlockMeta::Text if *refusal => Block::Refusal,
                    IrBlockMeta::Text => Block::Text,
                    IrBlockMeta::ToolUse { name, .. } => {
                        // The call is a fact as soon as it is named, before any argument.
                        self.call(*index, name);
                        Block::Tool(name.clone())
                    }
                    _ => Block::Other,
                };
                self.blocks.insert(*index, kind);
            }
            IrStreamEvent::BlockDelta { index, delta } => match (delta, self.blocks.get(index)) {
                (IrDelta::TextDelta(t), Some(Block::Refusal)) => self.refusal.push_str(t),
                (IrDelta::TextDelta(t), Some(Block::Text) | None) => self.text.push_str(t),
                (IrDelta::InputJsonDelta(arguments), Some(Block::Tool(name))) => {
                    let name = name.clone();
                    self.call(*index, &name).push_str(arguments);
                }
                _ => {}
            },
            IrStreamEvent::BlockStop { index } => {
                self.blocks.remove(index);
            }
            _ => {}
        }
    }

    /// The argument text of the call at stream block `index` in this delta, opened if it is not the last.
    fn call(&mut self, index: usize, name: &str) -> &mut String {
        if self.calls.last().is_none_or(|c| c.index != index) {
            self.calls.push(CallDelta {
                index,
                name: name.to_owned(),
                arguments: String::new(),
            });
        }
        let last = self.calls.len() - 1;
        &mut self.calls[last].arguments
    }

    /// The facts stated since the last entry as one sequence entry (an empty delta included: every answer
    /// that carries client records states one), and forget them.
    pub fn take_entry(&mut self) -> Option<Vec<u8>> {
        let doc = entry(&Document {
            refusal: &self.refusal,
            text: &self.text,
            tool_calls: self
                .calls
                .iter()
                .map(|c| ToolCall {
                    arguments: &c.arguments,
                    name: &c.name,
                })
                .collect(),
        });
        self.refusal.clear();
        self.text.clear();
        self.calls.clear();
        doc
    }
}

/// The OUTPUT document of a whole chat answer relayed byte for byte within one dialect: its `body` is read
/// into the models IR by `dialect`'s reader (as an answer taken whole is), and the document is built from
/// that IR, never from the dialect's bytes. `None` when the operation has no models IR or the body does not
/// read: the plane then states no OUTPUT, and core's output gate refuses the answer (fail closed).
#[must_use]
pub fn of_body(
    host: &dyn crate::codec::cells::CodecHost,
    dialect: &str,
    operation: crate::sdk::operation::OpVerb,
    body: &[u8],
) -> Option<Vec<u8>> {
    if operation != crate::sdk::operation::OpVerb::CHAT {
        return None;
    }
    let mut value = crate::codec::json::legacy::parse::<serde_json::Value>(body).ok()?;
    if dialect == "responses" {
        crate::codec::openai_responses::tool_usage::mask_ambiguous(body, &mut value);
    }
    crate::codec::proto_codec::with_reader(dialect, |reader| {
        reader.read_response(host, &value).ok()
    })
    .flatten()
    .and_then(|ir| document(&ir))
}
