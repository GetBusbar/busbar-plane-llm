// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE INSTANCE'S OWN SETTINGS (MIN-3): what an llm plane instance is opened with, in its current
//! (canonical) shape. Pools, providers, models and credentials are core's configuration; the plane reads a
//! member's dialect, wire model, base path and plane-owned provider keys from each attempt's `Target`
//! ([`crate::plane::lane`]). What is left is the plane's own: the request-shaping defaults it applies when a
//! request names none, the webhook receivers it serves and the models it serves native Interactions for.
//!
//! The canonical bag:
//!
//! ```json
//! {"format": 3,
//!  "limits": {"default_max_tokens": 4096,
//!             "reasoning_effort_budgets": {"minimal": 1024, "low": 4096, "medium": 8192, "high": 16384},
//!             "request_body_max_bytes": 33554432},
//!  "webhooks": {"openai_responses": false},
//!  "interactions": {"models": {"<model>": {"account_namespace": "acct", "pricing_modes": ["standard"]}}}}
//! ```
//!
//! Every member but `format` is optional. Older shapes are converted by [`crate::migrate`], the only
//! place that knows them; this module reads the current one.

use busbar_plugin_abi::fail::{refused, Fail};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::exchange::webhook::Webhooks;
use crate::observations::native_request::NativeConfig;

/// The settings format this plane writes and reads as current.
pub const FORMAT: u64 = 3;

/// The global output-token default when the settings name none.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;
/// The effort → thinking-budget table when the settings name none (minimal, low, medium, high).
pub const DEFAULT_REASONING_BUDGETS: [u32; 4] = [1024, 4096, 8192, 16384];

/// The JSON Schema of the instance's settings (D_SCHEMA): the canonical bag, and every older shape
/// `open` converts (a 1.5.5 bag carries no `format` and may still hold core's sections, which the
/// conversion drops).
pub const SCHEMA: &str = include_str!("settings.schema.json");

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
        }
    }
}

/// The `limits` member: the request-shaping defaults.
#[derive(Clone, Debug, Default, Deserialize)]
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
#[derive(Clone, Copy, Debug, Default, Deserialize)]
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
    limits: Option<Limits>,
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

impl Settings {
    /// Read a canonical bag (one JSON object with `format` = [`FORMAT`]).
    pub fn read_canonical(value: Value) -> Result<Settings, Fail> {
        let canonical: Canonical = serde_json::from_value(value).map_err(config_refusal)?;
        let mut settings = Settings::of_parts(
            canonical.limits.unwrap_or_default(),
            canonical.webhooks.unwrap_or_default(),
            canonical.interactions.unwrap_or_default(),
        );
        settings.native.validate_shape().map_err(config_refusal)?;
        settings.discovery = canonical.discovery;
        settings.discovery.codex.admit()?;
        Ok(settings)
    }

    /// The settings from their parts, defaults filled in.
    pub(crate) fn of_parts(limits: Limits, webhooks: Webhooks, native: NativeConfig) -> Settings {
        let budgets = limits.reasoning_effort_budgets.unwrap_or_default();
        let [minimal, low, medium, high] = DEFAULT_REASONING_BUDGETS;
        Settings {
            default_max_tokens: limits.default_max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_budgets: [
                budgets.minimal.unwrap_or(minimal),
                budgets.low.unwrap_or(low),
                budgets.medium.unwrap_or(medium),
                budgets.high.unwrap_or(high),
            ],
            request_body_max_bytes: limits.request_body_max_bytes,
            webhooks,
            native,
            discovery: crate::discovery::Discovery::default(),
        }
    }

    /// The canonical bag of these settings: every member written, so a re-read is a fixed point.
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
            "limits": limits,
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
        };
        let again = Settings::read_canonical(settings.canonical()).unwrap();
        assert_eq!(again, settings);
        assert_eq!(again.canonical(), settings.canonical());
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
