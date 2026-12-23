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
    const EMPTY: Self = Self {
        key_start: 0,
        key_end: 0,
        value_start: 0,
        value_end: 0,
    };

    /// The member's raw JSON key including its surrounding quotes.
    #[must_use]
    pub fn raw_key<'a>(&self, b: &'a [u8]) -> &'a [u8] {
        &b[self.key_start..self.key_end]
    }

    /// Whether the member's decoded name equals `expected` (plain keys compare directly with no
    /// allocation; escaped keys compare decoded bytes without allocating).
    #[must_use]
    pub fn is(&self, b: &[u8], expected: &str) -> bool {
        raw_key_is(self.raw_key(b), expected)
    }
}

const INLINE_TOP_MEMBERS: usize = 16;

/// Stack-backed list of top-level JSON object members (zero heap allocation up to 16 members).
#[derive(Clone, Debug)]
pub struct TopMembers {
    len: u8,
    inline: [TopMember; INLINE_TOP_MEMBERS],
    heap: Option<Vec<TopMember>>,
}

impl Default for TopMembers {
    fn default() -> Self {
        Self {
            len: 0,
            inline: [TopMember::EMPTY; INLINE_TOP_MEMBERS],
            heap: None,
        }
    }
}

impl PartialEq for TopMembers {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for TopMembers {}

impl TopMembers {
    /// Borrow all recorded top-level members in wire order.
    #[must_use]
    pub fn as_slice(&self) -> &[TopMember] {
        match &self.heap {
            Some(vec) => vec.as_slice(),
            None => &self.inline[..usize::from(self.len)],
        }
    }

    /// Append one top-level member, spilling to the heap only past 16 members.
    #[inline]
    pub fn push(&mut self, member: TopMember) {
        if let Some(vec) = &mut self.heap {
            vec.push(member);
            return;
        }
        let len = usize::from(self.len);
        if len < INLINE_TOP_MEMBERS {
            self.inline[len] = member;
            self.len += 1;
        } else {
            let heap = self.heap.insert(Vec::with_capacity(INLINE_TOP_MEMBERS * 2));
            heap.extend_from_slice(&self.inline);
            heap.push(member);
        }
    }
}

impl core::ops::Deref for TopMembers {
    type Target = [TopMember];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a TopMembers {
    type Item = &'a TopMember;
    type IntoIter = core::slice::Iter<'a, TopMember>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Top-level member spans, cache-control presence, and L17-04 object-key uniqueness recorded in
/// one pass during validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanIndex {
    /// Exact `(start, end)` bounds of the single validated JSON value (whitespace trimmed).
    pub span: (usize, usize),
    /// Whether the root JSON value is an object.
    pub object: bool,
    /// Every top-level object member, in wire order.
    pub members: TopMembers,
    /// True when any object key at any depth carries an escape or spells a prompt-cache control.
    pub may_carry_cache_controls: bool,
    /// True when every JSON object at every depth (up to `MAX_JSON_DEPTH`) has unique decoded keys.
    pub unique_keys: bool,
}

impl Default for ScanIndex {
    fn default() -> Self {
        Self {
            span: (0, 0),
            object: false,
            members: TopMembers::default(),
            may_carry_cache_controls: false,
            unique_keys: true,
        }
    }
}

/// Single-pass validation and metadata capture for a same-dialect OpenAI Chat JSON request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenAiRequestScan {
    /// Exact `(start, end)` bounds of the single validated JSON value (whitespace trimmed).
    pub span: (usize, usize),
    /// Whether the root JSON value is an object.
    pub object: bool,
    /// Unquoted `(start, end)` byte span of the last top-level `"model"` string value when plain
    /// (no escape sequences) and non-empty. `None` if absent, non-string, escaped, or empty.
    pub plain_model: Option<(usize, usize)>,
    /// True when every top-level `"stream"` member is absent, `false`, or `null`.
    pub non_streaming: bool,
    /// True when any top-level key starts with `__busbar_` or contains an escape sequence.
    pub may_have_router_shim: bool,
    /// True when any object key at any depth carries an escape or spells a prompt-cache control.
    pub may_carry_cache_controls: bool,
    /// True when every JSON object at every depth (up to `MAX_JSON_DEPTH`) has unique decoded keys.
    pub unique_keys: bool,
}

impl Default for OpenAiRequestScan {
    fn default() -> Self {
        Self {
            span: (0, 0),
            object: false,
            plain_model: None,
            non_streaming: true,
            may_have_router_shim: false,
            may_carry_cache_controls: false,
            unique_keys: true,
        }
    }
}

/// Top-level `choices[0].message` shape and `usage` spans captured in the same single pass as
/// JSON validation, allocating nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenAiResponseScan {
    /// Whether the root JSON value is an object.
    pub object: bool,
    /// Whether the last top-level `"choices"` is an array whose element 0 is an object whose
    /// last `"message"` member is an object.
    pub choices_has_valid_message: bool,
    /// Span of the last `"content"` member in `choices[0].message` when it is a non-empty array.
    pub choice0_content_arr: Option<(usize, usize)>,
    /// Span of the last `"tool_calls"` member in `choices[0].message` when it is a non-empty array.
    pub choice0_tool_calls_arr: Option<(usize, usize)>,
    /// Exact `(start, end)` span of the last top-level `"usage"` member value, if present.
    pub usage: Option<(usize, usize)>,
    /// Whether the last top-level `"usage"` member is a JSON object.
    pub usage_is_object: bool,
    /// Value span of the last `"prompt_tokens"` member inside the last `"usage"` object.
    pub prompt_tokens: Option<(usize, usize)>,
    /// Value span of the last `"completion_tokens"` member inside the last `"usage"` object.
    pub completion_tokens: Option<(usize, usize)>,
    /// Value span of the last `"total_tokens"` member inside the last `"usage"` object.
    pub total_tokens: Option<(usize, usize)>,
    /// Value span of the last `"cached_tokens"` member inside the last `"prompt_tokens_details"` object.
    pub cached_tokens: Option<(usize, usize)>,
    /// Value span of the last `"cache_write_tokens"` member inside the last `"prompt_tokens_details"` object.
    pub cache_write_tokens: Option<(usize, usize)>,
    /// Whether the last `"prompt_tokens_details"` object contains a `"cache_write_tokens_details"` key.
    pub has_cache_write_details: bool,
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
    // Outside strings every accepted byte is ASCII, and `string` validates UTF-8 inline for every
    // non-ASCII run, so one pass validates both UTF-8 and RFC 8259 grammar.
    let mut none = NoTop;
    grammar_with::<false, false, false, true>(b, &mut none).ok()
}

