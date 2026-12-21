use super::*;
use crate::codec::json::object;
use crate::codec::wire::{Arr, Obj};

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
        model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> serde_json::Value {
        match self.request_tree(host, req, model, caps) {
            Ok(tree) => legacy::from_contract(&tree).unwrap_or_default(),
            Err(_) => self.encoding_failure(host),
        }
    }

    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        self.request_tree(host, req, model, caps)
            .map(|tree| legacy::from_contract(&tree).unwrap_or_default())
    }

    #[cfg(test)]
    fn try_write_request_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<Option<Value>, IrError> {
        self.request_tree(host, req, model, caps)
            .map(crate::codec::json::to_contract)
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
        let tree = self
            .request_tree(host, req, lane.model, lane.caps)
            .map_err(WriteRefusal::Ir)?;
        let mut tree = crate::codec::json::to_contract(tree).ok_or(WriteRefusal::Unencodable)?;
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
    /// The request body written as the plane's tree.
    fn request_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &crate::codec::egress_prep::LaneCaps,
    ) -> Result<Value, IrError> {
        let mut out = Map::new();
        let mut input_arr: Vec<Value> = Vec::new();

        if !req.system.is_empty() {
            // The text blocks joined by "\n", written straight into the one String the wire value
            // owns (no per-block copies, no intermediate Vec).
            let mut instructions = String::new();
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

            if !instructions.is_empty() {
                if req.system_role == Some(crate::codec::ir::IrSystemRole::Developer) {
                    input_arr.push(object(&mut [
                        (
                            keys::ROLE,
                            Value::from(crate::codec::ir::IrSystemRole::Developer.as_str()),
                        ),
                        (keys::CONTENT, Value::from(instructions.as_str())),
                    ]));
                } else {
                    out.insert(
                        keys::INSTRUCTIONS.to_owned(),
                        Value::from(instructions.as_str()),
                    );
                }
            }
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

                    let mut content_arr: Vec<Value> = Vec::new();

                    let mut assistant_output = false;
                    let flush_content = |content: &mut Vec<Value>,
                                         input: &mut Vec<Value>,
                                         output|
                     -> Result<(), IrError> {
                        if !content.is_empty() {
                            let parts = std::mem::take(content);
                            let item = if output {
                                let id = synthesize_item_id(host, ITEM_ID_PREFIX_MSG)?;
                                object(&mut [
                                    (keys::TYPE, Value::from(ITEM_TYPE_MESSAGE)),
                                    (keys::ID, Value::from(id.as_str())),
                                    (keys::ROLE, Value::from(keys::ASSISTANT)),
                                    (keys::STATUS, Value::from(STATUS_COMPLETED)),
                                    (keys::CONTENT, Value::from(parts)),
                                ])
                            } else {
                                object(&mut [
                                    (keys::ROLE, Value::from(role_str)),
                                    (keys::CONTENT, Value::from(parts)),
                                ])
                            };
                            input.push(item);
                        }
                        Ok(())
                    };
                    for (block_index, block) in msg.content.iter().enumerate() {
                        let origin = message_origins.get(block_index);
                        let _block_scope = crate::codec::drops::block_scope(origin);

                        let (is_output, part) = match block {
                            crate::codec::ir::IrBlock::Text {
                                text,
                                refusal: true,
                                ..
                            } if role_str == keys::ASSISTANT => (
                                true,
                                object(&mut [
                                    (keys::TYPE, Value::from(keys::REFUSAL)),
                                    (keys::REFUSAL, Value::from(text.as_str())),
                                ]),
                            ),
                            crate::codec::ir::IrBlock::Text {
                                text, citations, ..
                            } if role_str == keys::ASSISTANT => {
                                let mut annotations =
                                    super::wire_url_annotations(text, 0, citations);
                                annotations.extend(super::file_annotations(citations));
                                (
                                    true,
                                    object(&mut [
                                        (keys::TYPE, Value::from(CONTENT_TYPE_OUTPUT_TEXT)),
                                        (keys::TEXT, Value::from(text.as_str())),
                                        (keys::ANNOTATIONS, Value::from(annotations)),
                                        (keys::LOGPROBS, Value::Array(Vec::new())),
                                    ]),
                                )
                            }
                            crate::codec::ir::IrBlock::Text { text, .. } => (
                                false,
                                object(&mut [
                                    (keys::TYPE, Value::from(CONTENT_TYPE_INPUT_TEXT)),
                                    (keys::TEXT, Value::from(text.as_str())),
                                ]),
                            ),
                            crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                                let Some(part) = input_image_part(source, *detail) else {
                                    continue;
                                };
                                (false, part)
                            }
                            crate::codec::ir::IrBlock::Media {
                                kind, source, name, ..
                            } => {
                                let Some(part) =
                                    input_file_part(*kind, source, name.as_deref(), origin)
                                else {
                                    continue;
                                };
                                (false, part)
                            }
                            crate::codec::ir::IrBlock::Json(_)
                            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => continue,
                            crate::codec::ir::IrBlock::ToolUse {
                                id, name, input, ..
                            } => {
                                flush_content(&mut content_arr, &mut input_arr, assistant_output)?;
                                input_arr.push(function_call_item(None, id, name, input));
                                continue;
                            }
                            crate::codec::ir::IrBlock::ToolResult {
                                tool_use_id,
                                content,
                                is_error,
                                ..
                            } => {
                                flush_content(&mut content_arr, &mut input_arr, assistant_output)?;
                                input_arr.push(function_call_output_item(
                                    tool_use_id,
                                    content,
                                    *is_error,
                                    origin,
                                ));
                                continue;
                            }

                            crate::codec::ir::IrBlock::Thinking {
                                text,
                                signature,
                                redacted,
                                kind,
                                signature_origin,
                                ..
                            } if !*redacted && msg.role == crate::codec::ir::IrRole::Assistant => {
                                let emit_sig = signature
                                    .as_deref()
                                    .filter(|_| super::slots::own_signature(*signature_origin));
                                if signature.is_some() && emit_sig.is_none() {
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::THINKING,
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [origin = ?signature_origin, ],
                                        "dropping a foreign reasoning signature on Responses egress: \
                                         `encrypted_content` accepts only an OpenAI-minted blob");
                                }

                                if !text.is_empty() || emit_sig.is_some() {
                                    let mut item = Map::new();
                                    let id = synthesize_item_id(host, ITEM_ID_PREFIX_RS)?;
                                    item.insert(
                                        keys::TYPE.to_owned(),
                                        Value::from(ITEM_TYPE_REASONING),
                                    );
                                    item.insert(keys::ID.to_owned(), Value::from(id.as_str()));

                                    super::write_reasoning_text_tree(&mut item, text, *kind);
                                    if let Some(sig) = emit_sig {
                                        item.insert(ENCRYPTED_CONTENT.to_owned(), Value::from(sig));
                                    }
                                    flush_content(
                                        &mut content_arr,
                                        &mut input_arr,
                                        assistant_output,
                                    )?;
                                    input_arr.push(Value::from(item));
                                }
                                continue;
                            }

                            crate::codec::ir::IrBlock::Thinking { redacted, .. } if !*redacted => {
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
                            flush_content(&mut content_arr, &mut input_arr, assistant_output)?;
                            assistant_output = is_output;
                        }
                        content_arr.push(part);
                    }

                    flush_content(&mut content_arr, &mut input_arr, assistant_output)?;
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
                            input_arr.push(function_call_output_item(
                                tool_use_id,
                                content,
                                *is_error,
                                origin,
                            ));
                        }
                    }
                }

                crate::codec::ir::IrRole::System => {}
            }
        }

        if !input_arr.is_empty() {
            out.insert(keys::INPUT.to_owned(), Value::from(input_arr));
        }

        // Function tools then hosted tools, written into the one array the wire value owns; there
        // are tools exactly when that array is non-empty.
        let mut tools_arr: Vec<Value> = Vec::new();
        for tool in &req.tools {
            if let Some(hosted) = tool.hosted.as_ref().map(crate::codec::ir::IrJson::tree) {
                tools_arr.extend(legacy::to_contract(hosted));
                continue;
            }
            let mut tool_obj = Map::new();
            tool_obj.insert(keys::TYPE.to_owned(), Value::from(keys::FUNCTION));
            tool_obj.insert(keys::NAME.to_owned(), Value::from(tool.name.as_str()));

            if let Some(desc) = &tool.description {
                tool_obj.insert(keys::DESCRIPTION.to_owned(), Value::from(desc.as_str()));
            }

            let params = if !tool.input_schema.is_null() {
                tool.input_schema.to_tree()
            } else {
                Value::Object(Map::new())
            };
            tool_obj.insert(keys::PARAMETERS.to_owned(), params);

            // CreateResponse's FunctionTool requires `strict` (a boolean or null): a tool whose
            // caller stated no strictness is written `null`, the far end's own default.
            tool_obj.insert(
                keys::STRICT.to_owned(),
                tool.strict.map_or(Value::Null, Value::from),
            );

            tools_arr.push(Value::from(tool_obj));
        }
        tools_arr.extend(
            req.hosted_tools
                .iter()
                .filter_map(super::write_hosted_tool_tree),
        );
        let has_tools = !tools_arr.is_empty();
        if has_tools {
            out.insert(keys::TOOLS.to_owned(), Value::from(tools_arr));
        }

        if let Some(names) = &req.allowed_tools {
            if !has_tools {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOL_CHOICE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping allowed_tools tool_choice on Responses egress: tool_choice is only \
                     allowed when tools are specified"
                );
            } else {
                out.insert(
                    keys::TOOL_CHOICE.to_owned(),
                    super::write_allowed_tools_tree(names, req.tool_choice.as_ref()),
                );
            }
        } else if let Some(tc) = &req.tool_choice {
            if !has_tools {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOL_CHOICE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping tool_choice on Responses egress: tool_choice is only allowed when \
                     tools are specified (likely because the hosted tools that carried it were \
                     stripped on the cross-protocol seam)"
                );
            } else {
                out.insert(
                    keys::TOOL_CHOICE.to_owned(),
                    write_responses_tool_choice(tc),
                );
            }
        }

        if let Some(parallel) = req.parallel_tool_calls {
            if !has_tools {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::PARALLEL_TOOL_CALLS,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping parallel_tool_calls on Responses egress: it has no accompanying \
                     tools (likely because the hosted tools that carried it were stripped on the \
                     cross-protocol seam), so the backend's default parallelism applies"
                );
            } else {
                out.insert(keys::PARALLEL_TOOL_CALLS.to_owned(), Value::from(parallel));
            }
        }

        if let Some(max_tokens) = req.max_tokens {
            out.insert(
                INCOMPLETE_REASON_MAX_OUTPUT.to_owned(),
                Value::from(u64::from(max_tokens)),
            );
        }

        if let Some(top_logprobs) = req.top_logprobs {
            out.insert(
                keys::TOP_LOGPROBS.to_owned(),
                Value::from(u64::from(top_logprobs)),
            );
        }

        if let Some(user) = &req.user {
            out.insert(keys::USER.to_owned(), Value::from(user.as_str()));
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

        if let Some(rf) = &req.response_format {
            let format = write_text_format(rf);

            let mut text_obj = req
                .extra
                .get(keys::TEXT)
                .and_then(legacy::to_contract)
                .filter(|t| t.is_object())
                .unwrap_or_else(|| Value::Object(Map::new()));
            text_obj[keys::FORMAT] = format;
            out.insert(keys::TEXT.to_owned(), text_obj);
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
                merge_member(&mut out, key, value);
            }
        }

        out.insert(keys::STREAM.to_owned(), Value::from(req.stream));

        if req.reasoning == Some(crate::codec::ir::IrReasoningAsk::Off) {
            if !req.extra.contains_key(keys::REASONING) {
                if caps.reasoning_none {
                    out.insert(
                        keys::REASONING.to_owned(),
                        object(&mut [(keys::EFFORT, Value::from(keys::NONE_WORD))]),
                    );
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::REASONING,
                        &crate::codec::diagnostics::IR_DROP_REASONING,
                        [],
                        "omitting reasoning OFF on Responses egress: reasoning.effort \"none\" is \
                         not accepted by every OpenAI reasoning model and this lane does not \
                         declare it"
                    );
                }
            }
        } else if let Some(ask) = req.reasoning {
            if !req.extra.contains_key(keys::REASONING) {
                let table = req
                    .reasoning_budgets
                    .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS);
                match ask.to_effort(table) {
                    Some(effort) => {
                        out.insert(
                            keys::REASONING.to_owned(),
                            object(&mut [(keys::EFFORT, Value::from(effort.as_three_word_str()))]),
                        );
                    }

                    None => crate::codec::drops::writer_drop!(
                        crate::codec::drops::REASONING,
                        &crate::codec::diagnostics::IR_DROP_REASONING,
                        [],
                        "dropping a \"model decides\" reasoning ask on Responses egress: \
                         reasoning.effort has no dynamic form"
                    ),
                }
            }
        }

        for (key, value) in &req.extra {
            if key == keys::TEXT && req.response_format.is_some() {
                continue;
            }
            out.insert(key.clone(), legacy::to_contract(value).unwrap_or_default());
        }

        if req.logprobs == Some(true) {
            let include = out
                .entry(INCLUDE)
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = include.as_array_mut() {
                if !arr
                    .iter()
                    .any(|v| v.as_str() == Some(INCLUDE_OUTPUT_TEXT_LOGPROBS))
                {
                    arr.push(Value::from(INCLUDE_OUTPUT_TEXT_LOGPROBS));
                }
            }
        }

        Ok(Value::from(out))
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

