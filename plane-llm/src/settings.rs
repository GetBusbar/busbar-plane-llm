// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE INSTANCE'S OWN SETTINGS (MIN-3): what an llm plane instance is opened with, in its current
//! (canonical) shape. The plane owns one root config term, `pools:` ([`crate::pools`], ARCH D1), and its
//! settings bag IS that block (ROOT-TERM-CUT G1): core hands the block as the operator wrote it under
//! `pools:`, less the words core lifts off every plane block, and every pointer the plane declares is
//! relative to it. The plane reads and judges the block (its `models`, its `limits` and its pools).
//! Providers and credentials are core's connection library; the plane reads a member's dialect, wire
//! model, base path and plane-owned provider keys from each attempt's `Target` ([`crate::plane::lane`]).
//! The plane's other own settings are keys of the same block: the bag's marker `format`, the webhook
//! receivers it serves, the models it serves native Interactions for and its discovery profiles.
//!
//! The canonical bag (the block):
//!
//! ```json
//! {"format": 5,
//!  "models": {"claude": {"provider": "anthropic"}},
//!  "limits": {"default_max_tokens": 4096,
//!             "reasoning_effort_budgets": {"minimal": 1024, "low": 4096, "medium": 8192, "high": 16384},
//!             "request_body_max_bytes": 33554432},
//!  "smart": {"members": ["claude"]},
//!  "webhooks": {"openai_responses": false},
//!  "interactions": {"models": {"<model>": {"account_namespace": "acct", "pricing_modes": ["standard"]}}},
//!  "discovery": {"codex": {"version": 1, "profiles": []}},
//!  "default_models": {"moderations": "claude", "images_generations": "claude", "responses": "smart"}}
//! ```
//!
//! Every key is optional. Older shapes are converted by [`crate::migrate`]; this module reads the
//! current one.

use busbar_plugin_abi::fail::{refused, Fail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::exchange::webhook::Webhooks;
use crate::observations::native_request::NativeConfig;
use crate::pools::{self, Block};

/// The settings format this plane writes and reads as current.
pub const FORMAT: u64 = 5;

/// The global output-token default when the settings name none.
pub const DEFAULT_MAX_TOKENS: u32 = 4096;
/// The effort → thinking-budget table when the settings name none (minimal, low, medium, high).
pub const DEFAULT_REASONING_BUDGETS: [u32; 4] = [1024, 4096, 8192, 16384];

/// The JSON Schema of the instance's settings (D_SCHEMA): the canonical block, and every older shape
/// `open` converts (the block as core hands it from a 1.5.5 config carries no `format`; formats 4, 3
/// and 2 are the plane's earlier bags).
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
    /// The operator's default model per model-optional operation (none configured = none applied).
    pub default_models: DefaultModels,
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
            default_models: DefaultModels::default(),
            pools: Block::default(),
        }
    }
}

/// The `default_models` member of the block: for each operation whose OpenAI specification makes the
/// body's `model` optional (`POST /v1/moderations`, `POST /v1/images/generations`, `POST
/// /v1/responses`), the model or pool of this block a request whose JSON body has no `model` member is
/// routed to, exactly as if the body had named it (core's grant, admission, walk and pricing all judge
/// that name). An operation left unset keeps the refusal `Missing required parameter: 'model'.`: the
/// plane never chooses a model the operator did not name, and no other operation takes a default.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DefaultModels {
    /// `POST /v1/moderations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderations: Option<String>,
    /// `POST /v1/images/generations`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images_generations: Option<String>,
    /// `POST /v1/responses`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses: Option<String>,
}

impl DefaultModels {
    /// The default for the plane route `route` (a [`crate::describe::id`]), when the operator
    /// configured one for it.
    #[must_use]
    pub fn for_route(&self, route: u32) -> Option<&str> {
        use crate::describe::id;
        match route {
            id::MODERATIONS => self.moderations.as_deref(),
            id::IMAGES => self.images_generations.as_deref(),
            id::RESPONSES => self.responses.as_deref(),
            _ => None,
        }
    }

