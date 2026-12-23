use crate::codec::ir::{IrBlockOrigin, IrBlockOrigins, IrBlockSource};

static MESSAGE_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[]",
};
static REQUEST_CONTENT_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content",
};
static REQUEST_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[]",
};
static REQUEST_TOOL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].tool_calls[]",
};
static REQUEST_FUNCTION_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].function_call",
};
static REQUEST_REFUSAL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].refusal",
};
static RESPONSE_REASONING_CONTENT_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.reasoning_content",
};
static RESPONSE_REASONING_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.reasoning",
};
static RESPONSE_CONTENT_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.content",
};
static RESPONSE_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.content[]",
};
static RESPONSE_REFUSAL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.refusal",
};
static RESPONSE_TOOL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.tool_calls[]",
};
static RESPONSE_FUNCTION_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].message.function_call",
};
static STREAM_REASONING_CONTENT_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.reasoning_content",
};
static STREAM_REASONING_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.reasoning",
};
static STREAM_CONTENT_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.content",
};
static STREAM_REFUSAL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.refusal",
};
static STREAM_TOOL_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.tool_calls[]",
};
static STREAM_FUNCTION_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.function_call",
};
static STREAM_ANNOTATIONS_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].delta.annotations[]",
};
static STREAM_LOGPROBS_SOURCE: IrBlockSource = IrBlockSource {
    dialect: VENDOR_NAME,
    path: "choices[].logprobs.content[]",
};

use super::stream_tools::Fragment;
use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::ir::{IrStopReason, StreamDecodeState};
use crate::codec::ir_encode::{read_tool_arguments, synth_response_tool_call_id};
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

impl ProtocolReader for OpenAiReader {
    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let raw = super::super::usage_tail::isolate_last_tail_usage_object(tail, b"\"usage\"")?;
        Some(read_openai_usage_tokens_fast(Some(raw)))
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // An upstream error body read where it lies, in one pass, on the non-2xx answer only.
        let [code, kind, message] = crate::codec::wire::document(body)
            .ok()
            .and_then(|json| json.member(keys::ERROR_WORD))
            .filter(|error| error.is_object())
            .map_or([None; 3], |error| {
                error.pick([keys::CODE, keys::TYPE, keys::MESSAGE])
            });
        let string_of = |v: Option<Raw<'_>>| v.and_then(Raw::str).map(Str::decode);
        let provider_code = string_of(code);
        let structured_type = string_of(kind);

