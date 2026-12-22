// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S OWN MIGRATION (IF §7.2, §12.10 item 2, round 31; MIGRATE-ON-BOOT P6/M3): `open` and
//! `check` hand every bag here, on every load path (boot, reload, admin install), and this module alone
//! knows the older shapes. The bag IS the plane's `pools:` block (ROOT-TERM-CUT G1), and it is keyed on
//! the block's own marker, `format`:
//!
//! - `format` = [`FORMAT`] (current): read as it is; nothing is written back (one marker read), unless a
//!   model restates its entry's protocol beside `provider:` (a 1.6-dev shape, below).
//! - on every path: a 1.6-dev `models.<m>.protocol` beside `provider:` in one of this plane's words is
//!   dropped with one report line (the dialect is the entry's; core refused a different word), and the
//!   block is written back.
//! - no `format`: the block as core hands it from a 1.5.5 config (core's migrate has moved the 1.5.5
//!   roots this plane adopts into it: `models`, the plane's `limits` keys, `rate_card`,
//!   `per_request_fee` as `fees.per_request`) or as an operator wrote it without a marker. It reads as the
//!   current block, every key kept as written, and the current block is written back through
//!   `Open::settled`. A 1.5.5 pool named like a key the plane reads itself in the block ([`BLOCK_WORDS`]:
//!   `models`, `limits` and the plane's own settings `format`, `webhooks`, `interactions`, `discovery`,
//!   `default_models`),
//!   told apart by being written as a pool (a `members` list), is renamed, never refused: `<name>_pool`
//!   (`<name>_pool_2`, ... when that is taken), keeping every word it was written with, with one report
//!   line ([`Settled::report`]). An effort word of `limits.reasoning_effort_budgets` other than the
//!   four the plane reads (1.5.5 ignored it) is dropped, with a report line.
//! - `format` = 4: the plane's `pools:` block under the bag's `pools` member, its other settings beside
//!   it. The block's keys become the bag's and the other settings join them; a pool of the block named
//!   `format`, `webhooks`, `interactions` or `discovery` is renamed as above.
//! - `format` = 3: `limits` at the top, no block: the bag is the block (`limits` is one of its keys).
//! - `format` = 2: as 3, validated as that shape (no discovery settings); empty Codex discovery is added.
//! - `format` > [`FORMAT`]: REFUSED R_VERSION, text starting `NEWER`; any other `format`: REFUSED
//!   R_VERSION. Nothing is written then.
//!
//! The plane answers no CORE_CFG, no destination and no credential need (WBS r11 (c), round 18): core's
//! words in the block are handed back untouched. The plane holds no data of its own (its records are
//! core's), so there is nothing else to convert.

use busbar_plugin_sdk::fail::{refused, Fail};
use serde_json::{json, Map, Value};

use crate::pools::{
    self, DEFAULT_MODELS, DISCOVERY, FORMAT_KEY, INTERACTIONS, LIMITS, MODELS, ROOT_TERM, WEBHOOKS,
};
use crate::settings::{config_refusal, Settings, FORMAT};

/// The keys of the block the plane reads itself: a 1.5.5 pool of one of these names is renamed.
const BLOCK_WORDS: &[&str] = &[
    MODELS,
    LIMITS,
    FORMAT_KEY,
    WEBHOOKS,
    INTERACTIONS,
    DISCOVERY,
    DEFAULT_MODELS,
];
/// The members of a format-4 bag (the block under `pools`).
const FORMAT_4_MEMBERS: &[&str] = &[FORMAT_KEY, ROOT_TERM, WEBHOOKS, INTERACTIONS, DISCOVERY];
/// The members of a format-2 or format-3 bag (`limits` at the top, no block).
const PREVIOUS_MEMBERS: &[&str] = &[FORMAT_KEY, LIMITS, WEBHOOKS, INTERACTIONS, DISCOVERY];
/// The `limits` key of the effort → thinking-budget table.
const BUDGETS: &str = "reasoning_effort_budgets";
/// The efforts the budget table names.
const EFFORTS: &[&str] = &["minimal", "low", "medium", "high"];
/// A pool's key of what core does when every member of it failed.
const ON_EXHAUSTED: &str = "on_exhausted";
/// The `on_exhausted` key naming the pool core walks next.
const FALLBACK_POOL: &str = "fallback_pool";

/// What `open` answers for a bag: the settings it serves with, and the canonical bag to write back when
/// the one it was given was older (`None` = the bag was current, nothing is written).
#[derive(Debug)]
pub struct Settled {
    /// The settings the instance serves with.
    pub settings: Settings,
    /// The canonical bag, when the given one was older.
    pub write_back: Option<Vec<u8>>,
    /// One line per change the conversion made that the operator must know of (a renamed pool).
    pub report: Vec<String>,
}

