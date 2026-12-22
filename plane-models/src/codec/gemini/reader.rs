const INITIAL_THINKING_INDEX: usize = 0;

/// A `functionResponse.response` as the tool result's text, written into `out` (the result block's
/// own text, empty). `response` must be a JSON object, so a
/// plain result rides in an `{"output": <result>}` envelope (the one the Gemini writer puts a text
/// result in); read across to another dialect that envelope is the result itself, so a lone
/// `output` member reads as its value: a string as its text, a number, boolean or array as its
/// JSON. Any other response (several members, an object or null `output`, an `error`) reads as its
/// own JSON text, as before; the writer reads that text back as the same object. An absent
/// response reads as `null`.
fn function_response_text(
    response: Option<crate::codec::wire::Raw<'_>>,
    scratch: &mut crate::codec::wire::Scratch,
    out: &mut String,
) {
    use crate::codec::json::legacy;
    use crate::codec::wire::Raw;
    // The JSON text as the shared tree wrote it (its spelling of numbers), until F4: written into
    // the scratch text buffer, then onto `out`.
    let text = |value: Raw<'_>, scratch: &mut crate::codec::wire::Scratch, out: &mut String| {
        let mut bytes = core::mem::take(&mut scratch.text);
        bytes.clear();
        legacy::write_into(&mut bytes, &legacy::tree(value));
        out.push_str(core::str::from_utf8(&bytes).unwrap_or_default());
        scratch.text = bytes;
    };
    let Some(response) = response else {
        return text(Raw::new(b"null"), scratch, out);
    };
    let mut members = 0usize;
    let mut output = None;
    response.each_member(scratch, |key, value, _| {
        members += 1;
        if key.is(keys::OUTPUT) {
            output = Some(value);
        }
        true
    });
    match output.filter(|_| members == 1) {
        Some(result) if result.is_string() => {
            if let Some(result) = result.str() {
                *out = result.decode();
            }
        }
        Some(result) if !result.is_object() && !result.is_null() => text(result, scratch, out),
        _ => text(response, scratch, out),
    }
}

/// The native call id on a `functionCall` / `functionResponse` object read in place (IR audit
/// GEM-08): its `id` when that is a non-empty string.
fn gemini_wire_call_id(obj: crate::codec::wire::Raw<'_>) -> Option<crate::codec::wire::Str<'_>> {
    obj.member(keys::ID)
        .and_then(crate::codec::wire::Raw::str)
        .filter(|id| !id.is_empty())
}

/// A call's id or name as the call ledger keys it: the request's own text, borrowed unless it spells
/// an escape (then decoded once, as [`Str::decode`] reads it).
fn ledger_text(text: crate::codec::wire::Str<'_>) -> std::borrow::Cow<'_, str> {
    match text.plain() {
        Some(plain) => std::borrow::Cow::Borrowed(plain),
        None => std::borrow::Cow::Owned(text.decode()),
    }
}

use crate::codec::ir::{IrBlockOrigin, IrBlockSource};

static SYSTEM_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "systemInstruction.parts[]",
};
static REQUEST_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "contents[].parts[]",
};
static FUNCTION_RESPONSE_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "contents[].parts[].functionResponse.response",
};
static FUNCTION_RESPONSE_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "contents[].parts[].functionResponse.parts[]",
};
static RESPONSE_PART_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "candidates[].content.parts[]",
};
static GROUNDING_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "candidates[].groundingMetadata.groundingChunks[]",
};
static CITATION_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "candidates[]",
};
static LOGPROBS_SOURCE: IrBlockSource = IrBlockSource {
    dialect: COUNT_LABEL,
    path: "candidates[].logprobsResult",
};

use super::*;
use crate::codec::cold::ir_parse_error;
use crate::codec::keys;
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
        map: super::map::RESPONSE_PATHS,
        code: super::RESPONSE_CODE,
        drops: super::RESPONSE_DROPS,
        defaults: &[],
        reroot: None,
    }),
    stream_keyed_by_event: false,
    request_code_names: super::REQUEST_CODE_NAMES,
};

impl ProtocolReader for GeminiReader {
    /// A candidate's own `finishReason` member (`{"candidates":[{…,"finishReason":…}]}`, depth 3);
    /// the first is the first candidate's, which `read_response` reads.
    fn stop_reason_key(&self) -> Option<crate::codec::usage_tail::StopKey> {
        Some(crate::codec::usage_tail::StopKey {
            key: b"\"finishReason\"",
            depth: 3,
        })
    }

    /// The same `map_gemini_finish_reason` `read_response` maps it through.
    fn stop_reason_of_token(&self, token: &str) -> Option<crate::codec::ir::IrStopReason> {
        Some(map_gemini_finish_reason(token))
    }

    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let v = super::super::usage_tail::isolate_tail_usage_object(tail, b"\"usageMetadata\"")?;

        let mut usage = crate::codec::usage_count::read_usage(COUNT_LABEL, Some(v), USAGE).ok()?;
        usage.detail.usage_identity_note = crate::codec::usage_count::stated_total_note(
            COUNT_LABEL,
            GEMINI_USAGE_IDENTITY,
            v.member(FIELD_TOTAL_TOKEN_COUNT),
            &mut usage,
        );
        Some(usage.to_token_usage())
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // The far-end error body read where it lies, once, on the error path: no tree.
        let error_obj = crate::codec::wire::document(body)
            .ok()
            .and_then(|json| json.member(keys::ERROR_WORD))
            .filter(|error| error.is_object());
        let [code, grpc_status, message, details] = error_obj.map_or([None; 4], |error| {
            error.pick([keys::CODE, keys::STATUS, keys::MESSAGE, FIELD_DETAILS])
        });
        let grpc_status = grpc_status.and_then(Raw::str);

        // TODO(cold): the far end's error code is owned by its RawUpstreamError, read once.
        let provider_code = code
            .and_then(|c| {
                c.as_u64()
                    .map(crate::codec::cold::refusal)
                    .or_else(|| c.str().map(Str::decode))
            })
            .or_else(|| grpc_status.map(Str::decode));

        let structured_type = grpc_status.map(Str::decode);

        // A 400/413 body is searched once, ASCII case folded, to name a context-length refusal.
        let provider_code = {
            let st = status.as_u16();
            if st == 400 || st == 413 {
                let has = |needle: &str| contains_ignore_ascii_case(body, needle);
                if has("input is longer than the maximum number of tokens")
                    || (has(keys::MAXIMUM_TOKENS) && has(keys::REQUESTED))
                    || (has("token count") && (has("exceeds") || has("exceed")) && has("maximum"))
                    || (has("exceeds the maximum") && (has(keys::TOKEN) || has("context")))
                {
                    Some(crate::codec::cold::refusal(
                        crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH,
                    ))
                } else {
                    provider_code
                }
            } else {
                provider_code
            }
        };

