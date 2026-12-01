// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Anthropic (Messages API) dialect: this file is the declaration, `reader.rs` is wire to IR,
//! `writer.rs` is IR to wire, `handler.rs` names the operations it serves, and `tests/` holds its
//! own tests.

pub(super) const ACCOUNT_RATE_LIMIT_PREFIX: &str = "anthropic-ratelimit-";

pub mod handler;
mod projection;
mod provider;
pub(super) mod routes;
#[rustfmt::skip]
#[path = "map.gen.rs"]
mod map;
mod reader;
mod writer;

mod auth;
mod blocks;
mod citations;
mod ids;
mod slots;
mod usage;
use crate::codec::dialect::ir_parse_error;
use crate::codec::json::{legacy, Map, Value};
use crate::codec::keys;
use blocks::*;
use busbar_plugin_sdk::json::{json, JsonContainerTrait, JsonValueMutTrait, JsonValueTrait};
use citations::*;
#[cfg(test)]
pub use ids::request_id_from_entropy;
pub use ids::synth_anthropic_request_id;
use ids::*;
use slots::*;
use usage::*;

#[cfg(test)]
use crate::codec::ir::IrUsage;
use crate::codec::ir::{IrBlockMeta, IrDelta, IrStreamEvent};
use crate::codec::protocol::*;
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::upstream::StatusClass;
use http::StatusCode;

use super::proto_codec::*;
use crate::codec::egress_prep::LaneCaps;

/// Build this dialect's wire codec (a fresh instance per resolution).
pub fn protocol() -> Protocol {
    Protocol::new(VENDOR_NAME, AnthropicReader, AnthropicWriter::new())
}

/// A native Anthropic stream emits `event: ping` right after `message_start`; a translated stream
/// never did, which is a fingerprintable proxy tell.
const ANTHROPIC_PING_SSE_FRAME: &[u8] = b"event: ping\ndata: {\"type\":\"ping\"}\n\n";

/// Anthropic's `GET /v1/models` envelope: `model` objects in a single complete page
/// (`data`, `has_more: false`, `first_id`, `last_id`).
fn models_list_envelope(names: &[&str], out: &mut Vec<u8>) {
    crate::codec::json::legacy::write_into(out, &models_list_tree(names));
}

/// The envelope [`models_list_envelope`] writes, as the shared tree.
fn models_list_tree(names: &[&str]) -> serde_json::Value {
    let data: Vec<serde_json::Value> = names.iter().map(|id| model_object(id)).collect();
    serde_json::json!({
        (keys::DATA): data,
        "has_more": false,
        "first_id": names.first(),
        "last_id": names.last(),
    })
}

/// Metadata for a caller-visible, callable local catalog alias, shared by list and retrieve.
/// The SDK's bf5a883f ModelInfo schema defines `active` as the default lifecycle. These aliases
/// are configured for use and have no local deprecation/retirement schedule. This describes the
/// alias, not an upstream provider's model lifecycle; unknown provider metadata stays null.
fn model_object(id: &str) -> serde_json::Value {
    serde_json::json!({
        (keys::TYPE): keys::MODEL,
        (keys::ID): id,
        "display_name": id,
        "created_at": "1970-01-01T00:00:00Z",
        "capabilities": null,
        "max_input_tokens": null,
        "max_tokens": null,
        "lifecycle": "active",
        "deprecated_at": null,
        "retires_at": null,
        "line": null
    })
}

/// Router detection: the `anthropic-version`/`anthropic-beta` headers (2), the `x-api-key`
fn claims(
    h: crate::codec::protocol::HeadFields<'_>,
    path: &str,
) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::framework::head_field;
    use crate::codec::protocol::ClaimStrength;
    if head_field(h, HDR_ANTHROPIC_VERSION).is_some() || head_field(h, "anthropic-beta").is_some() {
        return Some(ClaimStrength(2));
    }
    if head_field(h, HDR_X_API_KEY).is_some() {
        return Some(ClaimStrength(4));
    }
    if path.contains("/v1/messages") {
        return Some(ClaimStrength(11));
    }
    None
}

/// Headerless detection: a `/v1/messages` path (exact or model-prefixed) names Anthropic (40).
fn residual_claims(path: &str) -> Option<crate::codec::protocol::ClaimStrength> {
    if path == "/v1/messages" || path.ends_with("/v1/messages") {
        return Some(crate::codec::protocol::ClaimStrength(40));
    }
    None
}

pub const DECL: ProtocolDecl = ProtocolDecl {
    provider: &provider::PROVIDER,
    projection: crate::codec::ir::projection::Projection {
        block: projection::block_text,
        ..crate::codec::ir::projection::MESSAGES
    },
    name: VENDOR_NAME,
    codec: dialect_codec!(VENDOR_NAME),
    handler: Some(&handler::AnthropicRequestHandler),
    verbs: &[crate::sdk::operation::OpVerb::CHAT, handler::COUNT_TOKENS],
    #[cfg(test)]
    head_keys: super::proto_codec::LLM_CHAT_HEAD_KEYS,
    streaming_content_type: Some(crate::codec::protocol::TEXT_EVENT_STREAM),
    array_stream_shim_key: None,

    native_tool_id_prefix: Some("toolu_"),
    stream_usage_requires_opt_in: false,
    requires_max_tokens: true,
    #[cfg(test)]
    stop_sequence_cap: None,
    cache_markers_model_gated: false,
    fills_thought_signature: false,
    frame_after_message_start: Some(ANTHROPIC_PING_SSE_FRAME),
    max_cache_control_breakpoints: Some(4),
    #[cfg(test)]
    quota_exceeded_status: http::StatusCode::TOO_MANY_REQUESTS.as_u16(),
    ingress_is_eventstream: false,
    emits_sse_done_terminator: false,
    max_citations_per_delta: Some(1),

    egress_user_agent: "Anthropic/Python 0.39.0",
    has_model_in_url: false,
    auth_failure_status_and_kind: (
        http::StatusCode::UNAUTHORIZED.as_u16(),
        crate::codec::protocol::ERR_TYPE_AUTHENTICATION,
    ),
    ingress_relayed_response_header_names: &[HDR_REQUEST_ID],
    auth_failure_message: "invalid x-api-key",
    has_native_path_not_found: false,
    egress_stream_accept: crate::codec::protocol::TEXT_EVENT_STREAM,
    models_list_envelope: Some(models_list_envelope),
    model_object: Some(model_object),
    claims: Some(claims),
    residual_claims: Some(residual_claims),
    residual_default: false,
    vendor_response_metadata: None,

    list_models_fingerprint_headers: &[HDR_ANTHROPIC_VERSION, "anthropic-beta", HDR_X_API_KEY],

    static_headers: &[(HDR_ANTHROPIC_VERSION, ANTHROPIC_API_VERSION)],
};

/// This dialect's registration (listed in `crate::codec::DIALECTS`).
pub(crate) const ENTRY: super::proto_codec::DialectEntry = super::proto_codec::DialectEntry {
    decl: &DECL,
    protocol,
    with_writer: |f| {
        let w = AnthropicWriter::new();
        f(&w)
    },
    with_reader: |f| f(&AnthropicReader),
    leaf: &crate::codec::leaf_codec::LeafCodecs::NONE,
};

