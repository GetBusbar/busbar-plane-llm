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
                crate::codec::wire::Canon::from_canonical(&b"{}"[..]),
            );
        } else {
            function.canon(keys::PARAMETERS, tool.input_schema.canon());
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

impl ProtocolWriter for OpenAiWriter {
    fn stream_text_delta_key(&self, index: usize) -> Option<&'static str> {
        Some(if self.is_refusal_block(index) {
            keys::REFUSAL
        } else {
            keys::CONTENT
        })
    }

    fn upstream_path(&self) -> &str {
        PATH_UPSTREAM
    }

    /// A hosted tool Chat has no built-in for (code execution, web fetch) is dropped by the writer;
    /// the seam records each as a dropped control.
    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        _caps: &crate::codec::egress_prep::LaneCaps,
        out: &mut Vec<&'static str>,
    ) {
        out.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name)
                .chain(super::slots::dropped_hosted_kinds(req)),
        );
    }

    #[cfg(test)]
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

    /// The request record as the shared tree: the bytes [`Self::write_request_into`] writes (no
    /// lane shaping), read back. `Err`: it nests past the plane's bound, so it cannot be carried.
    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        let mut bytes = Vec::new();
        Self::build_request(req, caps, None, &mut bytes);
        crate::codec::json::legacy::parse(&bytes).map_err(|_| super::cold::encoding_failed())
    }

    /// The request record, written once in key order onto `out`, the router's shaping applied in
    /// place: the shim keys never written, the lane's `model` written when the far end names it.
    fn write_request_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &crate::codec::proto_codec::EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        let start = out.len();
        Self::build_request(
            req,
            lane.caps,
            Some((lane.model, lane.shape.names_model)),
            out,
        );
        // The record must be one document within the plane's bound (it nests no deeper).
        match crate::codec::wire::document(out.get(start..).unwrap_or_default()) {
            Ok(_) => Ok(()),
            Err(_) => Err(crate::codec::proto_codec::WriteRefusal::Ir(
                super::cold::encoding_failed(),
            )),
        }
    }

    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        let mut frames = crate::codec::proto_codec::Frames::default();
        match self.write_response_frames(host, ev, &mut frames) {
            Ok(()) => frames.iter().next().and_then(|(_, data)| {
                crate::codec::json::legacy::parse(data)
                    .ok()
                    .map(|tree| (String::new(), tree))
            }),
            Err(_) => Some((String::new(), self.encoding_failure(host))),
        }
    }

    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        let mut frames = crate::codec::proto_codec::Frames::default();
        self.write_response_frames(host, ev, &mut frames)?;
        let mut out = Vec::new();
        for (_, data) in frames.iter() {
            if let Ok(tree) = crate::codec::json::legacy::parse(data) {
                out.push((String::new(), tree));
            }
        }
        Ok(out)
    }

    /// One IR stream event's `chat.completion.chunk` frames, written as bytes in key order. The
    /// stream's frames carry no event name.
    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut crate::codec::proto_codec::Frames,
    ) -> Result<(), IrError> {
        match ev {
            IrStreamEvent::MessageStart {
                role,
                id,
                created,
                model,
                ..
            } => {
                if !matches!(role, crate::codec::ir::IrRole::Assistant) {
                    return Ok(());
                }
                let chunk_id = self.carried_chunk_id(|| match id {
                    Some(id) => Ok(id.clone()),
                    None => synth_completion_id(host),
                })?;
                let chunk_created = created.unwrap_or_else(|| host_now(host));
                let chunk_model = model_or_default(model.as_deref());
                out.push("", |buf| {
                    let mut chunk = crate::codec::wire::Obj::open(buf);
                    if let Some(mut choices) = chunk.arr(CHOICES) {
                        let mut choice = choices.obj();
                        if let Some(mut delta) = choice.obj(keys::DELTA) {
                            delta.str(keys::ROLE, keys::ASSISTANT);
                            delta.close();
                        }
                        choice.null(keys::FINISH_REASON);
                        choice.u64(keys::INDEX, 0);
                        choice.close();
                        choices.close();
                    }
                    chunk.u64(CREATED, chunk_created);
                    chunk.str(keys::ID, &chunk_id);
                    chunk.str(keys::MODEL, chunk_model);
                    chunk.str(keys::OBJECT, OBJ_CHUNK);
                    chunk.close();
                });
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
                }
                crate::codec::ir::IrBlockMeta::ToolUse { id, name } => {
                    push_delta_chunk(out, |delta| {
                        let mut delta = crate::codec::wire::Obj::open(delta);
                        if let Some(mut calls) = delta.arr(keys::TOOL_CALLS) {
                            let mut call = calls.obj();
                            if let Some(mut function) = call.obj(keys::FUNCTION) {
                                function.str(keys::ARGUMENTS, "");
                                function.str(keys::NAME, name);
                                function.close();
                            }
                            call.str(keys::ID, id);
                            call.u64(keys::INDEX, index_u64(*index));
                            call.str(keys::TYPE, TOOL_TYPE_FUNCTION);
                            call.close();
                            calls.close();
                        }
                        delta.close();
                    });
                }
                crate::codec::ir::IrBlockMeta::Thinking { .. }
                | crate::codec::ir::IrBlockMeta::RedactedThinking
                | crate::codec::ir::IrBlockMeta::Image => {}
            },
            IrStreamEvent::BlockDelta { index, delta } => match delta {
                crate::codec::ir::IrDelta::TextDelta(text) => {
                    let key = if self.is_refusal_block(*index) {
                        keys::REFUSAL
                    } else {
                        keys::CONTENT
                    };
                    push_delta_chunk(out, |delta| {
                        let mut delta = crate::codec::wire::Obj::open(delta);
                        delta.str(key, text);
                        delta.close();
                    });
                }
                crate::codec::ir::IrDelta::InputJsonDelta(json) => {
                    push_delta_chunk(out, |delta| {
                        let mut delta = crate::codec::wire::Obj::open(delta);
                        if let Some(mut calls) = delta.arr(keys::TOOL_CALLS) {
                            let mut call = calls.obj();
                            if let Some(mut function) = call.obj(keys::FUNCTION) {
                                function.str(keys::ARGUMENTS, json);
                                function.close();
                            }
                            call.u64(keys::INDEX, index_u64(*index));
                            call.close();
                            calls.close();
                        }
                        delta.close();
                    });
                }
                crate::codec::ir::IrDelta::ThinkingDelta(_)
                | crate::codec::ir::IrDelta::SignatureDelta(_)
                | crate::codec::ir::IrDelta::RedactedReasoningDelta(_) => {}
                crate::codec::ir::IrDelta::MediaDelta(block) => {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::block(block.kind_name()),
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping generated media on OpenAI Chat stream egress: no native media delta"
                    );
                }
                crate::codec::ir::IrDelta::CitationsDelta(cits) => {
                    let annotations =
                        super::super::url_citation_wire::chat_stream_url_annotations(cits);
                    if annotations.is_empty() {
                        return Ok(());
                    }
                    push_delta_chunk(out, |delta| {
                        let mut delta = crate::codec::wire::Obj::open(delta);
                        if let Some(list) = delta.key(keys::ANNOTATIONS) {
                            crate::codec::json::legacy::write_into(list, &annotations);
                        }
                        delta.close();
                    });
                }
                crate::codec::ir::IrDelta::LogprobsDelta(lps) => {
                    if !lps.is_empty() {
                        out.push("", |buf| {
                            let mut chunk = crate::codec::wire::Obj::open(buf);
                            if let Some(mut choices) = chunk.arr(CHOICES) {
                                let mut choice = choices.obj();
                                if let Some(delta) = choice.obj(keys::DELTA) {
                                    delta.close();
                                }
                                choice.null(keys::FINISH_REASON);
                                choice.u64(keys::INDEX, 0);
                                if let Some(wire) = choice.key(keys::LOGPROBS) {
                                    crate::codec::logprob_wire::write_token_logprobs_into(
                                        lps, wire,
                                    );
                                }
                                choice.close();
                                choices.close();
                            }
                            chunk.str(keys::OBJECT, OBJ_CHUNK);
                            chunk.close();
                        });
                    }
                }
            },
            IrStreamEvent::BlockStop { .. } | IrStreamEvent::MessageStop => {}
            IrStreamEvent::MessageDelta {
                stop_reason, usage, ..
            } => {
                let finish_reason = stop_reason.map(write_openai_stop_reason);
                let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
                let cache_write = usage.cache_creation_input_tokens;

                // A far end's tool-use prompt term rides inside the caller's prompt (Chat has no
                // field for it; OPENAI_PROMPT_TOKEN_CLASSES).
                let prompt_tokens = usage
                    .input_tokens
                    .saturating_add(cache_read)
                    .saturating_add(cache_write.unwrap_or(0))
                    .saturating_add(usage.detail.tool_use_prompt_tokens.unwrap_or(0));
                let completion_tokens = usage.output_tokens;
                let with_usage = prompt_tokens != 0
                    || completion_tokens != 0
                    || usage.detail.exact_counts.is_some();
                let with_cached = usage.cache_read_input_tokens.is_some()
                    || usage
                        .detail
                        .exact_counts
                        .as_ref()
                        .is_some_and(|e| e.contains_key("cache_read"));
                let tier =
                    usage.detail.service_tier.as_deref().and_then(|t| {
                        crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t)
                    });
                out.push("", |buf| {
                    let mut chunk = crate::codec::wire::Obj::open(buf);
                    if let Some(mut choices) = chunk.arr(CHOICES) {
                        let mut choice = choices.obj();
                        if let Some(delta) = choice.obj(keys::DELTA) {
                            delta.close();
                        }
                        match finish_reason {
                            Some(reason) => choice.str(keys::FINISH_REASON, reason),
                            None => choice.null(keys::FINISH_REASON),
                        }
                        choice.u64(keys::INDEX, 0);
                        choice.close();
                        choices.close();
                    }
                    chunk.str(keys::OBJECT, OBJ_CHUNK);
                    if let Some(tier) = tier {
                        chunk.str(keys::SERVICE_TIER, tier);
                    }
                    if with_usage {
                        if let Some(mut wire) = chunk.obj(keys::USAGE) {
                            wire.num(
                                COMPLETION_TOKENS,
                                usage.wire_count_out("output", completion_tokens),
                            );
                            if let Some(reasoning) = usage.detail.reasoning_tokens {
                                if let Some(mut details) = wire.obj(COMPLETION_TOKENS_DETAILS) {
                                    details.u64(keys::REASONING_TOKENS, reasoning);
                                    details.close();
                                }
                            }
                            wire.num(
                                PROMPT_TOKENS,
                                usage.wire_total_out(
                                    crate::codec::ir::OPENAI_PROMPT_TOKEN_CLASSES,
                                    prompt_tokens,
                                ),
                            );
                            if with_cached || cache_write.is_some() {
                                if let Some(mut details) = wire.obj(PROMPT_TOKENS_DETAILS) {
                                    if let Some(tokens) = cache_write {
                                        details.num(
                                            keys::CACHE_WRITE_TOKENS,
                                            usage.wire_count_out("cache_write", tokens),
                                        );
                                    }
                                    if with_cached {
                                        details.num(
                                            keys::CACHED_TOKENS,
                                            usage.wire_count_out("cache_read", cache_read),
                                        );
                                    }
                                    details.close();
                                }
                            }
                            wire.num(
                                keys::TOTAL_TOKENS,
                                usage.wire_total_out(
                                    crate::codec::ir::OPENAI_TOTAL_TOKEN_CLASSES,
                                    prompt_tokens.saturating_add(completion_tokens),
                                ),
                            );
                            wire.close();
                        }
                    }
                    chunk.close();
                });
            }
            IrStreamEvent::Error(err) => {
                let message = err.provider_signal.as_deref().unwrap_or(keys::ERROR_WORD);
                let error_type = match err.class {
                    busbar_plugin_sdk::upstream::StatusClass::RateLimit => ERR_TYPE_RATE_LIMIT,
                    busbar_plugin_sdk::upstream::StatusClass::Auth => ERR_TYPE_AUTHENTICATION,
                    busbar_plugin_sdk::upstream::StatusClass::Billing => {
                        ERR_TYPE_INSUFFICIENT_QUOTA
                    }
                    busbar_plugin_sdk::upstream::StatusClass::ContextLength
                    | busbar_plugin_sdk::upstream::StatusClass::ClientError => {
                        ERR_TYPE_INVALID_REQUEST
                    }
                    busbar_plugin_sdk::upstream::StatusClass::Overloaded
                    | busbar_plugin_sdk::upstream::StatusClass::ServerError
                    | busbar_plugin_sdk::upstream::StatusClass::Timeout
                    | busbar_plugin_sdk::upstream::StatusClass::Network => ERR_TYPE_SERVER_ERROR,
                };
                out.push("", |buf| write_error_body(buf, message, error_type));
            }
        }
        Ok(())
    }

    fn new_stream_framing(&self) -> Box<dyn super::StreamFraming> {
        Box::<OpenAiStreamFraming>::default()
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }

    /// Native error envelope, served as `application/json`.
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
        crate::codec::json::legacy::parse(&bytes).unwrap_or_default()
    }

    /// The native error envelope as bytes.
    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        write_error_body(out, message, error_type_of(status, kind));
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

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        self.try_write_response(host, resp)
            .unwrap_or_else(|_| self.encoding_failure(host))
    }

    #[cfg(test)]
    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        let mut bytes = Vec::new();
        Self::build_response(host, resp, &mut bytes)?;
        crate::codec::json::legacy::parse(&bytes).map_err(|_| super::cold::encoding_failed())
    }

    fn write_response_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        _metrics: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), crate::codec::proto_codec::WriteRefusal> {
        Self::build_response(host, resp, out).map_err(crate::codec::proto_codec::WriteRefusal::Ir)
    }
}

