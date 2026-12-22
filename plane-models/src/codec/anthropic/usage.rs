// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Anthropic `usage` objects: the usage table and the buffered / `message_delta` usage writers.

use super::{IrError, Value};
use crate::codec::keys;
use crate::codec::usage_count::{read_usage, CountRead, CountSlot, UsageCount};
use crate::codec::wire::Obj;

/// Anthropic's usage counts, as data. The four totals come first, then the 5m/1h cache-creation
/// tier split (slices of `cache_creation_input_tokens`, never additions to it), the separately
/// metered `server_tool_use.web_search_requests`, and the thinking slice of `output_tokens`
/// (already inside the total, so a lenient read).
pub(super) const USAGE: &[UsageCount] = &[
    (CountSlot::Input, CountRead::Zero(&[keys::INPUT_TOKENS])),
    (CountSlot::Output, CountRead::Zero(&[keys::OUTPUT_TOKENS])),
    (
        CountSlot::CacheWrite,
        CountRead::Opt(&[super::CACHE_CREATION_INPUT_TOKENS]),
    ),
    (
        CountSlot::CacheRead,
        CountRead::Opt(&[super::CACHE_READ_INPUT_TOKENS]),
    ),
    (
        CountSlot::CacheWrite5m,
        CountRead::Opt(&[super::CACHE_CREATION, super::EPHEMERAL_5M_INPUT_TOKENS]),
    ),
    (
        CountSlot::CacheWrite1h,
        CountRead::Opt(&[super::CACHE_CREATION, super::EPHEMERAL_1H_INPUT_TOKENS]),
    ),
    (
        CountSlot::WebSearchRequests,
        CountRead::Opt(&[super::SERVER_TOOL_USE, super::WEB_SEARCH_REQUESTS]),
    ),
    (
        CountSlot::WebFetchRequests,
        CountRead::Opt(&[super::SERVER_TOOL_USE, super::WEB_FETCH_REQUESTS]),
    ),
    (
        CountSlot::CodeExecutionRequests,
        CountRead::Opt(&[super::SERVER_TOOL_USE, "code_execution_requests"]),
    ),
    (
        CountSlot::Reasoning,
        CountRead::Lenient(&[keys::OUTPUT_TOKENS_DETAILS, super::THINKING_TOKENS]),
    ),
];

/// This dialect's label on a refused usage count.
pub(super) const COUNT_LABEL: &str = super::VENDOR_NAME;

/// A wire `usage` object (`None` when the frame carries none) to the IR usage: the [`USAGE`] table
/// plus `usage.service_tier` (`standard`/`priority`/`batch`), a word rather than a count.
pub(super) fn read_anthropic_usage(
    usage_val: Option<&Value>,
) -> Result<crate::codec::ir::IrUsage, IrError> {
    let mut usage = read_usage(COUNT_LABEL, usage_val, USAGE)?;
    // This provider field is an integer counter. Keep independently valid tokens when
    // the execution count is malformed; absent/null remains unknown, not zero.
    if usage_val
        .and_then(|u| u.get(super::SERVER_TOOL_USE))
        .and_then(|s| s.get("code_execution_requests"))
        .is_some_and(|v| !v.is_null() && v.as_u64().is_none())
    {
        usage.detail.code_execution_requests = None;
        if let Some(exact) = &mut usage.detail.exact_counts {
            exact.remove(crate::codec::ir::open_class::CODE_EXECUTION_REQUESTS_CLASS);
        }
        usage
            .detail
            .refused_counts
            .push("Anthropic code_execution_requests is not a nonnegative integer".into());
    }
    usage.detail.service_tier = usage_val
        .and_then(|u| u.get(keys::SERVICE_TIER))
        .and_then(|v| v.as_str())
        .map(String::from);
    Ok(usage)
}