/// Value of the required `anthropic-version` request header.
const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Mixed-case base62 alphabet, uppercase-first, matching a native Anthropic id token (`01` plus a
/// mixed-case alphanumeric token, not lowercase hex).
const ANTHROPIC_NATIVE_ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// The response header a native Anthropic endpoint always carries (the SDK reads it into
/// `request_id`).
const HDR_REQUEST_ID: &str = "request-id";

/// Width of a synthesized id's token after the `01` marker (a native `msg_`/`req_` id is
/// prefix + `01` + 24 mixed-case base62 chars); matching length and alphabet keeps it
/// indistinguishable from a native one.
const SYNTH_ID_TOKEN_LEN: usize = 24;

/// SSE event-type strings emitted in the `event:` header of each native Anthropic stream frame.
const EVT_MESSAGE_START: &str = "message_start";
const EVT_CONTENT_BLOCK_START: &str = "content_block_start";
const EVT_CONTENT_BLOCK_DELTA: &str = "content_block_delta";
const EVT_CONTENT_BLOCK_STOP: &str = "content_block_stop";
const EVT_MESSAGE_DELTA: &str = "message_delta";
const EVT_MESSAGE_STOP: &str = "message_stop";

/// `content_block_delta` sub-type values (`delta.type` field).
const DELTA_TYPE_TEXT: &str = "text_delta";
const DELTA_TYPE_THINKING: &str = "thinking_delta";
const DELTA_TYPE_INPUT_JSON: &str = "input_json_delta";
const DELTA_TYPE_SIGNATURE: &str = "signature_delta";
const DELTA_TYPE_CITATIONS: &str = "citations_delta";

/// Native Anthropic `stop_reason` token values.
const STOP_END_TURN: &str = "end_turn";
const STOP_MAX_TOKENS: &str = keys::MAX_TOKENS;
const STOP_STOP_SEQUENCE: &str = keys::STOP_SEQUENCE;
const STOP_TOOL_USE: &str = "tool_use";
const STOP_PAUSE_TURN: &str = "pause_turn";
const STOP_REFUSAL: &str = "refusal";

/// `stop_reason` reported when the CONTEXT WINDOW (not the caller's `max_tokens`) ran out. The
/// reader maps it to [`crate::codec::ir::IrStopReason::MaxTokens`] (every writer renders `Other` as
/// a natural stop, which would tell a foreign client a truncated answer was complete) and sets
/// [`crate::codec::ir::IrStopDetail::ContextWindowExceeded`] beside it, which this writer (and
/// Bedrock's) renders back as this token.
const STOP_MODEL_CONTEXT_WINDOW_EXCEEDED: &str = "model_context_window_exceeded";

/// `output_config.format.type` for native structured outputs; the slot a cross-protocol
/// `response_format` projects into (the deprecated beta spelling is top-level `output_format`).
const OUTPUT_FORMAT_JSON_SCHEMA: &str = "json_schema";

/// `thinking.type` for adaptive thinking, the only on-mode Opus 4.7+/5.x, Sonnet 5 and Fable
/// accept (`{type:"enabled",budget_tokens}` 400s there).
const THINKING_TYPE_ADAPTIVE: &str = "adaptive";

/// `thinking.type` that switches reasoning off ([`crate::codec::ir::IrReasoningAsk::Off`]).
const THINKING_TYPE_DISABLED: &str = "disabled";

/// Tool `type` for an ordinary client (function) tool; absent `type` means the same. Any other
/// `type` is an Anthropic-defined server or client-executed tool whose schema is Anthropic's.
const TOOL_TYPE_CUSTOM: &str = "custom";

/// Content block `type` values not covered by the delta sub-type constants above.
const BLOCK_TYPE_REDACTED_THINKING: &str = "redacted_thinking";

/// `extra` key parking the raw native content blocks the IR cannot model (e.g. `document`), by
/// position in `req.messages` (system-role messages excluded).
const ANTHROPIC_UNMODELED_BLOCKS_SENTINEL: &str = "__busbar_anthropic_unmodeled_blocks";

/// Every content-block kind [`read_block`] reads (the request and answer grammar, `codec::drops`).
const BLOCK_KINDS: &[&str] = &[
    keys::TEXT,
    keys::THINKING,
    STOP_TOOL_USE,
    TOOL_RESULT,
    keys::IMAGE,
    BLOCK_TYPE_DOCUMENT,
    BLOCK_TYPE_SEARCH_RESULT,
    BLOCK_TYPE_REDACTED_THINKING,
    WEB_SEARCH_TOOL_RESULT,
];

/// The request content-block grammar: the turns' blocks and the system blocks.
const REQUEST_BLOCKS: &[crate::codec::drops::Blocks] = &[
    crate::codec::drops::Blocks {
        at: &["messages[]", "content[]"],
        tag: Some(keys::TYPE),
        modelled: BLOCK_KINDS,
        companions: &[],
    },
    crate::codec::drops::Blocks {
        at: &["system[]"],
        tag: Some(keys::TYPE),
        modelled: BLOCK_KINDS,
        companions: &[],
    },
];

/// The IR request members the reader carries by code from a path no map-file row names (how a drop
/// of one is named by the caller's wire path).
const REQUEST_CODE_NAMES: &[(&str, &str)] = &[
    (
        crate::codec::drops::name::PARALLEL_TOOL_CALLS,
        "tool_choice.disable_parallel_tool_use",
    ),
    (
        crate::codec::drops::name::RESPONSE_FORMAT,
        "output_config.format",
    ),
];

/// The answer content-block grammar.
const RESPONSE_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["content[]"],
    tag: Some(keys::TYPE),
    modelled: BLOCK_KINDS,
    companions: &[],
}];

/// What the Anthropic reader parks in `extra` beside the members its map file does not model.
const PARKED: &[crate::codec::drops::Parked] = &[
    crate::codec::drops::Parked {
        key: ANTHROPIC_UNMODELED_BLOCKS_SENTINEL,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::THINKING,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::OUTPUT_FORMAT,
        holds: crate::codec::drops::Holds::Nothing,
    },
    crate::codec::drops::Parked {
        key: keys::OUTPUT_CONFIG,
        holds: crate::codec::drops::Holds::Members(&[keys::EFFORT, keys::FORMAT]),
    },
    crate::codec::drops::Parked {
        key: keys::METADATA,
        holds: crate::codec::drops::Holds::Members(&[USER_ID]),
    },
];

/// What this dialect's answers carry beyond its map file's rows. `stop_details` (the refusal
/// category) is read beside the stop reason; the stream's block index is structure; `ping` and
/// `error` are carried by code.
const RESPONSE_CODE: &[&str] = &[STOP_DETAILS];
const STREAM_CODE: &[&str] = &["type=content_block_delta.index", "type=ping", "type=error"];

/// The answer paths INSIDE a subtree this dialect carries that its code does not carry, named by the
/// drop walk.
const RESPONSE_DROPS: &[&str] = &[
    "content[].type=bash_code_execution_tool_result",
    "content[].type=code_execution_tool_result",
    "content[].type=container_upload",
    "content[].type=server_tool_use.caller.type=code_execution_20250825.tool_id",
    "content[].type=server_tool_use.caller.type=code_execution_20260120",
    "content[].type=text_editor_code_execution_tool_result",
    "content[].type=tool_search_tool_result",
    "content[].type=tool_use.caller.type=code_execution_20250825.tool_id",
    "content[].type=tool_use.caller.type=code_execution_20260120",
    "content[].type=tool_use.toolset_name",
    "content[].type=web_fetch_tool_result",
    "content[].type=web_search_tool_result.caller.type=code_execution_20250825.tool_id",
    "content[].type=web_search_tool_result.caller.type=code_execution_20260120",
    "content[].type=web_search_tool_result.content[].encrypted_content",
    "content[].type=web_search_tool_result.content[].page_age",
];
const STREAM_DROPS: &[&str] = &[
    "type=content_block_start.content_block.type=bash_code_execution_tool_result",
    "type=content_block_start.content_block.type=code_execution_tool_result",
    "type=content_block_start.content_block.type=container_upload",
    "type=content_block_start.content_block.type=server_tool_use.caller.type=code_execution_20250825.tool_id",
    "type=content_block_start.content_block.type=server_tool_use.caller.type=code_execution_20260120",
    "type=content_block_start.content_block.type=text_editor_code_execution_tool_result",
    "type=content_block_start.content_block.type=tool_search_tool_result",
    "type=content_block_start.content_block.type=tool_use.caller.type=code_execution_20250825.tool_id",
    "type=content_block_start.content_block.type=tool_use.caller.type=code_execution_20260120",
    "type=content_block_start.content_block.type=tool_use.toolset_name",
    "type=content_block_start.content_block.type=web_fetch_tool_result",
    "type=content_block_start.content_block.type=web_search_tool_result",
    "type=message_delta.delta.container.expires_at",
    "type=message_delta.delta.container.skills",
];

/// The block `type` values [`read_block`] holds whole in the IR; any other is parked under
/// [`ANTHROPIC_UNMODELED_BLOCKS_SENTINEL`].
fn is_modeled_anthropic_block_type(t: &str) -> bool {
    matches!(
        t,
        keys::TEXT
            | keys::THINKING
            | STOP_TOOL_USE
            | TOOL_RESULT
            | keys::IMAGE
            | BLOCK_TYPE_DOCUMENT
            | BLOCK_TYPE_REDACTED_THINKING
    )
}

/// The block `type` values the stream reader translates; a `content_block_start` of any other
/// type is suppressed with its deltas and stop.
fn is_streamed_anthropic_block_type(t: &str) -> bool {
    matches!(
        t,
        keys::TEXT | keys::THINKING | STOP_TOOL_USE | keys::IMAGE | BLOCK_TYPE_REDACTED_THINKING
    )
}

/// The `vendor` tag on an [`crate::codec::ir::IrImageSource::Vendor`] this protocol produces: a
/// Files-API `{"type":"file","file_id":…}` document source or a `{"type":"content"}` document.
const VENDOR_NAME: &str = "anthropic";

/// Native `document` content block type (a PDF/text attachment).
const BLOCK_TYPE_DOCUMENT: &str = "document";

/// The one mime an Anthropic `text` document source carries.
const DOCUMENT_MIME_TEXT_PLAIN: &str = "text/plain";

/// The one mime an Anthropic `base64` document source accepts.
const DOCUMENT_MIME_PDF: &str = keys::APPLICATION_PDF;

#[cfg(test)]
include!("tests/mod_document_preparations_helper.rs");

/// The canonical `image/<subtype>` an inline Anthropic image carries, as a static word, or `None`
/// when the media type is outside the set Anthropic accepts.
fn anthropic_image_media_type(media_type: &str) -> Option<&'static str> {
    match crate::codec::ir::image_subtype_if_supported(media_type)? {
        "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// `document.source` for inline bytes, by mime: a PDF rides the `base64` source; `text/*` rides the
/// `text` source as decoded text (`media_type: "text/plain"`) since the IR carries it base64.
enum InlineDocument<'a> {
    /// `{"data": <base64>, "media_type": "application/pdf", "type": "base64"}`.
    Pdf(&'a str),
    /// `{"data": <decoded text>, "media_type": "text/plain", "type": "text"}`.
    Text(String),
}

impl InlineDocument<'_> {
    /// The source's `(data, media_type, type)`.
    fn members(&self) -> (&str, &'static str, &'static str) {
        match self {
            InlineDocument::Pdf(data) => (data, DOCUMENT_MIME_PDF, keys::BASE64),
            InlineDocument::Text(text) => (text, DOCUMENT_MIME_TEXT_PLAIN, keys::TEXT),
        }
    }

    /// The source written by the W0 writer.
    fn put(&self, out: &mut Vec<u8>) {
        let (data, media_type, kind) = self.members();
        let mut src = crate::codec::wire::Obj::open(out);
        src.str(keys::DATA, data);
        src.str(MEDIA_TYPE, media_type);
        src.str(keys::TYPE, kind);
        src.close();
    }

    /// The source as the response block tree holds it.
    fn tree(&self) -> Value {
        let (data, media_type, kind) = self.members();
        json!({ (keys::TYPE): kind, (MEDIA_TYPE): media_type, (keys::DATA): data })
    }
}