/// One IR image to a Responses `input_image` part, or `None` when the source has no Responses
/// form.
fn input_image_part(
    source: &crate::codec::ir::IrImageSource,
    detail: Option<crate::codec::ir::IrImageDetail>,
) -> Option<Value> {
    let mut part = input_image_source_part(source)?;
    // InputImageContent requires `detail`: an image whose caller stated none asks for `auto`, the
    // far end's own default.
    let detail = detail.unwrap_or(crate::codec::ir::IrImageDetail::Auto);
    if let Some(obj) = part.as_object_mut() {
        obj.insert(keys::DETAIL.to_owned(), Value::from(detail.as_str()));
    }
    Some(part)
}

/// The source half of [`input_image_part`].
fn input_image_source_part(source: &crate::codec::ir::IrImageSource) -> Option<Value> {
    if let Some(id) = super::super::url_citation_wire::files_api_id(source) {
        return Some(object(&mut [
            (keys::TYPE, Value::from(INPUT_IMAGE)),
            (keys::FILE_ID, Value::from(id)),
        ]));
    }
    match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            value
                .tree()
                .get(keys::FILE_ID)
                .and_then(|i| i.as_str())
                .map(|id| {
                    object(&mut [
                        (keys::TYPE, Value::from(INPUT_IMAGE)),
                        (keys::FILE_ID, Value::from(id)),
                    ])
                })
        }

        crate::codec::ir::IrImageSource::Vendor { .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::IMAGE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping unresolvable foreign vendor image reference on Responses egress: no \
                 cross-vendor analog"
            );
            None
        }

        url_or_b64 => super::super::ir_encode::image_url_from_ir(url_or_b64).map(|image_url| {
            object(&mut [
                (keys::TYPE, Value::from(INPUT_IMAGE)),
                (keys::IMAGE_URL, Value::from(image_url.as_str())),
            ])
        }),
    }
}

