use super::*;
use crate::codec::json::object;
use crate::codec::wire::{Arr, Clash, Obj};

impl ProtocolWriter for ResponsesWriter {
    fn upstream_path(&self) -> &str {
        "/v1/responses"
    }

    #[cfg(test)]
    fn probe_request(&self, host: &dyn crate::codec::cells::CodecHost) -> serde_json::Value {
        let mut probe = crate::codec::ir_encode::ping_request();
        probe.max_tokens = Some(MIN_OUTPUT_TOKENS);
        self.write_request(host, &probe)
    }

    /// The probe asks for the dialect's minimum output tokens.
    fn probe_body(&self, host: &dyn crate::codec::cells::CodecHost, model: &str) -> Vec<u8> {
        let mut probe = crate::codec::ir_encode::ping_request();
        probe.max_tokens = Some(MIN_OUTPUT_TOKENS);
        crate::codec::proto_codec::probe_body_of(self, host, &probe, model)
    }

    /// Latch the original ingress request body so the stream write can answer the spec's
    /// request-echo members with the client's values (see `ResponsesWriter::store_request_echo`).
    // Stage B: native (the document's shared tree).
    fn set_request_echo_doc(&self, ingress_request_body: crate::codec::proto_codec::Doc<'_>) {
        if let Some(body) = ingress_request_body.tree().and_then(legacy::to_contract) {
            self.store_request_echo(&body);
        }
    }

    /// Seed the stream's `model` latch with the name the caller sent, so a lifecycle frame written
    /// before any `MessageStart` (`response.failed`) names it rather than `DEFAULT_MODEL`. The
    /// opening `MessageStart` still latches the model it carries.
    fn set_reported_model(&self, model: &str) {
        self.seed_model(model);
    }

    /// Preserve the relayed sequence number and latch identity if the first frame opens
    /// the response. The relay resolves the event name before passing it to this writer.
    fn observe_relayed_frame(&self, event_type: &str, data: &str) {
        if let Some(n) =
            super::unique_stream_member(data.as_bytes(), "sequence_number").and_then(|raw| {
                raw.as_u64()
                    .or_else(|| crate::codec::usage_count::read_count_u64(raw))
            })
        {
            self.sequence
                .fetch_max(n.saturating_add(1), Ordering::Relaxed);
        }
        if self.started.swap(true, Ordering::Relaxed)
            || !matches!(
                event_type,
                EVT_RESPONSE_CREATED | "response.in_progress" | "response.queued"
            )
        {
            return;
        }
        let Ok(value) = crate::codec::json::parse_str::<Value>(data) else {
            return;
        };
        let Some(response) = value.get(keys::RESPONSE) else {
            return;
        };
        let text = |key: &str| {
            response
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
        };
        if let Some(id) = text(keys::ID) {
            self.set_response_id(id);
        }
        if let Some(model) = text(keys::MODEL) {
            self.set_model(model);
        }
        if let Some(created_at) = response.get(keys::CREATED_AT).and_then(|v| v.as_u64()) {
            self.set_created_at(created_at);
        }
    }

    fn defer_text_stop_for_citations(&self, index: usize) -> bool {
        self.defer_text(index)
    }

    /// Latch the stream's translation cap from the plane's settings.
    fn set_translate_cap(&self, cap: usize) {
        self.store_translate_cap(cap);
    }

    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        _caps: &crate::codec::egress_prep::LaneCaps,
        dropped: &mut Vec<&'static str>,
    ) {
        dropped.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name),
        );

        for tool in &req.hosted_tools {
            if matches!(tool, crate::codec::ir::IrHostedTool::WebFetch(_)) {
                dropped.push(tool.kind_str());
            }
        }

        if crate::codec::carry::Slot::OutputModalities.carried(req) {
            dropped.push("modalities");
        }
    }

    /// `input` may be a list of items or a bare string (one implicit user turn); either is replaced
    /// by the EasyInputMessage list.
    // Stage B: native (the body's shared tree, through `proto_codec::rewrite_by_tree`).
    fn rewrite_ingress_body_into(
        &self,
        body: crate::codec::proto_codec::Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> crate::codec::proto_codec::RewriteOutcome {
        crate::codec::proto_codec::rewrite_by_tree(
            body,
            messages,
            tools,
            out,
            |obj, messages, tools| {
                // Hook tool records need conversion into Responses' flat function definitions.
                if !tools.is_empty() || obj.get(keys::INPUT).is_none() {
                    return false;
                }
                let Some(pairs) = crate::codec::dialect::rewrite_text_pairs(messages) else {
                    return false;
                };
                let framed: Vec<Value> = pairs
                    .into_iter()
                    .map(|(role, text)| {
                        object(&mut [
                            (keys::ROLE, Value::from(role.as_str())),
                            (keys::CONTENT, Value::from(text.as_str())),
                        ])
                    })
                    .collect();
                match legacy::from_contract(&Value::from(framed)) {
                    Some(framed) => {
                        obj.insert(keys::INPUT.to_string(), framed);
                        true
                    }
                    None => false,
                }
            },
        )
    }

    #[cfg(test)]
    fn write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> serde_json::Value {
        let mut bytes = Vec::new();
        if self
            .write_request_bytes(host, req, caps, None, &mut bytes)
            .is_err()
        {
            bytes.clear();
            self.encoding_failure_into(host, &mut bytes);
        }
        legacy::parse(&bytes).unwrap_or_default()
    }

    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        let mut bytes = Vec::new();
        self.write_request_bytes(host, req, caps, None, &mut bytes)?;
        Ok(legacy::parse(&bytes).unwrap_or_default())
    }

    #[cfg(test)]
    fn try_write_request_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<Option<Value>, IrError> {
        let mut bytes = Vec::new();
        self.write_request_bytes(host, req, caps, None, &mut bytes)?;
        Ok(crate::codec::json::parse::<Value>(&bytes).ok())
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
        self.try_write_response_events(host, ev)
            .unwrap_or_else(|_| vec![("error".into(), self.encoding_failure(host))])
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
            .map(|(event, data)| (event.to_owned(), legacy::parse(data).unwrap_or_default()))
            .collect())
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        let mut bytes = Vec::new();
        if self.write_response_bytes(host, resp, &mut bytes).is_err() {
            bytes.clear();
            self.encoding_failure_into(host, &mut bytes);
        }
        legacy::parse(&bytes).unwrap_or_default()
    }

    #[cfg(test)]
    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        let mut bytes = Vec::new();
        self.write_response_bytes(host, resp, &mut bytes)?;
        Ok(legacy::parse(&bytes).unwrap_or_default())
    }

    #[cfg(test)]
    fn try_write_response_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Option<Value>, IrError> {
        let mut bytes = Vec::new();
        self.write_response_bytes(host, resp, &mut bytes)?;
        Ok(crate::codec::json::parse::<Value>(&bytes).ok())
    }

    /// Native Responses error envelope, the OpenAI shape SDKs decode into `APIError`.
    #[cfg(test)]
    fn write_error(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        let mut bytes = Vec::new();
        self.write_error_into(host, status, kind, message, &mut bytes);
        legacy::parse(&bytes).unwrap_or_default()
    }

    #[cfg(test)]
    fn encoding_failure(&self, host: &dyn crate::codec::cells::CodecHost) -> serde_json::Value {
        let mut bytes = Vec::new();
        self.encoding_failure_into(host, &mut bytes);
        legacy::parse(&bytes).unwrap_or_default()
    }

    /// IR-18: `encrypted_content` is read back as an OpenAI-minted blob.
    fn reads_signature_origin_as_own(&self, origin: crate::codec::ir::IrSignatureOrigin) -> bool {
        origin == crate::codec::ir::IrSignatureOrigin::OpenAi
    }

    fn write_request_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        let mark = out.len();
        if let Err(err) = self.write_request_bytes(host, req, lane.caps, Some(lane), out) {
            out.truncate(mark);
            return Err(WriteRefusal::Ir(err));
        }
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
        if let Err(err) = self.write_response_bytes(host, resp, out) {
            out.truncate(mark);
            return Err(WriteRefusal::Ir(err));
        }
        Ok(())
    }

    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError> {
        self.write_frames_into(host, ev, out)
    }

    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        let error_type = match kind {
            "invalid_request" | ERR_TYPE_INVALID_REQUEST => ERR_TYPE_INVALID_REQUEST,
            "authentication" | ERR_TYPE_AUTHENTICATION | "auth" => ERR_TYPE_AUTHENTICATION,
            "permission" | ERR_TYPE_PERMISSION | "forbidden" => ERR_TYPE_PERMISSION,
            "not_found" | ERR_TYPE_NOT_FOUND => ERR_TYPE_NOT_FOUND,
            "rate_limit" | ERR_TYPE_RATE_LIMIT => ERR_TYPE_RATE_LIMIT,
            ERR_TYPE_SERVER_ERROR | "internal" | "internal_error" => ERR_TYPE_SERVER_ERROR,

            crate::codec::protocol::KIND_OVERLOADED
            | ERR_TYPE_OVERLOADED
            | "service_unavailable"
            | "unavailable" => ERR_TYPE_SERVER_ERROR,

            crate::codec::framework::KIND_TIMEOUT
            | "network"
            | "connect"
            | "5xx"
            | "transient"
            | crate::codec::protocol::KIND_API_ERROR => ERR_TYPE_SERVER_ERROR,

            crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH | "bad_request" => {
                ERR_TYPE_INVALID_REQUEST
            }
            "billing" | ERR_TYPE_INSUFFICIENT_QUOTA => ERR_TYPE_INSUFFICIENT_QUOTA,
            other => other,
        };

        let mut root = Obj::open(out);
        if let Some(mut err) = root.obj(keys::ERROR_WORD) {
            match bearer_error_code_str(error_type) {
                Some(code) => err.str(keys::CODE, code),
                None => err.null(keys::CODE),
            }
            err.str(keys::MESSAGE, message);
            err.null("param");
            err.str(keys::TYPE, error_type);
            err.close();
        }
        root.close();
    }

    fn encoding_failure_into(&self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        let message = if self.accumulation_failed.load(Ordering::Relaxed) {
            ACCUMULATION_FAILURE_MSG
        } else {
            "identifier entropy unavailable"
        };
        self.write_error_into(host, 500, ERR_TYPE_SERVER_ERROR, message, out);
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }
}

