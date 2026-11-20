// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S OWN MIGRATION (IF §7.2, §12.10 item 2, round 31; MIGRATE-ON-BOOT P6/M3): `open` and
//! `check` hand every bag here, on every load path (boot, reload, admin install), and this module alone
//! knows the older shapes. It is keyed on the bag's own marker, `format`:
//!
//! - `format` = [`FORMAT`] (current): read as it is; nothing is written back (one marker read).
//! - `format` = 3: `limits` moves into the plane's `pools:` block ([`crate::pools`], ARCH D1b).
//! - `format` = 2: validate the previous shape, preserve its fields, add empty Codex discovery and move
//!   `limits` into the block.
//! - no `format` (the 1.5.5 shape): the settings the old door was opened with, `{pools, providers,
//!   models, limits, webhooks, interactions}`. The plane owns its root term `pools:` now (ARCH D1), so
//!   `pools`, `models` and the plane's three `limits` keys (`default_max_tokens`,
//!   `reasoning_effort_budgets`, `request_body_max_bytes`) are KEPT, together, in the block: the pools as
//!   its pool entries, `models` and `limits` as its two reserved keys. `providers` is core's connection
//!   library (ARCH D2) and is not the plane's; the other `limits` keys were core's. `webhooks` and
//!   `interactions` were the plane's own sections and are kept as they were. The plane answers no
//!   CORE_CFG, no destination and no credential need (WBS r11 (c), round 18). The canonical bag is written
//!   back through `Open::settled`.
//! - `format` > [`FORMAT`]: REFUSED R_VERSION, text starting `NEWER`; any other `format`: REFUSED
//!   R_VERSION. Nothing is written then.
//!
//! The plane holds no data of its own (its records are core's), so there is nothing else to convert.

use busbar_plugin_abi::fail::{refused, Fail};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::exchange::webhook::Webhooks;
use crate::observations::native_request::NativeConfig;
use crate::pools::{LIMITS, MODELS, ROOT_TERM};
use crate::settings::{config_refusal, Settings, FORMAT};

/// What `open` answers for a bag: the settings it serves with, and the canonical bag to write back when
/// the one it was given was older (`None` = the bag was current, nothing is written).
#[derive(Debug)]
pub struct Settled {
    /// The settings the instance serves with.
    pub settings: Settings,
    /// The canonical bag, when the given one was older.
    pub write_back: Option<Vec<u8>>,
}

/// The 1.5.5 bag: the sections the old door read, each optional. Any other member (core's `providers`, a
/// section the old door ignored) is not the plane's and is left behind.
#[derive(Deserialize)]
struct Bag155 {
    #[serde(default)]
    pools: Option<Map<String, Value>>,
    #[serde(default)]
    models: Option<Value>,
    #[serde(default)]
    limits: Option<Limits155>,
    #[serde(default)]
    webhooks: Option<Webhooks>,
    #[serde(default)]
    interactions: Option<NativeConfig>,
}

/// The 1.5.5 `limits` section: core's section, of which this plane read three keys (the rest were core's
/// and stay there).
#[derive(Deserialize)]
struct Limits155 {
    #[serde(default)]
    default_max_tokens: Option<u32>,
    #[serde(default)]
    reasoning_effort_budgets: Option<Budgets155>,
    #[serde(default)]
    request_body_max_bytes: Option<usize>,
}

/// The 1.5.5 budget table: unknown efforts were ignored.
#[derive(Clone, Copy, Deserialize)]
struct Budgets155 {
    #[serde(default)]
    minimal: Option<u32>,
    #[serde(default)]
    low: Option<u32>,
    #[serde(default)]
    medium: Option<u32>,
    #[serde(default)]
    high: Option<u32>,
}

/// Settle `bag` (the bound settings as JSON bytes; empty = no settings): the settings this instance serves
/// with and, for an older bag, the canonical bag to write back.
pub fn settle(bag: &[u8]) -> Result<Settled, Fail> {
    if bag.iter().all(u8::is_ascii_whitespace) {
        return Ok(Settled {
            settings: Settings::default(),
            write_back: None,
        });
    }
    let value: Value = serde_json::from_slice(bag).map_err(config_refusal)?;
    let Some(object) = value.as_object() else {
        return Err(config_refusal("expected one JSON object"));
    };
    match object.get("format") {
        None => convert_155(value),
        Some(Value::Number(n)) if n.as_u64() == Some(FORMAT) => Ok(Settled {
            settings: Settings::read_canonical(value)?,
            write_back: None,
        }),
        Some(Value::Number(n)) if matches!(n.as_u64(), Some(2 | 3)) => {
            // Validate precisely the previous shape before adding the empty discovery default.
            if n.as_u64() == Some(2) && object.contains_key("discovery") {
                return Err(config_refusal(
                    "format 2 does not contain discovery settings",
                ));
            }
            written_back(Settings::read_canonical(value)?)
        }
        Some(Value::Number(n)) if n.as_u64().is_some_and(|f| f > FORMAT) => {
            Err(Fail::refused_because(
                refused::R_VERSION,
                "NEWER: the llm plane's settings are in a format newer than this plugin reads; \
                 upgrade the plugin or restore the settings this version wrote",
            ))
        }
        Some(_) => Err(Fail::refused_because(
            refused::R_VERSION,
            "the llm plane's settings name a `format` this plugin does not read",
        )),
    }
}

