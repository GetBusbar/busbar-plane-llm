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

use busbar_plugin_sdk::spans::MAX_JSON_DEPTH;

use crate::codec::ir::prompt_cache::{BREAKPOINT, OPTIONS, RETENTION};

/// One top-level object member recorded during the arrival's validating scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopMember {
    /// Byte offset of the key's opening `"`.
    pub key_start: usize,
    /// Byte offset one past the key's closing `"`.
    pub key_end: usize,
    /// Byte offset of the first byte of the member's value.
    pub value_start: usize,
    /// Byte offset one past the last byte of the member's value.
    pub value_end: usize,
}

impl TopMember {
    /// The member's raw JSON key including its surrounding quotes.
    #[must_use]
    pub fn raw_key<'a>(&self, b: &'a [u8]) -> &'a [u8] {
        &b[self.key_start..self.key_end]
    }

    /// Whether the member's decoded name equals `expected` (plain keys compare directly with no
    /// allocation; escaped keys decode once).
    #[must_use]
    pub fn is(&self, b: &[u8], expected: &str) -> bool {
        let raw = self.raw_key(b);
        let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or_default();
        if inner.contains(&b'\\') {
            serde_json::from_slice::<String>(raw).is_ok_and(|key| key == expected)
        } else {
            inner == expected.as_bytes()
        }
    }
}

/// Top-level member spans and cache-control presence recorded in one pass during validation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanIndex {
    /// Exact `(start, end)` bounds of the single validated JSON value (whitespace trimmed).
    pub span: (usize, usize),
    /// Whether the root JSON value is an object.
    pub object: bool,
    /// Every top-level object member, in wire order.
    pub members: Vec<TopMember>,
    /// True when any object key at any depth carries an escape or spells a prompt-cache control.
    pub may_carry_cache_controls: bool,
}

/// Whether `b` is one JSON document the DOM read accepts.
#[must_use]
pub fn valid(b: &[u8]) -> bool {
    valid_span(b).is_some()
}

/// Validate `b` as one JSON document the DOM read accepts, returning the exact `(start, end)`
/// byte span of the value (outer JSON whitespace excluded).
#[must_use]
pub fn valid_span(b: &[u8]) -> Option<(usize, usize)> {
    // Outside strings every accepted byte is ASCII, and a string's raw runs are split only at ASCII
    // bytes, so the document's runs are UTF-8 exactly when the whole buffer is.
    if std::str::from_utf8(b).is_err() {
        return None;
    }
    grammar_with::<false>(b, None)
}

/// Validate `b` as one JSON document and record its top-level object member spans and prompt-cache
/// key presence in the same single pass.
#[must_use]
pub fn validate_and_index(b: &[u8]) -> Option<ScanIndex> {
    if std::str::from_utf8(b).is_err() {
        return None;
    }
    let mut index = ScanIndex::default();
    let span = grammar_with::<true>(b, Some(&mut index))?;
    index.span = span;
    Some(index)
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

/// One past a key and its colon at `i` (whitespace before the key already passed), returning the
/// key bounds and the byte offset of the value (whitespace after the colon passed).
#[inline]
fn key_colon_tracked<const INDEX: bool>(
    b: &[u8],
    i: usize,
    may_cache: &mut bool,
) -> Option<(usize, usize, usize)> {
    let key_start = i;
    let key_end = string(b, i)?;
    if INDEX && !*may_cache {
        let inner = &b[key_start + 1..key_end - 1];
        if inner == OPTIONS.as_bytes()
            || inner == BREAKPOINT.as_bytes()
            || inner == RETENTION.as_bytes()
            || inner.contains(&b'\\')
        {
            *may_cache = true;
        }
    }
    let colon = ws(b, key_end);
    (b.get(colon) == Some(&b':')).then(|| (key_start, key_end, ws(b, colon + 1)))
}

/// Record one finished top-level member if `pending_key` and `out` are present.
#[inline]
fn record_top_member(
    out: &mut Option<&mut ScanIndex>,
    pending_key: &mut Option<(usize, usize)>,
    value_start: usize,
    value_end: usize,
) {
    if let (Some((key_start, key_end)), Some(index)) = (pending_key.take(), out.as_deref_mut()) {
        index.members.push(TopMember {
            key_start,
            key_end,
            value_start,
            value_end,
        });
    }
}

/// The grammar walk: `Some((start, end))` when the whole of `b` is one value and whitespace.
/// Iterative; the open containers are a bit stack (set: object), never deeper than
/// [`MAX_JSON_DEPTH`]. When `INDEX` is true, top-level object members and cache-control key
/// presence are recorded into `out` in the same pass.
fn grammar_with<const INDEX: bool>(
    b: &[u8],
    mut out: Option<&mut ScanIndex>,
) -> Option<(usize, usize)> {
    const _: () = assert!(MAX_JSON_DEPTH <= 128);
    let mut objects: u128 = 0;
    let mut depth: usize = 0;
    let start = ws(b, 0);
    let mut i = start;
    let mut pending_key: Option<(usize, usize)> = None;
    let mut pending_val_start: usize = 0;
    let mut may_cache = false;
    loop {
        // A value starts at `i`.
        match *b.get(i)? {
            open @ (b'{' | b'[') => {
                if depth == MAX_JSON_DEPTH {
                    return None;
                }
                let object = open == b'{';
                if INDEX && depth == 0 && object {
                    if let Some(index) = out.as_deref_mut() {
                        index.object = true;
                    }
                }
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
                    let (ks, ke, vs) = key_colon_tracked::<INDEX>(b, i, &mut may_cache)?;
                    if INDEX && depth == 1 {
                        pending_key = Some((ks, ke));
                        pending_val_start = vs;
                    }
                    i = vs;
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
        let mut end = i;
        if INDEX && depth == 1 {
            record_top_member(&mut out, &mut pending_key, pending_val_start, i);
        }
        loop {
            i = ws(b, i);
            if depth == 0 {
                if i != b.len() {
                    return None;
                }
                if INDEX {
                    if let Some(index) = out.as_deref_mut() {
                        index.may_carry_cache_controls = may_cache;
                    }
                }
                return Some((start, end));
            }
            let object = objects & (1u128 << (depth - 1)) != 0;
            match *b.get(i)? {
                b',' => {
                    i = ws(b, i + 1);
                    if object {
                        let (ks, ke, vs) = key_colon_tracked::<INDEX>(b, i, &mut may_cache)?;
                        if INDEX && depth == 1 {
                            pending_key = Some((ks, ke));
                            pending_val_start = vs;
                        }
                        i = vs;
                    }
                    break;
                }
                b'}' if object => {
                    depth -= 1;
                    i += 1;
                    end = i;
                    if INDEX && depth == 1 {
                        record_top_member(&mut out, &mut pending_key, pending_val_start, i);
                    }
                }
                b']' if !object => {
                    depth -= 1;
                    i += 1;
                    end = i;
                    if INDEX && depth == 1 {
                        record_top_member(&mut out, &mut pending_key, pending_val_start, i);
                    }
                }
                _ => return None,
            }
        }
    }
}

/// Read the last `model` member directly from an already-indexed document without re-scanning.
#[must_use]
pub fn model_from_index(b: &[u8], index: &ScanIndex) -> Option<Option<String>> {
    let mut model = None;
    for m in &index.members {
        if m.is(b, "model") {
            let value = &b[m.value_start..m.value_end];
            model = Some(if value.first() == Some(&b'"') {
                serde_json::from_slice::<String>(value).ok()
            } else {
                None
            });
        }
    }
    model
}
