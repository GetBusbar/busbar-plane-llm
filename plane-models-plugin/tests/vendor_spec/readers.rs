// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Two pinned documents that are not JSON Schema, said in JSON Schema so the SDK's pinned-document
//! reader (`busbar_plugin_test::spec::schema`) reads them: Google's discovery document and botocore's
//! service model. One module, read by `vendor_spec.rs` and by the cross-dialect table's guard
//! (`xdialect_table.rs`, the `discovery` and `smithy` readers of `xdialect/shapes.tsv`). The engine's
//! `spec.rs` is these readers' home once it carries them (NEEDS XD-2-READERS).

use serde_json::{json, Map, Value};

/// A discovery schema said in JSON Schema: `$ref` names a schema of the document, `any` is any
/// value, a message with `properties` is closed (proto3 JSON: a name the message does not declare is
/// an unknown field) unless it states its `additionalProperties`, and a property marked
/// `required: true` is required. Annotations (`description`, `format`, `readOnly`, `deprecated`)
/// assert nothing.
fn discovery_schema(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return schema.clone();
    };
    if let Some(name) = object.get("$ref").and_then(Value::as_str) {
        return json!({ "$ref": format!("#/$defs/{name}") });
    }
    let mut out = Map::new();
    match object.get("type").and_then(Value::as_str) {
        Some("any") | None => {}
        Some(kind) => {
            out.insert("type".into(), json!(kind));
        }
    }
    if let Some(choices) = object.get("enum") {
        out.insert("enum".into(), choices.clone());
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        let mut said = Map::new();
        let mut required = Vec::new();
        for (name, property) in properties {
            said.insert(name.clone(), discovery_schema(property));
            // proto3 JSON: a parser accepts the proto field name as well as its lowerCamelCase
            // JSON name (`inline_data` for `inlineData`).
            let proto_name = proto_field_name(name);
            if proto_name != *name {
                said.insert(proto_name, discovery_schema(property));
            }
            if property.get("required").and_then(Value::as_bool) == Some(true) {
                required.push(json!(name));
            }
        }
        out.insert("properties".into(), Value::Object(said));
        if !required.is_empty() {
            out.insert("required".into(), Value::Array(required));
        }
        out.insert(
            "additionalProperties".into(),
            object
                .get("additionalProperties")
                .map_or(Value::Bool(false), discovery_schema),
        );
    } else if let Some(extra) = object.get("additionalProperties") {
        out.insert("additionalProperties".into(), discovery_schema(extra));
    }
    if let Some(items) = object.get("items") {
        out.insert("items".into(), discovery_schema(items));
    }
    Value::Object(out)
}

