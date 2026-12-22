//! Gemini structured output (`responseMimeType` / `responseSchema` / `responseJsonSchema`) and
//! the JSON-Schema sanitizing and `$ref` inlining Gemini's schema subset needs.
//!
//! The projection builds no tree. The caller's schema is read through [`Json`] (a span of the body,
//! or the IR's shared tree until the IR carries text) and written twice into buffers the exchange
//! holds ([`SchemaWork`]): first with every local `$ref` inlined, as canonical text (members in name
//! order, numbers and strings as the plane spells them); then that text is read in place and written
//! sanitized for Gemini's subset into the output buffer. Equality of two subschemas is equality of
//! their canonical text, which is what equality of the shared trees was.

use super::*;
#[cfg(test)]
use crate::codec::json::legacy;
use crate::codec::keys;
use crate::codec::wire::canon::Members;
use crate::codec::wire::{
    put_bool, put_null, put_str, Arr, Canon, Json, Kind, Obj, Raw, Scratch, Str,
};

/// The text `{"allOf":[false]}`: the unsatisfiable schema a refused projection is sent as.
const GEMINI_SCHEMA_UNSATISFIABLE: &[u8] = br#"{"allOf":[false]}"#;

/// The buffers one exchange's schema projections write through, and the one inlining allowance they
/// all spend: allocated when the first schema is projected, reused for every later one, released
/// with the exchange.
#[derive(Default)]
pub(super) struct SchemaWork {
    /// The schema with its references inlined, as canonical text.
    resolved: Vec<u8>,
    /// The sanitized projection, the bytes the writer copies onto the wire.
    projected: Vec<u8>,
    refs: RefWork,
    /// What is left of the request's allowance: every tool's schema and the response schema draw
    /// on it, so many schemas cannot each expand to the ceiling.
    budget: GeminiInlineBudget,
}

impl SchemaWork {
    /// The last projection's text.
    pub(super) fn projected(&self) -> &[u8] {
        &self.projected
    }
}

/// The reference walk's own buffers.
#[derive(Default)]
struct RefWork {
    /// An intersection's output, staged while both operands are still read from the walk's output.
    merged: Vec<u8>,
    /// The decoded pointers of the references being inlined, end to end.
    pointers: Vec<u8>,
    /// Each active pointer's span of `pointers`, innermost last.
    active: Vec<(usize, usize)>,
    /// One decoded JSON Pointer token.
    token: String,
    /// The bytes the request's pointer lookups may have scanned so far, every schema's together
    /// (see [`GEMINI_SCHEMA_REF_MAX_SCAN`]).
    scanned: usize,
}

/// The document one schema's references are resolved against, and what they resolved to: a pointer
/// met again is not looked up again. Lives for one projection.
struct SchemaRoot<J> {
    node: J,
    /// The document's length in bytes, which each token of a lookup may scan; 0 for a tree, whose
    /// members are found by name.
    span: usize,
    /// Decoded pointer bytes stored contiguously across all cached lookups for this projection.
    key_pool: Vec<u8>,
    /// The value each decoded pointer names, keyed by pointer hash with `(start, end)` in `key_pool`.
    targets: foldhash::HashMap<u64, (usize, usize, J)>,
}

impl<J> SchemaRoot<J> {
    fn new(node: J, span: usize) -> Self {
        Self {
            node,
            span,
            key_pool: Vec::new(),
            targets: foldhash::HashMap::default(),
        }
    }
}

/// The value `pointer` names in `root`, from the lookups already made or by a new one, whose scan
/// is charged to `scanned` first; none when it names nothing or the request has scanned its fill.
fn resolved_target<'a, J: Json<'a>>(
    root: &mut SchemaRoot<J>,
    pointer: &[u8],
    token: &mut String,
    scanned: &mut usize,
) -> Option<J> {
    use std::hash::BuildHasher as _;
    let hash = foldhash::fast::FixedState::default().hash_one(pointer);
    if let Some(&(_, _, target)) = root
        .targets
        .get(&hash)
        .filter(|entry| root.key_pool.get(entry.0..entry.1) == Some(pointer))
    {
        return Some(target);
    }
    let tokens = pointer.iter().filter(|&&byte| byte == b'/').count();
    *scanned = scanned.saturating_add(tokens.saturating_mul(root.span));
    if *scanned > GEMINI_SCHEMA_REF_MAX_SCAN {
        return None;
    }
    let target = pointer_target(root.node, pointer, token)?;
    let start = root.key_pool.len();
    root.key_pool.extend_from_slice(pointer);
    root.targets
        .insert(hash, (start, root.key_pool.len(), target));
    Some(target)
}

/// Whether the pointer decoded at `pointers[start..]` is one already being inlined: a read of the
/// walk's own stack of references being inlined (`active`, spans of `pointers`), which lives for one
/// projection and is as deep as the schema's reference chain.
fn pointer_active(pointers: &[u8], active: &[(usize, usize)], start: usize) -> bool {
    let pointer = pointers.get(start..).unwrap_or_default();
    active
        .iter()
        .any(|&(from, to)| pointers.get(from..to) == Some(pointer))
}

/// Write `write`'s text into the scratch text buffer and hand it to `read` as one value.
fn with_written<R>(
    scratch: &mut Scratch,
    write: impl FnOnce(&mut Vec<u8>, &mut Scratch),
    read: impl FnOnce(Raw<'_>, &mut Scratch) -> R,
) -> R {
    let mut text = core::mem::take(&mut scratch.text);
    text.clear();
    write(&mut text, scratch);
    let value = read(Raw::new(&text), scratch);
    scratch.text = text;
    value
}

/// Read Gemini's structured-output directive from `generationConfig` into [`crate::codec::ir::IrResponseFormat`].
pub(super) fn read_gemini_response_format(
    gen_config: Option<Raw<'_>>,
    scratch: &mut Scratch,
) -> Option<crate::codec::ir::IrResponseFormat> {
    let [mime, typed_schema, json_schema] = gen_config?.pick([
        FIELD_RESPONSE_MIME_TYPE,
        FIELD_RESPONSE_SCHEMA,
        FIELD_RESPONSE_JSON_SCHEMA,
    ]);
    let mime = mime.and_then(Raw::str);
    use crate::codec::json::RawJson;
    let captured = |raw: Raw<'_>, scratch: &mut Scratch| {
        RawJson::capture(raw, scratch).unwrap_or_else(RawJson::null)
    };
    let schema = match typed_schema {
        Some(schema) => Some(with_written(
            scratch,
            |out, scratch| write_openapi_schema(schema, 0, out, scratch),
            captured,
        )),
        None => json_schema.map(|schema| captured(schema, scratch)),
    };
    if mime.is_none() && schema.is_none() {
        return None;
    }
    let json = schema.is_some() || mime.is_some_and(|m| m.is(MIME_APPLICATION_JSON));
    Some(crate::codec::ir::IrResponseFormat::with_schema(
        json,
        schema.map(crate::codec::ir::IrJson::from_raw),
    ))
}

