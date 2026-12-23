// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Prompt cache admission and lane-pinned usage accounting.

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

use crate::codec::ir::open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS};
pub use crate::codec::ir::prompt_cache::validate_request_bytes;

/// Enforce the selected model's accounting contract on every live reply path, including cuts.
/// The response's model name and the caller's requested lifetime cannot relax this requirement.
pub fn enforce_usage(ctx: &super::reply::ReplyCtx<'_>, piece: &mut super::reply::Piece<'_>) {
    if !ctx.lane.caps.requires_cache_partitions()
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
    let reported_usage = units.fast_exact.is_some_and(|fast| !fast.is_empty())
        || units
            .exact_counts
            .as_ref()
            .is_some_and(|counts| !counts.is_empty());
    // No inferred ordinary-input tariff on this model. Output remains independently measurable.
    units.tokens_in = 0;
    units.cache_read = 0;
    units.cache_write = 0;
    units.open.remove("unitemized_tokens");
    if let Some(fast) = units.fast_exact.as_mut() {
        fast.input = None;
        fast.cache_read = None;
    }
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
        let refusal = crate::codec::ir::prompt_cache::MISSING_PARTITIONS;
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
