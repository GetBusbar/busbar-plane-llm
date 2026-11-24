// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A TEST FIXTURE: 1.5.5-shaped `{providers, models, pools, limits}` settings read into the one-generation
//! tables ([`Shaping`]) the exchange is written from, so the exchange tests state their far ends as an
//! operator wrote them. Production reads each attempt's far end off core's `Target`
//! ([`crate::plane::lane`]); this module is compiled for tests only.

use std::collections::BTreeMap;

use crate::codec::egress_prep::{LaneCaps, MaxOutputKey};
use serde::Deserialize;
use serde_json::Value;

use super::shaping::{Lane, Member, Shaping, DEFAULT_MAX_TOKENS, DEFAULT_REASONING_BUDGETS};
use super::webhook::Webhooks;
use crate::codec::DECLS;
use crate::options::{self, SetOption};

/// The dialect a provider speaks when it names none.
use crate::codec::registry::DEFAULT_PROVIDER as DEFAULT_PROTOCOL;
/// The member of the settings that switches the webhook receivers on.
const SECTION: &str = "webhooks";
/// The connection-library fields of a provider entry (ARCH D2: the destination, the credential binding,
/// TLS and the private-destination carve-out): core's, consumed before the plane is handed the entry's
/// projection. The fixture leaves them out as core does.
const CORE_ENTRY_FIELDS: &[&str] = &["url", "base_url", "api_key", "auth", "tls", "allow_private"];

/// The settings sections the tables read: the declaring one and the ones read beside it.
mod sections {
    /// The pools: the plane's own section.
    pub const POOLS: &str = "pools";
    /// The providers.
    pub const PROVIDERS: &str = "providers";
    /// The models.
    pub const MODELS: &str = "models";
    /// The limits.
    pub const LIMITS: &str = "limits";
}

/// The settings blob read as the plane's tables: `{section: value}` for the sections it reads; an
/// empty blob is no section at all.
pub fn read(settings: &[u8]) -> Result<Shaping, String> {
    let value = if settings.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_slice(settings).map_err(|e| e.to_string())?
    };
    Shaping::from_settings(&value)
}

