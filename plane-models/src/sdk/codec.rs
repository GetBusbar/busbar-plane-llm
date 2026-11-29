// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Shared wire bodies, neutral IR outcomes, usage faults and explicit host services.
//!
//! Moved from `busbar_contract::codec` (busbar 6a5b41305b^): the engine names none of these, so
//! they live with the one plane that does. `CodecError` and `TRANSLATE_BODY_MAX_BYTES_DEFAULT` came here
//! when the contract crate left the plugin SDK (no engine user).

use busbar_plugin_sdk::bounded::SlabBytes;
use busbar_plugin_sdk::json::Value;

/// An upstream response body a producer could not decode into its operation's IR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodecError {
    /// The payload violates the selected codec's grammar or required shape.
    Malformed(String),
}

/// The translation cap a plane bounds a response's translation at when its settings name none: 32 MiB, the
/// host's own default for an unconfigured `limits.request_body_max_bytes`. The cap a plane enforces is the one the
/// host hands it in the settings it is opened and refreshed with, held in the plane's own state.
pub const TRANSLATE_BODY_MAX_BYTES_DEFAULT: usize = 32 * 1024 * 1024;

/// A serialized wire body plus the content type its producer chose for it. The engine relays both without
#[derive(Debug)]
pub struct WireBody {
    /// Serialized payload bytes in the caller-owned slab.
    pub bytes: SlabBytes,
    /// Media type selected by the payload producer.
    pub content_type: http::HeaderValue,
}

impl WireBody {
    /// JSON body — the common case.
    pub fn json(bytes: SlabBytes) -> Self {
        Self {
            bytes,
            content_type: http::HeaderValue::from_static(
                busbar_plugin_sdk::protocol::APPLICATION_JSON,
            ),
        }
    }
    /// A body with an explicit content-type (e.g. audio speech). Falls back to octet-stream if the
    pub fn typed(bytes: SlabBytes, content_type: &str) -> Self {
        let content_type = http::HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| http::HeaderValue::from_static("application/octet-stream"));
        Self {
            bytes,
            content_type,
        }
    }
}

/// The egress request wire a hop produced: a JSON `Value` still to be shim/model-shaped by the
#[derive(Debug)]
pub enum EgressWire {
    /// A JSON egress body the router still post-shapes (shim-key strip, model rewrite, path-base).
    Json(Value),
    /// A final egress body a non-JSON wire already serialized.
    Bytes(SlabBytes),
    /// A final JSON egress body its dialect wrote with the router's shaping already applied (shim keys
    /// never written, the lane's model and `path_base` members written in place): sent as it is.
    Body(Vec<u8>),
    /// NO egress body could be written, and `reason` says why. The loud arm: a handle that cannot
    Unrepresentable {
        /// Why the requested representation cannot carry this payload.
        reason: String,
    },
}

#[cfg(test)]
impl EgressWire {
    /// Test view: the JSON body the wire carries, as the contract's tree, whether the router still
    /// shapes it ([`Self::Json`]) or the writer wrote it final ([`Self::Body`]); `None` otherwise.
    pub fn json_tree(self) -> Option<Value> {
        match self {
            Self::Json(value) => Some(value),
            Self::Body(bytes) => busbar_plugin_sdk::json::parse_value(&bytes).ok(),
            Self::Bytes(_) | Self::Unrepresentable { .. } => None,
        }
    }
}

/// The neutral outcome of a non-stream cross-protocol response translation. Mirrors every exit of the
#[derive(Debug)]
pub enum TranslatedResponse {
    /// A JSON ingress body (`application/json`) the caller still post-processes (native response-metrics
    Json(Value),
    /// A final JSON ingress body (`application/json`) its dialect wrote with the response metrics the
    /// caller asked for already in place: delivered as it is.
    Body(Vec<u8>),
    /// A final ingress body + its own content-type (a non-JSON ingress wire — speech audio — or the
    Typed(WireBody),
    /// Synthesized native stream frames (a wants-stream ingress answered by a BUFFERED upstream —
    StreamFrames(Vec<u8>),
    /// JSON path only: the ingress protocol does not serve this operation → the caller renders the 404
    IngressUnsupported,
    /// Opaque path only: the egress read succeeded but the ingress handler is absent, so no client body
    Untranslatable,
}

/// How the router shapes a translated JSON request for its far end, handed to the writer so it
/// writes the final body ([`EgressWire::Body`]) instead of a tree the router edits afterwards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EgressShape {
    /// The far end reads the model from the body: the lane's wire model is written as `model`.
    pub names_model: bool,
    /// The far end sits behind a `path_base`: its dialect's path-base reshape applies.
    pub path_base: bool,
}

/// The per-response metrics a dialect writes into a whole answer (Bedrock's `metrics.latencyMs`),
/// handed to the writer so it writes the final body ([`TranslatedResponse::Body`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResponseMetrics {
    /// The attempt's elapsed time, when the host measured one.
    pub elapsed_ms: Option<u64>,
}

/// A USAGE-TAP FAULT: why a cell's usage tap could not read a same-protocol 2xx body, so the request
/// billed 0 tokens. It is DATA the tap returns (a plane codec's error result): the plane carries it
/// out beside the units it reports. It carries only the shape: no port, no latch and no static, so
/// a codec reaches no host to report it and holds nothing that counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageTapFault {
    /// The cell's own reader refused the body (`decode`).
    Decode,
    /// The body is not JSON (`bad_json`).
    BadJson,
    /// The caller's dialect is not one the tap reads (`unknown_protocol`).
    UnknownProtocol,
}

// The labels the tap faults are counted under; this plane's tests read them.
#[cfg(test)]
impl UsageTapFault {
    /// The `reason` label the kernel counts the fault under.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            UsageTapFault::Decode => "decode",
            UsageTapFault::BadJson => "bad_json",
            UsageTapFault::UnknownProtocol => "unknown_protocol",
        }
    }
}

/// THE HOST SERVICES A CODEC READS — the handle a codec is HANDED, never a port it reaches.
///
/// A codec that mints a random wire identifier, or stamps a creation time the answer it is writing
/// does not carry, reads the HOST's entropy and the HOST's wall clock through the `&dyn CodecHost`
/// its caller passes down the codec call graph: a plane hands one over the host services it was
/// given at open. This is only the shape: it holds no state, so there is no process-wide port here
/// to arm, and a codec with no handle has nothing to call.
pub trait CodecHost: Sync {
    /// Fill `out` with fresh bytes from the host's CSPRNG and answer `true`, or answer `false` when
    fn fill_entropy(&self, out: &mut [u8]) -> bool;

    /// The host's wall clock, whole seconds since the Unix epoch, or `None` when the host holds no
    fn wall_clock_now(&self) -> Option<u64>;

    /// The host's MONOTONIC clock, nanoseconds from an origin fixed for the process's life (the
    fn monotonic_ns(&self) -> Option<u64> {
        None
    }
}
