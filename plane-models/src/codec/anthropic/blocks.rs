// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Reading Anthropic content blocks, messages and tool definitions into the IR.

use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::keys;
use crate::codec::wire::{Json, Kind};

type BlockOrigin = crate::codec::ir::IrBlockOrigin;
type BlockSource = crate::codec::ir::IrBlockSource;

#[derive(Clone, Copy)]
pub(super) enum OriginSite {
    System,
    Message,
    Response,
    ToolResult,
}

const SYSTEM_STRING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system",
};
const SYSTEM_BLOCK: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system[]",
};
const MESSAGE_STRING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content",
};
const MESSAGE_BLOCK: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[]",
};
const RESPONSE_BLOCK: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content[]",
};
const RESULT_STRING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=tool_result.content",
};
const RESULT_BLOCK: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=tool_result.content[]",
};
const SYSTEM_THINKING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system[].type=thinking",
};
const SYSTEM_REDACTED: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system[].type=redacted_thinking",
};
const MESSAGE_THINKING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=thinking",
};
const MESSAGE_REDACTED: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=redacted_thinking",
};
const MESSAGE_TOOL_RESULT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=tool_result",
};
const MESSAGE_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=tool_use",
};
const MESSAGE_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=image",
};
const MESSAGE_DOCUMENT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=document",
};
const MESSAGE_SEARCH: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=search_result",
};
const RESPONSE_THINKING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content[].type=thinking",
};
const RESPONSE_REDACTED: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content[].type=redacted_thinking",
};
const RESPONSE_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content[].type=tool_use",
};
const RESPONSE_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content[].type=image",
};
const STREAM_TEXT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content_block_start.content_block.type=text",
};
const STREAM_THINKING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content_block_start.content_block.type=thinking",
};
const STREAM_REDACTED: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content_block_start.content_block.type=redacted_thinking",
};
const STREAM_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content_block_start.content_block.type=tool_use",
};
const STREAM_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "content_block_start.content_block.type=image",
};

pub(super) fn stream_block_origin(kind: &str) -> Option<BlockOrigin> {
    let source = match kind {
        keys::TEXT => &STREAM_TEXT,
        keys::THINKING => &STREAM_THINKING,
        BLOCK_TYPE_REDACTED_THINKING => &STREAM_REDACTED,
        STOP_TOOL_USE => &STREAM_TOOL_USE,
        keys::IMAGE => &STREAM_IMAGE,
        _ => return None,
    };
    Some(BlockOrigin::at(source))
}

pub(super) fn string_origin(site: OriginSite) -> BlockOrigin {
    BlockOrigin::at(match site {
        OriginSite::System => &SYSTEM_STRING,
        OriginSite::Message => &MESSAGE_STRING,
        OriginSite::Response => &RESPONSE_BLOCK,
        OriginSite::ToolResult => &RESULT_STRING,
    })
}

const UNREAD_SYSTEM_DOCUMENT_PATH: &str = "system[].type=document";
const UNREAD_MESSAGE_DOCUMENT_PATH: &str = "messages[].content[].type=document";
const UNREAD_RESPONSE_DOCUMENT_PATH: &str = "content[].type=document";
const UNREAD_RESULT_DOCUMENT_PATH: &str =
    "messages[].content[].type=tool_result.content[].type=document";

fn unread_document_path(site: OriginSite) -> &'static str {
    match site {
        OriginSite::System => UNREAD_SYSTEM_DOCUMENT_PATH,
        OriginSite::Message => UNREAD_MESSAGE_DOCUMENT_PATH,
        OriginSite::Response => UNREAD_RESPONSE_DOCUMENT_PATH,
        OriginSite::ToolResult => UNREAD_RESULT_DOCUMENT_PATH,
    }
}

#[cfg(test)]
pub(super) fn read_blocks_with_origins(
    arr: &[Value],
    site: OriginSite,
) -> Result<(Vec<crate::codec::ir::IrBlock>, Vec<BlockOrigin>), IrError> {
    let mut scratch = crate::codec::wire::Scratch::default();
    read_blocks_with_origins_in(arr.iter(), site, &mut scratch)
}

