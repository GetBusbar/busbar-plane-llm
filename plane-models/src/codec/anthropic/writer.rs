use super::*;
use crate::codec::json::object;
use crate::codec::keys;

impl ProtocolWriter for AnthropicWriter {
    /// The `content_block_delta` frame the writer makes for a text delta, its block index the wire
    /// index the stream assigned it, laid out as the tree writer lays it out (members in key order).
    fn write_text_delta_sse(&self, index: usize, text: &str, out: &mut Vec<u8>) -> bool {
        use crate::codec::json::write_into;
        let wire = self
            .stream
            .lock()
            .wire_indices
            .get(&index)
            .copied()
            .unwrap_or(index);
        out.extend_from_slice(b"event: content_block_delta\ndata: ");
        out.extend_from_slice(br#"{"delta":{"text":"#);
        write_into(out, text);
        out.extend_from_slice(br#","type":"text_delta"},"index":"#);
        write_into(out, &wire);
        out.extend_from_slice(br#","type":"content_block_delta"}"#);
        out.extend_from_slice(b"\n\n");
        true
    }

    /// No image-fidelity slot: an image's `detail` is dropped, with the seam's warn.
    fn carries_image_detail(&self) -> bool {
        false
    }

    fn clone_box(&self) -> Box<dyn ProtocolWriter> {
        Box::new(self.clone())
    }

    /// Latch the request id the caller's head states; the stream's error frame names it.
    fn set_stream_request_id(&self, id: &str) {
        self.latch_request_id(id);
    }

    fn upstream_path(&self) -> &str {
        PATH_UPSTREAM
    }

    /// IR-18: an Anthropic `signature` is read back as Claude's.
    fn reads_signature_origin_as_own(&self, origin: crate::codec::ir::IrSignatureOrigin) -> bool {
        origin == crate::codec::ir::IrSignatureOrigin::Anthropic
    }

    /// Replace only the minted top-level `request_id`, and only where the writer put one, with the
    /// id the caller's entropy produces; every other byte is the writer's.
    #[cfg(test)]
    fn write_error_from_entropy(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        entropy: &[u8],
    ) -> serde_json::Value {
        let mut envelope = self.error_tree(host, status, kind, message);
        if let Some(obj) = envelope.as_object_mut() {
            if obj.contains_key(&super::REQUEST_ID) {
                obj.insert(
                    super::REQUEST_ID,
                    super::request_id_from_entropy(entropy)
                        .map_or(Value::new(), |id| Value::from(id.as_str())),
                );
            }
        }
        legacy::from_contract(&envelope).unwrap_or_default()
    }

    #[cfg(test)]
    fn write_error(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        legacy::from_contract(&self.error_tree(host, status, kind, message)).unwrap_or_default()
    }

    fn attach_error_response_headers(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        headers: &mut http::HeaderMap,
        _kind: &str,
        envelope: &[u8],
    ) {
        use crate::codec::wire::Json as _;
        // The written envelope's top-level `request_id` string, read where it lies.
        let rid = crate::codec::wire::document(envelope)
            .ok()
            .and_then(|doc| doc.member(super::REQUEST_ID))
            .and_then(|v| v.text());
        if let Some(rid) = rid {
            if let Ok(hv) = http::HeaderValue::from_str(&rid) {
                headers.insert(HDR_REQUEST_ID, hv);
            }
        }
    }

    fn ingress_response_request_id(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        upstream_request_id: Option<&str>,
    ) -> Option<(&'static str, String)> {
        upstream_request_id
            .map(String::from)
            .or_else(|| synth_anthropic_request_id(host))
            .map(|id| (HDR_REQUEST_ID, id))
    }

    fn reshape_for_path_base(&self, body: &mut serde_json::Value) -> bool {
        // The caller's body is the shared serde tree: read through the plane's tree, shaped, written back
        // (a bridge at that boundary, #13 F4 deletes it).
        let Some(mut tree) = legacy::to_contract(body) else {
            return false;
        };
        let Some(obj) = tree.as_object_mut() else {
            return false;
        };
        obj.remove(&keys::MODEL);
        obj.insert("anthropic_version", VERTEX_ANTHROPIC_VERSION);
        match legacy::from_contract(&tree) {
            Some(shaped) => {
                *body = shaped;
                true
            }
            None => false,
        }
    }

    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        _caps: &LaneCaps,
        dropped: &mut Vec<&'static str>,
    ) {
        // A JSON output mode is carried or refused (`try_write_request_for_lane`), never dropped.
        dropped.extend(
            crate::codec::carry::dropped(super::map::REQUEST, super::map::CONTROLS, req)
                .map(crate::codec::carry::Slot::name),
        );

        dropped.extend(req.hosted_tools.iter().map(|h| h.kind_str()));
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
            .unwrap_or_else(|error| {
                let tree = self.error_tree(
                    host,
                    400,
                    ERR_TYPE_INVALID_REQUEST,
                    error
                        .provider_signal
                        .as_deref()
                        .unwrap_or(INVALID_TOOL_INPUT),
                );
                legacy::from_contract(&tree).unwrap_or_default()
            })
    }

    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        let mut bytes = Vec::new();
        write_request(req, caps, None, &mut bytes)?;
        // The dialect trait still hands the exchange a tree (#13 F4 flips it to these bytes).
        legacy::parse::<serde_json::Value>(&bytes).map_err(|_| IrError {
            class: StatusClass::ClientError,
            provider_signal: Some("request encoding failed".into()),
            retry_after: None,
        })
    }

    #[cfg(test)]
    fn try_write_request_contract(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        _model: &str,
        caps: &LaneCaps,
    ) -> Result<Option<Value>, IrError> {
        let mut bytes = Vec::new();
        write_request(req, caps, None, &mut bytes)?;
        // The contract still takes a document; read the W0 bytes directly so number lexemes survive.
        crate::codec::json::parse::<Value>(&bytes)
            .map(Some)
            .map_err(|_| IrError {
                class: StatusClass::ClientError,
                provider_signal: Some("request encoding failed".into()),
                retry_after: None,
            })
    }

    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        match self.try_write_response_events(host, ev) {
            Ok(frames) => frames.into_iter().next(),
            Err(_) => Some(("error".into(), self.encoding_failure(host))),
        }
    }

    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        self.frame_trees(host, ev).map(|frames| {
            frames
                .into_iter()
                .map(|(event, tree)| (event, legacy::from_contract(&tree).unwrap_or_default()))
                .collect()
        })
    }

    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        let tree = self.response_tree(host, resp).unwrap_or_else(|error| {
            self.error_tree(
                host,
                500,
                ERR_TYPE_API_ERROR,
                error
                    .provider_signal
                    .as_deref()
                    .unwrap_or("response encoding failed"),
            )
        });
        legacy::from_contract(&tree).unwrap_or_default()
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
    fn try_write_response_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Option<Value>, IrError> {
        self.response_tree(host, resp)
            .map(crate::codec::json::to_contract)
    }

    /// The final egress body written onto `out`: the router's shaping (shim keys never written, the
    /// lane's `model`, the Vertex `path_base` reshape) is applied to the pass-through members before
    /// the record is written, so the body is written once and members stay in key order.
    fn write_request_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal> {
        let mark = out.len();
        let shaping = Shaping {
            model: lane.shape.names_model.then_some(lane.model),
            path_base: lane.shape.path_base,
        };
        write_request(req, lane.caps, Some(shaping), out).map_err(WriteRefusal::Ir)?;
        if busbar_plugin_sdk::spans::exceeds_max_depth(
            &out[mark..],
            crate::codec::json::MAX_JSON_DEPTH,
        ) {
            return Err(WriteRefusal::Ir(request_encoding_failed()));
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
        // Anthropic writes no response metrics (the dialect's `inject_response_metrics` is a no-op).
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
        for (event, tree) in self.frame_trees(host, ev)? {
            out.push(&event, |buf| crate::codec::json::write_into(buf, &tree));
        }
        Ok(())
    }

    fn write_error_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        Self::write_error_envelope(host, error_type_for(status, kind), message, out);
    }

    fn encoding_failure_into(&self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        Self::write_error_envelope(host, ERR_TYPE_API_ERROR, self.failure_message(), out);
    }

    #[cfg(test)]
    fn encoding_failure(&self, host: &dyn crate::codec::cells::CodecHost) -> serde_json::Value {
        legacy::from_contract(&self.encoding_failure_tree(host)).unwrap_or_default()
    }
}

