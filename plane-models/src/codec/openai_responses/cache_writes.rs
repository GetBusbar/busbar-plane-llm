// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OpenAI cache write attribution, shared by Responses and Chat. A reported split is an economic
//! partition, not a hint.
//!
//! OpenAI's prompt-caching guide makes the cached reads and the cache writes disjoint slices of the
//! prompt total (ordinary input = total - cached - written), so one rule serves both dialects; only
//! the member names differ.

use crate::codec::ir::{
    open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS},
    IrUsage,
};
use crate::codec::usage_count::exact_count_opt;
use busbar_contract::Count;
use serde_json::Value;

/// Where one OpenAI dialect spells its cache slices, and how its refusals name it.
pub(crate) struct CacheWriteSlices {
    /// The details object holding `cached_tokens`, `cache_write_tokens` and the TTL partition.
    pub details: &'static str,
    /// The prompt total the slices are cut from.
    pub total: &'static str,
    /// Refusal text for a partition that is missing, invalid or inconsistent.
    pub partition_refusal: &'static str,
    /// Refusal text for reads plus writes above the prompt total.
    pub over_total_refusal: &'static str,
}

/// Responses: `input_tokens_details` slices of `input_tokens`.
pub(crate) const RESPONSES: CacheWriteSlices = CacheWriteSlices {
    details: super::INPUT_TOKENS_DETAILS,
    total: "input_tokens",
    partition_refusal: "Responses cache write partition is missing, invalid, or inconsistent",
    over_total_refusal: "Responses cached + cache-write tokens exceed the prompt total",
};

pub(crate) fn normalize(slices: &CacheWriteSlices, wire: Option<&Value>, usage: &mut IrUsage) {
    let details = wire.and_then(|v| v.get(slices.details));
    // Legacy models retain their aggregate write semantics. A present partition, including a
    // malformed/null partition, must never silently fall back to that legacy tariff.
    let Some(split) = details.and_then(|d| d.get("cache_write_tokens_details")) else {
        // No partition: reads plus writes must still fit inside the stated total, or the saturated
        // input would ledger more than the provider stated. Absent reads count as 0 here (OpenAI
        // omits a zero detail); with no total there is no derived input to cross-check.
        let over = usage.detail.exact_counts.as_ref().is_some_and(|exact| {
            let (Some(writes), Ok(Some(total))) = (
                exact.get("cache_write").copied(),
                exact_count_opt(wire, slices.total),
            ) else {
                return false;
            };
            let reads = exact.get("cache_read").copied().unwrap_or(Count::ZERO);
            match total
                .checked_sub(reads)
                .and_then(|rest| rest.checked_sub(writes))
            {
                Ok(ordinary) => ordinary < Count::ZERO,
                Err(_) => true,
            }
        });
        if over {
            refuse_input_side(usage, slices.over_total_refusal);
        }
        return;
    };
    let exact = usage
        .detail
        .exact_counts
        .as_mut()
        .expect("common usage reader supplies exact counts");
    let partition = (|| {
        if !split.is_object() {
            return None;
        }
        let a = *exact.get(CACHE_WRITE_30M_CLASS)?;
        let b = *exact.get(CACHE_WRITE_12H_CLASS)?;
        let writes = *exact.get("cache_write")?;
        let input = exact_count_opt(wire, slices.total).ok()??;
        // Missing reads are not authoritative evidence for a disjoint partition.
        let reads = *exact.get("cache_read")?;
        let sum = a.checked_add(b).ok()?;
        if sum != writes || !sum.fits_a_64_bit_column() {
            return None;
        }
        let ordinary = input.checked_sub(reads).ok()?.checked_sub(writes).ok()?;
        if ordinary < Count::ZERO || !ordinary.fits_a_64_bit_column() {
            return None;
        }
        Some(ordinary)
    })();
    match partition {
        Some(ordinary) => {
            exact.insert("input".into(), ordinary);
            exact.remove("cache_write");
        }
        None => refuse_input_side(usage, slices.partition_refusal),
    }
}

/// Keep output independent; no cache/input amount is authoritative when the slices contradict the
/// total or each other. Refused usage stays unresolved through the normal driver path.
fn refuse_input_side(usage: &mut IrUsage, reason: &'static str) {
    if let Some(exact) = usage.detail.exact_counts.as_mut() {
        for class in [
            "input",
            "cache_read",
            "cache_write",
            CACHE_WRITE_30M_CLASS,
            CACHE_WRITE_12H_CLASS,
        ] {
            exact.remove(class);
        }
    }
    usage.input_tokens = 0;
    usage.cache_read_input_tokens = None;
    usage.cache_creation_input_tokens = None;
    usage.detail.cache_creation_30m_input_tokens = None;
    usage.detail.cache_creation_12h_input_tokens = None;
    usage.detail.refused_counts.push(reason.into());
}