        // TODO(cold): a bad-key refusal owns its provider code, written once.
        let (http_status, provider_code) = {
            let has_api_key_invalid_reason = details
                .filter(|details| details.is_array())
                .is_some_and(|details| {
                    details.elems().any(|d| {
                        let [kind, reason] = d.pick(["@type", keys::REASON]);
                        kind.and_then(Raw::str)
                            .is_some_and(|kind| kind.is(GEMINI_ERROR_INFO_TYPE_URL))
                            && reason.and_then(Raw::str).is_some_and(|r| {
                                r.eq_ignore_ascii_case(GEMINI_ERROR_REASON_API_KEY_INVALID)
                            })
                    })
                });

            let api_key_message = message.and_then(Raw::str).is_some_and(|message| {
                message.eq_ignore_ascii_case(GEMINI_BAD_KEY_MESSAGE)
                    || message.eq_ignore_ascii_case("API key expired. Please renew the API key.")
            });

            let status_is_auth_shaped = matches!(
                structured_type.as_deref(),
                Some(GRPC_INVALID_ARGUMENT)
                    | Some(GRPC_PERMISSION_DENIED)
                    | Some(GRPC_UNAUTHENTICATED)
            );
            if has_api_key_invalid_reason || (status_is_auth_shaped && api_key_message) {
                (401u16, Some(crate::codec::cold::refusal(keys::AUTH_WORD)))
            } else {
                (status.as_u16(), provider_code)
            }
        };

