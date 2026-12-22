use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::ir::ir_encode::{synth_response_tool_call_id, tool_input_from_arguments};
use crate::codec::wire::{Raw, Str};

/// Zero-DOM `wire_index` over `Raw`: `output_index` also rejects duplicate keys (matching
/// `tool_usage::mask_ambiguous_event`, which masks duplicate `output_index` to `false`).
fn wire_index_raw(raw: Raw<'_>, key: &str, unique: bool) -> Option<usize> {
    let mut found: Option<Raw<'_>> = None;
    let mut count = 0usize;
    let bytes = raw.bytes();
    busbar_plugin_sdk::spans::scan(bytes, 0, |m| {
        if m.is(key) {
            count += 1;
            found = bytes.get(m.value_start..m.value_end).map(Raw::new);
        }
    })?;
    if unique && count > 1 {
        return None;
    }
    let value = match found {
        None => 0,
        Some(value) => value.as_u64()?,
    };
    (value <= MAX_OUTPUT_INDEX as u64).then_some(value as usize)
}

fn part_index_raw(raw: Raw<'_>, state: &mut crate::codec::ir::StreamDecodeState) -> Option<usize> {
    let output = wire_index_raw(raw, OUTPUT_INDEX, true)?;
    let content = wire_index_raw(raw, "content_index", false)?;
    part_index_at(output, content, state)
}

/// Preserve the legacy item index for the first part and reserve a disjoint, bounded
/// range for subsequent parts. Never clamp distinct malformed wire identities together.
fn part_index(data: &Value, state: &mut crate::codec::ir::StreamDecodeState) -> Option<usize> {
    let output = wire_index(data, OUTPUT_INDEX)?;
    let content = wire_index(data, "content_index")?;
    part_index_at(output, content, state)
}

/// [`part_index`] for positions already in hand (a snapshot walk), bounded like a wire index.
fn part_index_at(
    output: usize,
    content: usize,
    state: &mut crate::codec::ir::StreamDecodeState,
) -> Option<usize> {
    if output > MAX_OUTPUT_INDEX || content > MAX_OUTPUT_INDEX {
        return None;
    }
    if let Some(&index) = state.responses_parts.get(&(output, content)) {
        return Some(index);
    }
    if state.responses_parts.len() >= MAX_OPEN_TOOLS {
        return None;
    }
    let index = if content == 0 {
        output
    } else {
        MAX_OUTPUT_INDEX + 1 + state.responses_parts.len()
    };
    state.responses_parts.insert((output, content), index);
    Some(index)
}

fn wire_index(data: &Value, key: &str) -> Option<usize> {
    let value = match data.get(key) {
        None => 0,
        Some(value) => value.as_u64()?,
    };
    (value <= MAX_OUTPUT_INDEX as u64).then_some(value as usize)
}

fn invalid_stream_index() -> IrStreamEvent {
    // TODO(cold): IrError owns its signal as a String.
    let provider_signal = Some("invalid_response_index".to_string());
    IrStreamEvent::Error(IrError {
        class: StatusClass::ServerError,
        provider_signal,
        retry_after: None,
    })
}

fn emit_refusal_text(
    index: usize,
    text: &str,
    snapshot: bool,
    source: &'static crate::codec::ir::IrBlockSource,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if text.is_empty() || state.responses_closed.contains(&index) {
        return;
    }
    state.refusal_seen = true;
    let seen = state.tool_ir_index.contains_key(&index);
    let text_key = index + TEXT_INDEX_KEY_OFFSET;
    if (snapshot && seen) || (seen && !state.open_tools.contains(&text_key)) {
        return;
    }
    if !seen {
        if state.open_tools.contains(&index) || state.open_tools.contains(&text_key) {
            return;
        }
        if state.open_tools.len() >= MAX_OPEN_TOOLS {
            out.push(invalid_stream_index());
            return;
        }
        state.open_tools.insert(text_key);
        state.tool_ir_index.insert(index, index);
        state
            .block_origins
            .insert(index, crate::codec::ir::IrBlockOrigin::at(source));
        out.push(IrStreamEvent::BlockStart {
            index,
            block: crate::codec::ir::IrBlockMeta::Text,
            refusal: true,
        });
    }
    out.push(IrStreamEvent::BlockDelta {
        index,
        delta: crate::codec::ir::IrDelta::TextDelta(text.to_string()),
    });
}

fn close_open_blocks(
    out: &mut Vec<IrStreamEvent>,
    state: &mut crate::codec::ir::StreamDecodeState,
) {
    // The open set is ordered, so its plain keys and its text keys (offset) are each ascending:
    // merge the two runs in place for the ascending, de-duplicated block indices.
    let open = std::mem::take(&mut state.open_tools);
    let mut plain = open.range(..TEXT_INDEX_KEY_OFFSET).copied().peekable();
    let mut text = open
        .range(TEXT_INDEX_KEY_OFFSET..)
        .map(|&key| key - TEXT_INDEX_KEY_OFFSET)
        .peekable();
    let mut last = None;
    loop {
        let index = match (plain.peek(), text.peek()) {
            (Some(&p), Some(&t)) if p <= t => plain.next(),
            (Some(_), Some(_)) | (None, Some(_)) => text.next(),
            (Some(_), None) => plain.next(),
            (None, None) => None,
        };
        let Some(index) = index else {
            break;
        };
        if last == Some(index) {
            continue;
        }
        last = Some(index);
        state.responses_closed.insert(index);
        out.push(IrStreamEvent::BlockStop { index });
    }
}

/// Add a block the assistant produced (a tool call or a thought) to the replayed conversation. The
/// Responses input lists each as an item of its own, though one turn produced them: it joins the
/// assistant turn it follows, unless a system item stood between the two.
fn push_assistant_block(
    messages: &mut Vec<crate::codec::ir::IrMessage>,
    origins: &mut Vec<Vec<crate::codec::ir::IrBlockOrigin>>,
    system_folds: &[crate::codec::ir::IrSystemFold],
    block: crate::codec::ir::IrBlock,
    origin: crate::codec::ir::IrBlockOrigin,
) {
    let after_system = system_folds
        .last()
        .is_some_and(|fold| fold.before == messages.len());
    let turn = messages
        .last_mut()
        .filter(|turn| !after_system && turn.role == crate::codec::ir::IrRole::Assistant);
    if let (Some(turn), Some(turn_origins)) = (turn, origins.last_mut()) {
        turn.content.push(block);
        turn_origins.push(origin);
        return;
    }
    messages.push(crate::codec::ir::IrMessage {
        role: crate::codec::ir::IrRole::Assistant,
        content: vec![block],
    });
    origins.push(vec![origin]);
}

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
        defaults: super::ANSWER_DEFAULTS,
        reroot: None,
    }),
    stream_carried: Some(crate::codec::drops::Carried {
        map: super::map::STREAM_PATHS,
        code: super::STREAM_CODE,
        drops: super::STREAM_DROPS,
        defaults: super::ANSWER_DEFAULTS,
        reroot: Some(super::STREAM_REROOT),
    }),
    stream_keyed_by_event: false,
    request_code_names: super::REQUEST_CODE_NAMES,
};

impl ProtocolReader for ResponsesReader {
    fn recover_response_usage_doc(
        &self,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        // The recovery of a refused answer (cold) still reads the whole answer as a tree.
        let body = crate::codec::proto_codec::whole_answer_tree(answer.tree());
        let usage = body.get(keys::USAGE);
        if usage.is_none() && body.get("tool_usage").is_none() && body.get("output").is_none() {
            return None;
        }

        let measured = read_responses_usage(usage, Some(body)).ok()?;
        (usage.is_some_and(|value| !value.is_null())
            || measured
                .detail
                .exact_counts
                .as_ref()
                .is_some_and(|counts| !counts.is_empty())
            || !measured.detail.refused_counts.is_empty())
        .then(|| measured.to_token_usage())
    }

    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let v = legacy::tree(super::super::usage_tail::isolate_tail_usage_object(
            tail,
            b"\"usage\"",
        )?);