/// Validate `b` as one JSON document for `wire::document` in a single pass, distinguishing
/// `NotUtf8`, `TooDeep`, and `NotJson` while keeping `IgnoredAny`'s compatibility surrogate
/// policy (escaped lone surrogates accepted and decoded as `U+FFFD` by `Unescaped`).
pub(super) fn document_span(b: &[u8]) -> Result<(usize, usize), super::read::Refused> {
    if core::str::from_utf8(b).is_err() {
        return Err(super::read::Refused::NotUtf8);
    }
    let mut none = NoTop;
    match grammar_with::<false, false, false, false>(b, &mut none) {
        Ok(span) => Ok(span),
        Err(ScanErr::TooDeep) => Err(super::read::Refused::TooDeep),
        Err(ScanErr::Syntax) => {
            if busbar_plugin_sdk::spans::exceeds_max_depth(b, MAX_JSON_DEPTH) {
                Err(super::read::Refused::TooDeep)
            } else {
                Err(super::read::Refused::NotJson)
            }
        }
    }
}

/// Validate `b` as one JSON document and record its top-level object member spans, prompt-cache
/// key presence, and L17-04 decoded-key uniqueness across all depths in the same single pass.
#[must_use]
pub fn validate_and_index(b: &[u8]) -> Option<ScanIndex> {
    let mut index = ScanIndex::default();
    let span = grammar_with::<true, true, true, true>(b, &mut index).ok()?;
    index.span = span;
    Some(index)
}

/// Single-pass validation + metadata capture for same-dialect OpenAI Chat requests, avoiding
/// `ScanIndex` (`TopMembers`) construction while preserving 100% RFC 8259, UTF-8, `MAX_JSON_DEPTH`,
/// prompt-cache detection, and L17-04 unique-key parity with [`validate_and_index`].
#[must_use]
pub fn validate_openai_request_fast(b: &[u8]) -> Option<OpenAiRequestScan> {
    let mut scan = OpenAiRequestScan::default();
    let span = grammar_with::<true, true, true, true>(b, &mut scan).ok()?;
    scan.span = span;
    Some(scan)
}

/// Validate `b` as one JSON document and capture `choices[0].message` shape plus `usage` field
/// spans in the same single pass, allocating nothing.
#[must_use]
pub fn validate_openai_response(b: &[u8]) -> Option<OpenAiResponseScan> {
    validate_openai_response_walk(b)
}

/// Whether every object of the one JSON document `b` names each member once, at any depth, read in
/// one pass; `None` when `b` is not a document the DOM read accepts (the caller's slower check then
/// says why).
#[must_use]
pub(crate) fn unique_keys(b: &[u8]) -> Option<bool> {
    let mut unique = UniqueKeys(true);
    let _ = grammar_with::<false, false, true, true>(b, &mut unique).ok()?;
    Some(unique.0)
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

/// SWAR mask with bit 7 set in every lane whose byte is `< 0x20`, `b'"'` (`0x22`), `b'\\'`
/// (`0x5C`), or non-ASCII (`>= 0x80`). For an 8-byte little-endian word, the lowest set bit is
/// guaranteed to sit in the exact lane of the first matching byte (`(mask.trailing_zeros() >> 3)`),
/// with zero false positives and zero false negatives on that lane.
#[inline]
const fn string_special_mask(w: u64) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let lt20 = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
    let q = w ^ 0x2222_2222_2222_2222;
    let quote = q.wrapping_sub(LO) & !q;
    let s = w ^ 0x5C5C_5C5C_5C5C_5C5C;
    let slash = s.wrapping_sub(LO) & !s;
    (w | lt20 | quote | slash) & HI
}

