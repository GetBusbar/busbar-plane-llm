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
        self.event_tree(host, ev)
            .map(|(event, tree)| (event, legacy::from_contract(&tree).unwrap_or_default()))
    }

    #[cfg(test)]
    fn write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Vec<(String, serde_json::Value)> {
        self.events_tree(host, ev)
            .into_iter()
            .map(|(event, tree)| (event, legacy::from_contract(&tree).unwrap_or_default()))
            .collect()
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        let tree = self
            .response_tree(host, resp)
            .unwrap_or_else(|_| self.failure_tree(host));
        legacy::from_contract(&tree).unwrap_or_default()
    }

    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        self.try_events_tree(host, ev).map(|frames| {
            frames
                .into_iter()
                .map(|(event, tree)| (event, legacy::from_contract(&tree).unwrap_or_default()))
                .collect()
        })
    }

    #[cfg(test)]
    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        self.response_tree(host, resp)
            .map(|tree| legacy::from_contract(&tree).unwrap_or_default())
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
        self.response_tree(host, resp)
            .map(crate::codec::json::to_contract)
    }

    /// NATIVE Cohere v2 error envelope. The Cohere v2 chat API conveys the error *category* via the
    /// HTTP status (400/401/404/429/5xx) and carries only a human-readable `{"message": <detail>}`
    /// body — it has no typed `error.type`/`code` field the way OpenAI/Anthropic do.
    #[cfg(test)]
    fn write_error(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _status: u16,
        _kind: &str,
        message: &str,
    ) -> serde_json::Value {
        legacy::from_contract(&object(&mut [(keys::MESSAGE, Value::from(message))]))
            .unwrap_or_default()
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
        let tree = self.response_tree(host, resp).map_err(WriteRefusal::Ir)?;
        let tree = crate::codec::json::to_contract(tree).ok_or(WriteRefusal::Unencodable)?;
        write_document(out, &tree)
    }

    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError> {
        for (event, tree) in self.try_events_tree(host, ev)? {
            out.push(&event, |buf| crate::codec::json::write_into(buf, &tree));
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
        crate::codec::json::write_into(out, &object(&mut [(keys::MESSAGE, Value::from(message))]));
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
                                image_url.insert(keys::URL, Value::from(url.as_str()));

                                if let Some(d) = detail {
                                    image_url.insert(keys::DETAIL, Value::from(d.as_str()));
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
                    .then(Value::new_array)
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
                        tool_result_obj.insert(keys::ROLE, Value::from(keys::TOOL));
                        tool_result_obj
                            .insert(keys::TOOL_CALL_ID, Value::from(tool_use_id.as_str()));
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
                        tool_result_obj.insert(keys::CONTENT, content_value);
                        messages_arr.push(Value::from(tool_result_obj));
                        emitted_tool_result = true;
                    }
                }
                if carrier_is_user {
                    if let Some(user_content) = content_val {
                        let mut user_obj = Map::new();
                        user_obj.insert(keys::ROLE, Value::from(keys::USER));
                        user_obj.insert(keys::CONTENT, user_content);
                        messages_arr.push(Value::from(user_obj));
                    }
                } else if !emitted_tool_result && !text_blocks.is_empty() {
                    let mut tool_obj = Map::new();
                    tool_obj.insert(keys::ROLE, Value::from(keys::TOOL));
                    tool_obj.insert(
                        keys::CONTENT,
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
            msg_obj.insert(keys::ROLE, Value::from(role_str));
            if let Some(content_val) = content_val {
                msg_obj.insert(keys::CONTENT, content_val);
            }

            if !tool_plan.is_empty() {
                msg_obj.insert(TOOL_PLAN, Value::from(tool_plan.as_str()));
            }

            let msg_citations = write_cohere_citations(&msg.content);
            if !msg_citations.is_empty() {
                msg_obj.insert(keys::CITATIONS, Value::from(msg_citations));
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
                    msg_obj.insert(keys::TOOL_CALLS, Value::from(tool_calls_arr));
                }
            }

            messages_arr.push(Value::from(msg_obj));
        }

        out.insert(keys::MESSAGES, Value::from(messages_arr));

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
                out.insert(STRICT_TOOLS, Value::from(*first));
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
                func_obj.insert(keys::NAME, Value::from(tool.name.as_str()));
                if let Some(desc) = &tool.description {
                    func_obj.insert(keys::DESCRIPTION, Value::from(desc.as_str()));
                }
                let params = if !tool.input_schema.is_null() {
                    tool.input_schema.to_tree()
                } else {
                    Value::new_object()
                };
                func_obj.insert(keys::PARAMETERS, params);
                let mut tool_obj = Map::new();
                tool_obj.insert(keys::TYPE, Value::from(keys::FUNCTION));
                tool_obj.insert(keys::FUNCTION, Value::from(func_obj));
                tools_arr.push(Value::from(tool_obj));
            }
            out.insert(keys::TOOLS, Value::from(tools_arr));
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
                    out.insert(keys::TOOL_CHOICE, Value::from(s));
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
            out.insert(keys::MAX_TOKENS, Value::from(u64::from(max_tokens)));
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
                out.insert(key, value);
            }
        }

        if let Some(logprobs) = req.logprobs {
            out.insert(keys::LOGPROBS, Value::from(logprobs));
        }

        if let Some(response_format) = &req.response_format {
            out.insert(
                keys::RESPONSE_FORMAT,
                write_cohere_response_format(response_format),
            );
        }

        if req.stream {
            out.insert(keys::STREAM, Value::from(true));
        }

        if let Some(ask) = req.reasoning {
            out.insert(
                keys::THINKING,
                write_cohere_reasoning(
                    ask,
                    req.reasoning_budgets
                        .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS),
                ),
            );
        }
        for (key, value) in &req.extra {
            out.insert(key, legacy::to_contract(value).unwrap_or_default());
        }

        if !documents.is_empty() {
            match out.get_mut(&keys::DOCUMENTS).and_then(|d| d.as_array_mut()) {
                Some(existing) => documents
                    .into_iter()
                    .for_each(|document| existing.push(document)),
                None => {
                    out.insert(keys::DOCUMENTS, Value::from(documents));
                }
            }
        }

        Value::from(out)
    }

    /// One stream event written as the plane's tree (event name, data).
    fn event_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, Value)> {
        match ev {
            IrStreamEvent::MessageStart { role, id, .. } => {
                self.begin_stream();
                let cohere_role = match role {
                    crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                    crate::codec::ir::IrRole::System
                    | crate::codec::ir::IrRole::User
                    | crate::codec::ir::IrRole::Tool => return None,
                };

                let id = match self.carried_stream_id(|| {
                    id.clone()
                        .filter(|id| !id.is_empty())
                        .map(Ok)
                        .unwrap_or_else(|| synthesize_cohere_id(host))
                }) {
                    Ok(id) => id,
                    Err(_) => return Some((String::new(), self.failure_tree(host))),
                };
                Some((
                    "".to_string(),
                    object(&mut [
                        (keys::ID, Value::from(id.as_str())),
                        (keys::TYPE, Value::from(ET_MESSAGE_START)),
                        (
                            keys::DELTA,
                            object(&mut [(
                                keys::MESSAGE,
                                object(&mut [(keys::ROLE, Value::from(cohere_role))]),
                            )]),
                        ),
                    ]),
                ))
            }

            IrStreamEvent::BlockStart {
                index,
                block,
                refusal: _,
            } => match block {
                crate::codec::ir::IrBlockMeta::Text => {
                    let index = self.mark_text_open(*index);
                    Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CONTENT_START)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::CONTENT,
                                        object(&mut [
                                            (keys::TYPE, Value::from(keys::TEXT)),
                                            (keys::TEXT, Value::from("")),
                                        ]),
                                    )]),
                                )]),
                            ),
                        ]),
                    ))
                }

                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    let index = self.mark_tool_open(*index);
                    Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_TOOL_CALL_START)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::TOOL_CALLS,
                                        object(&mut [
                                            (keys::ID, Value::from(id.as_str())),
                                            (keys::TYPE, Value::from(keys::FUNCTION)),
                                            (
                                                keys::FUNCTION,
                                                object(&mut [
                                                    (keys::NAME, Value::from(name.as_str())),
                                                    (keys::ARGUMENTS, Value::from("")),
                                                ]),
                                            ),
                                        ]),
                                    )]),
                                )]),
                            ),
                        ]),
                    ))
                }

                crate::codec::ir::IrBlockMeta::Thinking { .. } => {
                    let index = self.mark_text_open(*index);
                    Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CONTENT_START)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::CONTENT,
                                        object(&mut [
                                            (keys::TYPE, Value::from(keys::THINKING)),
                                            (keys::THINKING, Value::from("")),
                                        ]),
                                    )]),
                                )]),
                            ),
                        ]),
                    ))
                }

                crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => None,
            },

            IrStreamEvent::BlockDelta { index, delta } => {
                let ir_index = *index;
                if let crate::codec::ir::IrDelta::TextDelta(text) = delta {
                    self.record_citation_text(ir_index, text);
                }
                let index = self.wire_index(ir_index);
                match delta {
                    crate::codec::ir::IrDelta::TextDelta(text) => Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CONTENT_DELTA)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::CONTENT,
                                        object(&mut [(keys::TEXT, Value::from(text.as_str()))]),
                                    )]),
                                )]),
                            ),
                        ]),
                    )),

                    crate::codec::ir::IrDelta::InputJsonDelta(args) => Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_TOOL_CALL_DELTA)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::TOOL_CALLS,
                                        object(&mut [(
                                            keys::FUNCTION,
                                            object(&mut [(
                                                keys::ARGUMENTS,
                                                Value::from(args.as_str()),
                                            )]),
                                        )]),
                                    )]),
                                )]),
                            ),
                        ]),
                    )),

                    crate::codec::ir::IrDelta::ThinkingDelta(text) => Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CONTENT_DELTA)),
                            (keys::INDEX, Value::from(index as u64)),
                            (
                                keys::DELTA,
                                object(&mut [(
                                    keys::MESSAGE,
                                    object(&mut [(
                                        keys::CONTENT,
                                        object(&mut [(keys::THINKING, Value::from(text.as_str()))]),
                                    )]),
                                )]),
                            ),
                        ]),
                    )),

                    crate::codec::ir::IrDelta::SignatureDelta(_)
                    | crate::codec::ir::IrDelta::RedactedReasoningDelta(_) => None,
                    crate::codec::ir::IrDelta::MediaDelta(block) => {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::block(block.kind_name()),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping generated media on Cohere streaming egress: no native media delta"
                        );
                        None
                    }

                    crate::codec::ir::IrDelta::CitationsDelta(cits) if !cits.is_empty() => {
                        let c = cits.iter().find(|c| !c.is_cohere_source_projection())?;
                        let span = self.citation_span(ir_index, c);
                        let Some(citation) = write_cohere_citation(c, span) else {
                            return self.event_tree(
                                host,
                                &IrStreamEvent::Error(response_projection_error()),
                            );
                        };
                        let Some(index) = self.next_citation_index() else {
                            return self.event_tree(
                                host,
                                &IrStreamEvent::Error(response_projection_error()),
                            );
                        };
                        Some((
                            "".to_string(),
                            object(&mut [
                                (keys::TYPE, Value::from(ET_CITATION_START)),
                                (keys::INDEX, Value::from(index as u64)),
                                (
                                    keys::DELTA,
                                    object(&mut [(
                                        keys::MESSAGE,
                                        object(&mut [(keys::CITATIONS, citation)]),
                                    )]),
                                ),
                            ]),
                        ))
                    }
                    crate::codec::ir::IrDelta::CitationsDelta(_) => None,

                    crate::codec::ir::IrDelta::LogprobsDelta(_) => None,
                }
            }

            IrStreamEvent::BlockStop { index } => {
                let wire_index = self.wire_index(*index);

                if self.take_tool_open(*index) {
                    Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_TOOL_CALL_END)),
                            (keys::INDEX, Value::from(wire_index as u64)),
                        ]),
                    ))
                } else if self.take_text_open(*index) {
                    Some((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CONTENT_END)),
                            (keys::INDEX, Value::from(wire_index as u64)),
                        ]),
                    ))
                } else {
                    None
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

                let mut usage_obj = Map::new();
                usage_obj.insert(
                    keys::TOKENS,
                    object(&mut [
                        (
                            keys::INPUT_TOKENS,
                            wire_total(
                                usage,
                                &["input", "cache_read", "cache_write"],
                                cohere_prompt_tokens(usage),
                            ),
                        ),
                        (
                            keys::OUTPUT_TOKENS,
                            wire_count(usage, "output", usage.output_tokens),
                        ),
                    ]),
                );

                if let Some(cached) = usage.cache_read_input_tokens.filter(|n| *n > 0) {
                    usage_obj.insert(keys::CACHED_TOKENS, Value::from(cached));
                }

                let mut billed_units = Map::new();
                if let Some(v) = usage.detail.billed_input_tokens {
                    billed_units.insert(keys::INPUT_TOKENS, Value::from(v));
                }
                if let Some(v) = usage.detail.billed_output_tokens {
                    billed_units.insert(keys::OUTPUT_TOKENS, Value::from(v));
                }
                if let Some(su) = usage.detail.search_units {
                    billed_units.insert(keys::SEARCH_UNITS, Value::from(su));
                }
                if let Some(v) = usage.detail.billed_classifications {
                    billed_units.insert(CLASSIFICATIONS, Value::from(v));
                }
                if let Some(exact) = &usage.detail.exact_counts {
                    for class in ["search_units", "classifications"] {
                        if let Some(n) = exact.get(class) {
                            billed_units.insert(class, json!(n));
                        }
                    }
                }
                if !billed_units.is_empty() {
                    usage_obj.insert(keys::BILLED_UNITS, Value::from(billed_units));
                }
                Some((
                    "".to_string(),
                    object(&mut [
                        (keys::TYPE, Value::from(ET_MESSAGE_END)),
                        (
                            keys::DELTA,
                            object(&mut [
                                (keys::FINISH_REASON, Value::from(cohere_finish_reason)),
                                (keys::USAGE, Value::from(usage_obj)),
                            ]),
                        ),
                    ]),
                ))
            }

            IrStreamEvent::MessageStop => {
                self.finish_stream();
                None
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
                Some((
                    "".to_string(),
                    object(&mut [
                        (keys::TYPE, Value::from(ET_MESSAGE_END)),
                        (
                            keys::DELTA,
                            object(&mut [
                                (keys::FINISH_REASON, Value::from(finish_reason)),
                                (
                                    keys::USAGE,
                                    object(&mut [(
                                        keys::TOKENS,
                                        object(&mut [
                                            (keys::INPUT_TOKENS, Value::from(0_u64)),
                                            (keys::OUTPUT_TOKENS, Value::from(0_u64)),
                                        ]),
                                    )]),
                                ),
                            ]),
                        ),
                    ]),
                ))
            }
        }
    }

    /// One stream event to its frames, as the plane's trees.
    fn events_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Vec<(String, Value)> {
        if let IrStreamEvent::BlockDelta {
            index,
            delta: crate::codec::ir::IrDelta::CitationsDelta(cits),
        } = ev
        {
            if cits
                .iter()
                .any(|citation| !self.stream_citation_representable(*index, citation))
            {
                return self
                    .event_tree(host, &IrStreamEvent::Error(response_projection_error()))
                    .into_iter()
                    .collect();
            }
            let mut frames = Vec::with_capacity(cits.len() * 2);

            for c in cits.iter().filter(|c| !c.is_cohere_source_projection()) {
                let one = IrStreamEvent::BlockDelta {
                    index: *index,
                    delta: crate::codec::ir::IrDelta::CitationsDelta(vec![c.clone()]),
                };
                if let Some(start) = self.event_tree(host, &one) {
                    if start.1[keys::TYPE] != ET_CITATION_START {
                        frames.push(start);
                        break;
                    }
                    let citation_index = start.1[keys::INDEX].clone();
                    frames.push(start);
                    frames.push((
                        "".to_string(),
                        object(&mut [
                            (keys::TYPE, Value::from(ET_CITATION_END)),
                            (keys::INDEX, citation_index),
                        ]),
                    ));
                }
            }
            return frames;
        }
        self.event_tree(host, ev).into_iter().collect()
    }

    /// As `events_tree`, refusing what the dialect cannot project.
    fn try_events_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, Value)>, IrError> {
        match ev {
            IrStreamEvent::BlockStart {
                block: crate::codec::ir::IrBlockMeta::ToolUse { id, name },
                ..
            } if id.is_empty() || name.is_empty() => return Err(response_projection_error()),
            IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
            } if citations
                .iter()
                .any(|citation| !self.stream_citation_representable(*index, citation)) =>
            {
                return Err(response_projection_error());
            }
            _ => {}
        }

        if let IrStreamEvent::MessageStart {
            role: crate::codec::ir::IrRole::Assistant,
            id,
            ..
        } = ev
        {
            self.begin_stream();
            self.carried_stream_id(|| {
                id.clone()
                    .filter(|id| !id.is_empty())
                    .map(Ok)
                    .unwrap_or_else(|| synthesize_cohere_id(host))
            })?;
        }
        Ok(self.events_tree(host, ev))
    }

    fn response_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Value, IrError> {
        let mut out = Map::new();
        let mut content_arr: Vec<Value> = Vec::new();
        let mut tool_calls_arr: Vec<Value> = Vec::new();

        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

            match block {
                crate::codec::ir::IrBlock::ToolUse {
                    id, name, input, ..
                } => {
                    let bad_arguments = input.canon().raw().str().is_some_and(|arguments| {
                        crate::codec::json::RawJson::capture_embedded(
                            arguments,
                            &mut crate::codec::wire::Scratch::default(),
                        )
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
        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

            match block {
                crate::codec::ir::IrBlock::Text { text, .. } => {
                    content_arr.push(object(&mut [
                        (keys::TYPE, Value::from(keys::TEXT)),
                        (keys::TEXT, Value::from(text.as_str())),
                    ]));
                }
                crate::codec::ir::IrBlock::ToolUse {
                    id, name, input, ..
                } => {
                    tool_calls_arr.push(object(&mut [
                        (keys::ID, Value::from(id.as_str())),
                        (keys::TYPE, Value::from(keys::FUNCTION)),
                        (
                            keys::FUNCTION,
                            crate::codec::dialect::function_call_value(name, input),
                        ),
                    ]));
                }

                crate::codec::ir::IrBlock::Thinking {
                    text,
                    redacted: false,
                    ..
                } => {
                    if !text.is_empty() {
                        content_arr.push(object(&mut [
                            (keys::TYPE, Value::from(keys::THINKING)),
                            (keys::THINKING, Value::from(text.as_str())),
                        ]));
                    }
                }
                crate::codec::ir::IrBlock::Thinking { .. } => {}
                crate::codec::ir::IrBlock::Image { .. }
                | crate::codec::ir::IrBlock::Media { .. }
                | crate::codec::ir::IrBlock::ToolResult { .. }
                | crate::codec::ir::IrBlock::Json(_)
                | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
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

        let mut tokens_map = Map::new();

        tokens_map.insert(
            keys::INPUT_TOKENS,
            wire_total(
                &resp.usage,
                &["input", "cache_read", "cache_write"],
                cohere_prompt_tokens(&resp.usage),
            ),
        );
        tokens_map.insert(
            keys::OUTPUT_TOKENS,
            wire_count(&resp.usage, "output", resp.usage.output_tokens),
        );

        let id = resp
            .id
            .clone()
            .filter(|id| !id.is_empty())
            .map(Ok)
            .unwrap_or_else(|| synthesize_cohere_id(host))?;
        out.insert(keys::ID, Value::from(id.as_str()));

        if let Some(ref model) = resp.model {
            out.insert(keys::MODEL, Value::from(model.as_str()));
        }
        out.insert(keys::FINISH_REASON, Value::from(cohere_finish_reason));

        let mut message_obj = Map::new();
        message_obj.insert(keys::ROLE, Value::from(keys::ASSISTANT));
        message_obj.insert(keys::CONTENT, Value::from(content_arr));

        let citations_arr = write_cohere_citations(&resp.content);
        if !citations_arr.is_empty() {
            message_obj.insert(keys::CITATIONS, Value::from(citations_arr));
        }
        if !tool_calls_arr.is_empty() {
            message_obj.insert(keys::TOOL_CALLS, Value::from(tool_calls_arr));
        }
        out.insert(keys::MESSAGE, Value::from(message_obj));

        let mut usage_map = Map::new();
        usage_map.insert(keys::TOKENS, Value::from(tokens_map));

        if let Some(cached) = resp.usage.cache_read_input_tokens.filter(|n| *n > 0) {
            usage_map.insert(keys::CACHED_TOKENS, Value::from(cached));
        }

        let mut billed_units = Map::new();
        if let Some(v) = resp.usage.detail.billed_input_tokens {
            billed_units.insert(keys::INPUT_TOKENS, Value::from(v));
        }
        if let Some(v) = resp.usage.detail.billed_output_tokens {
            billed_units.insert(keys::OUTPUT_TOKENS, Value::from(v));
        }
        if let Some(su) = resp.usage.detail.search_units {
            billed_units.insert(keys::SEARCH_UNITS, Value::from(su));
        }
        if let Some(v) = resp.usage.detail.billed_classifications {
            billed_units.insert(CLASSIFICATIONS, Value::from(v));
        }
        if let Some(exact) = &resp.usage.detail.exact_counts {
            for class in ["search_units", "classifications"] {
                if let Some(n) = exact.get(class) {
                    billed_units.insert(class, json!(n));
                }
            }
        }
        if !billed_units.is_empty() {
            usage_map.insert(keys::BILLED_UNITS, Value::from(billed_units));
        }
        out.insert(keys::USAGE, Value::from(usage_map));

        Ok(Value::from(out))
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
            obj.remove(&key);
        }
    }
    if lane.shape.names_model {
        obj.remove(&keys::MODEL);
        obj.insert(keys::MODEL, lane.model);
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