        Some(read_responses_usage(Some(&v), None).ok()?.to_token_usage())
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
            .filter(|error| error.is_object())
            .map_or([None, None], |error| error.pick([keys::CODE, keys::TYPE]));
        let string_of = |v: Option<Raw<'_>>| v.and_then(Raw::str).map(Str::decode);
        let (provider_code, structured_type) = (string_of(code), string_of(kind));

        let provider_code = provider_code.or_else(|| {
            let oversized_status =
                status == StatusCode::BAD_REQUEST || status == StatusCode::PAYLOAD_TOO_LARGE;
            if !oversized_status {
                return None;
            }
            // TODO(cold): an oversized-request refusal body is lowered once for the prose scan.
            let lower = String::from_utf8_lossy(body).to_lowercase();
            if !crate::codec::dialect::context_length_prose_scan(&lower) {
                return None;
            }
            // TODO(cold): RawUpstreamError owns its provider code as a String.
            let code = crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH.to_string();
            Some(code)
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
        crate::codec::dialect_classify::bearer(status.as_u16(), body)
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

    fn read_response_frame_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        let event_type = frame.event();
        match event_type {
            EVT_OUTPUT_TEXT_DELTA
            | EVT_REFUSAL_DELTA
            | EVT_REFUSAL_DONE
            | EVT_FUNCTION_CALL_ARGS_DELTA
            | EVT_REASONING_TEXT_DELTA
            | EVT_REASONING_SUMMARY_TEXT_DELTA
            | EVT_CONTENT_PART_DONE => {
                self.read_hot_delta_raw(event_type, frame.raw(), state, out);
            }
            EVT_RESPONSE_CREATED
            | "response.in_progress"
            | EVT_OUTPUT_ITEM_ADDED
            | EVT_OUTPUT_ITEM_DONE
            | EVT_OUTPUT_TEXT_ANNOTATION_ADDED
            | EVT_RESPONSE_COMPLETED
            | EVT_RESPONSE_FAILED
            | EVT_RESPONSE_INCOMPLETE
            | "error" => {
                out.extend(self.events_from(event_type, frame.tree(), state));
            }
            _ => {}
        }
    }

    /// A terminal frame refused for its content (an invalid part index) still reports the
    /// generation the far end bills.
    fn recover_frame_usage(
        &self,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
    ) -> Option<crate::codec::proto_codec::ReportedStreamUsage> {
        if !matches!(
            frame.event(),
            EVT_RESPONSE_COMPLETED | EVT_RESPONSE_FAILED | EVT_RESPONSE_INCOMPLETE
        ) {
            return None;
        }
        let response = frame.tree().get(keys::RESPONSE)?;
        let usage = response.get(keys::USAGE).filter(|u| u.is_object())?;
        read_responses_usage(Some(usage), Some(response))
            .ok()
            .map(crate::codec::proto_codec::ReportedStreamUsage::Trailing)
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        self.answer_in_place(answer.bytes(), answer.raw())
    }

    /// The answer with its ambiguous tool-usage members masked (`tool_usage::mask_ambiguous`: the
    /// accounting view only, the relayed bytes stay as they are), read as [`Self::read_response_doc`].
    ///
    /// SR5 ASK-1: read where it lies (`proto_codec::answer_document`, then
    /// [`Self::answer_in_place`]: the masked members read as `false`), with no tree of the whole
    /// answer and no copy of it. A body the shared tree's reader refuses is read through the shared
    /// tree (cold).
    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::BodyRefused;
        if let Some(doc) = crate::codec::proto_codec::answer_document(body) {
            return self.answer_in_place(body, doc).map_err(BodyRefused::Ir);
        }
        self.read_response_shared(host, body)
    }

    fn read_response_validated(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
        doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        self.answer_in_place(body, doc)
            .map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }

    /// IR-18: a reasoning item's `encrypted_content` on the Responses wire is OpenAI-minted.
    fn stream_signature_origin(
        &self,
        _state: &crate::codec::ir::StreamDecodeState,
    ) -> Option<crate::codec::ir::IrSignatureOrigin> {
        Some(crate::codec::ir::IrSignatureOrigin::OpenAi)
    }

    /// Aggregate usage and failures ride terminal events; completed-call facts also ride item
    /// and tool completion events. The relay resolves the event name before calling this hook.
    fn same_proto_reads(&self, event_type: &str, _payload: &[u8]) -> bool {
        matches!(
            event_type,
            EVT_RESPONSE_COMPLETED
                | EVT_RESPONSE_FAILED
                | EVT_RESPONSE_INCOMPLETE
                | "error"
                | EVT_OUTPUT_ITEM_ADDED
                | EVT_OUTPUT_ITEM_DONE
                | "response.image_generation_call.completed"
                | "response.code_interpreter_call.completed"
        )
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }
}

