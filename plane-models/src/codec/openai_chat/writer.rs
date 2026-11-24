// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use super::*;

/// The `created` stamped when the answer carries none: the host's wall clock via the
/// [`CodecHost`](crate::codec::cells::CodecHost) (the plane reads no clock of its own), or `0`
/// (what an unstamped Responses answer carries) when the host holds none.
fn host_now(host: &dyn crate::codec::cells::CodecHost) -> u64 {
    host.wall_clock_now().unwrap_or(0)
}

/// Cache writes are included in the prompt total, so retain their disjoint attribution.
fn insert_cache_write_details(
    details: &mut serde_json::Map<String, serde_json::Value>,
    usage: &crate::codec::ir::IrUsage,
) {
    use crate::codec::ir::open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS};
    let exact = usage.detail.exact_counts.as_ref();
    let partition = exact.is_some_and(|counts| {
        counts.contains_key(CACHE_WRITE_30M_CLASS) && counts.contains_key(CACHE_WRITE_12H_CLASS)
    });
    if usage.cache_creation_input_tokens.is_some()
        || exact.is_some_and(|counts| counts.contains_key("cache_write"))
        || partition
    {
        details.insert(
            keys::CACHE_WRITE_TOKENS.to_string(),
            usage.wire_count(
                "cache_write",
                usage.cache_creation_input_tokens.unwrap_or(0),
            ),
        );
    }
    if partition {
        details.insert(
            "cache_write_tokens_details".to_string(),
            serde_json::json!({
                "ttl_30m_tokens": usage.wire_count(CACHE_WRITE_30M_CLASS, 0),
                "ttl_12h_tokens": usage.wire_count(CACHE_WRITE_12H_CLASS, 0),
            }),
        );
    }
}

/// One function tool as a Chat `tools[]` entry, `{"function":{"description"?, "name",
/// "parameters", "strict"?}, "type":"function"}`; a tool with no schema takes `{}`.
fn write_function_tool(tools: &mut crate::codec::wire::Arr<'_>, tool: &crate::codec::ir::IrTool) {
    let mut entry = tools.obj();
    if let Some(mut function) = entry.obj(keys::FUNCTION) {
        if let Some(description) = &tool.description {
            function.str(keys::DESCRIPTION, description);
        }
        function.str(keys::NAME, &tool.name);
        if tool.input_schema.is_null() {
            function.canon(
                keys::PARAMETERS,
                crate::codec::json::RawJson::empty_object().canon(),
            );
        } else {
            crate::codec::json::legacy::put(function.key(keys::PARAMETERS), &tool.input_schema);
        }
        if let Some(strict) = tool.strict {
            function.bool(keys::STRICT, strict);
        }
        function.close();
    }
    entry.str(keys::TYPE, TOOL_TYPE_FUNCTION);
    entry.close();
}

/// `n` in decimal, written into `buf` without allocating (a `usize` has at most 20 digits).
fn decimal_key(mut n: usize, buf: &mut [u8; 20]) -> &str {
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    std::str::from_utf8(&buf[start..]).unwrap_or_default()
}

/// One streamed `chat.completion.chunk` frame carrying `delta` on its single choice, unfinished.
fn delta_chunk(delta: &serde_json::Value) -> Option<(String, serde_json::Value)> {
    Some((
        String::new(),
        serde_json::json!({
            (keys::OBJECT): OBJ_CHUNK,
            (CHOICES): [{
                (keys::INDEX): 0,
                (keys::DELTA): delta,
                (keys::FINISH_REASON): null
            }]
        }),
    ))
}

