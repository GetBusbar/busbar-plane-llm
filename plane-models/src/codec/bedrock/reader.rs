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

use super::*;
use crate::codec::cold::ir_parse_error;
use crate::codec::keys;
use crate::codec::wire::{Json, Raw, Str};

type BlockOrigin = crate::codec::ir::IrBlockOrigin;
type BlockSource = crate::codec::ir::IrBlockSource;
const SYSTEM_TEXT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system[].text",
};
const SYSTEM_GUARD: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "system[].guardContent",
};
const MESSAGE_TEXT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].text",
};
const MESSAGE_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolUse",
};
const MESSAGE_TOOL_RESULT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult",
};
const MESSAGE_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].image",
};
const MESSAGE_REASONING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].reasoningContent",
};
const MESSAGE_CITATIONS: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].citationsContent",
};
const MESSAGE_GUARD: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].guardContent",
};
const MESSAGE_DOCUMENT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].document",
};
const MESSAGE_VIDEO: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].video",
};
const MESSAGE_SEARCH: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].searchResult",
};
const RESULT_TEXT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].text",
};
const RESULT_JSON: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].json",
};
const RESULT_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].image",
};
const RESULT_DOCUMENT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].document",
};
const RESULT_VIDEO: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].video",
};
const RESULT_SEARCH: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].toolResult.content[].searchResult",
};
const RESPONSE_TEXT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "output.message.content[].text",
};
const RESPONSE_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "output.message.content[].toolUse",
};
const RESPONSE_IMAGE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "output.message.content[].image",
};
const RESPONSE_REASONING: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "output.message.content[].reasoningContent",
};
const RESPONSE_CITATIONS: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "output.message.content[].citationsContent",
};
const STREAM_TOOL_USE: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockStart.start.toolUse",
};
const STREAM_TEXT_EVENT: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockStart",
};
const STREAM_TEXT_START: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockStart.start",
};
const STREAM_TEXT_DELTA: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockDelta.delta.text",
};
const STREAM_CITATION_DELTA: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockDelta.delta.citation",
};
const STREAM_REASONING_START: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockStart.start.reasoningContent",
};
const STREAM_REASONING_DELTA: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockDelta.delta.reasoningContent",
};
pub(super) static STREAM_REDACTED_DELTA: BlockSource = BlockSource {
    dialect: VENDOR_NAME,
    path: "contentBlockDelta.delta.reasoningContent.redactedContent",
};

/// What a translate attempt cannot carry from this dialect (`codec::drops`).
static GRAMMAR: crate::codec::drops::Grammar = crate::codec::drops::Grammar {
    request_map: super::map::REQUEST,
    parked: super::PARKED,
    request_blocks: super::REQUEST_BLOCKS,
    response_blocks: super::RESPONSE_BLOCKS,
    response_carried: Some(crate::codec::drops::Carried {
        map: super::map::RESPONSE_PATHS,
        code: super::RESPONSE_CODE,
        drops: super::RESPONSE_DROPS,
        defaults: &[],
        reroot: None,
    }),
    stream_carried: Some(crate::codec::drops::Carried {
        map: super::map::STREAM_PATHS,
        code: super::STREAM_CODE,
        drops: super::STREAM_DROPS,
        defaults: &[],
        reroot: None,
    }),
    stream_keyed_by_event: true,
    request_code_names: super::REQUEST_CODE_NAMES,
};

