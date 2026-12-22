// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors
//
//! The LLM plane's own JSON seam (#83a O6, busbar-plane-llm#13): the one place this plane names its JSON
//! library, and that library is the engine's facade (`busbar_plugin_sdk::json`, DEP-3). A document read here
//! as a tree keeps every number's exact value, but not always its spelling: the tree is read through
//! [`legacy`], which respells an exponent (`1e2` is written `1e+2`, `1E5` is written `1e+5`). Only a
//! [`Raw`] span and a [`RawJson`] keep the exact lexeme. Every document is bounded by
//! [`MAX_JSON_DEPTH`] before any parser recurses into it, keeps the last of duplicate members (as serde's maps
//! did), and is written with every object's members in key order (the facade's `sort_keys`), the bytes the
//! plane wrote before the flip. The plane's tree is the contract's: what crosses to core is the document
//! itself, with no write-and-reparse.
//!
//! Code not yet converted still reads and writes through [`legacy`] (serde_json, as before the flip); the
//! lanes of #13 move it here and the integration step deletes [`legacy`].

use busbar_plugin_sdk::spans::exceeds_max_depth;
pub use busbar_plugin_sdk::spans::MAX_JSON_DEPTH;

/// A refusal from the facade; its text never carries the input.
pub use busbar_plugin_sdk::json::Error;
/// An object's members (the facade's, key-ordered on write).
pub use busbar_plugin_sdk::json::Map;
/// The plane's document tree: the facade's. Numbers keep their exact value; one read by [`parse`]
/// has its exponent respelled (see the module doc).
pub use busbar_plugin_sdk::json::Value;

pub mod legacy;

use crate::codec::wire::{self, Canon, Raw, Scratch, Str};

/// The document forms the seam reads: the tree, or validity alone without building one.
pub trait JsonDocument: Sized {
    /// Read `bytes` as this form.
    ///
    /// # Errors
    /// Invalid JSON, trailing bytes, or nesting beyond [`MAX_JSON_DEPTH`].
    fn parse_json(bytes: &[u8]) -> Result<Self, Error>;
}

impl JsonDocument for Value {
    fn parse_json(bytes: &[u8]) -> Result<Self, Error> {
        if exceeds_max_depth(bytes, MAX_JSON_DEPTH) {
            return busbar_plugin_sdk::json::parse_value(bytes);
        }
        legacy::parse::<Value>(bytes).map_err(Error::from)
    }
}

impl JsonDocument for serde::de::IgnoredAny {
    fn parse_json(bytes: &[u8]) -> Result<Self, Error> {
        busbar_plugin_sdk::json::parse(bytes)
    }
}

/// Read one document: numbers keep their exact value (an exponent may be respelled, `1e2` as
/// `1e+2`), nesting beyond [`MAX_JSON_DEPTH`] is refused before a tree is built (callers take their
/// malformed-body path on `Err`), the last of duplicate members kept.
///
/// # Errors
/// As [`JsonDocument::parse_json`].
pub fn parse<T: JsonDocument>(bytes: &[u8]) -> Result<T, Error> {
    T::parse_json(bytes)
}

/// [`parse`] for an SSE payload or other text.
///
/// # Errors
/// As [`parse`].
pub fn parse_str<T: JsonDocument>(s: &str) -> Result<T, Error> {
    parse(s.as_bytes())
}

/// Write a document as body bytes: numbers as the document holds them, every object's members in key
/// order.
///
/// # Errors
/// A value the facade cannot write (a map key that is not a string).
pub fn to_vec<T: serde::Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    busbar_plugin_sdk::json::to_vec(value)
}

/// Write a document onto the end of `out`, in place (no intermediate buffer). A document that does
/// not write adds nothing.
pub fn write_into<T: serde::Serialize + ?Sized>(out: &mut Vec<u8>, value: &T) {
    let mark = out.len();
    if busbar_plugin_sdk::json::to_writer(&mut *out, value).is_err() {
        out.truncate(mark);
    }
}

/// [`to_vec`] as text (error envelopes, SSE-event data).
///
/// # Errors
/// As [`to_vec`].
#[cfg(test)]
pub fn to_string<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    busbar_plugin_sdk::json::to_string(value)
}