impl ResponsesWriter {
    /// Write the `/v1/responses` request body straight into `out` in sorted key order, with no
    /// intermediate DOM tree.
    fn write_request_bytes(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        caps: &crate::codec::egress_prep::LaneCaps,
        lane: Option<&EgressLane<'_>>,
        out: &mut Vec<u8>,
    ) -> Result<(), IrError> {
        let mut instructions = String::new();
        if !req.system.is_empty() {
            let mut first = true;
            for (block_index, block) in req.system.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(req.block_origins.system.get(block_index));
                if let crate::codec::ir::IrBlock::Text { text, .. } = block {
                    if !first {
                        instructions.push('\n');
                    }
                    first = false;
                    instructions.push_str(text);
                }
            }
        }
        let dev_instructions = !instructions.is_empty()
            && req.system_role == Some(crate::codec::ir::IrSystemRole::Developer);

        let mut input_buf = Vec::new();
        let mut input_empty = true;
        {
            let mut input_arr = Arr::open(&mut input_buf);

            if dev_instructions {
                let mut item = input_arr.obj();
                item.str(keys::CONTENT, &instructions);
                item.str(
                    keys::ROLE,
                    crate::codec::ir::IrSystemRole::Developer.as_str(),
                );
                item.close();
                input_empty = false;
            }

            for (message_index, msg) in req.messages.iter().enumerate() {
                let message_origins = req
                    .block_origins
                    .messages
                    .get(message_index)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);

                match msg.role {
                    crate::codec::ir::IrRole::User | crate::codec::ir::IrRole::Assistant => {
                        let role_str = if msg.role == crate::codec::ir::IrRole::User {
                            keys::USER
                        } else {
                            keys::ASSISTANT
                        };

                        let mut parts_buf: Vec<Vec<u8>> = Vec::new();
                        let mut assistant_output = false;

                        let flush_content = |parts: &mut Vec<Vec<u8>>,
                                             input_arr: &mut Arr<'_>,
                                             input_empty: &mut bool,
                                             output: bool|
                         -> Result<(), IrError> {
                            if parts.is_empty() {
                                return Ok(());
                            }
                            if output {
                                let id = synthesize_item_id(host, ITEM_ID_PREFIX_MSG)?;
                                let mut item = input_arr.obj();
                                if let Some(mut content) = item.arr(keys::CONTENT) {
                                    for part in parts.drain(..) {
                                        content.item().extend_from_slice(&part);
                                    }
                                    content.close();
                                }
                                item.str(keys::ID, &id);
                                item.str(keys::ROLE, keys::ASSISTANT);
                                item.str(keys::STATUS, STATUS_COMPLETED);
                                item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                                item.close();
                            } else {
                                let mut item = input_arr.obj();
                                if let Some(mut content) = item.arr(keys::CONTENT) {
                                    for part in parts.drain(..) {
                                        content.item().extend_from_slice(&part);
                                    }
                                    content.close();
                                }
                                item.str(keys::ROLE, role_str);
                                item.close();
                            }
                            *input_empty = false;
                            Ok(())
                        };

                        for (block_index, block) in msg.content.iter().enumerate() {
                            let origin = message_origins.get(block_index);
                            let _block_scope = crate::codec::drops::block_scope(origin);

                            let mut part_bytes = Vec::new();
                            let is_output = match block {
                                crate::codec::ir::IrBlock::Text {
                                    text,
                                    refusal: true,
                                    ..
                                } if role_str == keys::ASSISTANT => {
                                    let mut p = Obj::open(&mut part_bytes);
                                    p.str(keys::REFUSAL, text);
                                    p.str(keys::TYPE, keys::REFUSAL);
                                    p.close();
                                    true
                                }
                                crate::codec::ir::IrBlock::Text {
                                    text, citations, ..
                                } if role_str == keys::ASSISTANT => {
                                    let mut p = Obj::open(&mut part_bytes);
                                    if let Some(mut anns) = p.arr(keys::ANNOTATIONS) {
                                        crate::codec::url_citation_wire::write_url_annotations(
                                            &mut anns, text, 0, citations,
                                        );
                                        super::write_file_annotations(&mut anns, citations);
                                        anns.close();
                                    }
                                    if let Some(lps) = p.arr(keys::LOGPROBS) {
                                        lps.close();
                                    }
                                    p.str(keys::TEXT, text);
                                    p.str(keys::TYPE, CONTENT_TYPE_OUTPUT_TEXT);
                                    p.close();
                                    true
                                }
                                crate::codec::ir::IrBlock::Text { text, .. } => {
                                    let mut p = Obj::open(&mut part_bytes);
                                    p.str(keys::TEXT, text);
                                    p.str(keys::TYPE, CONTENT_TYPE_INPUT_TEXT);
                                    p.close();
                                    false
                                }
                                crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                                    if !write_input_image_part_into(
                                        source,
                                        *detail,
                                        &mut part_bytes,
                                    ) {
                                        continue;
                                    }
                                    false
                                }
                                crate::codec::ir::IrBlock::Media {
                                    kind, source, name, ..
                                } => {
                                    if !write_input_file_part_into(
                                        *kind,
                                        source,
                                        name.as_deref(),
                                        origin,
                                        &mut part_bytes,
                                    ) {
                                        continue;
                                    }
                                    false
                                }
                                crate::codec::ir::IrBlock::Json(_)
                                | crate::codec::ir::IrBlock::HostedToolRecord { .. } => continue,
                                crate::codec::ir::IrBlock::ToolUse {
                                    id, name, input, ..
                                } => {
                                    flush_content(
                                        &mut parts_buf,
                                        &mut input_arr,
                                        &mut input_empty,
                                        assistant_output,
                                    )?;
                                    let mut item = input_arr.obj();
                                    crate::codec::dialect::write_tool_arguments(
                                        &mut item,
                                        keys::ARGUMENTS,
                                        input,
                                    );
                                    item.str(CALL_ID, id);
                                    item.str(keys::NAME, name);
                                    item.str(keys::TYPE, ITEM_TYPE_FUNCTION_CALL);
                                    item.close();
                                    input_empty = false;
                                    continue;
                                }
                                crate::codec::ir::IrBlock::ToolResult {
                                    tool_use_id,
                                    content,
                                    is_error,
                                    ..
                                } => {
                                    flush_content(
                                        &mut parts_buf,
                                        &mut input_arr,
                                        &mut input_empty,
                                        assistant_output,
                                    )?;
                                    write_function_call_output_item_into(
                                        tool_use_id,
                                        content,
                                        *is_error,
                                        origin,
                                        input_arr.item(),
                                    );
                                    input_empty = false;
                                    continue;
                                }
                                crate::codec::ir::IrBlock::Thinking {
                                    text,
                                    signature,
                                    redacted,
                                    kind,
                                    signature_origin,
                                    ..
                                } if !*redacted
                                    && msg.role == crate::codec::ir::IrRole::Assistant =>
                                {
                                    let emit_sig = signature
                                        .as_deref()
                                        .filter(|_| super::slots::own_signature(*signature_origin));
                                    if signature.is_some() && emit_sig.is_none() {
                                        crate::codec::drops::writer_drop!(
                                            crate::codec::drops::THINKING,
                                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                            [origin = ?signature_origin, ],
                                            "dropping a foreign reasoning signature on Responses egress: \
                                             `encrypted_content` accepts only an OpenAI-minted blob"
                                        );
                                    }

                                    if !text.is_empty() || emit_sig.is_some() {
                                        let id = synthesize_item_id(host, ITEM_ID_PREFIX_RS)?;
                                        flush_content(
                                            &mut parts_buf,
                                            &mut input_arr,
                                            &mut input_empty,
                                            assistant_output,
                                        )?;
                                        write_reasoning_item_into(
                                            input_arr.item(),
                                            &id,
                                            text,
                                            *kind,
                                            emit_sig,
                                        );
                                        input_empty = false;
                                    }
                                    continue;
                                }
                                crate::codec::ir::IrBlock::Thinking { redacted, .. }
                                    if !*redacted =>
                                {
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::THINKING,
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [],
                                        "dropping non-Assistant Thinking block on Responses egress: a \
                                         `reasoning` input item asserts it is the model's own prior \
                                         reasoning, which only an Assistant-role message can carry"
                                    );
                                    continue;
                                }
                                crate::codec::ir::IrBlock::Thinking { .. } => continue,
                            };

                            if assistant_output != is_output {
                                flush_content(
                                    &mut parts_buf,
                                    &mut input_arr,
                                    &mut input_empty,
                                    assistant_output,
                                )?;
                                assistant_output = is_output;
                            }
                            parts_buf.push(part_bytes);
                        }

                        flush_content(
                            &mut parts_buf,
                            &mut input_arr,
                            &mut input_empty,
                            assistant_output,
                        )?;
                    }

