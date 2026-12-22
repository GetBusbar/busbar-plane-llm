use super::*;
use crate::codec::ir::IrDelta;
use crate::codec::keys;
use crate::codec::wire::{Clash, NumOut, Obj, Scratch};

/// Converse `usage.totalTokens`: every token consumed, cache tokens included. AWS reports
/// `inputTokens` as non-cached input only (full input is `inputTokens + cacheReadInputTokens +
/// cacheWriteInputTokens`; its worked example totals 16 + 4 + 695 as 715).
fn converse_total_tokens(usage: &crate::codec::ir::IrUsage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.output_tokens)
        .saturating_add(usage.cache_read_input_tokens.unwrap_or(0))
        .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0))
}

impl ProtocolWriter for BedrockWriter {
    /// No image-fidelity slot: an image's `detail` is dropped, with the seam's warn.
    fn carries_image_detail(&self) -> bool {
        false
    }

    fn upstream_path(&self) -> &str {
        "/model"
    }

    fn write_upstream_path(&self, model: &str, stream: bool, out: &mut String) {
        out.push_str("/model/");
        out.push_str(model);
        out.push_str(if stream {
            "/converse-stream"
        } else {
            "/converse"
        });
    }

    fn body_names_model(&self) -> bool {
        false
    }

    /// Converse frames a turn as `{role, content: [{text}]}`.
    // Stage B: native (the reply's turns written straight into the caller's buffer, every other
    // byte of the body as it lies).
    fn rewrite_ingress_body_into(
        &self,
        body: crate::codec::proto_codec::Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> crate::codec::proto_codec::RewriteOutcome {
        use crate::codec::proto_codec::RewriteOutcome;
        use crate::codec::wire::Json as _;
        // Hook tool records need conversion into Converse's toolConfig.tools union.
        if tools.is_some_and(|t| t.is_array() && t.elems().next().is_some())
            || !body
                .raw()
                .member(keys::MESSAGES)
                .is_some_and(|messages| messages.is_array())
        {
            return RewriteOutcome::Refused;
        }
        let messages = messages.filter(|m| m.is_array());
        // Every turn names its role and its text, or the reply is not one Converse can carry.
        let readable = messages.into_iter().flat_map(|m| m.elems()).all(|m| {
            m.member(keys::ROLE).is_some_and(|r| r.is_string())
                && m.member(keys::CONTENT).is_some_and(|c| c.is_string())
        });
        if !readable {
            return RewriteOutcome::Refused;
        }
        crate::codec::proto_codec::rewrite_member_into(body, keys::MESSAGES, out, |turns| {
            let mut turns = crate::codec::wire::Arr::open(turns);
            for m in messages.into_iter().flat_map(|m| m.elems()) {
                let role = m
                    .member(keys::ROLE)
                    .and_then(|r| r.text())
                    .unwrap_or_default();
                let text = m
                    .member(keys::CONTENT)
                    .and_then(|c| c.text())
                    .unwrap_or_default();
                // Members in key order: `content`, then `role`.
                let mut turn = turns.obj();
                if let Some(mut content) = turn.arr(keys::CONTENT) {
                    let mut part = content.obj();
                    part.str(keys::TEXT, &text);
                    part.close();
                    content.close();
                }
                turn.str(keys::ROLE, &role);
                turn.close();
            }
            turns.close();
        })
    }

    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        caps: &LaneCaps,
        dropped: &mut Vec<&'static str>,
    ) {
        if req.response_format.as_ref().is_some_and(|rf| {
            !caps.native_structured_output || !super::bedrock_text_format_representable(rf)
        }) {
            dropped.push(keys::RESPONSE_FORMAT);
        }
        if matches!(req.tool_choice, Some(crate::codec::ir::IrToolChoice::None)) {
            dropped.push("tool_choice=none");
        }
        dropped.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name),
        );
        dropped.extend(req.hosted_tools.iter().map(|h| h.kind_str()));
        if req.reasoning.is_some() {
            dropped.push(crate::codec::drops::name::REASONING);
        }
    }

    /// The production write: the lane's [`LaneCaps`] choose the structured-output form (see
    /// `write_request_bytes`).
    #[cfg(test)]
    fn write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &LaneCaps,
    ) -> serde_json::Value {
        let mut out = Vec::new();
        let _ = self.write_request_bytes(req, caps, None, &mut out);
        legacy::parse(&out).unwrap_or_default()
    }

    /// The production write as bytes: written directly onto `out` in member name order, shaped for
    /// the lane (shim keys removed, `stream` removed when model rides in the URL, no `model` in
    /// body), with no intermediate DOM tree.
    fn write_request_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &crate::codec::proto_codec::EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        let mark = out.len();
        let lost_all_message_content = self.write_request_bytes(req, lane.caps, Some(lane), out);
        if lost_all_message_content {
            out.truncate(mark);
            return Err(crate::codec::proto_codec::WriteRefusal::Ir(IrError {
                class: StatusClass::ClientError,
                provider_signal: Some(
                    "Bedrock Converse cannot represent any of the request's messages.".into(),
                ),
                retry_after: None,
            }));
        }
        if busbar_plugin_sdk::spans::exceeds_max_depth(
            &out[mark..],
            crate::codec::json::MAX_JSON_DEPTH,
        ) {
            out.truncate(mark);
            return Err(crate::codec::proto_codec::WriteRefusal::Unencodable);
        }
        Ok(())
    }

    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        // A citation delta reads as its first citation's frame, as the one-event view always has.
        let first;
        let ev = match ev {
            IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::CitationsDelta(cits),
            } => {
                first = IrStreamEvent::BlockDelta {
                    index: *index,
                    delta: IrDelta::CitationsDelta(cits.iter().take(1).cloned().collect()),
                };
                &first
            }
            ev => ev,
        };
        let mut frames = crate::codec::proto_codec::Frames::default();
        self.write_response_frames(host, ev, &mut frames).ok()?;
        let (event, data) = frames.iter().next()?;
        Some((event.to_owned(), legacy::parse(data).unwrap_or_default()))
    }

    /// A `citation` delta carries one citation, so a multi-citation delta frames as several events at
    /// the same `contentBlockIndex`, as a native stream interleaves them.
    fn write_response_frames(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut crate::codec::proto_codec::Frames,
    ) -> Result<(), IrError> {
        match ev {
            IrStreamEvent::MessageStart { .. } => {
                self.begin_stream();
                out.push(ET_MESSAGE_START, |buf| {
                    let mut obj = Obj::open(buf);
                    obj.str(keys::ROLE, keys::ASSISTANT);
                    obj.close();
                });
            }

            IrStreamEvent::BlockStart {
                index,
                block,
                refusal: _,
            } => {
                if let crate::codec::ir::IrBlockMeta::ToolUse { id, name } = block {
                    let index = self.mark_block_open(*index);
                    out.push(ET_CONTENT_BLOCK_START, |buf| {
                        let mut obj = Obj::open(buf);
                        obj.u64(super::CONTENT_BLOCK_INDEX, index as u64);
                        if let Some(mut start) = obj.obj(keys::START) {
                            if let Some(mut tu) = start.obj(super::TOOL_USE_CAMEL) {
                                tu.str(keys::NAME, name);
                                tu.str(super::TOOL_USE_ID, id);
                                tu.close();
                            }
                            start.close();
                        }
                        obj.close();
                    });
                }
            }

            IrStreamEvent::BlockDelta { index, delta } => match delta {
                IrDelta::CitationsDelta(cits) => {
                    for citation in cits {
                        self.write_citation_frame(*index, citation, out);
                    }
                }
                IrDelta::MediaDelta(block) => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::block(block.kind_name()),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping generated media on Bedrock streaming egress: no native media delta"
                    );
                }
                IrDelta::LogprobsDelta(_) => {}
                IrDelta::TextDelta(text)
                | IrDelta::ThinkingDelta(text)
                | IrDelta::SignatureDelta(text)
                | IrDelta::RedactedReasoningDelta(text)
                    if text.is_empty() => {}
                _ => {
                    let wire_idx = if matches!(delta, IrDelta::InputJsonDelta(_)) {
                        self.wire_index(*index)
                    } else {
                        self.implicit_block_index(*index)
                    };
                    out.push(ET_CONTENT_BLOCK_DELTA, |buf| {
                        let mut obj = Obj::open(buf);
                        obj.u64(super::CONTENT_BLOCK_INDEX, wire_idx as u64);
                        if let Some(mut d) = obj.obj(keys::DELTA) {
                            match delta {
                                IrDelta::TextDelta(text) => d.str(keys::TEXT, text),
                                IrDelta::InputJsonDelta(input) => {
                                    if let Some(mut tu) = d.obj(super::TOOL_USE_CAMEL) {
                                        tu.str(keys::INPUT, input);
                                        tu.close();
                                    }
                                }
                                IrDelta::ThinkingDelta(text) => {
                                    if let Some(mut rc) = d.obj(super::REASONING_CONTENT) {
                                        rc.str(keys::TEXT, text);
                                        rc.close();
                                    }
                                }
                                IrDelta::SignatureDelta(sig) => {
                                    if let Some(mut rc) = d.obj(super::REASONING_CONTENT) {
                                        rc.str(keys::SIGNATURE, sig);
                                        rc.close();
                                    }
                                }
                                IrDelta::RedactedReasoningDelta(redacted) => {
                                    if let Some(mut rc) = d.obj(super::REASONING_CONTENT) {
                                        rc.str(super::REDACTED_CONTENT, redacted);
                                        rc.close();
                                    }
                                }
                                IrDelta::MediaDelta(_)
                                | IrDelta::CitationsDelta(_)
                                | IrDelta::LogprobsDelta(_) => {}
                            }
                            d.close();
                        }
                        obj.close();
                    });
                }
            },

            IrStreamEvent::BlockStop { index } => {
                if self.take_block_open(*index) {
                    let wire_idx = self.wire_index(*index);
                    out.push(ET_CONTENT_BLOCK_STOP, |buf| {
                        let mut obj = Obj::open(buf);
                        obj.u64(super::CONTENT_BLOCK_INDEX, wire_idx as u64);
                        obj.close();
                    });
                }
            }

            IrStreamEvent::MessageDelta {
                stop_reason,
                usage,
                stop_sequence: _,
                stop_detail,
            } => match stop_reason {
                Some(reason) => {
                    let reason = stop_reason_reverse_detailed(*reason, stop_detail.as_ref());
                    out.push(ET_MESSAGE_STOP, |buf| {
                        let mut obj = Obj::open(buf);
                        obj.str(super::STOP_REASON, reason);
                        obj.close();
                    });
                }
                None => {
                    out.push(ET_METADATA, |buf| {
                        let mut obj = Obj::open(buf);
                        write_served_tier(&mut obj, usage);
                        if let Some(slot) = obj.key(keys::USAGE) {
                            write_usage(slot, usage);
                        }
                        obj.close();
                    });
                }
            },

            IrStreamEvent::MessageStop => {
                self.finish_stream();
            }

            IrStreamEvent::Error(err) => {
                self.finish_stream();
                let (exception_name, message) = bedrock_stream_exception_for(err);
                out.push(exception_name, |buf| {
                    let mut obj = Obj::open(buf);
                    obj.str(keys::MESSAGE, message);
                    obj.close();
                });
            }
        }
        Ok(())
    }

    /// Maps an IR error to the `(exception_name, message)` of the modeled-exception event-stream
    /// frame (`:message-type: exception`) `StreamTranslate` emits via
    /// `eventstream::encode_exception_frame`, using `bedrock_stream_exception_for` (the five-member
    /// stream union, not the request-level HTTP set) so an SDK decoder recognizes it.
    fn write_response_exception(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        err: &crate::codec::protocol::IrError,
    ) -> Option<(String, String)> {
        self.finish_stream();
        let (exception_name, message) = bedrock_stream_exception_for(err);
        // The exception frame owns its member name and message, built on the cold path.
        Some((
            crate::codec::cold::refusal(exception_name),
            crate::codec::cold::refusal(message),
        ))
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        let mut bytes = Vec::new();
        self.response_bytes(host, resp, &mut bytes);
        legacy::parse(&bytes).unwrap_or_default()
    }

    /// The whole answer as bytes (Stage B: native): `response_bytes` read as the contract's tree,
    /// the caller's metrics injected and written as the trait's old tree default wrote it.
    fn write_response_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        metrics: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        // The answer is written straight onto `out`; a refused answer leaves `out` as it was.
        let start = out.len();
        self.response_bytes(host, resp, out);
        if crate::codec::wire::document(&out[start..]).is_err() {
            out.truncate(start);
            return Err(crate::codec::proto_codec::WriteRefusal::Unencodable);
        }
        // The caller's metrics (the attempt's latency) are written in place, kept when the far
        // end stated its own, as the stream's metadata frame carries them.
        if let Some(m) = metrics {
            super::write_latency_in_place(out, start, m.elapsed_ms);
        }
        Ok(())
    }

    /// Native Converse error envelope: a flat body with the detail in lowercase `message` and the
    /// exception name in `__type` (the two fields `BedrockReader::extract_error` reads), members in
    /// key order.
    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        let mut error = Obj::open(out);
        error.str(super::DUNDER_TYPE, error_kind_to_bedrock_type(kind));
        error.str(keys::MESSAGE, message);
        error.close();
    }

    fn attach_error_response_headers(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        headers: &mut http::HeaderMap,
        kind: &str,
        _envelope: &[u8],
    ) {
        attach_bedrock_error_headers(host, headers, kind);
    }

    fn new_stream_framing(&self) -> Box<dyn super::StreamFraming> {
        Box::<BedrockStreamFraming>::default()
    }

    fn write_buffered_as_stream(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ir: &crate::codec::ir::IrResponse,
        elapsed_ms: Option<u64>,
        out: &mut Vec<u8>,
    ) -> bool {
        bedrock_response_to_eventstream_into(host, ir, elapsed_ms, out);
        true
    }

    fn carries_response_metrics(&self) -> bool {
        true
    }

    fn ingress_response_request_id(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        upstream_request_id: Option<&str>,
    ) -> Option<(&'static str, String)> {
        upstream_request_id
            .map(String::from)
            .or_else(|| synth_amzn_request_id(host))
            .map(|id| (HDR_AMZN_REQUEST_ID, id))
    }

    /// IR-18: a `reasoningText.signature` reads back as Claude's or the Bedrock model's own (told
    /// apart by the conversation's model id).
    fn reads_signature_origin_as_own(&self, origin: crate::codec::ir::IrSignatureOrigin) -> bool {
        matches!(
            origin,
            crate::codec::ir::IrSignatureOrigin::Anthropic
                | crate::codec::ir::IrSignatureOrigin::BedrockOther
        )
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }
}

