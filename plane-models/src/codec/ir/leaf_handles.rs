// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The six leaf-op `IrHandle`s: embeddings / image / rerank / moderation / transcription / speech.

use crate::codec::cells::{EgressWire, TranslatedResponse};
use crate::codec::ir::audio::{SpeechReq, SpeechResp, TranscriptionReq, TranscriptionResp};
use crate::codec::ir::embeddings::{EmbeddingsOrigin, EmbeddingsReq, EmbeddingsResp, EncFmt};
use crate::codec::ir::image::{ImageReq, ImageResp};
use crate::codec::ir::moderation::{ModerationReq, ModerationResp};
use crate::codec::ir::rerank::{RerankReq, RerankResp};
use crate::sdk::ir::facts::IrFacts;
use crate::sdk::ir::handle::sealed::Sealed;
use crate::sdk::ir::handle::IrHandle;
use busbar_plugin_sdk::billing::Billing;
use busbar_plugin_sdk::bounded::SlabBytes;

/// A leaf dialect writer's request body as the contract's byte slab the handle hands the engine.
fn slab(body: &[u8]) -> SlabBytes {
    SlabBytes::from(body)
}

/// The refusal a transcription writer's empty write becomes: a request always carries its model, so
/// a writer that wrote nothing refused it (invalid audio or a form delimiter in its bytes).
fn unwritable(egress_proto: &str) -> String {
    // TODO(cold): the refusal names the egress protocol the audio cannot reach.
    format!(
        "this request cannot be written onto {egress_proto}: its audio cannot be represented in \
         the form it would be sent in"
    )
}