/// Build a JSON object from `(key, value)` pairs without invoking `json!`'s per-field
/// `to_value().unwrap()` and unwind-table expansion at every call site.
#[inline(never)]
pub fn object(entries: &mut [(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.put(*key, std::mem::replace(value, Value::Null));
    }
    Value::from(map)
}

/// Ergonomic map insertion accepting borrowed keys and convertible values without repeating
/// key-allocation spellings inside marked request-path modules.
pub trait MapExt {
    /// Insert `value` under `key`, returning any displaced member.
    fn put(&mut self, key: impl AsRef<str>, value: impl Into<Value>) -> Option<Value>;
}

impl MapExt for Map {
    fn put(&mut self, key: impl AsRef<str>, value: impl Into<Value>) -> Option<Value> {
        let key = key.as_ref();
        let mut owned = String::with_capacity(key.len());
        owned.push_str(key);
        self.insert(owned, value.into())
    }
}

/// The contract's tree of a plane document: the plane's tree is the facade's, so the document crosses
/// as it is (moved, not copied), every number with its lexeme and every object in key order. `None`:
/// it nests past the contract's bound (it could not have been read here, but a built tree is checked
/// too).
#[must_use]
pub fn to_contract(value: Value) -> Option<Value> {
    within_bound(&value).then_some(value)
}

/// This plane's tree of a contract document: the inverse of [`to_contract`].
#[cfg(test)]
#[must_use]
pub fn from_contract(value: &Value) -> Option<Value> {
    within_bound(value).then(|| value.clone())
}

/// Whether `value` nests no deeper than [`MAX_JSON_DEPTH`] containers.
#[inline(never)]
pub(crate) fn within_bound(value: &Value) -> bool {
    let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
    while let Some((node, depth)) = stack.pop() {
        if let Some(items) = node.as_array() {
            if depth + 1 > MAX_JSON_DEPTH {
                return false;
            }
            stack.extend(items.iter().map(|item| (item, depth + 1)));
        } else if let Some(members) = node.as_object() {
            if depth + 1 > MAX_JSON_DEPTH {
                return false;
            }
            stack.extend(members.iter().map(|(_, member)| (member, depth + 1)));
        }
    }
    true
}

/// Pass-through JSON as the IR owns it: canonical text (members in name order, the last of a
/// repeated name, strings re-escaped, every number's lexeme verbatim), built once when it is read.
/// A writer copies it; a writer that merges it with its own members reads them in order for free.
/// The constants (`null`, `{}`) are static text, never an allocation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RawJson(std::borrow::Cow<'static, [u8]>);

impl RawJson {
    /// `value` respelled into the allocation the IR keeps; `None` when it could not be read.
    #[must_use]
    pub fn capture(value: Raw<'_>, scratch: &mut Scratch) -> Option<RawJson> {
        let mut out = Vec::with_capacity(value.bytes().len());
        wire::respell(value, &mut out, scratch).then_some(Self(std::borrow::Cow::Owned(out)))
    }

    /// JSON carried inside a JSON string (OpenAI `arguments`): the string is decoded into
    /// `scratch.text`, checked by [`wire::document`], then captured; `None` when it is not one
    /// document.
    #[must_use]
    pub fn capture_embedded(text: Str<'_>, scratch: &mut Scratch) -> Option<RawJson> {
        let mut decoded = core::mem::take(&mut scratch.text);
        decoded.clear();
        decoded.extend(text.decoded());
        let kept = Self::capture_text(&decoded, scratch);
        scratch.text = decoded;
        kept
    }

    /// One value a writer decided, written once by the `wire` writers (which write canonical
    /// text: `put_*`, [`wire::Obj`], [`wire::Arr`]) into the allocation the IR keeps.
    #[must_use]
    pub fn written(write: impl FnOnce(&mut Vec<u8>)) -> RawJson {
        let mut out = Vec::new();
        write(&mut out);
        Self(std::borrow::Cow::Owned(out))
    }

    /// JSON text a reader already holds decoded (a tree's string member): checked by
    /// [`wire::document`], then captured; `None` when it is not one document.
    #[must_use]
    pub fn capture_text(text: &[u8], scratch: &mut Scratch) -> Option<RawJson> {
        wire::document(text).ok().and_then(|document| {
            let mut out = Vec::with_capacity(text.len());
            wire::respell(document, &mut out, scratch).then_some(Self(std::borrow::Cow::Owned(out)))
        })
    }

    /// A JSON string holding `text` (pass-through text that is not itself a document).
    #[must_use]
    pub fn string(text: &str) -> RawJson {
        let mut out = Vec::with_capacity(text.len() + 2);
        wire::put_str(&mut out, text);
        Self(std::borrow::Cow::Owned(out))
    }

    /// The text, as a value a writer copies.
    #[must_use]
    pub fn canon(&self) -> Canon<'_> {
        Canon::from_canonical(&self.0)
    }

    /// Wipe the whole allocation of owned canonical JSON (`0..capacity`) and free it, leaving no
    /// text (Ruling 2 custody cleanup). Static text is left as it is. Dropping the value does the
    /// same, so a value wiped by hand costs nothing more when it drops.
    pub(crate) fn wipe(&mut self) {
        if let std::borrow::Cow::Owned(bytes) = &mut self.0 {
            wire::stage::wipe_vec(bytes);
            *bytes = Vec::new();
        }
    }

    /// The text as a `String`, taking over the allocation the IR kept (a static constant is copied);
    /// empty when it is not UTF-8, which canonical text always is.
    #[must_use]
    pub fn into_text(mut self) -> String {
        match std::mem::take(&mut self.0) {
            std::borrow::Cow::Owned(bytes) => String::from_utf8(bytes).unwrap_or_default(),
            std::borrow::Cow::Borrowed(text) => {
                core::str::from_utf8(text).unwrap_or_default().to_owned()
            }
        }
    }

    /// The text `null` (a static constant: no allocation).
    #[must_use]
    pub fn null() -> RawJson {
        Self(std::borrow::Cow::Borrowed(b"null".as_slice()))
    }

    /// The text `{}` (a static constant: no allocation).
    #[must_use]
    pub fn empty_object() -> RawJson {
        Self(std::borrow::Cow::Borrowed(b"{}".as_slice()))
    }

    /// The text `{"properties":{},"type":"object"}` (a static constant: no allocation).
    #[must_use]
    pub fn default_object_schema() -> RawJson {
        Self(std::borrow::Cow::Borrowed(
            br#"{"properties":{},"type":"object"}"#.as_slice(),
        ))
    }

    /// For unmarked dialects that still hold a tree: `value` in the plane's spelling.
    #[must_use]
    pub fn from_tree(value: &Value) -> RawJson {
        let bytes = to_vec(value).unwrap_or_default();
        let mut scratch = Scratch::default();
        wire::document(&bytes)
            .ok()
            .and_then(|document| Self::capture(document, &mut scratch))
            .unwrap_or_else(Self::null)
    }

    /// For unmarked dialects that still hold a tree: the value as the plane's tree.
    #[must_use]
    pub fn to_tree(&self) -> Value {
        parse::<Value>(&self.0).unwrap_or_default()
    }

    /// Whether the text is `null`.
    #[must_use]
    pub fn is_null(&self) -> bool {
        &*self.0 == b"null"
    }

    /// For dialects that still hold a serde tree (Gemini's schema projection, tests): the value read
    /// by the serde seam. Its numbers are spelled as that seam spells them, so no lexeme survives it.
    #[must_use]
    pub fn to_serde(&self) -> serde_json::Value {
        legacy::parse::<serde_json::Value>(&self.0).unwrap_or_default()
    }
}

