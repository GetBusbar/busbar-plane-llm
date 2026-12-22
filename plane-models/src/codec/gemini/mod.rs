// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Gemini protocol reader/writer implementation.

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use crate::codec::framework::ERR_TYPE_OVERLOADED;
use crate::codec::ir::IrStreamEvent;
use crate::codec::keys;
use crate::codec::protocol::*;
use crate::codec::protocol::{
    ERR_TYPE_AUTHENTICATION, ERR_TYPE_INVALID_REQUEST, ERR_TYPE_NOT_FOUND, ERR_TYPE_PERMISSION,
    ERR_TYPE_RATE_LIMIT,
};
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::upstream::StatusClass;
use http::StatusCode;

use super::proto_codec::*;

mod arrival;
pub(super) use arrival::model_source;
#[cfg(not(test))]
mod citations;
#[cfg(test)]
pub(crate) mod citations;
mod framer;
pub mod handler;
pub(crate) mod native;
mod provider;
pub(super) mod routes;
#[rustfmt::skip]
#[path = "map.gen.rs"]
mod map;
mod names;
mod reader;
mod schema;
mod slots;
mod usage;
mod writer;

use citations::*;
pub use framer::GeminiJsonArrayFramer;
pub(crate) use reader::observe_native_stream_usage;
pub(super) use reader::response_usage_only;
use schema::*;
pub(crate) use slots::prepare_validated_tool_choice;
use slots::*;
use usage::*;
pub(crate) use usage::{stream_field, StreamFailure, StreamField, StreamUsage};

/// The query pair a Gemini request carries to ask for event-framed chunks, written on the far-end
/// stream path and read at arrival.
pub const STREAM_QUERY: (&str, &str) = ("alt", "sse");

/// Build this dialect's wire codec. A fresh instance per resolution.
pub fn protocol() -> Protocol {
    Protocol::new(COUNT_LABEL, GeminiReader, GeminiWriter::new())
}

/// The [`ProtocolDecl::models_list_envelope`] builder: Gemini's `GET /v1(beta)/models` shape. Each
/// name becomes a `Model` resource (`models/{id}`, with the two generation methods busbar serves),
/// wrapped in the `{ "models": [...] }` envelope the SDK expects.
fn models_list_envelope(names: &[&str], out: &mut Vec<u8>) {
    use crate::codec::wire::{put_str_parts, Obj};
    let mut envelope = Obj::open(out);
    if let Some(mut models) = envelope.arr("models") {
        for id in names {
            let mut model = models.obj();
            model.str("displayName", id);
            if let Some(slot) = model.key(keys::NAME) {
                put_str_parts(slot, &["models/", id]);
            }
            if let Some(mut methods) = model.arr("supportedGenerationMethods") {
                methods.str(FIELD_GENERATE_CONTENT);
                methods.str(FIELD_STREAM_GENERATE_CONTENT);
                methods.close();
            }
            model.close();
        }
        models.close();
    }
    envelope.close();
}

/// Router detection, stated here so core folds it without naming Gemini: the unique `x-goog-api-key`
fn claims(
    h: crate::codec::protocol::HeadFields<'_>,
    path: &str,
) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::framework::head_field;
    use crate::codec::protocol::ClaimStrength;
    if head_field(h, FIELD_X_GOOG_API_KEY).is_some() {
        return Some(ClaimStrength(3));
    }
    if path.contains(":generateContent")
        || path.contains(":streamGenerateContent")
        || path.contains(":embedContent")
        || path.contains(":batchEmbedContents")
        || path.contains(":predict")
    {
        return Some(ClaimStrength(5));
    }
    if path.starts_with("/v1/models/") || path.starts_with("/v1beta/models/") {
        return Some(ClaimStrength(6));
    }
    None
}

/// Gemini action suffixes the residual classifier recognises on the shared `/v1/models/{id}`
const GEMINI_RESIDUAL_ACTIONS: [&str; 7] = [
    ":generateContent",
    ":streamGenerateContent",
    ":countTokens",
    ":embedContent",
    ":batchGenerateContent",
    ":generateAnswer",
    ":batchEmbedContents",
];

/// Headerless residual detection: the whole `/v1beta/models…` surface and native Interactions
/// (`/v1beta/interactions…`) are Gemini-only (rung 10), and
/// a `/v1/models/{id}` whose last segment carries a Gemini action suffix is Gemini (rung 20,
/// tighter than the OpenAI `/v1/models/` catch at rung 25).
fn residual_claims(path: &str) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::protocol::ClaimStrength;
    if path.starts_with("/v1beta/models") || path.starts_with("/v1beta/interactions") {
        return Some(ClaimStrength(10));
    }
    if path.starts_with("/v1/models/") {
        let last_segment = path.rsplit('/').next().unwrap_or("");
        if GEMINI_RESIDUAL_ACTIONS
            .iter()
            .any(|a| last_segment.ends_with(a))
        {
            return Some(ClaimStrength(20));
        }
    }
    None
}

/// Gemini's declaration. The only protocol declaring an array-stream shim key, a declaration rather
/// than a literal so `proxy` removes every declared shim key without naming one.
pub const DECL: ProtocolDecl = ProtocolDecl {
    provider: &provider::PROVIDER,
    projection: crate::codec::ir::projection::Projection {
        turns: crate::codec::ir::projection::Turns::Contents,
        nested_cap: Some("/generationConfig/maxOutputTokens"),
        ..crate::codec::ir::projection::MESSAGES
    },
    name: COUNT_LABEL,
    codec: dialect_codec!(COUNT_LABEL),
    handler: Some(&handler::GeminiRequestHandler),
    verbs: &[
        crate::sdk::operation::OpVerb::CHAT,
        crate::sdk::operation::OpVerb::EMBEDDINGS,
        crate::sdk::operation::OpVerb::IMAGE,
        crate::sdk::operation::OpVerb::TRANSCRIPTION,
        crate::sdk::operation::OpVerb::SPEECH,
    ],
    #[cfg(test)]
    head_keys: super::proto_codec::LLM_CHAT_HEAD_KEYS,
    streaming_content_type: Some(crate::codec::protocol::TEXT_EVENT_STREAM),
    array_stream_shim_key: Some(GEMINI_JSON_ARRAY_SHIM_KEY),

    native_tool_id_prefix: None,

    stream_usage_requires_opt_in: false,
    requires_max_tokens: false,
    #[cfg(test)]
    stop_sequence_cap: Some((5, "Gemini")),
    cache_markers_model_gated: false,
    fills_thought_signature: true,
    frame_after_message_start: None,
    max_cache_control_breakpoints: None,
    #[cfg(test)]
    quota_exceeded_status: http::StatusCode::TOO_MANY_REQUESTS.as_u16(),
    ingress_is_eventstream: false,
    emits_sse_done_terminator: false,
    max_citations_per_delta: None,

    egress_user_agent: "google-genai-sdk/0.8.0 gl-python/3.11",
    has_model_in_url: true,
    auth_failure_status_and_kind: (
        http::StatusCode::BAD_REQUEST.as_u16(),
        ERR_TYPE_INVALID_REQUEST,
    ),
    ingress_relayed_response_header_names: &[],
    auth_failure_message: GEMINI_BAD_KEY_MESSAGE,
    has_native_path_not_found: true,
    egress_stream_accept: crate::codec::protocol::TEXT_EVENT_STREAM,
    models_list_envelope: Some(models_list_envelope),
    model_object: None,
    claims: Some(claims),
    residual_claims: Some(residual_claims),
    residual_default: false,
    vendor_response_metadata: Some(vendor_response_metadata),

    list_models_fingerprint_headers: &[FIELD_X_GOOG_API_KEY],
    static_headers: &[],
};

/// This dialect's registration (its one line is in `crate::codec::DIALECTS`).
pub(crate) const ENTRY: super::proto_codec::DialectEntry = super::proto_codec::DialectEntry {
    decl: &DECL,
    protocol,
    with_writer: |f| {
        let w = GeminiWriter::new();
        f(&w)
    },
    with_reader: |f| f(&GeminiReader),
    leaf: &handler::LEAF,
};

/// Response-side untranslatable metadata: `safetyRatings` under `candidates[].safetyRatings`, present
/// only when requested.
fn vendor_response_metadata(body: crate::codec::wire::Raw<'_>, found: &mut Vec<&'static str>) {
    use crate::codec::wire::Kind;
    let rated = body
        .member(FIELD_CANDIDATES)
        .filter(|c| c.kind() == Kind::Array)
        .is_some_and(|cands| {
            cands
                .elems()
                .any(|c| c.member(FIELD_SAFETY_RATINGS).is_some())
        });
    if rated {
        found.push("candidates[].safetyRatings");
    }
}

const FIELD_RESPONSE_JSON_SCHEMA: &str = "responseJsonSchema";

/// The part kinds the request reader models, in both spellings (the drop walk reads the caller's
/// own bytes, see [`names`]); a `thought` part is a text part.
const REQUEST_PART_KINDS: &[&str] = &[
    keys::TEXT,
    FIELD_FUNCTION_CALL,
    "function_call",
    FIELD_FUNCTION_RESPONSE,
    "function_response",
    FIELD_INLINE_DATA,
    FIELD_INLINE_DATA_SNAKE,
    FIELD_FILE_DATA,
    FIELD_FILE_DATA_SNAKE,
];

/// The members a request part carries beside its kind, in both spellings.
const REQUEST_PART_COMPANIONS: &[&str] =
    &[FIELD_THOUGHT, FIELD_THOUGHT_SIGNATURE, "thought_signature"];

