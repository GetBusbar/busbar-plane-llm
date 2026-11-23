// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! ONE ATTEMPT'S FAR END, read off the `Target` core chose (IF §8.6, provider keys): the member's dialect
//! (`Target.dialect`, its entry's `protocol`: a model naming `provider:` states none), the model name it
//! is sent (`Target.model`), the plane-owned keys of its `providers:` entry (`Target.provider`, validated
//! by core against [`crate::describe::provider_schema`]; its `path` and `path_base` compose the request
//! path here, core composes none) and the route's configured parameters (`Target.params`). Nothing here reads a pool, a provider host or a credential:
//! those are core's.

use std::collections::BTreeMap;

use serde_json::Map;

use crate::codec::ir::provider_settings::ProviderKeys;
#[cfg(test)]
use crate::codec::{egress_prep::LaneCaps, ir::provider_settings::glob_match};
use crate::exchange::shaping::{Lane, Shaping};
use crate::options::{self, Place, SetOption};
use crate::settings::Settings;

impl ProviderKeys {
    /// The static options a lane of `dialect` takes (`invoke`: served over the InvokeModel envelope): each
    /// key the dialect's list names, judged for it. A key the dialect does not name is another dialect's
    /// option (the provider may serve several), not sent here; an invalid value of a named one refuses the
    /// attempt.
    pub fn options(
        &self,
        member: &str,
        dialect: &str,
        invoke: bool,
    ) -> Result<Vec<SetOption>, String> {
        let options_dialect = if invoke {
            crate::codec::registry::INVOKE_SIGNER
        } else {
            dialect
        };
        let list = options::catalogue(options_dialect);
        let mut named = Map::new();
        for (key, value) in &self.rest {
            let known = list.iter().any(|o| match o.place {
                Place::Header => o.name.eq_ignore_ascii_case(key),
                Place::Query => o.name == key,
            });
            if known {
                named.insert(key.clone(), value.clone());
            }
        }
        let set = options::read(member, options_dialect, &named)?;
        Ok(set
            .into_iter()
            .filter(|o| invoke || !o.invoke_only)
            .collect())
    }
}

/// The route parameters (`Target.params`) this plane reads: the model's own request-shaping switches,
/// where core states them (`default_max_tokens`, `reasoning`, `prompt_caching`, `context_max`), and
/// the validated full static request path (`path`, raw UTF-8 including any query).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Params<'a> {
    /// The configured static path, before wire encoding and caller/provider query precedence.
    pub path: Option<&'a str>,
    /// The model's own output-token default.
    pub default_max_tokens: Option<u32>,
    /// Whether the model takes reasoning.
    pub reasoning: bool,
    /// Whether the model takes prompt-cache markers.
    pub prompt_caching: bool,
    /// The model's context window.
    pub context_max: Option<usize>,
}

impl<'a> Params<'a> {
    /// Read the pairs core handed; an unknown name is another plane's or core's and is ignored, a value
    /// that does not read is ignored (core validated the route's configuration).
    pub fn read(pairs: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Params<'a> {
        let mut params = Params::default();
        for (name, value) in pairs {
            let Ok(value) = std::str::from_utf8(value) else {
                continue;
            };
            if name == "path" {
                // Keep the configured bytes: whitespace in a path is encoded by the existing writer.
                params.path = Some(value);
                continue;
            }
            let value = value.trim();
            match name {
                "default_max_tokens" => params.default_max_tokens = value.parse().ok(),
                "reasoning" => params.reasoning = value == "true",
                "prompt_caching" => params.prompt_caching = value == "true",
                "context_max" => params.context_max = value.parse().ok(),
                _ => {}
            }
        }
        params
    }
}

