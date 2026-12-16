// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Writing JSON once, in key order, into the buffer the plane hands the kernel: the `put_*`
//! functions write one scalar, [`Obj`] and [`Arr`] one container. They hold no buffer of their own;
//! the only bytes they touch are `out`. An [`Obj`] that is not closed leaves `out` unbalanced.

use super::canon::Canon;
#[cfg(test)]
use super::read::Num;
use super::read::{Str, Unescaped};
use crate::codec::json;

/// Append `bytes` with `serde_json`'s string escapes (no surrounding quotes), copying unescaped
/// runs in chunks.
fn push_escaped_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    let mut start = 0;
    let mut buf = [0u8; 6];
    for (i, &byte) in bytes.iter().enumerate() {
        if let Some(n) = super::read::escape(byte, &mut buf) {
            if start < i {
                out.extend_from_slice(&bytes[start..i]);
            }
            out.extend_from_slice(&buf[..n]);
            start = i + 1;
        }
    }
    if start < bytes.len() {
        out.extend_from_slice(&bytes[start..]);
    }
}

/// `content` as a JSON string, quotes included, appended to `out`: the escapes `serde_json` writes.
pub(super) fn push_string(out: &mut Vec<u8>, content: impl Iterator<Item = u8>) {
    out.push(b'"');
    let mut buf = [0u8; 6];
    for byte in content {
        match super::read::escape(byte, &mut buf) {
            Some(n) => out.extend_from_slice(&buf[..n]),
            None => out.push(byte),
        }
    }
    out.push(b'"');
}

/// `parts` joined as ONE JSON string (quotes and `serde_json`'s escapes once): the concatenation of the
/// pieces, without building it.
pub fn put_str_iter<'a>(out: &mut Vec<u8>, parts: impl Iterator<Item = &'a str>) {
    out.push(b'"');
    for part in parts {
        push_escaped_bytes(out, part.as_bytes());
    }
    out.push(b'"');
}

/// A number's lexeme, verbatim.
pub(super) fn put_lexeme_bytes(out: &mut Vec<u8>, lexeme: &[u8]) {
    out.extend_from_slice(lexeme);
}

/// `text` as a JSON string: quotes and `serde_json`'s escapes.
#[inline(never)]
pub fn put_str(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    push_escaped_bytes(out, text.as_bytes());
    out.push(b'"');
}

/// The pieces of one text, end to end, as one JSON string (no joined copy is made).
#[inline(never)]
pub fn put_str_parts(out: &mut Vec<u8>, parts: &[&str]) {
    out.push(b'"');
    for part in parts {
        push_escaped_bytes(out, part.as_bytes());
    }
    out.push(b'"');
}

/// A caller's string, re-spelled as the tree wrote it (decoded, then escaped as `put_str` does).
#[cfg(test)]
pub fn put_text(out: &mut Vec<u8>, text: Str<'_>) {
    push_string(out, Unescaped::of(text.bytes()));
}

/// An unsigned integer.
#[inline(never)]
pub fn put_u64(out: &mut Vec<u8>, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

/// A signed integer.
#[inline(never)]
pub fn put_i64(out: &mut Vec<u8>, n: i64) {
    if n < 0 {
        out.push(b'-');
    }
    put_u64(out, n.unsigned_abs());
}

/// A float as the plane's JSON writer spells it; `null` when it is not finite.
#[inline(never)]
pub fn put_f64(out: &mut Vec<u8>, n: f64) {
    if n.is_finite() {
        json::write_into(out, &n);
    } else {
        put_null(out);
    }
}

/// `true` or `false`.
pub fn put_bool(out: &mut Vec<u8>, b: bool) {
    out.extend_from_slice(if b { b"true" } else { b"false" });
}

/// `null`.
pub fn put_null(out: &mut Vec<u8>) {
    out.extend_from_slice(b"null");
}

/// The caller's lexeme, verbatim.
#[cfg(test)]
pub fn put_lexeme(out: &mut Vec<u8>, n: Num<'_>) {
    put_lexeme_bytes(out, n.lexeme().as_bytes());
}

/// Canonical JSON text written as one JSON string (OpenAI `arguments`): the text, escaped.
#[inline(never)]
pub fn put_embedded(out: &mut Vec<u8>, canon: Canon<'_>) {
    out.push(b'"');
    push_escaped_bytes(out, canon.bytes());
    out.push(b'"');
}

/// A number a writer decided, written as today's writer spells it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NumOut {
    /// An unsigned integer.
    U64(u64),
    /// A signed integer.
    I64(i64),
    /// A float (`null` when not finite).
    F64(f64),
    /// An exact decimal count, written as its `Serialize` impl writes it.
    Count(busbar_plugin_sdk::count::Count),
    /// `null`.
    Null,
}

