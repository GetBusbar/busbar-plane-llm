// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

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

/// One entry borrowed from the IR.
#[derive(Serialize)]
struct Document<'a, A: Serialize + ?Sized> {
    /// The model's refusal text, its refusal blocks (or deltas) in order.
    refusal: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    thinking: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_transcript: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    citations: Vec<Citation<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    server_tool_results: Vec<ServerTool<'a>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    tool_call_open: bool,

    /// The assistant's answered text, its text blocks (or deltas) in order.
    text: &'a str,
    /// The tool calls the model asked for, in order.
    tool_calls: Vec<ToolCall<'a, A>>,
}

#[derive(Serialize)]
struct Citation<'a> {
    text: Option<&'a str>,
    title: Option<&'a str>,
    url: Option<&'a str>,
    raw: Option<&'a serde_json::Value>,
}

impl<'a> From<&'a crate::codec::ir::IrCitation> for Citation<'a> {
    fn from(c: &'a crate::codec::ir::IrCitation) -> Self {
        Self {
            text: c.cited_text.as_deref(),
            title: c.title.as_deref(),
            url: c.url.as_deref(),
            raw: c.raw.as_ref(),
        }
    }
}

#[derive(Serialize)]
struct SearchResult<'a> {
    url: &'a str,
    title: Option<&'a str>,
    snippet: Option<&'a str>,
}

#[derive(Serialize)]
struct ServerTool<'a> {
    kind: &'static str,
    call_id: Option<&'a str>,
    status: Option<&'a str>,
    results: Vec<SearchResult<'a>>,
}

/// One tool call the model asked for:
/// its name and its arguments (a whole answer's parsed arguments; a
/// stream's argument text, the delta it stated since the last entry).
#[derive(Serialize)]
struct ToolCall<'a, A: Serialize + ?Sized> {
    arguments: &'a A,
    name: &'a str,
}

