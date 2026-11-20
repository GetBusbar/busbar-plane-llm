// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE OWNS ITS ROOT BLOCK (ARCH D1, D1b; X01): core hands the whole `pools:` block to this plane,
//! opaque, and the plane alone reads and judges it. `models` and `limits` are reserved keys inside the
//! block; every other key is a pool, except the words core reserves at the top of every plane section.
//! The block arrives whole (nothing in it is dropped), and the LLM checks core used to run over its own
//! `models:`/`pools:` sections are refused here, with the same diagnostic numbers.

use busbar_plugin_abi::fail::refused;
use serde_json::{json, Value};

use crate::migrate::settle;

fn bag(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value writes")
}

/// A block as an operator writes it: the plane's two reserved keys, one pool and core's reserved words.
fn block() -> Value {
    json!({
        "hooks": ["audit"],
        "upstream_credentials": "own",
        "rate_card": {"claude": {"units": {"input": 3, "output": 15}}},
        "models": {
            "claude": {
                "provider": "anthropic",
                "upstream_model": "claude-sonnet-4-5",
                "default_max_tokens": 8192,
                "max_concurrent": 10,
                "reasoning": true
            },
            "gpt": {"provider": "openai", "protocol": "openai"}
        },
        "limits": {
            "default_max_tokens": 2048,
            "reasoning_effort_budgets": {"minimal": 1, "low": 2, "medium": 3, "high": 4}
        },
        "smart": {
            "hooks": ["cheapest"],
            "breaker": {"base_cooldown_secs": 1, "max_cooldown_secs": 30},
            "members": [
                {"model": "claude", "weight": 2, "context_max": 200000, "tier": "primary"},
                "gpt"
            ]
        }
    })
}

fn refusal_of(block: Value) -> busbar_plugin_abi::fail::Fail {
    settle(&bag(&json!({"format": 4, "pools": block}))).expect_err("the plane refuses the block")
}

/// The whole block arrives and validates in-plane: the plane serves with its `limits`, and the block
/// it writes back is the block it was handed, `models`, pools and core's reserved words included.
#[test]
fn the_whole_pools_block_arrives_and_validates_in_plane() {
    let given = block();
    let settled = settle(&bag(&json!({"format": 4, "pools": given}))).expect("the block reads");
    assert_eq!(
        settled.write_back, None,
        "a current bag is not written back"
    );
    let settings = settled.settings;
    assert_eq!(settings.default_max_tokens, 2048);
    assert_eq!(settings.reasoning_budgets, [1, 2, 3, 4]);
    let canonical = settings.canonical();
    assert_eq!(canonical["format"], json!(4));
    assert_eq!(
        canonical["pools"],
        block(),
        "nothing in the block is dropped"
    );
    assert_eq!(
        canonical.get("limits"),
        None,
        "limits live inside the block"
    );
}

/// The 1.5.5 bag: `models` and `limits` are kept under `pools:` with the pools (today they were
/// dropped); `providers` is core's connection library and is not the plane's.
#[test]
fn a_1_5_5_bag_keeps_models_and_limits_under_pools() {
    let old = json!({
        "providers": {"anthropic": {"api_key": "k"}},
        "models": {"claude": {"provider": "anthropic", "max_concurrent": 4}},
        "limits": {"default_max_tokens": 512, "request_body_max_bytes": 1048576},
        "pools": {"smart": {"members": [{"model": "claude", "weight": 1}]}},
        "webhooks": {"openai_responses": true}
    });
    let settled = settle(&bag(&old)).expect("the 1.5.5 bag converts");
    let written: Value =
        serde_json::from_slice(&settled.write_back.expect("an older bag is written back"))
            .expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(4));
    assert_eq!(written["pools"]["models"], old["models"]);
    assert_eq!(written["pools"]["smart"], old["pools"]["smart"]);
    assert_eq!(written["pools"]["limits"]["default_max_tokens"], json!(512));
    assert_eq!(
        written["pools"]["limits"]["request_body_max_bytes"],
        json!(1048576)
    );
    assert_eq!(written.get("providers"), None);
    assert_eq!(written["webhooks"]["openai_responses"], json!(true));
    assert_eq!(settled.settings.default_max_tokens, 512);
    assert_eq!(settled.settings.translate_cap(), 1048576);
}

/// A format-3 bag's top-level `limits` moves into the block.
#[test]
fn a_format_3_bag_moves_its_limits_into_the_block() {
    let settled = settle(&bag(&json!({
        "format": 3,
        "limits": {"default_max_tokens": 100}
    })))
    .expect("the format-3 bag converts");
    let written: Value = serde_json::from_slice(&settled.write_back.expect("written back"))
        .expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(4));
    assert_eq!(written["pools"]["limits"]["default_max_tokens"], json!(100));
    assert_eq!(written.get("limits"), None);
    assert_eq!(settled.settings.default_max_tokens, 100);
}

/// Every LLM check core ran over its own sections is now the plane's, with core's numbers.
#[test]
fn the_plane_refuses_what_core_refused() {
    let cases: Vec<(Value, u16, &str)> = vec![
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "smart": {"members": ["claude", {"model": "nope"}]}}),
            3105,
            "pool 'smart' references unknown model 'nope'",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "default_max_tokens": 0}}}),
            3102,
            "model 'claude' has default_max_tokens: 0",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "max_concurrent": 0}}}),
            3102,
            "model 'claude' has max_concurrent: 0",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "max_requests": 0}}}),
            3102,
            "model 'claude' has max_requests: 0",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "attempt_timeout_ms": 0}}}),
            3102,
            "model 'claude' has attempt_timeout_ms: 0",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "upstream_model": "  "}}}),
            3102,
            "model 'claude' has an empty upstream_model",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "a": {"members": [{"model": "claude", "context_max": 100}]},
                   "b": {"members": [{"model": "claude", "context_max": 200}]}}),
            3102,
            "model 'claude' has conflicting context_max across pools (100 vs 200)",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "claude": {"members": ["claude"]}}),
            3104,
            "pool name 'claude' conflicts with model name 'claude'",
        ),
        (
            json!({"models": {"admin": {"provider": "anthropic"}}}),
            3103,
            "model name 'admin' is reserved",
        ),
        (
            json!({"models": {"api": {"provider": "anthropic"}}}),
            3103,
            "model name 'api' is reserved",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "admin": {"members": ["claude"]}}),
            3103,
            "pool name 'admin' is reserved",
        ),
        (
            json!({"limits": {"reasoning_effort_budgets": {"minimal": 4, "low": 3, "medium": 2, "high": 1}}}),
            3117,
            "limits.reasoning_effort_budgets must be ascending",
        ),
        (
            json!({"limits": {"reasoning_effort_budgets": {"minimal": 0}}}),
            3117,
            "limits.reasoning_effort_budgets entries must be > 0",
        ),
        (
            json!({"limits": {"default_max_tokens": 0}}),
            3117,
            "limits.default_max_tokens must be >= 1",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "colour": "red"}}}),
            3102,
            "colour",
        ),
    ];
    for (block, number, text) in cases {
        let refused = refusal_of(block.clone());
        assert_eq!(refused.code(), refused::R_CONFIG, "{block}");
        assert_eq!(refused.error(), number, "{block}: {}", refused.text());
        assert!(
            refused.text().contains(text),
            "{block}: `{}` does not say `{text}`",
            refused.text()
        );
    }
}