impl BedrockWriter {
    /// One citation of a `citation` delta as its own frame at the block's `contentBlockIndex`,
    /// written straight from the borrowed projection (the tree writer's key order); a citation with
    /// no populated member is dropped with the seam's warn.
    fn write_citation_frame(
        &self,
        index: usize,
        citation: &crate::codec::ir::IrCitation,
        out: &mut crate::codec::proto_codec::Frames,
    ) {
        let Some(citation) = super::citations::Citation::project(citation) else {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TEXT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping a streamed citation on a bedrock egress: it carried no \
                 title, url, quoted text or resolvable character location, so there \
                 is no populated member for the Converse `citation` delta union"
            );
            return;
        };
        let index = self.implicit_block_index(index);
        out.push(ET_CONTENT_BLOCK_DELTA, |buf| {
            let mut frame = Obj::open(buf);
            frame.u64(super::CONTENT_BLOCK_INDEX, index as u64);
            if let Some(mut delta) = frame.obj(keys::DELTA) {
                if let Some(slot) = delta.key(keys::CITATION) {
                    citation.write(slot);
                }
                delta.close();
            }
            frame.close();
        });
    }

    /// Write the buffered answer from borrowed IR onto the end of the caller's output buffer. The
    /// trait's two tree adapters parse only their required final tree, with the normal nesting
    /// refusal.
    fn response_bytes(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        out: &mut Vec<u8>,
    ) {
        let mut scratch = Scratch::default();
        let mut answer = Obj::open(out);
        if let Some(mut output) = answer.obj(keys::OUTPUT) {
            if let Some(mut message) = output.obj(keys::MESSAGE) {
                if let Some(mut content) = message.arr(keys::CONTENT) {
                    if resp.audio.is_some() {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::wire("choices[].message.audio"),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping native Chat audio on Bedrock response egress: no native output-audio member"
                        );
                    }
                    for (block_index, block) in resp.content.iter().enumerate() {
                        let _block_origin = crate::codec::drops::block_scope(
                            resp.block_origins.response.get(block_index),
                        );
                        match block {
                            crate::codec::ir::IrBlock::Text {
                                text, citations, ..
                            } => {
                                if text.is_empty() {
                                    continue;
                                }
                                let mut cits = citations
                                    .iter()
                                    .filter_map(super::citations::Citation::project)
                                    .peekable();
                                let mut block = content.obj();
                                if cits.peek().is_some() {
                                    if let Some(mut cited) = block.obj(super::CITATIONS_CONTENT) {
                                        if let Some(mut list) = cited.arr(keys::CITATIONS) {
                                            for citation in cits {
                                                citation.write(list.item());
                                            }
                                            list.close();
                                        }
                                        if let Some(mut text_content) = cited.arr(keys::CONTENT) {
                                            let mut text_block = text_content.obj();
                                            text_block.str(keys::TEXT, text);
                                            text_block.close();
                                            text_content.close();
                                        }
                                        cited.close();
                                    }
                                } else {
                                    if !citations.is_empty() {
                                        crate::codec::drops::writer_drop!(
                                            crate::codec::drops::TEXT,
                                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                            [dropped = citations.len(),],
                                            "dropping citation(s) on a bedrock response egress: none carried a \
                                             title, url, quoted text or resolvable character location, so there \
                                             is no populated member for the Converse `Citation` shape"
                                        );
                                    }
                                    block.str(keys::TEXT, text);
                                }
                                block.close();
                            }
                            block @ crate::codec::ir::IrBlock::Media { .. } => {
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::block(block.kind_name()),
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [],
                                    "dropping generated media on Bedrock response egress: no native attachment member"
                                );
                            }
                            crate::codec::ir::IrBlock::ToolUse {
                                id, name, input, ..
                            } => {
                                let mut block = content.obj();
                                if let Some(mut tool) = block.obj(super::TOOL_USE_CAMEL) {
                                    tool.canon(keys::INPUT, input.canon());
                                    tool.str(keys::NAME, name);
                                    tool.str(super::TOOL_USE_ID, id);
                                    tool.close();
                                }
                                block.close();
                            }
                            crate::codec::ir::IrBlock::Image { source, .. } => {
                                if let Some(image) = ConverseImage::project(source) {
                                    let mut block = content.obj();
                                    if let Some(out) = block.key(keys::IMAGE) {
                                        image.write(out, &mut scratch);
                                    }
                                    block.close();
                                }
                            }
                            block @ (crate::codec::ir::IrBlock::Json(_)
                            | crate::codec::ir::IrBlock::HostedToolRecord { .. }) => {
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::block(block.kind_name()),
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [],
                                    "dropping an answer block on Bedrock response egress: no native assistant member"
                                );
                            }
                            crate::codec::ir::IrBlock::Thinking {
                                text,
                                signature,
                                redacted,
                                ..
                            } => {
                                let mut block = content.obj();
                                if let Some(mut reasoning) = block.obj(super::REASONING_CONTENT) {
                                    if *redacted {
                                        reasoning.str(super::REDACTED_CONTENT, text);
                                    } else if let Some(mut thinking) =
                                        reasoning.obj(super::REASONING_TEXT)
                                    {
                                        if let Some(signature) = signature {
                                            thinking.str(keys::SIGNATURE, signature);
                                        }
                                        thinking.str(keys::TEXT, text);
                                        thinking.close();
                                    }
                                    reasoning.close();
                                }
                                block.close();
                            }
                            crate::codec::ir::IrBlock::ToolResult { .. } => {}
                        }
                    }
                    if content.is_empty() {
                        let mut block = content.obj();
                        block.str(keys::TEXT, "");
                        block.close();
                    }
                    content.close();
                }
                message.str(keys::ROLE, keys::ASSISTANT);
                message.close();
            }
            output.close();
        }
        write_served_tier(&mut answer, &resp.usage);
        answer.str(
            super::STOP_REASON,
            stop_reason_reverse_detailed(
                resp.stop_reason
                    .unwrap_or(crate::codec::ir::IrStopReason::EndTurn),
                resp.stop_detail.as_ref(),
            ),
        );
        if let Some(out) = answer.key(keys::USAGE) {
            write_usage(out, &resp.usage);
        }
        answer.close();
    }
}