/// The members an answer part carries beside its kind.
const PART_COMPANIONS: &[&str] = &[FIELD_THOUGHT, FIELD_THOUGHT_SIGNATURE];

/// The Gemini request content grammar (`codec::drops`): a union keyed by its kind member. A part of
/// any other kind (`executableCode` / `codeExecutionResult`) is named as dropped on a translate attempt.
const REQUEST_BLOCKS: &[crate::codec::drops::Blocks] = &[
    crate::codec::drops::Blocks {
        at: &["contents[]", "parts[]"],
        tag: None,
        modelled: REQUEST_PART_KINDS,
        companions: REQUEST_PART_COMPANIONS,
    },
    crate::codec::drops::Blocks {
        at: &[FIELD_SYSTEM_INSTRUCTION, "parts[]"],
        tag: None,
        modelled: &[keys::TEXT],
        companions: REQUEST_PART_COMPANIONS,
    },
    crate::codec::drops::Blocks {
        at: &["system_instruction", "parts[]"],
        tag: None,
        modelled: &[keys::TEXT],
        companions: REQUEST_PART_COMPANIONS,
    },
];

/// IR request members the reader carries by code from a path no map-file row names.
const REQUEST_CODE_NAMES: &[(&str, &str)] = &[
    (
        crate::codec::drops::name::TOOL_CHOICE,
        "toolConfig.functionCallingConfig",
    ),
    (
        crate::codec::drops::name::RESPONSE_FORMAT,
        "generationConfig.responseSchema",
    ),
    (crate::codec::drops::name::METADATA, FIELD_LABELS),
    (
        crate::codec::drops::name::TOP_LOGPROBS,
        "generationConfig.logprobs",
    ),
    (
        crate::codec::drops::name::OUTPUT_MODALITIES,
        "generationConfig.responseModalities",
    ),
];

const RESPONSE_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["candidates[]", "content", "parts[]"],
    tag: None,
    modelled: &[
        keys::TEXT,
        FIELD_FUNCTION_CALL,
        FIELD_INLINE_DATA,
        FIELD_FILE_DATA,
    ],
    companions: PART_COMPANIONS,
}];

/// What the Gemini reader parks in `extra` beside the members its map file does not model.
const PARKED: &[crate::codec::drops::Parked] = &[
    crate::codec::drops::Parked {
        key: keys::MODEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::STREAM,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: FIELD_LABELS,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: FIELD_GENERATION_CONFIG,
        holds: crate::codec::drops::Holds::Members(&[
            FIELD_MAX_OUTPUT_TOKENS,
            FIELD_RESPONSE_MIME_TYPE,
            FIELD_RESPONSE_SCHEMA,
            FIELD_RESPONSE_JSON_SCHEMA,
            FIELD_RESPONSE_LOGPROBS,
            keys::LOGPROBS,
            FIELD_THINKING_CONFIG,
            FIELD_RESPONSE_MODALITIES,
        ]),
    },
    crate::codec::drops::Parked {
        key: keys::TOOL_CONFIG,
        holds: crate::codec::drops::Holds::Members(&[FIELD_FUNCTION_CALLING_CONFIG]),
    },
];

/// What this dialect's answers carry beyond its map file's rows (drop walk, design F3 "Drops").
const RESPONSE_CODE: &[&str] = &["usageMetadata.candidatesTokensDetails"];

/// Answer paths inside a carried subtree that its code does not carry (where a coarse map row covers them).
const RESPONSE_DROPS: &[&str] = &[
    "candidates[].citationMetadata.citationSources[].license",
    "candidates[].content.parts[].audioTranscription",
    "candidates[].content.parts[].codeExecutionResult",
    "candidates[].content.parts[].executableCode",
    "candidates[].content.parts[].functionResponse.scheduling",
    "candidates[].content.parts[].functionResponse.willContinue",
    "candidates[].content.parts[].mediaProcessing",
    "candidates[].content.parts[].mediaResolution",
    "candidates[].content.parts[].partMetadata",
    "candidates[].content.parts[].speechMetadata",
    "candidates[].content.parts[].toolCall",
    "candidates[].content.parts[].toolResponse",
    "candidates[].content.parts[].videoMetadata",
    "candidates[].groundingMetadata.googleMapsWidgetContextToken",
    "candidates[].groundingMetadata.groundingChunks[].image.imageUri",
    "candidates[].groundingMetadata.groundingChunks[].image.sourceUri",
    "candidates[].groundingMetadata.groundingChunks[].maps",
    "candidates[].groundingMetadata.groundingChunks[].retrievedContext.customMetadata",
    "candidates[].groundingMetadata.groundingChunks[].retrievedContext.fileSearchStore",
    "candidates[].groundingMetadata.groundingChunks[].retrievedContext.mediaId",
    "candidates[].groundingMetadata.groundingChunks[].retrievedContext.pageNumber",
    "candidates[].groundingMetadata.groundingSupports[].confidenceScores",
    "candidates[].groundingMetadata.groundingSupports[].renderedParts",
    "candidates[].groundingMetadata.imageSearchQueries",
    "candidates[].groundingMetadata.retrievalMetadata",
    "candidates[].groundingMetadata.searchEntryPoint",
    "candidates[].groundingMetadata.webSearchQueries",
    "candidates[].logprobsResult.chosenCandidates[].tokenId",
    "candidates[].logprobsResult.logProbabilitySum",
    "candidates[].logprobsResult.topCandidates[].candidates[].tokenId",
];

/// Router-internal shim key the ingress route injects when the client sent a streaming
/// `:streamGenerateContent` request without `?alt=sse` (so the response must be JSON-array, not
/// SSE).
pub const GEMINI_JSON_ARRAY_SHIM_KEY: &str = "__busbar_gemini_json_array";

/// The canonical Gemini bad-API-key message (`google.rpc.Status.message` of a real 400/INVALID_ARGUMENT).
pub const GEMINI_BAD_KEY_MESSAGE: &str = "API key not valid. Please pass a valid API key.";

/// Cap on distinct tool-call block indices in `state.open_tools` for one SSE stream. The set drains
/// on either terminal path (a `finishReason` chunk, or a prompt-block envelope
/// `candidates_absent` + `promptFeedback.blockReason`), so an upstream streaming unbounded
/// `functionCall` parts without reaching one would grow it until OOM.
const MAX_GEMINI_TOOL_FRAMES: usize = 4096;

/// Gemini `FinishReason.STOP` — normal/tool-call end.
const GEMINI_FINISH_STOP: &str = "STOP";
/// Gemini `FinishReason.MAX_TOKENS` — output truncated by token cap.
const GEMINI_FINISH_MAX_TOKENS: &str = "MAX_TOKENS";
/// Gemini `FinishReason.SAFETY` — content-safety stop.
const GEMINI_FINISH_SAFETY: &str = "SAFETY";
/// Gemini `FinishReason.OTHER` — unenumerated stop reason.
const GEMINI_FINISH_OTHER: &str = "OTHER";
/// Gemini `FinishReason.MALFORMED_FUNCTION_CALL` — model produced an unparseable tool call.
const GEMINI_FINISH_MALFORMED_FUNCTION_CALL: &str = "MALFORMED_FUNCTION_CALL";
/// Gemini `FinishReason.RECITATION` — verbatim recitation stop (maps to `safety` in the IR).
const GEMINI_FINISH_RECITATION: &str = "RECITATION";
/// Gemini `FinishReason.PROHIBITED_CONTENT` — content-policy block (maps to `safety`).
const GEMINI_FINISH_PROHIBITED_CONTENT: &str = "PROHIBITED_CONTENT";

/// Upstream URL path prefix shared by all Gemini Generative Language API endpoints; the per-request
/// path appends `/{model}:{method}` (and optionally `?alt=sse`) via `upstream_path_for` /
/// `upstream_path_for_stream`.
const GEMINI_PATH_BASE: &str = "/v1beta/models";

/// JSON key for Gemini's top-level usage wrapper (`usageMetadata`).
const FIELD_USAGE_METADATA: &str = "usageMetadata";
/// JSON key for the prompt (input) token count inside `usageMetadata`.
const FIELD_PROMPT_TOKEN_COUNT: &str = "promptTokenCount";
/// JSON key for the candidates (output) token count inside `usageMetadata`.
const FIELD_CANDIDATES_TOKEN_COUNT: &str = "candidatesTokenCount";
/// JSON key for the total token count inside `usageMetadata`.
const FIELD_TOTAL_TOKEN_COUNT: &str = "totalTokenCount";
/// Key for the thinking token count in `usageMetadata` (2.5-series models). Unlike OpenAI's
/// `reasoning_tokens` it is not a subset of the visible output count but a separate additive term;
/// see `GEMINI_USAGE_ADDITIVE_TERMS`.
const FIELD_THOUGHTS_TOKEN_COUNT: &str = "thoughtsTokenCount";
/// JSON key for the context-cache token count inside `usageMetadata`.
const FIELD_CACHED_CONTENT_TOKEN_COUNT: &str = "cachedContentTokenCount";
/// Key for the server-side tool-use prompt tokens in `usageMetadata`. Despite the name it is not a
/// slice of `promptTokenCount` but a fourth additive term beside it, ledgered as its own price-optional
/// class `tool_use_prompt_tokens`, never inside input (see `GEMINI_USAGE_ADDITIVE_TERMS`).
const FIELD_TOOL_USE_PROMPT_TOKEN_COUNT: &str = "toolUsePromptTokenCount";
/// Key for the billing-lane marker in `usageMetadata` (`ON_DEMAND` / `PROVISIONED`). Informational,
/// not billed (see [`crate::codec::ir::types::IrUsageDetail::traffic_type`]).
const FIELD_TRAFFIC_TYPE: &str = "trafficType";

