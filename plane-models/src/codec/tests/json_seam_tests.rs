// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Tests for the plane's JSON seam (`json.rs`): every parse goes through the depth guard.

use super::*;

#[test]
fn rejects_pathologically_nested_input_without_overflow() {
    let depth = 1_000_000usize;
    let s = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    assert!(
        parse::<Value>(s.as_bytes()).is_err(),
        "deeply-nested body must be rejected"
    );
    assert!(exceeds_max_depth(s.as_bytes(), MAX_JSON_DEPTH));
}

#[test]
fn accepts_realistic_depth_and_counts_correctly() {
    let body = br#"{"model":"m","messages":[{"role":"user","content":[{"type":"text","text":"hi [bracket] {brace} in a string is not depth"}]}]}"#;
    assert!(!exceeds_max_depth(body, MAX_JSON_DEPTH));
    assert!(parse::<Value>(body).is_ok());
    assert!(!exceeds_max_depth(br#"{"k":"[[[[[[[[[[ {{{{{{ ]]]]]"}"#, 8));
    let at_limit = format!("{}{}", "[".repeat(128), "]".repeat(128));
    assert!(!exceeds_max_depth(at_limit.as_bytes(), MAX_JSON_DEPTH));
    let over = format!("{}{}", "[".repeat(129), "]".repeat(129));
    assert!(exceeds_max_depth(over.as_bytes(), MAX_JSON_DEPTH));
}

#[test]
fn exact_numeric_ingress_preserves_original_decimal_spelling() {
    for raw in [
        "27.0000000000000001",
        "9007199254740.000001",
        "9223372036854.775807",
    ] {
        let body = format!(r#"{{"count":{raw}}}"#);
        for value in [
            parse::<Value>(body.as_bytes()).unwrap(),
            parse_str::<Value>(&body).unwrap(),
        ] {
            assert_eq!(value["count"].to_string(), raw);
        }
    }
}

#[test]
fn exact_numbers_serialize_as_json_numbers() {
    for raw in [
        "128",
        "0.5",
        "27.0000000000000001",
        "9007199254740993",
        "1e+400",
    ] {
        let body = format!(r#"{{"count":{raw}}}"#);
        let value = parse::<Value>(body.as_bytes()).unwrap();
        assert_eq!(to_vec(&value).unwrap(), body.as_bytes());
        assert_eq!(to_string(&value).unwrap(), body);
    }
}

#[test]
fn literal_number_marker_objects_keep_their_json_type() {
    for key in [
        "$serde_json::private::Number",
        r"\u0024serde_json::private::Number",
        r"$serde_json::private::Num\u0062er",
    ] {
        for member in [r#""27""#, r#""not a number""#, "27", "null", "[]", "{}"] {
            let body = format!(r#"{{"{key}":{member}}}"#);
            for value in [
                parse::<Value>(body.as_bytes()).unwrap(),
                parse_str::<Value>(&body).unwrap(),
            ] {
                let object = value.as_object().expect("literal object remains an object");
                assert_eq!(object.len(), 1);
                assert_eq!(object["$serde_json::private::Number"].to_string(), member);
                let expected = format!(r#"{{"$serde_json::private::Number":{member}}}"#);
                assert_eq!(to_string(&value).unwrap(), expected);
                assert_eq!(to_vec(&value).unwrap(), expected.as_bytes());
            }
        }
    }
}

#[test]
fn nested_marker_objects_and_exact_numbers_remain_distinct() {
    let body = br#"{"items":[{"$serde_json::private::Number":"27","other":true},27.0000000000000001,9007199254740993,1e+400,{"nested":{"\u0024serde_json::private::Number":"27"}}]}"#;
    let value = parse::<Value>(body).unwrap();
    assert!(value["items"][0].is_object());
    assert_eq!(value["items"][0]["other"], true);
    assert_eq!(value["items"][1].to_string(), "27.0000000000000001");
    assert_eq!(value["items"][2].to_string(), "9007199254740993");
    assert_eq!(value["items"][3].to_string(), "1e+400");
    assert!(value["items"][4]["nested"].is_object());
    let wire = to_vec(&value).unwrap();
    assert_eq!(parse::<Value>(&wire).unwrap(), value);
}

#[test]
fn exact_parser_rejects_malformed_documents_and_validates_without_dom() {
    for body in [
        "",
        "{",
        r#"{"$serde_json::private::Number":"27"} false"#,
        r#"{"$serde_json::private::Number":"27",}"#,
        "[1,]",
        "[01]",
        r#"{"x":"\uD800"}"#,
    ] {
        assert!(parse::<Value>(body.as_bytes()).is_err(), "{body}");
    }
    let body = br#"{"\u0024serde_json::private::Number":"27","x":1e+400}"#;
    assert!(parse::<serde::de::IgnoredAny>(body).is_ok());
    assert!(parse::<serde::de::IgnoredAny>(b"[1,]").is_err());
}

#[test]
fn unique_key_validation_honors_the_document_nesting_limit() {
    let nested =
        |depth: usize, leaf: &str| format!("{}{}{}", "[".repeat(depth), leaf, "]".repeat(depth));
    for leaf in [r#"{"a":1}"#, r#"{"a":1e400}"#] {
        let within = nested(super::MAX_JSON_DEPTH - 1, leaf);
        assert!(super::validate_unique_json(within.as_bytes()).is_ok());
    }
    let duplicate = nested(super::MAX_JSON_DEPTH - 1, r#"{"a":1,"\u0061":2}"#);
    assert!(super::validate_unique_json(duplicate.as_bytes()).is_err());
    let excessive = nested(super::MAX_JSON_DEPTH, r#"{"a":1}"#);
    assert!(super::validate_unique_json(excessive.as_bytes()).is_err());
    let trailing = nested(super::MAX_JSON_DEPTH, "0") + " true";
    assert!(super::validate_unique_json(trailing.as_bytes()).is_err());
}

/// The one-pass exact reader answers every document exactly as the contract's container-by-
/// container reader does: the same value (numbers by lexeme, marker keys literal, last duplicate
/// wins, member order) or a refusal for both.
#[test]
fn the_one_pass_reader_matches_the_contract_reader() {
    let deep = |depth: usize| format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
    let deep_object = |depth: usize| format!("{}1{}", r#"{"k":"#.repeat(depth), "}".repeat(depth));
    let mut docs: Vec<Vec<u8>> = [
        r#"{"a":1,"b":[1,2.5,-0,1e+400,18446744073709551617,-9223372036854775809],"c":{"d":null}}"#,
        r#"{"x":1,"x":{"y":2},"x":[3]}"#,
        r#"{"z":1,"a":2,"m":3}"#,
        r#"{"$serde_json::private::Number":"12"}"#,
        r#"{"$serde_json::private::Number":12,"other":true}"#,
        r#"{"$serde_json::private::Number":"12"}"#,
        r#"[{"$serde_json::private::Number":"1"},{"n":0.1}]"#,
        r#""a string with \"escapes\" é 😀""#,
        "18446744073709551617",
        "-0",
        "0.000",
        " true ",
        "null",
        "[]",
        "{}",
        r#"{"k\n":"v\t","":""}"#,
        r#"{"a":1,}"#,
        r#"[1,]"#,
        r#"{"a":1} trailing"#,
        r#"{"a":01}"#,
        r#""\ud800""#,
        r#"{"a":"unterminated"#,
        "",
        "   ",
        "{\"a\":\"\u{1}\"}",
        "nul",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    for depth in [1, 2, 64, 126, 127, 128, 129] {
        docs.push(deep(depth).into_bytes());
        docs.push(deep_object(depth).into_bytes());
    }
    docs.push(b"{\"a\":\"\xff\"}".to_vec());
    let golden =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/tests/proto/golden");
    for entry in std::fs::read_dir(golden).expect("the golden corpus is readable") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|e| e == "json") {
            docs.push(std::fs::read(path).expect("a golden reads"));
        }
    }
    let sdk_preserves_marker =
        busbar_plugin_sdk::spans::parse_value(br#"{"$serde_json::private::Number":"1"}"#)
            .is_ok_and(|v| v.is_object());
    for doc in &docs {
        let ours = parse::<Value>(doc);
        if !sdk_preserves_marker
            && doc
                .windows(b"$serde_json::private::Number".len())
                .any(|w| w == b"$serde_json::private::Number")
        {
            assert!(ours.is_ok(), "{}", String::from_utf8_lossy(doc));
            continue;
        }
        let theirs = if exceeds_max_depth(doc, MAX_JSON_DEPTH) {
            Err(())
        } else {
            busbar_plugin_sdk::spans::parse_value(doc).map_err(|_| ())
        };
        match (&ours, &theirs) {
            (Ok(a), Ok(b)) => {
                assert_eq!(
                    Some(a),
                    crate::codec::json::from_contract(b).as_ref(),
                    "{}",
                    String::from_utf8_lossy(doc)
                );
                assert_eq!(
                    to_vec(a).unwrap(),
                    busbar_plugin_sdk::json::to_vec(b).unwrap(),
                    "{}",
                    String::from_utf8_lossy(doc)
                );
            }
            (Err(_), Err(())) => {}
            _ => panic!(
                "the readers disagree on {}: ours {:?}, contract {:?}",
                String::from_utf8_lossy(doc),
                ours.is_ok(),
                theirs.is_ok()
            ),
        }
    }
}

/// The duplicate-key check reads past its inline key slots into its ordered set unchanged.
#[test]
fn duplicate_keys_are_found_inline_and_past_the_inline_slots() {
    let wide = |dup: bool| {
        let mut members: Vec<String> = (0..40).map(|i| format!(r#""k{i}":{i}"#)).collect();
        if dup {
            members.push(r#""k3":0"#.to_string());
        }
        format!("{{{}}}", members.join(","))
    };
    assert!(validate_unique_json(wide(false).as_bytes()).is_ok());
    assert!(validate_unique_json(wide(true).as_bytes()).is_err());
    assert!(validate_unique_json(br#"{"a":1,"b":2,"a":3}"#).is_err());
    assert!(validate_unique_json(br#"{"a":1,"a":3}"#).is_err());
    assert!(validate_unique_json(br#"{"a":{"a":1},"b":[{"a":1,"b":2}]}"#).is_ok());
    assert!(validate_unique_json(br#"{"n":1.5,"m":1e400}"#).is_ok());
}

#[test]
fn parse_err_log_renders_the_same_log_text() {
    assert_eq!(parse_err_log(0).to_string(), "invalid JSON (0 bytes)");
    assert_eq!(parse_err_log(4096).to_string(), "invalid JSON (4096 bytes)");
}

/// 1.5.5 wrote every translated body with each object's members in key order (its `serde_json`
/// maps were sorted). A crate linked beside the plane can switch `serde_json` to insertion-ordered
/// maps (`preserve_order`, unified across the binary); the seam must write key order regardless.
#[test]
fn objects_serialize_in_key_order_whatever_order_they_were_built_in() {
    let one = |item: Value| Value::from(vec![item]);
    let mut inner = Map::new();
    inner.insert("type".to_owned(), Value::from("text"));
    inner.insert("text".to_owned(), Value::from("ping"));
    let mut message = Map::new();
    message.insert("role".to_owned(), Value::from("user"));
    message.insert("content".to_owned(), one(Value::from(inner)));
    let mut body = Map::new();
    body.insert("messages".to_owned(), one(Value::from(message)));
    body.insert("max_tokens".to_owned(), Value::from(4096));
    body.insert("stream".to_owned(), Value::from(false));
    body.insert("model".to_owned(), Value::from("m-cap"));
    let body = Value::from(body);
    let expected = r#"{"max_tokens":4096,"messages":[{"content":[{"text":"ping","type":"text"}],"role":"user"}],"model":"m-cap","stream":false}"#;
    assert_eq!(to_string(&body).unwrap(), expected);
    assert_eq!(to_vec(&body).unwrap(), expected.as_bytes());
    let exact =
        parse::<Value>(br#"{"z":27.0000000000000001,"a":{"y":1e+400,"b":[{"d":1,"c":2}]}}"#)
            .unwrap();
    assert_eq!(
        to_string(&exact).unwrap(),
        r#"{"a":{"b":[{"c":2,"d":1}],"y":1e+400},"z":27.0000000000000001}"#
    );
}