/// Tool arguments, schemas and extra members leave no copy in a freed allocation.
impl Drop for RawJson {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// A kept value is known by its canonical text: a registry keyed by the value looks it up by the
/// bytes (the order and equality are the bytes', as derived).
impl std::borrow::Borrow<[u8]> for RawJson {
    fn borrow(&self) -> &[u8] {
        &self.0
    }
}

impl Default for RawJson {
    fn default() -> Self {
        Self::null()
    }
}

/// The IR's unknown top-level members: an ordered map, so a writer reads them in wire order.
pub type Extra = ExtraOf<'static>;

/// Unknown members keyed by names that may borrow from what the writer reads (`'k`): a writer
/// staging a request's members keys each by the request's own text, never a copy of it.
pub type ExtraOf<'k> = std::collections::BTreeMap<std::borrow::Cow<'k, str>, RawJson>;

/// Decode a validated JSON string span into an owned `String` (fast-path copy for unescaped
/// strings, zero-serde UTF-8/surrogate unescaping otherwise). Lives outside the request-path
/// marker so `wire::Str::decode` stays free of per-call `String` growth inside `wire/`.
#[inline(never)]
#[must_use]
pub(crate) fn decode_wire_str(s: crate::codec::wire::Str<'_>) -> String {
    if let Some(plain) = s.plain() {
        return plain.to_owned();
    }
    let mut out = String::with_capacity(s.bytes().len().saturating_sub(2));
    s.decode_into(&mut out);
    out
}

/// Whether one container lies whole in `span`: every bracket closed by its own kind, every string
/// closed and holding no raw control byte. Iterative, so any nesting is read.
fn balanced(span: &[u8]) -> bool {
    let mut open: Vec<u8> = Vec::new();
    let (mut in_string, mut escaped) = (false, false);
    for &byte in span {
        if in_string {
            if byte < 0x20 {
                return false;
            }
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => open.push(b'}'),
            b'[' => open.push(b']'),
            b'}' | b']' if open.last() == Some(&byte) => {
                open.pop();
            }
            b'}' | b']' => return false,
            _ => {}
        }
    }
    open.is_empty() && !in_string
}

/// `doc` with every container nested past `keep` levels written as `null`, so a report beside
/// content nested past the readers' bound can still be read. The text cut out is checked for
/// structure only ([`balanced`]); what is left is for the caller's reader to check. `None` when
/// nothing nests that deep, or when the document or a cut container does not balance. One pass, no
/// recursion; the caller wipes the text.
#[cold]
#[inline(never)]
pub(crate) fn prune_past_depth(doc: &str, keep: usize) -> Option<String> {
    let mut out = String::new();
    let whole = prune_into(doc, keep, &mut out).is_some();
    if whole && !out.is_empty() {
        return Some(out);
    }
    wire::stage::wipe_string(&mut out);
    None
}

/// The pass of [`prune_past_depth`]: `out` stays empty when nothing was cut, and is a part to be
/// wiped on `None`.
fn prune_into(doc: &str, keep: usize, out: &mut String) -> Option<()> {
    let bytes = doc.as_bytes();
    let (mut depth, mut cut, mut copied) = (0usize, 0usize, 0usize);
    let (mut in_string, mut escaped) = (false, false);
    for (at, &byte) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                if depth == keep {
                    cut = at;
                }
                depth += 1;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == keep {
                    let end = at + 1;
                    if !balanced(bytes.get(cut..end)?) {
                        return None;
                    }
                    if out.capacity() == 0 {
                        // `null` is at most twice the container it stands for: the text never
                        // regrows, so no copy of it is freed unwiped.
                        out.reserve(doc.len().saturating_mul(2));
                    }
                    out.push_str(doc.get(copied..cut)?);
                    out.push_str("null");
                    copied = end;
                }
            }
            _ => {}
        }
    }
    if depth != 0 || in_string {
        return None;
    }
    if copied > 0 {
        out.push_str(doc.get(copied..)?);
    }
    Some(())
}