/// Whether `hay` holds `needle` with ASCII letters compared without case.
fn contains_ascii_ci(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Smithy restJson1 error identity: suffix before namespace, preserving token case.
fn normalize_error_identity(value: &str) -> Option<&str> {
    let value = value.trim();
    let value = value
        .split_once(':')
        .map_or(value, |(identity, _)| identity);
    let value = value
        .split_once('#')
        .map_or(value, |(_, identity)| identity)
        .trim();
    (!value.is_empty()).then_some(value)
}

impl ProtocolReader for BedrockReader {
    fn framed_error_class(&self, code: &str) -> StatusClass {
        stream_error_class(code)
    }
    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let v = super::super::usage_tail::isolate_tail_usage_object(tail, b"\"usage\"")?;
        if !TOKEN_USAGE_MEMBERS.iter().any(|k| v.member(k).is_some()) {
            return None;
        }
        let mut usage = read_bedrock_usage(Some(v)).ok()?;
        if let Some(trace) = super::super::usage_tail::isolate_tail_usage_object(tail, b"\"trace\"")
        {
            apply_guardrail_usage(&mut usage, guardrail_trace_units(Some(trace)).ok()?);
        }
        Some(usage.to_token_usage())
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        self.extract_error_with_head(status, &[], body)
    }

    fn extract_error_with_head(
        &self,
        status: StatusCode,
        head: crate::codec::protocol::HeadFields<'_>,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // The far end's error body read where it lies, in one pass: no tree.
        let [message, code, dunder_type] = crate::codec::wire::document(body)
            .map_or([None; 3], |json| {
                json.pick([keys::MESSAGE, keys::CODE, super::DUNDER_TYPE])
            });
        let provider_code = message.and_then(Raw::str).map(Str::decode);
        let body_identity = |value: Option<Raw<'_>>| {
            value.and_then(Json::string).and_then(|mut owned| {
                let identity = normalize_error_identity(&owned)?;
                let (start, length) = (
                    owned.find(identity).expect("identity is a substring"),
                    identity.len(),
                );
                owned.truncate(start + length);
                owned.drain(..start);
                Some(owned)
            })
        };

        let structured_type = head
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(b"x-amzn-errortype"))
            .find_map(|(_, value)| {
                std::str::from_utf8(value)
                    .ok()
                    .and_then(normalize_error_identity)
                    .map(String::from)
            })
            .or_else(|| body_identity(code))
            .or_else(|| body_identity(dunder_type));

        // A 400 body is classified on its text, case-insensitively, as before; the refusal's
        // provider code is owned on the cold path.
        let provider_code = if status == StatusCode::BAD_REQUEST {
            let has = |needle: &str| contains_ascii_ci(body, needle);
            if has("input is longer than the maximum number of tokens")
                || (has(keys::MAXIMUM_TOKENS) && has(keys::REQUESTED))
                || (has("exceeds the maximum") && (has(keys::TOKEN) || has(keys::CONTEXT)))
            {
                Some(crate::codec::cold::refusal(
                    crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH,
                ))
            } else {
                provider_code
            }
        } else {
            provider_code
        };

        crate::sdk::upstream::RawUpstreamError {
            http_status: status.as_u16(),
            provider_code,
            structured_type,
            retry_after_secs: None,
        }
    }

    #[cfg(test)]
    fn classify(&self, status: StatusCode, body: &[u8]) -> CanonicalSignal {
        crate::codec::dialect_classify::bedrock(status, body)
    }

    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        self.request_from(doc.raw())
    }

    fn read_response_frame_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        // The frame's event is its event-stream header; a frame handed over without one (a decoded
        // payload that names its own `type`, as the tree read took it) reads that member.
        let event = if frame.event().is_empty() {
            frame
                .raw()
                .member(keys::TYPE)
                .and_then(|t| t.str())
                .and_then(|t| t.plain())
        } else {
            Some(frame.event())
        };
        self.events_at(event, frame.raw(), state, out);
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        self.answer_from(answer.raw())
    }

    fn read_request_body(
        &self,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrRequest, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::BodyRefused;
        let document = crate::codec::wire::document(body).map_err(BodyRefused::Document)?;
        self.request_from(document).map_err(BodyRefused::Ir)
    }

    /// SR5 ASK-1: the answer read where it lies (PT1's shape: `wire::document`, then
    /// [`BedrockReader::answer_from`] over spans), with no tree of the whole answer and no copy of
    /// it. The members the shared serde readers still take (the usage, the guardrail trace, a
    /// tool's input) are handed to them as their own small trees (`legacy::tree`, the same parser
    /// over the member's span), so every count, refusal spelling and pass-through byte is the tree
    /// read's. A body the shared tree's reader refuses is read as the default (cold).
    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::{answer_document, read_response_tree, BodyRefused};
        match answer_document(body) {
            Some(doc) => self.answer_from(doc).map_err(BodyRefused::Ir),
            None => read_response_tree(self, host, body),
        }
    }

    fn read_response_validated(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _body: &[u8],
        doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        self.answer_from(doc)
            .map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }

    fn reads_eventstream_event(&self, event_type: &str) -> bool {
        matches!(
            event_type,
            ET_MESSAGE_START
                | ET_CONTENT_BLOCK_START
                | ET_CONTENT_BLOCK_DELTA
                | ET_CONTENT_BLOCK_STOP
                | ET_MESSAGE_STOP
        ) || self.same_proto_reads(event_type, &[])
    }

    /// `:event-type` is the `type` the reader dispatches on: usage rides only `metadata`, a failure
    /// only the five modeled stream exceptions.
    fn same_proto_reads(&self, event_type: &str, _payload: &[u8]) -> bool {
        matches!(
            event_type,
            ET_METADATA
                | super::INTERNAL_SERVER_EXCEPTION
                | super::MODEL_STREAM_ERROR_EXCEPTION
                | super::THROTTLING_EXCEPTION
                | super::VALIDATION_EXCEPTION
                | super::SERVICE_UNAVAILABLE_EXCEPTION
        )
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }
}

/// Capture only the tool argument value the final IR owns, using the caller's document form.
trait RequestDocument<'a>: crate::codec::ir::JsonBridge<'a> {
    fn capture_input(
        self,
        scratch: &mut crate::codec::wire::Scratch,
    ) -> crate::codec::json::RawJson {
        self.capture_json(scratch).expect("checked tool input")
    }
}

impl<'a, J: crate::codec::ir::JsonBridge<'a>> RequestDocument<'a> for J {}

