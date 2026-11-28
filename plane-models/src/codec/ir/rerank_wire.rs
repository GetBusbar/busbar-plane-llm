// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE RERANK WIRE SHAPE TWO DIALECTS SPEAK ALIKE: the `documents[]` a rerank request ranks and
//! the `results[]` its answer carries.

use crate::codec::ir::rerank::RerankResult;
use crate::codec::keys;
use crate::codec::wire::{Json, Kind};
use serde_json::Value;

/// A ranked text as the wire states it: a bare string, or a `{text}` object.
fn text_of<'a, J: Json<'a>>(v: J) -> Option<String> {
    v.text()
        .or_else(|| v.member(keys::TEXT).and_then(Json::text))
        .map(std::borrow::Cow::into_owned)
}

/// `documents[]` -> texts in the original order. A malformed entry refuses the request:
pub fn read_documents<'a, J: Json<'a>>(v: Option<J>) -> Result<Vec<String>, &'static str> {
    let entries = v
        .filter(|v| v.kind() == Kind::Array)
        .ok_or("rerank documents must be an array")?;
    entries
        .elems()
        .map(|entry| text_of(entry).ok_or("rerank document must be text or a text object"))
        .collect()
}

/// Read every ranked result, refusing malformed entries instead of silently shortening the ranking.
pub fn read_results<'a, J: Json<'a>>(v: Option<J>) -> Result<Vec<RerankResult>, &'static str> {
    let entries = v
        .filter(|v| v.kind() == Kind::Array)
        .ok_or("rerank results must be an array")?;
    entries
        .elems()
        .map(|entry| {
            let index = entry
                .member(keys::INDEX)
                .and_then(Json::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("rerank result requires an integer index")?;
            let relevance_score = entry
                .member(keys::RELEVANCE_SCORE)
                .and_then(Json::as_f64)
                .ok_or("rerank result requires a numeric relevance_score")?;
            let document = match entry.member(keys::DOCUMENT) {
                None => None,
                Some(document) if document.kind() == Kind::Null => None,
                Some(document) => Some(
                    text_of(document)
                        .ok_or("rerank result document must be text or a text object")?,
                ),
            };
            Ok(RerankResult {
                index,
                relevance_score,
                document,
            })
        })
        .collect()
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
