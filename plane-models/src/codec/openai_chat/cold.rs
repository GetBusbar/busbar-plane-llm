// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The OpenAI Chat codec's cold code: the one sanctioned sibling of the request-path modules.
//! Every function here is `#[cold]`, runs off the normal request (a fidelity park, a refusal's
//! text), and holds no loop over request data.

use crate::codec::ir::IrRequest;
use crate::codec::keys;

/// Park the caller's `tool_choice` verbatim: the IR's slots do not reproduce it, so a same-dialect
/// hop carries it in `extra`.
#[cold]
#[inline(never)]
pub(super) fn park_tool_choice(ir: &mut IrRequest, raw: crate::codec::wire::Raw<'_>) {
    ir.extra.insert(
        keys::TOOL_CHOICE.to_string(),
        crate::codec::json::legacy::tree(raw),
    );
}

/// The refusal for a request or answer that cannot be encoded: it nests past the plane's bound.
#[cold]
#[inline(never)]
pub(super) fn encoding_failed() -> crate::codec::protocol::IrError {
    crate::codec::protocol::IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ClientError,
        provider_signal: Some("request encoding failed".into()),
        retry_after: None,
    }
}
