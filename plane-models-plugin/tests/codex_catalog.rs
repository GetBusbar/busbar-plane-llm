// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Catalog behavior through the existing authenticated plane render boundary.
//! Core supplies the visible names; these tests never manufacture an authorization decision.

use std::sync::Arc;

use busbar_plugin_abi::plane as p;
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::encode_catalog;
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort};
use serde_json::{json, Value};

const QUERY: &str = "catalog=codex&client_version=0.169.0";
const PROFILES: &[u8] = br#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[
  {"alias":"claude-bedrock","display_name":"Claude on Bedrock","context_window":32768},
  {"alias":"gemini","context_window":65536},
  {"alias":"hidden","context_window":8192}
]}}}"#;

fn port(config: &[u8]) -> Arc<dyn PlanePort> {
    Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .expect("admit the plane")
        .open_plane("models", config)
        .expect("open the plane")
}

#[derive(Default)]
struct Answer {
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON answer")
    }
}

fn render(
    port: &dyn PlanePort,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    names: &[&str],
) -> Answer {
    let headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| Pair {
            name: Str::new(name),
            value: Bytes::new(value.as_bytes()),
        })
        .collect();
    let request = PlaneIn {
        route: 8,
        flags: 0,
        auth: p::AUTH_PRINCIPAL,
        method: "GET",
        path,
        query,
        headers: &headers,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut catalog = Reply::new();
    encode_catalog(&mut catalog, names).expect("encode authorized names");
    let mut answer = Answer::default();
    port.render(
        &request,
        p::RENDER_CATALOG,
        catalog.as_bytes(),
        &mut |out| match out {
            PlaneOut::Respond { status } => answer.status = Some(status),
            PlaneOut::Header(name, value) => answer.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(body) => answer.body.extend_from_slice(body),
            PlaneOut::End => answer.ended = true,
            _ => panic!("catalog must only answer the client"),
        },
    )
    .expect("render the catalog");
    assert!(answer.ended);
    answer
}

#[test]
fn codex_catalog_empty_uses_explicit_representation() {
    // Existing settings already open on the red commit; this must fail on the envelope, not compilation.
    let plane = port(br#"{"format":2}"#);
    let answer = render(&*plane, "/v1/models", QUERY, &[], &["unprofiled"]);
    assert_eq!(answer.status, Some(200));
    assert_eq!(answer.json(), json!({"models":[]}));
    assert!(answer
        .headers
        .iter()
        .any(|(name, value)| name == "cache-control" && value == b"private, no-store"));
}

#[test]
fn codex_catalog_only_projects_visible_profiled_names_in_core_order() {
    let plane = port(PROFILES);
    let answer = render(
        &*plane,
        "/v1/models",
        QUERY,
        &[],
        &["gemini", "unprofiled", "claude-bedrock", "gemini"],
    );
    assert_eq!(answer.status, Some(200));
    let body = answer.json();
    let models = body["models"].as_array().expect("Codex models");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["slug"], "gemini");
    assert_eq!(models[0]["display_name"], "gemini");
    assert_eq!(models[0]["context_window"], 65536);
    assert_eq!(models[1]["slug"], "claude-bedrock");
    assert_eq!(models[1]["display_name"], "Claude on Bedrock");
    assert_eq!(models[1]["priority"], 1);
    for model in models {
        assert_eq!(model["supported_reasoning_levels"], json!([]));
        assert_eq!(model["supports_reasoning_summary_parameter"], false);
        assert_eq!(model["include_apps_usage_instructions"], false);
        assert_eq!(model["input_modalities"], json!(["text"]));
        assert_eq!(
            model["truncation_policy"],
            json!({"mode":"bytes","limit":10000})
        );
        assert_eq!(model["max_context_window"], model["context_window"]);
        assert_eq!(model["visibility"], "list");
        assert_eq!(model["shell_type"], "unified_exec");
        assert!(model["base_instructions"]
            .as_str()
            .expect("instructions")
            .contains("permissions and sandbox"));
        assert!(model.get("guardian").is_none());
        assert!(model.get("model_messages").is_none());
    }
    assert!(!String::from_utf8(answer.body).unwrap().contains("hidden"));
    assert_eq!(
        render(&*plane, "/v1/models", QUERY, &[], &[]).json(),
        json!({"models":[]})
    );
}

