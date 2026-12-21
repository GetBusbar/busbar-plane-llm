// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Bedrock Converse protocol reader/writer implementation.

use crate::codec::ir::IrStreamEvent;
#[cfg(test)]
use crate::codec::json::Map;
use crate::codec::json::{legacy, Value};
use crate::codec::keys;
use crate::codec::protocol::*;
use crate::codec::protocol::{
    ERR_TYPE_AUTHENTICATION, ERR_TYPE_INVALID_REQUEST, ERR_TYPE_NOT_FOUND, ERR_TYPE_PERMISSION,
    ERR_TYPE_RATE_LIMIT,
};
use crate::codec::wire;
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;
#[cfg(test)]
use busbar_plugin_sdk::json::json;
use busbar_plugin_sdk::upstream::StatusClass;
use http::{HeaderName, HeaderValue, StatusCode};

use super::proto_codec::*;
use crate::codec::egress_prep::LaneCaps;
use crate::codec::usage_count::{CountRead, CountSlot, UsageCount};

mod arrival;
mod projection;
pub(super) use arrival::model_source;
mod citations;
pub(crate) mod gemini_stream;
pub mod handler;
pub(crate) mod invoke;
mod provider;
pub(super) mod routes;
#[rustfmt::skip]
#[path = "map.gen.rs"]
mod map;
mod reader;
pub(crate) mod redacted_stream;
mod writer;

#[cfg(test)]
use self::citations::write_bedrock_citation;
use self::citations::{read_bedrock_citation, read_bedrock_citations_content};

const ADDITIONAL_MODEL_REQUEST_FIELDS: &str = "additionalModelRequestFields";
const ADDITIONAL_MODEL_RESPONSE_FIELDS: &str = "additionalModelResponseFields";
const CACHE_DETAILS: &str = "cacheDetails";
const CACHE_POINT: &str = "cachePoint";
/// The Converse answer's (and the stream `metadata` frame's) served-tier member: `{"type": <tier>}`.
const SERVICE_TIER_CAMEL: &str = "serviceTier";
const CACHE_READ_INPUT_TOKENS: &str = "cacheReadInputTokens";
const CACHE_WRITE_INPUT_TOKENS: &str = "cacheWriteInputTokens";
const CFG_SCALE: &str = "cfgScale";
const CITATIONS_CONTENT: &str = "citationsContent";
const CONTENT_BLOCK_INDEX: &str = "contentBlockIndex";
const DOCUMENT_CHAR: &str = "documentChar";
const DOCUMENT_INDEX: &str = "documentIndex";
const DUNDER_TYPE: &str = "__type";
const GUARD_CONTENT: &str = "guardContent";
const IMAGE_GENERATION_CONFIG: &str = "imageGenerationConfig";
const INFERENCE_CONFIG: &str = "inferenceConfig";
const INPUT_SCHEMA_CAMEL: &str = "inputSchema";
const INPUT_TEXT: &str = "inputText";
const INPUT_TEXT_TOKEN_COUNT: &str = "inputTextTokenCount";
const INPUT_TOKENS_CAMEL: &str = "inputTokens";
const INTERNAL_SERVER_EXCEPTION: &str = "internalServerException";
const JSON_SCHEMA_CAMEL: &str = "jsonSchema";
const MAX_TOKENS_CAMEL: &str = "maxTokens";
const MODEL_STREAM_ERROR_EXCEPTION: &str = "modelStreamErrorException";
const NEGATIVE_TEXT: &str = "negativeText";
const NUMBER_OF_IMAGES: &str = "numberOfImages";
const OUTPUT_CONFIG_CAMEL: &str = "outputConfig";
const OUTPUT_TOKENS_CAMEL: &str = "outputTokens";
const REASONING_CONTENT: &str = "reasoningContent";
const REASONING_TEXT: &str = "reasoningText";
const REDACTED_CONTENT: &str = "redactedContent";
/// A Converse `searchResult` content block (request content and `toolResult` content).
const SEARCH_RESULT_CAMEL: &str = "searchResult";
const SEARCH_RESULT_INDEX: &str = "searchResultIndex";
const SEARCH_RESULT_LOCATION_CAMEL: &str = "searchResultLocation";
const SERVICE_UNAVAILABLE_EXCEPTION: &str = "serviceUnavailableException";
const SOURCE_CONTENT: &str = "sourceContent";
const STOP_REASON: &str = "stopReason";
const TEXT_FORMAT: &str = "textFormat";
const TEXT_TO_IMAGE_PARAMS: &str = "textToImageParams";
const THROTTLING_EXCEPTION: &str = "throttlingException";
const TOOL_CHOICE_CAMEL: &str = "toolChoice";
const TOOL_RESULT: &str = "toolResult";
const TOOL_SPEC: &str = "toolSpec";
const TOOL_USE_CAMEL: &str = "toolUse";
const TOOL_USE_ID: &str = "toolUseId";
const TOP_K_CAMEL: &str = "topK";
const TOTAL_TOKENS_CAMEL: &str = "totalTokens";
const VALIDATION_EXCEPTION: &str = "validationException";

/// Classification shared by modeled exceptions and explicit AWS error-header frames. Unknown
/// error codes are server failures; unknown normal events still bypass this function entirely.
pub(crate) fn stream_error_class(code: &str) -> StatusClass {
    match code {
        THROTTLING_EXCEPTION => StatusClass::RateLimit,
        VALIDATION_EXCEPTION => StatusClass::ClientError,
        SERVICE_UNAVAILABLE_EXCEPTION => StatusClass::Overloaded,
        other => {
            let _ = other;
            StatusClass::ServerError
        }
    }
}

const APPLICATION_MSWORD: &str = "application/msword";
const APPLICATION_VND_MS_EXCEL: &str = "application/vnd.ms-excel";
const APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_SPREADSHEETML_SHEET: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_WORDPROCESSINGML_DOCUMENT: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const DOC: &str = "doc";
const DOCX: &str = "docx";
const FLV: &str = "flv";
const MKV: &str = "mkv";
const MOV: &str = "mov";
const FORMAT_MP4: &str = "mp4";
const MPEG: &str = "mpeg";
const MPG: &str = "mpg";
const PDF: &str = "pdf";
const THREE_GP: &str = "three_gp";
const WEBM: &str = "webm";
const WMV: &str = "wmv";
const XLS: &str = "xls";
const XLSX: &str = "xlsx";

const B: &str = "b";
const CONTENT_FILTERED: &str = "content_filtered";
const HEIGHT: &str = "height";
const IMAGES: &str = "images";
const LOCATION: &str = "location";
const NORMALIZE: &str = "normalize";
const S3_LOCATION: &str = "s3Location";
const STRUCTURE: &str = "structure";
const TOP_K: &str = "top_k";
const TRACE: &str = "trace";
const TTL: &str = "ttl";
const VIDEO: &str = "video";
const WIDTH: &str = "width";

/// Build this dialect's wire codec. A fresh instance per resolution.
pub fn protocol() -> Protocol {
    Protocol::new(VENDOR_NAME, BedrockReader, BedrockWriter::new())
}

/// Router detection. The AWS SigV4 `Authorization: AWS4-HMAC-SHA256…` signature is the tightest
/// claim of any dialect (rung 1, path-independent), then `/converse` (rung 12) and
/// `/model/{id}/invoke` (rung 13).
fn claims(
    h: crate::codec::protocol::HeadFields<'_>,
    path: &str,
) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::framework::head_field;
    use crate::codec::protocol::ClaimStrength;
    if head_field(h, "authorization")
        .is_some_and(|a| a.is_ascii() && a.starts_with(b"AWS4-HMAC-SHA256"))
    {
        return Some(ClaimStrength(1));
    }
    if path.contains("/converse") {
        return Some(ClaimStrength(12));
    }
    if path.starts_with("/model/") && path.ends_with("/invoke") {
        return Some(ClaimStrength(13));
    }
    None
}

/// Headerless residual detection: a `/model/{id}/converse[-stream]` path (rung 30). The
/// `/converse` suffix is load-bearing: a non-Converse `/model/…` path must not wear a Bedrock envelope.
fn residual_claims(path: &str) -> Option<crate::codec::protocol::ClaimStrength> {
    if path.starts_with("/model/")
        && (path.ends_with("/converse") || path.ends_with("/converse-stream"))
    {
        return Some(crate::codec::protocol::ClaimStrength(30));
    }
    None
}

/// Response-side untranslatable metadata: the guardrail assessment under a top-level `trace`
fn vendor_response_metadata(body: crate::codec::wire::Raw<'_>, found: &mut Vec<&'static str>) {
    if body.member(TRACE).is_some() {
        found.push(TRACE);
    }
}

/// Bedrock's declaration. The only protocol with SigV4 ingress auth and a non-SSE streaming
/// content type.
pub const DECL: ProtocolDecl = ProtocolDecl {
    provider: &provider::PROVIDER,
    projection: crate::codec::ir::projection::Projection {
        block: projection::block_text,
        nested_cap: Some("/inferenceConfig/maxTokens"),
        ..crate::codec::ir::projection::MESSAGES
    },
    name: VENDOR_NAME,
    codec: dialect_codec!(VENDOR_NAME),
    handler: Some(&handler::BedrockRequestHandler),
    verbs: &[
        crate::sdk::operation::OpVerb::CHAT,
        crate::sdk::operation::OpVerb::EMBEDDINGS,
        crate::sdk::operation::OpVerb::IMAGE,
        crate::sdk::operation::OpVerb::RERANK,
    ],
    #[cfg(test)]
    head_keys: super::proto_codec::LLM_CHAT_HEAD_KEYS,

    streaming_content_type: Some(APPLICATION_VND_AMAZON_EVENTSTREAM),
    array_stream_shim_key: None,

    native_tool_id_prefix: Some("tooluse_"),

    stream_usage_requires_opt_in: false,
    requires_max_tokens: false,
    #[cfg(test)]
    stop_sequence_cap: None,
    cache_markers_model_gated: true,
    fills_thought_signature: false,
    frame_after_message_start: None,
    max_cache_control_breakpoints: None,

    #[cfg(test)]
    quota_exceeded_status: http::StatusCode::BAD_REQUEST.as_u16(),
    ingress_is_eventstream: true,
    emits_sse_done_terminator: false,
    max_citations_per_delta: Some(1),

    egress_user_agent: "Boto3/1.35.0 md/Botocore#1.35.0",
    has_model_in_url: true,
    auth_failure_status_and_kind: (http::StatusCode::FORBIDDEN.as_u16(), keys::AUTH_WORD),
    ingress_relayed_response_header_names: &[HDR_AMZN_REQUEST_ID, HDR_AMZN_ERROR_TYPE],
    auth_failure_message: "",
    has_native_path_not_found: false,

    egress_stream_accept: APPLICATION_VND_AMAZON_EVENTSTREAM,

    models_list_envelope: None,
    model_object: None,
    claims: Some(claims),
    residual_claims: Some(residual_claims),
    residual_default: false,
    vendor_response_metadata: Some(vendor_response_metadata),

    list_models_fingerprint_headers: &[],
    static_headers: &[],
};

/// This dialect's registration (its one line is in `crate::codec::DIALECTS`).
pub(crate) const ENTRY: super::proto_codec::DialectEntry = super::proto_codec::DialectEntry {
    decl: &DECL,
    protocol,
    with_writer: |f| {
        let w = BedrockWriter::new();
        f(&w)
    },
    with_reader: |f| f(&BedrockReader),
    leaf: &handler::LEAF,
};

/// The two response headers a native Bedrock endpoint always emits (lowercase): the request id the
/// SDK surfaces via `*Output::request_id()`, and the error-type header it reads before the body
/// `__type`.
const HDR_AMZN_REQUEST_ID: &str = "x-amzn-requestid";
const HDR_AMZN_ERROR_TYPE: &str = "x-amzn-errortype";

/// Exception names used by both `error_kind_to_bedrock_type` and `bedrock_stream_exception_for`,
/// named once so they cannot drift.
const EXC_THROTTLING: &str = "ThrottlingException";
const EXC_VALIDATION: &str = "ValidationException";
const EXC_SERVICE_UNAVAILABLE: &str = "ServiceUnavailableException";
const EXC_INTERNAL_SERVER: &str = "InternalServerException";

