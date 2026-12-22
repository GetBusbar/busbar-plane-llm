use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::keys;
use crate::codec::proto_codec::ReportedStreamUsage;
use crate::codec::wire::{Raw, Str};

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
    stream_keyed_by_event: false,
    request_code_names: super::REQUEST_CODE_NAMES,
};

impl ProtocolReader for AnthropicReader {
    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let v = legacy::tree(super::super::usage_tail::isolate_tail_usage_object(
            tail,
            b"\"usage\"",
        )?);

        Some(usage::read_anthropic_usage(Some(&v)).ok()?.to_token_usage())
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // The far end's error body read where it lies: two strings, no tree.
        let [code, kind] = crate::codec::wire::document(body)
            .ok()
            .and_then(|json| json.member(keys::ERROR_WORD))
            .map_or([None, None], |error| error.pick([keys::CODE, keys::TYPE]));
        let string_of = |v: Option<Raw<'_>>| v.and_then(Raw::str).map(Str::decode);
        let (provider_code, structured_type) = (string_of(code), string_of(kind));

        let status_code = status.as_u16();
        let is_request_size_status = status_code == 400 || status_code == 413;
        let provider_code = provider_code.or_else(|| {
            if !is_request_size_status {
                return None;
            }
            let text = String::from_utf8_lossy(body);
            let says = |needle: &str| contains_lowered(&text, needle);
            if says("prompt is too long")
                || (says("exceeds the maximum") && (says(keys::TOKEN) || says(keys::CONTEXT)))
            {
                // TODO(cold): RawUpstreamError owns its provider code; mint it in `cold`.
                Some(crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH.to_string())
            } else {
                None
            }
        });

        crate::sdk::upstream::RawUpstreamError {
            http_status: status.as_u16(),
            provider_code,
            structured_type,
            retry_after_secs: None,
        }
    }

    #[cfg(test)]
    fn classify(&self, status: StatusCode, body: &[u8]) -> CanonicalSignal {
        crate::codec::dialect_classify::anthropic(status, body)
    }

    /// Usage rides only `message_start` and `message_delta`, the terminal failure is `error`, and
    /// `message_stop` is the stream's own terminal (designer 1A, l6: the source ended).
    fn same_proto_reads(&self, event_type: &str, _payload: &[u8]) -> bool {
        matches!(
            event_type,
            EVT_MESSAGE_START | EVT_MESSAGE_DELTA | EVT_MESSAGE_STOP | keys::ERROR_WORD
        )
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }

    /// IR-18: a `signature_delta` on the Anthropic wire is Claude's.
    fn stream_signature_origin(
        &self,
        _state: &crate::codec::ir::StreamDecodeState,
    ) -> Option<crate::codec::ir::IrSignatureOrigin> {
        Some(crate::codec::ir::IrSignatureOrigin::Anthropic)
    }

    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        self.request_from_raw(doc.raw())
    }

    fn read_request_body(
        &self,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrRequest, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::{read_request_tree, BodyRefused};
        if busbar_plugin_sdk::json::exceeds_max_depth(body, 127) {
            return read_request_tree(self, body);
        }
        let Some((start, end)) = crate::codec::wire::scan::valid_span(body) else {
            return read_request_tree(self, body);
        };
        self.request_from_raw(Raw::new(&body[start..end]))
            .map_err(BodyRefused::Ir)
    }

    fn recover_response_usage_doc(
        &self,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let usage = answer.tree().get(keys::USAGE)?;
        Some(read_anthropic_usage(Some(usage)).ok()?.to_token_usage())
    }

    fn recover_frame_usage(
        &self,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
    ) -> Option<ReportedStreamUsage> {
        // Asked of every frame that reported nothing, content deltas included: the event decides
        // before the body is read, and only the usage member itself becomes a tree.
        let raw = frame.raw();
        let (usage, at_start) = match frame.event() {
            EVT_MESSAGE_START => (raw.member(keys::MESSAGE)?.member(keys::USAGE)?, true),
            EVT_MESSAGE_DELTA => (raw.member(keys::USAGE)?, false),
            _ => return None,
        };
        if !usage.is_object() {
            return None;
        }
        let usage = read_anthropic_usage(Some(&legacy::tree(usage))).ok()?;
        Some(if at_start {
            ReportedStreamUsage::Start(usage)
        } else {
            ReportedStreamUsage::Trailing(usage)
        })
    }

    fn read_response_frame_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        self.read_frame_events(frame, state, out);
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        self.read_answer(answer.raw())
    }

    /// SR5 ASK-1: the answer read where it lies (`proto_codec::answer_document`), by the same
    /// [`Self::read_answer`] the tree read takes: no tree of the whole answer and no copy of it. A
    /// body the shared tree's reader refuses is read as the default (cold).
    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::{answer_document, read_response_tree, BodyRefused};
        match answer_document(body) {
            Some(doc) => self.read_answer(doc).map_err(BodyRefused::Ir),
            None => read_response_tree(self, host, body),
        }
    }

    fn read_response_validated(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _body: &[u8],
        doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        self.read_answer(doc)
            .map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }
}

