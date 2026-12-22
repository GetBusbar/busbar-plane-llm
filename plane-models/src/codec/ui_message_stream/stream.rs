use crate::codec::ir::{
    caller::{self, ClientStream},
    cells::{CodecHost, TRANSLATE_BODY_MAX_BYTES_DEFAULT},
    protocol::IrError,
    *,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone)]
enum Part {
    Text,
    Reasoning {
        metadata: Value,
    },
    Tool {
        id: String,
        name: String,
        args: String,
        signature: Option<String>,
    },
}
#[derive(Default, Clone)]
pub(super) struct Stream {
    message: Option<String>,
    prefix: String,
    parts: BTreeMap<usize, Part>,
    sources: usize,
    reason: Option<IrStopReason>,
    terminal: bool,
    cap: Option<usize>,
    retained: usize,
}

fn reason(r: Option<IrStopReason>) -> &'static str {
    match r {
        Some(IrStopReason::EndTurn | IrStopReason::StopSequence) => "stop",
        Some(IrStopReason::MaxTokens) => "length",
        Some(IrStopReason::Safety | IrStopReason::Refusal) => "content-filter",
        Some(IrStopReason::ToolUse) => "tool-calls",
        _ => "other",
    }
}

impl Stream {
    fn start(&mut self, host: &dyn CodecHost, frames: &mut Vec<Value>) -> Result<(), IrError> {
        let mut bytes = [0u8; 16];
        if !host.fill_entropy(&mut bytes) {
            return Err(proto_codec::entropy_error());
        }
        self.prefix = format!("{:032x}", u128::from_be_bytes(bytes));
        frames.push(
            json!({"type":"start","messageId":self.message.as_deref().unwrap_or(&self.prefix)}),
        );
        frames.push(json!({"type":"start-step"}));
        Ok(())
    }
    fn delta(
        &mut self,
        index: usize,
        delta: &IrDelta,
        frames: &mut Vec<Value>,
    ) -> Result<(), IrError> {
        let id = format!("{}-{index}", self.prefix);
        match delta {
            IrDelta::TextDelta(s) => frames.push(json!({"type":"text-delta","id":id,"delta":s})),
            IrDelta::ThinkingDelta(s) => {
                frames.push(json!({"type":"reasoning-delta","id":id,"delta":s}))
            }
            IrDelta::InputJsonDelta(s) => {
                if let Some(Part::Tool { id, args, .. }) = self.parts.get_mut(&index) {
                    if s.len()
                        > self
                            .cap
                            .unwrap_or(TRANSLATE_BODY_MAX_BYTES_DEFAULT)
                            .saturating_sub(self.retained)
                    {
                        return Err(caller::invalid("tool input exceeded the translation limit"));
                    }
                    args.push_str(s);
                    self.retained += s.len();
                    frames.push(
                        json!({"type":"tool-input-delta","toolCallId":id,"inputTextDelta":s}),
                    );
                }
            }
            IrDelta::SignatureDelta(s) | IrDelta::RedactedReasoningDelta(s) => {
                match self.parts.get_mut(&index) {
                    Some(Part::Reasoning { metadata }) => {
                        let key = if matches!(delta, IrDelta::SignatureDelta(_)) {
                            "signature"
                        } else {
                            "redacted"
                        };
                        metadata[key] = Value::String(s.clone());
                    }
                    Some(Part::Tool { signature, .. }) => *signature = Some(s.clone()),
                    _ => caller::dropped("signature"),
                }
            }
            IrDelta::CitationsDelta(citations) => {
                for c in citations {
                    let sid = format!("{}-source-{}", self.prefix, self.sources);
                    self.sources += 1;
                    if let Some(url) = &c.url {
                        let mut source = json!({"type":"source-url","sourceId":sid,"url":url});
                        if let Some(title) = &c.title {
                            source["title"] = title.clone().into();
                        }
                        frames.push(source);
                    } else if c.file.is_some() || c.document_index.is_some() || c.title.is_some() {
                        let filename = c.file.as_ref().and_then(|f| f.filename.as_deref());
                        let mut source = json!({"type":"source-document","sourceId":sid,"mediaType":"application/octet-stream","title":c.title.as_deref().or(filename).unwrap_or("Document")});
                        if let Some(name) = filename {
                            source["filename"] = name.into();
                        }
                        frames.push(source);
                    } else {
                        caller::dropped("citation");
                    }
                }
            }
            IrDelta::MediaDelta(block) => {
                if let Some((url, mime)) = caller::media_url(block) {
                    frames.push(json!({"type":"file","url":url,"mediaType":mime}));
                } else {
                    caller::dropped("media.source");
                }
            }
            IrDelta::LogprobsDelta(_) => caller::dropped("logprobs"),
        }
        Ok(())
    }
    fn close(&mut self, index: usize, frames: &mut Vec<Value>) {
        let id = format!("{}-{index}", self.prefix);
        match self.parts.remove(&index) {
            Some(Part::Text) => frames.push(json!({"type":"text-end","id":id})),
            Some(Part::Reasoning { metadata }) => {
                let mut end = json!({"type":"reasoning-end","id":id});
                if !metadata.is_null() {
                    end["providerMetadata"] = json!({"busbar":metadata});
                }
                frames.push(end);
            }
            Some(Part::Tool {
                id,
                name,
                args,
                signature,
            }) => {
                self.retained -= args.len();
                // A call without arguments may stream none at all: that is the empty object.
                let text = if args.trim().is_empty() {
                    "{}"
                } else {
                    args.as_str()
                };
                let mut chunk = match serde_json::from_str::<Value>(text) {
                    Ok(input) => {
                        json!({"type":"tool-input-available","toolCallId":id,"toolName":name,"input":input})
                    }
                    Err(_) => {
                        json!({"type":"tool-input-error","toolCallId":id,"toolName":name,"input":args,"errorText":"model returned invalid JSON arguments"})
                    }
                };
                if let Some(signature) = signature {
                    chunk["providerMetadata"] = json!({"busbar":{"signature":signature}});
                }
                frames.push(chunk);
            }
            None => (),
        }
    }
}