/// Whether a hosted tool entry is an OpenAI custom tool (`{"type":"custom", ..}`).
fn is_custom_tool(hosted: &crate::codec::ir::IrJson) -> bool {
    match hosted.canon() {
        Some(canon) => canon
            .raw()
            .member(keys::TYPE)
            .and_then(crate::codec::wire::Raw::str)
            .is_some_and(|kind| kind.is(TOOL_TYPE_CUSTOM)),
        None => hosted.tree().get(keys::TYPE).and_then(|t| t.as_str()) == Some(TOOL_TYPE_CUSTOM),
    }
}

/// The native `response_format` members of an IR response format, written onto `wire`.
fn write_response_format(
    format: &crate::codec::ir::IrResponseFormat,
    wire: &mut crate::codec::wire::Obj<'_, '_>,
) {
    match (&format.schema, format.json) {
        (Some(schema), true) => {
            if let Some(mut members) = wire.obj(keys::JSON_SCHEMA) {
                format.write_json_schema_members_into(schema, &mut members);
                members.close();
            }
            wire.str(keys::TYPE, RESP_FORMAT_JSON_SCHEMA);
        }
        (None, true) => wire.str(keys::TYPE, RESP_FORMAT_JSON_OBJECT),
        (_, false) => wire.str(keys::TYPE, RESP_FORMAT_TEXT),
    }
}

