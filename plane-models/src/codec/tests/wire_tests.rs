// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `codec::wire` (design step W0): reading a document where it lies, writing one in key order, and
//! pass-through JSON as canonical text. The goldens are the oracle for the spelling: every one is
//! in the plane's own spelling already, so re-spelling it must give it back byte for byte.

use crate::codec::json::{self, Extra, RawJson};
use crate::codec::wire::read::Refused;
use crate::codec::wire::{
    self, doc, document, put_bool, put_embedded, put_f64, put_i64, put_lexeme, put_null, put_num,
    put_str, put_text, put_u64, respell, Arr, Canon, Clash, Json, Kind, NumOut, Obj, Raw, Scratch,
};
use busbar_plugin_sdk::spans::scan;

fn goldens() -> Vec<(String, Vec<u8>)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/tests/proto/golden");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("the golden directory is readable") {
        let path = entry.expect("an entry").path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let name = path
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .into_owned();
            found.push((name, std::fs::read(&path).expect("a golden is readable")));
        }
    }
    found.sort();
    found
}

fn spelled(value: Raw<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    assert!(respell(value, &mut out, &mut Scratch::default()));
    out
}

/// The same value in another spelling: members reversed, spaces and newlines everywhere, and every
/// name written twice (a junk value first, the real one last, which is the one a tree kept).
fn scramble(value: &[u8], out: &mut Vec<u8>) {
    match value.first() {
        Some(b'{') => {
            let mut members = Vec::new();
            scan(value, 0, |m| {
                members.push((m.raw_key, &value[m.value_start..m.value_end]));
            })
            .expect("an object");
            out.extend_from_slice(b"{ \n");
            for (at, (key, member)) in members.iter().rev().enumerate() {
                if at > 0 {
                    out.extend_from_slice(b" ,\n  ");
                }
                out.extend_from_slice(key);
                out.extend_from_slice(b" : false ,\n  ");
                out.extend_from_slice(key);
                out.extend_from_slice(b" :  ");
                scramble(member, out);
            }
            out.extend_from_slice(b" \n}");
        }
        Some(b'[') => {
            out.extend_from_slice(b"[ ");
            for (at, elem) in wire::doc(std::str::from_utf8(value).expect("utf-8"))
                .elems()
                .enumerate()
            {
                if at > 0 {
                    out.extend_from_slice(b" , \n");
                }
                scramble(elem.bytes(), out);
            }
            out.extend_from_slice(b" ]");
        }
        _ => out.extend_from_slice(value),
    }
}