impl ResponsesReader {
    /// Zero-DOM OpenAI Responses `/v1/responses` request reader over checked wire bytes (`Raw`).
    fn request_from_raw(&self, doc: Raw<'_>) -> Result<crate::codec::ir::IrRequest, IrError> {
        use crate::codec::wire::{Json, Kind};
        if !doc.is_object() {
            return Err(ir_parse_error());
        }
        let mut scratch = crate::codec::wire::Scratch::default();
        let mut any_member = false;
        doc.members(|_, _| any_member = true);
        if !any_member {
            return Err(ir_parse_error());
        }

        let [prev_resp_id_val, store_val, instructions_val, input_val, tools_val, max_output_val, stream_val, tool_choice_val, text_val, model_val, reasoning_val, parallel_val, top_logprobs_val, include_val, user_val] =
            doc.pick([
                PREVIOUS_RESPONSE_ID,
                FIELD_STORE,
                keys::INSTRUCTIONS,
                keys::INPUT,
                keys::TOOLS,
                INCOMPLETE_REASON_MAX_OUTPUT,
                keys::STREAM,
                keys::TOOL_CHOICE,
                keys::TEXT,
                keys::MODEL,
                keys::REASONING,
                keys::PARALLEL_TOOL_CALLS,
                keys::TOP_LOGPROBS,
                INCLUDE,
                keys::USER,
            ]);

        if prev_resp_id_val.is_some_and(|v| !matches!(v.kind(), Kind::Null | Kind::String)) {
            return Err(ir_parse_error());
        }
        if store_val.is_some_and(|v| !matches!(v.kind(), Kind::Null | Kind::Bool)) {
            return Err(ir_parse_error());
        }

        let mut extra = crate::codec::ir::IrRequest::default().extra;
        let mut system_blocks: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();
        let mut system_turns_folded: usize = 0;
        let mut system_folds: Vec<crate::codec::ir::IrSystemFold> = Vec::new();
        let (mut saw_system, mut saw_developer, mut saw_instructions) = (false, false, false);

        if let Some(instructions) = instructions_val
            .and_then(Raw::str)
            .filter(|s| !s.is_empty())
        {
            saw_instructions = true;
            system_blocks.push(crate::codec::ir::IrBlock::text(instructions.decode()));
            block_origins
                .system
                .push(crate::codec::ir::IrBlockOrigin::at(&origin::INSTRUCTIONS));
        }

        let mut messages: Vec<crate::codec::ir::IrMessage> = Vec::new();

        if let Some(input_val) = input_val {
            if !matches!(input_val.kind(), Kind::Null | Kind::String | Kind::Array) {
                return Err(ir_parse_error());
            }
            if let Some(text) = input_val.str() {
                messages.push(crate::codec::ir::IrMessage {
                    role: crate::codec::ir::IrRole::User,
                    content: vec![crate::codec::ir::IrBlock::Text {
                        text: text.decode(),
                        cache_control: None,
                        citations: Vec::new(),
                        refusal: false,
                    }],
                });
                block_origins
                    .messages
                    .push(vec![crate::codec::ir::IrBlockOrigin::at(
                        &origin::INPUT_STRING,
                    )]);
            } else if input_val.is_array() {
                // One warning per request, however many late system items it holds.
                let mut warned_late_system = false;
                for item in input_val.elems() {
                    let [ty_val, text_val_item, ann_val, call_id_val, name_val, args_val, output_val, content_val, role_val, id_val, enc_val] =
                        if item.is_object() {
                            item.pick([
                                keys::TYPE,
                                keys::TEXT,
                                keys::ANNOTATIONS,
                                CALL_ID,
                                keys::NAME,
                                keys::ARGUMENTS,
                                keys::OUTPUT,
                                keys::CONTENT,
                                keys::ROLE,
                                keys::ID,
                                ENCRYPTED_CONTENT,
                            ])
                        } else {
                            [None; 11]
                        };
                    let item_type = ty_val.and_then(Json::text);
                    match item_type.as_deref() {
                        Some(CONTENT_TYPE_INPUT_TEXT) => {
                            let text = text_val_item
                                .and_then(Raw::str)
                                .map_or_else(String::new, Str::decode);
                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::User,
                                content: vec![crate::codec::ir::IrBlock::Text {
                                    text,
                                    cache_control: None,
                                    citations: Vec::new(),
                                    refusal: false,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin::at(
                                    &origin::INPUT_TEXT,
                                )]);
                        }
                        Some(INPUT_IMAGE) => {
                            if let Some(block) = responses_input_image_block_raw(item) {
                                messages.push(crate::codec::ir::IrMessage {
                                    role: crate::codec::ir::IrRole::User,
                                    content: vec![block],
                                });
                                block_origins.messages.push(vec![
                                    crate::codec::ir::IrBlockOrigin::at(&origin::INPUT_IMAGE_ITEM),
                                ]);
                            }
                        }
                        Some(CONTENT_TYPE_OUTPUT_TEXT) => {
                            let text = text_val_item
                                .and_then(Raw::str)
                                .map_or_else(String::new, Str::decode);
                            let citations = ann_val
                                .map(super::super::url_citation_wire::read_url_annotations)
                                .unwrap_or_default();
                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::Assistant,
                                content: vec![crate::codec::ir::IrBlock::Text {
                                    text,
                                    cache_control: None,
                                    citations,
                                    refusal: false,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin::at(
                                    &origin::OUTPUT_TEXT_INPUT,
                                )]);
                        }
                        Some(ITEM_TYPE_FUNCTION_CALL) => {
                            let call_id = call_id_val
                                .and_then(Raw::str)
                                .filter(|s| !s.is_empty())
                                .map(Str::decode)
                                .ok_or_else(ir_parse_error)?;
                            let name = name_val
                                .and_then(Raw::str)
                                .map_or_else(String::new, Str::decode);
                            let input = crate::codec::ir::ir_encode::read_tool_arguments(
                                args_val,
                                &mut scratch,
                            );
                            push_assistant_block(
                                &mut messages,
                                &mut block_origins.messages,
                                &system_folds,
                                crate::codec::ir::IrBlock::ToolUse {
                                    id: call_id,
                                    name,
                                    input,
                                    cache_control: None,
                                    thought_signature: None,
                                },
                                crate::codec::ir::IrBlockOrigin::at(&origin::FUNCTION_CALL_INPUT),
                            );
                        }
                        Some(FUNCTION_CALL_OUTPUT) => {
                            let call_id = call_id_val
                                .and_then(Raw::str)
                                .map_or_else(String::new, Str::decode);
                            let (content_blocks, child_origins) = match output_val {
                                Some(text) if text.is_string() => (
                                    vec![crate::codec::ir::IrBlock::text(
                                        text.str().map_or_else(String::new, Str::decode),
                                    )],
                                    vec![crate::codec::ir::IrBlockOrigin::at(
                                        &origin::TOOL_OUTPUT_STRING,
                                    )],
                                ),
                                Some(parts) if parts.is_array() => {
                                    responses_parts_with_origins_raw(
                                        parts,
                                        origin::PartSite::ToolOutput,
                                    )
                                }
                                _ => (Vec::new(), Vec::new()),
                            };
                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::Tool,
                                content: vec![crate::codec::ir::IrBlock::ToolResult {
                                    tool_use_id: call_id,
                                    content: content_blocks,
                                    is_error: false,
                                    cache_control: None,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin {
                                    source: Some(&origin::FUNCTION_OUTPUT_INPUT),
                                    children: child_origins,
                                }]);
                        }
                        Some(ITEM_TYPE_MESSAGE) => {
                            if let Some(cv) = content_val {
                                if !matches!(cv.kind(), Kind::Null | Kind::String | Kind::Array) {
                                    return Err(ir_parse_error());
                                }
                            }
                            let role_cow = role_val.and_then(Json::text);
                            let role_str = role_cow.as_deref().unwrap_or("");
                            if role_str == keys::SYSTEM || role_str == keys::DEVELOPER {
                                if !messages.is_empty() && !warned_late_system {
                                    warned_late_system = true;
                                    crate::codec::plane_warn!(
                                        role = role_str,
                                        "a Responses `{role_str}` item appeared AFTER an earlier \
                                         conversational turn; busbar hoists it to apply from the \
                                         start of the conversation (the IR has no positioned \
                                         system-turn concept), which changes when this instruction \
                                         takes effect relative to the native Responses behavior"
                                    );
                                }
                                system_turns_folded += 1;
                                saw_system |= role_str == keys::SYSTEM;
                                saw_developer |= role_str == keys::DEVELOPER;
                                let blocks_before = system_blocks.len();
                                push_system_content_raw(
                                    &mut system_blocks,
                                    &mut block_origins.system,
                                    content_val,
                                );
                                crate::codec::ir::IrSystemFold::record(
                                    &mut system_folds,
                                    messages.len(),
                                    if role_str == keys::DEVELOPER {
                                        crate::codec::ir::IrSystemRole::Developer
                                    } else {
                                        crate::codec::ir::IrSystemRole::System
                                    },
                                    blocks_before,
                                    system_blocks.len(),
                                );
                                continue;
                            }
                            let role = match role_str {
                                keys::USER => Some(crate::codec::ir::IrRole::User),
                                keys::ASSISTANT => Some(crate::codec::ir::IrRole::Assistant),
                                _ => None,
                            };
                            if let Some(role) = role {
                                if let Some((msg_content, origins)) =
                                    message_content_blocks_raw(content_val)
                                {
                                    messages.push(crate::codec::ir::IrMessage {
                                        role,
                                        content: msg_content,
                                    });
                                    block_origins.messages.push(origins);
                                }
                            }
                        }
                        Some(ITEM_TYPE_REASONING) => {
                            let text = read_reasoning_text_json(item);
                            let signature = enc_val
                                .and_then(Raw::str)
                                .filter(|s| !s.is_empty())
                                .map(Str::decode);
                            if let Some(rid) = id_val.and_then(Json::text).filter(|i| !i.is_empty())
                            {
                                let reasoning_id = rid.as_ref();
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::wire("input[].id"),
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [reasoning_id,],
                                    "dropping reasoning input item `id` on Responses ir parse: the \
                                     IR Thinking block models no reasoning-item id; the reasoning \
                                     text/encrypted_content survive, the specific id is re-minted"
                                );
                            }
                            if !text.is_empty() || signature.is_some() {
                                let (signature, signature_origin) =
                                    crate::codec::ir::sig_envelope::read_carried_opt(
                                        signature,
                                        Some(crate::codec::ir::IrSignatureOrigin::OpenAi),
                                    );
                                push_assistant_block(
                                    &mut messages,
                                    &mut block_origins.messages,
                                    &system_folds,
                                    crate::codec::ir::IrBlock::Thinking {
                                        text: text.into_owned(),
                                        signature,
                                        redacted: false,
                                        cache_control: None,
                                        kind: super::slots::reasoning_kind(item),
                                        signature_origin,
                                    },
                                    crate::codec::ir::IrBlockOrigin::at(&origin::REASONING_INPUT),
                                );
                            }
                        }
                        Some(_) | None => {}
                    }

                    if ty_val.is_none_or(Raw::is_null) && role_val.is_some() {
                        let role_cow = role_val.and_then(Json::text);
                        let role_str = role_cow.as_deref().unwrap_or("");
                        if let Some(cv) = content_val {
                            if !matches!(cv.kind(), Kind::Null | Kind::String | Kind::Array) {
                                return Err(ir_parse_error());
                            }
                        }
                        if role_str == keys::SYSTEM || role_str == keys::DEVELOPER {
                            if !messages.is_empty() && !warned_late_system {
                                warned_late_system = true;
                                crate::codec::plane_warn!(
                                    role = role_str,
                                    "a Responses `{role_str}` item appeared AFTER an earlier \
                                     conversational turn; busbar hoists it to apply from the \
                                     start of the conversation (the IR has no positioned \
                                     system-turn concept), which changes when this instruction \
                                     takes effect relative to the native Responses behavior"
                                );
                            }
                            system_turns_folded += 1;
                            saw_system |= role_str == keys::SYSTEM;
                            saw_developer |= role_str == keys::DEVELOPER;
                            let blocks_before = system_blocks.len();
                            push_system_content_raw(
                                &mut system_blocks,
                                &mut block_origins.system,
                                content_val,
                            );
                            crate::codec::ir::IrSystemFold::record(
                                &mut system_folds,
                                messages.len(),
                                if role_str == keys::DEVELOPER {
                                    crate::codec::ir::IrSystemRole::Developer
                                } else {
                                    crate::codec::ir::IrSystemRole::System
                                },
                                blocks_before,
                                system_blocks.len(),
                            );
                            continue;
                        }
                        let role = match role_str {
                            keys::USER => crate::codec::ir::IrRole::User,
                            keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
                            _ => continue,
                        };
                        if let Some((msg_content, origins)) =
                            message_content_blocks_raw(content_val)
                        {
                            messages.push(crate::codec::ir::IrMessage {
                                role,
                                content: msg_content,
                            });
                            block_origins.messages.push(origins);
                        }
                    }
                }
            }
        } else if instructions_val.is_none() {
            return Err(ir_parse_error());
        }

