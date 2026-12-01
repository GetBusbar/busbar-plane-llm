// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! An upstream's error as a dialect extracts it, and the canonical signal a normalizer places it in.
//!
//! Moved from `busbar_plugin_sdk::upstream` (busbar 6a5b41305b^): the engine names neither, so they
//! live with the one plane that does. `StatusClass` and `Disposition` stay in the contract.

use busbar_plugin_sdk::upstream::StatusClass;

/// Raw upstream error extracted from HTTP response (Stage 1a output).
#[derive(Debug, Clone)]
pub struct RawUpstreamError {
    /// The upstream's HTTP status code.
    pub http_status: u16,
    /// Provider-specific error *code* (e.g. a numeric `code` field), checked against `error_map`.
    pub provider_code: Option<String>,
    /// Provider-specific structured error *type* (e.g. a `type`/`error.type` string), checked
    /// against `error_map` as a second signal when the code doesn't match.
    pub structured_type: Option<String>,
    /// Upstream `Retry-After` header value in whole seconds, when present. The per-protocol
    /// `extract_error` methods only see the body (no headers), so the forwarding layer — which has
    /// the response headers — parses and sets this after `extract_error` returns. `normalize_raw_error`
    /// then propagates it into `CanonicalSignal.retry_after` so the cooldown floor is honored.
    pub retry_after_secs: Option<u64>,
}

impl RawUpstreamError {
    /// THE STATUS ALONE, claiming no provider vocabulary — what one outbound attempt reports when
    pub fn from_status(status: u16) -> Self {
        Self {
            http_status: status,
            provider_code: None,
            structured_type: None,
            retry_after_secs: None,
        }
    }
}

/// Canonical signal emitted by protocol normalizers.
/// Stage 1 output → Stage 2 input.
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalSignal {
    /// The status class the signal was placed in.
    pub class: StatusClass,
    /// The provider code or structured type that placed it, when one did.
    pub provider_signal: Option<String>,
    /// The upstream's stated cooldown floor in whole seconds, when it stated one.
    pub retry_after: Option<u64>,
}