/// The measured Gemini usage identity: the four `usageMetadata` counters that are additive terms of
/// `totalTokenCount`:
///
/// ```text
/// totalTokenCount == promptTokenCount
///                  + candidatesTokenCount
///                  + thoughtsTokenCount
///                  + toolUsePromptTokenCount
/// ```
///
/// Derived from seven real Vertex AI `gemini-2.5-flash` turns under `src/tests/proto/golden/vendor/`
/// (see that directory's README). `gemini_usage_identity_tests.rs` replays every one through the
/// real decoder, so changing this list without a supporting recording turns the corpus red.
///
/// It had to be measured, since the spec left two terms ambiguous:
///
/// * `thoughtsTokenCount` — additive. Not a slice of `candidatesTokenCount`.
/// * `toolUsePromptTokenCount` — additive. The grounding recording settles it with no
///   interpretation required: `toolUsePromptTokenCount` is **32** while the whole
///   `promptTokenCount` is **18**. A sub-bucket cannot exceed its bucket.
///
/// All four terms are ledgered, each in its own class: the tool-use term is NOT input (1.5.5 never
/// counted it there, and Google does not document billing it as input: UNITS-COUNT-DRIFT C1) but the
/// price-optional class `tool_use_prompt_tokens`, unpriced until an operator prices it, on the buffered
/// path and `GeminiReader::recover_truncated_usage` alike (32 of 222 tokens on the recording above).
///
/// The table is also the guard: [`crate::codec::usage_count::stated_total_note`] fires when Google's stated total
/// cannot be reached from it, i.e. when Google reports a counter this dialect does not model. The
/// gap is ledgered as the open class `unitemized_tokens` and the WARN names it; a recurring gap is
/// fixed by a new itemized term backed by the wire lock.
#[cfg(test)]
const GEMINI_USAGE_ADDITIVE_TERMS: &[&str] = &[
    FIELD_PROMPT_TOKEN_COUNT,
    FIELD_CANDIDATES_TOKEN_COUNT,
    FIELD_THOUGHTS_TOKEN_COUNT,
    FIELD_TOOL_USE_PROMPT_TOKEN_COUNT,
];

/// Stable identifier for the identity [`crate::codec::usage_count::stated_total_note`] checks, carried on
/// [`crate::codec::ir::UsageIdentityNote::identity`] so callers branch on a constant.
const GEMINI_USAGE_IDENTITY: &str = "gemini.usageMetadata";

/// JSON key for the opaque response identifier emitted at the top level.
const FIELD_RESPONSE_ID: &str = "responseId";
/// JSON key for the serving model name emitted at the top level.
const FIELD_MODEL_VERSION: &str = "modelVersion";
/// Key for the RFC3339 response-creation timestamp Vertex stamps on every `GenerateContentResponse`.
const FIELD_CREATE_TIME: &str = "createTime";

/// Read Gemini/Vertex's top-level `createTime` verbatim (a foreign timestamp parser could reject a
/// Vertex precision/zone quirk).
fn read_gemini_create_time<'a, J: crate::codec::wire::Json<'a>>(body: J) -> Option<String> {
    body.member(FIELD_CREATE_TIME).and_then(J::string)
}

const GRPC_INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
const GRPC_RESOURCE_EXHAUSTED: &str = "RESOURCE_EXHAUSTED";
const GRPC_UNAVAILABLE: &str = "UNAVAILABLE";
const GRPC_UNAUTHENTICATED: &str = "UNAUTHENTICATED";
const GRPC_PERMISSION_DENIED: &str = "PERMISSION_DENIED";

const FIELD_ALLOWED_FUNCTION_NAMES: &str = "allowedFunctionNames";
const FIELD_ARGS: &str = "args";
const FIELD_ASPECT_RATIO: &str = "aspectRatio";
const FIELD_BYTES_BASE64_ENCODED: &str = "bytesBase64Encoded";
const FIELD_CANDIDATES: &str = "candidates";
const FIELD_CHOSEN_CANDIDATES: &str = "chosenCandidates";
const FIELD_CITATION_METADATA: &str = "citationMetadata";
const FIELD_CITATION_SOURCES: &str = "citationSources";
const FIELD_CONTENTS: &str = "contents";
const FIELD_DETAILS: &str = "details";
const FIELD_END_INDEX: &str = "endIndex";
const FIELD_FILE_DATA_SNAKE: &str = "file_data";
const FIELD_FILE_DATA: &str = "fileData";
const FIELD_FILE_URI_SNAKE: &str = "file_uri";
const FIELD_FILE_URI: &str = "fileUri";
const FIELD_FUNCTION_CALLING_CONFIG: &str = "functionCallingConfig";
const FIELD_FUNCTION_DECLARATIONS: &str = "functionDeclarations";
const FIELD_FUNCTION_RESPONSE: &str = "functionResponse";
const FIELD_GENERATE_CONTENT: &str = "generateContent";
const FIELD_GENERATION_CONFIG: &str = "generationConfig";
const FIELD_GUIDANCE_SCALE: &str = "guidanceScale";
const FIELD_INLINE_DATA_SNAKE: &str = "inline_data";
const FIELD_INLINE_DATA: &str = "inlineData";
const FIELD_LABELS: &str = "labels";
const FIELD_LOGPROBS_RESULT: &str = "logprobsResult";
const FIELD_LOG_PROBABILITY: &str = "logProbability";
const FIELD_MAX_OUTPUT_TOKENS: &str = "maxOutputTokens";
const FIELD_MIME_TYPE_SNAKE: &str = "mime_type";
const FIELD_MIME_TYPE: &str = "mimeType";
const FIELD_MODALITY: &str = "modality";
const FIELD_NEGATIVE_PROMPT: &str = "negativePrompt";
const FIELD_NULL: &str = "null";
const FIELD_NULLABLE: &str = "nullable";
const FIELD_OUTPUT_DIMENSIONALITY: &str = "outputDimensionality";
const FIELD_PARTS: &str = "parts";
const FIELD_PERSON_GENERATION: &str = "personGeneration";
const FIELD_PREDICTIONS: &str = "predictions";
const FIELD_RESPONSE_LOGPROBS: &str = "responseLogprobs";
const FIELD_RESPONSE_MODALITIES: &str = "responseModalities";
const FIELD_RESPONSE_SCHEMA: &str = "responseSchema";
const FIELD_RETRIEVED_CONTEXT: &str = "retrievedContext";
const FIELD_SAMPLE_COUNT: &str = "sampleCount";
const FIELD_SAMPLE_IMAGE_SIZE: &str = "sampleImageSize";
const FIELD_START_INDEX: &str = "startIndex";
const FIELD_STREAM_GENERATE_CONTENT: &str = "streamGenerateContent";
const FIELD_SYSTEM_INSTRUCTION: &str = "systemInstruction";
const FIELD_THINKING_BUDGET: &str = "thinkingBudget";
const FIELD_THINKING_CONFIG: &str = "thinkingConfig";
const FIELD_INCLUDE_THOUGHTS: &str = "includeThoughts";
const FIELD_THOUGHT: &str = "thought";
const FIELD_THOUGHT_SIGNATURE: &str = "thoughtSignature";
const FIELD_TOKEN_COUNT: &str = "tokenCount";
const FIELD_TOP_CANDIDATES: &str = "topCandidates";
const FIELD_URI: &str = "uri";
const FIELD_VALUES: &str = "values";
/// `BatchEmbedContentsRequest.requests` and `BatchEmbedContentsResponse.embeddings` (discovery v1beta).
pub(crate) use crate::codec::keys::REQUESTS as FIELD_REQUESTS;
const FIELD_EMBEDDINGS: &str = "embeddings";
const FIELD_X_GOOG_API_KEY: &str = "x-goog-api-key";
const GEMINI_ABORTED: &str = "ABORTED";
const GEMINI_ANY: &str = "ANY";
const GEMINI_AUDIO: &str = "AUDIO";
const GEMINI_AUTO: &str = "AUTO";
const GEMINI_VALIDATED: &str = "VALIDATED";
const GEMINI_BLOCKLIST: &str = "BLOCKLIST";
const GEMINI_CANCELLED: &str = "CANCELLED";
const GEMINI_IMAGE_SAFETY: &str = "IMAGE_SAFETY";
const GEMINI_UNKNOWN: &str = "UNKNOWN";
const GRPC_INTERNAL: &str = "INTERNAL";
const GRPC_DEADLINE_EXCEEDED: &str = "DEADLINE_EXCEEDED";
const GRPC_NOT_FOUND: &str = "NOT_FOUND";
const GRPC_UNIMPLEMENTED: &str = "UNIMPLEMENTED";
/// The google.rpc.Code names and the HTTP status each pairs with on the Generative Language API:
const STATUS_HTTP: &[(&str, u16)] = &[
    (GRPC_INVALID_ARGUMENT, 400),
    (GRPC_UNAUTHENTICATED, 401),
    (GRPC_PERMISSION_DENIED, 403),
    (GRPC_NOT_FOUND, 404),
    (GRPC_RESOURCE_EXHAUSTED, 429),
    (GRPC_INTERNAL, 500),
    (GRPC_UNIMPLEMENTED, 501),
    (GRPC_UNAVAILABLE, 503),
    (GRPC_DEADLINE_EXCEEDED, 504),
];

