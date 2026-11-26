// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The llm plane against its vendors' PUBLISHED, machine-readable specifications, for the surfaces no
//! third-party suite judges (card CM-11; CONFORMANCE-MATRIX rows L5, L17-L23, L26, L27, E4-E6). This
//! is OUR TEST, never called conformance: conformance is a third party's suite run as provided.
//!
//! Every document is kept verbatim in `vendor_spec/` and pinned by its SHA-256
//! ([`documents_are_the_pinned_publications`]); a case states what the publication says and holds
//! the plane to it, never the other way round:
//!
//! - Gemini: Google's `generativelanguage` v1beta discovery document, revision 20260923
//!   (`vendor_spec/gemini-v1beta-discovery-20260923.json`; its JSON-canonical SHA-256, keys sorted and
//!   no whitespace, is `fe47cc95...`, the reviewed copy the retired judge pinned). Resources
//!   `models.generateContent`, `models.streamGenerateContent`, `models.embedContent`,
//!   `models.batchEmbedContents`, `models.countTokens` and `models.list`.
//! - Gemini Interactions: the OpenAPI document Google publishes at
//!   <https://ai.google.dev/static/api/interactions.openapi.json> (OpenAPI 3.0.3, `info.version`
//!   v1beta), fetched 20 Nov 2026 and kept as `vendor_spec/gemini-interactions-openapi.json`.
//! - Gemini errors: AIP-193's HTTP/1.1+JSON representation of `google.rpc.Status`
//!   (`vendor_spec/google-aip-0193.md`, github.com/aip-dev/google.aip.dev at [`AIP_COMMIT`]) and the
//!   HTTP mapping of every `google.rpc.Code` (`vendor_spec/google-rpc-code.proto.txt`,
//!   github.com/googleapis/googleapis at [`GOOGLEAPIS_COMMIT`]). The discovery document describes no
//!   error body, so these two are the documents a Gemini error is held to.
//! - Bedrock: botocore's service model for `bedrock-runtime` 2023-09-30
//!   (`vendor_spec/botocore-bedrock-runtime-2023-09-30-service-2.json`, github.com/boto/botocore at
//!   [`BOTOCORE_COMMIT`]): operations `Converse` and `ConverseStream`, the `ConverseStreamOutput`
//!   event union and the exception shapes.
//! - Cohere: the OpenAPI document Cohere publishes (`vendor_spec/cohere-openapi.yaml`,
//!   github.com/cohere-ai/cohere-developer-experience at [`COHERE_COMMIT`]): `/v2/chat`, `/v2/embed`
//!   and `/v2/rerank`.
//!
//! The checker: an OpenAPI document is read by the SDK's pinned-document reader
//! (`busbar_plugin_test::spec::schema`, OpenAPI 3.0 under draft 4 with `nullable`, 3.1 under
//! 2020-12). The discovery document and the botocore model are not JSON Schema: each is first said in
//! JSON Schema by [`discovery_schemas`] and [`botocore_schemas`] (a proto message is closed, so a
//! member the document does not name is refused; a botocore structure is closed and a union holds
//! exactly one member) and then read by the same reader. [`the_checker_refuses_what_the_documents_refuse`]
//! proves it bites.
//!
//! The cases run through the safe test host exactly as the kernel's session task drives the plane
//! (request, `upstream` for the member core chose, FROM_UPSTREAM pieces, FROM_CORE answers, `end`,
//! `render`). Most stream cases send one far-end event per piece. The native recovery cases also
//! coalesce events in one callback. They hold:
//! (a) every answer and stream event the plane writes in its ingress dialect;
//! (b) every request the plane writes to a Gemini, Bedrock or Cohere far end;
//! (c) every error body to the document's shape for its status.
//! A failing case names the document, the pointer and the rule.

use std::sync::Arc;

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_abi::records::{commit, tag as rec_tag, RecPredRec, RecPutRec, Records, Reply};
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::spec;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::{
    encode_catalog, encode_committed, encode_lookup_hits, encode_refusal, encode_upstream_head,
    encode_work_answers,
};
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn, WorkAnswer};
use busbar_ports::PortError;
use serde_json::{json, Value};

#[path = "vendor_spec/readers.rs"]
mod readers;

/// The work references core answers this fixture's WORK_OPEN and WORK_FIND with, in core's one WK_REF
/// text form (32 lowercase hex digits, `busbar_ports::codec::plane::parse_work_reference`): the host
/// decodes a RUN_USAGE run through that parser, and any other text is the image's FAULT
/// BadRecords(Size), never a billed run.
const WORK_1: &str = "00000000000000000000000000000001";
const WORK_2: &str = "00000000000000000000000000000002";

// ---------------------------------------------------------------------------------------------------
// The publications.

/// The generativelanguage v1beta discovery document, revision 20260923.
const DISCOVERY: &[u8] = include_bytes!("vendor_spec/gemini-v1beta-discovery-20260923.json");
const DISCOVERY_NAME: &str = "gemini-v1beta-discovery-20260923.json";
const DISCOVERY_SHA256: &str = "bf9f0aa0b16a6b45ad6ee8647337425c9301e85f631a774f3edb15750b1e36af";

/// The Gemini Interactions OpenAPI document, fetched 20 Nov 2026.
const INTERACTIONS: &[u8] = include_bytes!("vendor_spec/gemini-interactions-openapi.json");
const INTERACTIONS_NAME: &str = "gemini-interactions-openapi.json";
const INTERACTIONS_SHA256: &str =
    "a85d974f98e66ba177124a84492b44e557dac22fdf35f545c0b9c8ef8803b351";

/// AIP-193 (errors) at [`AIP_COMMIT`].
const AIP_193: &[u8] = include_bytes!("vendor_spec/google-aip-0193.md");
const AIP_COMMIT: &str = "2739ccfe25b831fb5c67d2815cd8729e495c3738";
const AIP_193_SHA256: &str = "d76399f08a3a01256f75f567596e95f57eec9deb6f6f3b28333d80e8f012018a";

/// `google/rpc/code.proto` at [`GOOGLEAPIS_COMMIT`].
const RPC_CODE: &[u8] = include_bytes!("vendor_spec/google-rpc-code.proto.txt");
const GOOGLEAPIS_COMMIT: &str = "ebd1d23ac613b177828dad42ad8dfb13ba498279";
const RPC_CODE_SHA256: &str = "83a63185b83cf7332196fc5ead0ec91b93ac207fbe91b3d5bc3d72f461b0bb31";

/// botocore's `bedrock-runtime/2023-09-30/service-2.json` at [`BOTOCORE_COMMIT`].
const BOTOCORE: &[u8] =
    include_bytes!("vendor_spec/botocore-bedrock-runtime-2023-09-30-service-2.json");
const BOTOCORE_NAME: &str = "botocore-bedrock-runtime-2023-09-30-service-2.json";
const BOTOCORE_COMMIT: &str = "e5c8122617a2c5c7e40bd364a835d5e38fd6e038";
const BOTOCORE_SHA256: &str = "618bf3a6f4cb6e4987a01bd8ea2ce1f070e854991c750c67babf03520315dead";

/// Cohere's `cohere-openapi.yaml` at [`COHERE_COMMIT`].
const COHERE: &[u8] = include_bytes!("vendor_spec/cohere-openapi.yaml");
const COHERE_NAME: &str = "cohere-openapi.yaml";
const COHERE_COMMIT: &str = "b5d0e3bc0b64e5d9ad3c05b5c364641822593c94";
const COHERE_SHA256: &str = "6f64ec87c66df5857f14283d43c816da5d6a729ca98edd25f23807cd4989a599";

/// The bedrock dialect's declared refusals beyond the Converse error list (each row cites the owner's
/// ruling): the one table its runtime answers from.
const BEDROCK_REFUSALS: &str = include_str!("../../plane-models/src/codec/bedrock/refusals.json");

fn text(source: &[u8]) -> &str {
    core::str::from_utf8(source).expect("the pinned document is UTF-8")
}

fn document(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("the pinned document is JSON")
}

// ---------------------------------------------------------------------------------------------------
// The checker.

/// One message a pinned document defines, compiled by the SDK's pinned-document reader.
struct Shape(spec::SchemaShape);

impl Shape {
    fn of(name: &str, document: &[u8], pointer: &str) -> Shape {
        Shape(
            spec::schema(name, document, pointer)
                .unwrap_or_else(|error| panic!("{name}{pointer}: {}", error.why())),
        )
    }

    /// `Ok` when `instance` (JSON bytes) is an instance of the message; else the document, the
    /// pointer and the rule it breaks.
    fn judge(&self, instance: &[u8]) -> Result<(), String> {
        let value = spec::tree("instance.json", instance).map_err(|error| {
            format!(
                "{}: {} ({})",
                self.0.label(),
                error.why(),
                String::from_utf8_lossy(instance)
            )
        })?;
        self.0.check(&value).map_err(|why| {
            format!(
                "{} refuses {}: {why}",
                self.0.label(),
                String::from_utf8_lossy(instance)
            )
        })
    }

    fn holds(&self, what: &str, instance: &[u8]) {
        if let Err(why) = self.judge(instance) {
            panic!("{what}: {why}");
        }
    }
}

/// Every schema of the discovery document, said in JSON Schema under `$defs`
/// (`vendor_spec/readers.rs`).
fn discovery_schemas() -> Vec<u8> {
    serde_json::to_vec(&readers::discovery_schemas(&document(DISCOVERY))).expect("JSON")
}

fn gemini(name: &str) -> Shape {
    Shape::of(
        DISCOVERY_NAME,
        &discovery_schemas(),
        &format!("#/$defs/{name}"),
    )
}

/// Every shape of the botocore model, said in JSON Schema under `$defs` (`vendor_spec/readers.rs`).
fn botocore_schemas() -> Vec<u8> {
    serde_json::to_vec(&readers::botocore_schemas(&document(BOTOCORE))).expect("JSON")
}

fn bedrock(name: &str) -> Shape {
    Shape::of(
        BOTOCORE_NAME,
        &botocore_schemas(),
        &format!("#/$defs/{name}"),
    )
}

/// A JSON Pointer token (RFC 6901): `~` is `~0`, `/` is `~1`.
fn token(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// Cohere's document as published, but for one requirement it contradicts itself on:
/// `EmbedByTypeResponse` lists `api_version` among its required members yet declares no such
/// member, and every `/v2/embed` response example the document gives carries the API version only
/// as `meta.api_version`, where `ApiMeta` defines it (as Cohere's service answers). That one
/// `required` entry is struck; everything else is read as published.
fn cohere_document() -> Vec<u8> {
    let tree = spec::tree(COHERE_NAME, COHERE).unwrap_or_else(|e| panic!("{}", e.why()));
    let mut doc: Value = serde_json::to_value(&tree).expect("the document as a JSON tree");
    let embed = &mut doc["components"]["schemas"]["EmbedByTypeResponse"];
    assert!(
        embed["properties"].get("api_version").is_none(),
        "{COHERE_NAME}: EmbedByTypeResponse declares no api_version member"
    );
    assert!(
        embed["properties"]["meta"].is_object(),
        "{COHERE_NAME}: EmbedByTypeResponse carries meta (ApiMeta.api_version)"
    );
    let required = embed["required"]
        .as_array_mut()
        .expect("EmbedByTypeResponse lists its required members");
    let before = required.len();
    required.retain(|name| name != "api_version");
    assert_eq!(
        required.len() + 1,
        before,
        "{COHERE_NAME}: EmbedByTypeResponse requires api_version"
    );
    serde_json::to_vec(&doc).expect("JSON")
}

fn cohere(pointer: &str) -> Shape {
    Shape::of(
        "cohere-openapi.yaml (EmbedByTypeResponse.required without api_version)",
        &cohere_document(),
        pointer,
    )
}

/// RFC 3986 `%XX` decoding of a request target.
fn decoded(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| core::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The JSON request body Cohere's document declares for `POST path`.
fn cohere_request(path: &str) -> Shape {
    cohere(&format!(
        "#/paths/{}/post/requestBody/content/application~1json/schema",
        token(path)
    ))
}

/// The JSON 200 answer Cohere's document declares for `POST path`.
fn cohere_answer(path: &str) -> Shape {
    cohere(&format!(
        "#/paths/{}/post/responses/200/content/application~1json/schema",
        token(path)
    ))
}

fn interactions(pointer: &str) -> Shape {
    let mut doc = document(INTERACTIONS);
    readers::const_as_enum(&mut doc);
    Shape::of(
        INTERACTIONS_NAME,
        &serde_json::to_vec(&doc).expect("JSON"),
        pointer,
    )
}

// ---------------------------------------------------------------------------------------------------
// The Gemini error documents.

/// `google.rpc.Code` name -> its HTTP mapping, as `code.proto` states each (`// HTTP Mapping: 404 Not
/// Found` above `NOT_FOUND = 5;`).
fn rpc_codes() -> Vec<(String, u16)> {
    let mut codes = Vec::new();
    let mut mapping = None;
    for line in text(RPC_CODE).lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("// HTTP Mapping: ") {
            mapping = rest.split_whitespace().next().and_then(|n| n.parse().ok());
            continue;
        }
        if let (Some(status), Some((name, _))) = (mapping, line.split_once(" = ")) {
            if line.ends_with(';') && name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
                codes.push((name.to_owned(), status));
                mapping = None;
            }
        }
    }
    codes
}

/// AIP-193's HTTP/1.1+JSON error: `{"error": Status}`, where `Status` is the discovery document's
/// `Status` message (`code`, `message`, `details`) plus `status`, the `google.rpc.Code` name; `code`
/// is the HTTP status and `status` names a code whose HTTP mapping is that status.
fn gemini_error(status: u16, body: &[u8]) -> Result<(), String> {
    let codes = rpc_codes();
    let mut defs: Value = serde_json::from_slice(&discovery_schemas()).expect("JSON");
    let names: Vec<Value> = codes.iter().map(|(name, _)| json!(name)).collect();
    defs["$defs"]["Status"]["properties"]["status"] = json!({"type": "string", "enum": names});
    defs["$defs"]["Error"] = json!({
        "type": "object",
        "properties": {"error": {"$ref": "#/$defs/Status"}},
        "required": ["error"],
        "additionalProperties": false,
    });
    let shape = Shape::of(
        "AIP-193 over the discovery Status",
        &serde_json::to_vec(&defs).expect("JSON"),
        "#/$defs/Error",
    );
    shape.judge(body)?;
    let value: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let error = &value["error"];
    if error["code"].as_u64() != Some(u64::from(status)) {
        return Err(format!(
            "AIP-193 `int32 code = 1`: the HTTP status code; the body says {} under HTTP {status}: {}",
            error["code"],
            String::from_utf8_lossy(body)
        ));
    }
    let name = error["status"].as_str().ok_or_else(|| {
        format!(
            "AIP-193 `google.rpc.Code status = 4`: no status: {}",
            String::from_utf8_lossy(body)
        )
    })?;
    match codes.iter().find(|(code, _)| code == name) {
        Some((_, mapped)) if *mapped == status => Ok(()),
        Some((_, mapped)) => Err(format!(
            "google/rpc/code.proto: {name} has HTTP Mapping {mapped}, sent under HTTP {status}"
        )),
        None => Err(format!("google/rpc/code.proto names no code {name}")),
    }
}

// ---------------------------------------------------------------------------------------------------
// The Bedrock error and event-stream documents.

/// A Bedrock error answer: `x-amzn-errortype` names an exception shape of the model, one `Converse`
/// and `ConverseStream` declare (or the owner-ruled refusal `refusals.json` declares), sent with its
/// `error.httpStatusCode`, and the body is an instance of that shape.
fn bedrock_error(status: u16, headers: &[(String, Vec<u8>)], body: &[u8]) -> Result<(), String> {
    let named = header(headers, "x-amzn-errortype")
        .map(|v| String::from_utf8_lossy(v).into_owned())
        .ok_or_else(|| {
            format!(
                "rest-json: an error names its type in x-amzn-errortype; none sent with {}",
                String::from_utf8_lossy(body)
            )
        })?;
    let named = named.split(':').next().unwrap_or_default().to_owned();
    let model = document(BOTOCORE);
    let shape = &model["shapes"][named.as_str()];
    if shape.get("exception").and_then(Value::as_bool) != Some(true) {
        return Err(format!("{BOTOCORE_NAME}: {named} is no exception shape"));
    }
    let declared = ["Converse", "ConverseStream"].iter().all(|op| {
        model["operations"][*op]["errors"]
            .as_array()
            .is_some_and(|errors| errors.iter().any(|e| e["shape"] == named.as_str()))
    });
    let ruled = serde_json::from_str::<Value>(BEDROCK_REFUSALS)
        .ok()
        .and_then(|table| table["refusals"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|row| row["exception"] == named.as_str() && row["status"] == status);
    if !(declared || ruled) {
        return Err(format!(
            "{BOTOCORE_NAME}#/operations/Converse/errors: {named} is no error Converse and ConverseStream declare"
        ));
    }
    let defined = shape["error"]["httpStatusCode"].as_u64();
    if defined != Some(u64::from(status)) {
        return Err(format!(
            "{BOTOCORE_NAME}#/shapes/{named}/error/httpStatusCode: {defined:?}, sent with HTTP {status}"
        ));
    }
    bedrock(&named).judge(body)?;
    let value: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if let Some(type_) = value["__type"].as_str() {
        if type_.rsplit('#').next() != Some(named.as_str()) {
            return Err(format!(
                "rest-json: the body's __type {type_} is not x-amzn-errortype {named}"
            ));
        }
    }
    Ok(())
}

/// The IEEE CRC-32 (reflected polynomial 0xEDB88320) the AWS event-stream encoding states for its
/// prelude and message checksums.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// One event-stream message: its string headers and its payload.
#[derive(Debug)]
struct Frame {
    headers: Vec<(String, String)>,
    payload: Vec<u8>,
}

impl Frame {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

fn be32(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes
        .get(at..at + 4)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map(u32::from_be_bytes)
        .ok_or_else(|| format!("event-stream: no 4 bytes at {at}"))
}

/// The AWS event-stream messages in `bytes`: each prelude (total length, headers length, prelude
/// CRC), its headers, its payload and its message CRC; both CRCs must verify.
fn frames(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let total = be32(rest, 0)? as usize;
        let headers_len = be32(rest, 4)? as usize;
        if crc32(&rest[..8]) != be32(rest, 8)? {
            return Err(format!(
                "event-stream message at {at}: the prelude CRC does not verify"
            ));
        }
        if total < 16 + headers_len || total > rest.len() {
            return Err(format!(
                "event-stream message at {at}: total length {total} with {headers_len} header bytes in {} bytes",
                rest.len()
            ));
        }
        if crc32(&rest[..total - 4]) != be32(rest, total - 4)? {
            return Err(format!(
                "event-stream message at {at}: the message CRC does not verify"
            ));
        }
        let mut headers = Vec::new();
        let block = &rest[12..12 + headers_len];
        let mut h = 0usize;
        while h < block.len() {
            let name_len = usize::from(block[h]);
            let name = String::from_utf8_lossy(&block[h + 1..h + 1 + name_len]).into_owned();
            h += 1 + name_len;
            let kind = block[h];
            h += 1;
            let value = match kind {
                0 => "true".to_owned(),
                1 => "false".to_owned(),
                2 => {
                    h += 1;
                    String::new()
                }
                3 => {
                    h += 2;
                    String::new()
                }
                4 => {
                    h += 4;
                    String::new()
                }
                5 | 8 => {
                    h += 8;
                    String::new()
                }
                6 | 7 => {
                    let len = usize::from(u16::from_be_bytes([block[h], block[h + 1]]));
                    let value = String::from_utf8_lossy(&block[h + 2..h + 2 + len]).into_owned();
                    h += 2 + len;
                    value
                }
                9 => {
                    h += 16;
                    String::new()
                }
                other => return Err(format!("event-stream header {name}: value type {other}")),
            };
            headers.push((name, value));
        }
        out.push(Frame {
            headers,
            payload: rest[12 + headers_len..total - 4].to_vec(),
        });
        at += total;
    }
    Ok(out)
}

/// Every message of a ConverseStream answer: an `event` whose `:event-type` is a member of
/// `ConverseStreamOutput` and whose `:content-type` is `application/json` carries an instance of that
/// member's shape; an `exception` names an error member and carries an instance of its shape.
fn converse_stream(bytes: &[u8]) -> Result<Vec<String>, String> {
    let model = document(BOTOCORE);
    let union = &model["shapes"]["ConverseStreamOutput"]["members"];
    let mut seen = Vec::new();
    for (i, frame) in frames(bytes)?.iter().enumerate() {
        let (member_header, kind) = match frame.header(":message-type") {
            Some("event") => (":event-type", "event"),
            Some("exception") => (":exception-type", "exception"),
            other => return Err(format!("frame {i}: :message-type {other:?}")),
        };
        let member = frame
            .header(member_header)
            .ok_or_else(|| format!("frame {i}: no {member_header}"))?;
        let target = union[member]["shape"].as_str().ok_or_else(|| {
            format!("{BOTOCORE_NAME}#/shapes/ConverseStreamOutput: frame {i} {member_header} {member} is no member")
        })?;
        let exception = model["shapes"][target]
            .get("exception")
            .and_then(Value::as_bool)
            == Some(true);
        if exception != (kind == "exception") {
            return Err(format!(
                "frame {i}: a {kind} message names {member}, whose shape {target} is{} an exception",
                if exception { "" } else { " not" }
            ));
        }
        if frame.header(":content-type") != Some("application/json") {
            return Err(format!(
                "frame {i} ({member}): :content-type {:?}, the rest-json event payload is application/json",
                frame.header(":content-type")
            ));
        }
        bedrock(target)
            .judge(&frame.payload)
            .map_err(|why| format!("frame {i} ({member}): {why}"))?;
        seen.push(member.to_owned());
    }
    Ok(seen)
}

// ---------------------------------------------------------------------------------------------------
// The host this file plays.

/// `describe::id`: the routes `PlaneReq.route` carries.
mod route {
    pub const MESSAGES: u32 = 1;
    pub const CHAT: u32 = 2;
    pub const COHERE: u32 = 4;
    pub const GEMINI_BETA: u32 = 5;
    pub const CATALOG_BETA: u32 = 9;
    pub const INTERACTIONS: u32 = 12;
    pub const INTERACTION: u32 = 13;
    pub const RECOVERY: u32 = 14;
    pub const EMBEDDINGS: u32 = 17;
    pub const COHERE_EMBED: u32 = 23;
    pub const COHERE_RERANK: u32 = 24;
    pub const BEDROCK_CONVERSE: u32 = 28;
    pub const BEDROCK_CONVERSE_STREAM: u32 = 29;
}

const CANONICAL: &[u8] = br#"{"format": 2}"#;
/// One model opted in to native Interactions (`interactions.models`).
const NATIVE: &[u8] = br#"{"format": 2, "interactions": {"models": {"gemini-pinned": {"account_namespace": "acct", "pricing_modes": ["standard"]}}}}"#;
const JSON_HEAD: &[(&str, &str)] = &[("content-type", "application/json")];
const SSE_HEAD: &[(&str, &str)] = &[("content-type", "text/event-stream")];
const ANTHROPIC_HEAD: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("anthropic-version", "2023-06-01"),
];
const INVOKE_HEAD: &[(&str, &str)] = &[("content-type", "application/vnd.amazon.eventstream")];

