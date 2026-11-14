//! Read-only views over one validated JSON document, located in its own bytes.
//!
//! The document is validated once through the exact-number codec's depth guard, then members
//! are found where they lie: no tree, no owned keys, no copied numbers. A member read keeps the
//! last of duplicate keys and a number keeps its original lexeme, as the exact-value reader does.

use busbar_contract::{spans, Count};
use std::borrow::Cow;

/// One JSON value inside its document.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    doc: &'a [u8],
    start: usize,
    end: usize,
}

impl<'a> Node<'a> {
    /// The document's root, once the whole document reads as JSON within the depth bound.
    pub fn parse(doc: &'a [u8]) -> Option<Self> {
        crate::codec::json::parse::<serde::de::IgnoredAny>(doc).ok()?;
        let start = doc
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(doc.len());
        let end = spans::value_end(doc, start)?;
        Some(Node { doc, start, end })
    }

    fn raw(self) -> &'a [u8] {
        &self.doc[self.start..self.end]
    }

    /// The value's byte range in its document.
    pub fn range(self) -> std::ops::Range<usize> {
        self.start..self.end
    }

    /// The last member named `key`, when this is an object.
    pub fn get(self, key: &str) -> Option<Node<'a>> {
        let mut found = None;
        spans::scan(self.doc, self.start, |member| {
            if member.is(key) {
                found = Some(member.value());
            }
        })?;
        found.map(|span| Node {
            doc: self.doc,
            start: span.start,
            end: span.end,
        })
    }

    /// Whether this is an object.
    pub fn is_object(self) -> bool {
        self.raw().first() == Some(&b'{')
    }

    /// Whether this is a string.
    pub fn is_string(self) -> bool {
        self.raw().first() == Some(&b'"')
    }

    /// The decoded string, borrowed from the document unless it is written with escapes.
    pub fn as_str(self) -> Option<Cow<'a, str>> {
        let raw = self.raw();
        let inner = raw.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
        if inner.contains(&b'\\') {
            serde_json::from_slice::<String>(raw).ok().map(Cow::Owned)
        } else {
            std::str::from_utf8(inner).ok().map(Cow::Borrowed)
        }
    }

    /// Whether this is the string `text`.
    pub fn str_is(self, text: &str) -> bool {
        self.as_str().is_some_and(|s| s == text)
    }

    /// The boolean, when this is one.
    pub fn as_bool(self) -> Option<bool> {
        match self.raw() {
            b"true" => Some(true),
            b"false" => Some(false),
            _ => None,
        }
    }

    /// Whether this is `null`.
    pub fn is_null(self) -> bool {
        self.raw() == b"null"
    }

    fn number(self) -> Option<&'a str> {
        let raw = self.raw();
        matches!(raw.first(), Some(b'-' | b'0'..=b'9'))
            .then(|| std::str::from_utf8(raw).ok())
            .flatten()
    }

    /// A non-negative exact count read from the number's original lexeme.
    pub fn count(self) -> Option<Count> {
        Count::parse(self.number()?)
            .ok()
            .filter(|n| !n.is_negative())
    }

    /// The number as a `u64` when its lexeme is one.
    pub fn as_u64(self) -> Option<u64> {
        self.number()?.parse().ok()
    }

    /// The number as an `i64` when its lexeme is one.
    pub fn as_i64(self) -> Option<i64> {
        self.number()?.parse().ok()
    }

    /// The elements, when this is an array.
    pub fn elements(self) -> Option<Elements<'a>> {
        (self.raw().first() == Some(&b'[')).then_some(Elements {
            doc: self.doc,
            at: self.start + 1,
            done: false,
        })
    }

    /// Whether every member key is one of `allowed`; `None` when this is not an object.
    pub fn keys_within(self, allowed: &[&str]) -> Option<bool> {
        let mut within = true;
        spans::scan(self.doc, self.start, |member| {
            within &= allowed.iter().any(|key| member.is(key));
        })?;
        Some(within)
    }

    /// Write this value as `serde_json` writes the value it parses to: compact, each object's
    /// members once in key order (the last of duplicate keys), strings escaped its way, numbers
    /// as written.
    pub fn write_canonical(self, out: &mut Vec<u8>) -> Option<()> {
        match self.raw().first()? {
            b'{' => {
                out.push(b'{');
                let mut last: Option<Cow<'a, str>> = None;
                loop {
                    // The least key past the last one written, and the value of its last member.
                    let mut next: Option<(Cow<'a, str>, Node<'a>)> = None;
                    let mut ok = true;
                    spans::scan(self.doc, self.start, |member| {
                        let key = Node {
                            doc: self.doc,
                            start: member.key_start,
                            end: member.key_start + member.raw_key.len(),
                        };
                        let Some(key) = key.as_str() else {
                            ok = false;
                            return;
                        };
                        if last.as_ref().is_some_and(|last| *key <= **last) {
                            return;
                        }
                        let value = Node {
                            doc: self.doc,
                            start: member.value_start,
                            end: member.value_end,
                        };
                        match &next {
                            Some((least, _)) if **least < *key => {}
                            _ => next = Some((key, value)),
                        }
                    })?;
                    if !ok {
                        return None;
                    }
                    let Some((key, value)) = next else {
                        break;
                    };
                    if last.is_some() {
                        out.push(b',');
                    }
                    serde_json::to_writer(&mut *out, &*key).ok()?;
                    out.push(b':');
                    value.write_canonical(out)?;
                    last = Some(key);
                }
                out.push(b'}');
            }
            b'[' => {
                out.push(b'[');
                for (i, element) in self.elements()?.enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    element.write_canonical(out)?;
                }
                out.push(b']');
            }
            b'"' => serde_json::to_writer(&mut *out, &*self.as_str()?).ok()?,
            _ => out.extend_from_slice(self.raw()),
        }
        Some(())
    }

    /// Visit every member key, decoded; `None` when this is not an object.
    pub fn each_key(self, mut each: impl FnMut(&str, Node<'a>)) -> Option<()> {
        let doc = self.doc;
        let mut ok = true;
        spans::scan(doc, self.start, |member| {
            let node = Node {
                doc,
                start: member.value_start,
                end: member.value_end,
            };
            let key = Node {
                doc: member.raw_key,
                start: 0,
                end: member.raw_key.len(),
            };
            match key.as_str() {
                Some(key) => each(&key, node),
                None => ok = false,
            }
        })?;
        ok.then_some(())
    }
}

/// The elements of one array, in order.
#[derive(Clone)]
pub struct Elements<'a> {
    doc: &'a [u8],
    at: usize,
    done: bool,
}

impl<'a> Iterator for Elements<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        if self.done {
            return None;
        }
        let start = skip_ws(self.doc, self.at);
        if self.doc.get(start) == Some(&b']') {
            self.done = true;
            return None;
        }
        let end = spans::value_end(self.doc, start)?;
        let next = skip_ws(self.doc, end);
        if self.doc.get(next) == Some(&b',') {
            self.at = next + 1;
        } else {
            self.done = true;
        }
        Some(Node {
            doc: self.doc,
            start,
            end,
        })
    }
}

fn skip_ws(doc: &[u8], mut at: usize) -> usize {
    while matches!(doc.get(at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        at += 1;
    }
    at
}