#[test]
fn every_golden_respells_to_itself_byte_for_byte() {
    let all = goldens();
    assert_eq!(all.len(), 118, "the corpus is the 118 translate goldens");
    for (name, bytes) in &all {
        let document = document(bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(spelled(document), document.bytes(), "{name}");
    }
}

#[test]
fn a_shuffled_pretty_duplicate_keyed_copy_of_ten_goldens_respells_to_the_golden() {
    let all = goldens();
    let mut checked = 0;
    for (name, bytes) in all.iter().step_by(11) {
        let golden = document(bytes).expect("a golden");
        let mut copy = Vec::new();
        scramble(golden.bytes(), &mut copy);
        assert_ne!(
            copy,
            golden.bytes(),
            "{name}: the copy is spelled differently"
        );
        let again = document(&copy).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(spelled(again), golden.bytes(), "{name}");
        checked += 1;
    }
    assert!(checked >= 10, "{checked} goldens scrambled");
}

#[test]
fn the_lexemes_of_the_seam_number_test_survive_respell() {
    let text = r#"{ "z" : -0, "n":1e2 , "e":1E5, "f":1.50, "big":123456789012345678901234567890 }"#;
    assert_eq!(
        spelled(doc(text)),
        br#"{"big":123456789012345678901234567890,"e":1E5,"f":1.50,"n":1e2,"z":-0}"#
    );
}

#[test]
fn respell_keeps_the_last_of_a_repeated_name_and_re_escapes_strings() {
    let text = "{\"b\":1,\"a\":\"x\\/y\\u00e9\",\"b\":2}";
    assert_eq!(spelled(doc(text)), "{\"a\":\"x/yé\",\"b\":2}".as_bytes());
}

#[test]
fn respell_appends_and_truncates_to_the_entry_length_when_it_fails() {
    let mut scratch = Scratch::default();
    let mut out = b"keep:".to_vec();
    assert!(respell(doc("[1,{\"a\":2}]"), &mut out, &mut scratch));
    assert_eq!(out, b"keep:[1,{\"a\":2}]");
    // A span cut short (not a document: what `document` would have refused).
    let broken = Raw::new(b"{\"a\":");
    assert!(!respell(broken, &mut out, &mut scratch));
    assert_eq!(out, b"keep:[1,{\"a\":2}]");
}

#[test]
fn numbers_read_as_the_type_the_tree_read_them() {
    let read = |text: &str| doc(text).as_u64();
    assert_eq!(read("-0"), Some(0));
    assert_eq!(read("7"), Some(7));
    assert_eq!(read("1.0"), None);
    assert_eq!(read("1e2"), None);
    assert_eq!(read("-1"), None);
    assert_eq!(read("18446744073709551615"), Some(u64::MAX));
    assert_eq!(read("18446744073709551616"), None);
    assert_eq!(doc("-0").as_i64(), Some(0));
    assert_eq!(doc("-5").as_i64(), Some(-5));
    assert_eq!(doc("1.0").as_i64(), None);
    assert_eq!(doc("1e2").as_f64(), Some(100.0));
    assert_eq!(doc("1.5").as_f64(), Some(1.5));
    assert_eq!(doc("1e400").as_f64(), None, "not finite");
    assert_eq!(doc("\"1\"").as_u64(), None);
    assert_eq!(doc("1e2").num().map(|n| n.lexeme()), Some("1e2"));
}

#[test]
fn a_document_is_checked_for_utf8_then_depth_then_json() {
    let nested = |depth: usize| {
        let mut text = "[".repeat(depth);
        text.push_str(&"]".repeat(depth));
        text
    };
    assert!(document(nested(128).as_bytes()).is_ok());
    assert_eq!(
        document(nested(129).as_bytes()).err(),
        Some(Refused::TooDeep)
    );
    assert_eq!(document(&[b'"', 0xff, b'"']).err(), Some(Refused::NotUtf8));
    assert_eq!(document(b"{\"a\":").err(), Some(Refused::NotJson));
    assert_eq!(document(b"1 2").err(), Some(Refused::NotJson));
    assert_eq!(document(b"").err(), Some(Refused::NotJson));
    assert_eq!(
        document(b" \n {\"a\" : 1} \n").expect("one value").bytes(),
        b"{\"a\" : 1}"
    );
}

#[test]
fn members_are_read_where_they_lie() {
    let text = r#"{"a":1,"b":{"c":[10,20,{"d":"é"}]},"a":2,"s":"hi\n","n":null,"t":true}"#;
    let root = doc(text);
    assert_eq!(root.kind(), Kind::Object);
    assert_eq!(
        root.member("a").and_then(Raw::as_u64),
        Some(2),
        "the last of a repeat"
    );
    assert!(root.member("zz").is_none());
    let [a, s, none] = root.pick(["a", "s", "zz"]);
    assert_eq!(a.and_then(Raw::as_u64), Some(2));
    assert!(s.and_then(Raw::str).is_some_and(|s| s.is("hi\n")));
    assert!(none.is_none());
    let c = root.at(&["b", "c"]).expect("a path");
    assert_eq!(c.elems().count(), 3);
    let d = c
        .elems()
        .nth(2)
        .and_then(|e| e.member("d"))
        .and_then(Raw::str);
    assert!(d.is_some_and(|d| d.is("é")));
    assert!(root.member("n").is_some_and(Raw::is_null));
    assert_eq!(root.member("t").and_then(Raw::as_bool), Some(true));
    assert_eq!(
        doc("[1,2]").member("a").map(Raw::bytes),
        None,
        "not an object"
    );
    assert_eq!(doc("{}").elems().count(), 0, "not an array");
    assert_eq!(doc("[]").elems().count(), 0);
    assert_eq!(doc("[ 1 , [2] ,\"x\" ]").elems().count(), 3);
}

#[test]
fn each_member_walks_what_a_tree_held_in_name_order() {
    let root = doc(r#"{"b":1,"a":2,"b":3,"c":{"z":1,"y":2}}"#);
    let mut seen = Vec::new();
    let mut scratch = Scratch::default();
    assert!(root.each_member(&mut scratch, |key, value, _| {
        seen.push((
            key.plain().expect("plain").to_owned(),
            value.bytes().to_vec(),
        ));
        true
    }));
    let want: [(&str, &[u8]); 3] = [("a", b"2"), ("b", b"3"), ("c", br#"{"z":1,"y":2}"#)];
    assert_eq!(seen.len(), 3);
    for (got, want) in seen.iter().zip(want) {
        assert_eq!((got.0.as_str(), got.1.as_slice()), want);
    }
    // Stopping, and a value that is no object, both answer false.
    let mut count = 0;
    assert!(!root.each_member(&mut scratch, |_, _, _| {
        count += 1;
        false
    }));
    assert_eq!(count, 1);
    assert!(!doc("[1]").each_member(&mut scratch, |_, _, _| true));
    // A nested walk reuses the scratch.
    let mut inner = 0;
    root.each_member(&mut scratch, |_, value, sc| {
        value.each_member(sc, |_, _, _| {
            inner += 1;
            true
        });
        true
    });
    assert_eq!(inner, 2);
}

#[test]
fn same_is_one_tree_value() {
    let one = |a: &str, b: &str| doc(a).same(doc(b));
    assert!(one(
        r#"{"a":1,"b":[1,2]}"#,
        r#"{ "b" : [1,2], "a":0, "a":1 }"#
    ));
    assert!(one("1e2", "1e+2"));
    assert!(one(r#""é""#, r#""é""#));
    assert!(!one("1.5", "1.50"));
    assert!(!one(r#"{"a":1}"#, r#"{"a":1,"b":2}"#));
    assert!(!one("[1,2]", "[2,1]"));
    assert!(!one("1", "\"1\""));
}

#[test]
fn strings_compare_and_decode_without_a_tree() {
    let text = doc(r#""aé🦀b\n\"\\""#).str().expect("a string");
    assert!(text.is("aé🦀b\n\"\\"));
    assert!(!text.is("aé"));
    assert!(text.starts_with("aé🦀"));
    assert!(!text.starts_with("aé🦀bc"));
    assert!(text.plain().is_none());
    assert_eq!(text.decode(), "aé🦀b\n\"\\");
    let mut into = String::from(">");
    text.decode_into(&mut into);
    assert_eq!(into, ">aé🦀b\n\"\\");
    let plain = doc(r#""plain é""#).str().expect("a string");
    assert_eq!(plain.plain(), Some("plain é"));
    let mut more = String::new();
    plain.decode_into(&mut more);
    assert_eq!(more, "plain é");
    assert!(doc(r#""""#).str().expect("a string").is_empty());
    assert!(!plain.is_empty());
    assert_eq!(plain.cmp_str("plain"), std::cmp::Ordering::Greater);
    assert_eq!(plain.cmp_str("plain é"), std::cmp::Ordering::Equal);
    assert_eq!(plain.cmp_str("q"), std::cmp::Ordering::Less);
    // A lone surrogate reads as the replacement character, as the tree read it.
    assert!(doc(r#""\ud800""#).str().expect("a string").is("\u{fffd}"));
}

#[test]
fn scalars_are_written_as_the_tree_wrote_them() {
    let mut out = Vec::new();
    put_str(&mut out, "a\"b\\c\n\u{1}é/");
    assert_eq!(out, "\"a\\\"b\\\\c\\n\\u0001é/\"".as_bytes());
    out.clear();
    put_text(&mut out, doc(r#""é\/x""#).str().expect("a string"));
    assert_eq!(out, "\"é/x\"".as_bytes());
    out.clear();
    put_u64(&mut out, u64::MAX);
    out.push(b' ');
    put_i64(&mut out, i64::MIN);
    out.push(b' ');
    put_bool(&mut out, true);
    out.push(b' ');
    put_null(&mut out);
    out.push(b' ');
    put_lexeme(&mut out, doc("-0").num().expect("a number"));
    assert_eq!(
        out,
        format!("{} {} true null -0", u64::MAX, i64::MIN).as_bytes()
    );
    out.clear();
    put_f64(&mut out, 1.5);
    out.push(b' ');
    put_f64(&mut out, f64::NAN);
    out.push(b' ');
    put_f64(&mut out, f64::INFINITY);
    assert_eq!(out, b"1.5 null null");
    out.clear();
    put_embedded(&mut out, Canon::from_canonical(br#"{"a":"x\y"}"#));
    assert_eq!(out, br#""{\"a\":\"x\\y\"}""#);
}

#[test]
fn a_decided_number_displays_the_text_put_num_writes() {
    let count = busbar_plugin_sdk::count::Count::parse("27.5").expect("a count");
    for number in [
        NumOut::U64(7),
        NumOut::I64(-7),
        NumOut::F64(0.25),
        NumOut::F64(f64::NAN),
        NumOut::Count(count),
        NumOut::Null,
    ] {
        let mut out = Vec::new();
        put_num(&mut out, number);
        assert_eq!(number.to_string().as_bytes(), out, "{number:?}");
    }
}

#[test]
fn an_object_writes_its_members_in_key_order_and_nests() {
    let mut out = Vec::new();
    let mut obj = Obj::open(&mut out);
    obj.str("a", "x");
    obj.u64("b", 1);
    obj.i64("c", -1);
    obj.f64("d", 0.5);
    obj.bool("e", false);
    obj.null("f");
    obj.num("g", NumOut::U64(9));
    obj.canon("h", Canon::from_canonical(br#"{"k":[1]}"#));
    obj.embedded("i", Canon::from_canonical(br#"{"k":1}"#));
    obj.text("j", doc(r#""tA""#).str().expect("a string"));
    {
        let mut inner = obj.obj("k").expect("a nested object");
        inner.u64("x", 1);
        let mut list = inner.arr("y").expect("a nested array");
        list.u64(1);
        list.str("two");
        list.obj().close();
        list.arr().close();
        list.canon(Canon::from_canonical(b"null"));
        assert!(!list.is_empty());
        list.close();
        inner.close();
    }
    obj.close();
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        concat!(
            r#"{"a":"x","b":1,"c":-1,"d":0.5,"e":false,"f":null,"g":9,"h":{"k":[1]},"#,
            r#""i":"{\"k\":1}","j":"tA","k":{"x":1,"y":[1,"two",{},[],null]}}"#
        )
    );
}

#[test]
fn an_empty_array_is_taken_back() {
    let mut out = Vec::new();
    let mut obj = Obj::open(&mut out);
    obj.u64("a", 1);
    let mark = obj.mark();
    let list = obj.arr("b").expect("an array");
    assert!(list.is_empty());
    list.close();
    obj.undo(mark);
    obj.u64("c", 3);
    obj.close();
    assert_eq!(out, br#"{"a":1,"c":3}"#);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "out of key order")]
fn a_member_out_of_key_order_panics_in_tests() {
    let mut out = Vec::new();
    let mut obj = Obj::open(&mut out);
    obj.u64("b", 1);
    obj.u64("a", 2);
}

fn over(rest: &str, skip: &[&str], clash: Clash, fixed: &[(&str, u64)]) -> String {
    let mut out = Vec::new();
    let mut obj = Obj::open_over(
        &mut out,
        Canon::from_canonical(rest.as_bytes()),
        skip,
        clash,
    );
    for (key, value) in fixed {
        obj.u64(key, *value);
    }
    obj.close();
    String::from_utf8(out).expect("utf-8")
}

#[test]
fn an_object_over_a_pass_through_object_interleaves_in_name_order() {
    let rest = r#"{"b":2,"d":4,"model":"x"}"#;
    let fixed = [("a", 1), ("d", 40), ("e", 5)];
    assert_eq!(
        over(rest, &[], Clash::RestWins, &fixed),
        r#"{"a":1,"b":2,"d":4,"e":5,"model":"x"}"#
    );
    assert_eq!(
        over(rest, &[], Clash::FixedWins, &fixed),
        r#"{"a":1,"b":2,"d":40,"e":5,"model":"x"}"#
    );
    assert_eq!(
        over(rest, &["b", "model"], Clash::RestWins, &fixed),
        r#"{"a":1,"d":4,"e":5}"#
    );
    assert_eq!(
        over(rest, &["d"], Clash::RestWins, &fixed),
        r#"{"a":1,"b":2,"d":40,"e":5,"model":"x"}"#,
        "a skipped name is the writer's"
    );
    assert_eq!(over(rest, &[], Clash::RestWins, &[]), rest);
    assert_eq!(over("{}", &[], Clash::RestWins, &[("a", 1)]), r#"{"a":1}"#);
}

#[test]
fn undo_gives_back_the_pass_through_members_it_wrote() {
    let mut out = Vec::new();
    let rest = Canon::from_canonical(br#"{"a":0,"c":3}"#);
    let mut obj = Obj::open_over(&mut out, rest, &[], Clash::RestWins);
    let mark = obj.mark();
    let list = obj.arr("b").expect("an array");
    list.close();
    obj.undo(mark);
    obj.str("z", "q");
    obj.close();
    assert_eq!(out, br#"{"a":0,"c":3,"z":"q"}"#);
}

#[test]
fn an_object_over_the_irs_unknown_members_reads_them_in_order() {
    let mut extra = Extra::new();
    extra.insert("zz".into(), RawJson::from_tree(&json::Value::from(1_u64)));
    extra.insert(
        "model".into(),
        RawJson::capture_embedded(
            doc(r#""\"m\"""#).str().expect("a string"),
            &mut Scratch::default(),
        )
        .expect("an embedded document"),
    );
    let mut out = Vec::new();
    let mut obj = Obj::open_over_extra(&mut out, &extra, &["zz"], Clash::RestWins);
    obj.u64("a", 1);
    obj.close();
    assert_eq!(out, br#"{"a":1,"model":"m"}"#);
}

#[test]
fn an_array_writes_commas_between_elements_only() {
    let mut out = Vec::new();
    let mut arr = Arr::open(&mut out);
    assert!(arr.is_empty());
    arr.u64(1);
    arr.str("x");
    arr.close();
    assert_eq!(out, br#"[1,"x"]"#);
}

#[test]
fn pass_through_json_is_captured_once_and_copied() {
    let mut scratch = Scratch::default();
    let raw =
        RawJson::capture(doc(r#"{ "z":-0, "n":1e2, "a":[1.50] }"#), &mut scratch).expect("a value");
    assert_eq!(raw.canon().bytes(), br#"{"a":[1.50],"n":1e2,"z":-0}"#);
    assert_eq!(
        raw.canon().raw().member("n").map(Raw::bytes),
        Some(b"1e2".as_slice())
    );
    assert_eq!(raw.canon().members().count(), 3);
    assert_eq!(
        raw.canon().raw().member("z").map(Raw::bytes),
        Some(b"-0".as_slice())
    );
    let names: Vec<_> = raw
        .canon()
        .members()
        .map(|(name, _)| name.bytes().to_vec())
        .collect();
    assert_eq!(
        names,
        [b"\"a\"".to_vec(), b"\"n\"".to_vec(), b"\"z\"".to_vec()]
    );
    assert_eq!(
        raw.canon()
            .raw()
            .member("a")
            .expect("array")
            .elems()
            .count(),
        1
    );
    assert_eq!(RawJson::null().canon().bytes(), b"null");
    assert_eq!(RawJson::empty_object().canon().bytes(), b"{}");
}

#[test]
fn json_inside_a_string_is_decoded_checked_and_captured() {
    let mut scratch = Scratch::default();
    let arguments = doc(r#""{\"z\":-0,\"n\":1e2}""#).str().expect("a string");
    let raw = RawJson::capture_embedded(arguments, &mut scratch).expect("one document");
    assert_eq!(raw.canon().bytes(), br#"{"n":1e2,"z":-0}"#);
    let mut out = Vec::new();
    Obj::open(&mut out).embedded("arguments", raw.canon());
    let not_json = doc(r#""{\"z\":""#).str().expect("a string");
    assert!(RawJson::capture_embedded(not_json, &mut scratch).is_none());
    let two = doc(r#""1 2""#).str().expect("a string");
    assert!(RawJson::capture_embedded(two, &mut scratch).is_none());
}

#[test]
fn a_tree_goes_to_pass_through_text_and_back() {
    let tree = json::parse::<json::Value>(br#"{"b":1e2,"a":[true,null,"x"]}"#).expect("a tree");
    let raw = RawJson::from_tree(&tree);
    assert_eq!(raw.canon().bytes(), br#"{"a":[true,null,"x"],"b":1e+2}"#);
    assert!(raw == tree);
    assert_eq!(RawJson::from(tree.clone()), raw);
    assert_eq!(raw.to_tree(), tree);
}

/// One reader for a span, the plane's tree and the shared tree.
fn probe<'a, J: Json<'a>>(value: J) -> (usize, bool, Option<u64>, Kind, Option<String>) {
    let list = value.member("list");
    (
        list.map_or(0, |l| l.elems().count()),
        value.member("s").is_some_and(|s| s.text_is("x\ny")),
        value.member("n").and_then(Json::as_u64),
        value.member("flag").map_or(Kind::Null, Json::kind),
        value
            .member("s")
            .and_then(Json::text)
            .map(std::borrow::Cow::into_owned),
    )
}

#[test]
fn one_helper_reads_a_span_the_plane_tree_and_the_shared_tree() {
    let text = r#"{"list":[1,2,3],"s":"x\ny","n":7,"flag":true}"#;
    let want = (3, true, Some(7), Kind::Bool, Some("x\ny".to_owned()));
    assert_eq!(probe(doc(text)), want);
    let tree = json::parse::<json::Value>(text.as_bytes()).expect("a tree");
    assert_eq!(probe(&tree), want);
    let shared: serde_json::Value = serde_json::from_str(text).expect("a tree");
    assert_eq!(probe(&shared), want);
}

#[test]
fn the_bridges_put_a_span_in_and_a_shared_tree_out() {
    use crate::codec::json::legacy;
    let tree = legacy::tree(doc(r#"{"x":[1.5],"a":null}"#));
    assert_eq!(tree, serde_json::json!({"x": [1.5], "a": null}));
    let mut out = Vec::new();
    legacy::put(Some(&mut out), &serde_json::json!({"b": 1, "a": 2}));
    legacy::put(None, &serde_json::json!({"never": true}));
    assert_eq!(out, br#"{"a":2,"b":1}"#);
    let extra = serde_json::json!({"m": 1, "a": 0});
    let extra = extra.as_object().expect("an object");
    let mut scratch = Scratch::default();
    let extra: json::Extra = extra
        .iter()
        .map(|(k, v)| {
            (
                std::borrow::Cow::Owned(k.clone()),
                legacy::raw(v, &mut scratch),
            )
        })
        .collect();
    let mut body = Vec::new();
    let mut obj = Obj::open_over_extra(&mut body, &extra, &["a"], Clash::RestWins);
    obj.str("k", "v");
    obj.close();
    assert_eq!(body, br#"{"k":"v","m":1}"#);
}

#[test]
fn doc_panics_on_a_refused_document() {
    let result = std::panic::catch_unwind(|| doc("{"));
    assert!(result.is_err());
}

#[test]
fn the_module_names_no_other_json_library() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/ir/wire");
    let needle = ["serde", "_json::"].concat();
    for file in ["mod.rs", "read.rs", "write.rs", "canon.rs"] {
        let text = std::fs::read_to_string(dir.join(file)).expect("a source file");
        assert!(!text.contains(&needle), "{file} names {needle}");
    }
    let _ = wire::doc("1");
}

#[test]
fn a_nested_object_can_open_over_a_pass_through_object() {
    let mut out = Vec::new();
    let mut obj = Obj::open(&mut out);
    obj.u64("a", 1);
    let base = Canon::from_canonical(br#"{"keep":true,"temperature":1.50,"top":9}"#);
    {
        let mut inner = obj
            .obj_over("generationConfig", base, &["top"], Clash::FixedWins)
            .expect("a nested object");
        inner.f64("temperature", 0.5);
        inner.close();
    }
    obj.close();
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        r#"{"a":1,"generationConfig":{"keep":true,"temperature":0.5}}"#
    );
}

mod carry_sink {
    use crate::codec::carry::{
        row, write_fields_into, Carried, CarrySink, Egress, Field, Slot, Table, ValueCodec,
    };
    use crate::codec::ir::{IrRequest, IrServiceTier};

    const GROUP: &[Field] = &[
        row(&["metadata"], Slot::Metadata, ValueCodec::Plain),
        row(&["tier"], Slot::ServiceTier, ValueCodec::Plain),
        row(&["text", "verbosity"], Slot::Verbosity, ValueCodec::Plain),
        row(&["temperature"], Slot::Temperature, ValueCodec::Plain)
            .clamp(0.0, 1.0, "clamped", false),
        row(&["seed"], Slot::Seed, ValueCodec::Plain),
        row(&["n"], Slot::N, ValueCodec::Plain),
        row(&["stop"], Slot::Stop, ValueCodec::Plain).cap(2, "test"),
        row(&["store"], Slot::Store, ValueCodec::Plain),
    ];
    const TABLE: Table = &[GROUP];

    /// What a dialect's record is told, as text.
    #[derive(Default)]
    struct Told(Vec<String>);

    impl CarrySink for Told {
        fn put(&mut self, path: &[&'static str], value: Carried<'_>) -> bool {
            let text = match value {
                Carried::Bool(b) => format!("{b}"),
                Carried::U64(n) => format!("{n}"),
                Carried::I64(n) => format!("{n}"),
                Carried::F64(n) => format!("{n}"),
                Carried::Str(s) => s.to_owned(),
                Carried::Strs(items) => items.join("|"),
                Carried::Pairs(pairs) => pairs
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&"),
                Carried::Hook(_) => "hook".to_owned(),
            };
            self.0.push(format!("{}:{text}", path.join(".")));
            true
        }
    }

    #[test]
    fn the_write_walk_hands_each_carried_value_to_the_record_in_table_order() {
        let mut req = IrRequest {
            metadata: Some(vec![("a".into(), "1".into())]),
            ..IrRequest::default()
        };
        req.service_tier = Some(IrServiceTier::Auto);
        req.temperature = Some(1.5);
        req.seed = Some(-7);
        req.n = Some(3);
        req.stop = vec!["x".into(), "y".into(), "z".into()];
        req.store = Some(true);
        let mut told = Told::default();
        write_fields_into(TABLE, &req, Egress::default(), &mut told);
        assert_eq!(
            told.0,
            [
                "metadata:a=1",
                "tier:auto",
                "temperature:1",
                "seed:-7",
                "n:3",
                "stop:x|y",
                "store:true"
            ]
        );
    }

    #[test]
    fn an_empty_request_tells_the_record_nothing() {
        let mut told = Told::default();
        write_fields_into(TABLE, &IrRequest::default(), Egress::default(), &mut told);
        assert!(told.0.is_empty());
    }
}

#[test]
fn a_usage_count_out_is_the_number_its_tree_form_writes() {
    use crate::codec::ir::IrUsage;
    let usage = IrUsage::default();
    assert_eq!(usage.wire_count_out("input", 5), NumOut::U64(5));
    assert_eq!(usage.wire_count("input", 5), serde_json::json!(5));
    assert_eq!(usage.wire_total_out(&["input"], 9), NumOut::U64(9));
    assert_eq!(usage.wire_total(&["input"], 9), serde_json::json!(9));
}