/// `io::Write` onto a formatter, for the JSON writer's output.
struct Sink<'a, 'b>(&'a mut core::fmt::Formatter<'b>);

impl std::io::Write for Sink<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let text = core::str::from_utf8(buf)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        self.0
            .write_str(text)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::Other))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl core::fmt::Display for NumOut {
    /// The same text [`put_num`] writes.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            NumOut::U64(n) => write!(f, "{n}"),
            NumOut::I64(n) => write!(f, "{n}"),
            NumOut::F64(n) if n.is_finite() => {
                busbar_plugin_sdk::json::to_writer(Sink(f), &n).map_err(|_| core::fmt::Error)
            }
            NumOut::F64(_) | NumOut::Null => f.write_str("null"),
            NumOut::Count(count) => {
                busbar_plugin_sdk::json::to_writer(Sink(f), &count).map_err(|_| core::fmt::Error)
            }
        }
    }
}

/// A [`NumOut`], written.
#[inline(never)]
pub fn put_num(out: &mut Vec<u8>, n: NumOut) {
    match n {
        NumOut::U64(n) => put_u64(out, n),
        NumOut::I64(n) => put_i64(out, n),
        NumOut::F64(n) => put_f64(out, n),
        NumOut::Count(count) => json::write_into(out, &count),
        NumOut::Null => put_null(out),
    }
}

/// What happens when the pass-through object under an `Obj` holds a name the writer also writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clash {
    /// The pass-through member is written and the writer's is not.
    RestWins,
    /// The writer's member is written and the pass-through one is not.
    FixedWins,
}

/// Where an `Obj` stood, for taking back a member that turned out empty.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    len: usize,
    first: bool,
    last: (usize, usize),
    consumed: usize,
}

/// The name of a pass-through member: as written in canonical text, or as a plain string.
#[derive(Clone, Copy)]
enum RestKey<'r> {
    Wire(Str<'r>),
    Plain(&'r str),
}

impl RestKey<'_> {
    fn cmp_str(self, key: &str) -> core::cmp::Ordering {
        match self {
            RestKey::Wire(text) => text.cmp_str(key),
            RestKey::Plain(text) => text.as_bytes().cmp(key.as_bytes()),
        }
    }

    fn named_in(self, names: &[&str]) -> bool {
        names.iter().any(|name| match self {
            RestKey::Wire(text) => text.is(name),
            RestKey::Plain(text) => text == *name,
        })
    }
}

type RestItem<'r> = (RestKey<'r>, &'r [u8]);

/// The pass-through members an `Obj` writes between its own, in name order.
#[derive(Clone)]
enum Rest<'r> {
    None,
    Canon(super::canon::Members<'r>),
    Extra(std::collections::btree_map::Iter<'r, std::borrow::Cow<'r, str>, json::RawJson>),
}

impl<'r> Rest<'r> {
    fn next_item(&mut self) -> Option<RestItem<'r>> {
        match self {
            Rest::None => None,
            Rest::Canon(members) => members
                .next()
                .map(|(key, value)| (RestKey::Wire(key), value.bytes())),
            Rest::Extra(members) => members
                .next()
                .map(|(key, value)| (RestKey::Plain(key), value.canon().bytes())),
        }
    }
}

/// One JSON object being written into `out`. Members are written in key order (byte order of the
/// names). [`Obj::key`] debug-asserts it: a name not greater than the one before it panics in tests
/// with both names in the message. Members of the pass-through object `rest` (canonical text, so
/// already in key order) are written between the writer's own, each at its place.
pub struct Obj<'o, 'r> {
    out: &'o mut Vec<u8>,
    first: bool,
    rest: Rest<'r>,
    all: Rest<'r>,
    pending: Option<RestItem<'r>>,
    consumed: usize,
    skip: &'r [&'r str],
    clash: Clash,
    last: (usize, usize),
}

impl<'o> Obj<'o, 'static> {
    /// An object with no pass-through members; writes `{`.
    pub fn open(out: &'o mut Vec<u8>) -> Self {
        out.push(b'{');
        Self::over(out, Rest::None, &[], Clash::RestWins)
    }
}