impl BedrockWriter {
    /// Write the Converse request straight into `out` in member name order, with no intermediate
    /// DOM tree. Returns `true` when all original message content was lost during projection.
    fn write_request_bytes(
        &self,
        req: &crate::codec::ir::IrRequest,
        caps: &LaneCaps,
        lane: Option<&crate::codec::proto_codec::EgressLane<'_>>,
        out: &mut Vec<u8>,
    ) -> bool {
        crate::codec::logprob_wire::drop_unrepresentable_ask(req, "bedrock", false);
        let mut scratch = Scratch::default();

        let sentinel = |name: &str| req.extra.get(name).filter(|v| v.is_object());
        let cache_points = sentinel(CACHE_POINTS_SENTINEL);
        let system_cache_points = cache_points
            .and_then(|cp| cp.get(keys::SYSTEM))
            .and_then(|v| v.as_array())
            .map(Vec::as_slice);
        let message_cache_points = cache_points
            .and_then(|cp| cp.get(keys::MESSAGES))
            .and_then(|v| v.as_array())
            .map(Vec::as_slice);

        let guard_content = sentinel(GUARD_CONTENT_SENTINEL);
        let system_guard_content = guard_content
            .and_then(|gc| gc.get(keys::SYSTEM))
            .and_then(|v| v.as_array())
            .map(Vec::as_slice);
        let message_guard_content = guard_content
            .and_then(|gc| gc.get(keys::MESSAGES))
            .and_then(|v| v.as_array())
            .map(Vec::as_slice);

        let doc_video = sentinel(DOC_VIDEO_SENTINEL);
        let message_doc_video = doc_video
            .and_then(|dv| dv.get(keys::MESSAGES))
            .and_then(|v| v.as_array())
            .map(Vec::as_slice);

        let emit_inline_system_cache = system_cache_points.is_none();
        let mut system_items: Vec<Vec<u8>> = Vec::new();
        if !req.system.is_empty() || system_cache_points.is_some() || system_guard_content.is_some()
        {
            let guard_modelled = stashed_ir_indices([system_guard_content], None);
            for (sys_idx, block) in req.system.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(req.block_origins.system.get(sys_idx));
                if guard_modelled.contains(&sys_idx) {
                    continue;
                }
                if let crate::codec::ir::IrBlock::Text {
                    text,
                    cache_control,
                    ..
                } = block
                {
                    let mut b = Vec::new();
                    let mut o = Obj::open(&mut b);
                    o.str(keys::TEXT, text);
                    o.close();
                    system_items.push(b);

                    if let Some(cc) = cache_control.as_ref().filter(|_| emit_inline_system_cache) {
                        let mut cp = Vec::new();
                        write_bedrock_cache_point_into(cc, &mut cp);
                        system_items.push(cp);
                    }
                }
            }
            splice_raw_markers(
                &mut system_items,
                system_cache_points
                    .into_iter()
                    .flatten()
                    .chain(system_guard_content.into_iter().flatten()),
            );
        }