/// One IR attachment to a Responses `input_file` part, or `None` when it has no Responses form.
fn input_file_part(
    kind: crate::codec::ir::IrMediaKind,
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
    origin: Option<&crate::codec::ir::IrBlockOrigin>,
) -> Option<Value> {
    if kind != crate::codec::ir::IrMediaKind::Document && !origin::is_input_file(origin) {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::block(kind.as_str()),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [media_kind = kind.as_str(),],
            "dropping attachment on Responses egress: the input surface has an `input_file` part \
             and no audio or video part; the block is NOT emitted"
        );
        return None;
    }
    let mut part = Map::new();
    part.insert(keys::TYPE.to_owned(), Value::from(INPUT_FILE));
    match source {
        crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
            let file_data = format!("data:{media_type};base64,{data}");
            part.insert(keys::FILE_DATA.to_owned(), Value::from(file_data.as_str()));
        }
        crate::codec::ir::IrImageSource::Url(url)
        | crate::codec::ir::IrImageSource::UrlWithMime { url, .. } => {
            part.insert(FILE_URL.to_owned(), Value::from(url.as_str()));
        }

        crate::codec::ir::IrImageSource::Vendor { .. }
            if super::super::url_citation_wire::files_api_id(source).is_some() =>
        {
            let id = super::super::url_citation_wire::files_api_id(source)?;
            part.insert(keys::FILE_ID.to_owned(), Value::from(id));
        }

        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            let id = value.tree().get(keys::FILE_ID).and_then(|i| i.as_str())?;
            part.insert(keys::FILE_ID.to_owned(), Value::from(id));
        }
        crate::codec::ir::IrImageSource::Vendor { vendor, .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::DOCUMENT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [vendor = %vendor, ],
                "dropping document attachment on Responses egress: the source is a foreign vendor \
                 file handle this backend cannot resolve; the block is NOT emitted");
            return None;
        }
    }
    if let Some(n) = name {
        part.insert(keys::FILENAME.to_owned(), Value::from(n));
    }
    Some(Value::from(part))
}

