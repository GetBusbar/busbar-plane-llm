// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE OWNS ITS ROOT BLOCK (ARCH D1, D1b; X01; ROOT-TERM-CUT G1): core hands the whole `pools:`
//! block to this plane, opaque, AS its settings bag, and the plane alone reads and judges it. `models`
//! and `limits` are reserved keys inside the block, beside the plane's own settings (`format`,
//! `webhooks`, `interactions`, `discovery`); every other key is a pool, except the words core reserves
//! at the top of every plane section. The block arrives whole (nothing in it is dropped), and the LLM
//! checks core used to run over its own `models:`/`pools:` sections are refused here, with the same
//! diagnostic numbers.

use busbar_plugin_sdk::fail::refused;
use busbar_plugin_sdk::plane::{tag, MemberSetAns, MemberSetRec};
use busbar_plugin_sdk::records::{Records, Reply, Writer};
use busbar_plugin_sdk::typed::plane::Staged;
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
            "gpt": {"provider": "openai", "upstream_model": "gpt-4o"}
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

/// The block, current (`format` 5), as the bag.
fn current(mut block: Value) -> Value {
    block["format"] = json!(5);
    block
}

fn refusal_of(block: Value) -> busbar_plugin_sdk::fail::Fail {
    settle(&bag(&current(block))).expect_err("the plane refuses the block")
}

/// The whole block arrives as the bag and validates in-plane: the plane serves with its `limits`, and
/// the block it writes back is the block it was handed, `models`, pools and core's reserved words
/// included, with the plane's own settings beside them.
#[test]
fn the_whole_pools_block_arrives_and_validates_in_plane() {
    let settled = settle(&bag(&current(block()))).expect("the block reads");
    assert_eq!(
        settled.write_back, None,
        "a current bag is not written back"
    );
    let settings = settled.settings;
    assert_eq!(settings.default_max_tokens, 2048);
    assert_eq!(settings.reasoning_budgets, [1, 2, 3, 4]);
    let canonical = settings.canonical();
    assert_eq!(canonical["format"], json!(5));
    for (key, value) in block().as_object().expect("a map") {
        assert_eq!(
            &canonical[key], value,
            "nothing in the block is dropped: {key}"
        );
    }
    assert_eq!(canonical["webhooks"], json!({"openai_responses": false}));
    assert_eq!(canonical.get("pools"), None, "no wrapper member");
}

/// A format-3 bag is the block: its top-level `limits` is the block's.
#[test]
fn a_format_3_bag_moves_its_limits_into_the_block() {
    let settled = settle(&bag(&json!({
        "format": 3,
        "limits": {"default_max_tokens": 100}
    })))
    .expect("the format-3 bag converts");
    let written: Value = serde_json::from_slice(&settled.write_back.expect("written back"))
        .expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(5));
    assert_eq!(written["limits"]["default_max_tokens"], json!(100));
    assert_eq!(written.get("pools"), None, "no wrapper member");
    assert_eq!(settled.settings.default_max_tokens, 100);
}

/// ROOT-TERM-CUT G1/G3: a 1.5.5 config's `pools:` block as core hands it once its migrate has moved
/// `models`, the plane's `limits` keys, `rate_card` and `per_request_fee` into it (no `format`): it
/// reads as the bag, every pool, model and price kept exactly as written, and the current block is
/// written back.
#[test]
fn a_1_5_5_block_as_core_hands_it_reads_as_the_bag() {
    let given = r#"{
        "fast": {"members": [{"model": "haiku", "weight": 2}], "failover": true},
        "models": {"haiku": {"provider": "anthropic", "max_concurrent": 4}},
        "limits": {"default_max_tokens": 512, "request_body_max_bytes": 1048576,
                   "reasoning_effort_budgets": {"low": 2048}},
        "rate_card": {"haiku": {"units": {"input": 0.00000025000000000000001, "output": 1.25}}},
        "fees": {"per_request": 0.0012345678901234567891}
    }"#;
    let old: Value = serde_json::from_str(given).expect("the block is JSON");
    let settled = settle(given.as_bytes()).expect("the 1.5.5 block reads, never refused");
    let bytes = settled
        .write_back
        .expect("the block is written back current");
    let text = String::from_utf8(bytes.clone()).expect("UTF-8");
    for exact in [
        "0.00000025000000000000001",
        "1.25",
        "0.0012345678901234567891",
    ] {
        assert!(
            text.contains(exact),
            "the price {exact} is carried exactly: {text}"
        );
    }
    let written: Value = serde_json::from_slice(&bytes).expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(5));
    for key in ["fast", "models", "rate_card", "fees"] {
        assert_eq!(written[key], old[key], "{key}");
    }
    assert_eq!(written["limits"]["default_max_tokens"], json!(512));
    assert_eq!(written["limits"]["request_body_max_bytes"], json!(1048576));
    assert_eq!(
        written["limits"]["reasoning_effort_budgets"],
        json!({"minimal": 1024, "low": 2048, "medium": 8192, "high": 16384})
    );
    assert_eq!(written.get("pools"), None, "no wrapper member");
    assert_eq!(settled.settings.default_max_tokens, 512);
    assert_eq!(
        crate::exchange::shaping::Shaping {
            request_body_max_bytes: settled.settings.request_body_max_bytes,
            ..Default::default()
        }
        .translate_cap(),
        1048576
    );
    assert_eq!(
        settled.settings.pools.pools_view(),
        json!({"pools": {"fast": {"members": ["haiku"]}}})
    );
    let again = settle(text.as_bytes()).expect("the written block reads");
    assert!(again.write_back.is_none(), "the written block is current");
}

