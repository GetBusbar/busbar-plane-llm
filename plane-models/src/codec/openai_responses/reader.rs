use super::*;
use crate::codec::dialect::ir_parse_error;
use crate::codec::ir_encode::{synth_response_tool_call_id, tool_input_from_arguments};
use crate::codec::wire::{Raw, Str};
use serde_json::Value as EventValue;

/// Preserve the legacy item index for the first part and reserve a disjoint, bounded
/// range for subsequent parts. Never clamp distinct malformed wire identities together.
/// Allocate an emitted part identity, bounded like a wire index.
fn part_index_at(
    output: usize,
    content: usize,
    state: &mut crate::codec::ir::StreamDecodeState,
) -> Option<usize> {
    if output > MAX_OUTPUT_INDEX || content > MAX_OUTPUT_INDEX {
        return None;
    }
    if let Some(&index) = state.responses_parts.get(&(output, content)) {
        return Some(index);
    }
    if state.responses_parts.len() >= MAX_OPEN_TOOLS {
        return None;
    }
    let index = if content == 0 {
        output
    } else {
        MAX_OUTPUT_INDEX + 1 + state.responses_parts.len()
    };
    state.responses_parts.insert((output, content), index);
    Some(index)
}

fn stream_signature(item: &EventValue) -> Option<&str> {
    item.get(ENCRYPTED_CONTENT)?
        .as_str()
        .filter(|s| !s.is_empty())
}

fn wire_index(data: &EventValue, key: &str) -> Option<usize> {
    let value = match data.get(key) {
        None => return None,
        Some(value) => value.as_u64()?,
    };
    (value <= MAX_OUTPUT_INDEX as u64).then_some(value as usize)
}

fn invalid_stream_index() -> IrStreamEvent {
    // TODO(cold): IrError owns its signal as a String.
    let provider_signal = Some("invalid_response_index".to_string());
    IrStreamEvent::Error(IrError {
        class: StatusClass::ServerError,
        provider_signal,
        retry_after: None,
    })
}

fn stream_payload_error() -> IrStreamEvent {
    IrStreamEvent::Error(IrError {
        class: StatusClass::ServerError,
        provider_signal: Some("invalid_response_snapshot".to_string()),
        retry_after: None,
    })
}

// Constant-space incremental fingerprint of the emitted UTF-8 bytes.
fn text_fingerprint(hash: u64, text: &str) -> u64 {
    text.bytes().fold(hash, |h, byte| {
        (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}
fn snapshot_suffix<'a>(text: &'a str, seen: (usize, u64), snapshot: bool) -> Option<&'a str> {
    if !snapshot {
        return Some(text);
    }
    let prefix = text.get(..seen.0)?;
    (text_fingerprint(0, prefix) == seen.1).then(|| &text[seen.0..])
}
fn stream_annotation(a: &EventValue) -> Option<crate::codec::ir::IrCitation> {
    let kind = a.get(keys::TYPE)?.as_str()?;
    let text = |value: &EventValue, key: &str| {
        value
            .get(key)
            .and_then(EventValue::as_str)
            .map(String::from)
    };
    if kind == "url_citation" {
        let citation = a.get("url_citation").unwrap_or(a);
        let url = text(citation, "url").filter(|s| !s.is_empty())?;
        let (start_index, end_index) = match (
            citation.get("start_index").and_then(EventValue::as_i64),
            citation.get("end_index").and_then(EventValue::as_i64),
        ) {
            (Some(s), Some(e)) if s >= 0 && e >= s => (Some(s), Some(e)),
            _ => (None, None),
        };
        Some(crate::codec::ir::IrCitation {
            kind: Some("web_search_result_location".to_string()),
            url: Some(url),
            title: text(citation, "title").filter(|s| !s.is_empty()),
            start_index,
            end_index,
            ..Default::default()
        })
    } else if [FILE_CITATION, CONTAINER_FILE_CITATION, FILE_PATH].contains(&kind) {
        Some(crate::codec::ir::IrCitation {
            kind: Some(kind.to_string()),
            file: Some(crate::codec::ir::IrFileLocation {
                file_id: text(a, keys::FILE_ID),
                filename: text(a, keys::FILENAME),
                index: a.get(keys::INDEX).and_then(EventValue::as_i64),
            }),
            raw: Some(a.clone()),
            ..Default::default()
        })
    } else {
        None
    }
}

fn start_reasoning(
    output: usize,
    summary: bool,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) -> Option<usize> {
    if output > MAX_OUTPUT_INDEX {
        out.push(invalid_stream_index());
        return None;
    }
    if state.responses_closed_items.contains(&output) {
        return None;
    }
    if let Some(&index) = state.responses_reasoning.get(&(output, summary)) {
        return Some(index);
    }
    if state
        .responses_kinds
        .get(&output)
        .is_some_and(|kind| !matches!(kind, crate::codec::ir::IrBlockMeta::Thinking { .. }))
    {
        out.push(stream_payload_error());
        return None;
    }
    if state.open_tools.len() >= MAX_OPEN_TOOLS {
        out.push(invalid_stream_index());
        return None;
    }
    // Message-part identities occupy 0..256; a second reasoning kind gets 256..384.
    let index = if state.responses_reasoning.contains_key(&(output, !summary)) {
        2 * (MAX_OUTPUT_INDEX + 1) + output
    } else {
        output
    };
    let from_header = state.responses_reasoning_headers.contains(&output);
    let kind = if summary {
        crate::codec::ir::IrThinkingKind::Summary
    } else {
        crate::codec::ir::IrThinkingKind::Full
    };
    let meta = crate::codec::ir::IrBlockMeta::Thinking { kind: Some(kind) };
    let source = if from_header {
        &origin::STREAM_REASONING
    } else if summary {
        &origin::STREAM_REASONING_SUMMARY
    } else {
        &origin::STREAM_REASONING_TEXT
    };
    state.responses_reasoning.insert((output, summary), index);
    state.responses_kinds.insert(index, meta.clone());
    state.open_tools.insert(index);
    state
        .block_origins
        .insert(index, crate::codec::ir::IrBlockOrigin::at(source));
    out.push(IrStreamEvent::BlockStart {
        index,
        block: meta,
        refusal: false,
    });
    Some(index)
}

fn emit_reasoning(
    output: usize,
    summary: bool,
    part: usize,
    text: &str,
    snapshot: bool,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.responses_closed_items.contains(&output) {
        return;
    }
    if part > MAX_OUTPUT_INDEX {
        out.push(invalid_stream_index());
        return;
    }
    let key = (output, summary, part);
    let seen = state
        .responses_reasoning_parts
        .get(&key)
        .copied()
        .unwrap_or_default();
    let Some(delta) = snapshot_suffix(text, seen, snapshot) else {
        out.push(stream_payload_error());
        return;
    };
    if delta.is_empty() {
        return;
    }
    // Once a later part has emitted bytes, appending an earlier part's unseen
    // suffix would reorder the provider's reasoning. Reject that contradictory
    // snapshot rather than silently concatenate it after the later part.
    if state
        .responses_reasoning_parts
        .range((output, summary, part.saturating_add(1))..=(output, summary, usize::MAX))
        .next()
        .is_some()
    {
        out.push(stream_payload_error());
        return;
    }
    if !state.responses_reasoning_parts.contains_key(&key)
        && state.responses_reasoning_parts.len() >= MAX_OPEN_TOOLS
    {
        out.push(invalid_stream_index());
        return;
    }
    let Some(index) = start_reasoning(output, summary, state, out) else {
        return;
    };
    state
        .responses_reasoning_parts
        .insert(key, (seen.0 + delta.len(), text_fingerprint(seen.1, delta)));
    out.push(IrStreamEvent::BlockDelta {
        index,
        delta: crate::codec::ir::IrDelta::ThinkingDelta(delta.to_string()),
    });
}

fn reconcile_reasoning_item(
    output: usize,
    item: &EventValue,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if output > MAX_OUTPUT_INDEX {
        out.push(invalid_stream_index());
        return;
    }
    if state.responses_closed_items.contains(&output) {
        return;
    }
    for (summary, field, expected_type) in [
        (false, keys::CONTENT, CONTENT_TYPE_REASONING_TEXT),
        (true, SUMMARY, SUMMARY_TEXT),
    ] {
        if let Some(parts) = item.get(field).and_then(EventValue::as_array) {
            for (part_index, part) in parts.iter().enumerate() {
                if part
                    .get(keys::TYPE)
                    .and_then(EventValue::as_str)
                    .is_none_or(|kind| kind == expected_type)
                {
                    if let Some(text) = part.get(keys::TEXT).and_then(EventValue::as_str) {
                        emit_reasoning(output, summary, part_index, text, true, state, out);
                    }
                }
            }
        }
    }
    if let Some(signature) = stream_signature(item) {
        // The encrypted item belongs to full reasoning when both forms are present.
        let index = state
            .responses_reasoning
            .get(&(output, false))
            .or_else(|| state.responses_reasoning.get(&(output, true)))
            .copied();
        let index = index.or_else(|| start_reasoning(output, false, state, out));
        if let Some(index) = index {
            out.push(IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::SignatureDelta(signature.to_string()),
            });
        }
    }
}