/// The binary framing content-type of Converse streaming, for both the response `Content-Type` and
/// the egress `Accept` of a `ConverseStream` call.
const APPLICATION_VND_AMAZON_EVENTSTREAM: &str = "application/vnd.amazon.eventstream";

/// AWS's spelling of the "overloaded" error type in `__type` (`ServiceUnavailableException` maps
/// back to it).
const ERR_TYPE_OVERLOADED: &str = crate::codec::framework::ERR_TYPE_OVERLOADED;

/// The dialect's declared refusals (`refusals.json`): each row names the busbar refusal kinds it
/// answers, the exception and its HTTP status.
pub const REFUSALS_JSON: &str = include_str!("refusals.json");

/// The exception [`REFUSALS_JSON`] declares for `kind`, or `None` when no row lists it.
fn declared_refusal(kind: &str) -> Option<&'static str> {
    /// One `refusals` row, borrowed straight from the static table text (no copies, no leaks).
    #[derive(serde::Deserialize)]
    struct Row<'a> {
        #[serde(borrow)]
        kinds: Vec<&'a str>,
        exception: &'a str,
    }
    #[derive(serde::Deserialize, Default)]
    struct Doc<'a> {
        #[serde(borrow)]
        refusals: Vec<Row<'a>>,
    }
    static DOC: std::sync::OnceLock<Doc<'static>> = std::sync::OnceLock::new();
    DOC.get_or_init(|| serde_json::from_str(REFUSALS_JSON).unwrap_or_default())
        .refusals
        .iter()
        .find(|row| row.kinds.contains(&kind))
        .map(|row| row.exception)
}

/// Map busbar's generic error `kind` to the Bedrock Converse exception name in `__type`. The
/// Converse error model is a closed set (`AccessDeniedException`, `InternalServerException`,
/// `ModelErrorException`, `ModelNotReadyException`, `ModelTimeoutException`,
/// `ResourceNotFoundException`, `ServiceUnavailableException`, `ThrottlingException`,
/// `ValidationException`) plus `ServiceQuotaExceededException`, which an exhausted quota or budget
/// answers: it is not retryable, where AWS SDKs retry `ThrottlingException` with backoff.
pub fn error_kind_to_bedrock_type(kind: &str) -> &'static str {
    if let Some(exception) = declared_refusal(kind) {
        return exception;
    }
    match kind {
        ERR_TYPE_INVALID_REQUEST | "invalid_request" | "validation" | "bad_request" => {
            EXC_VALIDATION
        }
        ERR_TYPE_RATE_LIMIT | "rate_limit" | "too_many_requests" | "throttling" => EXC_THROTTLING,
        ERR_TYPE_AUTHENTICATION
        | ERR_TYPE_PERMISSION
        | keys::AUTH_WORD
        | "forbidden"
        | "unauthorized" => "AccessDeniedException",
        "not_found" | ERR_TYPE_NOT_FOUND | "model_not_found" => "ResourceNotFoundException",
        crate::codec::framework::KIND_TIMEOUT | "model_timeout" => "ModelTimeoutException",
        crate::codec::protocol::KIND_OVERLOADED
        | ERR_TYPE_OVERLOADED
        | "service_unavailable"
        | "unavailable" => EXC_SERVICE_UNAVAILABLE,
        crate::codec::protocol::KIND_API_ERROR
        | "internal_error"
        | crate::codec::framework::KIND_SERVER_ERROR => EXC_INTERNAL_SERVER,

        _ => EXC_VALIDATION,
    }
}

/// Mint a UUID-v4-shaped request id for the `x-amzn-RequestId` header, which a native response
/// always carries (success and error, stream and non-stream; its absence is a proxy tell).
pub fn synth_amzn_request_id(host: &dyn crate::codec::cells::CodecHost) -> Option<String> {
    let mut out = [0u8; AMZN_REQUEST_ID_LEN];
    write_amzn_request_id(host, &mut out).map(String::from)
}

/// Length of a hyphenated UUID: 32 lowercase hex digits and 4 hyphens.
const AMZN_REQUEST_ID_LEN: usize = 36;

/// Mint the request id of [`synth_amzn_request_id`] straight into `out` (no heap): 16 entropy bytes
/// with the v4 version and variant bits, as lowercase hex grouped 8-4-4-4-12.
fn write_amzn_request_id<'o>(
    host: &dyn crate::codec::cells::CodecHost,
    out: &'o mut [u8; AMZN_REQUEST_ID_LEN],
) -> Option<&'o str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut buf = [0u8; 16];
    if !host.fill_entropy(&mut buf) {
        return None;
    }

    buf[6] = (buf[6] & 0x0f) | 0x40;
    buf[8] = (buf[8] & 0x3f) | 0x80;

    let mut at = 0;
    for (i, b) in buf.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out[at] = b'-';
            at += 1;
        }
        out[at] = HEX[usize::from(b >> 4)];
        out[at + 1] = HEX[usize::from(b & 0x0f)];
        at += 2;
    }
    // Every byte written is ASCII, so this never fails.
    std::str::from_utf8(out).ok()
}

/// Attach `x-amzn-RequestId` and `x-amzn-errortype` (mirroring the body `__type` via
/// `error_kind_to_bedrock_type`) to an already-built error response, as a native one always
/// carries.
fn attach_bedrock_error_headers(
    host: &dyn crate::codec::cells::CodecHost,
    headers: &mut http::HeaderMap,
    kind: &str,
) {
    let mut id = [0u8; AMZN_REQUEST_ID_LEN];
    if let Some(id) = write_amzn_request_id(host, &mut id) {
        if let Ok(hv) = HeaderValue::from_str(id) {
            headers.insert(HeaderName::from_static(HDR_AMZN_REQUEST_ID), hv);
        }
    }
    let errortype = error_kind_to_bedrock_type(kind);
    if let Ok(hv) = HeaderValue::from_str(errortype) {
        headers.insert(HeaderName::from_static(HDR_AMZN_ERROR_TYPE), hv);
    }
}

/// Map a mid-stream `IrError` to the ConverseStream output-union member name the SDK decoder
/// recognizes, plus the message.
fn bedrock_stream_exception_for(err: &crate::codec::protocol::IrError) -> (&'static str, &str) {
    let exception_name = match err.class {
        StatusClass::RateLimit => EXC_THROTTLING,
        StatusClass::Overloaded => EXC_SERVICE_UNAVAILABLE,
        StatusClass::ClientError | StatusClass::ContextLength => EXC_VALIDATION,
        StatusClass::Timeout => "ModelStreamErrorException",
        StatusClass::Auth
        | StatusClass::Billing
        | StatusClass::ServerError
        | StatusClass::Network => EXC_INTERNAL_SERVER,
    };
    let message = err.provider_signal.as_deref().unwrap_or(exception_name);
    (exception_name, message)
}

/// `extra` key under which the reader stashes native Converse `cachePoint` blocks
/// (`{"cachePoint": {"type": "default"}}`) found inside `system` and each message's `content`.
///
/// `IrBlock` has no counterpart, so without the stash a same-protocol passthrough would drop them
/// and disable the caller's prompt caching. It is a Bedrock-native marker, so `extra` is right: it
/// survives a same-protocol round-trip and is cleared on the cross-protocol seam.
///
/// Each block's original absolute index in its native array is recorded so `write_request` splices
/// it back in place. Shape:
/// ```json
/// {
///   "system":   [ { "i": <usize>, "block": <cachePoint value> }, ... ],
///   "messages": [ { "m": <usize>, "i": <usize>, "block": <cachePoint value> }, ... ]
/// }
/// ```
/// The `__busbar` prefix avoids colliding with a real top-level key, and `write_request` consumes
/// it, so the sentinel never reaches the wire.
const CACHE_POINTS_SENTINEL: &str = "__busbar_bedrock_cache_points";

/// `extra` key under which the reader stashes native Converse `guardContent` blocks (inline
/// Guardrails markers, `{"guardContent": {"text": {"text", "qualifiers"}}}` or `{"image": ...}`)
/// found inside `system` and each message's `content`.
const GUARD_CONTENT_SENTINEL: &str = "__busbar_bedrock_guard_content";

/// `extra` key under which the reader stashes native Converse top-level `document` and `video`
const DOC_VIDEO_SENTINEL: &str = "__busbar_bedrock_doc_video";

/// ConverseStream event-type names, the discriminator on every stream frame (the `:event-type`
const ET_MESSAGE_START: &str = "messageStart";
const ET_CONTENT_BLOCK_START: &str = "contentBlockStart";
const ET_CONTENT_BLOCK_DELTA: &str = "contentBlockDelta";
const ET_CONTENT_BLOCK_STOP: &str = "contentBlockStop";
const ET_MESSAGE_STOP: &str = "messageStop";
pub(super) const ET_METADATA: &str = "metadata";

/// The `metadata`-frame `metrics` object and its `latencyMs`, the stream's end-to-end latency
/// (injected by `BedrockStreamFraming::inject_streaming_metrics`).
const FIELD_METRICS: &str = "metrics";
const FIELD_LATENCY_MS: &str = "latencyMs";

/// Source-spelling hint for `top_k`. Bedrock carries it in `additionalModelRequestFields` as
/// `top_k` or `topK` (some model families need the camelCase form).
const TOP_K_CAMEL_SENTINEL: &str = "__busbar_top_k_camel";

/// The Converse request content grammar (`codec::drops`): a union keyed by its kind member. A block
/// of any other kind (an inline `guardContent` marker) is named as dropped on a translate attempt.
const REQUEST_BLOCKS: &[crate::codec::drops::Blocks] = &[
    crate::codec::drops::Blocks {
        at: &["messages[]", "content[]"],
        tag: None,
        modelled: &[
            keys::TEXT,
            keys::IMAGE,
            keys::DOCUMENT,
            VIDEO,
            TOOL_USE_CAMEL,
            TOOL_RESULT,
            REASONING_CONTENT,
            CITATIONS_CONTENT,
            CACHE_POINT,
            SEARCH_RESULT_CAMEL,
        ],
        companions: &[],
    },
    crate::codec::drops::Blocks {
        at: &["system[]"],
        tag: None,
        modelled: &[keys::TEXT, CACHE_POINT],
        companions: &[],
    },
];

/// IR request members the reader carries by code from a path no map-file row names.
const REQUEST_CODE_NAMES: &[(&str, &str)] = &[
    (
        crate::codec::drops::name::RESPONSE_FORMAT,
        "outputConfig.textFormat",
    ),
    (crate::codec::drops::name::METADATA, FIELD_REQUEST_METADATA),
    (
        crate::codec::drops::name::TOP_K,
        "additionalModelRequestFields.top_k",
    ),
];

const RESPONSE_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["output", "message", "content[]"],
    tag: None,
    modelled: &[
        keys::TEXT,
        TOOL_USE_CAMEL,
        CITATIONS_CONTENT,
        REASONING_CONTENT,
        keys::IMAGE,
    ],
    companions: &[],
}];

/// What the Converse reader parks in `extra` beside the members its map file does not model.
const PARKED: &[crate::codec::drops::Parked] = &[
    crate::codec::drops::Parked {
        key: CACHE_POINTS_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: GUARD_CONTENT_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: DOC_VIDEO_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: TOP_K_CAMEL_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: FIELD_REQUEST_METADATA,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: INFERENCE_CONFIG,
        holds: crate::codec::drops::Holds::Members(&[MAX_TOKENS_CAMEL]),
    },
    crate::codec::drops::Parked {
        key: ADDITIONAL_MODEL_REQUEST_FIELDS,

        holds: crate::codec::drops::Holds::Members(&[TOP_K, TOP_K_CAMEL]),
    },
    crate::codec::drops::Parked {
        key: keys::TOOL_CONFIG,
        holds: crate::codec::drops::Holds::Members(&[keys::TOOLS, TOOL_CHOICE_CAMEL]),
    },
    crate::codec::drops::Parked {
        key: OUTPUT_CONFIG_CAMEL,
        holds: crate::codec::drops::Holds::Members(&[TEXT_FORMAT]),
    },
    crate::codec::drops::Parked {
        key: SERVICE_TIER_CAMEL,
        holds: crate::codec::drops::Holds::Members(&[]),
    },
];