/// The bag's marker, as read.
enum Marker {
    /// No `format` (or a 1.5.5 pool named `format`): the block as core hands it.
    Block,
    /// A `format` number.
    Format(u64),
    /// A `format` that is no unsigned number.
    Unreadable,
}

/// Settle `bag` (the bound settings as JSON bytes; empty = no settings): the settings this instance serves
/// with and, for an older bag, the canonical bag to write back.
// The SDK ladder requires consecutive from -> from+1 rungs. Format 1 never shipped and
// is refused here; preserving this gap also preserves current-bag normalization.
pub fn settle(bag: &[u8]) -> Result<Settled, Fail> {
    if bag.iter().all(u8::is_ascii_whitespace) {
        return Ok(Settled {
            settings: Settings::default(),
            write_back: None,
            report: Vec::new(),
        });
    }
    let value: Value = serde_json::from_slice(bag).map_err(config_refusal)?;
    let Value::Object(object) = value else {
        return Err(config_refusal("expected one JSON object"));
    };
    let marker = match object.get(FORMAT_KEY) {
        None => Marker::Block,
        Some(entry) if pools::is_pool(entry) => Marker::Block,
        Some(entry) => entry.as_u64().map_or(Marker::Unreadable, Marker::Format),
    };
    match marker {
        Marker::Format(FORMAT) => {
            let mut object = object;
            let mut report = Vec::new();
            drop_restated_protocols(&mut object, &mut report);
            let settings = Settings::read(Value::Object(object))?;
            if report.is_empty() {
                Ok(Settled {
                    settings,
                    write_back: None,
                    report,
                })
            } else {
                written_back(settings, report)
            }
        }
        Marker::Block => from_block(object),
        Marker::Format(4) => from_format_4(object),
        Marker::Format(format @ (2 | 3)) => {
            // Validate precisely the previous shape before adding the empty discovery default.
            if format == 2 && object.contains_key(DISCOVERY) {
                return Err(config_refusal(
                    "format 2 does not contain discovery settings",
                ));
            }
            from_previous(object)
        }
        Marker::Format(format) if format > FORMAT => Err(Fail::refused_because(
            refused::R_VERSION,
            "NEWER: the llm plane's settings are in a format newer than this plugin reads; \
             upgrade the plugin or restore the settings this version wrote",
        )),
        Marker::Format(_) | Marker::Unreadable => Err(Fail::refused_because(
            refused::R_VERSION,
            "the llm plane's settings name a `format` this plugin does not read",
        )),
    }
}

/// Settings read from an older bag, with their canonical bag to write back.
fn written_back(settings: Settings, report: Vec<String>) -> Result<Settled, Fail> {
    let write_back = serde_json::to_vec(&settings.canonical()).map_err(config_refusal)?;
    Ok(Settled {
        settings,
        write_back: Some(write_back),
        report,
    })
}

/// Whether `name` is taken in `block`: a key of it, or a model of its `models`.
fn taken(block: &Map<String, Value>, name: &str) -> bool {
    block.contains_key(name)
        || block
            .get(MODELS)
            .and_then(Value::as_object)
            .is_some_and(|models| models.contains_key(name))
}

/// Move the pool at `word` to the first free name of `<word>_pool`, `<word>_pool_2`, ..., with its
/// report line. The pool keeps every word it was written with, and every pool of the block that falls back
/// to it (itself included) names it by its new name.
fn rename(block: &mut Map<String, Value>, word: &str, report: &mut Vec<String>) {
    let Some(pool) = block.remove(word) else {
        return;
    };
    let mut name = format!("{word}_pool");
    let mut next: u64 = 2;
    while taken(block, &name) {
        name = format!("{word}_pool_{next}");
        next = next.saturating_add(1);
    }
    report.push(format!(
        "the 1.5.5 pool `{word}` is renamed `{name}`: `{word}` is a key the llm plane reads itself in \
         its `{ROOT_TERM}:` block; a caller, a key grant (`allowed_{ROOT_TERM}`) or a hook naming the \
         pool `{word}` must name `{name}`"
    ));
    block.insert(name.clone(), pool);
    for entry in block.values_mut().filter(|entry| pools::is_pool(entry)) {
        if let Some(fallback) = entry
            .get_mut(ON_EXHAUSTED)
            .and_then(|policy| policy.get_mut(FALLBACK_POOL))
            .filter(|fallback| fallback.as_str() == Some(word))
        {
            *fallback = Value::String(name.clone());
        }
    }
}

