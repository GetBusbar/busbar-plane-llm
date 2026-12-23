// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The chat `IrHandle`: the request/response handle `ChatOperation` yields. Wraps the concrete
//! `crate::codec::ir::{IrRequest,IrResponse}` and carries chat's cross-protocol prep and write,
//! keyed by the peer protocol string: the handle writes itself onto the target dialect via
//! `super::proto_codec::protocol_for(proto).writer()`, without downcasting the request handle.

use crate::codec::cells::{CodecError, IngressReject, OperationHandler};
use crate::codec::cells::{EgressShape, EgressWire, ResponseMetrics, TranslatedResponse};
use crate::codec::egress_prep::EgressPrep;
use crate::codec::ir::drops::{self, Dropped};
use crate::codec::ir::{IrReasoningAsk, IrRequest, IrResponse};
use crate::sdk::ir::facts::IrFacts;
use crate::sdk::ir::handle::sealed::Sealed;
use crate::sdk::ir::handle::IrHandle;
use busbar_plugin_sdk::billing::Billing;
use busbar_plugin_sdk::bounded::SlabBytes;
use serde_json::Value;

/// Gemini's server-side context-cache reference: a request member no other dialect can carry.
const CACHED_CONTENT: &str = "cachedContent";

/// Google's documented dummy `thoughtSignature` sentinel.
pub(crate) const GEMINI_SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// Warn when an image detail hint has no cross-protocol representation: once for the request, naming
/// the first hint dropped, however many images carry one.
pub(crate) fn warn_dropped_image_details(ir: &IrRequest) {
    fn first_dropped(
        blocks: &[crate::codec::ir::IrBlock],
    ) -> Option<crate::codec::ir::IrImageDetail> {
        blocks.iter().find_map(|block| match block {
            crate::codec::ir::IrBlock::Image { detail, .. } => {
                detail.filter(|d| *d != crate::codec::ir::IrImageDetail::Auto)
            }
            crate::codec::ir::IrBlock::ToolResult { content, .. } => first_dropped(content),
            _ => None,
        })
    }
    let dropped = first_dropped(&ir.system)
        .or_else(|| ir.messages.iter().find_map(|m| first_dropped(&m.content)));
    if let Some(dropped) = dropped {
        let detail = dropped.as_str();
        crate::codec::plane_warn!(
            detail,
            "dropping image_url.detail because the selected target cannot express this image fidelity hint"
        );
    }
}

/// Visit the cache marker of every block that has one, in wire order: the blocks inside a tool
/// result come before the tool result's own marker.
fn each_cache_control(
    blocks: &mut [crate::codec::ir::IrBlock],
    visit: &mut dyn FnMut(&mut Option<crate::codec::ir::CacheControl>),
) {
    for block in blocks {
        match block {
            crate::codec::ir::IrBlock::ToolResult {
                content,
                cache_control,
                ..
            } => {
                each_cache_control(content, visit);
                visit(cache_control);
            }
            crate::codec::ir::IrBlock::Text { cache_control, .. }
            | crate::codec::ir::IrBlock::Thinking { cache_control, .. }
            | crate::codec::ir::IrBlock::ToolUse { cache_control, .. }
            | crate::codec::ir::IrBlock::Image { cache_control, .. }
            | crate::codec::ir::IrBlock::Media { cache_control, .. } => visit(cache_control),
            crate::codec::ir::IrBlock::Json(_)
            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
        }
    }
}

