use super::*;
use crate::codec::wire::{Arr, Clash, Obj};

impl ProtocolWriter for CohereWriter {
    fn set_translate_cap(&self, cap: usize) {
        self.stream.lock().translate_cap = cap;
    }

    fn upstream_path(&self) -> &str {
        PATH_UPSTREAM
    }

    /// The typed request slots Cohere v2 `/chat` has no form for:
    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        _caps: &crate::codec::egress_prep::LaneCaps,
        out: &mut Vec<&'static str>,
    ) {
        out.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name)
                .chain(req.hosted_tools.iter().map(|h| h.kind_str())),
        );
    }

    #[cfg(test)]
    fn write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        _caps: &crate::codec::egress_prep::LaneCaps,
    ) -> serde_json::Value {
        let mut out = Vec::new();
        self.write_request_bytes(req, None, &mut out);
        legacy::parse::<serde_json::Value>(&out).unwrap_or_default()
    }

    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        self.write_response_events(host, ev).into_iter().next()
    }

    #[cfg(test)]
    fn write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Vec<(String, serde_json::Value)> {
        let mut frames = Frames::default();
        match self.write_response_frames(host, ev, &mut frames) {
            Ok(()) => frames
                .iter()
                .map(|(event, data)| {
                    (
                        event.to_owned(),
                        legacy::parse::<serde_json::Value>(data).unwrap_or_default(),
                    )
                })
                .collect(),
            Err(err) => {
                if matches!(ev, IrStreamEvent::MessageStart { .. }) {
                    vec![(String::new(), self.failure_tree(host))]
                } else {
                    let mut fallback = Frames::default();
                    let _ =
                        self.write_response_frames(host, &IrStreamEvent::Error(err), &mut fallback);
                    fallback
                        .iter()
                        .map(|(event, data)| {
                            (
                                event.to_owned(),
                                legacy::parse::<serde_json::Value>(data).unwrap_or_default(),
                            )
                        })
                        .collect()
                }
            }
        }
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        self.try_write_response(host, resp)
            .unwrap_or_else(|_| self.failure_tree(host))
    }

    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        let mut frames = Frames::default();
        self.write_response_frames(host, ev, &mut frames)?;
        Ok(frames
            .iter()
            .map(|(event, data)| {
                (
                    event.to_owned(),
                    legacy::parse::<serde_json::Value>(data).unwrap_or_default(),
                )
            })
            .collect())
    }

    #[cfg(test)]
    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        let mut out = Vec::new();
        self.write_response_bytes(host, resp, &mut out)?;
        Ok(legacy::parse::<serde_json::Value>(&out).unwrap_or_default())
    }

    #[cfg(test)]
    fn try_write_request_contract(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        _caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<Option<Value>, IrError> {
        let mut out = Vec::new();
        self.write_request_bytes(req, None, &mut out);
        Ok(crate::codec::json::parse::<Value>(&out).ok())
    }

    #[cfg(test)]
    fn try_write_response_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Option<Value>, IrError> {
        let mut out = Vec::new();
        self.write_response_bytes(host, resp, &mut out)?;
        Ok(crate::codec::json::parse::<Value>(&out).ok())
    }

    /// NATIVE Cohere v2 error envelope. The Cohere v2 chat API conveys the error *category* via the
    /// HTTP status (400/401/404/429/5xx) and carries only a human-readable `{"message": <detail>}`
    /// body — it has no typed `error.type`/`code` field the way OpenAI/Anthropic do.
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
        legacy::parse::<serde_json::Value>(&out).unwrap_or_default()
    }

    fn write_request_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        let mark = out.len();
        self.write_request_bytes(req, Some(lane), out);
        if busbar_plugin_sdk::spans::exceeds_max_depth(
            &out[mark..],
            crate::codec::json::MAX_JSON_DEPTH,
        ) {
            out.truncate(mark);
            return Err(WriteRefusal::Unencodable);
        }
        Ok(())
    }

    fn write_response_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        _metrics: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        let mark = out.len();
        self.write_response_bytes(host, resp, out)
            .map_err(WriteRefusal::Ir)?;
        if busbar_plugin_sdk::spans::exceeds_max_depth(
            &out[mark..],
            crate::codec::json::MAX_JSON_DEPTH,
        ) {
            out.truncate(mark);
            return Err(WriteRefusal::Unencodable);
        }
        Ok(())
    }

    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError> {
        use crate::codec::wire::Obj;
        match ev {
            IrStreamEvent::MessageStart { role, id, .. } => {
                self.begin_stream();
                let cohere_role = match role {
                    crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                    crate::codec::ir::IrRole::System
                    | crate::codec::ir::IrRole::User
                    | crate::codec::ir::IrRole::Tool => return Ok(()),
                };
                let id = self.carried_stream_id(|| {
                    id.clone()
                        .filter(|id| !id.is_empty())
                        .map(Ok)
                        .unwrap_or_else(|| synthesize_cohere_id(host))
                })?;
                out.push("", |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(mut delta) = root.obj(keys::DELTA) {
                        if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                            msg.str(keys::ROLE, cohere_role);
                            msg.close();
                        }
                        delta.close();
                    }
                    root.str(keys::ID, &id);
                    root.str(keys::TYPE, ET_MESSAGE_START);
                    root.close();
                });
            }
            IrStreamEvent::BlockStart {
                index,
                block,
                refusal: _,
            } => match block {
                crate::codec::ir::IrBlockMeta::Text => {
                    let wire_index = self.mark_text_open(*index);
                    out.push("", |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut delta) = root.obj(keys::DELTA) {
                            if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                if let Some(mut content) = msg.obj(keys::CONTENT) {
                                    content.str(keys::TEXT, "");
                                    content.str(keys::TYPE, keys::TEXT);
                                    content.close();
                                }
                                msg.close();
                            }
                            delta.close();
                        }
                        root.u64(keys::INDEX, wire_index as u64);
                        root.str(keys::TYPE, ET_CONTENT_START);
                        root.close();
                    });
                }
                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    if id.is_empty() || name.is_empty() {
                        return Err(response_projection_error());
                    }
                    let wire_index = self.mark_tool_open(*index);
                    out.push("", |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut delta) = root.obj(keys::DELTA) {
                            if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                if let Some(mut tc) = msg.obj(keys::TOOL_CALLS) {
                                    if let Some(mut func) = tc.obj(keys::FUNCTION) {
                                        func.str(keys::ARGUMENTS, "");
                                        func.str(keys::NAME, name);
                                        func.close();
                                    }
                                    tc.str(keys::ID, id);
                                    tc.str(keys::TYPE, keys::FUNCTION);
                                    tc.close();
                                }
                                msg.close();
                            }
                            delta.close();
                        }
                        root.u64(keys::INDEX, wire_index as u64);
                        root.str(keys::TYPE, ET_TOOL_CALL_START);
                        root.close();
                    });
                }
                crate::codec::ir::IrBlockMeta::Thinking { .. } => {
                    let wire_index = self.mark_text_open(*index);
                    out.push("", |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut delta) = root.obj(keys::DELTA) {
                            if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                if let Some(mut content) = msg.obj(keys::CONTENT) {
                                    content.str(keys::THINKING, "");
                                    content.str(keys::TYPE, keys::THINKING);
                                    content.close();
                                }
                                msg.close();
                            }
                            delta.close();
                        }
                        root.u64(keys::INDEX, wire_index as u64);
                        root.str(keys::TYPE, ET_CONTENT_START);
                        root.close();
                    });
                }
                crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => {}
            },
            IrStreamEvent::BlockDelta { index, delta } => {
                let ir_index = *index;
                if let crate::codec::ir::IrDelta::TextDelta(text) = delta {
                    self.record_citation_text(ir_index, text);
                }
                let wire_index = self.wire_index(ir_index);
                match delta {
                    crate::codec::ir::IrDelta::TextDelta(text) => {
                        out.push("", |buf| {
                            let mut root = Obj::open(buf);
                            if let Some(mut delta) = root.obj(keys::DELTA) {
                                if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                    if let Some(mut content) = msg.obj(keys::CONTENT) {
                                        content.str(keys::TEXT, text);
                                        content.close();
                                    }
                                    msg.close();
                                }
                                delta.close();
                            }
                            root.u64(keys::INDEX, wire_index as u64);
                            root.str(keys::TYPE, ET_CONTENT_DELTA);
                            root.close();
                        });
                    }
                    crate::codec::ir::IrDelta::InputJsonDelta(args) => {
                        out.push("", |buf| {
                            let mut root = Obj::open(buf);
                            if let Some(mut delta) = root.obj(keys::DELTA) {
                                if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                    if let Some(mut tc) = msg.obj(keys::TOOL_CALLS) {
                                        if let Some(mut func) = tc.obj(keys::FUNCTION) {
                                            func.str(keys::ARGUMENTS, args);
                                            func.close();
                                        }
                                        tc.close();
                                    }
                                    msg.close();
                                }
                                delta.close();
                            }
                            root.u64(keys::INDEX, wire_index as u64);
                            root.str(keys::TYPE, ET_TOOL_CALL_DELTA);
                            root.close();
                        });
                    }
                    crate::codec::ir::IrDelta::ThinkingDelta(text) => {
                        out.push("", |buf| {
                            let mut root = Obj::open(buf);
                            if let Some(mut delta) = root.obj(keys::DELTA) {
                                if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                    if let Some(mut content) = msg.obj(keys::CONTENT) {
                                        content.str(keys::THINKING, text);
                                        content.close();
                                    }
                                    msg.close();
                                }
                                delta.close();
                            }
                            root.u64(keys::INDEX, wire_index as u64);
                            root.str(keys::TYPE, ET_CONTENT_DELTA);
                            root.close();
                        });
                    }
                    crate::codec::ir::IrDelta::SignatureDelta(_)
                    | crate::codec::ir::IrDelta::RedactedReasoningDelta(_)
                    | crate::codec::ir::IrDelta::LogprobsDelta(_) => {}
                    crate::codec::ir::IrDelta::MediaDelta(block) => {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::block(block.kind_name()),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping generated media on Cohere streaming egress: no native media delta"
                        );
                    }
                    crate::codec::ir::IrDelta::CitationsDelta(cits) if !cits.is_empty() => {
                        if cits
                            .iter()
                            .any(|citation| !self.stream_citation_representable(ir_index, citation))
                        {
                            return Err(response_projection_error());
                        }
                        for c in cits.iter().filter(|c| !c.is_cohere_source_projection()) {
                            let span = self.citation_span(ir_index, c);
                            let Some(citation) = write_cohere_citation(c, span) else {
                                return Err(response_projection_error());
                            };
                            let Some(citation_index) = self.next_citation_index() else {
                                return Err(response_projection_error());
                            };
                            out.push("", |buf| {
                                let mut root = Obj::open(buf);
                                if let Some(mut delta) = root.obj(keys::DELTA) {
                                    if let Some(mut msg) = delta.obj(keys::MESSAGE) {
                                        if let Some(slot) = msg.key(keys::CITATIONS) {
                                            crate::codec::json::write_into(slot, &citation);
                                        }
                                        msg.close();
                                    }
                                    delta.close();
                                }
                                root.u64(keys::INDEX, citation_index as u64);
                                root.str(keys::TYPE, ET_CITATION_START);
                                root.close();
                            });
                            out.push("", |buf| {
                                let mut root = Obj::open(buf);
                                root.u64(keys::INDEX, citation_index as u64);
                                root.str(keys::TYPE, ET_CITATION_END);
                                root.close();
                            });
                        }
                    }
                    crate::codec::ir::IrDelta::CitationsDelta(_) => {}
                }
            }
            IrStreamEvent::BlockStop { index } => {
                let wire_index = self.wire_index(*index);
                let event_type = if self.take_tool_open(*index) {
                    Some(ET_TOOL_CALL_END)
                } else if self.take_text_open(*index) {
                    Some(ET_CONTENT_END)
                } else {
                    None
                };
                if let Some(event_type) = event_type {
                    out.push("", |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(keys::INDEX, wire_index as u64);
                        root.str(keys::TYPE, event_type);
                        root.close();
                    });
                }
            }
            IrStreamEvent::MessageDelta {
                stop_reason,
                usage,
                stop_sequence: _,
                stop_detail: _,
            } => {
                let cohere_finish_reason = stop_reason
                    .map(write_cohere_stop_reason)
                    .unwrap_or(COHERE_FINISH_COMPLETE);
                out.push("", |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(mut delta) = root.obj(keys::DELTA) {
                        delta.str(keys::FINISH_REASON, cohere_finish_reason);
                        if let Some(slot) = delta.key(keys::USAGE) {
                            put_cohere_usage(usage, slot);
                        }
                        delta.close();
                    }
                    root.str(keys::TYPE, ET_MESSAGE_END);
                    root.close();
                });
            }
            IrStreamEvent::MessageStop => {
                self.finish_stream();
            }
            IrStreamEvent::Error(err) => {
                self.finish_stream();
                let finish_reason = COHERE_FINISH_ERROR;
                if err.provider_signal.is_some() {
                    crate::codec::plane_warn!(
                        finish_reason,
                        "cohere: mid-stream error terminating with native message-end frame"
                    );
                }
                out.push("", |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(mut delta) = root.obj(keys::DELTA) {
                        delta.str(keys::FINISH_REASON, finish_reason);
                        if let Some(mut usage) = delta.obj(keys::USAGE) {
                            if let Some(mut tokens) = usage.obj(keys::TOKENS) {
                                tokens.u64(keys::INPUT_TOKENS, 0);
                                tokens.u64(keys::OUTPUT_TOKENS, 0);
                                tokens.close();
                            }
                            usage.close();
                        }
                        delta.close();
                    }
                    root.str(keys::TYPE, ET_MESSAGE_END);
                    root.close();
                });
            }
        }
        Ok(())
    }

    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _status: u16,
        _kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        let mut obj = crate::codec::wire::Obj::open(out);
        obj.str(keys::MESSAGE, message);
        obj.close();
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

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }
}