/// What this dialect's answers carry beyond its map file's rows (drop walk, design F3 "Drops").
const RESPONSE_CODE: &[&str] = &["usage.cacheDetails"];
const STREAM_CODE: &[&str] = &[
    INTERNAL_SERVER_EXCEPTION,
    MODEL_STREAM_ERROR_EXCEPTION,
    SERVICE_UNAVAILABLE_EXCEPTION,
    THROTTLING_EXCEPTION,
    VALIDATION_EXCEPTION,
];

/// Answer paths inside a carried subtree that its code does not carry (where a coarse map row covers them).
const RESPONSE_DROPS: &[&str] = &[
    "output.message.content[].searchResult",
    "output.message.content[].toolAddition",
    "output.message.content[].toolRemoval",
    "output.message.content[].toolResult.content[].searchResult",
    "performanceConfig.latency",
    TRACE,
];
const STREAM_DROPS: &[&str] = &[
    "metadata.performanceConfig.latency",
    "metadata.trace.guardrail",
    "metadata.trace.promptRouter",
    "modelStreamErrorException.originalMessage",
    "modelStreamErrorException.originalStatusCode",
];

/// A retained value as the plane's tree: its text read as it lies, or a bridged tree converted.
#[cfg(test)]
fn plane_tree(value: &crate::codec::ir::IrJson) -> Value {
    match value.canon() {
        Some(canon) => crate::codec::json::parse::<Value>(canon.bytes()).unwrap_or_default(),
        None => legacy::to_contract(value.tree()).unwrap_or_default(),
    }
}

/// Member `key` of a retained object as the plane's tree.
#[cfg(test)]
fn plane_member(value: &crate::codec::ir::IrJson, key: &str) -> Option<Value> {
    match value.canon() {
        Some(canon) => canon
            .raw()
            .member(key)
            .and_then(|member| crate::codec::json::parse::<Value>(member.bytes()).ok()),
        None => value.tree().get(key).and_then(legacy::to_contract),
    }
}

/// Whether a retained object holds member `key`.
fn has_member(value: &crate::codec::ir::IrJson, key: &str) -> bool {
    match value.canon() {
        Some(canon) => canon.raw().member(key).is_some(),
        None => value.tree().get(key).is_some(),
    }
}

/// Member `key` of a retained object when it is a string, borrowed unless it spells an escape.
fn member_text<'a>(
    value: &'a crate::codec::ir::IrJson,
    key: &str,
) -> Option<std::borrow::Cow<'a, str>> {
    match value.canon() {
        Some(canon) => canon.raw().member(key).and_then(wire::Json::text),
        None => value
            .tree()
            .get(key)
            .and_then(|member| member.as_str())
            .map(std::borrow::Cow::Borrowed),
    }
}

/// Write a retained JSON value straight onto `out`.
fn write_ir_json_into(value: &crate::codec::ir::IrJson, out: &mut Vec<u8>) {
    match value.canon() {
        Some(canon) => out.extend_from_slice(canon.bytes()),
        None => crate::codec::json::write_into(out, value.tree()),
    }
}

/// Write a retained schema as a JSON string value straight onto `out`.
fn write_schema_str_into(
    schema: &crate::codec::ir::IrJson,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
) {
    match schema.canon() {
        Some(canon) => {
            wire::put_str(out, std::str::from_utf8(canon.bytes()).unwrap_or_default());
        }
        None => {
            let mark = scratch.len();
            legacy::write_into(scratch, schema.tree());
            wire::put_str(
                out,
                std::str::from_utf8(&scratch[mark..]).unwrap_or_default(),
            );
            scratch.truncate(mark);
        }
    }
}

/// Append `value` as JSON text, members in the order held and numbers as spelled. The text is
/// captured (`captured`) before the IR keeps it, which puts every object's members in name order.
fn write_json<'a, J: wire::Json<'a>>(out: &mut Vec<u8>, value: J) {
    use crate::codec::wire::Kind;
    match value.kind() {
        Kind::Null => wire::put_null(out),
        Kind::Bool => wire::put_bool(out, value.as_bool().unwrap_or(false)),
        Kind::String => wire::put_str(out, &value.text().unwrap_or_default()),
        Kind::Number => {
            value.lexeme(|spelled| out.extend_from_slice(spelled.as_bytes()));
        }
        Kind::Array => {
            out.push(b'[');
            let mut first = true;
            for element in value.elems() {
                if !first {
                    out.push(b',');
                }
                first = false;
                write_json(out, element);
            }
            out.push(b']');
        }
        Kind::Object => {
            out.push(b'{');
            let mut first = true;
            value.members(|key, member| {
                if !first {
                    out.push(b',');
                }
                first = false;
                wire::put_str(out, &key);
                out.push(b':');
                write_json(out, member);
            });
            out.push(b'}');
        }
    }
}

/// `text` (JSON, from [`write_json`]) as the IR keeps pass-through JSON; `null` when it is not a
/// document.
fn captured(text: &[u8], scratch: &mut wire::Scratch) -> crate::codec::ir::IrJson {
    wire::document(text)
        .ok()
        .and_then(|document| crate::codec::json::RawJson::capture(document, scratch))
        .map_or_else(
            crate::codec::ir::IrJson::default,
            crate::codec::ir::IrJson::from_raw,
        )
}

/// A retained JSON subtree in its final IR slot; request structure is read in place.
fn owned_json<'a, J: crate::codec::ir::JsonBridge<'a>>(value: J) -> crate::codec::ir::IrJson {
    value
        .capture_json(&mut wire::Scratch::default())
        .map_or_else(
            crate::codec::ir::IrJson::default,
            crate::codec::ir::IrJson::from_raw,
        )
}

/// `{"format": format, key: member}` (`{}` when the member is absent) for a vendor image source,
/// staged in the read's reused `scratch` text (cleared first, handed back after the capture).
fn vendor_json<'a, J: wire::Json<'a>>(
    format: &str,
    key: &str,
    member: Option<J>,
    scratch: &mut wire::Scratch,
) -> crate::codec::ir::IrJson {
    let mut text = std::mem::take(&mut scratch.text);
    text.clear();
    let mut object = wire::Obj::open(&mut text);
    object.str(keys::FORMAT, format);
    if let Some(out) = object.key(key) {
        match member {
            Some(member) => write_json(out, member),
            None => out.extend_from_slice(b"{}"),
        }
    }
    object.close();
    let kept = captured(&text, scratch);
    scratch.text = text;
    kept
}

/// Read a Converse `reasoningContent` block into an IR `Thinking`, or `None` when it carries
/// neither known member (a future union member is left undecoded, not mis-mapped).
fn read_bedrock_reasoning_block<'a, J: wire::Json<'a>>(
    reasoning: J,
) -> Option<crate::codec::ir::IrBlock> {
    if let Some(reasoning_text) = reasoning.member(REASONING_TEXT) {
        let text = reasoning_text
            .member(keys::TEXT)
            .and_then(wire::Json::string)
            .unwrap_or_default();

        let (signature, signature_origin) = crate::codec::ir::sig_envelope::read_carried_opt(
            reasoning_text
                .member(keys::SIGNATURE)
                .and_then(wire::Json::string),
            None,
        );
        return Some(crate::codec::ir::IrBlock::Thinking {
            text,
            signature,
            redacted: false,
            cache_control: None,
            kind: None,
            signature_origin,
        });
    }
    if let Some(redacted) = reasoning
        .member(REDACTED_CONTENT)
        .and_then(wire::Json::string)
    {
        return Some(crate::codec::ir::IrBlock::Thinking {
            text: redacted,
            signature: None,
            redacted: true,
            cache_control: None,
            kind: None,
            signature_origin: None,
        });
    }
    None
}

/// Write a `{"reasoningContent": ...}` block straight into `out` in member name order; inverse of
/// `read_bedrock_reasoning_block`.
fn write_bedrock_reasoning_block_into(
    text: &str,
    signature: Option<&str>,
    redacted: bool,
    out: &mut Vec<u8>,
) {
    let mut root = wire::Obj::open(out);
    if let Some(mut rc) = root.obj(REASONING_CONTENT) {
        if redacted {
            rc.str(REDACTED_CONTENT, text);
        } else if let Some(mut rt) = rc.obj(REASONING_TEXT) {
            if let Some(sig) = signature {
                rt.str(keys::SIGNATURE, sig);
            }
            rt.str(keys::TEXT, text);
            rt.close();
        }
        rc.close();
    }
    root.close();
}

/// Build a Converse `image` block body (`{ "format", "source": { … } }`) from an `IrImageSource`,
/// or `None` when it has no native form. Converse has only `source.bytes` (base64) and
/// `source.s3Location`, no arbitrary-URL source.
///   - `Base64` becomes `source.bytes`, the subtype mapped onto `ImageFormat` {png, jpeg, gif, webp}
///     (jpg is jpeg). Any other subtype is dropped on the one drop path, never relabelled (design F3).
///   - `Vendor { vendor: "bedrock", value }` re-emits `source.s3Location` (`uri`/`bucketOwner`).
///   - `Url(_)` and a foreign `Vendor` (e.g. a Responses `file_id`) are dropped with a warn rather
///     than emitted as a corrupt `bytes` block.
#[cfg(test)]
fn bedrock_image_block(source: &crate::codec::ir::IrImageSource) -> Option<Value> {
    match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            let s3_location =
                plane_member(value, S3_LOCATION).unwrap_or_else(|| Value::Object(Map::new()));
            let mut block = Map::new();
            if let Some(format_str) = member_text(value, keys::FORMAT).filter(|s| !s.is_empty()) {
                block.insert(keys::FORMAT.to_owned(), json!(format_str));
            }
            block.insert(
                keys::SOURCE.to_owned(),
                json!({ (S3_LOCATION): s3_location }),
            );
            Some(Value::from(block))
        }

        crate::codec::ir::IrImageSource::Url(_)
        | crate::codec::ir::IrImageSource::UrlWithMime { .. }
        | crate::codec::ir::IrImageSource::Vendor { .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::IMAGE,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping image with no Bedrock Converse projection (URL or foreign vendor ref)"
            );
            None
        }
        crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
            let Some(format_str) = crate::codec::ir::image_subtype_if_supported(media_type) else {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::IMAGE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_type = %media_type, ],
                    "dropping image block on Bedrock egress: media_type is not one of \
                     image/{{png,jpeg,gif,webp}}, Bedrock Converse's ImageFormat union"
                );
                return None;
            };
            Some(json!({
                (keys::FORMAT): format_str,
                (keys::SOURCE): { (keys::BYTES): data }
            }))
        }
    }
}

/// This dialect's name: the `vendor` tag on an [`crate::codec::ir::IrImageSource::Vendor`] it
/// produces (an `s3Location` source names an object in the caller's AWS account, meaningless elsewhere).
const VENDOR_NAME: &str = "bedrock";

/// A Converse `searchResult` block (`{source, title, content: [{text}], citations: {enabled}}`) to
/// the search-result slot (`IrBlock::search_result`), shared with Anthropic `search_result`.
fn read_bedrock_search_result<'a, J: crate::codec::ir::JsonBridge<'a>>(
    sr: J,
) -> crate::codec::ir::IrBlock {
    let source = sr
        .member(keys::SOURCE)
        .and_then(wire::Json::text)
        .unwrap_or_default();
    let title = sr
        .member(keys::TITLE)
        .and_then(wire::Json::text)
        .unwrap_or_default();
    let parts = sr
        .member(keys::CONTENT)
        .filter(|v| v.kind() == crate::codec::wire::Kind::Array)
        .into_iter()
        .flat_map(wire::Json::elems)
        .filter_map(|p| p.member(keys::TEXT).and_then(wire::Json::text));
    crate::codec::ir::IrBlock::search_result(
        source.as_ref(),
        title.as_ref(),
        parts,
        sr.member(keys::CITATIONS).map(owned_json),
        None,
    )
}

