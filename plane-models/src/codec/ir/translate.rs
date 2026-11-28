// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The cross-dialect translate pipeline (#83a SD-3: dialect machinery). Translating one dialect's
//! request or response into another's (read through the ingress cell, prepare, write through the
//! egress dialect) is this plane's own rule (Law 5), so it lives with the dialects: the
//! [`TranslateCodec`](crate::codec::translate::TranslateCodec) entrypoint, blanket-implemented for
//! every codec cell, and the values its two directions read from and answer with.

use crate::codec::cells::{
    CodecError, EgressWire, IngressReject, OperationHandler, TranslatedResponse,
};
use crate::codec::egress_prep::EgressPrep;
use crate::sdk::ir::facts::IrFacts;
use busbar_plugin_sdk::billing::Billing;
use serde_json::Value;
use std::collections::BTreeSet;

/// What a request-translation hop reads from: a parsed JSON object `Value` (the value-codec fast
/// path chat overrides to avoid a re-serialize), or opaque bytes plus content-type (a
/// multipart/binary wire the byte codec owns). [`TranslateCodec`] branches on this.
pub enum TranslateReqInput<'a> {
    /// A JSON-object body, routed through the value codecs.
    Json(&'a Value),
    /// An opaque/binary body (multipart transcription, audio speech), routed through the byte codecs.
    Opaque {
        bytes: &'a [u8],
        content_type: &'a str,
    },
}

/// The result of a cross-protocol request translation: the egress wire plus what did not cross (the
/// controls the egress dialect dropped, then every other dropped member by wire path in
/// `codec::drops`) for the seam's audit-and-allow event.
pub struct TranslatedRequest {
    pub wire: EgressWire,
    pub dropped_controls: Vec<String>,
    pub audio_translation: bool,
}

/// Why a cross-protocol request translation could not proceed: three terminal outcomes. The seam
/// owns the projection into an ingress-native error, so the entrypoint names no HTTP shape.
pub enum TranslateReqReject {
    /// The ingress reader refused the body; the caller renders `ingress_reject_response`.
    Ingress(IngressReject),
    /// The egress protocol does not serve this operation; the caller renders the 404
    /// (`DETAIL_MODEL_UNSUPPORTED_OPERATION`).
    EgressUnsupported,
    /// The egress dialect cannot represent the request without silent loss; the caller renders a 400
    /// carrying `reason`.
    Unrepresentable(String),
}

