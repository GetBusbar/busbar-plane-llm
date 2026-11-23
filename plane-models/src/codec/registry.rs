// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Compile-time registry in operator-visible order.

use super::{anthropic, bedrock, cohere, gemini, openai_chat, openai_responses, proto_codec};

/// Every dialect this plugin declares, in operator-visible order.
pub(crate) const DIALECTS: &[&proto_codec::DialectEntry] = &[
    &anthropic::ENTRY,
    &openai_chat::ENTRY,
    &gemini::ENTRY,
    &bedrock::ENTRY,
    &openai_responses::ENTRY,
    &cohere::ENTRY,
];

/// Every registered dialect's declaration, in [`DIALECTS`] order (the operator-visible order
/// documented there).
pub static DECLS: &[&crate::codec::protocol::ProtocolDecl] = &decls::<{ DIALECTS.len() }>();

/// [`DIALECTS`]' declarations as an array, evaluated at compile time.
const fn decls<const N: usize>() -> [&'static crate::codec::protocol::ProtocolDecl; N] {
    let mut out = [DIALECTS[0].decl; N];
    let mut i = 0;
    while i < N {
        out[i] = DIALECTS[i].decl;
        i += 1;
    }
    out
}

/// This plane's own declaration of `name`, read off [`DECLS`]. Every codec lookup by dialect name
/// (path-model shape, array-stream shim key, native tool-id prefix, provider-metadata reporter) is a
/// fact about one of these six dialects, so it reads this table, never the host's registry.
#[must_use]
pub fn decl_of(name: &str) -> Option<&'static crate::codec::protocol::ProtocolDecl> {
    DECLS.iter().copied().find(|d| d.name == name)
}

/// Dialects bound to plane surfaces with a single native wire format.
pub(crate) const CATALOG_DEFAULT: &str = openai_chat::DECL.name;
pub(crate) const WEBHOOK_DIALECT: &str = openai_responses::DECL.name;
pub(crate) const INTERACTIONS_DIALECT: &str = gemini::DECL.name;
pub(crate) const DEFAULT_PROVIDER: &str = anthropic::DECL.name;
pub(crate) const INVOKE_SIGNER: &str = bedrock::DECL.name;
pub(crate) const INVOKE_BODY: &str = anthropic::DECL.name;

pub(crate) fn requires_unique_json(name: &str) -> bool {
    name == anthropic::DECL.name
}

pub(crate) fn has_terminal_usage_snapshot(name: &str) -> bool {
    name == openai_responses::DECL.name
}

pub(crate) fn mask_ambiguous_usage(name: &str, wire: &[u8], value: &mut serde_json::Value) {
    if name == openai_responses::DECL.name {
        openai_responses::tool_usage::mask_ambiguous(wire, value);
    }
}

pub(crate) fn mask_ambiguous_event(name: &str, wire: &[u8], value: &mut serde_json::Value) {
    if name == openai_responses::DECL.name {
        openai_responses::tool_usage::mask_ambiguous_event(wire, value);
    }
}

pub(crate) fn embeddings_with_id(
    host: &dyn super::cells::CodecHost,
    name: &str,
    response: &super::ir::embeddings::EmbeddingsResp,
) -> Option<super::ir::embeddings::EmbeddingsResp> {
    if name == cohere::DECL.name {
        cohere::handler::embeddings_response_with_id(host, response)
    } else {
        None
    }
}

pub(crate) fn multipart_transcription(name: &str) -> bool {
    name == openai_chat::DECL.name
}

pub(crate) use openai_chat::handler::{
    PATH_AUDIO_TRANSCRIPTIONS as TRANSCRIPT_PATH, PATH_AUDIO_TRANSLATIONS as TRANSLATION_PATH,
};
pub(crate) use openai_chat::model_object as default_model_object;

pub(crate) use anthropic::handler::count_refusal as native_operation_refusal;

pub(crate) fn model_source(
    decl: &super::protocol::ProtocolDecl,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> Result<super::ir::arrival::ModelSource, super::ir::arrival::PathError> {
    if decl.name == gemini::DECL.name {
        gemini::model_source(path, query, body)
    } else if decl.name == bedrock::DECL.name {
        bedrock::model_source(path, body)
    } else {
        Ok(super::ir::arrival::ModelSource::Body)
    }
}
