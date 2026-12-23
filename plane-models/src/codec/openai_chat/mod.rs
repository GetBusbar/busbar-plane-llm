// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OpenAI protocol reader/writer implementation.

// TODO(cold): not yet marked request-path. Its readers parse upstream error bodies into the DOM
// and hand RawUpstreamError owned Strings; mark the tree once the central `cold` module lands.

use crate::codec::dialect::ir_parse_error;
use crate::codec::ir::{IrStreamEvent, IrUsage};
use crate::codec::ir_encode::{
    ascii_lower, openai_file_data, ASCII_LOWER_MAX, AUDIO_WAV, FORMAT_MP3,
};
use crate::codec::keys;
use http::StatusCode;

use crate::codec::dialect::context_length_prose_scan;

use crate::codec::framework::{ERR_TYPE_OVERLOADED, ERR_TYPE_SERVER_ERROR};
use crate::codec::protocol::*;
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::upstream::StatusClass;

use super::proto_codec::*;
use crate::codec::egress_prep::{LaneCaps, MaxOutputKey};
use crate::codec::usage_count::{CountRead, CountSlot, UsageCount};

use super::proto_codec::{Protocol, ProtocolReader, ProtocolWriter, StreamFraming};

#[rustfmt::skip]
#[path = "map.gen.rs"]
mod map;
mod cold;
pub mod handler;
mod provider;
mod reader;
pub(super) mod routes;
pub(crate) mod slots;
mod stream_tools;
#[cfg(not(test))]
mod writer;
#[cfg(test)]
pub(crate) mod writer;

pub(crate) use reader::{read_native_stream_error, read_native_stream_usage, read_stream_done};
pub(crate) use stream_tools::StreamTools;

/// Build this dialect's wire codec (a fresh instance per resolution).
pub fn protocol() -> Protocol {
    Protocol::new(VENDOR_NAME, OpenAiReader, OpenAiWriter::new())
}

/// OpenAI's `GET /v1/models` envelope: `model` objects (`owned_by: "busbar"`, `created: 0`) in
/// `{"data":[...],"object":"list"}`, written directly in sorted key order.
fn models_list_envelope(names: &[&str], out: &mut Vec<u8>) {
    let mut root = crate::codec::wire::Obj::open(out);
    if let Some(mut data) = root.arr(keys::DATA) {
        for id in names {
            let mut m = data.obj();
            m.u64(CREATED, 0);
            m.str(keys::ID, id);
            m.str(keys::OBJECT, keys::MODEL);
            m.str("owned_by", "busbar");
            m.close();
        }
        data.close();
    }
    root.str(keys::OBJECT, LIST);
    root.close();
}

/// A model object shared by the list and retrieve endpoints.
pub(crate) fn model_object(id: &str) -> serde_json::Value {
    serde_json::json!({ (keys::ID): id, (keys::OBJECT): keys::MODEL, (CREATED): 0, "owned_by": "busbar" })
}

/// Router detection: `/v1/chat/completions` (7), then the OpenAI-family JSON/audio/image ops
/// (`/v1/embeddings`, `/v1/moderations`, `/v1/images/…`, `/v1/audio/…`; 14, the loosest path
/// claims).
fn claims(
    _h: crate::codec::protocol::HeadFields<'_>,
    path: &str,
) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::protocol::ClaimStrength;
    if path.ends_with("/v1/chat/completions") {
        return Some(ClaimStrength(7));
    }
    if path.ends_with("/v1/embeddings")
        || path.ends_with("/v1/moderations")
        || path.contains("/v1/images/")
        || path.contains("/v1/audio/")
    {
        return Some(ClaimStrength(14));
    }
    None
}

/// Headerless detection. A `/v1/models/{id}` no sibling claimed more tightly (25, looser than
/// Gemini's `/v1/models/{id}:{action}` at 20, so a genuine Gemini action wins and a colon-bearing
/// OpenAI fine-tune id stays OpenAI) and an exact `/v1/chat/completions` (55).
fn residual_claims(path: &str) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::protocol::ClaimStrength;
    if path.starts_with("/v1/models/") {
        return Some(ClaimStrength(25));
    }
    if path == "/v1/chat/completions" {
        return Some(ClaimStrength(55));
    }
    None
}

/// OpenAI's protocol declaration.
pub const DECL: ProtocolDecl = ProtocolDecl {
    provider: &provider::PROVIDER,
    projection: crate::codec::ir::projection::Projection {
        alternate_cap: Some("max_completion_tokens"),
        ..crate::codec::ir::projection::MESSAGES
    },
    name: VENDOR_NAME,
    codec: dialect_codec!(VENDOR_NAME),
    handler: Some(&handler::OpenAiRequestHandler),
    verbs: &[
        crate::sdk::operation::OpVerb::CHAT,
        crate::sdk::operation::OpVerb::EMBEDDINGS,
        crate::sdk::operation::OpVerb::MODERATION,
        crate::sdk::operation::OpVerb::IMAGE,
        crate::sdk::operation::OpVerb::TRANSCRIPTION,
        crate::sdk::operation::OpVerb::SPEECH,
    ],
    #[cfg(test)]
    head_keys: super::proto_codec::LLM_CHAT_HEAD_KEYS,
    streaming_content_type: Some(crate::codec::protocol::TEXT_EVENT_STREAM),
    array_stream_shim_key: None,

    native_tool_id_prefix: Some("call_"),
    stream_usage_requires_opt_in: true,
    requires_max_tokens: false,
    #[cfg(test)]
    stop_sequence_cap: Some((4, "OpenAI")),
    cache_markers_model_gated: false,
    fills_thought_signature: false,
    frame_after_message_start: None,
    max_cache_control_breakpoints: None,
    #[cfg(test)]
    quota_exceeded_status: http::StatusCode::TOO_MANY_REQUESTS.as_u16(),
    ingress_is_eventstream: false,
    emits_sse_done_terminator: true,
    max_citations_per_delta: None,

    egress_user_agent: "OpenAI/Python 1.54.0",
    has_model_in_url: false,
    auth_failure_status_and_kind: (
        http::StatusCode::UNAUTHORIZED.as_u16(),
        crate::codec::protocol::ERR_TYPE_AUTHENTICATION,
    ),
    ingress_relayed_response_header_names: &[],
    auth_failure_message: AUTH_FAILURE_MSG,
    has_native_path_not_found: false,
    egress_stream_accept: crate::codec::protocol::TEXT_EVENT_STREAM,
    models_list_envelope: Some(models_list_envelope),
    model_object: Some(model_object),
    claims: Some(claims),
    residual_claims: Some(residual_claims),

    residual_default: true,
    vendor_response_metadata: None,

    list_models_fingerprint_headers: &[],
    static_headers: &[],
};

/// This dialect's registration (listed in `crate::codec::DIALECTS`).
pub(crate) const ENTRY: super::proto_codec::DialectEntry = super::proto_codec::DialectEntry {
    decl: &DECL,
    protocol,
    with_writer: |f| {
        let w = OpenAiWriter::new();
        f(&w)
    },
    with_reader: |f| f(&OpenAiReader),
    leaf: &handler::LEAF,
};

/// Largest upstream `tool_calls[].index` accepted in a streaming chunk (OpenAI documents at most 128
/// parallel calls, so 127 is the highest valid 0-based index).
const MAX_TOOL_INDEX: u64 = 127;

/// Cap on distinct tool-call indices tracked per stream (`open_tools`), bounding memory and
/// synthesized BlockStart events against a backend emitting unbounded unique indices.
const MAX_OPEN_TOOLS: usize = crate::codec::dialect::MAX_OPEN_TOOL_CALLS;

/// OpenAI Chat's usage counts, as data. `prompt_tokens` already includes the cached prefix
/// (`prompt_tokens_details.cached_tokens`) and the cache writes
/// (`prompt_tokens_details.cache_write_tokens`); both are subtracted (saturating) and carried as
/// the IR's additive cache read and cache write, as on Responses (owner LEDGER-100: every count a
/// provider reports is ledgered under its own class; OpenAI bills a write at its own rate). A TTL
/// partition of the write meters by TTL through the shared Responses rule
/// ([`crate::codec::ir::cache_writes`]).
const USAGE: &[UsageCount] = &[
    (
        CountSlot::CacheWrite30m,
        CountRead::Opt(&[
            PROMPT_TOKENS_DETAILS,
            "cache_write_tokens_details",
            "ttl_30m_tokens",
        ]),
    ),
    (
        CountSlot::CacheWrite12h,
        CountRead::Opt(&[
            PROMPT_TOKENS_DETAILS,
            "cache_write_tokens_details",
            "ttl_12h_tokens",
        ]),
    ),
    (CountSlot::Input, CountRead::Zero(&[PROMPT_TOKENS])),
    (
        CountSlot::Input,
        CountRead::Less(&[PROMPT_TOKENS_DETAILS, keys::CACHED_TOKENS]),
    ),
    (
        CountSlot::Input,
        CountRead::Less(&[PROMPT_TOKENS_DETAILS, keys::CACHE_WRITE_TOKENS]),
    ),
    (
        CountSlot::CacheWrite,
        CountRead::Opt(&[PROMPT_TOKENS_DETAILS, keys::CACHE_WRITE_TOKENS]),
    ),
    (CountSlot::Output, CountRead::Zero(&[COMPLETION_TOKENS])),
    (
        CountSlot::CacheRead,
        CountRead::Opt(&[PROMPT_TOKENS_DETAILS, keys::CACHED_TOKENS]),
    ),
    (
        CountSlot::Reasoning,
        CountRead::Lenient(&[COMPLETION_TOKENS_DETAILS, keys::REASONING_TOKENS]),
    ),
    (
        CountSlot::InputAudio,
        CountRead::Lenient(&[PROMPT_TOKENS_DETAILS, AUDIO_TOKENS]),
    ),
    (
        CountSlot::OutputAudio,
        CountRead::Lenient(&[COMPLETION_TOKENS_DETAILS, AUDIO_TOKENS]),
    ),
    (
        CountSlot::AcceptedPrediction,
        CountRead::Lenient(&[COMPLETION_TOKENS_DETAILS, ACCEPTED_PREDICTION_TOKENS]),
    ),
    (
        CountSlot::RejectedPrediction,
        CountRead::Lenient(&[COMPLETION_TOKENS_DETAILS, REJECTED_PREDICTION_TOKENS]),
    ),
];

