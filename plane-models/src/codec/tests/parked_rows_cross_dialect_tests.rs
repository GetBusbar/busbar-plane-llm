// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CROSS-DIALECT behaviour of every member CARRY-TABLE moved from "always raw in `extra`" into a
//! parked mapping row: Anthropic `service_tier`; Responses `metadata`, `service_tier`, `store`,
//! `safety_identifier`, `prompt_cache_key`.

use crate::codec::proto_codec::protocol_for;
use crate::common::tree::{self, json, Value};

/// `ingress` reader → the cross-protocol seam (clears `extra`) → `egress` writer.
fn cross(ingress: &str, egress: &str, body: &Value) -> Value {
    let mut req = protocol_for(ingress)
        .expect("ingress")
        .reader()
        .read_request(&tree::shared(body))
        .expect("read");
    crate::codec::chat_handle::chat_prepare_for_egress(
        &mut req,
        &crate::codec::egress_prep::EgressPrep {
            ingress_audio_translation: false,
            thought_signature_fill: false,
            ingress_protocol: "x",
            egress_requires_max_tokens: false,
            lane_default_max_tokens: None,
            global_default_max_tokens: 4096,
            reasoning_allowed: true,
            reasoning_budgets: crate::codec::ir::REASONING_BUDGET_DEFAULTS,
            prompt_caching_allowed: true,
            cache_control_cap: None,
            egress_shape: Default::default(),
            lane_caps: Default::default(),
        },
    );
    assert!(req.extra.is_empty(), "the seam clears extra");
    tree::own(
        &protocol_for(egress)
            .expect("egress")
            .writer()
            .write_request(crate::codec::test_host::HOST, &req),
    )
}

const MOVED: [&str; 5] = [
    "metadata",
    "service_tier",
    "store",
    "safety_identifier",
    "prompt_cache_key",
];

/// Responses → every dialect: each member as the typed slot carries it, or dropped.
#[test]
fn responses_parked_members_cross_as_their_slots_or_drop() {
    let body = json!({"model": "gpt", "input": "hi",
        "metadata": {"a": "1"}, "service_tier": "flex", "store": false,
        "safety_identifier": "sid", "prompt_cache_key": "pck"});
    let carried = json!({"metadata": {"a": "1"}, "service_tier": "flex", "store": false,
        "safety_identifier": "sid", "prompt_cache_key": "pck"});
    for egress in ["openai", "responses"] {
        let out = cross("responses", egress, &body);
        for k in MOVED {
            assert_eq!(out.get(k), carried.get(k), "{egress} {k}: {out}");
        }
    }

    for egress in ["anthropic", "cohere"] {
        let out = cross("responses", egress, &body);
        for k in MOVED {
            assert!(out.get(k).is_none(), "{egress} {k}: {out}");
        }
    }

    let out = cross("responses", "gemini", &body);
    assert_eq!(out.get("labels"), Some(&json!({"a": "1"})), "{out}");
    assert_eq!(out.get("serviceTier"), Some(&json!("flex")), "{out}");
    assert_eq!(out.get("store"), Some(&json!(false)), "{out}");
    for k in [
        "metadata",
        "service_tier",
        "safety_identifier",
        "prompt_cache_key",
    ] {
        assert!(out.get(k).is_none(), "gemini {k}: {out}");
    }

    let out = cross("responses", "bedrock", &body);
    assert_eq!(
        out.get("requestMetadata"),
        Some(&json!({"a": "1"})),
        "{out}"
    );
    assert_eq!(
        out.get("serviceTier"),
        Some(&json!({"type": "flex"})),
        "{out}"
    );
    for k in MOVED {
        assert!(out.get(k).is_none(), "bedrock {k}: {out}");
    }
}

/// Anthropic `service_tier` → every dialect: the IR tier in each dialect's word, or dropped.
#[test]
fn anthropic_parked_service_tier_crosses_as_its_slot_or_drops() {
    let body = |tier: &str| {
        json!({"model": "m", "max_tokens": 64, "service_tier": tier,
               "messages": [{"role": "user", "content": "hi"}]})
    };
    for (tier, openai, bedrock, gemini) in [
        (
            "standard_only",
            Some("default"),
            Some(json!({"type": "default"})),
            Some("standard"),
        ),
        ("auto", Some("auto"), None, None),
    ] {
        for egress in ["openai", "responses"] {
            let out = cross("anthropic", egress, &body(tier));
            assert_eq!(
                out.get("service_tier").and_then(|v| v.as_str()),
                openai,
                "{tier} {egress}: {out}"
            );
        }
        let out = cross("anthropic", "anthropic", &body(tier));
        assert_eq!(out.get("service_tier"), Some(&json!(tier)), "{out}");
        let out = cross("anthropic", "bedrock", &body(tier));
        assert_eq!(out.get("serviceTier").cloned(), bedrock, "{tier}: {out}");
        let out = cross("anthropic", "gemini", &body(tier));
        assert_eq!(
            out.get("serviceTier").and_then(|v| v.as_str()),
            gemini,
            "{tier} gemini: {out}"
        );
        assert!(out.get("service_tier").is_none(), "{tier} gemini: {out}");
        let out = cross("anthropic", "cohere", &body(tier));
        for key in ["service_tier", "serviceTier"] {
            assert!(out.get(key).is_none(), "{tier} cohere {key}: {out}");
        }
    }
}