impl AnthropicReader {
    /// One wire event of the stream to its IR events. Hot per-token events (`content_block_start`,
    /// `content_block_delta` except `citations_delta`, `content_block_stop`, `message_stop`) read
    /// directly from checked wire bytes (`frame.raw()`) with zero DOM allocation; lifecycle/usage
    /// frames (`message_start`, `message_delta`, `error`) consult `frame.tree()`.
    fn read_frame_events(
        &self,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        use crate::codec::wire::Json;
        let event_type = frame.event();
        let raw = frame.raw();
        if matches!(
            event_type,
            EVT_CONTENT_BLOCK_START | EVT_CONTENT_BLOCK_DELTA | EVT_CONTENT_BLOCK_STOP
        ) && raw
            .member(keys::INDEX)
            .and_then(Raw::as_u64)
            .is_some_and(|index| index > MAX_ANTHROPIC_BLOCK_INDEX)
        {
            out.push(IrStreamEvent::Error(IrError {
                class: StatusClass::ServerError,
                provider_signal: Some(
                    "upstream content block index exceeds the supported range".into(),
                ),
                retry_after: None,
            }));
            return;
        }

        match event_type {
            EVT_MESSAGE_START => {
                let data = frame.tree();
                let Some(msg) = data.get(keys::MESSAGE) else {
                    return;
                };
                let Some(role_str) = msg.get(keys::ROLE).and_then(|r| r.as_str()) else {
                    return;
                };
                let role = match role_str {
                    keys::USER => crate::codec::ir::IrRole::User,
                    keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
                    _ => return,
                };
                let usage = match msg
                    .get(keys::USAGE)
                    .map(|u| read_anthropic_usage(Some(u)))
                    .transpose()
                {
                    Ok(usage) => usage,
                    Err(refusal) => {
                        out.push(IrStreamEvent::Error(refusal));
                        return;
                    }
                };
                let id = msg.get(keys::ID).and_then(|i| i.as_str()).map(String::from);
                let model = msg
                    .get(keys::MODEL)
                    .and_then(|m| m.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                out.push(IrStreamEvent::MessageStart {
                    role,
                    usage,
                    id,
                    created: None,
                    model,
                });
            }

            EVT_CONTENT_BLOCK_START => {
                let Some(index) = read_clamped_block_index(raw) else {
                    return;
                };
                let block = raw.member(super::CONTENT_BLOCK);
                let [ty_val, id_val, name_val, data_val, text_val] = block.map_or([None; 5], |b| {
                    b.pick([keys::TYPE, keys::ID, keys::NAME, keys::DATA, keys::TEXT])
                });
                let block_type = ty_val.and_then(Json::text);
                state.open_tools.remove(&index);
                state.block_origins.remove(&index);
                let malformed_tool = block_type.as_deref() == Some(STOP_TOOL_USE)
                    && [id_val, name_val]
                        .into_iter()
                        .any(|v| !v.and_then(Raw::str).is_some_and(|value| !value.is_empty()));
                if block_type
                    .as_deref()
                    .is_none_or(|t| !is_streamed_anthropic_block_type(t))
                    || malformed_tool
                {
                    state.open_tools.insert(index);
                    if malformed_tool {
                        crate::codec::plane_warn!(
                            index,
                            "dropping malformed upstream tool block and its deltas: missing tool identity"
                        );
                    }
                    return;
                }
                let kind = block_type.as_deref().unwrap_or("");
                if kind == BLOCK_TYPE_REDACTED_THINKING {
                    let bytes = data_val
                        .and_then(Raw::str)
                        .map_or_else(String::new, Str::decode);
                    if let Some(origin) = stream_block_origin(BLOCK_TYPE_REDACTED_THINKING) {
                        state.block_origins.insert(index, origin);
                    }
                    out.push(IrStreamEvent::BlockStart {
                        index,
                        block: IrBlockMeta::RedactedThinking,
                        refusal: false,
                    });
                    out.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::RedactedReasoningDelta(bytes),
                    });
                    return;
                }
                let meta = match kind {
                    keys::TEXT => IrBlockMeta::Text,
                    keys::THINKING => IrBlockMeta::Thinking { kind: None },
                    STOP_TOOL_USE => {
                        let Some(id) = id_val.and_then(Raw::str).map(Str::decode) else {
                            return;
                        };
                        let Some(name) = name_val.and_then(Raw::str).map(Str::decode) else {
                            return;
                        };
                        IrBlockMeta::ToolUse { id, name }
                    }
                    keys::IMAGE => IrBlockMeta::Image,
                    _ => return,
                };
                let is_text = matches!(meta, IrBlockMeta::Text);
                if let Some(origin) = stream_block_origin(kind) {
                    state.block_origins.insert(index, origin);
                }
                out.push(IrStreamEvent::BlockStart {
                    index,
                    block: meta,
                    refusal: false,
                });
                if is_text {
                    if let Some(text) = text_val.and_then(Raw::str).filter(|t| !t.is_empty()) {
                        out.push(IrStreamEvent::BlockDelta {
                            index,
                            delta: IrDelta::TextDelta(text.decode()),
                        });
                    }
                }
            }

            EVT_CONTENT_BLOCK_DELTA => {
                let Some(index) = read_clamped_block_index(raw) else {
                    return;
                };
                if state.open_tools.contains(&index) {
                    return;
                }
                let Some(delta_val) = raw.member(keys::DELTA) else {
                    return;
                };
                let [ty_val, text_val, thinking_val, partial_val, input_val, sig_val] = delta_val
                    .pick([
                        keys::TYPE,
                        keys::TEXT,
                        keys::THINKING,
                        super::PARTIAL_JSON,
                        "input_json",
                        keys::SIGNATURE,
                    ]);
                let Some(delta_type) = ty_val.and_then(Json::text) else {
                    return;
                };
                let delta = match delta_type.as_ref() {
                    DELTA_TYPE_TEXT => {
                        let Some(text) = text_val.and_then(Raw::str).map(Str::decode) else {
                            return;
                        };
                        IrDelta::TextDelta(text)
                    }
                    DELTA_TYPE_THINKING => {
                        let Some(thinking) = thinking_val.and_then(Raw::str).map(Str::decode)
                        else {
                            return;
                        };
                        IrDelta::ThinkingDelta(thinking)
                    }
                    DELTA_TYPE_INPUT_JSON => {
                        let Some(json) = partial_val
                            .or(input_val)
                            .and_then(Raw::str)
                            .map(Str::decode)
                        else {
                            return;
                        };
                        IrDelta::InputJsonDelta(json)
                    }
                    DELTA_TYPE_SIGNATURE => {
                        let Some(signature) = sig_val.and_then(Raw::str).map(Str::decode) else {
                            return;
                        };
                        IrDelta::SignatureDelta(signature)
                    }
                    DELTA_TYPE_CITATIONS => {
                        let Some(citation_val) = frame
                            .tree()
                            .get(keys::DELTA)
                            .and_then(|d| d.get(keys::CITATION))
                        else {
                            return;
                        };
                        IrDelta::CitationsDelta(vec![read_citation(citation_val)])
                    }
                    _ => return,
                };
                out.push(IrStreamEvent::BlockDelta { index, delta });
            }

            EVT_CONTENT_BLOCK_STOP => {
                let Some(index) = read_clamped_block_index(raw) else {
                    return;
                };
                if state.open_tools.remove(&index) {
                    return;
                }
                out.push(IrStreamEvent::BlockStop { index });
            }

            EVT_MESSAGE_DELTA => {
                let data = frame.tree();
                let Some(delta) = data.get(keys::DELTA) else {
                    return;
                };
                let stop_reason = delta
                    .get(super::STOP_REASON)
                    .and_then(|r| r.as_str())
                    .map(read_anthropic_stop_reason);
                let stop_sequence = delta
                    .get(keys::STOP_SEQUENCE)
                    .and_then(|s| s.as_str())
                    .map(String::from);
                let usage_val = data.get(keys::USAGE);
                let usage = match read_anthropic_usage(usage_val) {
                    Ok(usage) => usage,
                    Err(refusal) => {
                        out.push(IrStreamEvent::Error(refusal));
                        return;
                    }
                };
                let stop_detail = read_anthropic_stop_detail(
                    delta.get(super::STOP_REASON).and_then(|r| r.as_str()),
                    delta.get(super::STOP_DETAILS),
                );
                out.push(IrStreamEvent::MessageDelta {
                    stop_reason,
                    stop_sequence,
                    usage,
                    stop_detail,
                });
            }

            EVT_MESSAGE_STOP => {
                out.push(IrStreamEvent::MessageStop);
            }

            keys::ERROR_WORD => {
                let data = frame.tree();
                let Some(err_val) = data.get(keys::ERROR_WORD) else {
                    out.push(IrStreamEvent::Error(IrError {
                        class: StatusClass::ServerError,
                        provider_signal: None,
                        retry_after: None,
                    }));
                    return;
                };
                let type_token = err_val.get(keys::TYPE).and_then(|t| t.as_str());
                let provider_signal = type_token.map(String::from);
                let class = stream_error_class(type_token);
                out.push(IrStreamEvent::Error(IrError {
                    class,
                    provider_signal,
                    retry_after: None,
                }));
            }

            _ => {}
        }
    }

    /// A whole answer read from its document (the trait's `read_response`): over the plane's tree
    /// (the tree read) or over spans (SR5 ASK-1), one reading for both. Each content block, the
    /// usage and the stop details are handed to their shared tree readers as their own subtrees
    /// ([`crate::codec::proto_codec::AnswerValue::tree`]); every other member is read as it lies.
    fn read_answer<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
        &self,
        body: J,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        use crate::codec::wire::{Json, Kind};
        if body.kind() != Kind::Object {
            return Err(ir_parse_error());
        }
        let obj = body;

        let role = match obj
            .member(keys::ROLE)
            .and_then(Json::text)
            .as_deref()
            .unwrap_or("")
        {
            keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
            _ => return Err(ir_parse_error()),
        };

        let content_val = obj.member(keys::CONTENT).ok_or_else(ir_parse_error)?;
        if content_val.kind() != Kind::Array {
            return Err(ir_parse_error());
        }
        let mut content: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();
        let mut scratch = crate::codec::wire::Scratch::default();
        for block_val in content_val.elems() {
            if !super::RESPONSE_BLOCKS.iter().all(|g| g.models(block_val)) {
                continue;
            }
            let (block, origin) =
                read_block_with_origin_in(block_val, OriginSite::Response, &mut scratch)?;
            content.push(block);
            block_origins.response.push(origin);
        }

        let stop_word = obj.member(super::STOP_REASON).and_then(Json::text);
        let stop_reason = stop_word.as_deref().map(read_anthropic_stop_reason);

        let usage_val = obj.member(keys::USAGE).map(|usage| usage.tree());

        let usage = read_anthropic_usage(usage_val.as_deref())?;

        let model = obj
            .member(keys::MODEL)
            .and_then(Json::text)
            .filter(|s| !s.is_empty())
            .map(std::borrow::Cow::into_owned);

        let id = obj
            .member(keys::ID)
            .and_then(Json::text)
            .map(std::borrow::Cow::into_owned);

        let stop_sequence = obj
            .member(keys::STOP_SEQUENCE)
            .and_then(Json::text)
            .map(std::borrow::Cow::into_owned);

        let stop_details = obj
            .member(super::STOP_DETAILS)
            .map(|details| details.tree());

        Ok(crate::codec::ir::IrResponse {
            logprobs: Vec::new(),
            role,
            content,
            block_origins,
            stop_reason,
            usage,
            model,
            id,
            created: None,
            system_fingerprint: None,
            stop_sequence,

            request_echo: None,

            stop_detail: read_anthropic_stop_detail(stop_word.as_deref(), stop_details.as_deref()),
            ..Default::default()
        })
    }
}

