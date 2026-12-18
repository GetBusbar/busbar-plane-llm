use crate::codec::ir::{
    caller::{self, ClientStream},
    cells::CodecHost,
    protocol::IrError,
    *,
};
use agui_sdk::{
    event::*,
    ids::ToolCallId,
    lifecycle::RunFinishedOutcome,
    reasoning::{EncryptedValueSubtype, ReasoningRole},
    text::TextMessageRole,
    usage::TokenUsage,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default, Clone)]
pub(super) struct Stream {
    thread: String,
    run: String,
    parent: Option<String>,
    model: Option<String>,
    started: bool,
    terminal: bool,
    blocks: BTreeMap<usize, IrBlockMeta>,
    /// The messageId of the run's latest text message, a later tool call's parent.
    text: Option<String>,
    pending: Vec<ToolCallId>,
    usage: Option<TokenUsage>,
    reason: Option<IrStopReason>,
}

// ARCH-04: AG-UI token counters are nonnegative, JSON-safe integers.
fn safe(n: u64) -> Option<u64> {
    if n < (1u64 << 53) {
        Some(n)
    } else {
        caller::dropped("usage.tokens");
        None
    }
}

fn count(ir: &IrUsage, key: &str, legacy: Option<u64>) -> Option<u64> {
    let Some(exact) = &ir.detail.exact_counts else {
        return legacy.and_then(safe);
    };
    let n = usage_count::exact_class(exact, key)?.micros();
    if n % 1_000_000 != 0 {
        caller::dropped("usage.non_integer_tokens");
        return None;
    }
    u64::try_from(n / 1_000_000).ok().and_then(safe)
}

fn usage(ir: &IrUsage, model: Option<&str>) -> Option<TokenUsage> {
    if ir == &IrUsage::default() {
        return None;
    }
    let mut u = TokenUsage::default();
    u.model = model.map(str::to_owned);
    u.cached_input_tokens = count(ir, "cache_read", ir.cache_read_input_tokens);
    u.cache_write_input_tokens = count(ir, "cache_write", ir.cache_creation_input_tokens);
    u.input_tokens = count(ir, "input", Some(ir.input_tokens)).and_then(|n| {
        let class = open_class::TOOL_USE_PROMPT_TOKENS_CLASS;
        if ir.detail.token_count_refusals.tool_use {
            return None;
        }
        let tool = if ir.has_exact_count(class) || ir.detail.tool_use_prompt_tokens.is_some() {
            count(ir, class, ir.detail.tool_use_prompt_tokens)?
        } else {
            0
        };
        safe(
            n + u.cached_input_tokens.unwrap_or(0) + u.cache_write_input_tokens.unwrap_or(0) + tool,
        )
    });
    u.output_tokens = count(ir, "output", Some(ir.output_tokens));
    u.total_tokens = u
        .input_tokens
        .zip(u.output_tokens)
        .and_then(|(i, o)| safe(i + o));
    u.reasoning_tokens = ir.detail.reasoning_tokens.and_then(safe).filter(|n| {
        if u.output_tokens.is_some_and(|output| *n > output) {
            caller::dropped("usage.reasoning_tokens");
            false
        } else {
            true
        }
    });
    Some(u)
}

/// The AG-UI messageId of the text block at `index` of run `run`.
fn text_id(run: &str, index: usize) -> String {
    format!("{run}-assistant-{index}")
}