/// A Gemini OpenAPI-subset `Schema` (`parameters`) normalized into the IR's JSON Schema
/// (IR audit GEM-11): the shared tree of its normalized text.
pub(super) fn read_gemini_openapi_schema<R>(
    schema: Raw<'_>,
    scratch: &mut Scratch,
    read: impl FnOnce(Raw<'_>, &mut Scratch) -> R,
) -> R {
    with_written(
        scratch,
        |out, scratch| write_openapi_schema(schema, 0, out, scratch),
        read,
    )
}

/// `read` over the decoded text of a short string (a word: at most 32 bytes once decoded) with no
/// allocation; `None` when an escaped spelling decodes longer.
pub(super) fn short_text<R>(text: Str<'_>, read: impl FnOnce(&str) -> R) -> Option<R> {
    if let Some(plain) = text.plain() {
        return Some(read(plain));
    }
    let mut word = [0u8; 32];
    let mut len = 0;
    for byte in text.decoded() {
        *word.get_mut(len)? = byte;
        len += 1;
    }
    Some(read(core::str::from_utf8(word.get(..len)?).ok()?))
}

/// The JSON Schema spelling of a Gemini `Type` enum name as the caller wrote it (escapes decoded).
fn json_schema_type_of(text: Str<'_>) -> Option<&'static str> {
    short_text(text, json_schema_type_name).flatten()
}

/// Write a Gemini OpenAPI-subset schema as JSON Schema: `type` names in JSON Schema's spelling,
/// `nullable` folded into a `[type, "null"]` union. Members in name order, the last of a repeated
/// name, as the shared tree held them; the text is read back only by the tree bridge.
fn write_openapi_schema(v: Raw<'_>, depth: usize, out: &mut Vec<u8>, scratch: &mut Scratch) {
    if !v.is_object() || depth > GEMINI_SCHEMA_INLINE_MAX_DEPTH {
        out.extend_from_slice(v.bytes());
        return;
    }
    let [nullable, ty] = v.pick([FIELD_NULLABLE, keys::TYPE]);
    let type_text = ty.and_then(Raw::str);
    let mapped = type_text.and_then(json_schema_type_of);
    let (drop_nullable, type_pair) = match (nullable.and_then(Raw::as_bool), type_text) {
        (Some(nullable), Some(text)) => {
            let is_null = match mapped {
                Some(name) => name == FIELD_NULL,
                None => text.is(FIELD_NULL),
            };
            (true, nullable && !is_null)
        }
        (Some(false), None) => (true, false),
        _ => (false, false),
    };
    out.push(b'{');
    let mut first = true;
    v.each_member(scratch, |key, value, scratch| {
        if drop_nullable && key.is(FIELD_NULLABLE) {
            return true;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        out.extend_from_slice(key.bytes());
        out.push(b':');
        if key.is(keys::TYPE) {
            let put_type = |out: &mut Vec<u8>| match (mapped, type_text) {
                (Some(name), _) => put_str(out, name),
                (None, Some(text)) => out.extend_from_slice(text.bytes()),
                (None, None) => out.extend_from_slice(value.bytes()),
            };
            if type_pair {
                out.push(b'[');
                put_type(out);
                out.push(b',');
                put_str(out, FIELD_NULL);
                out.push(b']');
            } else {
                put_type(out);
            }
        } else if key.is(keys::PROPERTIES) || key.is("$defs") || key.is(keys::DEFINITIONS) {
            if value.is_object() {
                out.push(b'{');
                let mut first_name = true;
                value.each_member(scratch, |name, child, scratch| {
                    if !first_name {
                        out.push(b',');
                    }
                    first_name = false;
                    out.extend_from_slice(name.bytes());
                    out.push(b':');
                    write_openapi_schema(child, depth + 1, out, scratch);
                    true
                });
                out.push(b'}');
            } else {
                out.extend_from_slice(value.bytes());
            }
        } else if key.is("items") || key.is(keys::ADDITIONAL_PROPERTIES) {
            write_openapi_schema(value, depth + 1, out, scratch);
        } else if (key.is("anyOf") || key.is("oneOf") || key.is("allOf") || key.is("prefixItems"))
            && value.is_array()
        {
            out.push(b'[');
            for (index, child) in value.elems().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_openapi_schema(child, depth + 1, out, scratch);
            }
            out.push(b']');
        } else {
            out.extend_from_slice(value.bytes());
        }
        true
    });
    out.push(b'}');
}

/// Project [`crate::codec::ir::IrResponseFormat`] into a Gemini `generationConfig` record. The
/// only code that builds this wire shape: a JSON directive emits `responseMimeType:"application/json"`
/// plus the sanitized `responseSchema`; a non-JSON one emits nothing (Gemini defaults to text).
pub(super) fn write_gemini_response_format(
    gen_config: &mut crate::codec::carry::Record<'_>,
    rf: &crate::codec::ir::IrResponseFormat,
    scratch: &mut Scratch,
    work: &mut SchemaWork,
) {
    use crate::codec::carry::Member;
    use crate::codec::json::RawJson;
    if !rf.json {
        return;
    }
    gen_config.insert(FIELD_RESPONSE_MIME_TYPE, Member::Str(MIME_APPLICATION_JSON));
    if let Some(schema) = &rf.schema {
        // Captured text is read in place; a tree an unmigrated reader built is lent (Stage C
        // removes that arm).
        let field = match schema.canon() {
            Some(text) => project_gemini_schema(
                text.raw(),
                text.bytes().len(),
                FIELD_RESPONSE_SCHEMA,
                FIELD_RESPONSE_JSON_SCHEMA,
                work,
            ),
            None => project_gemini_schema(
                schema.tree(),
                0,
                FIELD_RESPONSE_SCHEMA,
                FIELD_RESPONSE_JSON_SCHEMA,
                work,
            ),
        };
        gen_config.insert(
            field,
            Member::Raw(
                RawJson::capture_text(work.projected(), scratch).unwrap_or_else(RawJson::null),
            ),
        );
    }
}

/// JSON-Schema keywords Gemini's OpenAPI-subset validator rejects with a 400 in a `responseSchema`.
fn gemini_schema_rejected(word: &str) -> bool {
    matches!(
        word,
        "$schema"
            | "$id"
            | "$ref"
            | "$defs"
            | keys::DEFINITIONS
            | "additionalItems"
            | "patternProperties"
            | "unevaluatedProperties"
            | "const"
            | "examples"
            | "$comment"
    )
}

/// JSON-Schema keywords whose value is a map from a caller-chosen name to a subschema. The keys are
/// field names, so [`gemini_schema_rejected`] applies only to their schemas. (`$defs`, `definitions`
/// and `patternProperties` are stripped whole, so never reach the descent.)
fn gemini_schema_name_keyed(word: &str) -> bool {
    matches!(word, keys::PROPERTIES | "dependentSchemas")
}

#[derive(Clone, Copy)]
enum SchemaChildren {
    Names,
    Many,
    One,
    Literal,
}

fn schema_children(key: &str) -> SchemaChildren {
    match key {
        keys::PROPERTIES
        | "dependentSchemas"
        | "$defs"
        | keys::DEFINITIONS
        | "patternProperties" => SchemaChildren::Names,
        "items" | "anyOf" | "oneOf" | "allOf" | "prefixItems" => SchemaChildren::Many,
        keys::ADDITIONAL_PROPERTIES
        | "additionalItems"
        | "unevaluatedProperties"
        | "unevaluatedItems"
        | "contains"
        | "propertyNames"
        | "not"
        | "if"
        | "then"
        | "else"
        | "contentSchema" => SchemaChildren::One,
        _ => SchemaChildren::Literal,
    }
}

/// A member name of canonical text as a keyword: the text when it spells no escape (no keyword
/// does), else none (`""`, which no keyword is).
fn word(key: Str<'_>) -> &str {
    key.plain().unwrap_or("")
}

/// Closed objects use Gemini's JSON Schema member. Its type names and nullable unions retain
/// their JSON Schema spelling. The typed Schema member takes Gemini's Type enum instead.
///
/// Writes the projection into `work` ([`SchemaWork::projected`]) and returns the member it belongs
/// in: `typed_field`, or `json_field` when the schema holds a boolean `additionalProperties`. The
/// expansion is charged to `work`'s allowance, which every projection through `work` shares.
/// `span` is `schema`'s length in bytes when it is text, 0 when it is a tree ([`SchemaRoot`]).
pub(super) fn project_gemini_schema<'a, J: Json<'a>>(
    schema: J,
    span: usize,
    typed_field: &'static str,
    json_field: &'static str,
    work: &mut SchemaWork,
) -> &'static str {
    let budget = &mut work.budget;
    resolve_into(schema, span, &mut work.resolved, &mut work.refs, budget);
    let resolved = Canon::from_canonical(&work.resolved);
    let needs_json = needs_json_schema(resolved);
    work.projected.clear();
    write_sanitized(resolved, !needs_json, &mut work.projected);
    if needs_json {
        json_field
    } else {
        typed_field
    }
}

/// Whether the sanitized schema holds a boolean `additionalProperties` at a schema position.
fn needs_json_schema(node: Canon<'_>) -> bool {
    if !node.raw().is_object() {
        return false;
    }
    for (key, value) in node.members() {
        let word = word(key);
        if word == keys::ADDITIONAL_PROPERTIES {
            if value.raw().kind() == Kind::Bool {
                return true;
            }
            continue;
        }
        if gemini_schema_rejected(word) {
            continue;
        }
        let found = if gemini_schema_name_keyed(word) {
            names_need_json(value)
        } else {
            match schema_children(word) {
                SchemaChildren::Names => names_need_json(value),
                SchemaChildren::Many if value.raw().is_array() => value
                    .raw()
                    .elems()
                    .any(|child| needs_json_schema(Canon::from_canonical(child.bytes()))),
                SchemaChildren::Many | SchemaChildren::One => needs_json_schema(value),
                SchemaChildren::Literal => false,
            }
        };
        if found {
            return true;
        }
    }
    false
}

/// [`needs_json_schema`] over a name-keyed map's schemas.
fn names_need_json(value: Canon<'_>) -> bool {
    if value.raw().is_object() {
        value.members().any(|(_, child)| needs_json_schema(child))
    } else {
        needs_json_schema(value)
    }
}

/// The Gemini `Type` enum value of a JSON Schema type name.
fn gemini_type_of(name: Str<'_>) -> Option<&'static str> {
    match name.plain()? {
        "string" => Some("STRING"),
        "number" => Some("NUMBER"),
        "integer" => Some("INTEGER"),
        "boolean" => Some("BOOLEAN"),
        "array" => Some("ARRAY"),
        "object" => Some("OBJECT"),
        "null" => Some("NULL"),
        _ => None,
    }
}

/// What the typed `Schema` member rewrites in one object: the `type` written as its enum value (the
/// discovery document's `Schema.type` is the `Type` enum), and whether `nullable: true` is written
/// for a `[T, "null"]` union.
fn gemini_nullable_rewrite(node: Raw<'_>) -> (Option<&'static str>, bool) {
    let [ty, flag] = node.pick([keys::TYPE, FIELD_NULLABLE]);
    let Some(ty) = ty else {
        return (None, false);
    };
    if let Some(name) = ty.str() {
        return (gemini_type_of(name), false);
    }
    let mut types = ty.elems();
    let (Some(first), Some(second), None) = (types.next(), types.next(), types.next()) else {
        return (None, false);
    };
    let (Some(first), Some(second)) = (first.str(), second.str()) else {
        return (None, false);
    };
    let non_null = if first.is(FIELD_NULL) && !second.is(FIELD_NULL) {
        second
    } else if second.is(FIELD_NULL) && !first.is(FIELD_NULL) {
        first
    } else {
        return (None, false);
    };
    match gemini_type_of(non_null) {
        Some(name) if flag.is_none_or(|flag| flag.as_bool() == Some(true)) => (Some(name), true),
        _ => (None, false),
    }
}

/// One object written member by member from canonical text: names copied as written.
struct CanonObj<'o> {
    out: &'o mut Vec<u8>,
    first: bool,
}

impl<'o> CanonObj<'o> {
    fn open(out: &'o mut Vec<u8>) -> Self {
        out.push(b'{');
        Self { out, first: true }
    }

    fn begin(&mut self) {
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
    }

    /// Begin member `key`; the value goes into the returned buffer.
    fn key(&mut self, key: Str<'_>) -> &mut Vec<u8> {
        self.begin();
        self.out.extend_from_slice(key.bytes());
        self.out.push(b':');
        &mut *self.out
    }

    fn put(&mut self, key: Str<'_>, value: &[u8]) {
        self.key(key).extend_from_slice(value);
    }

    fn put_named(&mut self, key: &str, value: &[u8]) {
        self.begin();
        put_str(self.out, key);
        self.out.push(b':');
        self.out.extend_from_slice(value);
    }

    fn close(self) {
        self.out.push(b'}');
    }
}

/// Write the canonical schema `node` sanitized for Gemini: rejected keywords and non-boolean
/// `additionalProperties` dropped, schema positions descended (defaults, enum values and examples
/// stay opaque caller data). `typed`: also write the typed `Schema` member's spelling
/// ([`gemini_nullable_rewrite`]) at every schema position.
fn write_sanitized(node: Canon<'_>, typed: bool, out: &mut Vec<u8>) {
    if !node.raw().is_object() {
        out.extend_from_slice(node.bytes());
        return;
    }
    let (type_name, mut nullable) = if typed {
        gemini_nullable_rewrite(node.raw())
    } else {
        (None, false)
    };
    let mut obj = CanonObj::open(out);
    for (key, value) in node.members() {
        let word = word(key);
        if word == keys::ADDITIONAL_PROPERTIES {
            if value.raw().kind() == Kind::Bool {
                obj.put(key, value.bytes());
            }
            continue;
        }
        if gemini_schema_rejected(word) {
            continue;
        }
        if nullable && key.cmp_str(FIELD_NULLABLE).is_ge() {
            obj.put_named(FIELD_NULLABLE, b"true");
            nullable = false;
            if word == FIELD_NULLABLE {
                continue;
            }
        }
        let slot = obj.key(key);
        if gemini_schema_name_keyed(word) {
            write_sanitized_names(value, typed, slot);
            continue;
        }
        match schema_children(word) {
            SchemaChildren::Names => write_sanitized_names(value, typed, slot),
            SchemaChildren::Many if value.raw().is_array() => {
                let mut items = Arr::open(slot);
                for child in value.raw().elems() {
                    write_sanitized(Canon::from_canonical(child.bytes()), typed, items.item());
                }
                items.close();
            }
            SchemaChildren::Many | SchemaChildren::One => write_sanitized(value, typed, slot),
            SchemaChildren::Literal => match type_name {
                Some(name) if word == keys::TYPE => put_str(slot, name),
                _ => slot.extend_from_slice(value.bytes()),
            },
        }
    }
    if nullable {
        obj.put_named(FIELD_NULLABLE, b"true");
    }
    obj.close();
}

/// The name-keyed half of sanitizing: names kept verbatim (caller field names), every value
/// sanitized as a schema.
fn write_sanitized_names(value: Canon<'_>, typed: bool, out: &mut Vec<u8>) {
    if !value.raw().is_object() {
        write_sanitized(value, typed, out);
        return;
    }
    let mut obj = CanonObj::open(out);
    for (name, child) in value.members() {
        write_sanitized(child, typed, obj.key(name));
    }
    obj.close();
}

#[cfg(test)]
fn canonical_text(value: &serde_json::Value) -> Vec<u8> {
    let mut text = Vec::new();
    legacy::write_into(&mut text, value);
    text
}

#[cfg(test)]
pub(super) fn sanitize_gemini_schema(schema: &serde_json::Value) -> serde_json::Value {
    let text = canonical_text(schema);
    let mut out = Vec::new();
    write_sanitized(Canon::from_canonical(&text), true, &mut out);
    legacy::tree(Raw::new(&out))
}

/// Ceiling on nodes one request's `$ref` resolutions may emit. The `active` stack stops
/// self-reference but not a cycle-free schema whose expansion is enormous: N chained definitions
/// each referencing the next twice inline to 2^N nodes.
pub(super) const GEMINI_SCHEMA_INLINE_MAX_NODES: usize = 100_000;

/// Cumulative allowance, for all of one request's schemas, for the text the inlining walk writes
/// (names and strings as escaped, number lexemes, literals, punctuation) and for pointer decoding
/// scratch. Node bounds alone cannot constrain expansion of a large description or number through
/// many references. Sanitizing the bounded result only makes a constant-factor copy. Charge before
/// writing, including the pointer decoding scratch.
pub(super) const GEMINI_SCHEMA_INLINE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Ceiling on the bytes one request's `$ref` lookups may scan. A schema held as text has no index:
/// each token of a pointer reads up to the whole document, so many distinct references into a large
/// schema cost their product while writing next to nothing the byte allowance would see.
const GEMINI_SCHEMA_REF_MAX_SCAN: usize = 256 * 1024 * 1024;

/// What an object or an array writes around its contents: its two brackets.
const BRACKETS: usize = 2;

/// What a member name writes beside its escaped text: two quotes, the colon and a separator.
const NAME_PUNCTUATION: usize = 4;

/// The two quotes of a string.
const QUOTES: usize = 2;

/// The separator an array element may need.
const SEPARATOR: usize = 1;

/// Ceiling on inlined nesting depth, matching the substrate JSON parser's input depth guard. That
/// guard sees the schema as it arrives; inlining can multiply it, so a few thousand chained shallow
/// definitions could write text deep enough to overflow the stack on the walks that read it back.
pub(super) const GEMINI_SCHEMA_INLINE_MAX_DEPTH: usize = 128;

/// One request's inlining allowance, owned by [`SchemaWork`] and threaded through every schema's
/// walk so every branch of every schema draws on the same pool.
pub(super) struct GeminiInlineBudget {
    remaining_nodes: usize,
    remaining_bytes: usize,
    depth: usize,
    failed: bool,
}

impl Default for GeminiInlineBudget {
    fn default() -> Self {
        Self::full()
    }
}

/// The bytes `text` takes inside a JSON string, its escapes counted as [`put_str`] writes them.
fn escaped_len(text: &str) -> usize {
    text.bytes()
        .map(|byte| match byte {
            b'"' | b'\\' | 0x08 | 0x0c | b'\n' | b'\r' | b'\t' => 2,
            0..=0x1f => 6,
            _ => 1,
        })
        .sum()
}

impl GeminiInlineBudget {
    fn full() -> Self {
        Self {
            remaining_nodes: GEMINI_SCHEMA_INLINE_MAX_NODES,
            remaining_bytes: GEMINI_SCHEMA_INLINE_MAX_BYTES,
            depth: 0,
            failed: false,
        }
    }

    /// Start the next schema on what the earlier ones left. A refusal belongs to the schema that
    /// earned it (an unresolved reference in one tool says nothing about the next); what was spent
    /// stays spent.
    fn next_schema(&mut self) {
        self.depth = 0;
        self.failed = false;
    }

    fn bytes(&mut self, count: usize) -> bool {
        if self.failed || count > self.remaining_bytes {
            self.failed = true;
            return false;
        }
        self.remaining_bytes -= count;
        true
    }

    /// Charge a member name as it is written, with its quotes, colon and separator.
    fn name(&mut self, name: &str) -> bool {
        !self.failed && self.bytes(escaped_len(name).saturating_add(NAME_PUNCTUATION))
    }

    /// Charge a string as it is written, quotes included.
    fn string(&mut self, text: &str) -> bool {
        !self.failed && self.bytes(escaped_len(text).saturating_add(QUOTES))
    }

    fn node(&mut self) -> bool {
        if self.failed || self.remaining_nodes == 0 || self.depth >= GEMINI_SCHEMA_INLINE_MAX_DEPTH
        {
            self.failed = true;
            return false;
        }
        self.remaining_nodes -= 1;
        self.depth += 1;
        true
    }
}

/// A scalar written as the plane spells it, its bytes charged first: a number's lexeme verbatim, a
/// string re-escaped. One the allowance does not cover is written `null`, in text the refusal then
/// replaces ([`resolve_into`]).
fn put_scalar<'a, J: Json<'a>>(value: J, out: &mut Vec<u8>, budget: &mut GeminiInlineBudget) {
    let written = match value.kind() {
        Kind::Bool => {
            let flag = value.as_bool().unwrap_or_default();
            let paid = budget.bytes(if flag { "true".len() } else { "false".len() });
            if paid {
                put_bool(out, flag);
            }
            paid
        }
        Kind::Number => value
            .lexeme(|lexeme| {
                let paid = budget.bytes(lexeme.len());
                if paid {
                    out.extend_from_slice(lexeme.as_bytes());
                }
                paid
            })
            .unwrap_or_default(),
        Kind::String => {
            let text = value.text().unwrap_or_default();
            let paid = budget.string(&text);
            if paid {
                put_str(out, &text);
            }
            paid
        }
        Kind::Null | Kind::Array | Kind::Object => {
            budget.bytes(FIELD_NULL.len());
            false
        }
    };
    if !written {
        put_null(out);
    }
}

/// Entry point: inline references against the original document into `out` as canonical text and
/// remove definition containers. Unsupported, recursive or over-budget expansion is an explicit
/// unsatisfiable conjunction; Gemini may reject that representation, but it must never receive a
/// silently weakened schema. `budget` may already be part spent by the request's earlier schemas.
fn resolve_into<'a, J: Json<'a>>(
    schema: J,
    span: usize,
    out: &mut Vec<u8>,
    refs: &mut RefWork,
    budget: &mut GeminiInlineBudget,
) {
    budget.next_schema();
    out.clear();
    refs.merged.clear();
    refs.pointers.clear();
    refs.active.clear();
    let mut root = SchemaRoot::new(schema, span);
    inline(schema, &mut root, out, refs, budget);
    if budget.failed {
        out.clear();
        out.extend_from_slice(GEMINI_SCHEMA_UNSATISFIABLE);
    }
}

/// Inline local JSON Pointer references against the original document, preserving container paths
/// and escaped property names. The active stack holds decoded pointers, not bare definition names.
fn inline<'a, J: Json<'a>>(
    schema: J,
    root: &mut SchemaRoot<J>,
    out: &mut Vec<u8>,
    refs: &mut RefWork,
    budget: &mut GeminiInlineBudget,
) {
    if !budget.node() {
        out.extend_from_slice(b"{}");
        return;
    }
    inline_within_budget(schema, root, out, refs, budget);
    budget.depth -= 1;
}

/// Copy instance data without interpreting any member as a schema keyword. Each node still
/// spends the expansion allowance: repeated references must not copy a large literal for free.
/// A container charges its brackets as it opens; once that or any later charge is refused, nothing
/// more is written into it.
fn inline_literal<'a, J: Json<'a>>(value: J, out: &mut Vec<u8>, budget: &mut GeminiInlineBudget) {
    if !budget.node() {
        out.extend_from_slice(b"{}");
        return;
    }
    match value.kind() {
        Kind::Object => {
            budget.bytes(BRACKETS);
            let mut obj = Obj::open(out);
            value.members(|key, child| {
                if !budget.name(&key) {
                    return;
                }
                if let Some(slot) = obj.key(&key) {
                    inline_literal(child, slot, budget);
                }
            });
            obj.close();
        }
        Kind::Array => {
            budget.bytes(BRACKETS);
            let mut items = Arr::open(out);
            for child in value.elems() {
                if !budget.bytes(SEPARATOR) {
                    break;
                }
                inline_literal(child, items.item(), budget);
            }
            items.close();
        }
        Kind::Null | Kind::Bool | Kind::Number | Kind::String => put_scalar(value, out, budget),
    }
    budget.depth -= 1;
}

fn inline_child<'a, J: Json<'a>>(
    key: &str,
    value: J,
    root: &mut SchemaRoot<J>,
    out: &mut Vec<u8>,
    refs: &mut RefWork,
    budget: &mut GeminiInlineBudget,
) {
    match (schema_children(key), value.kind()) {
        (SchemaChildren::Names, Kind::Object) => {
            if !budget.node() {
                out.extend_from_slice(b"{}");
                return;
            }
            budget.bytes(BRACKETS);
            let mut obj = Obj::open(out);
            value.members(|name, child| {
                if !budget.name(&name) {
                    return;
                }
                if let Some(slot) = obj.key(&name) {
                    inline(child, root, slot, refs, budget);
                }
            });
            obj.close();
            budget.depth -= 1;
        }
        (SchemaChildren::Many, Kind::Array) => {
            if !budget.node() {
                out.extend_from_slice(b"{}");
                return;
            }
            budget.bytes(BRACKETS);
            let mut items = Arr::open(out);
            for child in value.elems() {
                if !budget.bytes(SEPARATOR) {
                    break;
                }
                inline(child, root, items.item(), refs, budget);
            }
            items.close();
            budget.depth -= 1;
        }
        (SchemaChildren::Literal | SchemaChildren::Names, _) => inline_literal(value, out, budget),
        _ => inline(value, root, out, refs, budget),
    }
}

/// The inlining walk proper, reached only through [`inline`], which charges the node/depth budget
/// for this node first.
fn inline_within_budget<'a, J: Json<'a>>(
    schema: J,
    root: &mut SchemaRoot<J>,
    out: &mut Vec<u8>,
    refs: &mut RefWork,
    budget: &mut GeminiInlineBudget,
) {
    if schema.kind() != Kind::Object {
        // Malformed schema primitives/arrays still use the bounded literal copier.
        inline_literal(schema, out, budget);
        return;
    }
    let Some(reference) = schema.member("$ref") else {
        budget.bytes(BRACKETS);
        let mut obj = Obj::open(out);
        schema.members(|key, value| {
            if matches!(&*key, "$defs" | "definitions") || !budget.name(&key) {
                return;
            }
            if let Some(slot) = obj.key(&key) {
                inline_child(&key, value, root, slot, refs, budget);
            }
        });
        obj.close();
        return;
    };
    let start = refs.pointers.len();
    let decoded = reference
        .text()
        .is_some_and(|reference| local_schema_pointer(&reference, budget, &mut refs.pointers));
    let target = if decoded {
        resolved_target(
            root,
            refs.pointers.get(start..).unwrap_or_default(),
            &mut refs.token,
            &mut refs.scanned,
        )
    } else {
        None
    };
    // An unresolved reference must not become an unconstrained schema when the sanitizer removes
    // $ref, a recursive one cannot be inlined, and one past the scan ceiling is not looked up:
    // refuse the whole projection instead.
    let target = match target {
        Some(target) if !pointer_active(&refs.pointers, &refs.active, start) => target,
        _ => {
            refs.pointers.truncate(start);
            budget.failed = true;
            out.extend_from_slice(b"{}");
            return;
        }
    };
    refs.active.push((start, refs.pointers.len()));
    let inlined_at = out.len();
    inline(target, root, out, refs, budget);
    refs.active.pop();
    refs.pointers.truncate(start);
    let siblings_at = out.len();
    budget.bytes(BRACKETS);
    let mut obj = Obj::open(out);
    schema.members(|key, value| {
        if matches!(&*key, "$ref" | "$defs" | "definitions") || !budget.name(&key) {
            return;
        }
        if let Some(slot) = obj.key(&key) {
            inline_child(&key, value, root, slot, refs, budget);
        }
    });
    obj.close();
    refs.merged.clear();
    intersect(
        Canon::from_canonical(out.get(inlined_at..siblings_at).unwrap_or_default()),
        Canon::from_canonical(out.get(siblings_at..).unwrap_or_default()),
        &mut refs.merged,
        budget,
    );
    out.truncate(inlined_at);
    out.extend_from_slice(&refs.merged);
    refs.merged.clear();
}

/// The value `pointer` (decoded, checked by [`local_schema_pointer`]) names in `root`, by JSON
/// Pointer's own rules: `~1` is `/`, `~0` is `~`, an array index is a plain decimal.
fn pointer_target<'a, J: Json<'a>>(root: J, pointer: &[u8], token: &mut String) -> Option<J> {
    let pointer = core::str::from_utf8(pointer).ok()?;
    if pointer.is_empty() {
        return Some(root);
    }
    let mut node = root;
    for escaped in pointer.strip_prefix('/')?.split('/') {
        token.clear();
        let mut chars = escaped.chars();
        while let Some(ch) = chars.next() {
            if ch == '~' {
                match chars.next() {
                    Some('1') => token.push('/'),
                    Some('0') => token.push('~'),
                    _ => return None,
                }
            } else {
                token.push(ch);
            }
        }
        node = match node.kind() {
            Kind::Object => node.member(token.as_str())?,
            Kind::Array => node.elems().nth(pointer_index(token.as_str())?)?,
            _ => return None,
        };
    }
    Some(node)
}

/// A JSON Pointer array index: no sign, no leading zero.
fn pointer_index(token: &str) -> Option<usize> {
    if token.starts_with('+') || (token.starts_with('0') && token.len() != 1) {
        return None;
    }
    token.parse().ok()
}

/// Decode the URI fragment of `reference` onto `into` (before JSON Pointer's own ~0/~1 decoding).
/// Reject malformed escapes rather than accidentally resolving a different target: false, and
/// `into` as it was.
pub(super) fn local_schema_pointer(
    reference: &str,
    budget: &mut GeminiInlineBudget,
    into: &mut Vec<u8>,
) -> bool {
    let Some(fragment) = reference.strip_prefix('#') else {
        return false;
    };
    // One decoded buffer plus up to two replacement buffers per JSON Pointer token. The sum of
    // token lengths never exceeds fragment.len().
    if !budget.bytes(fragment.len().saturating_mul(3)) {
        return false;
    }
    let start = into.len();
    if decode_schema_pointer(fragment, into) {
        return true;
    }
    into.truncate(start);
    false
}

fn decode_schema_pointer(fragment: &str, into: &mut Vec<u8>) -> bool {
    let start = into.len();
    let hex = |byte: Option<u8>| byte.and_then(|byte| char::from(byte).to_digit(16));
    let mut bytes = fragment.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let Some(high) = hex(bytes.next()) else {
                return false;
            };
            let Some(low) = hex(bytes.next()) else {
                return false;
            };
            into.push((high * 16 + low) as u8);
        } else {
            into.push(byte);
        }
    }
    let Ok(pointer) = core::str::from_utf8(into.get(start..).unwrap_or_default()) else {
        return false;
    };
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return false;
    }
    let mut chars = pointer.chars();
    while let Some(ch) = chars.next() {
        if ch == '~' && !matches!(chars.next(), Some('0' | '1')) {
            return false;
        }
    }
    true
}

