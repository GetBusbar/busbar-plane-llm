// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Pass-through JSON as text in the plane's own spelling: [`respell`] writes a value there once,
//! [`Canon`] is text known to be in it (so writing it is a copy and its members are already in name
//! order), [`Scratch`] is the index one re-spelling uses.

use super::read::{past_ws, Raw, Str, Unescaped};
use super::write::{push_string, put_lexeme_bytes};
use busbar_plugin_sdk::spans::{scan, string_end, value_end};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// How many members an object whose names are out of order is sorted in place for. A wider one is
/// put in order through a map, so its cost stays near its size and not the square of it.
const FEW_UNSORTED: usize = 32;

/// One member of an object being re-spelled: where its name and its value lie.
#[derive(Clone, Copy, Debug)]
struct Entry {
    key: (usize, usize),
    value: (usize, usize),
    /// The value's place in [`Scratch::nodes`] when it is an object or an array and the text was
    /// indexed ([`index`]); read for nothing else.
    node: usize,
}

/// One object or array of an indexed text, in the order they open.
#[derive(Clone, Copy, Debug)]
struct Node {
    /// One past its closing bracket (while it is still open: the node that holds it).
    end: usize,
    /// The first node after the ones it holds.
    next: usize,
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
    /// Where the objects and arrays of the value being re-spelled end, so no level looks again.
    nodes: Vec<Node>,
    /// Canonical text staged by the seam functions that open a writer over a pass-through value.
    pub text: Vec<u8>,
}

/// Two member names, as written, in the order of their decoded bytes. Names that spell no escape
/// are compared as they lie.
fn key_cmp(a: &[u8], b: &[u8]) -> Ordering {
    match (unescaped_key(a), unescaped_key(b)) {
        (Some(x), Some(y)) => x.cmp(y),
        _ => Unescaped::of(a).cmp(Unescaped::of(b)),
    }
}

/// What a quoted name holds, when it spells no escape.
fn unescaped_key(quoted: &[u8]) -> Option<&[u8]> {
    quoted
        .get(1..quoted.len().saturating_sub(1))
        .filter(|inner| !inner.contains(&b'\\'))
}

/// A member name as written, ordered by what it says ([`key_cmp`]).
struct KeyOrd<'a>(&'a [u8]);
impl PartialEq for KeyOrd<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for KeyOrd<'_> {}
impl PartialOrd for KeyOrd<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for KeyOrd<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        key_cmp(self.0, other.0)
    }
}

/// The members of one object being gathered at the end of the reused index: always in name order,
/// one per name, the last written. Members met in name order are appended and nothing else is
/// done; only a wide object that is out of order is sorted through a map.
struct Run<'o, 'e> {
    object: &'o [u8],
    entries: &'e mut Vec<Entry>,
    base: usize,
    wide: Option<BTreeMap<KeyOrd<'o>, Entry>>,
}

impl<'o, 'e> Run<'o, 'e> {
    fn new(object: &'o [u8], entries: &'e mut Vec<Entry>) -> Self {
        let base = entries.len();
        Self {
            object,
            entries,
            base,
            wide: None,
        }
    }

    fn put(&mut self, entry: Entry) {
        let object = self.object;
        let key = key_bytes(object, &entry);
        if let Some(wide) = &mut self.wide {
            wide.insert(KeyOrd(key), entry);
            return;
        }
        let run = &self.entries[self.base..];
        let after_last = run
            .last()
            .is_none_or(|last| key_cmp(key_bytes(object, last), key).is_lt());
        if after_last {
            self.entries.push(entry);
            return;
        }
        let found = run.binary_search_by(|held| key_cmp(key_bytes(object, held), key));
        match found {
            Ok(at) => self.entries[self.base + at] = entry,
            Err(at) if run.len() < FEW_UNSORTED => self.entries.insert(self.base + at, entry),
            Err(_) => {
                let mut wide = BTreeMap::new();
                for held in self.entries.drain(self.base..) {
                    wide.insert(KeyOrd(key_bytes(object, &held)), held);
                }
                wide.insert(KeyOrd(key), entry);
                self.wide = Some(wide);
            }
        }
    }

