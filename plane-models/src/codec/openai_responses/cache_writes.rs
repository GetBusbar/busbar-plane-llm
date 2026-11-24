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
    IrUsage, OpenAiCacheEvidence, OpenAiCacheRead, OpenAiCacheWrites, OpenAiPromptRefusalScope,
    OpenAiPromptReport,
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

const TTL_PROOF_REFUSAL: &str =
    "OpenAI cache write partition requires an inclusive prompt and explicit cached tokens";
const OVER_TOTAL_REFUSAL: &str = "OpenAI cached + cache-write tokens exceed the prompt total";
const PARTITION_REFUSAL: &str = "OpenAI cache write partition is missing, invalid, or inconsistent";

pub(crate) fn normalize(slices: &CacheWriteSlices, wire: Option<&Value>, usage: &mut IrUsage) {
    use OpenAiPromptRefusalScope as Scope;

    let total = exact_count_opt(wire, slices.total);
    usage.detail.openai_prompt = match &total {
        Ok(Some(count)) => OpenAiPromptReport::Inclusive(Some(*count)),
        Err(_) => OpenAiPromptReport::Inclusive(None),
        Ok(None) if wire.is_some_and(Value::is_object) => OpenAiPromptReport::Sparse,
        Ok(None) => return,
    };
    let details = wire.and_then(|v| v.get(slices.details));
    let split = details.and_then(|d| d.get("cache_write_tokens_details"));
    let reads = exact_count_opt(details, "cached_tokens");
    let writes = exact_count_opt(details, "cache_write_tokens");
    let ttl_30m = exact_count_opt(split, "ttl_30m_tokens");
    let ttl_12h = exact_count_opt(split, "ttl_12h_tokens");
    for (scope, error) in [
        (Scope::Inclusive, total.as_ref().err()),
        (Scope::Read, reads.as_ref().err()),
        (Scope::Write, writes.as_ref().err()),
        (Scope::Write, ttl_30m.as_ref().err()),
        (Scope::Write, ttl_12h.as_ref().err()),
    ] {
        if let Some(error) = error {
            let reason = error.to_string();
            if usage.detail.refused_counts.contains(&reason) {
                add_prompt_refusal(usage, scope, &reason);
            }
        }
    }
    let read = match reads {
        Ok(Some(count)) => OpenAiCacheRead::Known(count),
        Ok(None) => OpenAiCacheRead::Omitted,
        Err(_) => OpenAiCacheRead::Refused,
    };
    let writes = if let Some(split) = split {
        match (writes, ttl_30m, ttl_12h) {
            (Ok(Some(aggregate)), Ok(Some(ttl_30m)), Ok(Some(ttl_12h)))
                if split.is_object() && ttl_30m.checked_add(ttl_12h).ok() == Some(aggregate) =>
            {
                OpenAiCacheWrites::Ttl {
                    aggregate,
                    ttl_30m,
                    ttl_12h,
                }
            }
            _ => OpenAiCacheWrites::RefusedPartition,
        }
    } else {
        match writes {
            Ok(Some(count)) => OpenAiCacheWrites::Aggregate(count),
            Ok(None) => OpenAiCacheWrites::Omitted,
            Err(_) => OpenAiCacheWrites::RefusedAggregate,
        }
    };
    usage.detail.openai_cache_evidence = OpenAiCacheEvidence { read, writes };
    project_prompt(usage, slices.over_total_refusal, slices.partition_refusal);
}

/// Bounded diagnostics from raw readers and the current projection use the existing refusal
/// carrier. Their scope determines what a later report can supersede.
fn add_prompt_refusal(usage: &mut IrUsage, scope: OpenAiPromptRefusalScope, reason: &str) {
    let detail = &mut usage.detail;
    if detail
        .openai_prompt_refusals
        .iter()
        .any(|(_, prior)| prior == reason)
    {
        return;
    }
    if !detail.refused_counts.iter().any(|prior| prior == reason) {
        if detail.refused_counts.len() >= 64 {
            return;
        }
        detail.refused_counts.push(reason.into());
    }
    detail.openai_prompt_refusals.push((scope, reason.into()));
}