/// Chat's cache slices: `prompt_tokens_details` slices of `prompt_tokens`.
const CACHE_WRITE_SLICES: crate::codec::ir::cache_writes::CacheWriteSlices =
    crate::codec::ir::cache_writes::CacheWriteSlices {
        details: PROMPT_TOKENS_DETAILS,
        total: PROMPT_TOKENS,
        partition_refusal: "OpenAI Chat cache write partition is missing, invalid, or inconsistent",
        over_total_refusal: "OpenAI Chat cached + cache-write tokens exceed the prompt total",
    };

/// Stable identifier of the identity [`read_openai_usage`] checks `usage.total_tokens` against,
/// carried on [`crate::codec::ir::UsageIdentityNote::identity`].
const OPENAI_USAGE_IDENTITY: &str = "openai.usage";

/// An OpenAI Chat `usage` object (`None` when absent) to the IR usage through [`USAGE`]; the
/// serving tier (`service_tier`, a top-level member beside `usage`) is a word, set from `tier`.
fn read_openai_usage<'a, J: crate::codec::wire::Json<'a>>(
    usage: Option<J>,
    tier: Option<J>,
) -> Result<crate::codec::ir::IrUsage, IrError> {
    let mut ir = crate::codec::usage_count::read_usage(VENDOR_NAME, usage, USAGE)?;
    crate::codec::ir::cache_writes::normalize(&CACHE_WRITE_SLICES, usage, &mut ir);

    ir.detail.usage_identity_note = crate::codec::usage_count::stated_total_note_if(
        VENDOR_NAME,
        OPENAI_USAGE_IDENTITY,
        usage.and_then(|u| u.member(keys::TOTAL_TOKENS)),
        &mut ir,
        !crate::codec::usage_count::refused_any(usage, USAGE),
    );
    ir.detail.service_tier = crate::codec::carry::read_word(map::WORDS_SERVED_TIER, tier);
    ir.detail.by_modality = usage.and_then(read_by_modality);
    Ok(ir)
}

/// Max plain integer whose micro-unit Count (`n * 1_000_000`) fits a signed 64-bit column.
const MAX_PLAIN_WHOLE: u64 = 9_223_372_036_854;

#[inline]
fn parse_plain_whole_bytes(bytes: Option<&[u8]>) -> Result<Option<u64>, ()> {
    match bytes {
        None | Some(b"null") => Ok(None),
        Some(bytes) => {
            if bytes.is_empty() || bytes.len() > 13 {
                return Err(());
            }
            let mut n = 0u64;
            for &b in bytes {
                let d = b.wrapping_sub(b'0');
                if d > 9 {
                    return Err(());
                }
                n = n * 10 + u64::from(d);
            }
            (n <= MAX_PLAIN_WHOLE).then_some(Some(n)).ok_or(())
        }
    }
}

/// Zero-alloc fast projection from pre-scanned OpenAI Chat usage field spans into
/// [`crate::codec::chat_handle::FastUsage`]. Falls back cleanly to [`read_openai_usage_tokens_fast`]
/// for fractional counts, cache-write partitions, refusals, or stated-total mismatches.
fn read_openai_usage_fast_from_scan(
    body: &[u8],
    scanned: &crate::codec::wire::scan::OpenAiResponseScan,
) -> crate::codec::chat_handle::FastUsage {
    use crate::codec::chat_handle::{FastExactTokens, FastUsage};
    use crate::codec::wire::Raw;

    if !scanned.usage_is_object {
        return FastUsage::Fast(FastExactTokens::default());
    }
    let slice = |span: Option<(usize, usize)>| span.map(|(s, e)| &body[s..e]);
    if scanned.has_cache_write_details
        || slice(scanned.cache_write_tokens).is_some_and(|b| b != b"null")
    {
        return FastUsage::Full(read_openai_usage_fallback(
            scanned.usage.map(|(s, e)| Raw::new(&body[s..e])),
        ));
    }
    if let (Ok(prompt), Ok(completion), Ok(cached), Ok(total)) = (
        parse_plain_whole_bytes(slice(scanned.prompt_tokens)),
        parse_plain_whole_bytes(slice(scanned.completion_tokens)),
        parse_plain_whole_bytes(slice(scanned.cached_tokens)),
        parse_plain_whole_bytes(slice(scanned.total_tokens)),
    ) {
        let ordinary = match (prompt, cached) {
            (Some(p), Some(cr)) => match p.checked_sub(cr) {
                Some(diff) => Some(diff),
                None => {
                    return FastUsage::Full(read_openai_usage_fallback(
                        scanned.usage.map(|(s, e)| Raw::new(&body[s..e])),
                    ));
                }
            },
            (Some(p), None) => Some(p),
            (None, _) => None,
        };
        if let Some(reported_total) = total {
            let summed = ordinary
                .unwrap_or(0)
                .checked_add(completion.unwrap_or(0))
                .and_then(|s| s.checked_add(cached.unwrap_or(0)));
            if summed != Some(reported_total) {
                return FastUsage::Full(read_openai_usage_fallback(
                    scanned.usage.map(|(s, e)| Raw::new(&body[s..e])),
                ));
            }
        }
        return FastUsage::Fast(FastExactTokens {
            input: ordinary,
            output: completion,
            cache_read: cached,
        });
    }
    FastUsage::Full(read_openai_usage_tokens_fast(
        scanned.usage.map(|(s, e)| Raw::new(&body[s..e])),
    ))
}

/// Zero-DOM single-pass OpenAI Chat usage projection straight to [`crate::codec::chat_handle::FastUsage`].
/// Falls back to the full [`read_openai_usage`] table reader over `legacy::tree` when cache-write/TTL
/// normalization, count refusals, or stated-total reconciliation mismatches occur.
fn read_openai_usage_inline(
    usage: Option<crate::codec::wire::Raw<'_>>,
) -> crate::codec::chat_handle::FastUsage {
    use crate::codec::chat_handle::{FastExactTokens, FastUsage};
    use crate::codec::wire::Raw;
    use busbar_plugin_sdk::billing::TokenUsage;
    use busbar_plugin_sdk::count::Count;
    use std::collections::BTreeMap;

    let Some(u) = usage.filter(|v| v.is_object()) else {
        return FastUsage::Fast(FastExactTokens::default());
    };
    let [prompt_val, completion_val, total_val, prompt_details_val] = u.pick([
        PROMPT_TOKENS,
        COMPLETION_TOKENS,
        keys::TOTAL_TOKENS,
        PROMPT_TOKENS_DETAILS,
    ]);
    let (cached_val, cache_write_val, cache_write_details_val) =
        match prompt_details_val.filter(|v| v.is_object()) {
            Some(d) => {
                let [c, w, wd] = d.pick([
                    keys::CACHED_TOKENS,
                    keys::CACHE_WRITE_TOKENS,
                    "cache_write_tokens_details",
                ]);
                (c, w, wd)
            }
            None => (None, None, None),
        };

    if cache_write_details_val.is_some() || cache_write_val.is_some_and(|v| !v.is_null()) {
        return FastUsage::Full(read_openai_usage_fallback(usage));
    }

    // Fast path: all present token counts are plain non-negative whole integers fitting in i64
    // micro-units (avoids Count::parse, i128 division, and BTreeMap/String allocations).
    if let (Ok(prompt), Ok(completion), Ok(cached), Ok(total)) = (
        parse_plain_whole_bytes(prompt_val.map(Raw::bytes)),
        parse_plain_whole_bytes(completion_val.map(Raw::bytes)),
        parse_plain_whole_bytes(cached_val.map(Raw::bytes)),
        parse_plain_whole_bytes(total_val.map(Raw::bytes)),
    ) {
        let ordinary = match (prompt, cached) {
            (Some(p), Some(cr)) => match p.checked_sub(cr) {
                Some(diff) => Some(diff),
                None => return FastUsage::Full(read_openai_usage_fallback(usage)),
            },
            (Some(p), None) => Some(p),
            (None, _) => None,
        };
        if let Some(reported_total) = total {
            let summed = ordinary
                .unwrap_or(0)
                .checked_add(completion.unwrap_or(0))
                .and_then(|s| s.checked_add(cached.unwrap_or(0)));
            if summed != Some(reported_total) {
                return FastUsage::Full(read_openai_usage_fallback(usage));
            }
        }
        return FastUsage::Fast(FastExactTokens {
            input: ordinary,
            output: completion,
            cache_read: cached,
        });
    }

    let parse_opt = |val: Option<Raw<'_>>| -> Result<Option<Count>, ()> {
        match val {
            None => Ok(None),
            Some(v) if v.is_null() => Ok(None),
            Some(v) => v
                .num()
                .and_then(|n| Count::parse(n.lexeme()).ok())
                .filter(|n| !n.is_negative() && n.fits_a_64_bit_column())
                .map(Some)
                .ok_or(()),
        }
    };

    let (Ok(prompt), Ok(completion), Ok(cached), Ok(total)) = (
        parse_opt(prompt_val),
        parse_opt(completion_val),
        parse_opt(cached_val),
        parse_opt(total_val),
    ) else {
        return FastUsage::Full(read_openai_usage_fallback(usage));
    };

    let ordinary = match (prompt, cached) {
        (Some(p), Some(cr)) => match p.checked_sub(cr) {
            Ok(diff) if diff >= Count::ZERO => Some(diff),
            _ => return FastUsage::Full(read_openai_usage_fallback(usage)),
        },
        (Some(p), None) => Some(p),
        (None, _) => None,
    };

    let whole = |c: Count| -> Option<u64> {
        (c.micros() % 1_000_000 == 0)
            .then(|| u64::try_from(c.micros() / 1_000_000).ok())
            .flatten()
    };

    // The exact counts are summed, as `reconcile_stated_total` sums them: fractional counts that add
    // up to the stated total (0.5 + 0.5 = 1) leave nothing unitemized. Any other total takes the
    // full table reconciler.
    if let Some(reported_total) = total {
        let summed = [ordinary, completion, cached]
            .into_iter()
            .flatten()
            .try_fold(Count::ZERO, Count::checked_add);
        if summed.ok() != Some(reported_total) {
            return FastUsage::Full(read_openai_usage_fallback(usage));
        }
    }

    let mut exact = BTreeMap::new();
    let mut out = TokenUsage::default();
    if let Some(inp) = ordinary {
        exact.insert("input".to_owned(), inp);
        out.input = whole(inp).unwrap_or(0);
    }
    if let Some(comp) = completion {
        exact.insert("output".to_owned(), comp);
        out.output = whole(comp).unwrap_or(0);
    }
    if let Some(cr) = cached {
        exact.insert("cache_read".to_owned(), cr);
        out.cache_read = whole(cr);
    }
    out.exact_counts = Some(exact);
    FastUsage::Full(out)
}