/// What a non-stream response-translation hop reads from: the upstream 2xx body, a JSON answer's
/// view (value-codec path; its tree built only for a reader that bridges) or opaque bytes (a
/// non-JSON wire such as speech audio).
pub enum TranslateRespInput<'a> {
    /// A JSON answer, checked, read through [`OperationHandler::read_response_doc`].
    Json(crate::codec::proto_codec::AnswerDoc<'a>),
    /// An opaque/binary answer, routed through the byte codecs.
    Opaque(&'a [u8]),
}

/// The single neutral translate entrypoint on the codec cell (G6 step 4). Every request/response hop
/// flows through it so core never orchestrates the concrete read, prepare, write pipeline:
/// `wire.rs`'s request seam calls [`Self::translate_request`], the engine's non-stream response arm
/// calls [`Self::translate_response`], and the hook / lazy-body side calls [`Self::read_facts`] /
/// [`Self::read_facts_value`].
pub trait TranslateCodec: OperationHandler {
    /// Cross-protocol request translation: `self` is the ingress codec (it reads), `egress` the
    /// lane's codec (it writes).
    ///   - Opaque: read, `prepare_for_egress`, representability guard, egress byte write with the
    ///     lane model. The caller resolves and 404-checks `egress`, so it is always `Some` here.
    ///   - JSON: read, `prepare_for_egress`, (egress absent gives [`TranslateReqReject::EgressUnsupported`]),
    ///     representability guard, collect dropped controls, egress `write_request_value` (`Some` is a
    ///     JSON body the router still post-shapes; `None` is `set_model` + `write_request` bytes).
    ///
    /// `prep` is this plane's resolved preparation context; `model` is the resolved lane wire model.
    fn translate_request(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        input: TranslateReqInput<'_>,
        egress_proto: Option<&str>,
        prep: &EgressPrep,
        model: &str,
    ) -> Result<TranslatedRequest, TranslateReqReject> {
        if self.has_prompt_cache_controls() {
            let (body, bytes) = match &input {
                TranslateReqInput::Json(value) => (Some(*value), &[][..]),
                TranslateReqInput::Opaque { bytes, .. } => (None, *bytes),
            };
            super::prompt_cache::validate_request_bytes(
                prep.ingress_protocol,
                egress_proto.unwrap_or_default(),
                prep.lane_caps,
                body,
                bytes,
            )
            .map_err(|message| TranslateReqReject::Unrepresentable(message.into()))?;
        }
        match input {
            TranslateReqInput::Opaque {
                bytes,
                content_type,
            } => {
                let mut ir = self
                    .read_request(bytes, content_type)
                    .map_err(TranslateReqReject::Ingress)?;
                ir.prepare_for_egress(prep)
                    .map_err(|CodecError::Malformed(reason)| {
                        TranslateReqReject::Unrepresentable(reason)
                    })?;

                let egress_proto = egress_proto.ok_or(TranslateReqReject::EgressUnsupported)?;
                ir.egress_representable(egress_proto)
                    .map_err(TranslateReqReject::Unrepresentable)?;

                let bytes = ir.write_egress_request_bytes(egress_proto, model);

                if bytes.is_empty() {
                    // TODO(cold): the refusal names the egress protocol the request cannot reach.
                    let reason = format!("this request cannot be written onto {egress_proto}");
                    return Err(TranslateReqReject::Unrepresentable(reason));
                }
                Ok(TranslatedRequest {
                    wire: EgressWire::Bytes(bytes),
                    dropped_controls: Vec::new(),
                    audio_translation: ir.translates_audio_to_english(),
                })
            }
            TranslateReqInput::Json(v) => {
                let seam = crate::codec::ir::drops::Seam {
                    direction: crate::codec::ir::drops::Direction::Request,
                    ingress: prep.ingress_protocol,
                    egress: egress_proto.unwrap_or_default(),
                };
                let (written, dropped) = crate::codec::ir::drops::scope(seam, || {
                    let mut ir = self
                        .read_request_value(v)
                        .map_err(TranslateReqReject::Ingress)?;
                    ir.prepare_for_egress(prep)
                        .map_err(|CodecError::Malformed(reason)| {
                            TranslateReqReject::Unrepresentable(reason)
                        })?;

                    crate::codec::proto_codec::with_reader(prep.ingress_protocol, |r| {
                        crate::codec::ir::drops::note_unmodelled_blocks(
                            r.grammar().request_blocks,
                            v,
                            crate::codec::ir::drops::UNMODELLED_REQUEST_BLOCK,
                        )
                    });

                    let egress_proto = egress_proto.ok_or(TranslateReqReject::EgressUnsupported)?;
                    if let Err(reason) = ir.egress_representable(egress_proto) {
                        return Err(TranslateReqReject::Unrepresentable(reason));
                    }
                    let controls = ir.egress_dropped_controls(egress_proto);

                    let wire = ir.write_egress_body(host, egress_proto, model, prep.egress_shape);

                    if let EgressWire::Unrepresentable { reason } = wire {
                        return Err(TranslateReqReject::Unrepresentable(reason));
                    }
                    Ok((wire, controls, ir.translates_audio_to_english()))
                });
                let (wire, controls, audio_translation) = written?;

                let dropped_controls = merge_dropped_paths(
                    controls.into_iter().map(|control| {
                        crate::codec::ir::drops::wire_path(prep.ingress_protocol, control, &[])
                    }),
                    dropped,
                );
                Ok(TranslatedRequest {
                    wire,
                    dropped_controls,
                    audio_translation,
                })
            }
        }
    }

    /// Read the request facts the hook seam / lazy-body projects from: the one read through this
    /// codec's reader, projected to [`IrFacts`].
    fn read_facts_value(&self, v: &Value) -> Result<Box<dyn IrFacts + Send + Sync>, IngressReject> {
        Ok(self.read_request_value(v)?.facts())
    }

    /// Byte-codec sibling of [`Self::read_facts_value`], for an opaque/multipart body whose caller
    /// text is reachable only through the byte reader.
    fn read_facts(
        &self,
        wire: &[u8],
        content_type: &str,
    ) -> Result<Box<dyn IrFacts + Send + Sync>, IngressReject> {
        Ok(self.read_request(wire, content_type)?.facts())
    }

    /// Cross-protocol non-stream response translation: `self` is the egress codec (it reads the
    /// upstream 2xx body), `ingress_op`/`ingress_writer` write the caller's dialect.
    ///   - read (`read_response` / `read_response_doc`, `Err` is [`CodecError`]), capture the
    ///     billable usage from the pre-`prepare_for_ingress` IR, fill the serving model from
    ///     `lane_model` iff the upstream body carried none
    ///     ([`crate::sdk::ir::handle::IrHandle::fill_response_model_if_absent`]), then
    ///     `prepare_for_ingress`;
    ///   - JSON, wants-stream: `wrap_buffered_as_stream` `Some` gives [`TranslatedResponse::StreamFrames`];
    ///   - JSON: ingress absent gives [`TranslatedResponse::IngressUnsupported`]; else
    ///     `write_response_value` (`Some` is [`TranslatedResponse::Json`], `None`
    ///     [`TranslatedResponse::Typed`]);
    ///   - Opaque: ingress present gives [`TranslatedResponse::Typed`], absent
    ///     [`TranslatedResponse::Untranslatable`].
    ///
    /// The returned usage is always the read IR's (`ir.usage()`), which the caller bills before
    /// rendering, so a read-succeeded-but-undelivered terminal (404 / 500) still bills. The caller
    /// keeps telemetry, the untranslatable-metadata warn, billing, budget accounting, response-metrics
    /// injection, the gemini-array wrap and all response building.
    ///
    /// `same_protocol`: the answer is in the caller's dialect; the cross-protocol `prepare_for_ingress`
    /// is not applied (contract: `IrHandle::prepare_for_ingress`).
    #[allow(clippy::too_many_arguments)]
    fn translate_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        input: TranslateRespInput<'_>,

        ingress_serves_op: bool,
        ingress_protocol: &str,
        same_protocol: bool,

        lane_model: &str,
        now: u64,
        wants_stream: bool,
        elapsed_ms: Option<u64>,
        metrics: Option<crate::codec::cells::ResponseMetrics>,

        ingress_request_body: Option<&Value>,

        translate_cap: usize,
    ) -> Result<(Option<Billing>, TranslatedResponse), CodecError> {
        match input {
            TranslateRespInput::Opaque(bytes) => {
                let mut ir = self.read_response(host, bytes)?;
                let usage = ir.billing();
                ir.fill_response_model_if_absent(lane_model);
                if let Some(body) =
                    ingress_request_body.and_then(crate::codec::json::legacy::to_contract)
                {
                    ir.apply_request_echo(&body);
                }
                if !same_protocol && ir.prepare_for_ingress(ingress_protocol, now).is_err() {
                    return Ok((usage, TranslatedResponse::Untranslatable));
                }

                Ok((
                    usage,
                    ir.write_ingress_response_bytes(host, ingress_protocol, ingress_serves_op),
                ))
            }
            TranslateRespInput::Json(answer) => {
                let mut ir = self.read_response_doc(host, answer)?;
                Ok(write_response_ir(
                    host,
                    ir.as_mut(),
                    ingress_serves_op,
                    ingress_protocol,
                    same_protocol,
                    lane_model,
                    now,
                    wants_stream,
                    elapsed_ms,
                    metrics,
                    ingress_request_body,
                    translate_cap,
                ))
            }
        }
    }
}