#[test]
fn long_unprofiled_names_remain_visible_in_native_catalogs_and_are_omitted_from_codex() {
    let plane = port(PROFILES);
    let long_name = "é".repeat(129);
    let names = [long_name.as_str(), "gemini"];

    let native = render(&*plane, "/v1/models", "", &[], &names);
    assert_eq!(native.status, Some(200));
    let body = native.json();
    let models = body["data"].as_array().expect("native models");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["id"], long_name.as_str());
    assert_eq!(models[1]["id"], "gemini");

    let codex = render(&*plane, "/v1/models", QUERY, &[], &names);
    assert_eq!(codex.status, Some(200));
    let body = codex.json();
    let models = body["models"].as_array().expect("Codex models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["slug"], "gemini");
    assert_eq!(models[0]["priority"], 0);

    let codex = render(&*plane, "/v1/models", QUERY, &[], &names[..1]);
    assert_eq!(codex.status, Some(200));
    assert_eq!(codex.json(), json!({"models":[]}));
}

#[test]
fn ordinary_catalog_keeps_native_envelopes_and_ignores_unmarked_versions() {
    let plane = port(br#"{"format":2}"#);
    for headers in [
        vec![],
        vec![("x-api-key", "test")],
        vec![("authorization", "Bearer test"), ("x-api-key", "test")],
        vec![("AnThRoPiC-VeRsIoN", "2023-06-01")],
    ] {
        let baseline = render(
            &*plane,
            "/v1/models",
            "",
            &headers,
            &["CLAUDE-a", "anthropic.b", "coding"],
        );
        for query in [
            "limit=1000",
            "client_version=another-app",
            "limit=1000&client_version=%FF",
            "unrelated=%",
        ] {
            let answer = render(
                &*plane,
                "/v1/models",
                query,
                &headers,
                &["CLAUDE-a", "anthropic.b", "coding"],
            );
            assert_eq!(answer.status, baseline.status);
            assert_eq!(answer.body, baseline.body, "{query}");
            assert!(answer.json()["data"].is_array());
            assert!(answer.json().get("models").is_none());
        }
    }
    for path in ["/v1beta/models", "/v1/models/visible"] {
        assert_eq!(
            render(&*plane, path, QUERY, &[], &["visible"]).body,
            render(&*plane, path, "", &[], &["visible"]).body
        );
    }
}

#[test]
fn codex_selector_is_strict_and_never_overrides_native_fingerprints() {
    let plane = port(br#"{"format":2}"#);
    for query in [
        "catalog=codex",
        "catalog=",
        "catalog=other",
        "catalog=codex&catalog=codex&client_version=0.169.0",
        "catalog=codex&client_version=0.169.0&client_version=0.169.0",
        "catalog=codex&client_version=0.158.0",
        "catalog=codex&client_version=0.0.0",
        "catalog=codex&client_version=0.169",
        "catalog=codex&client_version=0.169.0-beta",
        "catalog=codex&client_version=0.169.0+",
        "catalog=codex&client_version=%FF",
        "catalog=codex&client_version=0.169.0&other=%",
        "catalog=codex&client_version=0.169.0&%FF=x",
        "catalog=codex&client_version=999999999999999999999999999999999999.0.0",
    ] {
        let answer = render(&*plane, "/v1/models", query, &[], &["hidden"]);
        assert_eq!(answer.status, Some(400), "{query}: {}", answer.json());
        assert!(!String::from_utf8(answer.body).unwrap().contains("hidden"));
    }
    for headers in [
        [("AnThRoPiC-VeRsIoN", "2023-06-01")],
        [("x-goog-api-key", "test")],
    ] {
        assert_eq!(
            render(&*plane, "/v1/models", QUERY, &headers, &[]).status,
            Some(400)
        );
    }
    for query in [
        "%63atalog=codex&client_version=0.159.0",
        "client_version=0.169.0&catalog=codex&limit=1000",
        "catalog=codex&client_version=1.0.0",
    ] {
        assert_eq!(
            render(&*plane, "/v1/models", query, &[], &[]).json(),
            json!({"models":[]}),
            "{query}"
        );
    }
}

#[test]
fn codex_profiles_are_validated_before_a_generation_opens() {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new()).expect("admit");
    for profiles in [
        json!([{"alias":"same","context_window":8192},{"alias":"same","context_window":16384}]),
        json!([{"alias":"", "context_window":8192}]),
        json!([{"alias":" hidden", "context_window":8192}]),
        json!([{"alias":"m\n", "context_window":8192}]),
        json!([{"alias":"m", "context_window":0}]),
        json!([{"alias":"m", "context_window":2147483648u64}]),
        json!([{"alias":"m", "context_window":8192.0}]),
        json!([{"alias":"m", "context_window":8192, "reasoning":true}]),
        json!([{"alias":"m", "context_window":8192, "display_name":null}]),
    ] {
        let config = serde_json::to_vec(
            &json!({"format":3,"discovery":{"codex":{"version":1,"profiles":profiles}}}),
        )
        .unwrap();
        assert!(harness.open_plane("models", &config).is_err());
    }
    for config in [
        br#"{"format":3,"discovery":{"codex":{"version":2,"profiles":[]}}}"#.as_slice(),
        br#"{"format":2,"discovery":{"codex":{"version":1,"profiles":[]}}}"#,
    ] {
        assert!(harness.open_plane("models", config).is_err());
    }
    let profiles: Vec<_> = (0..1025)
        .map(|i| json!({"alias":format!("model-{i}"),"context_window":8192}))
        .collect();
    let config = serde_json::to_vec(
        &json!({"format":3,"discovery":{"codex":{"version":1,"profiles":profiles}}}),
    )
    .unwrap();
    assert!(harness.open_plane("models", &config).is_err());
}

#[test]
fn codex_descriptor_matches_the_frozen_baseline_without_extra_capabilities() {
    let plane = port(
        br#"{"format":3,"discovery":{"codex":{"version":1,"profiles":[
      {"alias":"coding-alias","display_name":"Coding model","context_window":32768}
    ]}}}"#,
    );
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/codex-catalog-v1.json")).unwrap();
    let answer = render(&*plane, "/v1/models", QUERY, &[], &["coding-alias"]);
    assert_eq!(answer.json(), expected);
}

