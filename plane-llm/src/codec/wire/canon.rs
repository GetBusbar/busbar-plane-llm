// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Pass-through JSON as text in the plane's own spelling: [`respell`] writes a value there once,
//! [`Canon`] is text known to be in it (so writing it is a copy and its members are already in name
//! order), [`Scratch`] is the index one re-spelling uses.

use super::read::{key_is, past_ws, Raw, Str, Unescaped};
use super::write::{push_string, put_lexeme_bytes};
use busbar_contract::spans::{scan, string_end, value_end};

/// One member of an object being re-spelled: where its name and its value lie.
#[derive(Clone, Copy, Debug)]
struct Entry {
    key: (usize, usize),
    value: (usize, usize),
}

fn key_bytes<'o>(object: &'o [u8], entry: &Entry) -> &'o [u8] {
    &object[entry.key.0..entry.key.1]
}

/// The op's reused index for putting an object's members in name order, and one text buffer for
/// the places that stage canonical text. Held once per exchange, passed down by `&mut`, never made
/// in a marked fn: its memory is allocated when a pass-through value is first read and released
/// with its owner (no pool, no table made at boot).
#[derive(Debug, Default)]
pub struct Scratch {
    entries: Vec<Entry>,
    /// Canonical text staged by the seam functions that open a writer over a pass-through value.
    pub text: Vec<u8>,
}

/// The members of `object` pushed on `entries` in name order, a repeated name's members in the
/// order written; where they lie in `entries`.
fn sort_run(object: &[u8], entries: &mut Vec<Entry>) -> Option<(usize, usize)> {
    let base = entries.len();
    let walked = scan(object, 0, |m| {
        let new = Entry {
            key: (m.key_start, m.key_start + m.raw_key.len()),
            value: (m.value_start, m.value_end),
        };
        // Ordered at insert by unescaped name; a repeated name goes after its earlier members, so
        // those stay in the order written.
        let at = base
            + entries[base..].partition_point(|e| {
                Unescaped::of(key_bytes(object, e)).cmp(Unescaped::of(key_bytes(object, &new)))
                    != core::cmp::Ordering::Greater
            });
        entries.insert(at, new);
    });
    if walked.is_none() {
        entries.truncate(base);
        return None;
    }
    Some((base, entries.len()))
}

/// Append `value` spelled as the plane's tree wrote it: members in name order, the last of a
/// repeated name, strings re-escaped, no whitespace, and every number's lexeme VERBATIM. False when
/// `value` could not be read; `out` is then truncated to its length on entry.
pub fn respell(value: Raw<'_>, out: &mut Vec<u8>, scratch: &mut Scratch) -> bool {
    let mark = out.len();
    let sound = respell_bytes(value.bytes(), out, &mut scratch.entries);
    if !sound {
        out.truncate(mark);
    }
    sound
}

fn respell_bytes(value: &[u8], out: &mut Vec<u8>, entries: &mut Vec<Entry>) -> bool {
    match value.first() {
        Some(b'{') => respell_object(value, out, entries),
        Some(b'[') => {
            out.push(b'[');
            let mut first = true;
            for elem in super::read::Elems::new(value) {
                if !first {
                    out.push(b',');
                }
                first = false;
                if !respell_bytes(elem.bytes(), out, entries) {
                    return false;
                }
            }
            out.push(b']');
            true
        }
        Some(b'"') => {
            push_string(out, Unescaped::of(value));
            true
        }
        Some(_) => {
            put_lexeme_bytes(out, value);
            true
        }
        None => false,
    }
}