/// Whether one value nested past [`MAX_JSON_DEPTH`] is well formed, as far as a value only read
/// past needs to be: JSON down to the bound, balanced below it. `false` for a value that does not
/// nest that deep (the parser has already judged it).
#[cold]
#[inline(never)]
pub(crate) fn deep_value_reads(span: &[u8]) -> bool {
    let Some(mut pruned) = std::str::from_utf8(span)
        .ok()
        .and_then(|text| prune_past_depth(text, MAX_JSON_DEPTH))
    else {
        return false;
    };
    let reads =
        busbar_plugin_sdk::json::parse_foreign::<serde::de::IgnoredAny>(pruned.as_bytes()).is_ok();
    wire::stage::wipe_string(&mut pruned);
    reads
}

/// Sanitized one-line parse-error description for operator logs, never the raw library `Display`,
/// which (with sonic-rs) embeds a fragment of the offending bytes that may hold secrets/PII. "<n>
/// bytes" suffices to correlate. Rendered straight into the log line, so it allocates nothing.
#[inline]
pub fn parse_err_log(bytes_len: usize) -> ParseErrLog {
    ParseErrLog(bytes_len)
}

/// The `invalid JSON (<n> bytes)` log text, written by `Display` without an intermediate `String`.
#[derive(Clone, Copy, Debug)]
pub struct ParseErrLog(usize);

impl std::fmt::Display for ParseErrLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid JSON ({} bytes)", self.0)
    }
}

#[cfg(test)]
#[path = "../tests/json_seam_tests.rs"]
mod seam_tests;

