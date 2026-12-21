// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! LLM operation codec cells and request handlers.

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

use crate::codec::proto_codec::Doc;
use crate::codec::wire::Raw;
pub use crate::sdk::codec::{CodecError, TRANSLATE_BODY_MAX_BYTES_DEFAULT};
pub use crate::sdk::codec::{
    CodecHost, EgressShape, EgressWire, ResponseMetrics, TranslatedResponse, UsageTapFault,
    WireBody,
};
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::billing::{Billing, TokenUsage};
#[cfg(test)]
use serde_json::Value;
use std::borrow::Cow;

/// What routing hands a request handler so it can render the upstream URL path. RESOLVED PRIMITIVES
pub struct EgressCtx<'a> {
    /// Which operation's endpoint to render — the template selector.
    pub operation: OpVerb,
    /// The resolved wire model id (routing calls `Lane::wire_model()`), for protocols that carry the
    pub model: &'a str,
    /// Whether the caller asked to stream (chat/audio path variants); `false` for the JSON ops.
    pub stream: bool,
    /// Optional per-provider path-BASE override (the lane's `path_base`). For URL-model protocols it
    pub path_base: Option<&'a str>,
}

/// A request that could not be parsed into this operation's IR — rendered as a caller-dialect 4xx
/// (via the existing `proxy::ingress_error`). `UnsupportedSubOp` is the second 404 site
/// (`ImageIr.op` unsupported for the model) — distinct from handler-absence, same terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressReject {
    BadRequest(String),
    UnsupportedSubOp { op: OpVerb, model: String },
}