impl BedrockReader {
    /// Read the caller's borrowed document directly; owned values belong to the resulting IR.
    fn request_from<'a, J: RequestDocument<'a>>(
        &self,
        body: J,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        if body.kind() != crate::codec::wire::Kind::Object {
            return Err(ir_parse_error());
        }
        let obj = body;

        let mut ir = crate::codec::ir::IrRequest::default();
        let mut scratch = crate::codec::wire::Scratch::default();
        let mut cache_records = ParkedKind::default();
        let mut guard_records = ParkedKind::default();
        let mut media_records = ParkedKind::default();

        let signature_origin_here =
            bedrock_signature_origin(obj.member("model").and_then(Json::text).as_deref());

        let system_blocks = &mut ir.system;
        let block_origins = &mut ir.block_origins;
        if let Some(system_arr) = obj
            .member(keys::SYSTEM)
            .and_then(|s| (s.kind() == crate::codec::wire::Kind::Array).then_some(s))
        {
            for (idx, sys_val) in system_arr.elems().enumerate() {
                if let Some(text_val) = sys_val.member(keys::TEXT).and_then(Json::string) {
                    system_blocks.push(crate::codec::ir::IrBlock::text(text_val));
                    block_origins.system.push(BlockOrigin::at(&SYSTEM_TEXT));
                } else if let Some(cache_point) = sys_val.member(super::CACHE_POINT) {
                    cache_records.put(
                        keys::SYSTEM,
                        None,
                        idx,
                        None,
                        super::CACHE_POINT,
                        cache_point,
                    );

                    set_preceding_block_cache_control(
                        system_blocks,
                        read_bedrock_cache_point(cache_point),
                    );
                } else if let Some(guard_content) = sys_val.member(super::GUARD_CONTENT) {
                    let modelled = guard_content_block(guard_content, &mut scratch);
                    guard_records.put(
                        keys::SYSTEM,
                        None,
                        idx,
                        Some(modelled.as_ref().map(|_| system_blocks.len())),
                        super::GUARD_CONTENT,
                        guard_content,
                    );

                    if let Some(block) = modelled {
                        system_blocks.push(block);
                        block_origins.system.push(BlockOrigin::at(&SYSTEM_GUARD));
                    }
                }
            }
        }

        let messages = &mut ir.messages;
        if let Some(messages_val) = obj.member(keys::MESSAGES) {
            let msgs_arr = (messages_val.kind() == crate::codec::wire::Kind::Array)
                .then_some(messages_val)
                .ok_or_else(ir_parse_error)?;
            for (msg_idx, msg_val) in msgs_arr.elems().enumerate() {
                let role_str = msg_val
                    .member(keys::ROLE)
                    .and_then(Json::text)
                    .unwrap_or_default();

                let role = match role_str.as_ref() {
                    keys::USER => crate::codec::ir::IrRole::User,
                    keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
                    _ => return Err(ir_parse_error()),
                };

                messages.push(crate::codec::ir::IrMessage {
                    role,
                    content: Vec::new(),
                });
                block_origins.messages.push(Vec::new());
                let msg_content = &mut messages.last_mut().expect("current message").content;
                let msg_origins = block_origins.messages.last_mut().expect("current origins");

                if let Some(cv) = msg_val.member(keys::CONTENT) {
                    if cv.kind() != crate::codec::wire::Kind::Array {
                        return Err(ir_parse_error());
                    }
                }
                if let Some(content_arr) = msg_val
                    .member(keys::CONTENT)
                    .and_then(|c| (c.kind() == crate::codec::wire::Kind::Array).then_some(c))
                {
                    for (block_idx, content_val) in content_arr.elems().enumerate() {
                        if let Some(text_val) =
                            content_val.member(keys::TEXT).and_then(Json::string)
                        {
                            msg_content.push(crate::codec::ir::IrBlock::text(text_val));
                            msg_origins.push(BlockOrigin::at(&MESSAGE_TEXT));
                        } else if let Some(tool_use) = content_val.member(super::TOOL_USE_CAMEL) {
                            let tu_id = tool_use
                                .member(super::TOOL_USE_ID)
                                .and_then(Json::string)
                                .filter(|s| !s.is_empty())
                                .ok_or_else(ir_parse_error)?;
                            let name = tool_use
                                .member(keys::NAME)
                                .and_then(Json::string)
                                .unwrap_or_default();
                            let input = tool_use
                                .member(keys::INPUT)
                                .map_or_else(crate::codec::json::RawJson::null, |value| {
                                    value.capture_input(&mut scratch)
                                });

                            msg_content.push(crate::codec::ir::IrBlock::ToolUse {
                                id: tu_id,
                                name,
                                input,
                                cache_control: None,

                                thought_signature: None,
                            });
                            msg_origins.push(BlockOrigin::at(&MESSAGE_TOOL_USE));
                        } else if let Some(tool_result) = content_val.member(super::TOOL_RESULT) {
                            let tu_id = tool_result
                                .member(super::TOOL_USE_ID)
                                .and_then(Json::string)
                                .unwrap_or_default();

                            let mut result = crate::codec::ir::IrBlock::ToolResult {
                                tool_use_id: tu_id,
                                content: Vec::new(),
                                is_error: tool_result
                                    .member(keys::STATUS)
                                    .is_some_and(|s| s.text_is(keys::ERROR_WORD)),
                                cache_control: None,
                            };
                            let mut origin = BlockOrigin {
                                source: Some(&MESSAGE_TOOL_RESULT),
                                children: Vec::new(),
                            };
                            let crate::codec::ir::IrBlock::ToolResult {
                                content: inner_content,
                                ..
                            } = &mut result
                            else {
                                unreachable!("constructed a tool result")
                            };
                            let inner_origins = &mut origin.children;
                            if let Some(inner_arr) =
                                tool_result.member(keys::CONTENT).and_then(|c| {
                                    (c.kind() == crate::codec::wire::Kind::Array).then_some(c)
                                })
                            {
                                for inner_val in inner_arr.elems() {
                                    if let Some(text_val) =
                                        inner_val.member(keys::TEXT).and_then(Json::string)
                                    {
                                        inner_content
                                            .push(crate::codec::ir::IrBlock::text(text_val));
                                        inner_origins.push(BlockOrigin::at(&RESULT_TEXT));
                                    } else if let Some(json_val) = inner_val.member(keys::JSON) {
                                        inner_content.push(crate::codec::ir::IrBlock::Json(
                                            super::owned_json(json_val),
                                        ));
                                        inner_origins.push(BlockOrigin::at(&RESULT_JSON));
                                    } else if let Some(image) = inner_val.member(keys::IMAGE) {
                                        if let Some(block) =
                                            read_bedrock_image_block(image, &mut scratch)
                                        {
                                            inner_content.push(block);
                                            inner_origins.push(BlockOrigin::at(&RESULT_IMAGE));
                                        }
                                    } else if let Some(document) = inner_val.member(keys::DOCUMENT)
                                    {
                                        inner_content.push(bedrock_media_block(
                                            crate::codec::ir::IrMediaKind::Document,
                                            document,
                                            &mut scratch,
                                        ));
                                        inner_origins.push(BlockOrigin::at(&RESULT_DOCUMENT));
                                    } else if let Some(video) = inner_val.member(super::VIDEO) {
                                        inner_content.push(bedrock_media_block(
                                            crate::codec::ir::IrMediaKind::Video,
                                            video,
                                            &mut scratch,
                                        ));
                                        inner_origins.push(BlockOrigin::at(&RESULT_VIDEO));
                                    } else if let Some(sr) =
                                        inner_val.member(super::SEARCH_RESULT_CAMEL)
                                    {
                                        inner_content.push(super::read_bedrock_search_result(sr));
                                        inner_origins.push(BlockOrigin::at(&RESULT_SEARCH));
                                    }
                                }
                            }

                            msg_content.push(result);
                            msg_origins.push(origin);
                        } else if let Some(image) = content_val.member(keys::IMAGE) {
                            if let Some(block) = read_bedrock_image_block(image, &mut scratch) {
                                msg_content.push(block);
                                msg_origins.push(BlockOrigin::at(&MESSAGE_IMAGE));
                            }
                        } else if let Some(reasoning) = content_val.member(super::REASONING_CONTENT)
                        {
                            if let Some(mut block) = read_bedrock_reasoning_block(reasoning) {
                                if let crate::codec::ir::IrBlock::Thinking {
                                    signature: Some(_),
                                    signature_origin,
                                    ..
                                } = &mut block
                                {
                                    if signature_origin.is_none() {
                                        *signature_origin = signature_origin_here;
                                    }
                                }
                                msg_content.push(block);
                                msg_origins.push(BlockOrigin::at(&MESSAGE_REASONING));
                            }
                        } else if let Some(cc) = content_val.member(super::CITATIONS_CONTENT) {
                            msg_content.push(read_bedrock_citations_content(cc));
                            msg_origins.push(BlockOrigin::at(&MESSAGE_CITATIONS));
                        } else if let Some(cache_point) = content_val.member(super::CACHE_POINT) {
                            cache_records.put(
                                keys::MESSAGES,
                                Some(msg_idx),
                                block_idx,
                                None,
                                super::CACHE_POINT,
                                cache_point,
                            );

                            set_preceding_block_cache_control(
                                msg_content,
                                read_bedrock_cache_point(cache_point),
                            );
                        } else if let Some(guard_content) = content_val.member(super::GUARD_CONTENT)
                        {
                            let modelled = guard_content_block(guard_content, &mut scratch);
                            guard_records.put(
                                keys::MESSAGES,
                                Some(msg_idx),
                                block_idx,
                                Some(modelled.as_ref().map(|_| msg_content.len())),
                                super::GUARD_CONTENT,
                                guard_content,
                            );

                            if let Some(block) = modelled {
                                msg_content.push(block);
                                msg_origins.push(BlockOrigin::at(&MESSAGE_GUARD));
                            }
                        } else if let Some(document) = content_val.member(keys::DOCUMENT) {
                            media_records.put(
                                keys::MESSAGES,
                                Some(msg_idx),
                                block_idx,
                                Some(Some(msg_content.len())),
                                keys::DOCUMENT,
                                document,
                            );

                            msg_content.push(bedrock_media_block(
                                crate::codec::ir::IrMediaKind::Document,
                                document,
                                &mut scratch,
                            ));
                            msg_origins.push(BlockOrigin::at(&MESSAGE_DOCUMENT));
                        } else if let Some(video) = content_val.member(super::VIDEO) {
                            media_records.put(
                                keys::MESSAGES,
                                Some(msg_idx),
                                block_idx,
                                Some(Some(msg_content.len())),
                                super::VIDEO,
                                video,
                            );

                            msg_content.push(bedrock_media_block(
                                crate::codec::ir::IrMediaKind::Video,
                                video,
                                &mut scratch,
                            ));
                            msg_origins.push(BlockOrigin::at(&MESSAGE_VIDEO));
                        } else if let Some(sr) = content_val.member(super::SEARCH_RESULT_CAMEL) {
                            media_records.put(
                                keys::MESSAGES,
                                Some(msg_idx),
                                block_idx,
                                Some(Some(msg_content.len())),
                                super::SEARCH_RESULT_CAMEL,
                                sr,
                            );
                            msg_content.push(super::read_bedrock_search_result(sr));
                            msg_origins.push(BlockOrigin::at(&MESSAGE_SEARCH));
                        }
                    }
                }
            }
        }

        let tools = &mut ir.tools;
        if let Some(tool_config) = obj
            .member(keys::TOOL_CONFIG)
            .filter(|t| t.kind() == crate::codec::wire::Kind::Object)
        {
            if let Some(tools_arr) = tool_config
                .member(keys::TOOLS)
                .and_then(|t| (t.kind() == crate::codec::wire::Kind::Array).then_some(t))
            {
                for tool_val in tools_arr.elems() {
                    if let Some(tool_spec) = tool_val
                        .member(super::TOOL_SPEC)
                        .filter(|t| t.kind() == crate::codec::wire::Kind::Object)
                    {
                        let name = tool_spec
                            .member(keys::NAME)
                            .and_then(Json::string)
                            .unwrap_or_default();
                        let description =
                            tool_spec.member(keys::DESCRIPTION).and_then(Json::string);

                        let input_schema = if let Some(input_schema) =
                            tool_spec.member(super::INPUT_SCHEMA_CAMEL)
                        {
                            input_schema
                                .member(keys::JSON)
                                .map_or_else(crate::codec::json::RawJson::null, |schema| {
                                    schema.capture_input(&mut scratch)
                                })
                        } else {
                            Default::default()
                        };

                        tools.push(crate::codec::ir::IrTool {
                            name,
                            description,
                            input_schema,
                            cache_control: None,
                            hosted: None,

                            strict: tool_spec.member(keys::STRICT).and_then(|v| v.as_bool()),
                        });
                    } else if let (Some(cache_point), Some(last)) =
                        (tool_val.member(super::CACHE_POINT), tools.last_mut())
                    {
                        last.cache_control = Some(read_bedrock_cache_point(cache_point));
                    }
                }
            }
        }

        let tool_choice = read_bedrock_tool_choice(obj.member(keys::TOOL_CONFIG));

        let max_tokens = match obj.member(super::INFERENCE_CONFIG) {
            Some(config) => {
                let config = (config.kind() == crate::codec::wire::Kind::Object)
                    .then_some(config)
                    .ok_or_else(ir_parse_error)?;
                config
                    .member(super::MAX_TOKENS_CAMEL)
                    .map(|value| {
                        value
                            .as_u64()
                            .filter(|&v| v > 0)
                            .and_then(|v| u32::try_from(v).ok())
                            .ok_or_else(ir_parse_error)
                    })
                    .transpose()?
            }
            None => None,
        };

        let amrf = obj
            .member(super::ADDITIONAL_MODEL_REQUEST_FIELDS)
            .filter(|v| v.kind() == crate::codec::wire::Kind::Object);
        let mut top_k_was_camel = false;
        let top_k = amrf
            .and_then(|amrf| {
                amrf.member(super::TOP_K).or_else(|| {
                    top_k_was_camel = true;
                    amrf.member(super::TOP_K_CAMEL)
                })
            })
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());