/// `index` as the wire's unsigned count.
fn index_u64(index: usize) -> u64 {
    u64::try_from(index).unwrap_or(u64::MAX)
}

/// One streamed `chat.completion.chunk` frame carrying `delta` on its single choice, unfinished:
/// `delta` writes the delta object's bytes.
fn push_delta_chunk(out: &mut crate::codec::proto_codec::Frames, delta: impl FnOnce(&mut Vec<u8>)) {
    out.push("", |buf| {
        let mut chunk = crate::codec::wire::Obj::open(buf);
        if let Some(mut choices) = chunk.arr(CHOICES) {
            let mut choice = choices.obj();
            if let Some(wire) = choice.key(keys::DELTA) {
                delta(wire);
            }
            choice.null(keys::FINISH_REASON);
            choice.u64(keys::INDEX, 0);
            choice.close();
            choices.close();
        }
        chunk.str(keys::OBJECT, OBJ_CHUNK);
        chunk.close();
    });
}

/// The wire `error.type` a native error `kind` names (`status` decides an unnamed kind).
fn error_type_of(status: u16, kind: &str) -> &str {
    match kind {
        ERR_TYPE_INVALID_REQUEST | "invalid_request" | "bad_request" => ERR_TYPE_INVALID_REQUEST,
        ERR_TYPE_AUTHENTICATION | "unauthorized" | keys::AUTH_WORD => ERR_TYPE_AUTHENTICATION,
        ERR_TYPE_PERMISSION | "permission_denied" | "forbidden" => ERR_TYPE_PERMISSION,
        ERR_TYPE_NOT_FOUND => ERR_TYPE_NOT_FOUND,
        ERR_TYPE_RATE_LIMIT | "rate_limit" | "too_many_requests" => ERR_TYPE_RATE_LIMIT,
        ERR_TYPE_SERVER_ERROR | "internal_error" | "internal_server_error" => ERR_TYPE_SERVER_ERROR,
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
    }
}

