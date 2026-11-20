// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OpenAI prompt cache controls (Chat and Responses) and the lane-pinned usage partitions.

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

use crate::codec::egress_prep::LaneCaps;
use crate::codec::ir::open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS};
use serde_json::Value;

const OPTIONS: &str = "prompt_cache_options";
const BREAKPOINT: &str = "prompt_cache_breakpoint";
const RETENTION: &str = "prompt_cache_retention";

const COMPARISON: &str = "comparison_response_id";

/// OpenAI's prompt cache controls (Chat and Responses), checked once before dispatch.
///
/// Same protocol: the spec-valid controls go upstream exactly as the caller sent them. One
/// control changes the tariff, a 12h lifetime: only a lane that declares the TTL partition
/// (`responses_cache_ttl`) has its replies held to report it ([`enforce_usage`]), so anywhere
/// else a 12h write could only settle at the aggregate write rate, a tier the upstream did not
/// report. That is refused. 30m is the default lifetime, so asking for it bills as asking for
/// nothing.
///
/// Across dialects (protocols.md: a construct crosses or is dropped with a warn naming it) the
/// translate seam drops the controls and records each drop. The two opt-outs cannot be dropped,
/// because the far end would then bill what the request declined: `prewarm: true` (generated
/// output) and `mode: "explicit"` (an implicit cache write). Those are refused.
pub fn validate_request_bytes(
    ingress: &str,
    egress: &str,
    caps: LaneCaps,
    body: Option<&Value>,
    bytes: &[u8],
) -> Result<(), String> {
    let responses = match ingress {
        "responses" => true,
        "openai" => false,
        _ => return Ok(()),
    };
    let parsed;
    let body = match body {
        Some(value) => value,
        None => {
            // Escaped JSON keys must take the parsed path too; spelling is not authority.
            if !bytes.contains(&b'\\')
                && ![OPTIONS, BREAKPOINT, RETENTION].iter().any(|name| {
                    bytes
                        .windows(name.len())
                        .any(|window| window == name.as_bytes())
                })
            {
                return Ok(());
            }
            parsed = serde_json::from_slice::<Value>(bytes)
                .map_err(|_| "cache controls require a valid JSON request".to_string())?;
            &parsed
        }
    };
    // The breakpoints, walked in place each time they are read (no list is gathered). Responses:
    // each input item's own, then its `content` blocks', then its `output` blocks'. Chat: each
    // message's `content` parts'.
    let list = if responses { "input" } else { "messages" };
    let points = || {
        body.get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(move |item| {
                let blocks = ["content", "output"].into_iter().flat_map(move |key| {
                    item.get(key)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|block| block.get(BREAKPOINT))
                });
                item.get(BREAKPOINT)
                    .filter(|_| responses)
                    .into_iter()
                    .chain(blocks)
            })
    };
    let no_points = points().next().is_none();
    let options = body.get(OPTIONS);
    let retention = body.get(RETENTION);
    if options.is_none() && no_points && retention.is_none() {
        return Ok(());
    }
    if ingress != egress {
        let option = |key: &str| options.and_then(|object| object.get(key));
        if option("prewarm").and_then(Value::as_bool) == Some(true) {
            return Err("prompt_cache_options.prewarm cannot cross protocol dialects: the far end would generate and bill output the request opted out of".into());
        }
        if option("mode").and_then(Value::as_str) == Some("explicit") {
            return Err("prompt_cache_options.mode explicit cannot cross protocol dialects: the far end would write and bill an implicit cache the request opted out of".into());
        }
        return Ok(());
    }
    // A maximum retention policy; the spec makes it independent of the minimum lifetime `ttl`.
    if let Some(retention) = retention {
        if !matches!(retention.as_str(), Some("in_memory" | "24h")) {
            return Err("prompt_cache_retention must be in_memory or 24h".into());
        }
    }
    let mut twelve_hours = false;
    if let Some(options) = options {
        let object = options
            .as_object()
            .ok_or("prompt_cache_options must be an object")?;
        for (key, value) in object {
            match key.as_str() {
                "ttl" if responses => twelve_hours |= ttl(value)?,
                "ttl" if value.as_str() == Some("30m") => {}
                "ttl" => return Err("chat prompt_cache_options.ttl must be 30m".into()),
                "mode" if matches!(value.as_str(), Some("implicit" | "explicit")) => {}
                "mode" => {
                    return Err("prompt_cache_options.mode must be implicit or explicit".into())
                }
                "prewarm" if responses && value.is_boolean() => {}
                "prewarm" if responses => {
                    return Err("prompt_cache_options.prewarm must be a boolean".into())
                }
                COMPARISON if responses && (value.is_string() || value.is_null()) => {}
                COMPARISON if responses => {
                    return Err(
                        "prompt_cache_options.comparison_response_id must be a string".into(),
                    )
                }
                _ => return Err("unsupported prompt_cache_options field".into()),
            }
        }
    }
    for point in points() {
        let object = point
            .as_object()
            .ok_or("prompt_cache_breakpoint must be an object")?;
        if object.get("mode").and_then(Value::as_str) != Some("explicit") {
            return Err("prompt_cache_breakpoint.mode must be explicit".into());
        }
        for (key, value) in object {
            match key.as_str() {
                "mode" => {}
                "ttl" => twelve_hours |= ttl(value)?,
                _ => return Err("unsupported prompt_cache_breakpoint field".into()),
            }
        }
    }
    if twelve_hours && !caps.responses_cache_ttl {
        return Err(
            "a 12h prompt cache lifetime requires responses_cache_ttl on the selected Responses model"
                .into(),
        );
    }
    Ok(())
}