impl Stream {
    fn events(&mut self, ev: &IrStreamEvent) -> Vec<Event> {
        let mut events = Vec::new();
        if self.terminal {
            return events;
        }
        if !self.started && !matches!(ev, IrStreamEvent::Error(_)) {
            self.started = true;
            let mut e = RunStarted::new(self.thread.as_str(), self.run.as_str())
                .with_protocol_version("1.0");
            if let Some(p) = &self.parent {
                e = e.with_parent_run_id(p.as_str());
            }
            events.push(Event::RunStarted(e));
        }
        match ev {
            IrStreamEvent::MessageStart {
                model,
                usage: reported,
                ..
            } => {
                self.model.clone_from(model);
                self.usage = reported.as_ref().and_then(|u| usage(u, model.as_deref()));
            }
            IrStreamEvent::BlockStart { index, block, .. } => {
                let reasoning = format!("{}-reasoning-{index}", self.run);
                match block {
                    IrBlockMeta::Text => {
                        // Each text block is its own message: a run of several (citations split
                        // text; text sits around a tool or server-tool block) never repeats an id.
                        let text = text_id(&self.run, *index);
                        events.push(Event::TextMessageStart(
                            TextMessageStart::new(text.as_str())
                                .with_role(TextMessageRole::Assistant),
                        ));
                        self.text = Some(text);
                    }
                    IrBlockMeta::Thinking { .. } | IrBlockMeta::RedactedThinking => {
                        events.push(Event::ReasoningStart(ReasoningStart::new(
                            reasoning.as_str(),
                        )));
                        events.push(Event::ReasoningMessageStart(ReasoningMessageStart::new(
                            reasoning,
                            ReasoningRole::Reasoning,
                        )));
                    }
                    IrBlockMeta::ToolUse { id, name } => {
                        self.pending.push(ToolCallId::new(id.as_str()));
                        let mut start = ToolCallStart::new(id.as_str(), name.as_str());
                        if let Some(parent) = &self.text {
                            start = start.with_parent_message_id(parent.as_str());
                        }
                        events.push(Event::ToolCallStart(start));
                    }
                    IrBlockMeta::Image => (),
                }
                self.blocks.insert(*index, block.clone());
            }
            IrStreamEvent::BlockDelta { index, delta } => {
                let reasoning = format!("{}-reasoning-{index}", self.run);
                match delta {
                    IrDelta::TextDelta(s) if !s.is_empty() => {
                        events.push(Event::TextMessageContent(TextMessageContent::new(
                            text_id(&self.run, *index),
                            s.as_str(),
                        )))
                    }
                    IrDelta::ThinkingDelta(s) if !s.is_empty() => {
                        events.push(Event::ReasoningMessageContent(
                            ReasoningMessageContent::new(reasoning, s.as_str()),
                        ))
                    }
                    IrDelta::InputJsonDelta(s) if !s.is_empty() => {
                        if let Some(IrBlockMeta::ToolUse { id, .. }) = self.blocks.get(index) {
                            events.push(Event::ToolCallArgs(ToolCallArgs::new(
                                id.as_str(),
                                s.as_str(),
                            )));
                        }
                    }
                    IrDelta::SignatureDelta(s) | IrDelta::RedactedReasoningDelta(s) => {
                        let (kind, id) = match self.blocks.get(index) {
                            Some(IrBlockMeta::ToolUse { id, .. }) => {
                                (EncryptedValueSubtype::ToolCall, id.clone())
                            }
                            _ => (EncryptedValueSubtype::Message, reasoning),
                        };
                        events.push(Event::ReasoningEncryptedValue(
                            ReasoningEncryptedValue::new(kind, id, s.as_str()),
                        ));
                    }
                    IrDelta::CitationsDelta(cs) => {
                        for c in cs {
                            events.push(Event::Custom(Custom::new("busbar.citation",json!({"url":c.url,"title":c.title,"text":c.cited_text,"start":c.start_index,"end":c.end_index,"documentIndex":c.document_index,"fileId":c.file.as_ref().map(|f|&f.file_id)}))));
                        }
                    }
                    IrDelta::MediaDelta(b) => {
                        if let Some((url, mime)) = caller::media_url(b) {
                            events.push(Event::Custom(Custom::new(
                                "busbar.file",
                                json!({"url":url,"mediaType":mime}),
                            )));
                        } else {
                            caller::dropped("media.source");
                        }
                    }
                    IrDelta::LogprobsDelta(_) => caller::dropped("logprobs"),
                    _ => (),
                }
            }
            IrStreamEvent::BlockStop { index } => match self.blocks.remove(index) {
                Some(IrBlockMeta::Text) => events.push(Event::TextMessageEnd(TextMessageEnd::new(
                    text_id(&self.run, *index),
                ))),
                Some(IrBlockMeta::Thinking { .. } | IrBlockMeta::RedactedThinking) => {
                    let id = format!("{}-reasoning-{index}", self.run);
                    events.push(Event::ReasoningMessageEnd(ReasoningMessageEnd::new(
                        id.as_str(),
                    )));
                    events.push(Event::ReasoningEnd(ReasoningEnd::new(id)));
                }
                Some(IrBlockMeta::ToolUse { id, .. }) => {
                    events.push(Event::ToolCallEnd(ToolCallEnd::new(id)))
                }
                _ => (),
            },
            IrStreamEvent::MessageDelta {
                stop_reason,
                usage: reported,
                stop_detail,
                stop_sequence,
            } => {
                if stop_reason.is_some() {
                    self.reason = *stop_reason;
                }
                if let Some(u) = usage(reported, self.model.as_deref()) {
                    self.usage = Some(u);
                }
                if stop_detail.is_some() || stop_sequence.is_some() {
                    caller::dropped("stop_detail");
                }
            }
            IrStreamEvent::MessageStop => {
                self.terminal = true;
                if matches!(
                    self.reason,
                    Some(IrStopReason::PauseTurn | IrStopReason::Error)
                ) {
                    events.push(Event::RunError(
                        RunError::new("the model did not complete the run")
                            .with_usage(self.usage.take()),
                    ));
                } else {
                    let outcome = if self.pending.is_empty() {
                        RunFinishedOutcome::success()
                    } else {
                        RunFinishedOutcome::success_with_pending(std::mem::take(&mut self.pending))
                    };
                    if self.reason.is_some_and(|r| {
                        !matches!(r, IrStopReason::ToolUse | IrStopReason::EndTurn)
                    }) {
                        caller::dropped("stop_reason");
                    }
                    let mut finish = RunFinished::new(self.thread.as_str(), self.run.as_str())
                        .with_outcome(outcome);
                    if let Some(u) = self.usage.take() {
                        finish = finish.with_usage([u]);
                    }
                    events.push(Event::RunFinished(finish));
                }
            }
            IrStreamEvent::Error(e) => {
                self.terminal = true;
                let mut error = RunError::new(
                    e.provider_signal
                        .as_deref()
                        .unwrap_or("upstream stream error"),
                );
                if let Some(u) = self.usage.take() {
                    error = error.with_usage([u]);
                }
                events.push(Event::RunError(error));
            }
        }
        events
    }
}