/// Chat cross-protocol egress preparation.
pub fn chat_prepare_for_egress(ir: &mut IrRequest, prep: &EgressPrep) {
    if ir.max_tokens.is_none() && prep.egress_requires_max_tokens {
        ir.max_tokens = Some(
            prep.lane_default_max_tokens
                .unwrap_or(prep.global_default_max_tokens),
        );
    }
    super::proto_codec::decode_request_tool_ids(prep.ingress_protocol, &mut ir.messages);

    if ir.n.is_some_and(|n| n > 1) {
        drops::note(Dropped::slot(
            "n",
            &crate::codec::diagnostics::IR_CLAMP_N_TO_1,
            "clamping n>1 to 1 on the cross-protocol seam: the neutral response IR carries \
             a single candidate, so extra choices would be generated, billed, and then \
             dropped; the backend is asked for exactly one candidate",
        ));
        ir.n = Some(1);
    }

    if ir.reasoning.is_some() {
        if prep.reasoning_allowed {
            ir.reasoning_budgets = Some(prep.reasoning_budgets);
        } else {
            let rows: &'static [&'static str] = match ir.reasoning {
                Some(IrReasoningAsk::Budget(_) | IrReasoningAsk::Dynamic) => &["thinking_budget"],
                _ => &["reasoning_effort", "reasoning"],
            };
            drops::note(
                Dropped::slot(
                    "reasoning",
                    &crate::codec::diagnostics::IR_DROP_REASONING,
                    "dropping cross-protocol reasoning/thinking ask: the target lane does \
                     not declare the capability; set `reasoning: true` on the model (or \
                     pool member) if this backend accepts thinking params",
                )
                .rows(rows),
            );
            ir.reasoning = None;
        }
    }

    if !prep.prompt_caching_allowed {
        let mut cleared = false;
        let mut clear = |marker: &mut Option<crate::codec::ir::CacheControl>| {
            cleared |= marker.take().is_some();
        };
        each_cache_control(&mut ir.system, &mut clear);
        for m in &mut ir.messages {
            each_cache_control(&mut m.content, &mut clear);
        }
        for t in &mut ir.tools {
            clear(&mut t.cache_control);
        }
        if cleared {
            drops::note(Dropped::slot(
                "cache_control",
                &crate::codec::diagnostics::IR_DROP_PROMPT_CACHE,
                "dropping cross-protocol prompt-cache breakpoints: the target lane's \
                 dialect gates its cache marker per model and the lane does not \
                 declare the capability; set `prompt_caching: true` on the model if \
                 this backend accepts cache markers (e.g. Claude on Bedrock)",
            ));
        }
    }

    if let Some(cap) = prep.cache_control_cap {
        let mut seen = 0usize;
        let mut dropped = 0usize;
        let mut keep_within_cap = |marker: &mut Option<crate::codec::ir::CacheControl>| {
            if marker.is_some() {
                if seen < cap {
                    seen += 1;
                } else {
                    *marker = None;
                    dropped += 1;
                }
            }
        };
        each_cache_control(&mut ir.system, &mut keep_within_cap);
        for m in &mut ir.messages {
            each_cache_control(&mut m.content, &mut keep_within_cap);
        }
        for t in &mut ir.tools {
            keep_within_cap(&mut t.cache_control);
        }
        if dropped > 0 {
            drops::note(Dropped::slot(
                "cache_control",
                &crate::codec::diagnostics::IR_DROP_CACHE_CONTROL_OVER_CAP,
                format!(
                    "dropping {dropped} cache_control breakpoint(s) past the egress \
                     dialect's cap of {cap}: the target vendor 400s past this count and \
                     the IR carries breakpoints unbounded"
                ),
            ));
        }
    }

    for hosted in ir
        .tools
        .iter()
        .filter_map(|t| t.hosted.as_ref().map(crate::codec::ir::IrJson::tree))
    {
        let path = if prep.ingress_protocol == super::registry::PROTO_GEMINI {
            hosted
                .as_object()
                .and_then(|tool| tool.keys().next())
                .map(|key| format!("tools[].{key}"))
        } else {
            hosted
                .get(crate::codec::keys::TYPE)
                .and_then(Value::as_str)
                .map(|kind| format!("tools[].type={kind}"))
        };
        drops::note(Dropped::new(
            path.unwrap_or_else(|| String::from("tools[]")),
            &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
            format!(
                "dropping {} hosted tool with no neutral equivalent on a cross-protocol request",
                prep.ingress_protocol
            ),
        ));
    }
    ir.tools.retain(|t| t.hosted.is_none());

    if prep.thought_signature_fill {
        let fill_blocks = |blocks: &mut [crate::codec::ir::IrBlock]| {
            for b in blocks {
                if let crate::codec::ir::IrBlock::ToolUse {
                    thought_signature, ..
                } = b
                {
                    if thought_signature.is_none() {
                        *thought_signature = Some(GEMINI_SKIP_THOUGHT_SIGNATURE.to_string());
                    }
                }
            }
        };
        for m in &mut ir.messages {
            fill_blocks(&mut m.content);
        }
    }
    drop_request_extra(ir, prep.ingress_protocol);
}

/// The members the caller's request holds in `extra` do not cross a translate attempt: each is
/// dropped through the one drop path, named by its wire path, and `extra` is emptied.
pub(crate) fn drop_request_extra(ir: &mut IrRequest, ingress_protocol: &str) {
    if ir
        .extra
        .contains_key(crate::codec::dialect::MESSAGE_NAMES_SENTINEL)
    {
        drops::note(Dropped::new(
            crate::codec::dialect::MESSAGE_NAMES_PATH,
            &crate::codec::diagnostics::IR_DROP_MESSAGE_NAME,
            "dropping OpenAI `messages[].name` on the cross-protocol seam: no target \
             protocol models a per-message participant name, so a multi-speaker \
             transcript reaches the backend with its speaker labels removed. Put the \
             speaker in the message TEXT, or route to an openai lane",
        ));
    }
    if ir.extra.contains_key(CACHED_CONTENT) {
        drops::note(Dropped::new(
            CACHED_CONTENT,
            &crate::codec::diagnostics::IR_DROP_CACHED_CONTENT,
            "dropping Gemini `cachedContent`: the selected backend receives only the visible \
             history. Any prompt-cache charges follow that backend's reported usage.",
        ));
    }

    let paths = super::proto_codec::with_reader(ingress_protocol, |r| {
        drops::extra_paths(ir.extra.tree(), r.grammar().parked, |path| {
            crate::codec::carry::crosses(r.grammar().request_map, path)
        })
    })
    .unwrap_or_else(|| drops::extra_paths(ir.extra.tree(), &[], |_| false));
    for path in paths {
        drops::note(Dropped::new(
            path,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            "dropping an unmapped request member on the cross-protocol seam: the source \
             dialect's member has no form in the target dialect, so it is NOT forwarded to the \
             backend. Route the request to a same-protocol lane (which forwards the caller's \
             bytes) if the member is load-bearing",
        ));
    }
    ir.extra.clear();
}

/// What a translate attempt's answer drops: the far end's vendor-scoped response metadata, content
/// blocks its reader does not model, and every other member its dialect does not carry (the answer
/// walk), each named by wire path. Only an open translate attempt notes a drop, so the answer's
/// tree (which the walks read) is not built for a same-protocol answer.
pub fn drop_untranslatable_response(
    egress_protocol: &str,
    answer: crate::codec::proto_codec::AnswerDoc<'_>,
) {
    if !drops::is_open() {
        return;
    }
    let raw = answer.raw();
    crate::codec::dialect::drop_untranslatable_response_metadata(egress_protocol, raw);
    super::proto_codec::with_reader(egress_protocol, |r| {
        drops::note_unmodelled_blocks(
            r.grammar().response_blocks,
            raw,
            drops::UNMODELLED_ANSWER_BLOCK,
        );

        if let Some(carried) = r.grammar().response_carried {
            drops::note_unmapped(&carried, "", raw);
        }
    });
}

