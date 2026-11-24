// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! One attempt's far end, read off the `Target` core chose (`crate::plane::lane`): the member's dialect,
//! wire model, base path, plane-owned provider keys and route parameters become the one lane the attempt
//! is written for; a member this plane cannot serve is declined, never dialled.

use super::*;
use crate::codec::egress_prep::MaxOutputKey;

fn target<'a>(protocol: &'a str, member: &'a str, provider: &'a str) -> TargetView<'a> {
    TargetView {
        protocol,
        member,
        base_path: "",
        upstream: "member-a",
        provider,
        params: Params::default(),
    }
}

#[test]
fn a_glob_matches_only_what_its_stars_allow() {
    for (pattern, text, matches) in [
        ("gpt-4o", "gpt-4o", true),
        ("gpt-4o", "gpt-4o-mini", false),
        ("gpt-*", "gpt-4o", true),
        ("*-mini", "gpt-4o-mini", true),
        ("*-mini", "gpt-4o", false),
        ("o*-preview", "o1-preview", true),
        ("a*b*c", "a-x-b-y-c", true),
        ("a*b*c", "a-x-c-y-b", false),
        ("ab*ba", "aba", false),
        ("*", "", true),
    ] {
        assert_eq!(glob_match(pattern, text), matches, "{pattern} ~ {text}");
    }
}