/// One member of a sorted merge of two canonical objects' members.
enum Side<'a> {
    Left(Str<'a>, Canon<'a>),
    Right(Str<'a>, Canon<'a>),
    Both(Str<'a>, Canon<'a>, Canon<'a>),
}

/// The members of two canonical objects in name order, a name both hold met once.
struct Merge<'a> {
    left: Members<'a>,
    right: Members<'a>,
    next_left: Option<(Str<'a>, Canon<'a>)>,
    next_right: Option<(Str<'a>, Canon<'a>)>,
}

impl<'a> Merge<'a> {
    fn new(left: Canon<'a>, right: Canon<'a>) -> Self {
        let mut left = left.members();
        let mut right = right.members();
        Self {
            next_left: left.next(),
            next_right: right.next(),
            left,
            right,
        }
    }
}

impl<'a> Iterator for Merge<'a> {
    type Item = Side<'a>;

    fn next(&mut self) -> Option<Side<'a>> {
        match (self.next_left, self.next_right) {
            (None, None) => None,
            (Some((key, value)), None) => {
                self.next_left = self.left.next();
                Some(Side::Left(key, value))
            }
            (None, Some((key, value))) => {
                self.next_right = self.right.next();
                Some(Side::Right(key, value))
            }
            (Some((left_key, left)), Some((right_key, right))) => {
                match left_key.decoded().cmp(right_key.decoded()) {
                    core::cmp::Ordering::Less => {
                        self.next_left = self.left.next();
                        Some(Side::Left(left_key, left))
                    }
                    core::cmp::Ordering::Greater => {
                        self.next_right = self.right.next();
                        Some(Side::Right(right_key, right))
                    }
                    core::cmp::Ordering::Equal => {
                        self.next_left = self.left.next();
                        self.next_right = self.right.next();
                        Some(Side::Both(left_key, left, right))
                    }
                }
            }
        }
    }
}