/// What the plane told core.
#[derive(Default, Debug)]
struct Told {
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    attempts: Vec<(u32, u32, String)>,
    /// RUN_USAGE: (the run id, the evidence digest): the USAGE rows of that answer are the run's.
    run_usage: Vec<(String, [u8; 32])>,
    /// USAGE_UNREAD reasons.
    unread: Vec<u8>,
    work_ops: Vec<(u32, Option<String>)>,
    /// WK_LIFETIME of every WORK_OPEN (seconds).
    lifetimes: Vec<u32>,
    stores: Vec<(Vec<u8>, Vec<u8>)>,
    audits: Vec<String>,
    usage: Vec<(String, u64, u32, u32)>,
    usage_after_body: bool,
    lookups: Vec<Vec<u8>>,
    commit: Option<(u32, Vec<u8>)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Header(name, value) => self.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt {
                verdict,
                class,
                reason,
                ..
            } => self.attempts.push((verdict, class, reason.to_owned())),
            PlaneOut::RunUsage(busbar_ports::plane::RunUsage { run, evidence }) => {
                self.run_usage.push((run.to_owned(), evidence));
            }
            PlaneOut::UsageUnread { reason } => self.unread.push(reason),
            PlaneOut::Work {
                op,
                reference,
                lifetime_s,
                ..
            } => {
                self.work_ops.push((op, reference.map(str::to_owned)));
                self.lifetimes.extend(lifetime_s);
            }
            PlaneOut::Lookup { key, .. } => self.lookups.push(key.to_vec()),
            PlaneOut::Commit { check, ops } => self.commit = Some((check, ops.rest().to_vec())),
            PlaneOut::Store { key, value, .. } => self.stores.push((key.to_vec(), value.to_vec())),
            PlaneOut::Audit { action, .. } => self.audits.push(action.to_owned()),
            PlaneOut::Usage {
                class,
                amount,
                scale,
                source,
            } => {
                self.usage_after_body |= !self.body.is_empty();
                self.usage.push((class.to_owned(), amount, scale, source));
            }
            _ => {}
        }
    }

    /// `self`, then everything `later` told core.
    fn and(mut self, later: Told) -> Told {
        self.status = self.status.or(later.status);
        self.headers.extend(later.headers);
        self.body.extend(later.body);
        self.ended |= later.ended;
        self.run_usage.extend(later.run_usage);
        self.unread.extend(later.unread);
        self.work_ops.extend(later.work_ops);
        self.lifetimes.extend(later.lifetimes);
        self.stores.extend(later.stores);
        self.attempts.extend(later.attempts);
        self.audits.extend(later.audits);
        self.usage.extend(later.usage);
        self.usage_after_body |= later.usage_after_body;
        self
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn sent(&self) -> &[u8] {
        self.up_body
            .as_deref()
            .unwrap_or_else(|| panic!("no body was sent to the far end: {:?}", self.attempts))
    }
}

fn header<'h>(headers: &'h [(String, Vec<u8>)], name: &str) -> Option<&'h [u8]> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_slice())
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

fn port(config: &[u8]) -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("vendor_spec: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", config)
        .unwrap_or_else(|error| panic!("vendor_spec: open: {error:?}"))
}

fn pairs(head: &[(&'static str, &'static str)]) -> Vec<Pair<'static>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// A caller's arrival: `body` POSTed to `path?query` on `route`.
struct Call {
    route: u32,
    method: &'static str,
    path: &'static str,
    query: &'static str,
    body: Vec<u8>,
}

fn post(route: u32, path: &'static str, body: &Value) -> Call {
    Call {
        route,
        method: "POST",
        path,
        query: "",
        body: serde_json::to_vec(body).expect("JSON"),
    }
}

/// One request in flight.
struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    told: Told,
    native_records: Option<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>,
    native_conflicts: u8,
}

impl Flight {
    fn open(port: &Arc<dyn PlanePort>, call: &Call) -> Flight {
        Self::open_with_work(port, call, "")
    }

    fn open_with_work(port: &Arc<dyn PlanePort>, call: &Call, work: &str) -> Flight {
        let heads = pairs(if call.route == route::MESSAGES {
            ANTHROPIC_HEAD
        } else {
            JSON_HEAD
        });
        let req = PlaneIn {
            route: call.route,
            flags: if work.is_empty() { 0 } else { p::RQ_RECOVERY },
            auth: CALLER_HOLDER,
            method: call.method,
            path: call.path,
            query: call.query,
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work,
            ticket_record: &[],
        };
        let mut told = Told::default();
        let session = port
            .request(&req, &call.body, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("request {}: {}", call.path, why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            native_records: None,
            native_conflicts: 0,
            told,
        }
    }

    /// The arrival, forwarded for core's walk (a case that is refused here is no case).
    fn forwarded(port: &Arc<dyn PlanePort>, call: &Call) -> Flight {
        let flight = Flight::open(port, call);
        assert!(
            flight.told.forward,
            "{}: the arrival is forwarded, not answered {:?} {}",
            call.path,
            flight.told.status,
            flight.told.text()
        );
        flight
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached a member speaking `dialect`, sent `model`.
    fn upstream(&mut self, dialect: &str, model: &str) -> Told {
        let told = self.attempt(dialect, model);
        assert!(
            told.attempts.is_empty(),
            "the {dialect} member is not declined: {:?}",
            told.attempts
        );
        told
    }

    /// Core's walk reached a member speaking `dialect`: what the plane told core, declined or not.
    fn attempt(&mut self, dialect: &str, model: &str) -> Told {
        self.attempt_at(0, dialect, model)
    }

    fn attempt_at(&mut self, attempt: u32, dialect: &str, model: &str) -> Told {
        let target = TargetIn {
            attempt,
            flags: 0,
            protocol: dialect,
            member: model,
            base_path: "",
            upstream: "far-end",
            provider: "{}",
            params: &[],
            admission: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("upstream: {}", why(&error)));
        told
    }

    /// Exercise the plugin callback contract with caller-scoped conditional records.
    /// This fixture supplies the lifecycle receipts directly.
    fn piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Told {
        let mut told = self.raw_piece(from, flags, bytes);
        let Some(mut records) = self.native_records.take() else {
            return told;
        };
        let mut applied = Vec::new();
        let mut forward = false;
        for _ in 0..16 {
            // A caller-scoped record COMMIT can accompany a deferred FORWARD. Its
            // receipt runs before the walk, and core retains the original FORWARD.
            forward |= told.forward;
            if !told.lookups.is_empty() {
                assert!(
                    told.status.is_none()
                        && told.body.is_empty()
                        && !told.ended
                        && told.run_usage.is_empty()
                        && told.work_ops.is_empty()
                );
                let mut answer = Reply::new();
                for (i, key) in told.lookups.iter().enumerate() {
                    if let Some(value) = records.get(key) {
                        encode_lookup_hits(&mut answer, &[(i as u32, key, value)])
                            .expect("lookup fits");
                    }
                }
                told = self.raw_piece(p::FROM_CORE, p::P_LOOKUP, answer.as_bytes());
                continue;
            }
            let Some((check, ops)) = told.commit.take() else {
                told.forward |= forward;
                told.stores.extend(applied);
                self.native_records = Some(records);
                return told;
            };
            assert!(
                told.status.is_none()
                    && told.body.is_empty()
                    && !told.ended
                    && told.run_usage.is_empty()
                    && told.work_ops.is_empty()
            );
            let mut writes = Vec::new();
            for rec in Records::new(&ops) {
                let rec = rec.unwrap();
                match rec.tag {
                    rec_tag::REC_PRED => {
                        let (pred, rest) = rec.pod_tail::<RecPredRec>().unwrap();
                        let (key, expected) = rest.split_at(pred.key_len as usize);
                        assert_ne!(pred.flags & commit::REC_CALLER, 0);
                        let want = match pred.flags & commit::PRED_MASK {
                            commit::PRED_ABSENT => None,
                            commit::PRED_EQUALS => Some(expected),
                            other => panic!("unexpected predicate {other}"),
                        };
                        assert_eq!(records.get(key).map(Vec::as_slice), want);
                    }
                    rec_tag::REC_PUT => {
                        let (put, rest) = rec.pod_tail::<RecPutRec>().unwrap();
                        assert_ne!(put.flags & commit::REC_CALLER, 0);
                        let (key, value) = rest.split_at(put.key_len as usize);
                        writes.push((key.to_vec(), value.to_vec()));
                    }
                    other => panic!("unexpected op {other}"),
                }
            }
            let outcome = if self.native_conflicts == 0 {
                records.extend(writes.iter().cloned());
                applied.extend(writes);
                commit::APPLIED
            } else {
                self.native_conflicts -= 1;
                commit::CONFLICT
            };
            let mut answer = Reply::new();
            encode_committed(&mut answer, &[(check, outcome, 0, 0)]).expect("commit fits");
            told = self.raw_piece(p::FROM_CORE, p::P_COMMITTED, answer.as_bytes());
        }
        panic!("record callbacks did not finish")
    }

    fn raw_piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Told {
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.piece(self.session(), from, 0, flags, bytes, &mut |out| {
            told.take(out)
        })
        .unwrap_or_else(|error| panic!("piece: {}", why(&error)));
        told
    }

    /// The far end's answer: a head with `status` and `head`, each of `events` as its own piece, then
    /// its end.
    fn feed(
        &mut self,
        status: u16,
        head: &[(&'static str, &'static str)],
        events: &[&[u8]],
    ) -> Told {
        let mut bytes = Reply::new();
        encode_upstream_head(&mut bytes, status, &pairs(head), None, None).expect("a head fits");
        let mut told = self.piece(p::FROM_UPSTREAM, p::P_HEAD, bytes.as_bytes());
        for event in events {
            told = told.and(self.piece(p::FROM_UPSTREAM, p::P_BODY, event));
        }
        told.and(self.piece(p::FROM_UPSTREAM, p::P_END, &[]))
    }

    /// Core's walk ended without a member that served: P_EXHAUSTED with core's refusal.
    fn exhausted(&mut self) -> Told {
        let mut refusal = Reply::new();
        encode_refusal(&mut refusal, 503, refused::R_NO_ROUTE, "no member served")
            .expect("a refusal fits");
        self.piece(p::FROM_CORE, p::P_EXHAUSTED, refusal.as_bytes())
    }

    fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("end: {}", why(&error)));
        told
    }
}

/// One whole exchange: `call` forwarded to a `dialect` member, whose answer is `status` with `head`
/// and `events`. What the far end was sent, and what the caller read.
fn exchange(
    config: &[u8],
    call: &Call,
    dialect: &str,
    status: u16,
    head: &[(&'static str, &'static str)],
    events: &[&[u8]],
) -> (Told, Told) {
    let port = port(config);
    let mut flight = Flight::forwarded(&port, call);
    let sent = flight.upstream(dialect, "wire-model");
    let answer = flight.feed(status, head, events);
    let answer = answer.and(flight.end());
    (sent, answer)
}

/// What a caller finally reads for `call`: the plane's answer at the door, or, when the arrival is
/// forwarded, the answer core's walk ends on once the `dialect` member was tried.
fn finally_read(port: &Arc<dyn PlanePort>, call: &Call, dialect: &str) -> Told {
    let mut flight = Flight::open(port, call);
    let door = std::mem::take(&mut flight.told);
    if door.status.is_some() {
        return door.and(flight.end());
    }
    assert!(
        door.forward,
        "{}: neither answered nor forwarded",
        call.path
    );
    let tried = flight.attempt(dialect, "wire-model");
    let last = if tried.up_body.is_some() {
        flight.feed(
            400,
            JSON_HEAD,
            &[br#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#],
        )
    } else {
        Told::default()
    };
    door.and(tried)
        .and(last)
        .and(flight.exhausted())
        .and(flight.end())
}

/// Core renders `what` (`arg`) for a caller of `path` on `route`.
fn render(route: u32, path: &str, what: u32, arg: &[u8]) -> Told {
    let port = port(CANONICAL);
    let heads = pairs(JSON_HEAD);
    let req = PlaneIn {
        route,
        flags: 0,
        auth: CALLER_HOLDER,
        method: if what == p::RENDER_CATALOG {
            "GET"
        } else {
            "POST"
        },
        path,
        query: "",
        headers: &heads,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut told = Told::default();
    port.render(&req, what, arg, &mut |out| told.take(out))
        .unwrap_or_else(|error| panic!("render {path}: {}", why(&error)));
    told
}

/// Core's refusals, each `(HTTP status, refusal code, words)`, as core hands them to `render`.
const CORE_REFUSALS: &[(u16, u32, &str)] = &[
    (400, refused::R_INVALID, "the request is malformed"),
    (401, refused::R_AUTH_REQUIRED, "unauthenticated"),
    (401, refused::R_BAD_CREDENTIAL, "the credential is invalid"),
    (403, refused::R_DENIED, "the key may not use this model"),
    (404, refused::R_NOT_FOUND, "no such model"),
    (429, refused::R_RATE_LIMITED, "rate limited"),
    (429, refused::R_BUDGET, "the budget is spent"),
    (503, refused::R_NO_ROUTE, "no member served"),
];

fn core_refusal(status: u16, code: u32, words: &str) -> Vec<u8> {
    let mut refusal = Reply::new();
    encode_refusal(&mut refusal, status, code, words).expect("a refusal fits");
    refusal.as_bytes().to_vec()
}

// ---------------------------------------------------------------------------------------------------
// The far ends' answers (the member core reached) and the callers' requests.

/// An Anthropic far end's whole answer: text, or a tool call.
fn anthropic_answer(tool: bool) -> Vec<u8> {
    let content = if tool {
        json!([{"type": "text", "text": "Checking."},
               {"type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": {"city": "Paris"}}])
    } else {
        json!([{"type": "text", "text": "Sunny in Paris."}])
    };
    serde_json::to_vec(&json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "wire-model",
        "content": content, "stop_reason": if tool { "tool_use" } else { "end_turn" },
        "stop_sequence": null, "usage": {"input_tokens": 11, "output_tokens": 7}
    }))
    .expect("JSON")
}

/// An Anthropic far end's stream, one SSE event per element: text, or text then a tool call.
fn anthropic_stream(tool: bool) -> Vec<Vec<u8>> {
    let event = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n").into_bytes();
    let mut events = vec![
        event(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_1", "type": "message",
                "role": "assistant", "model": "wire-model", "content": [], "stop_reason": null,
                "stop_sequence": null, "usage": {"input_tokens": 11, "output_tokens": 1}}}),
        ),
        event(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Sunny"}}),
        ),
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": " in Paris."}}),
        ),
        event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
    ];
    if tool {
        events.extend([
            event(
                "content_block_start",
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use",
                    "id": "toolu_1", "name": "get_weather", "input": {}}}),
            ),
            event(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta",
                    "partial_json": "{\"city\": "}}),
            ),
            event(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta",
                    "partial_json": "\"Paris\"}"}}),
            ),
            event(
                "content_block_stop",
                json!({"type": "content_block_stop", "index": 1}),
            ),
        ]);
    }
    events.extend([
        event(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": if tool { "tool_use" } else { "end_turn" },
                "stop_sequence": null}, "usage": {"output_tokens": 7}}),
        ),
        event("message_stop", json!({"type": "message_stop"})),
    ]);
    events
}

fn refs(events: &[Vec<u8>]) -> Vec<&[u8]> {
    events.iter().map(Vec::as_slice).collect()
}

/// An OpenAI far end's embeddings answer for `n` inputs.
fn openai_embeddings(n: usize) -> Vec<u8> {
    let data: Vec<Value> = (0..n)
        .map(|i| json!({"object": "embedding", "index": i, "embedding": [0.5, 0.25]}))
        .collect();
    serde_json::to_vec(
        &json!({"object": "list", "data": data, "model": "wire-model",
        "usage": {"prompt_tokens": 4, "total_tokens": 4}}),
    )
    .expect("JSON")
}

/// The OpenAI chat request the egress cases translate: a system prompt, sampling controls, a tool,
/// and a finished tool round trip.
fn openai_chat(stream: bool) -> Value {
    json!({
        "model": "m", "stream": stream, "max_tokens": 64, "temperature": 0.5, "top_p": 0.9,
        "stop": ["END"],
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "What is the weather in Paris?"},
            {"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "sunny"},
            {"role": "user", "content": "Thanks. Anything else?"}
        ],
        "tools": [{"type": "function", "function": {"name": "get_weather",
            "description": "The weather in a city.",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}},
                "required": ["city"]}}}]
    })
}

/// The Gemini request a caller sends.
fn gemini_request() -> Value {
    json!({
        "systemInstruction": {"parts": [{"text": "Be brief."}]},
        "contents": [{"role": "user", "parts": [{"text": "What is the weather in Paris?"}]}],
        "tools": [{"functionDeclarations": [{"name": "get_weather", "description": "The weather in a city.",
            "parameters": {"type": "OBJECT", "properties": {"city": {"type": "STRING"}}, "required": ["city"]}}]}],
        "generationConfig": {"maxOutputTokens": 64, "temperature": 0.5}
    })
}

/// The Bedrock Converse request a caller sends.
fn converse_request() -> Value {
    json!({
        "system": [{"text": "Be brief."}],
        "messages": [{"role": "user", "content": [{"text": "What is the weather in Paris?"}]}],
        "inferenceConfig": {"maxTokens": 64, "temperature": 0.5},
        "toolConfig": {"tools": [{"toolSpec": {"name": "get_weather", "description": "The weather in a city.",
            "inputSchema": {"json": {"type": "object", "properties": {"city": {"type": "string"}},
                "required": ["city"]}}}}]}
    })
}

