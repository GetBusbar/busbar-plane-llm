// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Reading a document where it lies: [`document`] checks a body once, [`Raw`] is one value of it as
//! spelled, [`Str`] and [`Num`] are the two scalars that keep their spelling. Nothing here builds a
//! tree or allocates (but [`Str::decode`], the one way a reader makes a `String`, and the name
//! order [`Raw::same`] puts two wide objects in).

use super::canon::{each_sorted, Scratch};
use busbar_plugin_sdk::spans::{scan, value_end};
use std::borrow::Cow;

/// Why a body was refused before anything read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The body is not UTF-8.
    NotUtf8,
    /// The body nests deeper than [`crate::codec::json::MAX_JSON_DEPTH`].
    TooDeep,
    /// The body is not one JSON document.
    NotJson,
}

/// Check one document once. After this every span taken from it is valid UTF-8, valid JSON and
/// nested no deeper than [`crate::codec::json::MAX_JSON_DEPTH`]. No reader checks again. Returns the document's
/// one value, outer whitespace removed.
///
/// # Errors
/// [`Refused`], in the order: not UTF-8, too deep, not one JSON document.
pub fn document(bytes: &[u8]) -> Result<Raw<'_>, Refused> {
    let (start, end) = super::scan::document_span(bytes)?;
    bytes.get(start..end).map(Raw).ok_or(Refused::NotJson)
}

/// What a value is, by its first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `null`
    Null,
    /// `true` or `false`
    Bool,
    /// A number.
    Number,
    /// A string.
    String,
    /// An array.
    Array,
    /// An object.
    Object,
}

/// One JSON value where it lies in the caller's bytes: first byte to last byte, as spelled.
#[derive(Clone, Copy)]
pub struct Raw<'a>(&'a [u8]);