impl AnthropicWriter {
    /// The error envelope for a failure kind: the status picks the Anthropic `error.type`.
    #[cfg(test)]
    fn error_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> Value {
        Self::envelope_tree(host, error_type_for(status, kind), message)
    }

    /// The message of a local encoding refusal.
    fn failure_message(&self) -> &'static str {
        if self.stream.lock().invalid_tool_input {
            INVALID_TOOL_INPUT
        } else {
            "identifier entropy unavailable"
        }
    }

    /// The native error envelope as the plane's tree, read back from the bytes `auth.rs` writes.
    #[cfg(test)]
    fn envelope_tree(
        host: &dyn crate::codec::cells::CodecHost,
        error_type: &str,
        message: &str,
    ) -> Value {
        let mut bytes = Vec::new();
        Self::write_error_envelope(host, error_type, message, &mut bytes);
        crate::codec::json::parse::<Value>(&bytes).unwrap_or_default()
    }

    /// One stream event written as the plane's trees (event name, data).
    fn frame_trees(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, Value)>, IrError> {
        let frame = match ev {
            IrStreamEvent::MessageStart {
                role,
                usage,
                id,
                model,
                ..
            } => {
                let role_str = match role {
                    crate::codec::ir::IrRole::User => keys::USER,
                    crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,
                    _ => return Ok(Vec::new()),
                };
                let mut msg_obj = Map::new();

                let msg_id = self.carried_message_id(|| {
                    id.clone().map(Ok).unwrap_or_else(|| synth_message_id(host))
                })?;
                msg_obj.insert(keys::ID, Value::from(msg_id.as_str()));
                msg_obj.insert(keys::TYPE, Value::from(keys::MESSAGE));
                msg_obj.insert(keys::ROLE, Value::from(role_str));

                let model_str = model.as_deref().unwrap_or("");
                msg_obj.insert(keys::MODEL, Value::from(model_str));
                msg_obj.insert(keys::CONTENT, Value::new_array());
                msg_obj.insert(super::STOP_REASON, Value::new());
                msg_obj.insert(keys::STOP_SEQUENCE, Value::new());

                msg_obj.insert(super::STOP_DETAILS, Value::new());
                msg_obj.insert(keys::CONTAINER, Value::new());

                msg_obj.insert(keys::USAGE, write_usage_object(usage.as_ref()));
                let mut data_obj = Map::new();

                data_obj.insert(keys::TYPE, Value::from(EVT_MESSAGE_START));
                data_obj.insert(keys::MESSAGE, Value::from(msg_obj));
                Some((EVT_MESSAGE_START.to_string(), Value::from(data_obj)))
            }
            IrStreamEvent::BlockStart {
                index,
                block,
                refusal: _,
            } => {
                let content_block = match block {
                    IrBlockMeta::Text => object(&mut [
                        (keys::TYPE, Value::from(keys::TEXT)),
                        (keys::TEXT, Value::from("")),
                        (keys::CITATIONS, Value::new()),
                    ]),
                    IrBlockMeta::Thinking { .. } => object(&mut [
                        (keys::TYPE, Value::from(keys::THINKING)),
                        (keys::THINKING, Value::from("")),
                        (keys::SIGNATURE, Value::from("")),
                    ]),

                    IrBlockMeta::RedactedThinking => return Ok(Vec::new()),
                    IrBlockMeta::ToolUse { id, name } => object(&mut [
                        (keys::TYPE, Value::from(STOP_TOOL_USE)),
                        (keys::ID, Value::from(id.as_str())),
                        (keys::NAME, Value::from(name.as_str())),
                        (keys::INPUT, Value::new_object()),
                        (
                            super::W_CALLER,
                            object(&mut [(keys::TYPE, Value::from(super::DIRECT))]),
                        ),
                    ]),

                    IrBlockMeta::Image => {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::IMAGE,
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping image/attachment output block on Anthropic response egress: an Anthropic assistant message has no image or document response block"
                        );
                        return Ok(Vec::new());
                    }
                };
                if !self.mark_block_open(*index) {
                    return Ok(Vec::new());
                }
                if matches!(block, IrBlockMeta::ToolUse { .. }) {
                    self.stream.lock().tool_input_started.remove(index);
                }
                let mut data_obj = Map::new();
                data_obj.insert(keys::TYPE, Value::from(EVT_CONTENT_BLOCK_START));
                data_obj.insert(keys::INDEX, Value::from(*index as u64));
                data_obj.insert(super::CONTENT_BLOCK, content_block);
                Some((EVT_CONTENT_BLOCK_START.to_string(), Value::from(data_obj)))
            }
            IrStreamEvent::BlockDelta { index, delta } => {
                let delta_val = match delta {
                    IrDelta::TextDelta(text) => object(&mut [
                        (keys::TYPE, Value::from(DELTA_TYPE_TEXT)),
                        (keys::TEXT, Value::from(text.as_str())),
                    ]),
                    IrDelta::ThinkingDelta(thinking) => object(&mut [
                        (keys::TYPE, Value::from(DELTA_TYPE_THINKING)),
                        (keys::THINKING, Value::from(thinking.as_str())),
                    ]),
                    IrDelta::InputJsonDelta(json) => {
                        if let Some(first) = json
                            .bytes()
                            .find(|byte| !matches!(*byte, b' ' | b'\t' | b'\r' | b'\n'))
                        {
                            let mut stream = self.stream.lock();
                            if !stream.tool_input_started.contains(index) {
                                if first != b'{' {
                                    stream.invalid_tool_input = true;
                                    return Err(invalid_tool_input());
                                }
                                stream.tool_input_started.insert(*index);
                            }
                        }
                        object(&mut [
                            (keys::TYPE, Value::from(DELTA_TYPE_INPUT_JSON)),
                            (super::PARTIAL_JSON, Value::from(json.as_str())),
                        ])
                    }
                    IrDelta::SignatureDelta(sig) => object(&mut [
                        (keys::TYPE, Value::from(DELTA_TYPE_SIGNATURE)),
                        (keys::SIGNATURE, Value::from(sig.as_str())),
                    ]),

                    IrDelta::MediaDelta(_) => return Ok(Vec::new()),
                    IrDelta::RedactedReasoningDelta(bytes) => {
                        if !self.mark_block_open(*index) {
                            return Ok(Vec::new());
                        }
                        let mut data_obj = Map::new();
                        data_obj.insert(keys::TYPE, Value::from(EVT_CONTENT_BLOCK_START));
                        data_obj.insert(keys::INDEX, Value::from(*index as u64));
                        data_obj.insert(
                            super::CONTENT_BLOCK,
                            object(&mut [
                                (keys::TYPE, Value::from(BLOCK_TYPE_REDACTED_THINKING)),
                                (keys::DATA, Value::from(bytes.as_str())),
                            ]),
                        );
                        return Ok(self.compact_frames(vec![(
                            EVT_CONTENT_BLOCK_START.to_string(),
                            Value::from(data_obj),
                        )]));
                    }

                    IrDelta::LogprobsDelta(_) => return Ok(Vec::new()),

                    IrDelta::CitationsDelta(citations) => {
                        let Some(c) = citations.first() else {
                            return Ok(Vec::new());
                        };
                        let Some(citation) = write_response_citation(c) else {
                            return Ok(Vec::new());
                        };
                        let mut data_obj = Map::new();
                        data_obj.insert(keys::TYPE, Value::from(EVT_CONTENT_BLOCK_DELTA));
                        data_obj.insert(keys::INDEX, Value::from(*index as u64));
                        data_obj.insert(
                            keys::DELTA,
                            object(&mut [
                                (keys::TYPE, Value::from(DELTA_TYPE_CITATIONS)),
                                (keys::CITATION, citation),
                            ]),
                        );
                        return Ok(self.compact_frames(vec![(
                            EVT_CONTENT_BLOCK_DELTA.to_string(),
                            Value::from(data_obj),
                        )]));
                    }
                };
                let mut data_obj = Map::new();
                data_obj.insert(keys::TYPE, Value::from(EVT_CONTENT_BLOCK_DELTA));
                data_obj.insert(keys::INDEX, Value::from(*index as u64));
                data_obj.insert(keys::DELTA, delta_val);
                Some((EVT_CONTENT_BLOCK_DELTA.to_string(), Value::from(data_obj)))
            }

            IrStreamEvent::BlockStop { index } => {
                self.stream.lock().tool_input_started.remove(index);
                if !self.take_block_open(*index) {
                    return Ok(Vec::new());
                }
                let mut data_obj = Map::new();
                data_obj.insert(keys::TYPE, Value::from(EVT_CONTENT_BLOCK_STOP));
                data_obj.insert(keys::INDEX, Value::from(*index as u64));
                Some((EVT_CONTENT_BLOCK_STOP.to_string(), Value::from(data_obj)))
            }
            IrStreamEvent::MessageDelta {
                stop_reason,
                stop_sequence,
                usage,
                stop_detail,
            } => {
                let mut delta_obj = Map::new();
                if let Some(reason) = stop_reason {
                    delta_obj.insert(
                        super::STOP_REASON,
                        Value::from(write_anthropic_stop_reason_detailed(
                            *reason,
                            stop_detail.as_ref(),
                        )),
                    );
                } else {
                    delta_obj.insert(super::STOP_REASON, Value::new());
                }

                delta_obj.insert(
                    keys::STOP_SEQUENCE,
                    stop_sequence
                        .as_deref()
                        .map(Value::from)
                        .unwrap_or_default(),
                );

                delta_obj.insert(
                    super::STOP_DETAILS,
                    write_anthropic_stop_details(*stop_reason, stop_detail.as_ref()),
                );
                delta_obj.insert(keys::CONTAINER, Value::new());

                let mut data_obj = Map::new();
                data_obj.insert(keys::TYPE, Value::from(EVT_MESSAGE_DELTA));
                data_obj.insert(keys::DELTA, Value::from(delta_obj));
                data_obj.insert(keys::USAGE, write_message_delta_usage(usage));
                Some((EVT_MESSAGE_DELTA.to_string(), Value::from(data_obj)))
            }
            IrStreamEvent::MessageStop => Some((
                EVT_MESSAGE_STOP.to_string(),
                object(&mut [(keys::TYPE, Value::from(EVT_MESSAGE_STOP))]),
            )),
            IrStreamEvent::Error(err) => {
                let signal = err.provider_signal.as_deref().filter(|s| !s.is_empty());
                let (err_type, message) = match signal {
                    Some(ps) if is_error_type_token(ps) => (ps, ps.to_string()),
                    Some(ps) => (class_error_type(err.class), ps.to_string()),
                    None => (
                        class_error_type(err.class),
                        "an error occurred while streaming the response".to_string(),
                    ),
                };

                let mut error_obj = Map::new();
                error_obj.insert(keys::TYPE, Value::from(err_type));
                error_obj.insert(keys::MESSAGE, Value::from(message.as_str()));
                let mut data_obj = Map::new();

                data_obj.insert(keys::TYPE, Value::from(keys::ERROR_WORD));
                data_obj.insert(keys::ERROR_WORD, Value::from(error_obj));

                data_obj.insert(
                    super::REQUEST_ID,
                    self.carried_request_id(host)
                        .map_or_else(Value::new, |id| Value::from(id.as_str())),
                );
                Some((keys::ERROR_WORD.to_string(), Value::from(data_obj)))
            }
        };
        Ok(self.compact_frames(frame.into_iter().collect()))
    }

    /// The whole answer written as the plane's tree.
    fn response_tree(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Value, IrError> {
        validate_tool_inputs(&resp.content)?;
        let mut obj = Map::new();

        let id = resp
            .id
            .clone()
            .map(Ok)
            .unwrap_or_else(|| synth_message_id(host))?;
        obj.insert(keys::ID, Value::from(id.as_str()));

        obj.insert(keys::TYPE, Value::from(keys::MESSAGE));
        obj.insert(keys::ROLE, Value::from(keys::ASSISTANT));

        let model = resp.model.as_deref().unwrap_or("");
        obj.insert(keys::MODEL, Value::from(model));

        let content_array: Vec<Value> = resp
            .content
            .iter()
            .enumerate()
            .filter_map(|(block_index, block)| {
                let _block_origin =
                    crate::codec::drops::block_scope(resp.block_origins.response.get(block_index));
                match block {
                    crate::codec::ir::IrBlock::Image { .. }
                    | crate::codec::ir::IrBlock::Media { .. } => {
                        crate::codec::drops::writer_drop!(
                        crate::codec::drops::IMAGE,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping image/attachment output block on Anthropic response egress: an \
                         Anthropic assistant message has no image or document response block"
                    );
                        None
                    }
                    crate::codec::ir::IrBlock::Json(v) => {
                        let text = legacy::to_contract(v.tree())
                            .and_then(|v| crate::codec::json::to_string(&v).ok())
                            .unwrap_or_default();
                        Some(object(&mut [
                            (keys::TYPE, Value::from(keys::TEXT)),
                            (keys::TEXT, Value::from(text.as_str())),
                            (keys::CITATIONS, Value::new()),
                        ]))
                    }
                    crate::codec::ir::IrBlock::HostedToolRecord { .. } => {
                        super::warn_hosted_record_dropped();
                        None
                    }
                    other => Some(write_response_block(other)),
                }
            })
            .collect();
        obj.insert(keys::CONTENT, Value::from(content_array));

        obj.insert(
            super::STOP_REASON,
            resp.stop_reason
                .map(|reason| {
                    Value::from(write_anthropic_stop_reason_detailed(
                        reason,
                        resp.stop_detail.as_ref(),
                    ))
                })
                .unwrap_or_default(),
        );

        match &resp.stop_sequence {
            Some(seq) => {
                obj.insert(keys::STOP_SEQUENCE, Value::from(seq.as_str()));
            }
            None => {
                obj.insert(keys::STOP_SEQUENCE, Value::new());
            }
        }

        obj.insert(
            super::STOP_DETAILS,
            write_anthropic_stop_details(resp.stop_reason, resp.stop_detail.as_ref()),
        );
        obj.insert(keys::CONTAINER, Value::new());

        obj.insert(keys::USAGE, write_usage_object(Some(&resp.usage)));

        Ok(Value::from(obj))
    }

    #[cfg(test)]
    fn encoding_failure_tree(&self, host: &dyn crate::codec::cells::CodecHost) -> Value {
        self.error_tree(host, 500, ERR_TYPE_API_ERROR, self.failure_message())
    }
}