        let mut tools: Vec<crate::codec::ir::IrTool> = Vec::new();
        let mut hosted_tools: Vec<crate::codec::ir::IrHostedTool> = Vec::new();
        if let Some(tools_val) = tools_val {
            if !tools_val.is_array() {
                return Err(ir_parse_error());
            }
            for tool_val in tools_val.elems() {
                let [ty_val, name_val, desc_val, params_val, input_schema_val, strict_val] =
                    if tool_val.is_object() {
                        tool_val.pick([
                            keys::TYPE,
                            keys::NAME,
                            keys::DESCRIPTION,
                            keys::PARAMETERS,
                            "input_schema",
                            keys::STRICT,
                        ])
                    } else {
                        [None; 6]
                    };
                let is_function = match ty_val.and_then(Json::text).as_deref() {
                    Some(keys::FUNCTION) => true,
                    Some(_) => false,
                    None => name_val.is_some(),
                };
                if !is_function {
                    if let Some(hosted) = super::slots::read_hosted_tool(tool_val, &mut scratch) {
                        hosted_tools.push(hosted);
                        continue;
                    }
                    let captured = crate::codec::json::RawJson::capture(tool_val, &mut scratch)
                        .map(crate::codec::ir::IrJson::from)
                        .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
                    tools.push(crate::codec::ir::IrTool {
                        name: String::new(),
                        description: None,
                        input_schema: crate::codec::json::RawJson::null(),
                        cache_control: None,
                        hosted: Some(captured),
                        strict: None,
                    });
                    continue;
                }

                let name = name_val
                    .and_then(Raw::str)
                    .map_or_else(String::new, Str::decode);
                let description = desc_val.and_then(Raw::str).map(Str::decode);
                let input_schema = params_val
                    .or(input_schema_val)
                    .and_then(|s| crate::codec::json::RawJson::capture(s, &mut scratch))
                    .unwrap_or_else(crate::codec::json::RawJson::null);

                tools.push(crate::codec::ir::IrTool {
                    name,
                    description,
                    input_schema,
                    cache_control: None,
                    hosted: None,
                    strict: strict_val.and_then(Raw::as_bool),
                });
            }
        }

        let max_tokens = max_output_val
            .and_then(Raw::as_u64)
            .filter(|&v| v > 0)
            .and_then(|v| u32::try_from(v).ok());

        let stream = stream_val.and_then(Raw::as_bool).unwrap_or(false);

        let (tool_choice, allowed_tools) = read_responses_tool_choice_raw(tool_choice_val);

        let response_format = read_text_format_raw(text_val, &mut scratch);

