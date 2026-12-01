// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Established error and media vocabulary only the LLM dialects name.
//!
//! Moved from `busbar_plugin_sdk::protocol` (busbar 6a5b41305b^): the engine names none of these, so
//! they live with the one plane that does. The rest of that vocabulary stays in the contract.

use busbar_plugin_sdk::protocol::ERR_TYPE_NOT_FOUND;

/// Unknown-model / not-found forward kind (aliases the `not_found_error` type).
pub const KIND_NOT_FOUND: &str = ERR_TYPE_NOT_FOUND;

/// Streaming MIME type for event-stream responses — the `Content-Type` value that
pub const TEXT_EVENT_STREAM: &str = "text/event-stream";

/// Unknown/foreign egress protocol default `User-Agent`: a generic-but-present UA still beats
pub const EGRESS_UA_DEFAULT: &str = "okhttp/4.12.0";

/// An IR-level error, currently an alias for [`CanonicalSignal`](crate::sdk::upstream::CanonicalSignal)
pub type IrError = crate::sdk::upstream::CanonicalSignal;