#[test]
fn gemini_service_tier_and_store_cross_both_ways() {
    let gemini = |tier: &str| {
        json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}],
               "serviceTier": tier, "store": true})
    };
    for (tier, openai) in [
        ("standard", "default"),
        ("flex", "flex"),
        ("priority", "priority"),
    ] {
        for egress in ["openai", "responses"] {
            let out = cross("gemini", egress, &gemini(tier));
            assert_eq!(
                out.get("service_tier"),
                Some(&json!(openai)),
                "{tier} {egress}: {out}"
            );
            assert_eq!(out.get("store"), Some(&json!(true)), "{egress}: {out}");
        }
    }

    let out = cross("gemini", "openai", &gemini("unspecified"));
    assert!(out.get("service_tier").is_none(), "{out}");

    let openai = |tier: &str| {
        json!({"model": "m", "messages": [{"role": "user", "content": "hi"}],
               "service_tier": tier, "store": false})
    };
    for (tier, gemini_word) in [
        ("default", Some("standard")),
        ("flex", Some("flex")),
        ("priority", Some("priority")),
        ("auto", None),
        ("scale", None),
    ] {
        let out = cross("openai", "gemini", &openai(tier));
        assert_eq!(
            out.get("serviceTier").and_then(|v| v.as_str()),
            gemini_word,
            "{tier}: {out}"
        );
        assert_eq!(out.get("store"), Some(&json!(false)), "{out}");
    }
}

/// Gemini -> Gemini through the IR keeps the caller's exact `serviceTier`, a word the slot cannot
/// reproduce included (the row is parked).
#[test]
fn gemini_service_tier_same_dialect_keeps_the_raw_word() {
    for tier in ["standard", "unspecified"] {
        let body = json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                          "serviceTier": tier, "store": false});
        let req = protocol_for("gemini")
            .expect("gemini")
            .reader()
            .read_request(&tree::shared(&body))
            .expect("read");
        let out = tree::own(
            &protocol_for("gemini")
                .expect("gemini")
                .writer()
                .write_request(crate::codec::test_host::HOST, &req),
        );
        assert_eq!(out.get("serviceTier"), Some(&json!(tier)), "{out}");
        assert_eq!(out.get("store"), Some(&json!(false)), "{out}");
    }
}

#[test]
fn bedrock_output_config_effort_crosses_as_the_reasoning_ask() {
    let body = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}],
                      "outputConfig": {"effort": "high"}});
    let out = cross("bedrock", "openai", &body);
    assert_eq!(out.get("reasoning_effort"), Some(&json!("high")), "{out}");

    let mut req = protocol_for("bedrock")
        .expect("bedrock")
        .reader()
        .read_request(&tree::shared(&body))
        .expect("read");
    req.extra.clear();
    let adaptive = crate::codec::egress_prep::LaneCaps {
        anthropic_adaptive_thinking: true,
        ..Default::default()
    };
    let out = protocol_for("anthropic")
        .expect("anthropic")
        .writer()
        .write_request_for_lane(
            crate::codec::test_host::HOST,
            &req,
            "claude-opus-4-7",
            &adaptive,
        );
    assert_eq!(
        tree::at(&tree::own(&out), "/output_config/effort"),
        Some(&json!("high")),
        "{out}"
    );
    assert_eq!(
        tree::at(&tree::own(&out), "/thinking/type"),
        Some(&json!("adaptive")),
        "{out}"
    );
    let out = cross("bedrock", "anthropic", &body);
    assert!(
        tree::at(&out, "/thinking/budget_tokens").is_some_and(Value::is_u64),
        "a lane without adaptive thinking takes the effort as a budget: {out}"
    );
    assert!(tree::at(&out, "/output_config/effort").is_none(), "{out}");

    let low = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}],
                     "outputConfig": {"effort": "low"}});
    let both = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}],
                      "outputConfig": {"effort": "low"},
                      "additionalModelRequestFields":
                          {"thinking": {"type": "enabled", "budget_tokens": 2048}}});
    let out = cross("bedrock", "anthropic", &both);
    assert_eq!(
        tree::at(&tree::own(&tree::shared(&out)), "/thinking"),
        tree::at(
            &tree::own(&tree::shared(&cross("bedrock", "anthropic", &low))),
            "/thinking"
        ),
        "{out}"
    );
    assert_ne!(
        tree::at(&out, "/thinking/budget_tokens"),
        Some(&json!(2048)),
        "{out}"
    );
    assert!(tree::at(&out, "/output_config/effort").is_none(), "{out}");
}