/// `{"error":{"code":..,"message":..,"param":null,"type":..}}` onto `out`; `code` is the type's
/// canonical OpenAI code (`null` when it has none).
fn write_error_body(out: &mut Vec<u8>, message: &str, error_type: &str) {
    let mut root = crate::codec::wire::Obj::open(out);
    if let Some(mut error) = root.obj(keys::ERROR_WORD) {
        match error_type {
            ERR_TYPE_AUTHENTICATION => {
                error.str(keys::CODE, crate::codec::dialect::CODE_INVALID_API_KEY)
            }
            ERR_TYPE_INSUFFICIENT_QUOTA => error.str(keys::CODE, ERR_TYPE_INSUFFICIENT_QUOTA),
            _ => error.null(keys::CODE),
        }
        error.str(keys::MESSAGE, message);
        error.null(keys::PARAM);
        error.str(keys::TYPE, error_type);
        error.close();
    }
    root.close();
}

/// The text blocks of an answer, in order: all of them (`None`), or those flagged as refusals
/// (`Some(true)`) or not (`Some(false)`).
fn text_parts(
    content: &[crate::codec::ir::IrBlock],
    refusal: Option<bool>,
) -> impl Iterator<Item = &str> + Clone {
    content.iter().filter_map(move |block| match block {
        crate::codec::ir::IrBlock::Text {
            text,
            refusal: flagged,
            ..
        } if refusal.is_none_or(|want| want == *flagged) => Some(text.as_str()),
        _ => None,
    })
}

