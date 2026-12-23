// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Compile-time registry in operator-visible order.

use super::{anthropic, bedrock, cohere, gemini, openai_chat, openai_responses, proto_codec};

use super::ir::provider::{Dialect, Presentation};

/// All ordered plane tables come from this one list, evaluated at compile time.
macro_rules! register {
    ($($dialect:ident),+ $(,)?) => {
        pub(crate) const DIALECTS: &[&proto_codec::DialectEntry] = &[$(&$dialect::ENTRY),+];
        pub static DECLS: &[&super::protocol::ProtocolDecl] = &[$(&$dialect::DECL),+];
        pub(crate) const PROVIDERS: &[Dialect] = &[$(*$dialect::DECL.provider),+];
        pub(crate) const PROTOCOL_AUTH: &[(&str, Presentation)] = &[
            $(($dialect::DECL.name, $dialect::DECL.provider.presentation)),+,
            (invoke::PROTOCOL, bedrock::DECL.provider.presentation),
        ];
    };
}
register!(
    anthropic,
    openai_chat,
    gemini,
    bedrock,
    openai_responses,
    cohere
);

/// The local declaration for a provider or a caller, including its ingress wire codec.
#[must_use]
pub fn decl_of(name: &str) -> Option<&'static crate::codec::protocol::ProtocolDecl> {
    super::proto_codec::entry_of(name).map(|e| e.decl)
}

/// Ingress-only registrations own neither provider configuration nor a D_PROVIDER_PROTOCOL word.
pub(crate) const CALLERS: &[&super::ir::caller::Caller] =
    &[&super::ag_ui::CALLER, &super::ui_message_stream::CALLER];

pub(crate) fn arrivals() -> impl Iterator<Item = &'static super::protocol::ProtocolDecl> {
    CALLERS
        .iter()
        .map(|c| c.entry.decl)
        .chain(DECLS.iter().copied())
}

pub(crate) fn stream_headers(name: &str) -> &'static [(&'static str, &'static str)] {
    CALLERS
        .iter()
        .find(|c| c.entry.decl.name == name)
        .map_or(&[], |c| c.headers)
}

/// Account-wide rate-limit headers are private on every lane.
pub(crate) const ACCOUNT_RESPONSE_PREFIXES: &[&str] =
    &["x-ratelimit-", anthropic::ACCOUNT_RATE_LIMIT_PREFIX];

/// Dialects bound to plane surfaces with a single native wire format.
pub(crate) const CATALOG_DEFAULT: &str = openai_chat::DECL.name;
pub(crate) const WEBHOOK_DIALECT: &str = openai_responses::DECL.name;
pub(crate) const INTERACTIONS_DIALECT: &str = gemini::DECL.name;
#[cfg(test)]
pub(crate) const DEFAULT_PROVIDER: &str = anthropic::DECL.name;
pub(crate) const INVOKE_SIGNER: &str = bedrock::DECL.name;
pub(crate) const INVOKE_BODY: &str = anthropic::DECL.name;

pub(crate) fn cache_surface(name: &str) -> Option<super::ir::prompt_cache::CacheSurface> {
    use super::ir::prompt_cache::CacheSurface;
    if name == openai_responses::DECL.name {
        Some(CacheSurface::InputItems)
    } else if name == openai_chat::DECL.name {
        Some(CacheSurface::Messages)
    } else {
        None
    }
}

pub(crate) fn requires_unique_json(name: &str) -> bool {
    name == anthropic::DECL.name
}

/// The dialects whose whole-answer reader reads the answer where it lies, over the checked document
/// (`read_response_answer`): no tree of the whole answer and no copy of it. Each reads every body as
/// its tree read does. Their usage tap reads the answer so (SR5 ASK-1): every chat dialect.
pub(crate) fn reads_response_in_place(name: &str) -> bool {
    name == openai_chat::DECL.name
        || name == gemini::DECL.name
        || name == anthropic::DECL.name
        || name == openai_responses::DECL.name
        || name == cohere::DECL.name
        || name == bedrock::DECL.name
}

