// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LIST-MODELS CATALOG: `GET /v1/models` and
//! `GET /v1beta/models` are the plane's CATALOG claims, answered with no unit, and the plane renders
//! the kernel's names in the envelope of the dialect the request names, byte for byte as the
//! previous release answered (the oracle's `neutrality|models-empty|surface` cell holds the same
//! bytes on the served binary).

use crate::common::tree::{self, json, JsonContainerTrait, JsonValueTrait, Value};
use crate::exchange::catalog::{render_listing, BETA_PATH, PATH};

fn head<'a>(pairs: &[(&'a str, &'a str)]) -> Vec<(&'a [u8], &'a [u8])> {
    pairs
        .iter()
        .map(|(n, v)| (n.as_bytes(), v.as_bytes()))
        .collect()
}

fn body(path: &str, pairs: &[(&str, &str)]) -> String {
    let rendered = render_listing(crate::codec::test_host::HOST, path, &head(pairs), &[]);
    assert_eq!(rendered.status, 200, "{path} {pairs:?}");
    assert_eq!(
        rendered.fields,
        vec![("content-type".to_string(), b"application/json".to_vec())],
        "{path} {pairs:?}"
    );
    String::from_utf8(rendered.body).expect("a JSON body")
}

/// THE 1.5.5 BYTES, PER DIALECT, FOR AN EMPTY LIST: a request naming no dialect is answered in the
/// residual default's envelope; the anthropic fingerprint header and the gemini key header steer
/// the envelope on `/v1/models`; the `/v1beta` path names the gemini envelope.
#[test]
fn an_empty_listing_is_the_previous_releases_bytes_in_each_dialect() {
    let openai = r#"{"data":[],"object":"list"}"#;
    let anthropic = r#"{"data":[],"first_id":null,"has_more":false,"last_id":null}"#;
    let gemini = r#"{"models":[]}"#;
    assert_eq!(body(PATH, &[]), openai);
    assert_eq!(
        body(PATH, &[("anthropic-version", "2023-06-01")]),
        anthropic
    );
    assert_eq!(body(PATH, &[("x-goog-api-key", "k")]), gemini);
    assert_eq!(body(BETA_PATH, &[]), gemini);

    assert_eq!(body(PATH, &[("x-unrelated", "1")]), openai);
}