impl CohereWriter {
    /// The failure body as the plane's tree.
    #[cfg(test)]
    fn failure_tree(&self, host: &dyn crate::codec::cells::CodecHost) -> Value {
        let mut out = Vec::new();
        self.encoding_failure_into(host, &mut out);
        crate::codec::json::parse::<Value>(&out).unwrap_or_default()
    }

    /// Write the Cohere v2 `/chat` request body straight into `out` in sorted key order, with no
    /// intermediate DOM tree.
    fn write_request_bytes(
        &self,
        req: &crate::codec::ir::IrRequest,
        lane: Option<&EgressLane<'_>>,
        out: &mut Vec<u8>,
    ) {
        crate::codec::logprob_wire::drop_unrepresentable_ask(req, "cohere", true);

        let mut messages_buf = Vec::new();
        let mut documents: Vec<Vec<u8>> = Vec::new();
        {
            let mut messages_arr = Arr::open(&mut messages_buf);

            let mut system_text = String::new();
            let mut first_sys = true;
            for (block_index, b) in req.system.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(req.block_origins.system.get(block_index));
                if let crate::codec::ir::IrBlock::Text { text, .. } = b {
                    if !first_sys {
                        system_text.push('\n');
                    }
                    first_sys = false;
                    system_text.push_str(text);
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::block(b.kind_name()),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping non-text system block on Cohere egress: Cohere v2 system prompt carries text only"
                    );
                }
            }
            if !system_text.is_empty() {
                let mut m = messages_arr.obj();
                m.str(keys::CONTENT, &system_text);
                m.str(keys::ROLE, keys::SYSTEM);
                m.close();
            }