/// Chat cross-protocol ingress preparation. Clears, as normalizations not drops:
pub fn chat_prepare_for_ingress(
    ir: &mut IrResponse,
    ingress_protocol: &str,
    now_epoch: u64,
) -> Result<(), &'static str> {
    ir.id = None;
    ir.system_fingerprint = None;
    if ir.created.is_none() {
        ir.created = Some(now_epoch);
    }
    super::proto_codec::ToolIdRemap::default().remap_response(ingress_protocol, ir)?;
    envelope_foreign_signatures(ir, ingress_protocol);
    Ok(())
}

/// IR-18: a reasoning signature another family minted is wrapped in the busbar provenance envelope
/// before the ingress writer places it in a client carrier with no origin field, so the next turn
/// brings back the original bytes and origin (the ingress reader unwraps it), not a blob its own
/// family would reject.
fn envelope_foreign_signatures(ir: &mut IrResponse, ingress_protocol: &str) {
    let Some(p) = super::proto_codec::protocol_for(ingress_protocol) else {
        return;
    };
    let writer = p.writer();
    for block in &mut ir.content {
        if let crate::codec::ir::IrBlock::Thinking {
            signature: Some(sig),
            signature_origin,
            ..
        } = block
        {
            *sig = crate::codec::ir::sig_envelope::for_client(sig, *signature_origin, |o| {
                writer.reads_signature_origin_as_own(o)
            });
        }
    }
}

/// Chat token-usage billing projection. It delegates to [`crate::codec::ir::IrUsage::to_token_usage`],
/// the function the streaming A-tap and same-protocol usage tap ledger through, so one completion
/// bills one figure whatever the caller's `stream` flag (a separate projection once could drift).
pub fn chat_usage(r: &IrResponse) -> Option<Billing> {
    Some(Billing::Tokens(r.usage.to_token_usage()))
}

/// The chat request handle: the request, plus the egress lane's declared capabilities, which the
/// seam hands over in the [`EgressPrep`] and the egress write passes to the writer.
pub struct ChatReqHandle(pub IrRequest, pub crate::codec::egress_prep::LaneCaps);
/// The chat response handle: the response, and the translation cap its plane enforces
/// ([`IrHandle::apply_translate_cap`]; [`crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT`]
/// until set), which bounds what a writer accumulates when re-emitting the response as a stream.
/// The third field is `cross_prepared`: `prepare_for_ingress` ran on this answer (it crossed dialects); a
/// stream synthesized from it then carries the caller-dialect identity the writer mints.
pub struct ChatRespHandle(pub IrResponse, pub usize, pub bool);

impl Sealed for ChatReqHandle {}
impl Sealed for ChatRespHandle {}

impl IrHandle for ChatReqHandle {
    fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
        Box::new(self.0.facts_snapshot())
    }
    fn prepare_for_egress(&mut self, context: &dyn std::any::Any) -> Result<(), CodecError> {
        let prep = context.downcast_ref::<EgressPrep>().ok_or_else(|| {
            CodecError::Malformed(
                "LLM request preparation requires this plane's EgressPrep context".into(),
            )
        })?;
        if prep.ingress_protocol == super::registry::PROTO_GEMINI {
            super::registry::prepare_validated_tool_choice(&mut self.0)?;
        }
        chat_prepare_for_egress(&mut self.0, prep);
        self.1 = prep.lane_caps;
        Ok(())
    }
    fn egress_representable(&self, egress_proto: &str) -> Result<(), String> {
        if self.0.max_tokens == Some(0) && egress_proto != super::registry::PROTO_ANTHROPIC {
            return Err(format!(
                "Anthropic max_tokens: 0 requests cache prewarming without generation, which cannot be represented by {egress_proto}"
            ));
        }
        if egress_proto == super::registry::PROTO_RESPONSES
            && self
                .0
                .max_tokens
                .is_some_and(|cap| cap < super::registry::MIN_RESPONSES_OUTPUT_TOKENS)
        {
            return Err(String::from("Responses max_output_tokens requires at least 16; raising the requested output cap could generate extra tokens"));
        }
        Ok(())
    }
    fn egress_dropped_controls(&self, egress_proto: &str) -> Vec<&'static str> {
        let mut dropped = Vec::new();
        if let Some(p) = super::proto_codec::protocol_for(egress_proto) {
            p.writer()
                .dropped_egress_controls_for_lane(&self.0, &self.1, &mut dropped);
        }
        dropped
    }
    fn write_egress_request(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        egress_proto: &str,
        model: &str,
    ) -> EgressWire {
        super::proto_codec::protocol_for(egress_proto)
            .map(|p| {
                let writer = p.writer();
                if !writer.carries_image_detail() {
                    warn_dropped_image_details(&self.0);
                }
                // The unshaped body as the contract's tree (the router shapes it afterwards).
                let lane = super::proto_codec::EgressLane {
                    egress: egress_proto,
                    model,
                    caps: &self.1,
                    shape: EgressShape::default(),
                };
                let mut out = Vec::new();
                match writer.write_request_into(host, &self.0, &lane, &mut out) {
                    Ok(()) => match crate::codec::json::parse::<crate::codec::json::Value>(&out) {
                        Ok(value) => EgressWire::Json(value),
                        Err(_) => EgressWire::Unrepresentable {
                            reason: REQUEST_ENCODING_FAILED.into(),
                        },
                    },
                    Err(
                        super::proto_codec::WriteRefusal::Unencodable
                        | super::proto_codec::WriteRefusal::Internal,
                    ) => EgressWire::Unrepresentable {
                        reason: REQUEST_ENCODING_FAILED.into(),
                    },
                    Err(super::proto_codec::WriteRefusal::Ir(error)) => {
                        EgressWire::Unrepresentable {
                            reason: error
                                .provider_signal
                                .unwrap_or_else(|| "request encoding failed".into()),
                        }
                    }
                }
            })
            .unwrap_or_else(|| EgressWire::Bytes(SlabBytes::default()))
    }
    fn write_egress_body(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        egress_proto: &str,
        model: &str,
        shape: EgressShape,
    ) -> EgressWire {
        let Some(p) = super::proto_codec::protocol_for(egress_proto) else {
            return EgressWire::Bytes(SlabBytes::default());
        };
        let writer = p.writer();
        let lane = super::proto_codec::EgressLane {
            egress: egress_proto,
            model,
            caps: &self.1,
            shape,
        };
        let mut out = Vec::new();
        let written = writer.write_request_into(host, &self.0, &lane, &mut out);
        // An `Internal` refusal is written again below, by a call that warns for itself.
        let written_again = matches!(written, Err(super::proto_codec::WriteRefusal::Internal));
        if !written_again && !writer.carries_image_detail() {
            warn_dropped_image_details(&self.0);
        }
        match written {
            Ok(()) => EgressWire::Body(out),
            Err(super::proto_codec::WriteRefusal::Ir(error)) => EgressWire::Unrepresentable {
                reason: error
                    .provider_signal
                    .unwrap_or_else(|| REQUEST_ENCODING_FAILED.into()),
            },
            Err(super::proto_codec::WriteRefusal::Unencodable) => EgressWire::Unrepresentable {
                reason: REQUEST_ENCODING_FAILED.into(),
            },
            // The tree the bridge was handed did not read back: the router's own read of it
            // refuses it as it always has (an internal answer).
            Err(super::proto_codec::WriteRefusal::Internal) => {
                self.write_egress_request(host, egress_proto, model)
            }
        }
    }
}