/// The machine-readable `reason` value carried in `google.rpc.ErrorInfo` for an invalid API key.
const GEMINI_ERROR_REASON_API_KEY_INVALID: &str = "API_KEY_INVALID";
/// The protobuf type URL for `google.rpc.ErrorInfo` (carried in `details[].@type`).
const GEMINI_ERROR_INFO_TYPE_URL: &str = "type.googleapis.com/google.rpc.ErrorInfo";

/// JSON key for the MIME type of the response format inside `generationConfig`.
const FIELD_RESPONSE_MIME_TYPE: &str = "responseMimeType";
/// MIME type value for JSON structured output.
const MIME_APPLICATION_JSON: &str = "application/json";
/// JSON key for a `functionCall` content part.
const FIELD_FUNCTION_CALL: &str = "functionCall";
/// JSON key for the finish reason on a candidate.
const FIELD_FINISH_REASON: &str = "finishReason";

#[derive(Clone)]
pub struct GeminiReader;

/// Base62 alphabet for the synthesized `responseId` (shared atom `crate::codec::dialect::BASE62_ALPHABET`).
const RESPONSE_ID_ALPHABET: &[u8; 62] = crate::codec::dialect::BASE62_ALPHABET;

/// Width of a synthesized `responseId`. Native ids are short opaque tokens (~11-16 chars) with no
/// structure; 16 base62 chars stays in that profile so a length- or regex-checking client cannot
/// fingerprint it as non-native.
const RESPONSE_ID_TOKEN_LEN: usize = 16;

/// Rejection threshold for the base62 reduction in `synth_response_id`: the largest multiple of 62
/// in a `u8` is 248, so a byte `>= 248` is rejected and resampled to avoid a biased `byte % 62`.
const RESPONSE_ID_REJECT_THRESHOLD: u8 = crate::codec::dialect::BASE62_REJECT_THRESHOLD;

/// Mint a Gemini-shaped `responseId` where the backend supplied none (cross-protocol). A native id
/// is an opaque mixed-case alphanumeric token with no hyphen, hex-only class or embedded timestamp;
/// a `{:x}-{:x}` timestamp-and-counter form was distinguishable and leaked the host clock.
fn synth_response_id(host: &dyn crate::codec::cells::CodecHost) -> Option<ResponseIdToken> {
    let mut token = [b'0'; RESPONSE_ID_TOKEN_LEN];
    let mut filled = 0usize;

    let mut rounds = 0u32;
    const MAX_ROUNDS: u32 = 8;
    while filled < RESPONSE_ID_TOKEN_LEN && rounds < MAX_ROUNDS {
        rounds += 1;

        let mut batch = [0u8; RESPONSE_ID_TOKEN_LEN * 2];
        if !host.fill_entropy(&mut batch) {
            return None;
        }
        for &byte in batch.iter() {
            if filled >= RESPONSE_ID_TOKEN_LEN {
                break;
            }
            if byte >= RESPONSE_ID_REJECT_THRESHOLD {
                continue;
            }
            token[filled] = RESPONSE_ID_ALPHABET[(byte % 62) as usize];
            filled += 1;
        }
    }

    if filled != RESPONSE_ID_TOKEN_LEN {
        return None;
    }

    std::str::from_utf8(&token)
        .is_ok()
        .then_some(ResponseIdToken(token))
}

/// A minted `responseId`: its base62 characters, held where it was minted (a writer writes it from
/// here; no `String` is made for it).
#[derive(Clone, PartialEq, Eq, Hash)]
struct ResponseIdToken([u8; RESPONSE_ID_TOKEN_LEN]);

impl std::ops::Deref for ResponseIdToken {
    type Target = str;

    fn deref(&self) -> &str {
        // Minted from the base62 alphabet and checked when minted: always UTF-8.
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl std::fmt::Display for ResponseIdToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

/// Synthesize a stable, non-empty tool-call id for a Gemini `functionCall`. The wire carries none,
/// and an empty id on Anthropic/OpenAI egress (which require one to correlate the later
/// `tool_result`) made same-named calls indistinguishable and broke result routing.
/// The bytes are 1.5.5's ([`crate::codec::tool_call_id`], the one wire-compatible hasher).
fn synth_tool_call_id(call_index: usize, function_name: &str, turn_salt: &str) -> String {
    crate::codec::tool_call_id::gemini(call_index, function_name, turn_salt)
}

/// Pairs each `functionResponse` in a request history with the `functionCall` it answers (IR audit
/// GEM-01). Anthropic and OpenAI reject a history whose result names no earlier call. Gemini keys
/// the pair by the call's native `id` when both carry one, else by position: a user turn's
/// responses answer the previous model turn's calls in order. The reader once gave calls a
/// synthesized `call_<hash>` and results the bare name, so no pair matched on a foreign target.
///
/// Resolution for one response: (1) its own `id`; (2) else the earliest still-unanswered call of
/// the same name in the most recent model turn that has one (positional pairing for parallel
/// same-name calls; a stale call in an older turn never steals a newer turn's answer); (3) else the
/// name, as before: a result with no call to pair with stays an orphan and is warned about.
type GeminiNamedCalls = std::collections::BTreeSet<(usize, std::cmp::Reverse<usize>)>;

#[derive(Default)]
struct GeminiCallLedger<'a> {
    // The ids and names are the request's own text, borrowed where the wire spells no escape; a
    // synthesized id is the one owned key.
    calls: Vec<(LedgerText<'a>, LedgerText<'a>, usize)>,
    by_id: std::collections::BTreeMap<LedgerText<'a>, std::collections::BTreeSet<usize>>,
    by_name: std::collections::BTreeMap<LedgerText<'a>, GeminiNamedCalls>,
    /// An orphan result was already warned about: one request writes one such line, however many
    /// orphans it holds.
    warned_orphan: bool,
}

/// A call's id or name as the ledger keys it.
type LedgerText<'a> = std::borrow::Cow<'a, str>;

impl<'a> GeminiCallLedger<'a> {
    fn record_call(
        &mut self,
        id: impl Into<LedgerText<'a>>,
        name: impl Into<LedgerText<'a>>,
        turn: usize,
    ) {
        let (id, name) = (id.into(), name.into());
        let index = self.calls.len();
        self.by_id.entry(id.clone()).or_default().insert(index);
        self.by_name
            .entry(name.clone())
            .or_default()
            .insert((turn, std::cmp::Reverse(index)));
        self.calls.push((id, name, turn));
    }

    /// Mark call `index` answered: neither its id nor its name pairs it again.
    fn mark_answered(&mut self, index: usize) {
        let (id, name, turn) = &self.calls[index];
        if let Some(indices) = self.by_id.get_mut(id.as_ref()) {
            indices.remove(&index);
        }
        if let Some(indices) = self.by_name.get_mut(name.as_ref()) {
            indices.remove(&(*turn, std::cmp::Reverse(index)));
        }
    }

    /// [`Self::pair_response_into`] as a `String` of its own.
    #[cfg(test)]
    fn pair_response(&mut self, explicit_id: Option<&str>, name: &str) -> String {
        let mut tool_use_id = String::new();
        self.pair_response_into(explicit_id, name, &mut tool_use_id);
        tool_use_id
    }

