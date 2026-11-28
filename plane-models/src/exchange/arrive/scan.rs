// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! SR5: the arrival's validating span scan. It accepts exactly the documents the DOM read
//! (`codec::json::legacy::parse::<Value>`, serde_json 1.0.151 with `arbitrary_precision`, its
//! recursion limit lifted within [`MAX_JSON_DEPTH`]) accepts, without building a tree, and reads the
//! few top-level members the door decides on where they lie.
//!
//! The DOM read refuses, and so does [`valid`]: bytes that are not UTF-8; anything outside RFC 8259's
//! grammar as serde_json reads it (whitespace is space, tab, line feed and carriage return only; no
//! trailing comma, no leading zero, no `+`, `.5`, `1.`, `1e`, `NaN`, no comments, no BOM, a key that is
//! not a string, trailing bytes after the value); a raw control byte (below 0x20) in a string; an
//! escape other than `\" \\ \/ \b \f \n \r \t \uXXXX`; a `\u` trailing surrogate alone, or a leading
//! surrogate not followed at once by `\u` and a trailing surrogate; and nesting deeper than
//! [`MAX_JSON_DEPTH`] containers. Numbers are accepted at any magnitude (their lexemes are kept),
//! duplicate member names are accepted (the last wins).
//!
//! The scan allocates nothing.

use busbar_plugin_sdk::spans::{self, MAX_JSON_DEPTH};
use serde_json::{Map, Value};

/// Whether `b` is one JSON document the DOM read accepts.
#[must_use]
pub fn valid(b: &[u8]) -> bool {
    // Outside strings every accepted byte is ASCII, and a string's raw runs are split only at ASCII
    // bytes, so the document's runs are UTF-8 exactly when the whole buffer is.
    std::str::from_utf8(b).is_ok() && grammar(b).is_some()
}

/// `i` moved past the JSON whitespace at it.
#[inline]
fn ws(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    i
}

/// The four hex digits at `i` as one UTF-16 unit.
#[inline]
fn hex4(b: &[u8], i: usize) -> Option<u16> {
    let digits = b.get(i..i + 4)?;
    let mut n: u16 = 0;
    for d in digits {
        let v = match d {
            b'0'..=b'9' => d - b'0',
            b'a'..=b'f' => d - b'a' + 10,
            b'A'..=b'F' => d - b'A' + 10,
            _ => return None,
        };
        n = (n << 4) | u16::from(v);
    }
    Some(n)
}

/// One past the string whose opening quote is at `i`, the string as a `String` reads it.
fn string(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    loop {
        match *b.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => {
                i += 1;
                match *b.get(i)? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 1,
                    b'u' => {
                        let n = hex4(b, i + 1)?;
                        i += 5;
                        if (0xDC00..=0xDFFF).contains(&n) {
                            return None;
                        }
                        if (0xD800..=0xDBFF).contains(&n) {
                            if b.get(i) != Some(&b'\\') || b.get(i + 1) != Some(&b'u') {
                                return None;
                            }
                            let low = hex4(b, i + 2)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return None;
                            }
                            i += 6;
                        }
                    }
                    _ => return None,
                }
            }
            c if c < 0x20 => return None,
            _ => i += 1,
        }
    }
}

/// One past the digits at `i` (none is allowed).
#[inline]
fn digits(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b'0'..=b'9')) {
        i += 1;
    }
    i
}

/// One past the number that starts at `i`.
fn number(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match *b.get(i)? {
        b'0' => {
            i += 1;
            if matches!(b.get(i), Some(b'0'..=b'9')) {
                return None;
            }
        }
        b'1'..=b'9' => i = digits(b, i + 1),
        _ => return None,
    }
    if b.get(i) == Some(&b'.') {
        let after = digits(b, i + 1);
        if after == i + 1 {
            return None;
        }
        i = after;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let after = digits(b, i);
        if after == i {
            return None;
        }
        i = after;
    }
    Some(i)
}

/// One past `word` at `i`.
#[inline]
fn literal(b: &[u8], i: usize, word: &[u8]) -> Option<usize> {
    (b.get(i..i + word.len())? == word).then_some(i + word.len())
}