/// Member `key` of `obj` as the concatenation of `parts`, `null` when there are none.
fn joined_or_null<'a>(
    obj: &mut crate::codec::wire::Obj<'_, '_>,
    key: &str,
    parts: impl Iterator<Item = &'a str> + Clone,
) {
    if parts.clone().next().is_none() {
        obj.null(key);
    } else if let Some(out) = obj.key(key) {
        crate::codec::wire::put_str_iter(out, parts);
    }
}

/// The request writer's staging buffers (the messages array, one message, its content parts, a
/// tool result's JSON part and its text), reused by every request this thread writes and cleared
/// per use, so a request grows no fresh buffer once they have grown. Taken out for one write via
/// [`RequestStageGuard`] and wiped, capped at `64 KiB`, and returned on drop.
#[derive(Default)]
struct RequestStage {
    messages: Vec<u8>,
    staged: Vec<u8>,
    content: Vec<u8>,
    json: Vec<u8>,
    text: String,
}

thread_local! {
    static REQUEST_STAGE: std::cell::Cell<RequestStage> = const {
        std::cell::Cell::new(RequestStage {
            messages: Vec::new(),
            staged: Vec::new(),
            content: Vec::new(),
            json: Vec::new(),
            text: String::new(),
        })
    };
}

/// RAII borrow of [`REQUEST_STAGE`]: wipes every staging buffer's used bytes, clears them, drops
/// any allocation exceeding [`crate::codec::wire::stage::SCRATCH_KEEP_BYTES`] (`64 KiB`), and
/// returns the buffers to TLS on normal completion, early return, or unwind.
struct RequestStageGuard(RequestStage);

impl RequestStageGuard {
    /// This thread's request staging buffers, cleared.
    fn take() -> Self {
        let mut stage = REQUEST_STAGE.take();
        stage.messages.clear();
        stage.staged.clear();
        stage.content.clear();
        stage.json.clear();
        stage.text.clear();
        Self(stage)
    }
}

