// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE RERANK WIRE SHAPE TWO DIALECTS SPEAK ALIKE: the `documents[]` a rerank request ranks and
//! the `results[]` its answer carries.

use crate::codec::ir::rerank::RerankResult;
use crate::codec::keys;
use crate::codec::wire::{DynJson, Json, Kind};
use serde_json::Value;

/// A ranked text as the wire states it: a bare string, or a `{text}` object.
#[inline(never)]
fn text_of_dyn(v: &dyn DynJson<'_>) -> Option<String> {
    if let Some(t) = v.text() {
        return Some(t.into_owned());
    }
    let mut found = None;
    v.with_member(keys::TEXT, &mut |child| {
        found = child.text().map(std::borrow::Cow::into_owned);
    });
    found
}

/// `documents[]` -> texts in the original order, appended to `out` (the IR's own list). A malformed
/// entry refuses the request:
pub fn read_documents<'a, J: Json<'a>>(
    v: Option<J>,
    out: &mut Vec<String>,
) -> Result<(), &'static str> {
    read_documents_dyn(v.as_ref().map(|x| x as &dyn DynJson<'a>), out)
}

#[inline(never)]
fn read_documents_dyn(
    v: Option<&dyn DynJson<'_>>,
    out: &mut Vec<String>,
) -> Result<(), &'static str> {
    let entries = v
        .filter(|v| v.kind() == Kind::Array)
        .ok_or("rerank documents must be an array")?;
    let mut err = None;
    entries.for_each_elem_while(&mut |entry| match text_of_dyn(entry) {
        Some(text) => {
            out.push(text);
            true
        }
        None => {
            err = Some("rerank document must be text or a text object");
            false
        }
    });
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Read every ranked result into `out` (the IR's own list), refusing malformed entries instead of
/// silently shortening the ranking.
pub fn read_results<'a, J: Json<'a>>(
    v: Option<J>,
    out: &mut Vec<RerankResult>,
) -> Result<(), &'static str> {
    read_results_dyn(v.as_ref().map(|x| x as &dyn DynJson<'a>), out)
}

#[inline(never)]
fn read_results_dyn(
    v: Option<&dyn DynJson<'_>>,
    out: &mut Vec<RerankResult>,
) -> Result<(), &'static str> {
    let entries = v
        .filter(|v| v.kind() == Kind::Array)
        .ok_or("rerank results must be an array")?;
    let mut err = None;
    entries.for_each_elem_while(&mut |entry| {
        let mut index = None;
        entry.with_member(keys::INDEX, &mut |v| {
            index = v.as_u64().and_then(|n| usize::try_from(n).ok());
        });
        let Some(index) = index else {
            err = Some("rerank result requires an integer index");
            return false;
        };
        let mut relevance_score = None;
        entry.with_member(keys::RELEVANCE_SCORE, &mut |v| {
            relevance_score = v.as_f64();
        });
        let Some(relevance_score) = relevance_score else {
            err = Some("rerank result requires a numeric relevance_score");
            return false;
        };
        let mut document = None;
        let mut doc_err = false;
        entry.with_member(keys::DOCUMENT, &mut |doc| {
            if doc.kind() == Kind::Null {
                return;
            }
            match text_of_dyn(doc) {
                Some(text) => document = Some(text),
                None => doc_err = true,
            }
        });
        if doc_err {
            err = Some("rerank result document must be text or a text object");
            return false;
        }
        out.push(RerankResult {
            index,
            relevance_score,
            document,
        });
        true
    });
    match err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Search units are independent of the ranked payload. Keep them readable even when a malformed
/// ranking must be refused, without estimating a missing or unreadable count.
pub fn read_search_units<'a, J: Json<'a>>(value: J, protocol: &'static str) -> Option<u64> {
    match crate::codec::usage_count::exact_count_opt(
        value
            .member(keys::META)
            .and_then(|meta| meta.member(keys::BILLED_UNITS)),
        keys::SEARCH_UNITS,
    ) {
        Ok(Some(n)) if n.micros() % 1_000_000 == 0 => u64::try_from(n.micros() / 1_000_000).ok(),
        Ok(_) => None,
        Err(unreadable) => {
            crate::codec::usage_count::refused_count(protocol, &unreadable);
            None
        }
    }
}

/// The token-usage tap's existing open-unit carrier, using the same class as `RerankResp::billing`.
pub fn extract_usage(
    body: &[u8],
    protocol: &'static str,
) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
    let value: Value = crate::codec::json::legacy::parse(body)
        .map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
    Ok(read_usage(&value, protocol))
}

/// The usage tap's complete carrier, including whole and fractional search units and refusals.
pub fn read_usage<'a, J: Json<'a>>(
    value: J,
    protocol: &'static str,
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    crate::codec::usage_count::token_usage(
        protocol,
        value
            .member(keys::META)
            .and_then(|m| m.member(keys::BILLED_UNITS)),
        &[(
            keys::SEARCH_UNITS,
            crate::codec::ir::rerank::SEARCH_UNITS_CLASS,
        )],
    )
}

/// Exact carrier for a fractional rerank count or an explicit count refusal.
pub fn exact_usage<'a, J: Json<'a>>(
    value: J,
    protocol: &'static str,
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    read_usage(value, protocol).filter(|u| {
        !u.refused_counts.is_empty()
            || u.exact_counts
                .as_ref()
                .is_some_and(|e| e.values().any(|n| n.micros() % 1_000_000 != 0))
    })
}