fn clear_prompt_refusals(usage: &mut IrUsage, remove: impl Fn(OpenAiPromptRefusalScope) -> bool) {
    let detail = &mut usage.detail;
    detail.refused_counts.retain(|reason| {
        !detail
            .openai_prompt_refusals
            .iter()
            .any(|(scope, prior)| remove(*scope) && prior == reason)
    });
    detail
        .openai_prompt_refusals
        .retain(|(scope, _)| !remove(*scope));
}

/// Update raw evidence before deriving a fresh payable projection. An inclusive prompt replaces
/// the whole group. Sparse reports replace only their explicit constituents.
pub(crate) fn merge_prompt(acc: &mut IrUsage, report: &IrUsage) -> bool {
    use OpenAiPromptRefusalScope as Scope;

    let kind = report.detail.openai_prompt;
    if kind == OpenAiPromptReport::Unrelated {
        return false;
    }
    let evidence = report.detail.openai_cache_evidence;
    let whole = kind.replaces_prompt() || acc.detail.openai_prompt == OpenAiPromptReport::Unrelated;
    let reads = evidence.read != OpenAiCacheRead::Omitted;
    let writes = evidence.writes != OpenAiCacheWrites::Omitted;
    if !whole && !reads && !writes {
        return false;
    }
    clear_prompt_refusals(acc, |scope| {
        whole
            || scope == Scope::Projection
            || (reads && scope == Scope::Read)
            || (writes && scope == Scope::Write)
    });
    if whole {
        acc.detail.openai_prompt = kind;
        acc.detail.openai_cache_evidence = evidence;
    } else {
        if reads {
            acc.detail.openai_cache_evidence.read = evidence.read;
        }
        if writes {
            acc.detail.openai_cache_evidence.writes = evidence.writes;
        }
    }
    for (scope, reason) in &report.detail.openai_prompt_refusals {
        if *scope != Scope::Projection {
            add_prompt_refusal(acc, *scope, reason);
        }
    }
    project_prompt(acc, OVER_TOTAL_REFUSAL, PARTITION_REFUSAL);
    true
}

fn project_prompt(
    usage: &mut IrUsage,
    over_total_refusal: &'static str,
    partition_refusal: &'static str,
) {
    discard_prompt_counts(usage);
    let inclusive = match usage.detail.openai_prompt {
        OpenAiPromptReport::Inclusive(count) => count,
        _ => None,
    };
    let evidence = usage.detail.openai_cache_evidence;
    let reads = match evidence.read {
        OpenAiCacheRead::Known(count) => Some(count),
        _ => None,
    };
    let writes = match evidence.writes {
        OpenAiCacheWrites::Aggregate(count)
        | OpenAiCacheWrites::Ttl {
            aggregate: count, ..
        } => Some(count),
        _ => None,
    };
    let ordinary = inclusive.and_then(|total| {
        reads
            .into_iter()
            .chain(writes)
            .try_fold(total, Count::checked_sub)
            .ok()
    });
    if inclusive.is_some() && ordinary.is_none_or(|ordinary| ordinary < Count::ZERO) {
        refuse_input_side(usage, over_total_refusal);
        return;
    }
    if evidence.writes == OpenAiCacheWrites::RefusedPartition
        || (matches!(evidence.writes, OpenAiCacheWrites::Ttl { .. })
            && usage.detail.openai_prompt == OpenAiPromptReport::Inclusive(None))
    {
        refuse_input_side(usage, partition_refusal);
        return;
    }

    let hold_ttl = matches!(evidence.writes, OpenAiCacheWrites::Ttl { .. })
        && (inclusive.is_none() || reads.is_none());
    let refused = &mut usage.detail.token_count_refusals;
    refused.cache_read = evidence.read == OpenAiCacheRead::Refused;
    refused.cache_write = evidence.writes == OpenAiCacheWrites::RefusedAggregate || hold_ttl;
    refused.input = refused.cache_read
        || refused.cache_write
        || usage.detail.openai_prompt == OpenAiPromptReport::Inclusive(None);

    let exact = usage
        .detail
        .exact_counts
        .get_or_insert_with(Default::default);
    if let Some(reads) = reads {
        exact.insert("cache_read".into(), reads);
        usage.cache_read_input_tokens = whole_count(reads);
    }
    if let Some(ordinary) = ordinary.filter(|_| !refused.input) {
        exact.insert("input".into(), ordinary);
        usage.input_tokens = whole_count(ordinary).unwrap_or(0);
    }
    match evidence.writes {
        OpenAiCacheWrites::Aggregate(writes) => {
            exact.insert("cache_write".into(), writes);
            usage.cache_creation_input_tokens = whole_count(writes);
        }
        OpenAiCacheWrites::Ttl {
            aggregate,
            ttl_30m,
            ttl_12h,
        } if !hold_ttl => {
            exact.insert(CACHE_WRITE_30M_CLASS.into(), ttl_30m);
            exact.insert(CACHE_WRITE_12H_CLASS.into(), ttl_12h);
            usage.cache_creation_input_tokens = whole_count(aggregate);
            usage.detail.cache_creation_30m_input_tokens = whole_count(ttl_30m);
            usage.detail.cache_creation_12h_input_tokens = whole_count(ttl_12h);
        }
        _ => {}
    }
    if hold_ttl {
        note_projection_refusal(usage, TTL_PROOF_REFUSAL);
    }
}