fn close_reasoning_item(
    output: usize,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if output > MAX_OUTPUT_INDEX {
        return;
    }
    for summary in [false, true] {
        if let Some(&index) = state.responses_reasoning.get(&(output, summary)) {
            if state.open_tools.remove(&index) {
                state.responses_closed.insert(index);
                out.push(IrStreamEvent::BlockStop { index });
            }
        }
    }
    state.responses_closed_items.insert(output);
}

fn emit_text(
    index: usize,
    text: &str,
    snapshot: bool,
    refusal: bool,
    source: &'static crate::codec::ir::IrBlockSource,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.responses_closed.contains(&index) || state.open_tools.contains(&index) {
        return;
    }
    if let Some(kind) = state.responses_kinds.get(&index) {
        if *kind != crate::codec::ir::IrBlockMeta::Text
            || state.tool_ir_index.contains_key(&index) != refusal
        {
            out.push(stream_payload_error());
            return;
        }
    }
    let seen = state
        .responses_text
        .get(&index)
        .copied()
        .unwrap_or_default();
    let Some(delta) = snapshot_suffix(text, seen, snapshot) else {
        out.push(stream_payload_error());
        return;
    };
    if delta.is_empty() {
        return;
    }
    let key = index + TEXT_INDEX_KEY_OFFSET;
    if !state.open_tools.contains(&key) {
        if state.open_tools.len() >= MAX_OPEN_TOOLS {
            out.push(invalid_stream_index());
            return;
        }
        state.open_tools.insert(key);
        state
            .responses_kinds
            .insert(index, crate::codec::ir::IrBlockMeta::Text);
        state
            .block_origins
            .insert(index, crate::codec::ir::IrBlockOrigin::at(source));
        out.push(IrStreamEvent::BlockStart {
            index,
            block: crate::codec::ir::IrBlockMeta::Text,
            refusal,
        });
    }
    if refusal {
        state.refusal_seen = true;
        state.tool_ir_index.insert(index, index);
    }
    state.responses_text.insert(
        index,
        (seen.0 + delta.len(), text_fingerprint(seen.1, delta)),
    );
    out.push(IrStreamEvent::BlockDelta {
        index,
        delta: crate::codec::ir::IrDelta::TextDelta(delta.to_string()),
    });
}

fn emit_refusal_text(
    index: usize,
    text: &str,
    snapshot: bool,
    source: &'static crate::codec::ir::IrBlockSource,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    emit_text(index, text, snapshot, true, source, state, out);
}

fn emit_text_metadata(
    index: usize,
    data: &EventValue,
    snapshot: bool,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if !state.open_tools.contains(&(index + TEXT_INDEX_KEY_OFFSET)) {
        return;
    }
    let lps = crate::codec::logprob_wire::read_logprob_content(data.get(keys::LOGPROBS));
    let seen = state.responses_logprobs.entry(index).or_default();
    let fresh: Vec<_> = lps
        .into_iter()
        .skip(if snapshot { *seen } else { 0 })
        .collect();
    if !fresh.is_empty() {
        *seen += fresh.len();
        out.push(IrStreamEvent::BlockDelta {
            index,
            delta: crate::codec::ir::IrDelta::LogprobsDelta(fresh),
        });
    }
    if let Some(annotations) = data.get("annotations").and_then(EventValue::as_array) {
        let seen = state.responses_citations.entry(index).or_default();
        let citations: Vec<_> = annotations
            .iter()
            .skip(*seen)
            .filter_map(stream_annotation)
            .collect();
        *seen = (*seen).max(annotations.len());
        if !citations.is_empty() {
            out.push(IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
            });
        }
    }
}

fn emit_arguments(
    index: usize,
    text: &str,
    snapshot: bool,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if !state.open_tools.contains(&index) {
        return;
    }
    if !matches!(
        state.responses_kinds.get(&index),
        Some(crate::codec::ir::IrBlockMeta::ToolUse { .. })
    ) {
        out.push(stream_payload_error());
        return;
    }
    let seen = state.responses_text.entry(index).or_default();
    let Some(delta) = snapshot_suffix(text, *seen, snapshot) else {
        out.push(stream_payload_error());
        return;
    };
    if !delta.is_empty() {
        out.push(IrStreamEvent::BlockDelta {
            index,
            delta: crate::codec::ir::IrDelta::InputJsonDelta(delta.to_string()),
        });
        *seen = (seen.0 + delta.len(), text_fingerprint(seen.1, delta));
    }
}

fn reconcile_part(
    output: usize,
    content: usize,
    part: &EventValue,
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.responses_closed_items.contains(&output)
        || state.responses_closed_parts.contains(&(output, content))
    {
        return;
    }
    if !matches!(
        part.get(keys::TYPE).and_then(EventValue::as_str),
        Some("output_text" | "refusal")
    ) {
        return;
    }
    let refusal = part.get(keys::TYPE).and_then(EventValue::as_str) == Some(keys::REFUSAL);
    let field = if refusal { keys::REFUSAL } else { keys::TEXT };
    let text = part.get(field).and_then(EventValue::as_str).unwrap_or("");
    if text.is_empty() && !state.responses_parts.contains_key(&(output, content)) {
        return;
    }
    let Some(index) = part_index_at(output, content, state) else {
        out.push(invalid_stream_index());
        return;
    };
    emit_text(
        index,
        text,
        true,
        refusal,
        if refusal {
            &origin::STREAM_REFUSAL_DONE
        } else {
            &origin::STREAM_TEXT
        },
        state,
        out,
    );
    emit_text_metadata(index, part, true, state, out);
}

fn stop_response_block(
    out: &mut Vec<IrStreamEvent>,
    state: &mut crate::codec::ir::StreamDecodeState,
    index: usize,
    incomplete_tool: bool,
) {
    if incomplete_tool {
        state.responses_incomplete_tools.insert(index);
    }
    out.push(IrStreamEvent::BlockStop { index });
}

fn close_open_blocks(
    out: &mut Vec<IrStreamEvent>,
    state: &mut crate::codec::ir::StreamDecodeState,
    incomplete: bool,
) {
    // The open set is ordered, so its plain keys and its text keys (offset) are each ascending:
    // merge the two runs in place for the ascending, de-duplicated block indices.
    let open = std::mem::take(&mut state.open_tools);
    let mut plain = open.range(..TEXT_INDEX_KEY_OFFSET).copied().peekable();
    let mut text = open
        .range(TEXT_INDEX_KEY_OFFSET..)
        .map(|&key| key - TEXT_INDEX_KEY_OFFSET)
        .peekable();
    let mut last = None;
    loop {
        let index = match (plain.peek(), text.peek()) {
            (Some(&p), Some(&t)) if p <= t => plain.next(),
            (Some(_), Some(_)) | (None, Some(_)) => text.next(),
            (Some(_), None) => plain.next(),
            (None, None) => None,
        };
        let Some(index) = index else {
            break;
        };
        if last == Some(index) {
            continue;
        }
        last = Some(index);
        state.responses_closed.insert(index);
        let unfinished_tool = incomplete
            && matches!(
                state.responses_kinds.get(&index),
                Some(crate::codec::ir::IrBlockMeta::ToolUse { .. })
            );
        stop_response_block(out, state, index, unfinished_tool);
    }
}

/// What a translate attempt cannot carry from this dialect (`codec::drops`).
static GRAMMAR: crate::codec::drops::Grammar = crate::codec::drops::Grammar {
    request_map: super::map::REQUEST,
    parked: super::PARKED,
    request_blocks: super::REQUEST_BLOCKS,
    response_blocks: super::RESPONSE_BLOCKS,
    response_carried: Some(crate::codec::drops::Carried {
        map: super::map::RESPONSE_PATHS,
        code: super::RESPONSE_CODE,
        drops: super::RESPONSE_DROPS,
        defaults: super::ANSWER_DEFAULTS,
        reroot: None,
    }),
    stream_carried: Some(crate::codec::drops::Carried {
        map: super::map::STREAM_PATHS,
        code: super::STREAM_CODE,
        drops: super::STREAM_DROPS,
        defaults: super::ANSWER_DEFAULTS,
        reroot: Some(super::STREAM_REROOT),
    }),
    stream_keyed_by_event: false,
    block_kinds: super::IR_BLOCK_KINDS,
    request_code_names: super::REQUEST_CODE_NAMES,
};

impl ProtocolReader for ResponsesReader {
    fn recover_response_usage(
        &self,
        body: &serde_json::Value,
    ) -> Option<busbar_contract::billing::TokenUsage> {
        let usage = body.get(keys::USAGE);
        if usage.is_none() && body.get("tool_usage").is_none() && body.get("output").is_none() {
            return None;
        }

        let measured = super::read_responses_usage(usage, Some(body)).ok()?;
        (usage.is_some_and(|value| !value.is_null())
            || measured
                .detail
                .exact_counts
                .as_ref()
                .is_some_and(|counts| !counts.is_empty())
            || !measured.detail.refused_counts.is_empty())
        .then(|| measured.to_token_usage())
    }