/// The receivers the plane's owned sections switch on (`PlaneOpenIn::owned`: one JSON object keyed by
/// section name, empty when the document writes none of them).
pub fn webhooks(owned: &[u8]) -> Result<Webhooks, String> {
    if owned.is_empty() {
        return Ok(Webhooks::default());
    }
    let all: Value = serde_json::from_slice(owned).map_err(|e| format!("`{SECTION}`: {e}"))?;
    match all.get(SECTION) {
        None | Some(Value::Null) => Ok(Webhooks::default()),
        Some(section) => Webhooks::deserialize(section).map_err(|e| format!("`{SECTION}`: {e}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaxOutputKeyCfg {
    MaxTokens,
    MaxCompletionTokens,
}

impl MaxOutputKeyCfg {
    fn key(&self) -> MaxOutputKey {
        match self {
            MaxOutputKeyCfg::MaxTokens => MaxOutputKey::MaxTokens,
            MaxOutputKeyCfg::MaxCompletionTokens => MaxOutputKey::MaxCompletionTokens,
        }
    }
}

#[derive(Deserialize, Default)]
struct ModelCapabilities {
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    native_structured_output: Option<bool>,
    #[serde(default)]
    reasoning_none: Option<bool>,
    #[serde(default)]
    thinking_always_on: Option<bool>,
    #[serde(default)]
    responses_cache_ttl: Option<bool>,
}

#[derive(Deserialize)]
struct ProviderCfg {
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    path_base: Option<String>,
    #[serde(default)]
    error_map: foldhash::HashMap<String, String>,
    #[serde(default)]
    max_output_key: Option<MaxOutputKeyCfg>,
    #[serde(default)]
    anthropic_adaptive_thinking: Option<bool>,
    #[serde(default)]
    native_structured_output: Option<bool>,
    #[serde(default)]
    model_capabilities: Vec<ModelCapabilities>,
}

#[derive(Deserialize)]
struct ModelCfg {
    provider: String,
    #[serde(default)]
    upstream_model: Option<String>,
    #[serde(default)]
    default_max_tokens: Option<u32>,
    #[serde(default)]
    reasoning: Option<bool>,
    #[serde(default)]
    prompt_caching: Option<bool>,
    /// The model's dialect override: the wire protocol this model is spoken in when it
    /// differs from its provider's; absent = the provider's.
    #[serde(default)]
    protocol: Option<String>,
}

#[derive(Deserialize)]
struct Budgets {
    #[serde(default)]
    minimal: Option<u32>,
    #[serde(default)]
    low: Option<u32>,
    #[serde(default)]
    medium: Option<u32>,
    #[serde(default)]
    high: Option<u32>,
}

#[derive(Deserialize)]
struct LimitsCfg {
    #[serde(default)]
    default_max_tokens: Option<u32>,
    #[serde(default)]
    reasoning_effort_budgets: Option<Budgets>,
    #[serde(default)]
    request_body_max_bytes: Option<usize>,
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

/// The capabilities a far end accepts for `wire_model`: the provider's switches, then the first
/// `model_capabilities` rule whose glob matches the wire model.
fn lane_caps(p: &ProviderCfg, wire_model: &str) -> LaneCaps {
    let mut caps = LaneCaps::default();
    if let Some(k) = &p.max_output_key {
        caps.max_output_key = k.key();
    }
    if let Some(b) = p.anthropic_adaptive_thinking {
        caps.anthropic_adaptive_thinking = b;
    }
    if let Some(b) = p.native_structured_output {
        caps.native_structured_output = b;
    }
    if let Some(rule) = p
        .model_capabilities
        .iter()
        .find(|r| r.models.iter().any(|g| glob_match(g, wire_model)))
    {
        if let Some(k) = &rule.max_output_key {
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

/// The provider's options a lane of `dialect` takes. They were judged against the provider's own
/// dialect, so a lane speaking it takes every one.
fn lane_options(
    set: &[SetOption],
    provider_dialect: Option<&str>,
    dialect: &str,
    invoke: bool,
) -> Vec<SetOption> {
    let same = invoke || provider_dialect.unwrap_or(DEFAULT_PROTOCOL) == dialect;
    let list = options::catalogue(dialect);
    set.iter()
        .filter(|o| invoke || !o.invoke_only)
        .filter(|o| {
            same || list.iter().any(|w| match w.place {
                options::Place::Header => w.name.eq_ignore_ascii_case(&o.wire),
                options::Place::Query => w.name == o.wire,
            })
        })
        .cloned()
        .collect()
}

/// A pool member, bare (`model-name`) or rich (`{ name | model, reasoning, context_max, … }`): its
/// model read as the block's judge reads it ([`crate::pools::member_model`]).
fn member(v: &Value) -> Option<(Member, Option<usize>)> {
    let model = crate::pools::member_model(v)?.to_string();
    match v {
        Value::String(_) => Some((
            Member {
                model,
                reasoning: None,
            },
            None,
        )),
        Value::Object(o) => {
            let reasoning = o.get("reasoning").and_then(Value::as_bool);
            let context_max = o
                .get("context_max")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok());
            Some((Member { model, reasoning }, context_max))
        }
        _ => None,
    }
}

fn section<T: for<'de> Deserialize<'de>>(
    settings: &Value,
    name: &str,
) -> Result<Option<T>, String> {
    match settings.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|e| format!("the `{name}` settings do not read: {e}")),
    }
}

impl Shaping {
    /// Read the tables from the settings object.
    pub fn from_settings(settings: &Value) -> Result<Self, String> {
        let blocks: BTreeMap<String, serde_json::Map<String, Value>> =
            section(settings, sections::PROVIDERS)?.unwrap_or_default();
        let mut providers: BTreeMap<String, (ProviderCfg, Vec<SetOption>)> = BTreeMap::new();
        for (name, block) in blocks {
            let p: ProviderCfg = serde_json::from_value(Value::Object(block.clone()))
                .map_err(|e| format!("the `{}` settings do not read: {e}", sections::PROVIDERS))?;

            let dialect = p.protocol.as_deref().unwrap_or(DEFAULT_PROTOCOL);
            let mut projection = block;
            projection.retain(|key, _| !CORE_ENTRY_FIELDS.contains(&key.as_str()));
            let set = options::read(&name, dialect, &projection)?;
            providers.insert(name, (p, set));
        }
        let models: BTreeMap<String, ModelCfg> =
            section(settings, sections::MODELS)?.unwrap_or_default();
        let limits: Option<LimitsCfg> = section(settings, sections::LIMITS)?;
        let mut pools: BTreeMap<String, Vec<Member>> = BTreeMap::new();
        let mut context: BTreeMap<String, Option<usize>> = BTreeMap::new();
        if let Some(Value::Object(sec)) = settings.get(sections::POOLS) {
            for (name, pool) in sec {
                let Some(Value::Array(ms)) = pool.get("members") else {
                    continue;
                };
                let mut members = Vec::with_capacity(ms.len());
                for m in ms {
                    let (m, context_max) = member(m)
                        .ok_or_else(|| format!("pool '{name}' has a member that does not read"))?;

                    match (context.get(&m.model).copied().flatten(), context_max) {
                        (Some(have), Some(c)) if have != c => {
                            return Err(format!(
                                "model '{}' has conflicting context_max across pools ({have} vs {c}); \
                                 a model maps to one lane and must declare a single context_max",
                                m.model
                            ));
                        }
                        (Some(_), _) => {}
                        (None, c) => {
                            context.insert(m.model.clone(), c);
                        }
                    }
                    members.push(m);
                }
                pools.insert(name.clone(), members);
                if let Some(h) = pool
                    .pointer("/affinity/header_name")
                    .and_then(Value::as_str)
                {
                    if super::attempt::governed(h) {
                        return Err(format!(
                            "pool '{name}' affinity.header_name '{h}' names a credential header; \
                             session affinity cannot key on a credential"
                        ));
                    }
                }
            }
        }
        let mut lanes = BTreeMap::new();
        for (name, m) in models {
            let (p, set) = providers.get(&m.provider).ok_or_else(|| {
                format!(
                    "model '{name}' references unknown provider '{}'",
                    m.provider
                )
            })?;

            let asked = m
                .protocol
                .as_deref()
                .or(p.protocol.as_deref())
                .unwrap_or(DEFAULT_PROTOCOL);

            let invoke = m.protocol.as_deref() == Some(super::invoke::PROTOCOL);
            let asked = if invoke {
                crate::codec::registry::INVOKE_BODY
            } else {
                asked
            };
            let decl = DECLS
                .iter()
                .find(|d| d.name == asked && d.codec.is_some())
                .ok_or_else(|| match m.protocol {
                    Some(_) => format!("model '{name}' uses unknown protocol '{asked}'"),
                    None => format!("provider '{}' uses unknown protocol '{asked}'", m.provider),
                })?;
            let dialect = decl.name;
            let statics = if invoke { &[][..] } else { decl.static_headers };
            let wire = m.upstream_model.as_deref().unwrap_or(&name);
            let caps = lane_caps(p, wire);
            if caps.responses_cache_ttl && !decl.provider.cache_lifetimes {
                return Err(format!("model '{name}' declares responses_cache_ttl but does not use the responses protocol"));
            }
            let lane = Lane {
                model: name.clone(),
                provider: m.provider.clone(),
                dialect,
                path: p.path.clone(),
                path_base: p.path_base.clone(),
                options: lane_options(set, p.protocol.as_deref(), dialect, invoke),
                upstream_model: m.upstream_model.clone(),
                default_max_tokens: m.default_max_tokens,
                context_max: context.get(&name).copied().flatten(),
                reasoning: m.reasoning.unwrap_or(false),
                prompt_caching: m.prompt_caching.unwrap_or(false),
                caps,
                error_map: p.error_map.clone(),
                statics,
                invoke,
            };
            lanes.insert(name, lane);
        }

        let models_stated = settings.get(sections::MODELS).is_some();
        for (name, members) in pools.iter().filter(|_| models_stated) {
            if let Some(m) = members.iter().find(|m| !lanes.contains_key(&m.model)) {
                return Err(format!(
                    "pool '{name}' references unknown model '{}'",
                    m.model
                ));
            }
        }
        let budgets = limits
            .as_ref()
            .and_then(|l| l.reasoning_effort_budgets.as_ref());
        let [minimal, low, medium, high] = DEFAULT_REASONING_BUDGETS;
        Ok(Shaping {
            lanes,
            pools,
            default_max_tokens: limits
                .as_ref()
                .and_then(|l| l.default_max_tokens)
                .unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_budgets: [
                budgets.and_then(|b| b.minimal).unwrap_or(minimal),
                budgets.and_then(|b| b.low).unwrap_or(low),
                budgets.and_then(|b| b.medium).unwrap_or(medium),
                budgets.and_then(|b| b.high).unwrap_or(high),
            ],
            request_body_max_bytes: limits.as_ref().and_then(|l| l.request_body_max_bytes),
        })
    }
}