/// The block as core hands it, no `format` (see the module doc). An effort word of 1.5.5's
/// `limits.reasoning_effort_budgets` that is none of the four the plane reads (1.5.5 ignored it) is
/// dropped with a report line.
fn from_block(mut block: Map<String, Value>) -> Result<Settled, Fail> {
    let mut report = Vec::new();
    for word in BLOCK_WORDS {
        if block.get(*word).is_some_and(pools::is_pool) {
            rename(&mut block, word, &mut report);
        }
    }
    if let Some(budgets) = block
        .get_mut(LIMITS)
        .and_then(|limits| limits.get_mut(BUDGETS))
        .and_then(Value::as_object_mut)
    {
        let ignored: Vec<String> = budgets
            .keys()
            .filter(|effort| !EFFORTS.contains(&effort.as_str()))
            .cloned()
            .collect();
        for effort in ignored {
            budgets.remove(&effort);
            report.push(format!(
                "`{ROOT_TERM}.{LIMITS}.{BUDGETS}.{effort}` names no effort the llm plane reads (1.5.5 \
                 ignored it); it is dropped"
            ));
        }
    }
    drop_restated_protocols(&mut block, &mut report);
    block.insert(FORMAT_KEY.into(), json!(FORMAT));
    written_back(Settings::read(Value::Object(block))?, report)
}

/// The 1.6-dev `models.<m>.protocol` beside `provider:` (DESIGN-REFINE PROVIDERS question 1, flag 1): the
/// dialect is the entry's, so a model naming an entry states none. 1.5.5 had no such key, so no 1.5.5
/// block holds one. Core has judged a restated word against the entry before any plane opens (a different
/// word is its refusal, naming both words and the fix: a second `providers:` entry), so a word of this
/// plane beside `provider:` is the entry's own: it is dropped, with one report line. A word this plane
/// does not speak is left for [`crate::pools`] to refuse. The plane reads the dialect off each attempt's
/// `Target`, never this key, so dropping it changes no request.
fn drop_restated_protocols(block: &mut Map<String, Value>, report: &mut Vec<String>) {
    let Some(models) = block.get_mut(MODELS).and_then(Value::as_object_mut) else {
        return;
    };
    for (name, model) in models.iter_mut() {
        let Some(model) = model.as_object_mut() else {
            continue;
        };
        let Some(provider) = model
            .get(pools::PROVIDER)
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        for key in pools::PROTOCOL {
            let restated = model
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(pools::speaks);
            if restated {
                model.remove(*key);
                report.push(format!(
                    "`{ROOT_TERM}.{MODELS}.{name}.{key}` restates the protocol of `providers.{provider}`, \
                     which states it; a model naming `provider:` states no protocol, so it is dropped"
                ));
            }
        }
    }
}

/// A format-4 bag as the block (see the module doc). Every key of a format-4 block other than `models`,
/// `limits` and core's words was a pool, so one named like a plane setting is renamed whatever it holds
/// (and judged as a pool under its new name).
fn from_format_4(mut bag: Map<String, Value>) -> Result<Settled, Fail> {
    if let Some(unknown) = bag
        .keys()
        .find(|key| !FORMAT_4_MEMBERS.contains(&key.as_str()))
    {
        return Err(config_refusal(format_args!("unknown field `{unknown}`")));
    }
    let mut block = match bag.remove(ROOT_TERM) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(block)) => block,
        Some(_) => return Err(pools::not_a_map()),
    };
    let mut report = Vec::new();
    for word in pools::SETTINGS {
        if block.contains_key(*word) {
            rename(&mut block, word, &mut report);
        }
    }
    for word in [WEBHOOKS, INTERACTIONS, DISCOVERY] {
        if let Some(setting) = bag.remove(word) {
            block.insert(word.into(), setting);
        }
    }
    drop_restated_protocols(&mut block, &mut report);
    block.insert(FORMAT_KEY.into(), json!(FORMAT));
    written_back(Settings::read(Value::Object(block))?, report)
}