#[cfg(test)]
#[path = "../tests/json_golden_bytes_tests.rs"]
mod golden_bytes_tests;

// Validate duplicates independently without retaining or reserializing generated text.
// Numeric visitors discard values; accounting always reads the original exact-number JSON.
#[inline(never)]
pub(crate) fn validate_unique_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    use serde::Deserialize;
    struct Unique;
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl<'de> serde::de::Visitor<'de> for Visitor {
                type Value = Unique;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("JSON with unique object keys")
                }
                fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_unit<E: serde::de::Error>(self) -> Result<Unique, E> {
                    Ok(Unique)
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<Unique, A::Error> {
                    while seq.next_element::<Unique>()?.is_some() {}
                    Ok(Unique)
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<Unique, A::Error> {
                    let mut keys = KeySet::default();
                    while let Some(key) = map.next_key_seed(KeyName)? {
                        if !keys.insert(key) {
                            return Err(serde::de::Error::custom("duplicate key"));
                        }
                        map.next_value::<Unique>()?;
                    }
                    Ok(Unique)
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }
    match serde_json::from_slice::<Unique>(bytes) {
        Ok(_) => Ok(()),
        // serde_json refuses the 128th container by default. Retry only within the plane's
        // independently measured bound; ordinary successful frames still need just one pass.
        Err(_) if exceeds_max_depth(bytes, 127) && !exceeds_max_depth(bytes, MAX_JSON_DEPTH) => {
            let mut deserializer = serde_json::Deserializer::from_slice(bytes);
            deserializer.disable_recursion_limit();
            Unique::deserialize(&mut deserializer)?;
            deserializer.end()
        }
        Err(error) => Err(error),
    }
}

/// One object's member names as read: borrowed from the document when unescaped, so checking a
/// frame's keys for duplicates allocates nothing for an ordinary frame.
struct KeyName;

impl<'de> serde::de::DeserializeSeed<'de> for KeyName {
    type Value = std::borrow::Cow<'de, str>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = std::borrow::Cow<'de, str>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object key")
            }
            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(std::borrow::Cow::Borrowed(v))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(std::borrow::Cow::Owned(v.to_owned()))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(std::borrow::Cow::Owned(v))
            }
        }
        d.deserialize_str(V)
    }
}

/// How many names one object keeps inline before its set moves to an ordered tree.
const INLINE_KEYS: usize = 16;

/// The member names seen in one object: a linear scan over an inline array for an ordinary
/// object, an ordered set past [`INLINE_KEYS`] so a wide object stays `O(n log n)`.
#[derive(Default)]
struct KeySet<'de> {
    inline: [Option<std::borrow::Cow<'de, str>>; INLINE_KEYS],
    len: usize,
    spilled: Option<std::collections::BTreeSet<std::borrow::Cow<'de, str>>>,
}

impl<'de> KeySet<'de> {
    /// Add `key`; `false` when the object already named it.
    fn insert(&mut self, key: std::borrow::Cow<'de, str>) -> bool {
        if let Some(set) = self.spilled.as_mut() {
            return set.insert(key);
        }
        if self.inline[..self.len]
            .iter()
            .any(|k| k.as_deref() == Some(&*key))
        {
            return false;
        }
        if self.len < INLINE_KEYS {
            self.inline[self.len] = Some(key);
            self.len += 1;
            return true;
        }
        let mut set: std::collections::BTreeSet<_> =
            self.inline.iter_mut().filter_map(Option::take).collect();
        set.insert(key);
        self.spilled = Some(set);
        true
    }
}

/// Spilled `BTreeSet` for JSON objects exceeding [`INLINE_KEYS`] (16) members during the fused
/// arrival scan, keeping wide objects `O(n log n)` while wiping any owned decoded keys on drop.
struct SpillKeySet<'a> {
    set: std::collections::BTreeSet<std::borrow::Cow<'a, [u8]>>,
}

impl<'a> SpillKeySet<'a> {
    fn new() -> Self {
        Self {
            set: std::collections::BTreeSet::new(),
        }
    }

    fn insert_key(
        &mut self,
        b: &'a [u8],
        unescaped: &[u8],
        (escaped, start, end): (bool, usize, usize),
    ) -> bool {
        let key = if escaped {
            std::borrow::Cow::Owned(unescaped[start..end].to_vec())
        } else {
            std::borrow::Cow::Borrowed(&b[start..end])
        };
        self.set.insert(key)
    }
}