        doc.each_member(&mut scratch, |key, value, _| {
            let key_cow: std::borrow::Cow<'_, str> = match key.plain() {
                Some(plain) => std::borrow::Cow::Borrowed(plain),
                None => std::borrow::Cow::Owned(key.decode()),
            };
            if key_cow == keys::TEXT {
                if value.is_object() {
                    let mut remainder = serde_json::Map::new();
                    let mut inner_scratch = crate::codec::wire::Scratch::default();
                    value.each_member(&mut inner_scratch, |k, v, _| {
                        if !k.is(keys::FORMAT) {
                            remainder.insert(k.decode(), crate::codec::json::legacy::tree(v));
                        }
                        true
                    });
                    if !remainder.is_empty() {
                        extra.insert(keys::TEXT.to_string(), serde_json::Value::Object(remainder));
                    }
                }
                return true;
            }
            if crate::codec::carry::models(super::map::REQUEST, &key_cow) {
                return true;
            }
            extra.insert(
                key_cow.into_owned(),
                crate::codec::json::legacy::tree(value),
            );
            true
        });

        if let Some(model_val) = model_val {
            extra.insert(
                keys::MODEL.to_string(),
                crate::codec::json::legacy::tree(model_val),
            );
        }

        let reasoning = reasoning_val
            .and_then(|r| r.member(keys::EFFORT))
            .and_then(Json::text)
            .as_deref()
            .and_then(read_responses_reasoning_effort);

        let parallel_tool_calls = parallel_val.and_then(Raw::as_bool);

        let top_logprobs = top_logprobs_val
            .and_then(Raw::as_u64)
            .and_then(|v| u32::try_from(v).ok());

        let logprobs = include_val
            .filter(|i| i.is_array())
            .is_some_and(|arr| {
                arr.elems()
                    .any(|v| v.str().is_some_and(|s| s.is(INCLUDE_OUTPUT_TEXT_LOGPROBS)))
            })
            .then_some(true);

        let user = user_val
            .and_then(Raw::str)
            .filter(|u| !u.is_empty())
            .map(Str::decode);

        let mut ir = crate::codec::ir::IrRequest {
            reasoning,
            logprobs,
            top_logprobs,
            user,
            parallel_tool_calls,
            system: system_blocks,
            block_origins,
            system_turns_folded,
            system_folds,
            messages,
            tools,
            max_tokens,
            tool_choice,
            stream,
            response_format,
            allowed_tools,
            hosted_tools,
            system_role: super::slots::system_role(saw_system, saw_developer, saw_instructions),
            extra,
            ..Default::default()
        };
        crate::codec::carry::read_fields_doc(super::map::REQUEST, doc, &mut ir);
        Ok(ir)
    }

    /// Zero-DOM fast path for hot per-token Responses stream delta/part-done events.
    fn read_hot_delta_raw(
        &self,
        event_type: &str,
        raw: Raw<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        use crate::codec::wire::Json;
        if !raw.is_object() {
            return;
        }
        let Some(output) = wire_index_raw(raw, OUTPUT_INDEX, true) else {
            out.push(invalid_stream_index());
            return;
        };
        if wire_index_raw(raw, "content_index", false).is_none() {
            out.push(invalid_stream_index());
            return;
        }
        match event_type {
            EVT_OUTPUT_TEXT_DELTA => {
                let [delta_val, logprobs_val] = raw.pick([keys::DELTA, keys::LOGPROBS]);
                let Some(delta) = delta_val.and_then(Raw::str).filter(|s| !s.is_empty()) else {
                    return;
                };
                let Some(idx) = part_index_raw(raw, state) else {
                    out.push(invalid_stream_index());
                    return;
                };
                if state.responses_closed.contains(&idx) || state.open_tools.contains(&idx) {
                    return;
                }
                let text_key = idx + TEXT_INDEX_KEY_OFFSET;
                if !state.open_tools.contains(&text_key) {
                    if state.open_tools.len() >= MAX_OPEN_TOOLS {
                        out.push(invalid_stream_index());
                        return;
                    }
                    state.open_tools.insert(text_key);
                    state.block_origins.insert(
                        idx,
                        crate::codec::ir::IrBlockOrigin::at(&origin::STREAM_TEXT),
                    );
                    out.push(IrStreamEvent::BlockStart {
                        index: idx,
                        block: crate::codec::ir::IrBlockMeta::Text,
                        refusal: false,
                    });
                }
                out.push(IrStreamEvent::BlockDelta {
                    index: idx,
                    delta: crate::codec::ir::IrDelta::TextDelta(delta.decode()),
                });
                if let Some(lp_arr) = logprobs_val.filter(|v| v.is_array()) {
                    if lp_arr.elems().next().is_some() {
                        let lps = crate::codec::logprob_wire::read_logprob_content(Some(lp_arr));
                        if !lps.is_empty() {
                            out.push(IrStreamEvent::BlockDelta {
                                index: idx,
                                delta: crate::codec::ir::IrDelta::LogprobsDelta(lps),
                            });
                        }
                    }
                }
            }

            EVT_FUNCTION_CALL_ARGS_DELTA => {
                if let Some(delta) = raw
                    .member(keys::DELTA)
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty())
                {
                    if raw.member(OUTPUT_INDEX).and_then(Raw::as_u64).is_some()
                        && state.open_tools.contains(&output)
                    {
                        out.push(IrStreamEvent::BlockDelta {
                            index: output,
                            delta: crate::codec::ir::IrDelta::InputJsonDelta(delta.decode()),
                        });
                    }
                }
            }

            EVT_REASONING_TEXT_DELTA | EVT_REASONING_SUMMARY_TEXT_DELTA => {
                let Some(delta) = raw
                    .member(keys::DELTA)
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty())
                else {
                    return;
                };
                if state.responses_closed.contains(&output) {
                    return;
                }
                if !state.open_tools.contains(&output)
                    && !state.open_tools.contains(&(output + TEXT_INDEX_KEY_OFFSET))
                {
                    if state.open_tools.len() >= MAX_OPEN_TOOLS {
                        out.push(invalid_stream_index());
                        return;
                    }
                    state.open_tools.insert(output);
                    let kind = if event_type == EVT_REASONING_TEXT_DELTA {
                        crate::codec::ir::IrThinkingKind::Full
                    } else {
                        crate::codec::ir::IrThinkingKind::Summary
                    };
                    let source = if event_type == EVT_REASONING_TEXT_DELTA {
                        &origin::STREAM_REASONING_TEXT
                    } else {
                        &origin::STREAM_REASONING_SUMMARY
                    };
                    state
                        .block_origins
                        .insert(output, crate::codec::ir::IrBlockOrigin::at(source));
                    out.push(IrStreamEvent::BlockStart {
                        index: output,
                        block: crate::codec::ir::IrBlockMeta::Thinking { kind: Some(kind) },
                        refusal: false,
                    });
                }
                out.push(IrStreamEvent::BlockDelta {
                    index: output,
                    delta: crate::codec::ir::IrDelta::ThinkingDelta(delta.decode()),
                });
            }

            EVT_REFUSAL_DELTA | EVT_REFUSAL_DONE => {
                let Some(idx) = part_index_raw(raw, state) else {
                    out.push(invalid_stream_index());
                    return;
                };
                if state.responses_closed.contains(&idx) {
                    return;
                }
                let done = event_type == EVT_REFUSAL_DONE;
                let field = if done { keys::REFUSAL } else { keys::DELTA };
                let text = raw
                    .member(field)
                    .and_then(Json::text)
                    .unwrap_or(std::borrow::Cow::Borrowed(""));
                let source = if done {
                    &origin::STREAM_REFUSAL_DONE
                } else {
                    &origin::STREAM_REFUSAL_DELTA
                };
                emit_refusal_text(idx, &text, done, source, state, out);
                if done
                    && state.tool_ir_index.contains_key(&idx)
                    && state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET))
                {
                    state.responses_closed.insert(idx);
                    out.push(IrStreamEvent::BlockStop { index: idx });
                }
            }

            EVT_CONTENT_PART_DONE => {
                let Some(idx) = part_index_raw(raw, state) else {
                    out.push(invalid_stream_index());
                    return;
                };
                if state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                    state.responses_closed.insert(idx);
                    out.push(IrStreamEvent::BlockStop { index: idx });
                }
            }

            _ => {}
        }
    }

    /// One wire event to its IR events (the trait's `read_response_events`).
    fn events_from(
        &self,
        event_type: &str,
        data: &Value,
        state: &mut crate::codec::ir::StreamDecodeState,
    ) -> Vec<IrStreamEvent> {
        let mut out: Vec<IrStreamEvent> = Vec::new();

        if !data.is_object() {
            return out;
        }

        // Validate before payload guards so malformed identities cannot silently
        // disappear on item or annotation paths.
        if matches!(
            event_type,
            EVT_OUTPUT_ITEM_ADDED | EVT_OUTPUT_ITEM_DONE | EVT_OUTPUT_TEXT_ANNOTATION_ADDED
        ) && (wire_index(data, OUTPUT_INDEX).is_none()
            || wire_index(data, "content_index").is_none())
        {
            return vec![invalid_stream_index()];
        }

        match event_type {
            EVT_RESPONSE_CREATED | "response.in_progress" => {
                if !state.started {
                    state.started = true;

                    let resp = data.get(keys::RESPONSE);
                    let id = resp
                        .and_then(|r| r.get(keys::ID))
                        .and_then(|i| i.as_str())
                        .map(String::from);
                    let created = resp
                        .and_then(|r| r.get(keys::CREATED_AT))
                        .and_then(|c| c.as_u64());
                    let model = resp
                        .and_then(|r| r.get(keys::MODEL))
                        .and_then(|m| m.as_str())
                        .map(String::from);
                    out.push(IrStreamEvent::MessageStart {
                        role: crate::codec::ir::IrRole::Assistant,
                        usage: None,
                        id,
                        created,
                        model,
                    });
                }
            }

            EVT_OUTPUT_ITEM_ADDED => {
                if let Some(item_obj) = data.get(ITEM) {
                    if item_obj.get(keys::TYPE).and_then(|t| t.as_str())
                        == Some(ITEM_TYPE_FUNCTION_CALL)
                    {
                        let raw_call_id =
                            item_obj.get(CALL_ID).and_then(|c| c.as_str()).unwrap_or("");
                        let name = item_obj
                            .get(keys::NAME)
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        if let Some(output_index) = data.get(OUTPUT_INDEX).and_then(|i| i.as_u64())
                        {
                            let call_id = if raw_call_id.is_empty() {
                                synth_response_tool_call_id(
                                    usize::try_from(output_index).unwrap_or(usize::MAX),
                                    &name,
                                )
                            } else {
                                raw_call_id.to_string()
                            };

                            let Some(idx) = wire_index(data, OUTPUT_INDEX) else {
                                out.push(invalid_stream_index());
                                return out;
                            };

                            let already_open = state.open_tools.contains(&idx)
                                || state.open_tools.contains(&(idx + TEXT_INDEX_KEY_OFFSET));
                            if !already_open
                                && !state.responses_closed.contains(&idx)
                                && state.open_tools.len() >= MAX_OPEN_TOOLS
                            {
                                out.push(invalid_stream_index());
                                return out;
                            }
                            if !already_open
                                && !state.responses_closed.contains(&idx)
                                && state.open_tools.len() < MAX_OPEN_TOOLS
                            {
                                state.open_tools.insert(idx);
                                state.block_origins.insert(
                                    idx,
                                    crate::codec::ir::IrBlockOrigin::at(&origin::STREAM_FUNCTION),
                                );
                                out.push(IrStreamEvent::BlockStart {
                                    index: idx,
                                    block: crate::codec::ir::IrBlockMeta::ToolUse {
                                        id: call_id,
                                        name,
                                    },
                                    refusal: false,
                                });
                            }
                        }
                    } else if item_obj.get(keys::TYPE).and_then(|t| t.as_str())
                        == Some(ITEM_TYPE_REASONING)
                        && data.get(OUTPUT_INDEX).and_then(|i| i.as_u64()).is_some()
                    {
                        let Some(idx) = wire_index(data, OUTPUT_INDEX) else {
                            out.push(invalid_stream_index());
                            return out;
                        };
                        let already_open = state.open_tools.contains(&idx)
                            || state.open_tools.contains(&(idx + TEXT_INDEX_KEY_OFFSET));
                        if !already_open
                            && !state.responses_closed.contains(&idx)
                            && state.open_tools.len() >= MAX_OPEN_TOOLS
                        {
                            out.push(invalid_stream_index());
                            return out;
                        }
                        if !already_open
                            && !state.responses_closed.contains(&idx)
                            && state.open_tools.len() < MAX_OPEN_TOOLS
                        {
                            state.open_tools.insert(idx);
                            state.block_origins.insert(
                                idx,
                                crate::codec::ir::IrBlockOrigin::at(&origin::STREAM_REASONING),
                            );
                            out.push(IrStreamEvent::BlockStart {
                                index: idx,

                                block: crate::codec::ir::IrBlockMeta::Thinking {
                                    kind: data.get(ITEM).and_then(super::reasoning_kind_tree),
                                },
                                refusal: false,
                            });
                        }
                    }
                }
            }

            EVT_OUTPUT_TEXT_ANNOTATION_ADDED => {
                let Some(idx) = part_index(data, state) else {
                    out.push(invalid_stream_index());
                    return out;
                };
                if state.responses_closed.contains(&idx) {
                    return out;
                }
                if state.open_tools.contains(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                    if let Some(annotation) = data.get("annotation") {
                        let annotations = Value::from(vec![annotation.clone()]);
                        let mut citations = super::url_annotations(&annotations);
                        citations.extend(super::read_file_annotations(Some(&annotations)));
                        if !citations.is_empty() {
                            out.push(IrStreamEvent::BlockDelta {
                                index: idx,
                                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
                            });
                        }
                    }
                }
            }

            EVT_OUTPUT_ITEM_DONE => {
                let Some(output) = wire_index(data, OUTPUT_INDEX) else {
                    out.push(invalid_stream_index());
                    return out;
                };
                if state.open_tools.remove(&output) {
                    if let Some(sig) = data
                        .get(ITEM)
                        .filter(|it| {
                            it.get(keys::TYPE).and_then(|t| t.as_str()) == Some(ITEM_TYPE_REASONING)
                        })
                        .and_then(read_reasoning_encrypted_content)
                    {
                        out.push(IrStreamEvent::BlockDelta {
                            index: output,
                            delta: crate::codec::ir::IrDelta::SignatureDelta(sig.to_string()),
                        });
                    }
                    state.responses_closed.insert(output);
                    out.push(IrStreamEvent::BlockStop { index: output });
                }
                // This item's parts are one contiguous key range of the ordered part map.
                for (_, &idx) in state
                    .responses_parts
                    .range((output, 0)..=(output, usize::MAX))
                {
                    if state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                        state.responses_closed.insert(idx);
                        out.push(IrStreamEvent::BlockStop { index: idx });
                    }
                }
            }

            EVT_RESPONSE_COMPLETED | EVT_RESPONSE_FAILED | EVT_RESPONSE_INCOMPLETE => {
                if let Some(response_obj) = data.get(keys::RESPONSE) {
                    // A response that states no status has the one its event names.
                    let status = response_obj
                        .get(keys::STATUS)
                        .and_then(|s| s.as_str())
                        .unwrap_or(match event_type {
                            EVT_RESPONSE_FAILED => STATUS_FAILED,
                            EVT_RESPONSE_INCOMPLETE => STATUS_INCOMPLETE,
                            _ => "",
                        });

                    if status == STATUS_FAILED {
                        let signal = response_obj
                            .get(keys::ERROR_WORD)
                            .and_then(|e| e.get(keys::CODE))
                            .and_then(|c| c.as_str())
                            .or_else(|| {
                                response_obj
                                    .get(keys::ERROR_WORD)
                                    .and_then(|e| e.get(keys::TYPE))
                                    .and_then(|t| t.as_str())
                            })
                            .unwrap_or(SIGNAL_RESPONSE_FAILED);

                        let class = class_for_response_failed(signal);
                        // TODO(cold): IrError owns its signal as a String.
                        let provider_signal = Some(signal.to_string());

                        let usage = match read_responses_usage(
                            response_obj.get(keys::USAGE),
                            Some(response_obj),
                        )
                        .map(|usage| {
                            (response_obj.get(keys::USAGE).is_some_and(|v| !v.is_null())
                                || !usage.detail.open_units.is_empty()
                                || !usage.detail.refused_counts.is_empty())
                            .then_some(usage)
                        }) {
                            Ok(usage) => usage,
                            Err(refusal) => {
                                out.push(IrStreamEvent::Error(refusal));
                                return out;
                            }
                        };
                        out.push(IrStreamEvent::Error(IrError {
                            class,
                            provider_signal,
                            retry_after: None,
                        }));
                        close_open_blocks(&mut out, state);

                        if let Some(usage) = usage {
                            out.push(IrStreamEvent::MessageDelta {
                                stop_reason: Some(crate::codec::ir::IrStopReason::Error),
                                stop_sequence: None,
                                usage,
                                stop_detail: None,
                            });
                        }
                        out.push(IrStreamEvent::MessageStop);
                        return out;
                    }

                    let stop_reason = match status {
                        STATUS_COMPLETED | "" => Some(crate::codec::ir::IrStopReason::EndTurn),

                        STATUS_INCOMPLETE => response_obj
                            .get(INCOMPLETE_DETAILS)
                            .and_then(|d| d.get(keys::REASON))
                            .and_then(|r| r.as_str())
                            .map(read_responses_incomplete_reason),
                        _ => None,
                    };

                    let stop_reason = if stop_reason
                        == Some(crate::codec::ir::IrStopReason::EndTurn)
                        && response_obj
                            .get(keys::OUTPUT)
                            .and_then(|o| o.as_array())
                            .is_some_and(|items| {
                                items.iter().any(|it| {
                                    it.get(keys::TYPE).and_then(|t| t.as_str())
                                        == Some(ITEM_TYPE_FUNCTION_CALL)
                                })
                            }) {
                        Some(crate::codec::ir::IrStopReason::ToolUse)
                    } else {
                        stop_reason
                    };

                    if let Some(items) = response_obj.get(keys::OUTPUT).and_then(|o| o.as_array()) {
                        for (item_pos, item) in items.iter().enumerate() {
                            let Some(content) = item.get(keys::CONTENT).and_then(|c| c.as_array())
                            else {
                                continue;
                            };
                            for (content_pos, block) in content.iter().enumerate() {
                                if block.get(keys::TYPE).and_then(|t| t.as_str())
                                    != Some(keys::REFUSAL)
                                {
                                    continue;
                                }
                                if let Some(text) =
                                    block.get(keys::REFUSAL).and_then(|r| r.as_str())
                                {
                                    let Some(idx) = part_index_at(item_pos, content_pos, state)
                                    else {
                                        out.push(invalid_stream_index());
                                        return out;
                                    };
                                    emit_refusal_text(
                                        idx,
                                        text,
                                        true,
                                        match event_type {
                                            EVT_RESPONSE_COMPLETED => {
                                                &origin::STREAM_REFUSAL_COMPLETED_SNAPSHOT
                                            }
                                            EVT_RESPONSE_FAILED => {
                                                &origin::STREAM_REFUSAL_FAILED_SNAPSHOT
                                            }
                                            _ => &origin::STREAM_REFUSAL_INCOMPLETE_SNAPSHOT,
                                        },
                                        state,
                                        &mut out,
                                    );
                                }
                            }
                        }
                    }
                    let stop_reason = if state.refusal_seen
                        && stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn)
                    {
                        Some(crate::codec::ir::IrStopReason::Refusal)
                    } else {
                        stop_reason
                    };

                    let usage = match read_responses_usage(
                        response_obj.get(keys::USAGE),
                        Some(response_obj),
                    ) {
                        Ok(usage) => usage,
                        Err(refusal) => {
                            out.push(IrStreamEvent::Error(refusal));
                            return out;
                        }
                    };

                    close_open_blocks(&mut out, state);
                    out.push(IrStreamEvent::MessageDelta {
                        stop_reason,

                        stop_sequence: None,
                        usage,
                        stop_detail: None,
                    });
                    out.push(IrStreamEvent::MessageStop);
                } else if event_type == EVT_RESPONSE_FAILED {
                    let signal = SIGNAL_RESPONSE_FAILED;
                    // TODO(cold): IrError owns its signal as a String.
                    let provider_signal = Some(signal.to_string());
                    out.push(IrStreamEvent::Error(IrError {
                        class: class_for_response_failed(signal),
                        provider_signal,
                        retry_after: None,
                    }));
                    close_open_blocks(&mut out, state);
                    out.push(IrStreamEvent::MessageStop);
                } else {
                    let stop_reason =
                        (event_type == EVT_RESPONSE_COMPLETED).then_some(if state.refusal_seen {
                            crate::codec::ir::IrStopReason::Refusal
                        } else {
                            crate::codec::ir::IrStopReason::EndTurn
                        });
                    let usage = crate::codec::ir::IrUsage::default();
                    close_open_blocks(&mut out, state);
                    out.push(IrStreamEvent::MessageDelta {
                        stop_reason,
                        stop_sequence: None,
                        usage,
                        stop_detail: None,
                    });
                    out.push(IrStreamEvent::MessageStop);
                }
            }

            "error" => {
                let signal = data
                    .get(keys::CODE)
                    .and_then(|code| code.as_str())
                    .unwrap_or(SIGNAL_RESPONSE_FAILED);
                // TODO(cold): IrError owns its signal as a String.
                let provider_signal = Some(signal.to_string());
                out.push(IrStreamEvent::Error(IrError {
                    class: class_for_response_failed(signal),
                    provider_signal,
                    retry_after: None,
                }));
                close_open_blocks(&mut out, state);
                out.push(IrStreamEvent::MessageStop);
            }
            _ => {}
        }

        out
    }

    /// The answer read through the shared tree, masked: `read_response_body` before SR5 ASK-1, now
    /// only for a body that is not one document (cold).
    #[cold]
    #[inline(never)]
    fn read_response_shared(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::{BodyRefused, ProtocolReader as _};
        let mut tree: serde_json::Value =
            serde_json::from_slice(body).map_err(BodyRefused::Tree)?;
        super::tool_usage::mask_ambiguous(body, &mut tree);
        // The masked tree kept as the answer's bridge tree (Stage B: native).
        let cell = crate::codec::proto_codec::TreeCell::from(tree);
        match crate::codec::proto_codec::AnswerDoc::read(body, &cell) {
            Some(answer) => self
                .read_response_doc(host, answer)
                .map_err(BodyRefused::Ir),
            None => Err(BodyRefused::Ir(ir_parse_error())),
        }
    }

    /// SR5 ASK-1: a whole answer read from its checked document where it lies (`body` its bytes): no
    /// tree of the whole answer and no copy of it. The members `tool_usage::mask_ambiguous` masks in
    /// a tree are read as `false` here, so every read below sees what a masked tree holds.
    fn answer_in_place(
        &self,
        body: &[u8],
        doc: Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        let masked = super::tool_usage::ambiguous_members(body);
        let top = |key: &str| masked_member(doc, masked, key);
        let mut ir = Self::answer_parts(doc, top)?;
        ir.usage = Self::usage_in_place(top)?;
        Ok(ir)
    }

    /// [`read_usage_tree`] of an answer read in place. The tree read hands the usage and the whole
    /// answer to the shared (serde) usage readers; here the usage is its own subtree and the answer
    /// is the members those readers read (`tool_usage`, `service_tier`, `output`), each its own
    /// subtree, except that an output item which is no tool call is only its `type` and `id` (all
    /// `tool_usage` reads of such an item). Each is the tree read's value of that member.
    fn usage_in_place<'a>(
        top: impl Fn(&str) -> Option<Raw<'a>>,
    ) -> Result<crate::codec::ir::IrUsage, IrError> {
        use crate::codec::proto_codec::AnswerValue as _;
        use crate::codec::wire::{Json, Kind};
        let shared = |value: Raw<'a>| value.tree().into_owned();
        let usage = top(keys::USAGE).map(shared);
        let mut response = serde_json::Map::new();
        for key in [super::tool_usage::RESPONSE_KEYS[1], keys::SERVICE_TIER] {
            if let Some(value) = top(key).map(shared) {
                response.insert(key.into(), value);
            }
        }
        if let Some(output) = top(keys::OUTPUT) {
            let mut items = Vec::new();
            for item in output.elems() {
                let call = item
                    .member(keys::TYPE)
                    .and_then(Json::text)
                    .is_some_and(|kind| super::tool_usage::CALL_ITEM_TYPES.contains(&&*kind));
                if call || item.kind() != Kind::Object {
                    items.push(shared(item));
                    continue;
                }
                let mut stub = serde_json::Map::new();
                for key in [keys::TYPE, keys::ID] {
                    if let Some(value) = item.member(key).map(shared) {
                        stub.insert(key.into(), value);
                    }
                }
                items.push(serde_json::Value::Object(stub));
            }
            response.insert(keys::OUTPUT.into(), serde_json::Value::Array(items));
        }
        read_responses_usage(usage.as_ref(), Some(&serde_json::Value::Object(response)))
    }

    /// Everything of a whole answer but its usage, over the plane's tree or over spans (SR5 ASK-1),
    /// one reading for both. `top` reads a top-level member as the tree read sees it (masked). The
    /// pieces still read by shared tree readers (annotations, logprobs, a call's arguments, a
    /// reasoning or web search item, the moderation) are handed to them as their own subtrees.
    fn answer_parts<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
        body: J,
        top: impl Fn(&str) -> Option<J>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        use crate::codec::wire::{Json, Kind};
        use std::borrow::Cow;
        if body.kind() != Kind::Object {
            return Err(ir_parse_error());
        }
        let obj = body;

        let status_word = obj.member(keys::STATUS).and_then(Json::text);
        let status = status_word.as_deref().unwrap_or("");

        if status == STATUS_FAILED {
            let error = obj.member(keys::ERROR_WORD);
            let signal = error
                .and_then(|e| e.member(keys::CODE))
                .and_then(Json::text)
                .or_else(|| {
                    error
                        .and_then(|e| e.member(keys::TYPE))
                        .and_then(Json::text)
                })
                .unwrap_or(Cow::Borrowed(SIGNAL_RESPONSE_FAILED));

            let class = class_for_response_failed(&signal);
            let provider_signal = Some(signal.into_owned());
            return Err(IrError {
                class,
                provider_signal,
                retry_after: None,
            });
        }

        let mut stop_reason: Option<crate::codec::ir::IrStopReason> = match status {
            STATUS_COMPLETED => Some(crate::codec::ir::IrStopReason::EndTurn),
            STATUS_INCOMPLETE => obj
                .member(INCOMPLETE_DETAILS)
                .and_then(|d| d.member(keys::REASON))
                .and_then(Json::text)
                .as_deref()
                .map(read_responses_incomplete_reason),
            _ => None,
        };

        let mut content: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();

        let mut saw_refusal = false;
        let mut logprobs: Vec<crate::codec::ir::IrTokenLogprob> = Vec::new();
        let Some(output_arr) = top(keys::OUTPUT).filter(|o| o.kind() == Kind::Array) else {
            return Err(ir_parse_error());
        };
        for (item_ordinal, item) in output_arr.elems().enumerate() {
            let item_type = item.member(keys::TYPE).and_then(Json::text);

            match item_type.as_deref().unwrap_or("") {
                ITEM_TYPE_MESSAGE => {
                    if let Some(content_arr) = item
                        .member(keys::CONTENT)
                        .filter(|c| c.kind() == Kind::Array)
                    {
                        for block_item in content_arr.elems() {
                            let block_type = block_item.member(keys::TYPE).and_then(Json::text);
                            let block_type = block_type.as_deref().unwrap_or("");

                            if block_type == CONTENT_TYPE_OUTPUT_TEXT {
                                if let Some(text) =
                                    block_item.member(keys::TEXT).and_then(Json::text)
                                {
                                    let annotations =
                                        block_item.member(keys::ANNOTATIONS).map(|a| a.tree());
                                    let mut citations = annotations
                                        .as_deref()
                                        .map(super::url_annotations)
                                        .unwrap_or_default();
                                    citations.extend(super::read_file_annotations(
                                        annotations.as_deref(),
                                    ));

                                    let item_logprobs =
                                        block_item.member(keys::LOGPROBS).map(|l| l.tree());
                                    logprobs
                                        .extend(read_responses_logprobs(item_logprobs.as_deref()));
                                    content.push(crate::codec::ir::IrBlock::Text {
                                        text: text.into_owned(),
                                        cache_control: None,
                                        citations,
                                        refusal: false,
                                    });
                                    block_origins.response.push(
                                        crate::codec::ir::IrBlockOrigin::at(&origin::RESPONSE_TEXT),
                                    );
                                }
                            } else if block_type == keys::REFUSAL {
                                if let Some(text) =
                                    block_item.member(keys::REFUSAL).and_then(Json::text)
                                {
                                    saw_refusal = true;

                                    content.push(crate::codec::ir::IrBlock::Text {
                                        text: text.into_owned(),
                                        cache_control: None,
                                        citations: Vec::new(),
                                        refusal: true,
                                    });
                                    block_origins.response.push(
                                        crate::codec::ir::IrBlockOrigin::at(
                                            &origin::RESPONSE_REFUSAL,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }

                ITEM_TYPE_FUNCTION_CALL => {
                    let name = item
                        .member(keys::NAME)
                        .and_then(Json::text)
                        .unwrap_or_default()
                        .into_owned();

                    let raw_call_id = item.member(CALL_ID).and_then(Json::text);
                    let raw_call_id = raw_call_id.as_deref().unwrap_or("");
                    let call_id = if raw_call_id.is_empty() {
                        synth_response_tool_call_id(item_ordinal, &name)
                    } else {
                        raw_call_id.to_string()
                    };

                    let arguments = item.member(keys::ARGUMENTS).map(|a| a.tree());
                    let input = tool_input_from_arguments(arguments.as_deref());

                    content.push(crate::codec::ir::IrBlock::ToolUse {
                        id: call_id,
                        name,
                        input,
                        cache_control: None,
                        thought_signature: None,
                    });
                    block_origins
                        .response
                        .push(crate::codec::ir::IrBlockOrigin::at(
                            &origin::RESPONSE_FUNCTION,
                        ));
                }

                ITEM_TYPE_REASONING => {
                    let item = item.tree();
                    let text = read_reasoning_text(&item);
                    let signature = read_reasoning_encrypted_content(&item).map(String::from);

                    if !text.is_empty() || signature.is_some() {
                        let (signature, signature_origin) =
                            crate::codec::ir::sig_envelope::read_carried_opt(
                                signature,
                                Some(crate::codec::ir::IrSignatureOrigin::OpenAi),
                            );
                        content.push(crate::codec::ir::IrBlock::Thinking {
                            text: text.into_owned(),
                            signature,
                            redacted: false,
                            cache_control: None,
                            kind: super::reasoning_kind_tree(&item),
                            signature_origin,
                        });
                        block_origins
                            .response
                            .push(crate::codec::ir::IrBlockOrigin::at(
                                &origin::RESPONSE_REASONING,
                            ));
                    }
                }

                super::ITEM_TYPE_WEB_SEARCH_CALL => {
                    content.push(super::read_web_search_call(&item.tree()));
                    block_origins
                        .response
                        .push(crate::codec::ir::IrBlockOrigin::at(
                            &origin::RESPONSE_WEB_SEARCH,
                        ));
                }

                other => {
                    crate::codec::drops::note(crate::codec::drops::Dropped::new(
                        format!("output[].type={other}"),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        "dropping an unmodeled Responses output item on the cross-protocol \
                         seam: a hosted-tool invocation record (e.g. web_search_call) has no \
                         neutral IR form and no cross-protocol analog; the assistant \
                         message/function_call/reasoning output is unaffected",
                    ));
                }
            }
        }

        if stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn)
            && content
                .iter()
                .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }))
        {
            stop_reason = Some(crate::codec::ir::IrStopReason::ToolUse);
        }

        if saw_refusal && stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn) {
            stop_reason = Some(crate::codec::ir::IrStopReason::Refusal);
        }

        let model = obj
            .member(keys::MODEL)
            .and_then(Json::text)
            .map(Cow::into_owned);

        let id = obj
            .member(keys::ID)
            .and_then(Json::text)
            .map(Cow::into_owned);
        let created = obj.member(keys::CREATED_AT).and_then(|c| c.tree().as_u64());

        // An echo that is present, not null and not the empty string.
        let echoed = |value: J| value.kind() != Kind::Null && !value.text_is("");
        if obj.member(keys::INSTRUCTIONS).is_some_and(echoed) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(keys::INSTRUCTIONS),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `instructions` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side instructions are carried on the request hop"
            );
        }
        if obj
            .member(keys::METADATA)
            .filter(|m| m.kind() == Kind::Object)
            .is_some_and(|m| {
                let mut any = false;
                m.members(|_, _| any = true);
                any
            })
        {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(keys::METADATA),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `metadata` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side metadata is carried on the request hop"
            );
        }

        if obj.member(PREVIOUS_RESPONSE_ID).is_some_and(echoed) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(PREVIOUS_RESPONSE_ID),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `previous_response_id` echo on Responses ir parse: IrResponse \
                 models no request-echo slot; the stateful linkage rides `response.id` (carried) \
                 and the request-side `previous_response_id` is carried on the request hop"
            );
        }
        if obj
            .member(FIELD_STORE)
            .is_some_and(|v| v.kind() != Kind::Null)
        {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(FIELD_STORE),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `store` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side `store` flag is carried on the request hop"
            );
        }

        let moderation = obj.member(super::MODERATION).map(|m| m.tree());
        Ok(crate::codec::ir::IrResponse {
            block_origins,
            logprobs,
            role: crate::codec::ir::IrRole::Assistant,
            content,
            stop_reason,
            usage: crate::codec::ir::IrUsage::default(),
            model,
            id,
            created,
            system_fingerprint: None,
            stop_sequence: None,

            request_echo: None,
            stop_detail: None,
            safety: super::read_moderation_of(moderation.as_deref()),
            ..Default::default()
        })
    }
}

