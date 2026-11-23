// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE ONE WIRE-COMPATIBLE HASHER (PLANE-LLM-SYNTH-ID, drop-in): the tool-call ids this plane
//! synthesizes keep 1.5.5's bytes. 1.5.5 hashed with std's `DefaultHasher::new()`, SipHash-1-3 under
//! a zero key, which std does not promise to keep; siphasher's `SipHasher13::new()` is that hash,
//! pinned. This file is its only user (busbar-release bad-patterns LINT-RULES LR-159).

use std::hash::{Hash, Hasher};

use siphasher::sip::SipHasher13;

/// A Gemini `functionCall`'s id (the wire carries none): stable per call index, name and turn salt
/// (a response's `responseId`, `""` on the request side), as 1.5.5 synthesized it.
pub(crate) fn gemini(call_index: usize, function_name: &str, turn_salt: &str) -> String {
    let mut hasher = SipHasher13::new();
    call_index.hash(&mut hasher);
    function_name.hash(&mut hasher);
    turn_salt.hash(&mut hasher);
    format!("call_{:016x}", hasher.finish())
}

/// The id of a response tool call whose upstream `id` was blank or absent.
pub(crate) fn response(ordinal: usize, name: &str) -> String {
    let mut hasher = SipHasher13::new();
    ordinal.hash(&mut hasher);
    name.hash(&mut hasher);
    format!("call_{:016x}", hasher.finish())
}

/// Compact stream identity for a provider response ID. It need not be retained verbatim.
pub(crate) fn stream_scope(response_id: &str) -> u64 {
    let mut hasher = SipHasher13::new();
    response_id.hash(&mut hasher);
    hasher.finish()
}

/// Modern Chat fallback. A wire index and collision suffix keep IDs distinct within this turn.
pub(crate) fn stream_response(
    index: usize,
    name: &str,
    scope: Option<u64>,
    suffix: usize,
) -> String {
    let mut hasher = SipHasher13::new();
    scope.hash(&mut hasher);
    name.hash(&mut hasher);
    format!("call_bbstream_{index}_{suffix}_{:016x}", hasher.finish())
}
