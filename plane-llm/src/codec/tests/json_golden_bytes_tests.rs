// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! BYTE GOLDENS FOR THE SEAM (DES-PLANE-JSON r3 §4.1): what `json::parse` accepts and refuses at the depth
//! boundary, what `to_vec` writes for number lexemes, key order, duplicates, non-finite floats, and what a
//! `Value` answers on a missing index. Written against the library in use today and asserted as literals, so the
//! swap to the facade (and the repin) has to reproduce them byte for byte.

use super::*;

fn nested(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn a_value_read_accepts_depth_127_and_128_and_refuses_129() {
    assert!(parse::<Value>(nested(127).as_bytes()).is_ok());
    assert!(parse::<Value>(nested(128).as_bytes()).is_ok());
    assert!(parse::<Value>(nested(129).as_bytes()).is_err());
    assert!(parse::<Value>(nested(10_000).as_bytes()).is_err());
}

/// The seam's own bound (`MAX_JSON_DEPTH`, 128) is the only depth limit: serde_json skips an ignored value without its
/// recursion limit, so a validity read accepts what a `Value` read accepts.
#[test]
fn a_validity_read_accepts_depth_127_and_128_and_refuses_129() {
    assert!(parse::<serde::de::IgnoredAny>(nested(127).as_bytes()).is_ok());
    assert!(parse::<serde::de::IgnoredAny>(nested(128).as_bytes()).is_ok());
    assert!(parse::<serde::de::IgnoredAny>(nested(129).as_bytes()).is_err());
}

/// What the seam writes back for each number lexeme today (serde_json 1.0.151, `arbitrary_precision`): digits are kept,
/// an exponent is written lower-case with its sign (`1e2` -> `1e+2`, `1E5` -> `1e+5`) and an integer minus zero loses its
/// sign (`-0` -> `0`). These three are the lexemes the facade switch (busbar-plane-llm#13) must keep as written; the
/// hand-off tests below hold that open defect.
#[test]
fn number_lexemes_are_written_back_as_the_seam_writes_them_today() {
    for (lexeme, written) in [
        ("1.0", "1.0"),
        ("1e2", "1e+2"),
        ("100e-2", "100e-2"),
        ("-0", "0"),
        ("-0.0", "-0.0"),
        ("1e+400", "1e+400"),
        ("1E5", "1e+5"),
        ("0.1000000000000000000001", "0.1000000000000000000001"),
        ("9007199254740993", "9007199254740993"),
        ("18446744073709551615", "18446744073709551615"),
        ("18446744073709551616", "18446744073709551616"),
        ("-9223372036854775809", "-9223372036854775809"),
    ] {
        let body = format!(r#"{{"n":{lexeme}}}"#);
        let want = format!(r#"{{"n":{written}}}"#);
        let value = parse::<Value>(body.as_bytes()).expect("reads");
        assert_eq!(to_vec(&value).expect("writes"), want.as_bytes(), "{lexeme}");
        assert_eq!(to_string(&value).expect("writes"), want, "{lexeme}");
    }
}

#[test]
fn members_are_written_in_key_order_at_every_depth() {
    let value = parse::<Value>(br#"{"b":1,"a":{"d":1,"c":[{"z":1,"y":2}]},"B":0}"#).expect("reads");
    assert_eq!(
        to_string(&value).expect("writes"),
        r#"{"B":0,"a":{"c":[{"y":2,"z":1}],"d":1},"b":1}"#
    );
}

#[test]
fn an_edited_object_is_still_written_in_key_order() {
    let mut value = parse::<Value>(br#"{"m":1,"c":2}"#).expect("reads");
    value
        .as_object_mut()
        .expect("an object")
        .insert("a".to_owned(), Value::Null);
    assert_eq!(
        to_string(&value).expect("writes"),
        r#"{"a":null,"c":2,"m":1}"#
    );
}

#[test]
fn the_last_of_duplicate_members_is_the_one_kept() {
    let value = parse::<Value>(br#"{"a":1,"b":0,"a":2}"#).expect("reads");
    assert_eq!(to_string(&value).expect("writes"), r#"{"a":2,"b":0}"#);
}

#[test]
fn a_non_finite_float_is_written_as_null() {
    let value = serde_json::json!({"x": f64::NAN, "y": f64::INFINITY});
    assert_eq!(to_string(&value).expect("writes"), r#"{"x":null,"y":null}"#);
}

#[test]
fn lone_surrogates_are_refused_and_a_pair_is_read() {
    assert!(parse::<Value>(br#"{"x":"\ud800"}"#).is_err());
    assert!(parse::<Value>(br#"{"x":"\udc00"}"#).is_err());
    let text = format!("{{\"x\":\"{b}ud83d{b}ude00\"}}", b = char::from(92));
    let pair = parse::<Value>(text.as_bytes()).expect("a pair is one scalar");
    assert_eq!(pair["x"].as_str(), Some("\u{1F600}"));
}

#[test]
fn indexing_a_value_answers_null_on_a_miss() {
    let value = parse::<Value>(br#"{"a":[1],"s":"x"}"#).expect("reads");
    assert!(value["missing"].is_null());
    assert!(value["a"][5].is_null());
    assert!(value["s"]["k"].is_null());
    assert!(value["a"]["k"].is_null());
    assert!(parse::<Value>(b"[1]").expect("reads")["k"].is_null());
}

/// The hand-off to core's facade-typed IR seam (`to_contract`, `from_contract`) writes the same bytes
/// the plane writes, both ways: number lexemes, key order at every depth, escapes. The flip (DES-PLANE-JSON
/// r3 §4.3) deletes the write-and-reparse; these bytes must not move when it does.
#[test]
fn the_contract_hand_off_keeps_the_bytes_both_ways() {
    let lexemes = [
        "1.0",
        "1e2",
        "100e-2",
        "-0",
        "1e+400",
        "9007199254740993",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775809",
    ];
    let mut bodies: Vec<String> = lexemes
        .iter()
        .map(|lexeme| format!(r#"{{"n":{lexeme}}}"#))
        .collect();
    bodies.push(r#"{"B":0,"a":{"c":[{"y":2,"z":1}],"d":1},"b":[true,null,"x"]}"#.to_owned());
    bodies.push(format!(
        "{{\"s\":\"a{b}\"b{b}{b}c{b}n{b}u0001\"}}",
        b = char::from(92)
    ));
    for body in &bodies {
        let plane = parse::<Value>(body.as_bytes()).expect("reads");
        let contract = to_contract(&plane).expect("crosses to the contract");
        assert_eq!(
            busbar_contract::json::to_vec(&contract).expect("the contract writes"),
            body.as_bytes(),
            "plane to contract: {body}"
        );
        let back = from_contract(&contract).expect("crosses back");
        assert_eq!(
            to_vec(&back).expect("writes"),
            body.as_bytes(),
            "contract to plane: {body}"
        );
    }
}

/// REVIEW-A B1: the duplicate-name check refuses the 128th container, as serde_json's recursion
/// limit does today; the flip keeps it with the plane's own bound.
#[test]
fn the_duplicate_name_check_accepts_depth_127_and_refuses_128_and_beyond() {
    assert!(validate_unique_json(nested(127).as_bytes()).is_ok());
    assert!(validate_unique_json(nested(128).as_bytes()).is_err());
    assert!(validate_unique_json(nested(129).as_bytes()).is_err());
    let objects = format!("{}{{\"a\":1}}{}", "[".repeat(126), "]".repeat(126));
    assert!(validate_unique_json(objects.as_bytes()).is_ok());
    let objects = format!("{}{{\"a\":1}}{}", "[".repeat(127), "]".repeat(127));
    assert!(validate_unique_json(objects.as_bytes()).is_err());
}

/// REVIEW-B B2: a stream aborts on a frame the duplicate-name check refuses as data (a repeated
/// name) and relays one it refuses for its form (not JSON, not UTF-8, too deep).
#[test]
fn the_duplicate_name_check_tells_a_repeated_name_from_a_malformed_frame() {
    let refused = |frame: &[u8]| validate_unique_json(frame).expect_err("refused");
    assert!(refused(br#"{"type":"a","type":"b"}"#).is_data());
    assert!(refused(br#"{"x":{"k":1,"k":2}}"#).is_data());
    assert!(!refused(b"{\"type\":\"\xff\"}").is_data());
    assert!(!refused(nested(128).as_bytes()).is_data());
    assert!(!refused(br#"{"type":}"#).is_data());
    assert!(!refused(br#"{"type":"a"} x"#).is_data());
    assert!(!refused(br#"{"type":"#).is_data());
}
