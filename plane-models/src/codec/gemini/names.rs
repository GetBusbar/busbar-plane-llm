// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The two spellings of a Gemini request's member names. The API is protobuf JSON, which reads a
//! field by its JSON name (`generationConfig`) or its proto name (`generation_config`). The reader
//! and the map file know the JSON names, so a request that uses proto names is respelled once here,
//! before anything reads it.
//!
//! Only the names listed below are respelled, each at the position it belongs to. Everything the
//! caller owns (a call's `args`, a result's `response`, a schema, `labels`) is copied as it lies.

use super::{
    FIELD_ALLOWED_FUNCTION_NAMES, FIELD_CONTENTS, FIELD_FILE_DATA, FIELD_FILE_DATA_SNAKE,
    FIELD_FILE_URI, FIELD_FILE_URI_SNAKE, FIELD_FUNCTION_CALL, FIELD_FUNCTION_CALLING_CONFIG,
    FIELD_FUNCTION_DECLARATIONS, FIELD_FUNCTION_RESPONSE, FIELD_GENERATION_CONFIG,
    FIELD_INCLUDE_THOUGHTS, FIELD_INLINE_DATA, FIELD_INLINE_DATA_SNAKE, FIELD_MAX_OUTPUT_TOKENS,
    FIELD_MIME_TYPE, FIELD_MIME_TYPE_SNAKE, FIELD_PARTS, FIELD_RESPONSE_JSON_SCHEMA,
    FIELD_RESPONSE_LOGPROBS, FIELD_RESPONSE_MIME_TYPE, FIELD_RESPONSE_MODALITIES,
    FIELD_RESPONSE_SCHEMA, FIELD_SYSTEM_INSTRUCTION, FIELD_THINKING_BUDGET, FIELD_THINKING_CONFIG,
    FIELD_THOUGHT_SIGNATURE,
};
use crate::codec::keys;
use crate::codec::wire::{put_str, Json as _, Raw};

/// One member name in both spellings, and what its value holds.
struct Name {
    camel: &'static str,
    snake: &'static str,
    under: Under,
}