/// Settings read from an older bag, with their canonical bag to write back.
fn written_back(settings: Settings) -> Result<Settled, Fail> {
    let write_back = serde_json::to_vec(&settings.canonical()).map_err(config_refusal)?;
    Ok(Settled {
        settings,
        write_back: Some(write_back),
    })
}

/// The 1.5.5 bag converted (see the module doc).
fn convert_155(value: Value) -> Result<Settled, Fail> {
    let bag: Bag155 = serde_json::from_value(value).map_err(config_refusal)?;
    let mut block = bag.pools.unwrap_or_default();
    for reserved in [MODELS, LIMITS] {
        if block.contains_key(reserved) {
            return Err(config_refusal(format_args!(
                "a 1.5.5 pool is named `{reserved}`, which is a reserved key of the `{ROOT_TERM}:` block \
                 now; rename the pool"
            )));
        }
    }
    if let Some(models) = bag.models.filter(|m| !m.is_null()) {
        block.insert(MODELS.into(), models);
    }
    if let Some(l) = bag.limits {
        let mut limits = Map::new();
        if let Some(n) = l.default_max_tokens {
            limits.insert("default_max_tokens".into(), json!(n));
        }
        if let Some(b) = l.reasoning_effort_budgets {
            let mut budgets = Map::new();
            for (effort, value) in [
                ("minimal", b.minimal),
                ("low", b.low),
                ("medium", b.medium),
                ("high", b.high),
            ] {
                if let Some(value) = value {
                    budgets.insert(effort.into(), json!(value));
                }
            }
            limits.insert("reasoning_effort_budgets".into(), Value::Object(budgets));
        }
        if let Some(cap) = l.request_body_max_bytes {
            limits.insert("request_body_max_bytes".into(), json!(cap));
        }
        block.insert(LIMITS.into(), Value::Object(limits));
    }
    let webhooks = bag.webhooks.unwrap_or_default();
    let mut current = Map::new();
    current.insert("format".into(), json!(FORMAT));
    current.insert(ROOT_TERM.into(), Value::Object(block));
    current.insert(
        "webhooks".into(),
        json!({"openai_responses": webhooks.openai_responses}),
    );
    current.insert(
        "interactions".into(),
        serde_json::to_value(bag.interactions.unwrap_or_default()).map_err(config_refusal)?,
    );
    written_back(Settings::read_canonical(Value::Object(current))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settle_json(bag: &Value) -> Result<Settled, Fail> {
        settle(&serde_json::to_vec(bag).unwrap())
    }

    /// A 1.5.5 bag converts to the canonical one: `pools`, `models` and the plane's `limits` keys kept
    /// together in the `pools:` block, core's `providers` and other `limits` keys left behind.
    #[test]
    fn a_1_5_5_bag_converts_to_the_canonical_bag() {
        let settled = settle_json(&json!({
            "pools": {"fast": {"members": ["haiku"]}},
            "providers": {"anthropic": {"protocol": "anthropic", "api_key": {"env": "K"}}},
            "models": {"haiku": {"provider": "anthropic"}},
            "limits": {"default_max_tokens": 2048, "request_body_max_bytes": 1024,
                       "reasoning_effort_budgets": {"low": 2048}, "max_inflight": 9},
            "webhooks": {"openai_responses": true}
        }))
        .unwrap();
        let written: Value =
            serde_json::from_slice(settled.write_back.as_deref().unwrap()).unwrap();
        assert_eq!(
            written,
            json!({
                "format": 4,
                "pools": {
                    "fast": {"members": ["haiku"]},
                    "models": {"haiku": {"provider": "anthropic"}},
                    "limits": {"default_max_tokens": 2048, "request_body_max_bytes": 1024,
                               "reasoning_effort_budgets": {"minimal": 1024, "low": 2048, "medium": 8192, "high": 16384}}
                },
                "webhooks": {"openai_responses": true},
                "interactions": {"models": {}},
                "discovery": {"codex": {"version": 1, "profiles": []}}
            })
        );
        assert_eq!(settled.settings.default_max_tokens, 2048);
        assert!(settled.settings.webhooks.openai_responses);
    }

    /// WBS r11 (c), round 18: the conversion names no other plugin, raises no credential or destination
    /// need, answers no CORE_CFG and reads no `SOURCE_DOCUMENTS`: a `jwt-bearer` provider, a private
    /// provider host and the source documents all convert to the same canonical bag as none at all.
    #[test]
    fn the_conversion_carries_nothing_of_core_s_own() {
        let bare = settle_json(&json!({})).unwrap().write_back.unwrap();
        for bag in [
            json!({"providers": {"jwt": {"auth": "jwt-bearer", "api_key": {"env": "K"}}}}),
            json!({"providers": {"local": {"base_url": "http://ollama.internal:11434"}}}),
            json!({"providers": {"p": {"api_key": {"env": "K"}}},
                   "SOURCE_DOCUMENTS": {"providers": {"authored": {}, "catalog": null}}}),
        ] {
            assert_eq!(
                settle_json(&bag).unwrap().write_back.unwrap(),
                bare,
                "{bag}"
            );
        }
    }

    /// The canonical bag is a fixed point: it reads with nothing written back.
    #[test]
    fn the_canonical_bag_opens_with_nothing_to_write_back() {
        let first = settle_json(&json!({"limits": {"default_max_tokens": 7}})).unwrap();
        let canonical = first.write_back.unwrap();
        let again = settle(&canonical).unwrap();
        assert!(again.write_back.is_none());
        assert_eq!(again.settings, first.settings);
    }

    #[test]
    fn an_empty_bag_opens_with_the_defaults_and_nothing_to_write() {
        let settled = settle(b"").unwrap();
        assert!(settled.write_back.is_none());
        assert_eq!(settled.settings, Settings::default());
    }

    #[test]
    fn a_newer_format_is_refused_newer_and_an_unknown_one_unsupported() {
        let newer = settle_json(&json!({"format": 5})).unwrap_err();
        assert_eq!(newer.code(), refused::R_VERSION);
        assert!(newer.text().starts_with("NEWER"));
        for format in [json!(1), json!("2"), json!(-1), json!(2.5)] {
            let refused = settle_json(&json!({ "format": format })).unwrap_err();
            assert_eq!(refused.code(), refused::R_VERSION, "{format}");
            assert!(!refused.text().starts_with("NEWER"), "{format}");
        }
    }

    #[test]
    fn a_bag_that_does_not_read_is_refused_config() {
        for bag in [&b"[]"[..], b"null", b"{", b"\xff"] {
            assert_eq!(settle(bag).unwrap_err().code(), refused::R_CONFIG);
        }
        let bad = settle_json(&json!({"webhooks": {"openai_responses": "yes"}})).unwrap_err();
        assert_eq!(bad.code(), refused::R_CONFIG);
        let bad = settle_json(&json!({"interactions": {"models": {"m": {
            "account_namespace": "", "pricing_modes": ["standard"]}}}}))
        .unwrap_err();
        assert_eq!(bad.code(), refused::R_CONFIG);
    }
}

#[cfg(test)]
mod discovery_migration_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_two_preserves_its_fields_and_adds_empty_discovery_once() {
        let old = json!({"format":2,"limits":{"default_max_tokens":23,"request_body_max_bytes":999,
            "reasoning_effort_budgets":{"low":2048}},"webhooks":{"openai_responses":true},
            "interactions":{"models":{"entry":{"account_namespace":"acct","pricing_modes":["standard"]}}}});
        let migrated = settle(&serde_json::to_vec(&old).unwrap()).unwrap();
        let canonical = migrated.write_back.as_ref().expect("format 2 migrates");
        let value: Value = serde_json::from_slice(canonical).unwrap();
        assert_eq!(value["format"], 4);
        assert_eq!(
            value["discovery"],
            json!({"codex":{"version":1,"profiles":[]}})
        );
        assert_eq!(value["interactions"], old["interactions"]);
        assert_eq!(value["webhooks"], old["webhooks"]);
        assert_eq!(value["pools"]["limits"]["default_max_tokens"], 23);
        assert_eq!(value["pools"]["limits"]["request_body_max_bytes"], 999);
        assert_eq!(
            value["pools"]["limits"]["reasoning_effort_budgets"]["low"],
            2048
        );
        let again = settle(canonical).unwrap();
        assert!(again.write_back.is_none());
        assert_eq!(migrated.settings, again.settings);
        let error = settle(br#"{"format":2,"discovery":{}}"#).unwrap_err();
        assert_eq!(error.code(), refused::R_CONFIG);
    }
}