const INVALID_TOOL_INPUT: &str = "Anthropic tool input must be a JSON object";

/// What the writer decided for `thinking`.
#[derive(Clone, Copy)]
enum ThinkingOut {
    /// `{"type":"disabled"}`.
    Disabled,
    /// `{"type":"adaptive"}`.
    Adaptive,
    /// `{"budget_tokens":n,"type":"enabled"}`.
    Enabled(u32),
}

/// The `tool_choice` the writer sends: its type word, the named tool, the parallelism flag.
struct ToolChoiceOut<'a> {
    kind: &'static str,
    name: Option<&'a str>,
    disable_parallel: Option<bool>,
}

/// The request body, written once by the W0 writer: a typed record, members in key order, over the
/// carried rows and the caller's own members (a shared name keeps the caller's value, as when it
/// was inserted last). Content blocks, messages and tools are written by the W0 writer section by
/// section in the order their drops are noted, each section then copied into the record at its
/// key; the output schema is still the codec's tree, written in place as a member.
fn write_request(
    req: &crate::codec::ir::IrRequest,
    caps: &LaneCaps,
    shaping: Option<Shaping<'_>>,
    sink: &mut Vec<u8>,
) -> Result<(), IrError> {
    use crate::codec::json::write_into;
    use crate::codec::wire::{Arr, Clash, Obj};

    validate_tool_inputs(&req.system)?;
    for message in &req.messages {
        validate_tool_inputs(&message.content)?;
    }
    crate::codec::logprob_wire::drop_unrepresentable_ask(req, "anthropic", false);

    // system: the request's system blocks, then those of every system-role message.
    let mut system = Vec::new();
    let mut list = Arr::open(&mut system);
    for (index, block) in req.system.iter().enumerate() {
        crate::codec::drops::with_block_origin(req.block_origins.system.get(index), || {
            put_block(list.item(), block);
        });
    }
    for (message_index, msg) in req.messages.iter().enumerate() {
        let message_origins = req
            .block_origins
            .messages
            .get(message_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        if msg.role == crate::codec::ir::IrRole::System {
            for (index, block) in msg.content.iter().enumerate() {
                crate::codec::drops::with_block_origin(message_origins.get(index), || {
                    put_block(list.item(), block);
                });
            }
        }
    }
    let any_system = !list.is_empty();
    list.close();

    let unmodeled_sentinel: &[serde_json::Value] = req
        .extra
        .get(ANTHROPIC_UNMODELED_BLOCKS_SENTINEL)
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let stash = index_stash(unmodeled_sentinel);
    let mut messages = Vec::new();
    let mut list = Arr::open(&mut messages);
    for (m, msg) in req.messages.iter().enumerate() {
        if msg.role == crate::codec::ir::IrRole::System {
            continue;
        }
        put_message(
            list.item(),
            msg,
            stash.get(&m),
            req.block_origins
                .messages
                .get(m)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        );
    }
    list.close();

    crate::codec::dialect::warn_dropped(
        req.hosted_tools.iter().map(|h| h.kind_str()),
        &super::map::DROP_WARN,
    );
    let mut tools = Vec::new();
    let mut list = Arr::open(&mut tools);
    for tool in req.tools.iter().filter(|t| {
        t.hosted.is_some()
            || req
                .allowed_tools
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&t.name))
    }) {
        put_tool(&mut list, tool);
    }
    let any_tool = !list.is_empty();
    list.close();

    let mut tool_choice = None;
    if let Some(tc) = &req.tool_choice {
        if !any_tool {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOL_CHOICE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping tool_choice on Anthropic egress: Anthropic rejects a tool_choice with \
                 no tools array (likely because the hosted tools that carried it were stripped \
                 on the cross-protocol seam)"
            );
        } else {
            let (kind, name) = anthropic_tool_choice(tc);
            let disable_parallel = req
                .parallel_tool_calls
                .filter(|_| kind != keys::NONE_WORD)
                .map(|parallel| !parallel);
            tool_choice = Some(ToolChoiceOut {
                kind,
                name,
                disable_parallel,
            });
        }
    } else if let Some(parallel) = req.parallel_tool_calls {
        if any_tool {
            tool_choice = Some(ToolChoiceOut {
                kind: keys::AUTO,
                name: None,
                disable_parallel: Some(!parallel),
            });
        }
    }

    // A JSON output mode rides native `output_config.format` only on a lane that declares
    // `native_structured_output` and only with a schema (the Messages API has no schema-less
    // JSON mode). Every other one is REFUSED, never dropped into a 200 of free prose.
    let mut format_schema = None;
    if let Some(rf) = req.response_format.as_ref().filter(|rf| rf.json) {
        if !caps.native_structured_output {
            return Err(json_output_refused(JSON_OUTPUT_NOT_NATIVE));
        }
        let Some(mut schema) = rf
            .schema
            .as_ref()
            .map(crate::codec::ir::IrJson::tree)
            .and_then(legacy::to_contract)
        else {
            return Err(json_output_refused(JSON_OUTPUT_WITHOUT_SCHEMA));
        };
        if close_object_schemas(&mut schema) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::RESPONSE_FORMAT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "replacing explicit additionalProperties in the response schema with false. \
                 Anthropic structured outputs require closed objects"
            );
        }

        if let (Some(desc), Some(obj)) = (&rf.description, schema.as_object_mut()) {
            obj.entry(keys::DESCRIPTION)
                .or_insert_with(|| Value::from(desc.as_str()));
        }
        format_schema = Some(schema);
    }

    let mut thinking = None;
    let mut effort_word = None;
    match req.reasoning {
        Some(crate::codec::ir::IrReasoningAsk::Off) if caps.thinking_always_on => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::REASONING,
                &crate::codec::diagnostics::IR_DROP_REASONING,
                [],
                "omitting reasoning OFF on Anthropic egress: this lane's model cannot switch \
                 thinking off (thinking_always_on) and rejects thinking.type \"disabled\""
            );
        }
        Some(crate::codec::ir::IrReasoningAsk::Off) => thinking = Some(ThinkingOut::Disabled),
        Some(crate::codec::ir::IrReasoningAsk::Effort(effort))
            if caps.anthropic_adaptive_thinking =>
        {
            thinking = Some(ThinkingOut::Adaptive);
            effort_word = Some(anthropic_effort_word(effort));
        }
        Some(crate::codec::ir::IrReasoningAsk::Dynamic) if caps.anthropic_adaptive_thinking => {
            thinking = Some(ThinkingOut::Adaptive);
        }

        Some(crate::codec::ir::IrReasoningAsk::Dynamic) => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::REASONING,
                &crate::codec::diagnostics::IR_DROP_REASONING,
                [],
                "dropping a \"model decides\" reasoning ask on Anthropic egress: this lane does \
                 not declare adaptive thinking and budget_tokens has no dynamic form"
            );
        }

        Some(ask) => {
            let table = req
                .reasoning_budgets
                .unwrap_or(crate::codec::ir::REASONING_BUDGET_DEFAULTS);

            if let Some(want) = ask.to_budget(table) {
                let cap = req.max_tokens.map(|mt| mt.saturating_sub(1024));
                let budget = cap.map_or(want, |c| want.min(c));
                if budget >= 1024 {
                    if budget != want {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::REASONING,
                            &crate::codec::diagnostics::IR_DROP_REASONING,
                            [requested_budget = want, clamped_budget = budget, max_tokens = ?req.max_tokens, ],
                            "thinking budget clamped to fit under max_tokens");
                    }
                    thinking = Some(ThinkingOut::Enabled(budget));
                } else {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::REASONING,
                        &crate::codec::diagnostics::IR_DROP_REASONING,
                        [max_tokens = ?req.max_tokens, ],
                        "dropping reasoning ask on Anthropic egress: max_tokens leaves no room for \
                         the 1024-token thinking minimum");
                }
            }
        }
        None => {}
    }
    let thinking_emitted = !matches!(thinking, None | Some(ThinkingOut::Disabled));
    if thinking_emitted {
        if let Some(tc) = tool_choice
            .as_mut()
            .filter(|tc| tc.kind == keys::ANY || tc.kind == keys::TOOL)
        {
            let ty = Some(tc.kind);
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOL_CHOICE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [tool_choice = ?ty, ],
                "downgrading forced/targeted tool_choice to 'auto' on Anthropic egress: \
                 not compatible with thinking");
            tc.kind = keys::AUTO;
            tc.name = None;
        }
    }

    // The carried rows, then the caller's unknown members over them.
    let mut scratch = crate::codec::wire::Scratch::default();
    let mut rest = crate::codec::json::Extra::new();
    crate::codec::carry::write_fields_split(
        super::map::REQUEST,
        req,
        crate::codec::carry::Egress {
            thinking: thinking_emitted,
        },
        &mut rest,
        None,
        &mut scratch,
    );
    crate::codec::carry::warn_drops(
        super::map::REQUEST,
        super::map::CONTROLS,
        Some(&super::map::DROP_WARN),
        req,
    );
    for (key, value) in &req.extra {
        if key == ANTHROPIC_UNMODELED_BLOCKS_SENTINEL {
            continue;
        }
        rest.insert(
            std::borrow::Cow::Owned(key.clone()),
            legacy::raw(value, &mut scratch),
        );
    }

    // The router's shaping of the body, applied to the pass-through members before they are written
    // (the tree pipeline applied it to the parsed body: shim keys removed, `model` set, then the
    // `path_base` reshape drops `model` and adds `anthropic_version`).
    if let Some(shaping) = shaping {
        for dialect in crate::codec::DIALECTS {
            if let Some(key) = dialect.decl.array_stream_shim_key {
                rest.remove(key);
            }
        }
        if let Some(model) = shaping.model {
            rest.insert(
                std::borrow::Cow::Borrowed(keys::MODEL),
                crate::codec::json::RawJson::string(model),
            );
        }
        if shaping.path_base {
            rest.remove(keys::MODEL);
            rest.insert(
                std::borrow::Cow::Borrowed("anthropic_version"),
                crate::codec::json::RawJson::string(VERTEX_ANTHROPIC_VERSION),
            );
        }
    }

    let mut obj = Obj::open_over_extra(sink, &rest, &[], Clash::RestWins);
    if let Some(max_tokens) = req.max_tokens {
        obj.u64(keys::MAX_TOKENS, u64::from(max_tokens));
    }
    if let Some(out) = obj.key(keys::MESSAGES) {
        out.extend_from_slice(&messages);
    }
    if let Some(user) = &req.user {
        if let Some(mut metadata) = obj.obj(keys::METADATA) {
            metadata.str(super::USER_ID, user);
            metadata.close();
        }
    }
    if effort_word.is_some() || format_schema.is_some() {
        if let Some(mut config) = obj.obj(keys::OUTPUT_CONFIG) {
            if let Some(effort) = effort_word {
                config.str(keys::EFFORT, effort);
            }
            if let Some(schema) = &format_schema {
                if let Some(mut format) = config.obj(keys::FORMAT) {
                    if let Some(out) = format.key(keys::SCHEMA) {
                        write_into(out, schema);
                    }
                    format.str(keys::TYPE, OUTPUT_FORMAT_JSON_SCHEMA);
                    format.close();
                }
            }
            config.close();
        }
    }
    obj.bool(keys::STREAM, req.stream);
    if any_system {
        if let Some(out) = obj.key(keys::SYSTEM) {
            out.extend_from_slice(&system);
        }
    }
    if let Some(thinking) = thinking {
        if let Some(mut config) = obj.obj(keys::THINKING) {
            match thinking {
                ThinkingOut::Disabled => config.str(keys::TYPE, THINKING_TYPE_DISABLED),
                ThinkingOut::Adaptive => config.str(keys::TYPE, THINKING_TYPE_ADAPTIVE),
                ThinkingOut::Enabled(budget) => {
                    config.u64(keys::BUDGET_TOKENS, u64::from(budget));
                    config.str(keys::TYPE, keys::ENABLED);
                }
            }
            config.close();
        }
    }
    if let Some(tc) = &tool_choice {
        if let Some(mut choice) = obj.obj(keys::TOOL_CHOICE) {
            if let Some(disable) = tc.disable_parallel {
                choice.bool(super::DISABLE_PARALLEL_TOOL_USE, disable);
            }
            if let Some(name) = tc.name {
                choice.str(keys::NAME, name);
            }
            choice.str(keys::TYPE, tc.kind);
            choice.close();
        }
    }
    if any_tool {
        if let Some(out) = obj.key(keys::TOOLS) {
            out.extend_from_slice(&tools);
        }
    }
    obj.close();
    Ok(())
}