        top_k_was_camel &= top_k.is_some();

        ir.max_tokens = max_tokens;
        ir.top_k = top_k;
        ir.tool_choice = tool_choice;
        ir.stream = obj
            .member("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        ir.response_format = read_bedrock_response_format(obj);
        read_bedrock_request_metadata(obj, &mut ir.metadata);
        // What this dialect does not model stays as it was written, with the parked records beside it,
        // staged in the read's reused scratch text (cleared first, handed back after the capture).
        let mut text = std::mem::take(&mut scratch.text);
        text.clear();
        text.push(b'{');
        let mut first = true;
        body.members(|key, value| {
            let sentinel_replaced = (key == CACHE_POINTS_SENTINEL && cache_records.started())
                || (key == GUARD_CONTENT_SENTINEL && guard_records.started())
                || (key == DOC_VIDEO_SENTINEL && media_records.started())
                || (key == TOP_K_CAMEL_SENTINEL && top_k_was_camel);
            if sentinel_replaced || crate::codec::carry::models(super::map::REQUEST, &key) {
                return;
            }
            if !first {
                text.push(b',');
            }
            first = false;
            crate::codec::wire::put_str(&mut text, &key);
            text.push(b':');
            write_json(&mut text, value);
        });
        for (sentinel, records) in [
            (CACHE_POINTS_SENTINEL, &cache_records),
            (GUARD_CONTENT_SENTINEL, &guard_records),
            (DOC_VIDEO_SENTINEL, &media_records),
        ] {
            if records.started() {
                if !first {
                    text.push(b',');
                }
                first = false;
                crate::codec::wire::put_str(&mut text, sentinel);
                text.push(b':');
                records.write(&mut text);
            }
        }
        if top_k_was_camel {
            if !first {
                text.push(b',');
            }
            crate::codec::wire::put_str(&mut text, TOP_K_CAMEL_SENTINEL);
            text.extend_from_slice(b":true");
        }
        text.push(b'}');
        if let Some(kept) = crate::codec::wire::document(&text)
            .ok()
            .and_then(|document| crate::codec::json::RawJson::capture(document, &mut scratch))
        {
            ir.extra = crate::codec::ir::IrMembers::from_raw(kept);
        }
        scratch.text = text;
        let extra = std::mem::take(&mut ir.extra);
        crate::codec::carry::read_fields(super::map::REQUEST, extra.tree(), &mut ir);
        ir.extra = extra;
        Ok(ir)
    }