/// ONE ROW OF A PROTOCOL'S SUPPORT MATRIX — a verb the protocol speaks and the codec that speaks it.
pub type Cell = (OpVerb, &'static dyn OperationHandler);

/// A pure per-(protocol × operation) codec. Feed it wire, assert the IR; feed it IR, assert the wire.
pub trait OperationHandler: Send + Sync {
    /// Whether the request carries the OpenAI Chat or Responses prompt-cache controls.
    fn has_prompt_cache_controls(&self) -> bool {
        false
    }
    /// Can this operation produce a client-facing incremental stream?
    #[cfg(test)]
    fn streaming(&self) -> bool {
        false
    }
    /// Should the non-stream 2xx body be buffered so [`Self::extract_usage`] can read it?
    fn taps_usage(&self) -> bool {
        false
    }
    /// Top-level JSON member name read by [`Self::wants_stream`] when stream intent is decided by a
    /// single boolean member (e.g. `"stream"` for chat). Enables index-backed lookup on arrival.
    fn stream_member(&self) -> Option<&'static str> {
        None
    }
    /// The caller's stream intent, read off the caller's checked document. Chat reads its top-level
    fn wants_stream(&self, _body: Raw<'_>) -> bool {
        false
    }
    /// Top-level JSON member name read by [`Self::body_affinity_key`] when affinity is derived from
    /// a single non-empty string member (e.g. `"system"` for chat). Enables index-backed lookup.
    fn affinity_member(&self) -> Option<&'static str> {
        None
    }
    /// A body-derived session-affinity key (used only when no affinity header is present), read off
    /// the caller's checked document. Chat uses
    fn body_affinity_key<'a>(&self, _body: Raw<'a>) -> Option<Cow<'a, str>> {
        None
    }
    /// Extract billable usage from a complete same-protocol non-stream 2xx body (called once at stream
    fn extract_usage(
        &self,
        host: &dyn CodecHost,
        _ingress_protocol: &str,
        body: &[u8],
    ) -> Result<Option<TokenUsage>, UsageTapFault> {
        match self.read_response(host, body) {
            Ok(r) => Ok(r.token_usage()),
            Err(_) => Err(UsageTapFault::Decode),
        }
    }
    /// Recover independently reported billing when the complete response cannot be decoded.
    fn recover_response_billing(&self, _host: &dyn CodecHost, _body: &[u8]) -> Option<Billing> {
        None
    }
    /// Whether THIS operation's egress request body names the routed model (the plane writes the
    /// lane's wire model into it). An operation whose request message declares no `model` member
    /// (its model rides the path alone) says `false`.
    fn egress_body_names_model(&self) -> bool {
        true
    }
    /// The Content-Type of THIS operation's egress request wire (what `write_request` emits).
    fn egress_request_content_type(&self) -> &'static str {
        crate::codec::protocol::APPLICATION_JSON
    }

    /// The egress `Accept` header for the upstream request. `egress_stream_accept` is the egress
    fn egress_accept(
        &self,
        egress_stream_accept: &'static str,
        wants_stream: bool,
    ) -> &'static str {
        if wants_stream {
            egress_stream_accept
        } else {
            crate::codec::protocol::APPLICATION_JSON
        }
    }

    /// Test-only tree view of [`Self::read_request_doc`]: the test's tree as the document.
    #[cfg(test)]
    fn read_request_value(&self, v: &Value) -> Result<Box<dyn IrHandle>, IngressReject> {
        let buf = crate::codec::proto_codec::DocBuf::of_tree(v);
        match buf.doc() {
            Some(doc) => self.read_request_doc(doc),
            None => Err(IngressReject::BadRequest(String::new())),
        }
    }
    /// Read the caller's checked document into this operation's IR. The default hands
    /// [`Self::read_request`] the document as its shared tree writes it (Stage B: native); an
    /// operation that reads the document where it lies overrides it.
    fn read_request_doc(&self, doc: Doc<'_>) -> Result<Box<dyn IrHandle>, IngressReject> {
        match crate::codec::proto_codec::bridge_doc_bytes(doc) {
            Some(bytes) => self.read_request(&bytes, crate::codec::protocol::APPLICATION_JSON),
            None => Err(IngressReject::BadRequest(String::new())),
        }
    }
    /// Test-only tree view of [`Self::read_response_doc`]: the test's tree as the answer.
    #[cfg(test)]
    fn read_response_value(
        &self,
        host: &dyn CodecHost,
        v: &Value,
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        let (bytes, cell) = crate::codec::proto_codec::tree_view_answer(v);
        match crate::codec::proto_codec::AnswerDoc::read(&bytes, &cell) {
            Some(answer) => self.read_response_doc(host, answer),
            None => Err(CodecError::Malformed(String::new())),
        }
    }
    /// Read a JSON answer's view into this operation's IR. The default hands
    /// [`Self::read_response`] the answer as its bridge tree writes it (Stage B: native); an
    /// operation whose reader reads the view overrides this.
    fn read_response_doc(
        &self,
        host: &dyn CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        match crate::codec::proto_codec::read_bridge_answer(answer, |bytes| {
            self.read_response(host, bytes)
        }) {
            Ok(read) => read,
            Err(refusal) => Err(CodecError::Malformed(refusal)),
        }
    }

    /// Wire → IR HANDLE (request). The OperationHandler owns the ENTIRE wire format: it receives RAW
    fn read_request(
        &self,
        body: &[u8],
        content_type: &str,
    ) -> Result<Box<dyn IrHandle>, IngressReject>;
    /// Egress wire → IR HANDLE (response) — for the usage tap or a cross-protocol translation. Raw
    fn read_response(
        &self,
        host: &dyn CodecHost,
        wire: &[u8],
    ) -> Result<Box<dyn IrHandle>, CodecError>;
}

/// A protocol's dialect + its OperationHandlers (one impl per protocol).
pub trait RequestHandler: Send + Sync {
    /// Stable protocol identity (matches the dialect's own protocol name). Called only from `busbar-core`'s
    #[cfg(test)]
    fn protocol_name(&self) -> &'static str;

    /// This protocol's row of the support matrix. `None` ⇒ the protocol does not serve the operation
    fn operation_handler(&self, op: OpVerb) -> Option<&dyn OperationHandler>;

    /// WHICH operation this request asks for — the RequestHandler knows its protocol and reads the
    fn resolve_operation(&self, path: &str, body: &[u8]) -> Option<OpVerb>;

    /// The model named in the PATH, for path-model dialects (`models/{m}:action`,
    fn path_model<'p>(&self, _path: &'p str) -> Option<&'p str> {
        None
    }

    /// The `(protocol, operation) → path template` map: this protocol's upstream URL for the operation
    /// appended to `out`.
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String);

    /// [`Self::write_upstream_path`] as a fresh string (test view).
    #[cfg(test)]
    fn upstream_path(&self, ctx: &EgressCtx) -> String {
        let mut out = String::new();
        self.write_upstream_path(ctx, &mut out);
        out
    }
}