impl Drop for SpillKeySet<'_> {
    fn drop(&mut self) {
        let keys = std::mem::take(&mut self.set);
        for key in keys {
            if let std::borrow::Cow::Owned(mut buf) = key {
                crate::codec::wire::stage::wipe_bytes(buf.as_mut_slice());
            }
        }
    }
}

/// Stack of spilled wide-object key sets indexed by open object depth during [`crate::codec::wire::scan`].
pub(crate) struct SpillStack<'a> {
    sets: Vec<SpillKeySet<'a>>,
}

impl<'a> SpillStack<'a> {
    #[inline]
    pub(crate) fn new() -> Self {
        Self { sets: Vec::new() }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.sets.len()
    }

    pub(crate) fn push_from_keys(
        &mut self,
        b: &'a [u8],
        unescaped: &[u8],
        existing: &[(bool, usize, usize)],
        next: (bool, usize, usize),
    ) -> (usize, bool) {
        let mut set = SpillKeySet::new();
        for &key in existing {
            let _ = set.insert_key(b, unescaped, key);
        }
        let inserted = set.insert_key(b, unescaped, next);
        let idx = self.sets.len();
        self.sets.push(set);
        (idx, inserted)
    }

    pub(crate) fn insert(
        &mut self,
        idx: usize,
        b: &'a [u8],
        unescaped: &[u8],
        key: (bool, usize, usize),
    ) -> bool {
        self.sets[idx].insert_key(b, unescaped, key)
    }

    #[inline]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.sets.truncate(len);
    }
}

#[cfg(test)]
mod deep_value_tests {
    use super::{deep_value_reads, prune_past_depth, RawJson, MAX_JSON_DEPTH};

    fn nested(depth: usize, inside: &str) -> String {
        format!("{}{inside}{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn containers_past_the_kept_depth_become_null_and_the_rest_is_verbatim() {
        let doc = r#"{"a":[1,[2],{"b":"]}\""}],"c":"\u00e9 é","d":[[]]}"#;
        assert_eq!(
            prune_past_depth(doc, 2).as_deref(),
            Some(r#"{"a":[1,null,null],"c":"\u00e9 é","d":[null]}"#)
        );
        assert_eq!(prune_past_depth(doc, 3), None, "nothing nests past three");
        assert_eq!(prune_past_depth("[]", 0).as_deref(), Some("null"));
    }

    #[test]
    fn a_document_or_cut_container_that_does_not_balance_is_not_pruned() {
        for doc in [
            r#"{"a":[[}]}"#,
            r#"{"a":[[1]"#,
            r#"{"a":[["x]]}"#,
            r#"{"a":[[1]]}}"#,
            "{\"a\":[[\"\n\"]]}",
        ] {
            assert_eq!(prune_past_depth(doc, 2), None, "{doc}");
        }
    }

    #[test]
    fn a_deep_value_reads_at_any_nesting_when_it_balances() {
        for depth in [MAX_JSON_DEPTH + 1, 150, 100_000] {
            assert!(deep_value_reads(nested(depth, "1").as_bytes()), "{depth}");
        }
        for depth in [1, MAX_JSON_DEPTH] {
            let within = nested(depth, "bad");
            assert!(!deep_value_reads(within.as_bytes()), "the parser judges it");
        }
        assert!(!deep_value_reads(nested(150, "\"").as_bytes()));
        assert!(!deep_value_reads(nested(150, "{]").as_bytes()));
        let trailing = format!("[bad,{}]", nested(150, ""));
        assert!(!deep_value_reads(trailing.as_bytes()), "not JSON above it");
        let mut invalid = nested(150, "").into_bytes();
        invalid.push(0xff);
        assert!(!deep_value_reads(&invalid), "not UTF-8");
    }

    #[test]
    fn a_wiped_value_holds_nothing_and_a_moved_out_text_is_whole() {
        let mut raw = RawJson::string("tool argument");
        raw.wipe();
        assert!(raw.0.is_empty());
        raw.wipe();
        let mut constant = RawJson::null();
        constant.wipe();
        assert!(constant.is_null(), "static text is not owned");

        let kept = RawJson::string("tool argument");
        let copy = kept.clone();
        drop(kept);
        assert_eq!(copy.into_text(), r#""tool argument""#);
        assert_eq!(RawJson::empty_object().into_text(), "{}");
    }
}