fn inline_document_source<'a>(media_type: &str, data: &'a str) -> Option<InlineDocument<'a>> {
    #[cfg(test)]
    DOCUMENT_PREPARATIONS.with(|count| count.set(count.get() + 1));
    let media_type = crate::codec::ir::media_type_essence(media_type);
    if media_type.eq_ignore_ascii_case(DOCUMENT_MIME_PDF) {
        return Some(InlineDocument::Pdf(data));
    }
    let is_text = media_type
        .split('/')
        .next()
        .is_some_and(|top| top.eq_ignore_ascii_case(keys::TEXT));
    if is_text {
        let bytes = busbar_plugin_sdk::media::base64_decode(data)?;
        let text = std::str::from_utf8(&bytes).ok()?;
        return Some(InlineDocument::Text(text.to_owned()));
    }
    None
}

/// Native `search_result` block type (a caller-supplied RAG passage). Read into a `Text` block
/// carrying an [`crate::codec::ir::IrCitation`]; deliberately not in
/// [`is_modeled_anthropic_block_type`] (see [`read_block`]).
const BLOCK_TYPE_SEARCH_RESULT: &str = "search_result";

/// The stash entry member marking a raw block the IR does not hold at all (an insertion, not a
/// replacement, on a same-dialect write).
const STASH_INSERT: &str = "insert";

/// Scan a message's raw `content` array (before `read_blocks` parses it) for blocks the IR does
/// not hold whole, pushing `{"m","i","block"}` entries (`i` is the raw index).
fn stash_unmodeled_blocks(msg_val: &Value, m: usize, sink: &mut Vec<Value>) {
    let Some(content_arr) = msg_val.get(keys::CONTENT).and_then(|c| c.as_array()) else {
        return;
    };
    for (i, block_val) in content_arr.iter().enumerate() {
        let block_type = block_val
            .get(keys::TYPE)
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let document_needs_stash = block_type == BLOCK_TYPE_DOCUMENT
            && (block_val.get(keys::CONTEXT).is_some() || block_val.get(keys::CITATIONS).is_some());
        if !is_read_into_ir(block_val) {
            sink.push(json!({
                (keys::M): m, (keys::I): i, (keys::BLOCK): block_val, (STASH_INSERT): true
            }));
        } else if !is_modeled_anthropic_block_type(block_type) || document_needs_stash {
            sink.push(json!({ (keys::M): m, (keys::I): i, (keys::BLOCK): block_val }));
        }
    }
}

/// Borrow the native stash once per request; duplicate replacements keep the first valid entry.
#[derive(Default)]
struct MessageStash<'a> {
    replacements: std::collections::BTreeMap<usize, &'a serde_json::Value>,
    /// Keyed by `(raw index, arrival order)`: ordered by index at insertion, equal indices kept in
    /// stash order, so no sort pass follows.
    inserts: std::collections::BTreeMap<(usize, usize), &'a serde_json::Value>,
}

fn index_stash(
    sentinel: &[serde_json::Value],
) -> std::collections::BTreeMap<usize, MessageStash<'_>> {
    let mut messages = std::collections::BTreeMap::<usize, MessageStash<'_>>::new();
    for entry in sentinel {
        let Some(m) = entry
            .get(keys::M)
            .and_then(|v| v.as_u64())
            .and_then(|v| usize::try_from(v).ok())
        else {
            continue;
        };
        let Some(i) = entry
            .get(keys::I)
            .and_then(|v| v.as_u64())
            .and_then(|v| usize::try_from(v).ok())
        else {
            continue;
        };
        let Some(block) = entry.get(keys::BLOCK) else {
            continue;
        };
        let message = messages.entry(m).or_default();
        if entry.get(STASH_INSERT).and_then(|v| v.as_bool()) == Some(true) {
            let seq = message.inserts.len();
            message.inserts.insert((i, seq), block);
        } else {
            message.replacements.entry(i).or_insert(block);
        }
    }
    messages
}

/// Error `type` strings for error envelopes and in-stream error events. Shared values alias
/// their canonical home; only `timeout_error` is Anthropic-specific.
const ERR_TYPE_OVERLOADED: &str = crate::codec::framework::ERR_TYPE_OVERLOADED;
const ERR_TYPE_INVALID_REQUEST: &str = crate::codec::protocol::ERR_TYPE_INVALID_REQUEST;
const ERR_TYPE_AUTHENTICATION: &str = crate::codec::protocol::ERR_TYPE_AUTHENTICATION;
const ERR_TYPE_RATE_LIMIT: &str = crate::codec::protocol::ERR_TYPE_RATE_LIMIT;
const ERR_TYPE_API_ERROR: &str = crate::codec::protocol::ERR_TYPE_API_ERROR;
const ERR_TYPE_TIMEOUT: &str = "timeout_error";
/// The billing `ErrorResponse.error` type. No cross-dialect alias exists (OpenAI names the same
/// condition `insufficient_quota`).
const ERR_TYPE_BILLING: &str = "billing_error";
const ERR_TYPE_NOT_FOUND: &str = crate::codec::protocol::ERR_TYPE_NOT_FOUND;
const ERR_TYPE_PERMISSION: &str = crate::codec::protocol::ERR_TYPE_PERMISSION;
const ERR_TYPE_REQUEST_TOO_LARGE: &str = crate::codec::protocol::ERR_TYPE_REQUEST_TOO_LARGE;

const BATCH: &str = "batch";
const BLOCKED_DOMAINS: &str = "blocked_domains";
const CACHE_CONTROL: &str = "cache_control";
const TTL: &str = "ttl";
const CACHE_CREATION: &str = "cache_creation";
const CACHE_CREATION_INPUT_TOKENS: &str = "cache_creation_input_tokens";
const CACHE_READ_INPUT_TOKENS: &str = "cache_read_input_tokens";
const W_CALLER: &str = "caller";
const CATEGORY: &str = "category";
const CITED_TEXT: &str = "cited_text";
const CONTENT_BLOCK: &str = "content_block";
const DIRECT: &str = "direct";
const DISABLE_PARALLEL_TOOL_USE: &str = "disable_parallel_tool_use";
const DOCUMENT_INDEX: &str = "document_index";
const DOCUMENT_TITLE: &str = "document_title";
const ENCRYPTED_INDEX: &str = "encrypted_index";
const END_BLOCK_INDEX: &str = "end_block_index";
const END_CHAR_INDEX: &str = "end_char_index";
const END_PAGE_NUMBER: &str = "end_page_number";
const EPHEMERAL_1H_INPUT_TOKENS: &str = "ephemeral_1h_input_tokens";
const EPHEMERAL_5M_INPUT_TOKENS: &str = "ephemeral_5m_input_tokens";
const EXPLANATION: &str = "explanation";
const IS_ERROR: &str = "is_error";
const MAX_USES: &str = "max_uses";
const MEDIA_TYPE: &str = "media_type";
const PARTIAL_JSON: &str = "partial_json";
const PRIORITY: &str = "priority";
const REQUEST_ID: &str = "request_id";
const SEARCH_RESULT_INDEX: &str = "search_result_index";
const SERVER_TOOL_USE: &str = "server_tool_use";
const STANDARD: &str = "standard";
const START_BLOCK_INDEX: &str = "start_block_index";
const START_CHAR_INDEX: &str = "start_char_index";
const START_PAGE_NUMBER: &str = "start_page_number";
const STOP_DETAILS: &str = "stop_details";
const STOP_REASON: &str = "stop_reason";
const THINKING_TOKENS: &str = "thinking_tokens";
const TOOL_RESULT: &str = "tool_result";
const TOOL_USE_ID: &str = "tool_use_id";
const USER_ID: &str = "user_id";
const WEB_SEARCH_REQUESTS: &str = "web_search_requests";
/// `usage.server_tool_use.web_fetch_requests`.
const WEB_FETCH_REQUESTS: &str = "web_fetch_requests";

/// Citation `type` tag values.
const CITATION_TYPE_CHAR: &str = "char_location";
const CITATION_TYPE_PAGE: &str = "page_location";
const CITATION_TYPE_CONTENT_BLOCK: &str = "content_block_location";
const CITATION_TYPE_WEB_SEARCH: &str = "web_search_result_location";
const CITATION_TYPE_SEARCH_RESULT: &str = keys::SEARCH_RESULT_LOCATION;

/// The sole valid `cache_control.type` Anthropic exposes today.
const CACHE_KIND_EPHEMERAL: &str = "ephemeral";

/// The header an Anthropic client presents its key in (the ingress claim reads it), and the pinned
/// API-version header.
const HDR_X_API_KEY: &str = "x-api-key";
const HDR_ANTHROPIC_VERSION: &str = "anthropic-version";