        let emit_inline_message_cache = message_cache_points.is_none();
        let mut markers_by_message: foldhash::HashMap<u64, Vec<&serde_json::Value>> =
            foldhash::HashMap::default();
        let mut modelled_by_message: foldhash::HashMap<u64, std::collections::BTreeSet<usize>> =
            foldhash::HashMap::default();
        for (entries, modelled) in [
            (message_cache_points, false),
            (message_guard_content, true),
            (message_doc_video, true),
        ] {
            for entry in entries.into_iter().flatten() {
                let Some(message) = entry.get(keys::M).and_then(|v| v.as_u64()) else {
                    continue;
                };
                if message >= req.messages.len() as u64 {
                    continue;
                }
                if modelled {
                    if let Some(index) = entry.get(B).and_then(|v| v.as_u64()) {
                        modelled_by_message
                            .entry(message)
                            .or_default()
                            .insert(index as usize);
                    }
                }
                markers_by_message.entry(message).or_default().push(entry);
            }
        }

        let mut msgs: Vec<(&'static str, Vec<Vec<u8>>)> = Vec::new();
        let mut dropped_nonempty_turn = false;
        let mut wrote_nonempty_turn = false;
        for (msg_idx, msg) in req.messages.iter().enumerate() {
            let _message_origins = req
                .block_origins
                .messages
                .get(msg_idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let role_str = match msg.role {
                crate::codec::ir::IrRole::User | crate::codec::ir::IrRole::Tool => keys::USER,
                crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                crate::codec::ir::IrRole::System => continue,
            };

            let mut content_items: Vec<Vec<u8>> = Vec::new();
            let stashed_here = modelled_by_message.get(&(msg_idx as u64));
            for (block_idx, block) in msg.content.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(_message_origins.get(block_idx));

                if stashed_here.is_some_and(|indices| indices.contains(&block_idx)) {
                    continue;
                }

                let block_cache_control = match block {
                    crate::codec::ir::IrBlock::Text { cache_control, .. }
                    | crate::codec::ir::IrBlock::ToolUse { cache_control, .. }
                    | crate::codec::ir::IrBlock::ToolResult { cache_control, .. }
                    | crate::codec::ir::IrBlock::Thinking { cache_control, .. }
                    | crate::codec::ir::IrBlock::Image { cache_control, .. }
                    | crate::codec::ir::IrBlock::Media { cache_control, .. } => {
                        cache_control.as_ref()
                    }
                    crate::codec::ir::IrBlock::Json(_)
                    | crate::codec::ir::IrBlock::HostedToolRecord { .. } => None,
                };

                let written_before = content_items.len();
                match block {
                    b @ crate::codec::ir::IrBlock::Text {
                        text, citations, ..
                    } => {
                        if let Some(sr) = b.as_search_result() {
                            let mut item = Vec::new();
                            super::write_bedrock_search_result_into(&sr, &mut item);
                            content_items.push(item);
                        } else if b.is_citation_carrier() {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::TEXT,
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [],
                                "dropping citations with no text on Bedrock egress: blank text is \
                                 rejected (COH-17)"
                            );
                        } else {
                            let mut cits = citations
                                .iter()
                                .filter_map(super::citations::Citation::project)
                                .peekable();
                            let mut item = Vec::new();
                            let mut obj = Obj::open(&mut item);
                            if cits.peek().is_some() {
                                if let Some(mut cited) = obj.obj(super::CITATIONS_CONTENT) {
                                    if let Some(mut list) = cited.arr(keys::CITATIONS) {
                                        for citation in cits {
                                            citation.write(list.item());
                                        }
                                        list.close();
                                    }
                                    if let Some(mut text_content) = cited.arr(keys::CONTENT) {
                                        let mut tb = text_content.obj();
                                        tb.str(keys::TEXT, text);
                                        tb.close();
                                        text_content.close();
                                    }
                                    cited.close();
                                }
                            } else {
                                obj.str(keys::TEXT, text);
                            }
                            obj.close();
                            content_items.push(item);
                        }
                    }
                    crate::codec::ir::IrBlock::ToolUse {
                        id, name, input, ..
                    } => {
                        let mut item = Vec::new();
                        let mut obj = Obj::open(&mut item);
                        if let Some(mut tu) = obj.obj(super::TOOL_USE_CAMEL) {
                            tu.canon(keys::INPUT, input.canon());
                            tu.str(keys::NAME, name);
                            tu.str(super::TOOL_USE_ID, id);
                            tu.close();
                        }
                        obj.close();
                        content_items.push(item);
                    }
                    crate::codec::ir::IrBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                        ..
                    } => {
                        let status_str = if *is_error {
                            keys::ERROR_WORD
                        } else {
                            "success"
                        };
                        let mut item = Vec::new();
                        let mut obj = Obj::open(&mut item);
                        if let Some(mut tr) = obj.obj(super::TOOL_RESULT) {
                            if let Some(mut inner) = tr.arr(keys::CONTENT) {
                                for (block_index, inner_block) in content.iter().enumerate() {
                                    let _block_origin =
                                        crate::codec::drops::child_scope(block_index);
                                    match inner_block {
                                        b @ crate::codec::ir::IrBlock::Text { text, .. } => {
                                            if let Some(sr) = b.as_search_result() {
                                                super::write_bedrock_search_result_into(
                                                    &sr,
                                                    inner.item(),
                                                );
                                            } else {
                                                let mut o = inner.obj();
                                                o.str(keys::TEXT, text);
                                                o.close();
                                            }
                                        }
                                        crate::codec::ir::IrBlock::HostedToolRecord { .. } => {
                                            crate::codec::drops::writer_drop!(
                                                crate::codec::drops::HOSTED_TOOL,
                                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                                [],
                                                "dropping a hosted tool record inside a Bedrock toolResult: \
                                                 Converse has no form for it"
                                            );
                                        }
                                        crate::codec::ir::IrBlock::Json(value) => {
                                            let mut o = inner.obj();
                                            if let Some(slot) = o.key(keys::JSON) {
                                                super::write_ir_json_into(value, slot);
                                            }
                                            o.close();
                                        }
                                        crate::codec::ir::IrBlock::Image { source, .. } => {
                                            if let Some(image) = ConverseImage::project(source) {
                                                let mut o = inner.obj();
                                                if let Some(slot) = o.key(keys::IMAGE) {
                                                    image.write(slot, &mut scratch);
                                                }
                                                o.close();
                                            }
                                        }
                                        crate::codec::ir::IrBlock::ToolUse {
                                            id,
                                            name,
                                            input,
                                            ..
                                        } => {
                                            let mut o = inner.obj();
                                            if let Some(mut j) = o.obj(keys::JSON) {
                                                j.canon(keys::INPUT, input.canon());
                                                j.str(keys::NAME, name);
                                                j.str(super::TOOL_USE_ID, id);
                                                j.close();
                                            }
                                            o.close();
                                        }
                                        crate::codec::ir::IrBlock::ToolResult {
                                            tool_use_id,
                                            is_error,
                                            ..
                                        } => {
                                            let mut o = inner.obj();
                                            if let Some(mut j) = o.obj(keys::JSON) {
                                                j.bool("isError", *is_error);
                                                j.str(super::TOOL_USE_ID, tool_use_id);
                                                j.close();
                                            }
                                            o.close();
                                        }
                                        crate::codec::ir::IrBlock::Thinking { .. } => {
                                            crate::codec::drops::writer_drop!(
                                                crate::codec::drops::THINKING,
                                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                                [],
                                                "dropping non-representable Thinking block inside a Bedrock toolResult"
                                            );
                                        }
                                        crate::codec::ir::IrBlock::Media {
                                            kind,
                                            source,
                                            name,
                                            citations,
                                            context,
                                            ..
                                        } => {
                                            let mut mb = Vec::new();
                                            if write_bedrock_media_content_block_into(
                                                *kind,
                                                source,
                                                name.as_deref(),
                                                *citations,
                                                context.as_deref(),
                                                &mut mb,
                                            ) {
                                                inner.item().extend_from_slice(&mb);
                                            }
                                        }
                                    }
                                }
                                inner.close();
                            }
                            tr.str(keys::STATUS, status_str);
                            tr.str(super::TOOL_USE_ID, tool_use_id);
                            tr.close();
                        }
                        obj.close();
                        content_items.push(item);
                    }
                    crate::codec::ir::IrBlock::Image { source, .. } => {
                        if let Some(image) = ConverseImage::project(source) {
                            let mut item = Vec::new();
                            let mut obj = Obj::open(&mut item);
                            if let Some(slot) = obj.key(keys::IMAGE) {
                                image.write(slot, &mut scratch);
                            }
                            obj.close();
                            content_items.push(item);
                        }
                    }
                    crate::codec::ir::IrBlock::Thinking {
                        text,
                        signature,
                        redacted,
                        signature_origin,
                        ..
                    } => {
                        let foreign = matches!(
                            signature_origin,
                            Some(
                                crate::codec::ir::IrSignatureOrigin::Gemini
                                    | crate::codec::ir::IrSignatureOrigin::OpenAi
                            )
                        );
                        if foreign && signature.is_some() {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::THINKING,
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [origin = ?signature_origin, ],
                                "dropping a reasoning signature on Bedrock egress: another model \
                                 family minted it"
                            );
                        }
                        let sig = if foreign { None } else { signature.as_deref() };
                        let mut item = Vec::new();
                        write_bedrock_reasoning_block_into(text, sig, *redacted, &mut item);
                        content_items.push(item);
                    }
                    crate::codec::ir::IrBlock::Media {
                        kind,
                        source,
                        name,
                        citations,
                        context,
                        ..
                    } => {
                        let mut item = Vec::new();
                        if write_bedrock_media_content_block_into(
                            *kind,
                            source,
                            name.as_deref(),
                            *citations,
                            context.as_deref(),
                            &mut item,
                        ) {
                            content_items.push(item);
                        }
                    }
                    crate::codec::ir::IrBlock::Json(_)
                    | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
                }

