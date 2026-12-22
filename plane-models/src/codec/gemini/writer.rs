use super::*;
use crate::codec::keys;

#[cfg(test)]
#[path = "tests/remaining_gemini_tests.rs"]
mod remaining_gemini_tests;

fn tool_overflow_error() -> crate::codec::protocol::IrError {
    stream_tool_error("tool arguments exceed the translation limit")
}

/// A streamed tool call refused on the error path: `IrError` owns its refusal text.
fn stream_tool_error(signal: &'static str) -> crate::codec::protocol::IrError {
    // IrError owns its provider signal; written only when a stream is refused.
    crate::codec::protocol::IrError {
        class: StatusClass::ServerError,
        provider_signal: Some(crate::codec::cold::refusal(signal)),
        retry_after: None,
    }
}

impl ProtocolWriter for GeminiWriter {
    /// Latch the stream's translation cap, the one its plane's settings carry.
    fn set_translate_cap(&self, cap: usize) {
        self.stream.lock().translate_cap = cap;
    }

    /// No image-fidelity slot: an image's `detail` is dropped, with the seam's warn.
    fn carries_image_detail(&self) -> bool {
        false
    }

    /// The controls Gemini has no form for, derived from the mapping file; `write_request` drops
    /// each with a warn and the seam audits it from here.
    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        _caps: &crate::codec::egress_prep::LaneCaps,
        out: &mut Vec<&'static str>,
    ) {
        out.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name),
        );
    }

    fn upstream_path(&self) -> &str {
        GEMINI_PATH_BASE
    }

    /// Gemini's URL embeds the model AND the stream mode. Streaming requests go to
    /// `:streamGenerateContent?alt=sse` (the gemini reader already decodes those SSE chunks);
    /// non-streaming to `:generateContent`.
    fn write_upstream_path(&self, model: &str, stream: bool, out: &mut String) {
        out.push_str(GEMINI_PATH_BASE);
        out.push('/');
        crate::codec::framework::push_model_path(out, model);
        if stream {
            let (key, value) = super::STREAM_QUERY;
            out.push_str(":streamGenerateContent?");
            out.push_str(key);
            out.push('=');
            out.push_str(value);
        } else {
            out.push_str(":generateContent");
        }
    }

    /// Gemini carries turns in `contents` as `{role, parts: [{text}]}`, and spells the assistant
    /// role `model`.
    fn rewrite_ingress_body_into(
        &self,
        body: crate::codec::proto_codec::Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> crate::codec::proto_codec::RewriteOutcome {
        use crate::codec::proto_codec::RewriteOutcome;
        use crate::codec::wire::Json as _;
        // Hook tool records need conversion and grouping into Gemini's native tool objects.
        if tools.is_some_and(|t| t.is_array() && t.elems().next().is_some())
            || !body
                .raw()
                .member(FIELD_CONTENTS)
                .is_some_and(|contents| contents.is_array())
        {
            return RewriteOutcome::Refused;
        }
        let messages = messages.filter(|m| m.is_array());
        // Every turn names its role and its text, or the reply is not one Gemini can carry.
        let readable = messages.into_iter().flat_map(|m| m.elems()).all(|m| {
            m.member(keys::ROLE).is_some_and(|r| r.is_string())
                && m.member(keys::CONTENT).is_some_and(|c| c.is_string())
        });
        if !readable {
            return RewriteOutcome::Refused;
        }
        crate::codec::proto_codec::rewrite_member_into(body, FIELD_CONTENTS, out, |contents| {
            let mut turns = crate::codec::wire::Arr::open(contents);
            for m in messages.into_iter().flat_map(|m| m.elems()) {
                let role = m
                    .member(keys::ROLE)
                    .and_then(|r| r.text())
                    .unwrap_or_default();
                let text = m
                    .member(keys::CONTENT)
                    .and_then(|c| c.text())
                    .unwrap_or_default();
                let g_role = if role == "assistant" || role == keys::MODEL {
                    keys::MODEL
                } else {
                    keys::USER
                };
                // Members in key order: `parts`, then `role`.
                let mut turn = turns.obj();
                if let Some(mut parts) = turn.arr(FIELD_PARTS) {
                    let mut part = parts.obj();
                    part.str(keys::TEXT, &text);
                    part.close();
                    parts.close();
                }
                turn.str(keys::ROLE, g_role);
                turn.close();
            }
            turns.close();
        })
    }

    #[cfg(test)]
    fn write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> serde_json::Value {
        self.try_write_request_for_lane(host, req, model, caps)
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        _caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<serde_json::Value, crate::codec::protocol::IrError> {
        let mut bytes = Vec::new();
        write_gemini_request(req, model, None, &mut bytes);
        // The dialect trait still hands the exchange a tree (#13 F4 flips it to these bytes).
        crate::codec::json::legacy::parse(&bytes).map_err(|_| request_encoding_error())
    }

    /// The production write as bytes: the request written once into `out`, members in key order,
    /// with the router's shaping for `lane` in place.
    fn write_request_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &crate::codec::proto_codec::EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        let start = out.len();
        write_gemini_request(req, lane.model, Some(lane), out);
        // A body nesting past the plane's bound cannot be carried (the tree read refused it).
        if busbar_plugin_sdk::json::exceeds_max_depth(
            out.get(start..).unwrap_or_default(),
            crate::codec::json::MAX_JSON_DEPTH,
        ) {
            return Err(crate::codec::proto_codec::WriteRefusal::Ir(
                request_encoding_error(),
            ));
        }
        Ok(())
    }

    /// Native Gemini error envelope: `{"error":{"code":<int>,"message":<msg>,"status":<UPPER_SNAKE>}}`.
    #[cfg(test)]
    fn write_error(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        let mut out = Vec::new();
        self.write_error_into(host, status, kind, message, &mut out);
        crate::codec::json::legacy::parse(&out).unwrap_or_default()
    }

    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        write_gemini_error(status, kind, message, out);
    }

    fn encoding_failure_into(&self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        self.write_error_into(
            host,
            500,
            "server_error",
            "identifier entropy unavailable",
            out,
        );
    }

    fn write_response_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        _metrics: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        let start = out.len();
        write_response_json(host, resp, out);
        // An answer nesting past the contract's bound does not cross.
        if busbar_plugin_sdk::json::exceeds_max_depth(
            out.get(start..).unwrap_or_default(),
            busbar_plugin_sdk::json::MAX_JSON_DEPTH,
        ) {
            return Err(crate::codec::proto_codec::WriteRefusal::Unencodable);
        }
        Ok(())
    }

    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        event: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, crate::codec::protocol::IrError> {
        let mut frames = crate::codec::proto_codec::Frames::default();
        self.write_event_frames(host, event, &mut frames, true)?;
        let mut events = Vec::with_capacity(frames.len());
        for (_, data) in frames.iter() {
            events.push((
                String::new(),
                crate::codec::json::legacy::parse(data).unwrap_or_default(),
            ));
        }
        Ok(events)
    }

    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut crate::codec::proto_codec::Frames,
    ) -> Result<(), IrError> {
        self.write_event_frames(host, ev, out, true)
    }

    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        let mut frames = crate::codec::proto_codec::Frames::default();
        // Refusals become the native error frame on this path, so nothing propagates.
        let _ = self.write_event_frames(host, ev, &mut frames, false);
        let (_, data) = frames.iter().next()?;
        Some((
            String::new(),
            crate::codec::json::legacy::parse(data).unwrap_or_default(),
        ))
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        let mut out = Vec::new();
        write_response_json(host, resp, &mut out);
        crate::codec::json::legacy::parse(&out).unwrap_or_default()
    }

    #[cfg(test)]
    fn try_write_response_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Option<busbar_plugin_sdk::json::Value>, crate::codec::protocol::IrError> {
        let mut out = Vec::new();
        write_response_json(host, resp, &mut out);
        Ok(crate::codec::json::parse(&out).ok())
    }

    fn make_array_stream_framer(
        &self,
    ) -> Option<Box<dyn crate::codec::protocol::ArrayStreamFramer>> {
        Some(Box::new(GeminiJsonArrayFramer::new()))
    }

    /// IR-18: a `thoughtSignature` is read back as Gemini-minted.
    fn reads_signature_origin_as_own(&self, origin: crate::codec::ir::IrSignatureOrigin) -> bool {
        origin == crate::codec::ir::IrSignatureOrigin::Gemini
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }
}