    /// Where the members lie in the index.
    fn done(self) -> (usize, usize) {
        if let Some(wide) = self.wide {
            self.entries.extend(wide.into_values());
        }
        (self.base, self.entries.len())
    }
}

/// The members of `object` pushed on `entries` in name order, the last of a repeated name; where
/// they lie in `entries`. `None`, and nothing pushed, when `object` cannot be read as one.
fn sort_run(object: &[u8], entries: &mut Vec<Entry>) -> Option<(usize, usize)> {
    let mut run = Run::new(object, entries);
    let walked = scan(object, 0, |m| {
        run.put(Entry {
            key: (m.key_start, m.key_start + m.raw_key.len()),
            value: (m.value_start, m.value_end),
            node: 0,
        });
    });
    let (base, end) = run.done();
    if walked.is_none() {
        entries.truncate(base);
        return None;
    }
    Some((base, end))
}

/// Where every object and array of `text`, one value, ends: one pass, in the order they open.
/// False when one does not. A value that is neither has nothing to index.
fn index(text: &[u8], nodes: &mut Vec<Node>) -> bool {
    /// The holder of the outermost value.
    const NONE: usize = usize::MAX;
    nodes.clear();
    if !matches!(text.first(), Some(b'{' | b'[')) {
        return true;
    }
    let mut at = 0;
    let mut open = NONE;
    while let Some(byte) = text.get(at) {
        match byte {
            b'"' => match string_end(text, at) {
                Some(end) => at = end,
                None => return false,
            },
            b'{' | b'[' => {
                let this = nodes.len();
                nodes.push(Node { end: open, next: 0 });
                open = this;
                at += 1;
            }
            b'}' | b']' => {
                at += 1;
                let next = nodes.len();
                let Some(node) = nodes.get_mut(open) else {
                    return false;
                };
                open = node.end;
                *node = Node { end: at, next };
                if open == NONE {
                    #[cfg(test)]
                    tests::count(at);
                    return true;
                }
            }
            _ => at += 1,
        }
    }
    false
}

/// One past the value at `start`. An object or an array is the next node, `child`, which is moved
/// past it: only a string, a number or a word is read to find its end.
fn end_at(text: &[u8], nodes: &[Node], start: usize, child: &mut usize) -> Option<usize> {
    if matches!(text.get(start)?, b'{' | b'[') {
        let node = nodes.get(*child)?;
        *child = node.next;
        return Some(node.end);
    }
    let end = value_end(text, start)?;
    #[cfg(test)]
    tests::count(end - start);
    Some(end)
}

/// The members of the object at `start`, node `node` of the index, in the order written; `None`
/// when it cannot be read.
fn walk_indexed(
    text: &[u8],
    nodes: &[Node],
    (start, node): (usize, usize),
    mut each: impl FnMut(Entry),
) -> Option<()> {
    let mut child = node + 1;
    let mut at = past_ws(text, start + 1);
    if text.get(at) == Some(&b'}') {
        return Some(());
    }
    loop {
        let key_end = string_end(text, at)?;
        #[cfg(test)]
        tests::count(key_end - at);
        let colon = past_ws(text, key_end);
        if text.get(colon) != Some(&b':') {
            return None;
        }
        let value = past_ws(text, colon + 1);
        let node = child;
        let end = end_at(text, nodes, value, &mut child)?;
        each(Entry {
            key: (at, key_end),
            value: (value, end),
            node,
        });
        let after = past_ws(text, end);
        match text.get(after)? {
            b',' => at = past_ws(text, after + 1),
            b'}' => return Some(()),
            _ => return None,
        }
    }
}

/// Append `value` spelled as the plane's tree wrote it: members in name order, the last of a
/// repeated name, strings re-escaped, no whitespace, and every number's lexeme VERBATIM. False when
/// `value` could not be read; `out` is then truncated to its length on entry.
pub fn respell(value: Raw<'_>, out: &mut Vec<u8>, scratch: &mut Scratch) -> bool {
    let mark = out.len();
    let held = scratch.entries.len();
    let text = value.bytes();
    let sound = index(text, &mut scratch.nodes)
        && Speller {
            text,
            nodes: &scratch.nodes,
            entries: &mut scratch.entries,
            out,
        }
        .value((0, text.len()), 0)
        .is_some();
    if !sound {
        out.truncate(mark);
        scratch.entries.truncate(held);
    }
    sound
}

