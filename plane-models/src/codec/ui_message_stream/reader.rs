use crate::codec::ir::{caller::*, json::RawJson, protocol::IrError, wire::Scratch, *};
use serde_json::{json, Value};

fn string<'a>(object: &'a Value, key: &str) -> Result<&'a str, IrError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("expected a string in {key}")))
}
fn array<'a>(object: &'a Value, key: &str) -> Result<&'a [Value], IrError> {
    object
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("expected an array in {key}")))
}

fn file(part: &Value) -> Result<IrBlock, IrError> {
    let mime = string(part, "mediaType")?;
    let url = string(part, "url")?;
    let source = if let Some(data) = url.strip_prefix("data:") {
        let (header, bytes) = data
            .split_once(",")
            .ok_or_else(|| invalid("malformed file data URL"))?;
        let media_type = header
            .strip_suffix(";base64")
            .filter(|m| m.eq_ignore_ascii_case(mime))
            .ok_or_else(|| invalid("expected a base64 data URL matching mediaType"))?;
        IrImageSource::Base64 {
            media_type: media_type.into(),
            data: bytes.into(),
        }
    } else {
        IrImageSource::UrlWithMime {
            url: url.into(),
            media_type: mime.into(),
        }
    };
    Ok(attachment(
        (!mime.starts_with("image/")).then(|| IrMediaKind::from_media_type(mime)),
        source,
        part["filename"].as_str().map(str::to_owned),
    ))
}

fn tool(
    part: &Value,
    name: &str,
    blocks: &mut Vec<IrBlock>,
    results: &mut Vec<IrBlock>,
) -> Result<(), IrError> {
    let id = string(part, "toolCallId")?;
    let state = string(part, "state")?;
    let result = match state {
        "input-available" => None,
        "output-available" => {
            let output = part
                .get("output")
                .ok_or_else(|| invalid("missing tool output"))?;
            Some((
                output
                    .as_str()
                    .map_or_else(|| output.to_string(), str::to_owned),
                false,
            ))
        }
        "output-error" => Some((string(part, "errorText")?.into(), true)),
        _ => {
            return Err(invalid(
                "an incomplete tool call or approval cannot be replayed to a model",
            ))
        }
    };
    let input = part
        .get("input")
        .or_else(|| {
            if state == "output-error" {
                part.get("rawInput")
            } else {
                None
            }
        })
        .ok_or_else(|| invalid("missing tool input"))?;
    let input = RawJson::capture_text(input.to_string().as_bytes(), &mut Scratch::default())
        .ok_or_else(|| invalid("invalid tool input"))?;
    blocks.push(IrBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        thought_signature: part
            .pointer("/callProviderMetadata/busbar/signature")
            .or_else(|| part.pointer("/providerMetadata/busbar/signature"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        cache_control: None,
    });
    if let Some((text, is_error)) = result {
        results.push(IrBlock::ToolResult {
            tool_use_id: id.into(),
            content: vec![IrBlock::text(text)],
            is_error,
            cache_control: None,
        });
    }
    Ok(())
}

fn flush_step(
    ir: &mut IrRequest,
    role: IrRole,
    blocks: &mut Vec<IrBlock>,
    results: &mut Vec<IrBlock>,
) {
    for (role, content) in [(role, blocks), (IrRole::Tool, results)] {
        if !content.is_empty() {
            ir.messages.push(IrMessage {
                role,
                content: std::mem::take(content),
            });
        }
    }
}

pub(super) fn read(body: &Value) -> Result<IrRequest, IrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("expected a chat request object"))?;
    let mut ir = IrRequest {
        stream: true,
        user: body["user"].as_str().map(str::to_owned),
        ..IrRequest::default()
    };
    for key in ["id", "messageId", "user"] {
        if obj.contains_key(key) {
            string(body, key)?;
        }
    }
    if let Some(trigger) = obj.get("trigger") {
        if !matches!(
            trigger.as_str(),
            Some("submit-message" | "regenerate-message")
        ) {
            return Err(invalid("unsupported useChat trigger"));
        }
    }
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "model"
                | "stream"
                | "id"
                | "trigger"
                | "messageId"
                | "messages"
                | "tools"
                | "context"
                | "state"
                | "user"
        ) {
            dropped(key.clone());
        }
    }
    if body.get("tools").is_some() {
        for t in array(body, "tools")? {
            let schema = t
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type":"object"}));
            if !schema.is_object() {
                return Err(invalid("tool parameters must be a JSON Schema object"));
            }
            ir.tools.push(IrTool {
                name: string(t, "name")?.into(),
                description: Some(string(t, "description")?.into()),
                input_schema: schema.into(),
                ..IrTool::default()
            });
        }
    }
    let mut ground = Vec::new();
    if body.get("context").is_some() {
        for c in array(body, "context")? {
            ground.push(IrBlock::text(format!(
                "{}: {}",
                string(c, "description")?,
                string(c, "value")?
            )));
        }
    }
    if let Some(state) = body.get("state") {
        ground.push(IrBlock::text(state.to_string()));
    }
    grounding(&mut ir, ground);
    for message in array(body, "messages")? {
        string(message, "id")?;
        if message.get("metadata").is_some() {
            dropped("messages[].metadata");
        }
        let role = match string(message, "role")? {
            "user" => IrRole::User,
            "assistant" => IrRole::Assistant,
            "system" => IrRole::System,
            _ => return Err(invalid("unknown UIMessage role")),
        };
        let mut blocks = Vec::new();
        let mut results = Vec::new();
        for part in array(message, "parts")? {
            match string(part, "type")? {
                "text" => blocks.push(IrBlock::text(string(part, "text")?)),
                "file" => blocks.push(file(part)?),
                "reasoning" if role == IrRole::Assistant => {
                    if let Some(opaque) = part
                        .pointer("/providerMetadata/busbar/redacted")
                        .and_then(Value::as_str)
                    {
                        blocks.push(IrBlock::Thinking {
                            text: opaque.into(),
                            redacted: true,
                            signature: None,
                            signature_origin: None,
                            kind: None,
                            cache_control: None,
                        });
                    } else {
                        blocks.push(thinking(
                            string(part, "text")?.into(),
                            part.pointer("/providerMetadata/busbar/signature")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        ));
                    }
                }
                "dynamic-tool" if role == IrRole::Assistant => {
                    tool(part, string(part, "toolName")?, &mut blocks, &mut results)?
                }
                ty if role == IrRole::Assistant && ty.starts_with("tool-") => {
                    tool(part, &ty[5..], &mut blocks, &mut results)?
                }
                "step-start" => {
                    if role == IrRole::Assistant {
                        flush_step(&mut ir, role, &mut blocks, &mut results);
                    }
                }
                ty if ty.starts_with("source-") || ty.starts_with("data-") => {
                    dropped(format!("messages[].parts[].{ty}"))
                }
                _ => return Err(invalid("unsupported UIMessage part or role")),
            }
        }
        if role == IrRole::System {
            fold(&mut ir, IrSystemRole::System, blocks);
        } else {
            flush_step(&mut ir, role, &mut blocks, &mut results);
        }
    }
    Ok(ir)
}