                if let Some(cc) = block_cache_control
                    .filter(|_| emit_inline_message_cache && content_items.len() > written_before)
                {
                    let mut cp = Vec::new();
                    write_bedrock_cache_point_into(cc, &mut cp);
                    content_items.push(cp);
                }
            }

            if let Some(for_this_msg) = markers_by_message.remove(&(msg_idx as u64)) {
                splice_raw_markers(&mut content_items, for_this_msg);
            }

            if !msg.content.is_empty() {
                if content_items.is_empty() {
                    dropped_nonempty_turn = true;
                    continue;
                }
                wrote_nonempty_turn = true;
            }

            if let Some((_, prev_items)) = msgs.last_mut().filter(|(r, _)| *r == role_str) {
                prev_items.extend(content_items);
                continue;
            }

            if content_items.is_empty() {
                content_items.push(b"{\"text\":\"\"}".to_vec());
            }
            msgs.push((role_str, content_items));
        }

        if req.reasoning.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::REASONING,
                &crate::codec::diagnostics::IR_DROP_REASONING,
                [],
                "dropping cross-protocol reasoning/thinking ask on Bedrock egress: no Bedrock \
                 Converse mapping, as in 1.5.5"
            );
        }

        let mut inf_record = crate::codec::carry::Record::new();
        let mut rest = crate::codec::json::Extra::new();
        crate::codec::carry::write_fields_split(
            super::map::REQUEST,
            req,
            crate::codec::carry::Egress { thinking: false },
            &mut rest,
            Some((super::INFERENCE_CONFIG, &mut inf_record)),
            &mut scratch,
        );
        if let Some(max_tokens) = req.max_tokens {
            inf_record.insert(
                super::MAX_TOKENS_CAMEL,
                crate::codec::carry::Member::Num(NumOut::U64(u64::from(max_tokens))),
            );
        }

        let extra_obj_raw = |key: &str, scratch: &mut Scratch| {
            req.extra
                .get(key)
                .filter(|v| v.is_object())
                .map(|v| legacy::raw(v, scratch))
        };
        let extra_inf_raw = extra_obj_raw(super::INFERENCE_CONFIG, &mut scratch);
        let extra_out_cfg_raw = extra_obj_raw(super::OUTPUT_CONFIG_CAMEL, &mut scratch);
        let extra_tool_cfg_raw = extra_obj_raw(keys::TOOL_CONFIG, &mut scratch);
        let extra_addl_raw = extra_obj_raw(super::ADDITIONAL_MODEL_REQUEST_FIELDS, &mut scratch);

        let has_extra_text_format = req
            .extra
            .get(super::OUTPUT_CONFIG_CAMEL)
            .and_then(|v| v.as_object())
            .is_some_and(|m| m.contains_key(super::TEXT_FORMAT));
        let mut text_format_buf = Vec::new();
        let emit_text_format = if let Some(rf) = &req.response_format {
            match super::bedrock_text_format_representable(rf) {
                _ if has_extra_text_format => false,
                true if caps.native_structured_output => {
                    let mut tmp = Vec::new();
                    super::write_bedrock_text_format_into(rf, &mut text_format_buf, &mut tmp)
                }
                true => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::RESPONSE_FORMAT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [parameter = keys::RESPONSE_FORMAT,],
                        "dropping response_format on Bedrock egress: the lane does not declare \
                         native structured outputs (`native_structured_output`), and Converse \
                         rejects `outputConfig.textFormat` on a model without them"
                    );
                    false
                }
                false => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::RESPONSE_FORMAT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [parameter = keys::RESPONSE_FORMAT,],
                        "dropping response_format on Bedrock egress: Converse's \
                         `outputConfig.textFormat` models only a JSON schema, and this directive \
                         carries none (schema-less JSON mode or plain text)"
                    );
                    false
                }
            }
        } else {
            false
        };

        // The allow-list as a set: every tool is looked up in it.
        let allowed = req.allowed_tools.as_ref().map(|names| {
            let mut listed: foldhash::HashSet<&str> = foldhash::HashSet::default();
            for name in names {
                listed.insert(name.as_str());
            }
            listed
        });
        let is_sent = |t: &&crate::codec::ir::IrTool| {
            allowed
                .as_ref()
                .is_none_or(|names| names.contains(t.name.as_str()))
        };
        let replace_extra_tools = req.allowed_tools.is_some() || !req.tools.is_empty();
        let sent_tools: Vec<&crate::codec::ir::IrTool> = req.tools.iter().filter(is_sent).collect();
        let extra_tool_cfg_has_tools = !replace_extra_tools
            && req
                .extra
                .get(keys::TOOL_CONFIG)
                .and_then(|v| v.as_object())
                .is_some_and(|m| m.contains_key(keys::TOOLS));
        let emit_tool_config = !sent_tools.is_empty() || extra_tool_cfg_has_tools;

        let mut tool_choice_buf = Vec::new();
        let emit_tool_choice = if emit_tool_config {
            if let Some(tc) = &req.tool_choice {
                if write_bedrock_tool_choice_into(tc, &mut tool_choice_buf) {
                    true
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TOOL_CHOICE,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping tool_choice=None: Bedrock Converse has no 'do not call a tool' \
                         directive, so toolChoice is omitted and the backend may still call a tool"
                    );
                    false
                }
            } else {
                false
            }
        } else {
            if req.tool_choice.is_some() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOL_CHOICE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping tool_choice with no accompanying tools: Bedrock Converse rejects a \
                     toolConfig whose toolChoice has no tools array, so it is omitted"
                );
            }
            false
        };

        if req.parallel_tool_calls.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::PARALLEL_TOOL_CALLS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping parallel_tool_calls on Bedrock egress: Converse has no parallelism \
                 control, so the backend's default parallelism applies"
            );
        }

        let request_metadata = req
            .metadata
            .as_deref()
            .filter(|_| !req.extra.contains_key(super::FIELD_REQUEST_METADATA))
            .map(super::filter_bedrock_request_metadata)
            .filter(|m| !m.is_empty());

        crate::codec::carry::warn_drops(
            super::map::REQUEST,
            super::map::CONTROLS,
            Some(&super::map::DROP_WARN),
            req,
        );
        crate::codec::dialect::warn_dropped(
            req.hosted_tools.iter().map(|h| h.kind_str()),
            &super::map::DROP_WARN,
        );

        for (key, value) in &req.extra {
            if key == super::INFERENCE_CONFIG
                || key == keys::TOOL_CONFIG
                || key == super::OUTPUT_CONFIG_CAMEL
                || key == super::ADDITIONAL_MODEL_REQUEST_FIELDS
                || key == CACHE_POINTS_SENTINEL
                || key == GUARD_CONTENT_SENTINEL
                || key == DOC_VIDEO_SENTINEL
                || key == TOP_K_CAMEL_SENTINEL
            {
                continue;
            }
            rest.insert(
                std::borrow::Cow::Owned(key.clone()),
                legacy::raw(value, &mut scratch),
            );
        }

        if let Some(lane) = lane {
            for key in crate::codec::wire_shim::ROUTER_SHIM_KEYS {
                rest.remove(*key);
            }
            if crate::codec::decl_of(lane.egress).is_some_and(|decl| decl.has_model_in_url) {
                rest.remove("stream");
            }
        }

        let empty_raw = crate::codec::json::RawJson::empty_object();
        let non_empty_raw = |raw: &Option<crate::codec::json::RawJson>| {
            raw.as_ref().is_some_and(|r| r.canon().bytes() != b"{}")
        };

        let mut obj = Obj::open_over_extra(out, &rest, &[], Clash::RestWins);

        if req.top_k.is_some() || non_empty_raw(&extra_addl_raw) {
            let over = extra_addl_raw.as_ref().unwrap_or(&empty_raw);
            if let Some(mut addl) = obj.obj_over(
                super::ADDITIONAL_MODEL_REQUEST_FIELDS,
                over.canon(),
                &[],
                Clash::FixedWins,
            ) {
                if let Some(top_k) = req.top_k {
                    let key = if req.extra.contains_key(TOP_K_CAMEL_SENTINEL) {
                        super::TOP_K_CAMEL
                    } else {
                        super::TOP_K
                    };
                    addl.u64(key, u64::from(top_k));
                }
                addl.close();
            }
        }

        if !inf_record.is_empty() || non_empty_raw(&extra_inf_raw) {
            let over = extra_inf_raw.as_ref().unwrap_or(&empty_raw);
            if let Some(mut inf) =
                obj.obj_over(super::INFERENCE_CONFIG, over.canon(), &[], Clash::FixedWins)
            {
                for (key, member) in &inf_record {
                    member.write_to(&mut inf, key);
                }
                inf.close();
            }
        }

        if !msgs.is_empty() {
            if let Some(mut messages_arr) = obj.arr(keys::MESSAGES) {
                for (role_str, items) in &msgs {
                    let mut m = messages_arr.obj();
                    if let Some(mut content) = m.arr(keys::CONTENT) {
                        for item in items {
                            content.item().extend_from_slice(item);
                        }
                        content.close();
                    }
                    m.str(keys::ROLE, role_str);
                    m.close();
                }
                messages_arr.close();
            }
        }

        if emit_text_format || non_empty_raw(&extra_out_cfg_raw) {
            let over = extra_out_cfg_raw.as_ref().unwrap_or(&empty_raw);
            if let Some(mut oc) = obj.obj_over(
                super::OUTPUT_CONFIG_CAMEL,
                over.canon(),
                &[],
                Clash::RestWins,
            ) {
                if emit_text_format {
                    if let Some(slot) = oc.key(super::TEXT_FORMAT) {
                        slot.extend_from_slice(&text_format_buf);
                    }
                }
                oc.close();
            }
        }

        if let Some(meta) = &request_metadata {
            if let Some(mut m) = obj.obj(super::FIELD_REQUEST_METADATA) {
                for (k, v) in meta {
                    m.str(k, v);
                }
                m.close();
            }
        }

        if !system_items.is_empty() {
            if let Some(mut sys) = obj.arr(keys::SYSTEM) {
                for item in &system_items {
                    sys.item().extend_from_slice(item);
                }
                sys.close();
            }
        }

        if emit_tool_config {
            let over = extra_tool_cfg_raw.as_ref().unwrap_or(&empty_raw);
            let skip: &[&str] = if replace_extra_tools {
                &[super::TOOL_CHOICE_CAMEL, keys::TOOLS]
            } else {
                &[super::TOOL_CHOICE_CAMEL]
            };
            if let Some(mut tc) =
                obj.obj_over(keys::TOOL_CONFIG, over.canon(), skip, Clash::FixedWins)
            {
                if emit_tool_choice {
                    if let Some(slot) = tc.key(super::TOOL_CHOICE_CAMEL) {
                        slot.extend_from_slice(&tool_choice_buf);
                    }
                }
                if !sent_tools.is_empty() {
                    if let Some(mut tools_arr) = tc.arr(keys::TOOLS) {
                        for tool in &sent_tools {
                            let mut tool_obj = tools_arr.obj();
                            if let Some(mut spec) = tool_obj.obj(super::TOOL_SPEC) {
                                if let Some(desc) = &tool.description {
                                    spec.str(keys::DESCRIPTION, desc);
                                }
                                if let Some(mut schema) = spec.obj(super::INPUT_SCHEMA_CAMEL) {
                                    schema.canon(keys::JSON, tool.input_schema.canon());
                                    schema.close();
                                }
                                spec.str(keys::NAME, &tool.name);
                                if let Some(strict) = tool.strict {
                                    spec.bool(keys::STRICT, strict);
                                }
                                spec.close();
                            }
                            tool_obj.close();

                            if let Some(cc) = &tool.cache_control {
                                write_bedrock_cache_point_into(cc, tools_arr.item());
                            }
                        }
                        tools_arr.close();
                    }
                }
                tc.close();
            }
        }

        obj.close();
        dropped_nonempty_turn && !wrote_nonempty_turn
    }
}

