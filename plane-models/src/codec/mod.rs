// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The LLM wire codecs: six dialects (Anthropic Messages, OpenAI Chat Completions, Google Gemini,
//! AWS Bedrock Converse, OpenAI Responses, Cohere v2) translated between any pair through one
//! neutral IR.

//! The IR owns the shared wire helpers and codec contracts. The exports here keep the paths used
//! by generated mappings. Modules with tracing events retain their original log targets.

/// Thread-local log bridge (retained temporarily until test migration removes it).
#[allow(dead_code, reason = "removed once test capture migrates to sdk::log")]
pub(crate) mod log_bridge;
pub(crate) use crate::sdk::log::{plane_debug, plane_error, plane_warn};

/// The concrete chat IR and leaf-op IR (the substrate keeps the neutral `ir::facts`, `ir::handle`,
/// `ir::invoke`, `ir::subscribe` traits).
pub mod ir;

/// Plane-owned codec cell execution.
pub use ir::cells;
/// Plane-owned dialect declarations.
pub use ir::protocol;

/// The chat `IrHandle` (`ChatReqHandle`/`ChatRespHandle`) and its `prepare_for_egress`/`_ingress`/
/// `usage` bodies; the handle writes itself onto the egress dialect by protocol string.
#[path = "ir/chat_handle.rs"]
pub mod chat_handle;

/// This plane's request preparation context and dialect writer capabilities.
pub use ir::egress_prep;

/// The six leaf-op `IrHandle`s (embeddings/image/rerank/moderation/transcription/speech), writing
/// themselves onto the peer dialect via the `leaf_codec` `(op,proto)` dispatchers.
pub use ir::leaf_handles;

/// One leaf operation's `OperationHandler`, written once for every dialect. Every leaf cell answers
/// the same way: its error envelope is its protocol's, and its reads wrap the dialect's
/// `read_<op>_request`/`read_<op>_response` in the op's leaf handle. Only the dialect label and the
/// two reads differ per cell; anything else a cell says (a usage tap, an egress content type)
/// follows the `;` verbatim.
macro_rules! leaf_op {
    ($op:ident: $dialect:expr, $req:ident = $read_req:ident, $resp:ident = $read_resp:ident; $($extra:tt)*) => {
        impl crate::codec::cells::OperationHandler for $op {
            fn read_request(
                &self,
                body: &[u8],
                content_type: &str,
            ) -> Result<Box<dyn crate::sdk::ir::handle::IrHandle>, crate::codec::cells::IngressReject>
            {
                Ok(Box::new($crate::codec::leaf_handles::$req($read_req(body, content_type)?)))
            }
            fn read_response(
                &self,_host: &dyn crate::codec::cells::CodecHost,
                wire: &[u8],
            ) -> Result<Box<dyn crate::sdk::ir::handle::IrHandle>, crate::codec::cells::CodecError>
            {
                Ok(Box::new($crate::codec::leaf_handles::$resp($read_resp(wire)?)))
            }
            $($extra)*
        }
    };
}

/// A dialect's neutral codec facade as a static, so its `DECL` hands out a `&'static dyn` borrow
/// (pure memory, zero alloc per `dialect()` call).
macro_rules! dialect_codec {
    ($name:expr) => {{
        static CODEC: $crate::codec::proto_codec::DialectRef =
            $crate::codec::proto_codec::dialect_ref($name);
        Some(&CODEC)
    }};
}

/// The two `RequestHandler` answers every dialect gives alike: its protocol name, and the leaf
/// cell for an operation from its `CELLS` table.
macro_rules! dialect_identity {
    ($name:expr) => {
        #[cfg(test)]
        fn protocol_name(&self) -> &'static str {
            $name
        }
        fn operation_handler(
            &self,
            op: crate::sdk::operation::OpVerb,
        ) -> Option<&dyn crate::codec::cells::OperationHandler> {
            crate::codec::framework::cell_of(CELLS, op)
        }
    };
}

mod ag_ui;
pub(crate) mod registry;
mod ui_message_stream;
pub(crate) use registry::DIALECTS;
pub use registry::{decl_of, DECLS};