    /// The id a response answers, appended to `tool_use_id` (the IR result's own slot).
    fn pair_response_into(
        &mut self,
        explicit_id: Option<&str>,
        name: &str,
        tool_use_id: &mut String,
    ) {
        if let Some(id) = explicit_id {
            if let Some(index) = self
                .by_id
                .get(id)
                .and_then(|indices| indices.first())
                .copied()
            {
                self.mark_answered(index);
            }
            tool_use_id.push_str(id);
            return;
        }
        if let Some((_, std::cmp::Reverse(index))) = self
            .by_name
            .get(name)
            .and_then(|indices| indices.last())
            .copied()
        {
            self.mark_answered(index);
            tool_use_id.push_str(&self.calls[index].0);
            return;
        }
        if !self.warned_orphan {
            self.warned_orphan = true;
            crate::codec::plane_warn!(
                tool_name = %name,
                "gemini functionResponse answers no unanswered functionCall of that name in the \
                 history; it is carried with the function name as its tool_use_id and a foreign \
                 backend sees an orphan tool result (further ones in this request are not logged)"
            );
        }
        tool_use_id.push_str(name);
    }
}

/// Read one Gemini attachment part (`inlineData{mimeType,data}` or `fileData{fileUri,mimeType}`)
/// into its IR block, in either spelling of its names.
fn read_gemini_media_part<'a, J: crate::codec::wire::Json<'a>>(
    part: J,
) -> Option<crate::codec::ir::IrBlock> {
    let aliased = |camel: &str, snake: &str| part.member(camel).or_else(|| part.member(snake));
    read_gemini_media(
        aliased(FIELD_INLINE_DATA, FIELD_INLINE_DATA_SNAKE),
        aliased(FIELD_FILE_DATA, FIELD_FILE_DATA_SNAKE),
    )
}

/// [`read_gemini_media_part`] over the part's `inlineData` and `fileData`, already picked.
fn read_gemini_media<'a, J: crate::codec::wire::Json<'a>>(
    inline_data: Option<J>,
    file_data: Option<J>,
) -> Option<crate::codec::ir::IrBlock> {
    let owned_text = |value: Option<J>| value.and_then(J::string).unwrap_or_default();
    let aliased = |object: J, camel: &str, snake: &str| {
        owned_text(object.member(camel).or_else(|| object.member(snake)))
    };
    if let Some(inline_data) = inline_data {
        let mime_type = aliased(inline_data, FIELD_MIME_TYPE, FIELD_MIME_TYPE_SNAKE);
        let data = owned_text(inline_data.member(keys::DATA));
        return Some(if starts_with_ascii_ci(&mime_type, keys::IMAGE_) {
            crate::codec::ir::IrBlock::Image {
                source: crate::codec::ir::IrImageSource::Base64 {
                    media_type: mime_type,
                    data,
                },
                cache_control: None,
                detail: None,
            }
        } else {
            crate::codec::ir::IrBlock::Media {
                kind: crate::codec::ir::IrMediaKind::from_media_type(&mime_type),
                source: crate::codec::ir::IrImageSource::Base64 {
                    media_type: mime_type,
                    data,
                },
                name: None,
                cache_control: None,
                citations: None,
                context: None,
            }
        });
    }
    if let Some(file_data) = file_data {
        let uri = aliased(file_data, FIELD_FILE_URI, FIELD_FILE_URI_SNAKE);
        let mime = aliased(file_data, FIELD_MIME_TYPE, FIELD_MIME_TYPE_SNAKE);
        let kind = (!mime.is_empty() && !starts_with_ascii_ci(&mime, keys::IMAGE_))
            .then(|| crate::codec::ir::IrMediaKind::from_media_type(&mime));
        let source = if mime.is_empty() {
            crate::codec::ir::IrImageSource::Url(uri)
        } else {
            crate::codec::ir::IrImageSource::UrlWithMime {
                url: uri,
                media_type: mime,
            }
        };
        return Some(match kind {
            None => crate::codec::ir::IrBlock::Image {
                source,
                cache_control: None,
                detail: None,
            },
            Some(kind) => crate::codec::ir::IrBlock::Media {
                kind,
                source,
                name: None,
                cache_control: None,
                citations: None,
                context: None,
            },
        });
    }
    None
}

/// Whether an attachment block is written as a Gemini part (a vendor-scoped handle is not).
fn gemini_media_written(block: &crate::codec::ir::IrBlock) -> bool {
    gemini_media_source(block).is_some_and(|(source, _)| {
        !matches!(source, crate::codec::ir::IrImageSource::Vendor { .. })
    })
}

/// One IR attachment block's `fileData` / `inlineData` member of the Gemini `part` being written;
/// inverse of [`read_gemini_media_part`]. Nothing for a block [`gemini_media_written`] refuses.
fn write_gemini_media_members(
    part: &mut crate::codec::wire::Obj<'_, '_>,
    block: &crate::codec::ir::IrBlock,
) {
    use crate::codec::ir::IrImageSource;
    let Some((source, url_mime)) = gemini_media_source(block) else {
        return;
    };
    let (field, members): (&str, [(&str, &str); 2]) = match source {
        IrImageSource::UrlWithMime { url, media_type } => (
            FIELD_FILE_DATA,
            [
                (FIELD_FILE_URI, url.as_str()),
                (FIELD_MIME_TYPE, media_type.as_str()),
            ],
        ),
        IrImageSource::Url(uri) => (
            FIELD_FILE_DATA,
            [(FIELD_FILE_URI, uri.as_str()), (FIELD_MIME_TYPE, url_mime)],
        ),
        IrImageSource::Base64 { media_type, data } => (
            FIELD_INLINE_DATA,
            [
                (keys::DATA, data.as_str()),
                (FIELD_MIME_TYPE, media_type.as_str()),
            ],
        ),
        IrImageSource::Vendor { .. } => return,
    };
    if let Some(mut inner) = part.obj(field) {
        for (key, value) in members {
            inner.str(key, value);
        }
        inner.close();
    }
}

/// [`write_gemini_media_members`] as a part's tree, for the tests.
#[cfg(test)]
fn write_gemini_media_part(block: &crate::codec::ir::IrBlock) -> Option<serde_json::Value> {
    if !gemini_media_written(block) {
        return None;
    }
    let mut out = Vec::new();
    let mut part = crate::codec::wire::Obj::open(&mut out);
    write_gemini_media_members(&mut part, block);
    part.close();
    crate::codec::json::legacy::parse(&out).ok()
}

/// An attachment block's source and the `mimeType` a bare URL of it is sent with; `None` for a
/// block that is not an attachment.
fn gemini_media_source(
    block: &crate::codec::ir::IrBlock,
) -> Option<(&crate::codec::ir::IrImageSource, &'static str)> {
    match block {
        crate::codec::ir::IrBlock::Image { source, .. } => Some((
            source,
            match source {
                crate::codec::ir::IrImageSource::Url(u) => gemini_image_mime_for_url(u),
                _ => "",
            },
        )),
        crate::codec::ir::IrBlock::Media { kind, source, .. } => {
            Some((source, gemini_mime_for_kind(*kind)))
        }
        _ => None,
    }
}

/// Write an attachment into a Gemini request, reporting an unresolvable vendor-scoped handle.
/// Tool results also contain non-media children; their payload is written separately.
fn put_gemini_media_part(
    parts: &mut crate::codec::wire::Arr<'_>,
    block: &crate::codec::ir::IrBlock,
) {
    use crate::codec::ir::IrImageSource;
    let Some((source, url_mime)) = gemini_media_source(block) else {
        return;
    };
    let (field, members): (&str, [(&str, &str); 2]) = match source {
        IrImageSource::UrlWithMime { url, media_type } => (
            FIELD_FILE_DATA,
            [
                (FIELD_FILE_URI, url.as_str()),
                (FIELD_MIME_TYPE, media_type.as_str()),
            ],
        ),
        IrImageSource::Url(uri) => (
            FIELD_FILE_DATA,
            [(FIELD_FILE_URI, uri.as_str()), (FIELD_MIME_TYPE, url_mime)],
        ),
        IrImageSource::Base64 { media_type, data } => (
            FIELD_INLINE_DATA,
            [
                (keys::DATA, data.as_str()),
                (FIELD_MIME_TYPE, media_type.as_str()),
            ],
        ),
        IrImageSource::Vendor { .. } => {
            let (member, kind) = match block {
                crate::codec::ir::IrBlock::Media { kind, .. } => {
                    (crate::codec::drops::block(kind.as_str()), kind.as_str())
                }
                _ => (crate::codec::drops::IMAGE, "image"),
            };
            crate::codec::drops::writer_drop!(
                member,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_kind = kind,],
                "dropping a vendor-scoped attachment handle that Gemini cannot resolve"
            );
            return;
        }
    };
    let mut part = parts.obj();
    if let Some(mut inner) = part.obj(field) {
        for (key, value) in members {
            inner.str(key, value);
        }
        inner.close();
    }
    part.close();
}

/// A representative `mimeType` for a media kind whose source is a bare URL with no mime of its own.
fn gemini_mime_for_kind(kind: crate::codec::ir::IrMediaKind) -> &'static str {
    match kind {
        crate::codec::ir::IrMediaKind::Document => "application/pdf",
        crate::codec::ir::IrMediaKind::Audio => keys::AUDIO_MPEG,
        crate::codec::ir::IrMediaKind::Video => "video/mp4",
    }
}

/// Whether `s` starts with the lower-case ASCII `prefix`, ignoring ASCII case: the
/// `s.to_ascii_lowercase().starts_with(prefix)` test without the lowered copy.
fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// A representative `image/*` `mimeType` for a bare-URL image (`fileData` requires one, see above).
fn gemini_image_mime_for_url(uri: &str) -> &'static str {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let ext = path.rsplit('.').next().unwrap_or("");
    // Lower-cased on the stack: every listed extension is at most 4 bytes, so a longer one misses
    // the tables either way.
    let mut lowered = [0u8; 8];
    let ext = match lowered.get_mut(..ext.len()) {
        Some(buf) => {
            buf.copy_from_slice(ext.as_bytes());
            buf.make_ascii_lowercase();
            std::str::from_utf8(buf).unwrap_or("")
        }
        None => "",
    };
    const GEMINI_IMAGE_TYPES: &[(&str, &str)] = &[("heic", "image/heic"), ("heif", "image/heif")];
    crate::codec::dialect::media_type(
        &[crate::codec::dialect::IMAGE_MEDIA_TYPES, GEMINI_IMAGE_TYPES],
        ext,
    )
    .unwrap_or("image/jpeg")
}

/// `thinkingConfig.thinkingLevel` (Gemini 3) to the IR effort ask (IR audit GEM-09). The same concept
/// as OpenAI's `reasoning_effort`, so one-for-one onto [`crate::codec::ir::IrReasoningEffort`].
fn read_gemini_thinking_level(level: &str) -> Option<crate::codec::ir::IrReasoningAsk> {
    use crate::codec::ir::IrReasoningEffort;
    let effort = [
        ("minimal", IrReasoningEffort::Minimal),
        ("low", IrReasoningEffort::Low),
        ("medium", IrReasoningEffort::Medium),
        ("high", IrReasoningEffort::High),
    ]
    .into_iter()
    .find_map(|(name, effort)| level.eq_ignore_ascii_case(name).then_some(effort))?;
    Some(crate::codec::ir::IrReasoningAsk::Effort(effort))
}

