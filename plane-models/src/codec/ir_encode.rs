// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! IR/wire projection helpers shared across the LLM dialect codecs: the image-source pair
//! (`image_url` string and IR, both ways), structured-json tool-result detection, and the
//! `tools[].strict` drop warning.

/// Reconstruct an OpenAI/Responses `image_url` string from an [`crate::codec::ir::IrImageSource`],
/// inverse of `parse_image_url`.
pub fn image_url_from_ir(source: &crate::codec::ir::IrImageSource) -> Option<String> {
    match source {
        crate::codec::ir::IrImageSource::Url(url)
        | crate::codec::ir::IrImageSource::UrlWithMime { url, .. } => Some(url.clone()),
        crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
            Some(format!("data:{media_type};base64,{data}"))
        }

        crate::codec::ir::IrImageSource::Vendor { .. } => None,
    }
}

/// Decompose an OpenAI/Responses `image_url` string into the IR image source, inverse of
/// [`image_url_from_ir`]; shared by the Chat and Responses readers.
pub fn parse_image_url(url: &str) -> crate::codec::ir::IrImageSource {
    if let Some(rest) = url.strip_prefix("data:") {
        if let Some((meta, payload)) = rest.split_once(',') {
            if let Some((media_type, encoding)) = meta.rsplit_once(';') {
                if encoding.eq_ignore_ascii_case("base64") {
                    let media_type = if media_type.is_empty() {
                        String::from("text/plain;charset=US-ASCII")
                    } else if media_type.starts_with(';') {
                        format!("text/plain{media_type}")
                    } else {
                        media_type.to_owned()
                    };
                    return crate::codec::ir::IrImageSource::Base64 {
                        media_type,
                        data: payload.to_owned(),
                    };
                }
            }
        }
    }

    crate::codec::ir::IrImageSource::Url(url.to_string())
}

/// Signal that this egress dialect cannot express [`crate::codec::ir::IrTool::strict`], naming the
/// tools whose strict-schema guarantee is dropped.
pub fn warn_dropped_tool_strict<'a, I>(tools: I, egress: &'static str)
where
    I: IntoIterator<Item = &'a crate::codec::ir::IrTool>,
    I::IntoIter: Clone,
{
    let tools = tools.into_iter();
    if !tools.clone().any(|t| t.strict.is_some()) {
        return;
    }
    let named = StrictToolNames(tools);
    crate::codec::drops::writer_drop!(
        crate::codec::drops::STRICT,
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [egress = %egress, tools = %named,],
        "dropping `tools[].strict` on this egress: the target protocol has no per-tool strict-schema \
         flag, so the model's arguments are NO LONGER GUARANTEED to conform to the tool schema. \
         Validate tool arguments on this route, or pin the request to an openai/responses lane"
    );
}

/// The names of the tools carrying `strict`, comma-joined straight into the warn line.
struct StrictToolNames<I>(I);

impl<'a, I> std::fmt::Display for StrictToolNames<I>
where
    I: Iterator<Item = &'a crate::codec::ir::IrTool> + Clone,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut separator = "";
        for tool in self.0.clone() {
            if tool.strict.is_some() {
                f.write_str(separator)?;
                f.write_str(&tool.name)?;
                separator = ",";
            }
        }
        Ok(())
    }
}

/// The minimal one-token "ping" IR request a health probe serializes through a dialect's own
/// `write_request`, so no per-protocol probe code is needed.
pub fn ping_request() -> crate::codec::ir::IrRequest {
    use crate::codec::ir::{IrBlock, IrMessage, IrRequest, IrRole};

    IrRequest {
        messages: vec![IrMessage {
            role: IrRole::User,
            content: vec![IrBlock::Text {
                text: "ping".to_string(),
                cache_control: None,
                citations: vec![],
                refusal: false,
            }],
        }],
        max_tokens: Some(1),
        ..IrRequest::default()
    }
}

/// Synthesize a deterministic non-empty `call_…` tool-call id for a response tool call whose
/// upstream `id` was blank or absent (a blank `tool_use.id` is rejected by the Anthropic reader and
/// breaks `tool_result` correlation).
pub(crate) fn synth_response_tool_call_id(ordinal: usize, name: &str) -> String {
    crate::codec::tool_call_id::response(ordinal, name)
}

/// Read a tool-call `arguments` member into the IR tool input. OpenAI's shape is a JSON string
/// holding one document, captured once ([`crate::codec::json::RawJson::capture_embedded`]); a
/// string that is not one document is kept as that JSON string so nothing is lost; any other value
/// is captured as it is; an absent member is the empty object.
pub(crate) fn read_tool_arguments(
    v: Option<crate::codec::wire::Raw<'_>>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::json::RawJson {
    use crate::codec::json::RawJson;
    let Some(value) = v else {
        return RawJson::empty_object();
    };
    value
        .str()
        .and_then(|text| RawJson::capture_embedded(text, scratch))
        .or_else(|| RawJson::capture(value, scratch))
        .unwrap_or_else(RawJson::null)
}

/// [`read_tool_arguments`] for the readers that still hold a shared tree: the member is written in
/// today's spelling, then read as wire text. At F4 the readers pass their `Raw` member and this goes.
pub(crate) fn tool_input_from_arguments(
    v: Option<&serde_json::Value>,
) -> crate::codec::json::RawJson {
    let mut scratch = crate::codec::wire::Scratch::default();
    let Some(tree) = v else {
        return read_tool_arguments(None, &mut scratch);
    };
    let mut text = Vec::new();
    crate::codec::json::legacy::write_into(&mut text, tree);
    match crate::codec::wire::document(&text) {
        Ok(value) => read_tool_arguments(Some(value), &mut scratch),
        Err(_) => crate::codec::json::RawJson::null(),
    }
}
