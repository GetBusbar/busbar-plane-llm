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

use serde_json::Value;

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

/// Remove the router-internal shim keys the route layer injects for path-model ingress protocols
/// (`gemini`, `bedrock`), whose wire carries the model in the URL and stream intent in the path.
///
///   - The gemini JSON-array key is never a native body field for any backend (it only affects
///     response framing), so it is stripped unconditionally, for body-model ingress too.
///   - `stream` is a body field for body-model protocols (openai/anthropic/cohere/responses), where
///     the egress writer authoritatively writes `"stream": <ir.stream>`, and a path shim for
///     path-model egress (`gemini`/`bedrock`). So it is stripped iff the egress is gemini/bedrock,
///     never by ingress: an ingress-gated strip would delete the writer-authored `"stream": true` on a
///     path-model-ingress to body-model-egress streaming hop, and the backend would answer non-streaming.
///   - `model` is never stripped here: a body-model egress requires it and `rewrite_model` installs
///     the authoritative one. Within one dialect the relay removes the spliced `model`.
///
/// Returns whether the body changed. It runs on a translated body only; within one dialect the relay
/// removes the same members by byte splices (`exchange::attempt::relay_request`).
pub fn strip_router_shim_keys(v: &mut Value, egress_protocol: &str) -> bool {
    let mut changed = false;
    if let Some(obj) = v.as_object_mut() {
        for key in SHIM_KEYS {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }

        if crate::codec::decl_of(egress_protocol)
            .map(|d| d.has_model_in_url)
            .unwrap_or(false)
            && obj.remove("stream").is_some()
        {
            changed = true;
        }
    }
    changed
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