/// What a named member's value holds.
#[derive(Clone, Copy)]
enum Under {
    /// Nothing to respell: the value is copied as it lies.
    Opaque,
    /// An object with these names.
    Object(&'static [Name]),
    /// An array of objects with these names.
    List(&'static [Name]),
}

/// A name whose value is copied as it lies.
const fn leaf(camel: &'static str, snake: &'static str) -> Name {
    Name {
        camel,
        snake,
        under: Under::Opaque,
    }
}

/// A name whose value is an object with `names`.
const fn object(camel: &'static str, snake: &'static str, names: &'static [Name]) -> Name {
    Name {
        camel,
        snake,
        under: Under::Object(names),
    }
}

/// A name whose value is an array of objects with `names`.
const fn list(camel: &'static str, snake: &'static str, names: &'static [Name]) -> Name {
    Name {
        camel,
        snake,
        under: Under::List(names),
    }
}

const MEDIA: &[Name] = &[
    leaf(FIELD_MIME_TYPE, FIELD_MIME_TYPE_SNAKE),
    leaf(FIELD_FILE_URI, FIELD_FILE_URI_SNAKE),
    leaf("displayName", "display_name"),
];

const RESPONSE_PART: &[Name] = &[
    object(FIELD_INLINE_DATA, FIELD_INLINE_DATA_SNAKE, MEDIA),
    object(FIELD_FILE_DATA, FIELD_FILE_DATA_SNAKE, MEDIA),
];

const FUNCTION_RESPONSE: &[Name] = &[
    list(FIELD_PARTS, FIELD_PARTS, RESPONSE_PART),
    leaf("willContinue", "will_continue"),
];

const PART: &[Name] = &[
    object(FIELD_INLINE_DATA, FIELD_INLINE_DATA_SNAKE, MEDIA),
    object(FIELD_FILE_DATA, FIELD_FILE_DATA_SNAKE, MEDIA),
    leaf(FIELD_FUNCTION_CALL, "function_call"),
    object(
        FIELD_FUNCTION_RESPONSE,
        "function_response",
        FUNCTION_RESPONSE,
    ),
    leaf(FIELD_THOUGHT_SIGNATURE, "thought_signature"),
    leaf("executableCode", "executable_code"),
    leaf("codeExecutionResult", "code_execution_result"),
    leaf("videoMetadata", "video_metadata"),
];

const CONTENT: &[Name] = &[list(FIELD_PARTS, FIELD_PARTS, PART)];

const DECLARATION: &[Name] = &[
    leaf("parametersJsonSchema", "parameters_json_schema"),
    leaf(FIELD_RESPONSE_JSON_SCHEMA, "response_json_schema"),
];

const TOOL: &[Name] = &[
    list(
        FIELD_FUNCTION_DECLARATIONS,
        "function_declarations",
        DECLARATION,
    ),
    leaf("googleSearch", "google_search"),
    leaf("googleSearchRetrieval", "google_search_retrieval"),
    leaf("codeExecution", "code_execution"),
    leaf("urlContext", "url_context"),
    leaf("fileSearch", "file_search"),
    leaf("googleMaps", "google_maps"),
    leaf("computerUse", "computer_use"),
];

const FUNCTION_CALLING: &[Name] = &[leaf(FIELD_ALLOWED_FUNCTION_NAMES, "allowed_function_names")];

const TOOL_CONFIG: &[Name] = &[
    object(
        FIELD_FUNCTION_CALLING_CONFIG,
        "function_calling_config",
        FUNCTION_CALLING,
    ),
    leaf("retrievalConfig", "retrieval_config"),
];

const THINKING: &[Name] = &[
    leaf(FIELD_THINKING_BUDGET, "thinking_budget"),
    leaf("thinkingLevel", "thinking_level"),
    leaf(FIELD_INCLUDE_THOUGHTS, "include_thoughts"),
];

const GENERATION: &[Name] = &[
    leaf(FIELD_MAX_OUTPUT_TOKENS, "max_output_tokens"),
    leaf("stopSequences", "stop_sequences"),
    leaf("topP", "top_p"),
    leaf("topK", "top_k"),
    leaf("candidateCount", "candidate_count"),
    leaf("frequencyPenalty", "frequency_penalty"),
    leaf("presencePenalty", "presence_penalty"),
    leaf(FIELD_RESPONSE_MIME_TYPE, "response_mime_type"),
    leaf(FIELD_RESPONSE_SCHEMA, "response_schema"),
    leaf(FIELD_RESPONSE_JSON_SCHEMA, "response_json_schema"),
    leaf(FIELD_RESPONSE_LOGPROBS, "response_logprobs"),
    leaf(FIELD_RESPONSE_MODALITIES, "response_modalities"),
    object(FIELD_THINKING_CONFIG, "thinking_config", THINKING),
    leaf("speechConfig", "speech_config"),
    leaf("imageConfig", "image_config"),
    leaf("mediaResolution", "media_resolution"),
];

const REQUEST: &[Name] = &[
    object(FIELD_SYSTEM_INSTRUCTION, "system_instruction", CONTENT),
    list(FIELD_CONTENTS, FIELD_CONTENTS, CONTENT),
    list(keys::TOOLS, keys::TOOLS, TOOL),
    object(keys::TOOL_CONFIG, "tool_config", TOOL_CONFIG),
    object(FIELD_GENERATION_CONFIG, "generation_config", GENERATION),
    leaf("safetySettings", "safety_settings"),
    leaf("cachedContent", "cached_content"),
    leaf("serviceTier", "service_tier"),
];

/// Write `request` onto `out` with its proto names in their JSON spelling. `false`, and nothing
/// written, when it uses none, which is every request in the documented spelling.
pub(super) fn respell_request(request: Raw<'_>, out: &mut Vec<u8>) -> bool {
    let respells = request.bytes().contains(&b'_') && uses_proto_names(request, REQUEST);
    if respells {
        out.reserve(request.bytes().len());
        respell(request, REQUEST, out);
    }
    respells
}

/// The row of `names` that `key` spells, either way.
fn row_of(names: &[Name], key: &str) -> Option<usize> {
    names
        .iter()
        .position(|name| name.camel == key || name.snake == key)
}

/// Whether `value`, an object with `names`, spells any of them, or any name below them, as a proto
/// name.
fn uses_proto_names(value: Raw<'_>, names: &[Name]) -> bool {
    let mut found = false;
    value.members(|key, child| {
        let row = row_of(names, &key).and_then(|row| names.get(row));
        let Some(name) = row.filter(|_| !found) else {
            return;
        };
        found = name.camel != key
            || match name.under {
                Under::Opaque => false,
                Under::Object(names) => uses_proto_names(child, names),
                Under::List(names) => child.elems().any(|item| uses_proto_names(item, names)),
            };
    });
    found
}

/// Write `value`, an object with `names`, onto `out` in the JSON spelling. Where an object spells
/// one name both ways the JSON spelling stands, as everywhere this dialect reads both.
fn respell(value: Raw<'_>, names: &[Name], out: &mut Vec<u8>) {
    if !value.is_object() {
        out.extend_from_slice(value.bytes());
        return;
    }
    // One bit per row of `names` (each table is far under 64) the object spells the JSON way.
    let mut stated = 0u64;
    value.members(|key, _| {
        if let Some(row) = names.iter().position(|name| name.camel == key) {
            stated |= 1 << row;
        }
    });
    out.push(b'{');
    let mut first = true;
    value.members(|key, child| {
        let row = row_of(names, &key);
        let name = row.and_then(|row| names.get(row));
        let shadowed = row.is_some_and(|row| stated & (1 << row) != 0)
            && name.is_some_and(|name| name.camel != key);
        if shadowed {
            return;
        }
        if !first {
            out.push(b',');
        }
        first = false;
        put_str(out, name.map_or(&*key, |name| name.camel));
        out.push(b':');
        match name.map_or(Under::Opaque, |name| name.under) {
            Under::Object(names) => respell(child, names, out),
            Under::List(names) if child.is_array() => {
                out.push(b'[');
                for (at, item) in child.elems().enumerate() {
                    if at > 0 {
                        out.push(b',');
                    }
                    respell(item, names, out);
                }
                out.push(b']');
            }
            Under::List(_) | Under::Opaque => out.extend_from_slice(child.bytes()),
        }
    });
    out.push(b'}');
}