/// The refusal a request that does not encode carries.
const REQUEST_ENCODING_FAILED: &str = "request encoding failed";

/// The Responses request member no `Response` echoes: the prompt, which can be megabytes.
const RESPONSES_INPUT: &str = "input";
/// The caller streams' prompt member.
const MESSAGES: &str = "messages";

/// What the answer's writer reads of the caller's request, by the caller's dialect, read where the
/// request lies:
///   - OpenAI Chat: whether a stream synthesized from a whole answer ends with a usage chunk
///     (`stream_options.include_usage`), in the shape [`super::proto_stream`] reads it; `None` when
///     the caller did not ask;
///   - Anthropic, Gemini, Bedrock and Cohere: nothing, no writer of theirs reads the request;
///   - Responses: every member but the prompt (a `Response` echoes its settings);
///   - the caller streams (`ag-ui`, `ui-message-stream`) and any dialect not named here: every
///     member, the prompt cut to its last message (the one a continued message takes its id from).
fn request_echo_of(ingress_protocol: &str, request: crate::codec::wire::Raw<'_>) -> Option<Value> {
    use super::registry;
    match ingress_protocol {
        registry::PROTO_OPENAI => request
            .at(&["stream_options", "include_usage"])
            .and_then(crate::codec::wire::Raw::as_bool)
            .filter(|asked| *asked)
            .map(|asked| serde_json::json!({"stream_options": {"include_usage": asked}})),
        registry::PROTO_ANTHROPIC
        | registry::PROTO_GEMINI
        | registry::PROTO_BEDROCK
        | registry::PROTO_COHERE => None,
        registry::PROTO_RESPONSES => echo_members(request, |name, value| {
            if name == RESPONSES_INPUT {
                None
            } else {
                echo_value(value)
            }
        }),
        _ => echo_members(request, |name, value| {
            if name == MESSAGES {
                let last = value.elems().last().and_then(echo_value)?;
                Some(Value::Array(vec![last]))
            } else {
                echo_value(value)
            }
        }),
    }
}

/// The members of the object `request` that `keep` gives a value, the last of a repeated name
/// standing. `None` when the request is not an object.
fn echo_members<'a>(
    request: crate::codec::wire::Raw<'a>,
    keep: impl Fn(&str, crate::codec::wire::Raw<'a>) -> Option<Value>,
) -> Option<Value> {
    use crate::codec::wire::Json as _;

    let mut members = serde_json::Map::new();
    let read = request.members(|name, value| {
        if let Some(value) = keep(&name, value) {
            if let Some(repeated) = members.insert(name.into_owned(), value) {
                crate::codec::ir::ir_json::wipe_json_value(repeated);
            }
        }
    });
    read.then_some(Value::Object(members))
}

/// One member's own tree, read as the request's tree read it.
fn echo_value(value: crate::codec::wire::Raw<'_>) -> Option<Value> {
    crate::codec::json::legacy::parse::<Value>(value.bytes()).ok()
}

impl ChatRespHandle {
    /// Wipe the caller's request members kept for the answer's writer.
    fn wipe_request_echo(&mut self) {
        if let Some(echo) = self.0.request_echo.take() {
            crate::codec::ir::ir_json::wipe_json_value(echo);
        }
    }
}

/// The caller's request members leave no copy behind the answer they were kept for.
impl Drop for ChatRespHandle {
    fn drop(&mut self) {
        self.wipe_request_echo();
    }
}

impl IrHandle for ChatRespHandle {
    fn billing(&self) -> Option<Billing> {
        chat_usage(&self.0)
    }