        let provider_code = provider_code.or_else(|| {
            let oversized_status =
                status == StatusCode::BAD_REQUEST || status == StatusCode::PAYLOAD_TOO_LARGE;
            if !oversized_status {
                return None;
            }
            // TODO(cold): the context-length prose scan reads a lowercased 400/413 error message.
            let mut said = String::new();
            if let Some(message) = message.and_then(Raw::str) {
                message.decode_into(&mut said);
            }
            if context_length_prose_scan(&said.to_lowercase()) {
                // TODO(cold): RawUpstreamError carries the provider code as a String.
                let code = crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH.to_string();
                Some(code)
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
        crate::codec::dialect_classify::bearer(status.as_u16(), body)
    }

    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        read_request_doc(doc.raw())
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        read_response_doc(answer.raw())
    }

    fn read_request_body(
        &self,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrRequest, crate::codec::proto_codec::BodyRefused> {
        let doc = crate::codec::wire::document(body)
            .map_err(crate::codec::proto_codec::BodyRefused::Document)?;
        read_request_doc(doc).map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }

    /// OpenAI's flat stream -> IR block-structured events. One chat.completion.chunk
    /// may carry role + content + finish at once -> up to several IR events.
    /// Reads directly from checked wire bytes (`frame.raw()`) with zero DOM allocation on
    /// content and usage chunks; only a cold error object consults the bridge tree.
    fn read_response_frame_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        use crate::codec::wire::Json;
        let data = frame.raw();
        if !data.is_object() {
            return refuse_tool_stream(state, "OpenAI stream frame must be an object", out);
        }
        let [error_val, usage_val, id_val, created_val, model_val, choices_val, service_tier_val] =
            data.pick([
                keys::ERROR_WORD,
                keys::USAGE,
                keys::ID,
                CREATED,
                keys::MODEL,
                CHOICES,
                keys::SERVICE_TIER,
            ]);

        if error_val.is_some_and(Raw::is_object) {
            if let Some(error) = read_native_stream_error(frame.tree()) {
                state.chat_stream_tools.discard();
                out.push(IrStreamEvent::Error(error));
                return;
            }
        }
        if state.chat_stream_tools.finished {
            if let Ok(Some(usage)) = read_stream_usage_raw(usage_val, service_tier_val) {
                out.push(usage_delta(None, usage));
            }
            return;
        }

        let id_text = id_val.and_then(Json::text);
        state
            .chat_stream_tools
            .observe_response_id(id_text.as_deref());
        if !state.started {
            state.started = true;
            out.push(IrStreamEvent::MessageStart {
                role: crate::codec::ir::IrRole::Assistant,
                usage: None,
                id: id_text.map(std::borrow::Cow::into_owned),
                created: created_val.and_then(Raw::as_u64),
                model: model_val.and_then(Raw::str).map(Str::decode),
            });
        }

        // A stream of several choices may send each in its own chunk, so the choice is known by its
        // `index` (absent: 0), not by its place in the array.
        let mut choice0 = None;
        if let Some(arr) = choices_val.filter(|c| c.is_array()) {
            let mut dropped = 0usize;
            for choice in arr.elems() {
                let is_first = choice
                    .member(keys::INDEX)
                    .filter(|index| !index.is_null())
                    .is_none_or(|index| index.as_u64() == Some(0));
                if is_first && choice0.is_none() {
                    choice0 = Some(choice);
                } else {
                    dropped += 1;
                }
            }
            if dropped > 0 && !state.multi_candidate_warned {
                state.multi_candidate_warned = true;
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::wire("choices[]"),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [choices = dropped + usize::from(choice0.is_some()),],
                    "openai stream chunk carried multiple choices; only choices[0] survives IR translation - a cross-protocol hop drops the rest (a same-protocol relay preserves all)"
                );
            }
        }
        let [delta, logprobs_val, finish_reason_val] = choice0.map_or([None; 3], |c| {
            c.pick([keys::DELTA, keys::LOGPROBS, keys::FINISH_REASON])
        });
        let [rc_val, r_val, refusal_val, content_val, annotations_val, tool_calls_val, fn_call_val] =
            delta.map_or([None; 7], |d| {
                d.pick([
                    REASONING_CONTENT,
                    keys::REASONING,
                    keys::REFUSAL,
                    keys::CONTENT,
                    keys::ANNOTATIONS,
                    keys::TOOL_CALLS,
                    keys::FUNCTION_CALL,
                ])
            });

        let reasoning = [
            (rc_val, &STREAM_REASONING_CONTENT_SOURCE),
            (r_val, &STREAM_REASONING_SOURCE),
        ]
        .into_iter()
        .find_map(|(val, source)| {
            val.and_then(Raw::str)
                .filter(|text| !text.is_empty())
                .map(|text| (text, source))
        });
        if let Some((reasoning, reasoning_source)) = reasoning {
            if !state.thinking_block_open {
                let answer_started = state.text_block_open
                    || state.text_block_closed
                    || state.text_index.is_some()
                    || !state.open_tools.is_empty()
                    || state.next_ir_index > 0;
                let index = if answer_started {
                    close_text_block(state, out);
                    let i = match state.claim_ir_index() {
                        Ok(index) => index,
                        Err(_) => return refuse_tool_stream(state, STREAM_BLOCK_LIMIT, out),
                    };
                    state.tool_ir_index.insert(LATE_THINKING_KEY, i);
                    i
                } else {
                    state.reasoning_seen = true;
                    state.tool_ir_index.remove(&LATE_THINKING_KEY);
                    0
                };
                state.thinking_block_open = true;
                state
                    .block_origins
                    .insert(index, IrBlockOrigin::at(reasoning_source));
                out.push(IrStreamEvent::BlockStart {
                    index,
                    block: crate::codec::ir::IrBlockMeta::Thinking { kind: None },
                    refusal: false,
                });
            }
            out.push(IrStreamEvent::BlockDelta {
                index: thinking_index(state),
                delta: crate::codec::ir::IrDelta::ThinkingDelta(reasoning.decode()),
            });
        }

        let refusal_delta = refusal_val.and_then(Raw::str).filter(|s| !s.is_empty());
        if refusal_delta.is_some() {
            state.refusal_seen = true;
        }
        let content_delta = content_val.and_then(Raw::str);

        let (text_delta, is_refusal) = match (content_delta, refusal_delta) {
            (Some(c), _) if !c.is_empty() => (Some(c), false),
            (_, Some(r)) => (Some(r), true),
            (c, None) => (c, false),
        };

        if state.text_block_open
            && text_delta.is_some_and(|t| !t.is_empty())
            && is_refusal != open_text_is_refusal(state)
        {
            close_text_block(state, out);
        }
        // Empty content beside reasoning is filler: it neither reopens text nor ends the thought.
        if let Some(content) = text_delta
            .filter(|c| !(c.is_empty() && (state.text_block_closed || state.thinking_block_open)))
        {
            close_thinking_block(state, out);

            if state.text_block_closed {
                state.text_block_closed = false;
                state.text_index = None;
            }
            let ti = match state.text_index {
                Some(i) => i,
                None => {
                    let i = match state.claim_ir_index() {
                        Ok(index) => index,
                        Err(_) => return refuse_tool_stream(state, STREAM_BLOCK_LIMIT, out),
                    };
                    state.text_index = Some(i);
                    i
                }
            };
            if !state.text_block_open {
                state.text_block_open = true;
                if is_refusal {
                    state.tool_ir_index.insert(REFUSAL_TEXT_KEY, ti);
                }
                state.block_origins.insert(
                    ti,
                    IrBlockOrigin::at(if is_refusal {
                        &STREAM_REFUSAL_SOURCE
                    } else {
                        &STREAM_CONTENT_SOURCE
                    }),
                );
                out.push(IrStreamEvent::BlockStart {
                    index: ti,
                    block: crate::codec::ir::IrBlockMeta::Text,
                    refusal: is_refusal,
                });
            }
            out.push(IrStreamEvent::BlockDelta {
                index: ti,
                delta: crate::codec::ir::IrDelta::TextDelta(content.decode()),
            });
        }

        let lp_entries = if state.text_block_closed {
            Vec::new()
        } else {
            crate::codec::ir::logprob_wire::read_token_logprobs(logprobs_val)
        };
        if !lp_entries.is_empty() {
            if !state.text_block_open {
                close_thinking_block(state, out);
                state.text_block_open = true;
                let ti = match state.text_index {
                    Some(index) => index,
                    None => {
                        let index = match state.claim_ir_index() {
                            Ok(index) => index,
                            Err(_) => return refuse_tool_stream(state, STREAM_BLOCK_LIMIT, out),
                        };
                        state.text_index = Some(index);
                        index
                    }
                };
                state
                    .block_origins
                    .insert(ti, IrBlockOrigin::at(&STREAM_LOGPROBS_SOURCE));
                out.push(IrStreamEvent::BlockStart {
                    index: ti,
                    block: crate::codec::ir::IrBlockMeta::Text,
                    refusal: false,
                });
            }
            out.push(IrStreamEvent::BlockDelta {
                index: state
                    .text_index
                    .expect("text_index set above when block opens"),
                delta: crate::codec::ir::IrDelta::LogprobsDelta(lp_entries),
            });
        }

        let citations = annotations_val
            .map(super::super::url_citation_wire::read_url_annotations)
            .unwrap_or_default();
        if !citations.is_empty() {
            if state.text_block_closed && !state.text_block_open {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::wire("choices[].delta.annotations[]"),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [citations = citations.len(),],
                    "dropping streamed url_citation annotations that arrived after their text \
                     block closed; they are NOT forwarded on this cross-protocol stream"
                );
            } else {
                if !state.text_block_open {
                    close_thinking_block(state, out);
                    state.text_block_open = true;
                    let ti = match state.text_index {
                        Some(index) => index,
                        None => {
                            let index = match state.claim_ir_index() {
                                Ok(index) => index,
                                Err(_) => {
                                    return refuse_tool_stream(state, STREAM_BLOCK_LIMIT, out)
                                }
                            };
                            state.text_index = Some(index);
                            index
                        }
                    };
                    state
                        .block_origins
                        .insert(ti, IrBlockOrigin::at(&STREAM_ANNOTATIONS_SOURCE));
                    out.push(IrStreamEvent::BlockStart {
                        index: ti,
                        block: crate::codec::ir::IrBlockMeta::Text,
                        refusal: false,
                    });
                }
                if let Some(ti) = state.text_index {
                    out.push(IrStreamEvent::BlockDelta {
                        index: ti,
                        delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
                    });
                }
            }
        }

        if let Some(tool_calls) = tool_calls_val.filter(|v| !v.is_null()) {
            if !tool_calls.is_array() {
                return refuse_tool_stream(state, "OpenAI stream tool_calls must be an array", out);
            }
            if tool_calls.elems().next().is_some() {
                close_thinking_block(state, out);
                close_text_block(state, out);
                if let Err(detail) = read_modern_tools(state, tool_calls, out) {
                    return refuse_tool_stream(state, detail, out);
                }
            }
        } else if let Some(legacy) = fn_call_val.filter(|function| function.is_object()) {
            close_thinking_block(state, out);
            close_text_block(state, out);
            if let Err(error) = read_legacy_tool(state, legacy, out) {
                return refuse_tool_stream(state, error, out);
            }
        }