/// Allocation-free variant of [`inspect_response_usage_fast`] for the live no-output-gate path.
pub(crate) fn inspect_response_usage_fast_inline(
    name: &str,
    body: &[u8],
    validated_span: Option<(usize, usize)>,
) -> Option<super::chat_handle::FastInspection> {
    if name == openai_chat::DECL.name {
        return Some(openai_chat::inspect_response_usage_only_fast(
            body,
            validated_span,
        ));
    }
    let (failed, tapped, refused) = inspect_response_usage_fast(name, body, validated_span)?;
    Some((
        failed,
        tapped.map(|opt| opt.map(super::chat_handle::FastUsage::Full)),
        refused,
    ))
}

/// Direct single-pass OpenAI Chat response validation and inline usage extraction for the
/// zero-relay `FastOpenAi` passthrough path.
pub(crate) fn inspect_openai_response_fast(body: &[u8]) -> super::chat_handle::FastInspection {
    openai_chat::inspect_response_usage_only_fast(body, None)
}

/// OpenAI Chat default egress `user-agent` header value.
pub(crate) const OPENAI_EGRESS_USER_AGENT: &str = openai_chat::DECL.egress_user_agent;

/// Usage extraction that decodes no answer, for when no output gate needs the decoded IR: every
/// chat dialect has one. OpenAI Chat's judges every body itself; any other dialect's answers only
/// for a body its whole-answer reader is sure to accept, and `None` sends every other body to that
/// reader, so what is refused, reported failed or billed is that reader's decision either way.
pub(crate) fn inspect_response_usage_fast(
    name: &str,
    body: &[u8],
    validated_span: Option<(usize, usize)>,
) -> Option<super::chat_handle::Inspection> {
    if name == openai_chat::DECL.name {
        return Some(openai_chat::inspect_response_usage_only(
            body,
            validated_span,
        ));
    }
    let (start, end) = validated_span.or_else(|| crate::codec::wire::scan::valid_span(body))?;
    if requires_unique_json(name) && crate::codec::json::validate_unique_json(body).is_err() {
        return None;
    }
    let doc = crate::codec::wire::Raw::new(&body[start..end]);
    let usage = if name == anthropic::DECL.name {
        anthropic::response_usage_only(doc)
    } else if name == gemini::DECL.name {
        gemini::response_usage_only(doc)
    } else if name == bedrock::DECL.name {
        bedrock::response_usage_only(doc)
    } else if name == openai_responses::DECL.name {
        openai_responses::response_usage_only(body, doc)
    } else if name == cohere::DECL.name {
        cohere::response_usage_only(doc)
    } else {
        None
    };
    Some((false, Ok(Some(usage?)), false))
}

pub(crate) fn has_terminal_usage_snapshot(name: &str) -> bool {
    name == openai_responses::DECL.name
}

/// The Responses tool-usage capture over one stream frame (its bridge tree, built only for a
/// Responses stream).
pub(crate) fn capture_tool_usage(
    name: &str,
    frame: proto_codec::StreamFrame<'_>,
    accepted_terminal: bool,
    state: &mut super::ir::StreamDecodeState,
    last_usage: &mut Option<super::ir::IrUsage>,
) {
    if name == openai_responses::DECL.name
        && openai_responses::tool_usage::watches_event(frame.event(), accepted_terminal)
    {
        openai_responses::tool_usage::capture_tool_usage(
            frame.event(),
            frame.tree(),
            accepted_terminal,
            state,
            last_usage,
        );
    }
}

pub(crate) fn mask_ambiguous_usage(name: &str, wire: &[u8], value: &mut serde_json::Value) {
    if name == openai_responses::DECL.name {
        openai_responses::tool_usage::mask_ambiguous(wire, value);
    }
}

pub(crate) fn prepare_stream_event(name: &str, wire: &[u8], event: &str, value: &mut Value) {
    if name == openai_responses::DECL.name {
        openai_responses::prepare_stream_event(wire, event, value);
    }
}

pub(crate) use bedrock::gemini_stream::GeminiStream as BedrockGeminiStream;
pub(crate) use bedrock::redacted_stream::{RedactedStream, RedactedStreamError};
pub(crate) const BEDROCK_METADATA_EVENT: &str = bedrock::ET_METADATA;
pub(crate) use cohere::CohereStreamCitations;
pub(crate) use gemini::handler::{
    prepare_speech_response as prepare_gemini_speech, BATCH_EMBED_CONTENTS_ACTION,
    EMBED_CONTENT_ACTION,
};
pub(crate) use gemini::{
    observe_native_stream_usage, prepare_validated_tool_choice, stream_field, StreamFailure,
    StreamField, StreamUsage,
};
pub(crate) use openai_chat::{
    read_stream_done as chat_stream_done, StreamTools, MAX_COMPLETION_TOKENS_SENTINEL,
};