/// One past the string whose opening quote is at `i`, validating both RFC 3629 UTF-8 and JSON
/// string escapes in one pass (`STRICT_SURROGATES` true matches `String`, false matches
/// `IgnoredAny`).
fn string<const STRICT_SURROGATES: bool>(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    loop {
        let mut found_special = false;
        while let Some(chunk) = b.get(i..i + 16) {
            let w0 = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            let m0 = string_special_mask(w0);
            if m0 != 0 {
                i += (m0.trailing_zeros() >> 3) as usize;
                found_special = true;
                break;
            }
            let w1 = u64::from_le_bytes([
                chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14],
                chunk[15],
            ]);
            let m1 = string_special_mask(w1);
            if m1 != 0 {
                i += 8 + (m1.trailing_zeros() >> 3) as usize;
                found_special = true;
                break;
            }
            i += 16;
        }
        if !found_special {
            if let Some(chunk) = b.get(i..i + 8) {
                let w = u64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                let m = string_special_mask(w);
                if m != 0 {
                    i += (m.trailing_zeros() >> 3) as usize;
                } else {
                    i += 8;
                }
            }
        }
        match *b.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => {
                i += 1;
                match *b.get(i)? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 1,
                    b'u' => {
                        let n = hex4(b, i + 1)?;
                        i += 5;
                        if STRICT_SURROGATES {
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
                    }
                    _ => return None,
                }
            }
            0x00..=0x1F => return None,
            0x20..=0x7F => {
                i += 1;
                while let Some(&c) = b.get(i) {
                    if c == b'"' || c == b'\\' || !(0x20..0x80).contains(&c) {
                        break;
                    }
                    i += 1;
                }
            }
            0xC2..=0xDF => {
                let b1 = *b.get(i + 1)?;
                if (b1 & 0xC0) != 0x80 {
                    return None;
                }
                i += 2;
            }
            0xE0 => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                if !(0xA0..=0xBF).contains(&b1) || (b2 & 0xC0) != 0x80 {
                    return None;
                }
                i += 3;
            }
            0xE1..=0xEC | 0xEE..=0xEF => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 {
                    return None;
                }
                i += 3;
            }
            0xED => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                if !(0x80..=0x9F).contains(&b1) || (b2 & 0xC0) != 0x80 {
                    return None;
                }
                i += 3;
            }
            0xF0 => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                let b3 = *b.get(i + 3)?;
                if !(0x90..=0xBF).contains(&b1) || (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
                    return None;
                }
                i += 4;
            }
            0xF1..=0xF3 => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                let b3 = *b.get(i + 3)?;
                if (b1 & 0xC0) != 0x80 || (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
                    return None;
                }
                i += 4;
            }
            0xF4 => {
                let b1 = *b.get(i + 1)?;
                let b2 = *b.get(i + 2)?;
                let b3 = *b.get(i + 3)?;
                if !(0x80..=0x8F).contains(&b1) || (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
                    return None;
                }
                i += 4;
            }
            _ => return None,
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

/// Zero-cost sink for top-level member spans recorded during [`grammar_with`].
trait TopSink {
    fn set_object(&mut self);
    fn record_member(
        &mut self,
        b: &[u8],
        key_start: usize,
        key_end: usize,
        value_start: usize,
        value_end: usize,
    );
    fn set_may_cache(&mut self, may_cache: bool);
    fn set_unique_keys(&mut self, unique: bool);
}

struct NoTop;

impl TopSink for NoTop {
    #[inline]
    fn set_object(&mut self) {}
    #[inline]
    fn record_member(&mut self, _: &[u8], _: usize, _: usize, _: usize, _: usize) {}
    #[inline]
    fn set_may_cache(&mut self, _: bool) {}
    #[inline]
    fn set_unique_keys(&mut self, _: bool) {}
}

/// Only whether every object's member names are unique.
struct UniqueKeys(bool);

impl TopSink for UniqueKeys {
    #[inline]
    fn set_object(&mut self) {}
    #[inline]
    fn record_member(&mut self, _: &[u8], _: usize, _: usize, _: usize, _: usize) {}
    #[inline]
    fn set_may_cache(&mut self, _: bool) {}
    #[inline]
    fn set_unique_keys(&mut self, unique: bool) {
        self.0 = unique;
    }
}

impl TopSink for ScanIndex {
    #[inline]
    fn set_object(&mut self) {
        self.object = true;
    }

    #[inline]
    fn record_member(
        &mut self,
        _: &[u8],
        key_start: usize,
        key_end: usize,
        value_start: usize,
        value_end: usize,
    ) {
        self.members.push(TopMember {
            key_start,
            key_end,
            value_start,
            value_end,
        });
    }

    #[inline]
    fn set_may_cache(&mut self, may_cache: bool) {
        self.may_carry_cache_controls = may_cache;
    }

    #[inline]
    fn set_unique_keys(&mut self, unique: bool) {
        self.unique_keys = unique;
    }
}

impl TopSink for OpenAiRequestScan {
    #[inline]
    fn set_object(&mut self) {
        self.object = true;
    }

    #[inline]
    fn record_member(
        &mut self,
        b: &[u8],
        key_start: usize,
        key_end: usize,
        value_start: usize,
        value_end: usize,
    ) {
        let inner = &b[key_start + 1..key_end - 1];
        if inner.contains(&b'\\') {
            self.may_have_router_shim = true;
            return;
        }
        match inner {
            b"model" => {
                if value_end > value_start + 2
                    && b[value_start] == b'"'
                    && !b[value_start + 1..value_end - 1].contains(&b'\\')
                {
                    self.plain_model = Some((value_start + 1, value_end - 1));
                } else {
                    self.plain_model = None;
                }
            }
            b"stream" => {
                let val = &b[value_start..value_end];
                if val != b"false" && val != b"null" {
                    self.non_streaming = false;
                }
            }
            _ if inner.starts_with(b"__busbar_") => {
                self.may_have_router_shim = true;
            }
            _ => {}
        }
    }