/// One re-spelling: the value as written, where its objects and arrays end, and where it is
/// written to. Each part returns `None` when it cannot be read.
struct Speller<'v, 's> {
    text: &'v [u8],
    nodes: &'s [Node],
    entries: &'s mut Vec<Entry>,
    out: &'s mut Vec<u8>,
}

impl Speller<'_, '_> {
    /// The value at `start..end`; `node` is its place in the index when it is an object or an
    /// array.
    fn value(&mut self, (start, end): (usize, usize), node: usize) -> Option<()> {
        let value = self.text.get(start..end)?;
        match value.first()? {
            b'{' => self.object(start, node),
            b'[' => self.array(start, node),
            b'"' => {
                push_string(self.out, Unescaped::of(value));
                Some(())
            }
            _ => {
                put_lexeme_bytes(self.out, value);
                Some(())
            }
        }
    }

    fn array(&mut self, start: usize, node: usize) -> Option<()> {
        let text = self.text;
        self.out.push(b'[');
        let mut child = node + 1;
        let mut at = past_ws(text, start + 1);
        if text.get(at) == Some(&b']') {
            self.out.push(b']');
            return Some(());
        }
        loop {
            let node = child;
            let end = end_at(text, self.nodes, at, &mut child)?;
            self.value((at, end), node)?;
            let after = past_ws(text, end);
            match text.get(after)? {
                b',' => {
                    self.out.push(b',');
                    at = past_ws(text, after + 1);
                }
                b']' => {
                    self.out.push(b']');
                    return Some(());
                }
                _ => return None,
            }
        }
    }

