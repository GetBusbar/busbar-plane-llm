// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The LLM plane's own error numbers (PLUGIN-ERROR-CODES r4, IF §50): the numbers this plane
//! may raise, each one row of the repo's `docs/diagnostics.json` (code `BUSBAR-busbar-plane-models-NNNN`,
//! slug, title, summary and action live there, never in the binary). The plane states them in
//! `describe` (`D_ERRORS`, [`crate::describe::ERRORS`]); a coded line is a `tracing` event with a
//! `diag = <number>` field ([`diag_warn!`], [`diag_debug!`]), which the plane's log bridge
//! (`crate::host::LogBridge`) hands to core as `Host::log_error(level, number, text)`.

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

/// One declared error number. Its texts are the `docs/diagnostics.json` row of the same number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The number (`D_ERRORS`); core renders it `BUSBAR-busbar-plane-models-<number>`.
    pub code: u16,
}

/// `warn!` carrying `diag = <number>`: the one spelling the codec's coded warns use.
macro_rules! diag_warn {
    ($diag:expr, $($rest:tt)*) => {
        $crate::codec::plane_warn!(diag = u64::from($diag.code), $($rest)*)
    };
}
pub(crate) use diag_warn;

/// `debug!` carrying `diag = <number>` (the benign-recurring arm).
macro_rules! diag_debug {
    ($diag:expr, $($rest:tt)*) => {
        $crate::codec::plane_debug!(diag = u64::from($diag.code), $($rest)*)
    };
}
pub(crate) use diag_debug;

/// A cross-protocol transcode clamped `n > 1` to 1.
pub const IR_CLAMP_N_TO_1: Diagnostic = Diagnostic { code: 7078 };
/// A provider `cachedContent` reference did not cross.
pub const IR_DROP_CACHED_CONTENT: Diagnostic = Diagnostic { code: 7084 };
/// `cache_control` breakpoints past the egress dialect's cap were dropped.
pub const IR_DROP_CACHE_CONTROL_OVER_CAP: Diagnostic = Diagnostic { code: 7081 };
/// Provider-hosted tools did not cross.
pub const IR_DROP_HOSTED_TOOLS: Diagnostic = Diagnostic { code: 7082 };
/// Per-message participant names did not cross.
pub const IR_DROP_MESSAGE_NAME: Diagnostic = Diagnostic { code: 7083 };
/// Prompt-cache breakpoints did not cross.
pub const IR_DROP_PROMPT_CACHE: Diagnostic = Diagnostic { code: 7080 };
/// A reasoning or thinking ask did not cross.
pub const IR_DROP_REASONING: Diagnostic = Diagnostic { code: 7079 };
/// An unmapped member did not cross.
pub const IR_DROP_UNMODELED_KEYS: Diagnostic = Diagnostic { code: 7085 };
/// Stop sequences past the egress dialect's cap were truncated.
pub const IR_TRUNCATE_STOP_SEQUENCES: Diagnostic = Diagnostic { code: 7086 };
/// The usage tap could not read a same-protocol body as JSON.
pub const USAGE_TAP_BAD_JSON: Diagnostic = Diagnostic { code: 5028 };
/// The usage tap met an ingress protocol it does not know.
pub const USAGE_TAP_UNKNOWN_PROTOCOL: Diagnostic = Diagnostic { code: 5027 };
/// An event-stream `:event-type` header past its cap.
pub const EVENTSTREAM_EVENTTYPE_HEADER_OVERSIZE: Diagnostic = Diagnostic { code: 9004 };
/// An event-stream `:exception-type` header past its cap.
pub const EVENTSTREAM_EXCEPTIONTYPE_HEADER_OVERSIZE: Diagnostic = Diagnostic { code: 9005 };
/// An event-stream frame past its cap.
pub const EVENTSTREAM_FRAME_OVERSIZE: Diagnostic = Diagnostic { code: 9006 };
/// Provider metadata did not cross.
pub const PROTO_DROP_PROVIDER_METADATA: Diagnostic = Diagnostic { code: 7088 };

/// A caller requested an unsupported protocol major version.
pub const UNSUPPORTED_PROTOCOL_VERSION: Diagnostic = Diagnostic { code: 7180 };