impl Drop for RequestStageGuard {
    fn drop(&mut self) {
        crate::codec::wire::stage::release_scratch_vec(&mut self.0.messages);
        crate::codec::wire::stage::release_scratch_vec(&mut self.0.staged);
        crate::codec::wire::stage::release_scratch_vec(&mut self.0.content);
        crate::codec::wire::stage::release_scratch_vec(&mut self.0.json);
        crate::codec::wire::stage::release_scratch_string(&mut self.0.text);
        let stage = std::mem::take(&mut self.0);
        let _ = REQUEST_STAGE.try_with(|slot| slot.set(stage));
    }
}

#[cfg(test)]
pub(crate) fn request_stage_capacities() -> [usize; 5] {
    REQUEST_STAGE.with(|slot| {
        let stage = slot.take();
        let caps = [
            stage.messages.capacity(),
            stage.staged.capacity(),
            stage.content.capacity(),
            stage.json.capacity(),
            stage.text.capacity(),
        ];
        slot.set(stage);
        caps
    })
}

/// The answer message's `annotations` entries onto `list`: each written text block's url citations,
/// at character offsets counted across the text blocks written before it (refused text is not
/// written, so neither annotated nor counted).
fn write_message_annotations(
    list: &mut crate::codec::wire::Arr<'_>,
    resp: &crate::codec::ir::IrResponse,
    flagged: bool,
    refused_stop: bool,
) {
    let mut base = 0usize;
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
            if *refusal || (!flagged && refused_stop) {
                continue;
            }
            super::super::url_citation_wire::write_chat_url_annotations(
                list, text, base, citations,
            );

            base += text.chars().count();
        }
    }
}

impl OpenAiWriter {
    /// The whole answer, written once in key order onto `out`. `Err`: no id could be minted.
    fn build_response(
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        out: &mut Vec<u8>,
    ) -> Result<(), IrError> {
        for (block_index, block) in resp.content.iter().enumerate() {
            let _block_origin =
                crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));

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
        let refused_stop = resp.stop_reason == Some(crate::codec::ir::IrStopReason::Refusal);

        let minted;
        let id: &str = match &resp.id {
            Some(id) => id.as_str(),
            None => {
                minted = synth_completion_id(host)?;
                minted.as_str()
            }
        };
        let created = resp.created.unwrap_or_else(|| host_now(host));

        let usage = &resp.usage;
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let cache_write = usage.cache_creation_input_tokens;
        // A far end's tool-use prompt term rides inside the caller's prompt (Chat has no field
        // for it; OPENAI_PROMPT_TOKEN_CLASSES).
        let prompt_tokens = usage
            .input_tokens
            .saturating_add(cache_read)
            .saturating_add(cache_write.unwrap_or(0))
            .saturating_add(usage.detail.tool_use_prompt_tokens.unwrap_or(0));
        let modality = usage.detail.by_modality.as_ref();
        let input_audio = usage
            .detail
            .input_audio_tokens
            .or_else(|| modality.and_then(|m| m.input.audio));
        let input_text = modality.and_then(|m| m.input.text);
        let input_image = modality.and_then(|m| m.input.image);
        let with_cached = usage.cache_read_input_tokens.is_some()
            || usage
                .detail
                .exact_counts
                .as_ref()
                .is_some_and(|e| e.contains_key("cache_read"));
        let output_audio = usage
            .detail
            .output_audio_tokens
            .or_else(|| modality.and_then(|m| m.output.audio));
        let output_text = modality.and_then(|m| m.output.text);
        let prompt_details = with_cached
            || cache_write.is_some()
            || input_audio.is_some()
            || input_text.is_some()
            || input_image.is_some();
        let completion_details = usage.detail.reasoning_tokens.is_some()
            || output_audio.is_some()
            || output_text.is_some()
            || usage.detail.accepted_prediction_tokens.is_some()
            || usage.detail.rejected_prediction_tokens.is_some();

