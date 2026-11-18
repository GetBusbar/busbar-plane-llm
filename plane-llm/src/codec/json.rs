// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors
//
//! The LLM plane's own JSON seam (#83a O6, busbar-plane-llm#13): the one place this plane names its JSON
//! library, and that library is the engine's facade (`busbar_contract::json`, DEP-3). A document read here
//! keeps every number's lexeme as the caller wrote it (`1e2` stays `1e2`, `-0` stays `-0`), is bounded by
//! [`MAX_JSON_DEPTH`] before any parser recurses into it, keeps the last of duplicate members (as serde's maps
//! did), and is written with every object's members in key order (the facade's `sort_keys`), the bytes the
//! plane wrote before the flip. The plane's tree is the contract's: what crosses to core is the document
//! itself, with no write-and-reparse.
//!
//! Code not yet converted still reads and writes through [`legacy`] (serde_json, as before the flip); the
//! lanes of #13 move it here and the integration step deletes [`legacy`].

#[cfg(test)]
use busbar_contract::json::{JsonContainerTrait, JsonValueMutTrait, JsonValueTrait};
#[cfg(test)]
use busbar_contract::spans::exceeds_max_depth;
pub use busbar_contract::spans::MAX_JSON_DEPTH;

/// A refusal from the facade; its text never carries the input.
pub use busbar_contract::json::Error;
/// An object's members (the facade's, key-ordered on write).
pub use busbar_contract::json::Map;
/// The plane's document tree: the facade's (sonic, lexemes kept).
pub use busbar_contract::json::Value;

pub mod legacy;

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
        busbar_contract::json::parse_value(bytes)
    }
}

impl JsonDocument for serde::de::IgnoredAny {
    fn parse_json(bytes: &[u8]) -> Result<Self, Error> {
        busbar_contract::json::parse(bytes)
    }
}

/// Read one document: numbers keep their lexemes, nesting beyond [`MAX_JSON_DEPTH`] is refused before
/// a tree is built (callers take their malformed-body path on `Err`), the last of duplicate members kept.
///
/// # Errors
/// As [`JsonDocument::parse_json`].
#[inline]
pub fn parse<T: JsonDocument>(bytes: &[u8]) -> Result<T, Error> {
    T::parse_json(bytes)
}

/// [`parse`] for an SSE payload or other text.
///
/// # Errors
/// As [`parse`].
#[inline]
pub fn parse_str<T: JsonDocument>(s: &str) -> Result<T, Error> {
    parse(s.as_bytes())
}

/// Write a document as body bytes: numbers verbatim, every object's members in key order.
///
/// # Errors
/// A value the facade cannot write (a map key that is not a string).
#[inline]
pub fn to_vec<T: serde::Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, Error> {
    busbar_contract::json::to_vec(value)
}

/// Write a document onto the end of `out`, in place (no intermediate buffer). A document that does
/// not write adds nothing.
#[inline]
pub fn write_into<T: serde::Serialize + ?Sized>(out: &mut Vec<u8>, value: &T) {
    let mark = out.len();
    if busbar_contract::json::to_writer(&mut *out, value).is_err() {
        out.truncate(mark);
    }
}

/// [`to_vec`] as text (error envelopes, SSE-event data).
///
/// # Errors
/// As [`to_vec`].
#[inline]
pub fn to_string<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, Error> {
    busbar_contract::json::to_string(value)
}

/// The contract's tree of a plane document: the plane's tree is the facade's, so the document crosses
/// as it is, every number with its lexeme and every object in key order. `None`: it nests past the
/// contract's bound (it could not have been read here, but a built tree is checked too).
#[must_use]
pub fn to_contract(value: &Value) -> Option<Value> {
    within_bound(value).then(|| value.clone())
}

/// This plane's tree of a contract document: the inverse of [`to_contract`].
#[must_use]
pub fn from_contract(value: &Value) -> Option<Value> {
    within_bound(value).then(|| value.clone())
}

/// Whether `value` nests no deeper than [`MAX_JSON_DEPTH`] containers.
fn within_bound(value: &Value) -> bool {
    use busbar_contract::json::JsonContainerTrait;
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
#[path = "tests/json_seam_tests.rs"]
mod seam_tests;

#[cfg(test)]
#[path = "tests/json_golden_bytes_tests.rs"]
mod golden_bytes_tests;

// Validate duplicates independently without retaining or reserializing generated text.
// Numeric visitors discard values; accounting always reads the original exact-number JSON.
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
    serde_json::from_slice::<Unique>(bytes).map(|_| ())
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