    fn recover_truncated_usage(&self, tail: &[u8]) -> Option<busbar_contract::billing::TokenUsage> {
        let usage = super::super::usage_tail::isolate_tail_usage_object(tail, b"\"usage\"");
        let tool_usage =
            super::super::usage_tail::isolate_tail_usage_object(tail, b"\"tool_usage\"");
        if usage.is_none() && tool_usage.is_none() {
            return None;
        }
        let mut response = serde_json::Map::new();
        if let Some(tool_usage) = tool_usage {
            response.insert("tool_usage".into(), tool_usage);
        }
        Some(
            super::read_responses_usage(usage.as_ref(), Some(&serde_json::Value::Object(response)))
                .ok()?
                .to_token_usage(),
        )
    }

    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        // The far end's error body read where it lies: two strings, no tree.
        let [code, kind] = crate::codec::wire::document(body)
            .ok()
            .and_then(|json| json.member(keys::ERROR_WORD))
            .filter(|error| error.is_object())
            .map_or([None, None], |error| error.pick([keys::CODE, keys::TYPE]));
        let string_of = |v: Option<Raw<'_>>| v.and_then(Raw::str).map(Str::decode);
        let (provider_code, structured_type) = (string_of(code), string_of(kind));

        let provider_code = provider_code.or_else(|| {
            let oversized_status =
                status == StatusCode::BAD_REQUEST || status == StatusCode::PAYLOAD_TOO_LARGE;
            if !oversized_status {
                return None;
            }
            // TODO(cold): an oversized-request refusal body is lowered once for the prose scan.
            let lower = String::from_utf8_lossy(body).to_lowercase();
            if !crate::codec::dialect::context_length_prose_scan(&lower) {
                return None;
            }
            // TODO(cold): RawUpstreamError owns its provider code as a String.
            let code = crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH.to_string();
            Some(code)
        });

        crate::sdk::upstream::RawUpstreamError {
            http_status: status.as_u16(),
            provider_code,
            structured_type,
            retry_after_secs: None,
        }
    }

    #[cfg(test)]
    fn classify(&self, status: StatusCode, body: &[u8]) -> CanonicalSignal {
        crate::codec::dialect_classify::bearer(status.as_u16(), body)
    }
    fn read_request(
        &self,
        wire: &serde_json::Value,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        // The caller's document read through the plane's tree; `wire` itself goes to the shared carry
        // table that still takes the serde tree (a bridge at that boundary, #13 F4 deletes it).
        let body = legacy::to_contract(wire).ok_or_else(ir_parse_error)?;
        let wire_obj = wire.as_object().ok_or_else(ir_parse_error)?;
        self.request_from(&body, wire_obj)
    }

    fn read_response_events(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        event_type: &str,
        data: &serde_json::Value,
        state: &mut crate::codec::ir::StreamDecodeState,
    ) -> Vec<IrStreamEvent> {
        self.events_from(event_type, data, state)
    }

    fn read_response(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &serde_json::Value,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        self.answer_from(&legacy::to_contract(body).ok_or_else(ir_parse_error)?, body)
    }

    /// IR-18: a reasoning item's `encrypted_content` on the Responses wire is OpenAI-minted.
    fn stream_signature_origin(
        &self,
        _state: &crate::codec::ir::StreamDecodeState,
    ) -> Option<crate::codec::ir::IrSignatureOrigin> {
        Some(crate::codec::ir::IrSignatureOrigin::OpenAi)
    }

    /// Aggregate usage and failures ride terminal events; completed-call facts also ride item
    /// and tool completion events. The reader reads the
    /// event name, never the payload's `type`.
    fn same_proto_reads(&self, event_type: &str, _payload: &[u8]) -> bool {
        matches!(
            event_type,
            EVT_RESPONSE_COMPLETED
                | EVT_RESPONSE_FAILED
                | EVT_RESPONSE_INCOMPLETE
                | "error"
                | EVT_OUTPUT_ITEM_ADDED
                | EVT_OUTPUT_ITEM_DONE
                | "response.image_generation_call.completed"
                | "response.code_interpreter_call.completed"
        )
    }

    fn clone_box(&self) -> Box<dyn ProtocolReader> {
        Box::new(self.clone())
    }

    fn grammar(&self) -> &'static crate::codec::drops::Grammar {
        &GRAMMAR
    }
}