// Concrete modules are private in production. Unit fixtures exercise the individual readers and writers.
#[cfg(not(test))]
mod anthropic;
#[cfg(test)]
pub(crate) mod anthropic;
#[cfg(not(test))]
mod bedrock;
#[cfg(test)]
pub(crate) mod bedrock;
#[cfg(not(test))]
mod cohere;
#[cfg(test)]
pub(crate) mod cohere;
mod cold;
#[cfg(not(test))]
mod gemini;
#[cfg(test)]
pub(crate) mod gemini;
#[cfg(not(test))]
mod openai_chat;
#[cfg(test)]
pub(crate) mod openai_chat;
#[cfg(not(test))]
mod openai_responses;
#[cfg(test)]
pub(crate) mod openai_responses;

/// The flat field carry: the slot schema, the per-dialect field-table types and the one walker.
#[path = "ir/carry.rs"]
pub mod carry;

/// The wire words two or more dialects spell alike, one const each.
pub use ir::keys;

/// The dialect framework's plane-only items: codec-row lookups, media carriers, the duration
/// rendering, and the shared error kinds, signals and head reader.
pub use ir::framework;

/// The dialects' shared wire helpers: the OpenAI-family error helpers, the SSE `[DONE]` terminator
/// and frame probe/parse/write, the base62 id alphabet, the `usage` stripper.
#[path = "ir/dialect.rs"]
pub mod dialect;

/// The plane's own coded diagnostics, and the slice the composition root installs.
#[path = "ir/diagnostics.rs"]
pub mod diagnostics;

/// The one drop path of a translate attempt: drop + warn + the path for the seam's audit, and the
/// walkers that name what a dialect does not map.
#[path = "ir/drops.rs"]
pub mod drops;

/// The AWS event-stream framing codec the signing dialect streams in.
#[path = "ir/eventstream.rs"]
pub mod eventstream;

/// The plane's own depth-guarded JSON seam.
pub use ir::json;
pub(crate) use ir::multipart;
/// JSON read and written where it lies, with no tree (design `DESIGN-plane-llm.md` 1.3, step W0).
pub use ir::wire;

/// Byte-level member splices: how a relayed body's governed members are edited.
pub use ir::json_splice;

/// The cross-dialect translate pipeline (`TranslateCodec`).
pub use ir::translate;

/// The one seam every usage/billing count read goes through (see the module doc).
#[path = "ir/usage_count.rs"]
pub mod usage_count;

/// Dialect-neutral tail-usage isolation, shared by every reader's `recover_truncated_usage`. Public
/// because the plane's metering locators name the same isolation.
pub use ir::usage_tail;

/// The `url_citation` annotations wire mapping the Chat and Responses codecs share.
pub use ir::url_citation_wire;

/// The per-token logprob wire object (`{content: [{token, logprob, bytes, top_logprobs}]}`) the
/// Chat and Responses dialects read and write alike.
#[path = "ir/logprob_wire.rs"]
pub mod logprob_wire;

/// The rerank wire shape (`documents[]`, `results[]`) the rerank dialects read alike.
pub use ir::rerank_wire;

/// IR → wire encode helpers (image source, tool-result detection, strict-drop warn) shared by the
/// dialect writers.
#[path = "ir/ir_encode.rs"]
pub mod ir_encode;

/// The one wire-compatible hasher: synthesized tool-call ids keep 1.5.5's bytes.
pub(crate) use ir::tool_call_id;

/// The per-`(operation, egress-protocol)` leaf-op writer dispatch — the non-chat twin of chat's
/// `protocol_for(proto).writer()`.
pub use ir::leaf_codec;

/// The concrete wire-codec surface (`ProtocolReader`/`ProtocolWriter`/`StreamFraming`/`Protocol`/
/// `protocol_for`/`DialectRef`/`ToolIdRemap`).
pub use ir::proto_codec;

/// The concrete streaming byte-translator (`StreamTranslate`) the relay drives.
#[path = "ir/proto_stream.rs"]
pub mod proto_stream;

/// The two body-shaping helpers a caller needs on either side of a translate, kept here because
/// they are pure over the protocol registry and the neutral billing carrier — and because the
/// suites that pin them are codec suites.
pub use ir::wire_shim;