impl<'o, 'r> Obj<'o, 'r> {
    fn over(out: &'o mut Vec<u8>, rest: Rest<'r>, skip: &'r [&'r str], clash: Clash) -> Self {
        let start = out.len();
        Self {
            out,
            first: true,
            all: rest.clone(),
            rest,
            pending: None,
            consumed: 0,
            skip,
            clash,
            last: (start, start),
        }
    }

    /// An object over a pass-through object; writes `{`. Members of `rest` named in `skip` are
    /// never written.
    #[inline(never)]
    pub fn open_over(
        out: &'o mut Vec<u8>,
        rest: Canon<'r>,
        skip: &'r [&'r str],
        clash: Clash,
    ) -> Self {
        out.push(b'{');
        Self::over(out, Rest::Canon(rest.members()), skip, clash)
    }

    /// As [`Obj::open_over`], the pass-through members read from the IR's ordered map.
    #[inline(never)]
    pub fn open_over_extra(
        out: &'o mut Vec<u8>,
        extra: &'r json::ExtraOf<'r>,
        skip: &'r [&'r str],
        clash: Clash,
    ) -> Self {
        out.push(b'{');
        Self::over(out, Rest::Extra(extra.iter()), skip, clash)
    }

    fn peek(&mut self) -> Option<RestItem<'r>> {
        if self.pending.is_none() {
            self.pending = self.rest.next_item();
        }
        self.pending
    }

    fn take(&mut self) {
        if self.pending.take().is_some() {
            self.consumed += 1;
        }
    }

    #[inline(never)]
    fn put_rest(&mut self, key: RestKey<'_>, value: &[u8]) {
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
        let start = self.out.len();
        match key {
            RestKey::Wire(text) => self.out.extend_from_slice(text.bytes()),
            RestKey::Plain(text) => put_str(self.out, text),
        }
        self.last = (start, self.out.len());
        self.out.push(b':');
        self.out.extend_from_slice(value);
    }

    /// Write every pass-through member that sorts before `key`; whether the pass-through object
    /// holds `key` and wins, in which case that member is written too.
    #[inline(never)]
    fn flush_before(&mut self, key: &str) -> bool {
        while let Some((name, value)) = self.peek() {
            let order = name.cmp_str(key);
            if order == core::cmp::Ordering::Greater {
                break;
            }
            self.take();
            let skipped = name.named_in(self.skip);
            if order == core::cmp::Ordering::Less {
                if !skipped {
                    self.put_rest(name, value);
                }
                continue;
            }
            if self.clash == Clash::RestWins && !skipped {
                self.put_rest(name, value);
                return true;
            }
            break;
        }
        false
    }

    /// Begin member `key`: first writes every pass-through member that sorts before it, then
    /// `,"key":`. Returns the buffer to write the value into. `None`: the pass-through object holds
    /// `key` and wins ([`Clash::RestWins`]); that member is already written and the caller writes
    /// nothing.
    #[inline(never)]
    pub fn key(&mut self, key: &str) -> Option<&mut Vec<u8>> {
        debug_assert!(
            self.last.0 == self.last.1
                || Unescaped::of(self.out.get(self.last.0..self.last.1).unwrap_or_default())
                    .cmp(key.bytes())
                    == core::cmp::Ordering::Less,
            "object members out of key order: {:?} then {key:?}",
            Str::new(self.out.get(self.last.0..self.last.1).unwrap_or_default()),
        );
        if self.flush_before(key) {
            return None;
        }
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
        let start = self.out.len();
        put_str(self.out, key);
        self.last = (start, self.out.len());
        self.out.push(b':');
        Some(&mut *self.out)
    }

    /// Member `key` as a string.
    #[inline(never)]
    pub fn str(&mut self, key: &str, value: &str) {
        if let Some(out) = self.key(key) {
            put_str(out, value);
        }
    }

    /// Member `key` as a caller's string, re-spelled.
    #[cfg(test)]
    pub fn text(&mut self, key: &str, value: Str<'_>) {
        if let Some(out) = self.key(key) {
            put_text(out, value);
        }
    }

    /// Member `key` as a boolean.
    #[inline(never)]
    pub fn bool(&mut self, key: &str, value: bool) {
        if let Some(out) = self.key(key) {
            put_bool(out, value);
        }
    }

    /// Member `key` as an unsigned integer.
    #[inline(never)]
    pub fn u64(&mut self, key: &str, value: u64) {
        if let Some(out) = self.key(key) {
            put_u64(out, value);
        }
    }

    /// Member `key` as a signed integer.
    #[inline(never)]
    pub fn i64(&mut self, key: &str, value: i64) {
        if let Some(out) = self.key(key) {
            put_i64(out, value);
        }
    }

    /// Member `key` as a float.
    #[cfg(test)]
    pub fn f64(&mut self, key: &str, value: f64) {
        if let Some(out) = self.key(key) {
            put_f64(out, value);
        }
    }

    /// Member `key` as a decided number.
    #[inline(never)]
    pub fn num(&mut self, key: &str, value: NumOut) {
        if let Some(out) = self.key(key) {
            put_num(out, value);
        }
    }

    /// Member `key` as `null`.
    #[inline(never)]
    pub fn null(&mut self, key: &str) {
        if let Some(out) = self.key(key) {
            put_null(out);
        }
    }

    /// Member `key` as a pass-through value: a copy.
    #[inline(never)]
    pub fn canon(&mut self, key: &str, value: Canon<'_>) {
        if let Some(out) = self.key(key) {
            out.extend_from_slice(value.bytes());
        }
    }

    /// Member `key` as a pass-through value written as a JSON string.
    #[inline(never)]
    pub fn embedded(&mut self, key: &str, value: Canon<'_>) {
        if let Some(out) = self.key(key) {
            put_embedded(out, value);
        }
    }

    /// Member `key` as a nested object.
    pub fn obj(&mut self, key: &str) -> Option<Obj<'_, 'static>> {
        let out = self.key(key)?;
        Some(Obj::open(out))
    }

    /// Member `key` as a nested object over a pass-through object.
    pub fn obj_over<'x>(
        &mut self,
        key: &str,
        rest: Canon<'x>,
        skip: &'x [&'x str],
        clash: Clash,
    ) -> Option<Obj<'_, 'x>> {
        let out = self.key(key)?;
        Some(Obj::open_over(out, rest, skip, clash))
    }

    /// Member `key` as a nested array.
    pub fn arr(&mut self, key: &str) -> Option<Arr<'_>> {
        let out = self.key(key)?;
        Some(Arr::open(out))
    }

    /// Where the object stands now.
    #[must_use]
    pub fn mark(&self) -> Mark {
        Mark {
            len: self.out.len(),
            first: self.first,
            last: self.last,
            consumed: self.consumed,
        }
    }

    /// Truncate `out` to `mark`, forget the member written since, and give back the pass-through
    /// members that were written since (they are written again at their place).
    #[inline(never)]
    pub fn undo(&mut self, mark: Mark) {
        self.out.truncate(mark.len);
        self.first = mark.first;
        self.last = mark.last;
        if mark.consumed < self.consumed {
            self.rest = self.all.clone();
            self.pending = None;
            self.consumed = 0;
            while self.consumed < mark.consumed && self.peek().is_some() {
                self.take();
            }
        }
    }

    /// Write the remaining pass-through members, then `}`.
    #[inline(never)]
    pub fn close(mut self) {
        while let Some((name, value)) = self.peek() {
            self.take();
            if !name.named_in(self.skip) {
                self.put_rest(name, value);
            }
        }
        self.out.push(b'}');
    }
}