/// Write the response envelope once in canonical key order: the citation sources, then the parts,
/// each written where it lies in the candidate (grounding borrows the final IR results directly).
/// The contract caller parses this final buffer instead of serializing an intermediate response
/// tree through `legacy::to_contract`.
fn write_response_json(
    host: &dyn crate::codec::cells::CodecHost,
    resp: &crate::codec::ir::IrResponse,
    out: &mut Vec<u8>,
) {
    use crate::codec::wire::Obj;

    let finish_reason = resp
        .stop_reason
        .map(write_gemini_stop_reason)
        .unwrap_or(GEMINI_FINISH_STOP);

    let mut root = Obj::open(out);
    if let Some(mut candidates) = root.arr(FIELD_CANDIDATES) {
        let mut candidate = candidates.obj();
        // `citationMetadata` only when some citation is written.
        let before_citations = candidate.mark();
        let mut any_citation = false;
        if let Some(mut metadata) = candidate.obj(FIELD_CITATION_METADATA) {
            if let Some(mut sources) = metadata.arr(FIELD_CITATION_SOURCES) {
                write_response_citations(resp, &mut sources);
                any_citation = !sources.is_empty();
                sources.close();
            }
            metadata.close();
        }
        if !any_citation {
            candidate.undo(before_citations);
        }
        if let Some(mut content) = candidate.obj(keys::CONTENT) {
            if let Some(mut parts) = content.arr(FIELD_PARTS) {
                write_response_parts(resp, &mut parts);
                parts.close();
            }
            content.str(keys::ROLE, keys::MODEL);
            content.close();
        }
        candidate.str(FIELD_FINISH_REASON, finish_reason);
        super::citations::write_grounding_chunks(&mut candidate, &resp.content);
        if !resp.logprobs.is_empty() {
            if let Some(out) = candidate.key(FIELD_LOGPROBS_RESULT) {
                write_gemini_logprobs_result(&resp.logprobs, out);
            }
        }
        if !resp.safety.is_empty() {
            if let Some(out) = candidate.key(super::FIELD_SAFETY_RATINGS) {
                super::write_safety_ratings(&resp.safety, out);
            }
        }
        candidate.close();
        candidates.close();
    }
    if let Some(create_time) = &resp.usage.detail.create_time {
        root.str(FIELD_CREATE_TIME, create_time);
    }
    if let Some(model) = &resp.model {
        root.str(FIELD_MODEL_VERSION, model);
    }
    match (&resp.id, resp.created) {
        (Some(id), _) => root.str(FIELD_RESPONSE_ID, id),
        (None, Some(_)) => {
            if let Some(id) = synth_response_id(host) {
                root.str(FIELD_RESPONSE_ID, &id);
            }
        }
        (None, None) => {}
    }
    if let Some(out) = root.key(FIELD_USAGE_METADATA) {
        write_gemini_usage_metadata(
            &resp.usage,
            resp.created.is_some() || resp.model.is_some(),
            out,
        );
    }
    root.close();
}

/// The answer's citations as `citationSources[]`: each text block's citation spans converted from
/// block-relative characters to candidate-wide bytes (IR audit GEM-16).
fn write_response_citations(
    resp: &crate::codec::ir::IrResponse,
    sources: &mut crate::codec::wire::Arr<'_>,
) {
    let mut byte_prefix: i64 = 0;
    for (block_index, block) in resp.content.iter().enumerate() {
        let _block_origin =
            crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));
        let crate::codec::ir::IrBlock::Text {
            text, citations, ..
        } = block
        else {
            continue;
        };
        if !citations.is_empty() {
            let idx = std::cell::OnceCell::new();
            let convert = |v: i64| {
                idx.get_or_init(|| GeminiCharIndex::build(text))
                    .byte_offset(v)
                    + byte_prefix
            };
            let mut spans = crate::codec::url_citation_wire::QuoteSpans::new(text);
            for c in citations {
                let span = if text.is_empty() || native_citation_source(c).is_some() {
                    None
                } else {
                    spans
                        .span(0, c)
                        .map(|(start, end)| (convert(start), convert(end)))
                };
                write_gemini_citation(c, span, sources);
            }
        }
        byte_prefix += text.len() as i64;
    }
}

/// The answer's content blocks as the model's `parts[]`, each written once in key order.
fn write_response_parts(
    resp: &crate::codec::ir::IrResponse,
    parts: &mut crate::codec::wire::Arr<'_>,
) {
    for (block_index, block) in resp.content.iter().enumerate() {
        let _block_origin =
            crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));
        match block {
            crate::codec::ir::IrBlock::Text { text, .. } => {
                if !text.is_empty() {
                    let mut part = parts.obj();
                    part.str(keys::TEXT, text);
                    part.close();
                }
            }

            crate::codec::ir::IrBlock::ToolUse {
                id,
                name,
                input,
                thought_signature,
                ..
            } => {
                // `{functionCall: {args, id?, name}, thoughtSignature?}`: the id rides Gemini's
                // optional `functionCall.id` (GEM-08) and is omitted when empty.
                let mut part = parts.obj();
                if let Some(mut call) = part.obj(FIELD_FUNCTION_CALL) {
                    put_tool_args(call.key(FIELD_ARGS), input);
                    if !id.is_empty() {
                        call.str(keys::ID, id);
                    }
                    call.str(keys::NAME, name);
                    call.close();
                }
                if let Some(sig) = thought_signature {
                    part.str(FIELD_THOUGHT_SIGNATURE, sig);
                }
                part.close();
            }

            crate::codec::ir::IrBlock::Thinking { redacted: true, .. } => {}
            crate::codec::ir::IrBlock::Thinking {
                text, signature, ..
            } => {
                let mut part = parts.obj();
                part.str(keys::TEXT, text);
                part.bool(FIELD_THOUGHT, true);
                if let Some(sig) = signature {
                    part.str(FIELD_THOUGHT_SIGNATURE, sig);
                }
                part.close();
            }

            crate::codec::ir::IrBlock::Image { .. } | crate::codec::ir::IrBlock::Media { .. } => {
                if super::gemini_media_written(block) {
                    let mut part = parts.obj();
                    super::write_gemini_media_members(&mut part, block);
                    part.close();
                }
            }
            crate::codec::ir::IrBlock::ToolResult { .. }
            | crate::codec::ir::IrBlock::Json(_)
            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
        }
    }
}