/// The upstream path this writer targets on the Anthropic Messages API.
const PATH_UPSTREAM: &str = "/v1/messages";

/// HTTP status codes that Anthropic (and cross-protocol upstreams) use to signal overload.
const STATUS_OVERLOADED: u16 = 503;
const STATUS_ANTHROPIC_OVERLOADED: u16 = 529;

/// Upper bound on an upstream-supplied streaming block index. The index flows into the IR and then
/// into writers that allocate against it, so a hostile backend sending up to `u64::MAX` could drive
/// a pathological allocation.
const MAX_ANTHROPIC_BLOCK_INDEX: u64 = 1023;

/// A streaming event's `index`, bounded by `MAX_ANTHROPIC_BLOCK_INDEX`. `None` (the event is
/// dropped) when it is missing or non-numeric; unlike the Bedrock reader, which defaults to 0.
fn read_clamped_block_index(data: &Value) -> Option<usize> {
    data.get(keys::INDEX)
        .and_then(|i| i.as_u64())
        .filter(|index| *index <= MAX_ANTHROPIC_BLOCK_INDEX)
        .and_then(|index| usize::try_from(index).ok())
}

#[derive(Clone)]
pub struct AnthropicReader;

/// Map a streaming `error.type` token to its breaker `StatusClass`, so a mid-stream error drives
/// the same breaker transition an equivalent HTTP error would (`overloaded_error`, `rate_limit_error`,
/// `api_error` and `timeout_error` are transient; authentication, permission and billing are hard
/// down; the caller-fault types do not penalize the lane).
fn stream_error_class(error_type: Option<&str>) -> StatusClass {
    match error_type {
        Some(ERR_TYPE_OVERLOADED) => StatusClass::Overloaded,
        Some(ERR_TYPE_RATE_LIMIT) => StatusClass::RateLimit,
        Some(ERR_TYPE_API_ERROR) => StatusClass::ServerError,
        Some(ERR_TYPE_TIMEOUT) => StatusClass::Timeout,
        Some(ERR_TYPE_AUTHENTICATION) | Some(ERR_TYPE_PERMISSION) => StatusClass::Auth,
        Some(ERR_TYPE_BILLING) => StatusClass::Billing,
        Some(ERR_TYPE_INVALID_REQUEST)
        | Some(ERR_TYPE_NOT_FOUND)
        | Some(ERR_TYPE_REQUEST_TOO_LARGE)
        | None => StatusClass::ClientError,
        Some(_unrecognized) => StatusClass::ClientError,
    }
}

/// A provider-run tool's record from another dialect has no Anthropic form: a
/// `web_search_tool_result` must carry each result's `encrypted_content`, which only Anthropic
/// mints.
fn warn_hosted_record_dropped() {
    crate::codec::drops::writer_drop!(
        crate::codec::drops::HOSTED_TOOL,
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [],
        "dropping a hosted web-search record on Anthropic egress: a web_search_tool_result needs \
         the encrypted_content only Anthropic mints (lossy-by-target)"
    );
}

/// The block's tree plus the members the published response block schemas require and a request
/// block must not carry: `text` gets `citations: null`, `tool_use` gets `caller: {"type":"direct"}`,
/// `thinking` gets `signature: ""` (matching the `content_block_start` seed).
fn write_response_block(block: &crate::codec::ir::IrBlock) -> Value {
    let mut val = write_block_in_context(block, true);
    if let Some(obj) = val.as_object_mut() {
        match obj.get(&keys::TYPE).and_then(|t| t.as_str()) {
            Some(keys::TEXT) => {
                obj.entry(keys::CITATIONS).or_insert(Value::new());
            }
            Some(STOP_TOOL_USE) => {
                obj.entry(W_CALLER)
                    .or_insert_with(|| json!({ (keys::TYPE): DIRECT }));
            }
            Some(keys::THINKING) => {
                obj.entry(keys::SIGNATURE).or_insert_with(|| json!(""));
            }
            _ => {}
        }
    }
    val
}

/// Parse `cache_control` (`{"type":"ephemeral"}`) into the IR's `CacheControl`. Shared by every
/// site that can carry a breakpoint (text/system blocks, tool definitions, tool_use/tool_result)
/// so none is silently dropped.
fn read_cache_control(
    val: Option<&Value>,
) -> Result<Option<crate::codec::ir::CacheControl>, IrError> {
    let Some(cc_val) = val else { return Ok(None) };
    if cc_val.is_null() {
        return Ok(None);
    }
    if !cc_val.is_object() {
        return Err(ir_parse_error());
    }
    match cc_val.get(keys::TYPE).and_then(|t| t.as_str()) {
        Some(CACHE_KIND_EPHEMERAL) => Ok(Some(crate::codec::ir::CacheControl {
            kind: crate::codec::ir::CacheKind::Ephemeral,
            ttl: cc_val
                .get(TTL)
                .and_then(|ttl| ttl.as_str())
                .and_then(crate::codec::ir::CacheTtl::from_wire),
        })),
        None => Err(ir_parse_error()),
        Some(_) => Err(ir_parse_error()),
    }
}

fn write_cache_control(cc: &crate::codec::ir::CacheControl) -> Value {
    match cc.kind {
        crate::codec::ir::CacheKind::Ephemeral => {
            let mut value = Map::new();
            if let Some(ttl) = cc.ttl {
                value.insert(TTL, json!(ttl.as_str()));
            }
            value.insert(keys::TYPE, json!(CACHE_KIND_EPHEMERAL));
            Value::from(value)
        }
    }
}

/// Normalize `tool_choice` (`{"type":"auto"|"any"|"tool"|"none","name"?}`) into the IR union:
fn read_anthropic_tool_choice(val: Option<&Value>) -> Option<crate::codec::ir::IrToolChoice> {
    let obj = val.filter(|v| v.is_object())?;
    match obj.get(keys::TYPE).and_then(|t| t.as_str())? {
        keys::AUTO => Some(crate::codec::ir::IrToolChoice::Auto),
        keys::NONE_WORD => Some(crate::codec::ir::IrToolChoice::None),
        keys::ANY => Some(crate::codec::ir::IrToolChoice::Required),
        keys::TOOL => obj
            .get(keys::NAME)
            .and_then(|n| n.as_str())
            .filter(|name| !name.is_empty())
            .map(|name| crate::codec::ir::IrToolChoice::Tool {
                name: name.to_string(),
            }),
        _ => None,
    }
}

/// Anthropic `tool_choice`: its `type` word and, for a named tool, its `name`.
fn anthropic_tool_choice(tc: &crate::codec::ir::IrToolChoice) -> (&'static str, Option<&str>) {
    match tc {
        crate::codec::ir::IrToolChoice::Auto => (keys::AUTO, None),
        crate::codec::ir::IrToolChoice::None => (keys::NONE_WORD, None),
        crate::codec::ir::IrToolChoice::Required => (keys::ANY, None),
        crate::codec::ir::IrToolChoice::Tool { name } => (keys::TOOL, Some(name.as_str())),
    }
}

/// Anthropic `stop_reason` to [`crate::codec::ir::IrStopReason`]; an unmodeled token is `Other`.
fn read_anthropic_stop_reason(token: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match token {
        STOP_END_TURN => S::EndTurn,
        STOP_MAX_TOKENS => S::MaxTokens,
        STOP_STOP_SEQUENCE => S::StopSequence,
        STOP_TOOL_USE => S::ToolUse,
        STOP_PAUSE_TURN => S::PauseTurn,
        STOP_REFUSAL => S::Refusal,
        STOP_MODEL_CONTEXT_WINDOW_EXCEEDED => S::MaxTokens,
        _ => S::Other,
    }
}

/// [`crate::codec::ir::IrStopReason`] to Anthropic `stop_reason`. Anthropic has no `safety` member:
fn write_anthropic_stop_reason(reason: crate::codec::ir::IrStopReason) -> &'static str {
    use crate::codec::ir::IrStopReason as S;
    match reason {
        S::EndTurn => STOP_END_TURN,
        S::MaxTokens => STOP_MAX_TOKENS,
        S::StopSequence => STOP_STOP_SEQUENCE,
        S::ToolUse => STOP_TOOL_USE,
        S::PauseTurn => STOP_PAUSE_TURN,
        S::Refusal | S::Safety => STOP_REFUSAL,
        S::Error | S::Other => STOP_END_TURN,
    }
}

/// The refinement of a stop: `model_context_window_exceeded` becomes
/// [`crate::codec::ir::IrStopDetail::ContextWindowExceeded`] beside the coarse `MaxTokens`, and a
/// `refusal` stop's `stop_details` becomes [`crate::codec::ir::IrStopDetail::Refusal`].
fn read_anthropic_stop_detail(
    stop_reason: Option<&str>,
    stop_details: Option<&Value>,
) -> Option<crate::codec::ir::IrStopDetail> {
    match stop_reason? {
        STOP_MODEL_CONTEXT_WINDOW_EXCEEDED => {
            Some(crate::codec::ir::IrStopDetail::ContextWindowExceeded)
        }
        STOP_REFUSAL => {
            let d = stop_details.filter(|d| d.is_object())?;
            if d.get(keys::TYPE).and_then(|t| t.as_str()) != Some(STOP_REFUSAL) {
                return None;
            }
            let text = |k: &str| d.get(k).and_then(|v| v.as_str()).map(String::from);
            Some(crate::codec::ir::IrStopDetail::Refusal {
                category: text(CATEGORY),
                explanation: text(EXPLANATION),
            })
        }
        _ => None,
    }
}