impl<'a> Raw<'a> {
    /// The value `bytes` holds, taken as it lies (the caller has checked it: [`document`], or a
    /// span of one).
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    /// The one value of a body another check already accepted as one JSON document within the
    /// plane's bounds (the arrival's scan, `codec::wire::scan::valid`), outer whitespace
    /// removed. Reads no byte twice and checks nothing again; `None` when there is no value.
    pub(crate) fn checked(bytes: &'a [u8]) -> Option<Self> {
        let start = past_ws(bytes, 0);
        let mut end = bytes.len();
        while end > start && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
            end -= 1;
        }
        (start < end).then(|| Raw(&bytes[start..end]))
    }

    /// The value's bytes, as spelled.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }

    /// What the value is.
    #[must_use]
    pub fn kind(self) -> Kind {
        match self.0.first() {
            Some(b'{') => Kind::Object,
            Some(b'[') => Kind::Array,
            Some(b'"') => Kind::String,
            Some(b't' | b'f') => Kind::Bool,
            Some(b'n') | None => Kind::Null,
            Some(_) => Kind::Number,
        }
    }

    /// Whether the value is `null`.
    #[must_use]
    pub fn is_null(self) -> bool {
        self.kind() == Kind::Null
    }

    /// Whether the value is an object.
    #[must_use]
    pub fn is_object(self) -> bool {
        self.kind() == Kind::Object
    }

    /// Whether the value is an array.
    #[must_use]
    pub fn is_array(self) -> bool {
        self.kind() == Kind::Array
    }

    /// Whether the value is a string.
    #[must_use]
    pub fn is_string(self) -> bool {
        self.kind() == Kind::String
    }

    /// Whether the value is a number.
    #[must_use]
    pub fn is_number(self) -> bool {
        self.kind() == Kind::Number
    }

    /// The boolean, when the value is one.
    #[must_use]
    pub fn as_bool(self) -> Option<bool> {
        match self.0 {
            b"true" => Some(true),
            b"false" => Some(false),
            _ => None,
        }
    }

    /// The string, when the value is one.
    #[must_use]
    pub fn str(self) -> Option<Str<'a>> {
        self.is_string().then_some(Str(self.0))
    }

    /// The number, when the value is one.
    #[must_use]
    pub fn num(self) -> Option<Num<'a>> {
        if self.is_number() {
            core::str::from_utf8(self.0).ok().map(Num)
        } else {
            None
        }
    }

    /// The lexeme parsed as the type (`str::parse`), which is how the tree read it. `-0` reads as 0
    /// (today's tree reads it so); a lexeme with a fraction or an exponent is no `u64`.
    #[inline(never)]
    #[must_use]
    pub fn as_u64(self) -> Option<u64> {
        let lexeme = self.num()?.lexeme();
        if lexeme == "-0" {
            return Some(0);
        }
        lexeme.parse().ok()
    }

    /// As [`Raw::as_u64`], for an `i64`.
    #[inline(never)]
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        self.num()?.lexeme().parse().ok()
    }

    /// As [`Raw::as_u64`], for an `f64`; `None` when it is not finite.
    #[inline(never)]
    #[must_use]
    pub fn as_f64(self) -> Option<f64> {
        self.num()?
            .lexeme()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
    }

    /// The value of the LAST member named `key` (a tree kept the last). `None` unless an object.
    #[inline(never)]
    #[must_use]
    pub fn member(self, key: &str) -> Option<Raw<'a>> {
        let mut found = None;
        scan(self.0, 0, |m| {
            if m.is(key) {
                found = self.0.get(m.value_start..m.value_end).map(Raw);
            }
        })?;
        found
    }

    /// [`Raw::member`] for N names in ONE pass over the object. Use this, not N calls of `member`.
    #[must_use]
    pub fn pick<const N: usize>(self, keys: [&str; N]) -> [Option<Raw<'a>>; N] {
        let mut found = [None; N];
        pick_into(self.0, &keys, &mut found);
        found
    }

    /// [`Raw::member`] along a path (`at(&["usageMetadata", "totalTokenCount"])`).
    #[inline(never)]
    #[must_use]
    pub fn at(self, path: &[&str]) -> Option<Raw<'a>> {
        let mut at = self;
        for key in path {
            at = at.member(key)?;
        }
        Some(at)
    }

    /// The elements in order. Empty unless an array.
    #[must_use]
    pub fn elems(self) -> Elems<'a> {
        Elems::new(self.0)
    }

    /// Each member a tree would hold (the last of a repeated name), in name order, which is the
    /// order a tree iterated in. `each` returns false to stop. False when not an object, or stopped.
    pub fn each_member(
        self,
        scratch: &mut Scratch,
        mut each: impl FnMut(Str<'a>, Raw<'a>, &mut Scratch) -> bool,
    ) -> bool {
        each_sorted(self.0, scratch, |key, value, sc| {
            each(Str(key), Raw(value), sc)
        })
    }

    /// Whether two values are one tree value (a string by its characters, an object by its names, the
    /// last of a repeat, and their values, an array by its elements, a number by its mantissa and
    /// exponent). Replaces `a == b` on trees.
    #[inline(never)]
    #[must_use]
    pub fn same(self, other: Raw<'_>) -> bool {
        same(self.0, other.0)
    }
}

/// Non-generic backing pass for [`Raw::pick`] so `scan` is compiled once instead of once per `N`.
#[inline(never)]
fn pick_into<'a>(bytes: &'a [u8], keys: &[&str], found: &mut [Option<Raw<'a>>]) {
    let walked = scan(bytes, 0, |m| {
        for (slot, key) in found.iter_mut().zip(keys.iter()) {
            if m.is(key) {
                *slot = bytes.get(m.value_start..m.value_end).map(Raw);
            }
        }
    });
    if walked.is_none() {
        found.fill(None);
    }
}

impl core::fmt::Debug for Raw<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&String::from_utf8_lossy(self.0))
    }
}

/// A JSON string where it lies, quotes included, escapes not decoded.
#[derive(Clone, Copy)]
pub struct Str<'a>(&'a [u8]);

impl<'a> Str<'a> {
    /// The string `bytes` holds, quotes included.
    pub(super) const fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    /// The string as spelled, quotes included.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }

    /// Whether the decoded text equals `want`.
    #[inline(never)]
    #[must_use]
    pub fn is(self, want: &str) -> bool {
        Unescaped::of(self.0).eq(want.bytes())
    }