fn invalid_tool_input() -> IrError {
    IrError {
        class: StatusClass::ServerError,
        provider_signal: Some(INVALID_TOOL_INPUT.into()),
        retry_after: None,
    }
}

/// A JSON output mode on an Anthropic lane that does not declare native structured outputs.
const JSON_OUTPUT_NOT_NATIVE: &str =
    "JSON output mode is not supported on this Anthropic lane: it \
     does not declare native_structured_output; declare it for a model that supports structured \
     outputs, or route to a lane that does";

/// A JSON output mode without a schema, on any Anthropic lane.
const JSON_OUTPUT_WITHOUT_SCHEMA: &str = "JSON output mode without a schema is not supported on \
     Anthropic: the Messages API has structured outputs only with a JSON schema; send the request \
     with a JSON schema";

/// The refusal of a JSON output mode the Anthropic lane cannot carry: the caller's 400
/// `invalid_request` carries `reason` (`EgressWire::Unrepresentable`).
fn json_output_refused(reason: &'static str) -> IrError {
    IrError {
        class: StatusClass::ClientError,
        provider_signal: Some(reason.into()),
        retry_after: None,
    }
}

fn validate_tool_inputs(blocks: &[crate::codec::ir::IrBlock]) -> Result<(), IrError> {
    for block in blocks {
        match block {
            crate::codec::ir::IrBlock::ToolUse { input, .. }
                if !input.canon().raw().is_object() =>
            {
                return Err(invalid_tool_input());
            }
            crate::codec::ir::IrBlock::ToolResult { content, .. } => validate_tool_inputs(content)?,
            _ => {}
        }
    }
    Ok(())
}