/// One IR content block as its Gemini request part(s), written into `parts` by the W0 writer,
/// members in key order. A block Gemini cannot carry writes nothing (dropped with a warn).
/// `scratch`: the request's, its text buffer staging a multi-block tool result's joined text.
fn write_content_part(
    parts: &mut crate::codec::wire::Arr<'_>,
    block: &crate::codec::ir::IrBlock,
    tool_name_by_id: &foldhash::HashMap<&str, &str>,
    scratch: &mut crate::codec::wire::Scratch,
) {
    match block {
        b @ crate::codec::ir::IrBlock::Text { .. } if b.is_citation_carrier() => {}
        crate::codec::ir::IrBlock::Text { text, .. } => {
            let mut part = parts.obj();
            part.str(keys::TEXT, text);
            part.close();
        }
        crate::codec::ir::IrBlock::ToolUse {
            id,
            name,
            input,
            thought_signature,
            ..
        } => {
            let mut part = parts.obj();
            if let Some(mut call) = part.obj(FIELD_FUNCTION_CALL) {
                super::put_tool_args(call.key(FIELD_ARGS), input);
                if !id.is_empty() {
                    call.str(keys::ID, id);
                }
                call.str(keys::NAME, name);
                call.close();
            }
            if let Some(sig) = thought_signature.as_deref() {
                part.str(FIELD_THOUGHT_SIGNATURE, sig);
            }
            part.close();
        }
        crate::codec::ir::IrBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => {
            let known_call = tool_name_by_id.get(tool_use_id.as_str()).copied();
            let name: &str = known_call.unwrap_or(tool_use_id.as_str());
            // The text blocks, joined by a space: one block (the usual result) is
            // borrowed as is, and only a multi-block result is joined, in the request's scratch
            // text buffer.
            let mut texts = content.iter().filter_map(|b| match b {
                crate::codec::ir::IrBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            });
            let response_text: &str = match (texts.next(), texts.next()) {
                (None, _) => "",
                (Some(only), None) => only,
                (Some(first), Some(second)) => {
                    let joined = &mut scratch.text;
                    joined.clear();
                    joined.extend_from_slice(first.as_bytes());
                    for text in std::iter::once(second).chain(texts) {
                        joined.push(b' ');
                        joined.extend_from_slice(text.as_bytes());
                    }
                    // Whole UTF-8 texts joined by a space are UTF-8.
                    core::str::from_utf8(joined).unwrap_or_default()
                }
            };

            // The result's JSON blocks, read where they lie.
            let json_count = content
                .iter()
                .filter(|b| matches!(b, crate::codec::ir::IrBlock::Json(_)))
                .count();
            let parsed_text = (json_count == 0)
                .then(|| crate::codec::wire::document(response_text.as_bytes()).ok())
                .flatten();

            let mut part = parts.obj();
            if let Some(mut response) = part.obj(FIELD_FUNCTION_RESPONSE) {
                if known_call.is_some() && !tool_use_id.is_empty() {
                    response.str(keys::ID, tool_use_id);
                }
                response.str(keys::NAME, name);
                // The result's attachments (GEM-06); no `parts` member when it has none.
                let before_media = response.mark();
                if let Some(mut media) = response.arr(FIELD_PARTS) {
                    for (index, block) in content.iter().enumerate() {
                        crate::codec::drops::with_child_origin(index, || {
                            super::put_gemini_media_part(&mut media, block)
                        });
                    }
                    let none = media.is_empty();
                    media.close();
                    if none {
                        response.undo(before_media);
                    }
                }
                if let Some(out) = response.key(keys::RESPONSE) {
                    write_function_response(
                        out,
                        *is_error,
                        response_text,
                        parsed_text,
                        json_count,
                        content,
                    );
                }
                response.close();
            }
            part.close();
        }
        crate::codec::ir::IrBlock::Image { .. } | crate::codec::ir::IrBlock::Media { .. } => {
            super::put_gemini_media_part(parts, block);
        }
        crate::codec::ir::IrBlock::Json(_) | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {
        }

        crate::codec::ir::IrBlock::Thinking { redacted: true, .. } => {}
        crate::codec::ir::IrBlock::Thinking {
            text,
            signature,
            signature_origin,
            ..
        } => {
            let mut part = parts.obj();
            part.str(keys::TEXT, text);
            part.bool(FIELD_THOUGHT, true);
            match (signature, signature_origin) {
                (Some(sig), None | Some(crate::codec::ir::IrSignatureOrigin::Gemini)) => {
                    part.str(FIELD_THOUGHT_SIGNATURE, sig);
                }
                (Some(_), Some(origin)) => crate::codec::drops::writer_drop!(
                    crate::codec::drops::THINKING,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [?origin, ],
                    "dropping a foreign reasoning signature on Gemini egress: only a \
                     Gemini-minted thoughtSignature is valid there"
                ),
                (None, _) => {}
            }
            part.close();
        }
    }
}

/// The native `usageMetadata` RECONSTRUCTED from the normalized IR usage, shared by the stream's
/// terminal chunk and `write_response`, written onto `out` in key order, with the
/// `totalTokenCount` it states (when `emit_total`): four additive terms, exactly as Google states
/// them — prompt (cache-inclusive) + candidates + thoughts + the tool-use prompt term. IR
/// `output_tokens` includes the reasoning sub-bucket, so the output is split into answer-only
/// `candidatesTokenCount` and `thoughtsTokenCount` ([`gemini_output_split`]); the total is
/// unchanged.
fn write_gemini_usage_metadata(
    usage: &crate::codec::ir::IrUsage,
    emit_total: bool,
    out: &mut Vec<u8>,
) {
    use crate::codec::wire::{NumOut, Obj};
    let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
    // The tool-use prompt term is its own count beside the prompt (never inside IR `input_tokens`):
    // the prompt is input plus the cache classes, the total adds the tool-use term back.
    let tool_use = usage.detail.tool_use_prompt_tokens.unwrap_or(0);
    let prompt_total = usage
        .input_tokens
        .saturating_add(cache_read)
        .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0));
    let total = prompt_total
        .saturating_add(usage.output_tokens)
        .saturating_add(tool_use);
    let prompt = match (
        &usage.detail.exact_counts,
        usage.detail.token_count_refusals.any_prompt(),
    ) {
        (_, true) => NumOut::Null,
        (Some(exact), false) => {
            use crate::codec::usage_count::exact_class;
            use busbar_plugin_sdk::count::Count;

            let input = exact_class(exact, "input").unwrap_or(Count::ZERO);
            Count::total(
                std::iter::once(input).chain(
                    ["cache_read", "cache_write"]
                        .into_iter()
                        .filter_map(|class| exact_class(exact, class)),
                ),
            )
            .ok()
            .map_or(NumOut::Null, NumOut::Count)
        }
        (None, false) => NumOut::U64(prompt_total),
    };
    let cached = if usage.detail.token_count_refusals.cache_read {
        Some(NumOut::Null)
    } else if usage.cache_read_input_tokens.is_some()
        || usage
            .detail
            .exact_counts
            .as_ref()
            .is_some_and(|e| e.contains_key("cache_read"))
    {
        Some(usage.wire_count_out("cache_read", cache_read))
    } else {
        None
    };
    let (candidates, thoughts) = gemini_output_split(usage);
    let tool_use_prompt = match (
        usage.detail.exact_tool_use_prompt_tokens,
        usage.detail.tool_use_prompt_tokens,
    ) {
        (Some(exact), _) => Some(NumOut::Count(exact)),
        (None, Some(whole)) => Some(NumOut::U64(whole)),
        (None, None) => None,
    };
    let tier = usage
        .detail
        .service_tier
        .as_deref()
        .and_then(|tier| crate::codec::carry::word_out(super::usage::WORDS_SERVED_TIER, tier));
    let modalities = usage.detail.by_modality.as_ref();

    let mut metadata = Obj::open(out);
    if let Some(modalities) = modalities {
        super::usage::write_modality_list(
            &mut metadata,
            super::usage::MODALITY_LISTS[2],
            &modalities.cache,
        );
    }
    if let Some(cached) = cached {
        metadata.num(FIELD_CACHED_CONTENT_TOKEN_COUNT, cached);
    }
    metadata.num(FIELD_CANDIDATES_TOKEN_COUNT, candidates);
    if let Some(modalities) = modalities {
        super::usage::write_modality_list(
            &mut metadata,
            super::usage::MODALITY_LISTS[1],
            &modalities.output,
        );
    }
    metadata.num(FIELD_PROMPT_TOKEN_COUNT, prompt);
    if let Some(modalities) = modalities {
        super::usage::write_modality_list(
            &mut metadata,
            super::usage::MODALITY_LISTS[0],
            &modalities.input,
        );
    }
    if let Some(tier) = tier {
        metadata.str(super::usage::FIELD_SERVICE_TIER, tier);
    }
    if let Some(thoughts) = thoughts {
        metadata.u64(FIELD_THOUGHTS_TOKEN_COUNT, thoughts);
    }
    if let Some(tool_use_prompt) = tool_use_prompt {
        metadata.num(FIELD_TOOL_USE_PROMPT_TOKEN_COUNT, tool_use_prompt);
    }
    if emit_total {
        metadata.num(FIELD_TOTAL_TOKEN_COUNT, gemini_total_tokens(usage, total));
    }
    if let Some(traffic_type) = &usage.detail.traffic_type {
        metadata.str(FIELD_TRAFFIC_TYPE, traffic_type);
    }
    metadata.close();
}

/// The `totalTokenCount` stated for `usage` (`whole` when no exact count is held); `null` when a
/// count it sums was refused.
fn gemini_total_tokens(
    usage: &crate::codec::ir::IrUsage,
    whole: u64,
) -> crate::codec::wire::NumOut {
    let refused = usage.detail.token_count_refusals;
    if refused.any_prompt()
        || refused.output
        || usage.detail.stated_token_total == crate::codec::ir::StatedTokenTotal::Refused
    {
        return crate::codec::wire::NumOut::Null;
    }
    usage.wire_known_total_out(
        &[
            "input",
            "output",
            "cache_read",
            "cache_write",
            crate::codec::ir::open_class::TOOL_USE_PROMPT_TOKENS_CLASS,
        ],
        whole,
    )
}

