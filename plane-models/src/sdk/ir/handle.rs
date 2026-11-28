// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `IrHandle` — the SEALED, NEUTRAL request/response handle the operation-blind engine holds now that

pub mod handle_impl {
    use super::sealed;
    use crate::sdk::codec::CodecError;
    use crate::sdk::codec::{
        CodecHost, EgressShape, EgressWire, ResponseMetrics, TranslatedResponse,
    };
    use crate::sdk::ir::facts::IrFacts;
    use busbar_plugin_sdk::billing::{Billing, TokenUsage};
    use busbar_plugin_sdk::bounded::SlabBytes;

    /// The type-erased request/response an `OperationHandler` yields, now that the `IrReq`/`IrResp`
    pub trait IrHandle: sealed::Sealed + Send {
        /// The neutral projection the shared pipeline (hooks/governance/taps) reads (request-side).
        fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
            Box::new(crate::sdk::ir::facts::NeutralFacts)
        }

        /// Apply an implementation-owned preparation context synchronously. The contract never
        fn prepare_for_egress(&mut self, _context: &dyn std::any::Any) -> Result<(), CodecError> {
            Ok(())
        }

        /// Fail-closed guard: `Err(reason)` rejects a request the `egress_proto` dialect cannot
        fn egress_representable(&self, _egress_proto: &str) -> Result<(), String> {
            Ok(())
        }

        /// The caller controls the `egress_proto` dialect will DROP for this request (audit-and-allow).
        fn egress_dropped_controls(&self, _egress_proto: &str) -> Vec<&'static str> {
            Vec::new()
        }

        /// Whether this request asks for audio translation into English.
        fn translates_audio_to_english(&self) -> bool {
            false
        }

        /// JSON egress path: value-first (a JSON body the router post-shapes) else `set_model` + final
        fn write_egress_request(
            &mut self,
            _host: &dyn CodecHost,
            egress_proto: &str,
            _model: &str,
        ) -> EgressWire {
            EgressWire::Unrepresentable {
                reason: format!(
                    "this request cannot be written onto {egress_proto}: the operation carries no \
                     writer for that dialect"
                ),
            }
        }

        /// The final-body sibling of [`Self::write_egress_request`]: the egress body written with the
        /// router's `shape` applied ([`EgressWire::Body`]), for a handle whose writer writes bytes. The
        /// default hands back [`Self::write_egress_request`], which the router still shapes.
        fn write_egress_body(
            &mut self,
            host: &dyn CodecHost,
            egress_proto: &str,
            model: &str,
            shape: EgressShape,
        ) -> EgressWire {
            let _ = shape;
            self.write_egress_request(host, egress_proto, model)
        }

        /// OPAQUE egress path (multipart/audio): `set_model` + the `egress_proto` dialect's final bytes.
        fn write_egress_request_bytes(&mut self, _egress_proto: &str, _model: &str) -> SlabBytes {
            SlabBytes::default()
        }

        /// The billable item this response produces. Default `None`; chat/leaf override; the neutral
        fn billing(&self) -> Option<Billing> {
            None
        }

        /// The token usage if this response is token-metered (the `Billing::Tokens` unwrap). Default
        fn token_usage(&self) -> Option<TokenUsage> {
            match self.billing() {
                Some(Billing::Tokens(t)) => Some(t),
                _ => None,
            }
        }

        /// Fill the serving MODEL when the upstream body carried none. On a cross-protocol hop where
        fn fill_response_model_if_absent(&mut self, _model: &str) {}

        /// Hand this response the TRANSLATION CAP its plane enforces (the one the kernel handed the
        fn apply_translate_cap(&mut self, _cap: usize) {}

        /// Reshape the response for the caller's dialect, or refuse an unrepresentable response.
        fn prepare_for_ingress(
            &mut self,
            _ingress_protocol: &str,
            _now_epoch: u64,
        ) -> Result<(), &'static str> {
            Ok(())
        }

        /// Capture the ORIGINAL ingress request body — called once (when the caller has a
        fn apply_request_echo(&mut self, _ingress_request_body: &busbar_plugin_sdk::json::Value) {}

        /// [`Self::apply_request_echo`] over the caller's checked document (A2 request-body read
        /// seam). The default bridges over the document's shared tree, written into the contract's
        /// tree as the caller's request was before; a handle that reads the document where it lies
        /// overrides it.
        fn apply_request_echo_doc(
            &mut self,
            ingress_request_body: crate::codec::proto_codec::Doc<'_>,
        ) {
            if let Some(body) = ingress_request_body
                .tree()
                .and_then(crate::codec::json::legacy::to_contract)
            {
                self.apply_request_echo(&body);
            }
        }

        /// Re-emit a buffered response as the `ingress_protocol` dialect's native STREAM bytes (an
        fn wrap_buffered_as_stream(
            &self,
            _host: &dyn CodecHost,
            _ingress_protocol: &str,
            _elapsed_ms: Option<u64>,
        ) -> Option<Vec<u8>> {
            None
        }

        /// JSON ingress path: write this response onto the `ingress_protocol` dialect
        fn write_ingress_response(
            &self,
            _host: &dyn CodecHost,
            _ingress_protocol: &str,
            _ingress_serves_op: bool,
        ) -> TranslatedResponse {
            TranslatedResponse::Untranslatable
        }

        /// The final-body sibling of [`Self::write_ingress_response`]: the answer written with the
        /// `metrics` the caller asked for in place ([`TranslatedResponse::Body`]). The default hands
        /// back [`Self::write_ingress_response`], which the caller still post-processes.
        fn write_ingress_body(
            &self,
            host: &dyn CodecHost,
            ingress_protocol: &str,
            ingress_serves_op: bool,
            metrics: Option<ResponseMetrics>,
        ) -> TranslatedResponse {
            let _ = metrics;
            self.write_ingress_response(host, ingress_protocol, ingress_serves_op)
        }

        /// OPAQUE ingress path (audio / the opaque bridge). Default `Untranslatable`.
        fn write_ingress_response_bytes(
            &self,
            _host: &dyn CodecHost,
            _ingress_protocol: &str,
            _ingress_serves_op: bool,
        ) -> TranslatedResponse {
            TranslatedResponse::Untranslatable
        }
    }
}

/// The soft-seal: `IrHandle` can only be implemented by a type that also implements this trait.
/// It is public so first-party dialect crates can implement `IrHandle`,
/// but hidden from the documented surface. The implementor set
/// stays closed by workspace convention: nothing outside the workspace
/// names `Sealed`, and no `Box<dyn Any>` downcast is used.
#[doc(hidden)]
pub mod sealed {
    pub trait Sealed {}
}

pub use handle_impl::IrHandle;