        let chunk_usage = match read_stream_usage_raw(usage_val, service_tier_val) {
            Ok(usage) => usage,
            Err(refusal) => {
                // The refusal alone: the frame's events read before it are discarded.
                out.clear();
                out.push(IrStreamEvent::Error(refusal));
                return;
            }
        };
        // Some far ends state an empty `finish_reason` on every chunk: it ends nothing.
        if let Some(reason) = finish_reason_val
            .and_then(Json::text)
            .filter(|reason| !reason.is_empty())
        {
            let reason = match read_openai_stop_reason(&reason) {
                IrStopReason::EndTurn if state.refusal_seen => IrStopReason::Refusal,
                // Some far ends finish a tool-calling turn with `stop`.
                IrStopReason::EndTurn
                    if !state.open_tools.is_empty() || state.chat_stream_tools.has_pending() =>
                {
                    IrStopReason::ToolUse
                }
                other => other,
            };
            let usage = chunk_usage.unwrap_or_else(|| empty_stream_usage_raw(service_tier_val));
            if let Err(detail) = finish_chat_stream(state, reason, usage, out) {
                refuse_tool_stream(state, detail, out);
            }
        } else if let Some(usage) = chunk_usage {
            out.push(usage_delta(None, usage));
        }
    }

    fn recover_frame_usage(
        &self,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
    ) -> Option<ReportedStreamUsage> {
        // Asked of every chunk that reported nothing, content deltas included: no bridge tree.
        let [usage, tier] = frame.raw().pick([keys::USAGE, keys::SERVICE_TIER]);
        read_stream_usage_raw(usage, tier)
            .ok()
            .flatten()
            .map(ReportedStreamUsage::Trailing)
    }

    /// A chunk bills or fails only through a top-level `error` OBJECT, a `usage` OBJECT, or a
    /// `finish_reason` STRING on `choices[0]` (the finish chunk's usage, zero or real, and its
    /// serving tier); the content chunks between carry none.
    fn same_proto_reads(&self, _event_type: &str, payload: &[u8]) -> bool {
        if chat_frame_is_plain(payload) {
            return false;
        }
        use crate::codec::json_splice::{any_member, first_element};
        any_member(payload, |m, v| {
            ((m.is(keys::ERROR_WORD) || m.is(keys::USAGE)) && v.starts_with(b"{"))
                || (m.is(CHOICES)
                    && first_element(v).is_some_and(|choice| {
                        any_member(choice, |m, v| {
                            m.is(keys::FINISH_REASON) && v.starts_with(b"\"")
                        })
                    }))
        })
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }

    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        if let Some((start, end)) = crate::codec::wire::scan::valid_span(body) {
            return read_response_doc(crate::codec::wire::Raw::new(&body[start..end]))
                .map_err(crate::codec::proto_codec::BodyRefused::Ir);
        }
        let _ = crate::codec::wire::document(body)
            .map_err(crate::codec::proto_codec::BodyRefused::Document)?;
        crate::codec::proto_codec::read_response_tree(self, host, body)
    }

    fn read_response_validated(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _body: &[u8],
        doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused> {
        read_response_doc(doc).map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }
}

/// True when `rest` begins with optional JSON whitespace, `:`, optional JSON whitespace, and `null`.
#[inline]
fn followed_by_colon_null(mut rest: &[u8]) -> bool {
    while let Some((&b, tail)) = rest.split_first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            rest = tail;
        } else {
            break;
        }
    }
    let Some(mut rest) = rest.strip_prefix(b":") else {
        return false;
    };
    while let Some((&b, tail)) = rest.split_first() {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            rest = tail;
        } else {
            break;
        }
    }
    rest.starts_with(b"null")
}

