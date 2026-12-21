// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE INSTANCE SCHEMA (D_SCHEMA) AND `open` AGREE: core validates a bag against the schema before
//! `open`, so every bag the schema admits must read (or, newer than this plugin, be refused R_VERSION by
//! `open` itself). Cross-record uniqueness and encoded byte bounds are additional admission checks.
//! Structurally unreadable bags must fail the schema. The supported shapes are covered: the canonical
//! bag (`format` 5: the plane's `pools:` block IS the bag), the block as core hands it from a 1.5.5
//! config (no `format`; a pool named like one of the plane's keys is renamed), and the previous formats
//! 4 (the block under `pools`), 3 and 2.

use crate::common::tree::{self, Value};

use crate::migrate::settle;
use crate::settings::SCHEMA;

#[path = "../../../testing/settings/integer_token.rs"]
mod settings_profile;

fn schema() -> Value {
    tree::read_str(SCHEMA)
}

#[test]
fn the_schema_and_open_agree_on_every_shape() {
    let schema = schema();
    let validator =
        settings_profile::validator(&tree::shared(&schema)).expect("the schema compiles");
    for (source, accepted) in [
        // The canonical bag: the block, the plane's own settings beside `models`, `limits` and the pools.
        (r#"{"format":5}"#, true),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"limits":{"default_max_tokens":50},"fast":{"members":["m"]},"webhooks":{"openai_responses":true},"interactions":{"models":{}},"discovery":{"codex":{"version":1,"profiles":[]}}}"#,
            true,
        ),
        (r#"{"format":5,"models":null,"limits":null}"#, true),
        // GENERIC-MEMBERS: the member keys the schema owns, on a model and on a pool member.
        (
            r#"{"format":5,"models":{"m":{"provider":"p","upstream_model":"m-1","default_max_tokens":64,"reasoning":true,"prompt_caching":false}},"fast":{"members":[{"name":"m","reasoning":false,"context_max":1000}]}}"#,
            true,
        ),
        (r#"{"format":5,"models":[]}"#, false),
        (r#"{"format":5,"limits":{"max_inflight":3}}"#, false),
        (r#"{"format":5,"limits":{"default_max_tokens":0}}"#, false),
        (r#"{"format":5,"limits":{"default_max_tokens":1}}"#, true),
        (
            r#"{"format":5,"limits":{"reasoning_effort_budgets":{"minimal":0}}}"#,
            false,
        ),
        (
            r#"{"format":5,"limits":{"reasoning_effort_budgets":{"minimal":1}}}"#,
            true,
        ),
        (r#"{"format":5,"limits":{"default_max_tokens":-1}}"#, false),
        (
            r#"{"format":5,"limits":{"reasoning_effort_budgets":{"extreme":1}}}"#,
            false,
        ),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"webhooks":{"members":["m"]}}"#,
            false,
        ),
        (r#"{"format":5,"webhooks":{"openai_respones":true}}"#, false),
        (r#"{"format":5,"discovery":null}"#, false),
        // CF8-LLM-MODEL-OPTIONAL: the default model per model-optional operation.
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"fast":{"members":["m"]},"default_models":{"moderations":"m","images_generations":"m","responses":"fast"}}"#,
            true,
        ),
        (r#"{"format":5,"default_models":{}}"#, true),
        (r#"{"format":5,"default_models":null}"#, true),
        (
            r#"{"format":5,"default_models":{"moderations":null,"images_generations":null,"responses":null}}"#,
            true,
        ),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"default_models":{"chat":"m"}}"#,
            false,
        ),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"default_models":{"moderations":7}}"#,
            false,
        ),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"default_models":{"responses":""}}"#,
            false,
        ),
        (
            r#"{"format":5,"models":{"m":{"provider":"p"}},"default_models":{"members":["m"]}}"#,
            false,
        ),
        (
            r#"{"format":2,"default_models":{"moderations":"m"}}"#,
            false,
        ),
        // The block as core hands it from a 1.5.5 config (no `format`).
        (r#"{}"#, true),
        (
            r#"{"models":{"m":{"provider":"p"}},"limits":{"default_max_tokens":50,"request_body_max_bytes":1024},"p":{"members":["m",{"model":"m","reasoning":true}]}}"#,
            true,
        ),
        (r#"{"models":null,"limits":null}"#, true),
        (
            r#"{"models":{"m":{"provider":"p","upstream_model":"m-1","default_max_tokens":64,"reasoning":true,"prompt_caching":true}},"p":{"members":[{"model":"m","reasoning":false}]}}"#,
            true,
        ),
        (
            r#"{"limits":{"reasoning_effort_budgets":{"minimal":1,"extreme":2}}}"#,
            true,
        ),
        (r#"{"limits":{"max_inflight":3}}"#, false),
        (r#"{"limits":{"default_max_tokens":-1}}"#, false),
        (r#"{"limits":{"default_max_tokens":4294967296}}"#, false),
        (r#"{"webhooks":{"openai_responses":"yes"}}"#, false),
        (r#"{"webhooks":{"openai_respones":true}}"#, false),
        // ... whose pool named like one of the plane's own keys is renamed.
        (
            r#"{"models":{"m":{"provider":"p"}},"webhooks":{"members":["m"]},"format":{"members":["m"]},"discovery":{"members":["m"]}}"#,
            true,
        ),
        (
            r#"{"models":{"m":{"provider":"p"}},"default_models":{"members":["m"]}}"#,
            true,
        ),
        (
            r#"{"models":{"m":{"provider":"p"}},"default_models":{"moderations":"m"}}"#,
            true,
        ),
        // The previous format 4: the block under `pools`, `limits` inside it.
        (r#"{"format":4}"#, true),
        (r#"{"format":4,"pools":null}"#, true),
        (
            r#"{"format":4,"pools":{"models":{"m":{"provider":"p"}},"limits":{"default_max_tokens":50},"fast":{"members":["m"]}}}"#,
            true,
        ),
        (r#"{"format":4,"limits":{}}"#, false),
        (r#"{"format":4,"pools":[]}"#, false),
        (r#"{"format":4,"pools":{"models":[]}}"#, false),
        (
            r#"{"format":4,"pools":{"limits":{"max_inflight":3}}}"#,
            false,
        ),
        (
            r#"{"format":4,"pools":{"limits":{"default_max_tokens":-1}}}"#,
            false,
        ),
        (r#"{"format":4,"fast":{"members":["m"]}}"#, false),
        // The previous formats 3 and 2 (`limits` at the top).
        (r#"{"format":3}"#, true),
        (r#"{"format":3,"pools":{}}"#, false),
        (r#"{"format":3,"discovery":{}}"#, true),
        (
            r#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[]}}}"#,
            true,
        ),
        (
            r#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[{"alias":"coding","context_window":32768}]}}}"#,
            true,
        ),
        (r#"{"format":3,"discovery":null}"#, false),
        (
            r#"{"format":3,"discovery":{"codex":{"profiles":[]}}}"#,
            false,
        ),
        (r#"{"format":3,"discovery":{"codex":{"version":1}}}"#, false),
        (
            r#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[{"alias":"coding","context_window":0}]}}}"#,
            false,
        ),
        (r#"{"format":2,"discovery":{}}"#, false),
        (r#"{"format":2}"#, true),
        (
            r#"{"format":2,"limits":{"default_max_tokens":50,"request_body_max_bytes":1024,"reasoning_effort_budgets":{"low":2048}},"webhooks":{"openai_responses":true},"interactions":{"models":{}}}"#,
            true,
        ),
        (
            r#"{"format":2,"limits":null,"webhooks":null,"interactions":null}"#,
            true,
        ),
        (r#"{"format":2,"pools":{}}"#, false),
        (r#"{"format":2,"limits":{"max_inflight":3}}"#, false),
        (
            r#"{"format":2,"limits":{"reasoning_effort_budgets":{"extreme":1}}}"#,
            false,
        ),
        // The native opt-in, in either shape.
        (
            r#"{"interactions":{"models":{"entry":{"account_namespace":"account","pricing_modes":["standard","flex","priority"]}}}}"#,
            true,
        ),
        (r#"{"format":2,"interactions":{}}"#, true),
        (
            r#"{"format":2,"interactions":{"models":{"entry":{"account_namespace":"account"}}}}"#,
            false,
        ),
        (r#"{"interactions":{"typo":true}}"#, false),
        // Not an object.
        (r#"[]"#, false),
        (r#"null"#, false),
    ] {
        let value: Value = tree::read_str(source);
        assert_eq!(
            settle(source.as_bytes()).is_ok(),
            accepted,
            "open: {source}"
        );
        assert_eq!(
            validator.is_valid(&tree::shared(&value)),
            accepted,
            "schema: {source}"
        );
    }
}

/// A format this plugin does not write is the schema's to admit (it is an integer) and `open`'s to refuse:
/// R_VERSION, text starting NEWER for a newer one; nothing is converted or guessed.
#[test]
fn a_format_the_plugin_does_not_write_passes_the_schema_and_is_refused_by_open() {
    use busbar_plugin_sdk::fail::refused;
    let schema = schema();
    let validator =
        settings_profile::validator(&tree::shared(&schema)).expect("the schema compiles");
    for (source, newer) in [(r#"{"format":6}"#, true), (r#"{"format":1}"#, false)] {
        let value: Value = tree::read_str(source);
        assert!(validator.is_valid(&tree::shared(&value)), "{source}");
        let refusal = settle(source.as_bytes()).unwrap_err();
        assert_eq!(refusal.code(), refused::R_VERSION, "{source}");
        assert_eq!(refusal.text().starts_with("NEWER"), newer, "{source}");
    }
}

/// Every integer the bag carries is a Busbar integer token (`integer-token-v1`): a mathematical integer
/// spelled with a fraction or an exponent is refused by the profile exactly as `open`'s parser refuses it,
/// though plain JSON Schema would admit it.
#[test]
fn the_integer_tokens_match_opens_parser() {
    let schema = schema();
    assert_eq!(schema["x-busbar-settings-profile"], "integer-token-v1");
    let profile = settings_profile::validator(&tree::shared(&schema)).unwrap();
    let standard = jsonschema::validator_for(&tree::shared(&schema)).unwrap();
    for (pointer, template) in [
        ("/properties/format/anyOf/0", r#"{"format":TOKEN}"#),
        (
            "/$defs/limits/anyOf/0/properties/default_max_tokens/anyOf/0",
            r#"{"limits":{"default_max_tokens":TOKEN}}"#,
        ),
        (
            "/$defs/limits/anyOf/0/properties/request_body_max_bytes/anyOf/0",
            r#"{"limits":{"request_body_max_bytes":TOKEN}}"#,
        ),
        (
            "/$defs/budget/anyOf/0",
            r#"{"limits":{"reasoning_effort_budgets":{"minimal":TOKEN}}}"#,
        ),
    ] {
        assert_eq!(
            tree::at(&schema, pointer).unwrap()["x-busbar-integer-token"],
            "unsigned",
            "{pointer}"
        );
        for (token, accepted) in [("2", true), ("2.0", false), ("2e0", false), ("2E+0", false)] {
            let text = template.replace("TOKEN", token);
            let value: Value = tree::read_str(&text);
            assert!(
                standard.is_valid(&tree::shared(&value)),
                "a mathematical integer: {text}"
            );
            assert_eq!(
                profile.is_valid(&tree::shared(&value)),
                accepted,
                "profile: {text}"
            );
            assert_eq!(settle(text.as_bytes()).is_ok(), accepted, "open: {text}");
        }
    }
}

/// The plane's own members are the only ones the canonical bag carries beside its pools: the block's
/// `models` and `limits` and the plane's own settings; providers and credentials are core's (their
/// schemas are core's and D_PROVIDER_SCHEMA's), and no wrapper member holds the block.
#[test]
fn the_canonical_bag_names_only_the_planes_own_members() {
    let schema = schema();
    let mut names: Vec<&str> = schema["$defs"]["current"]["properties"]
        .as_object()
        .expect("the canonical member list")
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "default_models",
            "discovery",
            "interactions",
            "limits",
            "models",
            "webhooks"
        ]
    );
    let written = settle(b"{}")
        .unwrap()
        .write_back
        .expect("the block core hands converts");
    let written: Value = tree::read(&written);
    let mut keys: Vec<&str> = written
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        ["discovery", "format", "interactions", "limits", "webhooks"]
    );
}

/// GENERIC-MEMBERS (pm/GENERIC-MEMBERS.md 3.1, 3.3): the plane's member schema owns the member keys core
/// stops typing. A model (`$defs/member`, every entry of `models`) owns `upstream_model`, marked as the
/// far-end name (`"x-busbar-role": "upstream-name"`), `default_max_tokens`, `reasoning` and
/// `prompt_caching`; a pool member (`$defs/setMember`, every item of a pool's `members`) owns `reasoning`.
/// None constrains a value, so no bag the schema admitted before is refused now: the plane's own read
/// judges the values exactly as before.
#[test]
fn the_member_schema_owns_the_plane_s_member_keys() {
    let schema = schema();
    let member = &schema["$defs"]["member"]["properties"];
    let mut owned: Vec<&str> = member
        .as_object()
        .expect("the member keys")
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    owned.sort();
    assert_eq!(
        owned,
        [
            "default_max_tokens",
            "prompt_caching",
            "reasoning",
            "upstream_model"
        ]
    );
    let roles: Vec<&str> = member
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, property)| property.get("x-busbar-role").is_some())
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(roles, ["upstream_model"]);
    assert_eq!(member["upstream_model"]["x-busbar-role"], "upstream-name");
    let set_member = schema["$defs"]["setMember"]["properties"]
        .as_object()
        .expect("the set member keys");
    let set_owned: Vec<&str> = set_member.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(set_owned, ["reasoning"]);
    // Every model of the block and every pool member is read under those definitions.
    assert_eq!(
        schema["$defs"]["models"]["anyOf"][0]["additionalProperties"]["$ref"],
        "#/$defs/member"
    );
    assert_eq!(schema["additionalProperties"]["$ref"], "#/$defs/memberSet");
    assert_eq!(
        schema["$defs"]["memberSet"]["properties"]["members"]["items"]["$ref"],
        "#/$defs/setMember"
    );
    // Owning is not judging: a value the plane's read refuses still passes the schema, as before.
    let validator =
        settings_profile::validator(&tree::shared(&schema)).expect("the schema compiles");
    for source in [
        r#"{"models":{"m":{"provider":"p","upstream_model":7,"reasoning":"yes"}}}"#,
        r#"{"p":{"members":[{"model":"m","reasoning":3}]}}"#,
        r#"{"p":{"members":["m"]}}"#,
    ] {
        let value: Value = tree::read_str(source);
        assert!(validator.is_valid(&tree::shared(&value)), "{source}");
    }
}