fn schema_annotation(key: Str<'_>) -> bool {
    matches!(
        word(key),
        "title" | "description" | "default" | "examples" | "$comment"
    )
}

fn schema_independent(key: Str<'_>) -> bool {
    matches!(
        word(key),
        "type"
            | "format"
            | "title"
            | "description"
            | "default"
            | "examples"
            | "$comment"
            | "enum"
            | "minimum"
            | "maximum"
            | "minLength"
            | "maxLength"
            | "pattern"
            | "minItems"
            | "maxItems"
            | "minProperties"
            | "maxProperties"
            | "required"
            | "properties"
            | "items"
            | "anyOf"
            | "propertyOrdering"
    )
}

/// The number's lexeme read as a `u64`, as the shared tree read it.
fn lexeme_u64(value: Raw<'_>) -> Option<u64> {
    value.num()?.lexeme().parse().ok()
}

/// An array of strings only.
fn names_only(value: Raw<'_>) -> bool {
    value.is_array() && value.elems().all(Raw::is_string)
}

/// Whether two values of one keyword have an exact conjunction in Gemini's subset.
fn schema_mergeable(key: Str<'_>, previous: Raw<'_>, value: Raw<'_>) -> bool {
    match word(key) {
        "minLength" | "minItems" | "minProperties" | "maxLength" | "maxItems" | "maxProperties" => {
            lexeme_u64(previous).is_some() && lexeme_u64(value).is_some()
        }
        "minimum" | "maximum" => numeric_schema_order(previous, value).is_some(),
        keys::REQUIRED => names_only(previous) && names_only(value),
        keys::PROPERTIES | "items" => previous.is_object() && value.is_object(),
        _ => false,
    }
}