/// Splice captured sentinel marker blocks (`{"i": idx, "block": ...}`) as canonical JSON bytes
/// into `items` at their original indices, preserving stash order on ties.
fn splice_raw_markers<'v>(
    items: &mut Vec<Vec<u8>>,
    entries: impl IntoIterator<Item = &'v serde_json::Value>,
) {
    let mut pending: std::collections::BTreeMap<(usize, usize), Vec<u8>> =
        std::collections::BTreeMap::new();
    for entry in entries {
        let Some(idx) = entry.get(keys::I).and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(block) = entry.get(keys::BLOCK) else {
            continue;
        };
        let mut bytes = Vec::new();
        crate::codec::json::write_into(&mut bytes, block);
        let seq = pending.len();
        pending.insert((idx as usize, seq), bytes);
    }
    for ((idx, _), bytes) in pending {
        let at = idx.min(items.len());
        items.insert(at, bytes);
    }
}

/// Borrow the image projection before opening an array element, so a refused image writes no
/// placeholder. These are the same source forms accepted by the Converse request writer.
struct ConverseImage<'a> {
    format: Option<std::borrow::Cow<'a, str>>,
    bytes: Option<&'a str>,
    vendor: Option<&'a crate::codec::ir::IrJson>,
}

impl<'a> ConverseImage<'a> {
    fn project(source: &'a crate::codec::ir::IrImageSource) -> Option<Self> {
        match source {
            crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
                let format = match value.canon() {
                    Some(canon) => canon
                        .raw()
                        .member(keys::FORMAT)
                        .and_then(crate::codec::wire::Json::text),
                    None => value
                        .tree()
                        .get(keys::FORMAT)
                        .and_then(|f| f.as_str())
                        .map(std::borrow::Cow::Borrowed),
                };
                Some(Self {
                    format: format.filter(|s| !s.is_empty()),
                    bytes: None,
                    vendor: Some(value),
                })
            }
            crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
                let Some(format) = crate::codec::ir::image_subtype_if_supported(media_type) else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::IMAGE,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [media_type = %media_type, ],
                        "dropping image block on Bedrock egress: media_type is not one of \
                         image/{{png,jpeg,gif,webp}}, Bedrock Converse's ImageFormat union"
                    );
                    return None;
                };
                Some(Self {
                    format: Some(std::borrow::Cow::Borrowed(format)),
                    bytes: Some(data),
                    vendor: None,
                })
            }
            crate::codec::ir::IrImageSource::Url(_)
            | crate::codec::ir::IrImageSource::UrlWithMime { .. }
            | crate::codec::ir::IrImageSource::Vendor { .. } => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::IMAGE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping image with no Bedrock Converse projection (URL or foreign vendor ref)"
                );
                None
            }
        }
    }

    /// The vendor source's `s3Location`, copied as the plane spells it (`{}` when it cannot be read).
    fn write_s3(&self, out: &mut Vec<u8>, scratch: &mut Scratch) {
        let kept = match self.vendor {
            None => false,
            Some(vendor) => match vendor.canon() {
                Some(canon) => canon
                    .raw()
                    .member(S3_LOCATION)
                    .is_some_and(|s3| crate::codec::wire::respell(s3, out, scratch)),
                None => {
                    // A bridged tree: its member is written, checked and re-spelled as before.
                    let mut text = core::mem::take(&mut scratch.text);
                    text.clear();
                    if let Some(s3) = vendor.tree().get(S3_LOCATION) {
                        legacy::write_into(&mut text, s3);
                    }
                    let kept = crate::codec::wire::document(&text)
                        .is_ok_and(|raw| crate::codec::wire::respell(raw, out, scratch));
                    scratch.text = text;
                    kept
                }
            },
        };
        if !kept {
            Obj::open(out).close();
        }
    }

    fn write(&self, out: &mut Vec<u8>, scratch: &mut Scratch) {
        let mut image = Obj::open(out);
        if let Some(format) = self.format.as_deref() {
            image.str(keys::FORMAT, format);
        }
        if let Some(mut source) = image.obj(keys::SOURCE) {
            if let Some(bytes) = self.bytes {
                source.str(keys::BYTES, bytes);
            } else if let Some(out) = source.key(S3_LOCATION) {
                self.write_s3(out, scratch);
            }
            source.close();
        }
        image.close();
    }
}