impl ResponsesReader {
    /// A request read from the plane's tree of the caller's document (the trait's `read_request`).
    fn request_from(
        &self,
        body: &Value,
        wire_obj: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        if !body.is_object() {
            return Err(ir_parse_error());
        }
        let obj = body;

        if obj.as_object().is_some_and(|members| members.is_empty()) {
            return Err(ir_parse_error());
        }

        if obj
            .get(PREVIOUS_RESPONSE_ID)
            .is_some_and(|v| !v.is_null() && !v.is_str())
        {
            return Err(ir_parse_error());
        }
        if obj
            .get(FIELD_STORE)
            .is_some_and(|v| !v.is_null() && !v.is_boolean())
        {
            return Err(ir_parse_error());
        }

        // The IR's unknown top-level members retain their original serde values until #13 F4.
        let mut extra = crate::codec::ir::IrRequest::default().extra;
        let mut system_blocks: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();

        let mut system_turns_folded: usize = 0;

        let mut system_folds: Vec<crate::codec::ir::IrSystemFold> = Vec::new();

        let (mut saw_system, mut saw_developer, mut saw_instructions) = (false, false, false);

        if let Some(instructions) = obj.get(keys::INSTRUCTIONS).and_then(|v| v.as_str()) {
            if !instructions.is_empty() {
                saw_instructions = true;
                system_blocks.push(crate::codec::ir::IrBlock::text(instructions.to_string()));
                block_origins
                    .system
                    .push(crate::codec::ir::IrBlockOrigin::at(&origin::INSTRUCTIONS));
            }
        }

        let mut messages: Vec<crate::codec::ir::IrMessage> = Vec::new();

        if let Some(input_val) = obj.get(keys::INPUT) {
            if !input_val.is_null() && !input_val.is_str() && !input_val.is_array() {
                return Err(ir_parse_error());
            }
            if input_val.is_str() {
                let text = input_val.as_str().unwrap_or("").to_string();
                messages.push(crate::codec::ir::IrMessage {
                    role: crate::codec::ir::IrRole::User,
                    content: vec![crate::codec::ir::IrBlock::Text {
                        text,
                        cache_control: None,
                        citations: Vec::new(),
                        refusal: false,
                    }],
                });
                block_origins
                    .messages
                    .push(vec![crate::codec::ir::IrBlockOrigin::at(
                        &origin::INPUT_STRING,
                    )]);
            } else if let Some(arr) = input_val.as_array() {
                for (item_index, item) in arr.iter().enumerate() {
                    match item.get(keys::TYPE).and_then(|t| t.as_str()) {
                        Some(CONTENT_TYPE_INPUT_TEXT) => {
                            let text = item
                                .get(keys::TEXT)
                                .and_then(|t| t.as_str())
                                .unwrap_or("")
                                .to_string();
                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::User,
                                content: vec![crate::codec::ir::IrBlock::Text {
                                    text,
                                    cache_control: None,
                                    citations: Vec::new(),
                                    refusal: false,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin::at(
                                    &origin::INPUT_TEXT,
                                )]);
                        }
                        Some(INPUT_IMAGE) => {
                            if let Some(block) = responses_input_image_block(item) {
                                messages.push(crate::codec::ir::IrMessage {
                                    role: crate::codec::ir::IrRole::User,
                                    content: vec![block],
                                });
                                block_origins.messages.push(vec![
                                    crate::codec::ir::IrBlockOrigin::at(&origin::INPUT_IMAGE_ITEM),
                                ]);
                            }
                        }
                        Some(CONTENT_TYPE_OUTPUT_TEXT) => {
                            let text = item
                                .get(keys::TEXT)
                                .and_then(|t| t.as_str())
                                .unwrap_or("")
                                .to_string();

                            let mut citations = item
                                .get(keys::ANNOTATIONS)
                                .map(super::url_annotations)
                                .unwrap_or_default();
                            citations
                                .extend(super::read_file_annotations(item.get(keys::ANNOTATIONS)));
                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::Assistant,
                                content: vec![crate::codec::ir::IrBlock::Text {
                                    text,
                                    cache_control: None,
                                    citations,
                                    refusal: false,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin::at(
                                    &origin::OUTPUT_TEXT_INPUT,
                                )]);
                        }
                        Some(ITEM_TYPE_FUNCTION_CALL) => {
                            let call_id = item
                                .get(CALL_ID)
                                .and_then(|c| c.as_str())
                                .filter(|s| !s.is_empty())
                                .ok_or_else(ir_parse_error)?
                                .to_string();
                            let name = item
                                .get(keys::NAME)
                                .and_then(|n| n.as_str())
                                .unwrap_or("")
                                .to_string();

                            let input = tool_input_from_arguments(
                                wire_obj
                                    .get(keys::INPUT)
                                    .and_then(|input| input.get(item_index))
                                    .and_then(|item| item.get(keys::ARGUMENTS)),
                            );

                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::Assistant,
                                content: vec![crate::codec::ir::IrBlock::ToolUse {
                                    id: call_id,
                                    name,
                                    input,
                                    cache_control: None,
                                    thought_signature: None,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin::at(
                                    &origin::FUNCTION_CALL_INPUT,
                                )]);
                        }
                        Some(FUNCTION_CALL_OUTPUT) => {
                            let call_id = item
                                .get(CALL_ID)
                                .and_then(|c| c.as_str())
                                .filter(|id| !id.is_empty())
                                .ok_or_else(ir_parse_error)?
                                .to_string();
                            let output_val = item.get(keys::OUTPUT);
                            let (content_blocks, child_origins) = match output_val {
                                Some(text) if text.is_str() => (
                                    vec![crate::codec::ir::IrBlock::text(
                                        text.as_str().unwrap_or("").to_string(),
                                    )],
                                    vec![crate::codec::ir::IrBlockOrigin::at(
                                        &origin::TOOL_OUTPUT_STRING,
                                    )],
                                ),
                                Some(parts) => match parts.as_array() {
                                    Some(arr) => responses_parts_with_origins(
                                        arr,
                                        origin::PartSite::ToolOutput,
                                    ),
                                    None => return Err(ir_parse_error()),
                                },
                                None => return Err(ir_parse_error()),
                            };

                            messages.push(crate::codec::ir::IrMessage {
                                role: crate::codec::ir::IrRole::Tool,
                                content: vec![crate::codec::ir::IrBlock::ToolResult {
                                    tool_use_id: call_id,
                                    content: content_blocks,
                                    is_error: false,
                                    cache_control: None,
                                }],
                            });
                            block_origins
                                .messages
                                .push(vec![crate::codec::ir::IrBlockOrigin {
                                    source: Some(&origin::FUNCTION_OUTPUT_INPUT),
                                    children: child_origins,
                                }]);
                        }
                        Some(ITEM_TYPE_MESSAGE) => {
                            if let Some(cv) = item.get(keys::CONTENT) {
                                if !cv.is_null() && !cv.is_str() && !cv.is_array() {
                                    return Err(ir_parse_error());
                                }
                            }
                            let role_str =
                                item.get(keys::ROLE).and_then(|r| r.as_str()).unwrap_or("");

                            if role_str == keys::SYSTEM || role_str == keys::DEVELOPER {
                                if !messages.is_empty() {
                                    tracing::warn!(
                                        role = role_str,
                                        "a Responses `{role_str}` item appeared AFTER an earlier \
                                         conversational turn; busbar hoists it to apply from the \
                                         start of the conversation (the IR has no positioned \
                                         system-turn concept), which changes when this instruction \
                                         takes effect relative to the native Responses behavior"
                                    );
                                }
                                system_turns_folded += 1;
                                saw_system |= role_str == keys::SYSTEM;
                                saw_developer |= role_str == keys::DEVELOPER;
                                let blocks_before = system_blocks.len();
                                push_system_content(
                                    &mut system_blocks,
                                    &mut block_origins.system,
                                    item.get(keys::CONTENT),
                                );
                                crate::codec::ir::IrSystemFold::record(
                                    &mut system_folds,
                                    messages.len(),
                                    if role_str == keys::DEVELOPER {
                                        crate::codec::ir::IrSystemRole::Developer
                                    } else {
                                        crate::codec::ir::IrSystemRole::System
                                    },
                                    blocks_before,
                                    system_blocks.len(),
                                );
                                continue;
                            }
                            let role = match role_str {
                                keys::USER => Some(crate::codec::ir::IrRole::User),
                                keys::ASSISTANT => Some(crate::codec::ir::IrRole::Assistant),
                                _ => None,
                            };
                            if let Some(role) = role {
                                if let Some((msg_content, origins)) =
                                    message_content_blocks(item.get(keys::CONTENT))
                                {
                                    messages.push(crate::codec::ir::IrMessage {
                                        role,
                                        content: msg_content,
                                    });
                                    block_origins.messages.push(origins);
                                }
                            }
                        }
                        Some(ITEM_TYPE_REASONING) => {
                            let text = reasoning_text(item);
                            let signature = reasoning_encrypted_content(item).map(String::from);

                            if item
                                .get(keys::ID)
                                .and_then(|i| i.as_str())
                                .is_some_and(|i| !i.is_empty())
                            {
                                crate::codec::drops::writer_drop!(
                                    crate::codec::drops::wire("input[].id"),
                                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                    [reasoning_id =
                                        item.get(keys::ID).and_then(|i| i.as_str()).unwrap_or(""),],
                                    "dropping reasoning input item `id` on Responses ir parse: the \
                                     IR Thinking block models no reasoning-item id; the reasoning \
                                     text/encrypted_content survive, the specific id is re-minted"
                                );
                            }
                            if !text.is_empty() || signature.is_some() {
                                let (signature, signature_origin) =
                                    crate::codec::ir::sig_envelope::read_carried_opt(
                                        signature,
                                        Some(crate::codec::ir::IrSignatureOrigin::OpenAi),
                                    );
                                messages.push(crate::codec::ir::IrMessage {
                                    role: crate::codec::ir::IrRole::Assistant,
                                    content: vec![crate::codec::ir::IrBlock::Thinking {
                                        text: text.into_owned(),
                                        signature,
                                        redacted: false,
                                        cache_control: None,
                                        kind: super::reasoning_kind_tree(item),
                                        signature_origin,
                                    }],
                                });
                                block_origins.messages.push(vec![
                                    crate::codec::ir::IrBlockOrigin::at(&origin::REASONING_INPUT),
                                ]);
                            }
                        }
                        Some(kind) => {
                            crate::codec::drops::note(crate::codec::drops::Dropped::new(
                                format!("input[].type={kind}"),
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                "dropping an unsupported Responses input item on the cross-protocol seam",
                            ));
                        }
                        None if item.get(keys::ROLE).is_none() => {
                            crate::codec::drops::note(crate::codec::drops::Dropped::new(
                                "input[]",
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                "dropping a Responses input item with no modeled type or role",
                            ));
                        }
                        None => {}
                    }

                    if item.get(keys::TYPE).is_none() && item.get(keys::ROLE).is_some() {
                        let role_str = item.get(keys::ROLE).and_then(|r| r.as_str()).unwrap_or("");
                        let content_val = item.get(keys::CONTENT);

                        if let Some(cv) = content_val {
                            if !cv.is_null() && !cv.is_str() && !cv.is_array() {
                                return Err(ir_parse_error());
                            }
                        }

                        if role_str == keys::SYSTEM || role_str == keys::DEVELOPER {
                            if !messages.is_empty() {
                                tracing::warn!(
                                    role = role_str,
                                    "a Responses `{role_str}` item appeared AFTER an earlier \
                                     conversational turn; busbar hoists it to apply from the \
                                     start of the conversation (the IR has no positioned \
                                     system-turn concept), which changes when this instruction \
                                     takes effect relative to the native Responses behavior"
                                );
                            }
                            system_turns_folded += 1;
                            saw_system |= role_str == keys::SYSTEM;
                            saw_developer |= role_str == keys::DEVELOPER;
                            let blocks_before = system_blocks.len();
                            push_system_content(
                                &mut system_blocks,
                                &mut block_origins.system,
                                content_val,
                            );
                            crate::codec::ir::IrSystemFold::record(
                                &mut system_folds,
                                messages.len(),
                                if role_str == keys::DEVELOPER {
                                    crate::codec::ir::IrSystemRole::Developer
                                } else {
                                    crate::codec::ir::IrSystemRole::System
                                },
                                blocks_before,
                                system_blocks.len(),
                            );
                            continue;
                        }

                        let role = match role_str {
                            keys::USER => crate::codec::ir::IrRole::User,
                            keys::ASSISTANT => crate::codec::ir::IrRole::Assistant,
                            _ => continue,
                        };

                        if let Some((msg_content, origins)) = message_content_blocks(content_val) {
                            messages.push(crate::codec::ir::IrMessage {
                                role,
                                content: msg_content,
                            });
                            block_origins.messages.push(origins);
                        }
                    }
                }
            }
        } else if obj.get(keys::INSTRUCTIONS).is_none() {
            return Err(ir_parse_error());
        }

        let mut tools: Vec<crate::codec::ir::IrTool> = Vec::new();
        let mut hosted_tools: Vec<crate::codec::ir::IrHostedTool> = Vec::new();
        if let Some(tools_val) = obj.get(keys::TOOLS) {
            let tools_arr = tools_val.as_array().ok_or_else(ir_parse_error)?;
            for (tool_index, tool_val) in tools_arr.iter().enumerate() {
                let wire_tool = wire_obj
                    .get(keys::TOOLS)
                    .and_then(|tools| tools.get(tool_index));
                let type_str = tool_val.get(keys::TYPE).and_then(|t| t.as_str());
                let is_function = match type_str {
                    Some(keys::FUNCTION) => true,
                    Some(_) => false,
                    None => tool_val.get(keys::NAME).is_some(),
                };
                if !is_function {
                    if let Some(hosted) = super::read_hosted_tool_tree(tool_val) {
                        hosted_tools.push(hosted);
                        continue;
                    }
                    tools.push(crate::codec::ir::IrTool {
                        name: String::new(),
                        description: None,
                        input_schema: Default::default(),
                        cache_control: None,
                        hosted: wire_tool.cloned(),
                        strict: None,
                    });
                    continue;
                }

                let name = tool_val
                    .get(keys::NAME)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let description = tool_val
                    .get(keys::DESCRIPTION)
                    .and_then(|v| v.as_str().map(String::from));
                let input_schema = wire_tool
                    .and_then(|tool| {
                        tool.get(keys::PARAMETERS)
                            .or_else(|| tool.get("input_schema"))
                    })
                    .cloned()
                    .unwrap_or_default();

                tools.push(crate::codec::ir::IrTool {
                    name,
                    description,
                    input_schema,
                    cache_control: None,
                    hosted: None,

                    strict: tool_val.get(keys::STRICT).and_then(|v| v.as_bool()),
                });
            }
        }

        let max_tokens = match obj.get(INCOMPLETE_REASON_MAX_OUTPUT) {
            None => None,
            Some(value) if value.is_null() => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|&value| value > 0)
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or_else(ir_parse_error)?,
            ),
        };

        let stream = obj
            .get(keys::STREAM)
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let (tool_choice, allowed_tools) = read_responses_tool_choice(obj.get(keys::TOOL_CHOICE));

        let response_format = read_text_format(obj.get(keys::TEXT));

        // These values already have the IR's serde representation; retain it directly.
        for (key, value) in wire_obj {
            if key == keys::TEXT {
                if let Some(text_obj) = value.as_object() {
                    let mut remainder = serde_json::Map::new();
                    for (k, v) in text_obj.iter().filter(|(k, _)| k.as_str() != keys::FORMAT) {
                        remainder.insert(k.clone(), v.clone());
                    }
                    if !remainder.is_empty() {
                        extra.insert(keys::TEXT.to_string(), serde_json::Value::Object(remainder));
                    }
                }
                continue;
            }
            if crate::codec::carry::models(super::map::REQUEST, key) {
                continue;
            }
            extra.insert(key.clone(), value.clone());
        }

        if let Some(model_val) = wire_obj.get(keys::MODEL) {
            extra.insert(keys::MODEL.to_string(), model_val.clone());
        }

        let reasoning = obj
            .get(keys::REASONING)
            .and_then(|r| r.get(keys::EFFORT))
            .and_then(|v| v.as_str())
            .and_then(read_responses_reasoning_effort);

        let parallel_tool_calls = obj.get(keys::PARALLEL_TOOL_CALLS).and_then(|v| v.as_bool());

        let top_logprobs = obj
            .get(keys::TOP_LOGPROBS)
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok());

        let logprobs = obj
            .get(INCLUDE)
            .and_then(|i| i.as_array())
            .is_some_and(|arr| {
                arr.iter()
                    .any(|v| v.as_str() == Some(INCLUDE_OUTPUT_TEXT_LOGPROBS))
            })
            .then_some(true);

        let user = obj
            .get(keys::USER)
            .and_then(|u| u.as_str())
            .filter(|u| !u.is_empty())
            .map(String::from);

        let mut ir = crate::codec::ir::IrRequest {
            reasoning,
            logprobs,
            top_logprobs,
            user,
            parallel_tool_calls,
            system: system_blocks,
            block_origins,
            system_turns_folded,
            system_folds,
            messages,
            tools,
            max_tokens,
            tool_choice,
            stream,
            response_format,
            allowed_tools,
            hosted_tools,
            system_role: super::slots::system_role(saw_system, saw_developer, saw_instructions),
            extra,
            ..Default::default()
        };
        crate::codec::carry::read_fields(super::map::REQUEST, wire_obj, &mut ir);
        Ok(ir)
    }

    /// One wire event to its IR events (the trait's `read_response_events`).
    fn events_from(
        &self,
        event_type: &str,
        data: &EventValue,
        state: &mut crate::codec::ir::StreamDecodeState,
    ) -> Vec<IrStreamEvent> {
        let mut out: Vec<IrStreamEvent> = Vec::new();

        if !data.is_object() {
            if matches!(
                event_type,
                EVT_RESPONSE_COMPLETED | EVT_RESPONSE_FAILED | EVT_RESPONSE_INCOMPLETE | "error"
            ) {
                return vec![stream_payload_error(), IrStreamEvent::MessageStop];
            }
            return out;
        }

        let part_event = matches!(
            event_type,
            EVT_CONTENT_PART_DONE
                | EVT_OUTPUT_TEXT_DELTA
                | EVT_OUTPUT_TEXT_DONE
                | EVT_OUTPUT_TEXT_ANNOTATION_ADDED
                | EVT_REFUSAL_DELTA
                | EVT_REFUSAL_DONE
        );
        let indexed = part_event
            || matches!(
                event_type,
                EVT_OUTPUT_ITEM_ADDED
                    | EVT_OUTPUT_ITEM_DONE
                    | EVT_FUNCTION_CALL_ARGS_DELTA
                    | EVT_FUNCTION_CALL_ARGS_DONE
                    | EVT_REASONING_TEXT_DELTA
                    | EVT_REASONING_SUMMARY_TEXT_DELTA
                    | EVT_REASONING_TEXT_DONE
                    | EVT_REASONING_SUMMARY_TEXT_DONE
                    | EVT_REASONING_SUMMARY_PART_DONE
            );
        let output = wire_index(data, OUTPUT_INDEX);
        let content = wire_index(data, "content_index");
        if indexed
            && (output.is_none()
                || (part_event && content.is_none())
                || (data.get("content_index").is_some() && content.is_none()))
        {
            return vec![invalid_stream_index()];
        }
        if indexed && output.is_some_and(|o| state.responses_closed_items.contains(&o)) {
            return out;
        }
        if part_event
            && output
                .zip(content)
                .is_some_and(|p| state.responses_closed_parts.contains(&p))
        {
            return out;
        }

        match event_type {
            EVT_RESPONSE_CREATED | "response.in_progress" => {
                if !state.started {
                    state.started = true;

                    let resp = data.get(keys::RESPONSE);
                    let id = resp
                        .and_then(|r| r.get(keys::ID))
                        .and_then(|i| i.as_str())
                        .map(String::from);
                    let created = resp
                        .and_then(|r| r.get(keys::CREATED_AT))
                        .and_then(|c| c.as_u64());
                    let model = resp
                        .and_then(|r| r.get(keys::MODEL))
                        .and_then(|m| m.as_str())
                        .map(String::from);
                    out.push(IrStreamEvent::MessageStart {
                        role: crate::codec::ir::IrRole::Assistant,
                        usage: None,
                        id,
                        created,
                        model,
                    });
                }
            }

            EVT_OUTPUT_ITEM_ADDED => {
                let idx = output.unwrap();
                if state.responses_closed.contains(&idx) {
                    return out;
                }
                if let Some(item) = data.get(ITEM) {
                    let kind = item.get(keys::TYPE).and_then(EventValue::as_str);
                    if kind == Some(ITEM_TYPE_FUNCTION_CALL) {
                        let name = item
                            .get(keys::NAME)
                            .and_then(EventValue::as_str)
                            .unwrap_or("");
                        let id = item
                            .get(CALL_ID)
                            .and_then(EventValue::as_str)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .unwrap_or_else(|| synth_response_tool_call_id(idx, name));
                        let meta = crate::codec::ir::IrBlockMeta::ToolUse {
                            id,
                            name: name.to_string(),
                        };
                        if let Some(existing) = state.responses_kinds.get(&idx) {
                            if existing != &meta {
                                out.push(stream_payload_error());
                            }
                            return out;
                        }
                        if state.open_tools.len() >= MAX_OPEN_TOOLS {
                            return vec![invalid_stream_index()];
                        }
                        state.open_tools.insert(idx);
                        state.responses_kinds.insert(idx, meta.clone());
                        state.block_origins.insert(
                            idx,
                            crate::codec::ir::IrBlockOrigin::at(&origin::STREAM_FUNCTION),
                        );
                        out.push(IrStreamEvent::BlockStart {
                            index: idx,
                            block: meta,
                            refusal: false,
                        });
                        if let Some(args) = item.get(keys::ARGUMENTS).and_then(EventValue::as_str) {
                            emit_arguments(idx, args, true, state, &mut out);
                        }
                    } else if kind == Some(ITEM_TYPE_REASONING) {
                        state.responses_reasoning_headers.insert(idx);
                        // Delay the start until the first delta determines full versus summary.
                        if let Some(existing) = state.responses_kinds.get(&idx) {
                            if !matches!(existing, crate::codec::ir::IrBlockMeta::Thinking { .. }) {
                                out.push(stream_payload_error());
                            }
                        } else {
                            state.responses_kinds.insert(
                                idx,
                                crate::codec::ir::IrBlockMeta::Thinking { kind: None },
                            );
                        }
                    }
                }
            }
            EVT_REASONING_TEXT_DELTA
            | EVT_REASONING_SUMMARY_TEXT_DELTA
            | EVT_REASONING_TEXT_DONE
            | EVT_REASONING_SUMMARY_TEXT_DONE
            | EVT_REASONING_SUMMARY_PART_DONE => {
                let summary = matches!(
                    event_type,
                    EVT_REASONING_SUMMARY_TEXT_DELTA
                        | EVT_REASONING_SUMMARY_TEXT_DONE
                        | EVT_REASONING_SUMMARY_PART_DONE
                );
                let snapshot = !matches!(
                    event_type,
                    EVT_REASONING_TEXT_DELTA | EVT_REASONING_SUMMARY_TEXT_DELTA
                );
                let coordinate = if summary {
                    "summary_index"
                } else {
                    "content_index"
                };
                let part = if data.get(coordinate).is_some() {
                    let Some(part) = wire_index(data, coordinate) else {
                        return vec![invalid_stream_index()];
                    };
                    part
                } else {
                    0
                };
                let payload = if event_type == EVT_REASONING_SUMMARY_PART_DONE {
                    data.get("part").unwrap_or(data)
                } else {
                    data
                };
                let text = payload
                    .get(if snapshot { keys::TEXT } else { keys::DELTA })
                    .and_then(EventValue::as_str)
                    .unwrap_or("");
                emit_reasoning(
                    output.unwrap(),
                    summary,
                    part,
                    text,
                    snapshot,
                    state,
                    &mut out,
                );
            }
            EVT_OUTPUT_TEXT_DELTA | EVT_OUTPUT_TEXT_DONE | EVT_REFUSAL_DELTA | EVT_REFUSAL_DONE => {
                let refusal = matches!(event_type, EVT_REFUSAL_DELTA | EVT_REFUSAL_DONE);
                let done = matches!(event_type, EVT_OUTPUT_TEXT_DONE | EVT_REFUSAL_DONE);
                let field = if !done {
                    keys::DELTA
                } else if refusal {
                    keys::REFUSAL
                } else {
                    keys::TEXT
                };
                let text = data.get(field).and_then(EventValue::as_str).unwrap_or("");
                let pair = (output.unwrap(), content.unwrap());
                if text.is_empty() && !state.responses_parts.contains_key(&pair) {
                    if refusal && done {
                        state.responses_closed_parts.insert(pair);
                    }
                    return out;
                }
                // The first part shares its item's slot with streamed tools and reasoning.
                if pair.1 == 0 && state.open_tools.contains(&pair.0) {
                    return out;
                }
                let Some(idx) = part_index_at(pair.0, pair.1, state) else {
                    return vec![invalid_stream_index()];
                };
                let source = if !refusal {
                    &origin::STREAM_TEXT
                } else if done {
                    &origin::STREAM_REFUSAL_DONE
                } else {
                    &origin::STREAM_REFUSAL_DELTA
                };
                emit_text(idx, text, done, refusal, source, state, &mut out);
                if !refusal {
                    emit_text_metadata(idx, data, done, state, &mut out);
                }
                if refusal && done {
                    state.responses_closed_parts.insert(pair);
                    state.responses_closed.insert(idx);
                    if state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                        out.push(IrStreamEvent::BlockStop { index: idx });
                    }
                }
            }
            EVT_OUTPUT_TEXT_ANNOTATION_ADDED => {
                let pair = (output.unwrap(), content.unwrap());
                let Some(&idx) = state.responses_parts.get(&pair) else {
                    return out;
                };
                if state.responses_closed.contains(&idx) {
                    return out;
                }
                if let Some(annotation) = data.get("annotation") {
                    let seen = state.responses_citations.entry(idx).or_default();
                    let position = data
                        .get("annotation_index")
                        .and_then(EventValue::as_u64)
                        .and_then(|v| usize::try_from(v).ok())
                        .unwrap_or(*seen);
                    if position < *seen {
                        return out;
                    }
                    if position != *seen {
                        return vec![stream_payload_error()];
                    }
                    if state.open_tools.contains(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                        *seen += 1;
                        if let Some(citation) = stream_annotation(annotation) {
                            out.push(IrStreamEvent::BlockDelta {
                                index: idx,
                                delta: crate::codec::ir::IrDelta::CitationsDelta(vec![citation]),
                            });
                        }
                    }
                }
            }

            EVT_FUNCTION_CALL_ARGS_DELTA | EVT_FUNCTION_CALL_ARGS_DONE => {
                let done = event_type == EVT_FUNCTION_CALL_ARGS_DONE;
                let field = if done { keys::ARGUMENTS } else { keys::DELTA };
                let text = data.get(field).and_then(EventValue::as_str).unwrap_or("");
                emit_arguments(output.unwrap(), text, done, state, &mut out);
            }
            EVT_OUTPUT_ITEM_DONE | EVT_CONTENT_PART_DONE => {
                let output = output.unwrap();
                if event_type == EVT_OUTPUT_ITEM_DONE
                    && data
                        .get(ITEM)
                        .and_then(|item| item.get(keys::TYPE))
                        .and_then(EventValue::as_str)
                        == Some(ITEM_TYPE_REASONING)
                {
                    reconcile_reasoning_item(output, data.get(ITEM).unwrap(), state, &mut out);
                    close_reasoning_item(output, state, &mut out);
                    return out;
                }
                if event_type == EVT_CONTENT_PART_DONE {
                    let content = content.unwrap();
                    if let Some(part) = data.get("part") {
                        if part.get(keys::TYPE).and_then(EventValue::as_str)
                            == Some(CONTENT_TYPE_REASONING_TEXT)
                        {
                            if let Some(text) = part.get(keys::TEXT).and_then(EventValue::as_str) {
                                emit_reasoning(output, false, content, text, true, state, &mut out);
                            }
                            return out;
                        }
                        reconcile_part(output, content, part, state, &mut out);
                    }
                    state.responses_closed_parts.insert((output, content));
                    if let Some(&idx) = state.responses_parts.get(&(output, content)) {
                        state.responses_closed.insert(idx);
                        if state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                            out.push(IrStreamEvent::BlockStop { index: idx });
                        }
                    }
                } else {
                    let item = data.get(ITEM);
                    if let Some(item) = item {
                        if item.get(keys::TYPE).and_then(EventValue::as_str)
                            == Some(ITEM_TYPE_FUNCTION_CALL)
                        {
                            if let Some(args) =
                                item.get(keys::ARGUMENTS).and_then(EventValue::as_str)
                            {
                                emit_arguments(output, args, true, state, &mut out);
                            }
                        }
                        if let Some(parts) = item.get(keys::CONTENT).and_then(EventValue::as_array)
                        {
                            for (content, part) in parts.iter().enumerate() {
                                reconcile_part(output, content, part, state, &mut out);
                            }
                        }
                    }
                    if !state.open_tools.contains(&output)
                        && item.is_some_and(|item| {
                            item.get(keys::TYPE).and_then(EventValue::as_str)
                                == Some(ITEM_TYPE_REASONING)
                                && stream_signature(item).is_some()
                        })
                    {
                        if let Some(meta @ crate::codec::ir::IrBlockMeta::Thinking { .. }) =
                            state.responses_kinds.get(&output).cloned()
                        {
                            if state.open_tools.len() >= MAX_OPEN_TOOLS {
                                return vec![invalid_stream_index()];
                            }
                            state.open_tools.insert(output);
                            state.block_origins.insert(
                                output,
                                crate::codec::ir::IrBlockOrigin::at(&origin::STREAM_REASONING),
                            );
                            out.push(IrStreamEvent::BlockStart {
                                index: output,
                                block: meta,
                                refusal: false,
                            });
                        }
                    }
                    state.responses_closed_items.insert(output);
                    if state.open_tools.remove(&output) {
                        if let Some(sig) = item
                            .filter(|item| {
                                item.get(keys::TYPE).and_then(EventValue::as_str)
                                    == Some(ITEM_TYPE_REASONING)
                            })
                            .and_then(stream_signature)
                        {
                            out.push(IrStreamEvent::BlockDelta {
                                index: output,
                                delta: crate::codec::ir::IrDelta::SignatureDelta(sig.to_string()),
                            });
                        }
                        state.responses_closed.insert(output);
                        let incomplete_tool = item.is_some_and(|item| {
                            item.get(keys::TYPE).and_then(EventValue::as_str)
                                == Some(ITEM_TYPE_FUNCTION_CALL)
                                && item.get(keys::STATUS).and_then(EventValue::as_str)
                                    == Some(STATUS_INCOMPLETE)
                        });
                        stop_response_block(&mut out, state, output, incomplete_tool);
                    }
                    for (_, &idx) in state
                        .responses_parts
                        .range((output, 0)..=(output, usize::MAX))
                    {
                        state.responses_closed.insert(idx);
                        if state.open_tools.remove(&(idx + TEXT_INDEX_KEY_OFFSET)) {
                            out.push(IrStreamEvent::BlockStop { index: idx });
                        }
                    }
                }
            }

            EVT_RESPONSE_COMPLETED | EVT_RESPONSE_FAILED | EVT_RESPONSE_INCOMPLETE => {
                if let Some(response_obj) = data.get(keys::RESPONSE) {
                    if !response_obj.is_object() {
                        return vec![stream_payload_error(), IrStreamEvent::MessageStop];
                    }
                    let status = response_obj
                        .get(keys::STATUS)
                        .and_then(|s| s.as_str())
                        .unwrap_or("");

                    if event_type == EVT_RESPONSE_FAILED || status == STATUS_FAILED {
                        let signal = response_obj
                            .get(keys::ERROR_WORD)
                            .and_then(|e| e.get(keys::CODE))
                            .and_then(|c| c.as_str())
                            .or_else(|| {
                                response_obj
                                    .get(keys::ERROR_WORD)
                                    .and_then(|e| e.get(keys::TYPE))
                                    .and_then(|t| t.as_str())
                            })
                            .unwrap_or(SIGNAL_RESPONSE_FAILED);

                        let class = class_for_response_failed(signal);
                        // TODO(cold): IrError owns its signal as a String.
                        let provider_signal = Some(signal.to_string());

                        let usage = match super::read_responses_usage(
                            response_obj.get(keys::USAGE),
                            Some(response_obj),
                        )
                        .map(|usage| {
                            (response_obj.get(keys::USAGE).is_some_and(|v| !v.is_null())
                                || !usage.detail.open_units.is_empty()
                                || !usage.detail.refused_counts.is_empty())
                            .then_some(usage)
                        }) {
                            Ok(usage) => usage,
                            Err(refusal) => {
                                out.push(IrStreamEvent::Error(refusal));
                                return out;
                            }
                        };
                        out.push(IrStreamEvent::Error(IrError {
                            class,
                            provider_signal,
                            retry_after: None,
                        }));
                        close_open_blocks(&mut out, state, true);

                        if let Some(usage) = usage {
                            out.push(IrStreamEvent::MessageDelta {
                                stop_reason: Some(crate::codec::ir::IrStopReason::Error),
                                stop_sequence: None,
                                usage,
                                stop_detail: None,
                            });
                        }
                        out.push(IrStreamEvent::MessageStop);
                        return out;
                    }

                    let status = if event_type == EVT_RESPONSE_INCOMPLETE {
                        STATUS_INCOMPLETE
                    } else {
                        status
                    };
                    if matches!(status, "in_progress" | "queued" | "cancelled")
                        || (event_type == EVT_RESPONSE_COMPLETED
                            && response_obj
                                .get(keys::STATUS)
                                .is_some_and(|v| !v.is_string() && !v.is_null()))
                    {
                        return vec![stream_payload_error(), IrStreamEvent::MessageStop];
                    }
                    let stop_reason = match status {
                        STATUS_COMPLETED | "" => Some(crate::codec::ir::IrStopReason::EndTurn),

                        STATUS_INCOMPLETE => response_obj
                            .get(INCOMPLETE_DETAILS)
                            .and_then(|d| d.get(keys::REASON))
                            .and_then(|r| r.as_str())
                            .map(read_responses_incomplete_reason),
                        _ => None,
                    };

                    let stop_reason = if stop_reason
                        == Some(crate::codec::ir::IrStopReason::EndTurn)
                        && response_obj
                            .get(keys::OUTPUT)
                            .and_then(|o| o.as_array())
                            .is_some_and(|items| {
                                items.iter().any(|it| {
                                    it.get(keys::TYPE).and_then(|t| t.as_str())
                                        == Some(ITEM_TYPE_FUNCTION_CALL)
                                })
                            }) {
                        Some(crate::codec::ir::IrStopReason::ToolUse)
                    } else {
                        stop_reason
                    };

                    if let Some(items) = response_obj.get(keys::OUTPUT).and_then(|o| o.as_array()) {
                        for (item_pos, item) in items.iter().enumerate() {
                            if item.get(keys::TYPE).and_then(EventValue::as_str)
                                == Some(ITEM_TYPE_REASONING)
                            {
                                reconcile_reasoning_item(item_pos, item, state, &mut out);
                                close_reasoning_item(item_pos, state, &mut out);
                                continue;
                            }
                            let Some(content) = item.get(keys::CONTENT).and_then(|c| c.as_array())
                            else {
                                continue;
                            };
                            for (content_pos, block) in content.iter().enumerate() {
                                if block.get(keys::TYPE).and_then(|t| t.as_str())
                                    != Some(keys::REFUSAL)
                                {
                                    continue;
                                }
                                if let Some(text) =
                                    block.get(keys::REFUSAL).and_then(|r| r.as_str())
                                {
                                    let Some(idx) = part_index_at(item_pos, content_pos, state)
                                    else {
                                        out.push(invalid_stream_index());
                                        return out;
                                    };
                                    emit_refusal_text(
                                        idx,
                                        text,
                                        true,
                                        match event_type {
                                            EVT_RESPONSE_COMPLETED => {
                                                &origin::STREAM_REFUSAL_COMPLETED_SNAPSHOT
                                            }
                                            EVT_RESPONSE_FAILED => {
                                                &origin::STREAM_REFUSAL_FAILED_SNAPSHOT
                                            }
                                            _ => &origin::STREAM_REFUSAL_INCOMPLETE_SNAPSHOT,
                                        },
                                        state,
                                        &mut out,
                                    );
                                }
                            }
                        }
                    }
                    let stop_reason = if state.refusal_seen
                        && stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn)
                    {
                        Some(crate::codec::ir::IrStopReason::Refusal)
                    } else {
                        stop_reason
                    };

                    let usage = match super::read_responses_usage(
                        response_obj.get(keys::USAGE),
                        Some(response_obj),
                    ) {
                        Ok(usage) => usage,
                        Err(refusal) => {
                            out.push(IrStreamEvent::Error(refusal));
                            return out;
                        }
                    };

                    close_open_blocks(&mut out, state, status == STATUS_INCOMPLETE);
                    out.push(IrStreamEvent::MessageDelta {
                        stop_reason,

                        stop_sequence: None,
                        usage,
                        stop_detail: None,
                    });
                    out.push(IrStreamEvent::MessageStop);
                } else if event_type == EVT_RESPONSE_FAILED {
                    let signal = SIGNAL_RESPONSE_FAILED;
                    // TODO(cold): IrError owns its signal as a String.
                    let provider_signal = Some(signal.to_string());
                    out.push(IrStreamEvent::Error(IrError {
                        class: class_for_response_failed(signal),
                        provider_signal,
                        retry_after: None,
                    }));
                    close_open_blocks(&mut out, state, true);
                    out.push(IrStreamEvent::MessageStop);
                } else {
                    let stop_reason =
                        (event_type == EVT_RESPONSE_COMPLETED).then_some(if state.refusal_seen {
                            crate::codec::ir::IrStopReason::Refusal
                        } else {
                            crate::codec::ir::IrStopReason::EndTurn
                        });
                    let usage = crate::codec::ir::IrUsage::default();
                    // A compact terminal has no completed tool item to validate an open call.
                    close_open_blocks(&mut out, state, true);
                    out.push(IrStreamEvent::MessageDelta {
                        stop_reason,
                        stop_sequence: None,
                        usage,
                        stop_detail: None,
                    });
                    out.push(IrStreamEvent::MessageStop);
                }
            }

            "error" => {
                let signal = data
                    .get(keys::CODE)
                    .and_then(|code| code.as_str())
                    .unwrap_or(SIGNAL_RESPONSE_FAILED);
                // TODO(cold): IrError owns its signal as a String.
                let provider_signal = Some(signal.to_string());
                out.push(IrStreamEvent::Error(IrError {
                    class: class_for_response_failed(signal),
                    provider_signal,
                    retry_after: None,
                }));
                close_open_blocks(&mut out, state, true);
                out.push(IrStreamEvent::MessageStop);
            }
            _ => {}
        }

        out
    }

    /// A whole answer read from its document (the trait's `read_response`).
    fn answer_from(
        &self,
        body: &Value,
        wire: &serde_json::Value,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        if !body.is_object() {
            return Err(ir_parse_error());
        }
        let obj = body;

        let status = obj.get(keys::STATUS).and_then(|s| s.as_str()).unwrap_or("");

        if status == STATUS_FAILED
            || obj
                .get(keys::ERROR_WORD)
                .is_some_and(|error| !error.is_null())
        {
            let signal = obj
                .get(keys::ERROR_WORD)
                .and_then(|e| e.get(keys::CODE))
                .and_then(|c| c.as_str())
                .or_else(|| {
                    obj.get(keys::ERROR_WORD)
                        .and_then(|e| e.get(keys::TYPE))
                        .and_then(|t| t.as_str())
                })
                .unwrap_or(SIGNAL_RESPONSE_FAILED);

            let class = class_for_response_failed(signal);
            // TODO(cold): IrError owns its signal as a String.
            let provider_signal = Some(signal.to_string());
            return Err(IrError {
                class,
                provider_signal,
                retry_after: None,
            });
        }

        // Missing/null status occurs on compatible gateways. An explicit status must describe
        // a terminal answer; background snapshots cannot be translated into a finished reply.
        if obj.get(keys::STATUS).is_some_and(|value| {
            !value.is_null()
                && !matches!(value.as_str(), Some(STATUS_COMPLETED | STATUS_INCOMPLETE))
        }) {
            return Err(ir_parse_error());
        }

        let mut stop_reason: Option<crate::codec::ir::IrStopReason> = match status {
            STATUS_COMPLETED => Some(crate::codec::ir::IrStopReason::EndTurn),
            STATUS_INCOMPLETE => obj
                .get(INCOMPLETE_DETAILS)
                .and_then(|d| d.get(keys::REASON))
                .and_then(|r| r.as_str())
                .map(read_responses_incomplete_reason),
            _ => None,
        };

        let mut content: Vec<crate::codec::ir::IrBlock> = Vec::new();
        let mut block_origins = crate::codec::ir::IrBlockOrigins::default();

        let mut saw_refusal = false;
        let mut logprobs: Vec<crate::codec::ir::IrTokenLogprob> = Vec::new();
        if let Some(output_arr) = obj.get(keys::OUTPUT).and_then(|o| o.as_array()) {
            for (item_ordinal, item) in output_arr.iter().enumerate() {
                let item_type = item.get(keys::TYPE).and_then(|t| t.as_str()).unwrap_or("");

                match item_type {
                    ITEM_TYPE_MESSAGE => {
                        let content_arr = item
                            .get(keys::CONTENT)
                            .and_then(|c| c.as_array())
                            .ok_or_else(ir_parse_error)?;
                        for block_item in content_arr {
                            let block_type = block_item
                                .get(keys::TYPE)
                                .and_then(|t| t.as_str())
                                .ok_or_else(ir_parse_error)?;

                            if block_type == CONTENT_TYPE_OUTPUT_TEXT {
                                let text = block_item
                                    .get(keys::TEXT)
                                    .and_then(|t| t.as_str())
                                    .ok_or_else(ir_parse_error)?;
                                let mut citations = block_item
                                    .get(keys::ANNOTATIONS)
                                    .map(super::url_annotations)
                                    .unwrap_or_default();
                                citations.extend(super::read_file_annotations(
                                    block_item.get(keys::ANNOTATIONS),
                                ));

                                logprobs.extend(read_responses_logprobs(
                                    block_item.get(keys::LOGPROBS),
                                ));
                                content.push(crate::codec::ir::IrBlock::Text {
                                    text: text.to_string(),
                                    cache_control: None,
                                    citations,
                                    refusal: false,
                                });
                                block_origins
                                    .response
                                    .push(crate::codec::ir::IrBlockOrigin::at(
                                        &origin::RESPONSE_TEXT,
                                    ));
                            } else if block_type == keys::REFUSAL {
                                let text = block_item
                                    .get(keys::REFUSAL)
                                    .and_then(|t| t.as_str())
                                    .ok_or_else(ir_parse_error)?;
                                saw_refusal = true;

                                content.push(crate::codec::ir::IrBlock::Text {
                                    text: text.to_string(),
                                    cache_control: None,
                                    citations: Vec::new(),
                                    refusal: true,
                                });
                                block_origins
                                    .response
                                    .push(crate::codec::ir::IrBlockOrigin::at(
                                        &origin::RESPONSE_REFUSAL,
                                    ));
                            }
                        }
                    }

                    ITEM_TYPE_FUNCTION_CALL => {
                        let name = item
                            .get(keys::NAME)
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();

                        let raw_call_id = item.get(CALL_ID).and_then(|c| c.as_str()).unwrap_or("");
                        let call_id = if raw_call_id.is_empty() {
                            synth_response_tool_call_id(item_ordinal, &name)
                        } else {
                            raw_call_id.to_string()
                        };

                        let input = match item.get(keys::ARGUMENTS) {
                            Some(value) => match value.as_str() {
                                Some(text) => crate::codec::json::RawJson::capture_text(
                                    text.as_bytes(),
                                    &mut crate::codec::wire::Scratch::default(),
                                )
                                .unwrap_or_else(|| crate::codec::json::RawJson::string(text)),
                                None => crate::codec::json::RawJson::from_tree(value),
                            },
                            None => crate::codec::json::RawJson::empty_object(),
                        };

                        content.push(crate::codec::ir::IrBlock::ToolUse {
                            id: call_id,
                            name,
                            input,
                            cache_control: None,
                            thought_signature: None,
                        });
                        block_origins
                            .response
                            .push(crate::codec::ir::IrBlockOrigin::at(
                                &origin::RESPONSE_FUNCTION,
                            ));
                    }

                    ITEM_TYPE_REASONING => {
                        let text = reasoning_text(item);
                        let signature = reasoning_encrypted_content(item).map(String::from);

                        if !text.is_empty() || signature.is_some() {
                            let (signature, signature_origin) =
                                crate::codec::ir::sig_envelope::read_carried_opt(
                                    signature,
                                    Some(crate::codec::ir::IrSignatureOrigin::OpenAi),
                                );
                            content.push(crate::codec::ir::IrBlock::Thinking {
                                text: text.into_owned(),
                                signature,
                                redacted: false,
                                cache_control: None,
                                kind: super::reasoning_kind_tree(item),
                                signature_origin,
                            });
                            block_origins
                                .response
                                .push(crate::codec::ir::IrBlockOrigin::at(
                                    &origin::RESPONSE_REASONING,
                                ));
                        }
                    }

                    super::ITEM_TYPE_WEB_SEARCH_CALL => {
                        content.push(super::read_web_search_call(item));
                        block_origins
                            .response
                            .push(crate::codec::ir::IrBlockOrigin::at(
                                &origin::RESPONSE_WEB_SEARCH,
                            ));
                    }

                    other => {
                        crate::codec::drops::note(crate::codec::drops::Dropped::new(
                            format!("output[].type={other}"),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            "dropping an unmodeled Responses output item on the cross-protocol \
                             seam: a hosted-tool invocation record (e.g. code_interpreter_call) has no \
                             neutral IR form and no cross-protocol analog; the assistant \
                             message/function_call/reasoning output is unaffected",
                        ));
                    }
                }
            }
        } else {
            return Err(ir_parse_error());
        }

        if stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn)
            && content
                .iter()
                .any(|b| matches!(b, crate::codec::ir::IrBlock::ToolUse { .. }))
        {
            stop_reason = Some(crate::codec::ir::IrStopReason::ToolUse);
        }

        if saw_refusal && stop_reason == Some(crate::codec::ir::IrStopReason::EndTurn) {
            stop_reason = Some(crate::codec::ir::IrStopReason::Refusal);
        }

        let usage = super::read_responses_usage(wire.get(keys::USAGE), Some(wire))?;

        let model = obj
            .get(keys::MODEL)
            .and_then(|m| m.as_str())
            .map(String::from);

        let id = obj.get(keys::ID).and_then(|i| i.as_str()).map(String::from);
        let created = obj.get(keys::CREATED_AT).and_then(|c| c.as_u64());

        if obj
            .get(keys::INSTRUCTIONS)
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
        {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(keys::INSTRUCTIONS),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `instructions` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side instructions are carried on the request hop"
            );
        }
        if obj
            .get(keys::METADATA)
            .and_then(|m| m.as_object())
            .is_some_and(|m| !m.is_empty())
        {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(keys::METADATA),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `metadata` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side metadata is carried on the request hop"
            );
        }

        if obj
            .get(PREVIOUS_RESPONSE_ID)
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
        {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(PREVIOUS_RESPONSE_ID),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `previous_response_id` echo on Responses ir parse: IrResponse \
                 models no request-echo slot; the stateful linkage rides `response.id` (carried) \
                 and the request-side `previous_response_id` is carried on the request hop"
            );
        }
        if obj.get(FIELD_STORE).is_some_and(|v| !v.is_null()) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(FIELD_STORE),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping response `store` echo on Responses ir parse: IrResponse models no \
                 request-echo slot; the request-side `store` flag is carried on the request hop"
            );
        }

        Ok(crate::codec::ir::IrResponse {
            block_origins,
            logprobs,
            role: crate::codec::ir::IrRole::Assistant,
            content,
            stop_reason,
            usage,
            model,
            id,
            created,
            system_fingerprint: None,
            stop_sequence: None,

            request_echo: None,
            stop_detail: None,
            safety: super::read_moderation(body),
            ..Default::default()
        })
    }
}

#[cfg(test)]
#[path = "tests/unreadable_count_refusal_tests.rs"]
mod unreadable_count_refusal_tests;