/// Zero-DOM single-pass OpenAI Chat usage projection straight to [`busbar_plugin_sdk::billing::TokenUsage`].
fn read_openai_usage_tokens_fast(
    usage: Option<crate::codec::wire::Raw<'_>>,
) -> busbar_plugin_sdk::billing::TokenUsage {
    read_openai_usage_inline(usage).into_token_usage()
}

fn read_openai_usage_fallback(
    usage: Option<crate::codec::wire::Raw<'_>>,
) -> busbar_plugin_sdk::billing::TokenUsage {
    // Cold error/fallback path (refusals, cache-write/TTL normalization, or stated-total
    // mismatches): parse the usage sub-object via `legacy::tree` so refused-count spellings
    // (e.g. `-1e2` -> `-1e+2`) match `serde_json::Value` / `origin/dev` byte-for-byte.
    let usage_tree = usage.map(crate::codec::json::legacy::tree);
    match read_openai_usage(usage_tree.as_ref(), None) {
        Ok(ir) => ir.to_token_usage(),
        Err(_) => busbar_plugin_sdk::billing::TokenUsage::default(),
    }
}

/// Independent `serde_json::Value`-backed DOM reference for differential parity tests.
/// Parses the response via `legacy::parse::<serde_json::Value>` and evaluates both response shape
/// and [`read_openai_usage`] strictly over `&serde_json::Value` without touching `wire::scan` or
/// `wire::Raw`.
#[cfg(test)]
pub(crate) fn inspect_response_usage_dom_ref(body: &[u8]) -> crate::codec::chat_handle::Inspection {
    use crate::codec::cells::UsageTapFault;
    use serde_json::Value;

    let Ok(doc) = crate::codec::json::legacy::parse::<Value>(body) else {
        return (false, Err(UsageTapFault::BadJson), false);
    };
    let Some(obj) = doc.as_object() else {
        return (false, Err(UsageTapFault::Decode), true);
    };
    let Some(choice) = obj
        .get(CHOICES)
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
    else {
        return (false, Err(UsageTapFault::Decode), true);
    };
    let Some(message) = choice.get(keys::MESSAGE).and_then(Value::as_object) else {
        return (false, Err(UsageTapFault::Decode), true);
    };
    if let Some(content_arr) = message.get(keys::CONTENT).and_then(Value::as_array) {
        for block_val in content_arr {
            if read_openai_part(block_val).is_err() {
                return (false, Err(UsageTapFault::Decode), true);
            }
        }
    }
    if let Some(tc_arr) = message.get(keys::TOOL_CALLS).and_then(Value::as_array) {
        for tc_val in tc_arr {
            let func = tc_val.get(keys::FUNCTION);
            let kind = tc_val.get(keys::TYPE).and_then(Value::as_str);
            if func.is_none() && !kind.is_some_and(|t| t != keys::FUNCTION) {
                return (false, Err(UsageTapFault::Decode), true);
            }
        }
    }
    let usage = match read_openai_usage(obj.get(keys::USAGE), obj.get(keys::SERVICE_TIER)) {
        Ok(ir) => ir.to_token_usage(),
        Err(_) => return (false, Err(UsageTapFault::Decode), true),
    };
    (false, Ok(Some(usage)), false)
}

/// Single-pass zero-DOM, zero-allocation usage extraction for a same-protocol non-streaming
/// OpenAI Chat 2xx response when no output gate needs the decoded IR.
pub(crate) fn inspect_response_usage_only_fast(
    body: &[u8],
    validated_span: Option<(usize, usize)>,
) -> crate::codec::chat_handle::FastInspection {
    use crate::codec::cells::UsageTapFault;
    use crate::codec::wire::Raw;

    match validated_span {
        Some((start, end)) => {
            let doc = Raw::new(&body[start..end]);
            if !doc.is_object() {
                return (false, Err(UsageTapFault::Decode), true);
            }
            let [choices_val, usage_val] = doc.pick([CHOICES, keys::USAGE]);
            if !reader::valid_response_shape(choices_val) {
                crate::codec::plane_debug!(
                    protocol = VENDOR_NAME,
                    "usage tap: read_response failed to decode a same-protocol 2xx body; \
                     billing 0 tokens for this request"
                );
                return (false, Err(UsageTapFault::Decode), true);
            }
            (false, Ok(Some(read_openai_usage_inline(usage_val))), false)
        }
        None => {
            let Some(scanned) = crate::codec::wire::scan::validate_openai_response(body) else {
                crate::codec::diagnostics::diag_debug!(
                    crate::codec::diagnostics::USAGE_TAP_BAD_JSON,
                    protocol = VENDOR_NAME,
                    error = %crate::codec::json::parse_err_log(body.len()),
                    "usage tap: failed to parse a same-protocol 2xx body as JSON"
                );
                return (false, Err(UsageTapFault::BadJson), false);
            };
            if !scanned.object || !scanned.choices_has_valid_message {
                crate::codec::plane_debug!(
                    protocol = VENDOR_NAME,
                    "usage tap: read_response failed to decode a same-protocol 2xx body; \
                     billing 0 tokens for this request"
                );
                return (false, Err(UsageTapFault::Decode), true);
            }
            if let Some((s, e)) = scanned.choice0_content_arr {
                if !reader::valid_content_array(Raw::new(&body[s..e])) {
                    crate::codec::plane_debug!(
                        protocol = VENDOR_NAME,
                        "usage tap: read_response failed to decode a same-protocol 2xx body; \
                         billing 0 tokens for this request"
                    );
                    return (false, Err(UsageTapFault::Decode), true);
                }
            }
            if let Some((s, e)) = scanned.choice0_tool_calls_arr {
                if !reader::valid_tool_calls_array(Raw::new(&body[s..e])) {
                    crate::codec::plane_debug!(
                        protocol = VENDOR_NAME,
                        "usage tap: read_response failed to decode a same-protocol 2xx body; \
                         billing 0 tokens for this request"
                    );
                    return (false, Err(UsageTapFault::Decode), true);
                }
            }
            (
                false,
                Ok(Some(read_openai_usage_fast_from_scan(body, &scanned))),
                false,
            )
        }
    }
}

/// Single-pass zero-DOM usage extraction for a same-protocol non-streaming OpenAI Chat 2xx
/// response when no output gate needs the decoded IR.
pub(crate) fn inspect_response_usage_only(
    body: &[u8],
    validated_span: Option<(usize, usize)>,
) -> crate::codec::chat_handle::Inspection {
    let (failed, tapped, refused) = inspect_response_usage_only_fast(body, validated_span);
    (
        failed,
        tapped.map(|opt| opt.map(crate::codec::chat_handle::FastUsage::into_token_usage)),
        refused,
    )
}

/// `{prompt,completion}_tokens_details.{text,image,audio}_tokens` to the IR's by-modality split
/// (presentation only, never billed).
fn read_by_modality<'a, J: crate::codec::wire::Json<'a>>(
    usage: J,
) -> Option<crate::codec::ir::IrUsageByModality> {
    let side = |details: &str| {
        let d = usage.member(details);
        let n = |k: &str| d.and_then(|d| d.member(k)).and_then(J::as_u64);
        crate::codec::ir::IrModalityCounts {
            text: n(TEXT_TOKENS),
            image: n(IMAGE_TOKENS),
            audio: n(AUDIO_TOKENS),
            video: None,
        }
    };
    let input = side(PROMPT_TOKENS_DETAILS);
    let output = side(COMPLETION_TOKENS_DETAILS);
    (input.text.is_some() || input.image.is_some() || output.text.is_some()).then(|| {
        crate::codec::ir::IrUsageByModality {
            input,
            output,
            ..Default::default()
        }
    })
}

/// The text slice of a `*_tokens_details` object.
const TEXT_TOKENS: &str = "text_tokens";
/// The image slice of `prompt_tokens_details`.
const IMAGE_TOKENS: &str = "image_tokens";

/// Fallback `model` stamped onto a cross-protocol response when the backend supplied none (e.g.
const DEFAULT_MODEL: &str = crate::codec::dialect::FALLBACK_MODEL;

/// Sentinel key tracking the `max_completion_tokens` spelling. The reader folds `max_tokens` and
/// `max_completion_tokens` into the one IR `max_tokens`, but o1/o3 reasoning models reject
/// `max_tokens`, so the source spelling is recorded in `extra` for the writer to re-emit on a
/// same-protocol passthrough.
pub(crate) const MAX_COMPLETION_TOKENS_SENTINEL: &str = "__busbar_max_completion_tokens";