    fn prepare_for_ingress(
        &mut self,
        ingress_protocol: &str,
        now_epoch: u64,
    ) -> Result<(), &'static str> {
        chat_prepare_for_ingress(&mut self.0, ingress_protocol, now_epoch)?;
        self.2 = true;
        Ok(())
    }

    /// Keep only what `ingress_protocol`'s writer reads of the caller's request
    /// (`request_echo_of`). The request's own bridge tree is never built or copied for it.
    fn apply_request_echo_doc(
        &mut self,
        ingress_protocol: &str,
        request: crate::codec::proto_codec::Doc<'_>,
    ) {
        self.wipe_request_echo();
        self.0.request_echo = request_echo_of(ingress_protocol, request.raw());
    }
    /// Fill-only: names `model` (the name the caller sent, on a cross-protocol answer) when the far
    /// end's answer named none or an empty one. A model the far end reports is never overwritten.
    fn fill_response_model_if_absent(&mut self, model: &str) {
        if !model.is_empty() && self.0.model.as_deref().is_none_or(str::is_empty) {
            self.0.model = Some(model.to_string());
        }
    }
    fn apply_translate_cap(&mut self, cap: usize) {
        self.1 = cap;
    }
    fn wrap_buffered_as_stream(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ingress_protocol: &str,
        elapsed_ms: Option<u64>,
    ) -> Option<Vec<u8>> {
        super::proto_codec::protocol_for(ingress_protocol)
            .and_then(|p| {
                // The answer this re-emission becomes: the frames are written into it.
                let mut frames = Vec::new();
                p.writer()
                    .write_buffered_as_stream(host, &self.0, elapsed_ms, &mut frames)
                    .then_some(frames)
            })
            .or_else(|| {
                if self.2 {
                    super::proto_stream::StreamTranslate::synthesize_from_response(
                        host,
                        ingress_protocol,
                        &self.0,
                        self.1,
                    )
                } else {
                    super::proto_stream::StreamTranslate::resynthesize_own_answer(
                        host,
                        ingress_protocol,
                        &self.0,
                        self.1,
                    )
                }
            })
    }
    fn write_ingress_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ingress_protocol: &str,
        ingress_serves_op: bool,
    ) -> TranslatedResponse {
        if !ingress_serves_op {
            return TranslatedResponse::IngressUnsupported;
        }

        match super::proto_codec::protocol_for(ingress_protocol) {
            Some(p) => {
                let mut out = Vec::new();
                match p
                    .writer()
                    .write_response_into(host, &self.0, None, &mut out)
                {
                    Ok(()) => crate::codec::json::parse::<crate::codec::json::Value>(&out)
                        .map_or(TranslatedResponse::Untranslatable, TranslatedResponse::Json),
                    Err(_) => TranslatedResponse::Untranslatable,
                }
            }
            None => TranslatedResponse::IngressUnsupported,
        }
    }
    fn write_ingress_body(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ingress_protocol: &str,
        ingress_serves_op: bool,
        metrics: Option<ResponseMetrics>,
    ) -> TranslatedResponse {
        if !ingress_serves_op {
            return TranslatedResponse::IngressUnsupported;
        }
        let Some(p) = super::proto_codec::protocol_for(ingress_protocol) else {
            return TranslatedResponse::IngressUnsupported;
        };
        let mut out = Vec::new();
        // Every refusal answers as the tree path's did: a document that does not cross, does not
        // read back or does not serialize is not translatable.
        match p
            .writer()
            .write_response_into(host, &self.0, metrics, &mut out)
        {
            Ok(()) => TranslatedResponse::Body(out),
            Err(_) => TranslatedResponse::Untranslatable,
        }
    }
}