/// Read `thinkingConfig.thinkingBudget` as Gemini's API does (proto3 JSON int32: a whole number or a
/// decimal string): `-1` ("the model decides"), `0` (off) or a positive count.
fn read_gemini_thinking_budget(v: crate::codec::wire::Raw<'_>) -> Option<i32> {
    let n = if v.is_number() {
        match v.as_i64() {
            Some(i) => i,
            None => {
                let f = v.as_f64()?;
                if f.fract() != 0.0 || !f.is_finite() {
                    return None;
                }

                f as i64
            }
        }
    } else {
        let text = v.str()?;
        short_text(text, |s| s.trim().parse::<i64>().ok()).flatten()?
    };
    i32::try_from(n).ok().filter(|n| *n >= -1)
}

/// The JSON Schema spelling of a Gemini OpenAPI `Type` enum name, as a static string.
fn json_schema_type_name(gemini_type: &str) -> Option<&'static str> {
    match gemini_type {
        "STRING" => Some("string"),
        "NUMBER" => Some("number"),
        "INTEGER" => Some("integer"),
        "BOOLEAN" => Some("boolean"),
        "ARRAY" => Some("array"),
        "OBJECT" => Some("object"),
        "NULL" => Some("null"),
        _ => None,
    }
}

/// Convert Vertex's RFC 3339 `createTime` (`2025-06-01T12:34:56.123456Z`, or with a `±HH:MM` offset)
/// into Unix epoch seconds, the IR's `created`.
fn gemini_rfc3339_to_epoch(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = b.get(r)?;
        if part.is_empty() || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse().ok()
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let days = crate::codec::ir::calendar::epoch_days(year, month, day)?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut i = 19;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset_secs: i64 = match b.get(i) {
        Some(b'Z' | b'z') if i + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if i + 6 == b.len() && b[i + 3] == b':' => {
            let (oh, om) = (num(i + 1..i + 3)?, num(i + 4..i + 6)?);
            if oh > 23 || om > 59 {
                return None;
            }
            let o = oh * 3600 + om * 60;
            if *sign == b'+' {
                o
            } else {
                -o
            }
        }
        _ => return None,
    };

    let epoch = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    u64::try_from(epoch).ok()
}

/// Gemini's `logprobsResult` (parallel arrays `chosenCandidates[i]` and `topCandidates[i].candidates[]`)
/// zipped into neutral IR entries, appended to `read` (the IR's own list).
fn read_gemini_logprobs<'a, J: crate::codec::wire::Json<'a>>(
    v: Option<J>,
    read: &mut Vec<crate::codec::ir::IrTokenLogprob>,
) {
    let Some(chosen) = v
        .and_then(|lr| lr.member(FIELD_CHOSEN_CANDIDATES))
        .filter(|c| c.kind() == crate::codec::wire::Kind::Array)
    else {
        return;
    };
    let mut tops = v
        .and_then(|lr| lr.member(FIELD_TOP_CANDIDATES))
        .filter(|c| c.kind() == crate::codec::wire::Kind::Array)
        .map(J::elems);
    for c in chosen.elems() {
        let top = tops.as_mut().and_then(Iterator::next);
        if let Some(entry) = read_gemini_logprob(c, top) {
            read.push(entry);
        }
    }
}

/// One chosen token and the alternatives at its position, read straight into the IR entry.
fn read_gemini_logprob<'a, J: crate::codec::wire::Json<'a>>(
    chosen: J,
    top: Option<J>,
) -> Option<crate::codec::ir::IrTokenLogprob> {
    let token = chosen.member(keys::TOKEN)?.string()?;
    let logprob = chosen.member(FIELD_LOG_PROBABILITY)?.as_f64()?;
    let mut entry = crate::codec::ir::IrTokenLogprob {
        token,
        logprob,
        bytes: None,
        bytes_null: false,
        top: Vec::new(),
    };
    for t in top
        .and_then(|t| t.member(FIELD_CANDIDATES))
        .filter(|c| c.kind() == crate::codec::wire::Kind::Array)
        .into_iter()
        .flat_map(J::elems)
    {
        let (Some(alt), Some(alt_logprob)) = (
            t.member(keys::TOKEN).and_then(J::string),
            t.member(FIELD_LOG_PROBABILITY).and_then(J::as_f64),
        ) else {
            continue;
        };
        entry.top.push(crate::codec::ir::IrTopLogprob {
            token: alt,
            logprob: alt_logprob,
            bytes: None,
            bytes_null: false,
        });
    }
    Some(entry)
}

/// One `{logProbability, token}` entry.
fn write_gemini_logprob_entry(
    entries: &mut crate::codec::wire::Arr<'_>,
    token: &str,
    logprob: f64,
) {
    let mut entry = entries.obj();
    if let Some(slot) = entry.key(FIELD_LOG_PROBABILITY) {
        crate::codec::json::legacy::write_into(slot, &logprob);
    }
    entry.str(keys::TOKEN, token);
    entry.close();
}

/// Neutral IR logprobs as `logprobsResult` (chosen + top arrays) onto `out`. `topCandidates` is
/// written only when some position has alternatives, as Gemini omits it when the top-count was not
/// requested.
fn write_gemini_logprobs_result(lps: &[crate::codec::ir::IrTokenLogprob], out: &mut Vec<u8>) {
    let mut obj = crate::codec::wire::Obj::open(out);
    if let Some(mut chosen) = obj.arr(FIELD_CHOSEN_CANDIDATES) {
        for lp in lps {
            write_gemini_logprob_entry(&mut chosen, &lp.token, lp.logprob);
        }
        chosen.close();
    }
    if lps.iter().any(|lp| !lp.top.is_empty()) {
        if let Some(mut tops) = obj.arr(FIELD_TOP_CANDIDATES) {
            for lp in lps {
                let mut position = tops.obj();
                if let Some(mut candidates) = position.arr(FIELD_CANDIDATES) {
                    for t in &lp.top {
                        write_gemini_logprob_entry(&mut candidates, &t.token, t.logprob);
                    }
                    candidates.close();
                }
                position.close();
            }
            tops.close();
        }
    }
    obj.close();
}

/// Normalize `toolConfig.functionCallingConfig` into the IR `tool_choice`: `AUTO` to `Auto`, `NONE`
fn read_gemini_tool_choice(
    tool_config: Option<crate::codec::wire::Raw<'_>>,
) -> Option<crate::codec::ir::IrToolChoice> {
    use crate::codec::wire::Raw;
    let fcc = tool_config?.member(FIELD_FUNCTION_CALLING_CONFIG)?;
    let mode = fcc.member(keys::MODE).and_then(Raw::str)?;
    // ASCII case folding matches what upper-casing did: no non-ASCII character upper-cases into
    // a letter of these three modes.
    if mode.eq_ignore_ascii_case(GEMINI_AUTO) {
        Some(crate::codec::ir::IrToolChoice::Auto)
    } else if mode.eq_ignore_ascii_case(keys::NONE_UPPER) {
        Some(crate::codec::ir::IrToolChoice::None)
    } else if mode.eq_ignore_ascii_case(GEMINI_ANY) {
        let names = fcc
            .member(FIELD_ALLOWED_FUNCTION_NAMES)
            .filter(|names| names.is_array());
        match names {
            Some(arr) if arr.elems().nth(1).is_some() => {
                Some(crate::codec::ir::IrToolChoice::Required)
            }
            _ => match names.and_then(|a| a.elems().next()).and_then(Raw::str) {
                Some(name) => Some(crate::codec::ir::IrToolChoice::Tool {
                    name: name.decode(),
                }),
                None => Some(crate::codec::ir::IrToolChoice::Required),
            },
        }
    } else {
        None
    }
}

/// The IR `tool_choice` union as a Gemini `functionCallingConfig` object onto `out`. `allowed`: the
/// IR tool subset a `Required` choice is restricted to.
fn write_gemini_tool_choice(
    tc: &crate::codec::ir::IrToolChoice,
    allowed: Option<&[String]>,
    out: &mut Vec<u8>,
) {
    use crate::codec::ir::IrToolChoice;
    let mut config = crate::codec::wire::Obj::open(out);
    let names = match (tc, allowed) {
        (IrToolChoice::Required, Some(names)) => Some(names),
        (IrToolChoice::Tool { name }, _) => Some(core::slice::from_ref(name)),
        _ => None,
    };
    if let Some(names) = names {
        if let Some(mut list) = config.arr(FIELD_ALLOWED_FUNCTION_NAMES) {
            for name in names {
                list.str(name);
            }
            list.close();
        }
    }
    config.str(
        keys::MODE,
        match tc {
            IrToolChoice::Auto => GEMINI_AUTO,
            IrToolChoice::None => keys::NONE_UPPER,
            IrToolChoice::Required | IrToolChoice::Tool { .. } => GEMINI_ANY,
        },
    );
    config.close();
}

/// A tool call's `input` as a valid `functionCall.args` (a protobuf Struct, so a JSON object; a string
/// holding a document is that document), written into `out` by the W0 writer: the arguments are read where they lie,
/// never copied into a tree of their own (only a string holding a document is captured, once).
fn put_tool_args(out: Option<&mut Vec<u8>>, input: &crate::codec::json::RawJson) {
    let Some(out) = out else {
        return;
    };
    let mut scratch = crate::codec::wire::Scratch::default();
    let embedded = input
        .canon()
        .raw()
        .str()
        .and_then(|s| crate::codec::json::RawJson::capture_embedded(s, &mut scratch));
    put_wrapped_tool_args(
        out,
        embedded
            .as_ref()
            .map_or_else(|| input.canon(), crate::codec::json::RawJson::canon),
    );
}