/// A format-4 bag (`{format, pools: {..}}`, the plane's other settings beside the block) converts to the
/// block form: the block's keys stay, its `limits` stays inside, the other settings join it.
#[test]
fn a_format_4_bag_converts_to_the_block_form() {
    let settled = settle(&bag(&json!({
        "format": 4,
        "pools": block(),
        "webhooks": {"openai_responses": true},
        "interactions": {"models": {}},
        "discovery": {"codex": {"version": 1, "profiles": []}}
    })))
    .expect("the format-4 bag converts");
    let written: Value =
        serde_json::from_slice(&settled.write_back.expect("a format-4 bag is written back"))
            .expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(5));
    let given = block();
    for (key, value) in given.as_object().expect("a map") {
        assert_eq!(&written[key], value, "{key}");
    }
    assert_eq!(written["webhooks"], json!({"openai_responses": true}));
    assert_eq!(written.get("pools"), None, "no wrapper member");
    assert_eq!(settled.settings.default_max_tokens, 2048);
}

/// A 1.5.5 pool named like one of the plane's own settings in its block (`webhooks`, `interactions`,
/// `discovery`, `format`, and `models`/`limits`) is renamed, never refused: the pool keeps every word it
/// was written with under its new name, and the setting of that name is the plane's.
#[test]
fn a_1_5_5_pool_named_like_a_plane_setting_is_renamed() {
    let pool = json!({"members": ["haiku"], "failover": true});
    let given = json!({
        "models": {"haiku": {"provider": "anthropic"}},
        "webhooks": pool,
        "webhooks_pool": {"members": ["haiku"]},
        "interactions": pool,
        "discovery": pool,
        "format": pool,
        "limits": pool
    });
    let settled = settle(&bag(&given)).expect("migrated, never refused");
    let written: Value = serde_json::from_slice(&settled.write_back.expect("written back"))
        .expect("the canonical bag is JSON");
    assert_eq!(written["format"], json!(5));
    assert_eq!(written["webhooks_pool"], given["webhooks_pool"]);
    for renamed in [
        "webhooks_pool_2",
        "interactions_pool",
        "discovery_pool",
        "format_pool",
        "limits_pool",
    ] {
        assert_eq!(written[renamed], pool, "{renamed}");
    }
    assert_eq!(written["webhooks"], json!({"openai_responses": false}));
    assert_eq!(settled.settings.default_max_tokens, 4096);
    assert_eq!(settled.report.len(), 5, "one report line per renamed pool");
    // A format-4 block's pool of such a name is renamed the same way when the block becomes the bag.
    let settled = settle(&bag(&json!({
        "format": 4,
        "pools": {"models": {"haiku": {"provider": "anthropic"}}, "webhooks": pool},
        "webhooks": {"openai_responses": true}
    })))
    .expect("migrated, never refused");
    let written: Value = serde_json::from_slice(&settled.write_back.expect("written back"))
        .expect("the canonical bag is JSON");
    assert_eq!(written["webhooks_pool"], pool);
    assert_eq!(written["webhooks"], json!({"openai_responses": true}));
    assert_eq!(settled.report.len(), 1, "{:?}", settled.report);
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
        (
            json!({"models": {"claude": {"provider": "anthropic", "max_concurrent": 2305843009213693952u64}}}),
            3102,
            "model 'claude' has max_concurrent: 2305843009213693952; must be <= 2305843009213693951",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic", "attempt_timeout_ms": 946080000001u64}}}),
            3102,
            "model 'claude' has attempt_timeout_ms: 946080000001, above the maximum of 946080000000 ms",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "api": {"members": ["claude"]}}),
            3103,
            "pool name 'api' is reserved",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "empty": {"members": []}}),
            3105,
            "pool 'empty' has no members",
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