/// `doc` as one sequence entry (RS, the JSON object, LF); `None` when it cannot be serialized: the plane
/// then states no OUTPUT, and core's output gate refuses the answer (fail closed).
fn entry<A: Serialize + ?Sized>(doc: &Document<'_, A>) -> Option<Vec<u8>> {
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
    let mut thinking = String::new();
    let mut citations = Vec::new();
    let mut server_tool_results = Vec::new();
    let audio_transcript = ir.audio.as_ref().and_then(|a| a.transcript.as_deref());
    if ir.audio.as_ref().is_some_and(|a| a.data.is_some()) {
        return None;
    }
    let mut tool_calls = Vec::new();

    for block in &ir.content {
        if let IrBlock::Text { citations: cs, .. } = block {
            citations.extend(cs.iter().map(Citation::from));
        }
        match block {
            IrBlock::Thinking {
                text,
                redacted: false,
                ..
            } => thinking.push_str(text),
            IrBlock::HostedToolRecord {
                call_id,
                status,
                results,
                ..
            } => server_tool_results.push(ServerTool {
                kind: "web_search",
                call_id: call_id.as_deref(),
                status: status.as_deref(),
                results: results
                    .iter()
                    .map(|r| SearchResult {
                        url: &r.url,
                        title: r.title.as_deref(),
                        snippet: r.snippet.as_deref(),
                    })
                    .collect(),
            }),

            IrBlock::Text {
                text: t,
                refusal: true,
                ..
            } => refusal.push_str(t),
            IrBlock::Text { text: t, .. } => text.push_str(t),
            IrBlock::ToolUse { name, input, .. } => tool_calls.push(ToolCall {
                arguments: serde_json::from_slice::<&serde_json::value::RawValue>(
                    input.canon().bytes(),
                )
                .ok()?,
                name,
            }),
            _ => return None,
        }
    }
    entry(&Document {
        refusal: &refusal,
        thinking: &thinking,
        audio_transcript,
        citations,
        server_tool_results,
        tool_call_open: false,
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
    Tool {
        name: String,
        arguments: String,
    },
    /// Plaintext reasoning is screened separately from the answer.
    Thinking,
    Other,
}

/// A document and the tool state after the IR events it describes.
#[derive(Debug)]
pub struct Entry {
    pub bytes: Vec<u8>,
    pub open: bool,
    pub unread: bool,
}

impl Entry {
    pub(super) fn complete(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            open: false,
            unread: false,
        }
    }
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
/// retains a tool's name and argument fragments until its matching stop validates the whole input.
#[derive(Debug, Default)]
pub struct StreamFacts {
    blocks: BTreeMap<usize, Block>,
    refusal: String,
    text: String,
    calls: Vec<CallDelta>,
    thinking: String,
    citations: Vec<crate::codec::ir::IrCitation>,
    unread: bool,
    invalid_tool: bool,
    argument_bytes: usize,
}

impl StreamFacts {
    /// The caller would receive content the IR cannot describe. This remains unread through END.
    pub fn mark_unread(&mut self) {
        self.unread = true;
        self.invalid_tool |= self.has_tool();
    }

    /// A terminal frame cannot supply the missing stop of a tool block.
    pub fn observe_terminal(&mut self) {
        if self.has_tool() {
            self.mark_unread();
        }
    }

    fn has_tool(&self) -> bool {
        self.blocks
            .values()
            .any(|b| matches!(b, Block::Tool { .. }))
    }

    /// Read one IR event of the answer.
    pub fn observe(&mut self, ev: &IrStreamEvent) {
        if self.invalid_tool {
            return;
        }
        match ev {
            IrStreamEvent::BlockStart {
                index,
                block,
                refusal,
            } => {
                if self.blocks.contains_key(index) {
                    self.mark_unread();
                    self.invalid_tool |= matches!(block, IrBlockMeta::ToolUse { .. });
                    return;
                }
                let kind = match block {
                    IrBlockMeta::Text if *refusal => Block::Refusal,
                    IrBlockMeta::Text => Block::Text,
                    IrBlockMeta::ToolUse { name, .. } => {
                        // The call is a fact as soon as it is named, before any argument.
                        self.call(*index, name);
                        self.invalid_tool |= self.unread;
                        Block::Tool {
                            name: name.clone(),
                            arguments: String::new(),
                        }
                    }
                    IrBlockMeta::Thinking { .. } => Block::Thinking,
                    IrBlockMeta::Image | IrBlockMeta::RedactedThinking => {
                        self.mark_unread();
                        Block::Other
                    }
                };
                self.blocks.insert(*index, kind);
            }
            IrStreamEvent::BlockDelta { index, delta } => match (delta, self.blocks.get_mut(index))
            {
                (IrDelta::TextDelta(t), Some(Block::Refusal)) => self.refusal.push_str(t),
                (IrDelta::TextDelta(t), Some(Block::Text) | None) => self.text.push_str(t),
                (IrDelta::InputJsonDelta(fragment), Some(Block::Tool { name, arguments })) => {
                    if fragment.len()
                        > busbar_plugin_abi::plane::MAX_CONTENT.saturating_sub(self.argument_bytes)
                    {
                        self.mark_unread();
                        return;
                    }
                    self.argument_bytes += fragment.len();
                    arguments.push_str(fragment);
                    let name = name.clone();
                    self.call(*index, &name).push_str(fragment);
                }
                (IrDelta::InputJsonDelta(_), _) => {
                    self.unread = true;
                    self.invalid_tool = true;
                }
                (IrDelta::ThinkingDelta(t), Some(Block::Thinking)) => self.thinking.push_str(t),
                (IrDelta::CitationsDelta(cs), _) => self.citations.extend(cs.iter().cloned()),
                (IrDelta::SignatureDelta(_), Some(Block::Thinking)) => {}
                _ => self.mark_unread(),
            },
            IrStreamEvent::BlockStop { index } => {
                match self.blocks.remove(index) {
                    Some(Block::Tool { arguments, .. }) => {
                        self.argument_bytes -= arguments.len();
                        // A block with no deltas keeps its empty input object.
                        if !arguments.is_empty()
                            && crate::codec::wire::document(arguments.as_bytes()).is_err()
                        {
                            self.invalid_tool = true;
                            self.unread = true;
                        }
                    }
                    None => self.mark_unread(),
                    Some(_) => {}
                }
            }
            IrStreamEvent::Error(_) | IrStreamEvent::MessageStop => self.observe_terminal(),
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
    pub fn take_entry(&mut self) -> Option<Entry> {
        let open = self.invalid_tool || self.has_tool();
        let doc = (!self.unread || open)
            .then(|| {
                entry(&Document {
                    thinking: &self.thinking,
                    audio_transcript: None,
                    citations: self.citations.iter().map(Citation::from).collect(),
                    server_tool_results: Vec::new(),
                    tool_call_open: open,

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
                })
            })
            .flatten();
        self.thinking.clear();
        self.citations.clear();
        self.refusal.clear();
        self.text.clear();
        self.calls.clear();
        doc.map(|bytes| Entry {
            bytes,
            open,
            unread: self.unread,
        })
    }
}