/// The nine `error.type` tokens of Anthropic's published ErrorResponse.
fn is_error_type_token(s: &str) -> bool {
    [
        ERR_TYPE_API_ERROR,
        ERR_TYPE_AUTHENTICATION,
        ERR_TYPE_BILLING,
        ERR_TYPE_INVALID_REQUEST,
        ERR_TYPE_NOT_FOUND,
        ERR_TYPE_OVERLOADED,
        ERR_TYPE_PERMISSION,
        ERR_TYPE_RATE_LIMIT,
        ERR_TYPE_TIMEOUT,
    ]
    .contains(&s)
}

/// The Anthropic `error.type` for an error class, when the provider named no type of its own.
fn class_error_type(class: busbar_plugin_sdk::upstream::StatusClass) -> &'static str {
    use busbar_plugin_sdk::upstream::StatusClass as C;
    match class {
        C::RateLimit => ERR_TYPE_RATE_LIMIT,
        C::Overloaded => ERR_TYPE_OVERLOADED,
        C::Timeout => ERR_TYPE_TIMEOUT,
        C::Auth => ERR_TYPE_AUTHENTICATION,
        C::Billing => ERR_TYPE_BILLING,
        C::ClientError | C::ContextLength => ERR_TYPE_INVALID_REQUEST,
        C::ServerError | C::Network => ERR_TYPE_API_ERROR,
    }
}

