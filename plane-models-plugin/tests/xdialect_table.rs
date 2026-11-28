// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LLM PLANE'S CROSS-DIALECT TABLE, held here (DESIGN-REFINE §24.3; card XD-2). OUR OWN TEST, never
//! called conformance: no third party judges a translated pair.
//!
//! The table is `vendor_spec/xdialect/` (`cells.tsv`, `shapes.tsv`, `cases/`, `deploy.yaml`); the engine's
//! `e2e_xdialect_llm` runs it on the real binary from the plane checkout it is pinned to. This file is
//! the plane's side of it:
//!
//! - THE GUARD. Every (caller dialect with a route) x (declared dialect) pair of every operation has its
//!   row, served where the upstream dialect speaks the operation and refused where it does not; a served
//!   streaming operation has both modes; rows name only declared dialects and operations; every spelling
//!   of every case is its dialect's documented message (the pinned documents of `shapes.tsv`, each
//!   verified by its digest first); a case and its `_stream` twin bill alike; every dropped fact names a
//!   line the plane's documentation holds. Adding a dialect or an operation without deciding its pairs
//!   fails here, in the plane's own CI.
//! - THE CELLS IN THE PLANE. Every row of `cells.tsv`, driven through the safe test host exactly as
//!   core's session task drives the plane (request, `upstream` for the member core chose, the far end's
//!   pieces, `end`): the request the plane writes is the upstream dialect's documented request on its
//!   route and carries every fact of the case (nothing invented, a drop documented and audited); the
//!   answer and every stream event the caller reads are the caller dialect's documented messages, a
//!   stream assembles the far end's content and ends by the caller's rule; a refused row is answered
//!   its status and documented words in the caller's error shape, audited, never dialled, never
//!   billed; every pair of one case bills the same units. This is the plane's red-first record for
//!   the run on the binary: a cell that is red here and cannot be fixed inside this plane is listed in
//!   `xdialect/red.tsv` with the check that fails, the words of the failure and the NEEDS row that
//!   holds it; a listed cell that turns green fails too, so the list is always the truth.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use busbar_plugin_sdk::fail::refused;
use busbar_plugin_sdk::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_sdk::records::Reply;
use busbar_plugin_sdk::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::spec::{self, Cell, Expect, MessageKind, Mode, SchemaShape, Side};
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::{encode_refusal, encode_upstream_head};
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::PortError;
use serde_json::{json, Map, Value};

#[path = "vendor_spec/xdialect/native.rs"]
mod native;
#[path = "vendor_spec/readers.rs"]
mod readers;

// ---------------------------------------------------------------------------------------------------
// What the plane declares.

/// The six dialects, as `plane-models/src/dialect.rs` `DIALECTS` declares them.
const DIALECTS: &[&str] = &[
    "anthropic",
    "openai",
    "responses",
    "gemini",
    "bedrock",
    "cohere",
];

/// Each operation: the caller dialects with a route for it (`describe.rs` routes), the dialects that
/// speak it (`codec/*/handler.rs` CELLS), and whether it streams.
const SURFACE: &[(&str, &[&str], &[&str], bool)] = &[
    ("chat", DIALECTS, DIALECTS, true),
    (
        "embeddings",
        &["openai", "gemini", "bedrock", "cohere"],
        &["openai", "gemini", "bedrock", "cohere"],
        false,
    ),
    (
        "image",
        &["openai", "gemini", "bedrock"],
        &["openai", "gemini", "bedrock"],
        false,
    ),
    (
        "transcription",
        &["openai", "gemini"],
        &["openai", "gemini"],
        false,
    ),
    (
        "speech",
        &["openai", "gemini"],
        &["openai", "gemini"],
        false,
    ),
    (
        "rerank",
        &["bedrock", "cohere"],
        &["bedrock", "cohere"],
        false,
    ),
    ("moderation", &["openai"], &["openai"], false),
    ("count_tokens", &["anthropic"], &["anthropic"], false),
    ("interactions", DIALECTS, &["gemini"], true),
    ("interaction", DIALECTS, &["gemini"], true),
    ("webhook", DIALECTS, &["responses"], false),
];

/// Native rows exercise the route with each caller and, for a relay, each selected member.
/// A signed receiver terminates locally and has only its own destination.
fn native_owner(op: &str) -> Option<&'static str> {
    match op {
        "interaction" | "interactions" => Some("gemini"),
        "webhook" => Some("responses"),
        _ => None,
    }
}

fn applicable(op: &str, caller: &str, upstream: &str) -> bool {
    native_owner(op).is_none_or(|owner| upstream == owner || (caller == owner && op != "webhook"))
}

/// The messages no pinned document defines as JSON (`shapes.tsv`'s header says why), each with the
/// NEEDS row that holds it: the guard and the cells pass over these, by name, and nothing else.
const UNPINNED: &[(&str, &str, MessageKind, &str)] = &[
    (
        "bedrock",
        "embeddings",
        MessageKind::Request,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "bedrock",
        "embeddings",
        MessageKind::Answer,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "bedrock",
        "image",
        MessageKind::Request,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "bedrock",
        "image",
        MessageKind::Answer,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "bedrock",
        "rerank",
        MessageKind::Request,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "bedrock",
        "rerank",
        MessageKind::Answer,
        "XD-2-BEDROCK-INVOKE",
    ),
    (
        "openai",
        "transcription",
        MessageKind::Request,
        "XD-2-MULTIPART",
    ),
    ("openai", "speech", MessageKind::Answer, "XD-2-AUDIO-BYTES"),
];

fn unpinned(dialect: &str, op: &str, kind: MessageKind) -> bool {
    UNPINNED
        .iter()
        .any(|(d, o, k, _)| *d == dialect && *o == op && *k == kind)
}

const STREAMING_GUIDE_DOC: (&str, &str) = (
    "docs/protocols.md",
    "the two events its streaming guide documents outside it (`ping`, exactly",
);

/// The audit action a dropped control or member writes (`plane.rs` DROPPED_CONTROL).
const DROPPED: &str = "egress.control_unrepresentable";
/// The fee class every billed opened unit states (`describe.rs` FEE_CLASS). A case whose unit carries
/// the fee states it (`per_request: 1`), judged by the engine against core's `usage.fee_count`, which
/// charges or refunds it; the plane's run reads it out of both its rows and the case's.
const FEE_CLASS: &str = "per_request";

// ---------------------------------------------------------------------------------------------------
// The table.

fn table_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vendor_spec/xdialect")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// One case: the SDK's reading of it (facts, set, dropped, units) and its spellings as written.
struct Case {
    read: spec::Case,
    raw: Value,
}

struct Table {
    cells: Vec<Cell>,
    cases: BTreeMap<String, Case>,
    shapes: Shapes,
    native_settings: Vec<u8>,
}

fn table() -> Table {
    let dir = table_dir();
    let cells = spec::cells(&read(&dir.join("cells.tsv"))).unwrap_or_else(|e| panic!("{e}"));
    let rows = spec::shape_rows(&read(&dir.join("shapes.tsv"))).unwrap_or_else(|e| panic!("{e}"));
    let shapes = Shapes::load(&dir.join(".."), &rows);
    let mut cases = BTreeMap::new();
    for entry in std::fs::read_dir(dir.join("cases")).expect("xdialect/cases") {
        let path = entry.expect("a case file").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("a case file name")
            .to_owned();
        let bytes = std::fs::read(&path).expect("a case file");
        let read = spec::case(&name, &bytes).unwrap_or_else(|e| panic!("{e}"));
        let raw: Value = serde_json::from_slice(&bytes).expect("a case is JSON");
        cases.insert(read.id.clone(), Case { read, raw });
    }
    Table {
        cells,
        cases,
        shapes,
        native_settings: native::settings(),
    }
}

// ---------------------------------------------------------------------------------------------------
// The shapes: `shapes.tsv`, each document verified by its digest, each row compiled once.

struct Shapes {
    by: BTreeMap<(String, String, MessageKind), Vec<SchemaShape>>,
}