/// Sentinel key parking per-message provider-specific fields no typed IR models (an assistant
/// turn's `audio` reference, legacy `function_call`, future keys), as an object keyed by IR-message
/// index.
const MESSAGE_EXTRAS_SENTINEL: &str = "__busbar_openai_message_extras";

/// Key inside one message's `MESSAGE_EXTRAS_SENTINEL` entry marking a legacy `role:"function"`
const LEGACY_FUNCTION_ROLE_KEY: &str = "__busbar_legacy_function_role";

use crate::codec::dialect::MESSAGE_NAMES_SENTINEL;

const OBJ_COMPLETION: &str = "chat.completion";
const OBJ_CHUNK: &str = "chat.completion.chunk";

const FINISH_STOP: &str = "stop";
const FINISH_LENGTH: &str = "length";
const FINISH_TOOL_CALLS: &str = keys::TOOL_CALLS;
const FINISH_CONTENT_FILTER: &str = "content_filter";
/// Legacy `finish_reason` for function-calling (pre-tool_calls era).
const FINISH_FUNCTION_CALL: &str = keys::FUNCTION_CALL;

const RESP_FORMAT_TEXT: &str = keys::TEXT;
const RESP_FORMAT_JSON_SCHEMA: &str = keys::JSON_SCHEMA;
const RESP_FORMAT_JSON_OBJECT: &str = "json_object";

const TOOL_TYPE_FUNCTION: &str = keys::FUNCTION;
/// Tool `type` for a custom (free-text / grammar input) tool.
const TOOL_TYPE_CUSTOM: &str = keys::CUSTOM;

/// Prefix of every native chat-completion id (`chatcmpl-<24 base62 chars>`).
const COMPLETION_ID_PREFIX: &str = "chatcmpl-";

const PATH_UPSTREAM: &str = "/v1/chat/completions";

/// The bad-key 401 message, the official phrasing so SDK `is_auth_error` helpers that key on the
/// message string still fire.
const AUTH_FAILURE_MSG: &str = "Incorrect API key provided.";

/// The dialect name, also the `vendor` tag on an [`crate::codec::ir::IrImageSource::Vendor`] this
/// protocol produces (an OpenAI `file.file_id`, which has no neutral form).
const VENDOR_NAME: &str = "openai";

const LANGUAGE: &str = "language";
const W_DURATION: &str = "duration";
const SEGMENTS: &str = "segments";
const AVG_LOGPROB: &str = "avg_logprob";
const NO_SPEECH_PROB: &str = "no_speech_prob";
const COMPRESSION_RATIO: &str = "compression_ratio";
const W_WORDS: &str = "words";
const WORD: &str = "word";
const SECONDS: &str = "seconds";
const SPEED: &str = "speed";
const ENCODING_FORMAT: &str = "encoding_format";
const LIST: &str = "list";
const PROMPT_TOKENS: &str = "prompt_tokens";
const W_N: &str = "n";
const SIZE: &str = "size";
const STYLE: &str = "style";
const BACKGROUND: &str = "background";
const OUTPUT_COMPRESSION: &str = "output_compression";
const B64_JSON: &str = "b64_json";
const REVISED_PROMPT: &str = "revised_prompt";
const CREATED: &str = "created";
const FLAGGED: &str = "flagged";
const CATEGORIES: &str = "categories";
const CATEGORY_SCORES: &str = "category_scores";
const CATEGORY_APPLIED_INPUT_TYPES: &str = "category_applied_input_types";
const FILE: &str = "file";
const PROMPT_TOKENS_DETAILS: &str = "prompt_tokens_details";
const COMPLETION_TOKENS: &str = "completion_tokens";
const COMPLETION_TOKENS_DETAILS: &str = "completion_tokens_details";
const AUDIO_TOKENS: &str = "audio_tokens";
const ACCEPTED_PREDICTION_TOKENS: &str = "accepted_prediction_tokens";
const REJECTED_PREDICTION_TOKENS: &str = "rejected_prediction_tokens";
const AUDIO: &str = "audio";
const CHOICES: &str = "choices";
const MAX_COMPLETION_TOKENS: &str = "max_completion_tokens";
const FUNCTIONS: &str = "functions";
const REASONING_EFFORT: &str = "reasoning_effort";
const REASONING_CONTENT: &str = "reasoning_content";
const SYSTEM_FINGERPRINT: &str = "system_fingerprint";

/// The first supplied Chat output cap in the dialect's legacy-first order.
pub(crate) fn output_cap_raw(
    max_tokens: Option<crate::codec::wire::Raw<'_>>,
    max_completion_tokens: Option<crate::codec::wire::Raw<'_>>,
) -> Option<(&'static str, u64)> {
    [
        (keys::MAX_TOKENS, max_tokens),
        (MAX_COMPLETION_TOKENS, max_completion_tokens),
    ]
    .into_iter()
    .find_map(|(key, value)| {
        let value = value.filter(|v| !v.is_null())?;
        Some((key, value))
    })
    .and_then(|(key, value)| value.as_u64().map(|limit| (key, limit)))
}

/// The `model` to emit: the upstream value, else [`DEFAULT_MODEL`], so the required `model` field
/// is never omitted.
fn model_or_default(model: Option<&str>) -> &str {
    model.unwrap_or(DEFAULT_MODEL)
}

/// OpenAI `finish_reason` to [`crate::codec::ir::IrStopReason`].
fn read_openai_stop_reason(token: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match token {
        FINISH_STOP => S::EndTurn,
        FINISH_LENGTH => S::MaxTokens,
        FINISH_TOOL_CALLS | FINISH_FUNCTION_CALL => S::ToolUse,
        FINISH_CONTENT_FILTER => S::Safety,
        _ => S::Other,
    }
}

/// [`crate::codec::ir::IrStopReason`] to `finish_reason` ({stop,length,tool_calls,content_filter});
/// a reason with no analog (`refusal`, `error`, `pause_turn`, `other`) degrades to `stop` rather
/// than leak an off-enum value a strict SDK rejects.
fn write_openai_stop_reason(reason: crate::codec::ir::IrStopReason) -> &'static str {
    use crate::codec::ir::IrStopReason as S;
    match reason {
        S::EndTurn | S::StopSequence => FINISH_STOP,
        S::MaxTokens => FINISH_LENGTH,
        S::ToolUse => FINISH_TOOL_CALLS,
        S::Safety => FINISH_CONTENT_FILTER,
        S::Refusal | S::Error | S::PauseTurn | S::Other => FINISH_STOP,
    }
}

/// Read a `response_format` object from checked wire bytes (`Raw`) without building a DOM tree.
fn read_openai_response_format_raw(
    v: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> Option<crate::codec::ir::IrResponseFormat> {
    use crate::codec::wire::Json;
    if !v.is_object() {
        return None;
    }
    let [ty_val, js_val] = v.pick([keys::TYPE, keys::JSON_SCHEMA]);
    match ty_val.and_then(Json::text).as_deref() {
        Some(RESP_FORMAT_TEXT) => Some(crate::codec::ir::IrResponseFormat::bare(false, None)),
        Some(RESP_FORMAT_JSON_SCHEMA) => Some(
            crate::codec::ir::IrResponseFormat::from_json_schema_raw(js_val, scratch),
        ),
        Some(RESP_FORMAT_JSON_OBJECT) => Some(crate::codec::ir::IrResponseFormat::bare(true, None)),
        Some(_) => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire(keys::RESPONSE_FORMAT),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping unrecognized OpenAI response_format type during translation"
            );
            None
        }
        None => None,
    }
}

/// Width of a native completion id's suffix: `chatcmpl-` plus exactly 24 base62 characters (33
/// in all).
const COMPLETION_ID_TOKEN_LEN: usize = 24;

/// The shared base62 alphabet (`crate::codec::dialect::BASE62_ALPHABET`), used by
/// [`synth_completion_id`].
const BASE62: &[u8; 62] = crate::codec::dialect::BASE62_ALPHABET;

/// Synthesize a native-shaped completion id (`chatcmpl-<24 base62 chars>`) for cross-protocol
/// responses where the backend supplied none.
fn synth_completion_id(host: &dyn crate::codec::cells::CodecHost) -> Result<String, IrError> {
    let mut token = [b'0'; COMPLETION_ID_TOKEN_LEN];
    if !crate::codec::dialect::fill_base62(host, &mut token, BASE62) {
        return Err(entropy_error());
    }
    let token = std::str::from_utf8(&token).map_err(|_| entropy_error())?;
    Ok(format!("{COMPLETION_ID_PREFIX}{token}"))
}

/// The `error.code` token OpenAI-compatible upstreams use for a rate limit. The specific token
/// rides on `code`; `type` carries the coarser `rate_limit_error` bucket.
const STREAM_ERR_CODE_RATE_LIMIT: &str = "rate_limit_exceeded";

/// Breaker class for an inline mid-stream `{"error":{...}}` chunk, from `error.code` / `error.type`.
fn stream_inline_error_class(error_type: Option<&str>, code: Option<&str>) -> StatusClass {
    let recognized = |signal: &str| {
        Some(match signal {
            crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH => StatusClass::ContextLength,
            STREAM_ERR_CODE_RATE_LIMIT | ERR_TYPE_RATE_LIMIT => StatusClass::RateLimit,
            ERR_TYPE_INSUFFICIENT_QUOTA => StatusClass::Billing,
            crate::codec::dialect::CODE_INVALID_API_KEY
            | ERR_TYPE_AUTHENTICATION
            | ERR_TYPE_PERMISSION => StatusClass::Auth,
            ERR_TYPE_OVERLOADED => StatusClass::Overloaded,
            ERR_TYPE_INVALID_REQUEST | ERR_TYPE_NOT_FOUND => StatusClass::ClientError,
            ERR_TYPE_SERVER_ERROR => StatusClass::ServerError,
            _ => return None,
        })
    };
    code.and_then(recognized)
        .or_else(|| error_type.and_then(recognized))
        .unwrap_or(StatusClass::ServerError)
}