/// Tool arguments written into `out`: an object as is, `null` as `{}`, anything else under `args`.
fn put_wrapped_tool_args(out: &mut Vec<u8>, candidate: crate::codec::wire::Canon<'_>) {
    let raw = candidate.raw();
    if raw.is_object() {
        out.extend_from_slice(candidate.bytes());
    } else {
        let mut wrapped = crate::codec::wire::Obj::open(out);
        if !raw.is_null() {
            wrapped.canon(FIELD_ARGS, candidate);
        }
        wrapped.close();
    }
}

/// True when a response/stream chunk has no usable `candidates` (absent, non-array or empty),
/// distinguishing a prompt-block / error-only envelope from a candidate-bearing chunk.
fn candidates_absent<'a, J: crate::codec::wire::Json<'a>>(data: J) -> bool {
    match data
        .member(FIELD_CANDIDATES)
        .filter(|c| c.kind() == crate::codec::wire::Kind::Array)
    {
        Some(arr) => arr.elems().next().is_none(),
        None => true,
    }
}

/// A top-level `promptFeedback.blockReason` (the prompt-level block signal), e.g.
fn prompt_block_reason<'a, J: crate::codec::wire::Json<'a>>(
    data: J,
) -> Option<std::borrow::Cow<'a, str>> {
    data.member(FIELD_PROMPT_FEEDBACK)
        .and_then(|pf| pf.member("blockReason"))
        .and_then(J::text)
        .filter(|s| !s.is_empty())
}

/// Map a candidate `finishReason` to a canonical IR stop reason. `STOP`/`MAX_TOKENS`/`SAFETY` map
/// to `end_turn`/`max_tokens`/`safety`.
fn map_gemini_finish_reason(finish_reason: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match finish_reason {
        GEMINI_FINISH_STOP => S::EndTurn,
        GEMINI_FINISH_MAX_TOKENS => S::MaxTokens,
        GEMINI_FINISH_SAFETY
        | GEMINI_FINISH_RECITATION
        | GEMINI_IMAGE_SAFETY
        | "SPII"
        | GEMINI_BLOCKLIST
        | GEMINI_FINISH_PROHIBITED_CONTENT
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION" => S::Safety,

        GEMINI_FINISH_MALFORMED_FUNCTION_CALL | "UNEXPECTED_TOOL_CALL" => S::Error,

        _ => S::Other,
    }
}

/// Map a `promptFeedback.blockReason` to a canonical IR stop reason. A prompt block refuses the
/// input on content policy, so the well-known reasons surface as `safety` (as candidate-level
/// `SAFETY` does). Other reasons use the generic `Other` stop.
fn prompt_block_stop_reason(block_reason: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match block_reason {
        GEMINI_FINISH_SAFETY
        | GEMINI_BLOCKLIST
        | GEMINI_FINISH_PROHIBITED_CONTENT
        | GEMINI_FINISH_RECITATION
        | GEMINI_IMAGE_SAFETY => S::Safety,
        _ => S::Other,
    }
}

/// IR stop reason to Gemini's native `finishReason`. Exhaustive. The enum has no TOOL_USE, so
/// EndTurn/StopSequence/ToolUse give STOP; MaxTokens gives MAX_TOKENS; Safety gives SAFETY; any
/// other gives the native `OTHER` (valid and honest, never an off-spec token).
fn write_gemini_stop_reason(reason: crate::codec::ir::IrStopReason) -> &'static str {
    use crate::codec::ir::IrStopReason as S;
    match reason {
        S::EndTurn | S::StopSequence | S::ToolUse => GEMINI_FINISH_STOP,
        S::MaxTokens => GEMINI_FINISH_MAX_TOKENS,
        S::Safety => GEMINI_FINISH_SAFETY,

        S::Refusal | S::Error | S::PauseTurn | S::Other => GEMINI_FINISH_OTHER,
    }
}

/// Map a canonical `StatusClass` onto the `(HTTP code, google.rpc.Code name)` pair Gemini uses in
/// its `google.rpc.Status` error envelope.
fn gemini_stream_error_code_status(class: StatusClass) -> (u16, &'static str) {
    match class {
        StatusClass::RateLimit => (429, GRPC_RESOURCE_EXHAUSTED),
        StatusClass::Overloaded => (503, GRPC_UNAVAILABLE),
        StatusClass::ServerError => (500, GRPC_INTERNAL),
        StatusClass::Timeout => (504, GRPC_DEADLINE_EXCEEDED),
        StatusClass::Network => (503, GRPC_UNAVAILABLE),
        StatusClass::Auth => (401, GRPC_UNAUTHENTICATED),
        StatusClass::Billing => (403, GRPC_PERMISSION_DENIED),
        StatusClass::ClientError => (400, GRPC_INVALID_ARGUMENT),
        StatusClass::ContextLength => (400, GRPC_INVALID_ARGUMENT),
    }
}

/// Map an inline google.rpc.Status `(status name, code)`, as in a 200-status SSE error chunk's
/// `error` object, to a `StatusClass`.
fn gemini_error_status_class(status: Option<&str>, code: Option<u64>) -> StatusClass {
    if let Some(name) = status {
        match name {
            GRPC_RESOURCE_EXHAUSTED => return StatusClass::RateLimit,
            GRPC_UNAVAILABLE => return StatusClass::Overloaded,
            GRPC_DEADLINE_EXCEEDED => return StatusClass::Timeout,
            GRPC_UNAUTHENTICATED => return StatusClass::Auth,
            GRPC_PERMISSION_DENIED => return StatusClass::Billing,
            GRPC_INVALID_ARGUMENT
            | "FAILED_PRECONDITION"
            | "OUT_OF_RANGE"
            | GRPC_NOT_FOUND
            | "ALREADY_EXISTS"
            | GEMINI_ABORTED
            | GEMINI_CANCELLED => return StatusClass::ClientError,
            GRPC_INTERNAL | GEMINI_UNKNOWN | "DATA_LOSS" | GRPC_UNIMPLEMENTED => {
                return StatusClass::ServerError;
            }

            other => {
                let _ = other;
            }
        }
    }
    match code {
        Some(429) => StatusClass::RateLimit,
        Some(503) => StatusClass::Overloaded,
        Some(504) => StatusClass::Timeout,
        Some(401) => StatusClass::Auth,
        Some(403) => StatusClass::Billing,
        Some(c) if (400..500).contains(&c) => StatusClass::ClientError,

        Some(_) | None => StatusClass::ServerError,
    }
}

/// Gemini writer implementation.
///
/// Carries one piece of per-stream state: the open streaming tool calls. A native stream emits a
/// tool call as one `functionCall` part `{name, args}`, but the IR carries the name only on
/// `BlockStart` and the arguments on `InputJsonDelta` fragments, which a cross-protocol backend
/// (OpenAI / Anthropic) often splits (`{"lo`, `c":"SF"}`). Emitting per event produced N parts (a
/// `{name, args:{}}` frame plus a nameless unparseable `{args}` frame per fragment), a
/// split-and-data-loss shape a native google-genai client never sees.
///
/// So each open tool block is buffered (name from `BlockStart`, fragments concatenated), nothing is
/// emitted on `BlockStart` or the deltas, and `BlockStop` parses the reassembled string once and
/// emits a single `{name, args}` part. A zero-argument call flushes `{name, args:{}}`, never lost.
///
/// The buffer is a map keyed by IR block index, not one slot: a backend may open parallel tool
/// blocks (the OpenAI reader emits BlockStart(1), BlockStart(2), their deltas, then BlockStop(1),
/// BlockStop(2)), and a single slot would be clobbered by the second BlockStart.
///
/// `StreamTranslate::new` builds a fresh `Protocol::gemini()` per stream, so the state is
/// stream-scoped, as with `ResponsesWriter`'s `sequence`/`response_id`.
/// One open streaming tool call in [`GeminiStream::open_tools`], under its IR block index: the call's
/// `id` (re-emitted as `functionCall.id`, GEM-08), its function `name`, and the `InputJsonDelta`
/// fragments concatenated into `args`.
#[derive(Clone, Debug, Default)]
struct GeminiOpenTool {
    id: String,
    name: String,
    args: String,
    overflowed: bool,
}

#[derive(Clone)]
pub struct GeminiWriter {
    stream: StreamCell<GeminiStream>,
}

/// Scoped aggregate memory cap for Gemini open + pooled streamed tool-argument buffers
/// (`DESIGN-V18` Sec 5.3): `max(4 * translate_cap, 8 MiB)`.
const fn gemini_multi_tool_cap(translate_cap: usize) -> usize {
    const FLOOR: usize = 8 * 1024 * 1024;
    let scaled = translate_cap.saturating_mul(4);
    if scaled > FLOOR {
        scaled
    } else {
        FLOOR
    }
}