/// Render a response already decoded by the whole-answer seam, retaining its original billing.
///
/// `same_protocol`: the answer is in the caller's dialect; the cross-protocol `prepare_for_ingress` is
/// not applied (contract: `IrHandle::prepare_for_ingress`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_response_ir(
    host: &dyn crate::codec::cells::CodecHost,
    ir: &mut dyn crate::sdk::ir::handle::IrHandle,
    ingress_serves_op: bool,
    ingress_protocol: &str,
    same_protocol: bool,
    lane_model: &str,
    now: u64,
    wants_stream: bool,
    elapsed_ms: Option<u64>,
    metrics: Option<crate::codec::cells::ResponseMetrics>,
    ingress_request_body: Option<&Value>,
    translate_cap: usize,
) -> (Option<Billing>, TranslatedResponse) {
    let usage = ir.billing();
    ir.fill_response_model_if_absent(lane_model);
    if let Some(body) = ingress_request_body.and_then(crate::codec::json::legacy::to_contract) {
        ir.apply_request_echo(&body);
    }
    ir.apply_translate_cap(translate_cap);
    if !same_protocol && ir.prepare_for_ingress(ingress_protocol, now).is_err() {
        return (usage, TranslatedResponse::Untranslatable);
    }
    if wants_stream {
        if let Some(frames) = ir.wrap_buffered_as_stream(host, ingress_protocol, elapsed_ms) {
            return (usage, TranslatedResponse::StreamFrames(frames));
        }
    }
    (
        usage,
        ir.write_ingress_body(host, ingress_protocol, ingress_serves_op, metrics),
    )
}

/// Keep controls first and ordinary drops in encounter order. A value-qualified earlier path
/// (`tool_choice=none`) also names its unqualified drop (`tool_choice`), in that direction only.
fn merge_dropped_paths(
    controls: impl IntoIterator<Item = String>,
    dropped: Vec<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut named = BTreeSet::new();
    for path in controls {
        if named.insert(path.clone()) {
            out.push(path);
        }
    }
    for path in dropped {
        let prefix = format!("{path}=");

        let covered = named.contains(&path)
            || named
                .range(prefix.clone()..)
                .next()
                .is_some_and(|prior| prior.starts_with(&prefix));
        if !covered {
            named.insert(path.clone());
            out.push(path);
        }
    }
    out
}

impl<T: OperationHandler + ?Sized> TranslateCodec for T {}

#[cfg(test)]
#[path = "../tests/egress_wire_tests.rs"]
mod egress_wire_tests;

#[cfg(test)]
#[path = "../tests/drop_merge_tests.rs"]
mod drop_merge_tests;
