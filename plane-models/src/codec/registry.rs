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