            for (message_index, msg) in req.messages.iter().enumerate() {
                let _message_origins = req
                    .block_origins
                    .messages
                    .get(message_index)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                let role_str = match msg.role {
                    crate::codec::ir::IrRole::System => keys::SYSTEM,
                    crate::codec::ir::IrRole::User => keys::USER,
                    crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                    crate::codec::ir::IrRole::Tool => keys::TOOL,
                };

                let assistant = msg.role == crate::codec::ir::IrRole::Assistant;
                let has_tool_calls = assistant
                    && msg
                        .content
                        .iter()
                        .any(|block| matches!(block, crate::codec::ir::IrBlock::ToolUse { .. }));
                let mut tool_plan = String::new();
                let mut parts_buf = Vec::new();
                let mut has_image = false;
                let mut has_thinking = false;
                let documents_before = documents.len();
                {
                    let mut parts = Arr::open(&mut parts_buf);
                    for (block_index, b) in msg.content.iter().enumerate() {
                        let _block_origin =
                            crate::codec::drops::block_scope(_message_origins.get(block_index));

                        match b {
                            crate::codec::ir::IrBlock::Text { text, .. } => {
                                let mut p = parts.obj();
                                p.str(keys::TEXT, text);
                                p.str(keys::TYPE, keys::TEXT);
                                p.close();
                            }

                            crate::codec::ir::IrBlock::Thinking {
                                text,
                                redacted: false,
                                ..
                            } if assistant && !text.is_empty() => {
                                if has_tool_calls {
                                    tool_plan.push_str(text);
                                } else {
                                    has_thinking = true;
                                    let mut p = parts.obj();
                                    p.str(keys::THINKING, text);
                                    p.str(keys::TYPE, keys::THINKING);
                                    p.close();
                                }
                            }

                            crate::codec::ir::IrBlock::Image { .. }
                                if msg.role != crate::codec::ir::IrRole::User =>
                            {
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::IMAGE,
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [],
                                    "dropping image on Cohere egress: Cohere v2 image content is allowed only in user messages"
                                );
                            }

                            crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                                match super::super::ir_encode::image_url_from_ir(source) {
                                    Some(url) => {
                                        has_image = true;
                                        let mut p = parts.obj();
                                        if let Some(mut image_url) = p.obj(keys::IMAGE_URL) {
                                            if let Some(d) = detail {
                                                image_url.str(keys::DETAIL, d.as_str());
                                            }
                                            image_url.str(keys::URL, &url);
                                            image_url.close();
                                        }
                                        p.str(keys::TYPE, keys::IMAGE_URL);
                                        p.close();
                                    }
                                    None => crate::codec::drops::writer_drop!(
                                        crate::codec::drops::IMAGE,
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [],
                                        "dropping unresolvable vendor-scoped image reference on Cohere \
                                         egress: a file_id / s3Location has no cross-vendor analog"
                                    ),
                                }
                            }

                            crate::codec::ir::IrBlock::Media {
                                kind, source, name, ..
                            } => {
                                let mut doc_buf = Vec::new();
                                if *kind == crate::codec::ir::IrMediaKind::Document
                                    && write_cohere_document_into(
                                        source,
                                        name.as_deref(),
                                        &mut doc_buf,
                                    )
                                {
                                    documents.push(doc_buf);
                                } else {
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::block(kind.as_str()),
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [media_kind = kind.as_str(),],
                                        "dropping attachment on Cohere egress: Cohere v2 /chat message \
                                         content carries text and image parts only, and this attachment is \
                                         not a text document the request's `documents` can carry — it is NOT \
                                         emitted"
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                    parts.close();
                }

                let text_blocks: Vec<&str> = msg
                    .content
                    .iter()
                    .filter_map(|b| {
                        if let crate::codec::ir::IrBlock::Text { text, .. } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect();

                enum ContentOut<'a> {
                    None,
                    Text(&'a str),
                    Raw(&'a [u8]),
                }
                let content_out = match text_blocks.as_slice() {
                    _ if has_image || has_thinking => ContentOut::Raw(&parts_buf),
                    [] => {
                        if msg.role == crate::codec::ir::IrRole::User
                            && documents.len() > documents_before
                        {
                            ContentOut::Raw(b"[]")
                        } else {
                            ContentOut::None
                        }
                    }
                    [single] => ContentOut::Text(single),
                    _ => ContentOut::Raw(&parts_buf),
                };

                let has_tool_result = msg
                    .content
                    .iter()
                    .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolResult { .. }));
                if msg.role == crate::codec::ir::IrRole::Tool || has_tool_result {
                    let carrier_is_user = msg.role == crate::codec::ir::IrRole::User;
                    let fold_text_into_tool = !carrier_is_user;
                    let mut emitted_tool_result = false;
                    for (block_index, block) in msg.content.iter().enumerate() {
                        let _block_origin =
                            crate::codec::drops::block_scope(_message_origins.get(block_index));

                        if let crate::codec::ir::IrBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } = block
                        {
                            let mut text_run = String::new();
                            if fold_text_into_tool && !emitted_tool_result {
                                for text in &text_blocks {
                                    text_run.push_str(text);
                                }
                            }
                            let mut tool_parts_buf = Vec::new();
                            let mut has_parts = false;
                            {
                                let mut parts = Arr::open(&mut tool_parts_buf);
                                for (child_index, b) in content.iter().enumerate() {
                                    let _block_origin =
                                        crate::codec::drops::child_scope(child_index);

                                    match b {
                                        crate::codec::ir::IrBlock::Text { text, .. } => {
                                            text_run.push_str(text);
                                        }
                                        crate::codec::ir::IrBlock::Json(v) => {
                                            if let Ok(text) = serde_json::to_string(v.tree()) {
                                                text_run.push_str(&text);
                                            }
                                        }
                                        crate::codec::ir::IrBlock::Media {
                                            kind,
                                            source,
                                            name,
                                            ..
                                        } => {
                                            let mut doc_buf = Vec::new();
                                            let wrote = match source {
                                                crate::codec::ir::IrImageSource::Vendor {
                                                    vendor,
                                                    value,
                                                } if *vendor == VENDOR_NAME => {
                                                    crate::codec::json::write_into(
                                                        &mut doc_buf,
                                                        value.tree(),
                                                    );
                                                    true
                                                }
                                                _ if *kind
                                                    == crate::codec::ir::IrMediaKind::Document =>
                                                {
                                                    write_cohere_document_into(
                                                        source,
                                                        name.as_deref(),
                                                        &mut doc_buf,
                                                    )
                                                }
                                                _ => false,
                                            };
                                            if wrote {
                                                if !text_run.is_empty() {
                                                    let mut p = parts.obj();
                                                    p.str(keys::TEXT, &text_run);
                                                    p.str(keys::TYPE, keys::TEXT);
                                                    p.close();
                                                    text_run.clear();
                                                }
                                                let mut p = parts.obj();
                                                if let Some(slot) = p.key(keys::DOCUMENT) {
                                                    slot.extend_from_slice(&doc_buf);
                                                }
                                                p.str(keys::TYPE, keys::DOCUMENT);
                                                p.close();
                                                has_parts = true;
                                            } else {
                                                let kind = kind.as_str();
                                                crate::codec::drops::writer_drop!(
                                                    crate::codec::drops::block(kind),
                                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                                    [media_kind = kind,],
                                                    "dropping attachment inside a tool result on Cohere egress: \
                                                     this source has no Cohere v2 document form"
                                                );
                                            }
                                        }
                                        _ => {
                                            crate::codec::drops::writer_drop!(
                                                crate::codec::drops::block(b.kind_name()),
                                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                                [],
                                                "dropping non-text block inside a tool result on Cohere egress: tool content carries text and native document parts only"
                                            );
                                        }
                                    }
                                }
                                if has_parts && !text_run.is_empty() {
                                    let mut p = parts.obj();
                                    p.str(keys::TEXT, &text_run);
                                    p.str(keys::TYPE, keys::TEXT);
                                    p.close();
                                }
                                parts.close();
                            }

                            let mut m = messages_arr.obj();
                            if has_parts {
                                if let Some(slot) = m.key(keys::CONTENT) {
                                    slot.extend_from_slice(&tool_parts_buf);
                                }
                            } else {
                                m.str(keys::CONTENT, &text_run);
                            }
                            m.str(keys::ROLE, keys::TOOL);
                            m.str(keys::TOOL_CALL_ID, tool_use_id);
                            m.close();
                            emitted_tool_result = true;
                        }
                    }
                    if carrier_is_user {
                        match content_out {
                            ContentOut::None => {}
                            ContentOut::Text(t) => {
                                let mut m = messages_arr.obj();
                                m.str(keys::CONTENT, t);
                                m.str(keys::ROLE, keys::USER);
                                m.close();
                            }
                            ContentOut::Raw(raw) => {
                                let mut m = messages_arr.obj();
                                if let Some(slot) = m.key(keys::CONTENT) {
                                    slot.extend_from_slice(raw);
                                }
                                m.str(keys::ROLE, keys::USER);
                                m.close();
                            }
                        }
                    } else if !emitted_tool_result && !text_blocks.is_empty() {
                        let joined = text_blocks.concat();
                        let mut m = messages_arr.obj();
                        m.str(keys::CONTENT, &joined);
                        m.str(keys::ROLE, keys::TOOL);
                        m.close();
                    }
                    continue;
                }

                let msg_citations = write_cohere_citations(&msg.content);
                let mut m = messages_arr.obj();
                if !msg_citations.is_empty() {
                    if let Some(mut list) = m.arr(keys::CITATIONS) {
                        for c in &msg_citations {
                            crate::codec::json::write_into(list.item(), c);
                        }
                        list.close();
                    }
                }
                match content_out {
                    ContentOut::None => {}
                    ContentOut::Text(t) => m.str(keys::CONTENT, t),
                    ContentOut::Raw(raw) => {
                        if let Some(slot) = m.key(keys::CONTENT) {
                            slot.extend_from_slice(raw);
                        }
                    }
                }
                m.str(keys::ROLE, role_str);
                if has_tool_calls {
                    if let Some(mut calls) = m.arr(keys::TOOL_CALLS) {
                        for (block_index, block) in msg.content.iter().enumerate() {
                            let _block_origin =
                                crate::codec::drops::block_scope(_message_origins.get(block_index));
                            if let crate::codec::ir::IrBlock::ToolUse {
                                id, name, input, ..
                            } = block
                            {
                                let mut call = calls.obj();
                                if let Some(mut func) = call.obj(keys::FUNCTION) {
                                    crate::codec::dialect::write_tool_arguments(
                                        &mut func,
                                        keys::ARGUMENTS,
                                        input,
                                    );
                                    func.str(keys::NAME, name);
                                    func.close();
                                }
                                call.str(keys::ID, id);
                                call.str(keys::TYPE, keys::FUNCTION);
                                call.close();
                            }
                        }
                        calls.close();
                    }
                }
                if !tool_plan.is_empty() {
                    m.str(TOOL_PLAN, &tool_plan);
                }
                m.close();
            }
            messages_arr.close();
        }

        let tools: Vec<&crate::codec::ir::IrTool> = match &req.allowed_tools {
            Some(names) => {
                // The allow-list as a set: every tool is looked up in it.
                let mut allowed: foldhash::HashSet<&str> = foldhash::HashSet::default();
                for name in names {
                    allowed.insert(name.as_str());
                }
                req.tools
                    .iter()
                    .filter(|t| allowed.contains(t.name.as_str()))
                    .collect()
            }
            None => req.tools.iter().collect(),
        };
        let strict_tools = {
            let mut iter = tools.iter().map(|t| t.strict);
            match iter.next() {
                Some(Some(first)) if iter.all(|s| s == Some(first)) => Some(first),
                _ => {
                    super::super::ir_encode::warn_dropped_tool_strict(
                        tools.iter().copied(),
                        VENDOR_NAME,
                    );
                    None
                }
            }
        };

        let tool_choice = if let Some(tc) = &req.tool_choice {
            if tools.is_empty() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOL_CHOICE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping tool_choice on Cohere egress: tool_choice has no accompanying tools \
                     (likely because the hosted tools that carried it were stripped on the \
                     cross-protocol seam)"
                );
                None
            } else {
                match tc {
                    crate::codec::ir::IrToolChoice::Required => Some(COHERE_TOOL_CHOICE_REQUIRED),
                    crate::codec::ir::IrToolChoice::Tool { name } => {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::TOOL_CHOICE,
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [tool = %name, ],
                            "dropping the targeted tool constraint on Cohere egress: tool_choice \
                             can require a tool but cannot select a particular function"
                        );
                        Some(COHERE_TOOL_CHOICE_REQUIRED)
                    }
                    crate::codec::ir::IrToolChoice::None => Some(COHERE_TOOL_CHOICE_NONE),
                    crate::codec::ir::IrToolChoice::Auto => None,
                }
            }
        } else {
            None
        };

        if req.parallel_tool_calls.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::PARALLEL_TOOL_CALLS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping parallel_tool_calls on Cohere egress: /v2/chat has no parallelism \
                 control, so the backend's default parallelism applies"
            );
        }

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

        let mut scratch = crate::codec::wire::Scratch::default();
        let mut rest = crate::codec::json::Extra::new();
        crate::codec::carry::write_fields_split(
            super::map::REQUEST,
            req,
            crate::codec::carry::Egress::default(),
            &mut rest,
            None,
            &mut scratch,
        );
        for (key, value) in &req.extra {
            if key == keys::DOCUMENTS && !documents.is_empty() {
                continue;
            }
            rest.insert(
                std::borrow::Cow::Owned(key.clone()),
                legacy::raw(value, &mut scratch),
            );
        }
        if let Some(lane) = lane {
            for dialect in crate::codec::DIALECTS {
                if let Some(key) = dialect.decl.array_stream_shim_key {
                    rest.remove(key);
                }
            }
            if lane.shape.names_model {
                rest.insert(
                    std::borrow::Cow::Borrowed(keys::MODEL),
                    crate::codec::json::RawJson::string(lane.model),
                );
            }
        }

        let mut obj = Obj::open_over_extra(out, &rest, &[], Clash::RestWins);
        if !documents.is_empty() {
            if let Some(mut docs) = obj.arr(keys::DOCUMENTS) {
                if let Some(existing) = req.extra.get(keys::DOCUMENTS).and_then(|v| v.as_array()) {
                    for item in existing {
                        crate::codec::json::write_into(docs.item(), item);
                    }
                }
                for doc in &documents {
                    docs.item().extend_from_slice(doc);
                }
                docs.close();
            }
        }
        if let Some(logprobs) = req.logprobs {
            obj.bool(keys::LOGPROBS, logprobs);
        }
        if let Some(max_tokens) = req.max_tokens {
            obj.u64(keys::MAX_TOKENS, u64::from(max_tokens));
        }
        if let Some(slot) = obj.key(keys::MESSAGES) {
            slot.extend_from_slice(&messages_buf);
        }
        if let Some(response_format) = &req.response_format {
            if let Some(slot) = obj.key(keys::RESPONSE_FORMAT) {
                write_cohere_response_format_into(response_format, slot);
            }
        }
        if req.stream {
            obj.bool(keys::STREAM, true);
        }
        if let Some(strict) = strict_tools {
            obj.bool(STRICT_TOOLS, strict);
        }
        if let Some(ask) = req.reasoning {
            if let Some(slot) = obj.key(keys::THINKING) {
                write_cohere_reasoning_into(
                    ask,
                    req.reasoning_budgets
                        .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS),
                    slot,
                );
            }
        }
        if let Some(tc) = tool_choice {
            obj.str(keys::TOOL_CHOICE, tc);
        }
        if !tools.is_empty() {
            if let Some(mut tools_arr) = obj.arr(keys::TOOLS) {
                for tool in &tools {
                    let mut tool_obj = tools_arr.obj();
                    if let Some(mut func) = tool_obj.obj(keys::FUNCTION) {
                        if let Some(desc) = &tool.description {
                            func.str(keys::DESCRIPTION, desc);
                        }
                        func.str(keys::NAME, &tool.name);
                        if !tool.input_schema.is_null() {
                            func.canon(keys::PARAMETERS, tool.input_schema.canon());
                        } else if let Some(p) = func.obj(keys::PARAMETERS) {
                            p.close();
                        }
                        func.close();
                    }
                    tool_obj.str(keys::TYPE, keys::FUNCTION);
                    tool_obj.close();
                }
                tools_arr.close();
            }
        }
        obj.close();
    }

    /// Write the whole buffered Cohere v2 response directly onto `out` in sorted key order.
    fn write_response_bytes(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        out: &mut Vec<u8>,
    ) -> Result<(), IrError> {
        use crate::codec::wire::Obj;
        let mut scratch = crate::codec::wire::Scratch::default();
        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));
            match block {
                crate::codec::ir::IrBlock::ToolUse {
                    id, name, input, ..
                } => {
                    let bad_arguments = input.canon().raw().str().is_some_and(|arguments| {
                        crate::codec::json::RawJson::capture_embedded(arguments, &mut scratch)
                            .is_none()
                    });
                    if id.is_empty() || name.is_empty() || bad_arguments {
                        return Err(response_projection_error());
                    }
                }
                crate::codec::ir::IrBlock::Text { citations, .. }
                    if citations
                        .iter()
                        .any(|citation| !citation_representable(citation)) =>
                {
                    return Err(response_projection_error());
                }
                _ => {}
            }
        }

        let cohere_finish_reason = resp
            .stop_reason
            .map(write_cohere_stop_reason)
            .unwrap_or(COHERE_FINISH_COMPLETE);

        if !resp.logprobs.is_empty() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::LOGPROBS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response logprobs on Cohere egress: a Cohere logprobs item needs the token \
                 ids, which the source dialect has no field for"
            );
        }

        let id = resp
            .id
            .clone()
            .filter(|id| !id.is_empty())
            .map(Ok)
            .unwrap_or_else(|| synthesize_cohere_id(host))?;

        let citations_arr = write_cohere_citations(&resp.content);
        let has_tool_calls = resp
            .content
            .iter()
            .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }));

        let mut root = Obj::open(out);
        root.str(keys::FINISH_REASON, cohere_finish_reason);
        root.str(keys::ID, &id);
        if let Some(mut msg) = root.obj(keys::MESSAGE) {
            if !citations_arr.is_empty() {
                if let Some(mut list) = msg.arr(keys::CITATIONS) {
                    for citation in &citations_arr {
                        crate::codec::json::write_into(list.item(), citation);
                    }
                    list.close();
                }
            }
            if let Some(mut content) = msg.arr(keys::CONTENT) {
                for (block_index, block) in resp.content.iter().enumerate() {
                    let _block_origin = crate::codec::drops::block_scope(
                        resp.block_origins.response.get(block_index),
                    );
                    match block {
                        crate::codec::ir::IrBlock::Text { text, .. } => {
                            let mut part = content.obj();
                            part.str(keys::TEXT, text);
                            part.str(keys::TYPE, keys::TEXT);
                            part.close();
                        }
                        crate::codec::ir::IrBlock::Thinking {
                            text,
                            redacted: false,
                            ..
                        } if !text.is_empty() => {
                            let mut part = content.obj();
                            part.str(keys::THINKING, text);
                            part.str(keys::TYPE, keys::THINKING);
                            part.close();
                        }
                        _ => {}
                    }
                }
                content.close();
            }
            msg.str(keys::ROLE, keys::ASSISTANT);
            if has_tool_calls {
                if let Some(mut calls) = msg.arr(keys::TOOL_CALLS) {
                    for block in &resp.content {
                        if let crate::codec::ir::IrBlock::ToolUse {
                            id, name, input, ..
                        } = block
                        {
                            let mut call = calls.obj();
                            if let Some(mut func) = call.obj(keys::FUNCTION) {
                                crate::codec::dialect::write_tool_arguments(
                                    &mut func,
                                    keys::ARGUMENTS,
                                    input,
                                );
                                func.str(keys::NAME, name);
                                func.close();
                            }
                            call.str(keys::ID, id);
                            call.str(keys::TYPE, keys::FUNCTION);
                            call.close();
                        }
                    }
                    calls.close();
                }
            }
            msg.close();
        }
        if let Some(ref model) = resp.model {
            root.str(keys::MODEL, model);
        }
        if let Some(slot) = root.key(keys::USAGE) {
            put_cohere_usage(&resp.usage, slot);
        }
        root.close();
        Ok(())
    }
}