/// An OpenAI Chat stream frame's in-band error (the dialect's tree read, over the frame's bridge
/// tree).
pub(crate) fn chat_stream_error(
    frame: proto_codec::StreamFrame<'_>,
) -> Option<super::protocol::IrError> {
    openai_chat::read_native_stream_error(frame.tree())
}

/// An OpenAI Chat stream frame's reported usage (the dialect's tree read, over the frame's bridge
/// tree).
pub(crate) fn chat_stream_usage(frame: proto_codec::StreamFrame<'_>) -> Option<super::ir::IrUsage> {
    openai_chat::read_native_stream_usage(frame.tree())
}

/// A native Gemini stream frame observed for its usage and failure, read where it lies (no bridge
/// tree).
pub(crate) fn observe_stream_frame_usage(
    frame: proto_codec::StreamFrame<'_>,
    usage: &mut StreamUsage,
) -> Option<super::protocol::IrError> {
    observe_native_stream_usage(frame.raw(), usage)
}
pub(crate) use openai_responses::stream_event_name as responses_stream_event_name;
pub(crate) const MIN_RESPONSES_OUTPUT_TOKENS: u32 = openai_responses::MIN_OUTPUT_TOKENS;

pub(crate) fn embeddings_with_id(
    host: &dyn super::cells::CodecHost,
    name: &str,
    response: &super::ir::embeddings::EmbeddingsResp,
) -> Result<Option<super::ir::embeddings::EmbeddingsResp>, super::protocol::IrError> {
    if name == cohere::DECL.name {
        cohere::handler::embeddings_response_with_id(host, response)
    } else {
        Ok(None)
    }
}

pub(crate) fn multipart_transcription(name: &str) -> bool {
    name == openai_chat::DECL.name
}

pub(crate) use openai_chat::handler::{
    truncated_embeddings_usage, PATH_AUDIO_TRANSCRIPTIONS as TRANSCRIPT_PATH,
    PATH_AUDIO_TRANSLATIONS as TRANSLATION_PATH,
};
pub(crate) use openai_chat::model_object as default_model_object;

pub(crate) use anthropic::handler::count_refusal as native_operation_refusal;