    /// One wire event named `event` (the `type` the stream folds in) to its IR events.
    fn events_at<'a, J: Json<'a>>(
        &self,
        event: Option<&str>,
        data: J,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        if data.kind() != crate::codec::wire::Kind::Object {
            return;
        }

        match event {
            Some(ET_MESSAGE_START) => {
                if !state.started {
                    state.started = true;
                    out.push(IrStreamEvent::MessageStart {
                        role: crate::codec::ir::IrRole::Assistant,
                        usage: None,
                        id: None,
                        created: None,
                        model: None,
                    });
                }
            }

            Some(ET_CONTENT_BLOCK_START) => {
                let Some(idx) = read_content_block_index(data) else {
                    out.push(IrStreamEvent::Error(crate::codec::protocol::IrError {
                        class: StatusClass::ServerError,
                        provider_signal: Some("invalid Bedrock contentBlockIndex".into()),
                        retry_after: None,
                    }));
                    return;
                };

                if let Some(start_obj) = data
                    .member(keys::START)
                    .filter(|s| s.kind() == crate::codec::wire::Kind::Object)
                {
                    if let Some(tool_use) = start_obj
                        .member(super::TOOL_USE_CAMEL)
                        .filter(|t| t.kind() == crate::codec::wire::Kind::Object)
                    {
                        if state.started {
                            let tu_id = tool_use
                                .member(super::TOOL_USE_ID)
                                .and_then(Json::string)
                                .unwrap_or_default();
                            let name = tool_use
                                .member(keys::NAME)
                                .and_then(Json::string)
                                .unwrap_or_default();

                            state.open_tools.insert(idx);
                            state
                                .block_origins
                                .insert(idx, BlockOrigin::at(&STREAM_TOOL_USE));

                            out.push(IrStreamEvent::BlockStart {
                                index: idx,
                                block: crate::codec::ir::IrBlockMeta::ToolUse { id: tu_id, name },
                                refusal: false,
                            });
                        }
                    } else if start_obj.member(super::REASONING_CONTENT).is_some()
                        && state.started
                        && !state.thinking_block_open
                    {
                        state.thinking_block_open = true;
                        state
                            .block_origins
                            .insert(idx, BlockOrigin::at(&STREAM_REASONING_START));
                        out.push(IrStreamEvent::BlockStart {
                            index: idx,
                            block: crate::codec::ir::IrBlockMeta::Thinking { kind: None },
                            refusal: false,
                        });
                    } else if !has_members(start_obj) && state.started && !state.text_block_open {
                        state.text_block_open = true;
                        state
                            .block_origins
                            .insert(idx, BlockOrigin::at(&STREAM_TEXT_START));
                        out.push(IrStreamEvent::BlockStart {
                            index: idx,
                            block: crate::codec::ir::IrBlockMeta::Text,
                            refusal: false,
                        });
                    }
                } else if state.started && !state.text_block_open {
                    state.text_block_open = true;
                    state
                        .block_origins
                        .insert(idx, BlockOrigin::at(&STREAM_TEXT_EVENT));
                    out.push(IrStreamEvent::BlockStart {
                        index: idx,
                        block: crate::codec::ir::IrBlockMeta::Text,
                        refusal: false,
                    });
                }
            }

            Some(ET_CONTENT_BLOCK_DELTA) => {
                let Some(idx) = read_content_block_index(data) else {
                    out.push(IrStreamEvent::Error(crate::codec::protocol::IrError {
                        class: StatusClass::ServerError,
                        provider_signal: Some("invalid Bedrock contentBlockIndex".into()),
                        retry_after: None,
                    }));
                    return;
                };

                if let Some(delta_obj) = data
                    .member(keys::DELTA)
                    .filter(|d| d.kind() == crate::codec::wire::Kind::Object)
                {
                    if delta_obj.member(keys::TEXT).is_some() {
                        let text_val = delta_obj
                            .member(keys::TEXT)
                            .and_then(Json::string)
                            .unwrap_or_default();

                        if state.started && !state.text_block_open {
                            state.text_block_open = true;
                            state
                                .block_origins
                                .insert(idx, BlockOrigin::at(&STREAM_TEXT_DELTA));
                            out.push(IrStreamEvent::BlockStart {
                                index: idx,
                                block: crate::codec::ir::IrBlockMeta::Text,
                                refusal: false,
                            });
                        }

                        if state.text_block_open {
                            out.push(IrStreamEvent::BlockDelta {
                                index: idx,
                                delta: crate::codec::ir::IrDelta::TextDelta(text_val),
                            });
                        }
                    } else if let Some(tool_use) = delta_obj
                        .member(super::TOOL_USE_CAMEL)
                        .filter(|t| t.kind() == crate::codec::wire::Kind::Object)
                    {
                        if let Some(input_str) = tool_use.member(keys::INPUT).and_then(Json::string)
                        {
                            if state.started && state.open_tools.contains(&idx) {
                                out.push(IrStreamEvent::BlockDelta {
                                    index: idx,
                                    delta: crate::codec::ir::IrDelta::InputJsonDelta(input_str),
                                });
                            }
                        }
                    } else if let Some(citation) = delta_obj
                        .member(keys::CITATION)
                        .filter(|c| c.kind() == crate::codec::wire::Kind::Object)
                    {
                        if state.started && !state.text_block_open {
                            state.text_block_open = true;
                            state
                                .block_origins
                                .insert(idx, BlockOrigin::at(&STREAM_CITATION_DELTA));
                            out.push(IrStreamEvent::BlockStart {
                                index: idx,
                                block: crate::codec::ir::IrBlockMeta::Text,
                                refusal: false,
                            });
                        }
                        if state.text_block_open {
                            let mut event = IrStreamEvent::BlockDelta {
                                index: idx,
                                delta: crate::codec::ir::IrDelta::CitationsDelta(Vec::new()),
                            };
                            if let IrStreamEvent::BlockDelta {
                                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
                                ..
                            } = &mut event
                            {
                                citations.push(read_bedrock_citation(citation));
                            }
                            out.push(event);
                        }
                    } else if let Some(reasoning) = delta_obj
                        .member(super::REASONING_CONTENT)
                        .filter(|r| r.kind() == crate::codec::wire::Kind::Object)
                    {
                        if state.started && !state.thinking_block_open {
                            state.thinking_block_open = true;

                            let block = if reasoning.member(super::REDACTED_CONTENT).is_some() {
                                crate::codec::ir::IrBlockMeta::RedactedThinking
                            } else {
                                crate::codec::ir::IrBlockMeta::Thinking { kind: None }
                            };
                            let origin = if reasoning.member(super::REDACTED_CONTENT).is_some() {
                                &STREAM_REDACTED_DELTA
                            } else {
                                &STREAM_REASONING_DELTA
                            };
                            state.block_origins.insert(idx, BlockOrigin::at(origin));
                            out.push(IrStreamEvent::BlockStart {
                                index: idx,
                                block,
                                refusal: false,
                            });
                        }
                        if state.thinking_block_open {
                            if let Some(text) = reasoning.member(keys::TEXT).and_then(Json::string)
                            {
                                out.push(IrStreamEvent::BlockDelta {
                                    index: idx,
                                    delta: crate::codec::ir::IrDelta::ThinkingDelta(text),
                                });
                            } else if let Some(sig) =
                                reasoning.member(keys::SIGNATURE).and_then(Json::string)
                            {
                                out.push(IrStreamEvent::BlockDelta {
                                    index: idx,
                                    delta: crate::codec::ir::IrDelta::SignatureDelta(sig),
                                });
                            } else if let Some(redacted) = reasoning
                                .member(super::REDACTED_CONTENT)
                                .and_then(Json::string)
                            {
                                out.push(IrStreamEvent::BlockDelta {
                                    index: idx,
                                    delta: crate::codec::ir::IrDelta::RedactedReasoningDelta(
                                        redacted,
                                    ),
                                });
                            }
                        }
                    }
                }
            }

            Some(ET_CONTENT_BLOCK_STOP) => {
                let Some(idx) = read_content_block_index(data) else {
                    out.push(IrStreamEvent::Error(crate::codec::protocol::IrError {
                        class: StatusClass::ServerError,
                        provider_signal: Some("invalid Bedrock contentBlockIndex".into()),
                        retry_after: None,
                    }));
                    return;
                };

                if state.started {
                    if state.open_tools.remove(&idx) {
                        out.push(IrStreamEvent::BlockStop { index: idx });
                    } else if state.text_block_open {
                        state.text_block_open = false;
                        out.push(IrStreamEvent::BlockStop { index: idx });
                    } else if state.thinking_block_open {
                        state.thinking_block_open = false;
                        out.push(IrStreamEvent::BlockStop { index: idx });
                    }
                }
            }

            Some(ET_MESSAGE_STOP) => {
                let stop_word = data.member(super::STOP_REASON).and_then(Json::text);
                let stop_reason = stop_word.as_deref();
                state.pending_stop_reason = stop_reason.map(stop_reason_map);

                state.pending_stop_detail = stop_reason.and_then(stop_detail_map);
                state.pending_stop_sequence = data
                    .member(super::ADDITIONAL_MODEL_RESPONSE_FIELDS)
                    .and_then(|f| f.member(keys::STOP_SEQUENCE))
                    .and_then(Json::string);
            }

            Some(ET_METADATA) => {
                let usage_val = data.member(keys::USAGE);
                let mut usage = match read_bedrock_usage(usage_val) {
                    Ok(usage) => usage,
                    Err(refusal) => {
                        out.push(IrStreamEvent::Error(refusal));
                        return;
                    }
                };

                match guardrail_units(data) {
                    Ok(units) => apply_guardrail_usage(&mut usage, units),
                    Err(refusal) => {
                        out.push(IrStreamEvent::Error(refusal));
                        return;
                    }
                };

                read_served_tier(data, &mut usage.detail.service_tier);
                out.push(IrStreamEvent::MessageDelta {
                    stop_reason: state.pending_stop_reason.take(),
                    stop_sequence: state.pending_stop_sequence.take(),
                    usage,
                    stop_detail: state.pending_stop_detail.take(),
                });
                out.push(IrStreamEvent::MessageStop);
            }

            Some(
                exc @ (super::INTERNAL_SERVER_EXCEPTION
                | super::MODEL_STREAM_ERROR_EXCEPTION
                | super::THROTTLING_EXCEPTION
                | super::VALIDATION_EXCEPTION
                | super::SERVICE_UNAVAILABLE_EXCEPTION),
            ) => {
                let message = data.member(keys::MESSAGE).and_then(Json::string);

                let class = super::stream_error_class(exc);
                // A stream exception owns its signal, built on the cold path.
                out.push(IrStreamEvent::Error(crate::codec::protocol::IrError {
                    class,
                    provider_signal: Some(
                        message.unwrap_or_else(|| crate::codec::cold::refusal(exc)),
                    ),
                    retry_after: None,
                }));
            }

            Some(_) | None => {}
        }
    }