/// THE NAMES ARE THE KERNEL'S, IN ITS ORDER: the plane renders exactly what it is handed.
#[test]
fn the_names_are_rendered_in_the_order_the_kernel_hands_them() {
    let names = ["pool-b".to_string(), "pool-a".to_string(), "m".to_string()];
    let rendered = render_listing(crate::codec::test_host::HOST, BETA_PATH, &head(&[]), &names);
    let value: Value = tree::read(&rendered.body);
    let got: Vec<&str> = value["models"]
        .as_array()
        .expect("a models array")
        .iter()
        .map(|m| m["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(got, ["models/pool-b", "models/pool-a", "models/m"]);
}

/// THE CATALOG ROUTES ARE DECLARED: `GET` on each listing path and on the single-model lookup, each
/// flagged ROUTE_CATALOG so core answers it with `render(RENDER_CATALOG)` and no attempt.
#[test]
fn the_listing_paths_are_catalog_routes_on_get() {
    use crate::describe::{id, GET, POST, ROUTES};
    use busbar_plugin_abi::plane::ROUTE_CATALOG;
    let gemini = ROUTES
        .iter()
        .find(|r| r.id == id::GEMINI_STABLE)
        .expect("the Gemini stable generation route");
    assert_eq!(gemini.path, "/v1/models/{*rest}");
    assert_eq!(gemini.methods, POST);
    assert_eq!(gemini.flags & ROUTE_CATALOG, 0);
    for path in [PATH, BETA_PATH, "/v1/models/{*rest}"] {
        let route = ROUTES
            .iter()
            .find(|r| r.path == path && r.methods == GET)
            .unwrap_or_else(|| panic!("no route for GET {path}"));
        assert_eq!(route.methods, GET, "{path}");
        assert_eq!(route.flags & ROUTE_CATALOG, ROUTE_CATALOG, "GET {path}");
    }
    assert_eq!(
        ROUTES
            .iter()
            .filter(|r| r.flags & ROUTE_CATALOG != 0)
            .count(),
        3,
        "two listing paths and the single-model lookup are catalogs"
    );
}

#[test]
fn single_model_lookup_returns_only_a_caller_visible_model_object() {
    let names = vec!["visible".to_string(), "ft:model:tenant".to_string()];
    for (path, id) in [
        ("/v1/models/visible", "visible"),
        ("/v1/models/ft%3Amodel%3Atenant", "ft:model:tenant"),
    ] {
        let answer = render_listing(crate::codec::test_host::HOST, path, &[], &names);
        assert_eq!(answer.status, 200);
        let body: Value = tree::read(&answer.body);
        assert_eq!(
            body,
            json!({"id": id, "object": "model", "created": 0, "owned_by": "busbar"})
        );
    }
    for path in ["/v1/models/hidden", "/v1/models/"] {
        let answer = render_listing(crate::codec::test_host::HOST, path, &[], &names);
        assert_eq!(answer.status, 404);
        let body: Value = tree::read(&answer.body);
        assert_eq!(body["error"]["code"], "model_not_found");
        assert!(!String::from_utf8(answer.body).unwrap().contains("visible"));
    }
}

/// v1.5.5 LIST SHAPE, PER DIALECT, WITH NAMES: each model object carries exactly the fields the
/// previous release answered (gemini: name,
/// displayName, supportedGenerationMethods; openai: id, object, created, owned_by). ANTHROPIC is the
/// one deliberate difference (PM decision, 19 Nov 2026 ~21:25): it answers the 1.5.5 members plus the
/// required metadata of the Anthropic `ModelInfo` schema: callable local aliases are active;
/// unknown metadata is explicit null, because spec conformance outranks byte parity.
#[test]
fn model_catalog_list_shape_is_the_previous_releases_per_dialect() {
    let names = ["pool-a".to_string(), "m1".to_string()];
    let anthropic = render_listing(
        crate::codec::test_host::HOST,
        PATH,
        &head(&[("anthropic-version", "2023-06-01")]),
        &names,
    );
    assert_eq!(
        String::from_utf8(anthropic.body).unwrap(),
        concat!(
            r#"{"data":[{"capabilities":null,"created_at":"1970-01-01T00:00:00Z","deprecated_at":null,"display_name":"pool-a","id":"pool-a","lifecycle":"active","line":null,"max_input_tokens":null,"max_tokens":null,"retires_at":null,"type":"model"},"#,
            r#"{"capabilities":null,"created_at":"1970-01-01T00:00:00Z","deprecated_at":null,"display_name":"m1","id":"m1","lifecycle":"active","line":null,"max_input_tokens":null,"max_tokens":null,"retires_at":null,"type":"model"}],"#,
            r#""first_id":"pool-a","has_more":false,"last_id":"m1"}"#
        )
    );
    let gemini = render_listing(crate::codec::test_host::HOST, BETA_PATH, &head(&[]), &names);
    let value: Value = tree::read(&gemini.body);
    assert_eq!(
        value["models"][0],
        json!({"name": "models/pool-a", "displayName": "pool-a",
               "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]})
    );
    let openai = render_listing(crate::codec::test_host::HOST, PATH, &head(&[]), &names);
    let value: Value = tree::read(&openai.body);
    assert_eq!(value["object"], "list");
    assert_eq!(
        value["data"][1],
        json!({"id": "m1", "object": "model", "created": 0, "owned_by": "busbar"})
    );
}

#[test]
fn anthropic_model_retrieval_uses_catalog_metadata_and_caller_visibility() {
    let names = ["local:alias".to_string()];
    for fields in [
        head(&[("anthropic-version", "2023-06-01")]),
        head(&[("x-api-key", "caller")]),
    ] {
        let listing = render_listing(crate::codec::test_host::HOST, PATH, &fields, &names);
        let listed: Value = tree::read(&listing.body);
        assert_eq!(listing.status, 200);
        assert_eq!(listed["data"].as_array().unwrap().len(), 1);
        let model = &listed["data"][0];
        assert_eq!(model["id"], "local:alias");
        assert_eq!(model["display_name"], "local:alias");
        assert_eq!(model["type"], "model");
        assert_eq!(model["lifecycle"], "active");
        for key in [
            "capabilities",
            "max_input_tokens",
            "max_tokens",
            "deprecated_at",
            "retires_at",
            "line",
        ] {
            assert_eq!(model.get(key), Some(&json!(null)), "unknown {key}");
        }
        let retrieved = render_listing(
            crate::codec::test_host::HOST,
            "/v1/models/local%3Aalias",
            &fields,
            &names,
        );
        assert_eq!(retrieved.status, 200);
        assert_eq!(tree::read(&retrieved.body), *model);
        for path in ["/v1/models/hidden", "/v1/models/"] {
            let missing = render_listing(crate::codec::test_host::HOST, path, &fields, &names);
            assert_eq!(missing.status, 404);
            let error: Value = tree::read(&missing.body);
            assert_eq!(error["type"], "error");
            assert_eq!(error["error"]["type"], "not_found_error");
        }
        assert_eq!(
            render_listing(
                crate::codec::test_host::HOST,
                "/v1/models/local%3Aalias",
                &fields,
                &[]
            )
            .status,
            404
        );
    }
}

/// A SCOPED KEY NEVER SEES A MODEL IT CANNOT CALL: the plane renders only the names the kernel
/// lists for the caller; a name not handed over appears in no dialect's list and its lookup is a
/// 404 that does not echo any listed name.
#[test]
fn model_catalog_never_renders_a_name_the_kernel_did_not_hand_over() {
    let shown = ["allowed".to_string()];
    for (path, pairs) in [
        (PATH, vec![]),
        (PATH, vec![("anthropic-version", "2023-06-01")]),
        (PATH, vec![("x-goog-api-key", "k")]),
        (BETA_PATH, vec![]),
    ] {
        let text = String::from_utf8(
            render_listing(crate::codec::test_host::HOST, path, &head(&pairs), &shown).body,
        )
        .unwrap();
        assert!(text.contains("allowed"), "{path} {pairs:?}");
        assert!(!text.contains("secret-pool"), "{path} {pairs:?}");
    }
    let lookup = render_listing(
        crate::codec::test_host::HOST,
        "/v1/models/secret-pool",
        &[],
        &shown,
    );
    assert_eq!(lookup.status, 404);
    let text = String::from_utf8(lookup.body).unwrap();
    assert!(!text.contains("allowed") && !text.contains("secret-pool"));
    let empty = render_listing(
        crate::codec::test_host::HOST,
        "/v1/models/allowed",
        &[],
        &[],
    );
    assert_eq!(empty.status, 404);
}