/// Write the `cache_creation` tier object `{ephemeral_1h_input_tokens, ephemeral_5m_input_tokens}`
/// or `null` onto `obj` at `cache_creation`.
fn put_cache_creation_member(obj: &mut Obj<'_, '_>, usage: &crate::codec::ir::IrUsage) {
    let d = &usage.detail;
    let any_tier =
        d.cache_creation_5m_input_tokens.is_some() || d.cache_creation_1h_input_tokens.is_some();
    if !any_tier && usage.cache_creation_input_tokens.unwrap_or(0) > 0 {
        obj.null(super::CACHE_CREATION);
        return;
    }
    if let Some(mut cc) = obj.obj(super::CACHE_CREATION) {
        cc.u64(
            super::EPHEMERAL_1H_INPUT_TOKENS,
            d.cache_creation_1h_input_tokens.unwrap_or(0),
        );
        cc.u64(
            super::EPHEMERAL_5M_INPUT_TOKENS,
            d.cache_creation_5m_input_tokens.unwrap_or(0),
        );
        cc.close();
    }
}

/// Write `usage.output_tokens_details`: `{thinking_tokens: N}` when known, else `null`.
fn put_output_tokens_details_member(obj: &mut Obj<'_, '_>, usage: &crate::codec::ir::IrUsage) {
    match usage.detail.reasoning_tokens {
        Some(t) => {
            if let Some(mut det) = obj.obj(keys::OUTPUT_TOKENS_DETAILS) {
                det.u64(super::THINKING_TOKENS, t);
                det.close();
            }
        }
        None => obj.null(keys::OUTPUT_TOKENS_DETAILS),
    }
}

/// Write `usage.server_tool_use`: `{code_execution_requests?, web_fetch_requests,
/// web_search_requests}` when a server-tool count is known, else `null`.
fn put_server_tool_use_member(obj: &mut Obj<'_, '_>, usage: &crate::codec::ir::IrUsage) {
    let detail = &usage.detail;
    let has_code_exec = detail.code_execution_requests.is_some()
        || detail
            .exact_counts
            .as_ref()
            .is_some_and(|e| e.contains_key("code_execution_requests"));
    if detail.web_search_requests.is_none()
        && detail.web_fetch_requests.is_none()
        && !has_code_exec
        && !detail
            .exact_counts
            .as_ref()
            .is_some_and(|e| e.contains_key("search_units") || e.contains_key("web_fetch_requests"))
    {
        obj.null(super::SERVER_TOOL_USE);
        return;
    }
    if let Some(mut stu) = obj.obj(super::SERVER_TOOL_USE) {
        if has_code_exec {
            stu.num(
                "code_execution_requests",
                usage.wire_count_out(
                    "code_execution_requests",
                    detail.code_execution_requests.unwrap_or(0),
                ),
            );
        }
        stu.num(
            super::WEB_FETCH_REQUESTS,
            usage.wire_count_out("web_fetch_requests", detail.web_fetch_requests.unwrap_or(0)),
        );
        stu.num(
            super::WEB_SEARCH_REQUESTS,
            usage.wire_count_out("search_units", detail.web_search_requests.unwrap_or(0)),
        );
        stu.close();
    }
}

/// The IR served tier to a `usage.service_tier` word, or `None` when Anthropic has none. The IR
/// slot can carry OpenAI-family words (`flex` / `scale`); the SDK types the member as
/// `standard | priority | batch`, so an unknown word is dropped with a warn and the member takes
/// its absent form (`null` on a buffered `Usage`, omitted from a `message_delta`).
pub(super) fn anthropic_served_tier(tier: Option<&str>) -> Option<&'static str> {
    let word = tier?;
    let mapped = match word {
        super::STANDARD | "default" => Some(super::STANDARD),
        super::PRIORITY => Some(super::PRIORITY),
        super::BATCH => Some(super::BATCH),
        _ => None,
    };
    if mapped.is_none() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::SERVICE_TIER,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [service_tier = word,],
            "dropping usage.service_tier on Anthropic response egress: Anthropic names only \
             standard / priority / batch"
        );
    }
    mapped
}