/// A protocol's chat operation. The field names the protocol whose `proto_codec` reader/writer are
/// this instance's codec; `read_request`/`read_response` yield `Box<dyn IrHandle>` (a
/// `ChatReqHandle`/`ChatRespHandle`) and the write half runs on those handles by egress-protocol
/// string.
pub struct ChatOperation(pub &'static str);

impl ChatOperation {
    fn proto(&self) -> Option<super::proto_codec::Protocol> {
        super::proto_codec::protocol_for(self.0)
    }
}

/// The refusal text for a chat operation named with no protocol behind it.
fn unknown_protocol(name: &str) -> String {
    // TODO(cold): the refusal names the protocol that has no chat codec.
    format!("unknown protocol {name}")
}

/// A dialect reader's refusal rendered as the operation's error text.
fn debug_text(e: &dyn std::fmt::Debug) -> String {
    // TODO(cold): a refused body carries its reader's refusal text.
    format!("{e:?}")
}

/// A JSON parse failure rendered as the operation's error text.
fn display_text(e: &dyn std::fmt::Display) -> String {
    // TODO(cold): an unparseable body carries its parser's message.
    e.to_string()
}

/// A body a reader refused, rendered as the operation's error text. A document the wire reader
/// refused (it keeps no parser message) is named in the parser's own words, as a body the shared
/// tree refused is (the error-text goldens, DES-PLANE-JSON r3 4.1): the refused bytes are parsed
/// again only on this refusal path; the wire reader's own word stands when that parser takes them.
/// A dialect refusal (Ir) takes the same path: the wire bound admits a document the parser refuses
/// (its recursion limit), and that body keeps the parser's text.
pub(crate) fn refused_text(
    body: &[u8],
    refused: &crate::codec::proto_codec::BodyRefused,
) -> String {
    use crate::codec::proto_codec::BodyRefused;
    match refused {
        BodyRefused::Tree(e) => display_text(e),
        BodyRefused::Document(e) => parser_text_or(body, e),
        BodyRefused::Ir(e) => parser_text_or(body, e),
    }
}

/// The parser's text for a refused body it also refuses, else the reader's own refusal.
fn parser_text_or(body: &[u8], refusal: &dyn std::fmt::Debug) -> String {
    match serde_json::from_slice::<Value>(body) {
        Err(parser) => display_text(&parser),
        Ok(_) => debug_text(refusal),
    }
}

/// Count one whole-answer DOM build (test builds only).
#[inline]
fn counted_answer_dom() {
    #[cfg(test)]
    answer_dom_count::bump();
}

/// Validate a chat response once, retaining its provider-failure classification and usage tap.
/// A caller needing output facts observes the same decoded IR before it is released.
/// The third value is `true` when the dialect's reader REFUSED the body: any usage then given was
/// recovered from a body the tap did not read (designer 1A, l8), never a block the tap read.
///
/// SR5 ASK-1: a dialect whose reader reads the answer where it lies
/// ([`crate::codec::registry::reads_response_in_place`]: every chat dialect) is read so, with no
/// shared tree and no copy of the answer; any other dialect reads it through the shared tree.
#[cfg(test)]
pub(crate) fn inspect_response_usage(
    host: &dyn crate::codec::cells::CodecHost,
    ingress_protocol: &str,
    body: &[u8],
    observe_ir: impl FnOnce(&IrResponse),
) -> Inspection {
    inspect_response_usage_inner(false, true, host, ingress_protocol, body, None, observe_ir)
}

/// Validate a chat response when the caller has already validated `body` with
/// [`crate::codec::wire::scan::valid_span`], avoiding a second full scan of the response JSON.
/// When `needs_ir` is `false`, dialects with a specialized single-pass usage extractor skip
/// decoding the full [`IrResponse`] while preserving exact validation and billing parity.
pub(crate) fn inspect_response_usage_validated(
    host: &dyn crate::codec::cells::CodecHost,
    ingress_protocol: &str,
    body: &[u8],
    validated_span: Option<(usize, usize)>,
    needs_ir: bool,
    observe_ir: impl FnOnce(&IrResponse),
) -> Inspection {
    inspect_response_usage_inner(
        false,
        needs_ir,
        host,
        ingress_protocol,
        body,
        validated_span,
        observe_ir,
    )
}

/// Plain whole-integer exact billed token counts carried inline without allocating
/// `Arc<BTreeMap<String, Count>>`. Every present count fits a signed 64-bit micro-unit ledger
/// column (`<= 9_223_372_036_854`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FastExactTokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
}

impl FastExactTokens {
    #[must_use]
    pub(crate) const fn is_empty(self) -> bool {
        self.input.is_none() && self.output.is_none() && self.cache_read.is_none()
    }

    #[must_use]
    pub(crate) fn into_token_usage(self) -> busbar_plugin_sdk::billing::TokenUsage {
        use busbar_plugin_sdk::billing::TokenUsage;
        use busbar_plugin_sdk::count::Count;
        use std::collections::BTreeMap;

        let mut exact = BTreeMap::new();
        let mut out = TokenUsage::default();
        if let Some(inp) = self.input {
            if let Ok(c) = Count::from_integer(i128::from(inp)) {
                exact.insert("input".to_owned(), c);
                out.input = inp;
            }
        }
        if let Some(comp) = self.output {
            if let Ok(c) = Count::from_integer(i128::from(comp)) {
                exact.insert("output".to_owned(), c);
                out.output = comp;
            }
        }
        if let Some(cr) = self.cache_read {
            if let Ok(c) = Count::from_integer(i128::from(cr)) {
                exact.insert("cache_read".to_owned(), c);
                out.cache_read = Some(cr);
            }
        }
        out.exact_counts = Some(exact);
        out
    }
}

/// Usage returned by the zero-DOM fast inspection path: inline whole counts for the common case,
/// or a full [`busbar_plugin_sdk::billing::TokenUsage`] for edge cases and non-OpenAI dialects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FastUsage {
    Fast(FastExactTokens),
    Full(busbar_plugin_sdk::billing::TokenUsage),
}

impl FastUsage {
    #[must_use]
    pub(crate) fn into_token_usage(self) -> busbar_plugin_sdk::billing::TokenUsage {
        match self {
            Self::Fast(fast) => fast.into_token_usage(),
            Self::Full(full) => full,
        }
    }
}

/// What [`inspect_response_usage_validated`] found: the far end reported a failure, the tap's
/// usage (or its fault), and the dialect's reader refused the body.
pub(crate) type Inspection = (
    bool,
    Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault>,
    bool,
);

/// Allocation-free variant of [`Inspection`] for the no-output-gate hot path.
pub(crate) type FastInspection = (
    bool,
    Result<Option<FastUsage>, crate::codec::cells::UsageTapFault>,
    bool,
);

/// Fast-path chat usage inspection when no output gate needs the decoded IR (`needs_ir == false`).
/// Returns `Some(FastInspection)` for dialects with a fast zero-DOM usage tap, avoiding
/// `BTreeMap<String, Count>` and `String` allocations on plain whole-integer OpenAI responses.
pub(crate) fn inspect_response_usage_validated_fast(
    ingress_protocol: &str,
    body: &[u8],
    validated_span: Option<(usize, usize)>,
) -> Option<FastInspection> {
    crate::codec::registry::inspect_response_usage_fast_inline(
        ingress_protocol,
        body,
        validated_span,
    )
}