/// The `stop_reason` token for a coarse reason plus its refinement: a length stop refined as
/// ContextWindowExceeded is `model_context_window_exceeded`; everything else is
/// [`write_anthropic_stop_reason`].
fn write_anthropic_stop_reason_detailed(
    reason: crate::codec::ir::IrStopReason,
    detail: Option<&crate::codec::ir::IrStopDetail>,
) -> &'static str {
    match (reason, detail) {
        (
            crate::codec::ir::IrStopReason::MaxTokens,
            Some(crate::codec::ir::IrStopDetail::ContextWindowExceeded),
        ) => STOP_MODEL_CONTEXT_WINDOW_EXCEEDED,
        _ => write_anthropic_stop_reason(reason),
    }
}

/// The `stop_details` member (required, nullable): the refusal object when the stop is written as
/// `refusal` and the IR carries a Refusal detail, else `null`.
fn write_anthropic_stop_details(
    reason: Option<crate::codec::ir::IrStopReason>,
    detail: Option<&crate::codec::ir::IrStopDetail>,
) -> Value {
    match (reason.map(write_anthropic_stop_reason), detail) {
        (
            Some(STOP_REFUSAL),
            Some(crate::codec::ir::IrStopDetail::Refusal {
                category,
                explanation,
            }),
        ) => json!({
            (keys::TYPE): STOP_REFUSAL,
            (CATEGORY): category,
            (EXPLANATION): explanation,
        }),
        _ => Value::new(),
    }
}

fn write_block_in_context(block: &crate::codec::ir::IrBlock, response: bool) -> Value {
    write_block_prepared(block, response, None)
}

fn write_block_prepared<'a>(
    block: &'a crate::codec::ir::IrBlock,
    response: bool,
    prepared_document: Option<InlineDocument<'a>>,
) -> Value {
    if let Some(sr) = block.as_search_result() {
        return write_search_result(&sr, block);
    }
    match block {
        crate::codec::ir::IrBlock::Text {
            text,
            cache_control,
            citations,
            refusal: _,
        } => {
            let mut obj = Map::new();
            obj.insert(keys::TYPE, json!(keys::TEXT));
            obj.insert(keys::TEXT, json!(text));
            if let Some(cc) = cache_control {
                obj.insert(CACHE_CONTROL, write_cache_control(cc));
            }
            if !citations.is_empty() {
                let arr: Vec<Value> = citations
                    .iter()
                    .filter_map(|citation| {
                        if response {
                            write_response_citation(citation)
                        } else {
                            write_citation(citation)
                        }
                    })
                    .collect();
                if !arr.is_empty() {
                    obj.insert(keys::CITATIONS, Value::from(arr));
                }
            }
            Value::from(obj)
        }

        crate::codec::ir::IrBlock::Thinking {
            text,
            redacted: true,
            cache_control,
            ..
        } => {
            let mut obj = Map::new();
            obj.insert(keys::TYPE, json!(BLOCK_TYPE_REDACTED_THINKING));
            obj.insert(keys::DATA, json!(text));
            if let Some(cc) = cache_control {
                obj.insert(CACHE_CONTROL, write_cache_control(cc));
            }
            Value::from(obj)
        }
        crate::codec::ir::IrBlock::Thinking {
            text,
            signature,
            redacted: false,
            cache_control,
            kind: _,
            signature_origin: _,
        } => {
            let mut obj = Map::new();
            obj.insert(keys::TYPE, json!(keys::THINKING));
            obj.insert(keys::THINKING, json!(text));
            if let Some(sig) = signature {
                obj.insert(keys::SIGNATURE, json!(sig));
            }
            if let Some(cc) = cache_control {
                obj.insert(CACHE_CONTROL, write_cache_control(cc));
            }
            Value::from(obj)
        }
        crate::codec::ir::IrBlock::ToolUse {
            id,
            name,
            input,
            cache_control,

            thought_signature: _,
        } => {
            let mut obj = Map::new();
            obj.insert(keys::TYPE, json!(STOP_TOOL_USE));
            obj.insert(keys::ID, json!(id));
            obj.insert(keys::NAME, json!(name));
            obj.insert(keys::INPUT, input.to_tree());
            if let Some(cc) = cache_control {
                obj.insert(CACHE_CONTROL, write_cache_control(cc));
            }
            Value::from(obj)
        }
        crate::codec::ir::IrBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            cache_control,
        } => {
            let mut obj = Map::new();
            obj.insert(keys::TYPE, json!(TOOL_RESULT));
            obj.insert(TOOL_USE_ID, json!(tool_use_id));
            if content.is_empty() {
                obj.insert(keys::CONTENT, json!(""));
            } else {
                let kept: Vec<Value> = content
                    .iter()
                    .enumerate()
                    .filter_map(|(index, b)| crate::codec::drops::with_child_origin(index, || {
                        let mut prepared_document = None;
                        if !attachment_is_sendable(b, &mut prepared_document)
                            || (matches!(b, crate::codec::ir::IrBlock::Text { text, .. } if text.is_empty())
                                && b.as_search_result().is_none()) {
                            return None;
                        }
                        Some(match b {
                        crate::codec::ir::IrBlock::Json(v) => json!({
                            (keys::TYPE): keys::TEXT,
                            (keys::TEXT): legacy::to_contract(v.tree())
                                .and_then(|v| crate::codec::json::to_string(&v).ok())
                                .unwrap_or_default(),
                        }),
                        other => write_block_prepared(other, false, prepared_document),
                        })
                    }))
                    .collect();
                if kept.is_empty() {
                    obj.insert(keys::CONTENT, json!(""));
                } else {
                    obj.insert(keys::CONTENT, Value::from(kept));
                }
            }
            if *is_error {
                obj.insert(IS_ERROR, Value::from(true));
            }
            if let Some(cc) = cache_control {
                obj.insert(CACHE_CONTROL, write_cache_control(cc));
            }
            Value::from(obj)
        }
        crate::codec::ir::IrBlock::Image {
            source,
            cache_control,
            detail: _,
        } => {
            let mut img = match source {
                crate::codec::ir::IrImageSource::Url(url)
                | crate::codec::ir::IrImageSource::UrlWithMime { url, .. } => {
                    json!({ (keys::TYPE): keys::IMAGE, (keys::SOURCE): { (keys::TYPE): keys::URL, (keys::URL): url } })
                }
                crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
                    match anthropic_image_media_type(media_type) {
                        Some(wire_media_type) => json!({
                            (keys::TYPE): keys::IMAGE,
                            (keys::SOURCE): { (keys::TYPE): keys::BASE64, (MEDIA_TYPE): wire_media_type, (keys::DATA): data }
                        }),
                        None => {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::IMAGE,
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [media_type = %media_type, ],
                                "dropping image block on Anthropic egress: media_type is not one of \
                                 image/{{jpeg,png,gif,webp}}, the only set Anthropic accepts — \
                                 emitting it verbatim would 400 the backend");
                            json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): "" })
                        }
                    }
                }

                crate::codec::ir::IrImageSource::Vendor { vendor, value }
                    if *vendor == VENDOR_NAME =>
                {
                    json!({ (keys::TYPE): keys::IMAGE, (keys::SOURCE): legacy::to_contract(value.tree()).unwrap_or_default() })
                }
                crate::codec::ir::IrImageSource::Vendor { .. } => {
                    json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): "" })
                }
            };
            if let Some(cc) = cache_control {
                if let Some(obj) = img.as_object_mut() {
                    obj.insert(CACHE_CONTROL, write_cache_control(cc));
                }
            }
            img
        }
        crate::codec::ir::IrBlock::Media {
            kind,
            source,
            name,
            cache_control,
            citations,
            context,
        } => {
            if *kind != crate::codec::ir::IrMediaKind::Document {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::block(kind.as_str()),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_kind = kind.as_str(),],
                    "dropping attachment on Anthropic egress: the Messages API has a `document` \
                     content block and NO audio or video block, so this attachment has no native \
                     slot; it is NOT emitted"
                );
                return json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): "" });
            }
            let src = match source {
                crate::codec::ir::IrImageSource::Url(url)
                | crate::codec::ir::IrImageSource::UrlWithMime { url, .. } => {
                    json!({ (keys::TYPE): keys::URL, (keys::URL): url })
                }
                crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
                    match prepared_document.or_else(|| inline_document_source(media_type, data)) {
                        Some(src) => src.tree(),
                        None => {
                            return json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): "" });
                        }
                    }
                }

                crate::codec::ir::IrImageSource::Vendor { value, .. } => {
                    legacy::to_contract(value.tree()).unwrap_or_default()
                }
            };
            let mut doc = json!({ (keys::TYPE): BLOCK_TYPE_DOCUMENT, (keys::SOURCE): src });
            if let Some(obj) = doc.as_object_mut() {
                if let Some(n) = name {
                    obj.insert(keys::TITLE, json!(n));
                }

                if let Some(c) = context {
                    obj.insert(keys::CONTEXT, json!(c));
                }
                if let Some(enabled) = citations {
                    obj.insert(keys::CITATIONS, json!({ (keys::ENABLED): enabled }));
                }
                if let Some(cc) = cache_control {
                    obj.insert(CACHE_CONTROL, write_cache_control(cc));
                }
            }
            doc
        }
        crate::codec::ir::IrBlock::Json(_) | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {
            json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): "" })
        }
    }
}