/// One JSON array being written into `out`.
pub struct Arr<'o> {
    out: &'o mut Vec<u8>,
    first: bool,
}

impl<'o> Arr<'o> {
    /// Writes `[`.
    pub fn open(out: &'o mut Vec<u8>) -> Self {
        out.push(b'[');
        Self { out, first: true }
    }

    /// Begin an element: writes `,` when needed; the element goes into the returned buffer.
    #[inline(never)]
    pub fn item(&mut self) -> &mut Vec<u8> {
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
        &mut *self.out
    }

    /// An element as a string.
    #[inline(never)]
    pub fn str(&mut self, value: &str) {
        put_str(self.item(), value);
    }

    /// An element as an unsigned integer.
    #[inline(never)]
    pub fn u64(&mut self, value: u64) {
        put_u64(self.item(), value);
    }

    /// An element as a pass-through value: a copy.
    #[cfg(test)]
    pub fn canon(&mut self, value: Canon<'_>) {
        self.item().extend_from_slice(value.bytes());
    }

    /// An element as a nested object.
    pub fn obj(&mut self) -> Obj<'_, 'static> {
        Obj::open(self.item())
    }

    /// An element as a nested array.
    #[cfg(test)]
    pub fn arr(&mut self) -> Arr<'_> {
        Arr::open(self.item())
    }

    /// Whether no element has been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.first
    }

    /// Writes `]`.
    pub fn close(self) {
        self.out.push(b']');
    }
}
