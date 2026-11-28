// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Body-shaping helpers on either side of a translate. They are pure over the plane's own
//! declarations and the neutral billing carrier (no socket, clock or configuration but the host's
//! translation cap), and the suites that pin them are codec suites, so they travel with the codecs.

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

/// How many registered dialects declare an array-stream shim key.
const SHIM_KEY_COUNT: usize = shim_key_count();

/// Every registered dialect's array-stream shim key, in [`crate::codec::DIALECTS`] order, gathered at
/// compile time so the strip does not walk the dialect table per body.
const SHIM_KEYS: [&str; SHIM_KEY_COUNT] = shim_keys();

/// [`SHIM_KEYS`] for a writer that writes the shaped body itself and never writes these members.
pub(crate) const ROUTER_SHIM_KEYS: &[&str] = &SHIM_KEYS;

const fn shim_key_count() -> usize {
    let dialects = crate::codec::DIALECTS;
    let (mut i, mut n) = (0, 0);
    while i < dialects.len() {
        if dialects[i].decl.array_stream_shim_key.is_some() {
            n += 1;
        }
        i += 1;
    }
    n
}

const fn shim_keys<const N: usize>() -> [&'static str; N] {
    let dialects = crate::codec::DIALECTS;
    let mut out = [""; N];
    let (mut i, mut n) = (0, 0);
    while i < dialects.len() {
        if let Some(key) = dialects[i].decl.array_stream_shim_key {
            out[n] = key;
            n += 1;
        }
        i += 1;
    }
    out
}

/// The byte writers' form of the shim-key strip: the router's injected keys removed from the
/// pass-through members before they are written (`stream` is the egress writer's own member).
pub(crate) fn strip_shim_extra(extra: &mut crate::codec::json::Extra) {
    for key in SHIM_KEYS {
        extra.remove(key);
    }
}

#[cfg(test)]
#[path = "../tests/wire_shim_tests.rs"]
mod tests;
