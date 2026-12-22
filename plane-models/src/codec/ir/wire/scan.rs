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
    /// allocation; escaped keys compare decoded bytes without allocating).
    #[must_use]
    pub fn is(&self, b: &[u8], expected: &str) -> bool {
        raw_key_is(self.raw_key(b), expected)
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
    pub members: Vec<TopMember>,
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
            members: Vec::new(),
            may_carry_cache_controls: false,
            unique_keys: true,
        }
    }
}

/// Top-level `choices` and `usage` spans captured in the same single pass as JSON validation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenAiResponseScan {
    /// Whether the root JSON value is an object.
    pub object: bool,
    /// Exact `(start, end)` span of the last top-level `"choices"` member value, if present.
    pub choices: Option<(usize, usize)>,
    /// Exact `(start, end)` span of the last top-level `"usage"` member value, if present.
    pub usage: Option<(usize, usize)>,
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
    if std::str::from_utf8(b).is_err() {
        return None;
    }
    let mut index = ScanIndex::default();
    let span = grammar_with::<true, true, true, true>(b, &mut index).ok()?;
    index.span = span;
    Some(index)
}

/// Validate `b` as one JSON document and capture the last top-level `"choices"` and `"usage"` value
/// spans in the same single pass, allocating nothing.
#[must_use]
pub fn validate_openai_response(b: &[u8]) -> Option<OpenAiResponseScan> {
    if std::str::from_utf8(b).is_err() {
        return None;
    }
    let mut scan = OpenAiResponseScan::default();
    let _ = grammar_with::<true, false, false, true>(b, &mut scan).ok()?;
    Some(scan)
}

/// Whether every object of the one JSON document `b` names each member once, at any depth, read in
/// one pass; `None` when `b` is not a document the DOM read accepts (the caller's slower check then
/// says why).
#[must_use]
pub(crate) fn unique_keys(b: &[u8]) -> Option<bool> {
    if std::str::from_utf8(b).is_err() {
        return None;
    }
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

/// SWAR check for any byte `< 0x20`, `b'"'` (`0x22`), or `b'\\'` (`0x5C`) in an 8-byte word.
/// Zero false negatives; any rare borrow false positive falls through to the exact byte loop.
#[inline]
const fn has_string_special(w: u64) -> bool {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let lt20 = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
    let q = w ^ 0x2222_2222_2222_2222;
    let quote = q.wrapping_sub(LO) & !q;
    let s = w ^ 0x5C5C_5C5C_5C5C_5C5C;
    let slash = s.wrapping_sub(LO) & !s;
    ((lt20 | quote | slash) & HI) != 0
}

/// One past the string whose opening quote is at `i`, the string as a `String` reads it (when
/// `STRICT_SURROGATES` is true) or as `IgnoredAny` reads it (when `STRICT_SURROGATES` is false).
fn string<const STRICT_SURROGATES: bool>(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    loop {
        while let Some(chunk) = b.get(i..i + 8) {
            let w = u64::from_ne_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            if has_string_special(w) {
                break;
            }
            i += 8;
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

impl TopSink for OpenAiResponseScan {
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
        let raw = &b[key_start..key_end];
        if raw_key_is(raw, "choices") {
            self.choices = Some((value_start, value_end));
        } else if raw_key_is(raw, "usage") {
            self.usage = Some((value_start, value_end));
        }
    }

    #[inline]
    fn set_may_cache(&mut self, _: bool) {}

    #[inline]
    fn set_unique_keys(&mut self, _: bool) {}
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
    has_string_special(w)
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