fn function_call_output_item(
    tool_use_id: &str,
    content: &[crate::codec::ir::IrBlock],
    is_error: bool,
    origin: Option<&crate::codec::ir::IrBlockOrigin>,
) -> Value {
    // Gemini derives the IR flag from the error object, which still rides in the output text.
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
    object(&mut [
        (keys::TYPE, Value::from(FUNCTION_CALL_OUTPUT)),
        (CALL_ID, Value::from(tool_use_id)),
        (keys::OUTPUT, function_call_output_value(content, children)),
    ])
}

/// A `ToolResult`'s content as the `function_call_output.output` value (RSP-10): a string, or an
/// array of `input_text` / `input_image` / `input_file` parts.
fn function_call_output_value(
    content: &[crate::codec::ir::IrBlock],
    origins: &[crate::codec::ir::IrBlockOrigin],
) -> Value {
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
        return Value::from(joined.as_str());
    }
    let mut parts: Vec<Value> = Vec::new();
    for (block_index, block) in content.iter().enumerate() {
        let _block_origin = crate::codec::drops::child_scope(block_index);

        match block {
            crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                parts.extend(input_image_part(source, *detail))
            }
            crate::codec::ir::IrBlock::Media {
                kind, source, name, ..
            } => parts.extend(input_file_part(
                *kind,
                source,
                name.as_deref(),
                origins.get(block_index),
            )),
            other => {
                if let Some(text) = text_of(other) {
                    parts.push(object(&mut [
                        (keys::TYPE, Value::from(CONTENT_TYPE_INPUT_TEXT)),
                        (keys::TEXT, Value::from(text.as_str())),
                    ]));
                }
            }
        }
    }
    if parts.is_empty() {
        return Value::from("");
    }
    Value::from(parts)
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