    #[inline]
    fn set_may_cache(&mut self, may_cache: bool) {
        self.may_carry_cache_controls = may_cache;
    }

    #[inline]
    fn set_unique_keys(&mut self, unique: bool) {
        self.unique_keys = unique;
    }
}

/// Compare a validated JSON-quoted key against `expected` without allocating.
#[inline]
fn raw_key_is(raw: &[u8], expected: &str) -> bool {
    let inner = raw.get(1..raw.len().saturating_sub(1)).unwrap_or_default();
    if inner.contains(&b'\\') {
        super::read::Str::new(raw).is(expected)
    } else {
        inner == expected.as_bytes()
    }
}

const INLINE_UNIQUE_KEYS: usize = 16;
const SCRATCH_KEEP_SLOTS: usize = 1024;

#[derive(Clone, Copy)]
struct ObjFrame {
    key_base: usize,
    unescaped_base: usize,
    spill_base: usize,
    spill_idx: Option<usize>,
}

/// Thread-local scratch for fused L17-04 decoded-key uniqueness checks across nested JSON objects.
#[derive(Default)]
struct UniqueScratch {
    unescaped: Vec<u8>,
    keys: Vec<(bool, usize, usize)>,
    frames: Vec<ObjFrame>,
}

impl UniqueScratch {
    const fn new() -> Self {
        Self {
            unescaped: Vec::new(),
            keys: Vec::new(),
            frames: Vec::new(),
        }
    }
}

thread_local! {
    static UNIQUE_SCRATCH: std::cell::Cell<UniqueScratch> =
        const { std::cell::Cell::new(UniqueScratch::new()) };
}

struct UniqueGuard(UniqueScratch);

impl Drop for UniqueGuard {
    fn drop(&mut self) {
        super::stage::release_scratch_vec(&mut self.0.unescaped);
        self.0.keys.clear();
        if self.0.keys.capacity() > SCRATCH_KEEP_SLOTS {
            self.0.keys = Vec::new();
        }
        self.0.frames.clear();
        if self.0.frames.capacity() > SCRATCH_KEEP_SLOTS {
            self.0.frames = Vec::new();
        }
        let scratch = std::mem::replace(&mut self.0, UniqueScratch::new());
        let _ = UNIQUE_SCRATCH.try_with(|slot| slot.set(scratch));
    }
}

/// Decode a validated JSON string inner slice (which contains at least one `\`) into `out`,
/// including UTF-16 surrogate pairs.
fn unescape_validated_into(inner: &[u8], out: &mut Vec<u8>) {
    let mut i = 0usize;
    let mut run = 0usize;
    while i < inner.len() {
        if inner[i] != b'\\' {
            i += 1;
            continue;
        }
        if run < i {
            out.extend_from_slice(&inner[run..i]);
        }
        i += 1;
        match inner[i] {
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'/' => {
                out.push(b'/');
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'f' => {
                out.push(0x0C);
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'u' => {
                let Some(u) = hex4(inner, i + 1) else {
                    return;
                };
                i += 5;
                let cp = if (0xD800..=0xDBFF).contains(&u) {
                    let Some(low) = hex4(inner, i + 2) else {
                        return;
                    };
                    i += 6;
                    0x1_0000 + (((u32::from(u) - 0xD800) << 10) | (u32::from(low) - 0xDC00))
                } else {
                    u32::from(u)
                };
                if let Some(ch) = char::from_u32(cp) {
                    let mut utf8 = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
                }
            }
            _ => return,
        }
        run = i;
    }
    if run < inner.len() {
        out.extend_from_slice(&inner[run..]);
    }
}

#[inline]
fn key_slice<'a>(
    b: &'a [u8],
    unescaped: &'a [u8],
    (escaped, start, end): (bool, usize, usize),
) -> &'a [u8] {
    if escaped {
        &unescaped[start..end]
    } else {
        &b[start..end]
    }
}

fn unique_push_object(scratch: &mut UniqueScratch, spill_len: usize) {
    scratch.frames.push(ObjFrame {
        key_base: scratch.keys.len(),
        unescaped_base: scratch.unescaped.len(),
        spill_base: spill_len,
        spill_idx: None,
    });
}

fn unique_pop_object(scratch: &mut UniqueScratch, spills: &mut crate::codec::json::SpillStack<'_>) {
    if let Some(frame) = scratch.frames.pop() {
        scratch.keys.truncate(frame.key_base);
        if frame.unescaped_base < scratch.unescaped.len() {
            super::stage::wipe_bytes(&mut scratch.unescaped[frame.unescaped_base..]);
            scratch.unescaped.truncate(frame.unescaped_base);
        }
        spills.truncate(frame.spill_base);
    }
}