/// One past a key and its colon at `i` (whitespace before the key already passed), whitespace after
/// the colon passed.
fn key_colon(b: &[u8], i: usize) -> Option<usize> {
    let i = ws(b, string(b, i)?);
    (b.get(i) == Some(&b':')).then(|| ws(b, i + 1))
}

/// The grammar walk: `Some` when the whole of `b` is one value and whitespace. Iterative; the open
/// containers are a bit stack (set: object), never deeper than [`MAX_JSON_DEPTH`].
fn grammar(b: &[u8]) -> Option<()> {
    const _: () = assert!(MAX_JSON_DEPTH <= 128);
    let mut objects: u128 = 0;
    let mut depth: usize = 0;
    let mut i = ws(b, 0);
    loop {
        // A value starts at `i`.
        match *b.get(i)? {
            open @ (b'{' | b'[') => {
                if depth == MAX_JSON_DEPTH {
                    return None;
                }
                let object = open == b'{';
                if object {
                    objects |= 1u128 << depth;
                } else {
                    objects &= !(1u128 << depth);
                }
                depth += 1;
                i = ws(b, i + 1);
                let close = if object { b'}' } else { b']' };
                if b.get(i) == Some(&close) {
                    depth -= 1;
                    i += 1;
                } else if object {
                    i = key_colon(b, i)?;
                    continue;
                } else {
                    continue;
                }
            }
            b'"' => i = string(b, i)?,
            b't' => i = literal(b, i, b"true")?,
            b'f' => i = literal(b, i, b"false")?,
            b'n' => i = literal(b, i, b"null")?,
            b'-' | b'0'..=b'9' => i = number(b, i)?,
            _ => return None,
        }
        // A value ended at `i`: close containers until another value is due.
        loop {
            i = ws(b, i);
            if depth == 0 {
                return (i == b.len()).then_some(());
            }
            let object = objects & (1u128 << (depth - 1)) != 0;
            match *b.get(i)? {
                b',' => {
                    i = ws(b, i + 1);
                    if object {
                        i = key_colon(b, i)?;
                    }
                    break;
                }
                b'}' if object => {
                    depth -= 1;
                    i += 1;
                }
                b']' if !object => {
                    depth -= 1;
                    i += 1;
                }
                _ => return None,
            }
        }
    }
}

/// What the door reads off a validated body's top level, by the DOM's rules (a member's name
/// compared decoded, the last of a repeated name winning).
#[derive(Clone, Debug, Default)]
pub struct Head {
    /// The body is an object.
    pub object: bool,
    /// The last `model` member: `Some(Some(name))` a string, `Some(None)` another value.
    pub model: Option<Option<String>>,
    /// The members the stream intent reads (`stream`, `stream_options`), as an object holding only
    /// them; `None` when the body is not an object. A handler's `wants_stream` and the usage opt-in
    /// read the same answers off it as off the whole tree.
    pub intent: Option<Value>,
}

/// The members a handler's stream intent reads ([`crate::exchange::attempt::stream_intent`]).
const INTENT: [&str; 2] = ["stream", "stream_options"];

/// Read the [`Head`] of a body [`valid`] accepted: one pass over its top-level members.
#[must_use]
pub fn head(b: &[u8]) -> Head {
    let mut model = None;
    let mut intent = Map::new();
    let object = spans::scan(b, 0, |m| {
        let value = &b[m.value_start..m.value_end];
        if m.is("model") {
            model = Some(if value.first() == Some(&b'"') {
                // The body is valid, so the string reads; its escapes decode as the tree's did.
                serde_json::from_slice::<String>(value).ok()
            } else {
                None
            });
        } else if let Some(name) = INTENT.iter().find(|n| m.is(n)) {
            if let Ok(v) = crate::codec::json::legacy::parse::<Value>(value) {
                intent.insert((*name).to_owned(), v);
            }
        }
    })
    .is_some();
    Head {
        object,
        model,
        intent: object.then_some(Value::Object(intent)),
    }
}