/// Safe-fail single-pass pre-filter for [`OpenAiReader::same_proto_reads`].
///
/// Returns `true` only when `payload` cannot hold a top-level `error` object, a `usage` object, or
/// a string `finish_reason` on `choices[0]`. Any `\u` escape (which could spell one of those keys),
/// any `"error"`, or any `"usage"` / `"finish_reason"` not immediately followed by `: null` returns
/// `false` so the caller falls through to the exact structural scan.
pub(super) fn chat_frame_is_plain(payload: &[u8]) -> bool {
    let mut i = 0;
    let len = payload.len();
    while i < len {
        match payload[i] {
            b'\\' => {
                if payload.get(i + 1) == Some(&b'u') {
                    return false;
                }
            }
            b'"' => {
                let rest = &payload[i..];
                if rest.starts_with(b"\"error\"") {
                    return false;
                }
                if let Some(after) = rest.strip_prefix(b"\"usage\"") {
                    if !followed_by_colon_null(after) {
                        return false;
                    }
                } else if let Some(after) = rest.strip_prefix(b"\"finish_reason\"") {
                    if !followed_by_colon_null(after) {
                        return false;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    true
}

/// Zero-DOM check matching [`read_openai_part`]'s exact `Ok(_)` / `Err(_)` decision.
fn valid_openai_part(block_val: Raw<'_>) -> bool {
    if !block_val.is_object() {
        return false;
    }
    let [kind_val, image_url, input_audio, file] =
        block_val.pick([keys::TYPE, keys::IMAGE_URL, keys::INPUT_AUDIO, FILE]);
    let Some(block_type) = kind_val.and_then(Raw::str) else {
        // Object without a string `type` is unmodelled by `REQUEST_BLOCKS`, so `read_openai_part`
        // drops it with `Ok(None)`.
        return true;
    };
    if block_type.is(keys::IMAGE_URL) {
        image_url.is_some()
    } else if block_type.is(keys::INPUT_AUDIO) {
        input_audio.is_some()
    } else if block_type.is(FILE) {
        file.is_some()
    } else {
        // `text`, `refusal`, and any unmodelled kind always succeed in `read_openai_part`.
        true
    }
}

/// Validate a non-empty `choices[0].message.content` array matching [`read_openai_part`].
pub(super) fn valid_content_array(content_arr: Raw<'_>) -> bool {
    for block_val in content_arr.elems() {
        if !valid_openai_part(block_val) {
            return false;
        }
    }
    true
}

/// Validate a non-empty `choices[0].message.tool_calls` array matching [`read_response_doc`].
pub(super) fn valid_tool_calls_array(tc_arr: Raw<'_>) -> bool {
    for tc_val in tc_arr.elems() {
        let [func, kind] = tc_val.pick([keys::FUNCTION, keys::TYPE]);
        if func.is_none()
            && !kind
                .and_then(Raw::str)
                .is_some_and(|t| !t.is(keys::FUNCTION))
        {
            return false;
        }
    }
    true
}

/// Structural validation matching [`read_response_doc`]'s exact refusal set without allocating an
/// [`crate::codec::ir::IrResponse`] or any `serde_json::Value` DOM nodes.
pub(super) fn valid_response_shape(choices_val: Option<Raw<'_>>) -> bool {
    let Some(choices_val) = choices_val.filter(|v| v.is_array()) else {
        return false;
    };
    let Some(choice) = choices_val.elems().next() else {
        return false;
    };
    let Some(message_val) = choice.member(keys::MESSAGE).filter(|v| v.is_object()) else {
        return false;
    };
    let [content_val, tool_calls_val] = message_val.pick([keys::CONTENT, keys::TOOL_CALLS]);
    if let Some(content_arr) = content_val.filter(|v| v.is_array()) {
        if !valid_content_array(content_arr) {
            return false;
        }
    }
    if let Some(tc_arr) = tool_calls_val.filter(|t| t.is_array()) {
        if !valid_tool_calls_array(tc_arr) {
            return false;
        }
    }
    true
}

/// The provider's completion document read where it lies (design `DESIGN-plane-llm.md` 1.3, W0):
/// `choices[0].message` is walked as spans of `doc`, so a call's `arguments` are captured once with
/// the numbers and strings the provider wrote. The members the shared (serde) usage, part, moderation
/// and audio readers still take are handed to them as a tree (`legacy::tree`, a bridge #13 F4 deletes).
fn read_response_doc(doc: Raw<'_>) -> Result<crate::codec::ir::IrResponse, IrError> {
    use crate::codec::json::legacy;
    use crate::codec::wire::Json as _;
    if !doc.is_object() {
        return Err(ir_parse_error());
    }
    // One scratch for the response's captures, released when the read ends.
    let mut scratch = crate::codec::wire::Scratch::default();
    let [choices_val, usage_val, tier_val, model_val, id_val, created_val, fingerprint_val, moderation_val] =
        doc.pick([
            CHOICES,
            keys::USAGE,
            keys::SERVICE_TIER,
            keys::MODEL,
            keys::ID,
            CREATED,
            SYSTEM_FINGERPRINT,
            MODERATION,
        ]);

    let choices_val = choices_val.ok_or_else(ir_parse_error)?;
    if !choices_val.is_array() {
        return Err(ir_parse_error());
    }
    let mut choices = choices_val.elems();
    let choice = choices.next().ok_or_else(ir_parse_error)?;
    let more_choices = choices.count();

    if more_choices > 0 {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("choices[]"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [choices = more_choices + 1,],
            "openai response carried multiple choices; only choices[0] survives IR translation — a cross-protocol hop drops the rest (a same-protocol relay preserves all)"
        );
    }

    let [message_val, finish_val, logprobs_val] =
        choice.pick([keys::MESSAGE, keys::FINISH_REASON, keys::LOGPROBS]);
    let message_val = message_val
        .filter(|value| value.is_object())
        .ok_or_else(ir_parse_error)?;
    let [reasoning_content_val, reasoning_val, content_val, annotations_val, refusal_val, tool_calls_val, function_call_val, audio_val] =
        message_val.pick([
            REASONING_CONTENT,
            keys::REASONING,
            keys::CONTENT,
            keys::ANNOTATIONS,
            keys::REFUSAL,
            keys::TOOL_CALLS,
            keys::FUNCTION_CALL,
            super::AUDIO,
        ]);

    let mut content: Vec<crate::codec::ir::IrBlock> = Vec::new();
    let mut block_origins = IrBlockOrigins::default();

    for (reasoning, source) in [
        (reasoning_content_val, &RESPONSE_REASONING_CONTENT_SOURCE),
        (reasoning_val, &RESPONSE_REASONING_SOURCE),
    ] {
        if let Some(r) = reasoning.and_then(Raw::str) {
            if !r.is_empty() {
                content.push(crate::codec::ir::IrBlock::Thinking {
                    text: r.decode(),
                    signature: None,
                    redacted: false,
                    cache_control: None,
                    kind: None,
                    signature_origin: None,
                });
                block_origins.response.push(IrBlockOrigin::at(source));
                break;
            }
        }
    }

    let mut saw_refusal = false;
    if let Some(content_val) = content_val {
        if let Some(text) = content_val.str() {
            if !text.is_empty() {
                let citations = annotations_val
                    .map(super::super::url_citation_wire::read_url_annotations)
                    .unwrap_or_default();
                content.push(crate::codec::ir::IrBlock::Text {
                    text: text.decode(),
                    cache_control: None,
                    citations,
                    refusal: false,
                });
                block_origins
                    .response
                    .push(IrBlockOrigin::at(&RESPONSE_CONTENT_SOURCE));
            }
        } else if content_val.is_array() {
            for block_val in content_val.elems() {
                let Some(block) = read_openai_part(block_val)? else {
                    continue;
                };

                if matches!(block, crate::codec::ir::IrBlock::Image { .. }) {
                    let _native_drop_origin = crate::codec::drops::block_scope(Some(
                        &IrBlockOrigin::at(&RESPONSE_PART_SOURCE),
                    ));
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::IMAGE,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping an image content part from an OpenAI Chat response message: the \
                         completion response shape carries no image output; the block is NOT \
                         emitted"
                    );
                } else {
                    saw_refusal |= matches!(&block, crate::codec::ir::IrBlock::Text { text, refusal: true, .. } if !text.is_empty());
                    content.push(block);
                    block_origins
                        .response
                        .push(IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
                }
            }
        }
    }

    if let Some(text) = refusal_val.and_then(Raw::str) {
        if !text.is_empty() {
            saw_refusal = true;

            content.push(crate::codec::ir::IrBlock::Text {
                text: text.decode(),
                cache_control: None,
                citations: Vec::new(),
                refusal: true,
            });
            block_origins
                .response
                .push(IrBlockOrigin::at(&RESPONSE_REFUSAL_SOURCE));
        }
    }

    if let Some(tc_arr) = tool_calls_val.filter(|t| t.is_array()) {
        for (tc_ordinal, tc_val) in tc_arr.elems().enumerate() {
            let [raw_id, func] = tc_val.pick([keys::ID, keys::FUNCTION]);
            let Some(func) = func else {
                if unmodeled_tool_call(tc_val) {
                    continue;
                }
                return Err(ir_parse_error());
            };
            let [name_val, arguments] = func.pick([keys::NAME, keys::ARGUMENTS]);
            let name = name_val
                .and_then(Raw::str)
                .map_or_else(String::new, Str::decode);
            let id = match raw_id.and_then(Raw::str).filter(|s| !s.is_empty()) {
                Some(id) => id.decode(),
                None => synth_response_tool_call_id(tc_ordinal, &name),
            };
            let input = read_tool_arguments(arguments, &mut scratch);

            content.push(crate::codec::ir::IrBlock::ToolUse {
                id,
                name,
                input,
                cache_control: None,
                thought_signature: None,
            });
            block_origins
                .response
                .push(IrBlockOrigin::at(&RESPONSE_TOOL_SOURCE));
        }
    }

    if !content
        .iter()
        .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }))
    {
        if let Some(fc) = function_call_val.filter(|f| f.is_object()) {
            let [name_val, arguments] = fc.pick([keys::NAME, keys::ARGUMENTS]);
            let name = name_val
                .and_then(Raw::str)
                .map_or_else(String::new, Str::decode);
            content.push(crate::codec::ir::IrBlock::ToolUse {
                id: synth_response_tool_call_id(0, &name),
                input: read_tool_arguments(arguments, &mut scratch),
                name,
                cache_control: None,
                thought_signature: None,
            });
            block_origins
                .response
                .push(IrBlockOrigin::at(&RESPONSE_FUNCTION_SOURCE));
        }
    }

    let finish_reason = finish_val.and_then(|r| r.text());
    let mut stop_reason = finish_reason
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(read_openai_stop_reason);

    if stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn) {
        if saw_refusal {
            stop_reason = Some(crate::codec::ir::IrStopReason::Refusal);
        } else if content
            .iter()
            .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }))
        {
            // Some far ends finish a tool-calling turn with `stop`.
            stop_reason = Some(crate::codec::ir::IrStopReason::ToolUse);
        }
    }

    let usage = {
        let u = read_openai_usage(usage_val, tier_val)?;
        if u.detail.refused_counts.is_empty() {
            u
        } else {
            // Cold refusal path: re-read through legacy::tree so refused-count spellings match.
            read_openai_usage(
                usage_val.map(legacy::tree).as_ref(),
                tier_val.map(legacy::tree).as_ref(),
            )?
        }
    };

    let model = model_val.and_then(Raw::str).map(Str::decode);
    let id = id_val.and_then(Raw::str).map(Str::decode);
    let created = created_val.and_then(Raw::as_u64);
    let system_fingerprint = fingerprint_val.and_then(Raw::str).map(Str::decode);

    let logprobs = crate::codec::ir::logprob_wire::read_token_logprobs(logprobs_val);

    Ok(crate::codec::ir::IrResponse {
        block_origins,
        logprobs,
        role: crate::codec::ir::IrRole::Assistant,
        content,
        stop_reason,
        usage,
        model,
        id,
        created,
        system_fingerprint,
        stop_sequence: None,

        request_echo: None,
        stop_detail: None,
        safety: super::read_moderation(moderation_val),
        audio: super::read_message_audio(audio_val),
    })
}

