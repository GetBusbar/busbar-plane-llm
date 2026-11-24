// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE BOOT LINES THIS PLANE'S BLOCK MEANS (D295, `Open::narrate`): what core printed of the `pools:`
//! block at boot before the plane owned it, now spelled here, byte for byte as 1.5.5 wrote them, and shown
//! by core at the same point and in the same order (all before the store line):
//!
//! - one stderr line per model core holds a lane for, by name: `  model X via P (url) max N[ → upstream W]`
//!   (`url` is the lane's base URL core hands, userinfo already stripped; an omitted cap reads `unbounded`);
//! - one info line per pool stating `on_exhausted`, by pool name: `pool exhaustion policy pool=… on_exhausted=…`
//!   (the policy in the words core's runtime spells it: `Status503`, `LeastBad`, `FallbackPool("…")`,
//!   `Queue { max_ms: … }`);
//! - the stderr summary `busbar: N models, M pools`;
//! - one stderr line per pool, by name: `  pool /p = [a, b] aggregate N` (members in the pool's order; the
//!   aggregate sums the members' caps, an omitted cap counting as the lane limiter's largest).
//!
//! No I/O and no instance: the lines are read from the bag `check` reads and the lanes core states.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use busbar_plugin_abi::plugin::{BootLines, Lanes};
use busbar_plugin_abi::records::Full;
use serde_json::Value;

use crate::pools::{self, Block, MAX_CONCURRENT};

/// The `on_exhausted` keyword that sheds (core's runtime `Status503`).
const REJECT: &str = "reject";
/// The `on_exhausted` keyword that takes the soonest-recovering member (core's runtime `LeastBad`).
const LEAST_BAD: &str = "least_bad";

/// Where one narrated line goes: core's stderr, or its info log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    Stderr,
    Info,
}

/// Write `block`'s boot lines over `lanes` (each model's name and the base URL core holds for it).
pub(crate) fn narrate(
    block: &Block,
    lanes: Lanes<'_>,
    lines: &mut BootLines<'_>,
) -> Result<(), Full> {
    let urls: BTreeMap<&str, &str> = lanes
        .iter()
        .map(|lane| (lane.name, lane.base_url))
        .collect();
    lines_of(block, &urls, &mut |shown, line| match shown {
        Shown::Stderr => lines.stderr(line),
        Shown::Info => lines.info(line),
    })
}

/// The boot lines of `block` over `urls` (model name to its lane's base URL), in the order core shows them.
pub(crate) fn lines_of(
    block: &Block,
    urls: &BTreeMap<&str, &str>,
    emit: &mut dyn FnMut(Shown, &str) -> Result<(), Full>,
) -> Result<(), Full> {
    let mut line = String::new();
    let mut models = 0usize;
    for (name, model) in &block.models {
        let Some(url) = urls.get(name.as_str()) else {
            continue;
        };
        models += 1;
        line.clear();
        // A model naming its entry shows it as 1.5.5 did; an inline model (no `provider:`) shows its dialect.
        let via = model
            .provider
            .as_deref()
            .or(model.protocol.as_deref())
            .unwrap_or("inline");
        let _ = write!(line, "  model {name} via {via} ({url}) max ");
        match model.max_concurrent {
            Some(cap) => {
                let _ = write!(line, "{cap}");
            }
            None => line.push_str("unbounded"),
        }
        if let Some(wire) = model.upstream_model.as_deref().filter(|wire| wire != name) {
            let _ = write!(line, " → upstream {wire}");
        }
        emit(Shown::Stderr, &line)?;
    }

    let pools: BTreeMap<&str, &Value> = block
        .raw
        .iter()
        .filter(|(name, entry)| pools::is_pool_key(name) && pools::is_pool(entry))
        .map(|(name, entry)| (name.as_str(), entry))
        .collect();
    for (name, entry) in &pools {
        let Some(policy) = entry.get("on_exhausted") else {
            continue;
        };
        line.clear();
        let _ = write!(line, "pool exhaustion policy pool={name} on_exhausted=");
        if runtime_policy(policy, &mut line) {
            emit(Shown::Info, &line)?;
        }
    }

    line.clear();
    let _ = write!(line, "busbar: {models} models, {} pools", pools.len());
    emit(Shown::Stderr, &line)?;
    for (name, entry) in &pools {
        line.clear();
        let _ = write!(line, "  pool /{name} = [");
        let mut aggregate: u128 = 0;
        let members = entry
            .get(pools::MEMBERS)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(pools::member_model)
            .filter(|member| urls.contains_key(member));
        for (i, member) in members.enumerate() {
            if i > 0 {
                line.push_str(", ");
            }
            line.push_str(member);
            let cap = block
                .models
                .get(member)
                .and_then(|model| model.max_concurrent)
                .unwrap_or(MAX_CONCURRENT);
            aggregate += u128::from(cap);
        }
        let _ = write!(line, "] aggregate {aggregate}");
        emit(Shown::Stderr, &line)?;
    }
    Ok(())
}

/// Append `policy` (a pool's `on_exhausted`, as core admitted it) in core's runtime spelling; `false` for a
/// shape core refuses at validation (nothing is narrated for it).
fn runtime_policy(policy: &Value, line: &mut String) -> bool {
    match policy {
        Value::String(word) if word == REJECT => line.push_str("Status503"),
        Value::String(word) if word == LEAST_BAD => line.push_str("LeastBad"),
        Value::Object(body) => {
            if let Some(Value::String(pool)) = body.get("fallback_pool") {
                let _ = write!(line, "FallbackPool({pool:?})");
            } else if let Some(max_ms) = body
                .get("queue")
                .and_then(|queue| queue.get("max_ms"))
                .and_then(Value::as_u64)
            {
                let _ = write!(line, "Queue {{ max_ms: {max_ms} }}");
            } else {
                return false;
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
#[path = "narrate_tests.rs"]
mod tests;