    /// Whether the decoded text equals `want`, ASCII letters compared without case.
    #[inline(never)]
    #[must_use]
    pub fn eq_ignore_ascii_case(self, want: &str) -> bool {
        self.decoded()
            .map(|b| b.to_ascii_lowercase())
            .eq(want.bytes().map(|b| b.to_ascii_lowercase()))
    }

    /// Whether the decoded text is empty.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0.len() <= 2
    }

    /// Whether the decoded text starts with `prefix`.
    #[must_use]
    pub fn starts_with(self, prefix: &str) -> bool {
        let mut text = self.decoded();
        prefix.bytes().all(|b| text.next() == Some(b))
    }

    /// The text itself when it spells no escape.
    #[must_use]
    pub fn plain(self) -> Option<&'a str> {
        let inner = self.0.get(1..self.0.len().saturating_sub(1))?;
        if inner.contains(&b'\\') {
            return None;
        }
        core::str::from_utf8(inner).ok()
    }

    /// The decoded bytes.
    #[must_use]
    pub fn decoded(self) -> Unescaped<'a> {
        Unescaped::of(self.0)
    }

    /// The decoded bytes against `other`.
    #[inline(never)]
    #[must_use]
    pub fn cmp_str(self, other: &str) -> core::cmp::Ordering {
        Unescaped::of(self.0).cmp(other.bytes())
    }

    /// The text as the IR owns it: decoded once, straight from the body into the allocation the IR
    /// keeps. The ONLY way a marked reader makes a `String`.
    #[inline(never)]
    #[must_use]
    pub fn decode(self) -> String {
        crate::codec::json::decode_wire_str(self)
    }

    /// The decoded text appended to a buffer the caller owns (an IR field, the op's buffer).
    #[inline(never)]
    pub fn decode_into(self, text: &mut String) {
        if let Some(plain) = self.plain() {
            text.push_str(plain);
            return;
        }
        let mut bytes = self.decoded();
        let mut piece = [0u8; 4];
        while let Some(first) = bytes.next() {
            let want = match first {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xFF => 4,
                _ => 1,
            };
            piece[0] = first;
            for slot in piece.iter_mut().take(want).skip(1) {
                *slot = bytes.next().unwrap_or(0);
            }
            if let Some(chars) = piece.get(..want).and_then(|b| core::str::from_utf8(b).ok()) {
                text.push_str(chars);
            }
        }
    }
}

impl core::fmt::Debug for Str<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&String::from_utf8_lossy(self.0))
    }
}

/// A number where it lies: its lexeme. Written back byte for byte.
#[derive(Clone, Copy)]
pub struct Num<'a>(&'a str);

impl<'a> Num<'a> {
    /// The number as spelled.
    #[must_use]
    pub const fn lexeme(self) -> &'a str {
        self.0
    }
}

impl core::fmt::Debug for Num<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}