/// The top-level moderation results of a Chat completion.
const MODERATION: &str = "moderation";

/// The `tool_ir_index` key that records the IR index of a Thinking block opened AFTER the answer
/// phase began (OAI-14).
const LATE_THINKING_KEY: usize = usize::MAX;

/// The `open_tools` / `tool_ir_index` join key of a streamed legacy `delta.function_call` (OAI-08).
const LEGACY_FUNCTION_CALL_KEY: usize = usize::MAX - 1;
const STREAM_BLOCK_LIMIT: &str = "OpenAI stream lifetime block limit exceeded";

fn read_stream_usage(data: &serde_json::Value) -> Result<Option<IrUsage>, IrError> {
    data.get(keys::USAGE)
        .filter(|usage| usage.is_object())
        .map(|usage| read_openai_usage(Some(usage), data.get(keys::SERVICE_TIER)))
        .transpose()
}

/// [`read_stream_usage`] of a chunk's `usage` and `service_tier` members where they lie. Only a
/// usage with a refused count (cold) is read as its own subtree, so the refusal quotes the value as
/// the tree read spells it.
fn read_stream_usage_raw(
    usage: Option<Raw<'_>>,
    tier: Option<Raw<'_>>,
) -> Result<Option<IrUsage>, IrError> {
    use crate::codec::json::legacy;
    let Some(usage) = usage.filter(|usage| usage.is_object()) else {
        return Ok(None);
    };
    if crate::codec::usage_count::refused_any(Some(usage), USAGE) {
        let (usage, tier) = (legacy::tree(usage), tier.map(legacy::tree));
        return read_openai_usage(Some(&usage), tier.as_ref()).map(Some);
    }
    read_openai_usage(Some(usage), tier).map(Some)
}

