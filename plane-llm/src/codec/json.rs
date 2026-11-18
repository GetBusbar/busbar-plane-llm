// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors
//
//! The LLM plane's own JSON seam (#83a O6): the one place this plane names its JSON library. Every
//! body parse and serialize on the translate path goes through here. Parsing uses serde_json with
//! arbitrary precision so provider counts reach validation without a binary64 round trip. The
//! serializer uses serde_json as well, preserving its arbitrary-precision number representation.

#[cfg(test)]
use busbar_contract::spans::exceeds_max_depth;
use busbar_contract::spans::MAX_JSON_DEPTH;
use serde_json::Value;

/// The document forms used by the JSON seam: an exact value or validation without a DOM.
///
/// `Value` cannot use its ordinary `Deserialize` implementation here: with arbitrary precision,
/// it interprets literal objects containing serde_json's private number key as numeric tokens.
pub trait JsonDocument: Sized {
    /// Parse `bytes`, already known to nest no deeper than `depth` (at most `MAX_JSON_DEPTH`).
    fn parse_json(bytes: &[u8], depth: usize) -> Result<Self, serde_json::Error>;
}

impl JsonDocument for Value {
    fn parse_json(bytes: &[u8], depth: usize) -> Result<Self, serde_json::Error> {
        // serde_json's own recursion limit refuses the 128th nested container; a document that deep
        // (and still within the plane's bound, measured by `parse`) is read with that limit lifted.
        exact::parse(bytes, depth >= SERDE_RECURSION_LIMIT)
    }
}

impl JsonDocument for serde::de::IgnoredAny {
    fn parse_json(bytes: &[u8], _depth: usize) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// The nesting at which serde_json's default recursion limit refuses a document.
const SERDE_RECURSION_LIMIT: usize = 128;

/// The deepest container nesting of `bytes`, or `None` past `max`: the same scan (strings and
/// escapes skipped, a stray close saturating at zero) as [`exceeds_max_depth`], one pass.
fn nesting_within(bytes: &[u8], max: usize) -> Option<usize> {
    let mut depth: usize = 0;
    let mut deepest: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max {
                    return None;
                }
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Some(deepest)
}

/// Parse body bytes while retaining exact decimal numbers. Rejects deeply nested input (`MAX_JSON_DEPTH`)
/// before building a `Value`, returning a parse `Err` so callers take their malformed-body (400) path.
#[inline]
pub fn parse<T: JsonDocument>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    match nesting_within(bytes, MAX_JSON_DEPTH) {
        Some(depth) => T::parse_json(bytes, depth),
        None => T::parse_json(b"", 0),
    }
}

/// The exact-value reader in one pass: the contract's `parse_value` semantics (exact numeric
/// lexemes, literal object keys including serde_json's private number marker, last duplicate
/// wins) without re-reading each nested container from its raw text.
mod exact {
    use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
    use serde_json::{Map, Number, Value};
    use std::fmt;

    /// `deep`: the document nests as deep as serde_json's recursion limit, its nesting already
    /// measured within the plane's bound, so the limit is lifted for this one read.
    pub(super) fn parse(bytes: &[u8], deep: bool) -> Result<Value, serde_json::Error> {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        if deep {
            de.disable_recursion_limit();
        }
        let value = ExactSeed.deserialize(&mut de)?;
        de.end()?;
        Ok(value)
    }

    struct ExactSeed;

    impl<'de> DeserializeSeed<'de> for ExactSeed {
        type Value = Value;
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
            d.deserialize_any(ExactVisitor)
        }
    }

    struct ExactVisitor;

    impl<'de> Visitor<'de> for ExactVisitor {
        type Value = Value;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any valid JSON value")
        }
        fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
            Ok(Value::Bool(v))
        }
        fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }
        fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
            Ok(Value::Number(v.into()))
        }
        fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
            Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
        }
        fn visit_str<E>(self, v: &str) -> Result<Value, E> {
            Ok(Value::String(v.to_owned()))
        }
        fn visit_string<E>(self, v: String) -> Result<Value, E> {
            Ok(Value::String(v))
        }
        fn visit_unit<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_none<E>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_some<D: de::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
            ExactSeed.deserialize(d)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(item) = seq.next_element_seed(ExactSeed)? {
                items.push(item);
            }
            Ok(Value::Array(items))
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut object = Map::new();
            match map.next_key_seed(KeySeed)? {
                None => return Ok(Value::Object(object)),
                // serde_json hands an arbitrary-precision number over as a one-entry map whose
                // key is its own marker; a literal key in the document never arrives that way.
                Some(Key::NumberToken) => {
                    let lexeme: String = map.next_value()?;
                    return lexeme
                        .parse::<Number>()
                        .map(Value::Number)
                        .map_err(de::Error::custom);
                }
                Some(Key::Literal(key)) => {
                    let value = map.next_value_seed(ExactSeed)?;
                    object.insert(key, value);
                }
            }
            while let Some(key) = map.next_key_seed(LiteralKeySeed)? {
                let value = map.next_value_seed(ExactSeed)?;
                object.insert(key, value);
            }
            Ok(Value::Object(object))
        }
    }

    /// serde_json's arbitrary-precision number marker.
    const NUMBER_TOKEN: &str = "$serde_json::private::Number";

    enum Key {
        /// A member name read from the document.
        Literal(String),
        /// serde_json's arbitrary-precision number marker (never a document's own key).
        NumberToken,
    }

    /// The first key of a map: a document's member name is read through the key deserializer's
    /// newtype hook (`visit_newtype_struct`); serde_json's number marker deserializer has no such
    /// hook and answers the marker itself as a plain borrowed string.
    struct KeySeed;

    impl<'de> DeserializeSeed<'de> for KeySeed {
        type Value = Key;
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Key, D::Error> {
            d.deserialize_newtype_struct("busbar::plane_llm::json::Key", KeyVisitor)
        }
    }

    struct KeyVisitor;

    impl<'de> Visitor<'de> for KeyVisitor {
        type Value = Key;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object key")
        }
        fn visit_newtype_struct<D: de::Deserializer<'de>>(self, d: D) -> Result<Key, D::Error> {
            LiteralKeySeed.deserialize(d).map(Key::Literal)
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Key, E> {
            Ok(if v == NUMBER_TOKEN {
                Key::NumberToken
            } else {
                Key::Literal(v.to_owned())
            })
        }
    }

    /// A member name, owned (a `Map` key).
    struct LiteralKeySeed;

    impl<'de> DeserializeSeed<'de> for LiteralKeySeed {
        type Value = String;
        fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<String, D::Error> {
            <String as de::Deserialize>::deserialize(d)
        }
    }
}