/// The proto field name of a lowerCamelCase JSON name (`inlineData` is `inline_data`).
fn proto_field_name(json_name: &str) -> String {
    let mut out = String::with_capacity(json_name.len() + 4);
    for c in json_name.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Every schema of a discovery document, said in JSON Schema under `$defs`.
pub fn discovery_schemas(document: &Value) -> Value {
    let schemas = document["schemas"]
        .as_object()
        .expect("the discovery document has schemas");
    let defs: Map<String, Value> = schemas
        .iter()
        .map(|(name, schema)| (name.clone(), discovery_schema(schema)))
        .collect();
    json!({ "$defs": defs })
}

/// The members of a botocore structure that ride in the HTTP body (a member bound to the URI, a
/// header or the query string is not one).
fn body_members(shape: &Value) -> Vec<(String, String)> {
    shape["members"]
        .as_object()
        .map(|members| {
            members
                .iter()
                .filter(|(_, member)| {
                    !matches!(
                        member.get("location").and_then(Value::as_str),
                        Some("uri" | "header" | "headers" | "querystring")
                    )
                })
                .map(|(name, member)| {
                    (
                        name.clone(),
                        member["shape"]
                            .as_str()
                            .expect("a member names its shape")
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A botocore shape said in JSON Schema (rest-json): a structure is a closed object of its body
/// members, a `union` holds exactly one, an exception also admits the protocol's error discriminators
/// (`__type`, `code`); a list, a map, a string (its `enum`, `min`/`max` length and `pattern`), the
/// integers and floats (their `min`/`max`), a boolean, a blob (base64 text), a timestamp (epoch
/// seconds or text) and a `document` (any value).
fn botocore_schema(shape: &Value) -> Value {
    let refer = |name: &str| json!({ "$ref": format!("#/$defs/{name}") });
    if shape.get("document").and_then(Value::as_bool) == Some(true) {
        return json!({});
    }
    let bound = |out: &mut Map<String, Value>, min: &str, max: &str| {
        if let Some(n) = shape.get("min") {
            out.insert(min.into(), n.clone());
        }
        if let Some(n) = shape.get("max") {
            out.insert(max.into(), n.clone());
        }
    };
    let mut out = Map::new();
    match shape["type"].as_str() {
        Some("structure") => {
            let members = body_members(shape);
            let mut properties: Map<String, Value> = members
                .iter()
                .map(|(name, target)| (name.clone(), refer(target)))
                .collect();
            if shape.get("exception").and_then(Value::as_bool) == Some(true) {
                properties.insert("__type".into(), json!({"type": "string"}));
                properties.insert("code".into(), json!({"type": "string"}));
            }
            let required: Vec<Value> = shape["required"]
                .as_array()
                .map(|names| {
                    names
                        .iter()
                        .filter(|name| {
                            members
                                .iter()
                                .any(|(member, _)| Some(member.as_str()) == name.as_str())
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            out.insert("type".into(), json!("object"));
            out.insert("properties".into(), Value::Object(properties));
            out.insert("additionalProperties".into(), Value::Bool(false));
            if !required.is_empty() {
                out.insert("required".into(), Value::Array(required));
            }
            if shape.get("union").and_then(Value::as_bool) == Some(true) {
                out.insert("minProperties".into(), json!(1));
                out.insert("maxProperties".into(), json!(1));
            }
        }
        Some("list") => {
            out.insert("type".into(), json!("array"));
            out.insert(
                "items".into(),
                refer(
                    shape["member"]["shape"]
                        .as_str()
                        .expect("a list names its member"),
                ),
            );
            bound(&mut out, "minItems", "maxItems");
        }
        Some("map") => {
            out.insert("type".into(), json!("object"));
            out.insert(
                "additionalProperties".into(),
                refer(
                    shape["value"]["shape"]
                        .as_str()
                        .expect("a map names its value"),
                ),
            );
        }
        Some("string") => {
            out.insert("type".into(), json!("string"));
            if let Some(choices) = shape.get("enum") {
                out.insert("enum".into(), choices.clone());
            }
            if let Some(pattern) = shape.get("pattern") {
                out.insert("pattern".into(), pattern.clone());
            }
            bound(&mut out, "minLength", "maxLength");
        }
        Some("integer" | "long") => {
            out.insert("type".into(), json!("integer"));
            bound(&mut out, "minimum", "maximum");
        }
        Some("float" | "double") => {
            out.insert("type".into(), json!("number"));
            bound(&mut out, "minimum", "maximum");
        }
        Some("boolean") => {
            out.insert("type".into(), json!("boolean"));
        }
        Some("blob") => {
            out.insert("type".into(), json!("string"));
        }
        Some("timestamp") => {
            out.insert("type".into(), json!(["number", "string"]));
        }
        _ => {}
    }
    Value::Object(out)
}

/// Every shape of a botocore model, said in JSON Schema under `$defs`.
pub fn botocore_schemas(model: &Value) -> Value {
    let shapes = model["shapes"].as_object().expect("the model has shapes");
    let defs: Map<String, Value> = shapes
        .iter()
        .map(|(name, shape)| (name.clone(), botocore_schema(shape)))
        .collect();
    json!({ "$defs": defs })
}

/// `const: v` said as the one-value `enum: [v]` it means, everywhere in `value`. The Interactions
/// document declares OpenAPI 3.0.3, whose schema object (draft 4) has no `const`, yet it marks every
/// stream event's `event_type` with one (95 times); read under draft 4 as written, the keyword would
/// assert nothing and every `oneOf` of the event union would match more than one branch.
pub fn const_as_enum(value: &mut Value) {
    match value {
        Value::Object(members) => {
            if let Some(constant) = members.remove("const") {
                members.insert("enum".into(), json!([constant]));
            }
            members.values_mut().for_each(const_as_enum);
        }
        Value::Array(items) => items.iter_mut().for_each(const_as_enum),
        _ => {}
    }
}