/// Write a Converse `{"searchResult": {...}}` block straight into `out` in member name order
/// (inverse of [`read_bedrock_search_result`]).
fn write_bedrock_search_result_into(
    sr: &crate::codec::ir::IrSearchResultParts<'_>,
    out: &mut Vec<u8>,
) {
    let mut root = wire::Obj::open(out);
    if let Some(mut obj) = root.obj(SEARCH_RESULT_CAMEL) {
        if let Some(cfg) = sr.citations_config {
            if let Some(slot) = obj.key(keys::CITATIONS) {
                write_ir_json_into(cfg, slot);
            }
        }
        if let Some(mut parts) = obj.arr(keys::CONTENT) {
            for text in sr.parts.iter() {
                let mut part = parts.obj();
                part.str(keys::TEXT, text);
                part.close();
            }
            parts.close();
        }
        obj.str(keys::SOURCE, sr.source);
        obj.str(keys::TITLE, sr.title);
        obj.close();
    }
    root.close();
}

/// Read a Converse `document` / `video` block body into an [`crate::codec::ir::IrBlock::Media`].
fn bedrock_media_block<'a, J: wire::Json<'a>>(
    kind: crate::codec::ir::IrMediaKind,
    value: J,
    scratch: &mut wire::Scratch,
) -> crate::codec::ir::IrBlock {
    let format = value
        .member(keys::FORMAT)
        .and_then(wire::Json::text)
        .unwrap_or_default();
    let name = value
        .member(keys::NAME)
        .and_then(wire::Json::string)
        .filter(|s| !s.is_empty());
    let source = value.member(keys::SOURCE);
    // The media type and the inline text's base64 are written straight into the IR's own fields.
    let ir_source = match source
        .and_then(|s| s.member(keys::BYTES))
        .and_then(wire::Json::string)
    {
        Some(bytes) => {
            let mut ir_source = crate::codec::ir::IrImageSource::Base64 {
                media_type: String::new(),
                data: bytes,
            };
            if let crate::codec::ir::IrImageSource::Base64 { media_type, .. } = &mut ir_source {
                push_media_type_for_format(kind, &format, media_type);
            }
            ir_source
        }

        None => {
            let mut text_source = crate::codec::ir::IrImageSource::Base64 {
                media_type: String::new(),
                data: String::new(),
            };
            let mut encoded = false;
            if let crate::codec::ir::IrImageSource::Base64 { media_type, data } = &mut text_source {
                encoded = encode_document_text(source, data);
                if encoded {
                    media_type.push_str(bedrock_text_media_type(&format));
                }
            }
            if encoded {
                text_source
            } else {
                crate::codec::ir::IrImageSource::Vendor {
                    vendor: VENDOR_NAME,
                    value: vendor_json(&format, keys::SOURCE, source, scratch),
                }
            }
        }
    };

    let (citations, context) = if kind == crate::codec::ir::IrMediaKind::Document {
        (
            value
                .member(keys::CITATIONS)
                .and_then(|c| c.member(keys::ENABLED))
                .and_then(|e| e.as_bool()),
            value.member(keys::CONTEXT).and_then(wire::Json::string),
        )
    } else {
        (None, None)
    };
    crate::codec::ir::IrBlock::Media {
        kind,
        source: ir_source,
        name,
        cache_control: None,
        citations,
        context,
    }
}

/// Inline text of a `DocumentSource` that carries text, not bytes (`text`, or `content[]` `{text}`
/// joined by line breaks), base64-encoded straight onto `data`, the joined text never copied out.
/// `false`, `data` untouched, when the source carries no text.
fn encode_document_text<'a, J: wire::Json<'a>>(source: Option<J>, data: &mut String) -> bool {
    use base64::Engine as _;
    use std::io::Write as _;
    let Some(source) = source else {
        return false;
    };
    if let Some(t) = source.member(keys::TEXT).and_then(wire::Json::text) {
        base64::engine::general_purpose::STANDARD.encode_string(t.as_bytes(), data);
        return true;
    }
    let Some(content) = source
        .member(keys::CONTENT)
        .filter(|v| v.kind() == crate::codec::wire::Kind::Array)
    else {
        return false;
    };
    let mut parts = content
        .elems()
        .filter_map(|p| p.member(keys::TEXT).and_then(wire::Json::text));
    let Some(first) = parts.next() else {
        return false;
    };
    // One base64 stream over the parts and their separators: the same text as the joined copy.
    let mut encoder = base64::write::EncoderStringWriter::from_consumer(
        data,
        &base64::engine::general_purpose::STANDARD,
    );
    let _ = encoder.write_all(first.as_bytes());
    for part in parts {
        let _ = encoder.write_all(b"\n");
        let _ = encoder.write_all(part.as_bytes());
    }
    encoder.into_inner();
    true
}

/// Mime type of a text document source: the format's own text type (`md`, `csv`, `html`, `txt`),
/// else `text/plain`.
fn bedrock_text_media_type(format: &str) -> &'static str {
    // Only the document table names a `text/` type; every other arm of
    // [`push_media_type_for_format`] is non-text, so it falls back to `text/plain`.
    let mut buf = [0u8; LOWER_TOKEN_MAX];
    let token = ascii_lower_in(format, &mut buf).unwrap_or("");
    crate::codec::dialect::media_type(&[crate::codec::dialect::DOCUMENT_MEDIA_TYPES], token)
        .filter(|m| m.starts_with("text/"))
        .unwrap_or(keys::TEXT_PLAIN)
}

/// Room for the longest token a format or mime match below compares against (the 65-byte
/// spreadsheet mime type). A longer input matches no arm, exactly as its lowercased copy would not.
const LOWER_TOKEN_MAX: usize = 96;

/// `s` ASCII-lowercased into `buf` (what `to_ascii_lowercase` returns), or `None` when it is longer
/// than `buf` and so cannot equal any token it is matched against.
fn ascii_lower_in<'b>(s: &str, buf: &'b mut [u8; LOWER_TOKEN_MAX]) -> Option<&'b str> {
    let out = buf.get_mut(..s.len())?;
    out.copy_from_slice(s.as_bytes());
    out.make_ascii_lowercase();
    // ASCII lowercasing keeps UTF-8 valid, so this never fails.
    std::str::from_utf8(out).ok()
}

/// Displays `s` ASCII-lowercased: the same text as `s.to_ascii_lowercase()`, without the copy.
struct AsciiLower<'a>(&'a str);

impl std::fmt::Display for AsciiLower<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write as _;
        self.0
            .chars()
            .try_for_each(|c| f.write_char(c.to_ascii_lowercase()))
    }
}

/// `haystack.to_ascii_lowercase().contains(needle)` for a lowercase ASCII `needle`, without the copy.
fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Converse's bare container token (`pdf`, `csv`, `mp4`) to a mime type. Unknown tokens fall back to
/// the kind's generic type rather than inventing `application/<token>`. Written onto the end of
/// `out` (the IR's own `media_type`).
fn push_media_type_for_format(kind: crate::codec::ir::IrMediaKind, format: &str, out: &mut String) {
    let mut buf = [0u8; LOWER_TOKEN_MAX];
    let token = ascii_lower_in(format, &mut buf).unwrap_or("");
    if let Some(m) =
        crate::codec::dialect::media_type(&[crate::codec::dialect::DOCUMENT_MEDIA_TYPES], token)
    {
        out.push_str(m);
        return;
    }
    match token {
        DOC => out.push_str(APPLICATION_MSWORD),
        DOCX => {
            out.push_str(APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_WORDPROCESSINGML_DOCUMENT)
        }
        XLS => out.push_str(APPLICATION_VND_MS_EXCEL),
        XLSX => out.push_str(APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_SPREADSHEETML_SHEET),
        FORMAT_MP4 | MOV | WEBM | FLV | MPEG | MPG | WMV | MKV => {
            out.push_str("video/");
            out.push_str(format);
        }
        THREE_GP => out.push_str("video/3gpp"),
        _ => out.push_str(match kind {
            crate::codec::ir::IrMediaKind::Document => "application/octet-stream",
            crate::codec::ir::IrMediaKind::Audio => "audio/mpeg",
            crate::codec::ir::IrMediaKind::Video => "video/mp4",
        }),
    }
}

/// Write an [`crate::codec::ir::IrBlock::Media`] as its Converse `document`/`video` content block
/// straight into `out`, returning `true` when emitted.
fn write_bedrock_media_content_block_into(
    kind: crate::codec::ir::IrMediaKind,
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
    citations: Option<bool>,
    context: Option<&str>,
    out: &mut Vec<u8>,
) -> bool {
    let (wire_key, format) = match kind {
        crate::codec::ir::IrMediaKind::Document => match bedrock_document_format(source) {
            Some(f) => (keys::DOCUMENT, f),
            None => return false,
        },
        crate::codec::ir::IrMediaKind::Video => match bedrock_video_format(source) {
            Some(f) => (VIDEO, f),
            None => return false,
        },
        crate::codec::ir::IrMediaKind::Audio => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::AUDIO,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping audio attachment on Bedrock egress: Converse has `document` and `video` \
                 content blocks and NO audio block, so there is no native slot; the block is NOT \
                 emitted"
            );
            return false;
        }
    };
    enum WireSource<'a> {
        Bytes(&'a str),
        Vendor(&'a crate::codec::ir::IrJson),
    }
    let wire_source = match source {
        crate::codec::ir::IrImageSource::Base64 { data, .. } => WireSource::Bytes(data),
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            WireSource::Vendor(value)
        }
        crate::codec::ir::IrImageSource::Url(_)
        | crate::codec::ir::IrImageSource::UrlWithMime { .. }
        | crate::codec::ir::IrImageSource::Vendor { .. } => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::block(kind.as_str()),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_kind = kind.as_str(),],
                "dropping attachment on Bedrock egress: Converse has no arbitrary-URL source and \
                 cannot resolve a foreign vendor file handle; the block is NOT emitted"
            );
            return false;
        }
    };
    let format = match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value }
            if *vendor == VENDOR_NAME && has_member(value, keys::SOURCE) =>
        {
            member_text(value, keys::FORMAT)
                .filter(|format| !format.is_empty())
                .unwrap_or(std::borrow::Cow::Borrowed(format))
        }
        _ => std::borrow::Cow::Borrowed(format),
    };
    let doc_name = if kind == crate::codec::ir::IrMediaKind::Document {
        let usable = name.filter(|name| {
            let mut whitespace = false;
            !name.is_empty()
                && name.chars().count() <= 200
                && name.chars().all(|ch| {
                    let repeated_whitespace = whitespace && ch.is_ascii_whitespace();
                    whitespace = ch.is_ascii_whitespace();
                    !repeated_whitespace
                        && (ch.is_ascii_alphanumeric()
                            || ch.is_ascii_whitespace()
                            || matches!(ch, '-' | '(' | ')' | '[' | ']'))
                })
        });
        if name.is_some() && usable.is_none() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::block(kind.as_str()),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "replacing an unrepresentable Bedrock document name with the existing neutral attachment label"
            );
        }
        Some(usable.unwrap_or("attachment"))
    } else {
        if name.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::member("name"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "dropping video attachment name on Bedrock egress: VideoBlock carries only format and source"
            );
        }
        if citations.is_some() || context.is_some() {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::DOCUMENT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_kind = kind.as_str(),],
                "dropping attachment citations/context on Bedrock egress: Converse carries them on a \
                 document block only"
            );
        }
        None
    };

    let mut root = wire::Obj::open(out);
    if let Some(mut block) = root.obj(wire_key) {
        if kind == crate::codec::ir::IrMediaKind::Document {
            if let Some(enabled) = citations {
                if let Some(mut c) = block.obj(keys::CITATIONS) {
                    c.bool(keys::ENABLED, enabled);
                    c.close();
                }
            }
            if let Some(c) = context {
                block.str(keys::CONTEXT, c);
            }
        }
        block.str(keys::FORMAT, &format);
        if let Some(doc_name) = doc_name {
            block.str(keys::NAME, doc_name);
        }
        if let Some(slot) = block.key(keys::SOURCE) {
            match wire_source {
                WireSource::Bytes(data) => {
                    let mut s = wire::Obj::open(slot);
                    s.str(keys::BYTES, data);
                    s.close();
                }
                WireSource::Vendor(value) => match value.canon() {
                    Some(canon) => match canon.raw().member(keys::SOURCE) {
                        Some(member) => slot.extend_from_slice(member.bytes()),
                        None => slot.extend_from_slice(canon.bytes()),
                    },
                    None => match value.tree().get(keys::SOURCE) {
                        Some(member) => crate::codec::json::write_into(slot, member),
                        None => crate::codec::json::write_into(slot, value.tree()),
                    },
                },
            }
        }
        block.close();
    }
    root.close();
    true
}