/// Write a Cohere v2 `usage` object (`billed_units?`, `cached_tokens?`, `tokens`) directly onto
/// `out` in sorted key order, shared by buffered responses and streaming `message-end` frames.
fn put_cohere_usage(usage: &crate::codec::ir::IrUsage, out: &mut Vec<u8>) {
    use crate::codec::wire::{NumOut, Obj};
    let d = &usage.detail;
    let exact_cls = d
        .exact_counts
        .as_ref()
        .and_then(|e| e.get("classifications"))
        .copied();
    let exact_su = d
        .exact_counts
        .as_ref()
        .and_then(|e| e.get("search_units"))
        .copied();
    let has_billed = d.billed_input_tokens.is_some()
        || d.billed_output_tokens.is_some()
        || d.search_units.is_some()
        || d.billed_classifications.is_some()
        || exact_cls.is_some()
        || exact_su.is_some();

    let mut obj = Obj::open(out);
    if has_billed {
        if let Some(mut billed) = obj.obj(keys::BILLED_UNITS) {
            if let Some(n) = exact_cls {
                billed.num(CLASSIFICATIONS, NumOut::Count(n));
            } else if let Some(v) = d.billed_classifications {
                billed.u64(CLASSIFICATIONS, v);
            }
            if let Some(v) = d.billed_input_tokens {
                billed.u64(keys::INPUT_TOKENS, v);
            }
            if let Some(v) = d.billed_output_tokens {
                billed.u64(keys::OUTPUT_TOKENS, v);
            }
            if let Some(n) = exact_su {
                billed.num(keys::SEARCH_UNITS, NumOut::Count(n));
            } else if let Some(su) = d.search_units {
                billed.u64(keys::SEARCH_UNITS, su);
            }
            billed.close();
        }
    }
    if let Some(cached) = usage.cache_read_input_tokens.filter(|n| *n > 0) {
        obj.u64(keys::CACHED_TOKENS, cached);
    }
    if let Some(mut tokens) = obj.obj(keys::TOKENS) {
        tokens.num(
            keys::INPUT_TOKENS,
            usage.wire_total_out(
                &["input", "cache_read", "cache_write"],
                cohere_prompt_tokens(usage),
            ),
        );
        tokens.num(
            keys::OUTPUT_TOKENS,
            usage.wire_count_out("output", usage.output_tokens),
        );
        tokens.close();
    }
    obj.close();
}