/// Flatten conjunctions only when a keyword has an exact representation in Gemini's schema
/// subset. All other collisions retain both operands in allOf: provider refusal is preferable
/// to accepting values outside the caller's schema. In particular, closed object schemas and
/// tuple items cannot be combined by simply unioning their properties/items. Both operands and
/// the result are canonical text; the result is written onto `out`.
fn intersect(
    left: Canon<'_>,
    right: Canon<'_>,
    out: &mut Vec<u8>,
    budget: &mut GeminiInlineBudget,
) {
    if budget.failed {
        put_null(out);
        return;
    }
    let (l, r) = (left.bytes(), right.bytes());
    if l == r || r == b"{}" || r == b"true" {
        out.extend_from_slice(l);
        return;
    }
    if l == b"{}" || l == b"true" {
        out.extend_from_slice(r);
        return;
    }
    if !left.raw().is_object() || !right.raw().is_object() {
        gemini_schema_conjunction(l, r, out, budget);
        return;
    }
    if left.members().all(|(key, _)| schema_annotation(key))
        || right.members().all(|(key, _)| schema_annotation(key))
    {
        let mut obj = CanonObj::open(out);
        for side in Merge::new(left, right) {
            match side {
                Side::Left(key, value) | Side::Right(key, value) | Side::Both(key, _, value) => {
                    obj.put(key, value.bytes());
                }
            }
        }
        obj.close();
        return;
    }
    // Inspect collisions before writing. Unsupported merges retain the entire conjunction,
    // including constraints already examined.
    let supported = Merge::new(left, right).all(|side| match side {
        Side::Left(key, _) | Side::Right(key, _) => schema_independent(key),
        Side::Both(key, previous, value) => {
            schema_independent(key)
                && (previous.bytes() == value.bytes()
                    || schema_annotation(key)
                    || schema_mergeable(key, previous.raw(), value.raw()))
        }
    });
    if !supported {
        gemini_schema_conjunction(l, r, out, budget);
        return;
    }
    let mut obj = CanonObj::open(out);
    for side in Merge::new(left, right) {
        let (key, previous, value) = match side {
            Side::Left(key, value) | Side::Right(key, value) => {
                obj.put(key, value.bytes());
                continue;
            }
            Side::Both(key, previous, value) => (key, previous, value),
        };
        let slot = obj.key(key);
        if previous.bytes() == value.bytes() || schema_annotation(key) {
            slot.extend_from_slice(value.bytes());
            continue;
        }
        intersect_member(word(key), previous, value, slot, budget);
    }
    obj.close();
}