fn respell_object(object: &[u8], out: &mut Vec<u8>, entries: &mut Vec<Entry>) -> bool {
    let Some((base, end)) = sort_run(object, entries) else {
        return false;
    };
    out.push(b'{');
    let mut first = true;
    let mut at = base;
    while at < end {
        let entry = entries[at];
        at += 1;
        if at < end && key_is(key_bytes(object, &entry), key_bytes(object, &entries[at])) {
            continue;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        push_string(out, Unescaped::of(key_bytes(object, &entry)));
        out.push(b':');
        if !respell_bytes(&object[entry.value.0..entry.value.1], out, entries) {
            entries.truncate(base);
            return false;
        }
    }
    out.push(b'}');
    entries.truncate(base);
    true
}

/// Each member of the object `document` that a tree would hold (the last of a name), in name order,
/// as `(name as written, value)`, to `each`, which says whether to go on. False when `document` is
/// no object, or `each` stopped.
pub(super) fn each_sorted<'o>(
    document: &'o [u8],
    scratch: &mut Scratch,
    mut each: impl FnMut(&'o [u8], &'o [u8], &mut Scratch) -> bool,
) -> bool {
    let Some((base, end)) = sort_run(document, &mut scratch.entries) else {
        return false;
    };
    let mut at = base;
    let mut sound = true;
    while at < end {
        let entry = scratch.entries[at];
        at += 1;
        if at < end
            && key_is(
                key_bytes(document, &entry),
                key_bytes(document, &scratch.entries[at]),
            )
        {
            continue;
        }
        let (key, value) = (
            key_bytes(document, &entry),
            &document[entry.value.0..entry.value.1],
        );
        if !each(key, value, scratch) {
            sound = false;
            break;
        }
    }
    scratch.entries.truncate(base);
    sound
}

/// JSON text known to be in the plane's spelling. Writing it is a copy; its members are in name
/// order.
#[derive(Clone, Copy)]
pub struct Canon<'a>(&'a [u8]);

impl<'a> Canon<'a> {
    /// `bytes`, which the caller knows to be one value in the plane's spelling (written by
    /// [`respell`], or by the plane's own tree writer).
    pub(crate) const fn from_canonical(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    /// The text.
    #[must_use]
    pub const fn bytes(self) -> &'a [u8] {
        self.0
    }

    /// The value as a [`Raw`]: every reader of `Raw` applies.
    #[must_use]
    pub const fn raw(self) -> Raw<'a> {
        Raw::new(self.0)
    }

    /// The member named `key`.
    #[must_use]
    pub fn member(self, key: &str) -> Option<Canon<'a>> {
        self.raw().member(key).map(|value| Canon(value.bytes()))
    }

    /// The members, in name order.
    #[must_use]
    pub fn members(self) -> Members<'a> {
        Members::new(self.0)
    }

    /// The elements, in order.
    pub fn elems(self) -> impl Iterator<Item = Canon<'a>> {
        self.raw().elems().map(|value| Canon(value.bytes()))
    }
}

/// The members of a canonical object: name and value, in name order.
#[derive(Clone)]
pub struct Members<'a> {
    b: &'a [u8],
    at: usize,
    done: bool,
}

impl<'a> Members<'a> {
    fn new(b: &'a [u8]) -> Self {
        let open = past_ws(b, 0);
        let is_object = b.get(open) == Some(&b'{');
        Self {
            b,
            at: open + 1,
            done: !is_object,
        }
    }
}

impl<'a> Iterator for Members<'a> {
    type Item = (Str<'a>, Canon<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let start = past_ws(self.b, self.at);
        if self.b.get(start) == Some(&b'}') {
            self.done = true;
            return None;
        }
        let member = (|| {
            let key_end = string_end(self.b, start)?;
            let colon = past_ws(self.b, key_end);
            if self.b.get(colon) != Some(&b':') {
                return None;
            }
            let value_start = past_ws(self.b, colon + 1);
            let end = value_end(self.b, value_start)?;
            Some((key_end, value_start, end))
        })();
        let Some((key_end, value_start, end)) = member else {
            self.done = true;
            return None;
        };
        let after = past_ws(self.b, end);
        match self.b.get(after) {
            Some(b',') => self.at = after + 1,
            Some(b'}') => self.at = after,
            _ => self.done = true,
        }
        Some((
            Str::new(self.b.get(start..key_end)?),
            Canon(self.b.get(value_start..end)?),
        ))
    }
}
