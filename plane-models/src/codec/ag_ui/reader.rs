use crate::codec::ir::{caller::*, json::RawJson, protocol::IrError, wire::Scratch, *};
use agui_sdk::content::{Content, ContentPart, MediaPart, PartSource};
use agui_sdk::diagnostics::{CollectingSink, Reporter};
use agui_sdk::{message::Message, run_input::RunAgentInput, version::ProtocolVersion};
use serde_json::{json, Value};
use std::sync::Arc;

fn media(kind: Option<IrMediaKind>, part: MediaPart) -> Option<IrBlock> {
    let source = match part.source {
        PartSource::Data(s) => IrImageSource::Base64 {
            media_type: s.mime_type,
            data: s.value,
        },
        PartSource::Url(s) => match s.mime_type {
            Some(media_type) => IrImageSource::UrlWithMime {
                url: s.value,
                media_type,
            },
            None => IrImageSource::Url(s.value),
        },
        _ => {
            dropped("messages[].content[].source");
            return None;
        }
    };
    Some(attachment(kind, source, None))
}

fn content(c: Content) -> Vec<IrBlock> {
    match c {
        Content::Text(s) => vec![IrBlock::text(s)],
        Content::Parts(parts) => parts
            .into_iter()
            .filter_map(|part| match part {
                ContentPart::Text(t) => Some(IrBlock::text(t.text)),
                ContentPart::Image(p) => media(None, p),
                ContentPart::Document(p) => media(Some(IrMediaKind::Document), p),
                ContentPart::Video(p) => media(Some(IrMediaKind::Video), p),
                ContentPart::Audio(p) => media(Some(IrMediaKind::Audio), p),
                _ => {
                    dropped("messages[].content[]");
                    None
                }
            })
            .collect(),
        _ => {
            dropped("messages[].content");
            Vec::new()
        }
    }
}

// Known annotations survive SDK schema enforcement. Name discarded annotations without
// putting their peer-supplied values into a diagnostic.
fn annotations(input: &Value) {
    fn note(obj: &Value, prefix: &str, keys: &[&str]) {
        for key in keys {
            if obj.get(key).is_some() {
                dropped(format!("{prefix}.{key}"));
            }
        }
    }
    for m in input["messages"].as_array().into_iter().flatten() {
        note(m, "messages[]", &["name", "metadata", "subagentRunId"]);
        if m["role"] != "reasoning" {
            note(m, "messages[]", &["encryptedValue"]);
        }
        for p in m["content"].as_array().into_iter().flatten() {
            note(p, "messages[].content[]", &["id", "metadata"]);
        }
        for t in m["toolCalls"].as_array().into_iter().flatten() {
            note(t, "messages[].toolCalls[]", &["metadata"]);
        }
    }
    for t in input["tools"].as_array().into_iter().flatten() {
        note(t, "tools[]", &["metadata"]);
    }
}

pub(super) fn read(body: &Value) -> Result<IrRequest, IrError> {
    let mut document = body.clone();
    let obj = document
        .as_object_mut()
        .ok_or_else(|| invalid("expected a run input object"))?;
    obj.remove("model");
    obj.remove("stream");
    let mut ir = IrRequest {
        stream: true,
        ..IrRequest::default()
    };
    if let Some(user) = obj.remove("user") {
        ir.user = Some(
            user.as_str()
                .ok_or_else(|| invalid("user must be a string"))?
                .to_owned(),
        );
    }
    let sink = Arc::new(CollectingSink::new());
    let mut reporter = Reporter::new(
        sink.clone(),
        agui_sdk::pipeline::Limits::default().max_diagnostics_per_event,
    );
    let checked =
        agui_sdk::pipeline::enforce::enforce_document("RunAgentInput", document, &mut reporter)
            .map_err(|e| invalid(e.to_string()))?;
    for finding in sink.take() {
        dropped(finding.pointer);
    }
    if drops::is_open() {
        annotations(&checked);
    }
    let input: RunAgentInput =
        serde_json::from_value(checked).map_err(|e| invalid(e.to_string()))?;
    if input
        .protocol_version
        .as_deref()
        .is_some_and(|v| ProtocolVersion::parse(v).is_none_or(|v| v.major != 1))
    {
        diagnostics::diag_warn!(
            diagnostics::UNSUPPORTED_PROTOCOL_VERSION,
            "unsupported AG-UI protocol version"
        );
        return Err(invalid(
            "unsupported AG-UI protocolVersion (BUSBAR-busbar-plane-models-7180)",
        ));
    }
    if !input.resume().is_empty() {
        dropped("resume");
    }
    let mut ground = Vec::new();
    for c in input.context.unwrap_or_default() {
        ground.push(IrBlock::text(format!("{}: {}", c.description, c.value)));
    }
    if let Some(state) = input.state {
        ground.push(IrBlock::text(state.to_string()));
    }
    grounding(&mut ir, ground);
    for t in input.tools.unwrap_or_default() {
        let schema = t.parameters.unwrap_or_else(|| json!({"type":"object"}));
        if !schema.is_object() {
            return Err(invalid("tool parameters must be a JSON Schema object"));
        }
        ir.tools.push(IrTool {
            name: t.name,
            description: Some(t.description),
            input_schema: schema.into(),
            ..IrTool::default()
        });
    }
    for m in input.messages {
        let (role, blocks) = match m {
            Message::Developer(m) => {
                fold(
                    &mut ir,
                    IrSystemRole::Developer,
                    vec![IrBlock::text(m.content)],
                );
                continue;
            }
            Message::System(m) => {
                fold(
                    &mut ir,
                    IrSystemRole::System,
                    vec![IrBlock::text(m.content)],
                );
                continue;
            }
            Message::User(m) => (IrRole::User, content(m.content)),
            Message::Assistant(m) => {
                let mut blocks: Vec<_> = m.content.map(IrBlock::text).into_iter().collect();
                for call in m.tool_calls.unwrap_or_default() {
                    let input = RawJson::capture_text(
                        call.function.arguments.as_bytes(),
                        &mut Scratch::default(),
                    )
                    .ok_or_else(|| invalid("toolCalls.function.arguments must contain JSON"))?;
                    blocks.push(IrBlock::ToolUse {
                        id: call.id.as_str().into(),
                        name: call.function.name,
                        input,
                        thought_signature: call.encrypted_value,
                        cache_control: None,
                    });
                }
                (IrRole::Assistant, blocks)
            }
            Message::Tool(m) => {
                let mut blocks = content(m.content);
                let is_error = m.error.is_some();
                if let Some(error) = m.error.filter(|e| !e.is_empty()) {
                    blocks.push(IrBlock::text(error));
                }
                (
                    IrRole::Tool,
                    vec![IrBlock::ToolResult {
                        tool_use_id: m.tool_call_id.as_str().into(),
                        is_error,
                        content: blocks,
                        cache_control: None,
                    }],
                )
            }
            Message::Reasoning(m) => (
                IrRole::Assistant,
                vec![thinking(m.content, m.encrypted_value)],
            ),
            Message::Activity(_) => {
                dropped("messages[].activity");
                continue;
            }
            _ => return Err(invalid("unsupported AG-UI message")),
        };
        ir.messages.push(IrMessage {
            role,
            content: blocks,
        });
    }
    Ok(ir)
}