/// Google's `candidatesTokenCount` and `thoughtsTokenCount` for IR usage, whose `output_tokens`
/// includes the reasoning sub-bucket: the inverse of this plane's Gemini reader (`usage.rs`:
/// Output = candidates + thoughts, Reasoning = thoughts). Thoughts are stated whenever reasoning is
/// a whole non-zero count, a refused output included (candidates stays `null`). The exact path keeps
/// a fractional output exact. When reasoning exceeds the output no split is written: candidates
/// keeps the full output and thoughts are omitted, so the block stays additive and a Gemini reader
/// reads back exactly the output held.
fn gemini_output_split(
    usage: &crate::codec::ir::IrUsage,
) -> (crate::codec::wire::NumOut, Option<u64>) {
    use crate::codec::wire::NumOut;
    let full = if usage.detail.token_count_refusals.output {
        NumOut::Null
    } else {
        usage.wire_known_total_out(&["output"], usage.output_tokens)
    };
    let Some(reasoning) = usage.detail.reasoning_tokens.filter(|r| *r > 0) else {
        return (full, None);
    };
    let split = match &usage.detail.exact_counts {
        None => usage.output_tokens.checked_sub(reasoning).map(NumOut::U64),
        Some(exact) => match crate::codec::usage_count::exact_class(exact, "output") {
            None if full == NumOut::Null => Some(full),
            None => None,
            Some(output) => {
                let reasoning = busbar_plugin_sdk::count::Count::from(reasoning);
                if reasoning <= output {
                    output.checked_sub(reasoning).ok().map(NumOut::Count)
                } else {
                    None
                }
            }
        },
    };
    match split {
        Some(candidates) => (candidates, Some(reasoning)),
        None => {
            crate::codec::plane_warn!(
                protocol = "gemini",
                output = %full,
                reasoning,
                "usage reasoning exceeds output: reasoning split not written; \
                 candidatesTokenCount left at the full output, thoughtsTokenCount omitted; \
                 totalTokenCount and billing unaffected"
            );
            (full, None)
        }
    }
}

impl GeminiWriter {
    /// Open (or reopen) the tool block at `index`, keyed by it. A new block takes a pooled `args`
    /// buffer if available; live `id`/`name` are never pooled.
    fn start_tool(&self, index: usize, id: &str, name: &str) -> Result<(), IrError> {
        let mut stream = self.stream.lock();
        let stream = &mut *stream;
        let open = stream.open_tools.len();
        let tool = match stream.open_tools.entry(index) {
            std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::btree_map::Entry::Vacant(slot) => {
                if open >= MAX_GEMINI_TOOL_FRAMES {
                    return Err(stream_tool_error(
                        "tool count exceeds the translation limit",
                    ));
                }
                let args = stream.spare_args.pop().unwrap_or_default();
                slot.insert(GeminiOpenTool {
                    id: String::new(),
                    name: String::new(),
                    args,
                    overflowed: false,
                })
            }
        };
        tool.id.clear();
        tool.id.push_str(id);
        tool.name.clear();
        tool.name.push_str(name);
        tool.args.clear();
        tool.overflowed = false;
        Ok(())
    }

    /// Close the tool block at `index` into its `functionCall` frame on `frames`, dropping live
    /// `id`/`name` and returning any non-empty `args` buffer to the bounded `spare_args` pool.
    fn flush_tool(
        &self,
        index: usize,
        frames: &mut crate::codec::proto_codec::Frames,
    ) -> Result<(), IrError> {
        let Some(mut tool) = self.stream.lock().open_tools.remove(&index) else {
            return Ok(());
        };
        let written = if tool.overflowed {
            Err(tool_overflow_error())
        } else {
            write_streamed_call(&tool, frames)
        };
        let mut args = std::mem::take(&mut tool.args);
        args.clear();
        let mut stream = self.stream.lock();
        let cap = args.capacity();
        if !tool.overflowed
            && cap > 0
            && stream.args_leased_bytes <= gemini_multi_tool_cap(stream.translate_cap)
        {
            stream.spare_args.push(args);
        } else {
            stream.args_leased_bytes = stream.args_leased_bytes.saturating_sub(cap);
        }
        written
    }
}

/// A streamed call's `functionCall` frame: its concatenated `args` read once (a string holding a
/// document is that document; empty is a zero-argument call, `{}`), written as `functionCall.args`.
fn write_streamed_call(
    tool: &GeminiOpenTool,
    frames: &mut crate::codec::proto_codec::Frames,
) -> Result<(), IrError> {
    use crate::codec::json::RawJson;
    let malformed = || stream_tool_error("malformed streamed tool arguments");
    let args = if tool.args.is_empty() {
        None
    } else {
        let raw = crate::codec::wire::document(tool.args.as_bytes()).map_err(|_| malformed())?;
        let mut scratch = crate::codec::wire::Scratch::default();
        let embedded = raw
            .str()
            .and_then(|text| RawJson::capture_embedded(text, &mut scratch));
        Some(
            match embedded {
                Some(document) => Some(document),
                None => RawJson::capture(raw, &mut scratch),
            }
            .ok_or_else(malformed)?,
        )
    };
    frames.push("", |out| {
        write_model_part_frame(out, |part| {
            if let Some(mut call) = part.obj(FIELD_FUNCTION_CALL) {
                if let Some(slot) = call.key(FIELD_ARGS) {
                    match &args {
                        Some(args) => put_wrapped_tool_args(slot, args.canon()),
                        None => slot.extend_from_slice(b"{}"),
                    }
                }
                if !tool.id.is_empty() {
                    call.str(keys::ID, &tool.id);
                }
                call.str(keys::NAME, &tool.name);
                call.close();
            }
        });
    });
    Ok(())
}

/// The request refused because it nests past the plane's bound.
fn request_encoding_error() -> crate::codec::protocol::IrError {
    crate::codec::protocol::IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ClientError,
        provider_signal: Some("request encoding failed".into()),
        retry_after: None,
    }
}

/// The Gemini role a message is sent under; none for a system message, which is no turn.
fn gemini_turn_role(role: crate::codec::ir::IrRole) -> Option<&'static str> {
    match role {
        crate::codec::ir::IrRole::User | crate::codec::ir::IrRole::Tool => Some(keys::USER),
        crate::codec::ir::IrRole::Assistant => Some(keys::MODEL),
        crate::codec::ir::IrRole::System => None,
    }
}

/// Whether a message continues the turn of the one before it. Gemini wants every `functionResponse`
/// that answers one model turn in the next turn, where other dialects send a message per result, so
/// neighbours under one Gemini role share a turn. Two user messages stay the two turns the caller
/// wrote.
fn same_gemini_turn(previous: crate::codec::ir::IrRole, next: crate::codec::ir::IrRole) -> bool {
    gemini_turn_role(previous) == gemini_turn_role(next)
        && (previous, next)
            != (
                crate::codec::ir::IrRole::User,
                crate::codec::ir::IrRole::User,
            )
}