/// The usage of a whole answer (its member names checked unique) read without decoding its content.
/// `None` for every answer [`AnthropicReader::read_answer`] refuses, or may refuse: the caller then
/// takes that read, which alone decides a refusal.
pub(crate) fn response_usage_only(doc: Raw<'_>) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let [role, content, usage] = doc.pick([keys::ROLE, keys::CONTENT, keys::USAGE]);
    if !role
        .and_then(Raw::str)
        .is_some_and(|role| role.is(keys::ASSISTANT))
    {
        return None;
    }
    let content = content.filter(|content| content.is_array())?;
    let refusable = |block: Raw<'_>| {
        super::RESPONSE_BLOCKS.iter().all(|g| g.models(block)) && !reads_as_answer_block(block)
    };
    if content.elems().any(refusable) {
        return None;
    }
    let usage = usage.map(crate::codec::proto_codec::AnswerValue::tree);
    Some(
        read_anthropic_usage(usage.as_deref())
            .ok()?
            .to_token_usage(),
    )
}

/// Whether [`read_block_with_origin_in`] is sure to read `block`: a kind an answer holds, with the
/// members that read requires. A kind only a request holds says no, whether or not it reads.
fn reads_as_answer_block(block: Raw<'_>) -> bool {
    let [kind, text, id, cache_control] =
        block.pick([keys::TYPE, keys::TEXT, keys::ID, super::CACHE_CONTROL]);
    let Some(kind) = kind.and_then(Raw::str) else {
        return false;
    };
    if kind.is(WEB_SEARCH_TOOL_RESULT) {
        return true;
    }
    let carried = if kind.is(keys::TEXT) {
        text.is_none_or(Raw::is_string)
    } else if kind.is(STOP_TOOL_USE) {
        id.and_then(Raw::str).is_some_and(|id| !id.is_empty())
    } else {
        kind.is(keys::THINKING) || kind.is(BLOCK_TYPE_REDACTED_THINKING)
    };
    carried && read_cache_control(cache_control).is_ok()
}

