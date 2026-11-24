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
use serde_json::Value;

pub(crate) const OPTIONS: &str = "prompt_cache_options";
pub(crate) const BREAKPOINT: &str = "prompt_cache_breakpoint";
pub(crate) const RETENTION: &str = "prompt_cache_retention";

pub(crate) const UNSUPPORTED_LIFETIMES: &str =
    "the member declares responses_cache_ttl but does not speak the responses dialect";
pub(crate) const MISSING_PARTITIONS: &str =
    "selected Responses model requires both 30m/12h cache write counts; input usage is unresolved";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheSurface {
    Messages,
    InputItems,
}

const COMPARISON: &str = "comparison_response_id";

/// OpenAI's prompt cache controls (Chat and Responses), checked once before dispatch.
///
/// Same protocol: the spec-valid controls go upstream exactly as the caller sent them. One
/// control changes the tariff, a 12h lifetime: only a lane that declares the TTL partition
/// (`responses_cache_ttl`) must report both partitions in its replies, so anywhere
/// else a 12h write could only settle at the aggregate write rate, a tier the upstream did not
/// report. That is refused. 30m is the default lifetime, so asking for it bills as asking for
/// nothing.
///
/// Across dialects (protocols.md: a construct crosses or is dropped with a warn naming it) the
/// translate seam drops the controls and records each drop. The two opt-outs cannot be dropped,
/// because the far end would then bill what the request declined: `prewarm: true` (generated
/// output) and `mode: "explicit"` (an implicit cache write). Those are refused.
/// Every refusal is fixed text, borrowed through the native answer and its audit reason.
pub fn validate_request_bytes(
    ingress: &str,
    egress: &str,
    caps: LaneCaps,
    body: Option<&Value>,
    bytes: &[u8],
) -> Result<(), &'static str> {
    let Some(surface) = crate::codec::registry::cache_surface(ingress) else {
        return Ok(());
    };
    let input_items = surface == CacheSurface::InputItems;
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
                .map_err(|_| "cache controls require a valid JSON request")?;
            &parsed
        }
    };
    // The breakpoints, walked in place each time they are read (no list is gathered). Responses:
    // each input item's own, then its `content` blocks', then its `output` blocks'. Chat: each
    // message's `content` parts'.
    let list = if input_items { "input" } else { "messages" };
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
                    .filter(|_| input_items)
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
            return Err("prompt_cache_options.prewarm cannot cross protocol dialects: the far end would generate and bill output the request opted out of");
        }
        if option("mode").and_then(Value::as_str) == Some("explicit") {
            return Err("prompt_cache_options.mode explicit cannot cross protocol dialects: the far end would write and bill an implicit cache the request opted out of");
        }
        return Ok(());
    }
    // A maximum retention policy; the spec makes it independent of the minimum lifetime `ttl`.
    if let Some(retention) = retention {
        if !matches!(retention.as_str(), Some("in_memory" | "24h")) {
            return Err("prompt_cache_retention must be in_memory or 24h");
        }
    }
    let mut twelve_hours = false;
    if let Some(options) = options {
        let object = options
            .as_object()
            .ok_or("prompt_cache_options must be an object")?;
        for (key, value) in object {
            match key.as_str() {
                "ttl" if input_items => twelve_hours |= ttl(value)?,
                "ttl" if value.as_str() == Some("30m") => {}
                "ttl" => return Err("chat prompt_cache_options.ttl must be 30m"),
                "mode" if matches!(value.as_str(), Some("implicit" | "explicit")) => {}
                "mode" => return Err("prompt_cache_options.mode must be implicit or explicit"),
                "prewarm" if input_items && value.is_boolean() => {}
                "prewarm" if input_items => {
                    return Err("prompt_cache_options.prewarm must be a boolean")
                }
                COMPARISON if input_items && (value.is_string() || value.is_null()) => {}
                COMPARISON if input_items => {
                    return Err("prompt_cache_options.comparison_response_id must be a string")
                }
                _ => return Err("unsupported prompt_cache_options field"),
            }
        }
    }
    for point in points() {
        let object = point
            .as_object()
            .ok_or("prompt_cache_breakpoint must be an object")?;
        if object.get("mode").and_then(Value::as_str) != Some("explicit") {
            return Err("prompt_cache_breakpoint.mode must be explicit");
        }
        for (key, value) in object {
            match key.as_str() {
                "mode" => {}
                "ttl" => twelve_hours |= ttl(value)?,
                _ => return Err("unsupported prompt_cache_breakpoint field"),
            }
        }
    }
    if twelve_hours && !caps.responses_cache_ttl {
        return Err(
            "a 12h prompt cache lifetime requires responses_cache_ttl on the selected Responses model",
        );
    }
    Ok(())
}

/// A lifetime: `Ok(true)` for 12h, the tier that needs a declared partition.
fn ttl(value: &Value) -> Result<bool, &'static str> {
    match value.as_str() {
        Some("30m") => Ok(false),
        Some("12h") => Ok(true),
        _ => Err("prompt cache ttl must be 30m or 12h"),
    }
}