fn unique_check_key<'b>(
    scratch: &mut UniqueScratch,
    spills: &mut crate::codec::json::SpillStack<'b>,
    b: &'b [u8],
    ks: usize,
    ke: usize,
) -> bool {
    let Some(frame) = scratch.frames.last_mut() else {
        return true;
    };
    let inner = &b[ks + 1..ke - 1];
    let key = if inner.contains(&b'\\') {
        let start = scratch.unescaped.len();
        unescape_validated_into(inner, &mut scratch.unescaped);
        (true, start, scratch.unescaped.len())
    } else {
        (false, ks + 1, ke - 1)
    };
    if let Some(idx) = frame.spill_idx {
        return spills.insert(idx, b, &scratch.unescaped, key);
    }
    let needle = key_slice(b, &scratch.unescaped, key);
    let existing = &scratch.keys[frame.key_base..];
    for &prev in existing {
        if key_slice(b, &scratch.unescaped, prev) == needle {
            return false;
        }
    }
    if existing.len() < INLINE_UNIQUE_KEYS {
        scratch.keys.push(key);
        return true;
    }
    let (idx, inserted) = spills.push_from_keys(b, &scratch.unescaped, existing, key);
    frame.spill_idx = Some(idx);
    scratch.keys.truncate(frame.key_base);
    inserted
}

/// Why [`grammar_with`] refused a buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanErr {
    TooDeep,
    Syntax,
}