#[cfg(test)]
fn bedrock_media_content_block(
    kind: crate::codec::ir::IrMediaKind,
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
    citations: Option<bool>,
    context: Option<&str>,
) -> Option<Value> {
    let mut out = Vec::new();
    if !write_bedrock_media_content_block_into(kind, source, name, citations, context, &mut out) {
        return None;
    }
    crate::codec::json::parse::<Value>(&out).ok()
}

/// Mime type to Converse's closed `DocumentFormat` union, or `None` (drop with a warn).
fn bedrock_document_format(source: &crate::codec::ir::IrImageSource) -> Option<&'static str> {
    let crate::codec::ir::IrImageSource::Base64 { media_type, .. } = source else {
        return Some(PDF);
    };
    let mut buf = [0u8; LOWER_TOKEN_MAX];
    let f = match ascii_lower_in(crate::codec::ir::media_type_essence(media_type), &mut buf)
        .unwrap_or("")
    {
        "application/pdf" => PDF,
        "text/csv" => "csv",
        keys::TEXT_PLAIN => "txt",
        "text/markdown" | "text/x-markdown" => "md",
        "text/html" => "html",
        APPLICATION_MSWORD => DOC,
        APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_WORDPROCESSINGML_DOCUMENT => DOCX,
        APPLICATION_VND_MS_EXCEL => XLS,
        APPLICATION_VND_OPENXMLFORMATS_OFFICEDOCUMENT_SPREADSHEETML_SHEET => XLSX,
        _ => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::DOCUMENT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_type = %AsciiLower(media_type), ],
                "dropping document attachment on Bedrock egress: the mime type is not a member of \
                 Converse's DocumentFormat union {{pdf,csv,doc,docx,xls,xlsx,html,txt,md}} and AWS \
                 rejects anything else; the block is NOT emitted");
            return None;
        }
    };
    Some(f)
}

/// Mime type to Converse's closed `VideoFormat` union, or `None` (drop with a warn).
fn bedrock_video_format(source: &crate::codec::ir::IrImageSource) -> Option<&'static str> {
    let crate::codec::ir::IrImageSource::Base64 { media_type, .. } = source else {
        return Some(FORMAT_MP4);
    };
    let mut buf = [0u8; LOWER_TOKEN_MAX];
    let subtype = ascii_lower_in(crate::codec::ir::media_type_essence(media_type), &mut buf)
        .and_then(|m| m.strip_prefix("video/"));
    let f = match subtype {
        Some(FORMAT_MP4) => FORMAT_MP4,
        Some("quicktime") | Some(MOV) => MOV,
        Some(WEBM) => WEBM,
        Some("x-flv") | Some(FLV) => FLV,
        Some(MPEG) | Some(MPG) => MPEG,
        Some("x-ms-wmv") | Some(WMV) => WMV,
        Some("x-matroska") | Some(MKV) => MKV,
        Some("3gpp") => THREE_GP,
        _ => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::VIDEO,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [media_type = %media_type, ],
                "dropping video attachment on Bedrock egress: the mime type is not a member of \
                 Converse's VideoFormat union; the block is NOT emitted");
            return None;
        }
    };
    Some(f)
}

/// Write a Converse prompt-cache marker (`{"cachePoint": {"ttl"?: ..., "type": "default"}}`)
/// straight into `out` in member name order.
fn write_bedrock_cache_point_into(cc: &crate::codec::ir::CacheControl, out: &mut Vec<u8>) {
    let mut root = wire::Obj::open(out);
    if let Some(mut point) = root.obj(CACHE_POINT) {
        if let Some(ttl) = cc.ttl {
            point.str(TTL, ttl.as_str());
        }
        point.str(keys::TYPE, "default");
        point.close();
    }
    root.close();
}

fn read_bedrock_cache_point<'a, J: wire::Json<'a>>(point: J) -> crate::codec::ir::CacheControl {
    crate::codec::ir::CacheControl {
        kind: crate::codec::ir::CacheKind::Ephemeral,
        ttl: point
            .member(TTL)
            .and_then(wire::Json::text)
            .as_deref()
            .and_then(crate::codec::ir::CacheTtl::from_wire),
    }
}

/// Read `outputConfig.textFormat` (`{type: "json_schema", structure: {jsonSchema: {schema, name,
/// description}}}`) into [`crate::codec::ir::IrResponseFormat`] (BED-08).
fn read_bedrock_response_format<'a, J: wire::Json<'a>>(
    body: J,
) -> Option<crate::codec::ir::IrResponseFormat> {
    let tf = body.member(OUTPUT_CONFIG_CAMEL)?.member(TEXT_FORMAT)?;
    if !tf
        .member(keys::TYPE)
        .is_some_and(|t| t.text_is(keys::JSON_SCHEMA))
    {
        return None;
    }
    let js = tf.member(STRUCTURE)?.member(JSON_SCHEMA_CAMEL)?;
    let schema = crate::codec::ir::IrJson::parse(js.member(keys::SCHEMA)?.text()?.as_bytes())?;
    Some(crate::codec::ir::IrResponseFormat {
        json: true,
        schema: Some(schema),
        name: js.member(keys::NAME).and_then(wire::Json::string),
        strict: None,
        description: js.member(keys::DESCRIPTION).and_then(wire::Json::string),
    })
}

/// Project [`crate::codec::ir::IrResponseFormat`] into `outputConfig.textFormat` (BED-08), or
/// `None`: `OutputFormat.type` is `json_schema` only, so schema-less JSON and plain text have no form.
fn bedrock_text_format_representable(rf: &crate::codec::ir::IrResponseFormat) -> bool {
    rf.json && rf.schema.is_some()
}

fn write_bedrock_text_format_into(
    rf: &crate::codec::ir::IrResponseFormat,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
) -> bool {
    if !rf.json {
        return false;
    }
    let Some(schema) = rf.schema.as_ref() else {
        return false;
    };
    let mut root = wire::Obj::open(out);
    if let Some(mut structure) = root.obj(STRUCTURE) {
        if let Some(mut js) = structure.obj(JSON_SCHEMA_CAMEL) {
            if let Some(d) = rf.description.as_deref().filter(|s| !s.is_empty()) {
                js.str(keys::DESCRIPTION, d);
            }
            if let Some(n) = rf.name.as_deref().filter(|s| !s.is_empty()) {
                js.str(keys::NAME, n);
            }
            if let Some(slot) = js.key(keys::SCHEMA) {
                write_schema_str_into(schema, slot, scratch);
            }
            js.close();
        }
        structure.close();
    }
    root.str(keys::TYPE, keys::JSON_SCHEMA);
    root.close();
    true
}

/// Set `cache_control` on the last block of an IR content vector from a following `cachePoint`, so
/// the boundary survives cross-protocol (the positional `CACHE_POINTS_SENTINEL` stash is cleared on
/// the seam).
fn set_preceding_block_cache_control(
    blocks: &mut [crate::codec::ir::IrBlock],
    marker: crate::codec::ir::CacheControl,
) {
    if let Some(last) = blocks.last_mut() {
        match last {
            crate::codec::ir::IrBlock::Text { cache_control, .. }
            | crate::codec::ir::IrBlock::ToolUse { cache_control, .. }
            | crate::codec::ir::IrBlock::ToolResult { cache_control, .. }
            | crate::codec::ir::IrBlock::Thinking { cache_control, .. }
            | crate::codec::ir::IrBlock::Image { cache_control, .. }
            | crate::codec::ir::IrBlock::Media { cache_control, .. } => {
                *cache_control = Some(marker);
            }

            crate::codec::ir::IrBlock::Json(_)
            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
        }
    }
}

/// Splice captured `cachePoint` blocks back into a written content array at the original absolute
/// positions, reconstructing the native ordering on a same-protocol passthrough.
/// `entries` (`{ "i", "block" }` records, in stash order: several stashes chain) are spliced in
/// place, in the array itself.
#[cfg(test)]
fn splice_cache_points<'v>(
    arr: &mut busbar_plugin_sdk::json::Array,
    entries: impl IntoIterator<Item = &'v Value>,
) {
    // Keyed by `(index, arrival order)`: ordered by index at insertion, ties in stash order.
    let mut pending: std::collections::BTreeMap<(usize, usize), Value> =
        std::collections::BTreeMap::new();
    for entry in entries {
        let Some(idx) = entry.get(keys::I).and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(block) = entry.get(keys::BLOCK) else {
            continue;
        };
        let seq = pending.len();
        pending.insert((idx as usize, seq), block.clone());
    }
    // Each block goes where an insertion at its index (clamped to the end) puts it, in order:
    // a later block at a duplicate index lands before the earlier one.
    for ((idx, _), block) in pending {
        let at = idx.min(arr.len());
        arr.insert(at, block);
    }
}

/// Read a Converse `image` block into an `IrBlock::Image`, or `None` when it has no usable source.
fn read_bedrock_image_block<'a, J: wire::Json<'a>>(
    image: J,
    scratch: &mut wire::Scratch,
) -> Option<crate::codec::ir::IrBlock> {
    let format_str = image
        .member(keys::FORMAT)
        .and_then(wire::Json::text)
        .unwrap_or_default();
    let source = image.member(keys::SOURCE);

    if let Some(bytes) = source
        .and_then(|s| s.member(keys::BYTES))
        .and_then(wire::Json::string)
    {
        let mut block = crate::codec::ir::IrBlock::Image {
            source: crate::codec::ir::IrImageSource::Base64 {
                media_type: String::new(),
                data: bytes,
            },
            cache_control: None,
            detail: None,
        };
        // The media type is written straight into the IR's own field.
        if let crate::codec::ir::IrBlock::Image {
            source: crate::codec::ir::IrImageSource::Base64 { media_type, .. },
            ..
        } = &mut block
        {
            media_type.push_str("image/");
            media_type.push_str(&format_str);
        }
        return Some(block);
    }

    if let Some(s3_location) = source.and_then(|s| s.member(S3_LOCATION)) {
        if s3_location.kind() == crate::codec::wire::Kind::Object {
            return Some(crate::codec::ir::IrBlock::Image {
                source: crate::codec::ir::IrImageSource::Vendor {
                    vendor: VENDOR_NAME,
                    value: vendor_json(&format_str, S3_LOCATION, Some(s3_location), scratch),
                },
                cache_control: None,
                detail: None,
            });
        }
    }

    None
}

/// A `guardContent` block's content (BED-02): `{text: {text, qualifiers}}` is prompt text and
/// `{image: {format, source}}` a prompt image.
fn guard_content_block<'a, J: wire::Json<'a>>(
    guard: J,
    scratch: &mut wire::Scratch,
) -> Option<crate::codec::ir::IrBlock> {
    if let Some(t) = guard
        .member(keys::TEXT)
        .and_then(|t| t.member(keys::TEXT))
        .and_then(wire::Json::string)
    {
        return Some(crate::codec::ir::IrBlock::text(t));
    }
    guard
        .member(keys::IMAGE)
        .and_then(|image| read_bedrock_image_block(image, scratch))
}

/// IR indices of the blocks the reader modelled out of a stashed wire block (the `b` member of a
/// `guardContent` / `document` / `video` record), for one message (`Some(m)`) or `system` (`None`).
fn stashed_ir_indices<'a>(
    stashes: impl IntoIterator<Item = Option<&'a [Value]>>,
    msg: Option<usize>,
) -> std::collections::BTreeSet<usize> {
    let mut indices = std::collections::BTreeSet::new();
    indices.extend(
        stashes
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                msg.is_none_or(|m| e.get(keys::M).and_then(|v| v.as_u64()) == Some(m as u64))
            })
            .filter_map(|e| e.get(B).and_then(|v| v.as_u64()))
            .map(|b| b as usize),
    );
    indices
}