pub(crate) fn model_source(
    decl: &super::protocol::ProtocolDecl,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> Result<super::ir::arrival::ModelSource, super::ir::arrival::PathError> {
    if let Some(caller) = CALLERS.iter().find(|c| c.entry.decl.name == decl.name) {
        caller.path.model_source(path)
    } else if decl.name == gemini::DECL.name {
        gemini::model_source(path, query, body)
    } else if decl.name == bedrock::DECL.name {
        bedrock::model_source(path, body)
    } else {
        Ok(super::ir::arrival::ModelSource::Body)
    }
}

pub(crate) use bedrock::invoke;

pub(crate) use openai_responses::webhook;

pub(crate) fn note_unbilled_image_metadata(name: &str) {
    if name == gemini::DECL.name {
        gemini::handler::note_unbilled_usage_metadata();
    }
}

/// The stable registration order of the native, shared and admin routes.
pub(crate) const ROUTES: &[super::ir::surface::Route] = &[
    anthropic::routes::MESSAGES,
    openai_chat::routes::CHAT,
    openai_responses::routes::RESPONSES,
    cohere::routes::COHERE,
    gemini::routes::GEMINI_BETA,
    gemini::routes::GEMINI_STABLE,
    bedrock::routes::BEDROCK,
    bedrock::routes::BEDROCK_INVOKE_STREAM,
    bedrock::routes::BEDROCK_COUNT_TOKENS,
    bedrock::routes::BEDROCK_CONVERSE,
    bedrock::routes::BEDROCK_CONVERSE_STREAM,
    super::ir::surface::CATALOG,
    super::ir::surface::CATALOG_BETA,
    super::ir::surface::MODEL,
    openai_responses::routes::WEBHOOK,
    gemini::routes::INTERACTIONS,
    gemini::routes::INTERACTION,
    gemini::routes::RECOVERY,
    anthropic::routes::NAMED,
    anthropic::routes::ADHOC,
    openai_chat::routes::EMBEDDINGS,
    openai_chat::routes::MODERATIONS,
    openai_chat::routes::IMAGES,
    openai_chat::routes::TRANSCRIPTIONS,
    openai_chat::routes::TRANSLATIONS,
    openai_chat::routes::SPEECH,
    cohere::routes::COHERE_EMBED,
    cohere::routes::COHERE_RERANK,
    super::ir::surface::ADMIN_POOLS,
    super::ir::surface::ADMIN_MODELS,
    anthropic::routes::COUNT_TOKENS,
    super::ag_ui::CALLER.route,
    super::ui_message_stream::CALLER.route,
];

/// The head rung of the dialect ladder (`arrive::detect`; 1.5.5 proto/detect.rs), in its order, as the
/// entry-span rules core reads first (docs/observability.md: the entry is chosen by head fields first,
/// then the path): a SigV4 `authorization` reads as Bedrock, which opens a span only on the two
/// Converse routes (their own); `anthropic-version`, `anthropic-beta` and `x-api-key` read as
/// Anthropic, which opens none; `x-goog-api-key` reads as Gemini, `gemini_ingress`.
pub(crate) const HEAD_SPANS: &[super::ir::surface::HeadRule] = &[
    (
        "authorization",
        Some("AWS4-HMAC-SHA256"),
        None,
        &[
            super::ir::surface::id::BEDROCK_CONVERSE,
            super::ir::surface::id::BEDROCK_CONVERSE_STREAM,
        ],
    ),
    ("anthropic-version", None, None, &[]),
    ("anthropic-beta", None, None, &[]),
    ("x-goog-api-key", None, Some("gemini_ingress"), &[]),
    ("x-api-key", None, None, &[]),
];

/// The dialect a refusal on `route` is rendered in when neither its head nor its path names one: the
/// dialect of a route that states its refusal envelope (`Route::refusal_envelope`). Bedrock's runtime
/// operations are each that dialect's own, so a refusal on any of them wears Bedrock's words and status
/// (403 to an unverified caller), never the residual default's. The path ladder alone names only the
/// Converse and `invoke` operations (`bedrock::claims`), and an unverified caller presents no SigV4
/// head, so InvokeModelWithResponseStream and CountTokens rest on this. `None` for every other route.
pub(crate) fn refusal_protocol(route: u32) -> Option<&'static str> {
    use super::ir::surface::id;
    matches!(
        route,
        id::BEDROCK
            | id::BEDROCK_INVOKE_STREAM
            | id::BEDROCK_COUNT_TOKENS
            | id::BEDROCK_CONVERSE
            | id::BEDROCK_CONVERSE_STREAM
    )
    .then_some(bedrock::DECL.name)
}

use super::{carry::Hook, ir::IrRequest};
use serde_json::Value;

impl Hook {
    pub(super) fn read(self, raw: &Value, ir: &mut IrRequest) {
        use openai_chat::slots;
        match self {
            Hook::ChatModalities => slots::read_modalities(raw, ir),
            Hook::ChatWebSearch => slots::read_web_search(raw, ir),
        }
    }

    /// The hook's member for `req` written onto `out`; `false` (nothing written) when it writes none.
    pub(super) fn write_into(self, req: &IrRequest, out: &mut Vec<u8>) -> bool {
        use openai_chat::slots;
        match self {
            Hook::ChatModalities => slots::write_modalities_into(req, out),
            Hook::ChatWebSearch => slots::write_web_search_into(req, out),
        }
    }

    /// [`Self::write_into`] as the tree a tree sink holds (the carry's map sink and its nested
    /// paths; the byte sink takes the bytes as they are).
    pub(super) fn write(self, req: &IrRequest) -> Option<Value> {
        let mut out = Vec::new();
        if !self.write_into(req, &mut out) {
            return None;
        }
        crate::codec::json::legacy::parse(&out).ok()
    }
}

pub const PROTO_ANTHROPIC: &str = anthropic::DECL.name;

pub const PROTO_OPENAI: &str = openai_chat::DECL.name;

pub const PROTO_GEMINI: &str = gemini::DECL.name;

pub const PROTO_BEDROCK: &str = bedrock::DECL.name;

pub const PROTO_COHERE: &str = cohere::DECL.name;

pub const PROTO_RESPONSES: &str = openai_responses::DECL.name;

pub(crate) use gemini::native as native_observations;