    /// Every configured default, as `(operation key, name)`.
    fn named(&self) -> impl Iterator<Item = (&'static str, &str)> + '_ {
        [
            ("moderations", &self.moderations),
            ("images_generations", &self.images_generations),
            ("responses", &self.responses),
        ]
        .into_iter()
        .filter_map(|(operation, name)| name.as_deref().map(|name| (operation, name)))
    }

    /// Each default must name a model or a pool of the block: a name nothing serves is refused at load,
    /// never discovered on the first model-less request.
    fn judge(&self, block: &Block) -> Result<(), Fail> {
        for (operation, name) in self.named() {
            let served =
                block.models.contains_key(name) || block.raw.get(name).is_some_and(pools::is_pool);
            if !served {
                return Err(config_refusal(format_args!(
                    "`{}.{operation}` names '{name}', which is no model or pool of the `{}:` block; \
                     name one of them, or remove the entry to keep refusing a request that names no \
                     model",
                    pools::DEFAULT_MODELS,
                    pools::ROOT_TERM
                )));
            }
        }
        Ok(())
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

/// A refusal of the instance's settings, naming what does not read.
pub(crate) fn config_refusal(why: impl std::fmt::Display) -> Fail {
    Fail::refused_because(
        refused::R_CONFIG,
        format!("the llm plane's settings do not read: {why}"),
    )
}

/// Take the plane's own setting `key` off the block and read it (`None` = not written).
fn own<T: DeserializeOwned>(block: &mut Map<String, Value>, key: &str) -> Result<Option<T>, Fail> {
    block
        .remove(key)
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|why| config_refusal(format_args!("`{key}`: {why}")))
        })
        .transpose()
}

impl Settings {
    /// Read the current block, the bag core hands (`format`, when written, is [`FORMAT`]): the plane's
    /// own settings are taken off it, the rest is read and judged as the block ([`Block::read`]).
    pub fn read(block: Value) -> Result<Settings, Fail> {
        let Value::Object(mut block) = block else {
            return Err(pools::not_a_map());
        };
        if let Some(format) = block.remove(pools::FORMAT_KEY) {
            if format.as_u64() != Some(FORMAT) {
                return Err(config_refusal(format_args!(
                    "`{}` must be {FORMAT}",
                    pools::FORMAT_KEY
                )));
            }
        }
        let webhooks = own::<Option<Webhooks>>(&mut block, pools::WEBHOOKS)?
            .flatten()
            .unwrap_or_default();
        let native = own::<Option<NativeConfig>>(&mut block, pools::INTERACTIONS)?
            .flatten()
            .unwrap_or_default();
        let mut discovery =
            own::<crate::discovery::Discovery>(&mut block, pools::DISCOVERY)?.unwrap_or_default();
        let default_models = own::<Option<DefaultModels>>(&mut block, pools::DEFAULT_MODELS)?
            .flatten()
            .unwrap_or_default();
        let (block, limits) = Block::read(block)?;
        native.validate_shape().map_err(config_refusal)?;
        discovery.codex.admit()?;
        default_models.judge(&block)?;
        Ok(Settings {
            default_max_tokens: limits.default_max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_budgets: pools::resolve_budgets(
                limits.reasoning_effort_budgets.unwrap_or_default(),
            ),
            request_body_max_bytes: limits.request_body_max_bytes,
            webhooks,
            native,
            discovery,
            default_models,
            pools: block,
        })
    }

