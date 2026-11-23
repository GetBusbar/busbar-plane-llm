// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! ONE ATTEMPT'S FAR END, read off the `Target` core chose (IF §8.6, provider keys): the member's dialect
//! (`Target.dialect`, its entry's `protocol`: a model naming `provider:` states none), the model name it
//! is sent (`Target.model`), the plane-owned keys of its `providers:` entry (`Target.provider`, validated
//! by core against [`crate::describe::provider_schema`]; its `path` and `path_base` compose the request
//! path here, core composes none) and the route's configured parameters (`Target.params`). Nothing here reads a pool, a provider host or a credential:
//! those are core's.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::codec::egress_prep::{LaneCaps, MaxOutputKey};
use crate::exchange::shaping::{Lane, Shaping};
use crate::options::{self, Place, SetOption};
use crate::settings::Settings;

/// `max_output_key`'s two spellings.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MaxOutputKeyCfg {
    MaxTokens,
    MaxCompletionTokens,
}

impl MaxOutputKeyCfg {
    fn key(self) -> MaxOutputKey {
        match self {
            MaxOutputKeyCfg::MaxTokens => MaxOutputKey::MaxTokens,
            MaxOutputKeyCfg::MaxCompletionTokens => MaxOutputKey::MaxCompletionTokens,
        }
    }
}

/// One `model_capabilities` row: the wire models it applies to (a `*` glob each) and the switches it sets.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelCapabilities {
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    pub anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    pub native_structured_output: Option<bool>,
    #[serde(default)]
    pub reasoning_none: Option<bool>,
    #[serde(default)]
    pub thinking_always_on: Option<bool>,
    #[serde(default)]
    pub responses_cache_ttl: Option<bool>,
}

/// The plane-owned keys of one provider entry (`Target.provider`): the error map, the capability switches,
/// and every other key, each a static option of some dialect ([`crate::options`]).
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct ProviderKeys {
    /// The entry's full static request path (`path`), this plane's key (core composes no path).
    #[serde(default)]
    pub path: Option<String>,
    /// The entry's replacement for the dialect's version prefix (`path_base`), this plane's key.
    #[serde(default)]
    pub path_base: Option<String>,
    #[serde(default)]
    pub error_map: foldhash::HashMap<String, String>,
    #[serde(default)]
    pub max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    pub anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    pub native_structured_output: Option<bool>,
    #[serde(default)]
    pub model_capabilities: Vec<ModelCapabilities>,
    /// Every other key: the provider's static options.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// A `*` glob over a model name: the only wildcard `model_capabilities` takes.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

impl ProviderKeys {
    /// Read `Target.provider` (`{}` or empty when the entry has none).
    pub fn read(provider: &str) -> Result<ProviderKeys, String> {
        if provider.trim().is_empty() {
            return Ok(ProviderKeys::default());
        }
        serde_json::from_str::<ProviderKeys>(provider)
            .map_err(|_| "the provider's plane keys do not read".to_owned())
    }

    /// The capabilities a far end accepts for `wire_model`: the provider's switches, then the first
    /// `model_capabilities` row whose glob matches the wire model.
    #[must_use]
    pub fn caps(&self, wire_model: &str) -> LaneCaps {
        let mut caps = LaneCaps::default();
        if let Some(k) = self.max_output_key {
            caps.max_output_key = k.key();
        }
        if let Some(b) = self.anthropic_adaptive_thinking {
            caps.anthropic_adaptive_thinking = b;
        }
        if let Some(b) = self.native_structured_output {
            caps.native_structured_output = b;
        }
        if let Some(rule) = self
            .model_capabilities
            .iter()
            .find(|r| r.models.iter().any(|g| glob_match(g, wire_model)))
        {
            if let Some(k) = rule.max_output_key {
                caps.max_output_key = k.key();
            }
            if let Some(b) = rule.anthropic_adaptive_thinking {
                caps.anthropic_adaptive_thinking = b;
            }
            if let Some(b) = rule.native_structured_output {
                caps.native_structured_output = b;
            }
            if let Some(b) = rule.reasoning_none {
                caps.reasoning_none = b;
            }
            if let Some(b) = rule.thinking_always_on {
                caps.thinking_always_on = b;
            }
            if let Some(b) = rule.responses_cache_ttl {
                caps.responses_cache_ttl = b;
            }
        }
        caps
    }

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
        let list = options::catalogue(if invoke {
            crate::codec::registry::INVOKE_SIGNER
        } else {
            dialect
        });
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
        let set = options::read(
            member,
            if invoke {
                crate::codec::registry::INVOKE_SIGNER
            } else {
                dialect
            },
            &named,
        )?;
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
        crate::exchange::invoke::CARRIED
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
    if caps.responses_cache_ttl && decl.name != "responses" {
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
