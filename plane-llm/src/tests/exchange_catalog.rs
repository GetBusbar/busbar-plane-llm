// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LIST-MODELS CATALOG: `GET /v1/models` and
//! `GET /v1beta/models` are the plane's CATALOG claims, answered with no unit, and the plane renders
//! the kernel's names in the envelope of the dialect the request names, byte for byte as the
//! previous release answered (the oracle's `neutrality|models-empty|surface` cell holds the same
//! bytes on the served binary).

use crate::exchange::catalog::{render_listing, BETA_PATH, PATH};

fn head<'a>(pairs: &[(&'a str, &'a str)]) -> Vec<(&'a [u8], &'a [u8])> {
    pairs
        .iter()
        .map(|(n, v)| (n.as_bytes(), v.as_bytes()))
        .collect()
}

fn body(path: &str, pairs: &[(&str, &str)]) -> String {
    let rendered = render_listing(path, &head(pairs), &[]);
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
    let rendered = render_listing(BETA_PATH, &head(&[]), &names);
    let value: serde_json::Value = serde_json::from_slice(&rendered.body).expect("JSON");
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
        let answer = render_listing(path, &[], &names);
        assert_eq!(answer.status, 200);
        let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"id": id, "object": "model", "created": 0, "owned_by": "busbar"})
        );
    }
    for path in ["/v1/models/hidden", "/v1/models/"] {
        let answer = render_listing(path, &[], &names);
        assert_eq!(answer.status, 404);
        let body: serde_json::Value = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(body["error"]["code"], "model_not_found");
        assert!(!String::from_utf8(answer.body).unwrap().contains("visible"));
    }
}