/// OpenAI reader implementation.
#[derive(Clone)]
pub struct OpenAiReader;

/// Project an [`crate::codec::ir::IrBlock::Media`] into the Chat content part that can express it,
/// or `None` when there is no slot (the caller emits nothing).
fn media_part_from_ir(
    kind: crate::codec::ir::IrMediaKind,
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
) -> Option<serde_json::Value> {
    use crate::codec::ir::{IrImageSource as S, IrMediaKind as K};
    match (kind, source) {
        (K::Audio, S::Base64 { media_type, data }) => match openai_audio_input_format(media_type) {
            Some(format) => Some(serde_json::json!({
                (keys::TYPE): keys::INPUT_AUDIO,
                (keys::INPUT_AUDIO): { (keys::DATA): data, (keys::FORMAT): format }
            })),
            None => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::AUDIO,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_kind = AUDIO, mime = media_type.as_str(),],
                    "dropping audio attachment on OpenAI Chat egress: input_audio.format is a \
                         closed {{wav, mp3}} enum and this mime maps to neither; the block is NOT \
                         emitted (deliberately absent, not an invalid format the API would 400 on)"
                );
                None
            }
        },
        (K::Document, S::Base64 { media_type, data }) => {
            let mut file = serde_json::Map::new();
            file.insert(
                keys::FILE_DATA.to_string(),
                serde_json::json!(format!("data:{media_type};base64,{data}")),
            );
            if let Some(n) = name {
                file.insert(keys::FILENAME.to_string(), serde_json::json!(n));
            }
            Some(serde_json::json!({ (keys::TYPE): FILE, (FILE): serde_json::Value::Object(file) }))
        }

        (K::Document, source) if super::url_citation_wire::files_api_id(source).is_some() => {
            let id = super::url_citation_wire::files_api_id(source)?;
            let mut file = serde_json::Map::new();
            file.insert(keys::FILE_ID.to_string(), serde_json::json!(id));
            if let Some(n) = name {
                file.insert(keys::FILENAME.to_string(), serde_json::json!(n));
            }
            Some(serde_json::json!({ (keys::TYPE): FILE, (FILE): serde_json::Value::Object(file) }))
        }
        _ => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::block(kind.as_str()),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_kind = kind.as_str(),],
                "dropping attachment on OpenAI Chat egress: this dialect has content parts for \
                 inline audio (`input_audio`) and files (`file`) only — a video block, or an \
                 attachment carried as a bare URL or a foreign vendor handle, has no part to go in. \
                 The block is NOT emitted (it is deliberately absent, not replaced by empty text)"
            );
            None
        }
    }
}

/// Map an audio mime onto `input_audio.format`, or `None` when it has no form in the closed
/// `{wav, mp3}` enum.
fn openai_audio_input_format(media_type: &str) -> Option<&'static str> {
    let mut buf = [0u8; ASCII_LOWER_MAX];
    let essence = crate::codec::ir::media_type_essence(media_type);
    match ascii_lower(essence, &mut buf)? {
        keys::AUDIO_MPEG | "audio/mp3" | "audio/mpeg3" | "audio/x-mpeg-3" => Some(FORMAT_MP3),
        AUDIO_WAV | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" | "audio/x-pn-wav" => {
            Some(keys::WAV)
        }
        _ => None,
    }
}

/// The Chat content-part kinds this reader models.
const PART_KINDS: &[&str] = &[
    keys::TEXT,
    keys::IMAGE_URL,
    keys::INPUT_AUDIO,
    FILE,
    keys::REFUSAL,
];

/// The Chat request content-part grammar (`codec::drops`). A part of any other kind does not cross
/// a translate attempt, which names it.
const REQUEST_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["messages[]", "content[]"],
    tag: Some(keys::TYPE),
    modelled: PART_KINDS,
    companions: &[],
}];

/// The IR request members the reader carries by code from a path no map-file row names (how a drop
/// of one is named by the caller's wire path).
const REQUEST_CODE_NAMES: &[(&str, &str)] =
    &[(crate::codec::drops::name::TOP_LOGPROBS, keys::TOP_LOGPROBS)];

/// The Chat answer content-part grammar.
const RESPONSE_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["choices[]", "message", "content[]"],
    tag: Some(keys::TYPE),
    modelled: PART_KINDS,
    companions: &[],
}];

/// What the Chat reader parks in `extra` beside the members its map file does not model.
const PARKED: &[crate::codec::drops::Parked] = &[
    crate::codec::drops::Parked {
        key: MAX_COMPLETION_TOKENS_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: crate::codec::dialect::MESSAGE_NAMES_SENTINEL,
        holds: crate::codec::drops::Holds::Path(crate::codec::dialect::MESSAGE_NAMES_PATH),
    },
    crate::codec::drops::Parked {
        key: MESSAGE_EXTRAS_SENTINEL,
        holds: crate::codec::drops::Holds::Items("messages[]", &[LEGACY_FUNCTION_ROLE_KEY]),
    },
    crate::codec::drops::Parked {
        key: FUNCTIONS,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::FUNCTION_CALL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::STREAM_OPTIONS,
        holds: crate::codec::drops::Holds::Nothing,
    },
];

/// What this dialect's answers carry beyond its map file's rows. A chunk's identity, model, clock,
/// index, finish reason, logprobs, usage and served tier are read by the stream reader (the stream
/// rows name only the delta).
const RESPONSE_CODE: &[&str] = &[];
const STREAM_CODE: &[&str] = &[
    "id",
    "model",
    CREATED,
    "object",
    "choices[].index",
    "choices[].finish_reason",
    "choices[].logprobs",
    "usage",
    "service_tier",
];

/// Answer paths inside a subtree this dialect carries that its code does not, named by the drop
/// walk (paths a coarse map row covers).
const RESPONSE_DROPS: &[&str] = &["choices[].message.audio.expires_at"];
const STREAM_DROPS: &[&str] = &[
    "usage.completion_tokens_details.text_tokens",
    "usage.prompt_tokens_details.image_tokens",
    "usage.prompt_tokens_details.text_tokens",
];

/// Read one content part: `None` for a kind this reader does not model, which is dropped.
fn read_openai_part<'a, J: crate::codec::wire::Json<'a>>(
    block_val: J,
) -> Result<Option<crate::codec::ir::IrBlock>, IrError> {
    if !REQUEST_BLOCKS.iter().all(|g| g.models(block_val)) {
        return Ok(None);
    }
    read_openai_block(block_val).map(Some)
}

/// Read an OpenAI-format block of a kind [`REQUEST_BLOCKS`] models.
fn read_openai_block<'a, J: crate::codec::wire::Json<'a>>(
    block_val: J,
) -> Result<crate::codec::ir::IrBlock, IrError> {
    use crate::codec::wire::{Json, Kind};
    if block_val.kind() != Kind::Object {
        return Err(ir_parse_error());
    }

    let block_type = block_val.member(keys::TYPE).and_then(Json::text);

    match block_type.as_deref().unwrap_or("") {
        keys::TEXT => {
            let text = block_val
                .member(keys::TEXT)
                .and_then(Json::string)
                .unwrap_or_default();
            Ok(crate::codec::ir::IrBlock::Text {
                text,
                cache_control: None,
                citations: Vec::new(),
                refusal: false,
            })
        }
        keys::IMAGE_URL => {
            let image_obj = block_val
                .member(keys::IMAGE_URL)
                .ok_or_else(ir_parse_error)?;
            let url = image_obj.member(keys::URL).and_then(Json::text);

            let detail = image_obj.member(keys::DETAIL).and_then(Json::text);
            let parsed = detail
                .as_deref()
                .and_then(crate::codec::ir::IrImageDetail::parse);
            if let (Some(word), None) = (detail.as_deref(), parsed) {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::wire("messages[].content[].image_url.detail"),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [detail = word,],
                    "dropping an unknown image_url.detail word: the IR carries auto/low/high only"
                );
            }
            Ok(crate::codec::ir::IrBlock::Image {
                source: super::ir_encode::parse_image_url(url.as_deref().unwrap_or("")),
                cache_control: None,
                detail: parsed,
            })
        }

        keys::INPUT_AUDIO => {
            let audio_obj = block_val
                .member(keys::INPUT_AUDIO)
                .ok_or_else(ir_parse_error)?;
            let data = audio_obj
                .member(keys::DATA)
                .and_then(Json::string)
                .unwrap_or_default();
            let format = audio_obj.member(keys::FORMAT).and_then(Json::text);
            let format_str = format.as_deref().unwrap_or(keys::WAV);
            Ok(crate::codec::ir::IrBlock::Media {
                kind: crate::codec::ir::IrMediaKind::Audio,
                source: crate::codec::ir::IrImageSource::Base64 {
                    media_type: format!("audio/{format_str}"),
                    data,
                },
                name: None,
                cache_control: None,
                citations: None,
                context: None,
            })
        }

        FILE => {
            let file_obj = block_val.member(FILE).ok_or_else(ir_parse_error)?;
            let name = file_obj
                .member(keys::FILENAME)
                .and_then(Json::string)
                .filter(|s| !s.is_empty());
            let source = match file_obj
                .member(keys::FILE_DATA)
                .and_then(Json::text)
                .filter(|s| !s.is_empty())
            {
                Some(data) => openai_file_data(&data, name.as_deref()),
                None => {
                    let file_id = file_obj.member(keys::FILE_ID).and_then(Json::text);
                    let value = crate::codec::json::RawJson::written(|out| {
                        let mut obj = crate::codec::wire::Obj::open(out);
                        obj.str(keys::FILE_ID, file_id.as_deref().unwrap_or(""));
                        obj.close();
                    });
                    crate::codec::ir::IrImageSource::Vendor {
                        vendor: VENDOR_NAME,
                        value: value.into(),
                    }
                }
            };

            let kind = match &source {
                crate::codec::ir::IrImageSource::Base64 { media_type, .. } => {
                    crate::codec::ir::IrMediaKind::from_media_type(media_type)
                }
                _ => crate::codec::ir::IrMediaKind::Document,
            };
            Ok(crate::codec::ir::IrBlock::Media {
                kind,
                source,
                name,
                cache_control: None,
                citations: None,
                context: None,
            })
        }

        keys::REFUSAL => {
            let text = block_val
                .member(keys::REFUSAL)
                .and_then(Json::string)
                .unwrap_or_default();
            Ok(crate::codec::ir::IrBlock::Text {
                text,
                cache_control: None,
                citations: Vec::new(),
                refusal: true,
            })
        }

        _ => Err(ir_parse_error()),
    }
}