/// A lifetime: `Ok(true)` for 12h, the tier that needs a declared partition.
fn ttl(value: &Value) -> Result<bool, String> {
    match value.as_str() {
        Some("30m") => Ok(false),
        Some("12h") => Ok(true),
        _ => Err("prompt cache ttl must be 30m or 12h".into()),
    }
}

/// Enforce the selected model's accounting contract on every live reply path, including cuts.
/// The response's model name and the caller's requested lifetime cannot relax this requirement.
pub fn enforce_usage(ctx: &super::reply::ReplyCtx<'_>, piece: &mut super::reply::Piece<'_>) {
    if !ctx.lane.caps.responses_cache_ttl
        || ctx.arrived.operation != crate::sdk::operation::OpVerb::CHAT
    {
        return;
    }
    let units = &mut piece.units;
    let complete = units.exact_counts.as_ref().is_some_and(|counts| {
        counts.contains_key(CACHE_WRITE_30M_CLASS) && counts.contains_key(CACHE_WRITE_12H_CLASS)
    });
    if complete {
        return;
    }
    let reported_usage = units
        .exact_counts
        .as_ref()
        .is_some_and(|counts| !counts.is_empty());
    // No inferred ordinary-input tariff on this model. Output remains independently measurable.
    units.tokens_in = 0;
    units.cache_read = 0;
    units.cache_write = 0;
    units.open.remove("unitemized_tokens");
    if let Some(exact) = units.exact_counts.as_mut().map(std::sync::Arc::make_mut) {
        for class in [
            "input",
            "cache_read",
            "cache_write",
            "unitemized_tokens",
            CACHE_WRITE_30M_CLASS,
            CACHE_WRITE_12H_CLASS,
        ] {
            exact.remove(class);
        }
    }
    if reported_usage || (piece.done && piece.verdict == super::reply::Verdict::Ok) {
        let refusal = "selected Responses model requires both 30m/12h cache write counts; input usage is unresolved";
        if !units
            .refused_counts
            .iter()
            .any(|message| message == refusal)
        {
            units.refused_counts.push(refusal.into());
        }
    }
}

#[cfg(test)]
#[path = "../tests/cache_capability.rs"]
mod tests;