fn whole_count(count: Count) -> Option<u64> {
    (count.micros() % 1_000_000 == 0)
        .then(|| u64::try_from(count.micros() / 1_000_000).ok())
        .flatten()
}

fn discard_prompt_counts(usage: &mut IrUsage) {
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
    usage.detail.cache_creation_5m_input_tokens = None;
    usage.detail.cache_creation_1h_input_tokens = None;
    usage.detail.cache_creation_30m_input_tokens = None;
    usage.detail.cache_creation_12h_input_tokens = None;
}

/// Carry the cumulative prompt to the translated view of a sparse report.
pub(crate) fn copy_prompt_counts(usage: &mut IrUsage, settled: &IrUsage) {
    discard_prompt_counts(usage);
    usage.detail.openai_prompt = settled.detail.openai_prompt;
    usage.detail.openai_cache_evidence = settled.detail.openai_cache_evidence;
    clear_prompt_refusals(usage, |_| true);
    for (scope, reason) in &settled.detail.openai_prompt_refusals {
        add_prompt_refusal(usage, *scope, reason);
    }
    if let Some(source) = &settled.detail.exact_counts {
        let exact = usage
            .detail
            .exact_counts
            .get_or_insert_with(Default::default);
        for class in [
            "input",
            "cache_read",
            "cache_write",
            CACHE_WRITE_30M_CLASS,
            CACHE_WRITE_12H_CLASS,
        ] {
            if let Some(count) = source.get(class) {
                exact.insert(class.into(), *count);
            }
        }
    }
    usage.input_tokens = settled.input_tokens;
    usage.cache_read_input_tokens = settled.cache_read_input_tokens;
    usage.cache_creation_input_tokens = settled.cache_creation_input_tokens;
    usage.detail.cache_creation_30m_input_tokens = settled.detail.cache_creation_30m_input_tokens;
    usage.detail.cache_creation_12h_input_tokens = settled.detail.cache_creation_12h_input_tokens;
    let refused = &mut usage.detail.token_count_refusals;
    let settled_refusals = settled.detail.token_count_refusals;
    refused.input = settled_refusals.input;
    refused.cache_read = settled_refusals.cache_read;
    refused.cache_write = settled_refusals.cache_write;
}

fn note_projection_refusal(usage: &mut IrUsage, reason: &'static str) {
    tracing::warn!(reason, "OpenAI usage prompt counts are unresolved");
    add_prompt_refusal(usage, OpenAiPromptRefusalScope::Projection, reason);
}

/// Withhold the prompt's payable counts without discarding its reported facts.
fn refuse_input_side(usage: &mut IrUsage, reason: &'static str) {
    usage.detail.token_count_refusals.input = true;
    usage.detail.token_count_refusals.cache_read = true;
    usage.detail.token_count_refusals.cache_write = true;
    note_projection_refusal(usage, reason);
}