#[test]
fn empty_provider_keys_read_as_none_and_garbage_does_not_read() {
    for empty in ["", "  ", "{}"] {
        let keys = ProviderKeys::read(empty).expect("an empty entry reads");
        assert!(keys.error_map.is_empty());
        assert!(keys.rest.is_empty());
        assert_eq!(keys.caps("m"), LaneCaps::default());
    }
    assert!(ProviderKeys::read("[]").is_err());
    assert!(ProviderKeys::read(r#"{"max_output_key": "typo"}"#).is_err());
    assert!(ProviderKeys::read(r#"{"model_capabilities": [{"modls": []}]}"#).is_err());
}

/// The provider's switches apply to every model; the first `model_capabilities` row whose glob matches
/// the wire model refines them.
#[test]
fn the_first_matching_capability_row_refines_the_providers_switches() {
    let keys = ProviderKeys::read(
        r#"{"max_output_key": "max_completion_tokens", "native_structured_output": true,
            "model_capabilities": [
              {"models": ["o1-*"], "reasoning_none": true, "max_output_key": "max_tokens"},
              {"models": ["*"], "thinking_always_on": true}]}"#,
    )
    .expect("the keys read");
    let o1 = keys.caps("o1-preview");
    assert_eq!(o1.max_output_key, MaxOutputKey::MaxTokens);
    assert!(o1.native_structured_output);
    assert!(o1.reasoning_none);
    assert!(
        !o1.thinking_always_on,
        "only the first matching row applies"
    );
    let other = keys.caps("gpt-4o");
    assert_eq!(other.max_output_key, MaxOutputKey::MaxCompletionTokens);
    assert!(other.thinking_always_on);
    assert!(!other.reasoning_none);
}

/// A provider may serve several dialects: a key another dialect names is not sent here, and an invalid
/// value of one this dialect names refuses the attempt.
#[test]
fn a_dialects_options_are_the_keys_it_names() {
    let keys = ProviderKeys::read(
        r#"{"OpenAI-Project": "project_1", "anthropic-beta": ["feature-1"], "error_map": {}}"#,
    )
    .expect("the keys read");
    let openai = keys.options("m", "openai", false).expect("valid");
    assert_eq!(openai.len(), 1);
    assert_eq!(openai[0].wire, "openai-project");
    let anthropic = keys.options("m", "anthropic", false).expect("valid");
    assert_eq!(anthropic.len(), 1);
    assert_eq!(anthropic[0].wire, "anthropic-beta");
    assert!(keys
        .options("m", "cohere", false)
        .expect("valid")
        .is_empty());

    let bad = ProviderKeys::read(r#"{"OpenAI-Project": "bad project"}"#).expect("the keys read");
    assert!(bad.options("m", "openai", false).is_err());
}

#[test]
fn route_parameters_read_what_this_plane_shapes_with_and_ignore_the_rest() {
    let params = Params::read([
        ("default_max_tokens", &b"512"[..]),
        ("reasoning", b"true"),
        ("prompt_caching", b" true "),
        ("context_max", b"128000"),
        ("someone_elses", b"x"),
    ]);
    assert_eq!(
        params,
        Params {
            path: None,
            default_max_tokens: Some(512),
            reasoning: true,
            prompt_caching: true,
            context_max: Some(128_000),
        }
    );
    let unreadable = Params::read([
        ("default_max_tokens", &b"lots"[..]),
        ("reasoning", b"yes"),
        ("context_max", b"\xff"),
    ]);
    assert_eq!(unreadable, Params::default());
}

/// The lane of a member speaking another dialect than the caller: its dialect, the wire model it is
/// sent when core names one, its base path without a trailing slash and its route parameters.
#[test]
fn a_targets_lane_carries_its_dialect_wire_model_base_and_parameters() {
    let mut view = target("anthropic", "claude-wire", "{}");
    view.base_path = "/proxy/";
    view.params = Params {
        path: None,
        default_max_tokens: Some(1024),
        reasoning: true,
        prompt_caching: false,
        context_max: Some(200_000),
    };
    let lane = of_target(&view, "openai", "claude").expect("served");
    assert_eq!(lane.dialect, "anthropic");
    assert_eq!(lane.model, "claude", "the model the caller named");
    assert_eq!(lane.upstream_model.as_deref(), Some("claude-wire"));
    assert_eq!(lane.provider, "member-a");
    assert_eq!(lane.path_base.as_deref(), Some("/proxy"));
    assert_eq!(lane.default_max_tokens, Some(1024));
    assert_eq!(lane.context_max, Some(200_000));
    assert!(lane.reasoning);
    assert!(!lane.invoke);

    let same = of_target(&target("", "", ""), "openai", "gpt-4o").expect("served");
    assert_eq!(same.dialect, "openai", "no dialect: the caller's own");
    assert_eq!(same.upstream_model, None, "no wire model: the asked one");
    assert_eq!(same.path_base, None);
}

#[test]
fn the_invoke_envelope_carries_anthropic_with_no_static_heads() {
    let lane = of_target(
        &target(crate::exchange::invoke::PROTOCOL, "", ""),
        "anthropic",
        "claude",
    )
    .expect("served");
    assert!(lane.invoke);
    assert_eq!(lane.dialect, crate::codec::registry::INVOKE_BODY);
    assert!(lane.statics.is_empty());
}

/// A member this plane cannot write for is declined with a reason, never dialled.
#[test]
fn an_unservable_member_is_declined_with_its_reason() {
    let unknown = of_target(&target("not-a-dialect", "", ""), "openai", "m").unwrap_err();
    assert!(unknown.0.contains("not-a-dialect"), "{}", unknown.0);
    let garbage = of_target(&target("openai", "", "[1]"), "openai", "m").unwrap_err();
    assert!(garbage.0.contains("do not read"), "{}", garbage.0);
    let cache_ttl = of_target(
        &target(
            "openai",
            "",
            r#"{"model_capabilities": [{"models": ["*"], "responses_cache_ttl": true}]}"#,
        ),
        "openai",
        "m",
    )
    .unwrap_err();
    assert!(
        cache_ttl.0.contains("responses_cache_ttl"),
        "{}",
        cache_ttl.0
    );
    let bad_option = of_target(
        &target("openai", "", r#"{"OpenAI-Project": "bad project"}"#),
        "openai",
        "m",
    );
    assert!(bad_option.is_err());
}

/// The one-lane tables an attempt is written from: the lane under its member, and the instance's
/// shaping defaults.
#[test]
fn the_shaping_of_a_lane_holds_it_under_its_member_with_the_instance_defaults() {
    let settings = Settings {
        default_max_tokens: 2048,
        ..Settings::default()
    };
    let lane = of_target(&target("", "", ""), "openai", "gpt-4o").expect("served");
    let shaping = shaping_of(lane, &settings);
    assert!(shaping.lane("member-a").is_some());
    assert!(shaping.pools.is_empty());
    assert_eq!(shaping.default_max_tokens, 2048);
    assert_eq!(shaping.reasoning_budgets, settings.reasoning_budgets);
}

fn path_lane(dialect: &str, path: Option<&str>, base: &str, provider: &str) -> Lane {
    let mut view = target(dialect, "wire-model", provider);
    view.base_path = base;
    view.params = Params::read(path.into_iter().map(|p| ("path", p.as_bytes())));
    of_target(&view, "openai", "alias").expect("validated target")
}

fn attempt_for(lane: Lane, caller_query: &str) -> crate::exchange::attempt::FarRequest {
    let headers: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let target = format!("/v1/chat/completions{caller_query}");
    let arrived = crate::exchange::arrive::arrive(
        "POST",
        &target,
        headers,
        br#"{"model":"alias","messages":[{"role":"user","content":"hi"}]}"#,
        &(),
    )
    .expect("arrives");
    crate::exchange::attempt::build(
        &crate::common::TestHost,
        &arrived,
        headers,
        &shaping_of(lane, &Settings::default()),
        "pool",
        "member-a",
    )
    .expect("prepared attempt")
}

#[test]
fn native_route_path_precedes_defaults_and_base_without_changing_body_shaping() {
    for (dialect, path, base, expected) in [
        ("openai", None, "", "/v1/chat/completions"),
        ("openai", Some("/chat/completions"), "", "/chat/completions"),
        (
            "openai",
            Some("/a b/model:1?literal=a%2Fb"),
            "",
            "/a%20b/model%3A1?literal=a%2Fb",
        ),
        (
            "anthropic",
            None,
            "/v1/projects/p/models/",
            "/v1/projects/p/models/wire-model%3ArawPredict",
        ),
        (
            "anthropic",
            Some("/fixed:invoke?region=x"),
            "/v1/projects/p/models/",
            "/fixed%3Ainvoke?region=x",
        ),
    ] {
        let lane = path_lane(dialect, path, base, "{}");
        assert_eq!(lane.path.as_deref(), path, "{dialect}");
        assert_eq!(
            lane.path_base.as_deref(),
            (!base.is_empty()).then(|| base.trim_end_matches('/'))
        );
        let request = attempt_for(lane, "");
        assert_eq!(request.target, expected, "{dialect} {path:?} {base}");
        let body: serde_json::Value =
            crate::codec::json::legacy::parse(&request.body).expect("body");
        if dialect == "anthropic" && !base.is_empty() {
            assert!(body.get("model").is_none());
            assert_eq!(body["anthropic_version"], "vertex-2023-10-16");
        } else {
            assert_eq!(body["model"], "wire-model");
        }
        assert!(body["messages"].is_array());
    }
}

#[test]
fn native_static_query_precedes_caller_then_provider_option_precedence_applies() {
    use crate::options::Precedence;
    for (path, caller, force, expected) in [
        (
            "/fixed?api-version=static&keep=one",
            "?api-version=caller&keep=two&extra=a%2Fb",
            false,
            "/fixed?api-version=static&keep=one&extra=a%2Fb",
        ),
        (
            "/fixed",
            "?api-version=caller",
            false,
            "/fixed?api-version=caller",
        ),
        ("/fixed", "", false, "/fixed?api-version=provider"),
        (
            "/fixed?%61pi-version=static&keep=one",
            "?api-version=caller&extra=a%2Fb",
            true,
            "/fixed?keep=one&extra=a%2Fb&api-version=provider",
        ),
    ] {
        let mut lane = path_lane("openai", Some(path), "", r#"{"api-version":"provider"}"#);
        if force {
            // Exercise the existing forced-option mechanism; no new configurable query option.
            lane.options[0].precedence = Precedence::Forced;
        }
        assert_eq!(attempt_for(lane, caller).target, expected);
    }
}

#[test]
fn native_static_probe_path_is_encoded_before_provider_query_options() {
    for (path, expected) in [
        (None, "/v1/chat/completions?api-version=provider"),
        (
            Some("/chat/completions"),
            "/chat/completions?api-version=provider",
        ),
        (
            Some("/model:a?api-version=static"),
            "/model%3Aa?api-version=static",
        ),
    ] {
        let lane = path_lane("openai", path, "", r#"{"api-version":"provider"}"#);
        let request =
            crate::exchange::probe::request(&crate::common::TestHost, &lane).expect("probe");
        assert_eq!(request.target, expected);
        let body: serde_json::Value =
            crate::codec::json::legacy::parse(&request.body).expect("body");
        assert_eq!(body["model"], "wire-model");
    }
    let lane = path_lane("bedrock", Some("/model/wire:1/invoke?trace=one"), "", "{}");
    let request = crate::exchange::probe::request(&crate::common::TestHost, &lane).expect("probe");
    assert_eq!(request.target, "/model/wire%3A1/invoke?trace=one");
    // This verifies the emitted signing input, not an actual credential/signature producer.
    let (wire, _) =
        crate::exchange::attempt::wire_and_canonical_path(lane.path.as_deref().expect("static"));
    assert_eq!(request.target, wire);
}

#[test]
fn native_path_base_probe_decline_is_preserved_with_or_without_static_path() {
    for path in [None, Some("/fixed:invoke")] {
        let lane = path_lane("anthropic", path, "/v1/projects/p/models", "{}");
        assert!(crate::exchange::probe::request(&crate::common::TestHost, &lane).is_none());
    }
}