                    crate::codec::ir::IrRole::Tool => {
                        for (block_index, block) in msg.content.iter().enumerate() {
                            let origin = message_origins.get(block_index);
                            let _block_scope = crate::codec::drops::block_scope(origin);

                            if let crate::codec::ir::IrBlock::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                                ..
                            } = block
                            {
                                write_function_call_output_item_into(
                                    tool_use_id,
                                    content,
                                    *is_error,
                                    origin,
                                    input_arr.item(),
                                );
                                input_empty = false;
                            }
                        }
                    }

                    crate::codec::ir::IrRole::System => {}
                }
            }
            input_arr.close();
        }

        let mut tools_buf = Vec::new();
        let has_tools;
        {
            let mut tools_arr = Arr::open(&mut tools_buf);
            let mut count = 0usize;
            for tool in &req.tools {
                if let Some(hosted) = tool.hosted.as_ref().map(crate::codec::ir::IrJson::tree) {
                    crate::codec::json::write_into(tools_arr.item(), hosted);
                    count += 1;
                    continue;
                }
                let mut tool_obj = tools_arr.obj();
                if let Some(desc) = &tool.description {
                    tool_obj.str(keys::DESCRIPTION, desc);
                }
                tool_obj.str(keys::NAME, &tool.name);
                if !tool.input_schema.is_null() {
                    tool_obj.canon(keys::PARAMETERS, tool.input_schema.canon());
                } else if let Some(p) = tool_obj.obj(keys::PARAMETERS) {
                    p.close();
                }
                match tool.strict {
                    Some(b) => tool_obj.bool(keys::STRICT, b),
                    None => tool_obj.null(keys::STRICT),
                }
                tool_obj.str(keys::TYPE, keys::FUNCTION);
                tool_obj.close();
                count += 1;
            }
            for hosted in &req.hosted_tools {
                if super::slots::write_hosted_tool(hosted, &mut tools_arr) {
                    count += 1;
                }
            }
            tools_arr.close();
            has_tools = count > 0;
        }

        if req.allowed_tools.is_some() && !has_tools {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOL_CHOICE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping allowed_tools tool_choice on Responses egress: tool_choice is only \
                 allowed when tools are specified"
            );
        } else if req.allowed_tools.is_none() && req.tool_choice.is_some() && !has_tools {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOL_CHOICE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping tool_choice on Responses egress: tool_choice is only allowed when \
                 tools are specified (likely because the hosted tools that carried it were \
                 stripped on the cross-protocol seam)"
            );
        }

        if req.parallel_tool_calls.is_some() && !has_tools {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::PARALLEL_TOOL_CALLS,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping parallel_tool_calls on Responses egress: it has no accompanying \
                 tools (likely because the hosted tools that carried it were stripped on the \
                 cross-protocol seam), so the backend's default parallelism applies"
            );
        }

        if crate::codec::carry::Slot::OutputModalities.carried(req) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::OUTPUT_MODALITIES,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "responses writer: /v1/responses models no output-modality ask; dropping the \
                 non-text modalities (lossy-by-target)"
            );
        }

        crate::codec::carry::warn_drops(super::map::REQUEST, super::map::CONTROLS, None, req);

        let reasoning_effort: Option<&'static str> =
            if req.reasoning == Some(crate::codec::ir::IrReasoningAsk::Off) {
                if req.extra.contains_key(keys::REASONING) {
                    None
                } else if caps.reasoning_none {
                    Some(keys::NONE_WORD)
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::REASONING,
                        &crate::codec::diagnostics::IR_DROP_REASONING,
                        [],
                        "omitting reasoning OFF on Responses egress: reasoning.effort \"none\" is \
                         not accepted by every OpenAI reasoning model and this lane does not \
                         declare it"
                    );
                    None
                }
            } else if let Some(ask) = req.reasoning {
                if req.extra.contains_key(keys::REASONING) {
                    None
                } else {
                    let table = req
                        .reasoning_budgets
                        .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS);
                    match ask.to_effort(table) {
                        Some(effort) => Some(effort.as_three_word_str()),
                        None => {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::REASONING,
                                &crate::codec::diagnostics::IR_DROP_REASONING,
                                [],
                                "dropping a \"model decides\" reasoning ask on Responses egress: \
                                 reasoning.effort has no dynamic form"
                            );
                            None
                        }
                    }
                }
            } else {
                None
            };

        let mut scratch = crate::codec::wire::Scratch::default();
        let mut text_record = crate::codec::carry::Record::new();
        let mut rest = crate::codec::json::Extra::new();
        crate::codec::carry::write_fields_split(
            super::map::REQUEST,
            req,
            crate::codec::carry::Egress::default(),
            &mut rest,
            Some((keys::TEXT, &mut text_record)),
            &mut scratch,
        );

        let rewrite_include =
            req.logprobs == Some(true) && req.extra.get(INCLUDE).is_none_or(|v| v.is_array());
        let extra_text_raw = if req.response_format.is_some() {
            req.extra
                .get(keys::TEXT)
                .filter(|v| v.is_object())
                .map(|v| legacy::raw(v, &mut scratch))
        } else {
            None
        };

        for (key, value) in &req.extra {
            if key == keys::TEXT && req.response_format.is_some() {
                continue;
            }
            if key == INCLUDE && rewrite_include {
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
        if rewrite_include {
            if let Some(mut arr) = obj.arr(INCLUDE) {
                let mut has_lp = false;
                if let Some(existing) = req.extra.get(INCLUDE).and_then(|v| v.as_array()) {
                    for v in existing {
                        if v.as_str() == Some(INCLUDE_OUTPUT_TEXT_LOGPROBS) {
                            has_lp = true;
                        }
                        crate::codec::json::write_into(arr.item(), v);
                    }
                }
                if !has_lp {
                    arr.str(INCLUDE_OUTPUT_TEXT_LOGPROBS);
                }
                arr.close();
            }
        }
        if !input_empty {
            if let Some(slot) = obj.key(keys::INPUT) {
                slot.extend_from_slice(&input_buf);
            }
        }
        if !instructions.is_empty() && !dev_instructions {
            obj.str(keys::INSTRUCTIONS, &instructions);
        }
        if let Some(max_tokens) = req.max_tokens {
            obj.u64(INCOMPLETE_REASON_MAX_OUTPUT, u64::from(max_tokens));
        }
        if has_tools {
            if let Some(parallel) = req.parallel_tool_calls {
                obj.bool(keys::PARALLEL_TOOL_CALLS, parallel);
            }
        }
        if let Some(effort) = reasoning_effort {
            if let Some(mut r) = obj.obj(keys::REASONING) {
                r.str(keys::EFFORT, effort);
                r.close();
            }
        }
        obj.bool(keys::STREAM, req.stream);
        if req.response_format.is_some() || !text_record.is_empty() {
            let empty = crate::codec::json::RawJson::empty_object();
            let over = extra_text_raw.as_ref().unwrap_or(&empty);
            if let Some(mut text_obj) =
                obj.obj_over(keys::TEXT, over.canon(), &[], Clash::FixedWins)
            {
                if let Some(rf) = &req.response_format {
                    if let Some(slot) = text_obj.key(keys::FORMAT) {
                        write_text_format_into(rf, slot);
                    }
                }
                for (key, member) in &text_record {
                    member.write_to(&mut text_obj, key);
                }
                text_obj.close();
            }
        }
        if has_tools {
            if let Some(names) = &req.allowed_tools {
                if let Some(slot) = obj.key(keys::TOOL_CHOICE) {
                    super::slots::write_allowed_tools(names, req.tool_choice.as_ref(), slot);
                }
            } else if let Some(tc) = &req.tool_choice {
                if let Some(slot) = obj.key(keys::TOOL_CHOICE) {
                    write_responses_tool_choice_into(tc, slot);
                }
            }
            if let Some(slot) = obj.key(keys::TOOLS) {
                slot.extend_from_slice(&tools_buf);
            }
        }
        if let Some(top_logprobs) = req.top_logprobs {
            obj.u64(keys::TOP_LOGPROBS, u64::from(top_logprobs));
        }
        if let Some(user) = &req.user {
            obj.str(keys::USER, user);
        }
        obj.close();
        Ok(())
    }

    /// Stream events written directly into `out` as canonical JSON frames, with no intermediate
    /// DOM tree.
    fn write_frames_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError> {
        if matches!(
            ev,
            IrStreamEvent::MessageDelta {
                stop_reason: None,
                ..
            }
        ) {
            return Ok(());
        }

        let opening = matches!(ev, IrStreamEvent::MessageStart { .. })
            && !self.started.swap(true, Ordering::Relaxed);
        if opening {
            self.reset_sequence_number();
        }
        if self.accumulation_failed.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.reserve_stream_event(ev)?;

        match ev {
            IrStreamEvent::MessageStart {
                id,
                created,
                model,
                usage,
                ..
            } => {
                let id = self.opening_response_id(host, opening, id.as_ref())?;
                self.set_response_id(&id);
                let created_at = created.unwrap_or_else(|| self.default_created_at(host));
                self.set_created_at(created_at);
                let model_name = model.as_deref().unwrap_or(DEFAULT_MODEL);
                self.set_model(model_name);
                let default_usage = crate::codec::ir::IrUsage::default();
                let usage = usage.as_ref().unwrap_or(&default_usage);
                let echo = self.carried_request_echo();
                let seq = self.next_sequence_number();

                out.push(EVT_RESPONSE_CREATED, |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(slot) = root.key(keys::RESPONSE) {
                        write_response_object_into(
                            slot,
                            host,
                            ResponseObject {
                                id: &id,
                                created_at,
                                status: STATUS_IN_PROGRESS,
                                model: model_name,
                                output_json: b"[]",
                                error: None,
                                incomplete_reason: None,
                                served_tier: None,
                                usage: Some(usage),
                                echo: echo.as_ref(),
                                unstated_sampling: None,
                                full_resource: true,
                            },
                        );
                    }
                    root.u64("sequence_number", seq);
                    root.str(keys::TYPE, EVT_RESPONSE_CREATED);
                    root.close();
                });
            }

            IrStreamEvent::BlockStart {
                index,
                block,
                refusal,
            } => match block {
                crate::codec::ir::IrBlockMeta::Text => {
                    if !self.open_text_item(*index) {
                        return Ok(());
                    }
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_MSG, *index)?;
                    if *refusal {
                        self.mark_refusal(*index);
                    }
                    let wire_idx = self.alloc_wire_index(*index) as u64;
                    let seq_added = self.next_sequence_number();
                    let seq_part = self.next_sequence_number();
                    let is_refusal = *refusal;

                    out.push(EVT_OUTPUT_ITEM_ADDED, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut item) = root.obj(ITEM) {
                            if let Some(content) = item.arr(keys::CONTENT) {
                                content.close();
                            }
                            item.str(keys::ID, &item_id);
                            item.str(keys::ROLE, keys::ASSISTANT);
                            item.str(keys::STATUS, STATUS_IN_PROGRESS);
                            item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                            item.close();
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq_added);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_ADDED);
                        root.close();
                    });
                    out.push(EVT_CONTENT_PART_ADDED, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        if let Some(mut part) = root.obj(PART) {
                            if is_refusal {
                                part.str(keys::REFUSAL, "");
                                part.str(keys::TYPE, keys::REFUSAL);
                            } else {
                                if let Some(a) = part.arr(keys::ANNOTATIONS) {
                                    a.close();
                                }
                                if let Some(l) = part.arr(keys::LOGPROBS) {
                                    l.close();
                                }
                                part.str(keys::TEXT, "");
                                part.str(keys::TYPE, CONTENT_TYPE_OUTPUT_TEXT);
                            }
                            part.close();
                        }
                        root.u64("sequence_number", seq_part);
                        root.str(keys::TYPE, EVT_CONTENT_PART_ADDED);
                        root.close();
                    });
                }

                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    if !self.mark_tool_open(*index) {
                        return Ok(());
                    }
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_FC, *index)?;
                    self.record_tool_meta(*index, id, name);
                    let wire_idx = self.alloc_wire_index(*index) as u64;
                    let seq = self.next_sequence_number();

                    out.push(EVT_OUTPUT_ITEM_ADDED, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut item) = root.obj(ITEM) {
                            item.str(keys::ARGUMENTS, "");
                            item.str(CALL_ID, id);
                            item.str(keys::ID, &item_id);
                            item.str(keys::NAME, name);
                            item.str(keys::STATUS, STATUS_IN_PROGRESS);
                            item.str(keys::TYPE, ITEM_TYPE_FUNCTION_CALL);
                            item.close();
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_ADDED);
                        root.close();
                    });
                }

                crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => {}

                crate::codec::ir::IrBlockMeta::Thinking { kind } => {
                    if !self.open_reasoning_item(*index) {
                        return Ok(());
                    }
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_RS, *index)?;
                    let is_summary = *kind == Some(crate::codec::ir::IrThinkingKind::Summary);
                    if is_summary {
                        self.mark_summary_reasoning(*index);
                    }
                    let wire_idx = self.alloc_wire_index(*index) as u64;
                    let seq_added = self.next_sequence_number();

                    out.push(EVT_OUTPUT_ITEM_ADDED, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(mut item) = root.obj(ITEM) {
                            if !is_summary {
                                if let Some(c) = item.arr(keys::CONTENT) {
                                    c.close();
                                }
                            }
                            item.str(keys::ID, &item_id);
                            if let Some(s) = item.arr(SUMMARY) {
                                s.close();
                            }
                            item.str(keys::TYPE, ITEM_TYPE_REASONING);
                            item.close();
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq_added);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_ADDED);
                        root.close();
                    });
                    if is_summary {
                        let seq_part = self.next_sequence_number();
                        out.push(EVT_REASONING_SUMMARY_PART_ADDED, |buf| {
                            let mut root = Obj::open(buf);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx);
                            if let Some(mut part) = root.obj(PART) {
                                part.str(keys::TEXT, "");
                                part.str(keys::TYPE, SUMMARY_TEXT);
                                part.close();
                            }
                            root.u64("sequence_number", seq_part);
                            root.u64(SUMMARY_INDEX, 0);
                            root.str(keys::TYPE, EVT_REASONING_SUMMARY_PART_ADDED);
                            root.close();
                        });
                    }
                }
            },

            IrStreamEvent::BlockDelta { index, delta } => match delta {
                crate::codec::ir::IrDelta::TextDelta(text)
                    if !text.is_empty() && self.is_refusal(*index) =>
                {
                    self.require_accumulation(self.append_text(*index, text))?;
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_MSG, *index)?;
                    let wire_idx = self.wire_index(*index) as u64;
                    let seq = self.next_sequence_number();
                    out.push(EVT_REFUSAL_DELTA, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(keys::DELTA, text);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq);
                        root.str(keys::TYPE, EVT_REFUSAL_DELTA);
                        root.close();
                    });
                }

                crate::codec::ir::IrDelta::TextDelta(text) if !text.is_empty() => {
                    self.require_accumulation(self.append_text(*index, text))?;
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_MSG, *index)?;
                    let wire_idx = self.wire_index(*index) as u64;
                    let seq = self.next_sequence_number();
                    out.push(EVT_OUTPUT_TEXT_DELTA, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(keys::DELTA, text);
                        root.str(ITEM_ID, &item_id);
                        if let Some(l) = root.arr(keys::LOGPROBS) {
                            l.close();
                        }
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq);
                        root.str(keys::TYPE, EVT_OUTPUT_TEXT_DELTA);
                        root.close();
                    });
                }

                crate::codec::ir::IrDelta::InputJsonDelta(json_str) => {
                    self.require_accumulation(self.append_tool_arguments(*index, json_str))?;
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_FC, *index)?;
                    let wire_idx = self.wire_index(*index) as u64;
                    let seq = self.next_sequence_number();
                    out.push(EVT_FUNCTION_CALL_ARGS_DELTA, |buf| {
                        let mut root = Obj::open(buf);
                        root.str(keys::DELTA, json_str);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx);
                        root.u64("sequence_number", seq);
                        root.str(keys::TYPE, EVT_FUNCTION_CALL_ARGS_DELTA);
                        root.close();
                    });
                }

                crate::codec::ir::IrDelta::ThinkingDelta(text) if !text.is_empty() => {
                    self.require_accumulation(self.append_reasoning(*index, text))?;
                    let is_summary = self.is_summary_reasoning(*index);
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_RS, *index)?;
                    let wire_idx = self.wire_index(*index) as u64;
                    let seq = self.next_sequence_number();
                    if is_summary {
                        out.push(EVT_REASONING_SUMMARY_TEXT_DELTA, |buf| {
                            let mut root = Obj::open(buf);
                            root.str(keys::DELTA, text);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx);
                            root.u64("sequence_number", seq);
                            root.u64(SUMMARY_INDEX, 0);
                            root.str(keys::TYPE, EVT_REASONING_SUMMARY_TEXT_DELTA);
                            root.close();
                        });
                    } else {
                        out.push(EVT_REASONING_TEXT_DELTA, |buf| {
                            let mut root = Obj::open(buf);
                            root.u64(CONTENT_INDEX, 0);
                            root.str(keys::DELTA, text);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx);
                            root.u64("sequence_number", seq);
                            root.str(keys::TYPE, EVT_REASONING_TEXT_DELTA);
                            root.close();
                        });
                    }
                }

                crate::codec::ir::IrDelta::SignatureDelta(sig) => {
                    self.require_accumulation(self.append_reasoning_signature(*index, sig))?;
                }

                crate::codec::ir::IrDelta::TextDelta(_)
                | crate::codec::ir::IrDelta::ThinkingDelta(_)
                | crate::codec::ir::IrDelta::RedactedReasoningDelta(_) => {}

                crate::codec::ir::IrDelta::MediaDelta(block) => {
                    drop_response_block(block);
                }

                crate::codec::ir::IrDelta::CitationsDelta(cits) => {
                    self.require_accumulation(self.append_citations(*index, cits))?;
                }

                crate::codec::ir::IrDelta::LogprobsDelta(lps) => {
                    self.require_accumulation(self.append_logprobs(*index, lps))?;
                }
            },

            IrStreamEvent::BlockStop { index } => {
                self.restore_deferred_text(*index);
                if self.take_reasoning_open(*index) {
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_RS, *index)?;
                    let text = self.take_reasoning_accum(*index);
                    let summary = self.take_summary_reasoning(*index);
                    let sig = self.take_reasoning_signature(*index);

                    let mut item_bytes = Vec::new();
                    write_reasoning_item_into(
                        &mut item_bytes,
                        &item_id,
                        &text,
                        summary.then_some(crate::codec::ir::IrThinkingKind::Summary),
                        sig.as_deref(),
                    );
                    let wire_idx = self.reserve_output_item(*index, item_bytes.len())?;
                    let wire_idx_u64 = wire_idx as u64;

                    if summary {
                        let seq_text = self.next_sequence_number();
                        let seq_part = self.next_sequence_number();
                        let seq_item = self.next_sequence_number();
                        out.push(EVT_REASONING_SUMMARY_TEXT_DONE, |buf| {
                            let mut root = Obj::open(buf);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx_u64);
                            root.u64("sequence_number", seq_text);
                            root.u64(SUMMARY_INDEX, 0);
                            root.str(keys::TEXT, &text);
                            root.str(keys::TYPE, EVT_REASONING_SUMMARY_TEXT_DONE);
                            root.close();
                        });
                        out.push(EVT_REASONING_SUMMARY_PART_DONE, |buf| {
                            let mut root = Obj::open(buf);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx_u64);
                            if let Some(mut part) = root.obj(PART) {
                                part.str(keys::TEXT, &text);
                                part.str(keys::TYPE, SUMMARY_TEXT);
                                part.close();
                            }
                            root.u64("sequence_number", seq_part);
                            root.u64(SUMMARY_INDEX, 0);
                            root.str(keys::TYPE, EVT_REASONING_SUMMARY_PART_DONE);
                            root.close();
                        });
                        out.push(EVT_OUTPUT_ITEM_DONE, |buf| {
                            let mut root = Obj::open(buf);
                            if let Some(slot) = root.key(ITEM) {
                                slot.extend_from_slice(&item_bytes);
                            }
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx_u64);
                            root.u64("sequence_number", seq_item);
                            root.str(keys::TYPE, EVT_OUTPUT_ITEM_DONE);
                            root.close();
                        });
                    } else {
                        let seq_text = self.next_sequence_number();
                        let seq_item = self.next_sequence_number();
                        out.push(EVT_REASONING_TEXT_DONE, |buf| {
                            let mut root = Obj::open(buf);
                            root.u64(CONTENT_INDEX, 0);
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx_u64);
                            root.u64("sequence_number", seq_text);
                            root.str(keys::TEXT, &text);
                            root.str(keys::TYPE, EVT_REASONING_TEXT_DONE);
                            root.close();
                        });
                        out.push(EVT_OUTPUT_ITEM_DONE, |buf| {
                            let mut root = Obj::open(buf);
                            if let Some(slot) = root.key(ITEM) {
                                slot.extend_from_slice(&item_bytes);
                            }
                            root.str(ITEM_ID, &item_id);
                            root.u64(OUTPUT_INDEX, wire_idx_u64);
                            root.u64("sequence_number", seq_item);
                            root.str(keys::TYPE, EVT_OUTPUT_ITEM_DONE);
                            root.close();
                        });
                    }
                    self.store_output_item(wire_idx, item_bytes);
                } else if self.take_tool_open(*index) {
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_FC, *index)?;
                    let accum = self.take_tool_accum(*index).unwrap_or_default();

                    let mut item_bytes = Vec::new();
                    let mut item = Obj::open(&mut item_bytes);
                    item.str(keys::ARGUMENTS, &accum.arguments);
                    item.str(CALL_ID, &accum.call_id);
                    item.str(keys::ID, &item_id);
                    item.str(keys::NAME, &accum.name);
                    item.str(keys::STATUS, STATUS_COMPLETED);
                    item.str(keys::TYPE, ITEM_TYPE_FUNCTION_CALL);
                    item.close();

                    let wire_idx = self.reserve_output_item(*index, item_bytes.len())?;
                    let wire_idx_u64 = wire_idx as u64;
                    let seq_args = self.next_sequence_number();
                    let seq_item = self.next_sequence_number();

                    out.push(EVT_FUNCTION_CALL_ARGS_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        root.str(keys::ARGUMENTS, &accum.arguments);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.u64("sequence_number", seq_args);
                        root.str(keys::TYPE, EVT_FUNCTION_CALL_ARGS_DONE);
                        root.close();
                    });
                    out.push(EVT_OUTPUT_ITEM_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(slot) = root.key(ITEM) {
                            slot.extend_from_slice(&item_bytes);
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.u64("sequence_number", seq_item);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_DONE);
                        root.close();
                    });
                    self.store_output_item(wire_idx, item_bytes);
                } else if self.is_refusal(*index) && self.take_text_open(*index) {
                    self.take_refusal(*index);
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_MSG, *index)?;
                    let text = self.take_text_accum(*index);
                    let _ = self.take_citation_accum(*index);
                    let _ = self.take_logprob_accum(*index);

                    let mut part_bytes = Vec::new();
                    let mut part = Obj::open(&mut part_bytes);
                    part.str(keys::REFUSAL, &text);
                    part.str(keys::TYPE, keys::REFUSAL);
                    part.close();

                    let mut item_bytes = Vec::new();
                    let mut item = Obj::open(&mut item_bytes);
                    if let Some(mut content) = item.arr(keys::CONTENT) {
                        content.item().extend_from_slice(&part_bytes);
                        content.close();
                    }
                    item.str(keys::ID, &item_id);
                    item.str(keys::ROLE, keys::ASSISTANT);
                    item.str(keys::STATUS, STATUS_COMPLETED);
                    item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                    item.close();

                    let wire_idx = self.reserve_output_item(*index, item_bytes.len())?;
                    let wire_idx_u64 = wire_idx as u64;
                    let seq_refusal = self.next_sequence_number();
                    let seq_part = self.next_sequence_number();
                    let seq_item = self.next_sequence_number();

                    out.push(EVT_REFUSAL_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.str(keys::REFUSAL, &text);
                        root.u64("sequence_number", seq_refusal);
                        root.str(keys::TYPE, EVT_REFUSAL_DONE);
                        root.close();
                    });
                    out.push(EVT_CONTENT_PART_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        if let Some(slot) = root.key(PART) {
                            slot.extend_from_slice(&part_bytes);
                        }
                        root.u64("sequence_number", seq_part);
                        root.str(keys::TYPE, EVT_CONTENT_PART_DONE);
                        root.close();
                    });
                    out.push(EVT_OUTPUT_ITEM_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(slot) = root.key(ITEM) {
                            slot.extend_from_slice(&item_bytes);
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.u64("sequence_number", seq_item);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_DONE);
                        root.close();
                    });
                    self.store_output_item(wire_idx, item_bytes);
                } else if self.take_text_open(*index) {
                    let item_id = self.item_id_for(host, ITEM_ID_PREFIX_MSG, *index)?;
                    let text = self.take_text_accum(*index);
                    let citations = self.take_citation_accum(*index);
                    let logprobs = self.take_logprob_accum(*index);

                    let mut part_bytes = Vec::new();
                    let mut part = Obj::open(&mut part_bytes);
                    if let Some(mut anns) = part.arr(keys::ANNOTATIONS) {
                        crate::codec::url_citation_wire::write_url_annotations(
                            &mut anns, &text, 0, &citations,
                        );
                        super::write_file_annotations(&mut anns, &citations);
                        anns.close();
                    }
                    if let Some(mut lps) = part.arr(keys::LOGPROBS) {
                        crate::codec::logprob_wire::write_logprob_content_into(&logprobs, &mut lps);
                        lps.close();
                    }
                    part.str(keys::TEXT, &text);
                    part.str(keys::TYPE, CONTENT_TYPE_OUTPUT_TEXT);
                    part.close();

                    let mut item_bytes = Vec::new();
                    let mut item = Obj::open(&mut item_bytes);
                    if let Some(mut content) = item.arr(keys::CONTENT) {
                        content.item().extend_from_slice(&part_bytes);
                        content.close();
                    }
                    item.str(keys::ID, &item_id);
                    item.str(keys::ROLE, keys::ASSISTANT);
                    item.str(keys::STATUS, STATUS_COMPLETED);
                    item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                    item.close();

                    let wire_idx = self.reserve_output_item(*index, item_bytes.len())?;
                    let wire_idx_u64 = wire_idx as u64;
                    let seq_text = self.next_sequence_number();
                    let seq_part = self.next_sequence_number();
                    let seq_item = self.next_sequence_number();

                    out.push(EVT_OUTPUT_TEXT_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(ITEM_ID, &item_id);
                        if let Some(mut lps) = root.arr(keys::LOGPROBS) {
                            crate::codec::logprob_wire::write_event_logprobs_into(
                                &logprobs, &mut lps,
                            );
                            lps.close();
                        }
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.u64("sequence_number", seq_text);
                        root.str(keys::TEXT, &text);
                        root.str(keys::TYPE, EVT_OUTPUT_TEXT_DONE);
                        root.close();
                    });
                    out.push(EVT_CONTENT_PART_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        root.u64(CONTENT_INDEX, 0);
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        if let Some(slot) = root.key(PART) {
                            slot.extend_from_slice(&part_bytes);
                        }
                        root.u64("sequence_number", seq_part);
                        root.str(keys::TYPE, EVT_CONTENT_PART_DONE);
                        root.close();
                    });
                    out.push(EVT_OUTPUT_ITEM_DONE, |buf| {
                        let mut root = Obj::open(buf);
                        if let Some(slot) = root.key(ITEM) {
                            slot.extend_from_slice(&item_bytes);
                        }
                        root.str(ITEM_ID, &item_id);
                        root.u64(OUTPUT_INDEX, wire_idx_u64);
                        root.u64("sequence_number", seq_item);
                        root.str(keys::TYPE, EVT_OUTPUT_ITEM_DONE);
                        root.close();
                    });
                    self.store_output_item(wire_idx, item_bytes);
                }
            }

            IrStreamEvent::MessageDelta {
                stop_reason: Some(stop_reason),
                usage,
                stop_sequence: _,
                stop_detail: _,
            } => {
                if self.failed.load(Ordering::Relaxed) {
                    return Ok(());
                }

                let generation_failed = *stop_reason == crate::codec::ir::IrStopReason::Error;
                let status = write_responses_status(*stop_reason);
                let response_id = self.carried_or_mint_response_id(host)?;
                let created_at = self.carried_created_at(host);
                let model = self.carried_model();
                let incomplete_reason = (status == STATUS_INCOMPLETE)
                    .then(|| write_responses_incomplete_reason(*stop_reason));
                let error = generation_failed.then(|| {
                    self.failed.store(true, Ordering::Relaxed);
                    (ERR_TYPE_SERVER_ERROR, keys::ERROR_WORD)
                });
                let served_tier =
                    usage.detail.service_tier.as_deref().and_then(|t| {
                        crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t)
                    });
                let echo = self.carried_request_echo();

                let items = self.drain_output_items();
                let mut output_buf = Vec::new();
                let output_json: &[u8] = if items.is_empty() {
                    b"[]"
                } else {
                    let mut arr = Arr::open(&mut output_buf);
                    for item in &items {
                        arr.item().extend_from_slice(item);
                    }
                    arr.close();
                    &output_buf
                };

                let event_name = match status {
                    STATUS_FAILED => EVT_RESPONSE_FAILED,
                    STATUS_INCOMPLETE => EVT_RESPONSE_INCOMPLETE,
                    _ => EVT_RESPONSE_COMPLETED,
                };
                let seq = self.next_sequence_number();

                out.push(event_name, |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(slot) = root.key(keys::RESPONSE) {
                        write_response_object_into(
                            slot,
                            host,
                            ResponseObject {
                                id: &response_id,
                                created_at,
                                status,
                                model: &model,
                                output_json,
                                error,
                                incomplete_reason,
                                served_tier,
                                usage: Some(usage),
                                echo: echo.as_ref(),
                                unstated_sampling: None,
                                full_resource: true,
                            },
                        );
                    }
                    root.u64("sequence_number", seq);
                    root.str(keys::TYPE, event_name);
                    root.close();
                });
            }

            IrStreamEvent::MessageDelta {
                stop_reason: None, ..
            }
            | IrStreamEvent::MessageStop => {}

            IrStreamEvent::Error(err) => {
                let message = err.provider_signal.as_deref().unwrap_or(keys::ERROR_WORD);
                let code = responses_error_code(err);
                let response_id = self.carried_or_mint_response_id(host)?;
                let created_at = self.carried_created_at(host);
                let model = self.carried_model();
                let echo = self.carried_request_echo();
                let full_resource = message != crate::codec::framework::STREAM_ABORT_DETAIL;

                self.failed.store(true, Ordering::Relaxed);
                let seq = self.next_sequence_number();

                out.push(EVT_RESPONSE_FAILED, |buf| {
                    let mut root = Obj::open(buf);
                    if let Some(slot) = root.key(keys::RESPONSE) {
                        write_response_object_into(
                            slot,
                            host,
                            ResponseObject {
                                id: &response_id,
                                created_at,
                                status: STATUS_FAILED,
                                model: &model,
                                output_json: b"[]",
                                error: Some((code, message)),
                                incomplete_reason: None,
                                served_tier: None,
                                usage: None,
                                echo: echo.as_ref(),
                                unstated_sampling: None,
                                full_resource,
                            },
                        );
                    }
                    root.u64("sequence_number", seq);
                    root.str(keys::TYPE, EVT_RESPONSE_FAILED);
                    root.close();
                });
            }
        }

        Ok(())
    }

    /// Write the whole answer directly into `out` as canonical JSON, with no intermediate DOM
    /// tree.
    fn write_response_bytes(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        out: &mut Vec<u8>,
    ) -> Result<(), IrError> {
        if resp.audio.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("choices[].message.audio"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping native Chat audio on Responses egress: no native output-audio item"
            );
        }

        let status = resp
            .stop_reason
            .map(write_responses_status)
            .unwrap_or(STATUS_COMPLETED);

        let mut output_buf = Vec::new();
        {
            let mut output_arr = Arr::open(&mut output_buf);
            let mut pending_logprobs: Option<&[crate::codec::ir::IrTokenLogprob]> =
                Some(&resp.logprobs);
            for (block_index, block) in resp.content.iter().enumerate() {
                let _block_origin =
                    crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

                match block {
                    crate::codec::ir::IrBlock::Text {
                        text,
                        refusal: true,
                        ..
                    } => {
                        if text.is_empty() {
                            continue;
                        }
                        let id = synthesize_item_id(host, ITEM_ID_PREFIX_MSG)?;
                        let mut item = output_arr.obj();
                        if let Some(mut content) = item.arr(keys::CONTENT) {
                            let mut part = content.obj();
                            part.str(keys::REFUSAL, text);
                            part.str(keys::TYPE, keys::REFUSAL);
                            part.close();
                            content.close();
                        }
                        item.str(keys::ID, &id);
                        item.str(keys::ROLE, keys::ASSISTANT);
                        item.str(keys::STATUS, STATUS_COMPLETED);
                        item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                        item.close();
                    }
                    crate::codec::ir::IrBlock::Text {
                        text, citations, ..
                    } => {
                        if text.is_empty() {
                            continue;
                        }
                        let lps_slice = pending_logprobs.take().unwrap_or(&[]);
                        let id = synthesize_item_id(host, ITEM_ID_PREFIX_MSG)?;
                        let mut item = output_arr.obj();
                        if let Some(mut content) = item.arr(keys::CONTENT) {
                            let mut part = content.obj();
                            if let Some(mut anns) = part.arr(keys::ANNOTATIONS) {
                                crate::codec::url_citation_wire::write_url_annotations(
                                    &mut anns, text, 0, citations,
                                );
                                super::write_file_annotations(&mut anns, citations);
                                anns.close();
                            }
                            if let Some(mut lps) = part.arr(keys::LOGPROBS) {
                                crate::codec::logprob_wire::write_logprob_content_into(
                                    lps_slice, &mut lps,
                                );
                                lps.close();
                            }
                            part.str(keys::TEXT, text);
                            part.str(keys::TYPE, CONTENT_TYPE_OUTPUT_TEXT);
                            part.close();
                            content.close();
                        }
                        item.str(keys::ID, &id);
                        item.str(keys::ROLE, keys::ASSISTANT);
                        item.str(keys::STATUS, STATUS_COMPLETED);
                        item.str(keys::TYPE, ITEM_TYPE_MESSAGE);
                        item.close();
                    }
                    crate::codec::ir::IrBlock::ToolUse {
                        id, name, input, ..
                    } => {
                        let item_id = synthesize_item_id(host, ITEM_ID_PREFIX_FC)?;
                        let item_status = if status == STATUS_COMPLETED {
                            STATUS_COMPLETED
                        } else {
                            STATUS_INCOMPLETE
                        };
                        let mut item = output_arr.obj();
                        crate::codec::dialect::write_tool_arguments(
                            &mut item,
                            keys::ARGUMENTS,
                            input,
                        );
                        item.str(CALL_ID, id);
                        item.str(keys::ID, &item_id);
                        item.str(keys::NAME, name);
                        item.str(keys::STATUS, item_status);
                        item.str(keys::TYPE, ITEM_TYPE_FUNCTION_CALL);
                        item.close();
                    }
                    crate::codec::ir::IrBlock::Thinking {
                        text,
                        signature,
                        redacted,
                        kind,
                        ..
                    } => {
                        if *redacted {
                            continue;
                        }
                        let emit_sig = signature.as_deref();
                        if text.is_empty() && emit_sig.is_none() {
                            continue;
                        }
                        let id = synthesize_item_id(host, ITEM_ID_PREFIX_RS)?;
                        write_reasoning_item_into(output_arr.item(), &id, text, *kind, emit_sig);
                    }
                    crate::codec::ir::IrBlock::ToolResult { .. }
                    | crate::codec::ir::IrBlock::Json(_)
                    | crate::codec::ir::IrBlock::Image { .. }
                    | crate::codec::ir::IrBlock::Media { .. } => drop_response_block(block),

                    crate::codec::ir::IrBlock::HostedToolRecord {
                        call_id,
                        status: rec_status,
                        results,
                        ..
                    } => {
                        let mut ws_bytes = Vec::new();
                        super::write_web_search_call_into(
                            &mut ws_bytes,
                            host,
                            call_id.as_deref(),
                            rec_status.as_deref(),
                            results,
                        )?;
                        output_arr.item().extend_from_slice(&ws_bytes);
                    }
                }
            }
            output_arr.close();
        }

        let id = Self::whole_body_response_id(host, resp.id.clone())?;
        let created_at = resp
            .created
            .unwrap_or_else(|| self.default_created_at(host));
        let served_tier = resp
            .usage
            .detail
            .service_tier
            .as_deref()
            .and_then(|t| crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t));
        let error = (status == STATUS_FAILED).then_some((ERR_TYPE_SERVER_ERROR, keys::ERROR_WORD));
        let incomplete_reason = (status == STATUS_INCOMPLETE).then(|| {
            resp.stop_reason
                .map(write_responses_incomplete_reason)
                .unwrap_or(INCOMPLETE_REASON_OTHER)
        });
        let echo = resp.request_echo.as_ref().and_then(legacy::to_contract);

        write_response_object_into(
            out,
            host,
            ResponseObject {
                id: &id,
                created_at,
                status,
                model: resp.model.as_deref().unwrap_or(DEFAULT_MODEL),
                output_json: &output_buf,
                error,
                incomplete_reason,
                served_tier,
                usage: Some(&resp.usage),
                echo: echo.as_ref(),
                unstated_sampling: Some(1.0),
                full_resource: true,
            },
        );
        Ok(())
    }
}