/// An OpenAPI document read as OpenAPI means it, before its schemas are compiled as JSON Schema.
/// `nullable: true` adds a null type. A discriminated union can contain overlapping branches;
/// its explicit mapping selects which branch validates a tagged object.
fn openapi_reading(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(openapi_reading),
        Value::Object(members) => {
            members.values_mut().for_each(openapi_reading);
            if let Some(discriminator) = members.get("discriminator").cloned() {
                if let Some(branches) = members.get_mut("anyOf") {
                    apply_discriminator(branches, &discriminator);
                }
                if let Some(mut branches) = members.remove("oneOf") {
                    apply_discriminator(&mut branches, &discriminator);
                    if members.contains_key("anyOf") {
                        members
                            .entry("allOf")
                            .or_insert_with(|| json!([]))
                            .as_array_mut()
                            .expect("allOf is an array of schemas")
                            .push(json!({"anyOf": branches}));
                    } else {
                        members.insert("anyOf".into(), branches);
                    }
                }
            }
            if members.get("nullable").and_then(Value::as_bool) == Some(true) {
                members.remove("nullable");
                match members.get_mut("type") {
                    Some(Value::String(kind)) => {
                        let kind = kind.clone();
                        members.insert("type".into(), json!([kind, "null"]));
                    }
                    Some(Value::Array(kinds)) => {
                        if !kinds.iter().any(|k| k == "null") {
                            kinds.push(json!("null"));
                        }
                    }
                    _ => {
                        let rest = std::mem::take(members);
                        members.insert(
                            "anyOf".into(),
                            json!([{"type": "null"}, Value::Object(rest)]),
                        );
                    }
                }
                if let Some(Value::Array(choices)) = members.get_mut("enum") {
                    if !choices.iter().any(Value::is_null) {
                        choices.push(Value::Null);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Attach the discriminator rule to each union branch without changing the referenced schema.
fn apply_discriminator(branches: &mut Value, discriminator: &Value) {
    let Some(property) = discriminator["propertyName"].as_str() else {
        return;
    };
    let Some(mapping) = discriminator["mapping"].as_object() else {
        // The implicit unions already describe their tags or allowed primitive shapes.
        return;
    };
    let Some(branches) = branches.as_array_mut() else {
        return;
    };
    let mapping: Vec<_> = mapping
        .iter()
        .filter_map(|(tag, target)| Some((tag.as_str(), target.as_str()?)))
        .collect();
    if mapping.is_empty() {
        return;
    }

    let known_tags: Vec<_> = mapping.iter().map(|(tag, _)| *tag).collect();
    let guard = |tags: &[&str]| {
        json!({
            "required": [property],
            "properties": {(property): {"enum": tags}}
        })
    };
    let mut mapped_object = guard(&known_tags);
    mapped_object["type"] = json!("object");
    for branch in branches {
        let tags: Vec<_> = branch
            .get("$ref")
            .and_then(Value::as_str)
            .into_iter()
            .flat_map(|reference| {
                mapping.iter().filter_map(move |&(tag, target)| {
                    mapping_names_branch(reference, target).then_some(tag)
                })
            })
            .collect();
        let constraint = if tags.is_empty() {
            // An unmapped branch still validates its implicit tags or non-object instances.
            // A known tag cannot fall through to it when the mapped branch refuses the body.
            json!({"not": mapped_object})
        } else {
            // Object keywords leave a branch's scalar instances to its original schema.
            guard(&tags)
        };
        *branch = json!({"allOf": [std::mem::take(branch), constraint]});
    }
}

fn mapping_names_branch(reference: &str, target: &str) -> bool {
    reference == target
        || reference
            .strip_prefix("#/components/schemas/")
            .is_some_and(|name| !name.contains('/') && name == escape(target))
}

/// Reconcile contradictions in the pinned schemas before compiling them.
fn amend(document: &str, said: &mut Value) {
    if document == "openai-openapi-91cc0564.yaml" {
        amend_openai_embeddings(said);
        return;
    }
    if document == "gemini-interactions-openapi.json" {
        readers::const_as_enum(said);
        return;
    }
    if document != "cohere-openapi.yaml" {
        return;
    }
    // The embed examples and ApiMeta place api_version under meta. vendor_spec.rs
    // makes the same correction to the undeclared top-level requirement.
    let embed = &mut said["components"]["schemas"]["EmbedByTypeResponse"];
    assert!(
        embed["properties"].get("api_version").is_none(),
        "{document}: EmbedByTypeResponse declares no api_version member"
    );
    if let Some(required) = embed["required"].as_array_mut() {
        required.retain(|name| name != "api_version");
    }

    // The v2 stream discriminator and shared event enum list both citation events.
    // Its oneOf omits just those references, even though their components define the wire shapes.
    for (tag, component) in [
        ("citation-start", "CitationStartEvent"),
        ("citation-end", "CitationEndEvent"),
    ] {
        let reference = format!("#/components/schemas/{component}");
        assert!(said["components"]["schemas"][component].is_object());
        let stream = &mut said["components"]["schemas"]["StreamedChatResponseV2"];
        assert_eq!(
            stream["discriminator"]["mapping"][tag].as_str(),
            Some(reference.as_str())
        );
        let branches = stream["oneOf"]
            .as_array_mut()
            .expect("Cohere v2 event union");
        assert!(branches
            .iter()
            .all(|branch| branch["$ref"] != reference.as_str()));
        branches.push(json!({"$ref": reference}));
    }
}

fn amend_openai_embeddings(document: &mut Value) {
    let schemas = &mut document["components"]["schemas"];
    // CreateEmbeddingRequest explicitly advertises a base64 response format, while
    // CreateEmbeddingResponse uses the float-only Embedding component for every data item.
    let format = &schemas["CreateEmbeddingRequest"]["properties"]["encoding_format"];
    assert_eq!(format["enum"], json!(["float", "base64"]));
    assert_eq!(format["default"], "float");
    assert_eq!(
        schemas["CreateEmbeddingResponse"]["properties"]["data"]["items"]["$ref"],
        "#/components/schemas/Embedding"
    );

    let vector = &mut schemas["Embedding"]["properties"]["embedding"];
    assert_eq!(vector["type"], "array");
    assert_eq!(vector["items"]["type"], "number");
    // Require standard base64, including canonical padding bits. contentEncoding alone
    // is an annotation and would let arbitrary strings pass qualification.
    let base64 = json!({
        "type": "string",
        "minLength": 4,
        "pattern": "^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/][AQgw]==|[A-Za-z0-9+/]{2}[AEIMQUYcgkosw048]=)?$",
        "not": {"pattern": "[^A-Za-z0-9+/=]"}
    });
    *vector = json!({"oneOf": [std::mem::take(vector), base64]});
}

/// A document as its reader says it in JSON Schema.
fn read_as(reader: &str, document: Value) -> Value {
    match reader {
        "schema" => {
            let mut read = document;
            openapi_reading(&mut read);
            read
        }
        "discovery" => readers::discovery_schemas(&document),
        "smithy" => readers::botocore_schemas(&document),
        other => panic!("no reader `{other}`"),
    }
}

/// Where a row's pointer enters its reader's document, and the one-member envelope a `discovery`
/// pointer may name (AIP-193 wraps an error's `Status` in `error`).
fn entered(reader: &str, pointer: &str, said: &Value) -> (Option<Value>, String) {
    match reader {
        "schema" => (None, pointer.to_owned()),
        "smithy" => {
            let name = pointer
                .strip_prefix("#/shapes/")
                .unwrap_or_else(|| panic!("a smithy pointer is #/shapes/<Name>: {pointer}"));
            (None, format!("#/$defs/{name}"))
        }
        _ => {
            let (wrap, at) = match pointer.split_once('=') {
                Some((member, at)) => (Some(member.trim().to_owned()), at.trim()),
                None => (None, pointer),
            };
            let name = at
                .strip_prefix("#/schemas/")
                .unwrap_or_else(|| panic!("a discovery pointer is #/schemas/<Name>: {pointer}"));
            let Some(member) = wrap else {
                return (None, format!("#/$defs/{name}"));
            };
            // AIP-193's HTTP/1.1+JSON error: the message wrapped in one member, its `status` the
            // google.rpc.Code name beside the message's own members.
            let mut defs = said.clone();
            defs["$defs"][name]["properties"]["status"] = json!({"type": "string"});
            let mut properties = Map::new();
            properties.insert(member.clone(), json!({ "$ref": format!("#/$defs/{name}") }));
            defs["$defs"]["__envelope"] = json!({
                "type": "object",
                "properties": Value::Object(properties),
                "required": [member],
                "additionalProperties": false,
            });
            (Some(defs), "#/$defs/__envelope".to_owned())
        }
    }
}

impl Shapes {
    fn load(vendor_spec: &Path, rows: &[spec::ShapeRow]) -> Shapes {
        let mut documents: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut read: BTreeMap<(String, String), (Value, Vec<u8>)> = BTreeMap::new();
        let mut by: BTreeMap<(String, String, MessageKind), Vec<SchemaShape>> = BTreeMap::new();
        for row in rows {
            let bytes = documents.entry(row.document.clone()).or_insert_with(|| {
                spec::pinned(&vendor_spec.join(&row.document), &row.sha256)
                    .unwrap_or_else(|e| panic!("shapes.tsv:{}: {e}", row.line))
            });
            let key = (row.document.clone(), row.reader.clone());
            let (said, said_bytes) = read.entry(key).or_insert_with(|| {
                let tree = spec::tree(&row.document, bytes)
                    .unwrap_or_else(|e| panic!("shapes.tsv:{}: {e}", row.line));
                let mut document: Value =
                    serde_json::from_str(&tree.to_string()).expect("a document is JSON");
                amend(&row.document, &mut document);
                let said = read_as(&row.reader, document);
                let said_bytes = serde_json::to_vec(&said).expect("JSON");
                (said, said_bytes)
            });
            let (wrapped, at) = entered(&row.reader, &row.pointer, said);
            let label = format!("{} [{}]", row.document, row.reader);
            let shape = match wrapped {
                None => spec::schema(&label, said_bytes, &at),
                Some(doc) => spec::schema(&label, &serde_json::to_vec(&doc).expect("JSON"), &at),
            }
            .unwrap_or_else(|e| panic!("shapes.tsv:{}: {e}", row.line));
            by.entry((row.protocol.clone(), row.op.clone(), row.kind))
                .or_default()
                .push(shape);
        }
        Shapes { by }
    }

    fn has(&self, dialect: &str, op: &str, kind: MessageKind) -> bool {
        self.by
            .contains_key(&(dialect.to_owned(), op.to_owned(), kind))
    }

    /// `Ok` when `instance` is one of the shapes of this message; else why not.
    fn check(
        &self,
        dialect: &str,
        op: &str,
        kind: MessageKind,
        instance: &Value,
    ) -> Result<(), String> {
        let Some(shapes) = self.by.get(&(dialect.to_owned(), op.to_owned(), kind)) else {
            return Err(format!(
                "shapes.tsv defines no {} shape for {dialect} {op}",
                kind.word()
            ));
        };
        let tree = spec::tree(
            "instance.json",
            &serde_json::to_vec(instance).expect("JSON"),
        )
        .map_err(|e| e.to_string())?;
        let mut why = Vec::new();
        for shape in shapes {
            match shape.check(&tree) {
                Ok(()) => return Ok(()),
                Err(reason) => why.push(format!("{}: {reason}", shape.label())),
            }
        }
        Err(why.join(" | "))
    }

    /// Anthropic names each SSE event after its JSON discriminator. Its streaming guide adds
    /// `ping` and `error` to the pinned `MessageStreamEvent` union (see `STREAMING_GUIDE_DOC`).
    fn check_stream_event(
        &self,
        dialect: &str,
        op: &str,
        name: Option<&str>,
        data: &Value,
    ) -> Result<(), String> {
        if dialect != "anthropic" {
            return self.check(dialect, op, MessageKind::Event, data);
        }
        let event_type = data["type"]
            .as_str()
            .ok_or_else(|| "Anthropic SSE data has no string type".to_owned())?;
        if name != Some(event_type) {
            return Err(format!(
                "Anthropic SSE event name {name:?} does not match JSON type {event_type:?}"
            ));
        }
        match event_type {
            "ping" if data == &json!({"type": "ping"}) => Ok(()),
            "ping" => Err(r#"Anthropic ping data must be {"type":"ping"}"#.into()),
            "error" => self.check(dialect, op, MessageKind::Error, data),
            _ => self.check(dialect, op, MessageKind::Event, data),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Spellings.

/// The spelling with the cell's dialects written in for `{upstream}` and `{caller}`.
fn expand(value: &Value, caller: &str, upstream: &str) -> Value {
    match value {
        Value::String(text) => Value::String(
            text.replace("{upstream}", upstream)
                .replace("{caller}", caller),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| expand(item, caller, upstream))
                .collect(),
        ),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .map(|(k, v)| (k.clone(), expand(v, caller, upstream)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn check_scripted_event(
    shapes: &Shapes,
    dialect: &str,
    op: &str,
    fixture: &Value,
) -> Result<(), String> {
    if unpinned(dialect, op, MessageKind::Event) {
        return Ok(());
    }
    if dialect == "anthropic" {
        let event = Event::scripted(fixture);
        let data = serde_json::from_slice(&event.data)
            .map_err(|why| format!("Anthropic SSE data is not JSON: {why}"))?;
        return shapes.check_stream_event(dialect, op, event.name.as_deref(), &data);
    }
    let data = &fixture["data"];
    if data.is_null() {
        return Ok(());
    }
    shapes.check_stream_event(dialect, op, None, data)
}

/// The data events of a scripted stream (`events[].data`).
fn data_events(answer: &Value) -> Vec<Value> {
    answer["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|e| !e["data"].is_null())
                .map(|e| e["data"].clone())
                .collect()
        })
        .unwrap_or_default()
}

fn modes(cell_mode: Mode) -> &'static str {
    cell_mode.word()
}

// ---------------------------------------------------------------------------------------------------
// The guard.

#[test]
fn every_pair_of_every_operation_has_its_row() {
    let problems = coverage(&table().cells);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn native_surfaces_decide_every_caller() {
    let table = table();
    for (op, native) in [
        ("interactions", "gemini"),
        ("interaction", "gemini"),
        ("webhook", "responses"),
    ] {
        for &caller in DIALECTS {
            let cell = table
                .cells
                .iter()
                .find(|cell| {
                    cell.op == op
                        && cell.caller == caller
                        && cell.upstream == native
                        && cell.mode == Mode::Whole
                })
                .unwrap_or_else(|| panic!("missing {caller}->{native} {op}"));
            assert_eq!(
                matches!(cell.expect, Expect::Served),
                caller == native,
                "{}",
                cell.label()
            );
        }
    }
    let mut native_routes = BTreeSet::new();
    for cell in &table.cells {
        if native_owner(&cell.op).is_some() && matches!(cell.expect, Expect::Served) {
            let side = &table.cases[&cell.case].raw["caller"][&cell.caller][cell.mode.word()];
            let path = side["path"].as_str().unwrap().split('?').next().unwrap();
            let route = side["route"].as_str().unwrap_or(path);
            native_routes.insert((side["method"].as_str().unwrap_or("POST"), route, cell.mode));
        }
    }
    assert_eq!(
        native_routes,
        BTreeSet::from([
            ("POST", "/v1beta/interactions", Mode::Whole),
            ("POST", "/v1beta/interactions", Mode::Stream),
            ("GET", "/v1beta/interactions/{id}", Mode::Whole),
            ("GET", "/v1beta/interactions/{id}", Mode::Stream),
            ("DELETE", "/v1beta/interactions/{id}", Mode::Whole),
            ("POST", "/v1beta/interactions/{id}/cancel", Mode::Whole),
            ("POST", "/v1/llm/webhooks/openai", Mode::Whole),
        ])
    );
}

/// What the rows miss or misstate against the plane's declared surface.
fn coverage(cells: &[Cell]) -> Vec<String> {
    let mut problems = Vec::new();
    for cell in cells {
        let declared = |d: &str| DIALECTS.contains(&d);
        if !declared(&cell.caller) || !declared(&cell.upstream) {
            problems.push(format!(
                "cells.tsv:{}: {} names a dialect the plane does not declare",
                cell.line,
                cell.label()
            ));
        }
        match SURFACE.iter().find(|(op, ..)| *op == cell.op) {
            None => problems.push(format!(
                "cells.tsv:{}: `{}` is no operation of the plane",
                cell.line, cell.op
            )),
            Some((_, callers, _, streams)) => {
                if !callers.contains(&cell.caller.as_str())
                    || !applicable(&cell.op, &cell.caller, &cell.upstream)
                {
                    problems.push(format!(
                        "cells.tsv:{}: {} has no {} route",
                        cell.line, cell.caller, cell.op
                    ));
                }
                if cell.mode == Mode::Stream && !streams {
                    problems.push(format!(
                        "cells.tsv:{}: {} does not stream",
                        cell.line, cell.op
                    ));
                }
            }
        }
    }
    for (op, callers, speakers, streams) in SURFACE {
        for caller in *callers {
            for upstream in DIALECTS {
                if !applicable(op, caller, upstream) {
                    continue;
                }
                let rows: Vec<&Cell> = cells
                    .iter()
                    .filter(|c| c.op == *op && c.caller == *caller && c.upstream == *upstream)
                    .collect();
                let served = speakers.contains(upstream)
                    && native_owner(op).is_none_or(|owner| owner == *caller);
                if rows.is_empty() {
                    problems.push(format!("{caller}->{upstream} {op}: no row"));
                    continue;
                }
                for row in &rows {
                    if matches!(row.expect, Expect::Served) != served {
                        problems.push(format!(
                            "cells.tsv:{}: {} is {} but {upstream} {} {op}",
                            row.line,
                            row.label(),
                            if served { "refused" } else { "served" },
                            if served { "speaks" } else { "does not speak" }
                        ));
                    }
                }
                if served && *streams {
                    for mode in [Mode::Whole, Mode::Stream] {
                        if !rows.iter().any(|r| r.mode == mode) {
                            problems
                                .push(format!("{caller}->{upstream} {op}: no {} row", mode.word()));
                        }
                    }
                }
            }
        }
    }
    problems
}

#[test]
fn every_spelling_is_its_dialects_documented_message() {
    let table = table();
    let mut problems = Vec::new();
    let mut record = |what: String, result: Result<(), String>| {
        if let Err(why) = result {
            problems.push(format!("{what}: {why}"));
        }
    };
    for (id, case) in &table.cases {
        let op = case.read.op.as_str();
        for (dialect, spelling) in case.raw["caller"].as_object().expect("callers") {
            for mode in ["whole", "stream"] {
                let side = &spelling[mode];
                if side.is_null() {
                    continue;
                }
                let body = expand(&side["body"], dialect, dialect);
                if !body.is_null() && !unpinned(dialect, op, MessageKind::Request) {
                    record(
                        format!("{id}: the {dialect} caller's {mode} request"),
                        table.shapes.check(dialect, op, MessageKind::Request, &body),
                    );
                }
            }
        }
        for (dialect, spelling) in case.raw["upstream"].as_object().expect("upstreams") {
            for mode in ["whole", "stream"] {
                let answer = &spelling[mode]["answer"];
                if answer.is_null() {
                    continue;
                }
                let kind = if answer["status"].as_u64().unwrap_or(200) >= 400 {
                    MessageKind::Error
                } else {
                    MessageKind::Answer
                };
                if !answer["body"].is_null() && !unpinned(dialect, op, kind) {
                    record(
                        format!("{id}: the {dialect} far end's {mode} answer"),
                        table.shapes.check(dialect, op, kind, &answer["body"]),
                    );
                }
                for (at, event) in answer["events"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    record(
                        format!("{id}: the {dialect} far end's stream event {at}"),
                        check_scripted_event(&table.shapes, dialect, op, event),
                    );
                }
            }
        }
    }
    for cell in &table.cells {
        let Some(case) = table.cases.get(&cell.case) else {
            problems.push(format!("cells.tsv:{}: no case `{}`", cell.line, cell.case));
            continue;
        };
        if case.read.op != cell.op {
            problems.push(format!(
                "cells.tsv:{}: case `{}` is a {} case",
                cell.line, cell.case, case.read.op
            ));
        }
        let mode = modes(cell.mode);
        if case.raw["caller"][&cell.caller][mode].is_null() {
            problems.push(format!(
                "cells.tsv:{}: case `{}` spells no {mode} {} caller",
                cell.line, cell.case, cell.caller
            ));
        }
        match &cell.expect {
            Expect::Served => {
                if case.raw["upstream"][&cell.upstream][mode].is_null() {
                    problems.push(format!(
                        "cells.tsv:{}: case `{}` spells no {mode} {} far end",
                        cell.line, cell.case, cell.upstream
                    ));
                }
            }
            Expect::Refused(refusal) => {
                let error = &case.raw["caller"][&cell.caller]["error"];
                if error["words"].as_str().is_none() {
                    problems.push(format!(
                        "cells.tsv:{}: case `{}` states where {}'s error words sit",
                        cell.line, cell.case, cell.caller
                    ));
                }
                if refusal.kind != "-" && error["kind"].as_str().is_none() {
                    problems.push(format!(
                        "cells.tsv:{}: case `{}` states where {}'s error kind sits",
                        cell.line, cell.case, cell.caller
                    ));
                }
                if !table.shapes.has(&cell.caller, &cell.op, MessageKind::Error) {
                    problems.push(format!(
                        "cells.tsv:{}: shapes.tsv defines no {} {} error",
                        cell.line, cell.caller, cell.op
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn openai_embedding_shapes_allow_float_vectors_and_base64() {
    let table = table();
    let shapes = &table.shapes;
    let case = &table.cases["embeddings_base64"];
    let request = &case.raw["caller"]["openai"]["whole"]["body"];
    for format in [None, Some("float"), Some("base64")] {
        let mut request = request.clone();
        match format {
            Some(format) => request["encoding_format"] = json!(format),
            None => {
                request.as_object_mut().unwrap().remove("encoding_format");
            }
        }
        assert!(shapes
            .check("openai", "embeddings", MessageKind::Request, &request)
            .is_ok());
    }

    let answer = &case.raw["upstream"]["openai"]["whole"]["answer"]["body"];
    // The matrix's base64_vector_bytes fact compares the complete string in each direction.
    // Keep its decoded fixture tied to the two coordinates in the float control.
    let vector = answer["data"][0]["embedding"].as_str().unwrap();
    assert_eq!(
        base64_decode(vector),
        [0.5_f32.to_le_bytes(), 0.25_f32.to_le_bytes()].concat()
    );
    for (vector, accepted) in [
        (json!([0.5, 0.25]), true),
        (answer["data"][0]["embedding"].clone(), true),
        (json!("AAAAPw=="), true),
        (json!("AAAAPwAAgD4AAIA/"), true),
        (json!(""), false),
        (json!("AAAAPwAAgD4"), false),
        (json!("AAAAPwAAgD5="), false),
        (json!("AAAAPwAAgD4=\n"), false),
        (json!("not base64"), false),
        (json!([0.5, "0.25"]), false),
        (json!({"values": [0.5, 0.25]}), false),
        (json!(42), false),
        (Value::Null, false),
    ] {
        let mut actual = answer.clone();
        actual["data"][0]["embedding"] = vector;
        let check = shapes.check("openai", "embeddings", MessageKind::Answer, &actual);
        assert_eq!(check.is_ok(), accepted, "{actual}: {check:?}");
    }
}

#[test]
fn a_case_and_its_stream_twin_bill_alike() {
    let table = table();
    for (id, case) in &table.cases {
        if let Some(whole) = id.strip_suffix("_stream").and_then(|w| table.cases.get(w)) {
            assert_eq!(
                case.read.units, whole.read.units,
                "{id} bills what {} bills: one request, whole or streamed",
                whole.read.id
            );
        }
    }
}

#[test]
fn every_dropped_fact_names_a_line_of_the_plane_documentation() {
    let table = table();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (guide_doc, guide_says) = STREAMING_GUIDE_DOC;
    spec::named_line(guide_doc, &read(&root.join(guide_doc)), guide_says)
        .unwrap_or_else(|e| panic!("the streaming-guide events the cells admit: {e}"));
    for case in table.cases.values() {
        for dropped in &case.read.dropped {
            let doc = read(&root.join(&dropped.doc));
            spec::named_line(&dropped.doc, &doc, &dropped.says)
                .unwrap_or_else(|e| panic!("{}: {e}", case.read.id));
            assert_eq!(
                dropped.audit, DROPPED,
                "{}: a dropped fact is the audit row the plane writes for it",
                case.read.id
            );
        }
    }
}

#[test]
fn anthropic_stream_events_use_documented_names_and_shapes() {
    let table = table();
    let block_stop = json!({"type": "content_block_stop", "index": 0});
    let ping = json!({"type": "ping"});
    let error = json!({
        "type": "error",
        "error": {"type": "overloaded_error", "message": "Overloaded"},
        "request_id": null
    });
    let mut incomplete_error = error.clone();
    incomplete_error
        .as_object_mut()
        .expect("error envelope")
        .remove("request_id");
    let fixtures = [
        (Some("content_block_stop"), &block_stop, true),
        (None, &block_stop, false),
        (Some("content_block_delta"), &block_stop, false),
        (Some("content_block_stop "), &block_stop, false),
        (Some("ping"), &ping, true),
        (None, &ping, false),
        (Some("ping"), &json!({"type": "ping", "extra": true}), false),
        (Some("error"), &error, true),
        (Some("ping"), &error, false),
        (Some("error"), &incomplete_error, false),
        (
            Some("future_event"),
            &json!({"type": "future_event"}),
            false,
        ),
    ];
    for (name, data, accepted) in fixtures {
        let fixture = json!({"name": name, "data": data});
        let result = check_scripted_event(&table.shapes, "anthropic", "chat", &fixture);
        assert_eq!(result.is_ok(), accepted, "scripted {fixture}: {result:?}");

        let bytes = encode("sse", &[Event::scripted(&fixture)]).concat();
        let (events, cut) = decode("anthropic", "sse", &bytes);
        assert!(cut.is_none(), "{cut:?}");
        assert_eq!(events.len(), 1);
        let event = &events[0];
        let body = serde_json::from_slice(&event.data).expect("test event data is JSON");
        let result =
            table
                .shapes
                .check_stream_event("anthropic", "chat", event.name.as_deref(), &body);
        assert_eq!(result.is_ok(), accepted, "decoded {fixture}: {result:?}");
    }
}

#[test]
fn cohere_stream_events_validate_only_the_branch_named_by_type() {
    let table = table();
    let script = &table.cases["chat_text_stream"].raw["upstream"]["cohere"]["stream"]["answer"];
    let delta = script["events"]
        .as_array()
        .expect("scripted Cohere events")
        .iter()
        .find(|event| event["data"]["type"] == "content-delta")
        .expect("a documented content delta");
    let mut wrong_index = delta.clone();
    wrong_index["data"]["index"] = json!("0");
    let mut overlapping_start = wrong_index.clone();
    overlapping_start["data"]["type"] = json!("message-start");
    let mut unknown = delta.clone();
    unknown["data"]["type"] = json!("future-event");
    let citation_start = json!({"data": {"type": "citation-start", "index": 0, "delta": {
        "message": {"citations": {"start": 0, "end": 5, "text": "Hello",
            "sources": [{"type": "document", "id": "source-1", "document": {"title": "Source"}}],
            "type": "TEXT_CONTENT"}}
    }}});
    let citation_end = json!({"data": {"type": "citation-end", "index": 0}});
    let mut wrong_start = citation_start.clone();
    wrong_start["data"]["index"] = json!("0");
    let mut wrong_end = citation_end.clone();
    wrong_end["data"]["index"] = json!("0");
    let mut wrong_citation = citation_start.clone();
    wrong_citation["data"]["delta"]["message"]["citations"] = json!([]);

    for (fixture, accepted) in [
        (delta, true),
        (&wrong_index, false),
        (&overlapping_start, true),
        (&unknown, false),
        (&citation_start, true),
        (&citation_end, true),
        (&wrong_start, false),
        (&wrong_end, false),
        (&wrong_citation, false),
    ] {
        let result = check_scripted_event(&table.shapes, "cohere", "chat", fixture);
        assert_eq!(result.is_ok(), accepted, "scripted {fixture}: {result:?}");

        let bytes = encode("sse", &[Event::scripted(fixture)]).concat();
        let (events, cut) = decode("cohere", "sse", &bytes);
        assert!(cut.is_none(), "{cut:?}");
        assert_eq!(events.len(), 1);
        let event = &events[0];
        let data = serde_json::from_slice(&event.data).expect("event JSON");
        let result =
            table
                .shapes
                .check_stream_event("cohere", "chat", event.name.as_deref(), &data);
        assert_eq!(result.is_ok(), accepted, "decoded {fixture}: {result:?}");
    }
}

#[test]
fn explicit_discriminator_aliases_are_local_to_the_union() {
    let document = json!({
        "openapi": "3.0.3",
        "components": {"schemas": {
            "Count": {
                "type": "object",
                "properties": {"count": {"type": "integer"}},
                "required": ["count"]
            },
            "Scalar": {"type": "string"},
            "Legacy": {"type": "object"},
            "Implicit": {
                "oneOf": [
                    {"type": "object", "properties": {"kind": {"enum": ["legacy-wire"]}},
                     "required": ["kind"]},
                    {"$ref": "#/components/schemas/Scalar"}
                ],
                "discriminator": {"propertyName": "kind"}
            },
            "Explicit": {
                "oneOf": [
                    {"$ref": "#/components/schemas/Count"},
                    {"$ref": "#/components/schemas/Scalar"},
                    {"$ref": "#/components/schemas/Legacy"}
                ],
                "discriminator": {"propertyName": "kind", "mapping": {
                    "counted": "#/components/schemas/Count",
                    "counted-alias": "Count",
                    "scalar": "#/components/schemas/Scalar"
                }}
            }
        }}
    });
    let normalized = serde_json::to_vec(&read_as("schema", document)).expect("schema JSON");
    let check = |schema: &str, cases: &[(Value, bool)]| {
        let pointer = format!("#/components/schemas/{schema}");
        let shape =
            spec::schema("local OpenAPI example", &normalized, &pointer).expect("OpenAPI compiles");
        for (value, accepted) in cases {
            let tree = spec::tree(
                "instance.json",
                &serde_json::to_vec(value).expect("instance"),
            )
            .expect("instance JSON");
            let result = shape.check(&tree);
            assert_eq!(result.is_ok(), *accepted, "{schema} {value}: {result:?}");
        }
    };
    check(
        "Explicit",
        &[
            (json!({"kind": "counted", "count": 1}), true),
            (json!({"kind": "counted-alias", "count": 1}), true),
            (json!({"kind": "counted-alias", "count": "one"}), false),
            (json!({"kind": "counted", "count": "one"}), false),
            (json!({"kind": "scalar"}), false),
            (json!("primitive"), true),
            (json!({"kind": "legacy-wire"}), true),
        ],
    );
    check(
        "Implicit",
        &[
            (json!("primitive"), true),
            (json!({"kind": "legacy-wire"}), true),
            (json!({"kind": "new-wire"}), false),
        ],
    );
    check("Count", &[(json!({"kind": "elsewhere", "count": 1}), true)]);
}

/// The guard bites: a table missing a pair, a spelling its document refuses, a document that is not
/// the pinned one.
#[test]
fn the_guard_refuses_what_the_table_must_not_hold() {
    let table = table();
    let pair_taken_out: Vec<Cell> = table
        .cells
        .iter()
        .filter(|c| !(c.caller == "gemini" && c.upstream == "cohere" && c.op == "chat"))
        .cloned()
        .collect();
    assert!(
        coverage(&pair_taken_out)
            .iter()
            .any(|p| p == "gemini->cohere chat: no row"),
        "a pair with no row is refused"
    );
    let stream_taken_out: Vec<Cell> = table
        .cells
        .iter()
        .filter(|c| !(c.caller == "bedrock" && c.upstream == "openai" && c.mode == Mode::Stream))
        .cloned()
        .collect();
    assert!(
        coverage(&stream_taken_out)
            .iter()
            .any(|p| p == "bedrock->openai chat: no stream row"),
        "a served streaming pair with no stream row is refused"
    );
    let mut served_wrongly = table.cells.clone();
    let refused_row = served_wrongly
        .iter_mut()
        .find(|c| matches!(c.expect, Expect::Refused(_)))
        .expect("a refused row");
    refused_row.expect = Expect::Served;
    assert!(
        !coverage(&served_wrongly).is_empty(),
        "a pair served where the upstream does not speak the operation is refused"
    );
    assert!(table
        .shapes
        .check(
            "gemini",
            "chat",
            MessageKind::Request,
            &json!({"contents": [{"parts": [{"txt": "hi"}]}]})
        )
        .is_err());
    assert!(table
        .shapes
        .check(
            "bedrock",
            "chat",
            MessageKind::Answer,
            &json!({"output": {"message": {"role": "assistant", "content": []}}, "extra": 1})
        )
        .is_err());
    assert!(table
        .shapes
        .check(
            "openai",
            "chat",
            MessageKind::Request,
            &json!({"model": "m", "messages": "hi"})
        )
        .is_err());
    assert!(table
        .shapes
        .check(
            "gemini",
            "chat",
            MessageKind::Error,
            &json!({"error": {"code": 404, "message": "no", "status": "NOT_FOUND"}})
        )
        .is_ok());
    let dir = table_dir().join("..");
    let row = spec::shape_rows(&format!(
        "protocol\top\tkind\tdocument\tsha256\treader\tpointer\nopenai\tchat\trequest\tgoogle-rpc-code.proto.txt\t{}\tschema\t#/x\n",
        "0".repeat(64)
    ))
    .expect("one row");
    assert!(
        spec::pinned(&dir.join(&row[0].document), &row[0].sha256).is_err(),
        "a document that is not the pinned one is refused before any shape is read"
    );
}

// ---------------------------------------------------------------------------------------------------
// The host this file plays (core's session task, as `vendor_spec.rs` plays it).

/// `describe::id`: the route a caller's path arrives on.
fn route_of(caller: &str, path: &str) -> u32 {
    let path = path.split('?').next().unwrap_or_default();
    match path {
        "/v1beta/interactions" => return 12,
        "/v1/llm/webhooks/openai" => return 11,
        _ if path.starts_with("/v1beta/interactions/") => return 13,
        _ => {}
    }
    match caller {
        "anthropic" if path.ends_with("/count_tokens") => 27,
        "anthropic" => 1,
        "openai" => match path {
            "/v1/chat/completions" => 2,
            "/v1/embeddings" => 17,
            "/v1/moderations" => 18,
            "/v1/images/generations" => 19,
            "/v1/audio/transcriptions" => 20,
            "/v1/audio/speech" => 22,
            other => panic!("no openai route for {other}"),
        },
        "responses" => 3,
        "gemini" => 5,
        "bedrock" if path.ends_with("/converse") => 28,
        "bedrock" if path.ends_with("/converse-stream") => 29,
        "bedrock" => 7,
        "cohere" => match path {
            "/v2/chat" => 4,
            "/v2/embed" => 23,
            "/v2/rerank" => 24,
            other => panic!("no cohere route for {other}"),
        },
        other => panic!("no dialect {other}"),
    }
}

/// What the plane told core over one exchange.
#[derive(Default, Debug)]
struct Told {
    native: native::Intents,
    projected: bool,
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    forward: bool,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    declined: Vec<String>,
    audit: Vec<(String, String)>,
    usage: BTreeMap<String, u64>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Fact(key, _)
                if (busbar_plugin_sdk::fail::fact::PJ_MEMBER
                    ..=busbar_plugin_sdk::fail::fact::PJ_TEXT_COMPLETE)
                    .contains(&key) =>
            {
                self.projected = true
            }
            PlaneOut::Conversation(_) => self.projected = true,
            PlaneOut::Header(name, value) => self.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt { reason, .. } => self.declined.push(reason.to_owned()),
            PlaneOut::Audit {
                action, resource, ..
            } => self.audit.push((action.to_owned(), resource.to_owned())),
            PlaneOut::Ledger {
                thing,
                total_micros,
            } => {
                self.usage.insert(
                    thing.to_owned(),
                    total_micros / busbar_plugin_sdk::records::ledger::MICROS,
                );
            }
            other => self.native.take(other),
        }
    }

    fn and(mut self, later: Told) -> Told {
        self.status = self.status.or(later.status);
        self.headers.extend(later.headers);
        self.body.extend(later.body);
        self.forward |= later.forward;
        self.projected |= later.projected;
        if later.native.run.is_some() {
            self.native.run = later.native.run;
        }
        self.declined.extend(later.declined);
        self.audit.extend(later.audit);
        for (class, amount) in later.usage {
            self.usage.insert(class, amount);
        }
        self
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    }
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

fn pairs(head: &[(String, Vec<u8>)]) -> Vec<Pair<'_>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v),
        })
        .collect()
}

/// The plane, opened as `deploy.yaml` declares it (its `pools:` settings are the members' lane params
/// here, as core hands them).
fn port(settings: &[u8]) -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("xdialect: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", settings)
        .unwrap_or_else(|error| panic!("xdialect: open: {error:?}"))
}

/// One request in flight.
struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    /// A native cell's caller-scoped records, as core holds them: core answers the plane's record
    /// LOOKUPs and conditional COMMITs from it before the plane's next piece (None: not a native cell).
    records: Option<native::Store>,
}

impl Flight {
    /// One piece, then core's answers to every record LOOKUP and COMMIT the plane stated in it, as
    /// core runs them before it hands the plane anything else.
    fn piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Result<Told, String> {
        let mut told = self.raw_piece(from, flags, bytes)?;
        let Some(mut store) = self.records.take() else {
            return Ok(told);
        };
        let answered = self.answer_callbacks(&mut store, &mut told);
        self.records = Some(store);
        answered.map(|()| told)
    }

    /// Core answers the plane's record callbacks until it states none; what each answer told core is
    /// read into `told`.
    fn answer_callbacks(
        &mut self,
        store: &mut native::Store,
        told: &mut Told,
    ) -> Result<(), String> {
        let mut open = std::mem::take(&mut told.native.callbacks);
        for _ in 0..16 {
            let Some((flags, reply)) = store.answer(&mut open)? else {
                return Ok(());
            };
            let mut next = self.raw_piece(p::FROM_CORE, flags, reply.as_bytes())?;
            open = std::mem::take(&mut next.native.callbacks);
            *told = std::mem::take(told).and(next);
        }
        Err("the plane's record callbacks did not finish".to_owned())
    }

    fn raw_piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Result<Told, String> {
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        let session = self.session.as_mut().expect("the session is open");
        port.piece(session, from, 0, flags, bytes, &mut |out| told.take(out))
            .map_err(|e| why(&e))?;
        Ok(told)
    }

    fn end(mut self) -> Told {
        let mut told = Told::default();
        if let Some(session) = self.session.take() {
            let _ = self.port.end(session, &mut |out| told.take(out));
        }
        told
    }
}

// ---------------------------------------------------------------------------------------------------
// Wire forms the harness writes and reads, independent of the plane's code.

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for byte in text.bytes() {
        let Some(at) = B64.iter().position(|b| *b == byte) else {
            continue;
        };
        acc = ((acc << 6) | u32::try_from(at).expect("six bits")) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).expect("a byte"));
        }
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(B64[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

const BOUNDARY: &str = "xdialect-boundary";

/// A `form` spelling as `multipart/form-data` (RFC 7578): a text member is a part, a file member
/// (`{filename, content_type, base64}`) a file part.
fn multipart(form: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in form.as_object().expect("a form is an object") {
        out.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match value {
            Value::Object(file) => {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{name}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                        file["filename"].as_str().unwrap_or("file"),
                        file["content_type"].as_str().unwrap_or("application/octet-stream")
                    )
                    .as_bytes(),
                );
                out.extend_from_slice(&base64_decode(file["base64"].as_str().unwrap_or("")));
            }
            other => {
                let text = other
                    .as_str()
                    .map_or_else(|| other.to_string(), str::to_owned);
                out.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{text}")
                        .as_bytes(),
                );
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    out
}

/// Where `needle` first occurs in `haystack` at or after `from`.
fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|at| at + from)
}

/// A `multipart/form-data` body read back into the `form` spelling. The parts are cut on bytes: a
/// file part is binary (a WAV's samples are not UTF-8), and reading it as text would replace its
/// bytes and so state audio the plane never wrote.
fn form_of(content_type: &str, body: &[u8]) -> Option<Value> {
    let boundary = content_type.split("boundary=").nth(1)?.trim_matches('"');
    let delimiter = format!("--{boundary}").into_bytes();
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(found) = find_bytes(body, &delimiter, at) {
        starts.push(found);
        at = found + delimiter.len();
    }
    let mut form = Map::new();
    for (i, start) in starts.iter().enumerate() {
        let from = start + delimiter.len();
        let to = starts.get(i + 1).copied().unwrap_or(body.len());
        let part = &body[from..to];
        let part = part.strip_prefix(b"\r\n").unwrap_or(part);
        let Some(split) = find_bytes(part, b"\r\n\r\n", 0) else {
            continue;
        };
        let head = String::from_utf8_lossy(&part[..split]).into_owned();
        let content = &part[split + 4..];
        let content = content.strip_suffix(b"\r\n").unwrap_or(content);
        let field = |key: &str| {
            head.split(';')
                .find_map(|p| p.trim().strip_prefix(&format!("{key}=\"")))
                .and_then(|v| v.split('"').next())
                .map(str::to_owned)
        };
        let Some(name) = field("name") else {
            continue;
        };
        let value = match field("filename") {
            Some(filename) => {
                let content_type = head
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Type: "))
                    .unwrap_or("application/octet-stream");
                json!({"filename": filename, "content_type": content_type,
                    "base64": base64_encode(content)})
            }
            None => Value::String(String::from_utf8_lossy(content).into_owned()),
        };
        form.insert(name, value);
    }
    Some(Value::Object(form))
}

/// One event of a stream: its name where the framing names events, and its data.
#[derive(Debug, Clone)]
struct Event {
    name: Option<String>,
    data: Vec<u8>,
}

impl Event {
    fn scripted(fixture: &Value) -> Self {
        Self {
            name: fixture["name"].as_str().map(str::to_owned),
            data: fixture["raw"].as_str().map_or_else(
                || serde_json::to_vec(&fixture["data"]).expect("JSON"),
                |raw| raw.as_bytes().to_vec(),
            ),
        }
    }
}

/// The IEEE CRC-32 the AWS event-stream encoding states for its prelude and message checksums.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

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

/// A scripted stream as the far end writes it, one piece per event.
fn encode(framing: &str, events: &[Event]) -> Vec<Vec<u8>> {
    match framing {
        "sse" => events
            .iter()
            .map(|e| {
                let mut piece = String::new();
                if let Some(name) = &e.name {
                    piece.push_str(&format!("event: {name}\n"));
                }
                piece.push_str(&format!("data: {}\n\n", String::from_utf8_lossy(&e.data)));
                piece.into_bytes()
            })
            .collect(),
        "aws-event-stream" => events
            .iter()
            .map(|e| {
                event_stream_message(
                    &[
                        (":event-type", e.name.as_deref().unwrap_or("chunk")),
                        (":content-type", "application/json"),
                        (":message-type", "event"),
                    ],
                    &e.data,
                )
            })
            .collect(),
        "json-array" => {
            let mut pieces: Vec<Vec<u8>> = events
                .iter()
                .enumerate()
                .map(|(at, e)| {
                    let mut piece = vec![if at == 0 { b'[' } else { b',' }];
                    piece.extend_from_slice(&e.data);
                    piece
                })
                .collect();
            pieces.push(b"]".to_vec());
            pieces
        }
        other => panic!("no framing `{other}`"),
    }
}

/// A caller's stream read back as events: whole events, and why the bytes after them are none.
fn decode(dialect: &str, framing: &str, bytes: &[u8]) -> (Vec<Event>, Option<String>) {
    match framing {
        "sse" => {
            let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
            let mut events = Vec::new();
            let mut rest = text.as_str();
            while let Some((block, after)) = rest.split_once("\n\n") {
                let mut name = None;
                let mut data: Vec<&str> = Vec::new();
                for line in block.lines() {
                    if let Some(n) = line.strip_prefix("event:") {
                        let name_field = if dialect == "anthropic" {
                            n.strip_prefix(' ').unwrap_or(n)
                        } else {
                            n.trim()
                        };
                        name = Some(name_field.to_owned());
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data.push(d.strip_prefix(' ').unwrap_or(d));
                    }
                }
                if !data.is_empty() {
                    events.push(Event {
                        name,
                        data: data.join("\n").into_bytes(),
                    });
                }
                rest = after;
            }
            let cut = (!rest.trim().is_empty()).then(|| format!("an unfinished event: {rest:?}"));
            (events, cut)
        }
        "aws-event-stream" => {
            let mut events = Vec::new();
            let mut at = 0usize;
            while at < bytes.len() {
                let rest = &bytes[at..];
                if rest.len() < 16 {
                    return (events, Some("a cut prelude".into()));
                }
                let be =
                    |i: usize| u32::from_be_bytes([rest[i], rest[i + 1], rest[i + 2], rest[i + 3]]);
                let total = be(0) as usize;
                let headers_len = be(4) as usize;
                if crc32(&rest[..8]) != be(8) {
                    return (events, Some("a prelude CRC that does not verify".into()));
                }
                if total < 16 + headers_len || total > rest.len() {
                    return (events, Some("a cut message".into()));
                }
                if crc32(&rest[..total - 4]) != be(total - 4) {
                    return (events, Some("a message CRC that does not verify".into()));
                }
                let mut name = None;
                let block = &rest[12..12 + headers_len];
                let mut h = 0usize;
                while h < block.len() {
                    let len = usize::from(block[h]);
                    let key = String::from_utf8_lossy(&block[h + 1..h + 1 + len]).into_owned();
                    h += 1 + len;
                    let kind = block[h];
                    h += 1;
                    if kind != 7 {
                        return (events, Some(format!("header {key} of type {kind}")));
                    }
                    let vlen = usize::from(u16::from_be_bytes([block[h], block[h + 1]]));
                    let value = String::from_utf8_lossy(&block[h + 2..h + 2 + vlen]).into_owned();
                    h += 2 + vlen;
                    if key == ":event-type" || key == ":exception-type" {
                        name = Some(value);
                    }
                }
                events.push(Event {
                    name,
                    data: rest[12 + headers_len..total - 4].to_vec(),
                });
                at += total;
            }
            (events, None)
        }
        "json-array" => match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Array(items)) => (
                items
                    .iter()
                    .map(|item| Event {
                        name: None,
                        data: serde_json::to_vec(item).expect("JSON"),
                    })
                    .collect(),
                None,
            ),
            _ => (Vec::new(), Some("not one JSON array".into())),
        },
        other => panic!("no framing `{other}`"),
    }
}

// ---------------------------------------------------------------------------------------------------
// The fact table, as the engine's runner holds it (`e2e_support/xdialect.rs` check 4).

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn leaves(value: &Value, at: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(members) => {
            if members.is_empty() {
                out.push(at.to_owned());
            }
            for (key, member) in members {
                leaves(member, &format!("{at}/{}", escape(key)), out);
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                out.push(at.to_owned());
            }
            for (index, item) in items.iter().enumerate() {
                leaves(item, &format!("{at}/{index}"), out);
            }
        }
        _ => out.push(at.to_owned()),
    }
}

/// The `filename` of every file part of an envelope's `form`: (its pointer, its part's pointer). A
/// file part's filename is RFC 7578 framing, not a fact of the case; check 4 judges it by its own
/// rule (RULED 2A-sec 19:53 (4)).
fn file_names(env: &Value) -> Vec<(String, String)> {
    let Some(form) = env.get("form").and_then(Value::as_object) else {
        return Vec::new();
    };
    form.iter()
        .filter(|(_, part)| part.get("filename").is_some())
        .map(|(name, _)| {
            let part = format!("/form/{}", escape(name));
            (format!("{part}/filename"), part)
        })
        .collect()
}

/// The file extension of an audio type, as the documents name the upload formats (OpenAI
/// `/audio/transcriptions` `file`: flac, mp3, mp4, mpeg, mpga, m4a, ogg, wav, webm).
fn extension_of(content_type: &str) -> Option<&'static str> {
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    Some(match essence.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/mpeg" | "audio/mp3" | "audio/mpga" => "mp3",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/webm" => "webm",
        "audio/mp4" => "mp4",
        "audio/m4a" | "audio/x-m4a" => "m4a",
        _ => return None,
    })
}

fn covers(by: &str, leaf: &str) -> bool {
    leaf == by || (leaf.starts_with(by) && leaf.as_bytes().get(by.len()) == Some(&b'/'))
}

/// One value: numbers by value, objects by their members, arrays in order.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn route_params(template: &str, path: &str) -> Option<Map<String, Value>> {
    fn walk(template: &str, path: &str, out: &mut Vec<(String, String)>) -> bool {
        let Some(open) = template.find('{') else {
            return template == path;
        };
        let (literal, rest) = template.split_at(open);
        let Some(tail) = path.strip_prefix(literal) else {
            return false;
        };
        let Some(close) = rest.find('}') else {
            return false;
        };
        let (name, after) = (&rest[1..close], &rest[close + 1..]);
        for end in 1..=tail.len() {
            if !tail.is_char_boundary(end) {
                continue;
            }
            let value = &tail[..end];
            if value.contains('/') {
                break;
            }
            let mark = out.len();
            out.push((name.to_owned(), value.to_owned()));
            if walk(after, &tail[end..], out) {
                return true;
            }
            out.truncate(mark);
        }
        false
    }
    let mut out = Vec::new();
    walk(template, path, &mut out).then(|| {
        out.into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect()
    })
}

fn query_of(query: &str) -> Map<String, Value> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_owned(), Value::String(v.to_owned()))
        })
        .collect()
}

