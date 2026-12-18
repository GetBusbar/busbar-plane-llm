// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors
//
//! TRANSITIONAL (busbar-plane-llm#13): the plane's serde_json seam as it was before the flip, moved here
//! unchanged so the code not yet converted to the facade keeps today's behaviour while the lanes convert it.
//! Everything here loses what the facade keeps (serde_json's scanner rewrites `1e2` as `1e+2` and `-0` as `0`);
//! the integration step deletes this module. New code never calls it.

use busbar_plugin_sdk::spans::MAX_JSON_DEPTH;
use serde_json::Value;

/// The document form used by the legacy JSON seam: an exact `serde_json::Value`.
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
/// `busbar_plugin_sdk::json::Value`; this plane's codecs build serde_json trees until
/// busbar-plane-llm#13 moves them onto the facade. The document crosses as its own bytes, so
/// every number keeps its lexeme and every object its key order. `None`: it does not serialize, or
/// nests past the contract's bound.
#[must_use]
pub fn to_contract(value: &Value) -> Option<busbar_plugin_sdk::json::Value> {
    busbar_plugin_sdk::json::parse_value(&to_vec(value).ok()?).ok()
}

/// This plane's tree of a contract document, read back through [`parse`] (exact numbers, the
/// plane's nesting bound): the inverse of [`to_contract`]. `None`: it does not read.
#[must_use]
pub fn from_contract(value: &busbar_plugin_sdk::json::Value) -> Option<Value> {
    parse(&busbar_plugin_sdk::json::to_vec(value).ok()?).ok()
}

/// The bytes `to_vec(&from_contract(value)?)` writes, written straight off the contract's tree: each
/// number is read back from the lexeme the contract writes for it, as [`parse`] reads it, so a
/// document that needs no edit skips the round trip through a second tree.
///
/// # Errors
/// A number whose written lexeme does not read back.
pub fn contract_to_vec(
    value: &busbar_plugin_sdk::json::Value,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&ContractKeyOrdered(value))
}

/// [`KeyOrdered`] over the contract's tree.
struct ContractKeyOrdered<'a>(&'a busbar_plugin_sdk::json::Value);

impl serde::Serialize for ContractKeyOrdered<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use busbar_plugin_sdk::json::{JsonContainerTrait as _, JsonValueTrait as _};
        use serde::ser::{Error as _, SerializeMap};
        let value = self.0;
        if let Some(members) = value.as_object() {
            let mut sorted: Vec<(&str, &busbar_plugin_sdk::json::Value)> = members.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            let mut map = serializer.serialize_map(Some(sorted.len()))?;
            for (key, member) in sorted {
                map.serialize_entry(key, &ContractKeyOrdered(member))?;
            }
            return map.end();
        }
        if let Some(items) = value.as_array() {
            return serializer.collect_seq(items.iter().map(ContractKeyOrdered));
        }
        if let Some(text) = value.as_str() {
            return serializer.serialize_str(text);
        }
        if let Some(flag) = value.as_bool() {
            return serializer.serialize_bool(flag);
        }
        if !value.is_number() {
            return serializer.serialize_unit();
        }
        if let Some(raw) = value.as_raw_number() {
            let number = raw.as_str().parse::<serde_json::Number>();
            return number.map_err(S::Error::custom)?.serialize(serializer);
        }
        // A non-finite float the contract writes as `null` reads back as `null`.
        let written = busbar_plugin_sdk::json::to_string(value).map_err(S::Error::custom)?;
        match written.parse::<serde_json::Number>() {
            Ok(number) => number.serialize(serializer),
            Err(_) => serializer.serialize_unit(),
        }
    }
}

/// A document written with every object's members in key order, whatever order its map holds them
/// in. 1.5.5 wrote every body this plane serializes so: its `serde_json` maps were key-ordered.
/// `serde_json`'s `preserve_order` feature turns every map in the build into an insertion-ordered
/// one, and Cargo unifies features across a binary, so a crate linked beside this plane that enables it
/// would otherwise reorder the members of every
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

/// The tree bridge of the router shim strip (the leaf-operation crossing; a writer that writes the
/// shaped body itself never writes these members, `wire_shim::ROUTER_SHIM_KEYS`).
///
/// Remove the router-internal shim keys the route layer injects for path-model ingress protocols
/// (`gemini`, `bedrock`), whose wire carries the model in the URL and stream intent in the path.
///
///   - The gemini JSON-array key is never a native body field for any backend (it only affects
///     response framing), so it is stripped unconditionally, for body-model ingress too.
///   - `stream` is a body field for body-model protocols (openai/anthropic/cohere/responses), where
///     the egress writer authoritatively writes `"stream": <ir.stream>`, and a path shim for
///     path-model egress (`gemini`/`bedrock`). So it is stripped iff the egress is gemini/bedrock,
///     never by ingress: an ingress-gated strip would delete the writer-authored `"stream": true` on a
///     path-model-ingress to body-model-egress streaming hop, and the backend would answer non-streaming.
///   - `model` is never stripped here: a body-model egress requires it and `rewrite_model` installs
///     the authoritative one. Within one dialect the relay removes the spliced `model`.
///
/// Returns whether the body changed. It runs on a translated body only; within one dialect the relay
/// removes the same members by byte splices (`exchange::attempt::relay_request`).
pub fn strip_router_shim_keys(v: &mut Value, egress_protocol: &str) -> bool {
    let mut changed = false;
    if let Some(obj) = v.as_object_mut() {
        for key in crate::codec::wire_shim::ROUTER_SHIM_KEYS.iter().copied() {
            if obj.remove(key).is_some() {
                changed = true;
            }
        }

        if crate::codec::decl_of(egress_protocol)
            .map(|d| d.has_model_in_url)
            .unwrap_or(false)
            && obj.remove("stream").is_some()
        {
            changed = true;
        }
    }
    changed
}
/// The default serde reader's refusal of `body`, when it refuses it (the text a refused body is
/// answered with is that reader's own words); `None` when it reads.
#[cold]
#[inline(never)]
pub fn serde_refusal(body: &[u8]) -> Option<serde_json::Error> {
    serde_json::from_slice::<Value>(body).err()
}