fn empty_stream_usage_raw(service_tier: Option<Raw<'_>>) -> IrUsage {
    IrUsage {
        detail: crate::codec::ir::IrUsageDetail {
            service_tier: crate::codec::carry::read_word(
                super::map::WORDS_SERVED_TIER,
                service_tier,
            ),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn empty_stream_usage(data: &serde_json::Value) -> IrUsage {
    IrUsage {
        detail: crate::codec::ir::IrUsageDetail {
            service_tier: crate::codec::carry::read_word(
                super::map::WORDS_SERVED_TIER,
                data.get(keys::SERVICE_TIER),
            ),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(crate) fn read_native_stream_usage(data: &serde_json::Value) -> Option<IrUsage> {
    read_stream_usage(data).ok().flatten().or_else(|| {
        data.get(CHOICES)
            .and_then(serde_json::Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get(keys::FINISH_REASON))
            .and_then(serde_json::Value::as_str)?;
        Some(empty_stream_usage(data))
    })
}

pub(crate) fn read_native_stream_error(data: &serde_json::Value) -> Option<IrError> {
    let error = data.get(keys::ERROR_WORD)?.as_object()?;
    let error_type = error.get(keys::TYPE).and_then(serde_json::Value::as_str);
    let code = error.get(keys::CODE).and_then(serde_json::Value::as_str);
    let provider_signal = code
        .filter(|code| !code.is_empty())
        .or(error_type)
        .or_else(|| error.get(keys::MESSAGE).and_then(serde_json::Value::as_str))
        .map(String::from);
    Some(IrError {
        class: stream_inline_error_class(error_type, code),
        provider_signal,
        retry_after: None,
    })
}

/// Fail the tool stream: the refusal alone goes onto `out` (the frame's events read before it are
/// discarded).
fn refuse_tool_stream(
    state: &mut StreamDecodeState,
    detail: &'static str,
    out: &mut Vec<IrStreamEvent>,
) {
    state.chat_stream_tools.fail(detail);
    out.clear();
    out.push(IrStreamEvent::Error(IrError {
        class: StatusClass::ServerError,
        provider_signal: Some(String::from(detail)),
        retry_after: None,
    }));
}

fn read_modern_tools(
    state: &mut StreamDecodeState,
    tools: Raw<'_>,
    out: &mut Vec<IrStreamEvent>,
) -> Result<(), &'static str> {
    let legacy = state.open_tools.contains(&LEGACY_FUNCTION_CALL_KEY);
    for tool in tools.elems() {
        let fragment = Fragment::read(tool)?;
        state.chat_stream_tools.observe(&fragment, legacy)?;
        let mut arguments = fragment.arguments;
        while let Some(key) = state.chat_stream_tools.next_ready() {
            open_modern_tool(state, key, out)?;
            if key == fragment.index {
                if let Some(args) = arguments.take() {
                    state.chat_stream_tools.push_arguments(key, &args, out)?;
                }
            }
        }
        if let Some(args) = arguments {
            state
                .chat_stream_tools
                .push_arguments(fragment.index, &args, out)?;
        }
    }
    Ok(())
}

fn open_modern_tool(
    state: &mut StreamDecodeState,
    key: usize,
    out: &mut Vec<IrStreamEvent>,
) -> Result<(), &'static str> {
    let index = state.claim_ir_index().map_err(|_| STREAM_BLOCK_LIMIT)?;
    state.open_tools.insert(key);
    state.tool_ir_index.insert(key, index);
    state
        .block_origins
        .insert(index, IrBlockOrigin::at(&STREAM_TOOL_SOURCE));
    state.chat_stream_tools.open(key, index, out);
    Ok(())
}

fn read_legacy_tool(
    state: &mut StreamDecodeState,
    function: Raw<'_>,
    out: &mut Vec<IrStreamEvent>,
) -> Result<(), &'static str> {
    use crate::codec::wire::Json;
    let [name_val, args_val] = function.pick([keys::NAME, keys::ARGUMENTS]);
    if state.chat_stream_tools.len() < MAX_OPEN_TOOLS
        && !state.open_tools.contains(&LEGACY_FUNCTION_CALL_KEY)
    {
        if let Some(name) = name_val.and_then(Json::text) {
            let index = state.claim_ir_index().map_err(|_| STREAM_BLOCK_LIMIT)?;
            state.open_tools.insert(LEGACY_FUNCTION_CALL_KEY);
            state.tool_ir_index.insert(LEGACY_FUNCTION_CALL_KEY, index);
            state
                .block_origins
                .insert(index, IrBlockOrigin::at(&STREAM_FUNCTION_SOURCE));
            out.push(IrStreamEvent::BlockStart {
                index,
                block: crate::codec::ir::IrBlockMeta::ToolUse {
                    id: synth_response_tool_call_id(0, &name),
                    name: name.into_owned(),
                },
                refusal: false,
            });
        }
    }
    if let Some(&index) = state.tool_ir_index.get(&LEGACY_FUNCTION_CALL_KEY) {
        if let Some(arguments) = args_val.and_then(Raw::str) {
            out.push(IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::InputJsonDelta(arguments.decode()),
            });
        }
    }
    Ok(())
}

/// A raw Chat SSE [DONE] terminator which arrived without an earlier finish reason.
pub(crate) fn read_stream_done(state: &mut StreamDecodeState) -> Vec<IrStreamEvent> {
    if !state.started || state.chat_stream_tools.finished {
        return Vec::new();
    }
    let reason = if state.refusal_seen {
        IrStopReason::Refusal
    } else if !state.open_tools.is_empty() || state.chat_stream_tools.has_pending() {
        IrStopReason::ToolUse
    } else {
        IrStopReason::EndTurn
    };
    let mut out = Vec::new();
    if let Err(detail) = finish_chat_stream(state, reason, IrUsage::default(), &mut out) {
        refuse_tool_stream(state, detail, &mut out);
    }
    out
}

fn finish_chat_stream(
    state: &mut StreamDecodeState,
    reason: IrStopReason,
    usage: IrUsage,
    out: &mut Vec<IrStreamEvent>,
) -> Result<(), &'static str> {
    close_thinking_block(state, out);
    close_text_block(state, out);
    if matches!(reason, IrStopReason::EndTurn | IrStopReason::ToolUse) {
        state.chat_stream_tools.validate_pending_names()?;
        while let Some(key) = state.chat_stream_tools.next_pending() {
            open_modern_tool(state, key, out)?;
        }
    }
    for key in state
        .chat_stream_tools
        .wire_order()
        .chain(std::iter::once(LEGACY_FUNCTION_CALL_KEY))
    {
        if let Some(&index) = state.tool_ir_index.get(&key) {
            out.push(IrStreamEvent::BlockStop { index });
        }
    }
    state.chat_stream_tools.discard();
    state.tool_ir_index.clear();
    state.open_tools.clear();
    out.push(usage_delta(Some(reason), usage));
    out.push(IrStreamEvent::MessageStop);
    Ok(())
}

fn usage_delta(stop_reason: Option<IrStopReason>, usage: IrUsage) -> IrStreamEvent {
    IrStreamEvent::MessageDelta {
        stop_reason,
        stop_sequence: None,
        stop_detail: None,
        usage,
    }
}

/// The `tool_ir_index` key that records the IR index of the text block opened for `delta.refusal`
const REFUSAL_TEXT_KEY: usize = usize::MAX - 2;

/// Is the open text block the refusal block?
fn open_text_is_refusal(state: &crate::codec::ir::StreamDecodeState) -> bool {
    state.text_block_open
        && state.text_index.is_some()
        && state.tool_ir_index.get(&REFUSAL_TEXT_KEY).copied() == state.text_index
}

/// The IR index of the open (or last) Thinking block: the recorded late index, else the reserved 0.
fn thinking_index(state: &crate::codec::ir::StreamDecodeState) -> usize {
    state
        .tool_ir_index
        .get(&LATE_THINKING_KEY)
        .copied()
        .unwrap_or(0)
}

/// Close the Thinking block if it is open, at the index it was opened with.
fn close_thinking_block(
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.thinking_block_open {
        state.thinking_block_open = false;
        out.push(IrStreamEvent::BlockStop {
            index: thinking_index(state),
        });
    }
}

/// Close the text block if it is open and latch it closed, so later text opens a fresh block.
fn close_text_block(state: &mut crate::codec::ir::StreamDecodeState, out: &mut Vec<IrStreamEvent>) {
    if state.text_block_open {
        state.text_block_open = false;
        state.text_block_closed = true;
        if let Some(ti) = state.text_index {
            out.push(IrStreamEvent::BlockStop { index: ti });
        }
    }
}

/// A tool call of a type the IR does not model (a `custom` call, or a type OpenAI adds later): its
/// `type` is not `function`.
fn unmodeled_tool_call<'a, J: crate::codec::wire::Json<'a>>(tc_val: J) -> bool {
    tc_val
        .member(keys::TYPE)
        .and_then(J::text)
        .is_some_and(|t| t != keys::FUNCTION)
}

#[cfg(test)]
#[path = "tests/reader_native_origin_tests.rs"]
mod native_origin_tests;

/// The caller's request document read where it lies (design `DESIGN-plane-llm.md` 1.3, W0):
/// top-level fields, `messages`, and `tools` are walked directly as spans of `doc` with zero DOM
/// allocation on the common path.
fn read_request_doc(doc: Raw<'_>) -> Result<crate::codec::ir::IrRequest, IrError> {
    use crate::codec::json::legacy;
    use crate::codec::wire::Json;
    if !doc.is_object() {
        return Err(ir_parse_error());
    }
    // One scratch for the exchange's captures and member walks, released when the read ends.
    let mut scratch = crate::codec::wire::Scratch::default();
    let [max_tokens_val, max_completion_tokens_val, response_format_val, stream_val, messages_val, tools_val, functions_val, tool_choice_val, function_call_val, user_val, parallel_tool_calls_val, reasoning_effort_val, logprobs_val, top_logprobs_val] =
        doc.pick([
            keys::MAX_TOKENS,
            MAX_COMPLETION_TOKENS,
            keys::RESPONSE_FORMAT,
            keys::STREAM,
            keys::MESSAGES,
            keys::TOOLS,
            FUNCTIONS,
            keys::TOOL_CHOICE,
            keys::FUNCTION_CALL,
            keys::USER,
            keys::PARALLEL_TOOL_CALLS,
            REASONING_EFFORT,
            keys::LOGPROBS,
            keys::TOP_LOGPROBS,
        ]);

    let mut extra = crate::codec::ir::IrMembers::default();
    let mut system_blocks: Vec<crate::codec::ir::IrBlock> = Vec::new();
    let mut block_origins = IrBlockOrigins::default();

    let mut system_turns_folded: usize = 0;

    let mut system_roles_seen = (false, false);

    let mut system_folds: Vec<crate::codec::ir::IrSystemFold> = Vec::new();

    let selected_cap = output_cap_raw(max_tokens_val, max_completion_tokens_val);
    let max_tokens = selected_cap
        .and_then(|(_, cap)| u32::try_from(cap).ok())
        .filter(|&cap| cap > 0);
    let max_completion_tokens_was_source =
        selected_cap.is_some_and(|(key, _)| key == MAX_COMPLETION_TOKENS);

    let response_format =
        response_format_val.and_then(|v| read_openai_response_format_raw(v, &mut scratch));
    let stream = stream_val.and_then(Raw::as_bool).unwrap_or(false);

    let mut messages: Vec<crate::codec::ir::IrMessage> = Vec::new();

    let mut message_names = serde_json::Map::new();

    let mut message_extras = serde_json::Map::new();

    // Legacy `function_call` turns: how many were read, and the ids still awaiting their
    // `role:"function"` result by function name, latest last.
    let mut legacy_calls = 0usize;
    let mut legacy_open: foldhash::HashMap<std::borrow::Cow<'_, str>, Vec<String>> =
        foldhash::HashMap::default();
    if let Some(messages_val) = messages_val {
        if !messages_val.is_array() {
            return Err(ir_parse_error());
        }

        for msg_val in messages_val.elems() {
            let role_text = msg_val.member(keys::ROLE).and_then(|r| r.text());
            let role_str = role_text.as_deref().unwrap_or("");
            let content_val = msg_val.member(keys::CONTENT);

            if let Some(cv) = content_val {
                if !cv.is_null() && !cv.is_string() && !cv.is_array() {
                    return Err(ir_parse_error());
                }
            }

            let role = match role_str {
                keys::DEVELOPER | keys::SYSTEM => crate::codec::ir::IrRole::System,
                keys::USER => crate::codec::ir::IrRole::User,
                keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,

                keys::TOOL | keys::FUNCTION => crate::codec::ir::IrRole::Tool,
                _ => return Err(ir_parse_error()),
            };

            if role == crate::codec::ir::IrRole::System {
                system_turns_folded += 1;
                if role_str == keys::DEVELOPER {
                    system_roles_seen.1 = true;
                } else {
                    system_roles_seen.0 = true;
                }
                let blocks_before = system_blocks.len();
                if let Some(content) = content_val {
                    if let Some(text) = content.str() {
                        system_blocks.push(crate::codec::ir::IrBlock::text(text.decode()));
                        block_origins
                            .system
                            .push(IrBlockOrigin::at(&REQUEST_CONTENT_SOURCE));
                    } else if content.is_array() {
                        for block_val in content.elems() {
                            if let Some(block) = read_openai_part(block_val)? {
                                system_blocks.push(block);
                                block_origins
                                    .system
                                    .push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                            }
                        }
                    }
                }

                let had_parts =
                    content_val.is_some_and(|c| c.is_array() && c.elems().next().is_some());
                if system_blocks.len() == blocks_before && !had_parts {
                    system_blocks.push(crate::codec::ir::IrBlock::text(String::new()));
                    block_origins
                        .system
                        .push(IrBlockOrigin::at(&MESSAGE_SOURCE));
                }
                crate::codec::ir::IrSystemFold::record(
                    &mut system_folds,
                    messages.len(),
                    if role_str == "developer" {
                        crate::codec::ir::IrSystemRole::Developer
                    } else {
                        crate::codec::ir::IrSystemRole::System
                    },
                    blocks_before,
                    system_blocks.len(),
                );
            } else {
                let mut msg_content = Vec::new();
                let mut msg_origins = Vec::new();

                if role != crate::codec::ir::IrRole::Tool {
                    if let Some(cv) = content_val {
                        if let Some(text) = cv.str() {
                            msg_content.push(crate::codec::ir::IrBlock::text(text.decode()));
                            msg_origins.push(IrBlockOrigin::at(&REQUEST_CONTENT_SOURCE));
                        } else if cv.is_array() {
                            for block_val in cv.elems() {
                                if let Some(block) = read_openai_part(block_val)? {
                                    msg_content.push(block);
                                    msg_origins.push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                                }
                            }
                        }
                    }
                }

                if role == crate::codec::ir::IrRole::Assistant {
                    if let Some(tool_calls) = msg_val.member(keys::TOOL_CALLS) {
                        if tool_calls.is_array() {
                            for tc_val in tool_calls.elems() {
                                if tc_val
                                    .member(keys::TYPE)
                                    .and_then(Raw::str)
                                    .is_some_and(|t| t.is(keys::CUSTOM))
                                {
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::wire("messages[].tool_calls[]"),
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [],
                                        "dropping a replayed custom-tool call on translate: the \
                                             IR carries function tool calls only (no-equivalent)"
                                    );
                                    continue;
                                }

                                let id = tc_val
                                    .member(keys::ID)
                                    .and_then(Raw::str)
                                    .filter(|s| !s.is_empty())
                                    .ok_or_else(ir_parse_error)?
                                    .decode();
                                let Some(func) = tc_val.member(keys::FUNCTION) else {
                                    if unmodeled_tool_call(tc_val) {
                                        continue;
                                    }
                                    return Err(ir_parse_error());
                                };
                                let name = func
                                    .member(keys::NAME)
                                    .and_then(Raw::str)
                                    .map_or_else(String::new, Str::decode);
                                let input =
                                    read_tool_arguments(func.member(keys::ARGUMENTS), &mut scratch);

                                msg_content.push(crate::codec::ir::IrBlock::ToolUse {
                                    id,
                                    name,
                                    input,
                                    cache_control: None,
                                    thought_signature: None,
                                });
                                msg_origins.push(IrBlockOrigin::at(&REQUEST_TOOL_SOURCE));
                            }
                        }
                    }
                }

                if role == crate::codec::ir::IrRole::Assistant
                    && msg_val.member(keys::TOOL_CALLS).is_none_or(|calls| {
                        calls.is_null() || (calls.is_array() && calls.elems().next().is_none())
                    })
                {
                    if let Some(fc) = msg_val
                        .member(keys::FUNCTION_CALL)
                        .filter(|f| f.is_object())
                    {
                        let wire_name = fc
                            .member(keys::NAME)
                            .and_then(|v| v.text())
                            .unwrap_or(std::borrow::Cow::Borrowed(""));
                        let name = wire_name.clone().into_owned();
                        let id = synth_response_tool_call_id(legacy_calls, &wire_name);
                        legacy_calls += 1;
                        legacy_open.entry(wire_name).or_default().push(id.clone());
                        msg_content.push(crate::codec::ir::IrBlock::ToolUse {
                            id,
                            name,
                            input: read_tool_arguments(fc.member(keys::ARGUMENTS), &mut scratch),
                            cache_control: None,
                            thought_signature: None,
                        });
                        msg_origins.push(IrBlockOrigin::at(&REQUEST_FUNCTION_SOURCE));
                    }
                }

                if role == crate::codec::ir::IrRole::Tool {
                    let tool_call_id = if role_str == keys::FUNCTION {
                        let fname_text = msg_val.member(keys::NAME).and_then(|v| v.text());
                        let fname = fname_text.as_deref().unwrap_or("");
                        legacy_open
                            .get_mut(fname)
                            .and_then(Vec::pop)
                            .unwrap_or_else(|| synth_response_tool_call_id(legacy_calls, fname))
                    } else {
                        msg_val
                            .member(keys::TOOL_CALL_ID)
                            .and_then(Raw::str)
                            .map_or_else(String::new, Str::decode)
                    };

                    let tool_content_origin =
                        if content_val.is_some_and(|v| v.is_string() || v.is_array()) {
                            IrBlockOrigin::at(&REQUEST_CONTENT_SOURCE)
                        } else {
                            IrBlockOrigin::default()
                        };
                    let content_text = match content_val {
                        Some(text) if text.is_string() => {
                            text.str().map_or_else(String::new, Str::decode)
                        }
                        Some(parts) if parts.is_array() => {
                            let mut acc = String::new();
                            for part in parts.elems() {
                                if let Ok(Some(crate::codec::ir::IrBlock::Text { text, .. })) =
                                    read_openai_part(part)
                                {
                                    acc.push_str(&text);
                                }
                            }
                            acc
                        }
                        Some(_) | None => String::new(),
                    };

                    msg_content.push(crate::codec::ir::IrBlock::ToolResult {
                        tool_use_id: tool_call_id,
                        content: vec![crate::codec::ir::IrBlock::text(content_text)],
                        is_error: false,
                        cache_control: None,
                    });
                    msg_origins.push(IrBlockOrigin {
                        source: Some(&MESSAGE_SOURCE),
                        children: vec![tool_content_origin],
                    });
                }

                if let Some(refusal) = msg_val
                    .member(keys::REFUSAL)
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty())
                {
                    msg_content.push(crate::codec::ir::IrBlock::Text {
                        text: refusal.decode(),
                        cache_control: None,
                        citations: Vec::new(),
                        refusal: true,
                    });
                    msg_origins.push(IrBlockOrigin::at(&REQUEST_REFUSAL_SOURCE));
                }

                if let Some(name) = msg_val
                    .member(keys::NAME)
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty() && role_str != keys::FUNCTION)
                {
                    message_names.insert(
                        messages.len().to_string(),
                        serde_json::Value::String(name.decode()),
                    );
                }

                if msg_val.is_object() {
                    let mut this_extras = serde_json::Map::new();
                    msg_val.each_member(&mut scratch, |k, v, _| {
                        if !(k.is(keys::ROLE)
                            || k.is(keys::CONTENT)
                            || k.is(keys::NAME)
                            || k.is(keys::TOOL_CALLS)
                            || k.is(keys::TOOL_CALL_ID)
                            || k.is(keys::REFUSAL))
                        {
                            this_extras.insert(k.decode(), legacy::tree(v));
                        }
                        true
                    });

                    if role_str == keys::FUNCTION {
                        this_extras.insert(
                            LEGACY_FUNCTION_ROLE_KEY.to_string(),
                            msg_val
                                .member(keys::NAME)
                                .map_or(serde_json::Value::Null, legacy::tree),
                        );
                    }
                    if !this_extras.is_empty() {
                        message_extras.insert(
                            messages.len().to_string(),
                            serde_json::Value::Object(this_extras),
                        );
                    }
                }
                messages.push(crate::codec::ir::IrMessage {
                    role,
                    content: msg_content,
                });
                block_origins.messages.push(msg_origins);
            }
        }
    }

    let mut tools: Vec<crate::codec::ir::IrTool> = Vec::new();
    let mut custom_tools: Vec<crate::codec::ir::IrHostedTool> = Vec::new();
    if let Some(tools_val) = tools_val {
        if !tools_val.is_array() {
            return Err(ir_parse_error());
        }
        for span in tools_val.elems() {
            if let Some(custom) = super::slots::read_custom_tool(span) {
                custom_tools.push(custom);
                continue;
            }
            tools.push(read_openai_tool_raw(span, &mut scratch)?);
        }
    } else if let Some(functions) = functions_val.filter(|f| f.is_array()) {
        for f in functions.elems() {
            tools.push(read_openai_function_raw(f, &mut scratch));
        }
    }

    crate::codec::carry::keep_unmodelled_doc(super::map::REQUEST, doc, &mut scratch, &mut extra);

    if max_completion_tokens_was_source && max_tokens.is_some() {
        extra.insert(
            MAX_COMPLETION_TOKENS_SENTINEL.to_string(),
            serde_json::Value::Bool(true),
        );
    }

    if !message_names.is_empty() {
        extra.insert(
            MESSAGE_NAMES_SENTINEL.to_string(),
            serde_json::Value::Object(message_names),
        );
    }

    if !message_extras.is_empty() {
        extra.insert(
            MESSAGE_EXTRAS_SENTINEL.to_string(),
            serde_json::Value::Object(message_extras),
        );
    }

    let tool_choice = read_openai_tool_choice_raw(tool_choice_val).or_else(|| {
        let fc = function_call_val?;
        if let Some(s) = fc.text() {
            return match s.as_ref() {
                keys::AUTO => Some(crate::codec::ir::IrToolChoice::Auto),
                keys::NONE_WORD => Some(crate::codec::ir::IrToolChoice::None),
                _ => None,
            };
        }
        if fc.is_object() {
            return fc.member(keys::NAME).and_then(Raw::str).map(|name| {
                crate::codec::ir::IrToolChoice::Tool {
                    name: name.decode(),
                }
            });
        }
        None
    });

    let user = user_val.and_then(Raw::str).map(Str::decode);
    let parallel_tool_calls = parallel_tool_calls_val.and_then(Raw::as_bool);

    let reasoning_effort_raw = reasoning_effort_val.and_then(Json::text);

    let reasoning = reasoning_effort_raw.as_deref().and_then(|raw| match raw {
        keys::NONE_WORD => Some(crate::codec::ir::IrReasoningAsk::Off),
        "xhigh" => Some(crate::codec::ir::IrReasoningAsk::Effort(
            crate::codec::ir::IrReasoningEffort::XHigh,
        )),
        other => crate::codec::ir::IrReasoningEffort::parse(other)
            .map(crate::codec::ir::IrReasoningAsk::Effort),
    });

    if let Some(raw) = reasoning_effort_raw.as_deref() {
        if crate::codec::ir::IrReasoningEffort::parse(raw).is_none() {
            if reasoning.is_none() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::REASONING,
                    &crate::codec::diagnostics::IR_DROP_REASONING,
                    [reasoning_effort = raw,],
                    "reasoning_effort value has no IR word; preserving it verbatim in extra so \
                         a same-protocol OpenAI egress still carries it (a cross-protocol hop \
                         carries no ask)"
                );
            }
            extra.insert(
                REASONING_EFFORT.to_string(),
                serde_json::Value::String(raw.to_string()),
            );
        }
    }

    let logprobs = logprobs_val.and_then(Raw::as_bool);
    let top_logprobs = top_logprobs_val
        .and_then(Raw::as_u64)
        .and_then(|v| u32::try_from(v).ok());

    let mut ir = crate::codec::ir::IrRequest {
        block_origins,
        reasoning,
        logprobs,
        top_logprobs,
        user,
        parallel_tool_calls,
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
        hosted_tools: custom_tools,

        system_role: match system_roles_seen {
            (true, false) => Some(crate::codec::ir::IrSystemRole::System),
            (false, true) => Some(crate::codec::ir::IrSystemRole::Developer),
            _ => None,
        },
        ..Default::default()
    };

    crate::codec::carry::read_fields_doc(super::map::REQUEST, doc, &mut ir);
    if super::slots::read_tool_choice_slots(tool_choice_val, &mut ir, &mut scratch) {
        // The IR's slots do not reproduce the caller's `tool_choice`: a same-dialect hop carries
        // it verbatim in `extra`.
        if let Some(raw) = tool_choice_val {
            ir.extra.insert(
                keys::TOOL_CHOICE.to_string(),
                crate::codec::json::legacy::tree(raw),
            );
        }
    }
    Ok(ir)
}