fn write_served_tier(obj: &mut Obj<'_, '_>, usage: &crate::codec::ir::IrUsage) {
    if let Some(word) = usage
        .detail
        .service_tier
        .as_deref()
        .and_then(|tier| crate::codec::carry::word_out(super::map::WORDS_SERVICE_TIER, tier))
    {
        if let Some(mut tier) = obj.obj(super::SERVICE_TIER_CAMEL) {
            tier.str(keys::TYPE, word);
            tier.close();
        }
    }
}

/// Exact token counts and the cache split, emitted in member order. Optional cache members
/// retain their exact-count override even when the compatibility counter is absent.
fn write_usage(out: &mut Vec<u8>, usage: &crate::codec::ir::IrUsage) {
    let mut obj = Obj::open(out);
    if usage.detail.cache_creation_1h_input_tokens.is_some()
        || usage.detail.cache_creation_5m_input_tokens.is_some()
    {
        if let Some(mut details) = obj.arr(super::CACHE_DETAILS) {
            for (ttl, count) in [
                (
                    super::CACHE_TTL_1H,
                    usage.detail.cache_creation_1h_input_tokens,
                ),
                (
                    super::CACHE_TTL_5M,
                    usage.detail.cache_creation_5m_input_tokens,
                ),
            ] {
                if let Some(count) = count {
                    let mut detail = details.obj();
                    detail.u64(super::INPUT_TOKENS_CAMEL, count);
                    detail.str(super::TTL, ttl);
                    detail.close();
                }
            }
            details.close();
        }
    }
    for (field, class, count) in [
        (
            super::CACHE_READ_INPUT_TOKENS,
            "cache_read",
            usage.cache_read_input_tokens,
        ),
        (
            super::CACHE_WRITE_INPUT_TOKENS,
            "cache_write",
            usage.cache_creation_input_tokens,
        ),
    ] {
        let exact = usage
            .detail
            .exact_counts
            .as_ref()
            .and_then(|counts| counts.get(class));
        if let Some(exact) = exact {
            if let Some(out) = obj.key(field) {
                crate::codec::json::write_into(out, exact);
            }
        } else if let Some(count) = count {
            obj.num(field, usage.wire_count_out(class, count));
        }
    }
    obj.num(
        super::INPUT_TOKENS_CAMEL,
        usage.wire_count_out("input", usage.input_tokens),
    );
    obj.num(
        super::OUTPUT_TOKENS_CAMEL,
        usage.wire_count_out("output", usage.output_tokens),
    );
    obj.num(
        super::TOTAL_TOKENS_CAMEL,
        usage.wire_total_out(
            &["input", "output", "cache_read", "cache_write"],
            converse_total_tokens(usage),
        ),
    );
    obj.close();
}