/// Normalize Converse `toolConfig.toolChoice` into the IR union: `{"auto":{}}` to `Auto`,
/// `{"any":{}}` to `Required`, `{"tool":{"name":"X"}}` to `Tool{name:"X"}`.
fn read_bedrock_tool_choice<'a, J: wire::Json<'a>>(
    tool_config: Option<J>,
) -> Option<crate::codec::ir::IrToolChoice> {
    let tc = tool_config?
        .member(TOOL_CHOICE_CAMEL)
        .filter(|t| t.kind() == crate::codec::wire::Kind::Object)?;
    if tc.member(keys::AUTO).is_some() {
        Some(crate::codec::ir::IrToolChoice::Auto)
    } else if tc.member(keys::ANY).is_some() {
        Some(crate::codec::ir::IrToolChoice::Required)
    } else if let Some(tool) = tc.member(keys::TOOL) {
        tool.member(keys::NAME)
            .and_then(wire::Json::string)
            .map(|name| crate::codec::ir::IrToolChoice::Tool { name })
    } else {
        None
    }
}

/// Emit the IR tool-choice union in Bedrock's `toolChoice` shape. `IrToolChoice::None` gives
/// `None` (Converse has no "don't call a tool", so `toolChoice` is omitted).
/// Write a Converse `toolChoice` object straight into `out` (returning `false` for `None`).
fn write_bedrock_tool_choice_into(tc: &crate::codec::ir::IrToolChoice, out: &mut Vec<u8>) -> bool {
    match tc {
        crate::codec::ir::IrToolChoice::Auto => {
            let mut obj = wire::Obj::open(out);
            if let Some(inner) = obj.obj(keys::AUTO) {
                inner.close();
            }
            obj.close();
            true
        }
        crate::codec::ir::IrToolChoice::Required => {
            let mut obj = wire::Obj::open(out);
            if let Some(inner) = obj.obj(keys::ANY) {
                inner.close();
            }
            obj.close();
            true
        }
        crate::codec::ir::IrToolChoice::Tool { name } => {
            crate::codec::plane_warn!(
                "emitting toolChoice.tool (force a SPECIFIC tool) on Bedrock egress: this directive \
                 is documented Anthropic-Claude-only on Converse and Bedrock model families that are \
                 not Claude will reject it; the writer has no way to know which model this request \
                 targets"
            );
            let mut obj = wire::Obj::open(out);
            if let Some(mut inner) = obj.obj(keys::TOOL) {
                inner.str(keys::NAME, name);
                inner.close();
            }
            obj.close();
            true
        }
        crate::codec::ir::IrToolChoice::None => false,
    }
}

/// Bedrock stopReason to canonical IR stop reason.
fn stop_reason_map(ward: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match ward {
        keys::END_TURN => S::EndTurn,
        keys::TOOL_USE => S::ToolUse,
        keys::MAX_TOKENS => S::MaxTokens,
        keys::STOP_SEQUENCE => S::StopSequence,

        CONTENT_FILTERED | "guardrail_intervened" => S::Safety,

        STOP_MODEL_CONTEXT_WINDOW_EXCEEDED => S::MaxTokens,

        _ => S::Other,
    }
}

/// Whether a Bedrock model id names a Claude model (`anthropic.` / `claude`, covering bare ids,
/// inference profiles and ARNs).
fn bedrock_model_is_claude(model: &str) -> bool {
    contains_ignore_ascii_case(model, "anthropic.") || contains_ignore_ascii_case(model, "claude")
}

/// Which family minted the reasoning signatures of a conversation addressed to `model` (IR-18).
fn bedrock_signature_origin(model: Option<&str>) -> Option<crate::codec::ir::IrSignatureOrigin> {
    let model = model?;
    if bedrock_model_is_claude(model) {
        return Some(crate::codec::ir::IrSignatureOrigin::Anthropic);
    }
    // Matched case-insensitively in place, as on the ASCII-lowercased id.
    let id = model.rsplit('/').next().unwrap_or(model);
    let mut parts = id.split('.');
    let first = parts.next().unwrap_or("");
    let is_region = ["us", "eu", "apac", "global", "us-gov", "jp", "au", "ca"]
        .iter()
        .any(|region| first.eq_ignore_ascii_case(region));
    let provider = if is_region { parts.next() } else { Some(first) }?;
    let names_provider = parts.next().is_some_and(|rest| !rest.is_empty())
        && !provider.is_empty()
        && provider.bytes().all(|b| b.is_ascii_alphanumeric());
    names_provider.then_some(crate::codec::ir::IrSignatureOrigin::BedrockOther)
}

/// Converse `requestMetadata` (string to string) to the typed [`crate::codec::ir::IrRequest::metadata`]
/// (IR-03).
fn read_bedrock_request_metadata<'a, J: wire::Json<'a>>(
    body: J,
    slot: &mut Option<Vec<(String, String)>>,
) {
    let Some(metadata) = body.member(FIELD_REQUEST_METADATA) else {
        return;
    };
    if metadata.kind() != crate::codec::wire::Kind::Object {
        return;
    }
    // Fill the final pairs in tree order, replacing the last duplicate even when it is not text.
    let mut staged: Vec<(String, Option<String>)> = Vec::new();
    metadata.members(|key, value| {
        let position = staged.binary_search_by(|(name, _)| name.as_str().cmp(key.as_ref()));
        match (position, value.string()) {
            (Ok(index), value) => staged[index].1 = value,
            (Err(index), Some(value)) => {
                // The key is copied once, straight into its staged pair.
                staged.insert(index, (String::new(), Some(value)));
                staged[index].0.push_str(&key);
            }
            (Err(_), None) => {}
        }
    });
    slot.insert(Vec::new()).extend(
        staged
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?))),
    );
}

/// Converse's request-metadata member.
const FIELD_REQUEST_METADATA: &str = "requestMetadata";
/// Converse caps `requestMetadata` at 16 entries.
const REQUEST_METADATA_MAX_ENTRIES: usize = 16;

/// Whether `s` fits a Converse `requestMetadata` key/value: `min..=256` characters from
/// `[a-zA-Z0-9\s:_@$#=/+,-.]` (the service model's pattern).
fn bedrock_request_metadata_fits(s: &str, min: usize) -> bool {
    let n = s.chars().count();
    (min..=256).contains(&n)
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || c.is_ascii_whitespace() || ":_@$#=/+,-.".contains(c)
        })
}

/// The typed [`crate::codec::ir::IrRequest::metadata`] to `requestMetadata` (IR-03). An entry
/// Converse would reject (pattern, length, or past the 16-entry cap) is dropped with a warn and the
/// rest kept, so one bad entry does not cost a 400.
/// Collect accepted Converse `requestMetadata` pairs (at most 16 entries, validated keys/values,
/// emitting the seam's drop warnings) in sorted key order.
fn filter_bedrock_request_metadata<'a>(
    pairs: &'a [(String, String)],
) -> std::collections::BTreeMap<&'a str, &'a str> {
    let mut out: std::collections::BTreeMap<&'a str, &'a str> = std::collections::BTreeMap::new();
    for (k, v) in pairs {
        if !bedrock_request_metadata_fits(k, 1) || !bedrock_request_metadata_fits(v, 0) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::METADATA,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [key = %k, ],
                "dropping a metadata entry on Bedrock egress: Converse requestMetadata keys and \
                 values are at most 256 characters of [a-zA-Z0-9 whitespace :_@$#=/+,-.]"
            );
            continue;
        }
        if out.len() == REQUEST_METADATA_MAX_ENTRIES && !out.contains_key(k.as_str()) {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::METADATA,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [key = %k, ],
                "dropping a metadata entry on Bedrock egress: Converse requestMetadata holds at \
                 most 16 entries"
            );
            continue;
        }
        out.insert(k.as_str(), v.as_str());
    }
    out
}

/// The refinement a stopReason states beyond its coarse IR reason (IR-16, BED-10):
fn stop_detail_map(ward: &str) -> Option<crate::codec::ir::IrStopDetail> {
    (ward == STOP_MODEL_CONTEXT_WINDOW_EXCEEDED)
        .then_some(crate::codec::ir::IrStopDetail::ContextWindowExceeded)
}

/// Converse's `model_context_window_exceeded` stopReason (IR-16, BED-10).
const STOP_MODEL_CONTEXT_WINDOW_EXCEEDED: &str = "model_context_window_exceeded";

/// Canonical IR stop reason (plus its [`crate::codec::ir::IrStopDetail`]) to Bedrock stopReason. A
/// context-window detail is written as `model_context_window_exceeded` (IR-16, BED-10); every
/// other detail has no Converse spelling, so the coarse reason is written.
fn stop_reason_reverse_detailed(
    canonical: crate::codec::ir::IrStopReason,
    detail: Option<&crate::codec::ir::IrStopDetail>,
) -> &'static str {
    match detail {
        Some(crate::codec::ir::IrStopDetail::ContextWindowExceeded) => {
            STOP_MODEL_CONTEXT_WINDOW_EXCEEDED
        }
        _ => stop_reason_reverse(canonical),
    }
}

/// Canonical IR stop reason to Bedrock stopReason (inverse of `stop_reason_map`).
fn stop_reason_reverse(canonical: crate::codec::ir::IrStopReason) -> &'static str {
    use crate::codec::ir::IrStopReason as S;
    match canonical {
        S::EndTurn => keys::END_TURN,
        S::ToolUse => keys::TOOL_USE,
        S::MaxTokens => keys::MAX_TOKENS,
        S::StopSequence => keys::STOP_SEQUENCE,
        S::Safety => CONTENT_FILTERED,

        S::Refusal => CONTENT_FILTERED,

        S::Error | S::PauseTurn | S::Other => keys::END_TURN,
    }
}

/// Bedrock's usage counts, as data. The cache write is `cacheWriteInputTokens` (Anthropic's
/// creation) and the read `cacheReadInputTokens`; both are optional on the wire, so absent maps to
/// `None`, not `Some(0)`.
const USAGE: &[UsageCount] = &[
    (CountSlot::Input, CountRead::Zero(&[INPUT_TOKENS_CAMEL])),
    (CountSlot::Output, CountRead::Zero(&[OUTPUT_TOKENS_CAMEL])),
    (
        CountSlot::CacheWrite,
        CountRead::Opt(&[CACHE_WRITE_INPUT_TOKENS]),
    ),
    (
        CountSlot::CacheRead,
        CountRead::Opt(&[CACHE_READ_INPUT_TOKENS]),
    ),
    (
        CountSlot::CacheWrite5m,
        CountRead::ListSum {
            list: &[CACHE_DETAILS],
            key: TTL,
            value: CACHE_TTL_5M,
            count: INPUT_TOKENS_CAMEL,
        },
    ),
    (
        CountSlot::CacheWrite1h,
        CountRead::ListSum {
            list: &[CACHE_DETAILS],
            key: TTL,
            value: CACHE_TTL_1H,
            count: INPUT_TOKENS_CAMEL,
        },
    ),
];

/// Identity [`read_bedrock_usage`] checks `usage.totalTokens` against
/// ([`crate::codec::ir::UsageIdentityNote::identity`]).
const BEDROCK_USAGE_IDENTITY: &str = "bedrock.usage";

/// A Converse `usage` object (`None` when absent) to IR usage through [`USAGE`].
fn read_bedrock_usage<'a, J: wire::Json<'a>>(
    usage_obj: Option<J>,
) -> Result<crate::codec::ir::IrUsage, IrError> {
    let mut ir = crate::codec::usage_count::read_usage(VENDOR_NAME, usage_obj, USAGE)?;

    ir.detail.usage_identity_note = crate::codec::usage_count::stated_total_note_if(
        VENDOR_NAME,
        BEDROCK_USAGE_IDENTITY,
        usage_obj.and_then(|u| u.member(TOTAL_TOKENS_CAMEL)),
        &mut ir,
        !crate::codec::usage_count::refused_any(usage_obj, USAGE),
    );
    Ok(ir)
}

/// Members of a Converse `TokenUsage`: a `usage` object naming none of them is not the turn's
/// token usage (a guardrail's `invocationMetrics.usage` names policy units).
const TOKEN_USAGE_MEMBERS: &[&str] = &[
    INPUT_TOKENS_CAMEL,
    OUTPUT_TOKENS_CAMEL,
    TOTAL_TOKENS_CAMEL,
    CACHE_READ_INPUT_TOKENS,
    CACHE_WRITE_INPUT_TOKENS,
];