/// One leaf operation's request and response handles over its `leaf_codec` writers. The request
/// writes the egress dialect's JSON (else, with the model stamped, opaque bytes); the response writes
/// the ingress dialect's answer (the writer's own JSON bytes, else the typed bytes).
macro_rules! leaf_handles {
    ($req:ident($req_ir:ty), $resp:ident($resp_ir:ty), $write_req:ident, $write_resp:ident,
     req_billing: $req_billing:tt, resp_billing: $resp_billing:tt, refuse_empty: $refuse:tt, refuse_empty_response: $resp_refuse:tt) => {
        pub struct $req(pub $req_ir);
        pub struct $resp(pub $resp_ir);
        impl Sealed for $req {}
        impl Sealed for $resp {}

        impl IrHandle for $req {
            leaf_handles!(@billing $req_billing);
            leaf_handles!(@prep $req);
            leaf_handles!(@representable $req);
            fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
                Box::new(self.0.clone())
            }
            fn write_egress_request(
                &mut self,
                _host: &dyn crate::codec::cells::CodecHost,
                egress_proto: &str,
                model: &str,
            ) -> EgressWire {
                leaf_handles!(@format $req, self.0, egress_proto);
                leaf_handles!(@prepare_model $req, self.0, egress_proto, model);
                let bytes = super::leaf_codec::$write_req(egress_proto, &self.0);
                leaf_handles!(@refuse $refuse bytes egress_proto);
                match busbar_plugin_sdk::json::parse_value(&bytes) {
                    Ok(v) => EgressWire::Json(v),
                    Err(_) if self.0.model == model => EgressWire::Bytes(slab(&bytes)),
                    Err(_) => {
                        model.clone_into(&mut self.0.model);
                        EgressWire::Bytes(slab(&super::leaf_codec::$write_req(egress_proto, &self.0)))
                    }
                }
            }
            fn write_egress_request_bytes(&mut self, egress_proto: &str, model: &str) -> SlabBytes {
                leaf_handles!(@format_bytes $req, self.0, egress_proto);
                model.clone_into(&mut self.0.model);
                slab(&super::leaf_codec::$write_req(egress_proto, &self.0))
            }
        }

        impl IrHandle for $resp {
            leaf_handles!(@billing $resp_billing);
            leaf_handles!(@response_echo $resp);
            leaf_handles!(@response_fill $resp);
            fn write_ingress_response(
                &self,
                _host: &dyn crate::codec::cells::CodecHost,
                ingress_proto: &str,
                serves_op: bool,
            ) -> TranslatedResponse {
                if !serves_op {
                    return TranslatedResponse::IngressUnsupported;
                }
                let filled = leaf_handles!(@fill $resp, _host, ingress_proto, &self.0);
                let wb = super::leaf_codec::$write_resp(ingress_proto, filled.as_ref().unwrap_or(&self.0));
                leaf_handles!(@refuse_response $resp_refuse wb);
                if wb.bytes.is_empty()
                    || wb.content_type.as_bytes()
                        != crate::codec::protocol::APPLICATION_JSON.as_bytes()
                {
                    return TranslatedResponse::Typed(wb);
                }
                // The writer wrote the final document: it is delivered as it is, never read back.
                TranslatedResponse::Body(wb.bytes.as_slice().to_vec())
            }
            fn write_ingress_response_bytes(
                &self,
                _host: &dyn crate::codec::cells::CodecHost,
                ingress_proto: &str,
                serves_op: bool,
            ) -> TranslatedResponse {
                if !serves_op {
                    return TranslatedResponse::Untranslatable;
                }
                let filled = leaf_handles!(@fill $resp, _host, ingress_proto, &self.0);
                let wb = super::leaf_codec::$write_resp(ingress_proto, filled.as_ref().unwrap_or(&self.0));
                leaf_handles!(@refuse_response $resp_refuse wb);
                TranslatedResponse::Typed(wb)
            }
        }
    };
    (@response_echo TranscriptionRespHandle) => {
        fn apply_request_echo_doc(
            &mut self,
            _protocol: &str,
            request: crate::codec::proto_codec::Doc<'_>,
        ) {
            if let Some(format) = request.raw()
                .member(crate::codec::keys::RESPONSE_FORMAT)
                .and_then(|f| f.str())
            {
                self.0.response_format = Some(format.decode());
            }
        }
    };
    (@fill EmbeddingsRespHandle, $host:ident, $proto:ident, $ir:expr) => {
        match crate::codec::registry::embeddings_with_id($host, $proto, $ir) {
            Ok(filled) => filled,
            Err(_) => return TranslatedResponse::Untranslatable,
        }
    };
    (@fill $other:ident, $host:ident, $proto:ident, $ir:expr) => {
        None
    };
    (@response_echo EmbeddingsRespHandle) => {
        fn apply_request_echo_doc(
            &mut self,
            protocol: &str,
            request: crate::codec::proto_codec::Doc<'_>,
        ) {
            use crate::codec::registry::{PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI};
            let key = match protocol {
                PROTO_GEMINI => crate::codec::keys::REQUESTS,
                PROTO_OPENAI => crate::codec::keys::INPUT,
                PROTO_COHERE => "texts",
                _ => return,
            };
            self.0.batch_count = request.raw().member(key).and_then(|inputs| {
                if inputs.is_array() {
                    Some(inputs.elems().count())
                } else if protocol == PROTO_OPENAI && inputs.is_string() {
                    Some(1)
                } else {
                    None
                }
            });
        }
    };
    (@response_echo $other:ident) => {};
    // CreateEmbeddingResponse requires `model`: a far end whose answer names none (Bedrock Titan,
    // Cohere, Gemini) is answered under the name the caller sent, as a chat answer is.
    (@response_fill EmbeddingsRespHandle) => {
        fn prepare_for_ingress(&mut self, protocol: &str, _now_epoch: u64) -> Result<(), &'static str> {
            use crate::codec::registry::{PROTO_BEDROCK, PROTO_GEMINI};
            // Keep Gemini's scalar response distinct from a one-item batch on the wire.
            let expected = match (protocol, self.0.batch_count) {
                (PROTO_GEMINI | PROTO_BEDROCK, None) => Some(1),
                (_, count) => count,
            };
            if expected.is_some_and(|n| n != self.0.embeddings.len()) {
                return Err("embedding count does not match request");
            }
            Ok(())
        }
        fn fill_response_model_if_absent(&mut self, model: &str) {
            if !model.is_empty() && self.0.model.as_deref().is_none_or(str::is_empty) {
                self.0.model = Some(model.to_string());
            }
        }
    };
    // ImagesResponse requires `created`: a far end whose answer states none (Bedrock, Gemini
    // `:predict`) is stamped when the plane answers, as a chat answer is.
    (@response_fill ImageRespHandle) => {
        fn prepare_for_ingress(&mut self, _ingress_protocol: &str, now_epoch: u64) -> Result<(), &'static str> {
            if self.0.created.is_none() {
                self.0.created = Some(now_epoch);
            }
            Ok(())
        }
    };
    (@response_fill SpeechRespHandle) => {
        fn prepare_for_ingress(&mut self, protocol: &str, _now_epoch: u64) -> Result<(), &'static str> {
            if protocol == crate::codec::registry::PROTO_GEMINI {
                crate::codec::registry::prepare_gemini_speech(&mut self.0);
            }
            Ok(())
        }
    };
    (@response_fill $other:ident) => {};
    (@prep TranscriptionReqHandle) => {
        fn prepare_for_egress(&mut self, context: &dyn std::any::Any) -> Result<(), crate::codec::cells::CodecError> {
            if context
                .downcast_ref::<crate::codec::egress_prep::EgressPrep>()
                .is_some_and(|prep| prep.ingress_audio_translation)
            {
                self.0.target_language = Some("en".into());
            }
            Ok(())
        }
        fn translates_audio_to_english(&self) -> bool {
            self.0.target_language.as_deref() == Some("en")
        }
    };
    (@prep $other:ident) => {};
    (@representable EmbeddingsReqHandle) => {
        fn egress_representable(&self, target: &str) -> Result<(), String> {
            embeddings_representable(&self.0, target)
        }
    };
    (@representable TranscriptionReqHandle) => {
        fn egress_representable(&self, target: &str) -> Result<(), String> {
            transcription_refusal(&self.0, target).map_or(Ok(()), Err)
        }
    };
    (@representable SpeechReqHandle) => {
        fn egress_representable(&self, target: &str) -> Result<(), String> {
            if target == crate::codec::registry::PROTO_OPENAI && !self.0.speakers.is_empty() {
                return Err("OpenAI speech accepts only a single voice".into());
            }
            Ok(())
        }
    };
    (@representable RerankReqHandle) => {
        fn egress_representable(&self, target: &str) -> Result<(), String> {
            if target == crate::codec::registry::PROTO_BEDROCK && self.0.max_tokens_per_doc.is_some() {
                return Err("Bedrock rerank cannot represent max_tokens_per_doc".into());
            }
            Ok(())
        }
    };
    (@representable $other:ident) => {};
    (@prepare_model EmbeddingsReqHandle, $ir:expr, $proto:ident, $model:ident) => {
        if $proto == crate::codec::registry::PROTO_GEMINI {
            $model.clone_into(&mut $ir.model);
        }
    };
    (@prepare_model TranscriptionReqHandle, $ir:expr, $proto:ident, $model:ident) => {
        // OpenAI transcription writes multipart, whose model cannot be stamped as JSON later.
        if crate::codec::registry::multipart_transcription($proto) {
            $model.clone_into(&mut $ir.model);
        }
    };
    (@prepare_model ImageReqHandle, $ir:expr, $proto:ident, $model:ident) => {
        // The OpenAI image writer chooses the response format from the resolved wire model.
        if $proto == crate::codec::registry::PROTO_OPENAI {
            $model.clone_into(&mut $ir.model);
        }
    };
    (@prepare_model $other:ident, $ir:expr, $proto:ident, $model:ident) => {};
    (@format TranscriptionReqHandle, $ir:expr, $proto:ident) => {
        if let Some(reason) = transcription_refusal(&$ir, $proto) {
            return EgressWire::Unrepresentable { reason };
        }
    };
    (@format $other:ident, $ir:expr, $proto:ident) => {};
    (@format_bytes TranscriptionReqHandle, $ir:expr, $proto:ident) => {
        if transcription_refusal(&$ir, $proto).is_some() {
            return SlabBytes::default();
        }
    };
    (@format_bytes $other:ident, $ir:expr, $proto:ident) => {};
    (@billing none) => {};
    (@billing own) => {
        fn billing(&self) -> Option<Billing> {
            self.0.billing()
        }
    };
    (@billing flat) => {
        fn billing(&self) -> Option<Billing> {
            Some(Billing::Flat)
        }
    };
    (@refuse no $bytes:ident $proto:ident) => {};
    (@refuse_response no $wire:ident) => {};
    (@refuse_response yes $wire:ident) => {
        if $wire.bytes.is_empty() {
            return TranslatedResponse::Untranslatable;
        }
    };
    (@refuse yes $bytes:ident $proto:ident) => {
        if $bytes.is_empty() {
            return EgressWire::Unrepresentable {
                reason: unwritable($proto),
            };
        }
    };
}