        crate::sdk::upstream::RawUpstreamError {
            http_status,
            provider_code,
            structured_type,
            retry_after_secs: None,
        }
    }

    #[cfg(test)]
    fn classify(&self, status: StatusCode, body: &[u8]) -> CanonicalSignal {
        crate::codec::dialect_classify::gemini(status, body)
    }

    fn read_request_body(
        &self,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrRequest, crate::codec::proto_codec::BodyRefused> {
        let doc = crate::codec::wire::document(body)
            .map_err(crate::codec::proto_codec::BodyRefused::Document)?;
        read_request_doc(doc).map_err(crate::codec::proto_codec::BodyRefused::Ir)
    }

    fn read_response_frame_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        frame: crate::codec::proto_codec::StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    ) {
        read_frame_events(frame.raw(), state, out);
    }

    /// Gemini reports no stream usage beside its frames' own reads.
    fn recover_frame_usage(
        &self,
        _frame: crate::codec::proto_codec::StreamFrame<'_>,
    ) -> Option<crate::codec::proto_codec::ReportedStreamUsage> {
        None
    }

    /// Gemini recovers no answer usage beyond its reader's.
    fn recover_response_usage_doc(
        &self,
        _answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        None
    }

    fn read_response_doc(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        read_response_doc(answer.raw())
    }

    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        read_request_doc(doc.raw())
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

    /// IR-18: a streamed `thoughtSignature` on the Gemini wire is Gemini-minted.
    fn stream_signature_origin(
        &self,
        _state: &crate::codec::ir::StreamDecodeState,
    ) -> Option<crate::codec::ir::IrSignatureOrigin> {
        Some(crate::codec::ir::IrSignatureOrigin::Gemini)
    }

    /// Read usage reports and terminal signals. Content-only frames still relay without a decode.
    fn same_proto_reads(&self, _event_type: &str, payload: &[u8]) -> bool {
        use crate::codec::json_splice::{any_member, first_element};
        any_member(payload, |m, v| {
            (m.is(keys::ERROR_WORD) && v.starts_with(b"{"))
                || m.is(FIELD_PROMPT_FEEDBACK)
                || (m.is(FIELD_USAGE_METADATA) && v.starts_with(b"{"))
                || (m.is(FIELD_CANDIDATES)
                    && first_element(v).is_some_and(|candidate| {
                        any_member(candidate, |m, v| {
                            m.is(FIELD_FINISH_REASON) && v.starts_with(b"\"")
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
}

/// Observe billing and native terminal signals without projecting content into translation IR.
pub(crate) fn observe_native_stream_usage<'a, J: crate::codec::wire::Json<'a>>(
    data: J,
    usage: &mut StreamUsage,
) -> Option<IrError> {
    observe_report(data, usage);
    if let Some(error) = stream_error(data, usage) {
        return Some(error);
    }
    if let Some(reason) = data
        .member(FIELD_CANDIDATES)
        .filter(|c| c.kind() == crate::codec::wire::Kind::Array)
        .and_then(|candidates| candidates.elems().next())
        .and_then(|candidate| candidate.member(FIELD_FINISH_REASON))
        .and_then(J::text)
    {
        usage.note_terminal();
        if map_gemini_finish_reason(&reason) == crate::codec::ir::IrStopReason::Error {
            return Some(stream_generation_error(&reason, usage));
        }
    } else if candidates_absent(data) && prompt_block_reason(data).is_some() {
        usage.note_terminal();
    }
    None
}

/// Fold a frame's usage report into the stream's, unless it only repeats what the stream holds:
/// Gemini restates its cumulative report on content frames, and a repeat rebuilds nothing.
fn observe_report<'a, J: crate::codec::wire::Json<'a>>(data: J, usage: &mut StreamUsage) {
    if reports_news(&data, usage) {
        usage.observe(data);
    }
}

/// Whether a frame states a usage member or a timestamp the stream's latest usage may not already
/// hold. Any doubt is news, so a skipped frame is always one whose read would change nothing.
#[inline(never)]
fn reports_news(data: &dyn crate::codec::wire::DynJson<'_>, usage: &StreamUsage) -> bool {
    use crate::codec::wire::Kind;

    let latest = usage.latest();
    let mut news = false;
    data.with_member(FIELD_USAGE_METADATA, &mut |report| {
        news = report.kind() == Kind::Object
            && latest.is_none_or(|latest| !repeats_report(report, usage, latest));
    });
    data.with_member(FIELD_CREATE_TIME, &mut |stamp| {
        news |= stamp.kind() == Kind::String
            && latest
                .and_then(|latest| latest.detail.create_time.as_deref())
                .is_none_or(|held| !stamp.text_is(held));
    });
    news
}

/// Whether every member `report` states is one the stream kept, with the value it kept. The kept
/// raw counters are recovered from the normalized `latest`; one that cannot be recovered exactly
/// (a refusal, a fractional thinking count, a cached slice covering the whole prompt) never counts
/// as repeated.
fn repeats_report(
    report: &dyn crate::codec::wire::DynJson<'_>,
    usage: &StreamUsage,
    latest: &crate::codec::ir::IrUsage,
) -> bool {
    use crate::codec::ir::open_class::{CACHE_READ_CLASS, INPUT_CLASS, OUTPUT_CLASS};
    use crate::codec::ir::StatedTokenTotal;
    use crate::codec::wire::Kind;
    use busbar_plugin_sdk::count::Count;

    let detail = &latest.detail;
    let Some(exact) = &detail.exact_counts else {
        return false;
    };
    let thoughts = detail.reasoning_tokens.map(Count::from);
    if !detail.refused_counts.is_empty()
        || (thoughts.is_none() && usage.retains_array_field(FIELD_THOUGHTS_TOKEN_COUNT))
    {
        return false;
    }
    let cached = exact.get(CACHE_READ_CLASS).copied();
    // The uncached input is floored at zero, so a zero beside a cached slice names no one prompt.
    let prompt = exact
        .get(INPUT_CLASS)
        .filter(|input| !input.is_zero() || cached.is_none_or(Count::is_zero))
        .and_then(|input| input.checked_add(cached.unwrap_or(Count::ZERO)).ok());
    let candidates = exact
        .get(OUTPUT_CLASS)
        .and_then(|output| output.checked_sub(thoughts.unwrap_or(Count::ZERO)).ok());
    let total = match detail.stated_token_total {
        StatedTokenTotal::Known { count, .. } => Some(count),
        StatedTokenTotal::Absent | StatedTokenTotal::Refused => None,
    };
    for (field, held) in [
        (FIELD_CANDIDATES_TOKEN_COUNT, candidates),
        (FIELD_TOTAL_TOKEN_COUNT, total),
        (FIELD_THOUGHTS_TOKEN_COUNT, thoughts),
        (FIELD_PROMPT_TOKEN_COUNT, prompt),
        (FIELD_CACHED_CONTENT_TOKEN_COUNT, cached),
        (
            FIELD_TOOL_USE_PROMPT_TOKEN_COUNT,
            detail.exact_tool_use_prompt_tokens,
        ),
    ] {
        let mut same = true;
        report.with_member(field, &mut |value| {
            same = value.kind() == Kind::Null
                || (held.is_some()
                    && usage.retains_array_field(field)
                    && crate::codec::usage_count::read_count_dyn(value) == held);
        });
        if !same {
            return false;
        }
    }

    let mut same = true;
    report.with_member(FIELD_TRAFFIC_TYPE, &mut |value| {
        same = value.kind() != Kind::String
            || (usage.retains_array_field(FIELD_TRAFFIC_TYPE)
                && detail
                    .traffic_type
                    .as_deref()
                    .is_some_and(|held| value.text_is(held)));
    });
    report.with_member(FIELD_SERVICE_TIER, &mut |value| {
        let word = value
            .text()
            .and_then(|text| crate::codec::carry::word_in(WORDS_SERVED_TIER, &text));
        same &= value.kind() != Kind::String
            || (usage.retains_array_field(FIELD_SERVICE_TIER)
                && word == detail.service_tier.as_deref());
    });
    let sides = detail.by_modality.as_ref();
    for (list, held, first_audio) in [
        (MODALITY_LISTS[0], sides.map(|sides| &sides.input), true),
        (MODALITY_LISTS[1], sides.map(|sides| &sides.output), true),
        (MODALITY_LISTS[2], sides.map(|sides| &sides.cache), false),
    ] {
        report.with_member(list, &mut |entries| {
            same &= entries.kind() != Kind::Array
                || (held.is_some()
                    && usage.retains_array_field(list)
                    && listed_modalities(entries, first_audio).as_ref() == held);
        });
    }
    same
}

/// A modality list's counts as the usage detail holds them: the last entry of each modality, but
/// the first audio entry where `first_audio`. `None` when a recognized entry has no whole count.
fn listed_modalities(
    entries: &dyn crate::codec::wire::DynJson<'_>,
    first_audio: bool,
) -> Option<crate::codec::ir::IrModalityCounts> {
    let mut listed = crate::codec::ir::IrModalityCounts::default();
    let mut whole = true;
    entries.for_each_elem_while(&mut |entry| {
        let mut count = None;
        entry.with_member(FIELD_TOKEN_COUNT, &mut |value| count = value.as_u64());
        entry.with_member(FIELD_MODALITY, &mut |modality| {
            let slot = if modality.text_is("TEXT") {
                &mut listed.text
            } else if modality.text_is("IMAGE") {
                &mut listed.image
            } else if modality.text_is("VIDEO") {
                &mut listed.video
            } else if modality.text_is(GEMINI_AUDIO) {
                if first_audio && listed.audio.is_some() {
                    return;
                }
                &mut listed.audio
            } else {
                return;
            };
            whole &= count.is_some();
            *slot = count;
        });
        whole
    });
    whole.then_some(listed)
}

fn streamed_model_version(data: Raw<'_>) -> Option<Str<'_>> {
    data.member(FIELD_MODEL_VERSION)
        .and_then(Raw::str)
        .filter(|model| !model.is_empty())
}

fn stream_error<'a, J: crate::codec::wire::Json<'a>>(
    data: J,
    usage: &mut StreamUsage,
) -> Option<IrError> {
    let error = data
        .member(keys::ERROR_WORD)
        .filter(|e| e.kind() == crate::codec::wire::Kind::Object)?;
    usage.note_failure(StreamFailure::Provider);
    let status = error.member(keys::STATUS).and_then(J::text);
    let code = error.member(keys::CODE).and_then(J::as_u64);
    let message = error.member(keys::MESSAGE).and_then(J::text);
    let class = gemini_error_status_class(status.as_deref(), code);
    Some(IrError {
        class,
        provider_signal: message.or(status).map(crate::codec::cold::refusal),
        retry_after: None,
    })
}

fn stream_generation_error(reason: &str, usage: &mut StreamUsage) -> IrError {
    usage.note_failure(StreamFailure::Generation);
    IrError {
        class: StatusClass::ServerError,
        provider_signal: Some(crate::codec::cold::refusal(reason)),
        retry_after: None,
    }
}

/// Close every block still open, in order: a thinking block first (a thinking-only stream never
/// opens text, so a terminal path is its only closer), the text block at its claimed index (not a
/// hardcoded 0), then tools in ascending order (via `open_tools`).
fn close_open_blocks(
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.thinking_block_open {
        state.thinking_block_open = false;
        out.push(IrStreamEvent::BlockStop { index: 0 });
    }
    if state.text_block_open {
        state.text_block_open = false;
        let index = state.text_index.take();
        state.gemini_citations.last_closed_text =
            index.map(|index| (index, state.text_block_start));
        out.push(IrStreamEvent::BlockStop {
            index: index.unwrap_or(0),
        });
    }
    for oai_idx in std::mem::take(&mut state.open_tools) {
        out.push(IrStreamEvent::BlockStop { index: oai_idx });
    }
}

/// A `functionCall.args` as the IR's pass-through tool input, captured once where it lies, with the
/// numbers and strings the caller wrote; absent, `{}`.
fn tool_input_of_args(
    args: Option<Raw<'_>>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::json::RawJson {
    use crate::codec::json::RawJson;
    args.map_or_else(RawJson::empty_object, |args| {
        RawJson::capture(args, scratch).unwrap_or_else(RawJson::null)
    })
}

/// The caller's request document read where it lies (design `DESIGN-plane-llm.md` 1.3, W0): the
/// contents are walked as spans of `doc`, so a call's `args` are captured once with the numbers and
/// strings the caller wrote. The members the shared (serde) carry, tool and slot readers still take
/// are handed to them as a tree (`legacy::tree`, a bridge #13 F4 deletes).
fn read_request_doc(doc: Raw<'_>) -> Result<crate::codec::ir::IrRequest, IrError> {
    use crate::codec::json::RawJson;
    if !doc.is_object() {
        return Err(ir_parse_error());
    }
    // One scratch for the exchange's captures and member walks, released when the read ends.
    let mut scratch = crate::codec::wire::Scratch::default();

    // The request is read straight into the IR it returns: its blocks, messages, tools and their
    // origins are pushed where the IR keeps them.
    let mut ir = crate::codec::ir::IrRequest::default();

    let mut tool_call_index: usize = 0;

    let mut call_ledger = GeminiCallLedger::default();

    for part in doc
        .member(FIELD_SYSTEM_INSTRUCTION)
        .and_then(|instruction| instruction.member(FIELD_PARTS))
        .filter(|parts| parts.is_array())
        .into_iter()
        .flat_map(Raw::elems)
    {
        if let Some(text) = part.member(keys::TEXT).and_then(Raw::str) {
            ir.system
                .push(crate::codec::ir::IrBlock::text(text.decode()));
            ir.block_origins
                .system
                .push(IrBlockOrigin::at(&SYSTEM_PART_SOURCE));
        }
    }

    if let Some(contents_val) = doc.member(FIELD_CONTENTS) {
        if !contents_val.is_array() {
            return Err(ir_parse_error());
        }
        for (turn, content_val) in contents_val.elems().enumerate() {
            let role = match content_val.member(keys::ROLE).and_then(Raw::str) {
                None => crate::codec::ir::IrRole::User,
                Some(role) if role.is(keys::USER) || role.is_empty() => {
                    crate::codec::ir::IrRole::User
                }
                Some(role) if role.is(keys::MODEL) => crate::codec::ir::IrRole::Assistant,
                Some(_) => return Err(ir_parse_error()),
            };

            let parts_val = content_val.member(FIELD_PARTS);
            if parts_val.is_some_and(|pv| !pv.is_array()) {
                return Err(ir_parse_error());
            }

            // The turn's blocks and their origins go straight into the turn the IR keeps.
            ir.messages.push(crate::codec::ir::IrMessage {
                role,
                content: Vec::new(),
            });
            ir.block_origins.messages.push(Vec::new());
            let (Some(message), Some(msg_origins)) =
                (ir.messages.last_mut(), ir.block_origins.messages.last_mut())
            else {
                // Both were pushed just above.
                continue;
            };
            let msg_content = &mut message.content;
            for part in parts_val.into_iter().flat_map(Raw::elems) {
                if part.member(FIELD_THOUGHT).and_then(Raw::as_bool) == Some(true) {
                    let text = part
                        .member(keys::TEXT)
                        .and_then(Raw::str)
                        .map(Str::decode)
                        .unwrap_or_default();
                    let signature = part
                        .member(FIELD_THOUGHT_SIGNATURE)
                        .and_then(Raw::str)
                        .map(Str::decode);

                    let (signature, signature_origin) =
                        crate::codec::ir::sig_envelope::read_carried_opt(signature, None);
                    msg_content.push(crate::codec::ir::IrBlock::Thinking {
                        text,
                        signature,
                        redacted: false,
                        cache_control: None,
                        kind: Some(crate::codec::ir::IrThinkingKind::Summary),
                        signature_origin,
                    });
                    msg_origins.push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                } else if let Some(text_val) = part.member(keys::TEXT).and_then(Raw::str) {
                    msg_content.push(crate::codec::ir::IrBlock::text(text_val.decode()));
                    msg_origins.push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                } else if let Some(func_call) = part.member(FIELD_FUNCTION_CALL) {
                    let name_text = func_call.member(keys::NAME).and_then(Raw::str);
                    let name = name_text.map(Str::decode).unwrap_or_default();

                    let args = tool_input_of_args(func_call.member(FIELD_ARGS), &mut scratch);

                    let wire_id = gemini_wire_call_id(func_call);
                    let id = wire_id
                        .map(Str::decode)
                        .unwrap_or_else(|| synth_tool_call_id(tool_call_index, &name, ""));
                    tool_call_index += 1;
                    // The ledger keys the call by the request's own text; only a synthesized id,
                    // which the request does not hold, is the ledger's own copy.
                    let id_key = match wire_id {
                        Some(wire_id) => ledger_text(wire_id),
                        None => std::borrow::Cow::Owned(id.clone()),
                    };
                    call_ledger.record_call(
                        id_key,
                        name_text.map(ledger_text).unwrap_or_default(),
                        turn,
                    );

                    let thought_signature = part
                        .member(FIELD_THOUGHT_SIGNATURE)
                        .and_then(Raw::str)
                        .filter(|s| !s.is_empty())
                        .map(Str::decode);
                    msg_content.push(crate::codec::ir::IrBlock::ToolUse {
                        id,
                        name,
                        input: args,
                        cache_control: None,
                        thought_signature,
                    });
                    msg_origins.push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                } else if let Some(func_resp) = part.member(FIELD_FUNCTION_RESPONSE) {
                    let name = func_resp
                        .member(keys::NAME)
                        .and_then(Raw::str)
                        .map(ledger_text)
                        .unwrap_or_default();
                    let explicit_id = gemini_call_id(func_resp);
                    let response = func_resp.member(keys::RESPONSE);

                    let is_error = response.is_some_and(|o| {
                        o.is_object()
                            && o.member(keys::ERROR_WORD).is_some_and(|e| !e.is_null())
                            && o.member(keys::OUTPUT).is_none()
                    });
                    let response_origin = if response.is_some() {
                        IrBlockOrigin::at(&FUNCTION_RESPONSE_SOURCE)
                    } else {
                        IrBlockOrigin::default()
                    };
                    msg_content.push(crate::codec::ir::IrBlock::ToolResult {
                        tool_use_id: String::new(),
                        content: Vec::new(),
                        is_error,
                        cache_control: None,
                    });
                    msg_origins.push(IrBlockOrigin {
                        source: Some(&REQUEST_PART_SOURCE),
                        children: Vec::new(),
                    });
                    // The call it answers is paired straight into the result's id slot; the
                    // result's text and media go straight into the result block and its origin:
                    // the response's text first, then each media part.
                    if let (
                        Some(crate::codec::ir::IrBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        }),
                        Some(origin),
                    ) = (msg_content.last_mut(), msg_origins.last_mut())
                    {
                        call_ledger.pair_response_into(explicit_id.as_deref(), &name, tool_use_id);
                        content.push(crate::codec::ir::IrBlock::text(String::new()));
                        if let Some(crate::codec::ir::IrBlock::Text { text, .. }) =
                            content.last_mut()
                        {
                            function_response_text(response, &mut scratch, text);
                        }
                        origin.children.push(response_origin);
                        for part in func_resp
                            .member(FIELD_PARTS)
                            .into_iter()
                            .flat_map(Raw::elems)
                        {
                            if let Some(block) = read_gemini_media_part(part) {
                                content.push(block);
                                origin
                                    .children
                                    .push(IrBlockOrigin::at(&FUNCTION_RESPONSE_PART_SOURCE));
                            }
                        }
                    }
                } else if let Some(block) = read_gemini_media_part(part) {
                    msg_content.push(block);
                    msg_origins.push(IrBlockOrigin::at(&REQUEST_PART_SOURCE));
                }
            }
        }
    }

    for tool_val in doc
        .member(keys::TOOLS)
        .filter(|tools| tools.is_array())
        .into_iter()
        .flat_map(Raw::elems)
    {
        for func_decl in tool_val
            .member(FIELD_FUNCTION_DECLARATIONS)
            .filter(|decls| decls.is_array())
            .into_iter()
            .flat_map(Raw::elems)
        {
            let [name, description, json_schema, parameters] = func_decl.pick([
                keys::NAME,
                keys::DESCRIPTION,
                "parametersJsonSchema",
                keys::PARAMETERS,
            ]);
            let input_schema = match (json_schema, parameters) {
                (Some(schema), _) => RawJson::capture(schema, &mut scratch),
                (None, Some(parameters)) => {
                    read_gemini_openapi_schema(parameters, &mut scratch, RawJson::capture)
                }
                (None, None) => None,
            }
            .unwrap_or_else(RawJson::null);
            ir.tools.push(crate::codec::ir::IrTool {
                name: name.and_then(Raw::str).map(Str::decode).unwrap_or_default(),
                description: description.and_then(Raw::str).map(Str::decode),
                input_schema,
                cache_control: None,
                hosted: None,
                strict: None,
            });
        }
        read_gemini_hosted_tools(tool_val, &mut scratch, &mut ir.hosted_tools, &mut ir.tools);
    }

    let gen_config = doc.member(FIELD_GENERATION_CONFIG);
    ir.max_tokens = gen_config
        .and_then(|gc| gc.member(FIELD_MAX_OUTPUT_TOKENS))
        .and_then(Raw::as_i64)
        .filter(|&v| v > 0)
        .and_then(|v| u32::try_from(v).ok());

    ir.response_format = read_gemini_response_format(gen_config, &mut scratch);

    ir.logprobs = gen_config
        .and_then(|gc| gc.member(FIELD_RESPONSE_LOGPROBS))
        .and_then(Raw::as_bool);
    ir.top_logprobs = gen_config
        .and_then(|gc| gc.member(keys::LOGPROBS))
        .and_then(Raw::as_u64)
        .and_then(|v| u32::try_from(v).ok());

    let thinking_config = gen_config.and_then(|gc| gc.member(FIELD_THINKING_CONFIG));
    ir.reasoning = match thinking_config
        .and_then(|tc| tc.member(FIELD_THINKING_BUDGET))
        .filter(|b| !b.is_null())
    {
        Some(budget) => match read_gemini_thinking_budget(budget).ok_or_else(ir_parse_error)? {
            -1 => Some(crate::codec::ir::IrReasoningAsk::Dynamic),

            0 => Some(crate::codec::ir::IrReasoningAsk::Off),
            n => Some(crate::codec::ir::IrReasoningAsk::Budget(n.unsigned_abs())),
        },

        None => thinking_config
            .and_then(|tc| tc.member("thinkingLevel"))
            .and_then(Raw::str)
            .and_then(|level| short_text(level, read_gemini_thinking_level))
            .flatten(),
    };
    ir.stream = doc.member("stream").and_then(Raw::as_bool).unwrap_or(false);

    let tool_config = doc.member(keys::TOOL_CONFIG);
    ir.tool_choice = read_gemini_tool_choice(tool_config);

    read_gemini_allowed_tools(tool_config, &mut ir.allowed_tools);

    ir.extra = read_gemini_unmodelled(doc, &mut scratch);

    ir.metadata = read_gemini_labels(doc.member(FIELD_LABELS), &mut scratch);

    read_gemini_response_modalities(gen_config, &mut ir.output_modalities);
    crate::codec::carry::read_fields_doc(super::map::REQUEST, doc, &mut ir);
    Ok(ir)
}

#[cfg(test)]
#[path = "tests/reader_native_origin_tests.rs"]
mod native_origin_tests;

/// The provider's response document read where it lies (design `DESIGN-plane-llm.md` 1.3, W0): the
/// candidates are walked as spans of `doc`, so a `functionCall`'s `args` are captured once with the
/// numbers and strings the provider wrote. The members the shared (serde) usage, safety, citation
/// and logprob readers still take are handed to them as a tree (`legacy::tree`, a bridge #13 F4
/// deletes).
fn read_response_doc(doc: Raw<'_>) -> Result<crate::codec::ir::IrResponse, IrError> {
    use crate::codec::wire::Json as _;
    if !doc.is_object() {
        return Err(ir_parse_error());
    }
    // One scratch for the exchange's captures and member walks, released when the read ends.
    let mut scratch = crate::codec::wire::Scratch::default();
    let text_of = |value: Option<Raw<'_>>| value.and_then(Raw::str).map(Str::decode);
    let [model_version, model, response_id] =
        doc.pick([FIELD_MODEL_VERSION, keys::MODEL, FIELD_RESPONSE_ID]);
    let model = text_of(model_version.or(model));
    let id = text_of(response_id);

    let candidates_val = doc.member(FIELD_CANDIDATES);

    // Prompt-blocked envelope. The prompt itself can be rejected: a body with a top-level
    // `promptFeedback.blockReason` (SAFETY/BLOCKLIST/PROHIBITED_CONTENT/OTHER), no `candidates` and
    // no `error`. Hard-failing the absent-candidates path below turned this content-policy block into
    // a spurious `ir_parse` ClientError with no surfaced reason. Return an empty-content response
    // with the mapped stop reason, mirroring the streaming prompt-block sequence and the
    // SAFETY-filtered-candidate tolerance below. Usage is surfaced when present.
    let no_candidates = candidates_val.is_none_or(|c| c.elems().next().is_none());
    if no_candidates {
        if let Some(block_reason) = prompt_block_reason(doc) {
            let usage = read_gemini_usage(doc)?;
            let mut response = crate::codec::ir::IrResponse {
                logprobs: Vec::new(),
                role: crate::codec::ir::IrRole::Assistant,
                content: Vec::new(),
                stop_reason: Some(prompt_block_stop_reason(&block_reason)),
                usage,
                model,
                id,
                created: None,
                system_fingerprint: None,
                stop_sequence: None,
                safety: Vec::new(),

                request_echo: None,
                stop_detail: None,
                ..Default::default()
            };
            // The verdicts are read straight into the answer's list.
            super::read_safety_ratings(doc, None, &mut response.safety);
            return Ok(response);
        }
    }

    let candidates_val = candidates_val.ok_or_else(ir_parse_error)?;
    if !candidates_val.is_array() {
        return Err(ir_parse_error());
    }
    let mut candidates = candidates_val.elems();
    let candidate = candidates.next().ok_or_else(ir_parse_error)?;
    let more_candidates = candidates.count();

    if more_candidates > 0 {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("candidates[]"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [candidates = more_candidates + 1,],
            "gemini response carried multiple candidates; only the first is translated cross-protocol (the rest are dropped)"
        );
    }

    // The answer is read straight into the IR it returns: its blocks and their origins are pushed
    // where the IR keeps them.
    let mut response = crate::codec::ir::IrResponse::default();

    if let Some(block) = super::citations::read_grounding_record(candidate) {
        response.content.push(block);
        response
            .block_origins
            .response
            .push(IrBlockOrigin::at(&GROUNDING_SOURCE));
    }

    let mut tool_call_index: usize = 0;

    let tool_id_turn_salt = text_of(response_id).unwrap_or_default();
    if let Some(parts_arr) = candidate
        .at(&[keys::CONTENT, FIELD_PARTS])
        .filter(|p| p.is_array())
    {
        for part in parts_arr.elems() {
            let [thought, text, thought_signature, func_call] = part.pick([
                FIELD_THOUGHT,
                keys::TEXT,
                FIELD_THOUGHT_SIGNATURE,
                FIELD_FUNCTION_CALL,
            ]);
            if thought.and_then(|t| t.as_bool()) == Some(true) {
                let text = text_of(text).unwrap_or_default();

                let (signature, signature_origin) =
                    crate::codec::ir::sig_envelope::read_carried_opt(
                        text_of(thought_signature),
                        Some(crate::codec::ir::IrSignatureOrigin::Gemini),
                    );
                response.content.push(crate::codec::ir::IrBlock::Thinking {
                    text,
                    signature,
                    redacted: false,
                    cache_control: None,
                    kind: Some(crate::codec::ir::IrThinkingKind::Summary),
                    signature_origin,
                });
                response
                    .block_origins
                    .response
                    .push(IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
            } else if let Some(text) = text_of(text) {
                if !text.is_empty() {
                    response.content.push(crate::codec::ir::IrBlock::text(text));
                    response
                        .block_origins
                        .response
                        .push(IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
                }
            }

            if let Some(func_call) = func_call {
                let [name, args, call_id] = func_call.pick([keys::NAME, FIELD_ARGS, keys::ID]);
                let name_val = text_of(name).unwrap_or_default();

                // The call's `args` captured once with the numbers and strings the provider wrote.
                let args = match args {
                    Some(args) => crate::codec::json::RawJson::capture(args, &mut scratch)
                        .unwrap_or_else(crate::codec::json::RawJson::null),
                    None => crate::codec::json::RawJson::empty_object(),
                };

                let id = text_of(call_id)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        synth_tool_call_id(tool_call_index, &name_val, &tool_id_turn_salt)
                    });
                tool_call_index += 1;

                response.content.push(crate::codec::ir::IrBlock::ToolUse {
                    id,
                    name: name_val,
                    input: args,
                    cache_control: None,
                    thought_signature: text_of(thought_signature).filter(|s| !s.is_empty()),
                });
                response
                    .block_origins
                    .response
                    .push(IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
            }

            if let Some(block) = read_gemini_media_part(part) {
                response.content.push(block);
                response
                    .block_origins
                    .response
                    .push(IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
            }
        }
    }

    attach_gemini_citations_to_text_blocks(candidate, &mut response.content, &mut scratch);

    let stop_reason = candidate
        .member(FIELD_FINISH_REASON)
        .and_then(|r| r.text())
        .map(|r| map_gemini_finish_reason(&r));

    let stop_reason = match stop_reason {
        Some(crate::codec::ir::IrStopReason::EndTurn)
            if response
                .content
                .iter()
                .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. })) =>
        {
            Some(crate::codec::ir::IrStopReason::ToolUse)
        }
        other => other,
    };

    let usage = read_gemini_usage(doc)?;

    // The logprobs and verdicts are read straight into the answer's lists.
    response.logprobs.clear();
    read_gemini_logprobs(
        candidate.member(FIELD_LOGPROBS_RESULT),
        &mut response.logprobs,
    );

    response.role = crate::codec::ir::IrRole::Assistant;
    response.stop_reason = stop_reason;
    response.usage = usage;
    response.model = model;
    response.id = id;
    response.created = read_gemini_create_time(doc)
        .as_deref()
        .and_then(gemini_rfc3339_to_epoch);
    response.system_fingerprint = None;
    response.stop_sequence = None;
    response.safety.clear();
    super::read_safety_ratings(doc, Some(candidate), &mut response.safety);
    response.request_echo = None;
    response.stop_detail = None;
    Ok(response)
}

/// Whether `needle` (lower-case ASCII) occurs in `body`, ASCII letters compared without case.
fn contains_ignore_ascii_case(body: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    !needle.is_empty()
        && body
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// A frame whose read was refused: that refusal alone, in the frame's own event buffer (the events
/// read before it are discarded).
fn only_error(out: &mut Vec<IrStreamEvent>, error: IrError) {
    out.clear();
    out.push(IrStreamEvent::Error(error));
}

/// One far-end stream frame, read where it lies, to its IR stream events.
fn read_frame_events(
    data: Raw<'_>,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    use crate::codec::wire::Json as _;

    if !data.is_object() {
        return;
    }

    observe_report(data, &mut state.gemini_usage);

    if let Some(error) = stream_error(data, &mut state.gemini_usage) {
        out.push(IrStreamEvent::Error(error));
        return;
    }

    let candidates_absent = candidates_absent(data);
    let block_reason = candidates_absent
        .then(|| prompt_block_reason(data))
        .flatten();
    if candidates_absent && block_reason.is_none() && data.member(FIELD_USAGE_METADATA).is_some() {
        if !state.started {
            if let Some(model) = streamed_model_version(data) {
                state.gemini_pending_model = Some(model.decode());
            }
        }
        return;
    }

    if !state.started {
        state.started = true;
        let id = data
            .member(FIELD_RESPONSE_ID)
            .and_then(Raw::str)
            .map(Str::decode);
        let pending_model = state.gemini_pending_model.take();
        let model = streamed_model_version(data)
            .map(Str::decode)
            .or(pending_model)
            .or_else(|| data.member(keys::MODEL).and_then(Raw::str).map(Str::decode));
        out.push(IrStreamEvent::MessageStart {
            role: crate::codec::ir::IrRole::Assistant,
            usage: None,
            id,
            created: None,
            model,
        });
    }

    if let Some(block_reason) = block_reason {
        close_open_blocks(state, out);
        out.push(IrStreamEvent::MessageDelta {
            stop_reason: Some(prompt_block_stop_reason(&block_reason)),
            stop_sequence: None,
            usage: state.gemini_usage.terminal_usage(),
            stop_detail: None,
        });
        out.push(IrStreamEvent::MessageStop);
        return;
    }

    let candidates = data
        .member(FIELD_CANDIDATES)
        .filter(|candidates| candidates.is_array());

    if let Some(cands) = candidates {
        if cands.elems().nth(1).is_some() && !state.multi_candidate_warned {
            state.multi_candidate_warned = true;
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("candidates[]"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [candidates = cands.elems().count(),],
                "gemini stream chunk carried multiple candidates; only candidates[0] survives IR translation — a cross-protocol hop drops the rest (a same-protocol relay preserves all)"
            );
        }
    }

    let Some(candidate) = candidates.and_then(|cands| cands.elems().next()) else {
        return;
    };
    if let Some(content) = candidate.member(keys::CONTENT) {
        let role_ok = content
            .member(keys::ROLE)
            .and_then(Raw::str)
            .is_none_or(|role| role.is(keys::MODEL) || role.is_empty());

        if role_ok {
            for (part_index, part) in content
                .member(FIELD_PARTS)
                .filter(|parts| parts.is_array())
                .into_iter()
                .flat_map(Raw::elems)
                .enumerate()
            {
                if let Err(error) = read_frame_part(part_index, part, data, state, out) {
                    return only_error(out, error);
                }
            }
        }
    }

    let mut scratch = crate::codec::wire::Scratch::default();
    let mut cloned_bytes = 0;
    // The frame's citations are read into the stream's reused list, then projected out of it.
    let mut all_citations = std::mem::take(&mut state.gemini_citations.frame_citations);
    all_citations.clear();
    if read_gemini_streamed_citations_into(
        candidate,
        &state.streamed_text,
        &state.streamed_char_marks,
        &mut state.gemini_citations,
        &mut cloned_bytes,
        &mut scratch,
        &mut all_citations,
    ) {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("candidates[].groundingMetadata"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "grounding metadata exceeded the existing citation retention bound; \
             unretainable citations are omitted without changing text or usage"
        );
    }
    let mut by_block: std::collections::BTreeMap<usize, Vec<crate::codec::ir::IrCitation>> =
        std::collections::BTreeMap::new();
    let fallback = state
        .text_index
        .map(|i| (i, state.text_block_start))
        .or(state.gemini_citations.last_closed_text)
        .unwrap_or((usize::MAX, state.text_block_start));
    project_citations(
        all_citations.drain(..),
        &state.gemini_citations.blocks,
        |_| fallback,
        &GeminiCharIndex::from_marks(&state.streamed_text, &state.streamed_char_marks),
        &mut cloned_bytes,
        |target, c| by_block.entry(target).or_default().push(c),
    );
    state.gemini_citations.frame_citations = all_citations;
    for (target, citations) in by_block {
        if target != usize::MAX && state.text_index != Some(target) {
            out.push(IrStreamEvent::BlockDelta {
                index: target,
                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
            });
            continue;
        }
        if !citations.is_empty() && state.text_block_closed && !state.text_block_open {
            if let Some(ti) = state.text_index {
                out.push(IrStreamEvent::BlockDelta {
                    index: ti,
                    delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
                });
            }
        } else if !citations.is_empty() {
            let ti = match state.text_index {
                Some(index) => index,
                None => match state.claim_ir_index() {
                    Ok(index) => index,
                    Err(error) => return only_error(out, error),
                },
            };
            if !state.text_block_open {
                if state.thinking_block_open {
                    state.thinking_block_open = false;
                    out.push(IrStreamEvent::BlockStop { index: 0 });
                }
                state.text_block_open = true;
                state.text_index = Some(ti);
                state
                    .block_origins
                    .insert(ti, IrBlockOrigin::at(&CITATION_SOURCE));
                out.push(IrStreamEvent::BlockStart {
                    index: ti,
                    block: crate::codec::ir::IrBlockMeta::Text,
                    refusal: false,
                });
            }
            out.push(IrStreamEvent::BlockDelta {
                index: ti,
                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
            });
        }
    }

    // The frame's logprobs are read into the stream's reused list; a non-empty read is handed to
    // its delta as it stands.
    state.gemini_frame_logprobs.clear();
    read_gemini_logprobs(
        candidate.member(FIELD_LOGPROBS_RESULT),
        &mut state.gemini_frame_logprobs,
    );
    if !state.gemini_frame_logprobs.is_empty() {
        let ti = match state.text_index {
            Some(ti) if !state.text_block_closed => ti,
            _ => match state.claim_ir_index() {
                Ok(index) => index,
                Err(error) => return only_error(out, error),
            },
        };
        if !state.text_block_open {
            state.text_block_closed = false;

            if state.thinking_block_open {
                state.thinking_block_open = false;
                out.push(IrStreamEvent::BlockStop { index: 0 });
            }
            state.text_block_open = true;
            state.text_index = Some(ti);
            state
                .block_origins
                .insert(ti, IrBlockOrigin::at(&LOGPROBS_SOURCE));
            out.push(IrStreamEvent::BlockStart {
                index: ti,
                block: crate::codec::ir::IrBlockMeta::Text,
                refusal: false,
            });
        }
        out.push(IrStreamEvent::BlockDelta {
            index: ti,
            delta: crate::codec::ir::IrDelta::LogprobsDelta(std::mem::take(
                &mut state.gemini_frame_logprobs,
            )),
        });
    }

    if let Some(finish_reason_val) = candidate.member(FIELD_FINISH_REASON).and_then(|r| r.text()) {
        let mut stop_reason = map_gemini_finish_reason(&finish_reason_val);

        if stop_reason == crate::codec::ir::IrStopReason::EndTurn && !state.open_tools.is_empty() {
            stop_reason = crate::codec::ir::IrStopReason::ToolUse;
        }

        close_open_blocks(state, out);

        let usage = state.gemini_usage.terminal_usage();

        if stop_reason == crate::codec::ir::IrStopReason::Error {
            out.push(IrStreamEvent::Error(stream_generation_error(
                &finish_reason_val,
                &mut state.gemini_usage,
            )));
        }

        out.push(IrStreamEvent::MessageDelta {
            stop_reason: Some(stop_reason),

            stop_sequence: None,
            usage,
            stop_detail: None,
        });
        out.push(IrStreamEvent::MessageStop);
    }
}

/// One part of a frame's first candidate to its IR stream events. `Err`: the stream's block
/// index space is exhausted (the frame is then that refusal alone).
fn read_frame_part(
    part_index: usize,
    part: Raw<'_>,
    data: Raw<'_>,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) -> Result<(), IrError> {
    if part.member(FIELD_THOUGHT).and_then(Raw::as_bool) == Some(true) {
        let text = part.member(keys::TEXT).and_then(Raw::str);
        let signature = part.member(FIELD_THOUGHT_SIGNATURE).and_then(Raw::str);
        let text_present = text.is_some_and(|t| !t.is_empty());
        if (text_present || signature.is_some_and(|s| !s.is_empty()))
            && !state.text_block_open
            && state.open_tools.is_empty()
            && state.next_ir_index == 0
        {
            state.reasoning_seen = true;
            if !state.thinking_block_open {
                state.thinking_block_open = true;
                state.block_origins.insert(
                    INITIAL_THINKING_INDEX,
                    IrBlockOrigin::at(&RESPONSE_PART_SOURCE),
                );
                out.push(IrStreamEvent::BlockStart {
                    index: INITIAL_THINKING_INDEX,
                    block: crate::codec::ir::IrBlockMeta::Thinking {
                        kind: Some(crate::codec::ir::IrThinkingKind::Summary),
                    },
                    refusal: false,
                });
            }
            if let Some(text) = text.filter(|_| text_present) {
                out.push(IrStreamEvent::BlockDelta {
                    index: 0,
                    delta: crate::codec::ir::IrDelta::ThinkingDelta(text.decode()),
                });
            }
            if let Some(sig) = signature {
                out.push(IrStreamEvent::BlockDelta {
                    index: 0,
                    delta: crate::codec::ir::IrDelta::SignatureDelta(sig.decode()),
                });
            }
        }
        return Ok(());
    }

    if let Some(text) = part
        .member(keys::TEXT)
        .and_then(Raw::str)
        .filter(|text| !text.is_empty())
    {
        let text = text.decode();
        let ti = match state.text_index {
            Some(ti) if !state.text_block_closed => ti,
            _ => {
                state.text_block_start = state.streamed_chars;
                state.claim_ir_index()?
            }
        };
        state.text_block_closed = false;
        if state.thinking_block_open {
            state.thinking_block_open = false;
            out.push(IrStreamEvent::BlockStop { index: 0 });
        }
        if !state.text_block_open {
            state.text_block_open = true;
            state.text_index = Some(ti);
            state
                .block_origins
                .insert(ti, IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
            out.push(IrStreamEvent::BlockStart {
                index: ti,
                block: crate::codec::ir::IrBlockMeta::Text,
                refusal: false,
            });
        }

        if state
            .gemini_citations
            .retain_text_fragment(state.streamed_text.len(), text.len())
        {
            let answer_start = state.streamed_text.len();
            let char_start = state.streamed_chars;
            extend_char_marks(
                &mut state.streamed_char_marks,
                &mut state.streamed_chars,
                state.streamed_text.len(),
                &text,
            );
            state.streamed_text.push_str(&text);
            state.gemini_citations.record_part(
                part_index,
                (answer_start, char_start),
                (ti, state.text_block_start),
                (text.len(), state.streamed_chars - char_start),
            );
        }
        out.push(IrStreamEvent::BlockDelta {
            index: ti,
            delta: crate::codec::ir::IrDelta::TextDelta(text),
        });
    }

    if let Some(func_call) = part.member(FIELD_FUNCTION_CALL) {
        let name_val = func_call
            .member(keys::NAME)
            .and_then(Raw::str)
            .map(Str::decode)
            .unwrap_or_default();

        if !name_val.is_empty()
            && state.open_tools.len() >= MAX_GEMINI_TOOL_FRAMES
            && !state.tool_frame_cap_warned
        {
            state.tool_frame_cap_warned = true;
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("candidates[].content.parts[].functionCall"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [cap = MAX_GEMINI_TOOL_FRAMES,],
                "gemini stream exceeded MAX_GEMINI_TOOL_FRAMES concurrent tool-call frames; new functionCall parts are being dropped for the rest of this stream"
            );
        }

        if !name_val.is_empty() && state.open_tools.len() < MAX_GEMINI_TOOL_FRAMES {
            let tool_call_index = state.open_tools.len();
            let ir_idx = state.claim_ir_index()?;
            state.open_tools.insert(ir_idx);

            if state.thinking_block_open {
                state.thinking_block_open = false;
                out.push(IrStreamEvent::BlockStop { index: 0 });
            }

            if state.text_block_open {
                state.text_block_open = false;
                state.text_block_closed = true;
                let ti = state.text_index.unwrap_or(0);
                out.push(IrStreamEvent::BlockStop { index: ti });
            }

            // The call's `args` as canonical text, the numbers and strings the provider wrote;
            // absent, `{}`.
            let mut scratch = crate::codec::wire::Scratch::default();
            let args = match func_call.member(FIELD_ARGS) {
                Some(args) => crate::codec::json::RawJson::capture(args, &mut scratch)
                    .unwrap_or_else(crate::codec::json::RawJson::null),
                None => crate::codec::json::RawJson::empty_object(),
            };

            let id = gemini_wire_call_id(func_call)
                .map(Str::decode)
                .unwrap_or_else(|| {
                    let salt = data
                        .member(FIELD_RESPONSE_ID)
                        .and_then(Raw::str)
                        .map(Str::decode)
                        .unwrap_or_default();
                    synth_tool_call_id(tool_call_index, &name_val, &salt)
                });
            state
                .block_origins
                .insert(ir_idx, IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
            out.push(IrStreamEvent::BlockStart {
                index: ir_idx,
                block: crate::codec::ir::IrBlockMeta::ToolUse { id, name: name_val },
                refusal: false,
            });

            if state.carries_tool_signatures {
                if let Some(sig) = part.member(FIELD_THOUGHT_SIGNATURE).and_then(Raw::str) {
                    out.push(IrStreamEvent::BlockDelta {
                        index: ir_idx,
                        delta: crate::codec::ir::IrDelta::SignatureDelta(sig.decode()),
                    });
                }
            }
            // The captured text is handed to the delta as it is (no copy).
            out.push(IrStreamEvent::BlockDelta {
                index: ir_idx,
                delta: crate::codec::ir::IrDelta::InputJsonDelta(args.into_text()),
            });
        }
    }

    if let Some(block) = read_gemini_media_part(part) {
        if state.thinking_block_open {
            state.thinking_block_open = false;
            out.push(IrStreamEvent::BlockStop { index: 0 });
        }
        if state.text_block_open {
            state.text_block_open = false;
            state.text_block_closed = true;
            out.push(IrStreamEvent::BlockStop {
                index: state.text_index.unwrap_or(0),
            });
        }
        let index = state.claim_ir_index()?;
        state
            .block_origins
            .insert(index, IrBlockOrigin::at(&RESPONSE_PART_SOURCE));
        out.push(IrStreamEvent::BlockStart {
            index,
            block: crate::codec::ir::IrBlockMeta::Image,
            refusal: false,
        });
        out.push(IrStreamEvent::BlockDelta {
            index,
            delta: crate::codec::ir::IrDelta::MediaDelta(Box::new(block)),
        });
        out.push(IrStreamEvent::BlockStop { index });
    }
    Ok(())
}

/// The caller's members no row of the request map models (and its `model`), kept verbatim as the
/// IR's pass-through members: one canonical object, in name order, the last of a repeated name.
fn read_gemini_unmodelled(
    doc: Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::ir::IrMembers {
    let mut name = String::new();
    let kept = crate::codec::json::RawJson::written(|out| {
        let mut members = crate::codec::wire::Obj::open(out);
        doc.each_member(scratch, |key, value, scratch| {
            if key.is(FIELD_CONTENTS) {
                return true;
            }
            name.clear();
            key.decode_into(&mut name);
            if name == keys::MODEL || !crate::codec::carry::models(super::map::REQUEST, &name) {
                if let Some(slot) = members.key(&name) {
                    let at = slot.len();
                    if !crate::codec::wire::respell(value, slot, scratch) {
                        slot.truncate(at);
                        crate::codec::wire::put_null(slot);
                    }
                }
            }
            true
        });
        members.close();
    });
    crate::codec::ir::IrMembers::from_raw(kept)
}