    /// A whole answer read from its document (the trait's `read_response`), over the shared tree or
    /// over spans (SR5 ASK-1). A member the shared serde readers still take is handed over by
    /// the bridge tree: the member itself for a tree, its own small tree
    /// for a span.
    fn answer_from<'a, J: RequestDocument<'a>>(
        &self,
        body: J,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        use crate::codec::wire::Kind;
        if body.kind() != Kind::Object {
            return Err(ir_parse_error());
        }
        let obj = body;
        // One scratch for the whole answer: its captures reuse the same buffers.
        let mut scratch = crate::codec::wire::Scratch::default();

        for dropped in [
            super::TRACE,
            super::ADDITIONAL_MODEL_RESPONSE_FIELDS,
            "performanceConfig",
        ] {
            if obj.member(dropped).is_some() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::wire(dropped),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [field = dropped,],
                    "the raw Bedrock Converse response member `{dropped}` has no cross-dialect \
                     representation; modeled fields within it are projected separately"
                );
            }
        }

        let output_val = obj.member(keys::OUTPUT).ok_or_else(ir_parse_error)?;

        let message_val = output_val
            .member(keys::MESSAGE)
            .ok_or_else(ir_parse_error)?;

        let mut ir = crate::codec::ir::IrResponse {
            role: crate::codec::ir::IrRole::Assistant,
            ..Default::default()
        };
        let content = &mut ir.content;
        let block_origins = &mut ir.block_origins;

        {
            let content_arr = message_val
                .member(keys::CONTENT)
                .filter(|v| v.kind() == Kind::Array)
                .ok_or_else(ir_parse_error)?;
            for block_val in content_arr.elems() {
                if let Some(text_val) = block_val.member(keys::TEXT).and_then(Json::string) {
                    content.push(crate::codec::ir::IrBlock::text(text_val));
                    block_origins.response.push(BlockOrigin::at(&RESPONSE_TEXT));
                } else if let Some(tool_use) = block_val
                    .member(super::TOOL_USE_CAMEL)
                    .filter(|t| t.kind() == Kind::Object)
                {
                    let tu_id = tool_use
                        .member(super::TOOL_USE_ID)
                        .and_then(Json::string)
                        .unwrap_or_default();
                    let name = tool_use
                        .member(keys::NAME)
                        .and_then(Json::string)
                        .unwrap_or_default();
                    let input = tool_use
                        .member(keys::INPUT)
                        .map_or_else(crate::codec::json::RawJson::null, |value| {
                            value.capture_input(&mut scratch)
                        });

                    content.push(crate::codec::ir::IrBlock::ToolUse {
                        id: tu_id,
                        name,
                        input,
                        cache_control: None,
                        thought_signature: None,
                    });
                    block_origins
                        .response
                        .push(BlockOrigin::at(&RESPONSE_TOOL_USE));
                } else if let Some(cc) = block_val.member(super::CITATIONS_CONTENT) {
                    content.push(read_bedrock_citations_content(cc));
                    block_origins
                        .response
                        .push(BlockOrigin::at(&RESPONSE_CITATIONS));
                } else if let Some(reasoning) = block_val.member(super::REASONING_CONTENT) {
                    if let Some(block) = read_bedrock_reasoning_block(reasoning) {
                        content.push(block);
                        block_origins
                            .response
                            .push(BlockOrigin::at(&RESPONSE_REASONING));
                    } else {
                        let _native_drop_origin = crate::codec::drops::block_scope(Some(
                            &BlockOrigin::at(&RESPONSE_REASONING),
                        ));
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::THINKING,
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping Converse response reasoningContent block with no decodable \
                             member (neither reasoningText nor redactedContent)"
                        );
                    }
                } else if let Some(image) = block_val.member(keys::IMAGE) {
                    if let Some(block) = read_bedrock_image_block(image, &mut scratch) {
                        content.push(block);
                        block_origins
                            .response
                            .push(BlockOrigin::at(&RESPONSE_IMAGE));
                    } else {
                        let _native_drop_origin = crate::codec::drops::block_scope(Some(
                            &BlockOrigin::at(&RESPONSE_IMAGE),
                        ));
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::IMAGE,
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping Converse response image block with no decodable source \
                             (neither source.bytes nor source.s3Location)"
                        );
                    }
                }
            }
        }

        let stop_word = obj.member(super::STOP_REASON).and_then(Json::text);
        let stop_reason_val = stop_word.as_deref().map(stop_reason_map);

        let stop_detail = stop_word.as_deref().and_then(stop_detail_map);

        let usage_obj = obj.member(keys::USAGE);
        let trace = obj.member(TRACE);

        let mut usage = read_bedrock_usage(usage_obj)?;
        read_served_tier(body, &mut usage.detail.service_tier);

        apply_guardrail_usage(&mut usage, guardrail_trace_units(trace)?);

        ir.stop_reason = stop_reason_val;
        ir.usage = usage;
        ir.stop_sequence = obj
            .member(super::ADDITIONAL_MODEL_RESPONSE_FIELDS)
            .and_then(|f| f.member(keys::STOP_SEQUENCE))
            .and_then(Json::string);
        ir.stop_detail = stop_detail;
        ir.safety = super::read_guardrail_verdicts(trace);
        Ok(ir)
    }
}