impl ProtocolWriter for OpenAiWriter {
    fn stream_text_delta_key(&self, index: usize) -> Option<&'static str> {
        Some(if self.is_refusal_block(index) {
            keys::REFUSAL
        } else {
            keys::CONTENT
        })
    }

    fn observe_framed_text_delta(&self, index: usize, text: &str) {
        self.record_text_delta(index, text);
    }

    fn upstream_path(&self) -> &str {
        PATH_UPSTREAM
    }

    /// A hosted tool Chat has no built-in for (code execution, web fetch) is dropped by the writer;
    /// the seam records each as a dropped control.
    fn dropped_egress_controls(&self, req: &crate::codec::ir::IrRequest) -> Vec<&'static str> {
        crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
            .map(crate::codec::carry::Slot::name)
            .chain(super::slots::dropped_hosted_kinds(req))
            .collect()
    }

    fn write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &LaneCaps,
    ) -> serde_json::Value {
        self.try_write_request_for_lane(host, req, model, caps)
            .unwrap_or_default()
    }

    /// The request record, written once in key order. `Err`: it nests past the plane's bound, so
    /// it cannot be carried (the exchange refuses it as unrepresentable).
    fn try_write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        crate::codec::carry::warn_drops(super::map::REQUEST, super::map::CONTROLS, None, req);
        let mut scratch = crate::codec::wire::Scratch::default();
        // The messages, written once in order, each drop reported where it is met. A message is
        // staged first: the tool results it carries are listed before it, and it is left out when
        // they are all it carries.
        let mut messages: Vec<u8> = Vec::new();
        let mut staged: Vec<u8> = Vec::new();
        let mut content: Vec<u8> = Vec::new();
        let mut list = crate::codec::wire::Arr::open(&mut messages);

        let system_role = req
            .system_role
            .map_or(keys::SYSTEM, crate::codec::ir::IrSystemRole::as_str);
        for (block_index, block) in req.system.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(req.block_origins.system.get(block_index));

            let text: &str = match block {
                crate::codec::ir::IrBlock::Text { text, .. } => text,
                crate::codec::ir::IrBlock::Thinking { text, .. } => text,
                crate::codec::ir::IrBlock::ToolUse { .. }
                | crate::codec::ir::IrBlock::ToolResult { .. }
                | crate::codec::ir::IrBlock::Image { .. }
                | crate::codec::ir::IrBlock::Media { .. }
                | crate::codec::ir::IrBlock::Json(_)
                | crate::codec::ir::IrBlock::HostedToolRecord { .. } => "",
            };
            let mut system = list.obj();
            system.str(keys::CONTENT, text);
            system.str(keys::ROLE, system_role);
            system.close();
        }

        let message_names = req
            .extra
            .get(MESSAGE_NAMES_SENTINEL)
            .and_then(|v| v.as_object());

        let message_extras = req
            .extra
            .get(MESSAGE_EXTRAS_SENTINEL)
            .and_then(|v| v.as_object());

        for (msg_idx, msg) in req.messages.iter().enumerate() {
            let _message_origins = req
                .block_origins
                .messages
                .get(msg_idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);

            let role_str = match msg.role {
                crate::codec::ir::IrRole::User => keys::USER,
                crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                crate::codec::ir::IrRole::Tool => keys::TOOL,
                crate::codec::ir::IrRole::System => keys::SYSTEM,
            };

            // The per-message sentinel maps are keyed by the decimal message index.
            let mut msg_key_buf = [0u8; 20];
            let msg_key = decimal_key(msg_idx, &mut msg_key_buf);

            // A message with no blocks carries `""`; one with blocks the parts written from them.
            let content_is_text = msg.content.is_empty();
            let mut content_items = false;
            content.clear();
            if !content_is_text {
                let mut parts = crate::codec::wire::Arr::open(&mut content);
                for (block_index, block) in msg.content.iter().enumerate() {
                    let _block_origin =
                        crate::codec::drops::block_scope(_message_origins.get(block_index));

                    match block {
                        crate::codec::ir::IrBlock::Text {
                            text,
                            refusal: true,
                            ..
                        } if msg.role == crate::codec::ir::IrRole::Assistant => {
                            let mut part = parts.obj();
                            part.str(keys::REFUSAL, text);
                            part.str(keys::TYPE, keys::REFUSAL);
                            part.close();
                        }
                        crate::codec::ir::IrBlock::Text { text, .. } => {
                            let mut part = parts.obj();
                            part.str(keys::TEXT, text);
                            part.str(keys::TYPE, keys::TEXT);
                            part.close();
                        }
                        crate::codec::ir::IrBlock::Image { source, detail, .. } => {
                            match super::super::ir_encode::image_url_from_ir(source) {
                                Some(url) => {
                                    let mut part = parts.obj();
                                    if let Some(mut image_url) = part.obj(keys::IMAGE_URL) {
                                        if let Some(d) = detail {
                                            image_url.str(keys::DETAIL, d.as_str());
                                        }
                                        image_url.str(keys::URL, &url);
                                        image_url.close();
                                    }
                                    part.str(keys::TYPE, keys::IMAGE_URL);
                                    part.close();
                                }
                                None => crate::codec::drops::writer_drop!(
                                    crate::codec::drops::IMAGE,
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [],
                                    "dropping unresolvable vendor-scoped image reference on OpenAI \
                                     egress: a Responses input_image.file_id or a Bedrock s3Location \
                                     has no cross-vendor analog; the block is NOT emitted"
                                ),
                            }
                        }
                        crate::codec::ir::IrBlock::Media {
                            kind, source, name, ..
                        } => {
                            if let Some(part) =
                                super::media_part_from_ir(*kind, source, name.as_deref())
                            {
                                crate::codec::json::legacy::write_into(parts.item(), &part);
                            }
                        }
                        crate::codec::ir::IrBlock::ToolUse { .. } => {}
                        crate::codec::ir::IrBlock::ToolResult { .. } => {}
                        crate::codec::ir::IrBlock::Thinking { .. } => {}
                        crate::codec::ir::IrBlock::Json(_)
                        | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
                    }
                }
                content_items = !parts.is_empty();
                parts.close();
            }
            let content_null = !content_is_text && !content_items;

            // The caller's other members of this message: written at their place, never over a
            // member written here, the legacy function-role marker never.
            let extras = message_extras
                .and_then(|m| m.get(msg_key))
                .filter(|v| v.is_object());
            let extras_has = |key: &str| extras.and_then(|e| e.get(key)).is_some();
            let has_function_call = extras_has(keys::FUNCTION_CALL);
            let writer_calls = !has_function_call
                && msg
                    .content
                    .iter()
                    .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }));
            let has_tool_calls = writer_calls || extras_has(keys::TOOL_CALLS);
            let has_tool_result = msg
                .content
                .iter()
                .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolResult { .. }));
            // A message without tool results never goes out with `null` content and nothing else.
            let content_blank =
                content_null && !has_tool_result && !has_tool_calls && !has_function_call;

            let extras_text = extras.map(|e| crate::codec::json::legacy::raw(e, &mut scratch));
            let rest = extras_text.as_ref().map_or(
                crate::codec::wire::Canon::from_canonical(&b"{}"[..]),
                crate::codec::json::RawJson::canon,
            );
            staged.clear();
            let mut message = crate::codec::wire::Obj::open_over(
                &mut staged,
                rest,
                &[LEGACY_FUNCTION_ROLE_KEY],
                crate::codec::wire::Clash::FixedWins,
            );
            if content_items {
                if let Some(out) = message.key(keys::CONTENT) {
                    out.extend_from_slice(&content);
                }
            } else if content_null && !content_blank {
                message.null(keys::CONTENT);
            } else {
                message.str(keys::CONTENT, "");
            }
            if let Some(name) = message_names
                .and_then(|m| m.get(msg_key))
                .and_then(|v| v.as_str())
            {
                message.str(keys::NAME, name);
            }
            message.str(keys::ROLE, role_str);
            if writer_calls {
                if let Some(mut calls) = message.arr(keys::TOOL_CALLS) {
                    for (block_index, block) in msg.content.iter().enumerate() {
                        let _block_origin =
                            crate::codec::drops::block_scope(_message_origins.get(block_index));

                        if let crate::codec::ir::IrBlock::ToolUse {
                            id, name, input, ..
                        } = block
                        {
                            let mut call = calls.obj();
                            if let Some(mut function) = call.obj(keys::FUNCTION) {
                                crate::codec::dialect::write_tool_arguments(
                                    &mut function,
                                    keys::ARGUMENTS,
                                    input,
                                );
                                function.str(keys::NAME, name);
                                function.close();
                            }
                            call.str(keys::ID, id);
                            call.str(keys::TYPE, TOOL_TYPE_FUNCTION);
                            call.close();
                        }
                    }
                    calls.close();
                }
            }
            message.close();

            let mut emitted_tool_result = false;
            if has_tool_result {
                for (block_index, block) in msg.content.iter().enumerate() {
                    let _block_origin =
                        crate::codec::drops::block_scope(_message_origins.get(block_index));

                    if let crate::codec::ir::IrBlock::ToolResult {
                        tool_use_id,
                        content: result,
                        ..
                    } = block
                    {
                        let mut text = String::new();
                        for (index, b) in result.iter().enumerate() {
                            let _origin = crate::codec::drops::child_scope(index);
                            match b {
                                crate::codec::ir::IrBlock::Text { text: part, .. } => {
                                    text.push_str(part);
                                }
                                crate::codec::ir::IrBlock::Json(v) => {
                                    use core::fmt::Write as _;
                                    let _ = write!(text, "{v}");
                                }
                                _ => {
                                    crate::codec::drops::writer_drop!(
                                        crate::codec::drops::block(b.kind_name()),
                                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                        [],
                                        "dropping non-text block inside a tool result on OpenAI Chat egress: tool content carries text only"
                                    );
                                }
                            }
                        }

                        let mut entry = list.obj();
                        entry.str(keys::CONTENT, &text);
                        match extras.and_then(|e| e.get(LEGACY_FUNCTION_ROLE_KEY)) {
                            Some(fname) => {
                                crate::codec::json::legacy::put(entry.key(keys::NAME), fname);
                                entry.str(keys::ROLE, keys::FUNCTION);
                            }
                            None => {
                                entry.str(keys::ROLE, keys::TOOL);
                                entry.str(keys::TOOL_CALL_ID, tool_use_id);
                            }
                        }
                        entry.close();
                        emitted_tool_result = true;
                    }
                }
            }

            let has_payload = !content_null || has_tool_calls;
            if !has_tool_result || has_payload || !emitted_tool_result {
                list.item().extend_from_slice(&staged);
            }
        }
        list.close();

        // Every decision first, in the order its drop is reported; then the record is written once,
        // members in key order, over the pass-through members (the carried rows and the caller's
        // unknown members, which win a name they share with a member written here, as they did when
        // they were inserted last).
        let max_tokens = req.max_tokens.map(|max_tokens| {
            let completion_key = req
                .extra
                .get(MAX_COMPLETION_TOKENS_SENTINEL)
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || caps.max_output_key == MaxOutputKey::MaxCompletionTokens;
            let key = if completion_key {
                MAX_COMPLETION_TOKENS
            } else {
                keys::MAX_TOKENS
            };
            (key, u64::from(max_tokens))
        });

        let has_callable_tools = !req.tools.is_empty()
            || req
                .hosted_tools
                .iter()
                .any(|tool| matches!(tool, crate::codec::ir::IrHostedTool::Custom(_)));
        let parallel_tool_calls = req.parallel_tool_calls.filter(|_| has_callable_tools);

        let reasoning_effort = if req.reasoning == Some(crate::codec::ir::IrReasoningAsk::Off)
            && caps.reasoning_none
        {
            Some(keys::NONE_WORD)
        } else if req.reasoning == Some(crate::codec::ir::IrReasoningAsk::Off) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::REASONING,
                &crate::codec::diagnostics::IR_DROP_REASONING,
                [],
                "omitting reasoning OFF on OpenAI Chat egress: reasoning_effort \"none\" is not \
                 accepted by every OpenAI reasoning model and this lane does not declare it"
            );
            None
        } else if let Some(ask) = req.reasoning {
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
                        "dropping a \"model decides\" reasoning ask on OpenAI Chat egress: \
                         reasoning_effort has no dynamic form"
                    );
                    None
                }
            }
        } else {
            None
        };

        let response_format = req
            .response_format
            .as_ref()
            .map(write_openai_response_format);

        let custom_tools = super::slots::write_custom_tools(req);
        let callable = !req.tools.is_empty() || !custom_tools.is_empty();
        let write_tools = callable && !req.extra.contains_key(FUNCTIONS);
        let is_custom = |hosted: &serde_json::Value| {
            hosted.get(keys::TYPE).and_then(|t| t.as_str()) == Some(TOOL_TYPE_CUSTOM)
        };
        if write_tools {
            for hosted in req.tools.iter().filter_map(|tool| tool.hosted.as_ref()) {
                if !is_custom(hosted) {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TOOLS,
                        &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                        [],
                        "dropping a hosted tool on OpenAI Chat egress: it has no Chat \
                         Completions tool shape"
                    );
                }
            }
        }

        let tool_choice = super::slots::write_tool_choice(req)
            .filter(|_| !req.extra.contains_key(keys::FUNCTION_CALL))
            .filter(|_| {
                if !callable {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TOOL_CHOICE,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping tool_choice on OpenAI egress: \"tool_choice\" is only allowed \
                         when \"tools\" are specified (likely because the hosted tools that \
                         carried it were stripped on the cross-protocol seam)"
                    );
                }
                callable
            });

        // The carried rows, then the caller's unknown members over them (a shared name keeps the
        // caller's value, as when it was inserted last).
        let mut rest = crate::codec::json::Extra::new();
        crate::codec::carry::write_fields_extra(
            super::map::REQUEST,
            req,
            crate::codec::carry::Egress::default(),
            &mut rest,
            &mut scratch,
        );
        for (key, value) in &req.extra {
            if key == MAX_COMPLETION_TOKENS_SENTINEL
                || key == MESSAGE_NAMES_SENTINEL
                || key == MESSAGE_EXTRAS_SENTINEL
            {
                continue;
            }
            rest.insert(
                std::borrow::Cow::Owned(key.clone()),
                crate::codec::json::legacy::raw(value, &mut scratch),
            );
        }

        let mut bytes = Vec::new();
        let mut obj = crate::codec::wire::Obj::open_over_extra(
            &mut bytes,
            &rest,
            &[],
            crate::codec::wire::Clash::RestWins,
        );
        if req.top_logprobs.is_some() {
            obj.bool(keys::LOGPROBS, true);
        } else if let Some(logprobs) = req.logprobs {
            obj.bool(keys::LOGPROBS, logprobs);
        }
        if let Some((key, max_tokens)) = max_tokens {
            obj.u64(key, max_tokens);
        }
        if let Some(out) = obj.key(keys::MESSAGES) {
            out.extend_from_slice(&messages);
        }
        if let Some(parallel) = parallel_tool_calls {
            obj.bool(keys::PARALLEL_TOOL_CALLS, parallel);
        }
        if let Some(effort) = reasoning_effort {
            obj.str(REASONING_EFFORT, effort);
        }
        if let Some(response_format) = &response_format {
            crate::codec::json::legacy::put(obj.key(keys::RESPONSE_FORMAT), response_format);
        }
        obj.bool(keys::STREAM, req.stream);
        if let Some(tool_choice) = &tool_choice {
            crate::codec::json::legacy::put(obj.key(keys::TOOL_CHOICE), tool_choice);
        }
        if write_tools {
            // Every hosted entry may be dropped: an array that stays empty is taken back.
            let before = obj.mark();
            if let Some(mut tools) = obj.arr(keys::TOOLS) {
                for tool in &req.tools {
                    match &tool.hosted {
                        Some(hosted) if is_custom(hosted) => {
                            crate::codec::json::legacy::write_into(tools.item(), hosted);
                        }
                        Some(_) => {}
                        None => write_function_tool(&mut tools, tool),
                    }
                }
                for custom in &custom_tools {
                    crate::codec::json::legacy::write_into(tools.item(), custom);
                }
                let empty = tools.is_empty();
                tools.close();
                if empty {
                    obj.undo(before);
                }
            }
        }
        if let Some(top_logprobs) = req.top_logprobs {
            obj.u64(keys::TOP_LOGPROBS, u64::from(top_logprobs));
        }
        if let Some(user) = &req.user {
            obj.str(keys::USER, user);
        }
        obj.close();

        // The dialect trait still hands the exchange a tree (#13 F4 flips it to these bytes).
        crate::codec::json::legacy::parse::<serde_json::Value>(&bytes).map_err(|_| IrError {
            class: busbar_contract::upstream::StatusClass::ClientError,
            provider_signal: Some("request encoding failed".into()),
            retry_after: None,
        })
    }

    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        match self.try_write_response_events(host, ev) {
            Ok(frames) => frames.into_iter().next(),
            Err(_) => Some(("".into(), self.encoding_failure(host))),
        }
    }

    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        let frame = match ev {
            IrStreamEvent::MessageStart {
                role,
                id,
                created,
                model,
                ..
            } => {
                let openai_role = match role {
                    crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                    crate::codec::ir::IrRole::User
                    | crate::codec::ir::IrRole::System
                    | crate::codec::ir::IrRole::Tool => return Ok(Vec::new()),
                };
                let delta_obj = serde_json::json!({ (keys::ROLE): openai_role });

                let chunk_id = self.carried_chunk_id(|| {
                    id.clone()
                        .map(Ok)
                        .unwrap_or_else(|| synth_completion_id(host))
                })?;
                let chunk_created = created.unwrap_or_else(|| host_now(host));

                let chunk_model = model_or_default(model.as_deref());
                let chunk = serde_json::json!({
                    (keys::ID): chunk_id,
                    (keys::OBJECT): OBJ_CHUNK,
                    (CREATED): chunk_created,
                    (keys::MODEL): chunk_model,
                    (CHOICES): [{
                        (keys::INDEX): 0,
                        (keys::DELTA): delta_obj,
                        (keys::FINISH_REASON): null
                    }]
                });
                Some((String::new(), chunk))
            }
            IrStreamEvent::BlockStart {
                index,
                block,
                refusal,
            } => match block {
                crate::codec::ir::IrBlockMeta::Text => {
                    if *refusal {
                        self.mark_refusal_block(*index);
                    }
                    None
                }
                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    let delta_obj = serde_json::json!({
                        (keys::TOOL_CALLS): [{
                            (keys::INDEX): index,
                            (keys::ID): id,
                            (keys::TYPE): TOOL_TYPE_FUNCTION,
                            (keys::FUNCTION): { (keys::NAME): name, (keys::ARGUMENTS): "" }
                        }]
                    });
                    delta_chunk(&delta_obj)
                }

                crate::codec::ir::IrBlockMeta::Thinking { .. }
                | crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => None,
            },
            IrStreamEvent::BlockDelta { index, delta } => match delta {
                crate::codec::ir::IrDelta::TextDelta(text) => {
                    self.record_text_delta(*index, text);
                    let delta_obj = if self.is_refusal_block(*index) {
                        serde_json::json!({ (keys::REFUSAL): text })
                    } else {
                        serde_json::json!({ (keys::CONTENT): text })
                    };
                    delta_chunk(&delta_obj)
                }
                crate::codec::ir::IrDelta::InputJsonDelta(json) => {
                    let delta_obj = serde_json::json!({
                        (keys::TOOL_CALLS): [{
                            (keys::INDEX): index,
                            (keys::FUNCTION): { (keys::ARGUMENTS): json }
                        }]
                    });
                    delta_chunk(&delta_obj)
                }
                crate::codec::ir::IrDelta::ThinkingDelta(_) => None,

                crate::codec::ir::IrDelta::SignatureDelta(_)
                | crate::codec::ir::IrDelta::RedactedReasoningDelta(_) => None,
                crate::codec::ir::IrDelta::MediaDelta(block) => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::block(block.kind_name()),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping generated media on OpenAI Chat stream egress: no native media delta"
                    );
                    None
                }
                crate::codec::ir::IrDelta::CitationsDelta(cits) => {
                    let anchor = self.text_anchor(*index);
                    let mut annotations = super::super::url_citation_wire::chat_url_annotations(
                        "",
                        anchor.map_or(0, |anchor| anchor.start),
                        cits,
                    );
                    for (annotation, citation) in annotations.iter_mut().zip(
                        cits.iter()
                            .filter(|c| c.url.as_deref().is_some_and(|url| !url.is_empty())),
                    ) {
                        let anchored = anchor.is_some_and(|anchor| {
                            matches!((citation.start_index, citation.end_index),
                                (Some(start), Some(end)) if start >= 0 && end >= start
                                    && end as u64 <= (anchor.end - anchor.start) as u64)
                        });
                        if !anchored {
                            if let Some(body) = annotation
                                .get_mut("url_citation")
                                .and_then(serde_json::Value::as_object_mut)
                            {
                                body.remove("start_index");
                                body.remove("end_index");
                            }
                            if citation.start_index.is_some()
                                || citation.end_index.is_some()
                                || citation.cited_text.is_some()
                            {
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::member("citations"),
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [],
                                    "dropping unanchored citation coordinates on OpenAI Chat stream egress"
                                );
                            }
                        }
                    }
                    if annotations.is_empty() {
                        return Ok(Vec::new());
                    }
                    delta_chunk(&serde_json::json!({ (keys::ANNOTATIONS): annotations }))
                }
                crate::codec::ir::IrDelta::LogprobsDelta(lps) => {
                    if lps.is_empty() {
                        None
                    } else {
                        let chunk_obj = serde_json::json!({
                            (keys::OBJECT): OBJ_CHUNK,
                            (CHOICES): [{
                                (keys::INDEX): 0,
                                (keys::DELTA): {},
                                (keys::LOGPROBS): crate::codec::logprob_wire::write_token_logprobs(lps),
                                (keys::FINISH_REASON): null
                            }]
                        });
                        Some((String::new(), chunk_obj))
                    }
                }
            },
            IrStreamEvent::BlockStop { .. } => None,
            IrStreamEvent::MessageDelta {
                stop_reason, usage, ..
            } => {
                let finish_reason: serde_json::Value = match stop_reason {
                    Some(r) => serde_json::json!(write_openai_stop_reason(*r)),
                    None => serde_json::Value::Null,
                };
                let delta_obj = serde_json::json!({});
                let mut chunk_obj = serde_json::json!({
                    (keys::OBJECT): OBJ_CHUNK,
                    (CHOICES): [{
                        (keys::INDEX): 0,
                        (keys::DELTA): delta_obj,
                        (keys::FINISH_REASON): finish_reason
                    }]
                });

                let cache_read = usage.cache_read_input_tokens.unwrap_or(0);

                let prompt_tokens = usage
                    .input_tokens
                    .saturating_add(cache_read)
                    .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0));
                let completion_tokens = usage.output_tokens;
                if prompt_tokens != 0
                    || completion_tokens != 0
                    || usage.detail.exact_counts.is_some()
                    || usage.cache_creation_input_tokens.is_some()
                {
                    if let Some(obj) = chunk_obj.as_object_mut() {
                        let mut usage_obj = serde_json::json!({
                            (PROMPT_TOKENS): usage.wire_total(&["input", "cache_read", "cache_write"], prompt_tokens),
                            (COMPLETION_TOKENS): usage.wire_count("output", completion_tokens),
                            (keys::TOTAL_TOKENS): usage.wire_total(&["input", "output", "cache_read", "cache_write"], prompt_tokens.saturating_add(completion_tokens)),
                        });
                        let mut prompt_details = serde_json::Map::new();
                        if usage.cache_read_input_tokens.is_some()
                            || usage
                                .detail
                                .exact_counts
                                .as_ref()
                                .is_some_and(|e| e.contains_key("cache_read"))
                        {
                            prompt_details.insert(
                                keys::CACHED_TOKENS.to_string(),
                                usage.wire_count("cache_read", cache_read),
                            );
                        }
                        insert_cache_write_details(&mut prompt_details, usage);
                        if !prompt_details.is_empty() {
                            if let Some(uo) = usage_obj.as_object_mut() {
                                uo.insert(
                                    PROMPT_TOKENS_DETAILS.to_string(),
                                    serde_json::Value::Object(prompt_details),
                                );
                            }
                        }

                        if let Some(rt) = usage.detail.reasoning_tokens {
                            if let Some(uo) = usage_obj.as_object_mut() {
                                uo.insert(
                                    COMPLETION_TOKENS_DETAILS.to_string(),
                                    serde_json::json!({ (keys::REASONING_TOKENS): rt }),
                                );
                            }
                        }
                        obj.insert(keys::USAGE.to_string(), usage_obj);
                    }
                }

                if let Some(tier) =
                    usage.detail.service_tier.as_deref().and_then(|t| {
                        crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t)
                    })
                {
                    if let Some(obj) = chunk_obj.as_object_mut() {
                        obj.insert(keys::SERVICE_TIER.to_string(), serde_json::json!(tier));
                    }
                }
                Some((String::new(), chunk_obj))
            }
            IrStreamEvent::MessageStop => None,
            IrStreamEvent::Error(err) => {
                let message = err.provider_signal.as_deref().unwrap_or(keys::ERROR_WORD);

                let error_type = match err.class {
                    busbar_contract::upstream::StatusClass::RateLimit => ERR_TYPE_RATE_LIMIT,
                    busbar_contract::upstream::StatusClass::Auth => ERR_TYPE_AUTHENTICATION,

                    busbar_contract::upstream::StatusClass::Billing => ERR_TYPE_INSUFFICIENT_QUOTA,
                    busbar_contract::upstream::StatusClass::ContextLength
                    | busbar_contract::upstream::StatusClass::ClientError => {
                        ERR_TYPE_INVALID_REQUEST
                    }
                    busbar_contract::upstream::StatusClass::Overloaded
                    | busbar_contract::upstream::StatusClass::ServerError
                    | busbar_contract::upstream::StatusClass::Timeout
                    | busbar_contract::upstream::StatusClass::Network => ERR_TYPE_SERVER_ERROR,
                };

                let error_obj = serde_json::json!({
                    (keys::ERROR_WORD): {
                        (keys::MESSAGE): message,
                        (keys::TYPE): error_type,
                        (keys::CODE): bearer_error_code(error_type),
                        (keys::PARAM): serde_json::Value::Null,
                    }
                });
                Some((String::new(), error_obj))
            }
        };
        Ok(frame.into_iter().collect())
    }

    fn new_stream_framing(&self) -> Box<dyn super::StreamFraming> {
        Box::<OpenAiStreamFraming>::default()
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }

    /// Native error envelope, served as `application/json`:
    fn write_error(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        let error_type = match kind {
            ERR_TYPE_INVALID_REQUEST | "invalid_request" | "bad_request" => {
                ERR_TYPE_INVALID_REQUEST
            }
            ERR_TYPE_AUTHENTICATION | "unauthorized" | keys::AUTH_WORD => ERR_TYPE_AUTHENTICATION,
            ERR_TYPE_PERMISSION | "permission_denied" | "forbidden" => ERR_TYPE_PERMISSION,
            ERR_TYPE_NOT_FOUND => ERR_TYPE_NOT_FOUND,
            ERR_TYPE_RATE_LIMIT | "rate_limit" | "too_many_requests" => ERR_TYPE_RATE_LIMIT,
            ERR_TYPE_SERVER_ERROR | "internal_error" | "internal_server_error" => {
                ERR_TYPE_SERVER_ERROR
            }
            crate::codec::protocol::KIND_API_ERROR => crate::codec::protocol::KIND_API_ERROR,

            ERR_TYPE_INSUFFICIENT_QUOTA => ERR_TYPE_INSUFFICIENT_QUOTA,

            crate::codec::protocol::KIND_OVERLOADED
            | ERR_TYPE_OVERLOADED
            | "service_unavailable"
            | "unavailable"
            | "transient"
            | "timeout"
            | "network"
            | "5xx" => ERR_TYPE_SERVER_ERROR,
            crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH => ERR_TYPE_INVALID_REQUEST,

            "" => {
                if (500..600).contains(&status) {
                    ERR_TYPE_SERVER_ERROR
                } else {
                    ERR_TYPE_INVALID_REQUEST
                }
            }

            other => other,
        };

        serde_json::json!({
            (keys::ERROR_WORD): {
                (keys::MESSAGE): message,
                (keys::TYPE): error_type,
                (keys::PARAM): serde_json::Value::Null,
                (keys::CODE): bearer_error_code(error_type),
            }
        })
    }

    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        self.try_write_response(host, resp)
            .unwrap_or_else(|_| self.encoding_failure(host))
    }

    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        let mut obj = serde_json::Map::new();

        let text_parts: Vec<&str> = resp
            .content
            .iter()
            .filter_map(|b| match b {
                crate::codec::ir::IrBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();

        let mut tool_calls_arr: Vec<serde_json::Value> = Vec::new();
        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

            if let crate::codec::ir::IrBlock::ToolUse {
                id, name, input, ..
            } = block
            {
                tool_calls_arr.push(serde_json::json!({
                    (keys::TYPE): TOOL_TYPE_FUNCTION,
                    (keys::ID): id,
                    (keys::FUNCTION): crate::codec::dialect::function_call_tree(name, input)
                }));
            }
            if matches!(
                block,
                crate::codec::ir::IrBlock::Image { .. }
                    | crate::codec::ir::IrBlock::Media { .. }
                    | crate::codec::ir::IrBlock::Json(_)
                    | crate::codec::ir::IrBlock::HostedToolRecord { .. }
                    | crate::codec::ir::IrBlock::ToolResult { .. }
            ) {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::block(block.kind_name()),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping an answer block on OpenAI Chat response egress: no native message member"
                );
            }
        }
        if resp.audio.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("choices[].message.audio"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping native audio output while re-encoding a Chat response: this writer has no audio projection"
            );
        }

        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

            if let crate::codec::ir::IrBlock::Thinking { text, redacted, .. } = block {
                if !text.is_empty() {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::THINKING,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [redacted = *redacted, byte_len = text.len(),],
                        "dropping a reasoning/thinking block on OpenAI Chat egress: the completion \
                         response shape has no thinking output field (lossy-by-target); the \
                         chain-of-thought is NOT forwarded on this cross-protocol response"
                    );
                }
            }
        }

        let flagged = resp
            .content
            .iter()
            .any(|b| matches!(b, crate::codec::ir::IrBlock::Text { refusal: true, .. }));
        let (content_val, refusal_val) = if flagged {
            let part = |want: bool| -> serde_json::Value {
                let texts: Vec<&str> = resp
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        crate::codec::ir::IrBlock::Text { text, refusal, .. }
                            if *refusal == want =>
                        {
                            Some(text.as_str())
                        }
                        _ => None,
                    })
                    .collect();
                if texts.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::json!(texts.concat())
                }
            };
            (part(false), part(true))
        } else {
            let refused = resp.stop_reason == Some(crate::codec::ir::IrStopReason::Refusal);
            match (!text_parts.is_empty()).then(|| text_parts.concat()) {
                Some(text) if refused => (serde_json::Value::Null, serde_json::json!(text)),
                Some(text) => (serde_json::json!(text), serde_json::Value::Null),
                None => (serde_json::Value::Null, serde_json::Value::Null),
            }
        };
        let mut message_obj = serde_json::json!({
            (keys::ROLE): keys::ASSISTANT,
            (keys::CONTENT): content_val,
            (keys::REFUSAL): refusal_val,
        });

        if !tool_calls_arr.is_empty() {
            message_obj[keys::TOOL_CALLS] = serde_json::Value::Array(tool_calls_arr);
        }

        let mut base = 0usize;
        let mut annotations: Vec<serde_json::Value> = Vec::new();
        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

            if let crate::codec::ir::IrBlock::Text {
                text,
                citations,
                refusal,
                ..
            } = block
            {
                if *refusal
                    || (!flagged
                        && resp.stop_reason == Some(crate::codec::ir::IrStopReason::Refusal))
                {
                    continue;
                }
                annotations.extend(super::super::url_citation_wire::chat_url_annotations(
                    text, base, citations,
                ));

                base += text.chars().count();
            }
        }
        if !annotations.is_empty() {
            message_obj[keys::ANNOTATIONS] = serde_json::Value::Array(annotations);
        }

        let mut choices_array: Vec<serde_json::Value> = Vec::new();

        let finish_reason: serde_json::Value = match resp.stop_reason {
            Some(r) => serde_json::json!(write_openai_stop_reason(r)),
            None => serde_json::json!(FINISH_STOP),
        };

        let mut choice_obj = serde_json::Map::new();
        choice_obj.insert(keys::INDEX.to_string(), serde_json::json!(0));
        choice_obj.insert(keys::MESSAGE.to_string(), message_obj);

        choice_obj.insert(
            keys::LOGPROBS.to_string(),
            if resp.logprobs.is_empty() {
                serde_json::Value::Null
            } else {
                crate::codec::logprob_wire::write_token_logprobs(&resp.logprobs)
            },
        );
        choice_obj.insert(keys::FINISH_REASON.to_string(), finish_reason);
        choices_array.push(serde_json::Value::Object(choice_obj));

        let id = resp
            .id
            .clone()
            .map(Ok)
            .unwrap_or_else(|| synth_completion_id(host))?;
        obj.insert(keys::ID.to_string(), serde_json::json!(id));
        obj.insert(keys::OBJECT.to_string(), serde_json::json!(OBJ_COMPLETION));
        let created = resp.created.unwrap_or_else(|| host_now(host));
        obj.insert(CREATED.to_string(), serde_json::json!(created));

        obj.insert(
            keys::MODEL.to_string(),
            serde_json::json!(model_or_default(resp.model.as_deref())),
        );

        if let Some(ref fp) = resp.system_fingerprint {
            obj.insert(SYSTEM_FINGERPRINT.to_string(), serde_json::json!(fp));
        }
        obj.insert(CHOICES.to_string(), serde_json::Value::Array(choices_array));

        let cache_read = resp.usage.cache_read_input_tokens.unwrap_or(0);

        let prompt_tokens = resp
            .usage
            .input_tokens
            .saturating_add(cache_read)
            .saturating_add(resp.usage.cache_creation_input_tokens.unwrap_or(0));
        let mut usage_map = serde_json::Map::new();
        usage_map.insert(
            PROMPT_TOKENS.to_string(),
            resp.usage
                .wire_total(&["input", "cache_read", "cache_write"], prompt_tokens),
        );
        usage_map.insert(
            COMPLETION_TOKENS.to_string(),
            resp.usage.wire_count("output", resp.usage.output_tokens),
        );
        usage_map.insert(
            keys::TOTAL_TOKENS.to_string(),
            resp.usage.wire_total(
                &["input", "output", "cache_read", "cache_write"],
                prompt_tokens.saturating_add(resp.usage.output_tokens),
            ),
        );

        {
            let mut ptd = serde_json::Map::new();
            if resp.usage.cache_read_input_tokens.is_some()
                || resp
                    .usage
                    .detail
                    .exact_counts
                    .as_ref()
                    .is_some_and(|e| e.contains_key("cache_read"))
            {
                ptd.insert(
                    keys::CACHED_TOKENS.to_string(),
                    resp.usage.wire_count("cache_read", cache_read),
                );
            }
            insert_cache_write_details(&mut ptd, &resp.usage);
            let modality = resp.usage.detail.by_modality.as_ref();
            if let Some(a) = resp
                .usage
                .detail
                .input_audio_tokens
                .or_else(|| modality.and_then(|m| m.input.audio))
            {
                ptd.insert(AUDIO_TOKENS.to_string(), serde_json::json!(a));
            }
            if let Some(t) = modality.and_then(|m| m.input.text) {
                ptd.insert(TEXT_TOKENS.to_string(), serde_json::json!(t));
            }
            if let Some(i) = modality.and_then(|m| m.input.image) {
                ptd.insert(IMAGE_TOKENS.to_string(), serde_json::json!(i));
            }
            if !ptd.is_empty() {
                usage_map.insert(
                    PROMPT_TOKENS_DETAILS.to_string(),
                    serde_json::Value::Object(ptd),
                );
            }
        }

        {
            let mut ctd = serde_json::Map::new();
            if let Some(rt) = resp.usage.detail.reasoning_tokens {
                ctd.insert(keys::REASONING_TOKENS.to_string(), serde_json::json!(rt));
            }
            let modality = resp.usage.detail.by_modality.as_ref();
            if let Some(a) = resp
                .usage
                .detail
                .output_audio_tokens
                .or_else(|| modality.and_then(|m| m.output.audio))
            {
                ctd.insert(AUDIO_TOKENS.to_string(), serde_json::json!(a));
            }
            if let Some(t) = modality.and_then(|m| m.output.text) {
                ctd.insert(TEXT_TOKENS.to_string(), serde_json::json!(t));
            }
            if let Some(t) = resp.usage.detail.accepted_prediction_tokens {
                ctd.insert(ACCEPTED_PREDICTION_TOKENS.to_string(), serde_json::json!(t));
            }
            if let Some(t) = resp.usage.detail.rejected_prediction_tokens {
                ctd.insert(REJECTED_PREDICTION_TOKENS.to_string(), serde_json::json!(t));
            }
            if !ctd.is_empty() {
                usage_map.insert(
                    COMPLETION_TOKENS_DETAILS.to_string(),
                    serde_json::Value::Object(ctd),
                );
            }
        }
        obj.insert(
            keys::USAGE.to_string(),
            serde_json::Value::Object(usage_map),
        );

        if let Some(tier) = resp
            .usage
            .detail
            .service_tier
            .as_deref()
            .and_then(|t| crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t))
        {
            obj.insert(keys::SERVICE_TIER.to_string(), serde_json::json!(tier));
        }

        Ok(serde_json::Value::Object(obj))
    }
}

#[cfg(test)]
#[path = "tests/writer_key_tests.rs"]
mod key_tests;