/// The reading trait. Shared helpers that both tree dialects and span dialects call become generic
/// over it, so there is one implementation and no second copy of the logic.
pub trait Json<'a>: Copy {
    /// The elements of an array of this kind.
    type Elems: Iterator<Item = Self>;
    /// What the value is.
    fn kind(self) -> Kind;
    /// The value of the last member named `key`.
    fn member(self, key: &str) -> Option<Self>;
    /// The elements in order; empty unless an array.
    fn elems(self) -> Self::Elems;
    /// The boolean.
    fn as_bool(self) -> Option<bool>;
    /// The number as a `u64`.
    fn as_u64(self) -> Option<u64>;
    /// The number as an `i64`.
    fn as_i64(self) -> Option<i64>;
    /// The number as an `f64`.
    fn as_f64(self) -> Option<f64>;
    /// `read` over the number as spelled (lent, not returned: a tree may hold its lexeme in a form
    /// it cannot lend for `'a`); `None` unless a number. Exact counts are read through it.
    fn lexeme<R>(self, read: impl FnOnce(&str) -> R) -> Option<R>;
    /// Whether the value is the string `want`.
    fn text_is(self, want: &str) -> bool;
    /// The string, borrowed unless it spells an escape.
    fn text(self) -> Option<Cow<'a, str>>;
    /// The string as the caller owns it: decoded once into the allocation kept (a span reads it
    /// straight from the body, a tree copies its text).
    fn string(self) -> Option<String>;
    /// Each member as the representation holds it, in its order (a span meets a repeated name each
    /// time it is written, a tree once): `each` meets the name and the value. False unless an object.
    fn members(self, each: impl FnMut(Cow<'a, str>, Self)) -> bool;
    /// Each member a tree holds (the last of a repeated name), in name order: the tree read's view
    /// of an object, whichever reading the value is.
    fn tree_members(self, mut each: impl FnMut(Cow<'a, str>, Self)) -> bool {
        self.tree_members_in(&mut Scratch::default(), |key, value, _| each(key, value))
    }
    /// [`Self::tree_members`] over the index the caller holds, handed on to `each`, so a walk of
    /// nested objects makes one index and not one per object. The default is [`Self::members`] (a
    /// tree already holds one value per name, in name order).
    fn tree_members_in(
        self,
        scratch: &mut Scratch,
        mut each: impl FnMut(Cow<'a, str>, Self, &mut Scratch),
    ) -> bool {
        self.members(|key, value| each(key, value, scratch))
    }
}

/// What meets a member and the index a walk holds ([`DynJson::for_each_tree_member`]).
pub type EachTreeMember<'f, 'a> = &'f mut dyn FnMut(Cow<'a, str>, &dyn DynJson<'a>, &mut Scratch);

/// The text of `text`, borrowed unless it spells an escape.
#[inline(never)]
fn text_of(text: Str<'_>) -> Cow<'_, str> {
    match text.plain() {
        Some(plain) => Cow::Borrowed(plain),
        None => Cow::Owned(text.decode()),
    }
}

/// Object-safe dynamic JSON node over any [`Json<'a>`] implementation. Shared IR readers
/// (`usage_count`, `drops`, `rerank_wire`, `logprob_wire`, `url_citation_wire`, `gemini::usage`)
/// delegate to non-generic functions over `&dyn DynJson<'a>` so they compile once instead of
/// once per tree/span representation (`Raw`, `&json::Value`, `tree values`, `BlockNode`).
pub trait DynJson<'a> {
    /// The JSON kind of this node.
    fn kind(&self) -> Kind;
    /// A boolean value.
    fn as_bool(&self) -> Option<bool>;
    /// An unsigned integer value.
    fn as_u64(&self) -> Option<u64>;
    /// A signed integer value.
    fn as_i64(&self) -> Option<i64>;
    /// A finite float value.
    fn as_f64(&self) -> Option<f64>;
    /// Whether this node is a JSON string equal to `want`.
    fn text_is(&self, want: &str) -> bool;
    /// A decoded string borrowed when unescaped.
    fn text(&self) -> Option<Cow<'a, str>>;
    /// Invoke `f` on member `key` when present; returns whether the member existed.
    fn with_member(&self, key: &str, f: &mut dyn FnMut(&dyn DynJson<'a>)) -> bool;
    /// Invoke `f` on this number's lexeme when this node is a number.
    fn with_lexeme(&self, f: &mut dyn FnMut(&str)) -> bool;
    /// Visit array elements while `f` returns `true`.
    fn for_each_elem_while(&self, f: &mut dyn FnMut(&dyn DynJson<'a>) -> bool);
    /// Visit object members in wire order; returns whether this node was an object.
    fn for_each_member(&self, f: &mut dyn FnMut(Cow<'a, str>, &dyn DynJson<'a>)) -> bool;
    /// Visit object members in tree order over the index the walk holds; returns whether this node
    /// was an object.
    fn for_each_tree_member(&self, scratch: &mut Scratch, f: EachTreeMember<'_, 'a>) -> bool;
}

impl<'a, J: Json<'a>> DynJson<'a> for J {
    fn kind(&self) -> Kind {
        Json::kind(*self)
    }

    fn as_bool(&self) -> Option<bool> {
        Json::as_bool(*self)
    }

    fn as_u64(&self) -> Option<u64> {
        Json::as_u64(*self)
    }

    fn as_i64(&self) -> Option<i64> {
        Json::as_i64(*self)
    }

    fn as_f64(&self) -> Option<f64> {
        Json::as_f64(*self)
    }

    fn text_is(&self, want: &str) -> bool {
        Json::text_is(*self, want)
    }

    fn text(&self) -> Option<Cow<'a, str>> {
        Json::text(*self)
    }

    fn with_member(&self, key: &str, f: &mut dyn FnMut(&dyn DynJson<'a>)) -> bool {
        match Json::member(*self, key) {
            Some(child) => {
                f(&child);
                true
            }
            None => false,
        }
    }

    fn with_lexeme(&self, f: &mut dyn FnMut(&str)) -> bool {
        Json::lexeme(*self, |s| f(s)).is_some()
    }

    fn for_each_elem_while(&self, f: &mut dyn FnMut(&dyn DynJson<'a>) -> bool) {
        for elem in Json::elems(*self) {
            if !f(&elem) {
                break;
            }
        }
    }

    fn for_each_member(&self, f: &mut dyn FnMut(Cow<'a, str>, &dyn DynJson<'a>)) -> bool {
        Json::members(*self, |key, value| f(key, &value))
    }

    fn for_each_tree_member(&self, scratch: &mut Scratch, f: EachTreeMember<'_, 'a>) -> bool {
        Json::tree_members_in(*self, scratch, |key, value, scratch| {
            f(key, &value, scratch);
        })
    }
}

/// Walk `path` from `node` and invoke `f` on the leaf if every step exists.
#[inline(never)]
pub fn with_path<'a>(
    node: &dyn DynJson<'a>,
    path: &[&str],
    f: &mut dyn FnMut(&dyn DynJson<'a>),
) -> bool {
    let Some((&head, tail)) = path.split_first() else {
        f(node);
        return true;
    };
    let mut found = false;
    node.with_member(head, &mut |child| {
        found = with_path(child, tail, f);
    });
    found
}

impl<'a> Json<'a> for Raw<'a> {
    type Elems = Elems<'a>;

    fn kind(self) -> Kind {
        Raw::kind(self)
    }

    fn member(self, key: &str) -> Option<Self> {
        Raw::member(self, key)
    }

    fn elems(self) -> Elems<'a> {
        Raw::elems(self)
    }

    fn as_bool(self) -> Option<bool> {
        Raw::as_bool(self)
    }

    fn as_u64(self) -> Option<u64> {
        Raw::as_u64(self)
    }

    fn as_i64(self) -> Option<i64> {
        Raw::as_i64(self)
    }

    fn as_f64(self) -> Option<f64> {
        Raw::as_f64(self)
    }

    fn lexeme<R>(self, read: impl FnOnce(&str) -> R) -> Option<R> {
        self.num().map(|n| read(n.lexeme()))
    }

    fn text_is(self, want: &str) -> bool {
        self.str().is_some_and(|text| text.is(want))
    }

    fn text(self) -> Option<Cow<'a, str>> {
        self.str().map(text_of)
    }

    fn string(self) -> Option<String> {
        self.str().map(Str::decode)
    }

    fn tree_members_in(
        self,
        scratch: &mut Scratch,
        mut each: impl FnMut(Cow<'a, str>, Self, &mut Scratch),
    ) -> bool {
        self.each_member(scratch, |key, value, scratch| {
            each(text_of(key), value, scratch);
            true
        })
    }

    fn members(self, mut each: impl FnMut(Cow<'a, str>, Self)) -> bool {
        let object = self.0;
        scan(object, 0, |m| {
            if let Some(value) = object.get(m.value_start..m.value_end) {
                each(text_of(Str(m.raw_key)), Raw(value));
            }
        })
        .is_some()
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The escape `serde_json` writes for `byte` inside a string, in `buf`: its length, or `None` for a
/// byte written as it is.
pub(super) fn escape(byte: u8, buf: &mut [u8; 6]) -> Option<usize> {
    let short = match byte {
        b'"' => b'"',
        b'\\' => b'\\',
        0x08 => b'b',
        0x0c => b'f',
        b'\n' => b'n',
        b'\r' => b'r',
        b'\t' => b't',
        0..=0x1f => {
            *buf = [
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 0x0f)],
            ];
            return Some(6);
        }
        _ => return None,
    };
    buf[0] = b'\\';
    buf[1] = short;
    Some(2)
}

/// The bytes of a JSON string, its escapes decoded, read where it is written.
pub struct Unescaped<'a> {
    raw: &'a [u8],
    at: usize,
    queue: [u8; 4],
    next: usize,
    len: usize,
}

impl<'a> Unescaped<'a> {
    /// The string `quoted` writes, quotes included.
    pub(super) fn of(quoted: &'a [u8]) -> Self {
        Self {
            raw: quoted
                .get(1..quoted.len().saturating_sub(1))
                .unwrap_or_default(),
            at: 0,
            queue: [0; 4],
            next: 0,
            len: 0,
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.raw.get(self.at..self.at + 4)?;
        let mut value = 0;
        for &digit in digits {
            value = value * 16 + char::from(digit).to_digit(16)?;
        }
        self.at += 4;
        Some(value)
    }

    /// The first byte of the character a `\u` escape names (its digits next), the rest queued.
    fn unicode(&mut self) -> Option<u8> {
        let mut scalar = self.hex4()?;
        if (0xD800..0xDC00).contains(&scalar)
            && self.raw.get(self.at..self.at + 2) == Some(b"\\u".as_slice())
        {
            let resume = self.at;
            self.at += 2;
            match self.hex4() {
                Some(low) if (0xDC00..0xE000).contains(&low) => {
                    scalar = 0x1_0000 + ((scalar - 0xD800) << 10) + (low - 0xDC00);
                }
                _ => self.at = resume,
            }
        }
        let n = char::from_u32(scalar)
            .unwrap_or('\u{FFFD}')
            .encode_utf8(&mut self.queue)
            .len();
        self.len = n;
        self.next = 1;
        Some(self.queue[0])
    }
}

impl Iterator for Unescaped<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        if self.next < self.len {
            let byte = self.queue[self.next];
            self.next += 1;
            return Some(byte);
        }
        let byte = *self.raw.get(self.at)?;
        self.at += 1;
        if byte != b'\\' {
            return Some(byte);
        }
        let escaped = *self.raw.get(self.at)?;
        self.at += 1;
        Some(match escaped {
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => return self.unicode(),
            other => other,
        })
    }
}

/// Whether two member names, as written, are one name.
pub(super) fn key_is(a: &[u8], b: &[u8]) -> bool {
    a == b || Unescaped::of(a).eq(Unescaped::of(b))
}

pub(super) fn past_ws(b: &[u8], mut at: usize) -> usize {
    while matches!(b.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}

/// How many distinct names an object may hold and still be compared where it lies, each name looked
/// for among the others. A wider object is put in name order first ([`same_wide_objects`]).
const FEW_MEMBERS: usize = 8;

/// The members of one object a tree would hold (the last of a repeated name), name and value as
/// written, while they are few: gathered in one pass, on the stack.
struct FewMembers<'o> {
    held: [(&'o [u8], &'o [u8]); FEW_MEMBERS],
    len: usize,
    /// The object holds more distinct names than fit; `held` is then not all of them.
    wide: bool,
}

impl<'o> FewMembers<'o> {
    /// The members of `object`; `None` when it cannot be read.
    fn of(object: &'o [u8]) -> Option<Self> {
        let unused: &'o [u8] = &[];
        let mut members = Self {
            held: [(unused, unused); FEW_MEMBERS],
            len: 0,
            wide: false,
        };
        scan(object, 0, |m| {
            if !members.wide {
                members.put(m.raw_key, &object[m.value_start..m.value_end]);
            }
        })?;
        Some(members)
    }

    fn put(&mut self, name: &'o [u8], value: &'o [u8]) {
        let known = self.all().iter().position(|held| key_is(held.0, name));
        let at = known.unwrap_or(self.len);
        match self.held.get_mut(at) {
            Some(slot) => {
                *slot = (name, value);
                self.len = self.len.max(at + 1);
            }
            None => self.wide = true,
        }
    }

    fn all(&self) -> &[(&'o [u8], &'o [u8])] {
        &self.held[..self.len]
    }
}

/// The elements of an array, in order, where they lie.
#[derive(Clone)]
pub struct Elems<'a> {
    b: &'a [u8],
    at: usize,
    done: bool,
}

impl<'a> Elems<'a> {
    /// The elements of `b`; none when it is no array.
    pub(super) fn new(b: &'a [u8]) -> Self {
        let open = past_ws(b, 0);
        let is_array = b.get(open) == Some(&b'[');
        Self {
            b,
            at: open + 1,
            done: !is_array,
        }
    }
}

impl<'a> Iterator for Elems<'a> {
    type Item = Raw<'a>;

    #[inline(never)]
    fn next(&mut self) -> Option<Raw<'a>> {
        if self.done {
            return None;
        }
        let start = past_ws(self.b, self.at);
        if self.b.get(start) == Some(&b']') {
            self.done = true;
            return None;
        }
        let Some(end) = value_end(self.b, start) else {
            self.done = true;
            return None;
        };
        let after = past_ws(self.b, end);
        match self.b.get(after) {
            Some(b',') => self.at = after + 1,
            Some(b']') => self.at = after,
            _ => self.done = true,
        }
        self.b.get(start..end).map(Raw)
    }
}

fn is_number(first: u8) -> bool {
    first == b'-' || first.is_ascii_digit()
}

/// A number's mantissa as written, and its exponent: whether it is negative, and its digits.
type NumberParts<'n> = (&'n [u8], Option<(bool, &'n [u8])>);

fn number_parts(number: &[u8]) -> NumberParts<'_> {
    match number.iter().position(|c| matches!(c, b'e' | b'E')) {
        None => (number, None),
        Some(at) => {
            let rest = &number[at + 1..];
            let (negative, digits) = match rest.first() {
                Some(b'-') => (true, &rest[1..]),
                Some(b'+') => (false, &rest[1..]),
                _ => (false, rest),
            };
            (&number[..at], Some((negative, digits)))
        }
    }
}

fn same(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    match (a.first(), b.first()) {
        (Some(b'"'), Some(b'"')) => Unescaped::of(a).eq(Unescaped::of(b)),
        (Some(b'{'), Some(b'{')) => same_objects(a, b),
        (Some(b'['), Some(b'[')) => same_arrays(a, b),
        (Some(&x), Some(&y)) if is_number(x) && is_number(y) => number_parts(a) == number_parts(b),
        _ => false,
    }
}

fn same_arrays(a: &[u8], b: &[u8]) -> bool {
    let (mut x, mut y) = (Elems::new(a), Elems::new(b));
    loop {
        match (x.next(), y.next()) {
            (None, None) => return true,
            (Some(p), Some(q)) if same(p.0, q.0) => {}
            _ => return false,
        }
    }
}

/// Whether two objects hold the same names, the last of a repeat, with the same values. No member
/// is looked for by reading its object again, so the work grows with the objects' text and not with
/// the square of their member count: a caller's object may be megabytes of names.
fn same_objects(a: &[u8], b: &[u8]) -> bool {
    let (Some(few_a), Some(few_b)) = (FewMembers::of(a), FewMembers::of(b)) else {
        return false;
    };
    if few_a.wide || few_b.wide {
        // One wide and one not: they differ in how many names they hold.
        return few_a.wide && few_b.wide && same_wide_objects(a, b);
    }
    few_a.len == few_b.len
        && few_a.all().iter().all(|&(name, value)| {
            few_b
                .all()
                .iter()
                .any(|&(other, held)| key_is(name, other) && same(value, held))
        })
}

/// [`same_objects`] for two objects of many names: both walked in name order, side by side.
#[inline(never)]
fn same_wide_objects(a: &[u8], b: &[u8]) -> bool {
    let mut scratch = Scratch::default();
    let mut members = Vec::new();
    let read = each_sorted(b, &mut scratch, |name, value, _| {
        members.push((name, value));
        true
    });
    if !read {
        return false;
    }
    let mut others = members.iter();
    let equal = each_sorted(a, &mut scratch, |name, value, _| {
        others
            .next()
            .is_some_and(|&(other, held)| key_is(name, other) && same(value, held))
    });
    equal && others.next().is_none()
}