impl ClientStream for Stream {
    const NAME: &'static str = super::NAME;
    fn read(body: &Value) -> Result<IrRequest, IrError> {
        super::reader::read(body)
    }
    fn echo(&mut self, v: &Value) {
        self.thread = v["threadId"].as_str().unwrap_or_default().into();
        self.run = v["runId"].as_str().unwrap_or_default().into();
        self.parent = v["parentRunId"].as_str().map(str::to_owned);
    }
    fn frames(&mut self, _: &dyn CodecHost, ev: &IrStreamEvent) -> Result<Vec<Value>, IrError> {
        // Every tool start is one pending id in the run's single RUN_FINISHED frame: bounded as
        // every other writer bounds a stream's blocks.
        if !self.terminal
            && self.pending.len() >= crate::codec::ir::MAX_STREAM_BLOCKS
            && matches!(
                ev,
                IrStreamEvent::BlockStart {
                    block: IrBlockMeta::ToolUse { .. },
                    ..
                }
            )
        {
            return Err(caller::invalid(
                "tool calls exceeded the stream block limit",
            ));
        }
        self.events(ev)
            .into_iter()
            .map(|e| serde_json::to_value(e).map_err(|e| caller::invalid(e.to_string())))
            .collect()
    }
    fn rewrite(
        obj: &mut serde_json::Map<String, Value>,
        messages: &[Value],
        tools: &[Value],
    ) -> bool {
        caller::rewrite_prompt(
            obj,
            messages,
            tools,
            |i, role, text| json!({"id":format!("rewrite-{i}"),"role":role,"content":text}),
        )
    }
}