// ---------------------------------------------------------------------------------------------------
// Bridges for the marked files (design 2.5). A marked file names no tree type; until F4 flips the IR
// these three are where it meets a shared serde tree. All greppable by `legacy::`; F4 deletes them.
// ---------------------------------------------------------------------------------------------------

/// The shared (serde) tree of a value read in place; `Value::Null` when it cannot be read. At F4
/// each call becomes `RawJson::capture(raw, scratch).unwrap_or_else(RawJson::null)`.
#[must_use]
pub fn tree(raw: crate::codec::wire::Raw<'_>) -> Value {
    parse::<Value>(raw.bytes()).unwrap_or(Value::Null)
}

/// Write a shared tree's bytes (today's bytes) into the buffer a member was begun in
/// (`legacy::put(obj.key(K), value)`); nothing when the member's name was won by a pass-through
/// member. At F4 each call becomes `obj.canon(K, value.canon())`.
pub fn put(out: Option<&mut Vec<u8>>, value: &Value) {
    if let Some(out) = out {
        write_into(out, value);
    }
}

/// A shared tree as the pass-through text the IR keeps: written in today's spelling into
/// `scratch.text`, then captured; `null` when it cannot be (it nests past the plane's bound). At F4
/// the IR holds the `RawJson` itself and each call goes.
pub fn raw(
    value: &Value,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::json::RawJson {
    let mut text = core::mem::take(&mut scratch.text);
    text.clear();
    write_into(&mut text, value);
    let kept = crate::codec::wire::document(&text)
        .ok()
        .and_then(|document| crate::codec::json::RawJson::capture(document, scratch));
    scratch.text = text;
    kept.unwrap_or_else(crate::codec::json::RawJson::null)
}

impl<'a> crate::codec::wire::Json<'a> for &'a Value {
    type Elems = std::slice::Iter<'a, Value>;

    fn kind(self) -> crate::codec::wire::Kind {
        use crate::codec::wire::Kind;
        match self {
            Value::Null => Kind::Null,
            Value::Bool(_) => Kind::Bool,
            Value::Number(_) => Kind::Number,
            Value::String(_) => Kind::String,
            Value::Array(_) => Kind::Array,
            Value::Object(_) => Kind::Object,
        }
    }

    fn member(self, key: &str) -> Option<Self> {
        Value::get(self, key)
    }

    fn elems(self) -> Self::Elems {
        Value::as_array(self).map_or(&[][..], Vec::as_slice).iter()
    }

    fn as_bool(self) -> Option<bool> {
        Value::as_bool(self)
    }

    fn as_u64(self) -> Option<u64> {
        Value::as_u64(self)
    }

    fn as_i64(self) -> Option<i64> {
        Value::as_i64(self)
    }

    fn as_f64(self) -> Option<f64> {
        Value::as_f64(self)
    }

    fn lexeme<R>(self, read: impl FnOnce(&str) -> R) -> Option<R> {
        match self {
            // `arbitrary_precision`: the number's spelling as read.
            Value::Number(number) => Some(read(number.as_str())),
            _ => None,
        }
    }

    fn text_is(self, want: &str) -> bool {
        Value::as_str(self) == Some(want)
    }

    fn text(self) -> Option<std::borrow::Cow<'a, str>> {
        Value::as_str(self).map(std::borrow::Cow::Borrowed)
    }

    fn string(self) -> Option<String> {
        Value::as_str(self).map(String::from)
    }

    fn members(self, mut each: impl FnMut(std::borrow::Cow<'a, str>, Self)) -> bool {
        let Some(object) = Value::as_object(self) else {
            return false;
        };
        for (key, value) in object {
            each(std::borrow::Cow::Borrowed(key.as_str()), value);
        }
        true
    }
}

/// A shared tree as pass-through text, for code that still builds one (tests, unconverted
/// readers): [`raw`].
impl From<Value> for crate::codec::json::RawJson {
    fn from(value: Value) -> Self {
        raw(&value, &mut crate::codec::wire::Scratch::default())
    }
}

/// Tests only: pass-through text compares with a shared tree by meaning.
impl PartialEq<Value> for crate::codec::json::RawJson {
    fn eq(&self, other: &Value) -> bool {
        tree(self.canon().raw()) == *other
    }
}

#[cfg(test)]
mod contract_to_vec_tests {
    use super::{contract_to_vec, from_contract, to_vec};

    #[test]
    fn the_contract_is_written_as_its_round_trip_through_a_second_tree_writes_it() {
        let body = br#"{"z":[1.50,-0.0,1e5,12345678901234567890123],"a":{"y":"\u00e9\n","b":null},"m":true}"#;
        let contract = busbar_plugin_sdk::json::parse_value(body).expect("reads");
        let round_trip = from_contract(&contract)
            .and_then(|tree| to_vec(&tree).ok())
            .expect("bridges");
        assert_eq!(contract_to_vec(&contract).expect("writes"), round_trip);
        assert_eq!(
            round_trip,
            r#"{"a":{"b":null,"y":"é\n"},"m":true,"z":[1.50,-0.0,1e+5,12345678901234567890123]}"#
                .as_bytes()
        );
    }
}