/// IR effort word to `output_config.effort`. There is no `minimal`; `low` is the nearest.
fn anthropic_effort_word(effort: crate::codec::ir::IrReasoningEffort) -> &'static str {
    match effort {
        crate::codec::ir::IrReasoningEffort::Minimal => keys::LOW,
        other => other.as_str(),
    }
}

/// `output_config.effort` word to IR effort. `xhigh`/`max` sit above `High`; each foreign writer
/// projects them onto its own top and `anthropic_effort_word` writes them back verbatim.
fn read_anthropic_effort_word(word: &str) -> Option<crate::codec::ir::IrReasoningEffort> {
    crate::codec::ir::IrReasoningEffort::parse_extended(word)
        .filter(|e| *e != crate::codec::ir::IrReasoningEffort::Minimal)
}

/// `output_config.format` (or the deprecated `output_format`) to the typed IR directive. Only the
/// `json_schema` form with an object schema is one; anything else yields `None` (the key still
/// rides `extra` same-protocol).
fn read_anthropic_output_format(v: &Value) -> Option<crate::codec::ir::IrResponseFormat> {
    if v.get(keys::TYPE).and_then(|t| t.as_str()) != Some(OUTPUT_FORMAT_JSON_SCHEMA) {
        return None;
    }
    let schema = legacy::from_contract(v.get(keys::SCHEMA).filter(|s| s.is_object())?)?;
    Some(crate::codec::ir::IrResponseFormat::bare(true, Some(schema)))
}

/// Close every object schema (`additionalProperties: false`) in place. Anthropic rejects a
/// structured-output schema without it, while OpenAI accepts an open object in non-strict mode.
/// Returns whether an explicit allowance or schema for additional properties was replaced.
fn close_object_schemas(schema: &mut Value) -> bool {
    if !schema.is_object() {
        return false;
    }
    let is_object = schema.get(keys::PROPERTIES).is_some()
        || match schema.get(keys::TYPE) {
            Some(t) if t.is_str() => t.as_str() == Some(keys::OBJECT),
            Some(ts) => ts
                .as_array()
                .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(keys::OBJECT))),
            None => false,
        };
    let additional = schema.get(keys::ADDITIONAL_PROPERTIES);
    let mut lost_additional_properties = false;
    if is_object && additional.and_then(|v| v.as_bool()) != Some(false) {
        lost_additional_properties =
            additional.is_some_and(|v| v.as_bool() == Some(true) || v.is_object());
        schema[keys::ADDITIONAL_PROPERTIES] = Value::from(false);
    }
    for key in [keys::PROPERTIES, "$defs", "definitions"] {
        if let Some(members) = schema.get_mut(key).and_then(|v| v.as_object_mut()) {
            for (_, member) in members.iter_mut() {
                lost_additional_properties |= close_object_schemas(member);
            }
        }
    }
    for key in ["anyOf", "allOf", "oneOf", "prefixItems"] {
        if let Some(arr) = schema.get_mut(key).and_then(|v| v.as_array_mut()) {
            for sub in arr.iter_mut() {
                lost_additional_properties |= close_object_schemas(sub);
            }
        }
    }
    for key in ["items", "not"] {
        if let Some(sub) = schema.get_mut(key) {
            lost_additional_properties |= close_object_schemas(sub);
        }
    }
    lost_additional_properties
}

/// Request-side attachment filter shared by a message's content and a `tool_result`'s content.
fn attachment_is_sendable<'a>(
    block: &'a crate::codec::ir::IrBlock,
    prepared_document: &mut Option<InlineDocument<'a>>,
) -> bool {
    match block {
        crate::codec::ir::IrBlock::Image { source, .. } => match source {
            crate::codec::ir::IrImageSource::Vendor { vendor, .. } => {
                if *vendor == VENDOR_NAME {
                    return true;
                }
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::IMAGE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [vendor = %vendor, ],
                    "dropping unresolvable vendor-scoped image reference on Anthropic egress: a \
                     Responses input_image.file_id or a Bedrock s3Location has no cross-vendor analog; \
                     the block is NOT emitted");
                false
            }
            crate::codec::ir::IrImageSource::Base64 { media_type, .. } => {
                if crate::codec::ir::image_subtype_if_supported(media_type).is_some() {
                    return true;
                }
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::IMAGE,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_type = %media_type, ],
                    "dropping image block from anthropic request egress: media_type is not one of \
                     image/{{jpeg,png,gif,webp}} and anthropic 400s anything else");
                false
            }
            crate::codec::ir::IrImageSource::Url(_)
            | crate::codec::ir::IrImageSource::UrlWithMime { .. } => true,
        },
        crate::codec::ir::IrBlock::Media { kind, source, .. } => {
            if *kind != crate::codec::ir::IrMediaKind::Document {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::block(kind.as_str()),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_kind = kind.as_str(),],
                    "dropping attachment from anthropic request egress: the Messages API has no \
                     audio or video content block"
                );
                return false;
            }
            match source {
                crate::codec::ir::IrImageSource::Vendor { vendor, .. }
                    if *vendor != VENDOR_NAME =>
                {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::DOCUMENT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [vendor = %vendor, ],
                        "dropping document attachment from anthropic request egress: the source is \
                         a foreign vendor file handle anthropic's backend cannot resolve");
                    false
                }
                crate::codec::ir::IrImageSource::Base64 { media_type, data } => {
                    *prepared_document = inline_document_source(media_type, data);
                    if prepared_document.is_some() {
                        return true;
                    }
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::DOCUMENT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [media_type = %media_type, ],
                        "dropping document attachment from anthropic request egress: anthropic has \
                         an inline document source only for application/pdf (base64) and UTF-8 \
                         text (text source); this mime has no native slot");
                    false
                }
                _ => true,
            }
        }
        _ => true,
    }
}

/// A native `search_result` block with its original text parts, citation switch and cache breakpoint.
fn write_search_result(
    sr: &crate::codec::ir::IrSearchResultParts<'_>,
    block: &crate::codec::ir::IrBlock,
) -> Value {
    let mut obj = Map::new();
    obj.insert(keys::TYPE, json!(BLOCK_TYPE_SEARCH_RESULT));
    obj.insert(keys::SOURCE, json!(sr.source));
    obj.insert(keys::TITLE, json!(sr.title));
    let parts: Vec<Value> = sr
        .parts
        .iter()
        .map(|text| json!({ (keys::TYPE): keys::TEXT, (keys::TEXT): text }))
        .collect();
    obj.insert(keys::CONTENT, Value::from(parts));
    if let Some(cfg) = sr.citations_config {
        obj.insert(
            keys::CITATIONS,
            legacy::to_contract(cfg.tree()).unwrap_or_default(),
        );
    }
    if let crate::codec::ir::IrBlock::Text {
        cache_control: Some(cc),
        ..
    } = block
    {
        obj.insert(CACHE_CONTROL, write_cache_control(cc));
    }
    Value::from(obj)
}

/// A request block with no Anthropic form, written as an empty text block.
fn put_empty_text(out: &mut Vec<u8>) {
    let mut obj = crate::codec::wire::Obj::open(out);
    obj.str(keys::TEXT, "");
    obj.str(keys::TYPE, keys::TEXT);
    obj.close();
}

/// `cache_control` (`{"type":"ephemeral"}`) as a member of `obj`.
fn put_cache_control(
    obj: &mut crate::codec::wire::Obj<'_, '_>,
    cc: &crate::codec::ir::CacheControl,
) {
    if let Some(mut out) = obj.obj(CACHE_CONTROL) {
        if let Some(ttl) = cc.ttl {
            out.str(TTL, ttl.as_str());
        }
        match cc.kind {
            crate::codec::ir::CacheKind::Ephemeral => out.str(keys::TYPE, CACHE_KIND_EPHEMERAL),
        }
        out.close();
    }
}