/// Read an OpenAI-format tool directly from checked wire bytes (`Raw`), capturing `parameters`
/// without building a DOM tree.
fn read_openai_tool_raw(
    tool_val: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<crate::codec::ir::IrTool, IrError> {
    use crate::codec::wire::Raw;
    if !tool_val.is_object() {
        return Err(ir_parse_error());
    }
    let [ty_val, func_val] = tool_val.pick([keys::TYPE, keys::FUNCTION]);
    if let Some(kind) = ty_val.and_then(Raw::str) {
        if !kind.is(TOOL_TYPE_FUNCTION) {
            let hosted = crate::codec::json::RawJson::capture(tool_val, scratch)
                .map(crate::codec::ir::IrJson::from)
                .ok_or_else(ir_parse_error)?;
            return Ok(crate::codec::ir::IrTool {
                name: String::new(),
                description: None,
                input_schema: crate::codec::json::RawJson::null(),
                cache_control: None,
                hosted: Some(hosted),
                strict: None,
            });
        }
    }
    let src = func_val.filter(|f| f.is_object()).unwrap_or(tool_val);
    Ok(read_openai_function_raw(src, scratch))
}

/// Read the function body (`name`, `description`, `parameters`/`input_schema`, `strict`) from
/// checked wire bytes (`Raw`).
fn read_openai_function_raw(
    src: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::ir::IrTool {
    use crate::codec::wire::{Raw, Str};
    let [name_val, desc_val, params_val, input_schema_val, strict_val] = if src.is_object() {
        src.pick([
            keys::NAME,
            keys::DESCRIPTION,
            keys::PARAMETERS,
            "input_schema",
            keys::STRICT,
        ])
    } else {
        [None; 5]
    };
    let name = name_val
        .and_then(Raw::str)
        .map_or_else(String::new, Str::decode);
    let description = desc_val.and_then(Raw::str).map(Str::decode);
    let input_schema = params_val
        .or(input_schema_val)
        .and_then(|s| crate::codec::json::RawJson::capture(s, scratch))
        .unwrap_or_else(crate::codec::json::RawJson::default_object_schema);
    crate::codec::ir::IrTool {
        name,
        description,
        input_schema,
        cache_control: None,
        hosted: None,
        strict: strict_val.and_then(Raw::as_bool),
    }
}

/// Read an OpenAI-format tool from JSON.
#[cfg(test)]
fn read_openai_tool(tool_val: &serde_json::Value) -> Result<crate::codec::ir::IrTool, IrError> {
    let obj = tool_val.as_object().ok_or_else(ir_parse_error)?;

    if let Some(kind) = obj.get(keys::TYPE).and_then(|t| t.as_str()) {
        if kind != TOOL_TYPE_FUNCTION {
            return Ok(crate::codec::ir::IrTool {
                name: String::new(),
                description: None,
                input_schema: crate::codec::json::RawJson::null(),
                cache_control: None,
                hosted: Some(tool_val.clone().into()),
                strict: None,
            });
        }
    }

    let src = obj
        .get(keys::FUNCTION)
        .and_then(|f| f.as_object())
        .unwrap_or(obj);

    let name = src
        .get(keys::NAME)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let description = src
        .get(keys::DESCRIPTION)
        .and_then(|v| v.as_str().map(String::from));
    let input_schema = src
        .get(keys::PARAMETERS)
        .or_else(|| src.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({ "type": "object", "properties": {} }));

    Ok(crate::codec::ir::IrTool {
        name,
        description,
        input_schema: input_schema.into(),
        cache_control: None,
        hosted: None,

        strict: src.get(keys::STRICT).and_then(|v| v.as_bool()),
    })
}

/// Read `tool_choice` (`"auto"` / `"none"` / `"required"`, or `{"type":"function","function":{"name":...}}`)
/// directly from checked wire bytes (`Raw`).
fn read_openai_tool_choice_raw(
    val: Option<crate::codec::wire::Raw<'_>>,
) -> Option<crate::codec::ir::IrToolChoice> {
    use crate::codec::wire::{Json as _, Raw, Str};
    let val = val?;
    if let Some(s) = val.text() {
        return match s.as_ref() {
            keys::AUTO => Some(crate::codec::ir::IrToolChoice::Auto),
            keys::NONE_WORD => Some(crate::codec::ir::IrToolChoice::None),
            keys::REQUIRED => Some(crate::codec::ir::IrToolChoice::Required),
            _ => None,
        };
    }
    if val.is_object() {
        let [ty_val, func_val] = val.pick([keys::TYPE, keys::FUNCTION]);
        if ty_val
            .and_then(Raw::str)
            .is_some_and(|t| t.is(TOOL_TYPE_FUNCTION))
        {
            return func_val
                .and_then(|f| f.member(keys::NAME))
                .and_then(Raw::str)
                .map(|name| crate::codec::ir::IrToolChoice::Tool {
                    name: Str::decode(name),
                });
        }
    }
    None
}

/// The stream-start identity replayed onto every `chat.completion.chunk` (see
/// `OpenAiStreamFraming`), captured from the opening chunk so the whole stream shares one identity:
/// each member's value as the writer spelled it.
#[derive(Clone)]
struct OpenAiChunkIdentity {
    id: Vec<u8>,
    created: Vec<u8>,
    model: Option<Vec<u8>>,
}

/// OpenAI-ingress per-stream framing, applying two client-facing quirks the shared
/// `StreamTranslate` must not name: (1) the real API repeats `id`/`created`/`model` on every
/// `chat.completion.chunk` while the writer emits them only on the opening chunk, so this latches
/// and replays them; (2) native `include_usage` puts usage on a separate trailing chunk after the
/// finish_reason chunk, while the 1:1 writer folds it onto the finish chunk, so this un-folds it.
/// Built per stream via [`OpenAiWriter::new_stream_framing`]; runs only on the cross-protocol path.
/// Both edits are written as bytes ([`StreamFraming::edit_frame_bytes`]).
#[derive(Default)]
struct OpenAiStreamFraming {
    /// The identity latched from the first chunk that carries an `id`, replayed onto later chunks.
    chunk_identity: Option<OpenAiChunkIdentity>,
    /// Raw IR block index to 0-based tool-call ordinal. The writer stamps the IR block index onto
    /// `tool_calls[].index`, but a source can open its first tool_use at a non-zero block (an
    /// Anthropic stream with text at block 0). OpenAI requires `tool_calls[].index` to enumerate
    /// from 0, and SDK accumulators key buffers on it, so a first call at index 1 would be dropped.
    /// Each distinct raw index gets the next ordinal on first sight, keeping parallel calls
    /// distinct. Populated lazily.
    tool_call_index: std::collections::BTreeMap<u64, u64>,
    /// Did the original client request carry `stream_options.include_usage == true`? Busbar always
    /// injects `include_usage` upstream to bill, but a native stream surfaces the trailing
    /// usage-only chunk only when the client opted in. When `false`, the edit strips the folded
    /// usage so the client never gets an unsolicited `{choices:[], usage}` chunk (a `choices[0]`
    /// IndexError). Defaults `false`; the engine sets it via `set_client_include_usage`.
    client_include_usage: bool,
}

impl StreamFraming for OpenAiStreamFraming {
    /// The chunk the writer makes for a text delta (`{object, choices: [{index, delta: {key: text},
    /// finish_reason: null}]}`) with the latched identity replayed onto it, as its `Map` would lay
    /// it out. Neither the tool-call remap nor the usage un-fold touches such a chunk.
    fn write_text_chunk(&mut self, key: &'static str, text: &str, out: &mut Vec<u8>) -> bool {
        use crate::codec::json::legacy::write_into;
        out.extend_from_slice(b"data: ");
        let identity = self.chunk_identity.as_ref();
        let choices = |out: &mut Vec<u8>, sorted: bool| {
            out.extend_from_slice(br#""choices":[{"#);
            let delta = |out: &mut Vec<u8>| {
                out.extend_from_slice(br#""delta":{"#);
                write_into(out, key);
                out.push(b':');
                write_into(out, text);
                out.push(b'}');
            };
            if sorted {
                delta(out);
                out.extend_from_slice(br#","finish_reason":null,"index":0}]"#);
            } else {
                out.extend_from_slice(br#""index":0,"#);
                delta(out);
                out.extend_from_slice(br#","finish_reason":null}]"#);
            }
        };
        let member = |out: &mut Vec<u8>, name: &str, value: &[u8]| {
            out.push(b',');
            write_into(out, name);
            out.push(b':');
            out.extend_from_slice(value);
        };
        out.push(b'{');
        if crate::codec::json::legacy::map_keys_sorted() {
            choices(out, true);
            if let Some(identity) = identity {
                member(out, CREATED, &identity.created);
                member(out, keys::ID, &identity.id);
                if let Some(model) = &identity.model {
                    member(out, keys::MODEL, model);
                }
            }
            out.extend_from_slice(br#","object":"chat.completion.chunk"}"#);
        } else {
            out.extend_from_slice(br#""object":"chat.completion.chunk","#);
            choices(out, false);
            if let Some(identity) = identity {
                member(out, keys::ID, &identity.id);
                member(out, CREATED, &identity.created);
                if let Some(model) = &identity.model {
                    member(out, keys::MODEL, model);
                }
            }
            out.push(b'}');
        }
        out.extend_from_slice(b"\n\n");
        true
    }

    /// The identity replay, the tool-call index remap and the include_usage un-fold, written onto
    /// `out` (and `trailing`) from the writer's chunk bytes.
    fn edit_frame_bytes(
        &mut self,
        _event_type: &str,
        data: &[u8],
        _elapsed_ms: Option<u64>,
        out: &mut Vec<u8>,
        trailing: &mut Vec<u8>,
    ) -> bool {
        use crate::codec::wire::{Canon, Clash, Obj, Raw};
        let Ok(chunk) = crate::codec::wire::document(data) else {
            return false;
        };
        let [object, id, created, model, choices, usage] = chunk.pick([
            keys::OBJECT,
            keys::ID,
            CREATED,
            keys::MODEL,
            CHOICES,
            keys::USAGE,
        ]);
        if !object
            .and_then(Raw::str)
            .is_some_and(|object| object.is(OBJ_CHUNK))
        {
            return false;
        }
        // Latch the identity from the first chunk that carries an `id`; replay it onto the later
        // chunks that lack a member of it.
        let replay = match &self.chunk_identity {
            None => {
                if let Some(id) = id {
                    self.chunk_identity = Some(OpenAiChunkIdentity {
                        id: id.bytes().to_vec(),
                        created: created.map_or(b"null".to_vec(), |c| c.bytes().to_vec()),
                        model: model.map(|m| m.bytes().to_vec()),
                    });
                }
                None
            }
            Some(identity) => Some(identity),
        };
        let remap = choices.is_some_and(|choices| {
            choices.elems().any(|choice| {
                choice
                    .at(&[keys::DELTA, keys::TOOL_CALLS])
                    .is_some_and(Raw::is_array)
            })
        });
        let split = self.client_include_usage && usage.is_some();
        let skip: &[&str] = match (remap, usage.is_some()) {
            (true, true) => &[CHOICES, keys::USAGE],
            (true, false) => &[CHOICES],
            (false, true) => &[keys::USAGE],
            (false, false) => &[],
        };
        let mut obj = Obj::open_over(out, Canon::from_canonical(data), skip, Clash::RestWins);
        if remap {
            if let (Some(choices), Some(wire)) = (choices, obj.key(CHOICES)) {
                Self::write_remapped_choices(&mut self.tool_call_index, choices, wire);
            }
        }
        if let Some(identity) = replay {
            obj.canon(CREATED, Canon::from_canonical(&identity.created));
            obj.canon(keys::ID, Canon::from_canonical(&identity.id));
            if let Some(model) = &identity.model {
                obj.canon(keys::MODEL, Canon::from_canonical(model));
            }
        }
        obj.close();
        if split {
            if let Some(usage) = usage {
                // The trailer carries the chunk's identity (as replayed) and the folded usage.
                let identity = replay;
                let mut tail = Obj::open(trailing);
                if let Some(empty) = tail.arr(CHOICES) {
                    empty.close();
                }
                if let Some(value) = created
                    .map(Raw::bytes)
                    .or(identity.map(|i| i.created.as_slice()))
                {
                    tail.canon(CREATED, Canon::from_canonical(value));
                }
                if let Some(value) = id.map(Raw::bytes).or(identity.map(|i| i.id.as_slice())) {
                    tail.canon(keys::ID, Canon::from_canonical(value));
                }
                if let Some(value) = model
                    .map(Raw::bytes)
                    .or(identity.and_then(|i| i.model.as_deref()))
                {
                    tail.canon(keys::MODEL, Canon::from_canonical(value));
                }
                tail.str(keys::OBJECT, OBJ_CHUNK);
                tail.canon(keys::USAGE, Canon::from_canonical(usage.bytes()));
                tail.close();
            }
        }
        true
    }

    #[cfg(test)]
    fn on_egress_chunk(&mut self, chunk: &mut serde_json::Value) -> Option<serde_json::Value> {
        self.apply_chunk_identity(chunk);
        self.remap_tool_call_index(chunk);
        if self.client_include_usage {
            split_openai_trailing_usage(chunk)
        } else {
            strip_folded_usage(chunk);
            None
        }
    }

    fn folds_terminal_usage(&self) -> bool {
        false
    }

    fn set_client_include_usage(&mut self, include: bool) {
        self.client_include_usage = include;
    }

    /// Same-protocol edit. OpenAI to OpenAI re-emits upstream frames byte-for-byte and never calls
    /// `edit_frame_bytes`, so the opted-out strip above cannot fire.
    fn same_proto_edit(&self, payload: &[u8]) -> SameProtoEdit {
        if self.client_include_usage || !may_contain_usage_key(payload) {
            return SameProtoEdit::Keep;
        }

        let (mut usage, mut choices): (Option<&[u8]>, Option<&[u8]>) = (None, None);
        let read = busbar_plugin_sdk::spans::scan(payload, 0, |m| {
            let value = &payload[m.value_start..m.value_end];
            if m.is(keys::USAGE) {
                usage = Some(value);
            } else if m.is(CHOICES) {
                choices = Some(value);
            }
        });
        let (Some(_), Some(usage), Some(choices)) = (read, usage, choices) else {
            return SameProtoEdit::Keep;
        };
        if !choices.starts_with(b"[") {
            return SameProtoEdit::Keep;
        }
        match crate::codec::json_splice::first_element(choices) {
            Some(_) => SameProtoEdit::StripUsage,
            None if usage.starts_with(b"{") => SameProtoEdit::Drop,
            None => SameProtoEdit::Keep,
        }
    }

    /// A caller that asked for its usage reads every frame as sent; one that did not has the usage
    /// busbar asked for on its behalf stripped, frame by frame.
    fn same_proto_edits(&self) -> bool {
        !self.client_include_usage
    }
}

impl OpenAiStreamFraming {
    /// `choices` written onto `out` with every `delta.tool_calls[].index` remapped from the writer's
    /// raw IR block index to a 0-based ordinal: the first distinct raw index becomes 0, the next 1,
    /// and a repeat (argument fragments) replays its ordinal.
    fn write_remapped_choices(
        ordinals: &mut std::collections::BTreeMap<u64, u64>,
        choices: crate::codec::wire::Raw<'_>,
        out: &mut Vec<u8>,
    ) {
        use crate::codec::wire::{Arr, Canon, Clash, Obj};
        let mut list = Arr::open(out);
        for choice in choices.elems() {
            let item = list.item();
            let calls = choice
                .at(&[keys::DELTA, keys::TOOL_CALLS])
                .filter(|calls| calls.is_array());
            let (Some(calls), Some(delta)) = (calls, choice.member(keys::DELTA)) else {
                item.extend_from_slice(choice.bytes());
                continue;
            };
            let mut wire_choice = Obj::open_over(
                item,
                Canon::from_canonical(choice.bytes()),
                &[keys::DELTA],
                Clash::RestWins,
            );
            if let Some(wire) = wire_choice.key(keys::DELTA) {
                let mut wire_delta = Obj::open_over(
                    wire,
                    Canon::from_canonical(delta.bytes()),
                    &[keys::TOOL_CALLS],
                    Clash::RestWins,
                );
                if let Some(wire) = wire_delta.key(keys::TOOL_CALLS) {
                    let mut wire_calls = Arr::open(wire);
                    for call in calls.elems() {
                        let item = wire_calls.item();
                        let raw = call
                            .member(keys::INDEX)
                            .and_then(crate::codec::wire::Raw::as_u64);
                        match raw {
                            Some(raw)
                                if ordinals.len() < MAX_OPEN_TOOLS
                                    || ordinals.contains_key(&raw) =>
                            {
                                let next = u64::try_from(ordinals.len()).unwrap_or(u64::MAX);
                                let ordinal = *ordinals.entry(raw).or_insert(next);
                                let mut wire_call = Obj::open_over(
                                    item,
                                    Canon::from_canonical(call.bytes()),
                                    &[keys::INDEX],
                                    Clash::RestWins,
                                );
                                wire_call.u64(keys::INDEX, ordinal);
                                wire_call.close();
                            }
                            _ => item.extend_from_slice(call.bytes()),
                        }
                    }
                    wire_calls.close();
                }
                wire_delta.close();
            }
            wire_choice.close();
        }
        list.close();
    }
}

/// Safe-fail single-pass pre-filter for [`OpenAiStreamFraming::same_proto_edit`]: returns `false`
/// when `payload` cannot contain a `"usage"` member (literal or `\u`-escaped).
fn may_contain_usage_key(payload: &[u8]) -> bool {
    let mut i = 0;
    let len = payload.len();
    while i < len {
        match payload[i] {
            b'\\' if payload.get(i + 1) == Some(&b'u') => return true,
            b'"' if payload[i..].starts_with(b"\"usage\"") => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// The tree forms of the framing edits: the reference the byte edit is tested against.
#[cfg(test)]
impl OpenAiStreamFraming {
    /// Remap every `choices[].delta.tool_calls[].index` from the writer's raw IR block index to a
    /// 0-based ordinal: the first distinct raw index becomes 0, the next 1, and a repeat (argument
    /// fragments) replays its ordinal.
    fn remap_tool_call_index(&mut self, chunk: &mut serde_json::Value) {
        let Some(obj) = chunk.as_object_mut() else {
            return;
        };
        if obj.get(keys::OBJECT).and_then(|v| v.as_str()) != Some(OBJ_CHUNK) {
            return;
        }
        let Some(choices) = obj.get_mut(CHOICES).and_then(|c| c.as_array_mut()) else {
            return;
        };
        for choice in choices {
            let Some(tool_calls) = choice
                .get_mut(keys::DELTA)
                .and_then(|d| d.get_mut(keys::TOOL_CALLS))
                .and_then(|tc| tc.as_array_mut())
            else {
                continue;
            };
            for tc in tool_calls {
                let Some(raw) = tc.get(keys::INDEX).and_then(|i| i.as_u64()) else {
                    continue;
                };

                if self.tool_call_index.len() >= MAX_OPEN_TOOLS
                    && !self.tool_call_index.contains_key(&raw)
                {
                    continue;
                }
                let next = self.tool_call_index.len() as u64;
                let ordinal = *self.tool_call_index.entry(raw).or_insert(next);
                if let Some(tc_obj) = tc.as_object_mut() {
                    tc_obj.insert(keys::INDEX.to_string(), serde_json::json!(ordinal));
                }
            }
        }
    }

    /// Latch `id`/`created`/`model` from the first chunk that carries an `id`, and inject them
    /// into every later chunk (the writer omits them there).
    fn apply_chunk_identity(&mut self, chunk: &mut serde_json::Value) {
        use crate::codec::json::legacy::{parse, to_vec};
        let Some(obj) = chunk.as_object_mut() else {
            return;
        };
        if obj.get(keys::OBJECT).and_then(|v| v.as_str()) != Some(OBJ_CHUNK) {
            return;
        }
        let bytes =
            |v: Option<&serde_json::Value>| to_vec(v.unwrap_or(&serde_json::Value::Null)).unwrap();
        match &self.chunk_identity {
            None => {
                if obj.contains_key(keys::ID) {
                    self.chunk_identity = Some(OpenAiChunkIdentity {
                        id: bytes(obj.get(keys::ID)),
                        created: bytes(obj.get(CREATED)),
                        model: obj.get(keys::MODEL).map(|m| bytes(Some(m))),
                    });
                }
            }
            Some(identity) => {
                obj.entry(keys::ID.to_string())
                    .or_insert_with(|| parse(&identity.id).unwrap());
                obj.entry(CREATED.to_string())
                    .or_insert_with(|| parse(&identity.created).unwrap());
                if let Some(model) = &identity.model {
                    obj.entry(keys::MODEL.to_string())
                        .or_insert_with(|| parse(model).unwrap());
                }
            }
        }
    }
}

/// Split a folded-usage chunk into (chunk without usage, trailing usage-only chunk). Returns
/// `Some(trailing)` when `chunk` is a `chat.completion.chunk` carrying a folded top-level `usage`
/// object: the usage is removed from `chunk` in place and re-homed onto a trailing chunk shaped like
/// a native include_usage trailer (same `id`/`created`/`model`/`object`, empty `choices`, the
/// `usage`).
#[cfg(test)]
fn split_openai_trailing_usage(chunk: &mut serde_json::Value) -> Option<serde_json::Value> {
    let obj = chunk.as_object_mut()?;
    if obj.get(keys::OBJECT).and_then(|v| v.as_str()) != Some(OBJ_CHUNK) {
        return None;
    }

    if !obj.contains_key(keys::USAGE) {
        return None;
    }
    let usage = obj.remove(keys::USAGE)?;

    let mut trailing = serde_json::Map::new();
    if let Some(id) = obj.get(keys::ID) {
        trailing.insert(keys::ID.to_string(), id.clone());
    }
    trailing.insert(
        keys::OBJECT.to_string(),
        serde_json::Value::String(OBJ_CHUNK.to_string()),
    );
    if let Some(created) = obj.get(CREATED) {
        trailing.insert(CREATED.to_string(), created.clone());
    }
    if let Some(model) = obj.get(keys::MODEL) {
        trailing.insert(keys::MODEL.to_string(), model.clone());
    }
    trailing.insert(CHOICES.to_string(), serde_json::Value::Array(Vec::new()));
    trailing.insert(keys::USAGE.to_string(), usage);
    Some(serde_json::Value::Object(trailing))
}

/// Remove a folded top-level `usage` object from a `chat.completion.chunk` in place, emitting no
/// trailing chunk.
#[cfg(test)]
fn strip_folded_usage(chunk: &mut serde_json::Value) {
    let Some(obj) = chunk.as_object_mut() else {
        return;
    };
    if obj.get(keys::OBJECT).and_then(|v| v.as_str()) != Some(OBJ_CHUNK) {
        return;
    }
    obj.remove(keys::USAGE);
}

/// OpenAI writer implementation.
#[derive(Clone)]
pub struct OpenAiWriter {
    stream: StreamCell<OpenAiStream>,
}

/// An OpenAI chat stream's per-stream state (see [`OpenAiWriter`]).
#[derive(Clone)]
struct OpenAiStream {
    /// This stream's chunk `id`, minted once and replayed on every later opening chunk. The
    /// Anthropic reader emits `MessageStart` 1:1 with the upstream frame, so an openai-egress stream
    /// can see two; a native stream repeats one id on every chunk and the SDKs latch the first, so
    /// the first wins.
    ///
    /// `Mutex` (not `Cell`) keeps the writer `Sync` as `ProtocolWriter` requires; contention is nil,
    /// and a poisoned lock degrades to minting fresh rather than panicking.
    chunk_id: Option<String>,
    /// IR indices of this stream's text blocks that opened as a refusal (`BlockStart{refusal:
    /// true}`). Their deltas are written as `delta.refusal`, not `delta.content`; the wire has no
    /// block frame to carry the flag, so the writer remembers it.
    refusal_blocks: std::collections::BTreeSet<usize>,
}

/// Test-only value-namespace constructor for [`OpenAiWriter`]: a `const` and a struct may
/// share a name, so test sites keep writing the bare `OpenAiWriter` literal. Production
/// builds each writer with [`OpenAiWriter::new`].
#[cfg(test)]
#[allow(non_upper_case_globals)]
#[allow(clippy::declare_interior_mutable_const)]
pub const OpenAiWriter: OpenAiWriter = OpenAiWriter::new();

impl OpenAiWriter {
    /// A fresh writer with its own empty per-stream state; production builds one per resolution.
    pub const fn new() -> Self {
        OpenAiWriter {
            stream: StreamCell::new(OpenAiStream {
                chunk_id: None,
                refusal_blocks: std::collections::BTreeSet::new(),
            }),
        }
    }
}

impl Default for OpenAiWriter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
include!("tests/mod_openai_writer_helper.rs");

impl OpenAiWriter {
    /// The stream's chunk `id`, first wins: the id already captured, else `mint()` captured and
    /// returned, so a duplicate opening chunk re-states what the client latched.
    fn carried_chunk_id(
        &self,
        mint: impl FnOnce() -> Result<String, IrError>,
    ) -> Result<String, IrError> {
        let mut stream = self.stream.lock();
        if let Some(id) = &stream.chunk_id {
            return Ok(id.clone());
        }
        let id = mint()?;
        stream.chunk_id = Some(id.clone());
        Ok(id)
    }

    /// Remember that the text block at `index` is a refusal (IR-02).
    fn mark_refusal_block(&self, index: usize) {
        self.stream.lock().refusal_blocks.insert(index);
    }

    /// Is the text block at `index` a refusal? A poisoned lock reads as "no" (ordinary content).
    fn is_refusal_block(&self, index: usize) -> bool {
        self.stream.lock().refusal_blocks.contains(&index)
    }
}

#[cfg(test)]
#[path = "tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/text_chunk_tests.rs"]
mod text_chunk_tests;

#[cfg(test)]
#[path = "tests/audio_format_regression_tests.rs"]
mod audio_format_regression_tests;

#[cfg(test)]
#[path = "tests/field_carry_tests.rs"]
mod field_carry_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_tests.rs"]
mod ir_mapping_tests;

#[cfg(test)]
#[path = "tests/ir_slot_wiring_tests.rs"]
mod ir_slot_wiring_tests;

#[cfg(test)]
#[path = "tests/ir_round3_tests.rs"]
mod ir_round3_tests;

#[cfg(test)]
#[path = "tests/df_map_audit_tests.rs"]
mod df_map_audit_tests;

/// A Chat completion's `moderation.{input,output}` results -> the IR's safety verdicts: one verdict per category a result flags (`categories.<name> = true`), `blocked` = false (a
/// moderation result reports, it does not block).
fn read_moderation<'a, J: crate::codec::wire::Json<'a>>(
    moderation: Option<J>,
) -> Vec<crate::codec::ir::IrSafetyVerdict> {
    use crate::codec::wire::Kind;
    let mut out = Vec::new();
    for side in [MODERATION_INPUT, MODERATION_OUTPUT] {
        if let Some(results) = moderation
            .and_then(|m| m.member(side))
            .and_then(|s| s.member(MODERATION_RESULTS))
            .filter(|r| r.kind() == Kind::Array)
        {
            for r in results.elems() {
                out.extend(crate::codec::ir::IrSafetyVerdict::flagged_categories(
                    r.member(CATEGORIES),
                ));
            }
        }
    }
    out
}

const MODERATION_INPUT: &str = "input";
const MODERATION_OUTPUT: &str = "output";
const MODERATION_RESULTS: &str = "results";

/// A Chat `message.audio` -> the IR's audio output: its base64 `data` and its
/// `transcript`.
fn read_message_audio<'a, J: crate::codec::wire::Json<'a>>(
    audio: Option<J>,
) -> Option<crate::codec::ir::IrAudioOutput> {
    use crate::codec::wire::Kind;
    let audio = audio.filter(|a| a.kind() == Kind::Object)?;
    let out = crate::codec::ir::IrAudioOutput {
        data: audio.member(keys::DATA).and_then(|v| v.string()),
        format: None,
        transcript: audio.member(TRANSCRIPT).and_then(|v| v.string()),
    };
    (out.data.is_some() || out.transcript.is_some()).then_some(out)
}

/// The spoken text of a Chat `message.audio`.
const TRANSCRIPT: &str = "transcript";

#[cfg(test)]
#[path = "tests/audit_tool_controls_tests.rs"]
mod audit_tool_controls_tests;