/// THE ONE MEMBER SHAPE (LLM-MEMBER-NAME): core's upgrade writes every 1.5.5 `{model: x, ..}` member as
/// `{name: x, ..}` (busbar-migrate `member_shape`, `MEMBER_NAME_KEY`), so the plane reads a
/// member's entry from `name` first and from the 1.5.5 `model` beside it. A `{name: x}` member reads
/// and is judged exactly as `{model: x}` was: its model must be defined, its `context_max` stated once.
#[test]
fn a_member_written_in_the_one_member_shape_reads_as_its_model() {
    let mut named = block();
    named["smart"]["members"] = json!([
        {"name": "claude", "weight": 2, "context_max": 200000, "tier": "primary"},
        "gpt"
    ]);
    let settled = settle(&bag(&current(named.clone()))).expect("a `name:` member reads");
    assert_eq!(
        settled.settings.canonical()["smart"],
        named["smart"],
        "the member is kept as written"
    );
    assert_eq!(
        settled.settings.pools.pools_view()["pools"]["smart"]["members"],
        json!(["claude", "gpt"]),
        "the pools view names the member's model"
    );
    let cases: Vec<(Value, u16, &str)> = vec![
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "smart": {"members": [{"name": "nope"}]}}),
            3105,
            "pool 'smart' references unknown model 'nope'",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "a": {"members": [{"name": "claude", "context_max": 100}]},
                   "b": {"members": [{"model": "claude", "context_max": 200}]}}),
            3102,
            "model 'claude' has conflicting context_max across pools (100 vs 200)",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "smart": {"members": [{"weight": 1}]}}),
            3105,
            "pool 'smart' member 0 names no model",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "smart": {"members": [{"name": "claude", "reasoning": "yes"}]}}),
            3105,
            "pool 'smart' member 'claude' reasoning must be a boolean",
        ),
        (
            json!({"models": {"claude": {"provider": "anthropic"}},
                   "smart": {"members": [{"model": "claude", "reasoning": 1}]}}),
            3105,
            "pool 'smart' member 'claude' reasoning must be a boolean",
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

/// THE POOLS VIEW SAYS HOW EACH POOL IS DOING (PLANE-LLM-POOL-HEALTH): `GET /pools` states one
/// MEMBER_SET_HEALTH per pool of the block, `check` = the pool's position in the view, and renders core's
/// MEMBER_SET_HEALTH_ANS (P_SET, in intent order) beside the members: `usable`, `inflight` and `trip_count`
/// for a pool core answered, none of them for a pool core refused.
#[test]
fn the_pools_view_states_pool_health_and_renders_what_core_answered() {
    let mut two = block();
    two["fast"] = json!({"members": ["gpt"]});
    let settled = settle(&bag(&current(two))).expect("a block with two pools reads");
    let pools = &settled.settings.pools;

    let mut stated = Staged::new();
    assert_eq!(
        pools
            .state_pool_health(&mut stated)
            .expect("two intents fit"),
        2,
        "one MEMBER_SET_HEALTH per pool"
    );
    let asked: Vec<(u32, String)> = Records::new(stated.as_bytes())
        .map(|rec| {
            let rec = rec.expect("a well-framed record");
            assert_eq!(
                rec.tag,
                tag::MEMBER_SET_HEALTH,
                "only MEMBER_SET_HEALTH is stated"
            );
            let (head, name) = rec
                .pod_tail::<MemberSetRec>()
                .expect("a MemberSetRec and the pool name");
            assert_eq!(head._r, 0);
            (
                head.check,
                std::str::from_utf8(name)
                    .expect("a UTF-8 pool name")
                    .to_owned(),
            )
        })
        .collect();
    let order: Vec<(u32, String)> = (0u32..)
        .zip(
            pools.pools_view()["pools"]
                .as_object()
                .expect("the pools by name")
                .keys()
                .cloned(),
        )
        .collect();
    assert_eq!(asked, order, "every pool is asked, in view order");

    let smart = asked
        .iter()
        .find(|(_, name)| name == "smart")
        .expect("smart is asked")
        .0;
    let mut answers = Reply::new();
    for (check, _) in &asked {
        let answer = if *check == smart {
            MemberSetAns {
                check: smart,
                status: 0,
                usable: 1,
                _r: 0,
                inflight: 3,
                trip_count: 2,
            }
        } else {
            MemberSetAns {
                check: *check,
                status: refused::R_NOT_FOUND,
                usable: 0,
                _r: 0,
                inflight: 0,
                trip_count: 0,
            }
        };
        answers
            .put_pod(tag::MEMBER_SET_HEALTH_ANS, &answer)
            .expect("an answer fits");
    }
    let view = pools.pools_view_answered(answers.as_bytes());
    assert_eq!(
        view["pools"]["smart"],
        json!({"members": ["claude", "gpt"], "usable": true, "inflight": 3, "trip_count": 2}),
        "an answered pool shows its health beside its members"
    );
    assert_eq!(
        view["pools"]["fast"],
        json!({"members": ["gpt"]}),
        "a refused pool shows no health"
    );
}