/// [`inspect_response_usage_validated`], or with `dom` the tree read every dialect took before SR5 ASK-1: the
/// whole answer parsed into the shared tree and handed to the dialect's tree reader (which, for a
/// reader that reads documents, writes it back to bytes). Production passes `false`; `true` is the
/// reference the differential fuzz (`fuzzing::usage_dom`) and its seeded test compare against.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn inspect_response_usage_with(
    dom: bool,
    host: &dyn crate::codec::cells::CodecHost,
    ingress_protocol: &str,
    body: &[u8],
    observe_ir: impl FnOnce(&IrResponse),
) -> Inspection {
    inspect_response_usage_inner(dom, true, host, ingress_protocol, body, None, observe_ir)
}

fn inspect_response_usage_inner(
    dom: bool,
    needs_ir: bool,
    host: &dyn crate::codec::cells::CodecHost,
    ingress_protocol: &str,
    body: &[u8],
    validated_span: Option<(usize, usize)>,
    observe_ir: impl FnOnce(&IrResponse),
) -> Inspection {
    if !dom && !needs_ir {
        if let Some(fast) = crate::codec::registry::inspect_response_usage_fast(
            ingress_protocol,
            body,
            validated_span,
        ) {
            return fast;
        }
    }
    let mut reported_failure = false;
    let mut refused = false;
    let tapped = (|| {
        use crate::codec::cells::UsageTapFault;
        let Some(p) = super::proto_codec::protocol_for(ingress_protocol) else {
            crate::codec::diagnostics::diag_debug!(
                crate::codec::diagnostics::USAGE_TAP_UNKNOWN_PROTOCOL,
                protocol = ingress_protocol,
                "usage tap: unknown ingress protocol for a same-protocol 2xx body; \
                 billing 0 tokens for this request"
            );
            return Err(UsageTapFault::UnknownProtocol);
        };
        if crate::codec::registry::requires_unique_json(ingress_protocol)
            && crate::codec::json::validate_unique_json(body).is_err()
        {
            return Err(UsageTapFault::BadJson);
        }
        if !dom && crate::codec::registry::reads_response_in_place(ingress_protocol) {
            // The answer read where it lies. `scan::valid_span` refuses exactly what the tree read
            // refuses (SR5's differential proof), and hands the trimmed `Raw` directly to
            // `read_response_validated` so the body is validated at most once.
            let Some((start, end)) =
                validated_span.or_else(|| crate::codec::wire::scan::valid_span(body))
            else {
                crate::codec::diagnostics::diag_debug!(crate::codec::diagnostics::USAGE_TAP_BAD_JSON,
                    protocol = ingress_protocol,
                    error = %crate::codec::json::parse_err_log(body.len()),
                    "usage tap: failed to parse a same-protocol 2xx body as JSON"
                );
                return Err(UsageTapFault::BadJson);
            };
            let doc = crate::codec::wire::Raw::new(&body[start..end]);
            return match p.reader().read_response_validated(host, body, doc) {
                Ok(ir) => {
                    observe_ir(&ir);
                    Ok(Some(ir.usage.to_token_usage()))
                }
                Err(refusal) => {
                    use crate::codec::proto_codec::BodyRefused;
                    refused = true;
                    // A document the reader's check refused is the tree read's `ir_parse` refusal.
                    reported_failure = match &refusal {
                        BodyRefused::Ir(e) => {
                            e.provider_signal.as_deref()
                                != Some(crate::codec::framework::SIGNAL_IR_PARSE)
                        }
                        BodyRefused::Tree(_) | BodyRefused::Document(_) => false,
                    };
                    // Cold: only a refused answer is read again, for the usage the dialect recovers
                    // from it independently (as the tree read did); its tree, when a bridging
                    // reader builds one, is counted.
                    let tree = crate::codec::proto_codec::TreeCell::new();
                    let recovered = crate::codec::proto_codec::AnswerDoc::read(body, &tree)
                        .and_then(|answer| {
                            p.reader()
                                .recover_response_usage_doc(answer.masked(ingress_protocol))
                        });
                    if tree.get().is_some() {
                        counted_answer_dom();
                    }
                    if let Some(usage) = recovered {
                        return Ok(Some(usage));
                    }
                    crate::codec::plane_debug!(
                        protocol = ingress_protocol,
                        error = ?refusal,
                        "usage tap: read_response failed to decode a same-protocol 2xx body; \
                         billing 0 tokens for this request"
                    );
                    Err(UsageTapFault::Decode)
                }
            };
        }
        counted_answer_dom();
        // The masked view: its bridge tree is the tree this read built before (`legacy::parse`,
        // then the dialect's ambiguous-usage mask), built once for both reads below.
        let cell = crate::codec::proto_codec::TreeCell::new();
        let Some(answer) = crate::codec::proto_codec::AnswerDoc::read(body, &cell) else {
            crate::codec::diagnostics::diag_debug!(crate::codec::diagnostics::USAGE_TAP_BAD_JSON,
                protocol = ingress_protocol,
                error = %crate::codec::json::parse_err_log(body.len()),
                "usage tap: failed to parse a same-protocol 2xx body as JSON"
            );
            return Err(UsageTapFault::BadJson);
        };
        let answer = answer.masked(ingress_protocol);
        match p.reader().read_response_doc(host, answer) {
            Ok(ir) => {
                observe_ir(&ir);
                Ok(Some(ir.usage.to_token_usage()))
            }
            Err(e) => {
                refused = true;
                reported_failure =
                    e.provider_signal.as_deref() != Some(crate::codec::framework::SIGNAL_IR_PARSE);
                if let Some(usage) = p.reader().recover_response_usage_doc(answer) {
                    return Ok(Some(usage));
                }
                crate::codec::plane_debug!(
                    protocol = ingress_protocol,
                    error = ?e,
                    "usage tap: read_response failed to decode a same-protocol 2xx body; \
                     billing 0 tokens for this request"
                );
                Err(UsageTapFault::Decode)
            }
        }
    })();
    (reported_failure, tapped, refused)
}