/// Where a request `document` block's `source` comes from.
enum DocumentSource<'a> {
    Inline(InlineDocument<'a>),
    Url(&'a str),
    Vendor(&'a crate::codec::ir::IrJson),
}

/// One request content block written by the W0 writer into `out` (an element's buffer).
fn put_block(out: &mut Vec<u8>, block: &crate::codec::ir::IrBlock) {
    put_block_prepared(out, block, None);
}

/// [`put_block`] with the inline document source [`attachment_is_sendable`] already prepared.
fn put_block_prepared<'a>(
    out: &mut Vec<u8>,
    block: &'a crate::codec::ir::IrBlock,
    prepared_document: Option<InlineDocument<'a>>,
) {
    use crate::codec::ir::{IrBlock, IrImageSource};
    use crate::codec::wire::Obj;

    if let Some(sr) = block.as_search_result() {
        put_search_result(out, &sr, block);
        return;
    }
    match block {
        IrBlock::Text {
            text,
            cache_control,
            citations,
            refusal: _,
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            if !citations.is_empty() {
                let mark = obj.mark();
                let mut any = false;
                if let Some(mut list) = obj.arr(keys::CITATIONS) {
                    for citation in citations {
                        if let Some(written) = write_citation(citation) {
                            crate::codec::json::write_into(list.item(), &written);
                        }
                    }
                    any = !list.is_empty();
                    list.close();
                }
                if !any {
                    obj.undo(mark);
                }
            }
            obj.str(keys::TEXT, text);
            obj.str(keys::TYPE, keys::TEXT);
            obj.close();
        }

        IrBlock::Thinking {
            text,
            redacted: true,
            cache_control,
            ..
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            obj.str(keys::DATA, text);
            obj.str(keys::TYPE, BLOCK_TYPE_REDACTED_THINKING);
            obj.close();
        }
        IrBlock::Thinking {
            text,
            signature,
            redacted: false,
            cache_control,
            kind: _,
            signature_origin: _,
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            if let Some(sig) = signature {
                obj.str(keys::SIGNATURE, sig);
            }
            obj.str(keys::THINKING, text);
            obj.str(keys::TYPE, keys::THINKING);
            obj.close();
        }
        IrBlock::ToolUse {
            id,
            name,
            input,
            cache_control,
            thought_signature: _,
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            obj.str(keys::ID, id);
            obj.canon(keys::INPUT, input.canon());
            obj.str(keys::NAME, name);
            obj.str(keys::TYPE, STOP_TOOL_USE);
            obj.close();
        }
        IrBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            cache_control,
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            if let Some(out) = obj.key(keys::CONTENT) {
                put_tool_result_content(out, content);
            }
            if *is_error {
                obj.bool(IS_ERROR, true);
            }
            obj.str(TOOL_USE_ID, tool_use_id);
            obj.str(keys::TYPE, TOOL_RESULT);
            obj.close();
        }
        IrBlock::Image {
            source,
            cache_control,
            detail: _,
        } => {
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            let kind = match source {
                IrImageSource::Url(url) | IrImageSource::UrlWithMime { url, .. } => {
                    if let Some(mut src) = obj.obj(keys::SOURCE) {
                        src.str(keys::TYPE, keys::URL);
                        src.str(keys::URL, url);
                        src.close();
                    }
                    keys::IMAGE
                }
                IrImageSource::Base64 { media_type, data } => {
                    match anthropic_image_media_type(media_type) {
                        Some(wire_media_type) => {
                            if let Some(mut src) = obj.obj(keys::SOURCE) {
                                src.str(keys::DATA, data);
                                src.str(MEDIA_TYPE, wire_media_type);
                                src.str(keys::TYPE, keys::BASE64);
                                src.close();
                            }
                            keys::IMAGE
                        }
                        None => {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::IMAGE,
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [media_type = %media_type, ],
                                "dropping image block on Anthropic egress: media_type is not one of \
                                 image/{{jpeg,png,gif,webp}}, the only set Anthropic accepts — \
                                 emitting it verbatim would 400 the backend");
                            obj.str(keys::TEXT, "");
                            keys::TEXT
                        }
                    }
                }

                IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
                    value.put(obj.key(keys::SOURCE));
                    keys::IMAGE
                }
                IrImageSource::Vendor { .. } => {
                    obj.str(keys::TEXT, "");
                    keys::TEXT
                }
            };
            obj.str(keys::TYPE, kind);
            obj.close();
        }
        IrBlock::Media {
            kind,
            source,
            name,
            cache_control,
            citations,
            context,
        } => {
            if *kind != crate::codec::ir::IrMediaKind::Document {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::block(kind.as_str()),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [media_kind = kind.as_str(),],
                    "dropping attachment on Anthropic egress: the Messages API has a `document` \
                     content block and NO audio or video block, so this attachment has no native \
                     slot; it is NOT emitted"
                );
                put_empty_text(out);
                return;
            }
            let src = match source {
                IrImageSource::Url(url) | IrImageSource::UrlWithMime { url, .. } => {
                    DocumentSource::Url(url)
                }
                IrImageSource::Base64 { media_type, data } => {
                    match prepared_document.or_else(|| inline_document_source(media_type, data)) {
                        Some(document) => DocumentSource::Inline(document),
                        None => {
                            put_empty_text(out);
                            return;
                        }
                    }
                }

                IrImageSource::Vendor { value, .. } => DocumentSource::Vendor(value),
            };
            let mut obj = Obj::open(out);
            if let Some(cc) = cache_control {
                put_cache_control(&mut obj, cc);
            }
            if let Some(enabled) = citations {
                if let Some(mut switch) = obj.obj(keys::CITATIONS) {
                    switch.bool(keys::ENABLED, *enabled);
                    switch.close();
                }
            }
            if let Some(c) = context {
                obj.str(keys::CONTEXT, c);
            }
            if let Some(out) = obj.key(keys::SOURCE) {
                match src {
                    DocumentSource::Inline(document) => document.put(out),
                    DocumentSource::Url(url) => {
                        let mut url_src = Obj::open(out);
                        url_src.str(keys::TYPE, keys::URL);
                        url_src.str(keys::URL, url);
                        url_src.close();
                    }
                    DocumentSource::Vendor(value) => value.put(Some(out)),
                }
            }
            if let Some(n) = name {
                obj.str(keys::TITLE, n);
            }
            obj.str(keys::TYPE, BLOCK_TYPE_DOCUMENT);
            obj.close();
        }
        IrBlock::Json(_) | IrBlock::HostedToolRecord { .. } => put_empty_text(out),
    }
}

/// A `tool_result`'s `content`: the sendable non-empty parts as an array, `""` when none is left.
fn put_tool_result_content(out: &mut Vec<u8>, content: &[crate::codec::ir::IrBlock]) {
    use crate::codec::ir::IrBlock;

    if content.is_empty() {
        crate::codec::wire::put_str(out, "");
        return;
    }
    let mark = out.len();
    let mut list = crate::codec::wire::Arr::open(out);
    for (index, b) in content.iter().enumerate() {
        crate::codec::drops::with_child_origin(index, || {
            let mut prepared_document = None;
            if !attachment_is_sendable(b, &mut prepared_document)
                || (matches!(b, IrBlock::Text { text, .. } if text.is_empty())
                    && b.as_search_result().is_none())
            {
                return;
            }
            match b {
                IrBlock::Json(v) => {
                    // The document's text in the plane's spelling, written as the part's string.
                    let mut scratch = crate::codec::wire::Scratch::default();
                    let document = v.to_raw(&mut scratch);
                    let mut part = list.obj();
                    part.embedded(keys::TEXT, document.canon());
                    part.str(keys::TYPE, keys::TEXT);
                    part.close();
                }
                other => put_block_prepared(list.item(), other, prepared_document),
            }
        });
    }
    let empty = list.is_empty();
    list.close();
    if empty {
        out.truncate(mark);
        crate::codec::wire::put_str(out, "");
    }
}

/// A native `search_result` request block written by the W0 writer with its original text parts.
fn put_search_result(
    out: &mut Vec<u8>,
    sr: &crate::codec::ir::IrSearchResultParts<'_>,
    block: &crate::codec::ir::IrBlock,
) {
    let mut obj = crate::codec::wire::Obj::open(out);
    if let crate::codec::ir::IrBlock::Text {
        cache_control: Some(cc),
        ..
    } = block
    {
        put_cache_control(&mut obj, cc);
    }
    if let Some(cfg) = sr.citations_config {
        cfg.put(obj.key(keys::CITATIONS));
    }
    if let Some(mut content) = obj.arr(keys::CONTENT) {
        for text in &sr.parts {
            let mut part = content.obj();
            part.str(keys::TEXT, text);
            part.str(keys::TYPE, keys::TEXT);
            part.close();
        }
        content.close();
    }
    obj.str(keys::SOURCE, sr.source);
    obj.str(keys::TITLE, sr.title);
    obj.str(keys::TYPE, BLOCK_TYPE_SEARCH_RESULT);
    obj.close();
}

/// One request message (`{content, role}`) written by the W0 writer into `out`: each block where it
/// stands, the native stash's replacements and inserts at their raw indices.
fn put_message(
    out: &mut Vec<u8>,
    msg: &crate::codec::ir::IrMessage,
    stash: Option<&MessageStash<'_>>,
    origins: &[crate::codec::ir::IrBlockOrigin],
) {
    let role_str = match msg.role {
        crate::codec::ir::IrRole::User => keys::USER,
        crate::codec::ir::IrRole::Assistant => keys::ASSISTANT,

        crate::codec::ir::IrRole::System => keys::USER,

        crate::codec::ir::IrRole::Tool => keys::USER,
    };

    let mut dropped_unsigned_thinking = 0usize;

    let mut message = crate::codec::wire::Obj::open(out);
    if let Some(mut blocks) = message.arr(keys::CONTENT) {
        let mut inserts = stash.into_iter().flat_map(|s| s.inserts.iter()).peekable();
        let mut raw = 0usize;
        for (block_index, block) in msg.content.iter().enumerate() {
            while inserts.peek().is_some_and(|((at, _), _)| *at <= raw) {
                if let Some((_, b)) = inserts.next() {
                    legacy::put(Some(blocks.item()), b);
                }
                raw += 1;
            }
            let i = raw;
            raw += 1;
            crate::codec::drops::with_block_origin(origins.get(block_index), || {
                if let crate::codec::ir::IrBlock::Thinking {
                    signature,
                    redacted: false,
                    signature_origin,
                    ..
                } = block
                {
                    let foreign = signature_origin
                        .is_some_and(|o| o != crate::codec::ir::IrSignatureOrigin::Anthropic);
                    if signature.is_none() || foreign {
                        dropped_unsigned_thinking += 1;
                        if crate::codec::drops::is_open() {
                            crate::codec::drops::writer_drop!(
                                crate::codec::drops::THINKING,
                                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                                [],
                                "dropping an assistant thinking block with no Anthropic signature"
                            );
                        }
                        return;
                    }
                }
                let mut prepared_document = None;
                if !attachment_is_sendable(block, &mut prepared_document) {
                    return;
                }
                if block.is_citation_carrier() && block.as_search_result().is_none() {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TEXT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [],
                        "dropping citations with no text on Anthropic egress: an empty text block is \
                     rejected (COH-17)"
                    );
                    return;
                }

                if let Some(original) = stash.and_then(|s| s.replacements.get(&i)) {
                    legacy::put(Some(blocks.item()), original);
                    return;
                }
                if let crate::codec::ir::IrBlock::HostedToolRecord { .. } = block {
                    warn_hosted_record_dropped();
                    return;
                }
                put_block_prepared(blocks.item(), block, prepared_document);
            });
        }
        for (_, b) in inserts {
            legacy::put(Some(blocks.item()), b);
        }
        blocks.close();
    }
    if dropped_unsigned_thinking > 0 && !crate::codec::drops::is_open() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::THINKING,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [dropped = dropped_unsigned_thinking,],
            "dropped assistant thinking block(s) with no Anthropic signature (none, or another \
             vendor's, IR-18) from anthropic request egress (anthropic rejects them with a 400)"
        );
    }
    message.str(keys::ROLE, role_str);
    message.close();
}

