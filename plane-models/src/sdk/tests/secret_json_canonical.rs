// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! An invocation's arguments are held as one canonical text (DES-SONIC-WIPE r3 §3.1, §7.3):
//! compact, object keys in byte order, the last of duplicate keys kept, numbers verbatim, and the
//! writer's escapes. That is the text an invocation is screened, counted and sent as, so it must
//! stay what it was: each literal below is the text today's reader and writer produce.

#![forbid(unsafe_code)]

use crate::sdk::ir::facts::IrFacts as _;
use crate::sdk::ir::invoke::InvokeReq;
use crate::sdk::secret_json::{JsonView, SecretJson};
use busbar_plugin_sdk::secure::SecureVec;

/// `(input, canonical text)`.
const CORPUS: &[(&str, &str)] = &[
    // Keys in byte order, at every depth.
    (
        r#"{"b":1,"a":{"d":[],"c":{}}}"#,
        r#"{"a":{"c":{},"d":[]},"b":1}"#,
    ),
    (
        r#"{"a":1,"é":2,"z":3,"A":4}"#,
        r#"{"A":4,"a":1,"z":3,"é":2}"#,
    ),
    // The last of duplicate keys, at every depth.
    (r#"{"a":1,"b":2,"a":3}"#, r#"{"a":3,"b":2}"#),
    (
        r#"{"o":{"x":1,"x":{"y":2}},"o2":[{"k":1,"k":2}]}"#,
        r#"{"o":{"x":{"y":2}},"o2":[{"k":2}]}"#,
    ),
    // Whitespace dropped; nested arrays.
    (
        r#" [ 1 , [ 2 , [ 3 , [ ] ] ] , { } ] "#,
        r#"[1,[2,[3,[]]],{}]"#,
    ),
    (
        r#"[true,false,null,"",{"":0}]"#,
        r#"[true,false,null,"",{"":0}]"#,
    ),
    // Numbers verbatim.
    (
        r#"[-0,1e400,18446744073709551617,-18446744073709551617,1.5]"#,
        r#"[-0,1e400,18446744073709551617,-18446744073709551617,1.5]"#,
    ),
    // Escapes: quote and backslash kept, solidus unescaped, control characters as the writer
    // spells them.
    (r#""\"\\\/""#, r#""\"\\/""#),
    (
        r#""\u0000\u0001\u0002\u0003\u0004\u0005\u0006\u0007\u0008\u0009\u000A\u000B\u000C\u000D\u000E\u000F\u0010\u0011\u0012\u0013\u0014\u0015\u0016\u0017\u0018\u0019\u001A\u001B\u001C\u001D\u001E\u001F""#,
        r#""\u0000\u0001\u0002\u0003\u0004\u0005\u0006\u0007\b\t\n\u000b\f\r\u000e\u000f\u0010\u0011\u0012\u0013\u0014\u0015\u0016\u0017\u0018\u0019\u001a\u001b\u001c\u001d\u001e\u001f""#,
    ),
    (r#""\b\f\n\r\t""#, r#""\b\f\n\r\t""#),
    // Non-ASCII: an escape becomes raw UTF-8 (a surrogate pair one character); raw stays raw.
    (r#""\u00e9\ud83d\ude00""#, "\"é😀\""),
    ("\"é😀\"", "\"é😀\""),
];

/// The arguments `input` reads as.
fn arguments(input: &str) -> SecretJson {
    SecretJson::from_secure(SecureVec::from(input.as_bytes())).expect("a valid corpus document")
}

/// The canonical text of `input`.
fn canonical(input: &str) -> String {
    arguments(input).as_json().to_owned()
}

#[test]
fn canonical_text_is_compact_key_ordered_and_keeps_the_last_duplicate() {
    for (input, expected) in CORPUS {
        assert_eq!(canonical(input), *expected, "{input}");
    }
}

/// Two documents of one canonical text are equal, however deep a member overridden on the way was.
#[test]
fn documents_of_one_canonical_text_are_equal() {
    assert_eq!(arguments(r#"{"a":[[1]],"a":1}"#), arguments(r#"{"a":1}"#));
    assert_ne!(arguments(r#"{"a":1}"#), arguments(r#"{"a":2}"#));
}

#[test]
fn an_invocation_is_screened_and_counted_over_its_canonical_text() {
    for (input, expected) in CORPUS {
        let request = InvokeReq {
            tool: "corpus".to_owned(),
            arguments: arguments(input),
            extra: Default::default(),
        };
        let items = request.content();
        assert_eq!(items[0].screenable_text(), *expected, "{input}");
        assert_eq!(
            request.shape().text_chars,
            expected.chars().count(),
            "{input}"
        );
    }
}

/// A view borrows every string; one handed over as an owned copy (here by a deserializer that
/// owns its text) is refused, never kept.
#[test]
fn a_view_refuses_strings_handed_over_owned() {
    use serde::de::value::{Error, StrDeserializer, StringDeserializer};
    use serde::de::{Deserialize as _, IntoDeserializer as _};
    let owned: StringDeserializer<Error> = String::from("an owned copy").into_deserializer();
    assert!(JsonView::deserialize(owned).is_err());
    let transient: StrDeserializer<'_, Error> = "a transient copy".into_deserializer();
    assert!(JsonView::deserialize(transient).is_err());
}

/// A deeply nested duplicate branch overwritten by a shallow scalar still traversed all 128 stack
/// frames during parsing, so `SecretJson` must size its stack wipe from the maximum raw parse
/// depth visited rather than the post-dedup surviving depth.
#[test]
fn overwritten_deep_duplicate_retains_max_raw_parse_depth_for_stack_wipe() {
    let mut deep = String::from(r#"{"x":"#);
    // Outer object is depth 1; add 127 nested arrays for total raw depth 128.
    for _ in 0..127 {
        deep.push('[');
    }
    deep.push_str(r#""secret-value""#);
    for _ in 0..127 {
        deep.push(']');
    }
    deep.push_str(r#","x":0}"#);

    let held = SecretJson::from_secure(SecureVec::from(deep.as_bytes()))
        .expect("128-deep document with overwritten duplicate is valid");
    assert_eq!(held.as_json(), r#"{"x":0}"#);
    assert_eq!(
        held.wipe_depth(),
        128,
        "wipe depth must reflect max raw parse depth visited, not post-dedup depth"
    );
}