impl OperationHandler for ChatOperation {
    fn has_prompt_cache_controls(&self) -> bool {
        matches!(self.0, "openai" | "responses")
    }
    #[cfg(test)]
    fn streaming(&self) -> bool {
        true
    }
    fn taps_usage(&self) -> bool {
        true
    }
    fn stream_member(&self) -> Option<&'static str> {
        Some("stream")
    }
    fn wants_stream(&self, body: crate::codec::wire::Raw<'_>) -> bool {
        body.member("stream")
            .and_then(crate::codec::wire::Raw::as_bool)
            .unwrap_or(false)
    }
    fn affinity_member(&self) -> Option<&'static str> {
        Some("system")
    }
    fn body_affinity_key<'a>(
        &self,
        body: crate::codec::wire::Raw<'a>,
    ) -> Option<std::borrow::Cow<'a, str>> {
        use crate::codec::wire::Json as _;
        body.member("system")
            .and_then(|s| s.text())
            .filter(|s| !s.is_empty())
    }
    fn extract_usage(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ingress_protocol: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault>
    {
        inspect_response_usage_validated(host, ingress_protocol, body, None, false, |_| {}).1
    }

    fn recover_response_billing(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<Billing> {
        let tree = crate::codec::proto_codec::TreeCell::new();
        let answer = crate::codec::proto_codec::AnswerDoc::read(body, &tree)?.masked(self.0);
        let protocol = self.proto()?;
        let reader = protocol.reader();

        if reader.read_response_doc(host, answer).is_err_and(|error| {
            error.provider_signal.as_deref() != Some(crate::codec::framework::SIGNAL_IR_PARSE)
        }) {
            return None;
        }
        reader
            .recover_response_usage_doc(answer)
            .map(Billing::Tokens)
    }

    #[cfg(test)]
    fn read_request_value(&self, v: &Value) -> Result<Box<dyn IrHandle>, IngressReject> {
        let p = self
            .proto()
            .ok_or_else(|| IngressReject::BadRequest(unknown_protocol(self.0)))?;
        p.reader()
            .read_request(v)
            .map(|r| Box::new(ChatReqHandle(r, Default::default())) as Box<dyn IrHandle>)
            .map_err(|e| IngressReject::BadRequest(debug_text(&e)))
    }
    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        let p = self
            .proto()
            .ok_or_else(|| IngressReject::BadRequest(unknown_protocol(self.0)))?;
        p.reader()
            .read_request_doc(doc)
            .map(|r| Box::new(ChatReqHandle(r, Default::default())) as Box<dyn IrHandle>)
            .map_err(|e| IngressReject::BadRequest(debug_text(&e)))
    }
    #[cfg(test)]
    fn read_response_value(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        v: &Value,
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        let p = self
            .proto()
            .ok_or_else(|| CodecError::Malformed(unknown_protocol(self.0)))?;
        p.reader()
            .read_response(host, v)
            .map(|r| {
                Box::new(ChatRespHandle(
                    r,
                    crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                    false,
                )) as Box<dyn IrHandle>
            })
            .map_err(|e| CodecError::Malformed(debug_text(&e)))
    }
    fn read_response_doc(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        let p = self
            .proto()
            .ok_or_else(|| CodecError::Malformed(unknown_protocol(self.0)))?;
        p.reader()
            .read_response_doc(host, answer)
            .map(|r| {
                Box::new(ChatRespHandle(
                    r,
                    crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                    false,
                )) as Box<dyn IrHandle>
            })
            .map_err(|e| CodecError::Malformed(debug_text(&e)))
    }
    fn read_request(
        &self,
        body: &[u8],
        _content_type: &str,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        let p = self
            .proto()
            .ok_or_else(|| IngressReject::BadRequest(unknown_protocol(self.0)))?;
        p.reader()
            .read_request_body(body)
            .map(|r| Box::new(ChatReqHandle(r, Default::default())) as Box<dyn IrHandle>)
            .map_err(|refused| IngressReject::BadRequest(refused_text(body, &refused)))
    }
    fn read_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        wire: &[u8],
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        if crate::codec::registry::requires_unique_json(self.0) {
            crate::codec::json::validate_unique_json(wire).map_err(|_| {
                CodecError::Malformed("ambiguous or malformed provider JSON".into())
            })?;
        }
        let p = self
            .proto()
            .ok_or_else(|| CodecError::Malformed(unknown_protocol(self.0)))?;
        p.reader()
            .read_response_body(host, wire)
            .map(|r| {
                Box::new(ChatRespHandle(
                    r,
                    crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                    false,
                )) as Box<dyn IrHandle>
            })
            .map_err(|refused| CodecError::Malformed(refused_text(wire, &refused)))
    }
}

/// Test-only: how many trees (DOMs) of a whole answer this thread's usage taps have built. The tree
/// read also re-serializes the answer for a dialect reader that reads a document (a copy of the
/// answer), so one count is one tree and one copy. SR5 ASK-1: a buffered same-dialect answer whose
/// reader reads in place builds none.
#[cfg(test)]
pub(crate) mod answer_dom_count {
    use std::cell::Cell;

    thread_local! {
        static BUILDS: Cell<usize> = const { Cell::new(0) };
    }

    /// One answer DOM was built.
    pub(crate) fn bump() {
        BUILDS.with(|b| b.set(b.get() + 1));
    }

    /// The count since the last [`reset`].
    pub(crate) fn builds() -> usize {
        BUILDS.with(Cell::get)
    }

    /// Start counting from zero.
    pub(crate) fn reset() {
        BUILDS.with(|b| b.set(0));
    }
}