/// The production write: the lane model is known, so a reasoning-OFF ask is written only where
/// that model accepts it (IR-09, [`gemini_model_accepts_thinking_off`]). The top-level record,
/// `generationConfig` and `toolConfig` are written once in key order, each over the caller's
/// own members, onto `out`. `lane`: the router's shaping for the far end, written in place.
fn write_gemini_request(
    req: &crate::codec::ir::IrRequest,
    model: &str,
    lane: Option<&crate::codec::proto_codec::EgressLane<'_>>,
    out: &mut Vec<u8>,
) {
    use crate::codec::carry::Member;
    use crate::codec::json::RawJson;
    use crate::codec::wire::{Arr, Clash, NumOut, Obj};

    // Each array member is written by the W0 writer where the tree writer built it, so its
    // drops are noted in the same order; the record below copies it in key order.
    // systemInstruction: `{parts:[{text}]}`, nothing when no block is text.
    let mut system = None;
    if !req.system.is_empty() {
        let mut any_text = false;
        let written = RawJson::written(|out| {
            let mut instruction = Obj::open(out);
            if let Some(mut parts) = instruction.arr(FIELD_PARTS) {
                for (block_index, block) in req.system.iter().enumerate() {
                    let _block_origin =
                        crate::codec::drops::block_scope(req.block_origins.system.get(block_index));
                    match block {
                        crate::codec::ir::IrBlock::Text { text, .. } => {
                            let mut part = parts.obj();
                            part.str(keys::TEXT, text);
                            part.close();
                        }

                        _ => {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::block(block.kind_name()),
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [],
                                "dropping non-text system block on Gemini egress: \
                                 systemInstruction carries text only"
                            );
                        }
                    }
                }
                any_text = !parts.is_empty();
                parts.close();
            }
            instruction.close();
        });
        if any_text {
            system = Some(written);
        }
    }

    let mut tool_name_by_id: foldhash::HashMap<&str, &str> = foldhash::HashMap::default();
    for (message_index, msg) in req.messages.iter().enumerate() {
        let _message_origins = req
            .block_origins
            .messages
            .get(message_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for (block_index, block) in msg.content.iter().enumerate() {
            let _block_origin = crate::codec::drops::block_scope(_message_origins.get(block_index));

            if let crate::codec::ir::IrBlock::ToolUse { id, name, .. } = block {
                if !id.is_empty() {
                    tool_name_by_id.insert(id.as_str(), name.as_str());
                }
            }
        }
    }

    // One scratch for the request's staged text and member walks (a multi-block tool result's
    // joined text first).
    let mut scratch = crate::codec::wire::Scratch::default();

    // contents: one `{parts, role}` per turn, nothing when there is none. The messages of one turn
    // (see [`same_gemini_turn`]) share its parts; a turn none of them wrote a part for carries an
    // empty text one.
    let mut any_content = false;
    let contents = RawJson::written(|out| {
        let mut contents = Arr::open(out);
        let mut messages = req
            .messages
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| Some((index, msg, gemini_turn_role(msg.role)?)))
            .peekable();
        while let Some(first) = messages.next() {
            let (_, _, role_str) = first;
            let mut content = contents.obj();
            if let Some(mut parts) = content.arr(FIELD_PARTS) {
                let mut turn = Some(first);
                while let Some((message_index, msg, _)) = turn {
                    let _message_origins = req
                        .block_origins
                        .messages
                        .get(message_index)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    for (block_index, block) in msg.content.iter().enumerate() {
                        let _block_origin =
                            crate::codec::drops::block_scope(_message_origins.get(block_index));
                        write_content_part(&mut parts, block, &tool_name_by_id, &mut scratch);
                    }
                    turn = messages.next_if(|(_, next, _)| same_gemini_turn(msg.role, next.role));
                }
                if parts.is_empty() {
                    let mut part = parts.obj();
                    part.str(keys::TEXT, "");
                    part.close();
                }
                parts.close();
            }
            content.str(keys::ROLE, role_str);
            content.close();
        }
        any_content = !contents.is_empty();
        contents.close();
    });
    let contents = any_content.then_some(contents);

    // The allow-list as a set: every tool is looked up in it.
    let allowed = req.allowed_tools.as_ref().map(|names| {
        let mut listed: foldhash::HashSet<&str> = foldhash::HashSet::default();
        for name in names {
            listed.insert(name.as_str());
        }
        listed
    });
    let is_allowed = |tool: &crate::codec::ir::IrTool| {
        allowed
            .as_ref()
            .is_none_or(|names| names.contains(tool.name.as_str()))
    };
    let omit_to_subset = matches!(
        req.tool_choice,
        None | Some(crate::codec::ir::IrToolChoice::Auto)
    );
    let offered = |tool: &crate::codec::ir::IrTool| !omit_to_subset || is_allowed(tool);
    super::super::ir_encode::warn_dropped_tool_strict(
        req.tools.iter().filter(|tool| is_allowed(tool)),
        COUNT_LABEL,
    );
    let has_func_tools = req.tools.iter().any(offered);
    // One set of buffers and one inlining allowance for every schema this request projects (each
    // tool's, then the response format's): the ceiling is the request's, not each schema's.
    let mut schema_work = SchemaWork::default();
    let any_hosted = note_gemini_hosted_tool_drops(&req.hosted_tools);
    // tools: the offered function declarations in one entry, then one `{key: {}}` per hosted tool.
    let tools = (has_func_tools || any_hosted).then(|| {
        RawJson::written(|out| {
            let mut entries = Arr::open(out);
            if has_func_tools {
                let mut entry = entries.obj();
                if let Some(mut decls) = entry.arr(FIELD_FUNCTION_DECLARATIONS) {
                    for tool in req.tools.iter().filter(|tool| offered(tool)) {
                        let mut decl = decls.obj();
                        if let Some(desc) = &tool.description {
                            decl.str(keys::DESCRIPTION, desc);
                        }
                        decl.str(keys::NAME, &tool.name);
                        let schema = tool.input_schema.canon().raw();
                        let field = project_gemini_schema(
                            schema,
                            schema.bytes().len(),
                            keys::PARAMETERS,
                            "parametersJsonSchema",
                            &mut schema_work,
                        );
                        if let Some(out) = decl.key(field) {
                            out.extend_from_slice(schema_work.projected());
                        }
                        decl.close();
                    }
                    decls.close();
                }
                entry.close();
            }
            for key in req.hosted_tools.iter().filter_map(gemini_hosted_tool_key) {
                let mut entry = entries.obj();
                if let Some(hosted) = entry.obj(key) {
                    hosted.close();
                }
                entry.close();
            }
            entries.close();
        })
    });

    let mut function_calling = None;
    if let Some(tc) = &req.tool_choice {
        if !has_func_tools {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOL_CHOICE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping tool_choice on Gemini egress: a functionCallingConfig with no \
                 accompanying tools is meaningless (likely because the hosted tools that \
                 carried it were stripped on the cross-protocol seam)"
            );
        } else {
            function_calling = Some(tc);
        }
    }

    if req.parallel_tool_calls.is_some() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::PARALLEL_TOOL_CALLS,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping parallel_tool_calls on Gemini egress: generateContent has no parallelism \
             control, so the backend's default parallelism applies"
        );
    }

    // The caller's own `generationConfig` / `toolConfig` as canonical text: an object, or nothing.
    let caller_gen_config = caller_member(&req.extra, FIELD_GENERATION_CONFIG, &mut scratch);
    let caller_tool_config = caller_member(&req.extra, keys::TOOL_CONFIG, &mut scratch);
    let caller_object = |name: &str| {
        if name == FIELD_GENERATION_CONFIG {
            caller_gen_config.as_ref()
        } else {
            caller_tool_config.as_ref()
        }
    };
    let caller_has = |name: &str, key: &str| {
        caller_object(name).is_some_and(|value| value.canon().raw().member(key).is_some())
    };
    let caller_filled =
        |name: &str| caller_object(name).is_some_and(|value| value.canon().bytes() != b"{}");

    // The carried rows: top-level ones into the pass-through members, `generationConfig.*`
    // into its record, which the writer's own members join (they win over the caller's).
    let mut gen_config = crate::codec::carry::Record::new();
    let mut rest = crate::codec::json::ExtraOf::new();
    crate::codec::carry::write_fields_split(
        super::map::REQUEST,
        req,
        crate::codec::carry::Egress::default(),
        &mut rest,
        Some((FIELD_GENERATION_CONFIG, &mut gen_config)),
        &mut scratch,
    );
    if let Some(max_tokens) = req.max_tokens {
        gen_config.insert(
            FIELD_MAX_OUTPUT_TOKENS,
            Member::Num(NumOut::U64(u64::from(max_tokens))),
        );
    }

    if req.top_logprobs.is_some() {
        gen_config.insert(FIELD_RESPONSE_LOGPROBS, Member::Bool(true));
    } else if let Some(logprobs) = req.logprobs {
        gen_config.insert(FIELD_RESPONSE_LOGPROBS, Member::Bool(logprobs));
    }
    if let Some(top_logprobs) = req.top_logprobs {
        const GEMINI_MAX_TOP_LOGPROBS: u32 = 20;
        let clamped = top_logprobs.min(GEMINI_MAX_TOP_LOGPROBS);
        if clamped != top_logprobs {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOP_LOGPROBS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [requested = top_logprobs, clamped,],
                "clamping top_logprobs to Gemini's documented maximum"
            );
        }

        gen_config.insert(keys::LOGPROBS, Member::Num(NumOut::U64(u64::from(clamped))));
    }

    if let Some(ask) = req.reasoning {
        let table = req
            .reasoning_budgets
            .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS);
        let budget: Option<i64> = match ask {
            crate::codec::ir::IrReasoningAsk::Dynamic => Some(-1),

            crate::codec::ir::IrReasoningAsk::Off => {
                if gemini_model_accepts_thinking_off(model) {
                    Some(0)
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::REASONING,
                        &crate::codec::diagnostics::IR_DROP_REASONING,
                        [model,],
                        "dropping a reasoning-off ask on Gemini egress: thinkingBudget 0 is \
                         accepted only by the gemini-2.5-flash family"
                    );
                    None
                }
            }
            other => other.to_budget(table).map(i64::from),
        };

        // The caller's own thinkingConfig is kept as it is.
        if let (Some(budget), false) = (
            budget,
            caller_has(FIELD_GENERATION_CONFIG, FIELD_THINKING_CONFIG),
        ) {
            let include = !matches!(ask, crate::codec::ir::IrReasoningAsk::Off);
            let thinking = RawJson::written(|out| {
                let mut thinking = Obj::open(out);
                if include {
                    thinking.bool(FIELD_INCLUDE_THOUGHTS, true);
                }
                thinking.i64(FIELD_THINKING_BUDGET, budget);
                thinking.close();
            });
            gen_config.insert(FIELD_THINKING_CONFIG, Member::Raw(thinking));
        }
    }

    if let Some(rf) = &req.response_format {
        write_gemini_response_format(&mut gen_config, rf, &mut scratch, &mut schema_work);
    }

    if let Some(modalities) = &req.output_modalities {
        if !caller_has(FIELD_GENERATION_CONFIG, FIELD_RESPONSE_MODALITIES) {
            let words = RawJson::written(|out| write_gemini_response_modalities(out, modalities));
            gen_config.insert(FIELD_RESPONSE_MODALITIES, Member::Raw(words));
        }
    }

    let labels = req
        .metadata
        .as_deref()
        .map(|metadata| (metadata, pick_gemini_labels(metadata)));

    crate::codec::carry::warn_drops(
        super::map::REQUEST,
        super::map::CONTROLS,
        Some(&super::map::DROP_WARN),
        req,
    );

    // The caller's unknown members over the carried ones (a shared name keeps the caller's
    // value, as when it was inserted last); its generationConfig / toolConfig are written
    // under the writer's own below.
    carry_caller_members(&req.extra, &mut rest, &mut scratch);

    // The router's shaping for the lane, applied where the members are written: its shim keys and
    // (a model-in-URL far end) `stream` never written, the lane's `model` written in place.
    if let Some(lane) = lane {
        for key in crate::codec::wire_shim::ROUTER_SHIM_KEYS {
            rest.remove(*key);
        }
        if crate::codec::decl_of(lane.egress).is_some_and(|decl| decl.has_model_in_url) {
            rest.remove("stream");
        }
        if lane.shape.names_model {
            rest.remove(keys::MODEL);
        }
    }
    let mut obj = Obj::open_over_extra(out, &rest, &[], Clash::RestWins);
    if let Some(contents) = &contents {
        obj.canon(FIELD_CONTENTS, contents.canon());
    }
    if !gen_config.is_empty() || caller_filled(FIELD_GENERATION_CONFIG) {
        let empty = RawJson::empty_object();
        let over = caller_object(FIELD_GENERATION_CONFIG).unwrap_or(&empty);
        let skip: &[&str] = if gen_config.contains_key(FIELD_RESPONSE_JSON_SCHEMA) {
            &[FIELD_RESPONSE_SCHEMA]
        } else if gen_config.contains_key(FIELD_RESPONSE_SCHEMA) {
            &[FIELD_RESPONSE_JSON_SCHEMA]
        } else {
            &[]
        };
        if let Some(mut config) = obj.obj_over(
            FIELD_GENERATION_CONFIG,
            over.canon(),
            skip,
            Clash::FixedWins,
        ) {
            for (key, member) in &gen_config {
                member.write_to(&mut config, key);
            }
            config.close();
        }
    }
    if let Some((metadata, labels)) = &labels {
        if let Some(out) = obj.key(FIELD_LABELS) {
            write_gemini_labels(metadata, labels, out);
        }
    }
    if let Some(lane) = lane.filter(|lane| lane.shape.names_model) {
        obj.str(keys::MODEL, lane.model);
    }
    if let Some(system) = &system {
        obj.canon(FIELD_SYSTEM_INSTRUCTION, system.canon());
    }
    if function_calling.is_some() || caller_filled(keys::TOOL_CONFIG) {
        let empty = RawJson::empty_object();
        let over = caller_object(keys::TOOL_CONFIG).unwrap_or(&empty);
        if let Some(mut config) =
            obj.obj_over(keys::TOOL_CONFIG, over.canon(), &[], Clash::FixedWins)
        {
            if let Some(function_calling) = &function_calling {
                if let Some(out) = config.key(FIELD_FUNCTION_CALLING_CONFIG) {
                    write_gemini_tool_choice(function_calling, req.allowed_tools.as_deref(), out);
                }
            }
            config.close();
        }
    }
    if let Some(tools) = &tools {
        obj.canon(keys::TOOLS, tools.canon());
    }
    obj.close();
}