/// The far end of one attempt, as core states it.
pub struct TargetView<'a> {
    /// `Target.dialect` (empty = the caller's own dialect).
    pub dialect: &'a str,
    /// `Target.model` (empty = the model the caller named).
    pub model: &'a str,
    /// `Target.base_path`.
    pub base_path: &'a str,
    /// `Target.upstream`: the configured member name.
    pub upstream: &'a str,
    /// `Target.provider`.
    pub provider: &'a str,
    /// `Target.params`, read.
    pub params: Params<'a>,
}

/// Why an attempt's far end cannot be served by this plane: the member is declined, never dialled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unservable(pub String);

/// THE LANE of one attempt: the far end `target` names, for a caller who asked for `asked` in the
/// `ingress` dialect.
pub fn of_target(
    target: &TargetView<'_>,
    ingress: &'static str,
    asked: &str,
) -> Result<Lane, Unservable> {
    let invoke = target.dialect == crate::exchange::invoke::PROTOCOL;
    let word = if invoke {
        crate::codec::registry::INVOKE_BODY
    } else if target.dialect.is_empty() {
        ingress
    } else {
        target.dialect
    };
    let decl = crate::codec::DECLS
        .iter()
        .find(|d| d.name == word && d.codec.is_some())
        .ok_or_else(|| {
            Unservable(format!(
                "the member speaks `{}`, a dialect this plane does not encode",
                target.dialect
            ))
        })?;
    let keys = ProviderKeys::read(target.provider).map_err(Unservable)?;
    let wire = if target.model.is_empty() {
        asked
    } else {
        target.model
    };
    let caps = keys.caps(wire);
    if caps.requires_cache_partitions() && !decl.provider.cache_lifetimes {
        return Err(Unservable(
            "the member declares responses_cache_ttl but does not speak the responses dialect"
                .into(),
        ));
    }
    let options = keys
        .options(target.upstream, decl.name, invoke)
        .map_err(Unservable)?;
    // The request path is this plane's to compose (DESIGN-REFINE PROVIDERS flag 8): the entry's `path` and
    // `path_base`, read off its projection. A core that still states them itself (the route's `path`
    // parameter, `Target.base_path`) states the same entry's values, read only where the projection has
    // none. Each is appended to the destination verbatim, so one not beginning with `/` is never dialled.
    let path = keys
        .path
        .as_deref()
        .or(target.params.path)
        .map(str::to_owned);
    let base = keys
        .path_base
        .as_deref()
        .unwrap_or(target.base_path)
        .trim_end_matches('/');
    for (key, value) in [("path", path.as_deref()), ("path_base", Some(base))] {
        if value.is_some_and(|v| !v.is_empty() && !v.starts_with('/')) {
            return Err(Unservable(format!(
                "the member's `{key}` does not begin with `/`; it is appended to the destination \
                 verbatim, so it is never dialled"
            )));
        }
    }
    Ok(Lane {
        model: asked.to_owned(),
        provider: target.upstream.to_owned(),
        dialect: decl.name,
        path,
        path_base: (!base.is_empty()).then(|| base.to_owned()),
        options,
        upstream_model: (wire != asked).then(|| wire.to_owned()),
        default_max_tokens: target.params.default_max_tokens,
        context_max: target.params.context_max,
        reasoning: target.params.reasoning,
        prompt_caching: target.params.prompt_caching,
        caps,
        error_map: keys.error_map,
        statics: if invoke { &[] } else { decl.static_headers },
        invoke,
    })
}

/// The one-lane tables an attempt is written from: the lane keyed by its member, and the instance's
/// request-shaping defaults.
#[must_use]
pub fn shaping_of(lane: Lane, settings: &Settings) -> Shaping {
    let mut lanes = BTreeMap::new();
    lanes.insert(lane.provider.clone(), lane);
    Shaping {
        lanes,
        pools: BTreeMap::new(),
        default_max_tokens: settings.default_max_tokens,
        reasoning_budgets: settings.reasoning_budgets,
        request_body_max_bytes: settings.request_body_max_bytes,
    }
}

#[cfg(test)]
#[path = "../tests/lane_tests.rs"]
mod tests;