/// What the writer's request shaping asks of the body: the lane's wire `model` (when the far end
/// reads it from the body) and the Vertex `path_base` reshape.
#[derive(Clone, Copy)]
struct Shaping<'a> {
    model: Option<&'a str>,
    path_base: bool,
}

/// The Vertex `anthropic_version` member the `path_base` reshape adds.
const VERTEX_ANTHROPIC_VERSION: &str = "vertex-2023-10-16";

/// The `error.type` a failure becomes: the overloaded statuses win, else the kind picks it.
fn error_type_for(status: u16, kind: &str) -> &str {
    if status == STATUS_OVERLOADED || status == STATUS_ANTHROPIC_OVERLOADED {
        return ERR_TYPE_OVERLOADED;
    }
    match kind {
        "invalid_request" | "bad_request" => ERR_TYPE_INVALID_REQUEST,
        "authentication" | keys::UNAUTHORIZED => ERR_TYPE_AUTHENTICATION,
        "permission" | "forbidden" => ERR_TYPE_PERMISSION,
        "not_found" => ERR_TYPE_NOT_FOUND,
        ERR_TYPE_REQUEST_TOO_LARGE | "payload_too_large" => ERR_TYPE_REQUEST_TOO_LARGE,
        "rate_limit" | "too_many_requests" => ERR_TYPE_RATE_LIMIT,

        crate::codec::protocol::KIND_INSUFFICIENT_QUOTA | "quota_exceeded" => ERR_TYPE_BILLING,

        crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH
        | crate::codec::protocol::DISPOSITION_CONTEXT_LENGTH => ERR_TYPE_INVALID_REQUEST,
        crate::codec::protocol::KIND_OVERLOADED => ERR_TYPE_OVERLOADED,
        crate::codec::framework::KIND_TIMEOUT => ERR_TYPE_TIMEOUT,
        ERR_TYPE_API_ERROR | crate::codec::framework::KIND_SERVER_ERROR | "internal" => {
            ERR_TYPE_API_ERROR
        }

        other => other,
    }
}

/// The error a request body that did not encode is refused with.
fn request_encoding_failed() -> IrError {
    IrError {
        class: StatusClass::ClientError,
        provider_signal: Some("request encoding failed".into()),
        retry_after: None,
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
