// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The superset intermediate representation (IR), request and response/stream sides, that every
//! protocol's Reader/Writer maps to and from, so any ingress can reach any backend losslessly (see
//! `docs/adr/0005-ir-fidelity.md`).

// Keep the pre-existing tracing targets of these IR modules.
pub use super::{
    carry, chat_handle, diagnostics, dialect, drops, eventstream, ir_encode, logprob_wire,
    proto_stream, usage_count,
};

pub mod json;
pub mod json_splice;
pub mod keys;
pub(crate) mod multipart;
pub mod rerank_wire;
pub(crate) mod tool_call_id;
pub mod url_citation_wire;
pub mod usage_tail;
pub mod wire;
pub mod wire_shim;

pub(crate) mod arrival;
pub mod audio;
pub(crate) mod cache_writes;
pub(crate) mod calendar;
pub(crate) mod caller;
pub mod cells;
pub mod egress_prep;
pub mod embeddings;
/// `IrRequest::facts_snapshot` + `project` — relocated with the concrete chat IR (G6 A4b).
mod facts_impl;
pub mod framework;
pub mod image;
pub(crate) mod inline;
pub(crate) mod json_view;
pub mod leaf_codec;
pub mod leaf_handles;
pub mod moderation;
pub mod open_class;
pub(crate) mod projection;
pub(crate) mod prompt_cache;
pub mod proto_codec;
pub mod protocol;
pub(crate) mod provider;
pub(crate) mod provider_settings;
pub mod rerank;
pub(crate) mod route_record;
/// IR-18: the busbar signature-provenance envelope for client carriers with no origin field.
pub mod sig_envelope;
pub(crate) mod stream_state;
pub(crate) mod surface;
pub mod translate;
#[cfg(test)]
pub(crate) use facts_impl::project;

/// The concrete chat IR TYPES, split to `types.rs` so busbar-core can `#[path]`-share them
/// (G6 A4b).
mod types;
pub use types::*;

/// The IR's pass-through JSON fields, staged (F4 Stage A2): captured text, or a bridge tree.
pub mod ir_json;
pub use ir_json::{IrJson, IrMembers, JsonBridge};

/// The shape of a one-turn leaf request: one turn, no tools, no ceiling, and the text it carries.
fn one_turn_shape(ir: &dyn crate::sdk::ir::facts::IrFacts) -> crate::sdk::ir::facts::Shape {
    let items = ir.content();
    let (text_chars, system_chars) = crate::sdk::ir::facts::Shape::counts_over(&items);
    crate::sdk::ir::facts::Shape {
        turn_count: 1,
        has_tools: false,
        tool_count: 0,
        text_chars,
        system_chars,
        max_tokens: None,
    }
}

#[cfg(test)]
#[path = "tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/sig_envelope_tests.rs"]
mod sig_envelope_tests;