/// The native Gemini error envelope written onto `out`, members in key order:
/// `{"error":{"code":<int>,"message":<msg>,"status":<UPPER_SNAKE>}}`, with the `API_KEY_INVALID`
/// `ErrorInfo` detail Gemini sends for a bad key.
fn write_gemini_error(status: u16, kind: &str, message: &str, out: &mut Vec<u8>) {
    use crate::codec::wire::Obj;
    fn status_name_for_http(status: u16) -> &'static str {
        if let Some((name, _)) = STATUS_HTTP.iter().find(|(_, code)| *code == status) {
            return name;
        }
        match status {
            409 => GEMINI_ABORTED,
            499 => GEMINI_CANCELLED,
            s if (400..500).contains(&s) => GRPC_INVALID_ARGUMENT,
            s if (500..600).contains(&s) => GRPC_INTERNAL,
            _ => GEMINI_UNKNOWN,
        }
    }

    fn status_name_for_kind(kind: &str) -> Option<&'static str> {
        match kind {
            ERR_TYPE_INVALID_REQUEST | "invalid_argument" | "bad_request" => {
                Some(GRPC_INVALID_ARGUMENT)
            }
            ERR_TYPE_AUTHENTICATION | "unauthenticated" | keys::AUTH_WORD => {
                Some(GRPC_UNAUTHENTICATED)
            }
            ERR_TYPE_PERMISSION | "permission_denied" | "forbidden" => Some(GRPC_PERMISSION_DENIED),
            ERR_TYPE_NOT_FOUND | "not_found" => Some(GRPC_NOT_FOUND),
            ERR_TYPE_RATE_LIMIT | "resource_exhausted" | "rate_limit" => {
                Some(GRPC_RESOURCE_EXHAUSTED)
            }
            ERR_TYPE_OVERLOADED | crate::codec::protocol::KIND_OVERLOADED | "unavailable" => {
                Some(GRPC_UNAVAILABLE)
            }
            "deadline_exceeded" | crate::codec::framework::KIND_TIMEOUT => {
                Some(GRPC_DEADLINE_EXCEEDED)
            }
            crate::codec::protocol::KIND_API_ERROR
            | "internal"
            | crate::codec::framework::KIND_SERVER_ERROR => Some(GRPC_INTERNAL),
            "unimplemented" | "not_implemented" => Some(GRPC_UNIMPLEMENTED),
            _ => None,
        }
    }

    fn http_for_status_name(name: &str) -> Option<u16> {
        STATUS_HTTP
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, code)| *code)
    }

    let status_str = match status_name_for_kind(kind) {
        Some(name) if http_for_status_name(name) == Some(status) => name,
        _ => status_name_for_http(status),
    };
    let is_auth_bad_key =
        status == 400 && status_str == GRPC_INVALID_ARGUMENT && message == GEMINI_BAD_KEY_MESSAGE;
    let mut envelope = Obj::open(out);
    if let Some(mut error) = envelope.obj(keys::ERROR_WORD) {
        error.u64(keys::CODE, u64::from(status));
        if is_auth_bad_key {
            if let Some(mut details) = error.arr(FIELD_DETAILS) {
                let mut info = details.obj();
                info.str("@type", GEMINI_ERROR_INFO_TYPE_URL);
                info.str(keys::DOMAIN, "googleapis.com");
                if let Some(mut metadata) = info.obj("metadata") {
                    metadata.str("service", "generativelanguage.googleapis.com");
                    metadata.close();
                }
                info.str(keys::REASON, GEMINI_ERROR_REASON_API_KEY_INVALID);
                info.close();
                details.close();
            }
        }
        error.str(keys::MESSAGE, message);
        error.str(keys::STATUS, status_str);
        error.close();
    }
    envelope.close();
}