/// The `data:` payloads of an SSE stream.
fn sse_data(body: &[u8]) -> Vec<Vec<u8>> {
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    text.split("\n\n")
        .filter_map(|event| {
            let data: Vec<&str> = event
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect();
            (!data.is_empty()).then(|| data.join("\n").into_bytes())
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// The publications themselves.

#[test]
fn documents_are_the_pinned_publications() {
    for (name, bytes, sha256) in [
        (DISCOVERY_NAME, DISCOVERY, DISCOVERY_SHA256),
        (INTERACTIONS_NAME, INTERACTIONS, INTERACTIONS_SHA256),
        ("google-aip-0193.md", AIP_193, AIP_193_SHA256),
        ("google-rpc-code.proto.txt", RPC_CODE, RPC_CODE_SHA256),
        (BOTOCORE_NAME, BOTOCORE, BOTOCORE_SHA256),
        (COHERE_NAME, COHERE, COHERE_SHA256),
    ] {
        spec::verify_digest(name, bytes, sha256).unwrap_or_else(|e| panic!("{}", e.why()));
    }
    for commit in [
        AIP_COMMIT,
        GOOGLEAPIS_COMMIT,
        BOTOCORE_COMMIT,
        COHERE_COMMIT,
    ] {
        assert_eq!(commit.len(), 40, "a whole commit id: {commit}");
    }
    let discovery = document(DISCOVERY);
    assert_eq!(discovery["revision"], "20260923");
    assert_eq!(discovery["version"], "v1beta");
    for method in [
        "generateContent",
        "streamGenerateContent",
        "embedContent",
        "batchEmbedContents",
        "countTokens",
        "list",
    ] {
        assert!(
            discovery["resources"]["models"]["methods"][method].is_object(),
            "the discovery document has models.{method}"
        );
    }
    let interactions = document(INTERACTIONS);
    assert_eq!(interactions["openapi"], "3.0.3");
    assert_eq!(interactions["info"]["version"], "v1beta");
    assert!(interactions["paths"]["/{api_version}/interactions"]["post"].is_object());
    let botocore = document(BOTOCORE);
    assert_eq!(botocore["metadata"]["apiVersion"], "2023-09-30");
    assert_eq!(botocore["metadata"]["protocol"], "rest-json");
    for op in ["Converse", "ConverseStream"] {
        assert!(botocore["operations"][op].is_object(), "botocore has {op}");
    }
    spec::tree(COHERE_NAME, COHERE).unwrap_or_else(|e| panic!("{}", e.why()));
    for path in ["/v2/chat", "/v2/embed", "/v2/rerank"] {
        spec::named_line(COHERE_NAME, text(COHERE), &format!("  {path}:"))
            .unwrap_or_else(|e| panic!("{}", e.why()));
    }
    // AIP-193's JSON error: `code` is the HTTP status, `status` the google.rpc.Code name.
    for words in [
        "// The HTTP status code that corresponds to `google.rpc.Status.code`.",
        "int32 code = 1;",
        "google.rpc.Code status = 4;",
    ] {
        spec::named_line("google-aip-0193.md", text(AIP_193), words)
            .unwrap_or_else(|e| panic!("{}", e.why()));
    }
    let codes = rpc_codes();
    assert_eq!(codes.len(), 17, "code.proto states 17 codes: {codes:?}");
    for (name, status) in [
        ("INVALID_ARGUMENT", 400),
        ("UNAUTHENTICATED", 401),
        ("PERMISSION_DENIED", 403),
        ("NOT_FOUND", 404),
        ("RESOURCE_EXHAUSTED", 429),
        ("INTERNAL", 500),
        ("UNAVAILABLE", 503),
    ] {
        assert!(
            codes.iter().any(|(n, s)| n == name && *s == status),
            "code.proto maps {name} to {status}"
        );
    }
}

/// The checker has teeth: what each document refuses, it refuses.
#[test]
fn the_checker_refuses_what_the_documents_refuse() {
    let answer = gemini("GenerateContentResponse");
    let good = br#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP","index":0}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1,"totalTokenCount":4},"modelVersion":"m"}"#;
    assert_eq!(answer.judge(good), Ok(()));
    for bad in [
        &br#"{"candidates":[{"finishReason":"DONE"}]}"#[..],
        br#"{"candidates":[{"content":{"parts":[{"txt":"hi"}]}}]}"#,
        br#"{"candidates":{"content":{}}}"#,
        br#"{"usageMetadata":{"promptTokenCount":"three"}}"#,
        br#"{"choices":[]}"#,
    ] {
        assert!(
            answer.judge(bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
    assert!(gemini_error(
        404,
        br#"{"error":{"code":404,"message":"no","status":"NOT_FOUND"}}"#
    )
    .is_ok());
    for (status, bad) in [
        (
            404,
            &br#"{"error":{"code":404,"message":"no","status":"INVALID_ARGUMENT"}}"#[..],
        ),
        (
            404,
            br#"{"error":{"code":5,"message":"no","status":"NOT_FOUND"}}"#,
        ),
        (
            404,
            br#"{"error":{"code":404,"message":"no","status":"GONE"}}"#,
        ),
        (
            404,
            br#"{"error":{"code":404,"message":"no","status":"NOT_FOUND","type":"x"}}"#,
        ),
        (404, br#"{"message":"no"}"#),
    ] {
        assert!(
            gemini_error(status, bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
    let converse = bedrock("ConverseResponse");
    let good = br#"{"output":{"message":{"role":"assistant","content":[{"text":"hi"}]}},"stopReason":"end_turn",
        "usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4},"metrics":{"latencyMs":5}}"#;
    assert_eq!(converse.judge(good), Ok(()));
    for bad in [
        &br#"{"output":{"message":{"role":"assistant","content":[{"text":"hi"}]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4}}"#[..],
        br#"{"output":{"message":{"role":"assistant","content":[{"text":"hi","image":{}}]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4},"metrics":{"latencyMs":5}}"#,
        br#"{"output":{"message":{"role":"assistant","content":[{"text":"hi"}]}},"stopReason":"done","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4},"metrics":{"latencyMs":5}}"#,
        br#"{"output":{"message":{"role":"assistant","content":[]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4},"metrics":{"latencyMs":5},"extra":1}"#,
    ] {
        assert!(converse.judge(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
    let typed = |name: &str| vec![("x-amzn-errortype".to_owned(), name.as_bytes().to_vec())];
    assert!(bedrock_error(400, &typed("ValidationException"), br#"{"message":"no"}"#).is_ok());
    assert!(bedrock_error(401, &typed("ValidationException"), br#"{"message":"no"}"#).is_err());
    assert!(bedrock_error(400, &typed("ConflictException"), br#"{"message":"no"}"#).is_err());
    assert!(bedrock_error(400, &[], br#"{"message":"no"}"#).is_err());
    assert!(bedrock_error(400, &typed("ValidationException"), br#"{"Message":1}"#).is_err());
    let embed = cohere_answer("/v2/embed");
    assert_eq!(
        embed.judge(br#"{"id":"e","embeddings":{"float":[[0.5]]},"texts":["a"],"api_version":{"version":"2"}}"#),
        Ok(())
    );
    assert!(embed
        .judge(br#"{"id":"e","embeddings":{"float":"x"}}"#)
        .is_err());
    let created = interactions("#/components/schemas/InteractionSseEvent");
    assert!(created
        .judge(br#"{"event_type":"step.start","index":"zero","step":{"type":"model_output"}}"#)
        .is_err());

    // An event-stream message whose CRC does not verify is refused.
    let mut message = event_stream_message(&[(":message-type", "event")], b"{}");
    let last = message.len() - 1;
    message[last] ^= 1;
    assert!(frames(&message).is_err());
    assert!(frames(&event_stream_message(&[(":message-type", "event")], b"{}")).is_ok());
}

/// An event-stream message with string `headers` and `payload`, as the encoding states it.
fn event_stream_message(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in headers {
        block.push(u8::try_from(name.len()).expect("a short name"));
        block.extend_from_slice(name.as_bytes());
        block.push(7);
        block.extend_from_slice(
            &u16::try_from(value.len())
                .expect("a short value")
                .to_be_bytes(),
        );
        block.extend_from_slice(value.as_bytes());
    }
    let total = u32::try_from(16 + block.len() + payload.len()).expect("a short message");
    let mut out = Vec::new();
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&u32::try_from(block.len()).expect("short").to_be_bytes());
    let prelude = crc32(&out);
    out.extend_from_slice(&prelude.to_be_bytes());
    out.extend_from_slice(&block);
    out.extend_from_slice(payload);
    let message = crc32(&out);
    out.extend_from_slice(&message.to_be_bytes());
    out
}

// ---------------------------------------------------------------------------------------------------
// (a) The answers and stream events the plane writes in its ingress dialect.

/// `models.generateContent`: a Gemini caller served by an Anthropic member reads a
/// `GenerateContentResponse`, for a text answer and for a function call.
#[test]
fn gemini_generate_content_answers_are_generate_content_responses() {
    let shape = gemini("GenerateContentResponse");
    for tool in [false, true] {
        let (_, answer) = exchange(
            CANONICAL,
            &post(
                route::GEMINI_BETA,
                "/v1beta/models/claude:generateContent",
                &gemini_request(),
            ),
            "anthropic",
            200,
            JSON_HEAD,
            &[&anthropic_answer(tool)],
        );
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        shape.holds(&format!("generateContent (tool {tool})"), &answer.body);
    }
}

/// `models.streamGenerateContent?alt=sse`: every `data:` event is a `GenerateContentResponse`.
#[test]
fn gemini_sse_stream_events_are_generate_content_responses() {
    let shape = gemini("GenerateContentResponse");
    for tool in [false, true] {
        let mut call = post(
            route::GEMINI_BETA,
            "/v1beta/models/claude:streamGenerateContent",
            &gemini_request(),
        );
        call.query = "alt=sse";
        let events = anthropic_stream(tool);
        let (_, answer) = exchange(CANONICAL, &call, "anthropic", 200, SSE_HEAD, &refs(&events));
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        assert_eq!(
            header(&answer.headers, "content-type").map(|v| v.split(|b| *b == b';').next()),
            Some(Some(&b"text/event-stream"[..])),
            "{:?}",
            answer.headers
        );
        let data = sse_data(&answer.body);
        assert!(!data.is_empty(), "{}", answer.text());
        for (i, event) in data.iter().enumerate() {
            shape.holds(&format!("SSE event {i} (tool {tool})"), event);
        }
    }
}

/// `models.streamGenerateContent` without `alt=sse`: a JSON array whose every element is a
/// `GenerateContentResponse`.
#[test]
fn gemini_json_array_stream_elements_are_generate_content_responses() {
    let shape = gemini("GenerateContentResponse");
    for tool in [false, true] {
        let call = post(
            route::GEMINI_BETA,
            "/v1beta/models/claude:streamGenerateContent",
            &gemini_request(),
        );
        let events = anthropic_stream(tool);
        let (_, answer) = exchange(CANONICAL, &call, "anthropic", 200, SSE_HEAD, &refs(&events));
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        let array: Value = serde_json::from_slice(&answer.body).unwrap_or_else(|e| {
            panic!(
                "the array stream is one JSON array ({e}): {}",
                answer.text()
            )
        });
        let elements = array
            .as_array()
            .unwrap_or_else(|| panic!("an array: {array}"));
        assert!(!elements.is_empty(), "{array}");
        for (i, element) in elements.iter().enumerate() {
            shape.holds(
                &format!("array element {i} (tool {tool})"),
                &serde_json::to_vec(element).expect("JSON"),
            );
        }
    }
}

#[test]
fn gemini_array_streams_wrap_whole_native_and_translated_answers() {
    let call = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    let native = br#" {"providerExtension":{"amount":1.00e+0},"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}} "#;
    let openai = br#"{"id":"chatcmpl-1","object":"chat.completion","model":"m","created":1,"choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}"#;
    let head = &[
        ("content-type", "application/json"),
        ("Content-Length", "123"),
        ("CONTENT-LENGTH", "456"),
        ("Request-ID", "native-request-1"),
    ];
    for (dialect, whole) in [("gemini", &native[..]), ("openai", &openai[..])] {
        let (_, answer) = exchange(CANONICAL, &call, dialect, 200, head, &[whole]);
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        assert_eq!(
            header(&answer.headers, "content-type"),
            Some(&b"application/json"[..])
        );
        let lengths: Vec<_> = answer
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map(|(_, value)| value.as_slice())
            .collect();
        assert_eq!(
            lengths,
            [answer.body.len().to_string().as_bytes()],
            "{answer:?}"
        );
        let array: Value = serde_json::from_slice(&answer.body).expect("JSON response");
        assert_eq!(array.as_array().map(Vec::len), Some(1), "{array}");
        assert_eq!(
            array[0]["candidates"][0]["content"]["parts"][0]["text"],
            "hi"
        );
        assert_eq!(
            answer
                .audits
                .iter()
                .filter(|action| *action == "egress.stream_synthesized")
                .count(),
            1
        );
        if dialect == "gemini" {
            assert_eq!(&answer.body[1..answer.body.len() - 1], native);
            assert_eq!(
                header(&answer.headers, "request-id"),
                Some(&b"native-request-1"[..])
            );
        }
    }
    let port = port(CANONICAL);
    let mut flight = Flight::forwarded(&port, &call);
    flight.upstream("gemini", "wire-model");
    let failed = std::str::from_utf8(native)
        .unwrap()
        .replace("\"STOP\"", "\"MALFORMED_FUNCTION_CALL\"");
    let tried = flight.feed(200, head, &[failed.as_bytes()]);
    assert_eq!(tried.attempts.len(), 1, "{tried:?}");
    assert_eq!(tried.attempts[0].0, p::ATT_RETRY);
    let answer = tried.and(flight.exhausted()).and(flight.end());
    assert_eq!(answer.status, Some(502), "{answer:?}");
    assert!(answer
        .usage
        .iter()
        .any(|(class, count, _, _)| class == "input" && *count == 5));
    assert!(answer
        .usage
        .iter()
        .any(|(class, count, _, _)| class == "output" && *count == 2));
    assert!(!answer
        .audits
        .iter()
        .any(|action| action == "egress.stream_synthesized"));
}

#[test]
fn native_gemini_array_streams_are_relayed_without_synthesis() {
    let stream = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    let body = b" \r\n\t[ {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}], \"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":2}, \"extension\":1.00e+0} ] \n";
    let pieces: &[&[u8]] = &[&body[..2], &body[2..4], &body[4..30], &body[30..]];
    let (_, answer) = exchange(CANONICAL, &stream, "gemini", 200, JSON_HEAD, pieces);
    assert_eq!(answer.status, Some(200), "{answer:?}");
    assert!(answer.ended && answer.attempts.is_empty(), "{answer:?}");
    assert_eq!(answer.body, body);
    let final_rows: std::collections::BTreeMap<_, _> = answer
        .usage
        .iter()
        .map(|(class, count, scale, source)| (class.as_str(), (*count, *scale, *source)))
        .collect();
    assert_eq!(
        final_rows,
        std::collections::BTreeMap::from([
            ("input", (5, 0, p::SRC_REPORTED)),
            ("output", (2, 0, p::SRC_REPORTED)),
            ("per_request", (1, 0, p::SRC_REPORTED)),
        ])
    );
    assert!(!answer
        .audits
        .iter()
        .any(|a| a == "egress.stream_synthesized"));
}

fn anthropic_stream_call() -> Call {
    post(
        route::MESSAGES,
        "/v1/messages",
        &json!({
            "model": "m", "max_tokens": 64, "stream": true,
            "messages": [{"role": "user", "content": "hello"}]
        }),
    )
}

fn invoke_chunk(encoded: &str) -> Vec<u8> {
    let chunk = json!({"bytes": encoded});
    event_stream_message(
        &[
            (":message-type", "event"),
            (":event-type", "chunk"),
            (":content-type", "application/json"),
        ],
        &serde_json::to_vec(&chunk).expect("chunk"),
    )
}

fn open_stream(flight: &mut Flight, headers: &[(&'static str, &'static str)]) {
    let mut head = Reply::new();
    encode_upstream_head(&mut head, 200, &pairs(headers), None, None).expect("head");
    let opened = flight.piece(p::FROM_UPSTREAM, p::P_HEAD, head.as_bytes());
    assert!(opened.status.is_none(), "{opened:?}");
}

fn stated(told: &Told, class: &str) -> Option<u64> {
    told.usage
        .iter()
        .rev()
        .find_map(|(name, amount, _, _)| (name == class).then_some(*amount))
}

#[test]
fn final_cr_failed_generation_reaches_core_with_its_usage_in_one_or_two_callbacks() {
    let port = port(CANONICAL);
    let chat = post(route::CHAT, "/v1/chat/completions", &openai_chat(true));
    let mut gemini = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    gemini.query = "alt=sse";
    let event = concat!(
        "data: {\"responseId\":\"r1\",\"modelVersion\":\"wire-model\",",
        "\"candidates\":[{\"finishReason\":\"MALFORMED_FUNCTION_CALL\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5}}\n\r"
    )
    .as_bytes();
    for call in [chat, gemini] {
        for split in [false, true] {
            let mut flight = Flight::forwarded(&port, &call);
            flight.upstream("gemini", "wire-model");
            open_stream(&mut flight, SSE_HEAD);
            let answer = if split {
                let opened = flight.piece(p::FROM_UPSTREAM, p::P_BODY, event);
                assert_eq!(opened.status, Some(200));
                if call.route == route::CHAT {
                    assert!(opened.body.is_empty() && !opened.ended, "{opened:?}");
                } else {
                    // A same-protocol stream reaches the caller piece for piece, an unfinished
                    // frame too (C62, aa9c9869); its end is still the far end's END.
                    assert!(opened.body == event && !opened.ended, "{opened:?}");
                }
                opened.and(flight.piece(p::FROM_UPSTREAM, p::P_END, &[]))
            } else {
                flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, event)
            };
            assert_eq!(answer.status, Some(200));
            assert!(answer.ended && answer.attempts.is_empty(), "{answer:?}");
            if call.route == route::CHAT {
                assert_eq!(answer.text().matches("\"role\":\"assistant\"").count(), 1);
                assert_eq!(answer.text().matches("\"error\":").count(), 1);
                assert_eq!(answer.text().matches("data: [DONE]").count(), 1);
            } else {
                assert_eq!(answer.body, event);
            }
            let exhausted = flight.exhausted();
            assert!(exhausted.status.is_none() && exhausted.body.is_empty() && !exhausted.ended);
            assert!(exhausted.usage.is_empty());
            for settlement in [answer, flight.end()] {
                assert_eq!(stated(&settlement, "input"), Some(10));
                assert_eq!(stated(&settlement, "output"), Some(5));
                assert_eq!(stated(&settlement, "per_request"), Some(1));
                assert!(settlement
                    .usage
                    .iter()
                    .all(|(_, _, scale, source)| (*scale, *source) == (0, p::SRC_REPORTED)));
            }
        }
    }
}

#[test]
fn gemini_root_error_named_like_a_failed_generation_exhausts_without_usage_or_fee() {
    let port = port(CANONICAL);
    let chat = post(route::CHAT, "/v1/chat/completions", &openai_chat(true));
    let mut gemini = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    gemini.query = "alt=sse";
    let reason = "MALFORMED_FUNCTION_CALL";
    let usage = json!({"promptTokenCount":10,"candidatesTokenCount":5});
    let root =
        json!({"error":{"code":500,"status":"INTERNAL","message":reason},"usageMetadata":usage});
    let candidate = json!({"candidates":[{"finishReason":reason}],"usageMetadata":usage});
    let mut both = root.clone();
    both["candidates"] = candidate["candidates"].clone();
    for call in [chat, gemini] {
        for wire in [
            format!("data: {root}\n\r"),
            format!("data: {both}\n\r"),
            format!("data: {candidate}\n\ndata: {root}\n\r"),
            format!("data: {root}\n\ndata: {candidate}\n\r"),
        ] {
            let mut flight = Flight::forwarded(&port, &call);
            flight.upstream("gemini", "wire-model");
            open_stream(&mut flight, SSE_HEAD);
            let tried = flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, wire.as_bytes());
            assert_eq!(tried.attempts.len(), 1, "{tried:?}");
            assert_eq!(tried.attempts[0].0, p::ATT_RETRY);
            assert!(tried.status.is_none() && tried.body.is_empty() && tried.usage.is_empty());
            let delivered = flight.exhausted();
            assert!(delivered.ended && delivered.usage.is_empty());
            assert_eq!(delivered.text().matches("\"error\":").count(), 1);
            if call.route == route::GEMINI_BETA {
                assert_eq!(delivered.body, wire.as_bytes());
            }
            let closed = flight.end();
            assert!(closed.body.is_empty() && closed.usage.is_empty());
        }
    }
}

#[test]
fn invoke_truncated_first_frame_retries_and_exhausts_as_502() {
    let port = port(CANONICAL);
    let call = anthropic_stream_call();
    let frame = invoke_chunk("eyJ0eXBlIjoicGluZyJ9"); // {"type":"ping"}
    let first = &frame[..9];
    let mut mixed = frame.clone();
    mixed.extend_from_slice(first);
    for (prefix, flags, terminal) in [
        (&[][..], p::P_BODY | p::P_END, first),
        (first, p::P_END, &[][..]),
        (first, p::P_ERROR, &[][..]),
        (&[][..], p::P_BODY | p::P_END, mixed.as_slice()),
    ] {
        let mut flight = Flight::forwarded(&port, &call);
        flight.upstream("bedrock-invoke", "wire-model");
        open_stream(&mut flight, INVOKE_HEAD);
        if !prefix.is_empty() {
            let pending = flight.piece(p::FROM_UPSTREAM, p::P_BODY, prefix);
            assert!(
                pending.status.is_none() && pending.body.is_empty(),
                "{pending:?}"
            );
            assert!(pending.usage.is_empty(), "{pending:?}");
        }
        let failed = flight.piece(p::FROM_UPSTREAM, flags, terminal);
        assert!(
            failed.status.is_none() && failed.body.is_empty(),
            "{failed:?}"
        );
        assert_eq!(failed.attempts.len(), 1, "{failed:?}");
        assert_eq!(failed.attempts[0].0, p::ATT_RETRY);
        let exhausted = flight.exhausted();
        assert_eq!(exhausted.status, Some(502), "{exhausted:?}");
        assert!(
            exhausted.ended && exhausted.usage.is_empty(),
            "{exhausted:?}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&exhausted.body).expect("Anthropic error")["error"]
                ["type"],
            "api_error"
        );
        assert!(flight.end().usage.is_empty());
    }
}

#[test]
fn invoke_eof_refunds_the_usage_rows_previously_written_to_core() {
    let port = port(CANONICAL);
    let call = anthropic_stream_call();
    // message_start reports 11 input, 1 output and 2 hosted searches.
    let start = invoke_chunk("eyJ0eXBlIjoibWVzc2FnZV9zdGFydCIsIm1lc3NhZ2UiOnsiaWQiOiJtc2dfMSIsInR5cGUiOiJtZXNzYWdlIiwicm9sZSI6ImFzc2lzdGFudCIsIm1vZGVsIjoiY2xhdWRlIiwiY29udGVudCI6W10sInN0b3BfcmVhc29uIjpudWxsLCJ1c2FnZSI6eyJpbnB1dF90b2tlbnMiOjExLCJvdXRwdXRfdG9rZW5zIjoxLCJzZXJ2ZXJfdG9vbF91c2UiOnsid2ViX3NlYXJjaF9yZXF1ZXN0cyI6Mn19fX0=");
    // message_delta raises the cumulative output to 7.
    let delta = invoke_chunk("eyJ0eXBlIjoibWVzc2FnZV9kZWx0YSIsImRlbHRhIjp7InN0b3BfcmVhc29uIjoiZW5kX3R1cm4ifSwidXNhZ2UiOnsib3V0cHV0X3Rva2VucyI6N319");
    let stop = invoke_chunk("eyJ0eXBlIjoibWVzc2FnZV9zdG9wIn0=");

    for empty_eof in [false, true] {
        let mut flight = Flight::forwarded(&port, &call);
        flight.upstream("bedrock-invoke", "wire-model");
        open_stream(&mut flight, INVOKE_HEAD);
        let opened = flight.piece(p::FROM_UPSTREAM, p::P_BODY, &start);
        assert_eq!(opened.status, Some(200), "{opened:?}");
        assert_eq!(stated(&opened, "input"), Some(11), "{opened:?}");
        assert_eq!(stated(&opened, "output"), Some(1), "{opened:?}");
        assert_eq!(stated(&opened, "search_units"), Some(2), "{opened:?}");
        let report = flight.piece(p::FROM_UPSTREAM, p::P_BODY, &delta);
        assert_eq!(stated(&report, "output"), Some(7), "{report:?}");
        let partial = &stop[..stop.len() - 1];
        let terminal = if empty_eof {
            let waiting = flight.piece(p::FROM_UPSTREAM, p::P_BODY, partial);
            assert!(
                waiting.body.is_empty() && waiting.usage.is_empty(),
                "{waiting:?}"
            );
            flight.piece(p::FROM_UPSTREAM, p::P_END, &[])
        } else {
            flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, partial)
        };
        assert!(
            terminal.ended && terminal.attempts.is_empty(),
            "{terminal:?}"
        );
        assert_eq!(
            terminal.text().matches("event: error\n").count(),
            1,
            "{terminal:?}"
        );
        for settlement in [terminal, flight.end()] {
            for class in ["input", "output", "search_units"] {
                assert_eq!(stated(&settlement, class), Some(0), "{settlement:?}");
                assert!(!settlement
                    .usage
                    .iter()
                    .any(|(name, n, _, _)| name == class && *n != 0));
            }
            assert_eq!(
                stated(&settlement, "per_request"),
                Some(1),
                "{settlement:?}"
            );
        }
    }
    let mut cut = Flight::forwarded(&port, &call);
    cut.upstream("bedrock-invoke", "wire-model");
    open_stream(&mut cut, INVOKE_HEAD);
    cut.piece(p::FROM_UPSTREAM, p::P_BODY, &start);
    cut.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]);
    let billed = cut.end();
    assert_eq!(stated(&billed, "input"), Some(11), "{billed:?}");
    assert_eq!(stated(&billed, "output"), Some(1), "{billed:?}");
    assert_eq!(stated(&billed, "search_units"), Some(2), "{billed:?}");
}

#[test]
fn refundable_provider_markers_withdraw_usage_before_the_client_reads_the_error() {
    let port = port(CANONICAL);
    let chat = post(route::CHAT, "/v1/chat/completions", &openai_chat(true));
    let mut gemini = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    gemini.query = "alt=sse";
    let start = br#"event: message_start
data: {"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"m","content":[],"stop_reason":null,"usage":{"input_tokens":11.5,"output_tokens":1,"server_tool_use":{"web_search_requests":2}}}}

"#;
    let failure = br#"event: error
data: {"type":"error","error":{"type":"api_error","message":"provider failed"}}

"#;
    let late = br#"event: message_delta
data: {"type":"message_delta","delta":{},"usage":{"output_tokens":99,"server_tool_use":{"web_search_requests":42}}}

"#;
    for call in [anthropic_stream_call(), chat, gemini] {
        for terminal in [None, Some(p::P_END), Some(p::P_ERROR)] {
            let mut flight = Flight::forwarded(&port, &call);
            flight.upstream("anthropic", "wire-model");
            open_stream(&mut flight, SSE_HEAD);
            let opened = flight.piece(p::FROM_UPSTREAM, p::P_BODY, start);
            assert_eq!(opened.status, Some(200), "{opened:?}");
            assert!(
                opened.usage.iter().any(|(class, amount, scale, source)| {
                    class == "input"
                        && (*amount, *scale, *source) == (11_500_000, 6, p::SRC_REPORTED)
                }),
                "{opened:?}"
            );
            assert_eq!(stated(&opened, "output"), Some(1), "{opened:?}");
            assert_eq!(stated(&opened, "search_units"), Some(2), "{opened:?}");

            let marker = flight.piece(p::FROM_UPSTREAM, p::P_BODY, failure);
            assert!(!marker.ended && marker.attempts.is_empty(), "{marker:?}");
            assert_eq!(marker.text().matches("\"error\":").count(), 1, "{marker:?}");
            assert!(!marker.usage_after_body, "{marker:?}");
            if let Some(terminal) = terminal {
                let late = flight.piece(p::FROM_UPSTREAM, p::P_BODY, late);
                assert!(late.usage.is_empty(), "{late:?}");
                let end = flight.piece(p::FROM_UPSTREAM, terminal, &[]);
                assert!(end.ended && end.attempts.is_empty(), "{end:?}");
                assert!(!end.text().contains("\"error\":"), "{end:?}");
                assert!(end
                    .usage
                    .iter()
                    .all(|(class, _, _, _)| class == "per_request"));
            }
            for settlement in [marker, flight.end()] {
                for class in ["input", "output", "search_units"] {
                    let amounts: Vec<_> = settlement
                        .usage
                        .iter()
                        .filter_map(|(name, amount, scale, source)| {
                            (class == name).then_some((*amount, *scale, *source))
                        })
                        .collect();
                    assert_eq!(
                        amounts,
                        [(0, 0, p::SRC_REPORTED)],
                        "{class}: {settlement:?}"
                    );
                }
                assert_eq!(
                    stated(&settlement, "per_request"),
                    Some(1),
                    "{settlement:?}"
                );
            }
        }
    }
}

#[test]
fn cumulative_usage_snapshots_replace_refused_classes_and_allow_recovery() {
    let port = port(CANONICAL);
    for restore in [false, true] {
        let mut flight = Flight::forwarded(&port, &anthropic_stream_call());
        flight.upstream("anthropic", "wire-model");
        open_stream(&mut flight, SSE_HEAD);
        let start = flight.piece(p::FROM_UPSTREAM, p::P_BODY, concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":5,\"output_tokens\":1,\"cache_read_input_tokens\":3}}}\n\n"
    ).as_bytes());
        assert_eq!(stated(&start, "cache_read"), Some(3), "{start:?}");
        let ping = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";
        assert!(flight
            .piece(p::FROM_UPSTREAM, p::P_BODY, ping)
            .usage
            .is_empty());
        let unreadable = flight.piece(p::FROM_UPSTREAM, p::P_BODY, concat!(
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{},\"usage\":{\"output_tokens\":2,\"cache_read_input_tokens\":\"unavailable\"}}\n\n"
    ).as_bytes());
        assert_eq!(stated(&unreadable, "cache_read"), Some(0), "{unreadable:?}");
        assert_eq!(stated(&unreadable, "input"), Some(5), "{unreadable:?}");
        assert_eq!(stated(&unreadable, "output"), Some(2), "{unreadable:?}");
        assert!(flight
            .piece(p::FROM_UPSTREAM, p::P_BODY, ping)
            .usage
            .is_empty());
        if restore {
            let restored = flight.piece(p::FROM_UPSTREAM, p::P_BODY, concat!(
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3,\"cache_read_input_tokens\":4}}\n\n"
    ).as_bytes());
            assert_eq!(stated(&restored, "cache_read"), Some(4), "{restored:?}");
        }
        let terminal = flight.piece(
            p::FROM_UPSTREAM,
            p::P_BODY | p::P_END,
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        assert!(terminal.ended, "{terminal:?}");
        let final_usage = flight.end();
        let cached: Vec<_> = final_usage
            .usage
            .iter()
            .filter_map(|(class, n, _, _)| (class == "cache_read").then_some(*n))
            .collect();
        assert_eq!(cached, [if restore { 4 } else { 0 }], "{final_usage:?}");
    }
}

#[test]
fn a_payable_translation_abort_reconciles_exact_usage_from_its_final_callback() {
    let port = port(CANONICAL);
    let mut flight = Flight::forwarded(&port, &anthropic_stream_call());
    flight.upstream("openai", "wire-model");
    open_stream(&mut flight, SSE_HEAD);
    let start = br#"data: {"choices":[{"delta":{"role":"assistant","content":"hello"}}],"usage":{"prompt_tokens":5,"prompt_tokens_details":{"cached_tokens":2},"completion_tokens":1,"total_tokens":6}}

"#;
    let opened = flight.piece(p::FROM_UPSTREAM, p::P_BODY, start);
    assert_eq!(opened.status, Some(200), "{opened:?}");
    assert_eq!(stated(&opened, "input"), Some(3), "{opened:?}");
    assert_eq!(stated(&opened, "cache_read"), Some(2), "{opened:?}");
    assert_eq!(stated(&opened, "output"), Some(1), "{opened:?}");
    // The final frame carries both a local tool translation failure and a new usage report.
    // The contradictory prompt partition is refused, while the new output remains payable.
    let correction = br#"data: {"choices":[{"delta":{"tool_calls":[{"index":128,"function":{"arguments":"bad"}}]}}],"usage":{"prompt_tokens":5,"prompt_tokens_details":{"cached_tokens":9},"completion_tokens":2,"total_tokens":7}}

"#;
    let end = flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, correction);
    assert!(end.ended && end.attempts.is_empty(), "{end:?}");
    assert_eq!(end.text().matches("event: error\n").count(), 1, "{end:?}");
    for settlement in [end, flight.end()] {
        assert_eq!(stated(&settlement, "input"), Some(0), "{settlement:?}");
        assert_eq!(stated(&settlement, "cache_read"), Some(0), "{settlement:?}");
        assert_eq!(stated(&settlement, "output"), Some(2), "{settlement:?}");
        assert_eq!(
            stated(&settlement, "per_request"),
            Some(1),
            "{settlement:?}"
        );
    }
}

#[test]
fn same_dialect_streams_drop_the_old_length_when_reframed() {
    let gemini = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    let head = &[
        ("content-type", "text/event-stream"),
        ("Content-Length", "200"),
        ("content-length", "300"),
        ("Request-ID", "stream-request-1"),
    ];
    let native = b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]},\"finishReason\":\"STOP\"}]}\n\n";
    let (_, answer) = exchange(CANONICAL, &gemini, "gemini", 200, head, &[native]);
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(
        header(&answer.headers, "content-length").is_none(),
        "{answer:?}"
    );
    assert_eq!(
        header(&answer.headers, "request-id"),
        Some(&b"stream-request-1"[..])
    );
    let array: Value = serde_json::from_slice(&answer.body).expect("JSON array");
    assert_eq!(
        array[0]["candidates"][0]["content"]["parts"][0]["text"],
        "hi"
    );
    assert!(!answer
        .audits
        .iter()
        .any(|action| action == "egress.stream_synthesized"));

    let chat = post(route::CHAT, "/v1/chat/completions", &openai_chat(true));
    let (_, answer) = exchange(CANONICAL, &chat, "openai", 200, head, &[
        b"data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
        b"data: {\"id\":\"chatcmpl-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        b"data: [DONE]\n\n",
    ]);
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(
        header(&answer.headers, "content-length").is_none(),
        "{answer:?}"
    );
    assert!(answer.text().contains("hi") && answer.text().contains("[DONE]"));
    assert!(
        !answer.text().contains("prompt_tokens"),
        "{}",
        answer.text()
    );
}

/// `models.embedContent` and `models.batchEmbedContents`: a Gemini caller served by an OpenAI member
/// reads an `EmbedContentResponse` and a `BatchEmbedContentsResponse`.
#[test]
fn gemini_embeddings_are_the_documents_embed_responses() {
    let (_, answer) = exchange(
        CANONICAL,
        &post(
            route::GEMINI_BETA,
            "/v1beta/models/emb:embedContent",
            &json!({"content": {"parts": [{"text": "alpha"}]}}),
        ),
        "openai",
        200,
        JSON_HEAD,
        &[&openai_embeddings(1)],
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    gemini("EmbedContentResponse").holds("embedContent", &answer.body);

    let upstream = br#"{
        "object": "list",
        "data": [
            {"object": "embedding", "index": 1, "embedding": [0.75, 0.5]},
            {"object": "embedding", "index": 0, "embedding": [0.25, 0.125]}
        ],
        "model": "wire-model",
        "usage": {"prompt_tokens": 4, "total_tokens": 4}
    }"#;
    let (_, answer) = exchange(
        CANONICAL,
        &post(
            route::GEMINI_BETA,
            "/v1beta/models/emb:batchEmbedContents",
            &json!({"requests": [
                {"model": "models/emb", "content": {"parts": [{"text": "alpha"}]}},
                {"model": "models/emb", "content": {"parts": [{"text": "beta"}]}}
            ]}),
        ),
        "openai",
        200,
        JSON_HEAD,
        &[upstream],
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    gemini("BatchEmbedContentsResponse").holds("batchEmbedContents", &answer.body);
    let body: Value = serde_json::from_slice(&answer.body).expect("JSON");
    assert_eq!(
        body["embeddings"],
        json!([{"values": [0.25, 0.125]}, {"values": [0.75, 0.5]}]),
        "one embedding per request, in order: {body}"
    );
}

#[test]
fn a_native_gemini_embedding_batch_keeps_its_shape_on_fallback() {
    let port = port(br#"{"format":2,"limits":{"request_body_max_bytes":512}}"#);
    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::GEMINI_BETA,
            "/v1beta/models/emb:batchEmbedContents",
            &json!({"requests": [
                {"model": "models/emb", "content": {"parts": [{"text": "alpha"}]},
                 "embedContentConfig": {"taskType": "RETRIEVAL_QUERY"}},
                {"model": "models/emb", "content": {"parts": [{"text": "beta"}]},
                 "embedContentConfig": {"taskType": "RETRIEVAL_DOCUMENT", "title": "Beta"}}
            ]}),
        ),
    );
    let oversized = flight.attempt_at(0, "gemini", &"long-embedding-model".repeat(16));
    assert!(oversized.up_path.is_none() && oversized.up_body.is_none());
    assert_eq!(oversized.attempts.len(), 1);
    assert_eq!(oversized.attempts[0].0, p::ATT_DECLINE);
    assert!(oversized.attempts[0].2.contains("request body limit"));

    let shape = gemini("BatchEmbedContentsRequest");
    for (attempt, model) in [(1, "primary-embed"), (2, "fallback-embed")] {
        let sent = flight.attempt_at(attempt, "gemini", model);
        assert!(sent.attempts.is_empty(), "{:?}", sent.attempts);
        assert_eq!(
            decoded(sent.up_path.as_deref().expect("Gemini batch URL")),
            format!("/v1beta/models/{model}:batchEmbedContents")
        );
        shape.holds("BatchEmbedContentsRequest", sent.sent());
        let body = document(sent.sent());
        let requests = body["requests"].as_array().expect("batch requests");
        assert_eq!(requests.len(), 2);
        for request in requests {
            assert_eq!(request["model"], json!(format!("models/{model}")));
        }
        assert_eq!(requests[0]["content"]["parts"][0]["text"], "alpha");
        assert_eq!(requests[1]["content"]["parts"][0]["text"], "beta");
        assert_eq!(requests[1]["embedContentConfig"]["title"], "Beta");
        if attempt == 1 {
            let failed = flight.feed(
                429,
                JSON_HEAD,
                &[br#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"rate limit"}}"#],
            );
            assert_eq!(failed.status, None);
            assert_eq!(failed.attempts.len(), 1, "{:?}", failed.attempts);
            assert_eq!(failed.attempts[0].0, p::ATT_RETRY);
        }
    }
    let upstream = br#"{"embeddings":[{"values":[0.125]},{"values":[0.625]}]}"#;
    let answer = flight.feed(200, JSON_HEAD, &[upstream]).and(flight.end());
    assert_eq!(answer.status, Some(200));
    gemini("BatchEmbedContentsResponse").holds("BatchEmbedContentsResponse", &answer.body);
    assert_eq!(answer.body.as_slice(), upstream);
}

/// `models.countTokens`: the plane serves no Gemini token count (v1.5.5 served none); what it writes
/// is Google's 404 in AIP-193's shape, never another dialect's body.
#[test]
fn gemini_count_tokens_is_answered_in_the_documents_error_shape() {
    let port = port(CANONICAL);
    let flight = Flight::open(
        &port,
        &post(
            route::GEMINI_BETA,
            "/v1beta/models/claude:countTokens",
            &json!({"contents": [{"parts": [{"text": "hi"}]}]}),
        ),
    );
    assert!(!flight.told.forward, "nothing is forwarded");
    let status = flight.told.status.expect("answered at the door");
    if let Err(why) = gemini_error(status, &flight.told.body) {
        panic!("countTokens: {why}");
    }
    let _ = flight.end();
}

/// `models.list`: the catalog a Gemini caller reads is a `ListModelsResponse`.
#[test]
fn gemini_model_listing_is_a_list_models_response() {
    let mut names = Reply::new();
    encode_catalog(&mut names, &["gemini-pinned", "claude"]).expect("a catalog fits");
    let listing = render(
        route::CATALOG_BETA,
        "/v1beta/models",
        p::RENDER_CATALOG,
        names.as_bytes(),
    );
    assert_eq!(listing.status, Some(200), "{}", listing.text());
    gemini("ListModelsResponse").holds("models.list", &listing.body);
}

/// `Converse`: a Bedrock caller served by an Anthropic member reads a `ConverseResponse`, for a text
/// answer and for a tool call.
#[test]
fn bedrock_converse_answers_are_converse_responses() {
    let shape = bedrock("ConverseResponse");
    for tool in [false, true] {
        let (_, answer) = exchange(
            CANONICAL,
            &post(
                route::BEDROCK_CONVERSE,
                "/model/claude/converse",
                &converse_request(),
            ),
            "anthropic",
            200,
            JSON_HEAD,
            &[&anthropic_answer(tool)],
        );
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        shape.holds(&format!("Converse (tool {tool})"), &answer.body);
    }
}

/// `ConverseStream`: every message is a verified event-stream frame naming a `ConverseStreamOutput`
/// member whose payload is an instance of that member's shape.
#[test]
fn bedrock_converse_stream_frames_are_converse_stream_output_members() {
    for tool in [false, true] {
        let events = anthropic_stream(tool);
        let (_, answer) = exchange(
            CANONICAL,
            &post(
                route::BEDROCK_CONVERSE_STREAM,
                "/model/claude/converse-stream",
                &converse_request(),
            ),
            "anthropic",
            200,
            SSE_HEAD,
            &refs(&events),
        );
        assert_eq!(answer.status, Some(200), "{:?}", answer.body);
        assert_eq!(
            header(&answer.headers, "content-type"),
            Some(&b"application/vnd.amazon.eventstream"[..]),
            "{:?}",
            answer.headers
        );
        let members = converse_stream(&answer.body)
            .unwrap_or_else(|why| panic!("ConverseStream (tool {tool}): {why}"));
        assert_eq!(
            members.first().map(String::as_str),
            Some("messageStart"),
            "{members:?}"
        );
        assert!(members.iter().any(|m| m == "messageStop"), "{members:?}");
        assert!(members.iter().any(|m| m == "metadata"), "{members:?}");
    }
}

/// `/v2/embed`: a Cohere caller served by an OpenAI member reads an `EmbedByTypeResponse`.
#[test]
fn cohere_embed_answers_are_embed_by_type_responses() {
    let (_, answer) = exchange(
        CANONICAL,
        &post(
            route::COHERE_EMBED,
            "/v2/embed",
            &json!({"model": "emb", "texts": ["alpha", "beta"], "input_type": "search_document",
                "embedding_types": ["float"]}),
        ),
        "openai",
        200,
        JSON_HEAD,
        &[&openai_embeddings(2)],
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    cohere_answer("/v2/embed").holds("/v2/embed", &answer.body);
    cohere("#/components/schemas/EmbedByTypeResponse").holds("EmbedByTypeResponse", &answer.body);
}

/// `/v2/rerank`: the ranking a Cohere caller reads is a `V2RerankResponse`.
#[test]
fn cohere_rerank_answers_are_v2_rerank_responses() {
    let (_, answer) = exchange(
        CANONICAL,
        &post(
            route::COHERE_RERANK,
            "/v2/rerank",
            &json!({"model": "rerank-v3.5", "query": "capital of France",
                "documents": ["Paris is the capital.", "Berlin is a city."], "top_n": 1}),
        ),
        "cohere",
        200,
        JSON_HEAD,
        &[br#"{"id":"r1","results":[{"index":0,"relevance_score":0.98}],"meta":{"api_version":{"version":"2"},"billed_units":{"search_units":1}}}"#],
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    cohere_answer("/v2/rerank").holds("/v2/rerank", &answer.body);
}

/// A complete Interaction resource, as the document defines it.
fn interaction(status: &str, steps: Value) -> Value {
    json!({
        "id": "run-1", "model": "gemini-2.5-pro", "status": status,
        "created": "2026-11-20T00:00:00Z", "updated": "2026-11-20T00:00:01Z",
        "steps": steps,
        "usage": {"total_input_tokens": 20, "total_cached_tokens": 2, "total_output_tokens": 5,
            "total_thought_tokens": 3, "total_tool_use_tokens": 0, "total_tokens": 28}
    })
}

/// A native Interactions create, opted in, served by a Gemini member: core opens its work (the run id
/// `WORK_1`), the far end answers, and the answer goes without waiting for core: a terminal snapshot's
/// usage rides it as USAGE rows plus one RUN_USAGE.
fn native_create(
    stream: bool,
    head: &[(&'static str, &'static str)],
    events: &[&[u8]],
) -> (Told, Told) {
    native_create_with_conflicts(stream, head, events, 0)
}

fn native_create_with_conflicts(
    stream: bool,
    head: &[(&'static str, &'static str)],
    events: &[&[u8]],
    conflicts: u8,
) -> (Told, Told) {
    native_create_inspected(stream, head, events, conflicts, |_| {})
}

fn native_create_inspected(
    stream: bool,
    head: &[(&'static str, &'static str)],
    events: &[&[u8]],
    conflicts: u8,
    inspect: impl FnOnce(&Told),
) -> (Told, Told) {
    let port = port(NATIVE);
    let call = post(
        route::INTERACTIONS,
        "/v1beta/interactions",
        &json!({"model": "gemini-pinned", "input": "question", "stream": stream}),
    );
    let mut flight = Flight::open(&port, &call);
    assert!(
        flight.told.status.is_none(),
        "the create waits for its work: {}",
        flight.told.text()
    );
    // Core admits the unit once, on the walk the plane states before core answers a held write: the
    // create's WORK_OPEN is held until admission, so its FORWARD (the model, the stream want) rides
    // beside it. A FORWARD stated only after the work answered names another walk than the admitted
    // one (the route's unnamed walk) and core refuses the session (`forward_walk_refused`).
    assert!(
        flight.told.forward
            && flight
                .told
                .work_ops
                .iter()
                .any(|(op, _)| *op == p::WORK_OPEN),
        "the create states its walk beside its WORK_OPEN: forward {} work {:?}",
        flight.told.forward,
        flight.told.work_ops
    );
    let mut answers = Reply::new();
    encode_work_answers(
        &mut answers,
        &[WorkAnswer {
            check: 1,
            status: 0,
            state: 0,
            reference: WORK_1,
            target: "",
        }],
    )
    .expect("a work answer fits");
    let opened = flight.piece(p::FROM_CORE, 0, answers.as_bytes());
    assert!(
        !opened.forward && opened.status.is_none(),
        "work opened, the create's one walk stands and nothing is answered yet: {:?} {}",
        opened.status,
        opened.text()
    );
    flight.native_records = Some(opened.stores.into_iter().collect());
    flight.native_conflicts = conflicts;
    let sent = flight.upstream("gemini", "gemini-2.5-pro");
    let answer = flight.feed(200, head, events);
    inspect(&answer);
    (sent, answer.and(flight.end()))
}

#[test]
fn an_unsendable_native_create_never_opens_work_or_custody() {
    let port = port(NATIVE);
    for body in [
        br#"{"model":"gemini-pinned","input":"hi","tools":[{"type":"google_search"}]}"#.as_slice(),
        br#"{"model":"gemini-pinned","input":[{"type":"image","data":"x"}]}"#,
        br#"{"model":"gemini-pinned","input":"hi","service_tier":"priority"}"#,
        br#"{"model":"gemini-pinned","input":"hi","generation_config":{"seed":1,"seed":2}}"#,
        br#"{"model":"gemini-pinned","input":"hi","generation_config":{"max_output_tokens":0}}"#,
    ] {
        let mut flight = Flight::open(
            &port,
            &Call {
                route: route::INTERACTIONS,
                method: "POST",
                path: "/v1beta/interactions",
                query: "",
                body: body.to_vec(),
            },
        );
        assert!(flight.told.forward && flight.told.status.is_none());
        assert!(flight.told.work_ops.is_empty());
        assert!(flight.told.lookups.is_empty() && flight.told.stores.is_empty());
        let attempt = flight.attempt("gemini", "gemini-2.5-pro");
        assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE);
        assert!(attempt.up_method.is_none() && attempt.up_body.is_none());
        let refused = flight.exhausted();
        assert_eq!(refused.status, Some(400));
        assert!(refused.work_ops.is_empty());
        let _ = flight.end();
    }
}

#[test]
fn native_continuation_preflight_uses_the_authenticated_predecessor() {
    let (_, made) = native_create(
        false,
        JSON_HEAD,
        &[br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#],
    );
    let (_, public) = made
        .stores
        .iter()
        .find(|(key, _)| key.as_slice() == b"ix/run-1")
        .unwrap();
    let original: Value = serde_json::from_slice(public).unwrap();
    let port = port(NATIVE);
    let call = post(
        route::INTERACTIONS,
        "/v1beta/interactions",
        &json!({"model":"gemini-pinned","input":"more","previous_interaction_id":"run-1"}),
    );
    for (field, value) in [
        ("account_namespace", json!("different-account")),
        ("pricing_mode", json!("priority")),
        ("work", json!("")),
        ("account_namespace", original["account_namespace"].clone()),
    ] {
        let mut flight = Flight::open(&port, &call);
        assert_eq!(flight.told.lookups, [b"ix/run-1".to_vec()]);
        assert!(flight.told.work_ops.is_empty());
        let mut row = original.clone();
        row[field] = value;
        let mut answer = Reply::new();
        encode_lookup_hits(
            &mut answer,
            &[(0, b"ix/run-1", &serde_json::to_vec(&row).unwrap())],
        )
        .unwrap();
        let projected = flight.piece(p::FROM_CORE, p::P_LOOKUP, answer.as_bytes());
        if row == original {
            // The continuation's walk (its model, pinned to the predecessor's member) rides beside the
            // held WORK_OPEN: core admits the unit on it.
            assert!(projected.work_ops.iter().any(|(op, _)| *op == p::WORK_OPEN));
            assert!(
                projected.forward,
                "the continuation states its walk beside its WORK_OPEN"
            );
        } else {
            assert!(projected.forward && projected.work_ops.is_empty());
            assert_eq!(
                flight.attempt("gemini", "gemini-2.5-pro").attempts[0].0,
                p::ATT_DECLINE
            );
            assert_eq!(flight.exhausted().status, Some(400));
        }
        let _ = flight.end();
    }
}

#[test]
fn confirmed_delete_stops_native_recovery_without_stating_usage_or_settling_work() {
    let (_, made) = native_create(
        false,
        JSON_HEAD,
        &[br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#],
    );
    let records: std::collections::BTreeMap<_, _> = made.stores.into_iter().collect();
    let key = b"ix/run-1".to_vec();
    let live = records.get(&key).expect("bound public run");
    let record: Value = serde_json::from_slice(live).unwrap();
    let intent = record["intent"].as_str().unwrap();
    let private = format!("in/{intent}").into_bytes();
    let port = port(NATIVE);
    let mut delete = Flight::open(
        &port,
        &Call {
            route: route::INTERACTION,
            method: "DELETE",
            path: "/v1beta/interactions/run-1",
            query: "",
            body: Vec::new(),
        },
    );
    delete.native_records = Some(records.clone());
    let mut answer = Reply::new();
    encode_lookup_hits(&mut answer, &[(0, &key, live)]).unwrap();
    // A stored run is served under its own record: no custody to reattach before the deletion.
    assert!(
        delete
            .piece(p::FROM_CORE, p::P_LOOKUP, answer.as_bytes())
            .forward
    );
    assert_eq!(
        delete
            .upstream("gemini", "gemini-2.5-pro")
            .up_method
            .as_deref(),
        Some("DELETE")
    );
    let pending = delete.native_records.as_ref().unwrap().clone();
    let reserved: Value = serde_json::from_slice(&pending[&private]).unwrap();
    assert!(reserved["delete_intent"]["generation"].is_string());
    assert_eq!(reserved["state"], "live");
    assert_eq!(reserved["content"], "bound");
    // A second attempt in this session cannot replay the DELETE.
    let retry = delete.attempt_at(1, "gemini", "gemini-2.5-pro");
    assert!(retry.up_method.is_none());
    assert_eq!(retry.attempts[0].0, p::ATT_DECLINE);

    // Another session finds the reservation even if the DELETE's response was lost.
    for method in ["DELETE", "GET"] {
        let mut contender = Flight::open(
            &port,
            &Call {
                route: route::INTERACTION,
                method,
                path: "/v1beta/interactions/run-1",
                query: "",
                body: Vec::new(),
            },
        );
        let mut answer = Reply::new();
        encode_lookup_hits(&mut answer, &[(0, &key, &pending[&key])]).unwrap();
        let blocked = contender.piece(p::FROM_CORE, p::P_LOOKUP, answer.as_bytes());
        assert_eq!(blocked.status, Some(503));
        assert!(!blocked.forward && blocked.run_usage.is_empty() && blocked.commit.is_none());
        let _ = contender.end();
    }
    let deleted = delete.feed(204, JSON_HEAD, &[]);
    assert_eq!(deleted.status, Some(204));
    assert!(deleted.work_ops.is_empty() && deleted.run_usage.is_empty());
    let after = delete.native_records.take().unwrap();
    let saved: Value = serde_json::from_slice(&after[&private]).unwrap();
    assert_eq!(saved["state"], "live");
    assert_eq!(saved["content"], "deleted_with_pending_usage");
    assert_eq!(saved["work"], record["work"]);

    let mut old = after.clone();
    let mut legacy = record.clone();
    legacy.as_object_mut().unwrap().remove("content");
    legacy.as_object_mut().unwrap().remove("intent");
    let mut old_public: Value = serde_json::from_slice(&old[&key]).unwrap();
    old_public.as_object_mut().unwrap().remove("intent");
    old_public.as_object_mut().unwrap().remove("content");
    old.insert(key.clone(), serde_json::to_vec(&old_public).unwrap());
    old.insert(private.clone(), serde_json::to_vec(&legacy).unwrap());
    for (durable, expected) in [(pending, &reserved), (after, &saved), (old, &saved)] {
        let mut recovery = Flight::open_with_work(
            &port,
            &Call {
                route: route::RECOVERY,
                method: "GET",
                path: "/_busbar/llm/interactions/recover",
                query: "",
                body: Vec::new(),
            },
            WORK_1,
        );
        assert_eq!(
            recovery.told.work_ops,
            [(p::WORK_FIND, Some(WORK_1.into()))]
        );
        recovery.native_records = Some(durable);
        let mut answer = Reply::new();
        let target = format!("/_busbar/llm/interactions/{intent}");
        encode_work_answers(
            &mut answer,
            &[WorkAnswer {
                check: 1,
                status: 0,
                state: p::WORK_LIVE,
                reference: WORK_1,
                target: &target,
            }],
        )
        .unwrap();
        let held = recovery.piece(p::FROM_CORE, p::P_WORK, answer.as_bytes());
        assert_eq!(held.status, Some(503));
        assert!(held.ended && !held.forward && held.up_method.is_none());
        assert!(held.work_ops.is_empty() && held.run_usage.is_empty());
        assert!(held.text().contains("requires reconciliation"));
        let retained: Value =
            serde_json::from_slice(&recovery.native_records.as_ref().unwrap()[&private]).unwrap();
        assert_eq!(&retained, expected);
        let _ = recovery.end();
    }
}

/// Exercise the pre-dispatch contract on an already-settled run. No custody attachment
/// is needed. The caller and target still go through the regular public lookup.
#[test]
fn native_delete_dispatch_requires_its_own_applied_commit_and_proof_to_undo() {
    use busbar_plugin_abi::fail::{fact::FACT_UNSENT, unsent::UN_NO_ROUTE};
    use busbar_plugin_abi::records::Writer;

    let (_, created) = native_create(
        false,
        JSON_HEAD,
        &[br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#],
    );
    let records: std::collections::BTreeMap<_, _> = created
        .stores
        .into_iter()
        .map(|(key, value)| {
            let mut row: Value = serde_json::from_slice(&value).unwrap();
            row["state"] = json!("final");
            (key, serde_json::to_vec(&row).unwrap())
        })
        .collect();
    let port = port(NATIVE);
    let key = b"ix/run-1".to_vec();
    let mut lookup = Reply::new();
    encode_lookup_hits(&mut lookup, &[(0, &key, &records[&key])]).unwrap();
    let open = || {
        Flight::open(
            &port,
            &Call {
                route: route::INTERACTION,
                method: "DELETE",
                path: "/v1beta/interactions/run-1",
                query: "",
                body: Vec::new(),
            },
        )
    };
    let mut conflict = open();
    let lookups = conflict
        .raw_piece(p::FROM_CORE, p::P_LOOKUP, lookup.as_bytes())
        .lookups;
    assert_eq!(lookups.len(), 2);
    let mut snapshots = Reply::new();
    for (i, key) in lookups.iter().enumerate() {
        encode_lookup_hits(&mut snapshots, &[(i as u32, key, &records[key])]).unwrap();
    }
    let reservation = conflict.raw_piece(p::FROM_CORE, p::P_LOOKUP, snapshots.as_bytes());
    assert!(reservation.forward && reservation.status.is_none());
    let (check, _) = reservation.commit.unwrap();
    assert_eq!(
        conflict.attempt("gemini", "gemini-2.5-pro").attempts[0].0,
        p::ATT_DECLINE
    );
    let mut result = Reply::new();
    encode_committed(&mut result, &[(check, commit::CONFLICT, 0, 0)]).unwrap();
    let lost = conflict.raw_piece(p::FROM_CORE, p::P_COMMITTED, result.as_bytes());
    assert!(lost.commit.is_none() && lost.status.is_none() && !lost.forward);
    let declined = conflict.attempt("gemini", "gemini-2.5-pro");
    assert_eq!(declined.attempts[0].0, p::ATT_DECLINE);
    assert!(declined.up_method.is_none());
    assert_eq!(conflict.exhausted().status, Some(503));
    let _ = conflict.end();

    // Only a proven unsent walk can undo an issued head. Before the head is supplied,
    // the plane can independently prove that this session sent nothing.
    for (issue_head, core_unsent) in [(false, false), (true, true), (true, false)] {
        let mut delete = open();
        delete.native_records = Some(records.clone());
        let armed = delete.piece(p::FROM_CORE, p::P_LOOKUP, lookup.as_bytes());
        assert!(armed.forward && armed.status.is_none());
        if issue_head {
            assert_eq!(
                delete
                    .upstream("gemini", "gemini-2.5-pro")
                    .up_method
                    .as_deref(),
                Some("DELETE")
            );
        }
        let mut refused = Reply::new();
        encode_refusal(&mut refused, 503, refused::R_NO_ROUTE, "no service").unwrap();
        if core_unsent {
            refused
                .put_fact(FACT_UNSENT, u64::from(UN_NO_ROUTE))
                .unwrap();
        }
        let result = delete.piece(p::FROM_CORE, p::P_EXHAUSTED, refused.as_bytes());
        assert_eq!(result.status, Some(503));
        assert!(result.work_ops.is_empty());
        for value in delete.native_records.as_ref().unwrap().values() {
            let row: Value = serde_json::from_slice(value).unwrap();
            assert_eq!(row["state"], "final");
            assert_eq!(row["delete_intent"].is_object(), issue_head && !core_unsent);
        }
        let _ = delete.end();
    }
    for provider_status in [None, Some(202), Some(404), Some(503)] {
        let mut delete = open();
        delete.native_records = Some(records.clone());
        assert!(
            delete
                .piece(p::FROM_CORE, p::P_LOOKUP, lookup.as_bytes())
                .forward
        );
        assert!(delete
            .upstream("gemini", "gemini-2.5-pro")
            .up_method
            .is_some());
        let pending = delete.native_records.clone();
        let result = match provider_status {
            None => delete.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]),
            Some(status) => delete.feed(status, JSON_HEAD, &[b"original response"]),
        };
        assert_eq!(result.status, Some(provider_status.unwrap_or(503)));
        if provider_status.is_some() {
            assert_eq!(result.body.as_slice(), b"original response");
        }
        assert_eq!(delete.native_records, pending);
        assert!(result.work_ops.is_empty());
        let _ = delete.end();
    }
}

#[test]
fn native_create_releases_its_id_only_after_a_successful_conditional_commit() {
    let response = br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#;
    let (_, retried) = native_create_with_conflicts(false, JSON_HEAD, &[response], 1);
    assert_eq!(retried.status, Some(200));
    assert_eq!(retried.body, response);
    let (_, refused) = native_create_with_conflicts(false, JSON_HEAD, &[response], u8::MAX);
    assert_eq!(refused.status, Some(503));
    assert!(!refused.text().contains("run-1"));
    assert!(refused.run_usage.is_empty() && refused.stores.is_empty());
}

#[test]
fn native_live_frames_can_share_a_callback_larger_than_one_retained_frame() {
    let created = b"data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"run-1\",\"status\":\"in_progress\"}}\n\n".as_slice();
    let steps = json!([{"type":"model_output","content":[{"type":"text","text":"answer"}]}]);
    let completed = format!(
        "data: {}\n\n",
        json!({
            "event_type":"interaction.completed", "interaction":interaction("completed", steps)
        })
    )
    .into_bytes();
    let comment = |byte| {
        let mut wire = vec![byte; 600 * 1024];
        wire[0] = b':';
        wire.extend_from_slice(b"\n\n");
        wire
    };
    let first = comment(b'a');
    let second = comment(b'b');
    let split = 400 * 1024;
    let joined = [&first[split..], &second].concat();
    let created_and_second = [created, &second].concat();
    // All pieces and all frames are below 1 MiB. The two complete comments from the
    // coalesced piece, or the saved prelude plus newly bound output, are above 1 MiB.
    for (mut pieces, expected) in [
        (
            vec![created, &first, &second],
            [created, &first, &second].concat(),
        ),
        (
            vec![created, &first[..split], &joined],
            [created, &first, &second].concat(),
        ),
        (
            vec![&first[..], &created_and_second],
            [&first[..], created, &second].concat(),
        ),
    ] {
        pieces.push(&completed);
        let (_, answer) = native_create(true, SSE_HEAD, &pieces);
        assert_eq!(answer.status, Some(200));
        // The terminal frames are not held for core: the run's final usage rides the answer once.
        assert!(answer.ended && answer.body == [&expected[..], &completed].concat());
        assert_eq!(answer.run_usage.len(), 1);
        assert_eq!(answer.run_usage[0].0, WORK_1);
        assert!(answer
            .stores
            .iter()
            .any(|(key, _)| key.as_slice() == b"ix/run-1"));
        assert!(
            answer.work_ops.is_empty(),
            "core settles the run's work when its receipt commits, never the plane"
        );
    }

    let (_, refused) =
        native_create_with_conflicts(true, SSE_HEAD, &[&first, &created_and_second], u8::MAX);
    assert_eq!(refused.status, Some(503));
    assert!(!refused.body.starts_with(&first) && refused.run_usage.is_empty());

    // The same amounts of data are still bounded when they actually need retention.
    let unfinished = &first[..first.len() - 2];
    for (pieces, named) in [
        (vec![created, unfinished, &second], true), // one oversized frame
        (vec![created, &completed, &first, &second], true), // held terminal bytes
        (vec![&first[..], &second], false),         // prelude before any ID
    ] {
        let (_, failed) = native_create(true, SSE_HEAD, &pieces);
        assert!(failed.ended && failed.work_ops.is_empty());
        // A run the provider named stays open (a later read states it); one it never named settles
        // at zero with the unread mark (the X4 ambiguous-create ruling).
        let (runs, unread): (Vec<String>, Vec<u8>) = if named {
            (Vec::new(), Vec::new())
        } else {
            (vec![WORK_1.to_owned()], vec![p::UR_UNREADABLE])
        };
        // The native fee rule (R13, fee_incurred): every caller answer that opened 2xx states the
        // request fee once, whatever failed after it; one that never opened 2xx states none.
        let status = failed.status.expect("the failed create answers its caller");
        let fee = if (200..300).contains(&status) {
            vec![("per_request".to_owned(), 1, 0, p::SRC_REPORTED)]
        } else {
            Vec::new()
        };
        assert_eq!(
            (statement(&failed), failed.unread.clone()),
            ((fee, runs), unread),
            "named {named}, status {status}"
        );
        assert!(failed.body.len() < first.len());
    }
}

#[test]
fn native_stream_preserves_a_validated_creation_before_a_later_frame_fails() {
    let created = b"data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"run-1\",\"model\":\"gemini-2.5-pro\",\"status\":\"in_progress\"}}\n\n";
    let bad = b"data: {\n\n";
    let combined = [created.as_slice(), bad.as_slice()].concat();
    // Exceed the parser's per-callback frame limit after the validated creation.
    let saturated = [created.as_slice(), b":x\n\n".repeat(4096).as_slice()].concat();
    for pieces in [
        vec![combined.as_slice()],
        vec![saturated.as_slice()],
        vec![created.as_slice(), bad.as_slice()],
    ] {
        let (_, answer) = native_create(true, SSE_HEAD, &pieces);
        assert!(answer.ended && answer.run_usage.is_empty());
        let bindings: Vec<_> = answer
            .stores
            .iter()
            .filter_map(|(key, value)| {
                let record: Value = serde_json::from_slice(value).ok()?;
                (record["id"] == "run-1").then_some(key.as_slice())
            })
            .collect();
        assert!(bindings.contains(&b"ix/run-1".as_slice()));
        assert!(bindings.iter().any(|key| key.starts_with(b"in/")));
    }
    let malformed_create = b"data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"run-1\",\"status\":\"invalid\"}}\n\n";
    let (_, rejected) = native_create(true, SSE_HEAD, &[malformed_create]);
    assert!(rejected
        .stores
        .iter()
        .all(|(key, _)| key.as_slice() != b"ix/run-1"));
    // The provider never named a run this plane accepted: it settles at zero with the unread mark.
    assert_eq!(
        (statement(&rejected), rejected.unread.clone()),
        (
            (Vec::new(), vec![WORK_1.to_owned()]),
            vec![p::UR_UNREADABLE]
        )
    );
}

#[test]
fn native_stream_reports_a_fatal_frame_after_an_unsupported_event_and_omits_cut_lines() {
    let created = b"data: {\"event_type\":\"interaction.created\",\"interaction\":{\"id\":\"run-1\",\"status\":\"in_progress\"}}\n\n";
    let unsupported = b"data: {\"event_type\":\"future_event\"}\n\n";
    for tail in [
        b"data: {broken\n\n".as_slice(),
        b"data: {unfinished".as_slice(),
    ] {
        let (_, answer) = native_create(true, SSE_HEAD, &[created, unsupported, tail]);
        assert!(answer.ended && answer.run_usage.is_empty());
        let body = answer.text();
        assert!(!body.contains("{broken") && !body.contains("{unfinished"));
        let error = body
            .split("\n\n")
            .find(|event| event.starts_with("event: error\n"))
            .expect("standalone terminal error");
        let payload: Value = serde_json::from_str(error.split_once("data: ").unwrap().1).unwrap();
        assert_eq!(payload["event_type"], "error");
    }
}

/// Native Interactions: the create the plane sends is a `CreateModelInteractionParams`, the
/// resource the caller reads is an `Interaction`, and every event of a streamed create is an
/// `InteractionSseEvent`.
#[test]
fn native_interactions_are_the_documents_resource_and_stream_events() {
    let steps = json!([
        {"type": "user_input", "content": [{"type": "text", "text": "question"}]},
        {"type": "model_output", "content": [{"type": "text", "text": "answer"}]}
    ]);
    let resource = interactions("#/components/schemas/Interaction");
    let whole = serde_json::to_vec(&interaction("completed", steps.clone())).expect("JSON");
    resource.holds("the far end's resource (the fixture)", &whole);
    let (sent, answer) = native_create_inspected(false, JSON_HEAD, &[&whole], 0, |told| {
        // The answer does not wait for core: it carries the run's final usage, once, as USAGE rows by
        // class (thoughts bill on the output class: 5 + 3) and one RUN_USAGE naming the run, and the
        // request fee its success-status answer incurred (per_request 1), which stays on this unit.
        let mut usage = told.usage.clone();
        usage.sort();
        let mut expected = vec![
            ("cache_read".to_owned(), 2, 0, p::SRC_REPORTED),
            ("input".to_owned(), 18, 0, p::SRC_REPORTED),
            ("output".to_owned(), 8, 0, p::SRC_REPORTED),
            ("per_request".to_owned(), 1, 0, p::SRC_REPORTED),
        ];
        expected.sort();
        assert_eq!(usage, expected);
        assert_eq!(told.run_usage.len(), 1, "one RUN_USAGE per answer");
        assert_eq!(told.run_usage[0].0, WORK_1, "the run is the create's work");
        assert_ne!(
            told.run_usage[0].1, [0; 32],
            "the evidence is the snapshot's digest"
        );
        assert!(told.unread.is_empty());
        assert!(
            told.work_ops.is_empty(),
            "core settles the run's work when its receipt commits, never the plane"
        );
    });
    assert!(answer.ended);
    interactions("#/components/schemas/CreateModelInteractionParams")
        .holds("the create sent", sent.sent());
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    resource.holds("the Interaction answered", &answer.body);

    let event = |data: Value| {
        format!(
            "event: {}\ndata: {data}\n\n",
            data["event_type"].as_str().unwrap_or("")
        )
        .into_bytes()
    };
    let events = [
        event(
            json!({"event_type": "interaction.created", "event_id": "e1",
            "interaction": {"id": "run-1", "model": "gemini-2.5-pro", "status": "in_progress"}}),
        ),
        event(
            json!({"event_type": "step.start", "event_id": "e2", "index": 0,
            "step": {"type": "model_output"}}),
        ),
        event(
            json!({"event_type": "step.delta", "event_id": "e3", "index": 0,
            "delta": {"type": "text", "text": "ans"}}),
        ),
        event(
            json!({"event_type": "step.delta", "event_id": "e4", "index": 0,
            "delta": {"type": "text", "text": "wer"}}),
        ),
        event(json!({"event_type": "step.stop", "event_id": "e5", "index": 0})),
        event(
            json!({"event_type": "interaction.completed", "event_id": "e6",
            "interaction": interaction("completed", steps)}),
        ),
    ];
    let shape = interactions("#/components/schemas/InteractionSseEvent");
    for (i, data) in events.iter().flat_map(|e| sse_data(e)).enumerate() {
        shape.holds(&format!("the far end's event {i} (the fixture)"), &data);
    }
    let (_, answer) = native_create(true, SSE_HEAD, &refs(&events));
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    assert_eq!(answer.run_usage.len(), 1);
    assert_eq!(answer.run_usage[0].0, WORK_1);
    assert_eq!(
        answer.body,
        events.concat(),
        "caller must receive every native SSE frame in order"
    );
    let data = sse_data(&answer.body);
    for (i, event) in data.iter().enumerate() {
        shape.holds(&format!("Interactions stream event {i}"), event);
    }
}

/// A background run (the create answered in progress): its records, as the create left them, and the
/// terminal resource a later read finds.
fn background_run() -> (std::collections::BTreeMap<Vec<u8>, Vec<u8>>, Vec<u8>) {
    let (_, made) = native_create(
        false,
        JSON_HEAD,
        &[br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#],
    );
    assert!(
        made.run_usage.is_empty()
            && made.unread.is_empty()
            && made.usage == [("per_request".to_owned(), 1_u64, 0_u32, p::SRC_REPORTED)],
        "a run still in flight states no usage, only the fee its 200 answer incurred: {:?}",
        made.usage
    );
    let steps = json!([{"type":"model_output","content":[{"type":"text","text":"answer"}]}]);
    let finished = serde_json::to_vec(&interaction("completed", steps)).expect("JSON");
    (made.stores.into_iter().collect(), finished)
}

/// A caller's GET of a stored run: what the plane told core while serving `resource` as the far end's
/// answer, and the records after it.
fn stored_get(
    records: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    resource: &[u8],
) -> (Told, std::collections::BTreeMap<Vec<u8>, Vec<u8>>) {
    stored_op(
        records,
        ("GET", "/v1beta/interactions/run-1", ""),
        200,
        JSON_HEAD,
        &[resource],
    )
}

/// A caller's stored operation (`method`, `path`, `query`) on `run-1`: what the plane told core while
/// the far end answered `status` with `head` and `events`, and the records after it.
fn stored_op(
    records: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    (method, path, query): (&'static str, &'static str, &'static str),
    status: u16,
    head: &[(&'static str, &'static str)],
    events: &[&[u8]],
) -> (Told, std::collections::BTreeMap<Vec<u8>, Vec<u8>>) {
    let port = port(NATIVE);
    let key = b"ix/run-1".to_vec();
    let mut get = Flight::open(
        &port,
        &Call {
            route: route::INTERACTION,
            method,
            path,
            query,
            body: Vec::new(),
        },
    );
    assert_eq!(get.told.lookups, [key.clone()]);
    get.native_records = Some(records.clone());
    let mut hit = Reply::new();
    encode_lookup_hits(&mut hit, &[(0, &key, &records[&key])]).unwrap();
    let found = get.piece(p::FROM_CORE, p::P_LOOKUP, hit.as_bytes());
    assert!(
        found.forward,
        "a stored run is forwarded at once: {}",
        found.text()
    );
    assert!(get.upstream("gemini", "gemini-2.5-pro").up_method.is_some());
    let answer = get.feed(status, head, events);
    let records = get.native_records.take().unwrap();
    (answer.and(get.end()), records)
}

/// The stored record is format 2: it names its run (core's work reference), and no custody scope.
#[test]
fn a_native_run_record_names_its_run_and_no_custody_scope() {
    let (records, _) = background_run();
    for (key, value) in &records {
        let row: Value = serde_json::from_slice(value).unwrap();
        assert_eq!(row["v"], 2, "{}", String::from_utf8_lossy(key));
        assert_eq!(row["work"], WORK_1);
        assert!(row.get("scope").is_none());
    }
    assert!(records.contains_key(b"ix/run-1".as_slice()));
}

/// Whichever request reads a run's terminal snapshot states its final usage: here the caller's own
/// GET (no work reference on the request), under the run id its record names. Two reads state the same
/// rows and digest (core's receipt makes them one bill); the answer never waits for core.
#[test]
fn a_get_of_a_finished_background_run_states_its_usage_once_under_the_run_id() {
    let (records, finished) = background_run();
    let (first, records) = stored_get(&records, &finished);
    assert_eq!(first.status, Some(200), "{}", first.text());
    assert_eq!(first.body, finished);
    assert_eq!(first.run_usage.len(), 1);
    assert_eq!(first.run_usage[0].0, WORK_1);
    assert_eq!(
        first.usage.len(),
        4,
        "three classes and the fee: {:?}",
        first.usage
    );
    assert_eq!(fee_rows(&first), [FEE]);
    assert!(first.unread.is_empty() && first.work_ops.is_empty());
    let saved: Value = serde_json::from_slice(&records[b"ix/run-1".as_slice()]).unwrap();
    assert_eq!(saved["state"], "final");
    let (again, _) = stored_get(&records, &finished);
    assert_eq!(again.status, Some(200));
    assert_eq!(
        (again.usage, again.run_usage),
        (first.usage, first.run_usage),
        "a second read of the same snapshot states the same rows and digest"
    );
}

/// A terminal snapshot whose usage cannot be read (here: tool-use tokens no class prices) states the
/// usage-unread mark: no USAGE row, no RUN_USAGE (a later read or core's ceiling closes the run), and
/// never zero as if read.
#[test]
fn an_unreadable_final_usage_states_the_unread_mark_and_closes_nothing() {
    let (records, finished) = background_run();
    let mut unreadable: Value = serde_json::from_slice(&finished).unwrap();
    unreadable["usage"]["total_tool_use_tokens"] = json!(4);
    let unreadable = serde_json::to_vec(&unreadable).unwrap();
    let (answer, records) = stored_get(&records, &unreadable);
    assert_eq!(answer.status, Some(200));
    assert_eq!(
        answer.unread,
        [p::UR_UNREADABLE],
        "one usage-unread mark, the wire reason a plane can know"
    );
    assert!(answer.run_usage.is_empty());
    assert_eq!(
        answer.usage,
        [("per_request".to_owned(), 1_u64, 0_u32, p::SRC_REPORTED)],
        "no usage class, only the fee the 200 answer incurred"
    );
    assert!(answer.work_ops.is_empty());
    let saved: Value = serde_json::from_slice(&records[b"ix/run-1".as_slice()]).unwrap();
    assert_eq!(saved["state"], "live");
}

/// A recovery poll while core's work is live reads and states the run's usage even when the plane's
/// record is already `final` (its first statement may never have committed); a poll whose work is not
/// the record's run is refused before any read.
#[test]
fn a_recovery_poll_states_a_run_core_has_not_settled_whatever_the_record_says() {
    let (records, finished) = background_run();
    let intent = serde_json::from_slice::<Value>(&records[b"ix/run-1".as_slice()]).unwrap()
        ["intent"]
        .as_str()
        .unwrap()
        .to_owned();
    let finals: std::collections::BTreeMap<_, _> = records
        .iter()
        .map(|(key, value)| {
            let mut row: Value = serde_json::from_slice(value).unwrap();
            row["state"] = json!("final");
            (key.clone(), serde_json::to_vec(&row).unwrap())
        })
        .collect();
    let port = port(NATIVE);
    for (work, served) in [(WORK_1, true), (WORK_2, false)] {
        let mut poll = Flight::open_with_work(
            &port,
            &Call {
                route: route::RECOVERY,
                method: "GET",
                path: "/_busbar/llm/interactions/recover",
                query: "",
                body: Vec::new(),
            },
            work,
        );
        poll.native_records = Some(finals.clone());
        let mut answer = Reply::new();
        let target = format!("/_busbar/llm/interactions/{intent}");
        encode_work_answers(
            &mut answer,
            &[WorkAnswer {
                check: 1,
                status: 0,
                state: p::WORK_LIVE,
                reference: work,
                target: &target,
            }],
        )
        .unwrap();
        let found = poll.piece(p::FROM_CORE, p::P_WORK, answer.as_bytes());
        if !served {
            assert_eq!(found.status, Some(503));
            assert!(!found.forward && found.run_usage.is_empty() && found.work_ops.is_empty());
            let _ = poll.end();
            continue;
        }
        assert!(found.forward, "{:?} {}", found.status, found.text());
        assert!(poll
            .upstream("gemini", "gemini-2.5-pro")
            .up_method
            .is_some());
        let read = poll.feed(200, JSON_HEAD, &[&finished]);
        assert_eq!(read.run_usage.len(), 1);
        assert_eq!(read.run_usage[0].0, WORK_1);
        assert!(
            read.work_ops.is_empty(),
            "core settles the work on the receipt; the plane never sends WORK_SETTLE"
        );
        let _ = poll.end();
    }
}

/// A native create (opted in, `stream` as asked) whose work core opened (the run id `WORK_1`), sent to
/// its Gemini member: the flight waits for the far end's answer.
fn opened_create(stream: bool) -> Flight {
    let port = port(NATIVE);
    let mut flight = Flight::open(
        &port,
        &post(
            route::INTERACTIONS,
            "/v1beta/interactions",
            &json!({"model": "gemini-pinned", "input": "question", "stream": stream}),
        ),
    );
    // The walk is stated once, beside the held WORK_OPEN; the work's answer states no second one.
    assert!(flight.told.forward);
    let mut answers = Reply::new();
    encode_work_answers(
        &mut answers,
        &[WorkAnswer {
            check: 1,
            status: 0,
            state: 0,
            reference: WORK_1,
            target: "",
        }],
    )
    .unwrap();
    let opened = flight.piece(p::FROM_CORE, 0, answers.as_bytes());
    assert!(!opened.forward && opened.status.is_none());
    flight.native_records = Some(opened.stores.into_iter().collect());
    let _ = flight.upstream("gemini", "gemini-2.5-pro");
    flight
}

/// A create the provider answered `status` (its error envelope), after core opened its work.
fn create_answered(status: u16) -> Told {
    let mut flight = opened_create(false);
    let body = format!(r#"{{"error":{{"code":{status}}}}}"#);
    let answered = flight.feed(status, JSON_HEAD, &[body.as_bytes()]);
    assert_eq!(answered.status, Some(status));
    answered.and(flight.end())
}

/// A create the provider definitely refused (a 4xx other than 408) started no paid run: its run is
/// closed once with no usage (an empty RUN_USAGE) and no unread mark, so core settles its work and
/// bills nothing beyond the create; the plane sends no WORK_SETTLE.
#[test]
fn a_refused_create_closes_its_run_with_no_usage() {
    for status in [400, 404, 429] {
        let refused = create_answered(status);
        assert_eq!(
            statement(&refused),
            (Vec::new(), vec![WORK_1.to_owned()]),
            "{status}"
        );
        assert!(refused.unread.is_empty(), "{status}: {:?}", refused.unread);
        assert!(refused.work_ops.is_empty());
    }
}

/// An ambiguous create (a 408, a 5xx, a far end cut) whose provider never named its run (no provider
/// id: the run can never be read, by the caller or by a recovery poll) settles its run at zero WITH
/// the unread mark, at once: an empty RUN_USAGE plus USAGE_UNREAD in the same answer, never a zero
/// stated as if read, and never the request fee (the answer did not open under a success status).
/// (Replaces `a_create_the_provider_failed_with_a_5xx_states_no_final_and_leaves_the_run_open`: the
/// X4 ruling leaves only a run WITH a provider id open, below.)
#[test]
fn an_ambiguous_create_without_a_provider_id_settles_its_run_at_zero_with_the_unread_mark() {
    let mut answers: Vec<(&str, u16, Told)> = [408, 500, 502, 503, 504]
        .into_iter()
        .map(|status| ("provider error", status, create_answered(status)))
        .collect();
    let mut flight = opened_create(false);
    let cut = flight
        .piece(p::FROM_UPSTREAM, p::P_ERROR, &[])
        .and(flight.end());
    answers.push(("cut before the head", 503, cut));
    for (stream, head) in [(false, JSON_HEAD), (true, SSE_HEAD)] {
        let mut flight = opened_create(stream);
        let mut bytes = Reply::new();
        encode_upstream_head(&mut bytes, 200, &pairs(head), None, None).expect("a head fits");
        let cut = flight
            .piece(p::FROM_UPSTREAM, p::P_HEAD, bytes.as_bytes())
            .and(flight.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]))
            .and(flight.end());
        answers.push(("cut after a 200 head", 503, cut));
    }
    for (what, status, told) in &answers {
        assert_eq!(told.status, Some(*status), "{what}: {}", told.text());
        assert_eq!(
            statement(told),
            (Vec::new(), vec![WORK_1.to_owned()]),
            "{what} {status}: the run settles at zero, no usage row and no fee"
        );
        assert_eq!(
            told.unread,
            [p::UR_UNREADABLE],
            "{what} {status}: with the unread mark"
        );
        assert!(told.work_ops.is_empty(), "the plane never settles work");
    }
}

/// An ambiguous create whose provider already named its run (a stream cut after
/// `interaction.created`) leaves the run open: no final and no unread mark, and its id is published,
/// so a later read (the caller's GET or core's recovery poll) states its usage.
#[test]
fn an_ambiguous_create_with_a_provider_id_leaves_its_run_open() {
    let created = b"event: interaction.created\ndata: {\"event_type\":\"interaction.created\",\"event_id\":\"e1\",\"interaction\":{\"id\":\"run-1\",\"model\":\"gemini-2.5-pro\",\"status\":\"in_progress\"}}\n\n";
    let mut flight = opened_create(true);
    let mut bytes = Reply::new();
    encode_upstream_head(&mut bytes, 200, &pairs(SSE_HEAD), None, None).expect("a head fits");
    let cut = flight
        .piece(p::FROM_UPSTREAM, p::P_HEAD, bytes.as_bytes())
        .and(flight.piece(p::FROM_UPSTREAM, p::P_BODY, created))
        .and(flight.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]))
        .and(flight.end());
    assert!(cut.ended, "{}", cut.text());
    assert!(
        cut.run_usage.is_empty() && cut.unread.is_empty(),
        "the run stays open: {:?} {:?}",
        cut.run_usage,
        cut.unread
    );
    assert!(cut
        .stores
        .iter()
        .any(|(key, _)| key.as_slice() == b"ix/run-1"));
    assert!(cut.work_ops.is_empty());
}

/// Core refused the create's work: 503, nothing dispatched, nothing stated. The create's walk was
/// stated beside its WORK_OPEN (core admits the unit on it before it answers the held work), so the
/// refusal is held: every member core's walk reaches is declined unsent and the caller reads 503 when
/// the walk ends.
#[test]
fn a_create_without_recorded_work_is_refused_before_any_paid_send() {
    let port = port(NATIVE);
    let mut flight = Flight::open(
        &port,
        &post(
            route::INTERACTIONS,
            "/v1beta/interactions",
            &json!({"model": "gemini-pinned", "input": "question"}),
        ),
    );
    assert!(flight
        .told
        .work_ops
        .iter()
        .any(|(op, _)| *op == p::WORK_OPEN));
    // The WORK_OPEN states the run's lifetime (a provider fact), once, within core's maximum.
    assert_eq!(
        flight.told.lifetimes.len(),
        1,
        "{:?}",
        flight.told.lifetimes
    );
    assert!((1..=p::RUN_LIFETIME_MAX_S).contains(&flight.told.lifetimes[0]));
    let mut answers = Reply::new();
    encode_work_answers(
        &mut answers,
        &[WorkAnswer {
            check: 1,
            status: refused::R_UNSUPPORTED,
            state: 0,
            reference: "",
            target: "",
        }],
    )
    .unwrap();
    assert!(
        flight.told.forward,
        "the create's walk rides beside its WORK_OPEN"
    );
    let opened = flight.piece(p::FROM_CORE, 0, answers.as_bytes());
    assert!(
        opened.status.is_none(),
        "the refusal is held for the walk's end"
    );
    assert!(!opened.forward && opened.stores.is_empty() && opened.run_usage.is_empty());
    assert!(
        opened.work_ops.is_empty(),
        "nothing opened, nothing to release"
    );
    let attempt = flight.attempt("gemini", "gemini-2.5-pro");
    assert_eq!(attempt.attempts.len(), 1, "{:?}", attempt.attempts);
    assert_eq!(
        attempt.attempts[0].0,
        p::ATT_DECLINE,
        "no paid send without a run"
    );
    assert!(attempt.up_method.is_none() && attempt.up_path.is_none() && attempt.up_body.is_none());
    let refused = flight.exhausted();
    assert_eq!(refused.status, Some(503));
    assert!(
        refused.stores.is_empty() && refused.run_usage.is_empty() && refused.work_ops.is_empty()
    );
    let _ = flight.end();
}

/// The request fee as the plane states it (`describe.rs` FEE_CLASS): one `per_request` unit, reported.
const FEE: (u64, u32, u32) = (1, 0, p::SRC_REPORTED);

/// The fee rows (`per_request`) an answer stated, as (amount, scale, source).
fn fee_rows(told: &Told) -> Vec<(u64, u32, u32)> {
    told.usage
        .iter()
        .filter(|(class, ..)| class == "per_request")
        .map(|&(_, amount, scale, source)| (amount, scale, source))
        .collect()
}

/// A native stream of `run-1`: created, one text step, then `interaction.completed` with its usage.
fn native_stream_events() -> Vec<Vec<u8>> {
    let event = |data: Value| {
        format!(
            "event: {}\ndata: {data}\n\n",
            data["event_type"].as_str().unwrap_or("")
        )
        .into_bytes()
    };
    let steps = json!([{"type":"model_output","content":[{"type":"text","text":"answer"}]}]);
    vec![
        event(
            json!({"event_type": "interaction.created", "event_id": "e1",
            "interaction": {"id": "run-1", "model": "gemini-2.5-pro", "status": "in_progress"}}),
        ),
        event(
            json!({"event_type": "step.start", "event_id": "e2", "index": 0,
            "step": {"type": "model_output"}}),
        ),
        event(
            json!({"event_type": "step.delta", "event_id": "e3", "index": 0,
            "delta": {"type": "text", "text": "answer"}}),
        ),
        event(json!({"event_type": "step.stop", "event_id": "e4", "index": 0})),
        event(
            json!({"event_type": "interaction.completed", "event_id": "e5",
            "interaction": interaction("completed", steps)}),
        ),
    ]
}

/// R13-RUNBILL Q1 (the relay rule, `plane.rs` `fee`): every native caller answer that opens under a
/// success status states the request fee, `per_request` 1, exactly once, beside whatever run usage
/// (USAGE + RUN_USAGE) the same answer states: a create whole and streamed (finished or still in
/// flight), a stored GET whole and streamed, a cancel and a delete as served. Synchronous test (no
/// executor): the plane port is driven by direct calls.
#[test]
fn a_native_caller_answer_opened_under_success_states_the_request_fee_once() {
    let steps = json!([{"type":"model_output","content":[{"type":"text","text":"answer"}]}]);
    let whole = serde_json::to_vec(&interaction("completed", steps.clone())).expect("JSON");
    let (_, created) = native_create(false, JSON_HEAD, &[&whole]);
    assert_eq!(created.status, Some(200), "{}", created.text());
    assert_eq!(
        created.run_usage.len(),
        1,
        "the finished create bills its run"
    );
    assert_eq!(
        fee_rows(&created),
        [FEE],
        "create whole: {:?}",
        created.usage
    );

    let events = native_stream_events();
    let (_, streamed) = native_create(true, SSE_HEAD, &refs(&events));
    assert_eq!(streamed.status, Some(200), "{}", streamed.text());
    assert!(streamed.ended && streamed.run_usage.len() == 1);
    assert_eq!(
        fee_rows(&streamed),
        [FEE],
        "create stream: {:?}",
        streamed.usage
    );

    let (records, finished) = background_run();
    let (got, _) = stored_get(&records, &finished);
    assert_eq!(got.status, Some(200), "{}", got.text());
    assert_eq!(fee_rows(&got), [FEE], "get: {:?}", got.usage);

    let (got_stream, _) = stored_op(
        &records,
        ("GET", "/v1beta/interactions/run-1", "stream=true"),
        200,
        SSE_HEAD,
        &refs(&events),
    );
    assert_eq!(got_stream.status, Some(200), "{}", got_stream.text());
    assert!(got_stream.ended);
    assert_eq!(
        fee_rows(&got_stream),
        [FEE],
        "get stream: {:?}",
        got_stream.usage
    );

    let cancelled = serde_json::to_vec(&interaction("cancelled", steps)).expect("JSON");
    let (cancel, _) = stored_op(
        &records,
        ("POST", "/v1beta/interactions/run-1/cancel", ""),
        200,
        JSON_HEAD,
        &[&cancelled],
    );
    assert_eq!(cancel.status, Some(200), "{}", cancel.text());
    assert_eq!(fee_rows(&cancel), [FEE], "cancel: {:?}", cancel.usage);

    let (deleted, _) = stored_op(
        &records,
        ("DELETE", "/v1beta/interactions/run-1", ""),
        204,
        JSON_HEAD,
        &[],
    );
    assert_eq!(deleted.status, Some(204), "{}", deleted.text());
    assert!(deleted.run_usage.is_empty());
    assert_eq!(fee_rows(&deleted), [FEE], "delete: {:?}", deleted.usage);
}

/// R13-RUNBILL Q1: a recovery poll (RQ_RECOVERY) is core's read of a run, never a caller's request: its
/// answer states the run's usage (RUN_USAGE) and no request fee. Synchronous test (no executor).
#[test]
fn a_native_recovery_poll_states_no_request_fee() {
    let (records, finished) = background_run();
    let intent = serde_json::from_slice::<Value>(&records[b"ix/run-1".as_slice()]).unwrap()
        ["intent"]
        .as_str()
        .unwrap()
        .to_owned();
    let port = port(NATIVE);
    let mut poll = Flight::open_with_work(
        &port,
        &Call {
            route: route::RECOVERY,
            method: "GET",
            path: "/_busbar/llm/interactions/recover",
            query: "",
            body: Vec::new(),
        },
        WORK_1,
    );
    poll.native_records = Some(records);
    let mut answer = Reply::new();
    let target = format!("/_busbar/llm/interactions/{intent}");
    encode_work_answers(
        &mut answer,
        &[WorkAnswer {
            check: 1,
            status: 0,
            state: p::WORK_LIVE,
            reference: WORK_1,
            target: &target,
        }],
    )
    .unwrap();
    let found = poll.piece(p::FROM_CORE, p::P_WORK, answer.as_bytes());
    assert!(found.forward, "{:?} {}", found.status, found.text());
    assert!(poll
        .upstream("gemini", "gemini-2.5-pro")
        .up_method
        .is_some());
    let read = poll.feed(200, JSON_HEAD, &[&finished]).and(poll.end());
    assert_eq!(read.status, Some(200), "{}", read.text());
    assert_eq!(read.run_usage.len(), 1, "the poll bills the run");
    assert_eq!(
        read.usage.len(),
        3,
        "the run's classes only: {:?}",
        read.usage
    );
    assert!(
        fee_rows(&read).is_empty(),
        "no fee on a recovery answer: {:?}",
        read.usage
    );
}

/// R13-RUNBILL Q1: an answer that does not open under a success status states no request fee: a
/// provider refusal of a create, a stored GET the far end failed, a far end cut before the answer
/// opened (the plane's 503), and the plane's own refusal of a stored run it cannot attribute.
/// Synchronous test (no executor).
#[test]
fn a_refused_or_failed_native_answer_states_no_request_fee() {
    let port = port(NATIVE);
    let open_create = |port: &Arc<dyn PlanePort>| {
        let mut flight = Flight::open(
            port,
            &post(
                route::INTERACTIONS,
                "/v1beta/interactions",
                &json!({"model": "gemini-pinned", "input": "question"}),
            ),
        );
        let mut answers = Reply::new();
        encode_work_answers(
            &mut answers,
            &[WorkAnswer {
                check: 1,
                status: 0,
                state: 0,
                reference: WORK_1,
                target: "",
            }],
        )
        .unwrap();
        let _ = flight.piece(p::FROM_CORE, 0, answers.as_bytes());
        let _ = flight.upstream("gemini", "gemini-2.5-pro");
        flight
    };

    let mut flight = open_create(&port);
    let refused = flight
        .feed(429, JSON_HEAD, &[br#"{"error":{"code":429}}"#])
        .and(flight.end());
    assert_eq!(refused.status, Some(429));
    assert!(refused.usage.is_empty(), "{:?}", refused.usage);

    let mut flight = open_create(&port);
    let mut head = Reply::new();
    encode_upstream_head(&mut head, 200, &pairs(JSON_HEAD), None, None).expect("a head fits");
    let cut = flight
        .piece(p::FROM_UPSTREAM, p::P_HEAD, head.as_bytes())
        .and(flight.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]))
        .and(flight.end());
    assert_eq!(cut.status, Some(503), "{}", cut.text());
    assert!(cut.usage.is_empty(), "{:?}", cut.usage);

    let (records, _) = background_run();
    let (failed, _) = stored_op(
        &records,
        ("GET", "/v1beta/interactions/run-1", ""),
        500,
        JSON_HEAD,
        &[br#"{"error":{"code":500}}"#],
    );
    assert_eq!(failed.status, Some(500));
    assert!(failed.usage.is_empty(), "{:?}", failed.usage);

    let mut missing = Flight::open(
        &port,
        &Call {
            route: route::INTERACTION,
            method: "GET",
            path: "/v1beta/interactions/run-1",
            query: "",
            body: Vec::new(),
        },
    );
    let missed = missing
        .piece(p::FROM_CORE, p::P_LOOKUP, &[])
        .and(missing.end());
    assert_eq!(missed.status, Some(404), "{}", missed.text());
    assert!(missed.usage.is_empty(), "{:?}", missed.usage);
}

// ---------------------------------------------------------------------------------------------------
// (b) The requests the plane writes to a Gemini, Bedrock or Cohere far end.

/// `models.generateContent` and `models.streamGenerateContent`: an OpenAI chat request reaches a
/// Gemini member as a `GenerateContentRequest`, at the document's path once `%XX`-decoded (the plane
/// writes every reserved byte of a far end's path as `%XX`, `:` included, as 1.5.5 did and as
/// `exchange_attempt` pins).
#[test]
fn gemini_egress_requests_are_generate_content_requests() {
    let shape = gemini("GenerateContentRequest");
    for (stream, action) in [
        (false, ":generateContent"),
        (true, ":streamGenerateContent"),
    ] {
        let port = port(CANONICAL);
        let mut flight = Flight::forwarded(
            &port,
            &post(route::CHAT, "/v1/chat/completions", &openai_chat(stream)),
        );
        let sent = flight.upstream("gemini", "gemini-wire");
        let path = decoded(sent.up_path.as_deref().unwrap_or_default());
        assert!(
            path.contains(&format!("/models/gemini-wire{action}")),
            "the document's path for {action}: {path}"
        );
        shape.holds(
            &format!("GenerateContentRequest (stream {stream})"),
            sent.sent(),
        );
        let _ = flight.end();
    }
}

/// `models.embedContent`: an OpenAI embeddings request reaches a Gemini member as an
/// `EmbedContentRequest`.
#[test]
fn gemini_egress_embeddings_are_embed_content_requests() {
    let port = port(CANONICAL);
    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::EMBEDDINGS,
            "/v1/embeddings",
            &json!({"model": "emb", "input": "alpha", "dimensions": 8}),
        ),
    );
    let sent = flight.upstream("gemini", "gemini-embed");
    assert!(
        sent.up_path
            .as_deref()
            .is_some_and(|p| decoded(p).ends_with(":embedContent")),
        "{:?}",
        sent.up_path
    );
    gemini("EmbedContentRequest").holds("EmbedContentRequest", sent.sent());
    let _ = flight.end();
}

fn forwarded_embedding(port: &Arc<dyn PlanePort>, call: &Call, dialect: &str) -> Value {
    let mut flight = Flight::forwarded(port, call);
    let sent = flight.upstream(dialect, "embed-wire");
    let body = serde_json::from_slice(sent.sent()).expect("embedding request JSON");
    let _ = flight.end();
    body
}

fn assert_embedding_declined(port: &Arc<dyn PlanePort>, call: &Call, dialect: &str, reason: &str) {
    let mut flight = Flight::forwarded(port, call);
    let declined = flight.attempt(dialect, "embed-wire");
    assert!(
        declined.up_method.is_none() && declined.up_body.is_none(),
        "{declined:?}"
    );
    assert_eq!(declined.attempts.len(), 1, "{declined:?}");
    assert_eq!(declined.attempts[0].0, p::ATT_DECLINE, "{declined:?}");
    assert!(declined.attempts[0].2.contains(reason), "{declined:?}");
    assert_eq!(flight.exhausted().status, Some(400));
    let _ = flight.end();
}

#[test]
fn gemini_and_cohere_translate_equivalent_embedding_roles() {
    let port = port(CANONICAL);
    for (gemini, cohere) in [
        ("RETRIEVAL_QUERY", "search_query"),
        ("RETRIEVAL_DOCUMENT", "search_document"),
        ("CLASSIFICATION", "classification"),
        ("CLUSTERING", "clustering"),
    ] {
        for options in [
            json!({"taskType": gemini}),
            json!({"taskType": "FACT_VERIFICATION", "embedContentConfig": {"taskType": gemini}}),
        ] {
            let mut body = options;
            body["content"] = json!({"parts": [{"text": "alpha"}]});
            let call = post(route::GEMINI_BETA, "/v1beta/models/emb:embedContent", &body);
            assert_eq!(
                forwarded_embedding(&port, &call, "cohere")["input_type"],
                cohere
            );
        }
        let call = post(
            route::COHERE_EMBED,
            "/v2/embed",
            &json!({"model": "emb", "texts": ["alpha"], "input_type": cohere}),
        );
        assert_eq!(
            forwarded_embedding(&port, &call, "gemini")["taskType"],
            gemini
        );
    }
}

#[test]
fn embedding_roles_keep_existing_defaults_when_unset() {
    let port = port(CANONICAL);
    for mut body in [
        json!({}),
        json!({"taskType": "TASK_TYPE_UNSPECIFIED"}),
        json!({"embedContentConfig": {"taskType": "TASK_TYPE_UNSPECIFIED"}}),
    ] {
        body["content"] = json!({"parts": [{"text": "alpha"}]});
        let call = post(route::GEMINI_BETA, "/v1beta/models/emb:embedContent", &body);
        assert_eq!(
            forwarded_embedding(&port, &call, "cohere")["input_type"],
            "search_document"
        );
    }
    let call = post(
        route::COHERE_EMBED,
        "/v2/embed",
        &json!({"model": "emb", "texts": ["alpha"]}),
    );
    assert!(forwarded_embedding(&port, &call, "gemini")
        .get("taskType")
        .is_none());
}

#[test]
fn embedding_lanes_decline_explicit_roles_without_an_equivalent() {
    let port = port(CANONICAL);
    let gemini = post(
        route::GEMINI_BETA,
        "/v1beta/models/emb:embedContent",
        &json!({"content": {"parts": [{"text": "alpha"}]}, "taskType": "SEMANTIC_SIMILARITY"}),
    );
    assert_embedding_declined(&port, &gemini, "cohere", "Gemini taskType");
    assert_eq!(
        forwarded_embedding(&port, &gemini, "gemini")["taskType"],
        "SEMANTIC_SIMILARITY"
    );
    let cohere = post(
        route::COHERE_EMBED,
        "/v2/embed",
        &json!({"model": "emb", "texts": ["alpha"], "input_type": "image"}),
    );
    assert_embedding_declined(&port, &cohere, "gemini", "Cohere input_type");
}

#[test]
fn gemini_batches_need_one_role_to_translate_to_cohere() {
    let port = port(CANONICAL);
    for second_role in [
        "RETRIEVAL_QUERY",
        "RETRIEVAL_DOCUMENT",
        "TASK_TYPE_UNSPECIFIED",
    ] {
        let call = post(
            route::GEMINI_BETA,
            "/v1beta/models/emb:batchEmbedContents",
            &json!({"requests": [
                {"model": "models/emb", "content": {"parts": [{"text": "alpha"}]},
                 "taskType": "RETRIEVAL_QUERY"},
                {"model": "models/emb", "content": {"parts": [{"text": "beta"}]},
                 "embedContentConfig": {"taskType": second_role}}
            ]}),
        );
        if second_role == "RETRIEVAL_QUERY" {
            let sent = forwarded_embedding(&port, &call, "cohere");
            assert_eq!(sent["texts"], json!(["alpha", "beta"]));
            assert_eq!(sent["input_type"], "search_query");
        } else {
            assert_embedding_declined(&port, &call, "cohere", "entire Gemini embeddings batch");
            assert_eq!(
                forwarded_embedding(&port, &call, "openai")["input"],
                json!(["alpha", "beta"])
            );
        }
    }
}

#[test]
fn cohere_embeddings_use_openai_only_when_all_requested_encodings_fit() {
    let port = port(CANONICAL);
    let mut body = json!({"model": "emb", "texts": ["alpha"]});
    let default = post(route::COHERE_EMBED, "/v2/embed", &body);
    assert!(forwarded_embedding(&port, &default, "openai")
        .get("encoding_format")
        .is_none());
    for (formats, expected) in [
        (json!([]), None),
        (json!(["float", "float"]), None),
        (json!(["base64", "base64"]), Some("base64")),
    ] {
        body["embedding_types"] = formats;
        let call = post(route::COHERE_EMBED, "/v2/embed", &body);
        let translated = forwarded_embedding(&port, &call, "openai");
        assert_eq!(
            translated.get("encoding_format").and_then(Value::as_str),
            expected
        );
    }
    for formats in [
        json!(["float", "base64"]),
        json!(["int8"]),
        json!(["uint8"]),
        json!(["binary"]),
        json!(["ubinary"]),
        json!(["base64", "int8"]),
        json!(["unsupported"]),
    ] {
        body["embedding_types"] = formats;
        let call = post(route::COHERE_EMBED, "/v2/embed", &body);
        assert_embedding_declined(&port, &call, "openai", "single embeddings encoding format");
        assert_eq!(
            forwarded_embedding(&port, &call, "cohere")["embedding_types"],
            body["embedding_types"]
        );
    }
}

#[test]
fn openai_embeddings_require_float_on_gemini_and_bedrock() {
    let port = port(CANONICAL);
    let call = |body: Value| post(route::EMBEDDINGS, "/v1/embeddings", &body);
    let default = call(json!({"model": "emb", "input": "alpha"}));
    let float = call(json!({"model": "emb", "input": "alpha", "encoding_format": "float"}));
    let base64 = call(json!({"model": "emb", "input": "alpha", "encoding_format": "base64"}));

    for (dialect, input_path) in [
        ("gemini", "/content/parts/0/text"),
        ("bedrock", "/inputText"),
    ] {
        for request in [&default, &float] {
            let sent = forwarded_embedding(&port, request, dialect);
            assert_eq!(
                sent.pointer(input_path).and_then(Value::as_str),
                Some("alpha")
            );
        }
        assert_embedding_declined(&port, &base64, dialect, "supports only float encoding");
    }
    assert_eq!(
        forwarded_embedding(&port, &base64, "openai")["encoding_format"],
        "base64"
    );
}

#[test]
fn cohere_embeddings_require_float_on_gemini_and_bedrock() {
    let port = port(CANONICAL);
    for (dialect, input_path) in [
        ("gemini", "/content/parts/0/text"),
        ("bedrock", "/inputText"),
    ] {
        for formats in [
            None,
            Some(json!([])),
            Some(json!(["float"])),
            Some(json!(["float", "float"])),
        ] {
            let mut body = json!({"model": "emb", "texts": ["alpha"]});
            if let Some(formats) = formats {
                body["embedding_types"] = formats;
            }
            let call = post(route::COHERE_EMBED, "/v2/embed", &body);
            let sent = forwarded_embedding(&port, &call, dialect);
            assert_eq!(
                sent.pointer(input_path).and_then(Value::as_str),
                Some("alpha")
            );
        }
        for formats in [
            json!(["base64"]),
            json!(["int8"]),
            json!(["uint8"]),
            json!(["binary"]),
            json!(["ubinary"]),
            json!(["float", "base64"]),
            json!(["float", "binary"]),
            json!(["unsupported"]),
        ] {
            let call = post(
                route::COHERE_EMBED,
                "/v2/embed",
                &json!({"model": "emb", "texts": ["alpha"], "embedding_types": formats}),
            );
            assert_embedding_declined(&port, &call, dialect, "supports only float encoding");
        }
    }
}

/// `Converse` and `ConverseStream`: an OpenAI chat request reaches a Bedrock member as the body of a
/// `ConverseRequest` (`ConverseStreamRequest`), at the operation's `requestUri`.
#[test]
fn bedrock_egress_requests_are_converse_requests() {
    for (stream, op, shape) in [
        (false, "/converse", "ConverseRequest"),
        (true, "/converse-stream", "ConverseStreamRequest"),
    ] {
        let port = port(CANONICAL);
        let mut flight = Flight::forwarded(
            &port,
            &post(route::CHAT, "/v1/chat/completions", &openai_chat(stream)),
        );
        let sent = flight.upstream("bedrock", "anthropic.claude-wire");
        let path = sent.up_path.clone().unwrap_or_default();
        assert!(
            path.ends_with(&format!("/model/anthropic.claude-wire{op}")),
            "botocore requestUri /model/{{modelId}}{op}: {path}"
        );
        bedrock(shape).holds(shape, sent.sent());
        let _ = flight.end();
    }
}

/// `/v2/chat`, `/v2/embed` and `/v2/rerank`: what reaches a Cohere member is the request body the
/// document declares for its path.
#[test]
fn cohere_egress_requests_are_the_documents_requests() {
    for stream in [false, true] {
        let port = port(CANONICAL);
        let mut flight = Flight::forwarded(
            &port,
            &post(route::CHAT, "/v1/chat/completions", &openai_chat(stream)),
        );
        let sent = flight.upstream("cohere", "command-wire");
        assert_eq!(sent.up_path.as_deref(), Some("/v2/chat"));
        cohere_request("/v2/chat").holds(&format!("/v2/chat (stream {stream})"), sent.sent());
        let _ = flight.end();
    }

    let port = port(CANONICAL);
    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::EMBEDDINGS,
            "/v1/embeddings",
            &json!({"model": "emb", "input": ["alpha", "beta"]}),
        ),
    );
    let sent = flight.upstream("cohere", "embed-wire");
    assert_eq!(sent.up_path.as_deref(), Some("/v2/embed"));
    cohere_request("/v2/embed").holds("/v2/embed", sent.sent());
    let _ = flight.end();

    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::COHERE_RERANK,
            "/v2/rerank",
            &json!({"model": "rerank-v3.5", "query": "capital of France",
                "documents": ["Paris is the capital.", "Berlin is a city."], "top_n": 1}),
        ),
    );
    let sent = flight.upstream("cohere", "rerank-wire");
    assert_eq!(sent.up_path.as_deref(), Some("/v2/rerank"));
    cohere_request("/v2/rerank").holds("/v2/rerank", sent.sent());
    let _ = flight.end();

    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::COHERE,
            "/v2/chat",
            &json!({"model": "command", "messages": [{"role": "user", "content": "hi"}]}),
        ),
    );
    let sent = flight.upstream("cohere", "command-wire");
    cohere_request("/v2/chat").holds("/v2/chat relayed", sent.sent());
    let _ = flight.end();
}

// ---------------------------------------------------------------------------------------------------
// (c) The error bodies, each to the document's shape for its status.

/// Every core refusal a Gemini caller reads is AIP-193's JSON error for its status.
#[test]
fn gemini_refusals_are_the_aip_193_error_for_their_status() {
    for (status, code, words) in CORE_REFUSALS {
        for (route, path) in [
            (route::GEMINI_BETA, "/v1beta/models/claude:generateContent"),
            (
                route::GEMINI_BETA,
                "/v1beta/models/claude:streamGenerateContent",
            ),
            (route::INTERACTIONS, "/v1beta/interactions"),
        ] {
            let told = render(
                route,
                path,
                p::RENDER_REFUSAL,
                &core_refusal(*status, *code, words),
            );
            let sent = told.status.expect("a status");
            if let Err(why) = gemini_error(sent, &told.body) {
                panic!("{path}, core refusal {status} {code}: {why}");
            }
        }
    }
}

/// A Gemini caller whose request the plane cannot read, or whose walk ends on a failed far end,
/// reads AIP-193's JSON error for the status it is sent.
#[test]
fn gemini_failures_are_the_aip_193_error_for_their_status() {
    let port = port(CANONICAL);
    for body in [&b"{not json"[..], br#"{"contents": 3}"#] {
        let read = finally_read(
            &port,
            &Call {
                route: route::GEMINI_BETA,
                method: "POST",
                path: "/v1beta/models/claude:generateContent",
                query: "",
                body: body.to_vec(),
            },
            "anthropic",
        );
        let status = read.status.expect("the caller is answered");
        if let Err(why) = gemini_error(status, &read.body) {
            panic!("{}: {why}", String::from_utf8_lossy(body));
        }
    }
    for (status, far) in [
        (
            429,
            &br#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#[..],
        ),
        (
            500,
            br#"{"type":"error","error":{"type":"api_error","message":"boom"}}"#,
        ),
        (
            529,
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        ),
    ] {
        let mut flight = Flight::forwarded(
            &port,
            &post(
                route::GEMINI_BETA,
                "/v1beta/models/claude:generateContent",
                &gemini_request(),
            ),
        );
        let _ = flight.upstream("anthropic", "wire-model");
        let failed = flight.feed(status, JSON_HEAD, &[far]);
        let last = failed.and(flight.exhausted()).and(flight.end());
        let sent = last.status.expect("the walk ends on an answer");
        if let Err(why) = gemini_error(sent, &last.body) {
            panic!("far end {status}: {why}");
        }
    }
    // Native Interactions not enabled: the model is named to core first, the member core admits is
    // declined, and the caller reads the refusal when the walk ends.
    let mut flight = Flight::forwarded(
        &port,
        &post(
            route::INTERACTIONS,
            "/v1beta/interactions",
            &json!({"model": "gemini-2.5-pro", "input": "hi"}),
        ),
    );
    let declined = flight.attempt("gemini", "gemini-2.5-pro");
    let last = declined.and(flight.exhausted()).and(flight.end());
    let status = last
        .status
        .expect("not enabled is answered once core admitted the model");
    if let Err(why) = gemini_error(status, &last.body) {
        panic!("interactions not enabled: {why}");
    }
}

/// Every core refusal a Bedrock caller reads names, in `x-amzn-errortype`, a Converse exception sent
/// with its defined HTTP status, and its body is that exception.
#[test]
fn bedrock_refusals_are_converse_exceptions_with_their_defined_status() {
    for (status, code, words) in CORE_REFUSALS {
        for (route, path) in [
            (route::BEDROCK_CONVERSE, "/model/claude/converse"),
            (
                route::BEDROCK_CONVERSE_STREAM,
                "/model/claude/converse-stream",
            ),
        ] {
            let told = render(
                route,
                path,
                p::RENDER_REFUSAL,
                &core_refusal(*status, *code, words),
            );
            let sent = told.status.expect("a status");
            if let Err(why) = bedrock_error(sent, &told.headers, &told.body) {
                panic!("{path}, core refusal {status} {code}: {why}");
            }
        }
    }
}

/// A Bedrock caller whose request the plane cannot read, or whose walk ends on a failed far end,
/// reads a Converse exception sent with its defined HTTP status.
#[test]
fn bedrock_failures_are_converse_exceptions_with_their_defined_status() {
    let port = port(CANONICAL);
    for body in [&b"{not json"[..], br#"{"messages": 3}"#] {
        let read = finally_read(
            &port,
            &Call {
                route: route::BEDROCK_CONVERSE,
                method: "POST",
                path: "/model/claude/converse",
                query: "",
                body: body.to_vec(),
            },
            "anthropic",
        );
        let status = read.status.expect("the caller is answered");
        if let Err(why) = bedrock_error(status, &read.headers, &read.body) {
            panic!("{}: {why}", String::from_utf8_lossy(body));
        }
    }
    for (status, far) in [
        (
            429,
            &br#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#[..],
        ),
        (
            500,
            br#"{"type":"error","error":{"type":"api_error","message":"boom"}}"#,
        ),
        (
            529,
            br#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        ),
    ] {
        let mut flight = Flight::forwarded(
            &port,
            &post(
                route::BEDROCK_CONVERSE,
                "/model/claude/converse",
                &converse_request(),
            ),
        );
        let _ = flight.upstream("anthropic", "wire-model");
        let failed = flight.feed(status, JSON_HEAD, &[far]);
        let last = failed.and(flight.exhausted()).and(flight.end());
        let sent = last.status.expect("the walk ends on an answer");
        if let Err(why) = bedrock_error(sent, &last.headers, &last.body) {
            panic!("far end {status}: {why}");
        }
    }
}

/// The typed plugin may receive padding by itself or in the same callback as the reply.
fn gemini_padded_flight(port: &Arc<dyn PlanePort>) -> Flight {
    let call = post(
        route::GEMINI_BETA,
        "/v1beta/models/m:streamGenerateContent",
        &gemini_request(),
    );
    let mut flight = Flight::forwarded(port, &call);
    let attempted = flight.upstream("gemini", "wire-model");
    assert!(attempted.attempts.is_empty());
    let mut bytes = Reply::new();
    let headers = pairs(&[
        ("content-type", "application/json"),
        ("Content-Length", "1024"),
        ("CONTENT-LENGTH", "2048"),
        ("request-id", "upstream-gemini"),
    ]);
    encode_upstream_head(&mut bytes, 200, &headers, None, None).expect("upstream head");
    let first = flight.piece(p::FROM_UPSTREAM, p::P_HEAD, bytes.as_bytes());
    assert!(first.status.is_none() && first.body.is_empty());
    flight
}

#[test]
fn gemini_padding_past_the_cap_keeps_array_and_object_framing_independent_of_callbacks() {
    const CAP: usize = 512;
    let port = port(br#"{"format":2,"limits":{"request_body_max_bytes":512}}"#);
    let mut pad = b" \r\n\t".repeat(129);
    pad.push(b'\n');
    let object = br#"{"candidates":[{"content":{"parts":[{"text":"ok"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}}"#;
    let native = [b"[ ".as_slice(), object, b" ]"].concat();
    let mut at_cap = object.to_vec();
    at_cap.resize(CAP, b' ');
    let over_cap = [at_cap.as_slice(), b" "].concat();
    let failed = std::str::from_utf8(object)
        .unwrap()
        .replace("STOP", "MALFORMED_FUNCTION_CALL");
    for (tail, synthesized, error, counts) in [
        (native.as_slice(), false, None, Some((5, 2))),
        (object.as_slice(), true, None, Some((5, 2))),
        (at_cap.as_slice(), true, None, Some((5, 2))),
        (over_cap.as_slice(), false, Some(500), None),
        (failed.as_bytes(), false, Some(502), Some((5, 2))),
        (b"{", false, Some(500), None),
        (b"! invalid [", false, Some(500), None),
        (b"", false, Some(500), None),
    ] {
        let wire = [pad.as_slice(), tail].concat();
        for split in [false, true] {
            let mut flight = gemini_padded_flight(&port);
            let answer = if split {
                let held = flight.piece(p::FROM_UPSTREAM, p::P_BODY, &pad[..CAP]);
                assert!(held.status.is_none() && held.body.is_empty());
                let opened = flight.piece(p::FROM_UPSTREAM, p::P_BODY, &pad[CAP..]);
                assert_eq!(opened.status, Some(200));
                assert_eq!(opened.body, pad);
                let mid = tail.len() / 2;
                opened
                    .and(flight.piece(p::FROM_UPSTREAM, p::P_BODY, &tail[..mid]))
                    .and(flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, &tail[mid..]))
            } else {
                flight.piece(p::FROM_UPSTREAM, p::P_BODY | p::P_END, &wire)
            }
            .and(flight.end());
            assert_eq!(answer.status, Some(200));
            assert!(answer.ended && answer.attempts.is_empty());
            assert_eq!(
                header(&answer.headers, "content-type"),
                Some(b"application/json".as_slice())
            );
            assert!(header(&answer.headers, "content-length").is_none());
            assert_eq!(
                header(&answer.headers, "request-id"),
                Some(b"upstream-gemini".as_slice())
            );
            assert!(answer.body.starts_with(&pad));
            let body: Value = serde_json::from_slice(&answer.body).expect("valid Gemini array");
            assert_eq!(body.as_array().map(Vec::len), Some(1));
            if let Some(code) = error {
                assert_eq!(body[0]["error"]["code"].as_u64(), Some(code));
            } else if synthesized {
                assert_eq!(
                    &answer.body[pad.len()..],
                    [b"[".as_slice(), tail, b"]"].concat().as_slice()
                );
            } else {
                assert_eq!(answer.body, wire);
            }
            assert_eq!(
                answer
                    .audits
                    .iter()
                    .filter(|a| a.as_str() == "egress.stream_synthesized")
                    .count(),
                usize::from(synthesized)
            );
            let last = |class| {
                answer
                    .usage
                    .iter()
                    .rev()
                    .find(|row| row.0 == class)
                    .map(|row| row.1)
            };
            assert_eq!(last("input"), counts.map(|(i, _)| i));
            assert_eq!(last("output"), counts.map(|(_, o)| o));
            assert_eq!(last("per_request"), Some(1));
            assert!(answer.usage.iter().all(|r| r.3 == p::SRC_REPORTED));
        }
    }
}

#[test]
fn gemini_cut_after_padding_uses_the_object_error_or_preserves_the_active_native_stream() {
    let port = port(br#"{"format":2,"limits":{"request_body_max_bytes":512}}"#);
    let pad = vec![b' '; 513];
    for (tail, native) in [
        (b"".as_slice(), false),
        (b"{\"candidates\":", false),
        (
            br#"[{"usageMetadata":{"promptTokenCount":7}},{"content":"#,
            true,
        ),
    ] {
        let mut flight = gemini_padded_flight(&port);
        let answer = flight
            .piece(p::FROM_UPSTREAM, p::P_BODY, &pad)
            .and(flight.piece(p::FROM_UPSTREAM, p::P_BODY, tail))
            .and(flight.piece(p::FROM_UPSTREAM, p::P_ERROR, &[]))
            .and(flight.end());
        assert_eq!(answer.status, Some(200));
        assert!(answer.ended && answer.attempts.is_empty());
        assert!(header(&answer.headers, "content-length").is_none());
        assert!(answer
            .audits
            .iter()
            .all(|a| a != "egress.stream_synthesized"));
        if native {
            assert_eq!(answer.body, [pad.as_slice(), tail].concat());
            assert!(answer
                .usage
                .iter()
                .any(|r| r.0 == "input" && r.1 == 7 && r.3 == p::SRC_REPORTED));
        } else {
            let array: Value =
                serde_json::from_slice(&answer.body).expect("complete in-band error");
            assert_eq!(array[0]["error"]["code"].as_u64(), Some(502));
            assert!(answer.usage.iter().all(|r| r.0 == "per_request"));
        }
        assert!(answer
            .usage
            .iter()
            .any(|r| r.0 == "per_request" && r.1 == 1));
    }
}

/// The run's statement, sorted: its USAGE rows by class, and the run ids its RUN_USAGE named.
fn statement(told: &Told) -> (Vec<(String, u64, u32, u32)>, Vec<String>) {
    let mut usage = told.usage.clone();
    usage.sort();
    let runs = told.run_usage.iter().map(|(run, _)| run.clone()).collect();
    (usage, runs)
}

/// The background run's final usage by class (input 20 - cached 2; output 5 + thoughts 3).
fn background_final() -> Vec<(String, u64, u32, u32)> {
    let mut rows = vec![
        ("cache_read".to_owned(), 2, 0, p::SRC_REPORTED),
        ("input".to_owned(), 18, 0, p::SRC_REPORTED),
        ("output".to_owned(), 8, 0, p::SRC_REPORTED),
    ];
    rows.sort();
    rows
}

/// A create the provider answered terminal at once, whose record publication then fails: the 503
/// still carries the run's statement (its USAGE rows + RUN_USAGE). RUN_USAGE is keyed by core's work
/// id, not by the plane's index: dropping it would lose the bill for a run the provider finished.
/// The held answer itself is dropped whole, its request fee included (R13: a held answer whose
/// publication fails is never sent), so the 503 states the run's rows and never `per_request`.
#[test]
fn a_failed_publication_still_states_the_runs_final_usage() {
    let steps = json!([{"type":"model_output","content":[{"type":"text","text":"answer"}]}]);
    let whole = serde_json::to_vec(&interaction("completed", steps)).expect("JSON");
    let (_, refused) = native_create_with_conflicts(false, JSON_HEAD, &[&whole], u8::MAX);
    assert_eq!(refused.status, Some(503), "{}", refused.text());
    assert!(!refused.text().contains("run-1"));
    assert_eq!(
        statement(&refused),
        (background_final(), vec![WORK_1.to_owned()]),
        "the run's statement rides the 503"
    );
    assert!(fee_rows(&refused).is_empty(), "never the held answer's fee");
    assert!(refused.unread.is_empty() && refused.work_ops.is_empty());
}

/// A continuation create is a new run (new work, `WORK_2`): its own run is closed by its own answer,
/// never its predecessor's (`WORK_1`). A definite provider refusal (4xx other than 408) closes it
/// with an empty final; an ambiguous one (408, 5xx) names no provider id, so it settles at zero with
/// the unread mark. It never holds a live-run slot for its whole lifetime because it continued
/// another run.
#[test]
fn a_refused_continuation_create_closes_its_own_run() {
    let (_, made) = native_create(
        false,
        JSON_HEAD,
        &[br#"{"id":"run-1","status":"in_progress","model":"gemini-2.5-pro"}"#],
    );
    let (_, public) = made
        .stores
        .iter()
        .find(|(key, _)| key.as_slice() == b"ix/run-1")
        .expect("the predecessor's public record");
    let public = public.clone();
    let port = port(NATIVE);
    let call = post(
        route::INTERACTIONS,
        "/v1beta/interactions",
        &json!({"model":"gemini-pinned","input":"more","previous_interaction_id":"run-1"}),
    );
    for (status, definite) in [
        (400, true),
        (429, true),
        (408, false),
        (500, false),
        (503, false),
    ] {
        let mut flight = Flight::open(&port, &call);
        assert_eq!(flight.told.lookups, [b"ix/run-1".to_vec()]);
        let mut hit = Reply::new();
        encode_lookup_hits(&mut hit, &[(0, b"ix/run-1", &public)]).unwrap();
        let projected = flight.piece(p::FROM_CORE, p::P_LOOKUP, hit.as_bytes());
        assert!(
            projected.forward && projected.work_ops.iter().any(|(op, _)| *op == p::WORK_OPEN),
            "a continuation opens new work beside its walk: {:?} {}",
            projected.work_ops,
            projected.text()
        );
        let mut answers = Reply::new();
        encode_work_answers(
            &mut answers,
            &[WorkAnswer {
                check: 1,
                status: 0,
                state: 0,
                reference: WORK_2,
                target: "",
            }],
        )
        .unwrap();
        let opened = flight.piece(p::FROM_CORE, 0, answers.as_bytes());
        assert!(opened.status.is_none(), "{}", opened.text());
        assert!(flight
            .upstream("gemini", "gemini-2.5-pro")
            .up_method
            .is_some());
        let body = format!(r#"{{"error":{{"code":{status}}}}}"#);
        let answered = flight
            .feed(status, JSON_HEAD, &[body.as_bytes()])
            .and(flight.end());
        assert_eq!(answered.status, Some(status));
        assert_eq!(
            statement(&answered),
            (Vec::new(), vec![WORK_2.to_owned()]),
            "{status}: the continuation closes its own run, never its predecessor's"
        );
        let unread: &[u8] = if definite { &[] } else { &[p::UR_UNREADABLE] };
        assert_eq!(answered.unread, unread, "{status}");
        assert!(answered.work_ops.is_empty());
    }
}

/// c1: a whole 2xx create whose answer names no valid interaction id (none, or one the plane cannot
/// accept) is the same unnamed run as a streamed create that ends unbound: no read can ever state it,
/// so it settles at zero WITH the unread mark, beside the degraded audit. The answer opened under a
/// success status, so its request fee stays (the fee is the request's, never the run's).
#[test]
fn a_whole_create_naming_no_valid_id_settles_its_run_at_zero_with_the_unread_mark() {
    for body in [
        br#"{"status":"completed","model":"gemini-2.5-pro"}"#.as_slice(),
        br#"{"id":"","status":"in_progress","model":"gemini-2.5-pro"}"#,
        br#"{"id":7,"status":"in_progress","model":"gemini-2.5-pro"}"#,
        b"not json",
    ] {
        let (_, answer) = native_create(false, JSON_HEAD, &[body]);
        let shown = String::from_utf8_lossy(body);
        assert_eq!(answer.status, Some(200), "{shown}");
        assert_eq!(
            answer.body, body,
            "{shown}: the provider's answer is relayed"
        );
        assert!(
            answer
                .audits
                .iter()
                .any(|a| a == "interaction.usage_unresolved"),
            "{shown}: {:?}",
            answer.audits
        );
        let mut fee = vec![("per_request".to_owned(), 1_u64, 0_u32, p::SRC_REPORTED)];
        fee.sort();
        assert_eq!(
            statement(&answer),
            (fee, vec![WORK_1.to_owned()]),
            "{shown}: the run settles at zero; only the request fee is usage"
        );
        assert_eq!(answer.unread, [p::UR_UNREADABLE], "{shown}");
        assert!(answer.work_ops.is_empty());
    }
}
