// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The six leaf-op `IrHandle`s: embeddings / image / rerank / moderation / transcription / speech.

use crate::codec::cells::{EgressWire, TranslatedResponse};
use crate::codec::ir::audio::{SpeechReq, SpeechResp, TranscriptionReq, TranscriptionResp};
use crate::codec::ir::embeddings::{EmbeddingsReq, EmbeddingsResp};
use crate::codec::ir::image::{ImageReq, ImageResp};
use crate::codec::ir::moderation::{ModerationReq, ModerationResp};
use crate::codec::ir::rerank::{RerankReq, RerankResp};
use crate::sdk::ir::facts::IrFacts;
use crate::sdk::ir::handle::sealed::Sealed;
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::operation::OpVerb;
use busbar_contract::billing::Billing;
use busbar_contract::SlabBytes;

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
/// the ingress dialect's answer (JSON, else the typed bytes).
macro_rules! leaf_handles {
    ($req:ident($req_ir:ty), $resp:ident($resp_ir:ty), $verb:ident, $write_req:ident, $write_resp:ident,
     stream: $stream:tt, req_billing: $req_billing:tt, resp_billing: $resp_billing:tt, refuse_empty: $refuse:tt, refuse_empty_response: $resp_refuse:tt) => {
        pub struct $req(pub $req_ir);
        pub struct $resp(pub $resp_ir);
        impl Sealed for $req {}
        impl Sealed for $resp {}

        impl IrHandle for $req {
            fn verb(&self) -> OpVerb {
                OpVerb::$verb
            }
            leaf_handles!(@stream $stream);
            leaf_handles!(@billing $req_billing);
            leaf_handles!(@representable $req);
            fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
                Box::new(self.0.clone())
            }
            fn set_model(&mut self, model: &str) {
                model.clone_into(&mut self.0.model);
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
                match busbar_contract::json::parse_value(&bytes) {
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
            fn verb(&self) -> OpVerb {
                OpVerb::$verb
            }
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
                if wb.content_type.as_bytes() != crate::codec::protocol::APPLICATION_JSON.as_bytes() {
                    return TranslatedResponse::Typed(wb);
                }
                match busbar_contract::json::parse_value(&wb.bytes) {
                    Ok(v) => TranslatedResponse::Json(v),
                    Err(_) => TranslatedResponse::Typed(wb),
                }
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
    (@stream none) => {
        fn wants_stream(&self) -> bool {
            false
        }
    };
    (@response_echo TranscriptionRespHandle) => {
        fn apply_request_echo(&mut self, request: &busbar_contract::json::Value) {
            use busbar_contract::json::JsonValueTrait as _;
            if let Some(format) = request.get("response_format").and_then(|f| f.as_str()) {
                format.clone_into(self.0.response_format.get_or_insert_with(String::new));
            }
        }
    };
    (@fill EmbeddingsRespHandle, $host:ident, $proto:ident, $ir:expr) => {
        super::cohere::handler::embeddings_response_with_id($host, $proto, $ir)
    };
    (@fill $other:ident, $host:ident, $proto:ident, $ir:expr) => {
        None
    };
    (@response_echo EmbeddingsRespHandle) => {
        fn apply_request_echo(&mut self, request: &busbar_contract::json::Value) {
            use busbar_contract::json::JsonValueTrait as _;
            // Gemini's `:batchEmbedContents` request is `requests[]`; its answer is the batch shape.
            self.0.batched = request
                .get(crate::codec::gemini::FIELD_REQUESTS)
                .is_some_and(|r| r.is_array());
        }
    };
    (@response_echo $other:ident) => {};
    // CreateEmbeddingResponse requires `model`: a far end whose answer names none (Bedrock Titan,
    // Cohere, Gemini) is answered under the name the caller sent, as a chat answer is.
    (@response_fill EmbeddingsRespHandle) => {
        fn fill_response_model_if_absent(&mut self, model: &str) {
            if !model.is_empty() && self.0.model.as_deref().is_none_or(str::is_empty) {
                self.0.model = Some(model.to_string());
            }
        }
    };
    // ImagesResponse requires `created`: a far end whose answer states none (Bedrock, Gemini
    // `:predict`) is stamped when the plane answers, as a chat answer is.
    (@response_fill ImageRespHandle) => {
        fn prepare_for_ingress(&mut self, _ingress_protocol: &str, now_epoch: u64) {
            if self.0.created.is_none() {
                self.0.created = Some(now_epoch);
            }
        }
    };
    (@response_fill $other:ident) => {};
    (@representable TranscriptionReqHandle) => {
        fn egress_representable(&self, target: &str) -> Result<(), String> {
            transcription_format_refusal(&self.0, target).map_or(Ok(()), Err)
        }
    };
    (@representable $other:ident) => {};
    (@prepare_model TranscriptionReqHandle, $ir:expr, $proto:ident, $model:ident) => {
        // OpenAI transcription writes multipart, whose model cannot be stamped as JSON later.
        if $proto == super::proto_codec::PROTO_OPENAI {
            $model.clone_into(&mut $ir.model);
        }
    };
    (@prepare_model $other:ident, $ir:expr, $proto:ident, $model:ident) => {};
    (@format TranscriptionReqHandle, $ir:expr, $proto:ident) => {
        if let Some(reason) = transcription_format_refusal(&$ir, $proto) {
            return EgressWire::Unrepresentable { reason };
        }
    };
    (@format $other:ident, $ir:expr, $proto:ident) => {};
    (@format_bytes TranscriptionReqHandle, $ir:expr, $proto:ident) => {
        if transcription_format_refusal(&$ir, $proto).is_some() {
            return SlabBytes::default();
        }
    };
    (@format_bytes $other:ident, $ir:expr, $proto:ident) => {};
    (@stream field) => {
        fn wants_stream(&self) -> bool {
            self.0.stream
        }
    };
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

/// A plain foreign transcript has no timing information from which an SRT/VTT document can be
/// reconstructed.
fn transcription_format_refusal(request: &TranscriptionReq, target: &str) -> Option<String> {
    let format = request.response_format.as_deref()?;
    if target == crate::codec::proto_codec::PROTO_OPENAI || !matches!(format, "srt" | "vtt") {
        return None;
    }
    // TODO(cold): the refusal names the transcript format the target cannot carry.
    let reason = format!("transcription response_format '{format}' cannot be represented by {target}: timestamped output is unavailable");
    Some(reason)
}

leaf_handles!(EmbeddingsReqHandle(EmbeddingsReq), EmbeddingsRespHandle(EmbeddingsResp), EMBEDDINGS,
    embeddings_write_request, embeddings_write_response,
    stream: none, req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: yes);
leaf_handles!(ImageReqHandle(ImageReq), ImageRespHandle(ImageResp), IMAGE,
    image_write_request, image_write_response,
    stream: none, req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: no);
leaf_handles!(RerankReqHandle(RerankReq), RerankRespHandle(RerankResp), RERANK,
    rerank_write_request, rerank_write_response,
    stream: none, req_billing: none, resp_billing: own, refuse_empty: no, refuse_empty_response: no);
leaf_handles!(ModerationReqHandle(ModerationReq), ModerationRespHandle(ModerationResp), MODERATION,
    moderation_write_request, moderation_write_response,
    stream: none, req_billing: none, resp_billing: flat, refuse_empty: no, refuse_empty_response: no);
leaf_handles!(TranscriptionReqHandle(TranscriptionReq), TranscriptionRespHandle(TranscriptionResp), TRANSCRIPTION,
    transcription_write_request, transcription_write_response,
    stream: field, req_billing: none, resp_billing: own, refuse_empty: yes, refuse_empty_response: no);

leaf_handles!(SpeechReqHandle(SpeechReq), SpeechRespHandle(SpeechResp), SPEECH,
    speech_write_request, speech_write_response,
    stream: field, req_billing: own, resp_billing: own, refuse_empty: no, refuse_empty_response: yes);

#[cfg(test)]
#[path = "tests/allocation_wire_tests.rs"]
mod allocation_wire_tests;