/// A top-level member of an answer as its masked tree holds it: `false` where `masked` (what
/// [`super::tool_usage::ambiguous_members`] found) says the answer names it ambiguously.
fn masked_member<'a>(doc: Raw<'a>, masked: [bool; 3], key: &str) -> Option<Raw<'a>> {
    match super::tool_usage::RESPONSE_KEYS
        .iter()
        .position(|masks| *masks == key)
    {
        Some(slot) if masked[slot] => Some(Raw::new(b"false")),
        _ => doc.member(key),
    }
}

/// The usage of a whole answer (`doc`, its bytes `body`) read without decoding its output. `None`
/// for every answer [`ResponsesReader::answer_in_place`] refuses, a failed one included: the caller
/// then takes that read, which alone decides a refusal and what a failure reports.
pub(crate) fn response_usage_only(
    body: &[u8],
    doc: Raw<'_>,
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let failed = doc
        .member(keys::STATUS)
        .and_then(Raw::str)
        .is_some_and(|status| status.is(STATUS_FAILED));
    if failed {
        return None;
    }
    let masked = super::tool_usage::ambiguous_members(body);
    let top = |key: &str| masked_member(doc, masked, key);
    top(keys::OUTPUT).filter(|output| output.is_array())?;
    Some(ResponsesReader::usage_in_place(top).ok()?.to_token_usage())
}