pub(super) fn read_blocks_with_origins_in<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
    arr: impl IntoIterator<Item = J>,
    site: OriginSite,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<(Vec<crate::codec::ir::IrBlock>, Vec<BlockOrigin>), IrError> {
    let mut blocks = Vec::new();
    let mut origins = Vec::new();
    for block_val in arr {
        if is_read_into_ir(block_val) {
            let (block, origin) = read_block_with_origin_in(block_val, site, scratch)?;
            blocks.push(block);
            origins.push(origin);
        } else if block_val
            .member(keys::TYPE)
            .is_some_and(|v| v.text_is(BLOCK_TYPE_DOCUMENT))
        {
            crate::codec::drops::note(crate::codec::drops::Dropped::new(
                unread_document_path(site),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                "dropping an Anthropic `document` block with no `source` on the cross-protocol seam: it carries no payload to translate (nothing is put in its place)",
            ));
        }
    }
    Ok((blocks, origins))
}

pub(super) fn read_message_with_origins<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
    msg_val: J,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<(crate::codec::ir::IrMessage, Vec<BlockOrigin>), IrError> {
    if msg_val.kind() != Kind::Object {
        return Err(ir_parse_error());
    }

    let role_cow = msg_val.member(keys::ROLE).and_then(Json::text);
    let role = match role_cow.as_deref().unwrap_or("") {
        keys::USER => crate::codec::ir::IrRole::User,
        keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
        keys::SYSTEM => crate::codec::ir::IrRole::System,
        _ => return Err(ir_parse_error()),
    };

    let content_val = msg_val.member(keys::CONTENT);
    if let Some(cv) = content_val {
        if !matches!(cv.kind(), Kind::Null | Kind::String | Kind::Array) {
            return Err(ir_parse_error());
        }
    }
    let (content, origins) = if let Some(arr) = content_val.filter(|c| c.kind() == Kind::Array) {
        read_blocks_with_origins_in(arr.elems(), OriginSite::Message, scratch)?
    } else {
        let is_str = content_val.is_some_and(|c| c.kind() == Kind::String);
        let text = content_val.and_then(Json::string).unwrap_or_default();
        (
            vec![crate::codec::ir::IrBlock::text(text)],
            vec![if is_str {
                string_origin(OriginSite::Message)
            } else {
                BlockOrigin::default()
            }],
        )
    };

    Ok((crate::codec::ir::IrMessage { role, content }, origins))
}

fn block_origin(kind: Option<&str>, site: OriginSite) -> BlockOrigin {
    let source = match (site, kind) {
        (OriginSite::System, Some(keys::THINKING)) => &SYSTEM_THINKING,
        (OriginSite::System, Some(BLOCK_TYPE_REDACTED_THINKING)) => &SYSTEM_REDACTED,
        (OriginSite::System, _) => &SYSTEM_BLOCK,
        (OriginSite::Message, Some(keys::THINKING)) => &MESSAGE_THINKING,
        (OriginSite::Message, Some(BLOCK_TYPE_REDACTED_THINKING)) => &MESSAGE_REDACTED,
        (OriginSite::Message, Some(super::TOOL_RESULT)) => &MESSAGE_TOOL_RESULT,
        (OriginSite::Message, Some(STOP_TOOL_USE)) => &MESSAGE_TOOL_USE,
        (OriginSite::Message, Some(keys::IMAGE)) => &MESSAGE_IMAGE,
        (OriginSite::Message, Some(BLOCK_TYPE_DOCUMENT)) => &MESSAGE_DOCUMENT,
        (OriginSite::Message, Some(BLOCK_TYPE_SEARCH_RESULT)) => &MESSAGE_SEARCH,
        (OriginSite::Message, _) => &MESSAGE_BLOCK,
        (OriginSite::Response, Some(keys::THINKING)) => &RESPONSE_THINKING,
        (OriginSite::Response, Some(BLOCK_TYPE_REDACTED_THINKING)) => &RESPONSE_REDACTED,
        (OriginSite::Response, Some(STOP_TOOL_USE)) => &RESPONSE_TOOL_USE,
        (OriginSite::Response, Some(keys::IMAGE)) => &RESPONSE_IMAGE,
        (OriginSite::Response, _) => &RESPONSE_BLOCK,
        (OriginSite::ToolResult, _) => &RESULT_BLOCK,
    };
    BlockOrigin::at(source)
}

#[cfg(test)]
include!("tests/blocks_read_block_helper.rs");

#[cfg(test)]
pub(super) fn read_block_with_origin(
    block_val: &Value,
    site: OriginSite,
) -> Result<(crate::codec::ir::IrBlock, BlockOrigin), IrError> {
    let mut scratch = crate::codec::wire::Scratch::default();
    read_block_with_origin_in(block_val, site, &mut scratch)
}