/// Project one IR tool onto `tools[]` as the next element of `list`. Nothing is written for a
/// hosted tool that is not Anthropic-defined (a Responses `{"type":"web_search"}` has no `name`); as
/// a function tool it would 400.
fn put_tool(list: &mut crate::codec::wire::Arr<'_>, tool: &crate::codec::ir::IrTool) {
    if let Some(hosted) = tool.hosted.as_ref().map(crate::codec::ir::IrJson::tree) {
        let anthropic_shaped = hosted
            .get(keys::TYPE)
            .and_then(|t| t.as_str())
            .is_some_and(|t| t != TOOL_TYPE_CUSTOM)
            && hosted.get(keys::NAME).and_then(|n| n.as_str()).is_some();
        if anthropic_shaped {
            legacy::put(Some(list.item()), hosted);
            return;
        }
        crate::codec::drops::writer_drop!(
            crate::codec::drops::TOOLS,
            &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
            [],
            "dropping a hosted tool on Anthropic egress: it is not an Anthropic-defined tool and has \
             no Anthropic projection"
        );
        return;
    }
    let mut obj = list.obj();
    if let Some(cc) = &tool.cache_control {
        put_cache_control(&mut obj, cc);
    }
    if let Some(desc) = &tool.description {
        obj.str(keys::DESCRIPTION, desc);
    }
    obj.canon(keys::INPUT_SCHEMA, tool.input_schema.canon());
    obj.str(keys::NAME, &tool.name);
    if let Some(strict) = tool.strict {
        obj.bool(keys::STRICT, strict);
    }
    obj.close();
}

/// Anthropic writer implementation.
///
/// `open_block_indices` is the per-stream set of IR block indices whose `content_block_start` this
/// writer wrote, and which owe a `content_block_stop`; an index is added only where the frame is
/// written. `redacted_thinking` defers its start to the delta carrying the opaque bytes, so
/// marking it at `BlockStart` could close a block the client never saw opened. `IrBlockMeta::Image`
/// is never tracked: the response wire has no `image` content block, so it projects to no frame.
/// The `BlockStop` arm carries only an index, so this set is how it tells a suppressed index from
/// an opened one. Mirrors `BedrockWriter`'s guard.
#[derive(Clone)]
pub struct AnthropicWriter {
    stream: StreamCell<AnthropicStream>,
}

/// An Anthropic stream's per-stream state (see [`AnthropicWriter`]).
#[derive(Clone)]
struct AnthropicStream {
    wire_indices: std::collections::BTreeMap<usize, usize>,
    open_block_indices: std::collections::BTreeSet<usize>,
    tool_input_started: std::collections::BTreeSet<usize>,
    invalid_tool_input: bool,
    /// This stream's `message.id`, minted once and replayed on every later `message_start`. The
    /// Anthropic reader emits `MessageStart` 1:1 with the upstream frame, so a duplicate can reach
    /// this writer; a native id is fixed for the life of the message, so the first one wins.
    message_id: Option<String>,
    /// The request id the caller's answer head states (see
    /// [`ProtocolWriter::set_stream_request_id`]); a terminal error frame names it. The first one
    /// wins, like `message_id`.
    request_id: Option<String>,
}

/// Test-only value-namespace constructor for [`AnthropicWriter`]: a `const` and a struct may
/// share a name, so test sites keep writing the bare `AnthropicWriter` literal. Production
/// builds each writer with [`AnthropicWriter::new`].
#[cfg(test)]
#[allow(non_upper_case_globals)]
#[allow(clippy::declare_interior_mutable_const)]
pub const AnthropicWriter: AnthropicWriter = AnthropicWriter::new();

impl AnthropicWriter {
    /// A fresh writer with its own empty per-stream state; production builds one per resolution.
    pub const fn new() -> Self {
        AnthropicWriter {
            stream: StreamCell::new(AnthropicStream {
                wire_indices: std::collections::BTreeMap::new(),
                open_block_indices: std::collections::BTreeSet::new(),
                tool_input_started: std::collections::BTreeSet::new(),
                invalid_tool_input: false,
                message_id: None,
                request_id: None,
            }),
        }
    }
}

impl Default for AnthropicWriter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
include!("tests/mod_anthropic_writer_helper.rs");

impl AnthropicWriter {
    /// Only blocks with an Anthropic projection consume a native content index.
    fn compact_frames(&self, mut frames: Vec<(String, Value)>) -> Vec<(String, Value)> {
        let mut stream = self.stream.lock();
        for (event, frame) in &mut frames {
            let Some(index) = frame
                .get(keys::INDEX)
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
            else {
                continue;
            };
            if event == EVT_CONTENT_BLOCK_START && !stream.wire_indices.contains_key(&index) {
                let next = stream.wire_indices.len();
                stream.wire_indices.insert(index, next);
            }
            if let Some(wire_index) = stream.wire_indices.get(&index) {
                frame[keys::INDEX] = json!(wire_index);
            }
        }
        frames
    }
    /// THE STREAM'S `message.id`: the first one wins.
    fn carried_message_id(
        &self,
        mint: impl FnOnce() -> Result<String, IrError>,
    ) -> Result<String, IrError> {
        let mut stream = self.stream.lock();
        if let Some(id) = &stream.message_id {
            return Ok(id.clone());
        }
        let id = mint()?;
        stream.message_id = Some(id.clone());
        Ok(id)
    }

    /// Latch the request id the stream's head stated; the first one wins.
    fn latch_request_id(&self, id: &str) {
        let mut stream = self.stream.lock();
        if stream.request_id.is_none() {
            stream.request_id = Some(id.to_string());
        }
    }

    /// Record that a `content_block_start` was WRITTEN for IR block `index`, so it owes a closing
    /// `content_block_stop`.
    fn mark_block_open(&self, index: usize) -> bool {
        self.stream.lock().open_block_indices.insert(index)
    }

    /// Consume the open record for `index`, returning whether this writer opened it (and so owes
    /// the closing frame).
    fn take_block_open(&self, index: usize) -> bool {
        self.stream.lock().open_block_indices.remove(&index)
    }
}

#[cfg(test)]
#[path = "tests/text_delta_sse_tests.rs"]
mod text_delta_sse_tests;

#[cfg(test)]
#[path = "tests/anthropic_hardening_tests.rs"]
mod anthropic_hardening_tests;

#[cfg(test)]
#[path = "tests/input_hardening_tests.rs"]
mod input_hardening_tests;

#[cfg(test)]
#[path = "tests/user_and_parallelism_carry_tests.rs"]
mod user_and_parallelism_carry_tests;

#[cfg(test)]
#[path = "tests/reasoning_carry_tests.rs"]
mod reasoning_carry_tests;

#[cfg(test)]
#[path = "tests/field_carry_tests.rs"]
mod field_carry_tests;

#[cfg(test)]
#[path = "tests/usage_float_tests.rs"]
mod usage_float_tests;

#[cfg(test)]
#[path = "tests/usage_census_tests.rs"]
mod usage_census_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_q57_tests.rs"]
mod ir_mapping_q57_tests;

#[cfg(test)]
#[path = "tests/ir_slot_wiring_tests.rs"]
mod ir_slot_wiring_tests;

#[cfg(test)]
#[path = "tests/ir_round3_tests.rs"]
mod ir_round3_tests;

#[cfg(test)]
#[path = "tests/hosted_record_tests.rs"]
mod hosted_record_tests;

#[cfg(test)]
#[path = "tests/stream_error_member_tests.rs"]
mod stream_error_member_tests;

#[cfg(test)]
#[path = "tests/wire_representability_tests.rs"]
mod wire_representability_tests;

#[cfg(test)]
#[path = "tests/parser_refusal_tests.rs"]
mod parser_refusal_tests;

#[cfg(test)]
#[path = "tests/audit_usage_tests.rs"]
mod audit_usage_tests;

#[cfg(test)]
#[path = "tests/performance_regression_tests.rs"]
mod performance_regression_tests;

#[cfg(test)]
#[path = "tests/number_lexeme_tests.rs"]
mod number_lexeme_tests;

#[cfg(test)]
#[path = "tests/bridge_number_tests.rs"]
mod bridge_number_tests;
