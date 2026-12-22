// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Small requests that must not buy unbounded work: a Gemini-bound tool schema whose references
//! expand past the inlining allowance (whatever kind of value they repeat, and however many schemas
//! the request spreads them over), and a `tool_choice` object of thousands of names.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::codec::ir::{IrRequest, IrToolChoice};
use crate::codec::proto_codec::protocol_for;
use crate::codec::test_host::HOST;
use crate::codec::wire::doc;

/// What one comparison or read may take: well above the linear work for the sizes used here, and
/// well below the quadratic work of reading an object again for each of its names.
const BOUND: Duration = Duration::from_secs(1);

/// The members every request here opens with.
const OPENING: &str = r#"{"model":"m","messages":[{"role":"user","content":"hi"}]"#;

fn read_openai(body: &str) -> IrRequest {
    protocol_for("openai")
        .expect("the dialect is registered")
        .reader()
        .read_request_body(body.as_bytes())
        .expect("the request is readable")
}

/// The Gemini request an OpenAI Chat request with these tool schemas (and response schema) becomes.
fn gemini_wire(tool_schemas: &[&str], response_schema: Option<&str>) -> Value {
    let mut body = String::from(OPENING);
    if let Some(schema) = response_schema {
        let named = format!(r#"{{"name":"r","schema":{schema}}}"#);
        body.push_str(r#","response_format":{"type":"json_schema","#);
        write!(body, r#""json_schema":{named}}}"#).expect("written");
    }
    body.push_str(r#","tools":["#);
    for (at, schema) in tool_schemas.iter().enumerate() {
        if at > 0 {
            body.push(',');
        }
        let function = format!(r#"{{"name":"t{at}","parameters":{schema}}}"#);
        write!(body, r#"{{"type":"function","function":{function}}}"#).expect("written");
    }
    body.push_str("]}");
    let mut request = read_openai(&body);
    request.extra.clear();
    protocol_for("gemini")
        .expect("the dialect is registered")
        .writer()
        .write_request(HOST, &request)
}

/// A schema of `uses` properties `p0..`, each a reference to the one definition `leaf`.
fn repeated(leaf: &str, uses: usize) -> String {
    let mut schema = format!(r#"{{"$defs":{{"N":{leaf}}},"properties":{{"#);
    for at in 0..uses {
        if at > 0 {
            schema.push(',');
        }
        write!(schema, r##""p{at}":{{"$ref":"#/$defs/N"}}"##).expect("written");
    }
    schema.push_str("}}");
    schema
}

fn parameters(wire: &Value, tool: usize) -> Option<&Value> {
    let path = format!("/tools/0/functionDeclarations/{tool}/parameters");
    wire.pointer(&path)
}

/// Whether `sent` is the unsatisfiable schema a refused projection is sent as. A `bool`, so a
/// failure does not print megabytes.
fn refused(sent: Option<&Value>) -> bool {
    sent == Some(&json!({"allOf": [false]}))
}

/// A description of 512 KiB used seven times: about 3.5 MiB inlined, under the 8 MiB allowance.
fn three_and_a_half_mib() -> String {
    let text = "d".repeat(512 * 1024);
    let leaf = format!(r#"{{"description":"{text}"}}"#);
    repeated(&leaf, 7)
}

#[test]
fn a_number_repeated_through_references_is_charged_to_the_inline_allowance() {
    // Nine uses of a million digits: 9 MB from a 1 MB body, in a few dozen nodes.
    let digits = "1".repeat(1_000_000);
    let leaf = format!(r#"{{"minimum":{digits}}}"#);
    let schema = repeated(&leaf, 9);
    let wire = gemini_wire(&[&schema], None);
    assert!(
        refused(parameters(&wire, 0)),
        "nine million digits were inlined past the 8 MiB allowance"
    );
}

#[test]
fn a_number_within_the_inline_allowance_still_crosses_verbatim() {
    let digits = "7".repeat(40);
    let leaf = format!(r#"{{"minimum":{digits}}}"#);
    let schema = repeated(&leaf, 2);
    let wire = gemini_wire(&[&schema], None);
    let sent = parameters(&wire, 0).expect("the schema is sent");
    for name in ["p0", "p1"] {
        let minimum = &sent["properties"][name]["minimum"];
        assert_eq!(minimum.to_string(), digits, "{name}");
    }
}

#[test]
fn the_tools_of_one_request_share_one_inline_allowance() {
    let schema = three_and_a_half_mib();
    let wire = gemini_wire(&[&schema, &schema, &schema], None);
    for tool in [0, 1] {
        let last = parameters(&wire, tool)
            .and_then(|sent| sent.pointer("/properties/p6/description"))
            .and_then(Value::as_str)
            .map(str::len);
        assert_eq!(last, Some(512 * 1024), "tool {tool} fits");
    }
    assert!(
        refused(parameters(&wire, 2)),
        "the third tool was given an allowance of its own"
    );
}

#[test]
fn the_response_schema_draws_on_the_same_inline_allowance_as_the_tools() {
    let schema = three_and_a_half_mib();
    let wire = gemini_wire(&[&schema, &schema], Some(&schema));
    assert!(!refused(parameters(&wire, 1)));
    assert!(
        refused(wire.pointer("/generationConfig/responseSchema")),
        "the response schema was given an allowance of its own"
    );
}

#[test]
fn one_tools_refused_schema_does_not_refuse_the_next_tools() {
    let missing = r##"{"$ref":"#/$defs/Missing"}"##;
    let sound = repeated(r#"{"type":"string"}"#, 1);
    let wire = gemini_wire(&[missing, &sound], None);
    assert!(refused(parameters(&wire, 0)));
    let expected = json!({"properties": {"p0": {"type": "STRING"}}});
    assert_eq!(parameters(&wire, 1), Some(&expected));
}

/// An OpenAI Chat request whose `tool_choice` names the function `f` beside `extra` unknown names.
fn choice_request(extra: usize) -> String {
    let mut body = String::from(OPENING);
    body.push_str(r#","tool_choice":{"type":"function""#);
    body.push_str(r#","function":{"name":"f"}"#);
    for at in 0..extra {
        write!(body, r#","k{at}":0"#).expect("written");
    }
    body.push_str("}}");
    body
}

#[test]
fn a_tool_choice_of_thousands_of_names_is_read_in_bounded_time() {
    let body = choice_request(6_000);
    let start = Instant::now();
    let request = read_openai(&body);
    let took = start.elapsed();
    let named = IrToolChoice::Tool { name: "f".into() };
    assert_eq!(request.tool_choice, Some(named));
    assert!(
        request.extra.contains_key("tool_choice"),
        "a member the writer would not spell is parked verbatim"
    );
    assert!(took < BOUND, "6,000 names took {took:?}");

    let plain = read_openai(&choice_request(0));
    assert!(
        !plain.extra.contains_key("tool_choice"),
        "a member the writer spells the same is not parked"
    );
}

#[test]
fn two_wide_objects_are_compared_in_bounded_time() {
    const NAMES: usize = 2_000;
    // The same members: one plain and in order; the other reversed, its names escaped, each after
    // a member of the same name that the last one replaces.
    let mut plain = String::from("{");
    let mut other = String::from("{");
    for at in 0..NAMES {
        write!(plain, r#""k{at}":{at},"#).expect("written");
        write!(other, r#""k{at}":null,"#).expect("written");
    }
    for at in (0..NAMES).rev() {
        write!(other, r#""\u006b{at}":{at},"#).expect("written");
    }
    let changed = format!(r#"{other}"k7":0,"end":1}}"#);
    let longer = format!(r#"{other}"more":0,"end":1}}"#);
    plain.push_str(r#""end":1}"#);
    other.push_str(r#""end":1}"#);

    let start = Instant::now();
    let same = doc(&plain).same(doc(&other));
    let took = start.elapsed();
    assert!(same, "the two spell one value");
    assert!(took < BOUND, "{NAMES} names took {took:?}");
    assert!(!doc(&plain).same(doc(&changed)), "a value differs");
    assert!(!doc(&plain).same(doc(&longer)), "one name more");
    assert!(!doc(&longer).same(doc(&plain)), "one name fewer");
}

#[test]
fn objects_compare_alike_whatever_their_width() {
    let cases = [
        (r#""a":1,"a":2"#, r#""a":2"#, true),
        (r#""a":1,"a":2"#, r#""a":1"#, false),
        (r#""\u0061":1"#, r#""a":1"#, true),
        (r#""a":1,"\u0061":2"#, r#""a":2"#, true),
        (r#""a":1,"b":2"#, r#""b":2,"a":1"#, true),
        (r#""a":1"#, r#""a":1,"b":1"#, false),
        (r#""a":1,"b":1"#, r#""a":1,"c":1"#, false),
        (r#""a":1,"b":2"#, r#""a":2,"b":1"#, false),
        (r#""a":1.0"#, r#""a":1"#, false),
        (r#""a":1e2"#, r#""a":1e+2"#, true),
        (r#""a":"\u00e9\/""#, r#""a":"é/""#, true),
        (r#""a":{"x":1,"y":[2]}"#, r#""a":{"y":[2],"x":1}"#, true),
        (r#""a":[{"z":2}]"#, r#""a":[{"z":0,"z":2}]"#, true),
        (r#""a":{"x":[]}"#, r#""a":{"x":{}}"#, false),
    ];
    // Filler both sides hold takes the same case from a few members through to many.
    for filler in 0..24 {
        let mut shared = String::new();
        for at in 0..filler {
            write!(shared, r#","f{at}":{at}"#).expect("written");
        }
        for (left, right, same) in cases {
            let left = format!("{{{left}{shared}}}");
            let right = format!("{{{right}{shared}}}");
            assert_eq!(doc(&left).same(doc(&right)), same, "{left} {right}");
            assert_eq!(doc(&right).same(doc(&left)), same, "{right} {left}");
        }
    }
    assert!(doc("{}").same(doc("{ }")));
    assert!(!doc("{}").same(doc(r#"{"a":1}"#)));
}
