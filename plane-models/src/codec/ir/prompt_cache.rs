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
use crate::codec::wire::{Raw, Scratch, Str};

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
    body: Option<Raw<'_>>,
    bytes: &[u8],
) -> Result<(), &'static str> {
    let Some(surface) = crate::codec::registry::cache_surface(ingress) else {
        return Ok(());
    };
    // A body that spells no control's name plainly and escapes nothing carries none. Escaped JSON
    // keys are read too; spelling is not authority.
    let spelled = body.map_or(bytes, Raw::bytes);
    if !spelled.contains(&b'\\')
        && ![OPTIONS, BREAKPOINT, RETENTION].iter().any(|name| {
            spelled
                .windows(name.len())
                .any(|window| window == name.as_bytes())
        })
    {
        return Ok(());
    }
    let body = match body {
        Some(body) => body,
        None => crate::codec::proto_codec::serde_document(bytes)
            .ok_or("cache controls require a valid JSON request")?,
    };
    let input_items = surface == CacheSurface::InputItems;
    // The breakpoints, walked in place each time they are read (no list is gathered). Responses:
    // each input item's own, then its `content` blocks', then its `output` blocks'. Chat: each
    // message's `content` parts'.
    let items = body.member(if input_items { "input" } else { "messages" });
    let points = || {
        items
            .into_iter()
            .flat_map(Raw::elems)
            .flat_map(move |item| {
                let blocks = ["content", "output"].into_iter().flat_map(move |key| {
                    item.member(key)
                        .into_iter()
                        .flat_map(Raw::elems)
                        .filter_map(|block| block.member(BREAKPOINT))
                });
                item.member(BREAKPOINT)
                    .filter(|_| input_items)
                    .into_iter()
                    .chain(blocks)
            })
    };
    let no_points = points().next().is_none();
    let [options, retention] = body.pick([OPTIONS, RETENTION]);
    if options.is_none() && no_points && retention.is_none() {
        return Ok(());
    }
    if ingress != egress {
        let option = |key: &str| options.and_then(|object| object.member(key));
        if option("prewarm").and_then(Raw::as_bool) == Some(true) {
            return Err("prompt_cache_options.prewarm cannot cross protocol dialects: the far end would generate and bill output the request opted out of");
        }
        if text_is(option("mode"), &["explicit"]) {
            return Err("prompt_cache_options.mode explicit cannot cross protocol dialects: the far end would write and bill an implicit cache the request opted out of");
        }
        return Ok(());
    }
    // A maximum retention policy; the spec makes it independent of the minimum lifetime `ttl`, and
    // nullable: null is the member left out.
    if let Some(retention) = retention.filter(|value| !value.is_null()) {
        if !text_is(Some(retention), &["in_memory", "24h"]) {
            return Err("prompt_cache_retention must be in_memory or 24h");
        }
    }
    // Members are met as a tree held them, the last of a repeated name, in name order, so the first
    // refusal is the one the tree walk met first.
    let mut scratch = Scratch::default();
    let mut twelve_hours = false;
    if let Some(options) = options {
        if !options.is_object() {
            return Err("prompt_cache_options must be an object");
        }
        each(options, &mut scratch, &mut twelve_hours, |key, value| {
            option_member(key, value, input_items)
        })?;
    }
    for point in points() {
        if !point.is_object() {
            return Err("prompt_cache_breakpoint must be an object");
        }
        if !text_is(point.member("mode"), &["explicit"]) {
            return Err("prompt_cache_breakpoint.mode must be explicit");
        }
        each(point, &mut scratch, &mut twelve_hours, |key, value| {
            if key.is("mode") {
                Ok(false)
            } else if key.is("ttl") {
                ttl(value)
            } else {
                Err("unsupported prompt_cache_breakpoint field")
            }
        })?;
    }
    if twelve_hours && !caps.responses_cache_ttl {
        return Err(
            "a 12h prompt cache lifetime requires responses_cache_ttl on the selected Responses model",
        );
    }
    Ok(())
}

/// Whether `value` is a string spelling one of `wanted`.
fn text_is(value: Option<Raw<'_>>, wanted: &[&str]) -> bool {
    value
        .and_then(Raw::str)
        .is_some_and(|text| wanted.iter().any(|want| text.is(want)))
}

/// `rule` over each member of the object `object` (the last of a repeated name, in name order):
/// `Ok(true)` asks for the 12h tier; the first refusal ends the walk.
fn each(
    object: Raw<'_>,
    scratch: &mut Scratch,
    twelve_hours: &mut bool,
    mut rule: impl FnMut(Str<'_>, Raw<'_>) -> Result<bool, &'static str>,
) -> Result<(), &'static str> {
    let mut refused = None;
    object.each_member(scratch, |key, value, _| match rule(key, value) {
        Ok(twelve) => {
            *twelve_hours |= twelve;
            true
        }
        Err(message) => {
            refused = Some(message);
            false
        }
    });
    refused.map_or(Ok(()), Err)
}

/// One `prompt_cache_options` member: `Ok(true)` asks for the 12h tier.
fn option_member(key: Str<'_>, value: Raw<'_>, input_items: bool) -> Result<bool, &'static str> {
    if key.is("ttl") {
        if input_items {
            return ttl(value);
        }
        if text_is(Some(value), &["30m"]) {
            return Ok(false);
        }
        return Err("chat prompt_cache_options.ttl must be 30m");
    }
    if key.is("mode") {
        if text_is(Some(value), &["implicit", "explicit"]) {
            return Ok(false);
        }
        return Err("prompt_cache_options.mode must be implicit or explicit");
    }
    if key.is("prewarm") && input_items {
        if value.as_bool().is_some() {
            return Ok(false);
        }
        return Err("prompt_cache_options.prewarm must be a boolean");
    }
    if key.is(COMPARISON) && input_items {
        if value.is_string() || value.is_null() {
            return Ok(false);
        }
        return Err("prompt_cache_options.comparison_response_id must be a string");
    }
    Err("unsupported prompt_cache_options field")
}

/// A lifetime: `Ok(true)` for 12h, the tier that needs a declared partition.
fn ttl(value: Raw<'_>) -> Result<bool, &'static str> {
    if text_is(Some(value), &["30m"]) {
        Ok(false)
    } else if text_is(Some(value), &["12h"]) {
        Ok(true)
    } else {
        Err("prompt cache ttl must be 30m or 12h")
    }
}
