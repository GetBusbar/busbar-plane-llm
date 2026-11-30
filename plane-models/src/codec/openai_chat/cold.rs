// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The OpenAI Chat codec's cold code: the one sanctioned sibling of the request-path modules.
//! Every function here is `#[cold]`, runs off the normal request (a refusal's
//! text), and holds no loop over request data.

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