/// A `function_call` item, with an item ID and status on output. Arguments are written through
/// [`crate::codec::dialect::write_tool_arguments`] and read back as a tree for this writer, which
/// still builds one. At F4 the writer opens the item in its own `Obj` and this goes.
fn function_call_item(
    output: Option<(&str, &str)>,
    call_id: &str,
    name: &str,
    input: &crate::codec::json::RawJson,
) -> Value {
    let mut bytes = Vec::new();
    let mut obj = crate::codec::wire::Obj::open(&mut bytes);
    crate::codec::dialect::write_tool_arguments(&mut obj, keys::ARGUMENTS, input);
    obj.str(CALL_ID, call_id);
    if let Some((item_id, _)) = output {
        obj.str(keys::ID, item_id);
    }
    obj.str(keys::NAME, name);
    // Members go in key order: `status` sorts after `name` and before `type`.
    if let Some((_, status)) = output {
        obj.str(keys::STATUS, status);
    }
    obj.str(keys::TYPE, ITEM_TYPE_FUNCTION_CALL);
    obj.close();
    crate::codec::json::parse::<Value>(&bytes).unwrap_or_else(|_| {
        // TODO(cold): the writer's own text always reads back; an unreadable one is the empty object.
        Value::Object(Map::new())
    })
}

/// Put `value` under `key`, merging into an object already there (the carry table writes paths such as
/// `text.verbosity` beside the `text.format` this writer made).
fn merge_member(out: &mut Map, key: &str, value: Value) {
    match (out.get_mut(key), value.as_object()) {
        (Some(existing), Some(incoming)) if existing.is_object() => {
            for (member, inner) in incoming.iter() {
                if let Some(slot) = existing.as_object_mut() {
                    merge_member(slot, member, inner.clone());
                }
            }
        }
        _ => {
            out.insert(key.to_owned(), value);
        }
    }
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