/// The conjunction of two values of keyword `word` that [`schema_mergeable`] admitted.
fn intersect_member(
    word: &str,
    previous: Canon<'_>,
    value: Canon<'_>,
    out: &mut Vec<u8>,
    budget: &mut GeminiInlineBudget,
) {
    match word {
        "minLength" | "minItems" | "minProperties" | "maxLength" | "maxItems" | "maxProperties" => {
            let a = lexeme_u64(previous.raw()).unwrap_or_default();
            let b = lexeme_u64(value.raw()).unwrap_or_default();
            let take = (word.starts_with("min") && a < b) || (word.starts_with("max") && a > b);
            out.extend_from_slice(if take {
                value.bytes()
            } else {
                previous.bytes()
            });
        }
        "minimum" | "maximum" => {
            let ordering = numeric_schema_order(previous.raw(), value.raw())
                .unwrap_or(core::cmp::Ordering::Equal);
            let take =
                (word == "minimum" && ordering.is_lt()) || (word == "maximum" && ordering.is_gt());
            out.extend_from_slice(if take {
                value.bytes()
            } else {
                previous.bytes()
            });
        }
        keys::REQUIRED => {
            // Every earlier name in order, then each new one once.
            let mut seen: foldhash::HashSet<&[u8]> = foldhash::HashSet::default();
            let mut names = Arr::open(out);
            for name in previous.raw().elems() {
                seen.insert(name.bytes());
                names.item().extend_from_slice(name.bytes());
            }
            for name in value.raw().elems() {
                if seen.insert(name.bytes()) {
                    names.item().extend_from_slice(name.bytes());
                }
            }
            names.close();
        }
        keys::PROPERTIES => {
            let mut obj = CanonObj::open(out);
            for side in Merge::new(previous, value) {
                match side {
                    Side::Left(name, schema) | Side::Right(name, schema) => {
                        obj.put(name, schema.bytes());
                    }
                    Side::Both(name, old, schema) => intersect(old, schema, obj.key(name), budget),
                }
            }
            obj.close();
        }
        "items" => intersect(previous, value, out, budget),
        _ => {
            budget.failed = true;
            put_null(out);
        }
    }
}

