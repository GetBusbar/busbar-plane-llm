use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::usage_count::{CountRead, CountSlot, UsageCount};
use crate::codec::wire::{Raw, Str};

/// What a translate attempt cannot carry from this dialect (`codec::drops`).
static GRAMMAR: crate::codec::drops::Grammar = crate::codec::drops::Grammar {
    request_map: super::map::REQUEST,
    parked: &[],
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

impl ProtocolReader for CohereReader {
    /// The top-level `finish_reason`, which `read_response` reads its stop reason from.
    fn stop_reason_key(&self) -> Option<crate::codec::usage_tail::StopKey> {
        Some(crate::codec::usage_tail::StopKey {
            key: b"\"finish_reason\"",
            depth: 1,
        })
    }

    /// The same `read_cohere_stop_reason` mapping as `read_response`; an empty token is no reason.
    fn stop_reason_of_token(&self, token: &str) -> Option<crate::codec::ir::IrStopReason> {
        (!token.is_empty()).then(|| read_cohere_stop_reason(token))
    }

    fn recover_response_usage_doc(
        &self,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        Some(
            read_cohere_usage(Some(answer.tree().get(keys::USAGE)?))
                .ok()?
                .to_token_usage(),
        )
    }

    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let v = legacy::tree(super::super::usage_tail::isolate_tail_usage_object(
            tail,
            b"\"usage\"",
        )?);

        Some(read_cohere_usage(Some(&v)).ok()?.to_token_usage())
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // The far end's error body read where it lies: two strings, no tree.
        let [message, kind] = crate::codec::wire::document(body).map_or([None, None], |json| {
            json.pick([keys::MESSAGE, "error_type"])
        });
        let string_of = |v: Option<Raw<'_>>| v.and_then(Raw::str).map(Str::decode);
        let (provider_code, structured_type) = (string_of(message), string_of(kind));

        let provider_code = if (status == StatusCode::BAD_REQUEST
            || status == StatusCode::PAYLOAD_TOO_LARGE)
            && Self::body_signals_context_length(body)
        {
            Some(crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH.to_string())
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
        crate::codec::dialect_classify::cohere(status, body)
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
        use crate::codec::wire::Json;
        let raw = frame.raw();
        if !raw.is_object() {
            return;
        }
        let Some(event_type_cow) = raw.member(keys::TYPE).and_then(Json::text) else {
            return;
        };
        match event_type_cow.as_ref() {
            ET_MESSAGE_START => {
                if !state.started {
                    state.started = true;
                    let [id_val, model_val] = raw.pick([keys::ID, keys::MODEL]);
                    let id = id_val
                        .and_then(Raw::str)
                        .filter(|s| !s.is_empty())
                        .map(Str::decode);
                    let model = model_val
                        .and_then(Raw::str)
                        .filter(|s| !s.is_empty())
                        .map(Str::decode);
                    out.push(IrStreamEvent::MessageStart {
                        role: crate::codec::ir::IrRole::Assistant,
                        usage: None,
                        id,
                        created: None,
                        model,
                    });
                }
            }

            ET_CONTENT_START => {
                let [delta_val, index_val] = raw.pick([keys::DELTA, keys::INDEX]);
                let content = delta_val
                    .and_then(|d| d.member(keys::MESSAGE))
                    .and_then(|m| m.member(keys::CONTENT));
                let is_thinking = content
                    .and_then(|c| c.member(keys::TYPE))
                    .and_then(Raw::str)
                    .is_some_and(|t| t.is(keys::THINKING));
                if is_thinking {
                    if cohere_open_thinking_index(state).is_none() {
                        cohere_close_text_slot(state, out);
                        if let Some(index) =
                            cohere_open_thinking_block(state, out, &SOURCE_STREAM_THINKING_START)
                        {
                            if let Some(text) = content
                                .and_then(cohere_thinking_part_raw)
                                .filter(|s| !s.is_empty())
                            {
                                out.push(IrStreamEvent::BlockDelta {
                                    index,
                                    delta: crate::codec::ir::IrDelta::ThinkingDelta(
                                        text.into_owned(),
                                    ),
                                });
                            }
                        } else {
                            out.push(cohere_frame_limit_error());
                        }
                    }
                } else {
                    if state.text_block_closed {
                        let seen = state
                            .tool_ir_index
                            .range(TEXT_FRAME_BASE..THINKING_FRAME_BASE)
                            .count();
                        let Some(index) =
                            cohere_assign_tool_ir_index(state, TEXT_FRAME_BASE + seen)
                        else {
                            out.push(cohere_frame_limit_error());
                            return;
                        };
                        state.text_index = Some(index);
                        state.text_block_closed = false;
                    }
                    cohere_close_thinking_block(state, out);

                    if !state.text_block_open {
                        state.text_block_open = true;
                        state.cohere_citations.content_index = index_val
                            .and_then(Raw::as_i64)
                            .and_then(|index| usize::try_from(index).ok());
                        state.cohere_citations.block_start = state.cohere_citations.answer_chars;
                        let ti = cohere_text_ir_index(state);
                        state.block_origins.insert(
                            ti,
                            crate::codec::ir::IrBlockOrigin::at(&SOURCE_STREAM_TEXT_START),
                        );
                        out.push(IrStreamEvent::BlockStart {
                            index: ti,
                            block: crate::codec::ir::IrBlockMeta::Text,
                            refusal: false,
                        });
                        if let Some(text) = content
                            .filter(|c| {
                                c.member(keys::TYPE)
                                    .and_then(Raw::str)
                                    .is_none_or(|kind| kind.is(keys::TEXT))
                            })
                            .and_then(|c| c.member(keys::TEXT))
                            .and_then(Raw::str)
                            .filter(|text| !text.is_empty())
                        {
                            out.push(IrStreamEvent::BlockDelta {
                                index: ti,
                                delta: crate::codec::ir::IrDelta::TextDelta(text.decode()),
                            });
                        }
                    }
                }
            }

            ET_CONTENT_DELTA => {
                let [delta_val, index_val, logprobs_val] =
                    raw.pick([keys::DELTA, keys::INDEX, keys::LOGPROBS]);
                let content_obj = delta_val
                    .and_then(|d| d.member(keys::MESSAGE))
                    .and_then(|m| m.member(keys::CONTENT));
                if let Some(text) = content_obj.and_then(cohere_thinking_part_raw) {
                    let index = match cohere_open_thinking_index(state) {
                        Some(index) => Some(index),
                        None => {
                            cohere_close_text_slot(state, out);
                            cohere_open_thinking_block(state, out, &SOURCE_STREAM_THINKING_DELTA)
                        }
                    };
                    let Some(index) = index else {
                        out.push(cohere_frame_limit_error());
                        return;
                    };
                    if !text.is_empty() {
                        out.push(IrStreamEvent::BlockDelta {
                            index,
                            delta: crate::codec::ir::IrDelta::ThinkingDelta(text.into_owned()),
                        });
                    }
                } else if !state.text_block_closed {
                    cohere_close_thinking_block(state, out);

                    let text_idx = cohere_text_ir_index(state);
                    if !state.text_block_open {
                        state.text_block_open = true;
                        state.cohere_citations.content_index = index_val
                            .and_then(Raw::as_i64)
                            .and_then(|index| usize::try_from(index).ok());
                        state.cohere_citations.block_start = state.cohere_citations.answer_chars;
                        state.block_origins.insert(
                            text_idx,
                            crate::codec::ir::IrBlockOrigin::at(&SOURCE_STREAM_TEXT_DELTA),
                        );
                        out.push(IrStreamEvent::BlockStart {
                            index: text_idx,
                            block: crate::codec::ir::IrBlockMeta::Text,
                            refusal: false,
                        });
                    }

                    if let Some(content_obj) = content_obj {
                        if let Some(text) = content_obj.str() {
                            if !text.is_empty() {
                                out.push(IrStreamEvent::BlockDelta {
                                    index: text_idx,
                                    delta: crate::codec::ir::IrDelta::TextDelta(text.decode()),
                                });
                            }
                        } else if content_obj.is_object() {
                            let [ty_val, text_val] = content_obj.pick([keys::TYPE, keys::TEXT]);
                            let ty = ty_val.and_then(Raw::str);
                            if ty.is_none_or(|t| t.is(keys::TEXT)) {
                                if let Some(text) = text_val.and_then(Raw::str) {
                                    if !text.is_empty() {
                                        out.push(IrStreamEvent::BlockDelta {
                                            index: text_idx,
                                            delta: crate::codec::ir::IrDelta::TextDelta(
                                                text.decode(),
                                            ),
                                        });
                                    }
                                }
                            }
                        } else if content_obj.is_array() {
                            for block_val in content_obj.elems() {
                                if block_val.is_object() {
                                    let [ty_val, text_val] =
                                        block_val.pick([keys::TYPE, keys::TEXT]);
                                    if ty_val.and_then(Raw::str).is_some_and(|t| t.is(keys::TEXT)) {
                                        if let Some(text) = text_val.and_then(Raw::str) {
                                            out.push(IrStreamEvent::BlockDelta {
                                                index: text_idx,
                                                delta: crate::codec::ir::IrDelta::TextDelta(
                                                    text.decode(),
                                                ),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if logprobs_val.is_some_and(|v| !v.is_null()) {
                        if let Some(lp) = frame
                            .tree()
                            .get(keys::LOGPROBS)
                            .and_then(read_cohere_logprob)
                        {
                            out.push(IrStreamEvent::BlockDelta {
                                index: text_idx,
                                delta: crate::codec::ir::IrDelta::LogprobsDelta(vec![lp]),
                            });
                        }
                    }
                }
            }

            ET_TOOL_PLAN_DELTA if !state.text_block_closed => {
                cohere_close_thinking_block(state, out);
                let plan_idx = cohere_text_ir_index(state);
                if !state.text_block_open {
                    state.text_block_open = true;
                    state.thinking_block_open = true;
                    state.block_origins.insert(
                        plan_idx,
                        crate::codec::ir::IrBlockOrigin::at(&SOURCE_STREAM_TOOL_PLAN),
                    );
                    out.push(IrStreamEvent::BlockStart {
                        index: plan_idx,
                        block: crate::codec::ir::IrBlockMeta::Thinking { kind: None },
                        refusal: false,
                    });
                }
                if let Some(text) = raw
                    .member(keys::DELTA)
                    .and_then(|d| d.member(keys::MESSAGE))
                    .and_then(|m| m.member(TOOL_PLAN))
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty())
                {
                    out.push(IrStreamEvent::BlockDelta {
                        index: plan_idx,
                        delta: crate::codec::ir::IrDelta::ThinkingDelta(text.decode()),
                    });
                }
            }

            ET_CONTENT_END => {
                if cohere_open_thinking_index(state).is_some() {
                    cohere_close_thinking_block(state, out);
                } else {
                    cohere_close_text_slot(state, out);
                }
            }

            ET_MESSAGE_END => {
                let data = frame.tree();
                cohere_close_thinking_block(state, out);
                cohere_close_text_slot(state, out);
                let raw_finish_reason = data
                    .get(keys::DELTA)
                    .and_then(|d| d.get(keys::FINISH_REASON))
                    .and_then(|r| r.as_str())
                    .unwrap_or("");
                let stop_reason = if raw_finish_reason.is_empty() {
                    None
                } else {
                    Some(read_cohere_stop_reason(raw_finish_reason))
                };

                if stop_reason == Some(crate::codec::ir::IrStopReason::Error) {
                    out.push(IrStreamEvent::Error(crate::codec::protocol::IrError {
                        class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
                        provider_signal: Some(raw_finish_reason.to_string()),
                        retry_after: None,
                    }));
                }

                let usage = data
                    .get(keys::DELTA)
                    .and_then(|d| d.get(keys::USAGE))
                    .map(|u| read_cohere_usage(Some(u)))
                    .transpose();
                let usage = match usage {
                    Ok(usage) => usage.unwrap_or_default(),
                    Err(refusal) => {
                        out.push(IrStreamEvent::Error(refusal));
                        return;
                    }
                };

                out.push(IrStreamEvent::MessageDelta {
                    stop_reason,
                    stop_sequence: None,
                    usage,
                    stop_detail: None,
                });
                out.push(IrStreamEvent::MessageStop);
            }

            ET_TOOL_CALL_START => {
                let frame_idx = match cohere_frame_index_raw(raw) {
                    Ok(index) => index,
                    Err(error) => {
                        out.clear();
                        out.push(IrStreamEvent::Error(error));
                        return;
                    }
                };
                cohere_close_thinking_block(state, out);
                cohere_close_text_slot(state, out);
                let tc = raw
                    .member(keys::DELTA)
                    .and_then(|d| d.member(keys::MESSAGE))
                    .and_then(|m| m.member(keys::TOOL_CALLS));
                let [id_val, func_val] =
                    tc.map_or([None, None], |t| t.pick([keys::ID, keys::FUNCTION]));
                let id = id_val
                    .and_then(Raw::str)
                    .map_or_else(String::new, Str::decode);
                let [name_val, args_val] =
                    func_val.map_or([None, None], |f| f.pick([keys::NAME, keys::ARGUMENTS]));
                let name = name_val
                    .and_then(Raw::str)
                    .map_or_else(String::new, Str::decode);

                if let Some(ir_idx) = cohere_assign_tool_ir_index(state, frame_idx) {
                    state.block_origins.insert(
                        ir_idx,
                        crate::codec::ir::IrBlockOrigin::at(&SOURCE_STREAM_TOOL_CALL),
                    );
                    out.push(IrStreamEvent::BlockStart {
                        index: ir_idx,
                        block: crate::codec::ir::IrBlockMeta::ToolUse { id, name },
                        refusal: false,
                    });

                    if let Some(args) = args_val.and_then(Raw::str).filter(|s| !s.is_empty()) {
                        out.push(IrStreamEvent::BlockDelta {
                            index: ir_idx,
                            delta: crate::codec::ir::IrDelta::InputJsonDelta(args.decode()),
                        });
                    }
                } else if !state.tool_ir_index.contains_key(&frame_idx) {
                    out.push(cohere_frame_limit_error());
                }
            }

            ET_TOOL_CALL_DELTA => {
                let frame_idx = match cohere_frame_index_raw(raw) {
                    Ok(index) => index,
                    Err(error) => return cohere_refuse_frame(out, error),
                };

                if let Some(ir_idx) = state.tool_ir_index.get(&frame_idx).copied() {
                    if let Some(args) = raw
                        .member(keys::DELTA)
                        .and_then(|d| d.member(keys::MESSAGE))
                        .and_then(|m| m.member(keys::TOOL_CALLS))
                        .and_then(|t| t.member(keys::FUNCTION))
                        .and_then(|f| f.member(keys::ARGUMENTS))
                        .and_then(Raw::str)
                        .filter(|s| !s.is_empty())
                    {
                        out.push(IrStreamEvent::BlockDelta {
                            index: ir_idx,
                            delta: crate::codec::ir::IrDelta::InputJsonDelta(args.decode()),
                        });
                    }
                }
            }

            ET_TOOL_CALL_END => {
                let frame_idx = match cohere_frame_index_raw(raw) {
                    Ok(index) => index,
                    Err(error) => return cohere_refuse_frame(out, error),
                };

                if let Some(ir_idx) = state.tool_ir_index.get(&frame_idx).copied() {
                    out.push(IrStreamEvent::BlockStop { index: ir_idx });
                }
            }

            ET_CITATION_START => {
                let data = frame.tree();
                if let Some(raw_citations) = data
                    .get(keys::DELTA)
                    .and_then(|d| d.get(keys::MESSAGE))
                    .and_then(|m| m.get(keys::CITATIONS))
                {
                    let entries = raw_citations
                        .as_array()
                        .into_iter()
                        .flat_map(|array| array.iter())
                        .chain(raw_citations.is_object().then_some(raw_citations));
                    let mut citations = Vec::new();
                    for entry in entries {
                        let kind = entry.get(keys::TYPE);
                        let content_index = entry.get(CITATION_CONTENT_INDEX).map(|index| {
                            index.as_i64().and_then(|index| usize::try_from(index).ok())
                        });
                        if kind.is_some_and(|kind| kind.as_str() != Some("TEXT_CONTENT"))
                            || !state.text_block_open
                            || state.thinking_block_open
                            || content_index.is_some_and(|index| {
                                index.is_none() || index != state.cohere_citations.content_index
                            })
                        {
                            note_citation_drop(SOURCE_STREAM_CITATIONS,
                                "dropping a Cohere streamed citation without a matching open visible text block");
                            continue;
                        }
                        let Some(mut citation) = read_cohere_citation(entry) else {
                            continue;
                        };
                        let text_len = state.cohere_citations.answer_chars
                            - state.cohere_citations.block_start;
                        if content_index.is_some() && text_len == 0 {
                            clear_cohere_citation_span(&mut citation);
                        } else if let Some((start, end)) =
                            citation.start_index.zip(citation.end_index)
                        {
                            let base = if content_index.is_some() {
                                0
                            } else {
                                state.cohere_citations.block_start
                            };
                            if start < base || end < start || end > base.saturating_add(text_len) {
                                note_citation_drop(SOURCE_STREAM_CITATIONS,
                                    "dropping a Cohere streamed citation whose span is outside the open visible text block");
                                continue;
                            }
                            citation.start_index = Some(start - base);
                            citation.end_index = Some(end - base);
                        }
                        set_cohere_answer_start(&mut citation, state.cohere_citations.block_start);
                        note_cohere_citation_projection(
                            &citation,
                            SOURCE_STREAM_CITATIONS,
                            text_len > 0,
                        );
                        if let Err(error) =
                            charge_cohere_citation(&mut state.cohere_citations.budget, &citation, 1)
                        {
                            return cohere_refuse_frame(out, error);
                        }
                        push_cohere_citation(&mut citations, citation);
                    }
                    if !citations.is_empty() {
                        out.push(IrStreamEvent::BlockDelta {
                            index: state.text_index.unwrap_or(0),
                            delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
                        });
                    }
                }
            }

            ET_CITATION_END => {}

            _ => {}
        }
        for event in out.iter() {
            if let IrStreamEvent::BlockDelta {
                delta: crate::codec::ir::IrDelta::TextDelta(text),
                ..
            } = event
            {
                state.cohere_citations.answer_chars = state
                    .cohere_citations
                    .answer_chars
                    .saturating_add(text.chars().count() as i64);
            }
        }
    }

    /// Only `message-end` bills or fails a stream; an escaped `type` is read whole.
    fn same_proto_reads(&self, _event_type: &str, payload: &[u8]) -> bool {
        crate::codec::json_splice::any_member(payload, |m, v| {
            m.is(keys::TYPE)
                && (v.strip_prefix(b"\"").and_then(|w| w.strip_suffix(b"\""))
                    == Some(ET_MESSAGE_END.as_bytes())
                    || v.contains(&b'\\'))
        })
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        read_cohere_answer(answer.raw())
    }

    /// SR5 ASK-1: the answer read where it lies (`proto_codec::answer_document`), by the same
    /// [`read_cohere_answer`] the tree read takes: no tree of the whole answer and no copy of it. A
    /// body the shared tree's reader refuses is read as the default (cold).
    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        use crate::codec::proto_codec::{answer_document, read_response_tree, BodyRefused};
        match answer_document(body) {
            Some(doc) => read_cohere_answer(doc).map_err(BodyRefused::Ir),
            None => read_response_tree(self, host, body),
        }
    }

    fn read_response_validated(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _body: &[u8],
        doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        read_cohere_answer(doc).map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }
}

/// A whole answer read from its document (the trait's `read_response`): over the plane's tree (the
/// tree read) or over spans (SR5 ASK-1), one reading for both. The citations, the usage and the
/// logprobs are handed to their shared tree readers as their own subtrees
/// ([`crate::codec::proto_codec::AnswerValue::tree`]); every other member is read as it lies.
fn read_cohere_answer<'a, J: crate::codec::proto_codec::AnswerValue<'a>>(
    body: J,
) -> Result<crate::codec::ir::IrResponse, IrError> {
    use crate::codec::wire::{Json, Kind};
    use std::borrow::Cow;
    if body.kind() != Kind::Object {
        return Err(ir_parse_error());
    }
    let obj = body;
    let mut citation_budget = super::CohereCitationBudget::default();
    let message_val = obj
        .member(keys::MESSAGE)
        .filter(|message| message.kind() == Kind::Object)
        .ok_or_else(ir_parse_error)?;

    let mut content: Vec<crate::codec::ir::IrBlock> = Vec::new();
    let mut block_origins = crate::codec::ir::IrBlockOrigins::default();

    if let Some(plan) = message_val.member(TOOL_PLAN).and_then(Json::text) {
        if !plan.is_empty() {
            {
                block_origins
                    .response
                    .push(crate::codec::ir::IrBlockOrigin::at(
                        &SOURCE_RESPONSE_TOOL_PLAN,
                    ));
                content.push(crate::codec::ir::IrBlock::Thinking {
                    text: plan.into_owned(),
                    signature: None,
                    redacted: false,
                    cache_control: None,
                    kind: None,
                    signature_origin: None,
                })
            };
        }
    }

    let response_citations = message_val
        .member(keys::CITATIONS)
        .map(super::read_cohere_citations)
        .unwrap_or_default();

    let mut text_parts = Vec::new();
    if let Some(content_arr) = message_val
        .member(keys::CONTENT)
        .filter(|c| c.kind() == Kind::Array)
    {
        text_parts.resize(content_arr.elems().count(), None);
        for (part_index, block_val) in content_arr.elems().enumerate() {
            if let Some(block_obj) = (block_val.kind() == Kind::Object).then_some(block_val) {
                let block_type = block_obj.member(keys::TYPE).and_then(Json::text);
                match block_type.as_deref() {
                    Some(keys::TEXT) => {
                        if let Some(text) = block_obj.member(keys::TEXT).and_then(Json::text) {
                            {
                                text_parts[part_index] = Some(content.len());
                                block_origins
                                    .response
                                    .push(crate::codec::ir::IrBlockOrigin::at(
                                        &SOURCE_RESPONSE_TEXT,
                                    ));
                                content.push(crate::codec::ir::IrBlock::Text {
                                    text: text.into_owned(),
                                    cache_control: None,
                                    citations: Vec::new(),
                                    refusal: false,
                                })
                            };
                        }
                    }

                    Some(keys::THINKING) => {
                        if let Some(text) = block_obj
                            .member(keys::THINKING)
                            .and_then(Json::text)
                            .filter(|s| !s.is_empty())
                        {
                            {
                                block_origins
                                    .response
                                    .push(crate::codec::ir::IrBlockOrigin::at(
                                        &SOURCE_RESPONSE_THINKING,
                                    ));
                                content.push(crate::codec::ir::IrBlock::Thinking {
                                    text: text.into_owned(),
                                    signature: None,
                                    redacted: false,
                                    cache_control: None,
                                    kind: None,
                                    signature_origin: None,
                                })
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if super::attach_cohere_citations(
        &mut content,
        response_citations,
        &mut citation_budget,
        &text_parts,
        SOURCE_RESPONSE_CITATIONS.path,
    )? {
        block_origins
            .response
            .push(crate::codec::ir::IrBlockOrigin::at(
                &SOURCE_RESPONSE_CITATIONS,
            ));
    }

    if let Some(tool_calls_arr) = message_val
        .member(keys::TOOL_CALLS)
        .filter(|t| t.kind() == Kind::Array)
    {
        for tc_val in tool_calls_arr.elems() {
            if let Some(func_obj) = tc_val.member(keys::FUNCTION) {
                let id = tc_val
                    .member(keys::ID)
                    .and_then(Json::text)
                    .unwrap_or_default()
                    .into_owned();
                let name = func_obj
                    .member(keys::NAME)
                    .and_then(Json::text)
                    .unwrap_or_default()
                    .into_owned();
                let arguments = func_obj
                    .member(keys::ARGUMENTS)
                    .and_then(Json::text)
                    .unwrap_or(Cow::Borrowed("{}"));
                // Blank arguments name none: the empty object.
                let input = if arguments.trim_ascii().is_empty() {
                    crate::codec::json::RawJson::empty_object()
                } else {
                    crate::codec::json::RawJson::capture_text(
                        arguments.as_bytes(),
                        &mut crate::codec::wire::Scratch::default(),
                    )
                    .unwrap_or_else(|| crate::codec::json::RawJson::string(&arguments))
                };
                {
                    block_origins
                        .response
                        .push(crate::codec::ir::IrBlockOrigin::at(
                            &SOURCE_RESPONSE_TOOL_CALL,
                        ));
                    content.push(crate::codec::ir::IrBlock::ToolUse {
                        id,
                        name,
                        input,
                        cache_control: None,
                        thought_signature: None,
                    })
                };
            }
        }
    }

    let raw_finish_reason = obj.member(keys::FINISH_REASON).and_then(Json::text);
    let raw_finish_reason = raw_finish_reason.as_deref().unwrap_or("");
    let stop_reason = if raw_finish_reason.is_empty() {
        None
    } else {
        Some(read_cohere_stop_reason(raw_finish_reason))
    };

    let usage_val = obj.member(keys::USAGE).map(|usage| usage.tree());

    let usage = read_cohere_usage(usage_val.as_deref())?;

    let logprobs: Vec<crate::codec::ir::IrTokenLogprob> = obj
        .member(keys::LOGPROBS)
        .map(|logprobs| logprobs.tree())
        .as_deref()
        .and_then(|l| l.as_array())
        .map(|items| items.iter().filter_map(read_cohere_logprob).collect())
        .unwrap_or_default();

    let model = obj
        .member(keys::MODEL)
        .and_then(Json::text)
        .map(Cow::into_owned);

    let id = obj
        .member(keys::ID)
        .and_then(Json::text)
        .filter(|s| !s.is_empty())
        .map(Cow::into_owned);

    Ok(crate::codec::ir::IrResponse {
        block_origins,
        logprobs,
        role: crate::codec::ir::IrRole::Assistant,
        content,
        stop_reason,
        usage,
        model,
        id,
        created: None,
        system_fingerprint: None,
        stop_sequence: None,

        request_echo: None,
        stop_detail: None,
        ..Default::default()
    })
}

/// The usage of a whole answer read without decoding its content. `None` for every answer
/// [`read_cohere_answer`] refuses, or may refuse (one with citations, which that read holds to a
/// budget): the caller then takes that read, which alone decides a refusal.
pub(crate) fn response_usage_only(doc: Raw<'_>) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let [message, usage] = doc.pick([keys::MESSAGE, keys::USAGE]);
    let message = message.filter(|message| message.is_object())?;
    if message
        .member(keys::CITATIONS)
        .is_some_and(|citations| citations.elems().next().is_some())
    {
        return None;
    }
    let usage = usage.map(crate::codec::proto_codec::AnswerValue::tree);
    Some(read_cohere_usage(usage.as_deref()).ok()?.to_token_usage())
}

/// Cohere's usage counts, as data. `billed_units` is what Cohere invoices
/// (docs.cohere.com/reference/chat: "The number of billed input tokens";
/// /docs/how-does-cohere-pricing-work prices only billed input and output), so a
/// billed member is the ledgered count and its raw `tokens` member is read only when the billed
/// one is absent (warned). Cohere prices no cache tier: on a billed turn
/// `cached_tokens` sits inside the billed input and is not ledgered; on a raw turn it is split off
/// the raw input as before (both counts are raw-space). `billed_units` also carries
/// `search_units` and `classifications`.
const USAGE: &[UsageCount] = &[
    (
        CountSlot::Input,
        CountRead::Prefer(
            &[keys::BILLED_UNITS, keys::INPUT_TOKENS],
            &[keys::TOKENS, keys::INPUT_TOKENS],
        ),
    ),
    (
        CountSlot::Input,
        CountRead::IfAbsent(
            &[keys::BILLED_UNITS, keys::INPUT_TOKENS],
            &CountRead::Less(&[keys::CACHED_TOKENS]),
        ),
    ),
    (
        CountSlot::CacheRead,
        CountRead::IfAbsent(
            &[keys::BILLED_UNITS, keys::INPUT_TOKENS],
            &CountRead::Opt(&[keys::CACHED_TOKENS]),
        ),
    ),
    (
        CountSlot::Output,
        CountRead::Prefer(
            &[keys::BILLED_UNITS, keys::OUTPUT_TOKENS],
            &[keys::TOKENS, keys::OUTPUT_TOKENS],
        ),
    ),
    (
        CountSlot::SearchUnits,
        CountRead::Opt(&[keys::BILLED_UNITS, keys::SEARCH_UNITS]),
    ),
    (
        CountSlot::ProviderInput,
        CountRead::Opt(&[keys::BILLED_UNITS, keys::INPUT_TOKENS]),
    ),
    (
        CountSlot::ProviderOutput,
        CountRead::Opt(&[keys::BILLED_UNITS, keys::OUTPUT_TOKENS]),
    ),
    (
        CountSlot::Classifications,
        CountRead::Opt(&[keys::BILLED_UNITS, CLASSIFICATIONS]),
    ),
];

/// A Cohere `usage` / `meta` object (`None` when absent) → the IR usage, through [`USAGE`]. Every
/// count it reads is ledgered under its class (`IrUsage::to_token_usage`), the billed
/// `classifications` included.
fn read_cohere_usage(usage: Option<&Value>) -> Result<crate::codec::ir::IrUsage, IrError> {
    crate::codec::usage_count::read_usage(VENDOR_NAME, usage, USAGE)
}

#[cfg(test)]
#[path = "tests/native_stream_origin_tests.rs"]
mod native_stream_origin_tests;

fn cohere_frame_limit_error() -> IrStreamEvent {
    IrStreamEvent::Error(crate::codec::protocol::IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
        provider_signal: Some("Cohere stream block limit exceeded".to_string()),
        retry_after: None,
    })
}

impl CohereReader {
    /// Zero-DOM Cohere v2 `/chat` request reader over checked wire bytes (`Raw`).
    fn request_from_raw(&self, doc: Raw<'_>) -> Result<crate::codec::ir::IrRequest, IrError> {
        use crate::codec::wire::Json;
        if !doc.is_object() {
            return Err(ir_parse_error());
        }
        let mut scratch = crate::codec::wire::Scratch::default();
        let mut citation_budget = super::CohereCitationBudget::default();

        let [messages_val, tools_val, max_tokens_val, tool_choice_val, stream_val, response_format_val, logprobs_val, strict_tools_val, documents_val, thinking_val] =
            doc.pick([
                keys::MESSAGES,
                keys::TOOLS,
                keys::MAX_TOKENS,
                keys::TOOL_CHOICE,
                keys::STREAM,
                keys::RESPONSE_FORMAT,
                keys::LOGPROBS,
                STRICT_TOOLS,
                keys::DOCUMENTS,
                keys::THINKING,
            ]);

        let mut extra = crate::codec::ir::IrRequest::default().extra;
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();
        let mut system_blocks: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut system_turns_folded: usize = 0;
        let mut system_folds: Vec<crate::codec::ir::IrSystemFold> = Vec::new();
        let mut messages: Vec<crate::codec::ir::IrMessage> = Vec::new();

        let Some(messages_val) = messages_val else {
            return Err(ir_parse_error());
        };
        if !messages_val.is_array() {
            return Err(ir_parse_error());
        }

        for msg_val in messages_val.elems() {
            let [role_val, content_val, tool_plan_val, citations_val, tool_calls_val, tool_call_id_val] =
                if msg_val.is_object() {
                    msg_val.pick([
                        keys::ROLE,
                        keys::CONTENT,
                        TOOL_PLAN,
                        keys::CITATIONS,
                        keys::TOOL_CALLS,
                        keys::TOOL_CALL_ID,
                    ])
                } else {
                    [None; 6]
                };
            let role_cow = role_val.and_then(Json::text);
            let role = match role_cow.as_deref().unwrap_or("") {
                keys::SYSTEM => crate::codec::ir::IrRole::System,
                keys::USER => crate::codec::ir::IrRole::User,
                keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
                keys::TOOL => crate::codec::ir::IrRole::Tool,
                _ => return Err(ir_parse_error()),
            };

            if let Some(cv) = content_val {
                if !cv.is_null() && !cv.is_string() && !cv.is_array() {
                    return Err(ir_parse_error());
                }
            }

            if role == crate::codec::ir::IrRole::System {
                system_turns_folded += 1;
                let blocks_before = system_blocks.len();
                if let Some(content_val) = content_val {
                    if let Some(s) = content_val.str() {
                        block_origins
                            .system
                            .push(crate::codec::ir::IrBlockOrigin::at(&SOURCE_MESSAGE_CONTENT));
                        system_blocks.push(crate::codec::ir::IrBlock::text(s.decode()));
                    } else if content_val.is_array() {
                        for block_val in content_val.elems() {
                            if block_val.is_object() {
                                let [ty_val, text_val] = block_val.pick([keys::TYPE, keys::TEXT]);
                                if ty_val.and_then(Raw::str).is_some_and(|t| t.is(keys::TEXT)) {
                                    if let Some(text) = text_val.and_then(Raw::str) {
                                        block_origins.system.push(
                                            crate::codec::ir::IrBlockOrigin::at(
                                                &SOURCE_MESSAGE_TEXT,
                                            ),
                                        );
                                        system_blocks
                                            .push(crate::codec::ir::IrBlock::text(text.decode()));
                                    }
                                } else {
                                    let block_type = ty_val
                                        .and_then(Json::text)
                                        .unwrap_or(std::borrow::Cow::Borrowed("<missing>"));
                                    let block_type = block_type.as_ref();
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::wire("messages[].content[]"),
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [block_type,],
                                        "dropping non-text block in cohere system array (cohere \
                                         system is text-only)"
                                    );
                                }
                            }
                        }
                    }
                }
                crate::codec::ir::IrSystemFold::record(
                    &mut system_folds,
                    messages.len(),
                    crate::codec::ir::IrSystemRole::System,
                    blocks_before,
                    system_blocks.len(),
                );
                continue;
            }

            let mut msg_content = Vec::new();
            let mut msg_origins = Vec::new();
            let mut text_parts = Vec::new();

            if role != crate::codec::ir::IrRole::Tool {
                if let Some(content_val) = content_val {
                    if let Some(s) = content_val.str() {
                        text_parts.push(Some(msg_content.len()));
                        msg_origins
                            .push(crate::codec::ir::IrBlockOrigin::at(&SOURCE_MESSAGE_CONTENT));
                        msg_content.push(crate::codec::ir::IrBlock::text(s.decode()));
                    } else if content_val.is_array() {
                        for block_val in content_val.elems() {
                            let part_index = text_parts.len();
                            text_parts.push(None);
                            if !block_val.is_object() {
                                continue;
                            }
                            let [ty_val, text_val, image_url_val, doc_val, think_val] = block_val
                                .pick([
                                    keys::TYPE,
                                    keys::TEXT,
                                    keys::IMAGE_URL,
                                    keys::DOCUMENT,
                                    keys::THINKING,
                                ]);
                            match ty_val.and_then(Json::text).as_deref() {
                                Some(keys::TEXT) => {
                                    if let Some(text) = text_val.and_then(Raw::str) {
                                        text_parts[part_index] = Some(msg_content.len());
                                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                            &SOURCE_MESSAGE_TEXT,
                                        ));
                                        msg_content
                                            .push(crate::codec::ir::IrBlock::text(text.decode()));
                                    }
                                }
                                Some(keys::IMAGE_URL) => {
                                    if let Some(url) = image_url_val
                                        .and_then(|iu| iu.member(keys::URL))
                                        .and_then(Json::text)
                                    {
                                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                            &SOURCE_MESSAGE_IMAGE,
                                        ));
                                        msg_content.push(crate::codec::ir::IrBlock::Image {
                                            source: super::super::ir_encode::parse_image_url(&url),
                                            cache_control: None,
                                            detail: read_cohere_image_detail_raw(image_url_val),
                                        });
                                    }
                                }
                                Some(keys::DOCUMENT) => {
                                    if let Some(doc_item) = doc_val {
                                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                            &SOURCE_MESSAGE_DOCUMENT,
                                        ));
                                        msg_content
                                            .push(read_cohere_document_raw(doc_item, &mut scratch));
                                    }
                                }
                                Some(keys::THINKING)
                                    if role == crate::codec::ir::IrRole::Assistant =>
                                {
                                    if let Some(text) =
                                        think_val.and_then(Raw::str).filter(|s| !s.is_empty())
                                    {
                                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                            &SOURCE_MESSAGE_THINKING,
                                        ));
                                        msg_content.push(crate::codec::ir::IrBlock::Thinking {
                                            text: text.decode(),
                                            signature: None,
                                            redacted: false,
                                            cache_control: None,
                                            kind: None,
                                            signature_origin: None,
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }

            if role == crate::codec::ir::IrRole::Assistant {
                if let Some(plan) = tool_plan_val.and_then(Raw::str).filter(|p| !p.is_empty()) {
                    for index in text_parts.iter_mut().flatten() {
                        *index += 1;
                    }
                    msg_origins.insert(
                        0,
                        crate::codec::ir::IrBlockOrigin::at(&SOURCE_MESSAGE_TOOL_PLAN),
                    );
                    msg_content.insert(
                        0,
                        crate::codec::ir::IrBlock::Thinking {
                            text: plan.decode(),
                            signature: None,
                            redacted: false,
                            cache_control: None,
                            kind: None,
                            signature_origin: None,
                        },
                    );
                }
            }

            if role != crate::codec::ir::IrRole::Tool {
                if let Some(cits_val) = citations_val {
                    let cits = super::read_cohere_citations(cits_val);
                    if super::attach_cohere_citations(
                        &mut msg_content,
                        cits,
                        &mut citation_budget,
                        &text_parts,
                        SOURCE_MESSAGE_CITATIONS.path,
                    )? {
                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                            &SOURCE_MESSAGE_CITATIONS,
                        ));
                    }
                }
            }

            if role == crate::codec::ir::IrRole::Assistant {
                if let Some(tool_calls) = tool_calls_val.filter(|value| !value.is_null()) {
                    if !tool_calls.is_array() {
                        return Err(ir_parse_error());
                    }
                    for call in tool_calls.elems() {
                        let [id_val, func_val] = if call.is_object() {
                            call.pick([keys::ID, keys::FUNCTION])
                        } else {
                            [None, None]
                        };
                        let function = func_val
                            .filter(|v| v.is_object())
                            .ok_or_else(ir_parse_error)?;
                        let id = id_val
                            .and_then(Raw::str)
                            .filter(|v| !v.is_empty())
                            .map(Str::decode)
                            .ok_or_else(ir_parse_error)?;
                        let [name_val, args_val] = function.pick([keys::NAME, keys::ARGUMENTS]);
                        let name = name_val
                            .and_then(Raw::str)
                            .filter(|v| !v.is_empty())
                            .map(Str::decode)
                            .ok_or_else(ir_parse_error)?;
                        let input = match args_val.filter(|v| !v.is_null()) {
                            None => crate::codec::json::RawJson::empty_object(),
                            Some(value) => {
                                let arguments = value.text().ok_or_else(ir_parse_error)?;
                                // Blank arguments name none: the empty object.
                                if arguments.trim_ascii().is_empty() {
                                    crate::codec::json::RawJson::empty_object()
                                } else {
                                    crate::codec::json::RawJson::capture_text(
                                        arguments.as_bytes(),
                                        &mut scratch,
                                    )
                                    .ok_or_else(ir_parse_error)?
                                }
                            }
                        };
                        msg_origins.push(crate::codec::ir::IrBlockOrigin::at(
                            &SOURCE_MESSAGE_TOOL_CALL,
                        ));
                        msg_content.push(crate::codec::ir::IrBlock::ToolUse {
                            id,
                            name,
                            input,
                            cache_control: None,
                            thought_signature: None,
                        });
                    }
                }
            }

            if role == crate::codec::ir::IrRole::Tool {
                let tool_call_id = tool_call_id_val
                    .and_then(Raw::str)
                    .filter(|id| !id.is_empty())
                    .map(Str::decode)
                    .ok_or_else(ir_parse_error)?;
                let mut result_content = Vec::new();
                let mut result_origins = Vec::new();
                let mut content_text = String::new();
                if let Some(content_val) = content_val.filter(|value| !value.is_null()) {
                    if content_val.is_array() {
                        for b in content_val.elems() {
                            if let Some(s) = b.str() {
                                s.decode_into(&mut content_text);
                            } else if b.is_object() {
                                let [ty_val, text_val, doc_val] =
                                    b.pick([keys::TYPE, keys::TEXT, keys::DOCUMENT]);
                                if ty_val.and_then(Raw::str).is_some_and(|t| t.is(keys::TEXT)) {
                                    if let Some(s) = text_val.and_then(Raw::str) {
                                        s.decode_into(&mut content_text);
                                    }
                                } else if doc_val.is_none() {
                                    let mut out = Vec::new();
                                    if crate::codec::wire::respell(b, &mut out, &mut scratch) {
                                        if let Ok(s) = std::str::from_utf8(&out) {
                                            content_text.push_str(s);
                                        }
                                    }
                                }
                                if let Some(doc_item) = doc_val {
                                    if !content_text.is_empty() {
                                        result_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                            &SOURCE_MESSAGE_CONTENT,
                                        ));
                                        result_content.push(crate::codec::ir::IrBlock::text(
                                            std::mem::take(&mut content_text),
                                        ));
                                    }
                                    result_origins.push(crate::codec::ir::IrBlockOrigin::at(
                                        &SOURCE_MESSAGE_DOCUMENT,
                                    ));
                                    result_content.push(read_cohere_tool_result_document_raw(
                                        doc_item,
                                        &mut scratch,
                                    ));
                                }
                            } else {
                                let mut out = Vec::new();
                                if crate::codec::wire::respell(b, &mut out, &mut scratch) {
                                    if let Ok(s) = std::str::from_utf8(&out) {
                                        content_text.push_str(s);
                                    }
                                }
                            }
                        }
                    } else if let Some(s) = content_val.str() {
                        s.decode_into(&mut content_text);
                    } else {
                        let mut out = Vec::new();
                        if crate::codec::wire::respell(content_val, &mut out, &mut scratch) {
                            content_text = String::from_utf8(out).unwrap_or_default();
                        }
                    }
                }
                if !content_text.is_empty() {
                    result_origins
                        .push(crate::codec::ir::IrBlockOrigin::at(&SOURCE_MESSAGE_CONTENT));
                    result_content.push(crate::codec::ir::IrBlock::text(content_text));
                }

                if result_content.is_empty() {
                    result_origins.push(if content_val.is_some() {
                        crate::codec::ir::IrBlockOrigin::at(&SOURCE_MESSAGE_CONTENT)
                    } else {
                        crate::codec::ir::IrBlockOrigin::default()
                    });
                    result_content.push(crate::codec::ir::IrBlock::text(String::new()));
                }
                msg_origins.push(crate::codec::ir::IrBlockOrigin {
                    source: content_val.map(|_| &SOURCE_MESSAGE_CONTENT),
                    children: result_origins,
                });
                msg_content.push(crate::codec::ir::IrBlock::ToolResult {
                    tool_use_id: tool_call_id,
                    content: result_content,
                    is_error: false,
                    cache_control: None,
                });
            }

            block_origins.messages.push(msg_origins);
            messages.push(crate::codec::ir::IrMessage {
                role,
                content: msg_content,
            });
        }

        let mut tools: Vec<crate::codec::ir::IrTool> = Vec::new();
        if let Some(tools_value) = tools_val.filter(|value| !value.is_null()) {
            if !tools_value.is_array() {
                return Err(ir_parse_error());
            }
            for tool_val in tools_value.elems() {
                let func_obj = tool_val
                    .member(keys::FUNCTION)
                    .filter(|v| v.is_object())
                    .ok_or_else(ir_parse_error)?;
                let [name_val, desc_val, params_val] =
                    func_obj.pick([keys::NAME, keys::DESCRIPTION, keys::PARAMETERS]);
                let name = name_val
                    .and_then(Raw::str)
                    .filter(|name| !name.is_empty())
                    .map(Str::decode)
                    .ok_or_else(ir_parse_error)?;
                let description = desc_val.and_then(Raw::str).map(Str::decode);
                let input_schema = params_val
                    .and_then(|p| crate::codec::json::RawJson::capture(p, &mut scratch))
                    .unwrap_or_else(crate::codec::json::RawJson::null);
                tools.push(crate::codec::ir::IrTool {
                    name,
                    description,
                    input_schema,
                    cache_control: None,
                    hosted: None,
                    strict: None,
                });
            }
        }

        let max_tokens = max_tokens_val
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_u64()
                    .filter(|value| *value > 0)
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(ir_parse_error)
            })
            .transpose()?;

        let tool_choice = read_cohere_tool_choice_raw(tool_choice_val);
        if tool_choice_val.is_some_and(|value| !value.is_null()) && tool_choice.is_none() {
            crate::codec::plane_warn!(
                field = "tool_choice",
                "unrecognized Cohere tool_choice uses the documented automatic tool policy"
            );
        }
        let stream = stream_val.and_then(Raw::as_bool).unwrap_or(false);
        let response_format =
            response_format_val.and_then(|v| read_cohere_response_format_raw(v, &mut scratch));
        let logprobs = logprobs_val.and_then(Raw::as_bool);

        crate::codec::carry::keep_unmodelled_doc(
            super::map::REQUEST,
            doc,
            &mut scratch,
            &mut extra,
        );

        if !tools.is_empty() {
            if let Some(strict) = strict_tools_val.and_then(Raw::as_bool) {
                for tool in &mut tools {
                    tool.strict = Some(strict);
                }
                extra.remove(STRICT_TOOLS);
            }
        }

        if let Some(docs) = documents_val.filter(|d| d.is_array()) {
            let mut document_origins = Vec::new();
            let blocks: Vec<crate::codec::ir::IrBlock> = docs
                .elems()
                .map(|document| {
                    document_origins.push(crate::codec::ir::IrBlockOrigin::at(
                        &SOURCE_GROUNDING_DOCUMENT,
                    ));
                    read_cohere_document_raw(document, &mut scratch)
                })
                .collect();
            match messages
                .iter()
                .position(|m| m.role == crate::codec::ir::IrRole::User)
            {
                Some(first_user) => {
                    messages[first_user].content.splice(0..0, blocks);
                    block_origins.messages[first_user].splice(0..0, document_origins);
                }
                None if !blocks.is_empty() => {
                    block_origins.messages.insert(0, document_origins);
                    messages.insert(
                        0,
                        crate::codec::ir::IrMessage {
                            role: crate::codec::ir::IrRole::User,
                            content: blocks,
                        },
                    );
                    // The added turn comes first, so a fold recorded after an earlier turn moves
                    // with it; one recorded before every turn stays the lead.
                    for fold in &mut system_folds {
                        if fold.before > 0 {
                            fold.before += 1;
                        }
                    }
                }
                None => {}
            }
            extra.remove(keys::DOCUMENTS);
        }

        let reasoning = read_cohere_reasoning_raw(thinking_val);
        if reasoning.is_some() {
            extra.remove(keys::THINKING);
        }

        let mut ir = crate::codec::ir::IrRequest {
            block_origins,
            reasoning,
            logprobs,
            system: system_blocks,
            system_turns_folded,
            system_folds,
            messages,
            tools,
            max_tokens,
            tool_choice,
            stream,
            response_format,
            extra,
            ..Default::default()
        };
        crate::codec::carry::read_fields_doc(super::map::REQUEST, doc, &mut ir);
        Ok(ir)
    }
}

/// A frame refused: the refusal alone goes onto `out` (the frame's events read before it are
/// discarded).
fn cohere_refuse_frame(out: &mut Vec<IrStreamEvent>, error: IrError) {
    out.clear();
    out.push(IrStreamEvent::Error(error));
}