/// Write one IR image as a Responses `input_image` part straight into `out`, returning `true` when
/// representable.
fn write_input_image_part_into(
    source: &crate::codec::ir::IrImageSource,
    detail: Option<crate::codec::ir::IrImageDetail>,
    out: &mut Vec<u8>,
) -> bool {
    let detail = detail.unwrap_or(crate::codec::ir::IrImageDetail::Auto);
    if let Some(id) = super::super::url_citation_wire::files_api_id(source) {
        let mut obj = Obj::open(out);
        obj.str(keys::DETAIL, detail.as_str());
        obj.str(keys::FILE_ID, id);
        obj.str(keys::TYPE, INPUT_IMAGE);
        obj.close();
        return true;
    }
    match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            let Some(id) = value.tree().get(keys::FILE_ID).and_then(|i| i.as_str()) else {
                return false;
            };
            let mut obj = Obj::open(out);
            obj.str(keys::DETAIL, detail.as_str());
            obj.str(keys::FILE_ID, id);
            obj.str(keys::TYPE, INPUT_IMAGE);
            obj.close();
            true
        }
        crate::codec::ir::IrImageSource::Vendor { .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::IMAGE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping unresolvable foreign vendor image reference on Responses egress: no \
                 cross-vendor analog"
            );
            false
        }
        url_or_b64 => match super::super::ir_encode::image_url_from_ir(url_or_b64) {
            Some(image_url) => {
                let mut obj = Obj::open(out);
                obj.str(keys::DETAIL, detail.as_str());
                obj.str(keys::IMAGE_URL, &image_url);
                obj.str(keys::TYPE, INPUT_IMAGE);
                obj.close();
                true
            }
            None => false,
        },
    }
}