/// `trace.guardrail` members, as the Converse service model spells them.
const GUARDRAIL: &str = "guardrail";
const GUARDRAIL_INPUT_ASSESSMENT: &str = "inputAssessment";
const GUARDRAIL_OUTPUT_ASSESSMENTS: &str = "outputAssessments";
const GUARDRAIL_INVOCATION_METRICS: &str = "invocationMetrics";

/// Each assessment a guardrail trace holds, input then output, as the trace spells them.
fn each_assessment<'a, J: wire::Json<'a>>(guardrail: J, mut each: impl FnMut(J)) {
    if let Some(input) = guardrail
        .member(GUARDRAIL_INPUT_ASSESSMENT)
        .filter(|m| m.kind() == crate::codec::wire::Kind::Object)
    {
        input.tree_members(|_, assessment| each(assessment));
    }
    if let Some(output) = guardrail
        .member(GUARDRAIL_OUTPUT_ASSESSMENTS)
        .filter(|m| m.kind() == crate::codec::wire::Kind::Object)
    {
        output.tree_members(|_, assessments| {
            for assessment in assessments.elems() {
                each(assessment);
            }
        });
    }
}

/// Read every guardrail policy-unit count a turn reports, by the open class each is ledgered under.
fn guardrail_units<'a, J: wire::Json<'a>>(
    holder: J,
) -> Result<busbar_plugin_sdk::billing::TokenUsage, IrError> {
    guardrail_trace_units(holder.member(TRACE))
}

/// [`guardrail_units`] of a turn's `trace` member (`None`: the turn has none).
fn guardrail_trace_units<'a, J: wire::Json<'a>>(
    trace: Option<J>,
) -> Result<busbar_plugin_sdk::billing::TokenUsage, IrError> {
    let mut units = busbar_plugin_sdk::billing::TokenUsage {
        exact_counts: Some(Default::default()),
        ..Default::default()
    };
    let Some(guardrail) = trace.and_then(|t| t.member(GUARDRAIL)) else {
        return Ok(units);
    };
    each_assessment(guardrail, |assessment| {
        if let Some(usage) = assessment
            .member(GUARDRAIL_INVOCATION_METRICS)
            .and_then(|m| m.member(keys::USAGE))
        {
            add_guardrail_usage(&mut units, usage);
        }
    });
    Ok(units)
}

/// Fold one guardrail assessment's `invocationMetrics.usage` into `units`.
fn add_guardrail_usage<'a, J: wire::Json<'a>>(
    units: &mut busbar_plugin_sdk::billing::TokenUsage,
    usage: J,
) {
    for &(count, class) in crate::codec::ir::open_class::GUARDRAIL_COUNT_CLASSES {
        match crate::codec::usage_count::exact_count_opt(Some(usage), count) {
            Ok(Some(n)) => {
                let exact = units
                    .exact_counts
                    .as_mut()
                    .expect("exact guardrail carrier");
                // The class is summed in the store's own map, keyed once by the usage module.
                if !crate::codec::usage_count::add_exact_count(exact, class, n) {
                    units
                        .refused_counts
                        .push(crate::codec::cold::refusal(format_args!(
                            "guardrail count {class} exceeds the store range"
                        )));
                }
                if let Some(whole) = usage
                    .member(count)
                    .and_then(crate::codec::usage_count::read_count_u64)
                {
                    crate::codec::ir::open_class::add(&mut units.open_units, class, whole);
                }
            }
            Ok(None) => {}
            Err(unreadable) => {
                crate::codec::usage_count::refused_count(VENDOR_NAME, &unreadable);
                // Reuse the owned spelling for the final refusal, preserving Display's exact text.
                let mut reason = unreadable.spelling;
                let prefix = "usage field `";
                let separator = "` is present but is not a count: ";
                reason.reserve(prefix.len() + unreadable.field.len() + separator.len());
                reason.insert_str(0, separator);
                reason.insert_str(0, unreadable.field);
                reason.insert_str(0, prefix);
                units.refused_counts.push(reason);
            }
        }
    }
}

fn apply_guardrail_usage(
    usage: &mut crate::codec::ir::IrUsage,
    units: busbar_plugin_sdk::billing::TokenUsage,
) {
    usage.detail.open_units = units.open_units;
    usage
        .detail
        .exact_counts
        .get_or_insert_with(Default::default)
        .extend(units.exact_counts.unwrap_or_default());
    usage.detail.refused_counts.extend(units.refused_counts);
}

/// The tier that served a Converse answer (`serviceTier.type`), written straight into
/// `IrUsageDetail::service_tier` (`tier`); left as it was when the answer names no known tier.
fn read_served_tier<'a, J: wire::Json<'a>>(answer: J, tier: &mut Option<String>) {
    let Some(text) = answer
        .member(SERVICE_TIER_CAMEL)
        .and_then(|t| t.member(keys::TYPE))
        .and_then(wire::Json::text)
    else {
        return;
    };
    if let Some(word) = crate::codec::carry::word_in(map::WORDS_SERVICE_TIER, &text) {
        tier.insert(String::new()).push_str(word);
    }
}

/// The `CacheTTL` enum's values, as the service model spells them.
const CACHE_TTL_5M: &str = "5m";
const CACHE_TTL_1H: &str = "1h";

/// Upper bound on the upstream-controlled ConverseStream `contentBlockIndex` at every stream read
/// site.
const MAX_CONTENT_BLOCK_INDEX: u64 = 1023;

/// Read the required, bounded stream block identity.
fn read_content_block_index<'a, J: wire::Json<'a>>(data: J) -> Option<usize> {
    let index = data.member(CONTENT_BLOCK_INDEX)?.as_u64()?;
    (index <= MAX_CONTENT_BLOCK_INDEX).then_some(index as usize)
}

#[derive(Clone)]
pub struct BedrockReader;

/// A translated ConverseStream writes `messageStop` on the first terminal delta and writes
/// `metadata` at clean EOF, after the translator has folded any trailing usage updates.
#[derive(Default)]
enum BedrockStreamFraming {
    #[default]
    Streaming,
    Stopped,
    Finished,
}

/// `data` (one JSON object) with its `metrics.latencyMs` stated, written onto `out`: `false` (nothing
/// written) when the far end stated an integer one or `data` is not an object, so the caller sends
/// `data` as it is. Every other member is kept where it lies; `metrics` is written in key order.
pub(crate) fn write_latency_over(data: &[u8], elapsed_ms: Option<u64>, out: &mut Vec<u8>) -> bool {
    let Some(kept) = latency_kept(data) else {
        return false;
    };
    write_latency(&kept, elapsed_ms, out);
    true
}

/// As [`write_latency_over`], over the object already written at `out[start..]`: rewritten there,
/// in place, when it gains the latency, else left as it lies.
fn write_latency_in_place(out: &mut Vec<u8>, start: usize, elapsed_ms: Option<u64>) {
    if let Some(kept) = latency_kept(&out[start..]) {
        out.truncate(start);
        write_latency(&kept, elapsed_ms, out);
    }
}

/// `data` kept for a latency write: `None` when the far end stated an integer `metrics.latencyMs`
/// or `data` is not an object.
fn latency_kept(data: &[u8]) -> Option<crate::codec::json::RawJson> {
    let frame = wire::document(data).ok()?;
    if !frame.is_object()
        || frame
            .member(FIELD_METRICS)
            .and_then(|m| m.member(FIELD_LATENCY_MS))
            .is_some_and(|ms| ms.as_u64().is_some() || ms.as_i64().is_some())
    {
        return None;
    }
    crate::codec::json::RawJson::capture(frame, &mut wire::Scratch::default())
}

/// `kept` with its `metrics.latencyMs` stated, written onto `out`.
fn write_latency(kept: &crate::codec::json::RawJson, elapsed_ms: Option<u64>, out: &mut Vec<u8>) {
    let mut object =
        wire::Obj::open_over(out, kept.canon(), &[FIELD_METRICS], wire::Clash::FixedWins);
    if let Some(mut metrics) = object.obj(FIELD_METRICS) {
        metrics.u64(FIELD_LATENCY_MS, elapsed_ms.unwrap_or(0));
        metrics.close();
    }
    object.close();
}

impl super::proto_codec::StreamFraming for BedrockStreamFraming {
    fn folds_terminal_usage(&self) -> bool {
        false
    }

    fn abort_exception_type(&self) -> Option<&'static str> {
        Some(EXC_INTERNAL_SERVER)
    }

    /// The `metadata` frame carries the upstream's integer `metrics.latencyMs`, else the stream's
    /// own measure: the frame's other members are copied as written.
    fn edit_frame_bytes(
        &mut self,
        event_type: &str,
        data: &[u8],
        elapsed_ms: Option<u64>,
        out: &mut Vec<u8>,
        _trailing: &mut Vec<u8>,
    ) -> bool {
        event_type == ET_METADATA && write_latency_over(data, elapsed_ms, out)
    }

    fn emit_message_delta(&mut self, has_stop_reason: bool) -> bool {
        if !has_stop_reason || !matches!(self, Self::Streaming) {
            return false;
        }
        *self = Self::Stopped;
        true
    }

    fn on_finish(&mut self, usage: Option<&crate::codec::ir::IrUsage>) -> Option<IrStreamEvent> {
        if !matches!(self, Self::Stopped) {
            return None;
        }
        *self = Self::Finished;
        Some(IrStreamEvent::MessageDelta {
            stop_reason: None,
            stop_sequence: None,
            usage: usage.cloned().unwrap_or_default(),
            stop_detail: None,
        })
    }
}

/// Tracks blocks that appeared on the wire and still owe a `contentBlockStop`.
/// Tools open with `contentBlockStart`. Text and reasoning open on their first emitted delta.
#[derive(Clone)]
pub struct BedrockWriter {
    stream: StreamCell<BedrockStream>,
}

#[derive(Clone)]
struct BedrockStream {
    open_block_indices: std::collections::BTreeSet<usize>,
    block_indices: crate::codec::proto_codec::EmittedBlockIndices,
}

/// Test-only value-namespace constructor for [`BedrockWriter`]: a `const` and a struct may
/// share a name, so test sites keep writing the bare `BedrockWriter` literal. Production
/// builds each writer with [`BedrockWriter::new`].
#[cfg(test)]
#[allow(non_upper_case_globals)]
#[allow(clippy::declare_interior_mutable_const)]
pub const BedrockWriter: BedrockWriter = BedrockWriter::new();

impl BedrockWriter {
    /// A fresh writer with its own empty per-stream state; production builds one per resolution.
    pub const fn new() -> Self {
        BedrockWriter {
            stream: StreamCell::new(BedrockStream {
                open_block_indices: std::collections::BTreeSet::new(),
                block_indices: crate::codec::proto_codec::EmittedBlockIndices::new(),
            }),
        }
    }
}

impl Default for BedrockWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BedrockWriter {
    fn begin_stream(&self) {
        let mut stream = self.stream.lock();
        if stream.block_indices.begin() {
            stream.open_block_indices.clear();
        }
    }

    fn finish_stream(&self) {
        self.stream.lock().block_indices.finish();
    }

    fn wire_index(&self, index: usize) -> usize {
        self.stream.lock().block_indices.wire(index)
    }

    /// Record the explicit start of a tool block and assign its wire index.
    fn mark_block_open(&self, index: usize) -> usize {
        let mut stream = self.stream.lock();
        stream.open_block_indices.insert(index);
        stream.block_indices.open(index)
    }

    /// Reuse the wire index of a closed block for late citations without reopening the block.
    fn implicit_block_index(&self, index: usize) -> usize {
        let mut stream = self.stream.lock();
        if let Some(wire) = stream.block_indices.mapped(index) {
            return wire;
        }
        stream.open_block_indices.insert(index);
        stream.block_indices.open(index)
    }

    /// True and forget `index` if the block was opened (its `BlockStop` must emit
    /// `contentBlockStop`); false if never opened (e.g. `Image`), then `BlockStop` emits nothing.
    fn take_block_open(&self, index: usize) -> bool {
        self.stream.lock().open_block_indices.remove(&index)
    }
}