/// Every number this plane declares, ascending: the 1.5.5 lane-engine numbers (5001-5031) kept in the
/// catalog with the codec's own. The drift test holds it equal to `docs/diagnostics.json`'s live rows
/// and to [`crate::describe::ERRORS`].
#[cfg(test)]
pub static DIAGNOSTICS: &[Diagnostic] = &[
    Diagnostic { code: 3102 },
    Diagnostic { code: 3103 },
    Diagnostic { code: 3104 },
    Diagnostic { code: 3105 },
    Diagnostic { code: 3117 },
    Diagnostic { code: 5001 },
    Diagnostic { code: 5002 },
    Diagnostic { code: 5003 },
    Diagnostic { code: 5004 },
    Diagnostic { code: 5010 },
    Diagnostic { code: 5011 },
    Diagnostic { code: 5012 },
    Diagnostic { code: 5013 },
    Diagnostic { code: 5014 },
    Diagnostic { code: 5015 },
    Diagnostic { code: 5016 },
    Diagnostic { code: 5017 },
    Diagnostic { code: 5018 },
    Diagnostic { code: 5025 },
    USAGE_TAP_UNKNOWN_PROTOCOL,
    USAGE_TAP_BAD_JSON,
    Diagnostic { code: 5030 },
    Diagnostic { code: 5031 },
    IR_CLAMP_N_TO_1,
    IR_DROP_REASONING,
    IR_DROP_PROMPT_CACHE,
    IR_DROP_CACHE_CONTROL_OVER_CAP,
    IR_DROP_HOSTED_TOOLS,
    IR_DROP_MESSAGE_NAME,
    IR_DROP_CACHED_CONTENT,
    IR_DROP_UNMODELED_KEYS,
    IR_TRUNCATE_STOP_SEQUENCES,
    PROTO_DROP_PROVIDER_METADATA,
    UNSUPPORTED_PROTOCOL_VERSION,
    EVENTSTREAM_EVENTTYPE_HEADER_OVERSIZE,
    EVENTSTREAM_EXCEPTIONTYPE_HEADER_OVERSIZE,
    EVENTSTREAM_FRAME_OVERSIZE,
];

// Keep only fixed-size fingerprints: both entry count and retained bytes stay bounded
// across config reloads, even when an invalid class name is arbitrarily long.
const ERROR_MAP_WARNING_CACHE_CAPACITY: usize = 256;

/// The 64-bit FNV-1a fingerprint of an `error_map` value: deterministic, keyless and cheap, which
/// is all a warn-dedupe cache needs (a collision only suppresses one warning until it is evicted).
fn value_fingerprint(value: &str) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    value.bytes().fold(OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

fn fresh_error_map_warning(seen: &mut std::collections::VecDeque<u64>, value: &str) -> bool {
    let fingerprint = value_fingerprint(value);
    if seen.contains(&fingerprint) {
        return false;
    }
    if seen.len() == ERROR_MAP_WARNING_CACHE_CAPACITY {
        seen.pop_front();
    }
    seen.push_back(fingerprint);
    true
}

/// Report an operator `error_map` value naming no status class, deduplicating the
/// last 256 distinct fingerprints in FIFO order. Evicted values can warn again;
/// a fingerprint collision can suppress a warning until that entry is evicted.
/// As in 1.5.5 this is uncoded (neither 1.5.5 nor the catalogue assigns a code).
pub fn warn_error_map_class_unrecognized(value: &str) {
    use std::collections::VecDeque;
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<VecDeque<u64>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(VecDeque::new()));

    let fresh = {
        let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
        fresh_error_map_warning(&mut seen, value)
    };

    if fresh {
        crate::codec::plane_warn!(
            error_map_value = value,
            "error_map maps an error to an unrecognized status class; the mapping is IGNORED and \
             classification continues with the remaining provider and HTTP rules. Valid classes: rate_limit, overloaded, \
             server_error, timeout, network, auth, billing, client_error, context_length"
        );
    }
}

#[cfg(test)]
#[path = "../tests/diagnostics_warning_bound_tests.rs"]
mod warning_bound_tests;

#[cfg(test)]
#[path = "../tests/diagnostics_reentry_tests.rs"]
mod reentry_tests;

#[cfg(test)]
#[path = "../tests/diagnostics_drift_tests.rs"]
mod drift_tests;