/// Write one IR attachment as a Responses `input_file` part straight into `out`, returning `true`
/// when representable.
fn write_input_file_part_into(
    kind: crate::codec::ir::IrMediaKind,
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
    origin: Option<&crate::codec::ir::IrBlockOrigin>,
    out: &mut Vec<u8>,
) -> bool {
    if kind != crate::codec::ir::IrMediaKind::Document && !origin::is_input_file(origin) {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::block(kind.as_str()),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [media_kind = kind.as_str(),],
            "dropping attachment on Responses egress: the input surface has an `input_file` part \
             and no audio or video part; the block is NOT emitted"
        );
        return false;
    }
    enum FileRef<'a> {
        Data(String),
        Id(&'a str),
        Url(&'a str),
    }
    let file_ref = match source {
        crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
            FileRef::Data(format!("data:{media_type};base64,{data}"))
        }
        crate::codec::ir::IrImageSource::Url(url)
        | crate::codec::ir::IrImageSource::UrlWithMime { url, .. } => FileRef::Url(url),
        crate::codec::ir::IrImageSource::Vendor { .. }
            if super::super::url_citation_wire::files_api_id(source).is_some() =>
        {
            let Some(id) = super::super::url_citation_wire::files_api_id(source) else {
                return false;
            };
            FileRef::Id(id)
        }
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            let Some(id) = value.tree().get(keys::FILE_ID).and_then(|i| i.as_str()) else {
                return false;
            };
            FileRef::Id(id)
        }
        crate::codec::ir::IrImageSource::Vendor { vendor, .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::DOCUMENT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [vendor = %vendor, ],
                "dropping document attachment on Responses egress: the source is a foreign vendor \
                 file handle this backend cannot resolve; the block is NOT emitted"
            );
            return false;
        }
    };
    let mut obj = Obj::open(out);
    match &file_ref {
        FileRef::Data(data) => obj.str(keys::FILE_DATA, data),
        FileRef::Id(id) => obj.str(keys::FILE_ID, id),
        FileRef::Url(url) => obj.str(FILE_URL, url),
    }
    if let Some(n) = name {
        obj.str(keys::FILENAME, n);
    }
    obj.str(keys::TYPE, INPUT_FILE);
    obj.close();
    true
}