fn embeddings_representable(request: &EmbeddingsReq, target: &str) -> Result<(), String> {
    use crate::codec::registry::{PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI};

    let super::embeddings::EmbInput::Text(texts) = &request.input;
    if target == PROTO_BEDROCK && texts.len() != 1 {
        return Err("Bedrock Titan embeddings require exactly one input".into());
    }
    match (request.origin, target) {
        (
            EmbeddingsOrigin::Gemini {
                mixed_dimensions: true,
                ..
            },
            PROTO_OPENAI | PROTO_COHERE,
        ) => Err(format!(
            "{target} accepts one output dimensionality for the entire Gemini embeddings batch"
        )),
        (
            EmbeddingsOrigin::Gemini {
                mixed_task_types: true,
                ..
            },
            PROTO_COHERE,
        ) => Err("Cohere accepts one input_type for the entire Gemini embeddings batch".into()),
        (EmbeddingsOrigin::Gemini { .. }, PROTO_COHERE)
            if request.task_type.is_some() && request.cohere_input_type().is_none() =>
        {
            Err("Gemini taskType cannot be represented by Cohere input_type".into())
        }
        (EmbeddingsOrigin::Cohere { .. }, PROTO_GEMINI)
            if request.input_type.is_some() && request.gemini_task_type().is_none() =>
        {
            Err("Cohere input_type cannot be represented by Gemini taskType".into())
        }
        (origin, PROTO_GEMINI | PROTO_BEDROCK)
            if matches!(
                origin,
                EmbeddingsOrigin::Cohere {
                    invalid_encoding: true
                }
            ) || request
                .encoding_formats
                .iter()
                .any(|format| *format != EncFmt::Float) =>
        {
            Err(format!(
                "The {target} embeddings adapter supports only float encoding"
            ))
        }
        (EmbeddingsOrigin::Cohere { invalid_encoding }, PROTO_OPENAI) => {
            let supported_format =
                request
                    .encoding_formats
                    .split_first()
                    .is_none_or(|(format, rest)| {
                        matches!(format, EncFmt::Float | EncFmt::Base64)
                            && rest.iter().all(|other| other == format)
                    });
            if !invalid_encoding && supported_format {
                Ok(())
            } else {
                Err("OpenAI supports a single embeddings encoding format: float or base64".into())
            }
        }
        _ => Ok(()),
    }
}