/// The stream's terminal chunk onto `out`: the finish reason, the reconstructed `usageMetadata`
/// and `createTime`, members in key order.
fn write_message_delta_frame(
    stop_reason: Option<crate::codec::ir::IrStopReason>,
    usage: &crate::codec::ir::IrUsage,
    out: &mut Vec<u8>,
) {
    let mut frame = crate::codec::wire::Obj::open(out);
    if let Some(reason) = stop_reason {
        if let Some(mut candidates) = frame.arr(FIELD_CANDIDATES) {
            let mut candidate = candidates.obj();
            candidate.str(FIELD_FINISH_REASON, write_gemini_stop_reason(reason));
            candidate.close();
            candidates.close();
        }
    }
    if let Some(create_time) = &usage.detail.create_time {
        frame.str(FIELD_CREATE_TIME, create_time);
    }
    if let Some(out) = frame.key(FIELD_USAGE_METADATA) {
        write_gemini_usage_metadata(usage, true, out);
    }
    frame.close();
}

/// One streamed `GenerateContentResponse` frame onto `out` whose only candidate's members `write`
/// writes (in key order).
fn write_candidate_frame(
    out: &mut Vec<u8>,
    write: impl FnOnce(&mut crate::codec::wire::Obj<'_, '_>),
) {
    let mut frame = crate::codec::wire::Obj::open(out);
    if let Some(mut candidates) = frame.arr(FIELD_CANDIDATES) {
        let mut candidate = candidates.obj();
        write(&mut candidate);
        candidate.close();
        candidates.close();
    }
    frame.close();
}

impl GeminiWriter {
    /// One IR stream event's wire frames onto `frames`, each written once in key order. A refused
    /// tool block (`propagate`) is the error; otherwise it is written as the native error frame.
    fn write_event_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        frames: &mut crate::codec::proto_codec::Frames,
        propagate: bool,
    ) -> Result<(), IrError> {
        use crate::codec::wire::Obj;
        let refused = |error: IrError, frames: &mut crate::codec::proto_codec::Frames| {
            if propagate {
                return Err(error);
            }
            frames.push("", |out| write_stream_error_frame(&error, out));
            Ok(())
        };
        match ev {
            IrStreamEvent::MessageStart { id, model, .. } => {
                let response_id = self.carried_response_id(id.as_deref(), host);
                frames.push("", |out| {
                    let mut frame = Obj::open(out);
                    if let Some(model) = model {
                        frame.str(FIELD_MODEL_VERSION, model);
                    }
                    if let Some(response_id) = &response_id {
                        frame.str(FIELD_RESPONSE_ID, response_id);
                    }
                    frame.close();
                });
            }

            IrStreamEvent::BlockStart {
                index,
                block,
                refusal: _,
            } => match block {
                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    if let Err(error) = self.start_tool(*index, id, name) {
                        return refused(error, frames);
                    }
                }

                crate::codec::ir::IrBlockMeta::Text
                | crate::codec::ir::IrBlockMeta::Thinking { .. }
                | crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => {}
            },

            IrStreamEvent::BlockDelta { index, delta } => match delta {
                crate::codec::ir::IrDelta::TextDelta(text) => {
                    if !text.is_empty() {
                        let mut stream = self.stream.lock();
                        let cap = stream.translate_cap;
                        let st = &mut stream.stream_text;
                        let emitted_start = st.emitted_bytes;
                        st.emitted_bytes = emitted_start.saturating_add(text.len());
                        if let Some(block) = st.block_starts.get_mut(index) {
                            block.contiguous &= block.end == emitted_start;
                            block.end = st.emitted_bytes;
                        }
                        if !st.truncated && st.text.len().saturating_add(text.len()) <= cap {
                            let start = st.text.len();
                            st.block_starts.entry(*index).or_insert(GeminiStreamBlock {
                                start,
                                end: st.emitted_bytes,
                                contiguous: true,
                                searched: 0,
                            });
                            extend_char_marks(&mut st.marks, &mut st.chars, start, text);
                            st.text.push_str(text);
                        } else {
                            st.truncated = true;
                        }
                    }
                    frames.push("", |out| {
                        write_model_part_frame(out, |part| part.str(keys::TEXT, text));
                    });
                }

                crate::codec::ir::IrDelta::InputJsonDelta(json_str) => {
                    let mut stream = self.stream.lock();
                    let cap = stream.translate_cap;
                    let agg_cap = gemini_multi_tool_cap(cap);
                    let stream = &mut *stream;
                    if let Some(GeminiOpenTool {
                        args, overflowed, ..
                    }) = stream.open_tools.get_mut(index)
                    {
                        if *overflowed {
                            return Ok(());
                        }
                        let Some(needed) = args.len().checked_add(json_str.len()) else {
                            *overflowed = true;
                            return Ok(());
                        };
                        if needed > cap {
                            *overflowed = true;
                            return Ok(());
                        }
                        if needed > args.capacity() {
                            let old_cap = args.capacity();
                            let free = agg_cap.saturating_sub(stream.args_leased_bytes);
                            let grow = needed - old_cap;
                            if grow > free {
                                // Try evicting pooled spare argument buffers first.
                                while let Some(spare) = stream.spare_args.pop() {
                                    stream.args_leased_bytes =
                                        stream.args_leased_bytes.saturating_sub(spare.capacity());
                                    if agg_cap.saturating_sub(stream.args_leased_bytes) >= grow {
                                        break;
                                    }
                                }
                            }
                            let free = agg_cap.saturating_sub(stream.args_leased_bytes);
                            let target = old_cap
                                .saturating_mul(2)
                                .max(needed)
                                .min(cap)
                                .min(old_cap.saturating_add(free));
                            if grow > free
                                || args
                                    .try_reserve_exact(target.saturating_sub(args.len()))
                                    .is_err()
                            {
                                *overflowed = true;
                                *args = String::new();
                                stream.args_leased_bytes =
                                    stream.args_leased_bytes.saturating_sub(old_cap);
                                return Ok(());
                            }
                            stream.args_leased_bytes = stream
                                .args_leased_bytes
                                .saturating_add(args.capacity() - old_cap);
                        }
                        args.push_str(json_str);
                    }
                }

                crate::codec::ir::IrDelta::ThinkingDelta(thinking) => frames.push("", |out| {
                    write_model_part_frame(out, |part| {
                        part.str(keys::TEXT, thinking);
                        part.bool(FIELD_THOUGHT, true);
                    });
                }),

                crate::codec::ir::IrDelta::SignatureDelta(sig) => frames.push("", |out| {
                    write_model_part_frame(out, |part| {
                        part.str(keys::TEXT, "");
                        part.bool(FIELD_THOUGHT, true);
                        part.str(FIELD_THOUGHT_SIGNATURE, sig);
                    });
                }),

                crate::codec::ir::IrDelta::RedactedReasoningDelta(_) => {}

                crate::codec::ir::IrDelta::MediaDelta(block) => {
                    if super::gemini_media_written(block) {
                        frames.push("", |out| {
                            write_model_part_frame(out, |part| {
                                super::write_gemini_media_members(part, block);
                            });
                        });
                    }
                }

                crate::codec::ir::IrDelta::CitationsDelta(citations) => {
                    if !citations.is_empty() {
                        // Each citation's span is resolved and written in the one pass, under the
                        // stream lock that anchors it, into the stream's reused source buffer.
                        let mut stream = self.stream.lock();
                        let stream = &mut *stream;
                        let st = &mut stream.stream_text;
                        let (answer, marks) = (st.text.as_str(), st.marks.as_slice());
                        let truncated = st.truncated;
                        let mut anchor = st
                            .block_starts
                            .get_mut(index)
                            .filter(|block| block.contiguous)
                            .map(|block| {
                                let start = block.start;
                                let end = block.end.min(answer.len());
                                let text = if truncated { "" } else { &answer[start..end] };
                                let spans = crate::codec::url_citation_wire::QuoteSpans::resume(
                                    text,
                                    block.searched,
                                );
                                let idx = GeminiCharIndex::from_marks(answer, marks);
                                let base = idx.char_offset(start as i64);
                                (block, spans, idx, base)
                            });
                        let sources = &mut stream.citation_sources;
                        sources.clear();
                        let mut list = crate::codec::wire::Arr::open(sources);
                        for citation in citations {
                            let span = anchor.as_mut().and_then(|(_, spans, idx, base)| {
                                if native_citation_source(citation).is_some() {
                                    return None;
                                }
                                spans.span(0, citation).map(|(s, e)| {
                                    (
                                        idx.byte_offset(s.saturating_add(*base)),
                                        idx.byte_offset(e.saturating_add(*base)),
                                    )
                                })
                            });
                            write_gemini_citation(citation, span, &mut list);
                        }
                        if let Some((block, spans, ..)) = anchor {
                            block.searched = spans.spent();
                        }
                        let any = !list.is_empty();
                        list.close();
                        if any {
                            let sources = &stream.citation_sources;
                            frames.push("", |out| {
                                write_candidate_frame(out, |candidate| {
                                    if let Some(mut metadata) =
                                        candidate.obj(FIELD_CITATION_METADATA)
                                    {
                                        if let Some(slot) = metadata.key(FIELD_CITATION_SOURCES) {
                                            slot.extend_from_slice(sources);
                                        }
                                        metadata.close();
                                    }
                                });
                            });
                        }
                    }
                }
                crate::codec::ir::IrDelta::LogprobsDelta(lps) => {
                    if !lps.is_empty() {
                        frames.push("", |out| {
                            write_candidate_frame(out, |candidate| {
                                if let Some(out) = candidate.key(FIELD_LOGPROBS_RESULT) {
                                    write_gemini_logprobs_result(lps, out);
                                }
                            });
                        });
                    }
                }
            },

            IrStreamEvent::BlockStop { index } => {
                if let Err(error) = self.flush_tool(*index, frames) {
                    return refused(error, frames);
                }
            }

            IrStreamEvent::MessageDelta {
                stop_reason,
                usage,
                stop_sequence: _,
                stop_detail: _,
            } => frames.push("", |out| {
                write_message_delta_frame(*stop_reason, usage, out)
            }),

            IrStreamEvent::MessageStop => {}

            IrStreamEvent::Error(err) => frames.push("", |out| write_stream_error_frame(err, out)),
        }
        Ok(())
    }
}