pub(super) fn read_block_with_origin_in<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
    block_val: J,
    site: OriginSite,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<(crate::codec::ir::IrBlock, BlockOrigin), IrError> {
    if block_val.kind() != Kind::Object {
        return Err(ir_parse_error());
    }

    let block_type_cow = block_val.member(keys::TYPE).and_then(Json::text);
    let block_type = block_type_cow.as_deref().unwrap_or("");

    let mut origin = block_origin(block_type_cow.as_deref(), site);
    let block = match block_type {
        keys::TEXT => {
            let text = match block_val.member(keys::TEXT) {
                Some(value) => value.string().ok_or_else(ir_parse_error)?,
                None => String::new(),
            };

            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            let citations = block_val
                .member(keys::CITATIONS)
                .filter(|v| v.kind() == Kind::Array)
                .map(|arr| arr.elems().map(|c| read_citation(&c.tree())).collect())
                .unwrap_or_default();
            Ok(crate::codec::ir::IrBlock::Text {
                text,
                cache_control,
                citations,
                refusal: false,
            })
        }
        keys::THINKING => {
            let text = block_val
                .member(keys::THINKING)
                .and_then(Json::string)
                .unwrap_or_default();
            let signature = block_val.member(keys::SIGNATURE).and_then(Json::string);
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;

            let (signature, signature_origin) = crate::codec::ir::sig_envelope::read_carried_opt(
                signature,
                Some(crate::codec::ir::IrSignatureOrigin::Anthropic),
            );
            Ok(crate::codec::ir::IrBlock::Thinking {
                text,
                signature,
                redacted: false,
                cache_control,
                kind: None,
                signature_origin,
            })
        }
        STOP_TOOL_USE => {
            let id = block_val
                .member(keys::ID)
                .and_then(Json::string)
                .filter(|s| !s.is_empty())
                .ok_or_else(ir_parse_error)?;
            let name = block_val
                .member(keys::NAME)
                .and_then(Json::string)
                .unwrap_or_default();
            let input = block_val
                .member(keys::INPUT)
                .and_then(|v| v.capture_json(scratch))
                .unwrap_or_else(crate::codec::json::RawJson::null);
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            Ok(crate::codec::ir::IrBlock::ToolUse {
                id,
                name,
                input,
                cache_control,
                thought_signature: None,
            })
        }
        super::TOOL_RESULT => {
            let tool_use_id = block_val
                .member(super::TOOL_USE_ID)
                .and_then(Json::string)
                .filter(|id| !id.is_empty())
                .ok_or_else(ir_parse_error)?;
            let content_val = block_val.member(keys::CONTENT);
            let content = if let Some(arr) = content_val.filter(|c| c.kind() == Kind::Array) {
                let (blocks, origins) =
                    read_blocks_with_origins_in(arr.elems(), OriginSite::ToolResult, scratch)?;
                origin.children = origins;
                blocks
            } else {
                if let Some(cv) = content_val {
                    if !matches!(cv.kind(), Kind::Null | Kind::String) {
                        return Err(ir_parse_error());
                    }
                }
                let is_str = content_val.is_some_and(|c| c.kind() == Kind::String);
                origin.children.push(if is_str {
                    string_origin(OriginSite::ToolResult)
                } else {
                    BlockOrigin::default()
                });
                vec![crate::codec::ir::IrBlock::text(
                    content_val.and_then(Json::string).unwrap_or_default(),
                )]
            };
            let is_error_val = block_val.member(super::IS_ERROR);
            let is_error = is_error_val.and_then(Json::as_bool).unwrap_or(false);
            if is_error_val.is_some_and(|value| !matches!(value.kind(), Kind::Null | Kind::Bool)) {
                return Err(ir_parse_error());
            }
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            Ok(crate::codec::ir::IrBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                cache_control,
            })
        }
        keys::IMAGE => {
            let source = block_val.member(keys::SOURCE).ok_or_else(ir_parse_error)?;

            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            if source.kind() == Kind::Object {
                let src_type = source.member(keys::TYPE).and_then(Json::text);
                if src_type
                    .as_deref()
                    .is_some_and(|t| t != keys::URL && t != keys::BASE64)
                {
                    let value = source
                        .capture_json(scratch)
                        .map(crate::codec::ir::IrJson::from)
                        .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
                    return Ok((
                        crate::codec::ir::IrBlock::Image {
                            source: crate::codec::ir::IrImageSource::Vendor {
                                vendor: VENDOR_NAME,
                                value,
                            },
                            cache_control,
                            detail: None,
                        },
                        origin,
                    ));
                }
                if src_type.as_deref() == Some(keys::URL) {
                    let url = source
                        .member(keys::URL)
                        .and_then(Json::string)
                        .unwrap_or_default();
                    return Ok((
                        crate::codec::ir::IrBlock::Image {
                            source: crate::codec::ir::IrImageSource::Url(url),
                            cache_control,
                            detail: None,
                        },
                        origin,
                    ));
                }

                let media_type = match source.member(super::MEDIA_TYPE) {
                    None => String::new(),
                    Some(v) => v.string().ok_or_else(ir_parse_error)?,
                };
                let data = source
                    .member(keys::DATA)
                    .and_then(Json::string)
                    .unwrap_or_default();
                Ok(crate::codec::ir::IrBlock::Image {
                    source: crate::codec::ir::IrImageSource::Base64 { media_type, data },
                    cache_control,
                    detail: None,
                })
            } else {
                Err(ir_parse_error())
            }
        }

        BLOCK_TYPE_DOCUMENT => {
            let Some(source) = block_val.member(keys::SOURCE) else {
                return Err(ir_parse_error());
            };
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;

            let doc_citations = block_val
                .member(keys::CITATIONS)
                .and_then(|c| c.member(keys::ENABLED))
                .and_then(Json::as_bool);
            let doc_context = block_val.member(keys::CONTEXT).and_then(Json::string);
            let name = block_val
                .member(keys::TITLE)
                .and_then(Json::string)
                .filter(|s| !s.is_empty());
            let src_type = source.member(keys::TYPE).and_then(Json::text);
            let ir_source = match src_type.as_deref().unwrap_or("") {
                keys::URL => crate::codec::ir::IrImageSource::Url(
                    source
                        .member(keys::URL)
                        .and_then(Json::string)
                        .unwrap_or_default(),
                ),

                keys::TEXT => {
                    let data_cow = source.member(keys::DATA).and_then(Json::text);
                    crate::codec::ir::IrImageSource::Base64 {
                        media_type: source
                            .member(super::MEDIA_TYPE)
                            .and_then(Json::string)
                            .unwrap_or_else(|| DOCUMENT_MIME_TEXT_PLAIN.to_string()),
                        data: busbar_plugin_sdk::media::base64_encode(
                            data_cow.as_deref().unwrap_or("").as_bytes(),
                        ),
                    }
                }

                keys::BASE64 => crate::codec::ir::IrImageSource::Base64 {
                    media_type: source
                        .member(super::MEDIA_TYPE)
                        .and_then(Json::string)
                        .unwrap_or_else(|| keys::APPLICATION_PDF.to_string()),
                    data: source
                        .member(keys::DATA)
                        .and_then(Json::string)
                        .unwrap_or_default(),
                },
                _ => {
                    let value = source
                        .capture_json(scratch)
                        .map(crate::codec::ir::IrJson::from)
                        .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
                    crate::codec::ir::IrImageSource::Vendor {
                        vendor: VENDOR_NAME,
                        value,
                    }
                }
            };
            Ok(crate::codec::ir::IrBlock::Media {
                kind: crate::codec::ir::IrMediaKind::Document,
                source: ir_source,
                name,
                cache_control,
                citations: doc_citations,
                context: doc_context,
            })
        }

        BLOCK_TYPE_SEARCH_RESULT => {
            let source_cow = block_val.member(keys::SOURCE).and_then(Json::text);
            let title_cow = block_val.member(keys::TITLE).and_then(Json::text);
            let mut text_parts: Vec<std::borrow::Cow<'a, str>> = Vec::new();
            if let Some(arr) = block_val
                .member(keys::CONTENT)
                .filter(|v| v.kind() == Kind::Array)
            {
                for b in arr.elems() {
                    if b.member(keys::TYPE).is_some_and(|t| t.text_is(keys::TEXT)) {
                        if let Some(t) = b.member(keys::TEXT).and_then(Json::text) {
                            text_parts.push(t);
                        }
                    }
                }
            }
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            let citations = block_val
                .member(keys::CITATIONS)
                .and_then(|c| c.capture_json(scratch))
                .map(crate::codec::ir::IrJson::from);
            Ok(crate::codec::ir::IrBlock::search_result(
                source_cow.as_deref().unwrap_or(""),
                title_cow.as_deref().unwrap_or(""),
                text_parts.iter().map(std::borrow::Cow::as_ref),
                citations,
                cache_control,
            ))
        }

        BLOCK_TYPE_REDACTED_THINKING => {
            let data = block_val
                .member(keys::DATA)
                .and_then(Json::string)
                .unwrap_or_default();
            let cache_control = read_cache_control(block_val.member(super::CACHE_CONTROL))?;
            Ok(crate::codec::ir::IrBlock::Thinking {
                text: data,
                signature: None,
                redacted: true,
                cache_control,
                kind: None,
                signature_origin: None,
            })
        }

        WEB_SEARCH_TOOL_RESULT => Ok(read_web_search_tool_result(block_val)),

        _ => Err(ir_parse_error()),
    }?;
    Ok((block, origin))
}