/// A request's envelope: `{route, query, body}` (`form` for a multipart body), empty members left out.
fn envelope(
    route: Map<String, Value>,
    query: Map<String, Value>,
    body: Option<Value>,
    form: Option<Value>,
) -> Value {
    let mut out = Map::new();
    if !route.is_empty() {
        out.insert("route".into(), Value::Object(route));
    }
    if !query.is_empty() {
        out.insert("query".into(), Value::Object(query));
    }
    if let Some(body) = body {
        out.insert("body".into(), body);
    }
    if let Some(form) = form {
        out.insert("form".into(), form);
    }
    Value::Object(out)
}

/// A value the SDK read (the contract's JSON tree), as this file's tree.
macro_rules! contract {
    ($value:expr) => {
        serde_json::from_str::<Value>(&($value).to_string()).expect("a contract value is JSON")
    };
}

// ---------------------------------------------------------------------------------------------------
// One cell in the plane.

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fault {
    check: u8,
    why: String,
}

fn fault(check: u8, why: impl Into<String>) -> Fault {
    Fault {
        check,
        why: why.into(),
    }
}

/// What a served cell's caller read, and what it billed.
struct Served {
    content: Option<String>,
    usage: BTreeMap<String, u64>,
}

fn check_refusal(
    table: &Table,
    cell: &Cell,
    caller: &Value,
    read: &Told,
    refusal: &spec::Refusal,
    faults: &mut Vec<Fault>,
) {
    if read.status != Some(refusal.status) {
        faults.push(fault(
            4,
            format!(
                "refused with status {:?}, the table's refusal is {}",
                read.status, refusal.status
            ),
        ));
    }
    match serde_json::from_slice::<Value>(&read.body) {
        Err(_) => faults.push(fault(4, "the refusal's body is not JSON")),
        Ok(body) => {
            if let Err(why) = table
                .shapes
                .check(&cell.caller, &cell.op, MessageKind::Error, &body)
            {
                faults.push(fault(
                    4,
                    format!(
                        "the refusal is not {}'s documented error: {why}",
                        cell.caller
                    ),
                ));
            }
            let error = &caller["error"];
            if refusal.kind != "-" {
                let kind = error["kind"]
                    .as_str()
                    .and_then(|at| body.pointer(at))
                    .and_then(Value::as_str);
                if kind != Some(refusal.kind.as_str()) {
                    faults.push(fault(
                        4,
                        format!(
                            "the refusal's kind is {kind:?}, the table's is {}",
                            refusal.kind
                        ),
                    ));
                }
            }
            let words = error["words"]
                .as_str()
                .and_then(|at| body.pointer(at))
                .and_then(Value::as_str);
            if words != Some(refusal.words.as_str()) {
                faults.push(fault(
                    4,
                    format!(
                        "the refusal says {words:?}, the table's words are {:?}",
                        refusal.words
                    ),
                ));
            }
        }
    }
    if let Some(action) = &refusal.audit {
        if !read.audit.iter().any(|(a, _)| a == action) {
            faults.push(fault(
                4,
                format!("the refusal wrote no `{action}` audit row"),
            ));
        }
    }
    let billed: BTreeMap<&String, &u64> = read
        .usage
        .iter()
        .filter(|(class, amount)| **amount > 0 && class.as_str() != FEE_CLASS)
        .collect();
    if !billed.is_empty() {
        faults.push(fault(4, format!("the refusal billed {billed:?}")));
    }
    if !faults.is_empty() {
        println!(
            "XDIALECT-PLANE-SEEN llm {} {} read {:?} {} audit {:?}",
            cell.label(),
            cell.case,
            read.status,
            String::from_utf8_lossy(&read.body),
            read.audit
        );
    }
}