/// Whether the ASCII-lowercase `needle` occurs in `hay` lowercased, read through per-char
/// lowering instead of a lowered copy of the whole body. Same answer as
/// `hay.to_lowercase().contains(needle)`: the only multi-char lowering (U+0130) starts with its
/// ASCII `i`, and the final-sigma rule only swaps one non-ASCII sigma for another.
fn contains_lowered(hay: &str, needle: &str) -> bool {
    hay.char_indices().any(|(at, _)| {
        let mut lowered = hay[at..].chars().flat_map(char::to_lowercase);
        needle.chars().all(|n| lowered.next() == Some(n))
    })
}

#[cfg(test)]
#[path = "tests/reader_block_origin_tests.rs"]
mod block_origin_tests;

impl AnthropicReader {
    /// Zero-DOM Anthropic `/v1/messages` request reader over checked wire bytes (`Raw`).
    fn request_from_raw(&self, doc: Raw<'_>) -> Result<crate::codec::ir::IrRequest, IrError> {
        use crate::codec::wire::{Json, Kind};
        if !doc.is_object() {
            return Err(ir_parse_error());
        }
        let mut scratch = crate::codec::wire::Scratch::default();
        let [sentinel_val, system_val, messages_val, tools_val, max_tokens_val, tool_choice_val, metadata_val, thinking_val, output_config_val, output_format_legacy, stream_val] =
            doc.pick([
                ANTHROPIC_UNMODELED_BLOCKS_SENTINEL,
                keys::SYSTEM,
                keys::MESSAGES,
                keys::TOOLS,
                keys::MAX_TOKENS,
                keys::TOOL_CHOICE,
                keys::METADATA,
                keys::THINKING,
                keys::OUTPUT_CONFIG,
                keys::OUTPUT_FORMAT,
                keys::STREAM,
            ]);

        if sentinel_val.is_some() {
            return Err(ir_parse_error());
        }

        let mut extra = crate::codec::ir::IrRequest::default().extra;
        let mut system_blocks: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();
        let mut system_turns_folded: usize = 0;
        let mut system_folds: Vec<crate::codec::ir::IrSystemFold> = Vec::new();

        if let Some(system_val) = system_val {
            if let Some(text) = system_val.str() {
                system_blocks.push(crate::codec::ir::IrBlock::Text {
                    text: text.decode(),
                    cache_control: None,
                    citations: Vec::new(),
                    refusal: false,
                });
                block_origins.system.push(string_origin(OriginSite::System));
            } else if system_val.is_array() {
                let (blocks, origins) = read_blocks_with_origins_in(
                    system_val.elems(),
                    OriginSite::System,
                    &mut scratch,
                )?;
                system_blocks.extend(blocks);
                block_origins.system.extend(origins);
            } else {
                return Err(ir_parse_error());
            }
        }

        let mut messages: Vec<crate::codec::ir::IrMessage> = Vec::new();
        let mut unmodeled_blocks: Vec<Value> = Vec::new();
        if let Some(messages_val) = messages_val {
            if !messages_val.is_array() {
                return Err(ir_parse_error());
            }
            for msg_val in messages_val.elems() {
                let (msg, origins) = read_message_with_origins(msg_val, &mut scratch)?;
                if msg.role == crate::codec::ir::IrRole::System {
                    system_turns_folded += 1;
                    let blocks_before = system_blocks.len();
                    system_blocks.extend(msg.content);
                    block_origins.system.extend(origins);
                    crate::codec::ir::IrSystemFold::record(
                        &mut system_folds,
                        messages.len(),
                        crate::codec::ir::IrSystemRole::System,
                        blocks_before,
                        system_blocks.len(),
                    );
                } else {
                    stash_unmodeled_blocks(msg_val, messages.len(), &mut unmodeled_blocks);
                    messages.push(msg);
                    block_origins.messages.push(origins);
                }
            }
        }
        if !unmodeled_blocks.is_empty() {
            extra.insert(
                ANTHROPIC_UNMODELED_BLOCKS_SENTINEL.to_string(),
                Value::from(unmodeled_blocks),
            );
        }

        let mut tools: Vec<crate::codec::ir::IrTool> = Vec::new();
        let mut hosted_tools: Vec<crate::codec::ir::IrHostedTool> = Vec::new();
        if let Some(tools_val) = tools_val {
            if !tools_val.is_array() {
                return Err(ir_parse_error());
            }
            for tool_val in tools_val.elems() {
                super::slots::validate_hosted_tool(tool_val)?;
                match read_hosted_tool(tool_val) {
                    Some(hosted) => hosted_tools.push(hosted),
                    None => tools.push(read_tool_in(tool_val, &mut scratch)?),
                }
            }
        }

        // An explicit zero prewarms the prompt cache without generating a response.
        let max_tokens = max_tokens_val
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_u64()
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(ir_parse_error)
            })
            .transpose()?;

        let tool_choice = read_anthropic_tool_choice(tool_choice_val);
        if tool_choice_val.is_some_and(|value| !value.is_null()) && tool_choice.is_none() {
            return Err(ir_parse_error());
        }

        let disable_parallel =
            tool_choice_val.and_then(|tc| tc.member(super::DISABLE_PARALLEL_TOOL_USE));
        let parallel_tool_calls = disable_parallel
            .and_then(Raw::as_bool)
            .map(|disabled| !disabled);
        if disable_parallel.is_some_and(|value| !matches!(value.kind(), Kind::Null | Kind::Bool)) {
            return Err(ir_parse_error());
        }

        let user = metadata_val
            .and_then(|m| m.member(super::USER_ID))
            .and_then(Raw::str)
            .map(Str::decode);

        let thinking_type = thinking_val
            .and_then(|t| t.member(keys::TYPE))
            .and_then(Json::text);
        let effort = output_config_val
            .and_then(|c| c.member(keys::EFFORT))
            .and_then(Json::text)
            .as_deref()
            .and_then(read_anthropic_effort_word);
        let reasoning = match thinking_type.as_deref() {
            Some(keys::ENABLED) => thinking_val
                .and_then(|t| t.member(keys::BUDGET_TOKENS))
                .and_then(Raw::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map(crate::codec::ir::IrReasoningAsk::Budget),
            Some(THINKING_TYPE_ADAPTIVE) => Some(
                effort
                    .map(crate::codec::ir::IrReasoningAsk::Effort)
                    .unwrap_or(crate::codec::ir::IrReasoningAsk::Dynamic),
            ),
            Some(THINKING_TYPE_DISABLED) => Some(crate::codec::ir::IrReasoningAsk::Off),
            None => effort.map(crate::codec::ir::IrReasoningAsk::Effort),
            Some(_) => None,
        };
        let reasoning_is_budget =
            matches!(reasoning, Some(crate::codec::ir::IrReasoningAsk::Budget(_)));

        let response_format = output_config_val
            .and_then(|c| c.member(keys::FORMAT))
            .or(output_format_legacy)
            .and_then(|v| read_anthropic_output_format(v, &mut scratch));
        let stream = stream_val.and_then(Raw::as_bool).unwrap_or(false);
        if stream_val.is_some_and(|value| !matches!(value.kind(), Kind::Null | Kind::Bool)) {
            return Err(ir_parse_error());
        }

        crate::codec::carry::keep_unmodelled_doc(
            super::map::REQUEST,
            doc,
            &mut scratch,
            &mut extra,
        );

        if reasoning_is_budget {
            extra.remove(keys::THINKING);
        }

        if response_format.is_some() && output_format_legacy.is_some() {
            extra.remove(keys::OUTPUT_FORMAT);
        }

        let mut ir = crate::codec::ir::IrRequest {
            reasoning,
            user,
            parallel_tool_calls,
            system: system_blocks,
            system_turns_folded,
            system_folds,
            messages,
            block_origins,
            tools,
            max_tokens,
            tool_choice,
            stream,
            response_format,
            extra,
            hosted_tools,
            ..Default::default()
        };
        crate::codec::carry::read_fields_doc(super::map::REQUEST, doc, &mut ir);
        Ok(ir)
    }
}