fn write_function_call_output_item_into(
    tool_use_id: &str,
    content: &[crate::codec::ir::IrBlock],
    is_error: bool,
    origin: Option<&crate::codec::ir::IrBlockOrigin>,
    out: &mut Vec<u8>,
) {
    let dialect = origin
        .and_then(|origin| origin.source)
        .map(|source| source.dialect);
    let dropped_member = match (dialect, is_error) {
        (Some("anthropic"), true) => Some("is_error"),
        (Some("bedrock"), true) => Some(keys::STATUS),
        _ => None,
    };
    if let Some(member) = dropped_member {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member(member),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping a tool result error flag on Responses egress. \
             function_call_output has no tool error field"
        );
    }
    let children = origin
        .map(|origin| origin.children.as_slice())
        .unwrap_or_default();
    let mut obj = Obj::open(out);
    obj.str(CALL_ID, tool_use_id);
    if let Some(slot) = obj.key(keys::OUTPUT) {
        write_function_call_output_value_into(content, children, slot);
    }
    obj.str(keys::TYPE, FUNCTION_CALL_OUTPUT);
    obj.close();
}

/// Write a `ToolResult`'s content as `function_call_output.output` (RSP-10): a string, or an array
/// of `input_text` / `input_image` / `input_file` parts.
fn write_function_call_output_value_into(
    content: &[crate::codec::ir::IrBlock],
    origins: &[crate::codec::ir::IrBlockOrigin],
    out: &mut Vec<u8>,
) {
    let text_of = |b: &crate::codec::ir::IrBlock| -> Option<String> {
        match b {
            crate::codec::ir::IrBlock::Text { text, .. } => Some(text.clone()),
            crate::codec::ir::IrBlock::Json(v) => Some(v.tree().to_string()),
            _ => None,
        }
    };
    let has_attachment = content.iter().any(|b| {
        matches!(
            b,
            crate::codec::ir::IrBlock::Image { .. } | crate::codec::ir::IrBlock::Media { .. }
        )
    });
    if !has_attachment {
        let joined: String = content.iter().filter_map(text_of).collect();
        crate::codec::wire::put_str(out, &joined);
        return;
    }
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for (block_index, block) in content.iter().enumerate() {
        let _block_origin = crate::codec::drops::child_scope(block_index);
        let mut part = Vec::new();
        match block {
            crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                if write_input_image_part_into(source, *detail, &mut part) {
                    parts.push(part);
                }
            }
            crate::codec::ir::IrBlock::Media {
                kind, source, name, ..
            } => {
                if write_input_file_part_into(
                    *kind,
                    source,
                    name.as_deref(),
                    origins.get(block_index),
                    &mut part,
                ) {
                    parts.push(part);
                }
            }
            other => {
                if let Some(text) = text_of(other) {
                    let mut p = Obj::open(&mut part);
                    p.str(keys::TEXT, &text);
                    p.str(keys::TYPE, CONTENT_TYPE_INPUT_TEXT);
                    p.close();
                    parts.push(part);
                }
            }
        }
    }
    if parts.is_empty() {
        crate::codec::wire::put_str(out, "");
        return;
    }
    let mut arr = Arr::open(out);
    for part in parts {
        arr.item().extend_from_slice(&part);
    }
    arr.close();
}

/// The response surface cannot carry a generated attachment. The scoped source origin names the
/// loss; neither media bytes nor source URLs are included in diagnostics.
fn drop_response_block(block: &crate::codec::ir::IrBlock) {
    crate::codec::drops::writer_drop!(
        crate::codec::drops::block(block.kind_name()),
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [],
        "dropping an answer block on Responses egress: no native output item"
    );
}