fn run_cell(table: &Table, cell: &Cell) -> (Vec<Fault>, Option<Served>) {
    let case = &table.cases[&cell.case];
    let mode = cell.mode.word();
    let caller = expand(
        &case.raw["caller"][&cell.caller],
        &cell.caller,
        &cell.upstream,
    );
    let upstream = expand(
        &case.raw["upstream"][&cell.upstream],
        &cell.caller,
        &cell.upstream,
    );
    let side = &caller[mode];
    let target = side["path"].as_str().expect("a caller path").to_owned();
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut faults = Vec::new();

    // The caller's request.
    let (body, content_type) = if !side["form"].is_null() {
        (
            multipart(&side["form"]),
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
    } else {
        (
            side.get("body")
                .map_or_else(Vec::new, |body| serde_json::to_vec(body).expect("JSON")),
            "application/json".to_owned(),
        )
    };
    let mut head: Vec<(String, Vec<u8>)> = vec![("content-type".into(), content_type.into_bytes())];
    if let Some(extra) = side["headers"].as_object() {
        for (name, value) in extra {
            head.push((
                name.clone(),
                value.as_str().unwrap_or("").as_bytes().to_vec(),
            ));
        }
    }
    let caller_env = envelope(
        side["route"]
            .as_str()
            .and_then(|t| route_params(t, path))
            .unwrap_or_default(),
        query_of(query),
        (!side["body"].is_null()).then(|| side["body"].clone()),
        (!side["form"].is_null()).then(|| side["form"].clone()),
    );

    let native = native_owner(&cell.op).is_some();
    let port = if native {
        port(&table.native_settings)
    } else {
        port(br#"{"format": 2}"#)
    };
    let heads = pairs(&head);
    let req = PlaneIn {
        route: route_of(&cell.caller, path),
        flags: if native { p::RQ_PROJECT } else { 0 },
        // PlaneIn.auth is core's admission class (route_who); the loader tells the plane
        // CALLER_SIGNED for a signed sender (engine 37431ef0ba).
        auth: if cell.op == "webhook" && cell.caller == "responses" {
            busbar_ports::plane::route_who::SIGNED_INGRESS
        } else {
            CALLER_HOLDER
        },
        method: side["method"].as_str().unwrap_or("POST"),
        path,
        query,
        headers: &heads,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut door = Told::default();
    let session = match port.request(&req, &body, &mut |out| door.take(out)) {
        Ok(session) => session,
        Err(error) => {
            return (
                vec![fault(
                    3,
                    format!("the request was refused: {}", why(&error)),
                )],
                None,
            )
        }
    };
    // As the engine's runner reads `owns_record` (`e2e_support/xdialect.rs` `creator_of`): only a
    // served row's caller created the record it reads; a refused row runs no creating case, so
    // its key owns nothing and the stored lookup misses (404 not attributable, never the lane).
    let owns_record =
        matches!(cell.expect, Expect::Served) && side["owns_record"].as_bool().unwrap_or(false);
    let mut flight = Flight {
        port: Arc::clone(&port),
        session: Some(session),
        records: native.then(|| native::Store::seeded(owns_record)),
    };
    if native {
        if cell.op == "webhook"
            && (door.native.opened_work() || door.projected || door.status.is_none())
        {
            return (
                vec![fault(
                    3,
                    "the webhook must answer locally without opening work or projecting content",
                )],
                None,
            );
        }
        if let Err(why) = native::admit(&mut flight, &mut door) {
            return (vec![fault(3, why)], None);
        }
        if door.status.is_some() {
            let read = door.and(flight.end());
            if read.forward
                || read.up_path.is_some()
                || !read.usage.is_empty()
                || read.native.run.is_some()
            {
                faults.push(fault(
                    4,
                    "a locally answered native request was forwarded or billed",
                ));
            }
            match &cell.expect {
                Expect::Refused(refusal) => {
                    check_refusal(table, cell, &caller, &read, refusal, &mut faults)
                }
                Expect::Served => {
                    if cell.op != "webhook"
                        || read.projected
                        || read.status != Some(200)
                        || serde_json::from_slice::<Value>(&read.body).ok().as_ref()
                            != Some(&side["local_answer"])
                    {
                        faults.push(fault(3, "expected the signed delivery to be acknowledged locally without hook facts"));
                    }
                }
            }
            return (faults, None);
        }
    }
    if !door.forward {
        let read = door.and(flight.end());
        return (
            vec![fault(
                3,
                format!(
                    "answered at the door {:?}: {}",
                    read.status,
                    String::from_utf8_lossy(&read.body)
                ),
            )],
            None,
        );
    }

    // Core's walk reaches the member speaking the cell's upstream dialect.
    let model = if native {
        side["body"]["model"]
            .as_str()
            .unwrap_or("gemini-2.5-pro")
            .to_owned()
    } else {
        format!("xd-{}", cell.upstream)
    };
    let params_store: Vec<(String, Vec<u8>)> = vec![
        ("reasoning".into(), b"true".to_vec()),
        ("prompt_caching".into(), b"true".to_vec()),
    ];
    let params = pairs(&params_store);
    let member = format!("far-{}", cell.upstream);
    let target_in = TargetIn {
        attempt: 0,
        flags: 0,
        protocol: &cell.upstream,
        member: &model,
        base_path: "",
        upstream: &member,
        provider: "{}",
        params: &params,
        admission: &[],
    };
    let mut sent = Told::default();
    if let Err(error) = port.upstream(
        flight.session.as_mut().expect("open"),
        &target_in,
        &mut |out| sent.take(out),
    ) {
        return (vec![fault(2, format!("upstream: {}", why(&error)))], None);
    }

    if let Expect::Refused(refusal) = &cell.expect {
        if sent.up_body.is_some() || sent.declined.is_empty() {
            faults.push(fault(
                4,
                format!(
                    "a refused row was written for the far end: {:?}",
                    sent.up_path
                ),
            ));
        }
        let mut exhausted = Reply::new();
        encode_refusal(&mut exhausted, 503, refused::R_NO_ROUTE, "no member served")
            .expect("a refusal fits");
        let read = match flight.piece(p::FROM_CORE, p::P_EXHAUSTED, exhausted.as_bytes()) {
            Ok(told) => sent.and(told).and(flight.end()),
            Err(why) => return (vec![fault(4, why)], None),
        };
        check_refusal(table, cell, &caller, &read, refusal, &mut faults);
        return (faults, None);
    }

    // CHECK 2: the request the far end is sent.
    let up = &upstream[mode];
    if !sent.declined.is_empty() {
        let read = sent.and(flight.end());
        return (
            vec![fault(
                2,
                format!(
                    "the {} member was declined: {:?}",
                    cell.upstream, read.declined
                ),
            )],
            None,
        );
    }
    let route = up["route"].as_str().expect("an upstream route");
    let (want_method, template) = route.split_once(' ').expect("`METHOD /template`");
    let up_target = sent.up_path.clone().unwrap_or_default();
    let (up_path, up_query) = up_target
        .split_once('?')
        .unwrap_or((up_target.as_str(), ""));
    let up_route = route_params(template, up_path);
    if sent.up_method.as_deref() != Some(want_method) || up_route.is_none() {
        faults.push(fault(
            2,
            format!(
                "the far end is sent `{:?} {up_target}`; {}'s route is `{route}`",
                sent.up_method, cell.upstream
            ),
        ));
    }
    let up_bytes = sent.up_body.clone().unwrap_or_default();
    let up_content_type = sent.header("content-type").unwrap_or_default();
    let (up_body, up_form) = if up_content_type.starts_with("multipart/form-data") {
        (None, form_of(&up_content_type, &up_bytes))
    } else if side.get("body").is_none() && up_bytes.is_empty() {
        (None, None)
    } else {
        match serde_json::from_slice::<Value>(&up_bytes) {
            Ok(body) => (Some(body), None),
            Err(_) => {
                faults.push(fault(2, "the request the far end is sent is not JSON"));
                (None, None)
            }
        }
    };
    if let Some(body) = &up_body {
        if !unpinned(&cell.upstream, &cell.op, MessageKind::Request) {
            if let Err(why) =
                table
                    .shapes
                    .check(&cell.upstream, &cell.op, MessageKind::Request, body)
            {
                faults.push(fault(
                    2,
                    format!("the far end is sent no {} request: {why}", cell.upstream),
                ));
            }
        }
    }
    let upstream_env = envelope(
        up_route.unwrap_or_default(),
        query_of(up_query),
        up_body,
        up_form,
    );

    // The far end answers.
    let answer = &up["answer"];
    let status = u16::try_from(answer["status"].as_u64().unwrap_or(200)).expect("a status");
    let (pieces, far_content_type, scripted) = match answer["framing"].as_str() {
        Some(framing) => {
            let events: Vec<Event> = answer["events"]
                .as_array()
                .expect("a scripted stream lists its events")
                .iter()
                .map(Event::scripted)
                .collect();
            (
                encode(framing, &events),
                answer["content_type"]
                    .as_str()
                    .unwrap_or("text/event-stream"),
                Value::Null,
            )
        }
        None => match answer["raw"].as_str() {
            Some(raw) => (
                vec![base64_decode(raw)],
                answer["content_type"]
                    .as_str()
                    .unwrap_or("application/octet-stream"),
                Value::Null,
            ),
            None => (
                vec![serde_json::to_vec(&answer["body"]).expect("JSON")],
                answer["content_type"]
                    .as_str()
                    .unwrap_or("application/json"),
                json!({"body": answer["body"].clone()}),
            ),
        },
    };
    let mut far_head = Reply::new();
    let mut far_pairs_store = vec![(
        "content-type".to_owned(),
        far_content_type.as_bytes().to_vec(),
    )];
    if let Some(extra) = answer["headers"].as_object() {
        for (name, value) in extra {
            far_pairs_store.push((
                name.clone(),
                value.as_str().unwrap_or("").as_bytes().to_vec(),
            ));
        }
    }
    encode_upstream_head(&mut far_head, status, &pairs(&far_pairs_store), None, None)
        .expect("a head fits");
    let mut read = Told {
        audit: sent.audit,
        usage: sent.usage,
        ..Told::default()
    };
    let mut feed = |flight: &mut Flight, flags: u32, bytes: &[u8]| -> Result<(), String> {
        let told = flight.piece(p::FROM_UPSTREAM, flags, bytes)?;
        let taken = std::mem::take(&mut read);
        read = taken.and(told);
        Ok(())
    };
    // A transient far status (the connector's reading: 3xx, 408, 429, 5xx) is core's, never the
    // plane's: core's breaker records it and the walk fails over before the plane reads any of that
    // answer (busbar-kernel plane_driver far_end.rs, step 3; docs/failover.md:37). With no other
    // member the walk is exhausted below.
    let fails_over = matches!(status, 300..=399 | 408 | 429 | 500..=599);
    let mut fed: Result<(), String> = Ok(());
    if !fails_over {
        fed = feed(&mut flight, p::P_HEAD, far_head.as_bytes());
        for piece in &pieces {
            if fed.is_ok() {
                fed = feed(&mut flight, p::P_BODY, piece);
            }
        }
        if fed.is_ok() {
            fed = feed(&mut flight, p::P_END, &[]);
        }
    }
    if fed.is_ok() && read.status.is_none() {
        // The member failed and core's walk found no other: the caller reads the failure the plane
        // classified, else core's own refusal (R_NO_ROUTE with its words, busbar-kernel
        // refusal.rs), in its own dialect.
        let mut exhausted = Reply::new();
        encode_refusal(
            &mut exhausted,
            503,
            refused::R_NO_ROUTE,
            "no upstream is available for this request",
        )
        .expect("a refusal fits");
        fed = flight
            .piece(p::FROM_CORE, p::P_EXHAUSTED, exhausted.as_bytes())
            .map(|told| {
                let taken = std::mem::take(&mut read);
                read = taken.and(told);
            });
    }
    let read = read.and(flight.end());
    if let Err(why) = fed {
        faults.push(fault(3, format!("the far end's answer was refused: {why}")));
        return (faults, None);
    }

    // CHECK 3: what the caller reads.
    let want_status = u16::try_from(side["status"].as_u64().unwrap_or(200)).expect("a status");
    if read.status != Some(want_status) {
        faults.push(fault(
            3,
            format!(
                "the caller reads status {:?}, {}'s answer is {want_status}: {}",
                read.status,
                cell.caller,
                String::from_utf8_lossy(&read.body)
            ),
        ));
        return (faults, None);
    }
    if let Some(want) = side["content_type"].as_str() {
        let got = read.header("content-type").unwrap_or_default();
        if !got
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case(want)
        {
            faults.push(fault(
                3,
                format!("the caller reads content type {got:?}, its document's is {want}"),
            ));
        }
    }
    let mut content = None;
    let mut answer_env = None;
    match side["framing"].as_str() {
        None if answer["raw"].as_str() == Some("") => {
            if !read.body.is_empty() {
                faults.push(fault(3, "expected an empty response"));
            }
        }
        None => {
            if !unpinned(&cell.caller, &cell.op, MessageKind::Answer) {
                match serde_json::from_slice::<Value>(&read.body) {
                    Err(_) => faults.push(fault(3, "the caller's answer is not JSON")),
                    Ok(body) => {
                        // A failed far end's answer is read in the caller's error shape.
                        let kind = if want_status >= 400 {
                            MessageKind::Error
                        } else {
                            MessageKind::Answer
                        };
                        if let Err(why) = table.shapes.check(&cell.caller, &cell.op, kind, &body) {
                            faults.push(fault(
                                3,
                                format!(
                                    "the caller reads no {} {}: {why}",
                                    cell.caller,
                                    kind.word()
                                ),
                            ));
                        }
                        content = side["content"]
                            .as_str()
                            .and_then(|at| body.pointer(at))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        answer_env = Some(json!({"body": body}));
                    }
                }
            }
        }
        Some(framing) => {
            let (events, cut) = decode(&cell.caller, framing, &read.body);
            if let Some(cut) = cut {
                faults.push(fault(
                    5,
                    format!("the caller's stream is not {framing}: {cut}"),
                ));
            }
            let end = &side["end"];
            let sentinel = end["data"].as_str();
            let mut text = String::new();
            for (at, event) in events.iter().enumerate() {
                if cell.caller != "anthropic"
                    && sentinel.is_some_and(|s| event.data == s.as_bytes())
                {
                    continue;
                }
                match serde_json::from_slice::<Value>(&event.data) {
                    Err(_) => {
                        faults.push(fault(3, format!("event {at} the caller reads is not JSON")))
                    }
                    Ok(json) => {
                        if let Err(why) = table.shapes.check_stream_event(
                            &cell.caller,
                            &cell.op,
                            event.name.as_deref(),
                            &json,
                        ) {
                            faults.push(fault(
                                3,
                                format!(
                                    "event {at} ({:?}) is no {} event: {why}",
                                    event.name, cell.caller
                                ),
                            ));
                        }
                        if let Some(piece) = side["content"]
                            .as_str()
                            .and_then(|at| json.pointer(at))
                            .and_then(Value::as_str)
                        {
                            text.push_str(piece);
                        }
                    }
                }
            }
            let last = events.last();
            let ends = if let Some(data) = end["data"].as_str() {
                last.is_some_and(|e| e.data == data.as_bytes())
            } else if let Some(name) = end["name"].as_str() {
                last.is_some_and(|e| e.name.as_deref() == Some(name))
            } else if let Some(at) = end["pointer"].as_str() {
                last.and_then(|e| serde_json::from_slice::<Value>(&e.data).ok())
                    .and_then(|j| j.pointer(at).cloned())
                    .is_some_and(|v| same(&v, &end["value"]))
            } else {
                end["close"].as_bool() == Some(true)
            };
            if !ends {
                faults.push(fault(
                    5,
                    format!(
                        "the caller's stream does not end as its document ends one (last event {:?})",
                        last.map(|e| (e.name.clone(), String::from_utf8_lossy(&e.data).into_owned()))
                    ),
                ));
            }
            let far_text: String = data_events(answer)
                .iter()
                .filter_map(|e| {
                    up["content"]
                        .as_str()
                        .and_then(|at| e.pointer(at))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .collect();
            if text != far_text {
                faults.push(fault(
                    5,
                    format!("the stream assembles {text:?}; the far end sent {far_text:?}"),
                ));
            }
            content = Some(text);
        }
    }

    // CHECK 4: the fact table.
    let (c, u) = (cell.caller.as_str(), cell.upstream.as_str());
    let set = case.read.set.get(u);
    let mut explained: Vec<String> = set
        .map(|entries| entries.iter().map(|e| e.at.clone()).collect())
        .unwrap_or_default();
    // A file part's filename is framing, judged below by its own rule (RULED 2A-sec 19:53 (4)).
    let mut caller_cover: Vec<String> = file_names(&caller_env)
        .into_iter()
        .map(|(at, _)| at)
        .collect();
    for fact in &case.read.facts {
        let values: BTreeMap<String, Value> = fact
            .value
            .iter()
            .map(|(d, v)| (d.clone(), contract!(v)))
            .collect();
        let (source, dest, source_env, dest_env) = match fact.on {
            Side::Request => (c, u, &caller_env, Some(&upstream_env)),
            Side::Answer => {
                if cell.mode != Mode::Whole {
                    continue;
                }
                (u, c, &scripted, answer_env.as_ref())
            }
        };
        if fact.on == Side::Request {
            if let Some(at) = fact.at.get(c).filter(|at| at.as_str() != spec::AT_ROUTE) {
                caller_cover.push(at.clone());
            }
        }
        let Some(source_at) = fact.at.get(source) else {
            continue;
        };
        let carried = if source_at == spec::AT_ROUTE {
            values.get(source).cloned()
        } else {
            source_env.pointer(source_at).cloned()
        };
        let Some(carried) = carried else {
            faults.push(fault(
                4,
                format!(
                    "[case] fact `{}` is not at {source_at} in {source}'s spelling",
                    fact.id
                ),
            ));
            continue;
        };
        let Some(dest_env) = dest_env else {
            continue;
        };
        match fact.at.get(dest) {
            None => match case.read.dropped_for(&fact.id, c, u) {
                None => faults.push(fault(
                    4,
                    format!("fact `{}` has no place in {u} and the case does not name it dropped: a silent drop", fact.id),
                )),
                Some(_) => {
                    if !read.audit.iter().any(|(a, _)| a == DROPPED) {
                        faults.push(fault(
                            4,
                            format!("fact `{}` is dropped but the unit carries no `{DROPPED}` audit row", fact.id),
                        ));
                    }
                }
            },
            Some(at) if at == spec::AT_ROUTE => {}
            Some(at) => {
                if fact.on == Side::Request {
                    explained.push(at.clone());
                }
                let want = values.get(dest).cloned().unwrap_or(carried);
                match dest_env.pointer(at) {
                    None => faults.push(fault(
                        4,
                        format!("fact `{}` was not carried: {dest} has nothing at {at}", fact.id),
                    )),
                    Some(got) if !same(got, &want) => faults.push(fault(
                        4,
                        format!("fact `{}` reached {dest} as {got} at {at}; {dest}'s spelling is {want}", fact.id),
                    )),
                    Some(_) => {}
                }
            }
        }
    }
    let mut caller_leaves = Vec::new();
    leaves(&caller_env, "", &mut caller_leaves);
    for leaf in caller_leaves {
        if !caller_cover.iter().any(|by| covers(by, &leaf)) {
            faults.push(fault(
                4,
                format!("[case] {c}'s request member {leaf} is covered by no fact"),
            ));
        }
    }
    if let Some(entries) = set {
        for entry in entries {
            if let Some(want) = &entry.value {
                let want = contract!(want);
                match upstream_env.pointer(&entry.at) {
                    Some(got) if same(got, &want) => {}
                    got => faults.push(fault(
                        4,
                        format!(
                            "{u}'s request has {got:?} at {}; the configuration sets {want} ({})",
                            entry.at, entry.why
                        ),
                    )),
                }
            }
        }
    }
    // RULED 2A-sec 19:53 (4): a caller's own filename is carried unchanged; where the caller's
    // dialect has none, the writer states a fixed name whose extension is the stated type's.
    for (at, part) in file_names(&upstream_env) {
        explained.push(at.clone());
        let got = upstream_env
            .pointer(&at)
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(own) = caller_env.pointer(&at).and_then(Value::as_str) {
            if got != own {
                faults.push(fault(
                    4,
                    format!("the caller's filename {own:?} reached {u} as {got:?} at {at}: a caller's own filename is carried unchanged"),
                ));
            }
            continue;
        }
        let stated = upstream_env
            .pointer(&format!("{part}/content_type"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let named = Path::new(got).extension().and_then(|e| e.to_str());
        match extension_of(stated) {
            Some(want) if named.is_some_and(|e| e.eq_ignore_ascii_case(want)) => {}
            want => faults.push(fault(
                4,
                format!("{u}'s file part is named {got:?} at {at}; with no caller filename its extension is the stated type's ({stated} is .{})", want.unwrap_or("?")),
            )),
        }
    }
    let mut upstream_leaves = Vec::new();
    leaves(&upstream_env, "", &mut upstream_leaves);
    for leaf in upstream_leaves {
        if !explained.iter().any(|by| covers(by, &leaf)) {
            faults.push(fault(
                4,
                format!("{u}'s request carries {leaf}, which no carried fact and no `set` entry explains: invented"),
            ));
        }
    }

    // CHECK 6: the bill.
    let usage: BTreeMap<String, u64> = read
        .usage
        .iter()
        .filter(|(class, amount)| **amount > 0 && class.as_str() != FEE_CLASS)
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    // The fee a case states is core's to charge or refund (the engine's check 6 judges it against
    // `usage.fee_count`): out of both sides here, as out of the plane's rows above.
    let mut want: BTreeMap<String, u64> = case
        .read
        .units_for(u)
        .into_iter()
        .filter(|(class, _)| class.as_str() != FEE_CLASS)
        .collect();
    // A mode spelling's `run` (an answer showing a finished run): the plane states the run's usage
    // rows on this answer beside RUN_USAGE; core moves them to the run's one bill, judged on its
    // payer by the engine (`e2e_support/xdialect.rs` `Matrix::run_bill`), never on this unit's
    // record. Here, in the plane's own rows, they are stated beside the unit's.
    if let Some(run) = side["run"].as_object() {
        for (class, count) in run {
            let count = count.as_u64().expect("a `run` count is a whole number");
            *want.entry(class.clone()).or_default() += count;
        }
    }
    if usage != want {
        faults.push(fault(
            6,
            format!("the unit billed {usage:?}; the case bills {want:?}"),
        ));
    }
    if !faults.is_empty() {
        // What the cell saw, for the one who reads the failure.
        println!(
            "XDIALECT-PLANE-SEEN llm {} {} sent {upstream_env} audit {:?} read {}",
            cell.label(),
            cell.case,
            read.audit,
            String::from_utf8_lossy(&read.body)
        );
    }
    (faults, Some(Served { content, usage }))
}

/// One row of `red.tsv`: a cell red in the plane, the check that fails, words of its failure and the
/// NEEDS row that holds it.
struct Red {
    label: String,
    case: String,
    check: u8,
    words: String,
    needs: String,
}

fn red_rows() -> Vec<Red> {
    let text = read(&table_dir().join("red.tsv"));
    let mut out = Vec::new();
    let mut header = false;
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let c: Vec<&str> = line.split('\t').collect();
        if !header {
            assert_eq!(
                c,
                ["caller", "upstream", "op", "mode", "case", "check", "words", "needs"],
                "red.tsv's header"
            );
            header = true;
            continue;
        }
        assert_eq!(c.len(), 8, "red.tsv: {line}");
        out.push(Red {
            label: format!("{}->{} {} {}", c[0], c[1], c[2], c[3]),
            case: c[4].to_owned(),
            check: c[5].parse().expect("a check number"),
            words: c[6].to_owned(),
            needs: c[7].to_owned(),
        });
    }
    out
}

#[test]
fn every_cell_holds_in_the_plane() {
    let table = table();
    let reds = red_rows();
    let mut unexpected = Vec::new();
    let mut still_red: BTreeSet<usize> = BTreeSet::new();
    let mut whole: BTreeMap<(String, String, String), String> = BTreeMap::new();
    let mut bills: BTreeMap<String, Vec<(String, String, BTreeMap<String, u64>)>> = BTreeMap::new();
    let mut results: Vec<(&Cell, Vec<Fault>)> = Vec::new();
    for cell in &table.cells {
        let (mut faults, served) = run_cell(&table, cell);
        if let Some(served) = served {
            let twin = cell
                .case
                .strip_suffix("_stream")
                .unwrap_or(&cell.case)
                .to_owned();
            let key = (twin.clone(), cell.caller.clone(), cell.upstream.clone());
            if let Some(text) = served.content {
                match cell.mode {
                    Mode::Whole => {
                        whole.insert(key, text);
                    }
                    Mode::Stream => {
                        if let Some(held) = whole.get(&key) {
                            if *held != text {
                                faults.push(fault(
                                    5,
                                    format!("the stream assembles {text:?}; the whole row holds {held:?}"),
                                ));
                            }
                        }
                    }
                }
            }
            bills.entry(twin).or_default().push((
                cell.label(),
                cell.upstream.clone(),
                served.usage,
            ));
        }
        results.push((cell, faults));
    }
    // Billing identity: every pair of one case (whole and stream) bills the same units; a class the
    // case counts per upstream (`units_by_upstream`) only among the pairs with the same upstream.
    for (case, billed) in &bills {
        let per_upstream = table
            .cases
            .get(case)
            .map(|c| c.read.byte_classes())
            .unwrap_or_default();
        let split = |usage: &BTreeMap<String, u64>| {
            let (own, rest): (BTreeMap<String, u64>, BTreeMap<String, u64>) = usage
                .iter()
                .map(|(class, n)| (class.clone(), *n))
                .partition(|(class, _)| per_upstream.contains(class));
            (own, rest)
        };
        let Some((first_label, _, first)) = billed.first() else {
            continue;
        };
        let (_, first_rest) = split(first);
        let mut by_upstream: BTreeMap<&str, (&str, BTreeMap<String, u64>)> = BTreeMap::new();
        for (label, upstream, usage) in billed {
            let (own, rest) = split(usage);
            let mut why = Vec::new();
            if rest != first_rest {
                why.push(format!(
                    "billed {rest:?} where {first_label} billed {first_rest:?}"
                ));
            }
            match by_upstream.get(upstream.as_str()) {
                None => {
                    by_upstream.insert(upstream, (label, own));
                }
                Some((other, held)) if *held != own => why.push(format!(
                    "billed {own:?} where {other} billed {held:?} on the same upstream"
                )),
                Some(_) => {}
            }
            if why.is_empty() {
                continue;
            }
            if let Some((_, faults)) = results
                .iter_mut()
                .find(|(c, _)| c.label() == *label && c.case.starts_with(case.as_str()))
            {
                faults.extend(why.into_iter().map(|w| fault(6, w)));
            }
        }
    }
    let mut passed = 0;
    for (cell, faults) in &results {
        if faults.is_empty() {
            passed += 1;
            println!("XDIALECT-PLANE llm {} {} PASS", cell.label(), cell.case);
            continue;
        }
        for f in faults {
            println!(
                "XDIALECT-PLANE llm {} {} FAIL [{}] {}",
                cell.label(),
                cell.case,
                f.check,
                f.why
            );
        }
        let listed: Vec<usize> = reds
            .iter()
            .enumerate()
            .filter(|(_, r)| r.label == cell.label() && r.case == cell.case)
            .filter(|(_, r)| {
                faults
                    .iter()
                    .any(|f| f.check == r.check && f.why.contains(&r.words))
            })
            .map(|(i, _)| i)
            .collect();
        if listed.is_empty() {
            unexpected.push(format!("{} {}", cell.label(), cell.case));
        }
        still_red.extend(listed);
    }
    let healed: Vec<String> = reds
        .iter()
        .enumerate()
        .filter(|(i, _)| !still_red.contains(i))
        .map(|(_, r)| {
            format!(
                "{} {} [{}] {} ({})",
                r.label, r.case, r.check, r.words, r.needs
            )
        })
        .collect();
    println!(
        "XDIALECT-PLANE llm {passed} passed, {} failed, {} ran of {} rows",
        results.len() - passed,
        results.len(),
        table.cells.len()
    );
    assert_eq!(results.len(), table.cells.len(), "every row runs");
    assert!(
        unexpected.is_empty(),
        "cells red and not in red.tsv:\n{}",
        unexpected.join("\n")
    );
    assert!(
        healed.is_empty(),
        "red.tsv rows that no longer fail (take them out):\n{}",
        healed.join("\n")
    );
}