    fn object(&mut self, start: usize, node: usize) -> Option<()> {
        let text = self.text;
        let mut run = Run::new(text, self.entries);
        let walked = walk_indexed(text, self.nodes, (start, node), |entry| run.put(entry));
        let (base, end) = run.done();
        walked?;
        self.out.push(b'{');
        for at in base..end {
            let entry = self.entries[at];
            if at > base {
                self.out.push(b',');
            }
            push_string(self.out, Unescaped::of(key_bytes(text, &entry)));
            self.out.push(b':');
            self.value(entry.value, entry.node)?;
        }
        self.out.push(b'}');
        self.entries.truncate(base);
        Some(())
    }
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
    let mut sound = true;
    for at in base..end {
        let entry = scratch.entries[at];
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

    /// The members, in name order.
    #[must_use]
    pub fn members(self) -> Members<'a> {
        Members::new(self.0)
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

#[cfg(test)]
mod tests {
    use super::super::doc;
    use super::{key_cmp, respell, sort_run, Entry, Scratch, FEW_UNSORTED};
    use std::cell::Cell;

    thread_local! {
        /// The bytes read to find where values and names end.
        static SCANNED: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn count(bytes: usize) {
        SCANNED.with(|scanned| scanned.set(scanned.get() + bytes));
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// The members of `object` the index holds, as written.
    fn members(object: &str) -> Vec<(String, String)> {
        let mut entries = vec![
            Entry {
                key: (0, 0),
                value: (0, 0),
                node: 0,
            };
            2
        ];
        let (base, end) = sort_run(object.as_bytes(), &mut entries).expect("an object");
        assert_eq!((base, end), (2, entries.len()), "{object}");
        entries[base..]
            .iter()
            .map(|e| {
                let b = object.as_bytes();
                (text(&b[e.key.0..e.key.1]), text(&b[e.value.0..e.value.1]))
            })
            .collect()
    }

    /// The same by a stable sort of every member, the last of a repeated name kept.
    fn members_by_sort(object: &str) -> Vec<(String, String)> {
        let mut all = Vec::new();
        busbar_plugin_sdk::spans::scan(object.as_bytes(), 0, |m| {
            all.push((
                text(m.raw_key),
                text(&object.as_bytes()[m.value_start..m.value_end]),
            ));
        })
        .expect("an object");
        all.sort_by(|a, b| key_cmp(a.0.as_bytes(), b.0.as_bytes()));
        let mut kept: Vec<(String, String)> = Vec::new();
        for member in all {
            match kept.last_mut() {
                Some(last) if key_cmp(last.0.as_bytes(), member.0.as_bytes()).is_eq() => {
                    *last = member;
                }
                _ => kept.push(member),
            }
        }
        kept
    }

    fn object_of(names: impl Iterator<Item = String>) -> String {
        let members: Vec<String> = names
            .enumerate()
            .map(|(value, name)| format!("\"{name}\": {value}"))
            .collect();
        format!("{{ {} }}", members.join(" , "))
    }

    #[test]
    fn the_index_holds_what_a_sort_of_every_member_holds() {
        let name = |n: usize| format!("k{n:03}");
        for width in [0, 1, 2, FEW_UNSORTED, FEW_UNSORTED + 1, 300] {
            let shapes = [
                object_of((0..width).map(name)),
                object_of((0..width).rev().map(name)),
                object_of((0..width).map(|n| name(n * 7 % 11))),
                object_of((0..width).map(|n| name(n * 101 % 307))),
                object_of((0..width).chain(0..width).map(name)),
            ];
            for shape in shapes {
                assert_eq!(members(&shape), members_by_sort(&shape), "{shape}");
            }
        }
        for shape in [
            r#"{"b":1,"a":2,"b":3,"\u0061z":4,"az":5}"#,
            r#"{"a!":1,"a":2,"":3,"\n":4,"\"":5}"#,
            r#"{"\u00e9":1,"é":2,"z":3,"\ud83e\udd80":4,"🦀":5}"#,
        ] {
            assert_eq!(members(shape), members_by_sort(shape), "{shape}");
        }
    }

    #[test]
    fn an_object_that_cannot_be_read_leaves_the_index_as_it_was() {
        let mut entries = Vec::new();
        for broken in ["{\"b\":1,\"a\":2", "{\"b\":1,\"a\"}", "[1]", ""] {
            assert!(
                sort_run(broken.as_bytes(), &mut entries).is_none(),
                "{broken}"
            );
            assert!(entries.is_empty(), "{broken}");
        }
    }

    #[test]
    fn nested_containers_are_respelled_where_they_lie() {
        let written = r#" { "z" : [ ] , "y" : [ { } , [ 1 , { "b" : "}" , "a" : [ "]" ] } ] , 2 ] ,
            "x" : { "q" : { "p" : null } , "q" : { "o" : true } } , "w" : "\u0061" } "#;
        let mut scratch = Scratch::default();
        let mut out = Vec::new();
        for _ in 0..2 {
            out.clear();
            assert!(respell(doc(written), &mut out, &mut scratch));
            assert_eq!(
                text(&out),
                r#"{"w":"a","x":{"q":{"o":true}},"y":[{},[1,{"a":["]"],"b":"}"}],2],"z":[]}"#
            );
            assert!(scratch.entries.is_empty());
        }
    }

    #[test]
    fn a_deep_value_is_not_read_again_at_every_level() {
        const LEVELS: usize = 120;
        let mut deep = format!("\"{}\"", "x".repeat(64 * 1024));
        for level in 0..LEVELS {
            deep = if level % 2 == 0 {
                format!("{{\"b\":1,\"a\":{deep}}}")
            } else {
                format!("[{deep},2]")
            };
        }
        let value = doc(&deep);
        SCANNED.with(|scanned| scanned.set(0));
        let mut out = Vec::new();
        assert!(respell(value, &mut out, &mut Scratch::default()));
        let scanned = SCANNED.with(Cell::get);
        assert_eq!(out.len(), deep.len());
        assert!(
            scanned > 0 && scanned <= 3 * deep.len(),
            "{scanned} bytes read of {}",
            deep.len()
        );
    }
}