/// Parse an SSE payload or other string with the same exact-number and depth guarantees as [`parse`].
#[inline]
pub fn parse_str<T: JsonDocument>(s: &str) -> Result<T, serde_json::Error> {
    parse(s.as_bytes())
}

/// Serialize a document to body bytes, preserving arbitrary-precision JSON numbers, every object's
/// members in key order ([`KeyOrdered`]).
#[inline]
pub fn to_vec<T: serde::Serialize + ?Sized>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
    if map_keys_sorted() {
        return serde_json::to_vec(value);
    }
    serde_json::to_vec(&KeyOrdered(&serde_json::to_value(value)?))
}

/// Serialize a document onto the end of `out`, in place (no intermediate buffer), every object's
/// members in key order. A document that does not serialize adds nothing, as
/// `to_vec(..).unwrap_or_default()` appended nothing.
#[inline]
pub fn write_into<T: serde::Serialize + ?Sized>(out: &mut Vec<u8>, value: &T) {
    let mark = out.len();
    let written = if map_keys_sorted() {
        serde_json::to_writer(&mut *out, value)
    } else {
        match serde_json::to_value(value) {
            Ok(document) => serde_json::to_writer(&mut *out, &KeyOrdered(&document)),
            Err(e) => Err(e),
        }
    };
    if written.is_err() {
        out.truncate(mark);
    }
}

/// Whether a `serde_json::Map` iterates its members sorted by key (its default) rather than in
/// insertion order (its `preserve_order` build, which a crate elsewhere in the build may switch on):
/// a writer that frames a member list by hand lays it out exactly as the `Map` would. Read once.
#[must_use]
pub fn map_keys_sorted() -> bool {
    static SORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SORTED.get_or_init(|| {
        let mut probe = serde_json::Map::new();
        probe.insert("b".to_owned(), Value::Null);
        probe.insert("a".to_owned(), Value::Null);
        probe.keys().next().is_some_and(|k| k == "a")
    })
}

/// Serialize a document to a `String` (error envelopes, SSE-event data) with exact numbers, every
/// object's members in key order ([`KeyOrdered`]).
#[inline]
pub fn to_string<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    if map_keys_sorted() {
        return serde_json::to_string(value);
    }
    serde_json::to_string(&KeyOrdered(&serde_json::to_value(value)?))
}

/// The contract's tree of a plane document. Core's IR-handle seam (`EgressWire::Json`,
/// `TranslatedResponse::Json`, `IrHandle::apply_request_echo`) carries the facade's
/// `busbar_contract::json::Value`; this plane's codecs build serde_json trees until
/// busbar-plane-llm#13 moves them onto the facade. The document crosses as its own bytes, so
/// every number keeps its lexeme and every object its key order. `None`: it does not serialize, or
/// nests past the contract's bound.
#[must_use]
pub fn to_contract(value: &Value) -> Option<busbar_contract::json::Value> {
    busbar_contract::json::parse_value(&to_vec(value).ok()?).ok()
}

/// This plane's tree of a contract document, read back through [`parse`] (exact numbers, the
/// plane's nesting bound): the inverse of [`to_contract`]. `None`: it does not read.
#[must_use]
pub fn from_contract(value: &busbar_contract::json::Value) -> Option<Value> {
    parse(&busbar_contract::json::to_vec(value).ok()?).ok()
}

/// A document written with every object's members in key order, whatever order its map holds them
/// in. 1.5.5 wrote every body this plane serializes so: its `serde_json` maps were key-ordered.
/// `serde_json`'s `preserve_order` feature turns every map in the build into an insertion-ordered
/// one, and Cargo unifies features across a binary, so any crate linked beside this plane (the
/// default distribution's A2A plane enables it) would otherwise reorder the members of every
/// translated request and answer this plane writes. Writing the order here keeps the plane's bytes
/// independent of the feature set it is linked with.
struct KeyOrdered<'a>(&'a Value);

impl serde::Serialize for KeyOrdered<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self.0 {
            Value::Object(members) => {
                let mut sorted: Vec<(&String, &Value)> = members.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                let mut map = serializer.serialize_map(Some(sorted.len()))?;
                for (key, value) in sorted {
                    map.serialize_entry(key, &KeyOrdered(value))?;
                }
                map.end()
            }
            Value::Array(items) => serializer.collect_seq(items.iter().map(KeyOrdered)),
            scalar => scalar.serialize(serializer),
        }
    }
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