/// Wrap one non-stream `IrResponse` into a ConverseStream binary `eventstream`, written onto `out`.
pub fn bedrock_response_to_eventstream_into(
    _host: &dyn crate::codec::cells::CodecHost,
    ir: &crate::codec::ir::IrResponse,
    elapsed_ms: Option<u64>,
    out: &mut Vec<u8>,
) {
    use crate::codec::ir::IrBlock;
    if ir.audio.is_some() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("choices[].message.audio"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping native Chat audio on Bedrock stream synthesis: no native output-audio member"
        );
    }
    write_stream_frame(ET_MESSAGE_START, out, |obj| {
        obj.str(keys::ROLE, keys::ASSISTANT);
    });
    let mut index = 0usize;
    let mut has_tool = false;
    for (source_index, block) in ir.content.iter().enumerate() {
        let _origin = crate::codec::drops::block_scope(ir.block_origins.response.get(source_index));
        match block {
            IrBlock::Text {
                text, citations, ..
            } => {
                write_stream_delta(index, out, |delta| delta.str(keys::TEXT, text));
                for citation in citations {
                    // Shared projection retains citation validation and drop diagnostics.
                    if let Some(citation) = self::citations::Citation::project(citation) {
                        write_stream_delta(index, out, |delta| {
                            if let Some(out) = delta.key(keys::CITATION) {
                                citation.write(out);
                            }
                        });
                    } else {
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::TEXT,
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "dropping a streamed citation on a bedrock egress: it carried no \
                             title, url, quoted text or resolvable character location, so there \
                             is no populated member for the Converse `citation` delta union"
                        );
                    }
                }
            }
            IrBlock::ToolUse {
                id, name, input, ..
            } => {
                has_tool = true;
                write_stream_frame(ET_CONTENT_BLOCK_START, out, |obj| {
                    obj.u64(CONTENT_BLOCK_INDEX, index as u64);
                    if let Some(mut start) = obj.obj(keys::START) {
                        if let Some(mut tool) = start.obj(TOOL_USE_CAMEL) {
                            tool.str(keys::NAME, name);
                            tool.str(TOOL_USE_ID, id);
                            tool.close();
                        }
                        start.close();
                    }
                });
                write_stream_delta(index, out, |delta| {
                    if let Some(mut tool) = delta.obj(TOOL_USE_CAMEL) {
                        crate::codec::dialect::write_tool_arguments(&mut tool, keys::INPUT, input);
                        tool.close();
                    }
                });
            }
            IrBlock::Thinking {
                text,
                signature,
                redacted,
                ..
            } => {
                write_stream_delta(index, out, |delta| {
                    if let Some(mut reasoning) = delta.obj(REASONING_CONTENT) {
                        reasoning.str(
                            if *redacted {
                                REDACTED_CONTENT
                            } else {
                                keys::TEXT
                            },
                            text,
                        );
                        reasoning.close();
                    }
                });
                if !redacted {
                    if let Some(signature) = signature {
                        write_stream_delta(index, out, |delta| {
                            if let Some(mut reasoning) = delta.obj(REASONING_CONTENT) {
                                reasoning.str(keys::SIGNATURE, signature);
                                reasoning.close();
                            }
                        });
                    }
                }
            }
            block @ (IrBlock::ToolResult { .. }
            | IrBlock::Image { .. }
            | IrBlock::Media { .. }
            | IrBlock::Json(_)
            | IrBlock::HostedToolRecord { .. }) => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::block(block.kind_name()),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping an answer block on Bedrock stream synthesis: no native delta member"
                );
                continue;
            }
        }
        write_stream_frame(ET_CONTENT_BLOCK_STOP, out, |obj| {
            obj.u64(CONTENT_BLOCK_INDEX, index as u64);
        });
        index += 1;
    }
    let default_stop_reason = if has_tool {
        crate::codec::ir::IrStopReason::ToolUse
    } else {
        crate::codec::ir::IrStopReason::EndTurn
    };
    write_stream_frame(ET_MESSAGE_STOP, out, |obj| {
        obj.str(
            STOP_REASON,
            stop_reason_reverse_detailed(
                ir.stop_reason.unwrap_or(default_stop_reason),
                ir.stop_detail.as_ref(),
            ),
        );
    });
    write_stream_frame(ET_METADATA, out, |obj| {
        if let Some(mut metrics) = obj.obj(FIELD_METRICS) {
            metrics.u64(FIELD_LATENCY_MS, elapsed_ms.unwrap_or(0));
            metrics.close();
        }
        write_stream_usage(obj, &ir.usage);
    });
}

/// [`bedrock_response_to_eventstream_into`] as bytes of their own.
#[cfg(test)]
pub fn bedrock_response_to_eventstream(
    host: &dyn crate::codec::cells::CodecHost,
    ir: &crate::codec::ir::IrResponse,
    elapsed_ms: Option<u64>,
) -> Vec<u8> {
    let mut out = Vec::new();
    bedrock_response_to_eventstream_into(host, ir, elapsed_ms, &mut out);
    out
}

/// Write a projected payload directly after its eventstream headers in the operation output.
fn write_stream_frame(
    event_type: &str,
    out: &mut Vec<u8>,
    payload: impl FnOnce(&mut crate::codec::wire::Obj<'_, '_>),
) {
    crate::codec::eventstream::write_frame(event_type, out, |out| {
        let mut obj = crate::codec::wire::Obj::open(out);
        payload(&mut obj);
        obj.close();
        true
    });
}

/// A borrowed delta and its dense wire index, written in the tree writer's key order.
fn write_stream_delta(
    index: usize,
    out: &mut Vec<u8>,
    payload: impl FnOnce(&mut crate::codec::wire::Obj<'_, '_>),
) {
    write_stream_frame(ET_CONTENT_BLOCK_DELTA, out, |obj| {
        obj.u64(CONTENT_BLOCK_INDEX, index as u64);
        if let Some(mut delta) = obj.obj(keys::DELTA) {
            payload(&mut delta);
            delta.close();
        }
    });
}

/// Metadata's borrowed served tier and exact usage. Counts use the IR's authoritative exact
/// projections, including null refusals and exact cache classes.
fn write_stream_usage(
    obj: &mut crate::codec::wire::Obj<'_, '_>,
    usage: &crate::codec::ir::IrUsage,
) {
    if let Some(word) = usage
        .detail
        .service_tier
        .as_deref()
        .and_then(|tier| crate::codec::carry::word_out(map::WORDS_SERVICE_TIER, tier))
    {
        if let Some(mut tier) = obj.obj(SERVICE_TIER_CAMEL) {
            tier.str(keys::TYPE, word);
            tier.close();
        }
    }
    if let Some(mut fields) = obj.obj(keys::USAGE) {
        if usage.detail.cache_creation_1h_input_tokens.is_some()
            || usage.detail.cache_creation_5m_input_tokens.is_some()
        {
            if let Some(mut details) = fields.arr(CACHE_DETAILS) {
                for (count, ttl) in [
                    (usage.detail.cache_creation_1h_input_tokens, CACHE_TTL_1H),
                    (usage.detail.cache_creation_5m_input_tokens, CACHE_TTL_5M),
                ] {
                    if let Some(count) = count {
                        let mut detail = details.obj();
                        detail.u64(INPUT_TOKENS_CAMEL, count);
                        detail.str(TTL, ttl);
                        detail.close();
                    }
                }
                details.close();
            }
        }
        for (class, key, whole) in [
            (
                "cache_read",
                CACHE_READ_INPUT_TOKENS,
                usage.cache_read_input_tokens,
            ),
            (
                "cache_write",
                CACHE_WRITE_INPUT_TOKENS,
                usage.cache_creation_input_tokens,
            ),
        ] {
            if let Some(exact) = usage
                .detail
                .exact_counts
                .as_ref()
                .and_then(|counts| counts.get(class))
            {
                fields.num(key, crate::codec::wire::NumOut::Count(*exact));
            } else if let Some(whole) = whole {
                fields.num(key, usage.wire_count_out(class, whole));
            }
        }
        fields.num(
            INPUT_TOKENS_CAMEL,
            usage.wire_count_out("input", usage.input_tokens),
        );
        fields.num(
            OUTPUT_TOKENS_CAMEL,
            usage.wire_count_out("output", usage.output_tokens),
        );
        fields.num(
            TOTAL_TOKENS_CAMEL,
            usage.wire_total_out(
                &["input", "output", "cache_read", "cache_write"],
                usage
                    .input_tokens
                    .saturating_add(usage.output_tokens)
                    .saturating_add(usage.cache_read_input_tokens.unwrap_or(0))
                    .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0)),
            ),
        );
        fields.close();
    }
}

#[cfg(test)]
#[path = "tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/field_carry_tests.rs"]
mod field_carry_tests;

#[cfg(test)]
#[path = "tests/usage_census_tests.rs"]
mod usage_census_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_tests.rs"]
mod ir_mapping_tests;

#[cfg(test)]
#[path = "tests/tool_result_s3_format_tests.rs"]
mod tool_result_s3_format_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_structured_tests.rs"]
mod ir_mapping_structured_tests;

/// IR mapping: the typed IR slots and lane capabilities (BED-10, IR-03/10/11/12/18, IR-09, LaneCaps).
#[cfg(test)]
#[path = "tests/ir_slot_wiring_tests.rs"]
mod ir_slot_wiring_tests;

#[cfg(test)]
#[path = "tests/ir_round3_tests.rs"]
mod ir_round3_tests;

#[cfg(test)]
#[path = "tests/df_map_audit_tests.rs"]
mod df_map_audit_tests;

const CONTENT_POLICY: &str = "contentPolicy";
const FILTERS: &str = "filters";
const DETECTED: &str = "detected";
const ACTION: &str = "action";
const ACTION_BLOCKED: &str = "BLOCKED";

/// A guardrail trace's content-policy filters to IR safety verdicts: one per filter that
/// `detected` or blocked, `type` as the category.
fn read_guardrail_verdicts<'a, J: wire::Json<'a>>(
    trace: Option<J>,
) -> Vec<crate::codec::ir::IrSafetyVerdict> {
    let mut verdicts = Vec::new();
    let Some(guardrail) = trace.and_then(|t| t.member(GUARDRAIL)) else {
        return verdicts;
    };
    each_assessment(guardrail, |assessment| {
        let Some(filters) = assessment
            .member(CONTENT_POLICY)
            .and_then(|c| c.member(FILTERS))
        else {
            return;
        };
        for filter in filters.elems() {
            let blocked = filter
                .member(ACTION)
                .is_some_and(|a| a.text_is(ACTION_BLOCKED));
            let detected = filter
                .member(DETECTED)
                .and_then(|d| d.as_bool())
                .unwrap_or(blocked);
            if !(detected || blocked) {
                continue;
            }
            let Some(category) = filter.member(keys::TYPE).and_then(wire::Json::string) else {
                continue;
            };
            verdicts.push(crate::codec::ir::IrSafetyVerdict {
                category,
                flagged: true,
                blocked,
            });
        }
    });
    verdicts
}

/// The search-result slot: Converse `searchResult` <-> Anthropic `search_result`.
#[cfg(test)]
#[path = "tests/search_result_slot_tests.rs"]
mod search_result_slot_tests;

#[cfg(test)]
#[path = "tests/identity_projection_regressions.rs"]
mod identity_projection_regressions;

#[cfg(test)]
#[path = "tests/audit_fidelity_tests.rs"]
mod audit_fidelity_tests;

#[cfg(test)]
#[path = "tests/audit_malformed_response_tests.rs"]
mod audit_malformed_response_tests;

#[cfg(test)]
#[path = "tests/audit_performance_tests.rs"]
mod audit_performance_tests;

/// A tree the converted writers built (the plane's), as the serde tree the tests' literals are written in:
/// the same document, so every assertion keeps its expected value (a bridge, #13 F4 deletes it).
#[cfg(test)]
fn ser(value: &Value) -> serde_json::Value {
    legacy::from_contract(value).expect("the tree bridges")
}

#[cfg(test)]
#[path = "tests/egress_depth_bound_tests.rs"]
mod egress_depth_bound_tests;
