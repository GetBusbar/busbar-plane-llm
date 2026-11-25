// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The list-models catalog, rendered: `GET /v1/models` and `GET /v1beta/models` answer the names the
//! kernel lists for the caller in the envelope of the dialect the request names (answered with no
//! unit; the plane renders, the kernel lists). Model retrieval selects one
//! name from that same caller-visible list and uses the requested dialect's model object.

use super::refuse::{self, Rendered};
use crate::codec::proto_codec::PROTO_ANTHROPIC;
use crate::codec::protocol::ProtocolDecl;

use crate::codec::DECLS;

/// The path the catalog's detection reads for a `/v1beta` listing: the dialect convention that
/// names the model-scoped surface.
const BETA_SNIFF_PATH: &str = "/v1beta/models/";
/// The path the catalog's detection reads for every other listing.
const SNIFF_PATH: &str = "/v1/models";
/// The listing route of the `/v1beta` convention.
pub const BETA_PATH: &str = "/v1beta/models";
/// The listing route every dialect shares.
pub const PATH: &str = "/v1/models";
/// Single-model lookup, using only the caller-visible catalog names.
pub const MODEL_PATH_PREFIX: &str = "/v1/models/";

/// The dialect a listing at `path` answers in, read off the request's head `fields` (lower-case
/// names, every value in arrival order): the fingerprint headers the dialects declare, each with
/// its first value, then the tightest claim over the sniff path, then the residual default.
#[must_use]
pub fn dialect(path: &str, fields: &[(&[u8], &[u8])]) -> Option<&'static ProtocolDecl> {
    let mut sniff: Vec<(&[u8], &[u8])> = Vec::new();
    for decl in DECLS.iter().filter(|d| d.codec.is_some()) {
        for name in decl.list_models_fingerprint_headers {
            let first = fields
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name.as_bytes()));
            if let Some((_, value)) = first {
                if !sniff
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(name.as_bytes()))
                {
                    sniff.push((name.as_bytes(), *value));
                }
            }
        }
    }
    let sniff_path = if path == BETA_PATH {
        BETA_SNIFF_PATH
    } else {
        SNIFF_PATH
    };
    DECLS
        .iter()
        .filter_map(|d| d.claim_over(sniff_path, &sniff).map(|s| (s, *d)))
        .min_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, d)| d)
        .or_else(|| DECLS.iter().copied().find(|d| d.residual_default))
}

/// RENDER the listing of `names` for a request at `path` with head `fields`: `200`, a JSON body in
/// the dialect's list envelope, `content-type: application/json`.
#[must_use]
pub fn render_listing(
    host: &dyn crate::codec::cells::CodecHost,
    path: &str,
    fields: &[(&[u8], &[u8])],
    names: &[String],
) -> Rendered {
    const MISSING: &str = "The model does not exist or is not available.";
    let dialect = dialect(path, fields);
    if let Some(encoded) = path.strip_prefix(MODEL_PATH_PREFIX) {
        let requested = super::arrive::percent_decode(encoded);
        let found = names
            .iter()
            .find(|name| !requested.is_empty() && **name == requested);
        if found.is_none() && dialect.is_some_and(|d| d.name == PROTO_ANTHROPIC) {
            return refuse::render(
                host,
                PROTO_ANTHROPIC,
                404,
                crate::codec::protocol::KIND_NOT_FOUND,
                MISSING,
                0,
            );
        }
        let value = found.map_or_else(
            || {
                serde_json::json!({"error": {
                    "message": MISSING,
                    "type": "invalid_request_error", "param": null, "code": "model_not_found"
                }})
            },
            |name| {
                let build = dialect
                    .and_then(|d| d.model_object)
                    .unwrap_or(crate::codec::registry::default_model_object);
                build(name)
            },
        );
        return Rendered {
            status: if found.is_some() { 200 } else { 404 },
            fields: vec![("content-type".to_string(), b"application/json".to_vec())],
            body: serde_json::to_vec(&value).unwrap_or_default(),
        };
    }
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let value = dialect
        .and_then(|d| d.models_list_envelope)
        .map_or_else(|| serde_json::json!({}), |build| build(&names));
    Rendered {
        status: 200,
        fields: vec![(
            "content-type".to_string(),
            crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
        )],
        body: crate::codec::json::legacy::to_vec(&value).unwrap_or_default(),
    }
}