/// Write `{"allOf":[left,right]}`, its new key and nodes charged first. The operands were charged
/// when the walk wrote them, and the few bytes of punctuation are bounded by the nodes spent.
fn gemini_schema_conjunction(
    left: &[u8],
    right: &[u8],
    out: &mut Vec<u8>,
    budget: &mut GeminiInlineBudget,
) {
    if !budget.bytes("allOf".len()) || budget.remaining_nodes < 2 {
        budget.failed = true;
        put_null(out);
        return;
    }
    budget.remaining_nodes -= 2;
    out.extend_from_slice(br#"{"allOf":["#);
    out.extend_from_slice(left);
    out.push(b',');
    out.extend_from_slice(right);
    out.extend_from_slice(b"]}");
}

/// Whether the lexeme is a float to the shared tree (a fraction or exponent, finite).
fn lexeme_is_f64(lexeme: &str) -> bool {
    lexeme.bytes().any(|b| matches!(b, b'.' | b'e' | b'E'))
        && lexeme.parse::<f64>().is_ok_and(f64::is_finite)
}

fn lexeme_integer(lexeme: &str) -> Option<i128> {
    lexeme
        .parse::<i64>()
        .ok()
        .map(i128::from)
        .or_else(|| lexeme.parse::<u64>().ok().map(i128::from))
}

fn numeric_schema_order(left: Raw<'_>, right: Raw<'_>) -> Option<core::cmp::Ordering> {
    let (left, right) = (left.num()?.lexeme(), right.num()?.lexeme());
    match (lexeme_is_f64(left), lexeme_is_f64(right)) {
        (false, false) => Some(lexeme_integer(left)?.cmp(&lexeme_integer(right)?)),
        (true, true) => left
            .parse::<f64>()
            .ok()?
            .partial_cmp(&right.parse::<f64>().ok()?),
        _ => None,
    }
}

#[cfg(test)]
pub(super) fn resolve_gemini_schema_refs(schema: &serde_json::Value) -> serde_json::Value {
    resolve_gemini_schema_refs_with_budget(schema, &mut GeminiInlineBudget::full())
}

#[cfg(test)]
pub(super) fn resolve_gemini_schema_refs_with_budget(
    schema: &serde_json::Value,
    budget: &mut GeminiInlineBudget,
) -> serde_json::Value {
    let mut out = Vec::new();
    resolve_into(schema, 0, &mut out, &mut RefWork::default(), budget);
    legacy::tree(Raw::new(&out))
}

/// The inlining walk alone (no refusal substitution), for the budget tests.
#[cfg(test)]
pub(super) fn inline_gemini_schema_refs(
    schema: &serde_json::Value,
    budget: &mut GeminiInlineBudget,
) -> serde_json::Value {
    let mut out = Vec::new();
    let mut root = SchemaRoot::new(schema, 0);
    inline(schema, &mut root, &mut out, &mut RefWork::default(), budget);
    legacy::tree(Raw::new(&out))
}

/// [`intersect`] over two trees' canonical text; `null` when the allowance ran out.
#[cfg(test)]
pub(super) fn intersect_gemini_schemas(
    left: serde_json::Value,
    right: serde_json::Value,
    budget: &mut GeminiInlineBudget,
) -> serde_json::Value {
    let (left, right) = (canonical_text(&left), canonical_text(&right));
    let mut out = Vec::new();
    intersect(
        Canon::from_canonical(&left),
        Canon::from_canonical(&right),
        &mut out,
        budget,
    );
    if budget.failed {
        serde_json::Value::Null
    } else {
        legacy::tree(Raw::new(&out))
    }
}

#[cfg(test)]
#[path = "tests/schema_reference_tests.rs"]
mod schema_reference_tests;

#[cfg(test)]
mod inline_budget_tests {
    use super::*;
    use serde_json::json;

    /// Inline `schema` on `budget`: the text written, before any refusal replaces it.
    fn walked(schema: &serde_json::Value, budget: &mut GeminiInlineBudget) -> Vec<u8> {
        let mut out = Vec::new();
        let mut root = SchemaRoot::new(schema, 0);
        inline(schema, &mut root, &mut out, &mut RefWork::default(), budget);
        out
    }

    fn with_bytes(remaining_bytes: usize) -> GeminiInlineBudget {
        GeminiInlineBudget {
            remaining_bytes,
            ..GeminiInlineBudget::full()
        }
    }

    #[test]
    fn a_string_is_charged_what_it_writes() {
        let ascii = (0u8..=0x7f).map(char::from);
        for character in ascii.chain(['\u{e9}', '\u{1f980}']) {
            let text = String::from(character);
            let mut out = Vec::new();
            put_str(&mut out, &text);
            assert_eq!(escaped_len(&text) + QUOTES, out.len(), "{text:?}");
        }
    }

    #[test]
    fn the_walk_never_writes_more_than_it_charged() {
        for schema in [
            json!({"minimum": 12_345_678, "maximum": 1.5, "default": [null, true, false, -7]}),
            json!({"default": {"a": [[], {}, [1, 2, 3]], "b\n": "\u{1}\u{1}\u{1}"}}),
            json!({"anyOf": [{"type": "string"}, true, 7, null], "properties": {"x": {}}}),
            json!([1, [2, [3]], "x"]),
            json!({"$defs": {"N": {"enum": [1, 22, 333]}}, "properties": {
                "a": {"$ref": "#/$defs/N"}, "b": {"$ref": "#/$defs/N", "title": "t"}}}),
        ] {
            let mut budget = GeminiInlineBudget::full();
            let written = walked(&schema, &mut budget).len();
            let charged = GEMINI_SCHEMA_INLINE_MAX_BYTES - budget.remaining_bytes;
            assert!(!budget.failed);
            assert!(written <= charged, "{written} > {charged}: {schema}");
        }
    }

    #[test]
    fn numbers_literals_and_brackets_are_refused_past_the_allowance() {
        for (schema, needed) in [
            (json!(123_456_789), 9),
            (json!(true), 4),
            (json!(false), 5),
            (json!(null), 4),
            (json!({}), 2),
            (json!([[], []]), 8),
        ] {
            let mut exact = with_bytes(needed);
            walked(&schema, &mut exact);
            assert!(!exact.failed, "{schema}");
            assert_eq!(exact.remaining_bytes, 0, "{schema}");
            let mut short = with_bytes(needed - 1);
            walked(&schema, &mut short);
            assert!(short.failed, "{schema}");
        }
    }

    #[test]
    fn a_schema_starts_on_what_the_last_one_left_without_its_refusal() {
        let mut work = SchemaWork::default();
        let refused = json!({"$ref": "#/$defs/Missing"});
        project_gemini_schema(&refused, 0, "typed", "json", &mut work);
        assert_eq!(work.projected(), GEMINI_SCHEMA_UNSATISFIABLE);
        let spent = work.budget.remaining_bytes;
        assert!(spent < GEMINI_SCHEMA_INLINE_MAX_BYTES);
        let plain = json!({"type": "string"});
        project_gemini_schema(&plain, 0, "typed", "json", &mut work);
        assert_eq!(work.projected(), br#"{"type":"STRING"}"#);
        assert!(work.budget.remaining_bytes < spent);
    }
}
