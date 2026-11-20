// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE INSTANCE'S OWN SETTINGS (MIN-3): what an llm plane instance is opened with, in its current
//! (canonical) shape. The plane owns one root config term, `pools:` ([`crate::pools`], ARCH D1): core hands
//! the whole block to the plane under the bag's `pools` member, and the plane reads and judges it (its
//! `models`, its `limits` and its pools). Providers and credentials are core's connection library; the
//! plane reads a member's dialect, wire model, base path and plane-owned provider keys from each attempt's
//! `Target` ([`crate::plane::lane`]). Beside the block sit the plane's other own settings: the webhook
//! receivers it serves, the models it serves native Interactions for and its discovery profiles.
//!
//! The canonical bag:
//!
//! ```json
//! {"format": 4,
//!  "pools": {"models": {"claude": {"provider": "anthropic"}},
//!            "limits": {"default_max_tokens": 4096,
//!                       "reasoning_effort_budgets": {"minimal": 1024, "low": 4096, "medium": 8192, "high": 16384},
//!                       "request_body_max_bytes": 33554432},
//!            "smart": {"members": ["claude"]}},
//!  "webhooks": {"openai_responses": false},
//!  "interactions": {"models": {"<model>": {"account_namespace": "acct", "pricing_modes": ["standard"]}}}}
//! ```
//!
//! Every member but `format` is optional. Older shapes are converted by [`crate::migrate`] (and, for the
//! two previous formats, [`Settings::read_canonical`] through [`lift_previous`]); this module reads the
//! current one.

use busbar_plugin_abi::fail::{refused, Fail};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::exchange::webhook::Webhooks;
use crate::observations::native_request::NativeConfig;
use crate::pools::{self, Block};

/// The settings format this plane writes and reads as current.
pub const FORMAT: u64 = 4;

/// The global output-token default when the settings name none.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;
/// The effort → thinking-budget table when the settings name none (minimal, low, medium, high).
pub const DEFAULT_REASONING_BUDGETS: [u32; 4] = [1024, 4096, 8192, 16384];

/// The JSON Schema of the instance's settings (D_SCHEMA): the canonical bag, and every older shape
/// `open` converts (a 1.5.5 bag carries no `format`; its `models`, `limits` and `pools` move into the
/// block, its `providers` are core's).
pub const SCHEMA: &str = include_str!("settings.schema.json");

/// The members of a format-2 or format-3 bag (the plane's own sections, `limits` at the top).
const PREVIOUS_MEMBERS: &[&str] = &["format", "limits", "webhooks", "interactions", "discovery"];

/// One opened instance's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The output-token default a request that names none is written with.
    pub default_max_tokens: u32,
    /// The effort → thinking-budget table (minimal, low, medium, high).
    pub reasoning_budgets: [u32; 4],
    /// The largest request body a translation writes, when the operator capped it.
    pub request_body_max_bytes: Option<usize>,
    /// The webhook receivers this instance serves.
    pub webhooks: Webhooks,
    /// The models this instance serves native Interactions for (none enables nothing).
    pub native: NativeConfig,
    /// The qualified discovery profiles projected over authorized names.
    pub(crate) discovery: crate::discovery::Discovery,
    /// The plane's root block (`pools:`), read and judged.
    pub(crate) pools: Block,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_max_tokens: DEFAULT_MAX_TOKENS,
            reasoning_budgets: DEFAULT_REASONING_BUDGETS,
            request_body_max_bytes: None,
            webhooks: Webhooks::default(),
            native: NativeConfig::default(),
            discovery: crate::discovery::Discovery::default(),
            pools: Block::default(),
        }
    }
}

/// The `limits` member of the block: the request-shaping defaults.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    #[serde(default)]
    pub default_max_tokens: Option<u32>,
    #[serde(default)]
    pub reasoning_effort_budgets: Option<Budgets>,
    #[serde(default)]
    pub request_body_max_bytes: Option<usize>,
}

/// The effort → thinking-budget table, each effort optional.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Budgets {
    #[serde(default)]
    pub minimal: Option<u32>,
    #[serde(default)]
    pub low: Option<u32>,
    #[serde(default)]
    pub medium: Option<u32>,
    #[serde(default)]
    pub high: Option<u32>,
}

/// The canonical bag, as read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Canonical {
    #[serde(rename = "format")]
    _format: u64,
    #[serde(default)]
    pools: Option<Value>,
    #[serde(default)]
    webhooks: Option<Webhooks>,
    #[serde(default)]
    interactions: Option<NativeConfig>,
    #[serde(default)]
    discovery: crate::discovery::Discovery,
}

/// A refusal of the instance's settings, naming what does not read.
pub(crate) fn config_refusal(why: impl std::fmt::Display) -> Fail {
    Fail::refused_because(
        refused::R_CONFIG,
        format!("the llm plane's settings do not read: {why}"),
    )
}

/// A format-2 or format-3 bag (`limits` at the top, no block) as the current shape: `limits` moves into
/// the block, every other member stays. A member those formats did not have is refused.
pub(crate) fn lift_previous(value: Value) -> Result<Value, Fail> {
    let Value::Object(mut object) = value else {
        return Err(config_refusal("expected one JSON object"));
    };
    if let Some(unknown) = object
        .keys()
        .find(|key| !PREVIOUS_MEMBERS.contains(&key.as_str()))
    {
        return Err(config_refusal(format_args!("unknown field `{unknown}`")));
    }
    let mut block = Map::new();
    if let Some(limits) = object.remove(pools::LIMITS).filter(|l| !l.is_null()) {
        block.insert(pools::LIMITS.into(), limits);
    }
    object.insert(pools::ROOT_TERM.into(), Value::Object(block));
    object.insert("format".into(), json!(FORMAT));
    Ok(Value::Object(object))
}