    /// The canonical bag of these settings, the block: every key written, `limits` resolved, so a re-read
    /// is a fixed point.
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
        let mut block = self.pools.canonical(limits);
        block.insert(pools::FORMAT_KEY.into(), json!(FORMAT));
        block.insert(
            pools::WEBHOOKS.into(),
            json!({"openai_responses": self.webhooks.openai_responses}),
        );
        block.insert(pools::INTERACTIONS.into(), json!(self.native));
        block.insert(pools::DISCOVERY.into(), json!(self.discovery));
        if self.default_models != DefaultModels::default() {
            block.insert(pools::DEFAULT_MODELS.into(), json!(self.default_models));
        }
        Value::Object(block)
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
            default_models: DefaultModels::default(),
            pools: Block::default(),
        };
        let again = Settings::read(settings.canonical()).unwrap();
        assert_eq!(again, settings);
        assert_eq!(again.canonical(), settings.canonical());
        assert_eq!(
            settings.canonical().get(pools::DEFAULT_MODELS),
            None,
            "no default configured, none written"
        );
    }

    /// CF8-LLM-MODEL-OPTIONAL: `default_models` names, per model-optional operation, a model or a pool
    /// of the block; it reads, maps each plane route to its own default only, and writes back whole.
    #[test]
    fn default_models_read_map_their_routes_and_write_back() {
        use crate::describe::id;
        let block = json!({
            "format": 5,
            "models": {"mod": {"provider": "oa"}, "img": {"provider": "oa"}},
            "smart": {"members": ["img"]},
            "default_models": {"moderations": "mod", "images_generations": "img", "responses": "smart"}
        });
        let settings = Settings::read(block.clone()).expect("the defaults read");
        let defaults = &settings.default_models;
        assert_eq!(defaults.for_route(id::MODERATIONS), Some("mod"));
        assert_eq!(defaults.for_route(id::IMAGES), Some("img"));
        assert_eq!(defaults.for_route(id::RESPONSES), Some("smart"));
        for route in [
            id::CHAT,
            id::MESSAGES,
            id::EMBEDDINGS,
            id::TRANSCRIPTIONS,
            id::COHERE,
        ] {
            assert_eq!(
                defaults.for_route(route),
                None,
                "route {route} takes no default"
            );
        }
        assert_eq!(
            settings.pools.pools_view(),
            json!({"pools": {"smart": {"members": ["img"]}}}),
            "`default_models` is no pool"
        );
        let canonical = settings.canonical();
        assert_eq!(
            canonical[pools::DEFAULT_MODELS],
            block[pools::DEFAULT_MODELS]
        );
        assert_eq!(Settings::read(canonical).unwrap(), settings);

        let unset = Settings::read(json!({"format": 5, "models": {"mod": {"provider": "oa"}}}))
            .expect("no defaults read");
        assert_eq!(unset.default_models, DefaultModels::default());
        for route in [id::MODERATIONS, id::IMAGES, id::RESPONSES] {
            assert_eq!(
                unset.default_models.for_route(route),
                None,
                "never invented"
            );
        }
    }

    /// A default that names nothing the block serves, an operation the specification does not make
    /// model-optional, or a default that is no name is refused at load (R_CONFIG), naming the entry.
    #[test]
    fn a_default_model_nothing_serves_or_an_operation_without_one_is_refused() {
        for (defaults, names) in [
            (json!({"moderations": "missing"}), "missing"),
            (json!({"responses": ""}), "responses"),
            (json!({"chat": "mod"}), "chat"),
            (json!({"embeddings": "mod"}), "embeddings"),
            (json!({"moderations": 7}), "default_models"),
        ] {
            let refused = Settings::read(json!({
                "format": 5,
                "models": {"mod": {"provider": "oa"}},
                "default_models": defaults
            }))
            .expect_err("refused");
            assert_eq!(refused.code(), refused::R_CONFIG, "{defaults}");
            assert!(
                refused.text().contains(names),
                "{defaults}: {}",
                refused.text()
            );
        }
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
        assert_eq!(Settings::read(block).unwrap(), settings);
    }

    #[test]
    fn a_canonical_bag_with_an_unknown_member_is_refused() {
        let refused = crate::migrate::settle(br#"{"format": 2, "pools": {}}"#).unwrap_err();
        assert_eq!(refused.code(), refused::R_CONFIG);
        let refused = Settings::read(json!({"format": 4})).unwrap_err();
        assert_eq!(
            refused.code(),
            refused::R_CONFIG,
            "a block of another format"
        );
        let refused = Settings::read(json!({"webhooks": {"openai_respones": true}})).unwrap_err();
        assert_eq!(refused.code(), refused::R_CONFIG);
        assert!(
            refused.text().contains("openai_respones"),
            "{}",
            refused.text()
        );
    }

    #[test]
    fn the_defaults_are_the_1_5_5_defaults() {
        for settings in [
            Settings::read(json!({})).unwrap(),
            crate::migrate::settle(br#"{"format": 2}"#)
                .unwrap()
                .settings,
        ] {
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
}