impl ClientStream for Stream {
    const NAME: &'static str = super::NAME;
    fn read(body: &Value) -> Result<IrRequest, IrError> {
        super::reader::read(body)
    }
    fn echo(&mut self, body: &Value) {
        self.message = body["messages"]
            .as_array()
            .and_then(|a| a.last())
            .filter(|m| m["role"] == "assistant")
            .and_then(|m| m["id"].as_str())
            .map(str::to_owned);
    }
    fn limit(&mut self, cap: usize) {
        self.cap = Some(cap);
    }
    fn frames(&mut self, host: &dyn CodecHost, ev: &IrStreamEvent) -> Result<Vec<Value>, IrError> {
        let mut frames = Vec::new();
        if self.terminal {
            return Ok(frames);
        }
        if self.prefix.is_empty() && !matches!(ev, IrStreamEvent::Error(_)) {
            self.start(host, &mut frames)?;
        }
        match ev {
            IrStreamEvent::MessageStart { usage, .. } => {
                if usage.is_some() {
                    caller::dropped("usage");
                }
            }
            IrStreamEvent::BlockStart { index, block, .. } => {
                let id = format!("{}-{index}", self.prefix);
                let part = match block {
                    IrBlockMeta::Text => {
                        frames.push(json!({"type":"text-start","id":id}));
                        Part::Text
                    }
                    IrBlockMeta::Thinking { .. } | IrBlockMeta::RedactedThinking => {
                        frames.push(json!({"type":"reasoning-start","id":id}));
                        Part::Reasoning {
                            metadata: Value::Null,
                        }
                    }
                    IrBlockMeta::ToolUse { id, name } => {
                        frames.push(
                            json!({"type":"tool-input-start","toolCallId":id,"toolName":name}),
                        );
                        Part::Tool {
                            id: id.clone(),
                            name: name.clone(),
                            args: String::new(),
                            signature: None,
                        }
                    }
                    IrBlockMeta::Image => return Ok(frames),
                };
                // A start that reopens an open tool part releases what that part held.
                if let Some(Part::Tool { args, .. }) = self.parts.insert(*index, part) {
                    self.retained -= args.len();
                }
            }
            IrStreamEvent::BlockDelta { index, delta } => self.delta(*index, delta, &mut frames)?,
            IrStreamEvent::BlockStop { index } => self.close(*index, &mut frames),
            IrStreamEvent::MessageDelta {
                stop_reason,
                usage,
                stop_detail,
                stop_sequence,
            } => {
                if usage != &IrUsage::default() {
                    caller::dropped("usage");
                }
                if stop_reason.is_some() {
                    self.reason = *stop_reason;
                }
                if stop_detail.is_some() || stop_sequence.is_some() {
                    caller::dropped("stop_detail");
                }
            }
            IrStreamEvent::MessageStop => {
                self.terminal = true;
                if matches!(
                    self.reason,
                    Some(IrStopReason::Error | IrStopReason::PauseTurn)
                ) {
                    frames.push(
                        json!({"type":"error","errorText":"the model did not complete the step"}),
                    );
                } else {
                    frames.push(json!({"type":"finish-step"}));
                    frames.push(json!({"type":"finish","finishReason":reason(self.reason)}));
                }
            }
            IrStreamEvent::Error(e) => {
                self.terminal = true;
                frames.push(json!({"type":"error","errorText":e.provider_signal.as_deref().unwrap_or("upstream stream error")}));
            }
        }
        Ok(frames)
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
            |i, role, text| json!({"id":format!("rewrite-{i}"),"role":role,"parts":[{"type":"text","text":text}]}),
        )
    }
}