/// Write the full wire `usage` object of a `Message` (buffered response and `message_start`)
/// directly onto `out` in sorted key order.
pub(super) fn put_usage_object(usage: Option<&crate::codec::ir::IrUsage>, out: &mut Vec<u8>) {
    let zero = crate::codec::ir::IrUsage::default();
    let usage = usage.unwrap_or(&zero);
    let mut obj = Obj::open(out);
    put_cache_creation_member(&mut obj, usage);
    obj.num(
        super::CACHE_CREATION_INPUT_TOKENS,
        usage.wire_count_out(
            "cache_write",
            usage.cache_creation_input_tokens.unwrap_or(0),
        ),
    );
    obj.num(
        super::CACHE_READ_INPUT_TOKENS,
        usage.wire_count_out("cache_read", usage.cache_read_input_tokens.unwrap_or(0)),
    );
    obj.null("inference_geo");
    obj.num(
        keys::INPUT_TOKENS,
        usage.wire_count_out("input", usage.input_tokens),
    );
    obj.num(
        keys::OUTPUT_TOKENS,
        usage.wire_count_out("output", usage.output_tokens),
    );
    put_output_tokens_details_member(&mut obj, usage);
    put_server_tool_use_member(&mut obj, usage);
    match anthropic_served_tier(usage.detail.service_tier.as_deref()) {
        Some(tier) => obj.str(keys::SERVICE_TIER, tier),
        None => obj.null(keys::SERVICE_TIER),
    }
    obj.close();
}

/// Write the wire `usage` object of a `message_delta` (`MessageDeltaUsage`) directly onto `out` in
/// sorted key order.
pub(super) fn put_message_delta_usage(usage: &crate::codec::ir::IrUsage, out: &mut Vec<u8>) {
    let d = &usage.detail;
    let mut obj = Obj::open(out);
    if d.cache_creation_5m_input_tokens.is_some() || d.cache_creation_1h_input_tokens.is_some() {
        put_cache_creation_member(&mut obj, usage);
    }
    obj.num(
        super::CACHE_CREATION_INPUT_TOKENS,
        usage.wire_count_out(
            "cache_write",
            usage.cache_creation_input_tokens.unwrap_or(0),
        ),
    );
    obj.num(
        super::CACHE_READ_INPUT_TOKENS,
        usage.wire_count_out("cache_read", usage.cache_read_input_tokens.unwrap_or(0)),
    );
    obj.num(
        keys::INPUT_TOKENS,
        usage.wire_count_out("input", usage.input_tokens),
    );
    obj.num(
        keys::OUTPUT_TOKENS,
        usage.wire_count_out("output", usage.output_tokens),
    );
    put_output_tokens_details_member(&mut obj, usage);
    put_server_tool_use_member(&mut obj, usage);
    if let Some(tier) = anthropic_served_tier(d.service_tier.as_deref()) {
        obj.str(keys::SERVICE_TIER, tier);
    }
    obj.close();
}

#[cfg(test)]
pub(super) fn write_server_tool_use(usage: &crate::codec::ir::IrUsage) -> Value {
    let mut out = Vec::new();
    let mut obj = Obj::open(&mut out);
    put_server_tool_use_member(&mut obj, usage);
    obj.close();
    crate::codec::json::parse::<Value>(&out)
        .ok()
        .and_then(|v| v.get(super::SERVER_TOOL_USE).cloned())
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) fn write_usage_object(usage: Option<&crate::codec::ir::IrUsage>) -> Value {
    let mut out = Vec::new();
    put_usage_object(usage, &mut out);
    crate::codec::json::parse::<Value>(&out).unwrap_or_default()
}

#[cfg(test)]
pub(super) fn write_message_delta_usage(usage: &crate::codec::ir::IrUsage) -> Value {
    let mut out = Vec::new();
    put_message_delta_usage(usage, &mut out);
    crate::codec::json::parse::<Value>(&out).unwrap_or_default()
}