/// The native in-band error chunk onto `out`: `{"error":{"code","message","status"}}`.
fn write_stream_error_frame(err: &IrError, out: &mut Vec<u8>) {
    let (code, status_name) = gemini_stream_error_code_status(err.class);
    let message = err.provider_signal.as_deref().unwrap_or(keys::ERROR_WORD);
    let mut frame = crate::codec::wire::Obj::open(out);
    if let Some(mut error) = frame.obj(keys::ERROR_WORD) {
        error.u64(keys::CODE, u64::from(code));
        error.str(keys::MESSAGE, message);
        error.str(keys::STATUS, status_name);
        error.close();
    }
    frame.close();
}

/// One streamed `GenerateContentResponse` frame onto `out` carrying the part `write` writes as the
/// model's only part.
fn write_model_part_frame(
    out: &mut Vec<u8>,
    write: impl FnOnce(&mut crate::codec::wire::Obj<'_, '_>),
) {
    write_candidate_frame(out, |candidate| {
        if let Some(mut content) = candidate.obj(keys::CONTENT) {
            if let Some(mut parts) = content.arr(FIELD_PARTS) {
                let mut part = parts.obj();
                write(&mut part);
                part.close();
                parts.close();
            }
            content.str(keys::ROLE, keys::MODEL);
            content.close();
        }
    });
}

/// The kind of a JSON block, and whether it is an object holding an `error` member.
fn ir_json_shape(value: &crate::codec::ir::IrJson) -> (crate::codec::wire::Kind, bool) {
    use crate::codec::wire::Kind;
    match value.canon() {
        Some(text) => {
            let raw = text.raw();
            (
                raw.kind(),
                raw.is_object() && raw.member(keys::ERROR_WORD).is_some(),
            )
        }
        None => {
            let tree = value.tree();
            let kind = if tree.is_object() {
                Kind::Object
            } else if tree.is_null() {
                Kind::Null
            } else if tree.is_array() {
                Kind::Array
            } else if tree.is_string() {
                Kind::String
            } else if tree.is_boolean() {
                Kind::Bool
            } else {
                Kind::Number
            };
            (kind, tree.get(keys::ERROR_WORD).is_some())
        }
    }
}

/// A tool result's `functionResponse.response` onto `out`: the result's JSON (its one JSON block;
/// several, or text beside them, as an array; else its text read as JSON, else as a string),
/// carried as Gemini requires an object: an object as is, `null` as `{}` (an error's as
/// `{"error":{}}`), anything else under `output` (an error's under `error`).
fn write_function_response(
    out: &mut Vec<u8>,
    is_error: bool,
    response_text: &str,
    parsed_text: Option<crate::codec::wire::Raw<'_>>,
    json_count: usize,
    content: &[crate::codec::ir::IrBlock],
) {
    use crate::codec::wire::Kind;
    let mut json_values = content.iter().filter_map(|b| match b {
        crate::codec::ir::IrBlock::Json(v) => Some(v),
        _ => None,
    });
    let first = json_values.next();
    let (kind, has_error) = match (first, parsed_text) {
        (None, Some(text)) => (
            text.kind(),
            text.is_object() && text.member(keys::ERROR_WORD).is_some(),
        ),
        (None, None) => (Kind::String, false),
        (Some(only), _) if json_count == 1 && response_text.is_empty() => ir_json_shape(only),
        (Some(_), _) => (Kind::Array, false),
    };
    let write_payload = |out: &mut Vec<u8>| match first {
        None => match parsed_text {
            Some(text) => {
                let mut scratch = crate::codec::wire::Scratch::default();
                if !crate::codec::wire::respell(text, out, &mut scratch) {
                    crate::codec::wire::put_null(out);
                }
            }
            None => crate::codec::wire::put_str(out, response_text),
        },
        Some(only) if json_count == 1 && response_text.is_empty() => only.write_into(out),
        Some(first) => {
            let mut all = crate::codec::wire::Arr::open(out);
            if !response_text.is_empty() {
                all.str(response_text);
            }
            first.write_into(all.item());
            for value in content
                .iter()
                .filter_map(|b| match b {
                    crate::codec::ir::IrBlock::Json(v) => Some(v),
                    _ => None,
                })
                .skip(1)
            {
                value.write_into(all.item());
            }
            all.close();
        }
    };
    let wrapper = match (is_error, kind) {
        (true, Kind::Object) if has_error => None,
        (false, Kind::Object) => None,
        (true, Kind::Null) => {
            out.extend_from_slice(br#"{"error":{}}"#);
            return;
        }
        (false, Kind::Null) => {
            out.extend_from_slice(b"{}");
            return;
        }
        (true, _) => Some(keys::ERROR_WORD),
        (false, _) => Some(keys::OUTPUT),
    };
    match wrapper {
        None => write_payload(out),
        Some(key) => {
            let mut wrapped = crate::codec::wire::Obj::open(out);
            if let Some(slot) = wrapped.key(key) {
                write_payload(slot);
            }
            wrapped.close();
        }
    }
}

/// The caller's own member `name` (`generationConfig`, `toolConfig`) as canonical text, when it is
/// an object.
fn caller_member(
    extra: &crate::codec::ir::IrMembers,
    name: &str,
    scratch: &mut crate::codec::wire::Scratch,
) -> Option<crate::codec::json::RawJson> {
    match extra.canon() {
        Some(members) => members
            .raw()
            .member(name)
            .filter(|value| value.is_object())
            .and_then(|value| crate::codec::json::RawJson::capture(value, scratch)),
        // Bridge: members an unmigrated reader built (Stage C removes the arm).
        None => extra
            .get(name)
            .filter(|value| value.is_object())
            .map(|value| crate::codec::json::legacy::raw(value, scratch)),
    }
}

/// The caller's unknown members over the carried ones in `rest` (a shared name keeps the caller's
/// value, as when it was inserted last); its `generationConfig` / `toolConfig` are written under
/// the writer's own. A bridge member is keyed by the request's own name, borrowed.
fn carry_caller_members<'e>(
    extra: &'e crate::codec::ir::IrMembers,
    rest: &mut crate::codec::json::ExtraOf<'e>,
    scratch: &mut crate::codec::wire::Scratch,
) {
    match extra.canon() {
        Some(members) => {
            for (key, value) in members.members() {
                if key.is(FIELD_GENERATION_CONFIG) || key.is(keys::TOOL_CONFIG) {
                    continue;
                }
                if let Some(text) = crate::codec::json::RawJson::capture(value.raw(), scratch) {
                    rest.insert(std::borrow::Cow::Owned(key.decode()), text);
                }
            }
        }
        // Bridge: members an unmigrated reader built (Stage C removes the arm).
        None => {
            for (key, value) in extra {
                if key == FIELD_GENERATION_CONFIG || key == keys::TOOL_CONFIG {
                    continue;
                }
                rest.insert(
                    std::borrow::Cow::Borrowed(key.as_str()),
                    crate::codec::json::legacy::raw(value, scratch),
                );
            }
        }
    }
}