/// Reject a language or response format the destination cannot write.
fn transcription_refusal(request: &TranscriptionReq, target: &str) -> Option<String> {
    if crate::codec::registry::multipart_transcription(target)
        && request
            .target_language
            .as_deref()
            .is_some_and(|language| language != "en")
    {
        return Some("OpenAI audio translation supports only English output".into());
    }
    let format = request.response_format.as_deref()?;
    // A plain foreign transcript has no timing information for an SRT/VTT document.
    if crate::codec::registry::multipart_transcription(target) || !matches!(format, "srt" | "vtt") {
        return None;
    }
    // TODO(cold): the refusal names the transcript format the target cannot carry.
    let reason = format!("transcription response_format '{format}' cannot be represented by {target}: timestamped output is unavailable");
    Some(reason)
}

leaf_handles!(EmbeddingsReqHandle(EmbeddingsReq), EmbeddingsRespHandle(EmbeddingsResp),
    embeddings_write_request, embeddings_write_response,
    req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: yes);
leaf_handles!(ImageReqHandle(ImageReq), ImageRespHandle(ImageResp),
    image_write_request, image_write_response,
    req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: yes);
leaf_handles!(RerankReqHandle(RerankReq), RerankRespHandle(RerankResp),
    rerank_write_request, rerank_write_response,
    req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: no);
leaf_handles!(ModerationReqHandle(ModerationReq), ModerationRespHandle(ModerationResp),
    moderation_write_request, moderation_write_response,
    req_billing: none, resp_billing: flat, refuse_empty: no, refuse_empty_response: no);
leaf_handles!(TranscriptionReqHandle(TranscriptionReq), TranscriptionRespHandle(TranscriptionResp),
    transcription_write_request, transcription_write_response,
    req_billing: none, resp_billing: own, refuse_empty: yes, refuse_empty_response: no);

leaf_handles!(SpeechReqHandle(SpeechReq), SpeechRespHandle(SpeechResp),
    speech_write_request, speech_write_response,
    req_billing: own, resp_billing: own, refuse_empty: no, refuse_empty_response: yes);

#[cfg(test)]
#[path = "../tests/allocation_wire_tests.rs"]
mod allocation_wire_tests;