#[cfg(test)]
#[path = "tests/codec_host_tests.rs"]
mod codec_host_tests;
#[cfg(test)]
#[path = "tests/count_drift_tests.rs"]
mod count_drift_tests;
#[cfg(test)]
#[path = "tests/dialect_classify.rs"]
pub(crate) mod dialect_classify;
/// This crate's test host (the host and the classifier are dev-only): the codec host a shipped
/// binary's host provides, supplied by the test so the codec tests never reach the host crate.
#[cfg(test)]
#[path = "tests/test_host.rs"]
pub(crate) mod test_host;
#[cfg(test)]
#[path = "tests/usage_census.rs"]
pub(crate) mod usage_census;

#[cfg(test)]
#[path = "tests/write_error_frame_tests.rs"]
mod write_error_frame_tests;

#[cfg(test)]
#[path = "tests/json_error_text_goldens.rs"]
mod json_error_text_goldens;

#[cfg(test)]
#[path = "tests/decode_native_tool_id_tests.rs"]
mod decode_native_tool_id_tests;

#[cfg(test)]
#[path = "tests/same_dialect_restream_identity_tests.rs"]
mod same_dialect_restream_identity_tests;

#[cfg(test)]
#[path = "tests/tool_call_id_tests.rs"]
mod tool_call_id_tests;

#[cfg(test)]
#[path = "tests/leaf_write_dispatch_tests.rs"]
mod leaf_write_dispatch_tests;

/// The cache-tier read tests, anchored to real recorded upstream bodies under
/// `testing/shadow-oracle/golden/1.5.5/cells/` and `plane-models/tests/fixtures/llm-recordings/`.
#[cfg(test)]
#[path = "tests/cache_tier_capture_tests.rs"]
mod cache_tier_capture_tests;

/// Chat and Responses ledger an OpenAI cache write under its own class, partition included.
#[cfg(test)]
#[path = "tests/openai_cache_write_parity_tests.rs"]
mod openai_cache_write_parity_tests;

#[cfg(test)]
#[path = "tests/image_detail_warn_tests.rs"]
mod image_detail_warn_tests;

/// The codec/IR test suites: the detection, translate-parity, streaming, round-trip and IR goldens
/// that name the dialects and the concrete wire codecs (see the module header for the `super::*`
/// prelude reconstruction).
#[cfg(test)]
#[path = "tests/proto/mod.rs"]
mod relocated_proto_tests;

/// The bedrock buffered-response to ConverseStream eventstream synthesis suite, driving the
/// witnessed `bedrock::bedrock_response_to_eventstream`.
#[cfg(test)]
#[path = "tests/bedrock_eventstream_tests.rs"]
mod bedrock_eventstream_tests;

/// What the cross-protocol seam keeps and what it normalizes.
#[cfg(test)]
#[path = "tests/ir_seam_tests.rs"]
mod ir_seam_tests;

/// The typed slots through the shared stream machinery.
#[cfg(test)]
#[path = "tests/ir_slot_carry_tests.rs"]
mod ir_slot_carry_tests;

/// The members CARRY-TABLE parked: what crosses the seam is still the typed slot.
#[cfg(test)]
#[path = "tests/parked_rows_cross_dialect_tests.rs"]
mod parked_rows_cross_dialect_tests;

#[cfg(test)]
#[path = "tests/carry_probe_tests.rs"]
mod carry_probe_tests;

/// The usage-tap count pin: every same-protocol tap fault counts once on the host's counter, under
/// its reason, whichever cell or direct call raised it.
#[cfg(test)]
#[path = "tests/usage_tap_count_tests.rs"]
mod usage_tap_count_tests;

/// `codec::wire`: reading a document where it lies, writing one in key order, pass-through text.
#[cfg(test)]
#[path = "tests/wire_tests.rs"]
mod wire_tests;

#[cfg(test)]
#[path = "tests/number_lexeme_matrix_tests.rs"]
mod number_lexeme_matrix_tests;

#[cfg(test)]
#[path = "tests/input_hardening_matrix_tests.rs"]
mod input_hardening_matrix_tests;

#[cfg(test)]
#[path = "tests/float_usage_matrix_tests.rs"]
mod float_usage_matrix_tests;

#[cfg(test)]
#[path = "tests/unreadable_count_refusal_matrix_tests.rs"]
mod unreadable_count_refusal_matrix_tests;

#[cfg(test)]
#[path = "tests/openai_family_usage_census_tests.rs"]
mod openai_family_usage_census_tests;