/// Whether [`read_block_with_origin`] reads `block_val` into the IR: a kind in [`BLOCK_KINDS`] that carries a
/// payload.
pub(super) fn is_read_into_ir<'a, J: crate::codec::wire::Json<'a>>(block_val: J) -> bool {
    if block_val.kind() != Kind::Object {
        return true;
    }
    let kind_cow = block_val.member(keys::TYPE).and_then(Json::text);
    let kind = kind_cow.as_deref().unwrap_or("");
    BLOCK_KINDS.contains(&kind)
        && !(kind == BLOCK_TYPE_DOCUMENT && block_val.member(keys::SOURCE).is_none())
}

#[cfg(test)]
include!("tests/blocks_read_blocks_helper.rs");

#[cfg(test)]
pub(super) fn read_tool(tool_val: &Value) -> Result<crate::codec::ir::IrTool, IrError> {
    let mut scratch = crate::codec::wire::Scratch::default();
    read_tool_in(tool_val, &mut scratch)
}

pub(super) fn read_tool_in<'a, J: crate::codec::ir::JsonBridge<'a>>(
    tool_val: J,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<crate::codec::ir::IrTool, IrError> {
    if tool_val.kind() != Kind::Object {
        return Err(ir_parse_error());
    }

    let name = tool_val
        .member(keys::NAME)
        .and_then(Json::string)
        .unwrap_or_default();
    let description = tool_val.member(keys::DESCRIPTION).and_then(Json::string);
    let input_schema = tool_val
        .member(keys::INPUT_SCHEMA)
        .and_then(|s| s.capture_json(scratch))
        .unwrap_or_else(crate::codec::json::RawJson::null);
    let cache_control = read_cache_control(tool_val.member(super::CACHE_CONTROL))?;
    let strict = tool_val.member(keys::STRICT).and_then(Json::as_bool);

    let hosted = tool_val
        .member(keys::TYPE)
        .and_then(Json::text)
        .filter(|t| t.as_ref() != TOOL_TYPE_CUSTOM)
        .and_then(|_| tool_val.capture_json(scratch))
        .map(crate::codec::ir::IrJson::from);

    Ok(crate::codec::ir::IrTool {
        name,
        description,
        input_schema,
        cache_control,
        hosted,
        strict,
    })
}

/// The block type of a provider-run web search's results.
pub(super) const WEB_SEARCH_TOOL_RESULT: &str = "web_search_tool_result";

/// Anthropic `web_search_tool_result` -> [`crate::codec::ir::IrBlock::HostedToolRecord`].
fn read_web_search_tool_result<'a, J: crate::codec::wire::Json<'a>>(
    obj: J,
) -> crate::codec::ir::IrBlock {
    let content = obj.member(keys::CONTENT);
    let results = content
        .filter(|c| c.kind() == Kind::Array)
        .map(|items| {
            items
                .elems()
                .filter_map(|r| {
                    Some(crate::codec::ir::IrSearchResult {
                        url: r.member(keys::URL)?.string()?,
                        title: r.member(keys::TITLE).and_then(Json::string),
                        snippet: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let status = content
        .filter(|c| {
            c.member(keys::TYPE)
                .is_some_and(|t| t.text_is(WEB_SEARCH_TOOL_RESULT_ERROR))
        })
        .and_then(|c| c.member(ERROR_CODE))
        .and_then(Json::string);
    crate::codec::ir::IrBlock::HostedToolRecord {
        kind: crate::codec::ir::IrHostedToolKind::WebSearch,
        call_id: obj.member(TOOL_USE_ID).and_then(Json::string),
        status,
        results,
    }
}

/// The error member of a `web_search_tool_result_error` content.
const ERROR_CODE: &str = "error_code";
const WEB_SEARCH_TOOL_RESULT_ERROR: &str = "web_search_tool_result_error";

#[cfg(test)]
#[path = "tests/blocks_origin_tests.rs"]
mod origin_tests;