impl Settings {
    /// Read a canonical bag (one JSON object with `format` = [`FORMAT`]); a format-2 or format-3 bag is
    /// read as its current shape ([`lift_previous`]).
    pub fn read_canonical(value: Value) -> Result<Settings, Fail> {
        let value = if value.get("format").and_then(Value::as_u64) == Some(FORMAT) {
            value
        } else {
            lift_previous(value)?
        };
        let mut canonical: Canonical = serde_json::from_value(value).map_err(config_refusal)?;
        let (block, limits) = Block::read(canonical.pools.unwrap_or(Value::Null))?;
        let native = canonical.interactions.unwrap_or_default();
        native.validate_shape().map_err(config_refusal)?;
        canonical.discovery.codex.admit()?;
        Ok(Settings {
            default_max_tokens: limits.default_max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_budgets: pools::resolve_budgets(
                limits.reasoning_effort_budgets.unwrap_or_default(),
            ),
            request_body_max_bytes: limits.request_body_max_bytes,
            webhooks: canonical.webhooks.unwrap_or_default(),
            native,
            discovery: canonical.discovery,
            pools: block,
        })
    }

    /// The canonical bag of these settings: every member written, `limits` resolved inside the block, so
    /// a re-read is a fixed point.
    #[must_use]
    pub fn canonical(&self) -> Value {
        let [minimal, low, medium, high] = self.reasoning_budgets;
        let mut limits = json!({
            "default_max_tokens": self.default_max_tokens,
            "reasoning_effort_budgets": {"minimal": minimal, "low": low, "medium": medium, "high": high},
        });
        if let (Some(cap), Some(object)) = (self.request_body_max_bytes, limits.as_object_mut()) {
            object.insert("request_body_max_bytes".into(), json!(cap));
        }
        json!({
            "format": FORMAT,
            "pools": self.pools.canonical(limits),
            "webhooks": {"openai_responses": self.webhooks.openai_responses},
            "interactions": self.native,
            "discovery": self.discovery,
        })
    }

    /// The translation cap this instance enforces, in bytes.
    #[must_use]
    pub fn translate_cap(&self) -> usize {
        self.request_body_max_bytes
            .unwrap_or(crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_bag_reads_back_to_the_same_settings() {
        let settings = Settings {
            default_max_tokens: 2048,
            reasoning_budgets: [1, 2, 3, 4],
            request_body_max_bytes: Some(1024),
            webhooks: Webhooks {
                openai_responses: true,
            },
            native: NativeConfig::default(),
            discovery: crate::discovery::Discovery::default(),
            pools: Block::default(),
        };
        let again = Settings::read_canonical(settings.canonical()).unwrap();
        assert_eq!(again, settings);
        assert_eq!(again.canonical(), settings.canonical());
    }

    /// ROOT-TERM-CUT G1: core hands the plane its `pools:` block AS the bag (no wrapper member): the
    /// plane's own settings (`format`, `webhooks`, `interactions`, `discovery`) are keys of the block
    /// beside `models`, `limits` and the pools, and the block reads as the instance's settings.
    #[test]
    fn a_block_handed_as_the_bag_reads() {
        let block = json!({
            "format": 5,
            "models": {"claude": {"provider": "anthropic"}},
            "limits": {"default_max_tokens": 2048},
            "webhooks": {"openai_responses": true},
            "interactions": {"models": {}},
            "discovery": {"codex": {"version": 1, "profiles": []}},
            "smart": {"members": ["claude"]}
        });
        let settled = crate::migrate::settle(&serde_json::to_vec(&block).unwrap())
            .expect("the block reads as the bag");
        assert!(
            settled.write_back.is_none(),
            "a current block is not written back"
        );
        let settings = settled.settings;
        assert_eq!(settings.default_max_tokens, 2048);
        assert!(settings.webhooks.openai_responses);
        assert!(settings.pools.models.contains_key("claude"));
        assert_eq!(
            settings.pools.pools_view(),
            json!({"pools": {"smart": {"members": ["claude"]}}}),
            "the plane's own settings are no pools"
        );
        let canonical = settings.canonical();
        assert_eq!(canonical["format"], json!(5));
        for key in ["models", "webhooks", "interactions", "discovery", "smart"] {
            assert_eq!(canonical[key], block[key], "{key}");
        }
        assert_eq!(canonical["limits"]["default_max_tokens"], json!(2048));
        assert_eq!(canonical.get("pools"), None, "no wrapper member");
        let again = crate::migrate::settle(&serde_json::to_vec(&canonical).unwrap()).unwrap();
        assert!(again.write_back.is_none());
        assert_eq!(again.settings, settings);
    }

    #[test]
    fn a_canonical_bag_with_an_unknown_member_is_refused() {
        let refused = Settings::read_canonical(json!({"format": 2, "pools": {}})).unwrap_err();
        assert_eq!(refused.code(), refused::R_CONFIG);
    }

    #[test]
    fn the_defaults_are_the_1_5_5_defaults() {
        let settings = Settings::read_canonical(json!({"format": 2})).unwrap();
        assert_eq!(settings.default_max_tokens, 4096);
        assert_eq!(settings.reasoning_budgets, [1024, 4096, 8192, 16384]);
        assert_eq!(
            settings.translate_cap(),
            crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT
        );
        assert!(!settings.webhooks.openai_responses);
        assert!(settings.native.models.is_empty());
    }
}