/// A format-2 or format-3 bag as the block: its members are keys of the block already (`limits`
/// included); a member those formats did not have is refused.
fn from_previous(mut bag: Map<String, Value>) -> Result<Settled, Fail> {
    if let Some(unknown) = bag
        .keys()
        .find(|key| !PREVIOUS_MEMBERS.contains(&key.as_str()))
    {
        return Err(config_refusal(format_args!("unknown field `{unknown}`")));
    }
    bag.insert(FORMAT_KEY.into(), json!(FORMAT));
    written_back(Settings::read(Value::Object(bag))?, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settle_json(bag: &Value) -> Result<Settled, Fail> {
        settle(&serde_json::to_vec(bag).unwrap())
    }

    fn written(settled: &Settled) -> Value {
        serde_json::from_slice(settled.write_back.as_deref().expect("written back")).unwrap()
    }

    /// A 1.5.5 config's block, as core hands it, converts to the canonical bag: its pools, `models` and
    /// the plane's `limits` keys kept as written, the plane's own settings written beside them.
    #[test]
    fn a_1_5_5_block_converts_to_the_canonical_bag() {
        let settled = settle_json(&json!({
            "fast": {"members": ["haiku"]},
            "models": {"haiku": {"provider": "anthropic"}},
            "limits": {"default_max_tokens": 2048, "request_body_max_bytes": 1024,
                       "reasoning_effort_budgets": {"low": 2048}},
            "webhooks": {"openai_responses": true}
        }))
        .unwrap();
        assert_eq!(
            written(&settled),
            json!({
                "format": 5,
                "fast": {"members": ["haiku"]},
                "models": {"haiku": {"provider": "anthropic"}},
                "limits": {"default_max_tokens": 2048, "request_body_max_bytes": 1024,
                           "reasoning_effort_budgets": {"minimal": 1024, "low": 2048, "medium": 8192, "high": 16384}},
                "webhooks": {"openai_responses": true},
                "interactions": {"models": {}},
                "discovery": {"codex": {"version": 1, "profiles": []}}
            })
        );
        assert!(settled.report.is_empty(), "nothing renamed");
        assert_eq!(settled.settings.default_max_tokens, 2048);
        assert!(settled.settings.webhooks.openai_responses);
    }

    /// WBS r11 (c), round 18: the conversion reads none of core's own words. A block carrying core's
    /// reserved words reads to the same plane settings as one without, and hands each back untouched.
    #[test]
    fn the_conversion_carries_nothing_of_core_s_own() {
        let bare = settle_json(&json!({})).unwrap();
        for (word, value) in [
            ("hooks", json!(["audit"])),
            ("upstream_credentials", json!("own")),
            ("usage_observations", json!({"store": "ledger"})),
            ("routes", json!({"2": {"audience": "https://llm.example"}})),
            ("rate_card", json!({"haiku": {"units": {"input": 3}}})),
            ("fees", json!({"per_request": 1})),
        ] {
            let mut bag = Map::new();
            bag.insert(word.into(), value.clone());
            let settled = settle_json(&Value::Object(bag)).unwrap();
            let (got, want) = (&settled.settings, &bare.settings);
            assert_eq!(got.default_max_tokens, want.default_max_tokens, "{word}");
            assert_eq!(got.reasoning_budgets, want.reasoning_budgets, "{word}");
            assert_eq!(got.request_body_max_bytes, want.request_body_max_bytes);
            assert_eq!(got.webhooks, want.webhooks, "{word}");
            assert_eq!(got.native, want.native, "{word}");
            assert_eq!(got.discovery, want.discovery, "{word}");
            assert_eq!(got.pools.models, want.pools.models, "{word}");
            assert_eq!(got.pools.pools_view(), want.pools.pools_view(), "{word}");
            let mut expected = written(&bare);
            expected[word] = value;
            assert_eq!(
                written(&settled),
                expected,
                "{word} is handed back untouched"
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
        assert!(settled.report.is_empty());
        assert_eq!(settled.settings, Settings::default());
    }

    /// A renamed 1.5.5 pool is reported, naming both names; a model named `members` is no pool.
    #[test]
    fn a_renamed_pool_is_reported_and_a_model_is_never_taken_for_one() {
        let settled = settle_json(&json!({
            "models": {"haiku": {"provider": "anthropic"}},
            "webhooks": {"members": ["haiku"]}
        }))
        .unwrap();
        assert_eq!(settled.report.len(), 1, "{:?}", settled.report);
        let line = &settled.report[0];
        assert!(
            line.contains("`webhooks`") && line.contains("`webhooks_pool`"),
            "{line}"
        );
        let settled = settle_json(&json!({
            "models": {"members": {"provider": "anthropic"}},
            "p": {"members": ["members"]}
        }))
        .unwrap();
        assert!(settled.report.is_empty(), "{:?}", settled.report);
        assert!(settled.settings.pools.models.contains_key("members"));
        // A model of the block takes a name a renamed pool would have had.
        let settled = settle_json(&json!({
            "models": {"haiku": {"provider": "anthropic"}, "limits_pool": {"provider": "anthropic"}},
            "limits": {"members": ["haiku"]}
        }))
        .unwrap();
        assert_eq!(
            written(&settled)["limits_pool_2"],
            json!({"members": ["haiku"]})
        );
    }

    /// CF8-LLM-MODEL-OPTIONAL: `default_models` is a key the plane reads itself, so a 1.5.5 pool of that
    /// name is renamed and reported (never read as the setting, so no default appears from it); the
    /// setting written as a setting converts as written.
    #[test]
    fn a_1_5_5_pool_named_default_models_is_renamed_never_read_as_a_default() {
        let settled = settle_json(&json!({
            "models": {"haiku": {"provider": "anthropic"}},
            "default_models": {"members": ["haiku"]}
        }))
        .unwrap();
        assert_eq!(settled.report.len(), 1, "{:?}", settled.report);
        assert!(
            settled.report[0].contains("`default_models_pool`"),
            "{:?}",
            settled.report
        );
        assert_eq!(
            settled.settings.default_models,
            crate::settings::DefaultModels::default(),
            "a pool is never taken for a default"
        );
        assert_eq!(
            written(&settled)["default_models_pool"],
            json!({"members": ["haiku"]})
        );
        let settled = settle_json(&json!({
            "models": {"haiku": {"provider": "anthropic"}},
            "default_models": {"moderations": "haiku"}
        }))
        .unwrap();
        assert!(settled.report.is_empty(), "{:?}", settled.report);
        assert_eq!(
            settled.settings.default_models.moderations.as_deref(),
            Some("haiku")
        );
        assert_eq!(
            written(&settled)["default_models"],
            json!({"moderations": "haiku"})
        );
    }

    /// 1.5.5 ignored an effort word of `limits.reasoning_effort_budgets` it did not know: the block core
    /// hands from such a config converts with the word dropped and reported, the four efforts kept.
    #[test]
    fn a_1_5_5_effort_the_plane_does_not_read_is_dropped_with_a_report() {
        let settled = settle_json(&json!({
            "limits": {"reasoning_effort_budgets": {"minimal": 1, "extreme": 2}}
        }))
        .unwrap();
        assert_eq!(settled.settings.reasoning_budgets, [1, 4096, 8192, 16384]);
        assert_eq!(settled.report.len(), 1, "{:?}", settled.report);
        assert!(
            settled.report[0].contains("extreme"),
            "{}",
            settled.report[0]
        );
        assert_eq!(
            written(&settled)["limits"]["reasoning_effort_budgets"],
            json!({"minimal": 1, "low": 4096, "medium": 8192, "high": 16384})
        );
        let current = settle_json(&json!({
            "format": 5, "limits": {"reasoning_effort_budgets": {"extreme": 2}}
        }))
        .unwrap_err();
        assert_eq!(
            current.code(),
            refused::R_CONFIG,
            "a current block is judged"
        );
    }

    #[test]
    fn a_newer_format_is_refused_newer_and_an_unknown_one_unsupported() {
        let newer = settle_json(&json!({"format": 6})).unwrap_err();
        assert_eq!(newer.code(), refused::R_VERSION);
        assert!(newer.text().starts_with("NEWER"));
        for format in [
            json!(1),
            json!("2"),
            json!(-1),
            json!(2.5),
            json!({"members": "x"}),
        ] {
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
        let bad = settle_json(&json!({"format": 4, "limits": {}})).unwrap_err();
        assert_eq!(
            bad.code(),
            refused::R_CONFIG,
            "format 4 kept `limits` in its block"
        );
        let bad = settle_json(&json!({"format": 4, "pools": []})).unwrap_err();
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
        assert_eq!(value["format"], 5);
        assert_eq!(
            value["discovery"],
            json!({"codex":{"version":1,"profiles":[]}})
        );
        assert_eq!(value["interactions"], old["interactions"]);
        assert_eq!(value["webhooks"], old["webhooks"]);
        assert_eq!(value["limits"]["default_max_tokens"], 23);
        assert_eq!(value["limits"]["request_body_max_bytes"], 999);
        assert_eq!(value["limits"]["reasoning_effort_budgets"]["low"], 2048);
        assert_eq!(value.get("pools"), None, "the bag is the block");
        let again = settle(canonical).unwrap();
        assert!(again.write_back.is_none());
        assert_eq!(migrated.settings, again.settings);
        let error = settle(br#"{"format":2,"discovery":{}}"#).unwrap_err();
        assert_eq!(error.code(), refused::R_CONFIG);
    }
}

#[cfg(test)]
#[path = "tests/ladder_goldens.rs"]
mod ladder_goldens;