#[cfg(test)]
#[path = "tests/reader_block_origin_tests.rs"]
mod block_origin_tests;

/// The wire records of one kind the reader parks in `extra` (`cachePoint`, `guardContent`, and the
/// document, video and search-result blocks), as the JSON text of their carrier
/// `{"messages":[..],"system":[..]}`.
#[derive(Default)]
struct ParkedKind {
    messages: Vec<u8>,
    system: Vec<u8>,
}

impl ParkedKind {
    /// Whether a record was parked: a wire record replaces any caller-supplied member of the same
    /// name; without one the member stays untouched.
    fn started(&self) -> bool {
        !self.messages.is_empty() || !self.system.is_empty()
    }

    /// Park `{b?, block: {kind: value}, i, m?}` in `lane`. `b` is absent (`None`), `null`
    /// (`Some(None)`) or the index of the block the reader modelled out of it.
    fn put<'a, J: Json<'a>>(
        &mut self,
        lane: &'static str,
        m: Option<usize>,
        i: usize,
        b: Option<Option<usize>>,
        kind: &str,
        value: J,
    ) {
        let records = if lane == keys::SYSTEM {
            &mut self.system
        } else {
            &mut self.messages
        };
        if !records.is_empty() {
            records.push(b',');
        }
        let mut record = crate::codec::wire::Obj::open(records);
        match b {
            Some(Some(index)) => record.u64(super::B, index as u64),
            Some(None) => record.null(super::B),
            None => {}
        }
        if let Some(mut block) = record.obj(keys::BLOCK) {
            if let Some(out) = block.key(kind) {
                write_json(out, value);
            }
            block.close();
        }
        record.u64(keys::I, i as u64);
        if let Some(m) = m {
            record.u64(keys::M, m as u64);
        }
        record.close();
    }

    /// The carrier, written as the lanes that hold a record.
    fn write(&self, out: &mut Vec<u8>) {
        out.push(b'{');
        let mut first = true;
        for (lane, records) in [
            (keys::MESSAGES, &self.messages),
            (keys::SYSTEM, &self.system),
        ] {
            if records.is_empty() {
                continue;
            }
            if !first {
                out.push(b',');
            }
            first = false;
            crate::codec::wire::put_str(out, lane);
            out.extend_from_slice(b":[");
            out.extend_from_slice(records);
            out.push(b']');
        }
        out.push(b'}');
    }
}

/// Whether the object `value` holds a member.
fn has_members<'a, J: Json<'a>>(value: J) -> bool {
    let mut any = false;
    value.members(|_, _| any = true);
    any
}