        let mut root = crate::codec::wire::Obj::open(out);
        if let Some(mut choices) = root.arr(CHOICES) {
            let mut choice = choices.obj();
            choice.str(
                keys::FINISH_REASON,
                resp.stop_reason
                    .map_or(FINISH_STOP, write_openai_stop_reason),
            );
            choice.u64(keys::INDEX, 0);
            if resp.logprobs.is_empty() {
                choice.null(keys::LOGPROBS);
            } else if let Some(wire) = choice.key(keys::LOGPROBS) {
                crate::codec::logprob_wire::write_token_logprobs_into(&resp.logprobs, wire);
            }
            if let Some(mut message) = choice.obj(keys::MESSAGE) {
                let mark = message.mark();
                if let Some(wire) = message.key(keys::ANNOTATIONS) {
                    let mut list = crate::codec::wire::Arr::open(wire);
                    write_message_annotations(&mut list, resp, flagged, refused_stop);
                    let empty = list.is_empty();
                    list.close();
                    if empty {
                        message.undo(mark);
                    }
                }
                if flagged {
                    joined_or_null(
                        &mut message,
                        keys::CONTENT,
                        text_parts(&resp.content, Some(false)),
                    );
                    joined_or_null(
                        &mut message,
                        keys::REFUSAL,
                        text_parts(&resp.content, Some(true)),
                    );
                } else {
                    let all = text_parts(&resp.content, None);
                    if all.clone().next().is_some() && refused_stop {
                        message.null(keys::CONTENT);
                        joined_or_null(&mut message, keys::REFUSAL, all);
                    } else {
                        joined_or_null(&mut message, keys::CONTENT, all);
                        message.null(keys::REFUSAL);
                    }
                }
                message.str(keys::ROLE, keys::ASSISTANT);
                if resp
                    .content
                    .iter()
                    .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }))
                {
                    if let Some(mut calls) = message.arr(keys::TOOL_CALLS) {
                        for block in &resp.content {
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
            }
            choice.close();
            choices.close();
        }
        root.u64(CREATED, created);
        root.str(keys::ID, id);
        root.str(keys::MODEL, model_or_default(resp.model.as_deref()));
        root.str(keys::OBJECT, OBJ_COMPLETION);
        if let Some(tier) = usage
            .detail
            .service_tier
            .as_deref()
            .and_then(|t| crate::codec::carry::word_out(super::map::WORDS_SERVED_TIER, t))
        {
            root.str(keys::SERVICE_TIER, tier);
        }
        if let Some(fingerprint) = &resp.system_fingerprint {
            root.str(SYSTEM_FINGERPRINT, fingerprint);
        }
        if let Some(mut wire) = root.obj(keys::USAGE) {
            wire.num(
                COMPLETION_TOKENS,
                usage.wire_count_out("output", usage.output_tokens),
            );
            if completion_details {
                if let Some(mut details) = wire.obj(COMPLETION_TOKENS_DETAILS) {
                    if let Some(tokens) = usage.detail.accepted_prediction_tokens {
                        details.u64(ACCEPTED_PREDICTION_TOKENS, tokens);
                    }
                    if let Some(tokens) = output_audio {
                        details.u64(AUDIO_TOKENS, tokens);
                    }
                    if let Some(tokens) = usage.detail.reasoning_tokens {
                        details.u64(keys::REASONING_TOKENS, tokens);
                    }
                    if let Some(tokens) = usage.detail.rejected_prediction_tokens {
                        details.u64(REJECTED_PREDICTION_TOKENS, tokens);
                    }
                    if let Some(tokens) = output_text {
                        details.u64(TEXT_TOKENS, tokens);
                    }
                    details.close();
                }
            }
            wire.num(
                PROMPT_TOKENS,
                usage.wire_total_out(crate::codec::ir::OPENAI_PROMPT_TOKEN_CLASSES, prompt_tokens),
            );
            if prompt_details {
                if let Some(mut details) = wire.obj(PROMPT_TOKENS_DETAILS) {
                    if let Some(tokens) = input_audio {
                        details.u64(AUDIO_TOKENS, tokens);
                    }
                    if let Some(tokens) = cache_write {
                        details.num(
                            keys::CACHE_WRITE_TOKENS,
                            usage.wire_count_out("cache_write", tokens),
                        );
                    }
                    if with_cached {
                        details.num(
                            keys::CACHED_TOKENS,
                            usage.wire_count_out("cache_read", cache_read),
                        );
                    }
                    if let Some(tokens) = input_image {
                        details.u64(IMAGE_TOKENS, tokens);
                    }
                    if let Some(tokens) = input_text {
                        details.u64(TEXT_TOKENS, tokens);
                    }
                    details.close();
                }
            }
            wire.num(
                keys::TOTAL_TOKENS,
                usage.wire_total_out(
                    crate::codec::ir::OPENAI_TOTAL_TOKEN_CLASSES,
                    prompt_tokens.saturating_add(usage.output_tokens),
                ),
            );
            wire.close();
        }
        root.close();
        Ok(())
    }

    /// The request record, written once in key order onto `out`. `lane`: the egress lane's wire
    /// `model` and whether the far end names it; `Some` also strips the router's shim keys.
    fn build_request(
        req: &crate::codec::ir::IrRequest,
        caps: &LaneCaps,
        lane: Option<(&str, bool)>,
        out: &mut Vec<u8>,
    ) {
        crate::codec::carry::warn_drops(super::map::REQUEST, super::map::CONTROLS, None, req);
        let mut scratch = crate::codec::wire::Scratch::default();
        // The messages, written once in order, each drop reported where it is met. A message is
        // staged first: the tool results it carries are listed before it, and it is left out when
        // they are all it carries.
        let mut stage = RequestStageGuard::take();
        let RequestStage {
            messages,
            staged,
            content,
            json,
            text,
        } = &mut stage.0;
        let mut list = crate::codec::wire::Arr::open(messages);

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
                let mut parts = crate::codec::wire::Arr::open(content);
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
                staged,
                rest,
                &[LEGACY_FUNCTION_ROLE_KEY],
                crate::codec::wire::Clash::FixedWins,
            );
            if content_items {
                if let Some(out) = message.key(keys::CONTENT) {
                    out.extend_from_slice(content);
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
                        text.clear();
                        for (index, b) in result.iter().enumerate() {
                            let _origin = crate::codec::drops::child_scope(index);
                            match b {
                                crate::codec::ir::IrBlock::Text { text: part, .. } => {
                                    text.push_str(part);
                                }
                                crate::codec::ir::IrBlock::Json(v) => {
                                    json.clear();
                                    v.write_into(json);
                                    if let Ok(rendered) = std::str::from_utf8(json) {
                                        text.push_str(rendered);
                                    }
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
                        entry.str(keys::CONTENT, text);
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
                list.item().extend_from_slice(staged);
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

        let callable = !req.tools.is_empty() || super::slots::has_custom_tools(req);
        let write_tools = callable && !req.extra.contains_key(FUNCTIONS);
        if write_tools {
            for hosted in req.tools.iter().filter_map(|tool| tool.hosted.as_ref()) {
                if !is_custom_tool(hosted) {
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

        let write_choice =
            super::slots::has_tool_choice(req) && !req.extra.contains_key(keys::FUNCTION_CALL) && {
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
            };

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
        if let Some((_, names_model)) = lane {
            crate::codec::wire_shim::strip_shim_extra(&mut rest);
            if names_model {
                rest.remove(keys::MODEL);
            }
        }

        let mut obj = crate::codec::wire::Obj::open_over_extra(
            out,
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
            out.extend_from_slice(messages);
        }
        if let Some((model, true)) = lane {
            obj.str(keys::MODEL, model);
        }
        if let Some(parallel) = parallel_tool_calls {
            obj.bool(keys::PARALLEL_TOOL_CALLS, parallel);
        }
        if let Some(effort) = reasoning_effort {
            obj.str(REASONING_EFFORT, effort);
        }
        if let Some(response_format) = &req.response_format {
            if let Some(mut wire) = obj.obj(keys::RESPONSE_FORMAT) {
                write_response_format(response_format, &mut wire);
                wire.close();
            }
        }
        obj.bool(keys::STREAM, req.stream);
        if write_choice {
            if let Some(choice) = obj.key(keys::TOOL_CHOICE) {
                super::slots::write_tool_choice_into(req, choice);
            }
        }
        if write_tools {
            // Every hosted entry may be dropped: an array that stays empty is taken back.
            let before = obj.mark();
            if let Some(mut tools) = obj.arr(keys::TOOLS) {
                for tool in &req.tools {
                    match tool.hosted.as_ref() {
                        Some(hosted) if is_custom_tool(hosted) => {
                            hosted.put(Some(tools.item()));
                        }
                        Some(_) => {}
                        None => write_function_tool(&mut tools, tool),
                    }
                }
                super::slots::write_custom_tools_into(req, &mut tools);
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
    }
}

#[cfg(test)]
#[path = "tests/writer_key_tests.rs"]
mod key_tests;
