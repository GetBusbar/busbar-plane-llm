// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! IR/wire projection helpers shared across the LLM dialect codecs: the image-source pair
//! (`image_url` string and IR, both ways), structured-json tool-result detection, and the
//! `tools[].strict` drop warning.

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
            let media_type = meta.split(';').next().unwrap_or("").to_string();
            if meta.contains("base64") && !media_type.is_empty() {
                return crate::codec::ir::IrImageSource::Base64 {
                    media_type,
                    data: payload.to_string(),
                };
            }
        }
    }

    crate::codec::ir::IrImageSource::Url(url.to_string())
}

/// Signal that this egress dialect cannot express [`crate::codec::ir::IrTool::strict`], naming the
/// tools whose strict-schema guarantee is dropped.
pub fn warn_dropped_tool_strict(tools: &[crate::codec::ir::IrTool], egress: &'static str) {
    if !tools.iter().any(|t| t.strict.is_some()) {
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
struct StrictToolNames<'a>(&'a [crate::codec::ir::IrTool]);

impl std::fmt::Display for StrictToolNames<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut separator = "";
        for tool in self.0 {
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
    use std::hash::{Hash, Hasher};
    // SipHash-1-3 under the zero key, as before: the id is on the wire and must not change.
    #[expect(
        clippy::disallowed_types,
        clippy::disallowed_methods,
        reason = "error: a tool call that arrives with no id gets a stable synthesized one"
    )]
    let id = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ordinal.hash(&mut hasher);
        name.hash(&mut hasher);
        format!("call_{:016x}", hasher.finish())
    };
    id
}

/// Decode a tool-call `arguments` field into the IR tool input. OpenAI's shape is a JSON string
/// (parsed; a malformed string is kept verbatim as a `String` so nothing is lost).
pub(crate) fn tool_input_from_arguments(v: Option<&serde_json::Value>) -> serde_json::Value {
    match v {
        Some(serde_json::Value::String(s)) => crate::codec::json::parse_str(s)
            .unwrap_or_else(|_| serde_json::Value::String(s.clone())),
        Some(other) => other.clone(),
        None => serde_json::json!({}),
    }
}