#[test]
fn codex_profiles_enforce_utf8_bytes_and_whole_catalog_serialized_size() {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new()).expect("admit");
    let config = |profiles: Value| {
        serde_json::to_vec(
            &json!({"format":3,"discovery":{"codex":{"version":1,"profiles":profiles}}}),
        )
        .unwrap()
    };
    let valid_alias = "é".repeat(128);
    let valid = config(json!([{"alias":valid_alias,"context_window":2147483647u32}]));
    let plane = port(&valid);
    let answer = render(&*plane, "/v1/models", QUERY, &[], &[&valid_alias]);
    assert_eq!(answer.json()["models"][0]["context_window"], 2147483647u32);
    for profile in [
        json!({"alias":"é".repeat(129),"context_window":8192}),
        json!({"alias":"m","display_name":"é".repeat(129),"context_window":8192}),
        json!({"alias":"m","display_name":"\u{0085}","context_window":8192}),
        json!({"alias":"m","display_name":"name ","context_window":8192}),
    ] {
        assert!(harness
            .open_plane("models", &config(json!([profile])))
            .is_err());
    }
    // Below the count bound, but the full escaped descriptors exceed the byte bound.
    let profiles: Vec<_> = (0..1000).map(|i| json!({
        "alias":format!("model-{i}"), "display_name":"\\\"".repeat(128), "context_window":8192
    })).collect();
    assert!(harness
        .open_plane("models", &config(json!(profiles)))
        .is_err());
    // A small admitted set remains fully serializable; malformed inventory is never guessed.
    for name in ["", " m", "m ", "m\n", "m\u{007f}x"] {
        let answer = render(&*plane, "/v1/models", QUERY, &[], &[name]);
        assert_eq!(answer.status, Some(500));
        assert!(answer.json().get("models").is_none());
    }
}

#[test]
fn codex_profile_keys_are_exact_and_generations_do_not_share_metadata() {
    let first = port(PROFILES);
    let second = port(br#"{"format":3}"#);
    assert_eq!(
        render(&*first, "/v1/models", QUERY, &[], &["GEMINI"]).json(),
        json!({"models":[]})
    );
    let names = ["GEMINI", "gemini", "claude-bedrock", "hidden"];
    assert_eq!(
        render(&*first, "/v1/models", QUERY, &[], &names).json()["models"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        render(&*second, "/v1/models", QUERY, &[], &names).json(),
        json!({"models":[]})
    );
    // A different caller's visible inventory does not reuse the first caller's projection.
    let restricted = render(&*first, "/v1/models", QUERY, &[], &["gemini"]);
    let body = restricted.json();
    let models = body["models"].as_array().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["slug"], "gemini");
    assert!(!String::from_utf8(restricted.body)
        .unwrap()
        .contains("Bedrock"));
}