/// A Gemini stream's per-stream state (see [`GeminiWriter`]).
#[derive(Clone)]
struct GeminiStream {
    /// The open streaming tool calls, one [`GeminiOpenTool`] per open block, keyed by IR block
    /// index so later `BlockDelta`/`BlockStop` events find their block (parallel calls share no
    /// slot) without a scan; `args` is every fragment concatenated and parsed once on `BlockStop`
    /// (empty means a zero-argument call, flushed as `args:{}`). At most `MAX_GEMINI_TOOL_FRAMES`.
    open_tools: std::collections::BTreeMap<usize, GeminiOpenTool>,
    /// Argument buffers of flushed tool blocks (`id`/`name` are dropped on flush, never pooled).
    spare_args: Vec<String>,
    /// Exact total capacity leased across `open_tools[*].args` + `spare_args[*]`, bounded by
    /// [`gemini_multi_tool_cap`].
    args_leased_bytes: usize,
    /// This stream's `responseId`, minted once and replayed on every later identity frame. A stream
    /// can carry two `MessageStart`s (the Anthropic reader emits one per upstream frame), and a fresh
    /// id for the second changed `chunk.response_id` mid-stream in the `google-genai` SDK. A native
    /// stream's id is fixed, so the first wins.
    response_id: Option<String>,
    /// This stream's answer text so far and the byte offset each text block started at, used to
    /// convert a streamed citation's character offsets (relative to its text block, the IR
    /// contract) into the candidate-wide byte offsets `citationSources` carries (IR audit GEM-16),
    /// as the buffered writer does.
    stream_text: GeminiStreamText,
    /// This stream's translation cap: the byte ceiling one open tool's streamed `args` may reach
    /// (see the `InputJsonDelta` arm of `write_response_event`), set by the plane
    /// ([`crate::codec::proto_codec::ProtocolWriter::set_translate_cap`]); until then
    /// [`crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT`].
    translate_cap: usize,
    /// One citations delta's `citationSources[]`, written before its frame is (a delta whose
    /// citations all drop writes no frame); reused for the stream.
    citation_sources: Vec<u8>,
}

/// The streamed answer text [`GeminiWriter::stream_text`] accumulates: the concatenated `text` and
/// one retained range per text block in order of first text, with the character
/// count and index marks kept as it grows so a citation converts without walking the text.
#[derive(Clone, Debug, Default)]
struct GeminiStreamText {
    text: String,
    truncated: bool,
    block_starts: std::collections::BTreeMap<usize, GeminiStreamBlock>,
    /// Bytes emitted, including those beyond the retained prefix, for contiguity detection.
    emitted_bytes: usize,
    chars: usize,
    marks: Vec<usize>,
}

#[derive(Clone, Debug)]
struct GeminiStreamBlock {
    start: usize,
    end: usize,
    contiguous: bool,
    /// The bytes searched so far for the quotes of this block's citations, over all its deltas.
    searched: usize,
}

/// Test-only value-namespace constructor for [`GeminiWriter`]: a `const` and a struct may
/// share a name, so test sites keep writing the bare `GeminiWriter` literal. Production
/// builds each writer with [`GeminiWriter::new`].
#[cfg(test)]
#[allow(non_upper_case_globals)]
#[allow(clippy::declare_interior_mutable_const)]
pub const GeminiWriter: GeminiWriter = GeminiWriter::new();

impl GeminiWriter {
    /// A fresh writer with its own empty per-stream state; production builds one per resolution.
    pub const fn new() -> Self {
        GeminiWriter {
            stream: StreamCell::new(GeminiStream {
                open_tools: std::collections::BTreeMap::new(),
                spare_args: Vec::new(),
                args_leased_bytes: 0,
                response_id: None,
                stream_text: GeminiStreamText {
                    text: String::new(),
                    truncated: false,
                    block_starts: std::collections::BTreeMap::new(),
                    emitted_bytes: 0,
                    chars: 0,
                    marks: Vec::new(),
                },
                translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
                citation_sources: Vec::new(),
            }),
        }
    }
}

impl Default for GeminiWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiWriter {
    /// Resolve entropy outside the stream lock, then publish the first successful identity: the
    /// stream start's own `id`, else a minted one, written straight into the stream's slot.
    fn carried_response_id(
        &self,
        id: Option<&str>,
        host: &dyn crate::codec::cells::CodecHost,
    ) -> Option<String> {
        if let Some(id) = self.stream.lock().response_id.clone() {
            return Some(id);
        }
        let minted = match id {
            Some(_) => None,
            None => synth_response_id(host),
        };
        let mut stream = self.stream.lock();
        if stream.response_id.is_none() {
            if let Some(id) = id.or(minted.as_deref()) {
                stream
                    .response_id
                    .get_or_insert_with(String::new)
                    .push_str(id);
            }
        }
        stream.response_id.clone()
    }
}

#[cfg(test)]
#[path = "tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/logprobs_carry_tests.rs"]
mod logprobs_carry_tests;

#[cfg(test)]
#[path = "tests/image_url_mime_regression_tests.rs"]
mod image_url_mime_regression_tests;

#[cfg(test)]
#[path = "tests/field_carry_tests.rs"]
mod field_carry_tests;

#[cfg(test)]
#[path = "tests/usage_identity_tests.rs"]
mod usage_identity_tests;

#[cfg(test)]
#[path = "tests/tool_use_class_tests.rs"]
mod tool_use_class_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_tests.rs"]
mod ir_mapping_tests;

#[cfg(test)]
#[path = "tests/ir_slot_wiring_tests.rs"]
mod ir_slot_wiring_tests;

#[cfg(test)]
#[path = "tests/ir_round3_tests.rs"]
mod ir_round3_tests;

#[cfg(test)]
#[path = "tests/df_map_audit_tests.rs"]
mod df_map_audit_tests;

#[cfg(test)]
#[path = "tests/thoughts_split_tests.rs"]
mod thoughts_split_tests;

/// A candidate's and the prompt's `safetyRatings[]` to IR safety verdicts: the category, with
/// `blocked` as both `flagged` and `blocked`, appended to `verdicts` (the IR's own list).
fn read_safety_ratings<'a, J: crate::codec::wire::Json<'a>>(
    body: J,
    candidate: Option<J>,
    verdicts: &mut Vec<crate::codec::ir::IrSafetyVerdict>,
) {
    let prompt = body
        .member(FIELD_PROMPT_FEEDBACK)
        .and_then(|p| p.member(FIELD_SAFETY_RATINGS));
    for ratings in [
        candidate.and_then(|c| c.member(FIELD_SAFETY_RATINGS)),
        prompt,
    ]
    .into_iter()
    .flatten()
    {
        for r in ratings.elems() {
            let Some(category) = r.member(FIELD_CATEGORY).and_then(J::string) else {
                continue;
            };
            let blocked = r
                .member(FIELD_BLOCKED)
                .and_then(J::as_bool)
                .unwrap_or(false);
            verdicts.push(crate::codec::ir::IrSafetyVerdict {
                category,
                flagged: blocked,
                blocked,
            });
        }
    }
}

/// The IR safety verdicts as a candidate's `safetyRatings[]` onto `out` (one per category, with
/// probability left unspecified).
fn write_safety_ratings(safety: &[crate::codec::ir::IrSafetyVerdict], out: &mut Vec<u8>) {
    // A Gemini candidate can report one rating per category. Keep the first-seen order
    // and preserve a block when multiple foreign categories share a Gemini bucket. There are
    // 13 Gemini buckets, so the list lives on the stack.
    let mut ratings: [(&str, bool); 16] = [("", false); 16];
    let mut len = 0usize;
    for verdict in safety {
        let category = match verdict.category.as_str() {
            "HATE" => "HARM_CATEGORY_HATE_SPEECH",
            category @ ("HARM_CATEGORY_DEROGATORY"
            | "HARM_CATEGORY_TOXICITY"
            | "HARM_CATEGORY_VIOLENCE"
            | "HARM_CATEGORY_SEXUAL"
            | "HARM_CATEGORY_MEDICAL"
            | "HARM_CATEGORY_DANGEROUS"
            | "HARM_CATEGORY_HARASSMENT"
            | "HARM_CATEGORY_HATE_SPEECH"
            | "HARM_CATEGORY_SEXUALLY_EXPLICIT"
            | "HARM_CATEGORY_DANGEROUS_CONTENT"
            | "HARM_CATEGORY_CIVIC_INTEGRITY"
            | "HARM_CATEGORY_JAILBREAK") => category,
            _ => "HARM_CATEGORY_UNSPECIFIED",
        };
        let seen = ratings
            .get(..len)
            .unwrap_or_default()
            .iter()
            .position(|(known, _)| *known == category);
        match seen {
            Some(at) => {
                if let Some((_, blocked)) = ratings.get_mut(at) {
                    *blocked |= verdict.blocked;
                }
            }
            None => {
                if let Some(slot) = ratings.get_mut(len) {
                    *slot = (category, verdict.blocked);
                    len += 1;
                }
            }
        }
    }
    let mut list = crate::codec::wire::Arr::open(out);
    for (category, blocked) in ratings.get(..len).unwrap_or_default() {
        let mut rating = list.obj();
        rating.bool(FIELD_BLOCKED, *blocked);
        rating.str(FIELD_CATEGORY, category);
        rating.str(FIELD_PROBABILITY, "HARM_PROBABILITY_UNSPECIFIED");
        rating.close();
    }
    list.close();
}

const FIELD_PROBABILITY: &str = "probability";
const FIELD_SAFETY_RATINGS: &str = "safetyRatings";
const FIELD_PROMPT_FEEDBACK: &str = "promptFeedback";
const FIELD_CATEGORY: &str = "category";
const FIELD_BLOCKED: &str = "blocked";

#[cfg(test)]
#[path = "tests/audit_media_tests.rs"]
mod audit_media_tests;

#[cfg(test)]
#[path = "tests/media_mime_fidelity_tests.rs"]
mod media_mime_fidelity_tests;

#[cfg(test)]
#[path = "tests/audit_stream_cost_tests.rs"]
mod audit_stream_cost_tests;
