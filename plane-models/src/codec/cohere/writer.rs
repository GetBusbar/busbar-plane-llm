use super::*;
use crate::codec::json::object;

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
        legacy::from_contract(&self.request_tree(req)).unwrap_or_default()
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
        Ok(crate::codec::json::to_contract(self.request_tree(req)))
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
        let mut tree = crate::codec::json::to_contract(self.request_tree(req))
            .ok_or(WriteRefusal::Unencodable)?;
        shape_request_tree(&mut tree, lane);
        write_document(out, &tree)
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

    /// The request body written as the plane's tree.
    fn request_tree(&self, req: &crate::codec::ir::IrRequest) -> Value {
        crate::codec::logprob_wire::drop_unrepresentable_ask(req, "cohere", true);
        let mut out = Map::new();
        let mut messages_arr: Vec<Value> = Vec::new();

        let system_text: String = req
            .system
            .iter()
            .enumerate()
            .filter_map(|(block_index, b)| {
                let _block_origin =
                    crate::codec::drops::block_scope(req.block_origins.system.get(block_index));
                if let crate::codec::ir::IrBlock::Text { text, .. } = b {
                    Some(text.as_str())
                } else {



                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::block(b.kind_name()),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping non-text system block on Cohere egress: Cohere v2 system prompt carries text only");
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !system_text.is_empty() {
            messages_arr.push(object(&mut [
                (keys::ROLE, Value::from(keys::SYSTEM)),
                (keys::CONTENT, Value::from(system_text.as_str())),
            ]));
        }

        let mut documents: Vec<Value> = Vec::new();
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
            let mut parts: Vec<Value> = Vec::new();
            let mut has_image = false;
            let mut has_thinking = false;
            let documents_before = documents.len();
            for (block_index, b) in msg.content.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(_message_origins.get(block_index));

                match b {
                    crate::codec::ir::IrBlock::Text { text, .. } => {
                        parts.push(object(&mut [
                            (keys::TYPE, Value::from(keys::TEXT)),
                            (keys::TEXT, Value::from(text.as_str())),
                        ]));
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
                            parts.push(object(&mut [
                                (keys::TYPE, Value::from(keys::THINKING)),
                                (keys::THINKING, Value::from(text.as_str())),
                            ]));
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
                                let mut image_url = Map::new();
                                image_url.insert(keys::URL.to_owned(), Value::from(url.as_str()));

                                if let Some(d) = detail {
                                    image_url
                                        .insert(keys::DETAIL.to_owned(), Value::from(d.as_str()));
                                }
                                parts.push(object(&mut [
                                    (keys::TYPE, Value::from(keys::IMAGE_URL)),
                                    (keys::IMAGE_URL, Value::from(image_url)),
                                ]));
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
                    } => match (*kind == crate::codec::ir::IrMediaKind::Document)
                        .then(|| write_cohere_document(source, name.as_deref()))
                        .flatten()
                    {
                        Some(doc) => documents.push(doc),
                        None => crate::codec::drops::writer_drop!(
                            crate::codec::drops::block(kind.as_str()),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [media_kind = kind.as_str(),],
                            "dropping attachment on Cohere egress: Cohere v2 /chat message \
                             content carries text and image parts only, and this attachment is \
                             not a text document the request's `documents` can carry — it is NOT \
                             emitted"
                        ),
                    },
                    _ => {}
                }
            }
            let text_blocks: Vec<&String> = msg
                .content
                .iter()
                .filter_map(|b| {
                    if let crate::codec::ir::IrBlock::Text { text, .. } = b {
                        Some(text)
                    } else {
                        None
                    }
                })
                .collect();

            let content_val: Option<Value> = match text_blocks.as_slice() {
                _ if has_image || has_thinking => Some(Value::from(parts)),
                [] => None,
                [single] => Some(Value::from(single.as_str())),
                _ => Some(Value::from(parts)),
            };
            // A user message still requires content when its document moved to `documents`.
            let content_val = content_val.or_else(|| {
                (msg.role == crate::codec::ir::IrRole::User && documents.len() > documents_before)
                    .then(|| Value::Array(Vec::new()))
            });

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
                        let mut tool_result_obj = Map::new();
                        tool_result_obj.insert(keys::ROLE.to_owned(), Value::from(keys::TOOL));
                        tool_result_obj.insert(
                            keys::TOOL_CALL_ID.to_owned(),
                            Value::from(tool_use_id.as_str()),
                        );
                        let mut text_run = String::new();
                        if fold_text_into_tool && !emitted_tool_result {
                            for text in &text_blocks {
                                text_run.push_str(text);
                            }
                        }
                        let mut parts: Vec<Value> = Vec::new();
                        for (block_index, b) in content.iter().enumerate() {
                            let _block_origin = crate::codec::drops::child_scope(block_index);

                            match b {
                                crate::codec::ir::IrBlock::Text { text, .. } => {
                                    text_run.push_str(text);
                                }
                                crate::codec::ir::IrBlock::Json(v) => {
                                    if let Some(text) = legacy::to_contract(v.tree())
                                        .and_then(|v| crate::codec::json::to_string(&v).ok())
                                    {
                                        text_run.push_str(&text);
                                    }
                                }
                                crate::codec::ir::IrBlock::Media {
                                    kind, source, name, ..
                                } => {
                                    let document = match source {
                                        crate::codec::ir::IrImageSource::Vendor {
                                            vendor,
                                            value,
                                        } if *vendor == VENDOR_NAME => Some(
                                            legacy::to_contract(value.tree()).unwrap_or_default(),
                                        ),
                                        _ if *kind == crate::codec::ir::IrMediaKind::Document => {
                                            write_cohere_document(source, name.as_deref())
                                        }
                                        _ => None,
                                    };
                                    if let Some(document) = document {
                                        if !text_run.is_empty() {
                                            let flushed = std::mem::take(&mut text_run);
                                            parts.push(object(&mut [
                                                (keys::TYPE, Value::from(keys::TEXT)),
                                                (keys::TEXT, Value::from(flushed.as_str())),
                                            ]));
                                        }
                                        parts.push(object(&mut [
                                            (keys::TYPE, Value::from(keys::DOCUMENT)),
                                            (keys::DOCUMENT, document),
                                        ]));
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

                        let content_value = if parts.is_empty() {
                            Value::from(text_run.as_str())
                        } else {
                            if !text_run.is_empty() {
                                parts.push(object(&mut [
                                    (keys::TYPE, Value::from(keys::TEXT)),
                                    (keys::TEXT, Value::from(text_run.as_str())),
                                ]));
                            }
                            Value::from(parts)
                        };
                        tool_result_obj.insert(keys::CONTENT.to_owned(), content_value);
                        messages_arr.push(Value::from(tool_result_obj));
                        emitted_tool_result = true;
                    }
                }
                if carrier_is_user {
                    if let Some(user_content) = content_val {
                        let mut user_obj = Map::new();
                        user_obj.insert(keys::ROLE.to_owned(), Value::from(keys::USER));
                        user_obj.insert(keys::CONTENT.to_owned(), user_content);
                        messages_arr.push(Value::from(user_obj));
                    }
                } else if !emitted_tool_result && !text_blocks.is_empty() {
                    let mut tool_obj = Map::new();
                    tool_obj.insert(keys::ROLE.to_owned(), Value::from(keys::TOOL));
                    tool_obj.insert(
                        keys::CONTENT.to_owned(),
                        Value::from(
                            text_blocks
                                .iter()
                                .map(|t| t.as_str())
                                .collect::<Vec<&str>>()
                                .join("")
                                .as_str(),
                        ),
                    );
                    messages_arr.push(Value::from(tool_obj));
                }
                continue;
            }

            let mut msg_obj = Map::new();
            msg_obj.insert(keys::ROLE.to_owned(), Value::from(role_str));
            if let Some(content_val) = content_val {
                msg_obj.insert(keys::CONTENT.to_owned(), content_val);
            }

            if !tool_plan.is_empty() {
                msg_obj.insert(TOOL_PLAN.to_owned(), Value::from(tool_plan.as_str()));
            }

            let msg_citations = write_cohere_citations(&msg.content);
            if !msg_citations.is_empty() {
                msg_obj.insert(keys::CITATIONS.to_owned(), Value::from(msg_citations));
            }

            if msg.role == crate::codec::ir::IrRole::Assistant {
                let mut tool_calls_arr: Vec<Value> = Vec::new();
                for (block_index, block) in msg.content.iter().enumerate() {
                    let _block_origin =
                        crate::codec::drops::block_scope(_message_origins.get(block_index));

                    if let crate::codec::ir::IrBlock::ToolUse {
                        id, name, input, ..
                    } = block
                    {
                        tool_calls_arr.push(object(&mut [
                            (keys::ID, Value::from(id.as_str())),
                            (keys::TYPE, Value::from(keys::FUNCTION)),
                            (
                                keys::FUNCTION,
                                crate::codec::dialect::function_call_value(name, input),
                            ),
                        ]));
                    }
                }
                if !tool_calls_arr.is_empty() {
                    msg_obj.insert(keys::TOOL_CALLS.to_owned(), Value::from(tool_calls_arr));
                }
            }

            messages_arr.push(Value::from(msg_obj));
        }

        out.insert(keys::MESSAGES.to_owned(), Value::from(messages_arr));

        let tools: Vec<&crate::codec::ir::IrTool> = match &req.allowed_tools {
            Some(allowed) => req
                .tools
                .iter()
                .filter(|t| allowed.contains(&t.name))
                .collect(),
            None => req.tools.iter().collect(),
        };
        let strict: Vec<Option<bool>> = tools.iter().map(|t| t.strict).collect();
        match strict.first() {
            Some(Some(first)) if strict.iter().all(|s| *s == Some(*first)) => {
                out.insert(STRICT_TOOLS.to_owned(), Value::from(*first));
            }
            _ => super::super::ir_encode::warn_dropped_tool_strict(
                tools.iter().copied(),
                VENDOR_NAME,
            ),
        }
        if !tools.is_empty() {
            let mut tools_arr: Vec<Value> = Vec::new();
            for tool in &tools {
                let mut func_obj = Map::new();
                func_obj.insert(keys::NAME.to_owned(), Value::from(tool.name.as_str()));
                if let Some(desc) = &tool.description {
                    func_obj.insert(keys::DESCRIPTION.to_owned(), Value::from(desc.as_str()));
                }
                let params = if !tool.input_schema.is_null() {
                    tool.input_schema.to_tree()
                } else {
                    Value::Object(Map::new())
                };
                func_obj.insert(keys::PARAMETERS.to_owned(), params);
                let mut tool_obj = Map::new();
                tool_obj.insert(keys::TYPE.to_owned(), Value::from(keys::FUNCTION));
                tool_obj.insert(keys::FUNCTION.to_owned(), Value::from(func_obj));
                tools_arr.push(Value::from(tool_obj));
            }
            out.insert(keys::TOOLS.to_owned(), Value::from(tools_arr));
        }

        if let Some(tc) = &req.tool_choice {
            if tools.is_empty() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOL_CHOICE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping tool_choice on Cohere egress: tool_choice has no accompanying tools \
                     (likely because the hosted tools that carried it were stripped on the \
                     cross-protocol seam)"
                );
            } else {
                let v = match tc {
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
                };
                if let Some(s) = v {
                    out.insert(keys::TOOL_CHOICE.to_owned(), Value::from(s));
                }
            }
        }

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

        if let Some(max_tokens) = req.max_tokens {
            out.insert(
                keys::MAX_TOKENS.to_owned(),
                Value::from(u64::from(max_tokens)),
            );
        }

        // The carry table writes into the shared serde map: it fills its own, which joins `out` here
        // (a bridge at that boundary, #13 F4 deletes it).
        let mut carried = Default::default();
        crate::codec::carry::write_fields(
            super::map::REQUEST,
            req,
            crate::codec::carry::Egress::default(),
            &mut carried,
        );
        for (key, value) in &carried {
            if let Some(value) = legacy::to_contract(value) {
                out.insert(key.clone(), value);
            }
        }

        if let Some(logprobs) = req.logprobs {
            out.insert(keys::LOGPROBS.to_owned(), Value::from(logprobs));
        }

        if let Some(response_format) = &req.response_format {
            out.insert(
                keys::RESPONSE_FORMAT.to_owned(),
                write_cohere_response_format(response_format),
            );
        }

        if req.stream {
            out.insert(keys::STREAM.to_owned(), Value::from(true));
        }

        if let Some(ask) = req.reasoning {
            out.insert(
                keys::THINKING.to_owned(),
                write_cohere_reasoning(
                    ask,
                    req.reasoning_budgets
                        .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS),
                ),
            );
        }
        for (key, value) in &req.extra {
            out.insert(key.clone(), legacy::to_contract(value).unwrap_or_default());
        }

        if !documents.is_empty() {
            match out.get_mut(keys::DOCUMENTS).and_then(|d| d.as_array_mut()) {
                Some(existing) => documents
                    .into_iter()
                    .for_each(|document| existing.push(document)),
                None => {
                    out.insert(keys::DOCUMENTS.to_owned(), Value::from(documents));
                }
            }
        }

        Value::from(out)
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

/// The router's shaping of a request tree for its lane, in place: the dialect-foreign shim keys are
/// never written, and the lane's wire `model` is written where the far end reads it from the body
/// (this dialect has no `path_base` reshape and its body names no model in the URL).
fn shape_request_tree(tree: &mut Value, lane: &EgressLane<'_>) {
    let Some(obj) = tree.as_object_mut() else {
        return;
    };
    for dialect in crate::codec::DIALECTS {
        if let Some(key) = dialect.decl.array_stream_shim_key {
            obj.remove(key);
        }
    }
    if lane.shape.names_model {
        obj.remove(keys::MODEL);
        obj.insert(keys::MODEL.to_owned(), Value::from(lane.model));
    }
}

/// Write a document onto `out`; a document that does not write leaves `out` as it was.
fn write_document(out: &mut Vec<u8>, tree: &Value) -> Result<(), WriteRefusal> {
    let mark = out.len();
    busbar_plugin_sdk::json::to_writer(&mut *out, tree).map_err(|_| {
        out.truncate(mark);
        WriteRefusal::Internal
    })
}