/// One past a key and its colon at `i` (whitespace before the key already passed), returning the
/// key bounds and the byte offset of the value (whitespace after the colon passed).
#[inline]
fn key_colon_tracked<const TRACK_CACHE: bool, const STRICT_SURROGATES: bool>(
    b: &[u8],
    i: usize,
    may_cache: &mut bool,
) -> Option<(usize, usize, usize)> {
    let key_start = i;
    let key_end = string::<STRICT_SURROGATES>(b, i)?;
    if TRACK_CACHE && !*may_cache {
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

/// Record one finished top-level member if `pending_key` is present.
#[inline]
fn record_top_member<S: TopSink>(
    b: &[u8],
    out: &mut S,
    pending_key: &mut Option<(usize, usize)>,
    value_start: usize,
    value_end: usize,
) {
    if let Some((key_start, key_end)) = pending_key.take() {
        out.record_member(b, key_start, key_end, value_start, value_end);
    }
}

/// The grammar walk: `Ok((start, end))` when the whole of `b` is one value and whitespace.
/// Iterative; the open containers are a bit stack (set: object), never deeper than
/// [`MAX_JSON_DEPTH`]. When `TRACK_TOP` is true, top-level object members are reported to `out`
/// in the same pass; when `TRACK_CACHE` is true, prompt-cache key presence is also tracked; when
/// `CHECK_UNIQUE` is true, decoded sibling key uniqueness is checked across all depths up to
/// [`MAX_JSON_DEPTH`] using wiped TLS scratch with `BTreeSet` spill past 16 keys.
fn grammar_with<
    const TRACK_TOP: bool,
    const TRACK_CACHE: bool,
    const CHECK_UNIQUE: bool,
    const STRICT_SURROGATES: bool,
>(
    b: &[u8],
    out: &mut impl TopSink,
) -> Result<(usize, usize), ScanErr> {
    const _: () = assert!(MAX_JSON_DEPTH <= 128);
    let mut unique_guard = CHECK_UNIQUE.then(|| {
        let mut s = UNIQUE_SCRATCH.take();
        s.unescaped.clear();
        s.keys.clear();
        s.frames.clear();
        UniqueGuard(s)
    });
    let mut spills = crate::codec::json::SpillStack::new();
    let mut unique_keys = true;
    let mut objects: u128 = 0;
    let mut depth: usize = 0;
    let start = ws(b, 0);
    let mut i = start;
    let mut pending_key: Option<(usize, usize)> = None;
    let mut pending_val_start: usize = 0;
    let mut may_cache = false;
    loop {
        // A value starts at `i`.
        match *b.get(i).ok_or(ScanErr::Syntax)? {
            open @ (b'{' | b'[') => {
                if depth == MAX_JSON_DEPTH {
                    return Err(ScanErr::TooDeep);
                }
                let object = open == b'{';
                if TRACK_TOP && depth == 0 && object {
                    out.set_object();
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
                    let (ks, ke, vs) =
                        key_colon_tracked::<TRACK_CACHE, STRICT_SURROGATES>(b, i, &mut may_cache)
                            .ok_or(ScanErr::Syntax)?;
                    if CHECK_UNIQUE {
                        if let Some(guard) = unique_guard.as_mut() {
                            unique_push_object(&mut guard.0, spills.len());
                            if unique_keys
                                && !unique_check_key(&mut guard.0, &mut spills, b, ks, ke)
                            {
                                unique_keys = false;
                            }
                        }
                    }
                    if TRACK_TOP && depth == 1 {
                        pending_key = Some((ks, ke));
                        pending_val_start = vs;
                    }
                    i = vs;
                    continue;
                } else {
                    continue;
                }
            }
            b'"' => i = string::<STRICT_SURROGATES>(b, i).ok_or(ScanErr::Syntax)?,
            b't' => i = literal(b, i, b"true").ok_or(ScanErr::Syntax)?,
            b'f' => i = literal(b, i, b"false").ok_or(ScanErr::Syntax)?,
            b'n' => i = literal(b, i, b"null").ok_or(ScanErr::Syntax)?,
            b'-' | b'0'..=b'9' => i = number(b, i).ok_or(ScanErr::Syntax)?,
            _ => return Err(ScanErr::Syntax),
        }
        // A value ended at `i`: close containers until another value is due.
        let mut end = i;
        if TRACK_TOP && depth == 1 {
            record_top_member(b, out, &mut pending_key, pending_val_start, i);
        }
        loop {
            i = ws(b, i);
            if depth == 0 {
                if i != b.len() {
                    return Err(ScanErr::Syntax);
                }
                if TRACK_CACHE {
                    out.set_may_cache(may_cache);
                }
                if CHECK_UNIQUE {
                    out.set_unique_keys(unique_keys);
                }
                return Ok((start, end));
            }
            let object = objects & (1u128 << (depth - 1)) != 0;
            match *b.get(i).ok_or(ScanErr::Syntax)? {
                b',' => {
                    i = ws(b, i + 1);
                    if object {
                        let (ks, ke, vs) = key_colon_tracked::<TRACK_CACHE, STRICT_SURROGATES>(
                            b,
                            i,
                            &mut may_cache,
                        )
                        .ok_or(ScanErr::Syntax)?;
                        if CHECK_UNIQUE && unique_keys {
                            if let Some(guard) = unique_guard.as_mut() {
                                if !unique_check_key(&mut guard.0, &mut spills, b, ks, ke) {
                                    unique_keys = false;
                                }
                            }
                        }
                        if TRACK_TOP && depth == 1 {
                            pending_key = Some((ks, ke));
                            pending_val_start = vs;
                        }
                        i = vs;
                    }
                    break;
                }
                b'}' if object => {
                    if CHECK_UNIQUE {
                        if let Some(guard) = unique_guard.as_mut() {
                            unique_pop_object(&mut guard.0, &mut spills);
                        }
                    }
                    depth -= 1;
                    i += 1;
                    end = i;
                    if TRACK_TOP && depth == 1 {
                        record_top_member(b, out, &mut pending_key, pending_val_start, i);
                    }
                }
                b']' if !object => {
                    depth -= 1;
                    i += 1;
                    end = i;
                    if TRACK_TOP && depth == 1 {
                        record_top_member(b, out, &mut pending_key, pending_val_start, i);
                    }
                }
                _ => return Err(ScanErr::Syntax),
            }
        }
    }
}

/// Single-pass validating JSON walker specialized for OpenAI Chat 2xx responses: validates the
/// entire document (UTF-8 + RFC 8259 grammar + strict UTF-16 surrogates + `MAX_JSON_DEPTH`) while
/// capturing `choices[0].message` shape and `usage` field spans without a second scan.
fn validate_openai_response_walk(b: &[u8]) -> Option<OpenAiResponseScan> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TopSlot {
        Other,
        Choices,
        Usage,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Choice0Key {
        Other,
        Message,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum MsgKey {
        Other,
        Content,
        ToolCalls,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum UsageKey {
        Other,
        Prompt,
        Completion,
        Total,
        Details,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DetailsKey {
        Other,
        Cached,
        CacheWrite,
        CacheWriteDetails,
    }

    struct State {
        out: OpenAiResponseScan,
        top_slot: TopSlot,
        in_choices: bool,
        choice_idx: u8,
        in_choice0: bool,
        choice0_key: Choice0Key,
        in_message: bool,
        msg_key: MsgKey,
        in_usage: bool,
        usage_key: UsageKey,
        in_prompt_details: bool,
        details_key: DetailsKey,
        val_starts: [usize; 5],
    }

    impl State {
        #[inline]
        fn on_key(&mut self, b: &[u8], depth: usize, ks: usize, ke: usize, vs: usize) {
            if depth == 1 {
                self.val_starts[1] = vs;
                let raw = &b[ks..ke];
                let inner = &b[ks + 1..ke - 1];
                let slot = if !inner.contains(&b'\\') {
                    match inner {
                        b"choices" => TopSlot::Choices,
                        b"usage" => TopSlot::Usage,
                        _ => TopSlot::Other,
                    }
                } else if super::read::Str::new(raw).is("choices") {
                    TopSlot::Choices
                } else if super::read::Str::new(raw).is("usage") {
                    TopSlot::Usage
                } else {
                    TopSlot::Other
                };
                self.top_slot = slot;
                match slot {
                    TopSlot::Choices => {
                        self.out.choices_has_valid_message = false;
                        self.out.choice0_content_arr = None;
                        self.out.choice0_tool_calls_arr = None;
                    }
                    TopSlot::Usage => {
                        self.out.usage = None;
                        self.out.usage_is_object = false;
                        self.out.prompt_tokens = None;
                        self.out.completion_tokens = None;
                        self.out.total_tokens = None;
                        self.out.cached_tokens = None;
                        self.out.cache_write_tokens = None;
                        self.out.has_cache_write_details = false;
                    }
                    TopSlot::Other => {}
                }
            } else if depth == 2 && self.in_usage {
                self.val_starts[2] = vs;
                let raw = &b[ks..ke];
                let inner = &b[ks + 1..ke - 1];
                self.usage_key = if !inner.contains(&b'\\') {
                    match inner {
                        b"prompt_tokens" => UsageKey::Prompt,
                        b"completion_tokens" => UsageKey::Completion,
                        b"total_tokens" => UsageKey::Total,
                        b"prompt_tokens_details" => UsageKey::Details,
                        _ => UsageKey::Other,
                    }
                } else {
                    let s = super::read::Str::new(raw);
                    if s.is("prompt_tokens") {
                        UsageKey::Prompt
                    } else if s.is("completion_tokens") {
                        UsageKey::Completion
                    } else if s.is("total_tokens") {
                        UsageKey::Total
                    } else if s.is("prompt_tokens_details") {
                        UsageKey::Details
                    } else {
                        UsageKey::Other
                    }
                };
                if self.usage_key == UsageKey::Details {
                    self.out.cached_tokens = None;
                    self.out.cache_write_tokens = None;
                    self.out.has_cache_write_details = false;
                }
            } else if depth == 3 && self.in_choice0 {
                self.val_starts[3] = vs;
                let raw = &b[ks..ke];
                let is_msg = raw_key_is(raw, "message");
                if is_msg {
                    self.choice0_key = Choice0Key::Message;
                    self.out.choices_has_valid_message = false;
                    self.out.choice0_content_arr = None;
                    self.out.choice0_tool_calls_arr = None;
                } else {
                    self.choice0_key = Choice0Key::Other;
                }
            } else if depth == 3 && self.in_prompt_details {
                self.val_starts[3] = vs;
                let raw = &b[ks..ke];
                let inner = &b[ks + 1..ke - 1];
                self.details_key = if !inner.contains(&b'\\') {
                    match inner {
                        b"cached_tokens" => DetailsKey::Cached,
                        b"cache_write_tokens" => DetailsKey::CacheWrite,
                        b"cache_write_tokens_details" => DetailsKey::CacheWriteDetails,
                        _ => DetailsKey::Other,
                    }
                } else {
                    let s = super::read::Str::new(raw);
                    if s.is("cached_tokens") {
                        DetailsKey::Cached
                    } else if s.is("cache_write_tokens") {
                        DetailsKey::CacheWrite
                    } else if s.is("cache_write_tokens_details") {
                        DetailsKey::CacheWriteDetails
                    } else {
                        DetailsKey::Other
                    }
                };
                if self.details_key == DetailsKey::CacheWriteDetails {
                    self.out.has_cache_write_details = true;
                }
            } else if depth == 4 && self.in_message {
                self.val_starts[4] = vs;
                let raw = &b[ks..ke];
                let inner = &b[ks + 1..ke - 1];
                self.msg_key = if !inner.contains(&b'\\') {
                    match inner {
                        b"content" => MsgKey::Content,
                        b"tool_calls" => MsgKey::ToolCalls,
                        _ => MsgKey::Other,
                    }
                } else {
                    let s = super::read::Str::new(raw);
                    if s.is("content") {
                        MsgKey::Content
                    } else if s.is("tool_calls") {
                        MsgKey::ToolCalls
                    } else {
                        MsgKey::Other
                    }
                };
            }
        }

        #[inline]
        fn on_value_end(&mut self, depth: usize, val_end: usize, non_empty_array: bool) {
            if depth == 1 {
                if self.top_slot == TopSlot::Usage {
                    self.out.usage = Some((self.val_starts[1], val_end));
                }
            } else if depth == 2 && self.in_usage {
                let span = (self.val_starts[2], val_end);
                match self.usage_key {
                    UsageKey::Prompt => self.out.prompt_tokens = Some(span),
                    UsageKey::Completion => self.out.completion_tokens = Some(span),
                    UsageKey::Total => self.out.total_tokens = Some(span),
                    UsageKey::Details | UsageKey::Other => {}
                }
            } else if depth == 3 && self.in_prompt_details {
                let span = (self.val_starts[3], val_end);
                match self.details_key {
                    DetailsKey::Cached => self.out.cached_tokens = Some(span),
                    DetailsKey::CacheWrite => self.out.cache_write_tokens = Some(span),
                    DetailsKey::CacheWriteDetails | DetailsKey::Other => {}
                }
            } else if depth == 4 && self.in_message {
                let span = non_empty_array.then_some((self.val_starts[4], val_end));
                match self.msg_key {
                    MsgKey::Content => self.out.choice0_content_arr = span,
                    MsgKey::ToolCalls => self.out.choice0_tool_calls_arr = span,
                    MsgKey::Other => {}
                }
            }
        }
    }

    const _: () = assert!(MAX_JSON_DEPTH <= 128);
    let mut st = State {
        out: OpenAiResponseScan::default(),
        top_slot: TopSlot::Other,
        in_choices: false,
        choice_idx: 0,
        in_choice0: false,
        choice0_key: Choice0Key::Other,
        in_message: false,
        msg_key: MsgKey::Other,
        in_usage: false,
        usage_key: UsageKey::Other,
        in_prompt_details: false,
        details_key: DetailsKey::Other,
        val_starts: [0; 5],
    };
    let mut objects: u128 = 0;
    let mut depth: usize = 0;
    let mut i = ws(b, 0);
    let mut dummy_cache = false;
    loop {
        match *b.get(i)? {
            open @ (b'{' | b'[') => {
                if depth == MAX_JSON_DEPTH {
                    return None;
                }
                let object = open == b'{';
                if object {
                    if depth == 0 {
                        st.out.object = true;
                    } else if depth == 1 && st.top_slot == TopSlot::Usage {
                        st.out.usage_is_object = true;
                    } else if depth == 3 && st.in_choice0 && st.choice0_key == Choice0Key::Message {
                        st.out.choices_has_valid_message = true;
                    }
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
                } else {
                    if depth == 2 {
                        if !object && st.top_slot == TopSlot::Choices {
                            st.in_choices = true;
                            st.choice_idx = 0;
                        } else if object && st.top_slot == TopSlot::Usage {
                            st.in_usage = true;
                        }
                    } else if depth == 3 && object {
                        if st.in_choices && st.choice_idx == 0 {
                            st.in_choice0 = true;
                        } else if st.in_usage && st.usage_key == UsageKey::Details {
                            st.in_prompt_details = true;
                        }
                    } else if depth == 4
                        && object
                        && st.in_choice0
                        && st.choice0_key == Choice0Key::Message
                    {
                        st.in_message = true;
                    }
                    if object {
                        let (ks, ke, vs) =
                            key_colon_tracked::<false, true>(b, i, &mut dummy_cache)?;
                        st.on_key(b, depth, ks, ke, vs);
                        i = vs;
                    }
                    continue;
                }
            }
            b'"' => i = string::<true>(b, i)?,
            b't' => i = literal(b, i, b"true")?,
            b'f' => i = literal(b, i, b"false")?,
            b'n' => i = literal(b, i, b"null")?,
            b'-' | b'0'..=b'9' => i = number(b, i)?,
            _ => return None,
        }
        st.on_value_end(depth, i, false);
        loop {
            i = ws(b, i);
            if depth == 0 {
                return (i == b.len()).then_some(st.out);
            }
            let object = objects & (1u128 << (depth - 1)) != 0;
            match *b.get(i)? {
                b',' => {
                    i = ws(b, i + 1);
                    if object {
                        let (ks, ke, vs) =
                            key_colon_tracked::<false, true>(b, i, &mut dummy_cache)?;
                        st.on_key(b, depth, ks, ke, vs);
                        i = vs;
                    } else if depth == 2 && st.in_choices {
                        st.choice_idx = st.choice_idx.saturating_add(1);
                    }
                    break;
                }
                b'}' if object => {
                    depth -= 1;
                    i += 1;
                    if depth == 3 {
                        st.in_message = false;
                    } else if depth == 2 {
                        st.in_choice0 = false;
                        st.in_prompt_details = false;
                    } else if depth == 1 {
                        st.in_usage = false;
                    }
                    st.on_value_end(depth, i, false);
                }
                b']' if !object => {
                    depth -= 1;
                    i += 1;
                    if depth == 1 {
                        st.in_choices = false;
                    }
                    st.on_value_end(depth, i, true);
                }
                _ => return None,
            }
        }
    }
}

/// Read the raw quoted byte span of the last `model` member directly from an already-indexed
/// document without allocating or re-scanning.
#[must_use]
pub fn model_span_from_index<'a>(b: &'a [u8], index: &ScanIndex) -> Option<Option<&'a [u8]>> {
    let mut model = None;
    for m in &index.members {
        if m.is(b, "model") {
            let value = &b[m.value_start..m.value_end];
            model = Some((value.first() == Some(&b'"')).then_some(value));
        }
    }
    model
}

#[cfg(test)]
pub(crate) fn swar_has_string_special(w: u64) -> bool {
    string_special_mask(w) != 0
}

#[cfg(test)]
pub(crate) fn swar_first_string_special(chunk: [u8; 8]) -> Option<usize> {
    let m = string_special_mask(u64::from_le_bytes(chunk));
    (m != 0).then(|| (m.trailing_zeros() >> 3) as usize)
}

#[cfg(test)]
mod unique_keys_tests {
    use super::unique_keys;
    use crate::codec::json::validate_unique_json;

    /// One pass judges a document's names as the serde visitor does.
    #[test]
    fn the_scan_agrees_with_the_visitor() {
        let wide = |last: &str| {
            let names = (0..40)
                .map(|n| format!(r#""k{n}":{n}"#))
                .collect::<Vec<_>>()
                .join(",");
            format!(r#"{{{names},"{last}":0}}"#)
        };
        let nested = |depth: usize| {
            format!(
                r#"{}{{"a":1,"a":2}}{}"#,
                "[".repeat(depth),
                "]".repeat(depth)
            )
        };
        for (doc, unique) in [
            (String::from("{}"), true),
            (String::from(" [1,\"a\",null] "), true),
            (String::from(r#"{"a":1,"b":{"a":2},"c":[{"a":3}]}"#), true),
            (String::from(r#"{"a":1,"a":2}"#), false),
            (String::from(r#"{"a":1,"\u0061":2}"#), false),
            (String::from(r#"{"\ud83d\ude00":1,"😀":2}"#), false),
            (String::from(r#"{"x":[{"a":1,"b":{"c":1,"c":2}}]}"#), false),
            (wide("k40"), true),
            (wide("k7"), false),
            (nested(100), false),
            (nested(127), false),
        ] {
            assert_eq!(unique_keys(doc.as_bytes()), Some(unique), "{doc}");
            assert_eq!(
                validate_unique_json(doc.as_bytes()).is_ok(),
                unique,
                "{doc}"
            );
        }
        for malformed in ["", "{", r#"{"a":1,}"#, r#"{"a":1} x"#, r#"{"a":01}"#] {
            assert_eq!(unique_keys(malformed.as_bytes()), None, "{malformed}");
            assert!(validate_unique_json(malformed.as_bytes()).is_err());
        }
    }
}
