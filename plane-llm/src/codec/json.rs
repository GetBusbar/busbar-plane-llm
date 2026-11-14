// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors
//
//! The LLM plane's own JSON seam (#83a O6): the one place this plane names its JSON library. Every
//! body parse and serialize on the translate path goes through here. Parsing uses serde_json with
//! arbitrary precision so provider counts reach validation without a binary64 round trip. The
//! serializer uses serde_json as well, preserving its arbitrary-precision number representation.

use busbar_contract::spans::{exceeds_max_depth, MAX_JSON_DEPTH};
use serde_json::Value;

/// The document forms used by the JSON seam: an exact value or validation without a DOM.
///
/// `Value` cannot use its ordinary `Deserialize` implementation here: with arbitrary precision,
/// it interprets literal objects containing serde_json's private number key as numeric tokens.
pub trait JsonDocument: Sized {
    fn parse_json(bytes: &[u8]) -> Result<Self, serde_json::Error>;
}

impl JsonDocument for Value {
    fn parse_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        busbar_contract::spans::parse_value(bytes)
    }
}

impl JsonDocument for serde::de::IgnoredAny {
    fn parse_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// Parse body bytes while retaining exact decimal numbers. Rejects deeply nested input (`MAX_JSON_DEPTH`)
/// before building a `Value`, returning a parse `Err` so callers take their malformed-body (400) path.
#[inline]
pub fn parse<T: JsonDocument>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    if exceeds_max_depth(bytes, MAX_JSON_DEPTH) {
        return T::parse_json(b"");
    }
    T::parse_json(bytes)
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
    serde_json::to_vec(&KeyOrdered(&serde_json::to_value(value)?))
}

/// Serialize a document to a `String` (error envelopes, SSE-event data) with exact numbers, every
/// object's members in key order ([`KeyOrdered`]).
#[inline]
pub fn to_string<T: serde::Serialize + ?Sized>(value: &T) -> Result<String, serde_json::Error> {
    serde_json::to_string(&KeyOrdered(&serde_json::to_value(value)?))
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
                sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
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
/// bytes" suffices to correlate.
#[inline]
pub fn parse_err_log(bytes_len: usize) -> String {
    format!("invalid JSON ({bytes_len} bytes)")
}

#[cfg(test)]
#[path = "tests/json_seam_tests.rs"]
mod seam_tests;

// Validate duplicates independently without retaining or reserializing generated text.
// Numeric visitors discard values; accounting always reads the original exact-number JSON.
pub(crate) fn validate_unique_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    use serde::Deserialize;
    use std::collections::BTreeSet;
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
                    let mut keys = BTreeSet::new();
                    while let Some(key) = map.next_key::<String>()? {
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
