// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Gemini `RequestHandler` + cells. Single and batched embeddings.

use super::{
    COUNT_LABEL, FIELD_ASPECT_RATIO, FIELD_BYTES_BASE64_ENCODED, FIELD_CACHED_CONTENT_TOKEN_COUNT,
    FIELD_CANDIDATES, FIELD_CANDIDATES_TOKEN_COUNT, FIELD_CONTENTS, FIELD_FINISH_REASON,
    FIELD_FUNCTION_CALL, FIELD_FUNCTION_RESPONSE, FIELD_GENERATE_CONTENT, FIELD_GENERATION_CONFIG,
    FIELD_GUIDANCE_SCALE, FIELD_INLINE_DATA, FIELD_INLINE_DATA_SNAKE, FIELD_MIME_TYPE,
    FIELD_MIME_TYPE_SNAKE, FIELD_NEGATIVE_PROMPT, FIELD_OUTPUT_DIMENSIONALITY, FIELD_PARTS,
    FIELD_PERSON_GENERATION, FIELD_PREDICTIONS, FIELD_PROMPT_TOKEN_COUNT,
    FIELD_RESPONSE_MODALITIES, FIELD_SAMPLE_COUNT, FIELD_SAMPLE_IMAGE_SIZE,
    FIELD_STREAM_GENERATE_CONTENT, FIELD_SYSTEM_INSTRUCTION, FIELD_TOTAL_TOKEN_COUNT,
    FIELD_USAGE_METADATA, FIELD_VALUES, GEMINI_AUDIO, GEMINI_FINISH_STOP,
};
use super::{FIELD_EMBEDDINGS, FIELD_REQUESTS, FIELD_THOUGHT};
use crate::codec::cells::{CodecError, IngressReject, RequestHandler};
use crate::codec::ir::audio::{SpeechResp, TranscriptionResp};
use crate::codec::ir::embeddings::{
    EmbInput, EmbeddingItem, EmbeddingsOrigin, EmbeddingsReq, EmbeddingsResp, EncFmt, VectorData,
};
use crate::codec::keys;
use crate::codec::leaf_codec::LeafCodec;

#[cfg(test)]
use crate::codec::cells::OperationHandler;
use crate::codec::cells::{EgressCtx, WireBody};
use crate::codec::framework::{MediaBlob, MediaPayload, PcmParams};
use crate::codec::json::legacy;
use crate::codec::wire::{self, Raw, Str};
use crate::codec::wire::{put_str, put_str_parts, Obj};
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::bounded::SlabBytes;
use busbar_plugin_sdk::media::base64_encode;
use bytes::Bytes;

pub struct GeminiRequestHandler;
/// This protocol's own chat instance; remove it and the registry arm and chat 404s via the
/// standard no-handler path.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(COUNT_LABEL);
static EMB: GeminiEmbeddings = GeminiEmbeddings;
static IMG: GeminiImage = GeminiImage;
static TRANSCRIPTION: GeminiTranscription = GeminiTranscription;
static SPEECH: GeminiSpeech = GeminiSpeech;

/// Gemini's row of the support matrix, as data. A verb absent from it is the standard no-handler
/// 404: Gemini has no moderation/rerank surface.
static CELLS: &[crate::codec::cells::Cell] = &[
    (OpVerb::CHAT, &CHAT),
    (OpVerb::EMBEDDINGS, &EMB),
    (OpVerb::IMAGE, &IMG),
    (OpVerb::TRANSCRIPTION, &TRANSCRIPTION),
    (OpVerb::SPEECH, &SPEECH),
];

pub(crate) const EMBED_CONTENT_ACTION: &str = "embedContent";
pub(crate) const BATCH_EMBED_CONTENTS_ACTION: &str = "batchEmbedContents";

/// The `:verb` suffix of each verb's egress URL, keyed by this protocol's verb constants. The three
/// that ride `generateContent` are absent (that is the fallback below, which also decides the two
/// stream-aware ones).
static ACTIONS: &[(OpVerb, &str)] = &[
    (OpVerb::EMBEDDINGS, EMBED_CONTENT_ACTION),
    (OpVerb::IMAGE, "predict"),
];

impl RequestHandler for GeminiRequestHandler {
    dialect_identity!(COUNT_LABEL);
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String) {
        out.push_str(ctx.path_base.unwrap_or("/v1beta/models"));
        out.push('/');
        crate::codec::framework::push_model_path(out, ctx.model);
        out.push(':');
        if let Some(action) = crate::codec::framework::path_of(ACTIONS, ctx.operation) {
            out.push_str(action);
            return;
        }

        let stream_aware =
            [OpVerb::CHAT, OpVerb::TRANSCRIPTION, OpVerb::SPEECH].contains(&ctx.operation);
        if stream_aware && ctx.stream {
            // The plane reads a Gemini far end's stream only as server-sent events (the JSON-array
            // framer re-frames those events for a caller that asked for an array), so a stream is
            // always asked for with `alt=sse`, whoever the caller is.
            let (key, value) = super::STREAM_QUERY;
            out.push_str(FIELD_STREAM_GENERATE_CONTENT);
            out.push('?');
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            return;
        }
        out.push_str(FIELD_GENERATE_CONTENT);
    }
    fn resolve_operation(&self, path: &str, body: &[u8]) -> Option<OpVerb> {
        let (_, action) = model_and_action(path).ok()?;
        match action {
            "embedContent" | "batchEmbedContents" => return Some(OpVerb::EMBEDDINGS),
            "predict" => return Some(OpVerb::IMAGE),
            FIELD_GENERATE_CONTENT | FIELD_STREAM_GENERATE_CONTENT => {}
            _ => return None,
        }

        if let Ok(request) = wire::document(body) {
            let [gen_camel, gen_snake] =
                request.pick([FIELD_GENERATION_CONFIG, "generation_config"]);
            let audio_out = [gen_camel, gen_snake].into_iter().flatten().any(|cfg| {
                let [mod_camel, mod_snake] =
                    cfg.pick([FIELD_RESPONSE_MODALITIES, "response_modalities"]);
                [mod_camel, mod_snake]
                    .into_iter()
                    .flatten()
                    .any(|modalities| {
                        modalities
                            .elems()
                            .any(|value| value.str().is_some_and(|mode| mode.is(GEMINI_AUDIO)))
                    })
            });
            if audio_out {
                return Some(OpVerb::SPEECH);
            }
            if content_parts(request)
                .filter_map(inline_data)
                .any(|data| audio_mime(data).is_some())
                && !is_conversation(request)
            {
                return Some(OpVerb::TRANSCRIPTION);
            }
        }
        Some(OpVerb::CHAT)
    }
    fn path_model<'p>(&self, path: &'p str) -> Option<&'p str> {
        model_and_action(path).ok().map(|(model, _)| model)
    }
}

/// Borrow the URL model and action, or return the malformed resource for the Gemini error.
pub(crate) fn model_and_action(path: &str) -> Result<(&str, &str), &str> {
    let (_, resource) = path.split_once("/models/").ok_or("")?;
    resource
        .rsplit_once(':')
        .filter(|(model, action)| {
            !model.is_empty()
                && !action.is_empty()
                && *model != "."
                && *model != ".."
                && !model.bytes().any(|b| {
                    b <= 0x1f || b == 0x7f || matches!(b, b'/' | b'?' | b'#' | b'\\' | b':')
                })
        })
        .ok_or(resource)
}

fn content_parts(request: Raw<'_>) -> impl Iterator<Item = Raw<'_>> {
    request
        .member(FIELD_CONTENTS)
        .into_iter()
        .flat_map(Raw::elems)
        .filter_map(|content| content.member(FIELD_PARTS))
        .flat_map(Raw::elems)
}

/// Whether the request asks for more than a transcript of its audio: it carries a system
/// instruction, tools or a tool config, an earlier model or tool turn, or a call or its result.
/// A transcription request can hold none of these, so reading one as a transcription would lose them.
fn is_conversation(request: Raw<'_>) -> bool {
    let instructed = request
        .pick([
            FIELD_SYSTEM_INSTRUCTION,
            "system_instruction",
            keys::TOOLS,
            keys::TOOL_CONFIG,
            "tool_config",
        ])
        .into_iter()
        .flatten()
        .any(|member| !member.is_null());
    let answered = |content: Raw<'_>| {
        content
            .member(keys::ROLE)
            .and_then(Raw::str)
            .is_some_and(|role| {
                role.is(keys::MODEL) || role.is(keys::FUNCTION) || role.is(keys::TOOL)
            })
    };
    let calls = |part: Raw<'_>| {
        part.pick([
            FIELD_FUNCTION_CALL,
            "function_call",
            FIELD_FUNCTION_RESPONSE,
            "function_response",
        ])
        .into_iter()
        .flatten()
        .any(|member| !member.is_null())
    };
    instructed
        || request
            .member(FIELD_CONTENTS)
            .into_iter()
            .flat_map(Raw::elems)
            .any(answered)
        || content_parts(request).any(calls)
}

fn inline_data(part: Raw<'_>) -> Option<Raw<'_>> {
    let [snake, camel] = part.pick([FIELD_INLINE_DATA_SNAKE, FIELD_INLINE_DATA]);
    snake.or(camel)
}

fn audio_mime(data: Raw<'_>) -> Option<Str<'_>> {
    let [snake, camel] = data.pick([FIELD_MIME_TYPE_SNAKE, FIELD_MIME_TYPE]);
    let mime = snake.or(camel)?.str()?;
    let prefix = b"audio/";
    mime.decoded()
        .take(prefix.len())
        .map(|byte| byte.to_ascii_lowercase())
        .eq(prefix.iter().copied())
        .then_some(mime)
}

/// Gemini transcription: audio understood via `models/{id}:generateContent` with inline audio.
struct GeminiTranscription;

leaf_op! {
    GeminiTranscription: COUNT_LABEL,
    TranscriptionReqHandle = read_transcription_request,
    TranscriptionRespHandle = read_transcription_response;
    // Metered in its own dialect as across one: a same-dialect transcription's body is buffered so
    // the relay bills the `usageMetadata` it reports through the same table the translated path
    // uses ([`transcription_usage`]); without the tap the relay ended with no usage at all.
    fn taps_usage(&self) -> bool {
        true
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = wire::document(body).ok()?;
        transcription_usage(value)
            .ok()
            .flatten()
            .map(|u| busbar_plugin_sdk::billing::Billing::Tokens(u.to_token_usage()))
    }
}

/// Synthetic leading directives. The reader recognizes the previous translation spelling for
/// requests emitted by older versions.
const TRANSCRIBE_INSTRUCTION: &str = "Transcribe the following audio verbatim.";
const TRANSLATE_INSTRUCTION: &str = "Translate the following audio into English text.";
const LEGACY_TRANSLATE_INSTRUCTION: &str = "Translate the following audio to text.";

/// A media payload as the base64 text the wire carries: borrowed when it already is base64, encoded
/// once otherwise.
fn b64_payload(payload: &MediaPayload) -> std::borrow::Cow<'_, str> {
    match payload {
        MediaPayload::B64(s) => std::borrow::Cow::Borrowed(s.as_str()),
        MediaPayload::Bytes(b) => std::borrow::Cow::Owned(base64_encode(b)),
    }
}

/// IR to Gemini transcription request wire ([`GeminiTranscription::write_request`]): Gemini's
/// `GenerateContentRequest` with one user `Content` whose `Part`s are the operation's directive
/// (transcribe or translate), the caller's own `prompt` as a text part, then the audio as
/// `inlineData` (`{mimeType, data}`, the discovery document's spelling). Written once, members in
/// key order.
pub fn write_transcription_request(r: &crate::codec::ir::audio::TranscriptionReq) -> Bytes {
    wire::stage::request_bytes(|out| transcription_request_into(r, out))
}

/// [`write_transcription_request`]'s body, written onto `out`.
fn transcription_request_into(r: &crate::codec::ir::audio::TranscriptionReq, out: &mut Vec<u8>) {
    let (mime, data) = match &r.audio {
        Some(blob) => (blob.mime_type.as_str(), b64_payload(&blob.payload)),
        None => ("", std::borrow::Cow::Borrowed("")),
    };
    let mut body = Obj::open(out);
    if let Some(mut contents) = body.arr(FIELD_CONTENTS) {
        let mut content = contents.obj();
        if let Some(mut parts) = content.arr(FIELD_PARTS) {
            let mut part = parts.obj();
            if let Some(slot) = part.key(keys::TEXT) {
                match r.target_language.as_deref() {
                    None => put_str(slot, TRANSCRIBE_INSTRUCTION),
                    Some("en") => put_str(slot, TRANSLATE_INSTRUCTION),
                    Some(language) => put_str_parts(
                        slot,
                        &["Translate the following audio into ", language, " text."],
                    ),
                }
            }
            part.close();
            if let Some(prompt) = r.prompt.as_deref().filter(|prompt| !prompt.is_empty()) {
                let mut part = parts.obj();
                part.str(keys::TEXT, prompt);
                part.close();
            }
            let mut part = parts.obj();
            if let Some(mut inline) = part.obj(FIELD_INLINE_DATA) {
                inline.str(keys::DATA, &data);
                inline.str(FIELD_MIME_TYPE, mime);
                inline.close();
            }
            part.close();
            parts.close();
        }
        content.str(keys::ROLE, keys::USER);
        content.close();
        contents.close();
    }
    if let Some(t) = r.temperature {
        if let Some(mut config) = body.obj(FIELD_GENERATION_CONFIG) {
            if let Some(slot) = config.key("temperature") {
                legacy::write_into(slot, &t);
            }
            config.close();
        }
    }
    body.close();
}

/// One `candidates[0]` whose content is the model's `part` and whose finish reason is `STOP`.
fn write_model_candidate(body: &mut Obj<'_, '_>, part: impl FnOnce(&mut Obj<'_, '_>)) {
    if let Some(mut candidates) = body.arr(FIELD_CANDIDATES) {
        let mut candidate = candidates.obj();
        if let Some(mut content) = candidate.obj(keys::CONTENT) {
            if let Some(mut parts) = content.arr(FIELD_PARTS) {
                let mut first = parts.obj();
                part(&mut first);
                first.close();
                parts.close();
            }
            content.str(keys::ROLE, keys::MODEL);
            content.close();
        }
        candidate.str(FIELD_FINISH_REASON, GEMINI_FINISH_STOP);
        candidate.close();
        candidates.close();
    }
}

/// IR to Gemini transcription response wire ([`GeminiTranscription::write_response`]).
pub fn write_transcription_response(r: &crate::codec::ir::audio::TranscriptionResp) -> WireBody {
    WireBody::json(wire::stage::answer_slab(|out| {
        transcription_response_into(r, out);
        true
    }))
}

/// [`write_transcription_response`]'s body, written onto `out`.
fn transcription_response_into(r: &crate::codec::ir::audio::TranscriptionResp, out: &mut Vec<u8>) {
    let mut body = Obj::open(out);
    write_model_candidate(&mut body, |part| part.str(keys::TEXT, &r.text));
    if let Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) = &r.usage {
        // Google's `promptTokenCount` includes the cached slice, so the uncached input and the
        // cache classes are summed back into it; `candidatesTokenCount` carries `output`, which
        // includes thinking, as the chat echo does. The tool-use prompt tokens are their own class,
        // never input, so they never echo inside the prompt (transcription requests carry no
        // tools; the term is not re-emitted here).
        if let Some(mut usage) = body.obj(FIELD_USAGE_METADATA) {
            if let Some(cached) = t.cache_read {
                usage.num(
                    FIELD_CACHED_CONTENT_TOKEN_COUNT,
                    crate::codec::usage_count::wire_token_count_out(t, "cache_read", cached),
                );
            }
            usage.num(
                FIELD_CANDIDATES_TOKEN_COUNT,
                crate::codec::usage_count::wire_token_count_out(t, "output", t.output),
            );
            usage.num(FIELD_PROMPT_TOKEN_COUNT, r.wire_input_tokens(t));
            usage.num(FIELD_TOTAL_TOKEN_COUNT, r.wire_total_tokens(t));
            usage.close();
        }
    }
    body.close();
}

/// Gemini speech (TTS): `models/{id}:generateContent` with `responseModalities: [AUDIO]`. It returns
/// inline base64 audio in its JSON response.
struct GeminiSpeech;

leaf_op! {
    GeminiSpeech: COUNT_LABEL,
    SpeechReqHandle = read_speech_request,
    SpeechRespHandle = read_speech_response;
    // Metered like a transcription: Gemini prices speech by the tokens its answer's `usageMetadata`
    // reports, so a same-dialect relay buffers the body and reads them.
    fn taps_usage(&self) -> bool {
        true
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = wire::document(body).ok()?;
        transcription_usage(value)
            .ok()
            .flatten()
            .map(|u| busbar_plugin_sdk::billing::Billing::Tokens(u.to_token_usage()))
    }
}

/// One named prebuilt speaker's `voiceConfig: {prebuiltVoiceConfig: {voiceName}}` member of
/// `config` (the single speaker's config, and each multi-speaker entry's beside its `speaker`).
fn write_prebuilt_speaker(config: &mut Obj<'_, '_>, name: &str) {
    if let Some(mut voice) = config.obj("voiceConfig") {
        if let Some(mut prebuilt) = voice.obj("prebuiltVoiceConfig") {
            prebuilt.str("voiceName", name);
            prebuilt.close();
        }
        voice.close();
    }
}

/// IR to Gemini TTS request wire ([`GeminiSpeech::write_request`]).
pub fn write_speech_request(r: &crate::codec::ir::audio::SpeechReq) -> Bytes {
    wire::stage::request_bytes(|out| speech_request_into(r, out))
}

/// [`write_speech_request`]'s body, written onto `out`.
fn speech_request_into(r: &crate::codec::ir::audio::SpeechReq, out: &mut Vec<u8>) {
    let mut body = Obj::open(out);
    if let Some(mut contents) = body.arr(FIELD_CONTENTS) {
        let mut content = contents.obj();
        if let Some(mut parts) = content.arr(FIELD_PARTS) {
            let mut part = parts.obj();
            if let Some(slot) = part.key(keys::TEXT) {
                match &r.instructions {
                    Some(instr) if !instr.trim().is_empty() => {
                        put_str_parts(slot, &[instr.trim(), ": ", &r.input]);
                    }
                    _ => put_str(slot, &r.input),
                }
            }
            part.close();
            parts.close();
        }
        content.str(keys::ROLE, keys::USER);
        content.close();
        contents.close();
    }
    if let Some(mut config) = body.obj(FIELD_GENERATION_CONFIG) {
        if let Some(mut modalities) = config.arr(FIELD_RESPONSE_MODALITIES) {
            modalities.str(GEMINI_AUDIO);
            modalities.close();
        }
        if let Some(mut speech) = config.obj("speechConfig") {
            if r.speakers.is_empty() {
                write_prebuilt_speaker(&mut speech, &r.timbre);
            } else if let Some(mut multi) = speech.obj("multiSpeakerVoiceConfig") {
                if let Some(mut configs) = multi.arr("speakerVoiceConfigs") {
                    for (speaker, timbre) in &r.speakers {
                        let mut entry = configs.obj();
                        entry.str(keys::SPEAKER, speaker);
                        write_prebuilt_speaker(&mut entry, timbre);
                        entry.close();
                    }
                    configs.close();
                }
                multi.close();
            }
            speech.close();
        }
        config.close();
    }
    body.close();
}

/// IR to Gemini TTS response wire ([`GeminiSpeech::write_response`]).
pub fn write_speech_response(r: &SpeechResp) -> WireBody {
    WireBody::json(wire::stage::answer_slab(|out| {
        speech_response_into(r, out);
        true
    }))
}

/// [`write_speech_response`]'s body, written onto `out`.
fn speech_response_into(r: &SpeechResp, out: &mut Vec<u8>) {
    let (data, mime) = match &r.audio {
        Some(blob) => (b64_payload(&blob.payload), blob.mime_type.as_str()),
        None => (std::borrow::Cow::Borrowed(""), keys::AUDIO_MPEG),
    };
    let mut body = Obj::open(out);
    write_model_candidate(&mut body, |part| {
        if let Some(mut inline) = part.obj(FIELD_INLINE_DATA) {
            inline.str(keys::DATA, &data);
            inline.str(FIELD_MIME_TYPE, mime);
            inline.close();
        }
    });
    body.close();
}

/// Gemini/Imagen image generation (`models/{id}:predict`): prompt in, `predictions[].bytesBase64Encoded`
struct GeminiImage;

leaf_op! {
    GeminiImage: COUNT_LABEL,
    ImageReqHandle = read_image_request,
    ImageRespHandle = read_image_response;
    // A `:predict` PredictRequest is `instances` and `parameters` alone: the model rides the path.
    fn egress_body_names_model(&self) -> bool {
        false
    }
    // Buffer the same-protocol non-stream 2xx body so the relay reads it with this op's reader:
    // Imagen is priced per image, so the answer bills its `images` count and a `usageMetadata`
    // beside it is never a billing basis (see `note_unbilled_usage_metadata`).
    fn taps_usage(&self) -> bool {
        true
    }
    // An Imagen answer carries no token usage, so the tap reads nothing: the relay's one
    // `read_response` bills the image count (and notes an ignored `usageMetadata` once), instead
    // of the body being read twice.
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        _body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        Ok(None)
    }
    // Nothing on an Imagen answer bills when its predictions do not read: `usageMetadata` is not
    // the charge. Every caller reaches this only where the body's reader already ran (and noted),
    // or on a projection that holds no predictions, so this neither parses nor logs.
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        None
    }

}

/// IR to Imagen `:predict` request wire ([`GeminiImage::write_request`]).
pub fn write_image_request(r: &crate::codec::ir::image::ImageReq) -> Bytes {
    wire::stage::request_bytes(|out| image_request_into(r, out))
}

/// [`write_image_request`]'s body, written onto `out`.
fn image_request_into(r: &crate::codec::ir::image::ImageReq, out: &mut Vec<u8>) {
    let mut body = Obj::open(out);
    if let Some(mut instances) = body.arr("instances") {
        let mut instance = instances.obj();
        instance.str("prompt", r.prompt.as_deref().unwrap_or_default());
        instance.close();
        instances.close();
    }
    if let Some(mut params) = body.obj(keys::PARAMETERS) {
        if let Some(a) = &r.aspect_ratio {
            params.str(FIELD_ASPECT_RATIO, a);
        }
        if let Some(g) = r.guidance_scale {
            if let Some(slot) = params.key(FIELD_GUIDANCE_SCALE) {
                legacy::write_into(slot, &g);
            }
        }
        if let Some(neg) = &r.negative_prompt {
            params.str(FIELD_NEGATIVE_PROMPT, neg);
        }
        if let Some(p) = &r.person_generation {
            params.str(FIELD_PERSON_GENERATION, p);
        }
        params.u64(FIELD_SAMPLE_COUNT, u64::from(r.n.unwrap_or(1)));
        if let Some(tier) = &r.image_size_tier {
            params.str(FIELD_SAMPLE_IMAGE_SIZE, tier);
        }
        if let Some(seed) = r.seed {
            params.u64(keys::SEED, seed);
        }
        params.close();
    }
    body.close();
}

/// IR to Imagen `:predict` response wire ([`GeminiImage::write_response`]). An image with neither
/// valid bytes nor a Cloud Storage object writes no answer.
pub fn write_image_response(r: &crate::codec::ir::image::ImageResp) -> WireBody {
    WireBody::json(wire::stage::answer_slab(|out| image_response_into(r, out)))
}

/// [`write_image_response`]'s body, written onto `out`; `false` (no answer) when an image has
/// neither valid bytes nor a Cloud Storage object.
fn image_response_into(r: &crate::codec::ir::image::ImageResp, out: &mut Vec<u8>) -> bool {
    let mut body = Obj::open(out);
    if let Some(mut predictions) = body.arr(FIELD_PREDICTIONS) {
        for img in &r.images {
            let b64 = img.b64.as_deref().filter(|b64| valid_prediction_bytes(b64));
            let gcs_uri = img.url.as_deref().filter(|url| is_gcs_object_uri(url));
            if b64.is_none() && gcs_uri.is_none() {
                return false;
            }
            let mut p = predictions.obj();
            if let Some(b64) = b64 {
                p.str(FIELD_BYTES_BASE64_ENCODED, b64);
            }
            if let Some(gcs_uri) = gcs_uri {
                p.str("gcsUri", gcs_uri);
            }
            p.str(
                FIELD_MIME_TYPE,
                img.mime_type.as_deref().unwrap_or("image/png"),
            );
            p.close();
        }
        predictions.close();
    }
    body.close();
    true
}

/// Validate the bytes carrier without allocating a decoded copy of the image.
fn valid_prediction_bytes(b64: &str) -> bool {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    let engine = if b64.ends_with('=') {
        &STANDARD
    } else {
        &STANDARD_NO_PAD
    };
    !b64.is_empty()
        && std::io::copy(
            &mut base64::read::DecoderReader::new(b64.as_bytes(), engine),
            &mut std::io::sink(),
        )
        .is_ok()
}

fn is_gcs_object_uri(url: &str) -> bool {
    url.strip_prefix("gs://")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(bucket, object)| {
            is_gcs_bucket_reference(bucket)
                && (1..=1024).contains(&object.len())
                && !matches!(object, "." | "..")
                && !object.contains(['\r', '\n'])
        })
}

/// Validate a read reference using the Cloud Storage SDK's bucket rules. Google-owned
/// names and dotted components with underscores can appear in existing object locators.
fn is_gcs_bucket_reference(bucket: &str) -> bool {
    let components = bucket.split('.');
    let alphanumeric = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    (3..=222).contains(&bucket.len())
        && bucket.starts_with(alphanumeric)
        && bucket.ends_with(alphanumeric)
        && bucket
            .chars()
            .all(|ch| alphanumeric(ch) || matches!(ch, '-' | '_' | '.'))
        && components.clone().all(|component| component.len() <= 63)
        && !(components.count() == 4
            && bucket
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.'))
}

/// Gemini embeddings via `:embedContent` or `:batchEmbedContents`.
struct GeminiEmbeddings;

leaf_op! {
    GeminiEmbeddings: COUNT_LABEL,
    EmbeddingsReqHandle = read_embeddings_request,
    EmbeddingsRespHandle = read_embeddings_response;
    // Token-metered: buffer the same-protocol non-stream 2xx body so the default `extract_usage`
    // reads `usage` and bills the key's TPM/spend.
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        let value =
            wire::document(body).map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
        Ok(read_embeddings_usage(value))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value = wire::document(body).ok()?;
        read_embeddings_usage(value).map(busbar_plugin_sdk::billing::Billing::Tokens)
    }
}

/// Gemini accepts one content per request, including each member of a batch.
pub fn write_embeddings_request(r: &EmbeddingsReq) -> Bytes {
    wire::stage::request_bytes(|out| {
        let EmbInput::Text(texts) = &r.input;
        let mut body = Obj::open(out);
        if let [text] = texts.as_slice() {
            write_embed_content(&mut body, r, text, false);
        } else if let Some(mut requests) = body.arr(FIELD_REQUESTS) {
            for text in texts {
                let mut item = requests.obj();
                write_embed_content(&mut item, r, text, true);
                item.close();
            }
            requests.close();
        }
        body.close();
    })
}

fn write_embed_content(body: &mut Obj<'_, '_>, r: &EmbeddingsReq, text: &str, batch: bool) {
    if let Some(mut content) = body.obj(keys::CONTENT) {
        if let Some(mut parts) = content.arr(FIELD_PARTS) {
            let mut part = parts.obj();
            part.str(keys::TEXT, text);
            part.close();
            parts.close();
        }
        content.close();
    }
    if batch {
        if let Some(slot) = body.key(keys::MODEL) {
            put_str_parts(slot, &["models/", &r.model]);
        }
    }
    if let Some(d) = r.dimensions {
        body.u64(FIELD_OUTPUT_DIMENSIONALITY, u64::from(d));
    }
    if let Some(t) = r.gemini_task_type() {
        body.str(keys::TASK_TYPE, t);
    }
    if let Some(t) = &r.title {
        body.str(keys::TITLE, t);
    }
}

fn float_values(item: &EmbeddingItem) -> Option<&[f32]> {
    match item.vectors.get(&EncFmt::Float) {
        Some(VectorData::Float(v)) => Some(v.as_slice()),
        _ => None,
    }
}

/// `{values: [...]}` for one vector.
fn write_values(obj: &mut Obj<'_, '_>, values: &[f32]) {
    if let Some(slot) = obj.key(FIELD_VALUES) {
        legacy::write_into(slot, values);
    }
}

/// A caller's `:batchEmbedContents` answer: one `{values}` per request, in request order. `false`
/// when the items are not exactly one float vector per request.
fn write_batch_embeddings(items: &[EmbeddingItem], expected: usize, out: &mut Vec<u8>) -> bool {
    if items.len() != expected {
        return false;
    }
    let in_order = items
        .iter()
        .enumerate()
        .all(|(i, item)| item.index == i && float_values(item).is_some());
    if !in_order {
        for target in 0..expected {
            let mut seen = false;
            for item in items {
                if item.index == target {
                    if float_values(item).is_none() || seen {
                        return false;
                    }
                    seen = true;
                }
            }
            if !seen {
                return false;
            }
        }
    }
    let mut body = Obj::open(out);
    if let Some(mut embeddings) = body.arr(FIELD_EMBEDDINGS) {
        for target in 0..expected {
            let values = if in_order {
                items.get(target).and_then(float_values)
            } else {
                items
                    .iter()
                    .find(|item| item.index == target)
                    .and_then(float_values)
            };
            if let Some(values) = values {
                let mut embedding = embeddings.obj();
                write_values(&mut embedding, values);
                embedding.close();
            }
        }
        embeddings.close();
    }
    body.close();
    true
}

/// IR to Gemini embeddings response wire (the embeddings `OperationHandler::write_response`): an
/// `EmbedContentResponse` (`embedding.values`), or, for a caller's `:batchEmbedContents`, a
/// `BatchEmbedContentsResponse` (`embeddings[].values`, one per request, in request order).
pub fn write_embeddings_response(r: &EmbeddingsResp) -> WireBody {
    WireBody::json(wire::stage::answer_slab(|out| {
        embeddings_response_into(r, out)
    }))
}

/// [`write_embeddings_response`]'s body, written onto `out`; `false` (no answer) when the
/// embeddings are not the vectors the caller's request asked for.
fn embeddings_response_into(r: &EmbeddingsResp, out: &mut Vec<u8>) -> bool {
    if let Some(expected) = r.batch_count {
        if !write_batch_embeddings(&r.embeddings, expected, out) {
            return false;
        }
    } else {
        let Some(values) = r.embeddings.first().and_then(float_values) else {
            return false;
        };
        let mut body = Obj::open(out);
        if let Some(mut embedding) = body.obj(keys::EMBEDDING) {
            write_values(&mut embedding, values);
            embedding.close();
        }
        body.close();
    }
    true
}

#[cfg(test)]
#[path = "tests/handler_tests.rs"]
mod tests;

/// The most containers serde_json reads by default (its recursion limit refuses the 128th): the
/// depth past which a request reader answers with serde_json's own text. Distinct from the plane's
/// own bound, [`crate::codec::json::MAX_JSON_DEPTH`] (128), which a document read accepts.
const SERDE_JSON_DEPTH_LIMIT: usize = 127;

/// The one document `body` holds, read in place; a body that is not one readable document, or that
/// nests past serde_json's default recursion limit, is refused with the parser's own text (the text
/// a serde read answered with). `fallback`: the text when the parser accepts what the scan refused.
fn leaf_document<'b, E>(
    body: &'b [u8],
    fallback: &'static str,
    refuse: impl FnOnce(String) -> E,
) -> Result<Raw<'b>, E> {
    match wire::document(body) {
        Ok(document)
            if !busbar_plugin_sdk::json::exceeds_max_depth(body, SERDE_JSON_DEPTH_LIMIT) =>
        {
            Ok(document)
        }
        _ => Err(refuse(crate::codec::cold::parser_refusal(body, fallback))),
    }
}

/// The value at a JSON Pointer of plain tokens (`["candidates", "0", "content"]`): an object by
/// member name, an array by index, as a tree's `pointer` reads it.
fn leaf_at<'a>(value: Raw<'a>, path: &[&str]) -> Option<Raw<'a>> {
    let mut at = value;
    for token in path {
        at = if at.is_array() {
            if token.starts_with('+') || (token.starts_with('0') && token.len() != 1) {
                return None;
            }
            at.elems().nth(token.parse().ok()?)?
        } else {
            at.member(token)?
        };
    }
    Some(at)
}

/// The text `parts` (an array) joined onto `text`: the string `text` of each part, in order.
fn joined_text(parts: Option<Raw<'_>>, text: &mut String) {
    for part in parts
        .filter(|parts| parts.is_array())
        .into_iter()
        .flat_map(Raw::elems)
    {
        if let Some(piece) = part.member(keys::TEXT).and_then(Raw::str) {
            piece.decode_into(text);
        }
    }
}

/// The text `parts` joined as the next entry of `texts`, the list the IR keeps.
fn push_joined_text(parts: Option<Raw<'_>>, texts: &mut Vec<String>) {
    texts.push(String::new());
    if let Some(text) = texts.last_mut() {
        joined_text(parts, text);
    }
}

/// Wire to concrete `TranscriptionReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_transcription_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::audio::TranscriptionReq, IngressReject> {
    let request = leaf_document(
        body,
        "invalid Gemini transcription body",
        IngressReject::BadRequest,
    )?;
    let mut audio = None;
    let mut prompt: Option<String> = None;
    let mut target_language = None;
    for (index, part) in content_parts(request).enumerate() {
        if let Some(inline) = inline_data(part) {
            let Some(mime) = audio_mime(inline) else {
                continue;
            };
            if audio.is_some() {
                return Err(IngressReject::BadRequest(
                    "Gemini transcription translation supports only one inline audio part".into(),
                ));
            }
            let data = inline
                .member(keys::DATA)
                .and_then(Raw::str)
                .map(Str::decode)
                .unwrap_or_default();
            if busbar_plugin_sdk::media::base64_decode(&data).is_none() {
                return Err(IngressReject::BadRequest(
                    "inline_data.data is not valid base64".into(),
                ));
            }
            audio = Some(MediaBlob {
                payload: MediaPayload::B64(data),
                mime_type: mime.decode(),
                pcm: None,
            });
        } else if let Some(text) = part.member(keys::TEXT).and_then(Raw::str) {
            if index == 0 {
                if text.is(TRANSLATE_INSTRUCTION) || text.is(LEGACY_TRANSLATE_INSTRUCTION) {
                    target_language = Some("en".into());
                    continue;
                }
                if text.is(TRANSCRIBE_INSTRUCTION) {
                    continue;
                }
            }
            if let Some(prompt) = prompt.as_mut() {
                prompt.push('\n');
                text.decode_into(prompt);
            } else {
                prompt = Some(text.decode());
            }
        }
    }
    let Some(audio) = audio else {
        return Err(IngressReject::BadRequest(
            "transcription requires an inline_data audio part".into(),
        ));
    };
    let temperature = aliased_at(request, &[[FIELD_GENERATION_CONFIG, "generation_config"]])
        .and_then(|config| config.member("temperature"))
        .map(|value| {
            value
                .as_f64()
                .map(|temperature| temperature as f32)
                .filter(|temperature| temperature.is_finite())
                .ok_or_else(|| {
                    IngressReject::BadRequest(
                        "transcription temperature must be a finite f32 number".into(),
                    )
                })
        })
        .transpose()?;
    Ok(crate::codec::ir::audio::TranscriptionReq {
        audio: Some(audio),
        prompt,
        target_language,
        temperature,
        ..Default::default()
    })
}

/// A transcription answer's `usageMetadata` as billing, through the dialect's one usage table
/// ([`super::usage::read_gemini_usage`], the chat path's reader): input = prompt - cached (toolUse is
/// its own class `tool_use_prompt_tokens`), output = candidates + thoughts (Google prices output
/// "including thinking tokens"), cache read =
/// cached, and a stated total above the itemized counts is billed as unitemized tokens. An unreadable
/// count is refused per slot (warned, recorded in `refused_counts`) and the transcript is still
/// served (LLM3#6). No `usageMetadata` is no usage. Shared by the cross-dialect reader and the
/// same-dialect relay tap, so both seams bill the same, and by speech, whose answers report their
/// tokens in the same member.
fn transcription_usage(v: Raw<'_>) -> Result<Option<crate::codec::ir::IrUsage>, CodecError> {
    v.member(FIELD_USAGE_METADATA)
        .map(|_| super::usage::read_gemini_usage(v))
        .transpose()
        .map_err(|e| CodecError::Malformed(crate::codec::cold::refusal_debug(e)))
}

/// The visible (non-thought) parts of the first candidate.
fn visible_parts(v: Raw<'_>) -> impl Iterator<Item = Raw<'_>> {
    leaf_at(v, &[FIELD_CANDIDATES, "0", keys::CONTENT, FIELD_PARTS])
        .filter(|parts| parts.is_array())
        .into_iter()
        .flat_map(Raw::elems)
        .filter(|part| part.member(FIELD_THOUGHT).and_then(Raw::as_bool) != Some(true))
}

/// Wire to concrete `TranscriptionResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_transcription_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::TranscriptionResp, CodecError> {
    let v = leaf_document(
        wire,
        "invalid Gemini transcription answer",
        CodecError::Malformed,
    )?;
    let mut visible =
        visible_parts(v).filter_map(|part| part.member(keys::TEXT).and_then(Raw::str));
    let mut text = visible
        .next()
        .ok_or_else(|| {
            CodecError::Malformed("gemini transcription response has no visible text part".into())
        })?
        .decode();
    for part in visible {
        part.decode_into(&mut text);
    }
    let usage = transcription_usage(v)?;

    Ok(TranscriptionResp {
        text,
        prompt_counts_refused: usage
            .as_ref()
            .map(|u| u.detail.token_count_refusals.any_prompt()),
        stated_token_total: usage
            .as_ref()
            .map_or_else(Default::default, |u| u.detail.stated_token_total),
        usage: usage.map(|u| busbar_plugin_sdk::billing::Billing::Tokens(u.to_token_usage())),
        ..Default::default()
    })
}

/// Gemini accepts both the JSON and proto field names at each level.
fn aliased_at<'a>(value: Raw<'a>, path: &[[&str; 2]]) -> Option<Raw<'a>> {
    path.iter().try_fold(value, |at, &names| {
        let [camel, snake] = at.pick(names);
        camel.or(snake)
    })
}

/// A prebuilt voice name under `config` (`voiceConfig.prebuiltVoiceConfig.voiceName`).
fn prebuilt_voice(config: Raw<'_>) -> Option<Str<'_>> {
    aliased_at(
        config,
        &[
            ["voiceConfig", "voice_config"],
            ["prebuiltVoiceConfig", "prebuilt_voice_config"],
            ["voiceName", "voice_name"],
        ],
    )?
    .str()
}

/// Wire to concrete `SpeechReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_speech_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::audio::SpeechReq, IngressReject> {
    let wire = leaf_document(
        body,
        "invalid Gemini speech body",
        IngressReject::BadRequest,
    )?;
    // Read straight into the request the IR keeps: its text, voice and speakers.
    let mut request = crate::codec::ir::audio::SpeechReq::default();
    joined_text(
        leaf_at(wire, &[FIELD_CONTENTS, "0", FIELD_PARTS]),
        &mut request.input,
    );
    if request.input.is_empty() {
        return Err(IngressReject::BadRequest(
            "speech requires a text part".into(),
        ));
    }
    let speech = aliased_at(
        wire,
        &[
            [FIELD_GENERATION_CONFIG, "generation_config"],
            ["speechConfig", "speech_config"],
        ],
    );
    request.timbre = speech
        .and_then(prebuilt_voice)
        .map(Str::decode)
        .unwrap_or_default();

    for config in speech
        .and_then(|speech| {
            aliased_at(
                speech,
                &[
                    ["multiSpeakerVoiceConfig", "multi_speaker_voice_config"],
                    ["speakerVoiceConfigs", "speaker_voice_configs"],
                ],
            )
        })
        .into_iter()
        .flat_map(Raw::elems)
    {
        if let Some(speaker) = config.member(keys::SPEAKER).and_then(Raw::str) {
            let timbre_name = prebuilt_voice(config).map(Str::decode).unwrap_or_default();
            request.speakers.push((speaker.decode(), timbre_name));
        }
    }
    // Gemini's TTS answer is always headerless 16-bit 24 kHz mono PCM (the
    // `audio/L16;codec=pcm;rate=24000` `read_speech_response` defaults to): OpenAI's `pcm`. A
    // writer that names a format asks for the bytes this caller reads, not its own default.
    request.response_format = Some(std::borrow::Cow::Borrowed(GEMINI_SPEECH_FORMAT));
    Ok(request)
}

const DEFAULT_SPEECH_MIME: &str = "audio/L16;codec=pcm;rate=24000";

/// Resolve known Gemini headerless PCM parameters. Keep the two media subtypes distinct
/// because the wire does not establish that they use the same sample encoding.
fn speech_pcm_format(mime: &str) -> Option<(&'static str, PcmParams)> {
    if mime.contains(['\r', '\n']) {
        return None;
    }
    let mut params = mime.split(';');
    let essence = params.next()?.trim_ascii();
    let subtype = if essence.eq_ignore_ascii_case("audio/l16") {
        "audio/l16"
    } else if essence.eq_ignore_ascii_case("audio/pcm") {
        "audio/pcm"
    } else {
        return None;
    };
    let mut codec = None;
    let mut rate = None;
    let mut channels = None;
    let mut bit_depth = None;
    for param in params {
        let (key, value) = param.split_once('=')?;
        let key = key.trim_ascii();
        let value = value.trim_ascii();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        if key.eq_ignore_ascii_case("codec") {
            if !value.eq_ignore_ascii_case("pcm") || codec.replace(value).is_some() {
                return None;
            }
            continue;
        }
        let number: u32 = value.parse().ok().filter(|&number| number > 0)?;
        let previous = if key.eq_ignore_ascii_case("rate") {
            rate.replace(number)
        } else if key.eq_ignore_ascii_case("channels") {
            channels.replace(number)
        } else if key.eq_ignore_ascii_case("bits")
            || key.eq_ignore_ascii_case("bit-depth")
            || key.eq_ignore_ascii_case("bit_depth")
        {
            bit_depth.replace(number)
        } else {
            return None;
        };
        if previous.is_some() {
            return None;
        }
    }

    let bit_depth = u8::try_from(bit_depth.unwrap_or(16)).ok()?;
    if subtype == "audio/l16" && bit_depth != 16 {
        return None;
    }
    Some((
        subtype,
        PcmParams {
            sample_rate: rate.unwrap_or(24000),
            channels: u8::try_from(channels.unwrap_or(1)).ok()?,
            bit_depth,
        },
    ))
}

/// The speech format a Gemini caller reads, in the IR's (OpenAI's) words.
const GEMINI_SPEECH_FORMAT: &str = "pcm";

/// Gemini requests always negotiate PCM with the binary speech provider. Headerless
/// samples can resemble a container signature, so the negotiated format takes precedence.
pub(crate) fn prepare_speech_response(response: &mut SpeechResp) {
    if let Some(audio) = &mut response.audio {
        DEFAULT_SPEECH_MIME.clone_into(&mut audio.mime_type);
        audio.pcm = speech_pcm_format(DEFAULT_SPEECH_MIME).map(|(_, params)| params);
    }
}

/// Wire to concrete `SpeechResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_speech_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::SpeechResp, CodecError> {
    use crate::codec::wire::Json as _;
    let v = leaf_document(wire, "invalid Gemini speech answer", CodecError::Malformed)?;
    let mut audio_parts = visible_parts(v)
        .filter_map(|part| {
            part.member(FIELD_INLINE_DATA)
                .or_else(|| part.member(FIELD_INLINE_DATA_SNAKE))
        })
        .filter_map(|inline| {
            let mime = match inline
                .member(FIELD_MIME_TYPE)
                .or_else(|| inline.member(FIELD_MIME_TYPE_SNAKE))
            {
                None => Some(std::borrow::Cow::Borrowed(DEFAULT_SPEECH_MIME)),
                Some(mime) => mime.text(),
            };
            let data = inline.member(keys::DATA).filter(|data| data.is_string());
            let data_text = data.and_then(|data| data.text()).unwrap_or_default();
            let data = data.and_then(Raw::str);
            match mime {
                Some(mime) if super::starts_with_ascii_ci(&mime, "audio/") => {
                    Some(Ok((mime, data_text, data)))
                }
                Some(_) => None,
                None => Some(Err(CodecError::Malformed(
                    "gemini speech part has an invalid MIME type".into(),
                ))),
            }
        });
    let (mime, data, data_str) = audio_parts.next().transpose()?.ok_or_else(|| {
        CodecError::Malformed("gemini speech response carries no visible inline audio".into())
    })?;
    let read_audio = |data: &str| {
        busbar_plugin_sdk::media::base64_decode(data)
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| {
                CodecError::Malformed("gemini speech part has no valid audio bytes".into())
            })
    };
    let first = read_audio(&data)?;
    let format = speech_pcm_format(&mime);
    let payload = if let Some(second) = audio_parts.next().transpose()? {
        // Only compatible headerless PCM can be joined without decoding multiple clips.
        let Some(format) = format else {
            return Err(CodecError::Malformed(
                "gemini speech response carries multiple clips without a known raw PCM format"
                    .into(),
            ));
        };
        // The clips are joined on the thread's stage, then copied once into the slab the IR keeps.
        let joined = crate::codec::wire::stage::with_stage(
            |bytes: &mut Vec<u8>| -> Result<SlabBytes, CodecError> {
                bytes.extend_from_slice(&first);
                for part in std::iter::once(Ok(second)).chain(audio_parts) {
                    let (next_mime, next_data, _) = part?;
                    if speech_pcm_format(&next_mime) != Some(format) {
                        return Err(CodecError::Malformed(
                            "gemini speech parts use different or unknown audio formats".into(),
                        ));
                    }
                    bytes.extend_from_slice(&read_audio(&next_data)?);
                }
                Ok(SlabBytes::from(bytes.as_slice()))
            },
        )?;
        MediaPayload::Bytes(joined)
    } else {
        MediaPayload::B64(data_str.map(Str::decode).unwrap_or_default())
    };
    let pcm = format.map(|(_, params)| params);
    // The tokens the answer reports are the charge; an answer that reports none is billed flat.
    let billed = match transcription_usage(v)? {
        Some(usage) => busbar_plugin_sdk::billing::Billing::Tokens(usage.to_token_usage()),
        None => busbar_plugin_sdk::billing::Billing::Flat,
    };
    // The MIME type is written straight into the blob the IR keeps.
    let mut answer = SpeechResp {
        audio: Some(MediaBlob {
            payload,
            mime_type: String::new(),
            pcm,
        }),

        usage: Some(billed),
        ..Default::default()
    };
    if let Some(blob) = &mut answer.audio {
        blob.mime_type.push_str(&mime);
    }
    Ok(answer)
}

/// Wire to concrete `ImageReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_image_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::image::ImageReq, IngressReject> {
    let wire = leaf_document(body, "invalid Gemini image body", IngressReject::BadRequest)?;
    let params = wire.member(keys::PARAMETERS);
    let param = |key: &str| params.and_then(|p| p.member(key));
    let text = |key: &str| param(key).and_then(Raw::str).map(Str::decode);
    Ok(crate::codec::ir::image::ImageReq {
        from_gemini_predict: true,
        prompt: leaf_at(wire, &["instances", "0", "prompt"])
            .and_then(Raw::str)
            .map(Str::decode),
        n: param(FIELD_SAMPLE_COUNT)
            .and_then(Raw::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        aspect_ratio: text(FIELD_ASPECT_RATIO),
        person_generation: text(FIELD_PERSON_GENERATION),

        negative_prompt: text(FIELD_NEGATIVE_PROMPT),
        seed: param(keys::SEED).and_then(Raw::as_u64),
        guidance_scale: param(FIELD_GUIDANCE_SCALE)
            .and_then(Raw::as_f64)
            .map(|f| {
                let value = f as f32;
                value.is_finite().then_some(value).ok_or_else(|| {
                    IngressReject::BadRequest("guidance scale exceeds the finite f32 range".into())
                })
            })
            .transpose()?,
        image_size_tier: text(FIELD_SAMPLE_IMAGE_SIZE),
        ..Default::default()
    })
}

/// Imagen (`:predict`) is priced per image: a `usageMetadata` member on its answer is not the
/// charge, so its counts are never read for billing. Logged once per answer, on the warning
/// channel, so the ignored member is never silent.
pub(crate) fn note_unbilled_usage_metadata() {
    crate::codec::plane_warn!(
        vendor = "gemini",
        "usageMetadata on an Imagen :predict answer is not a billing basis: billed per image, \
         its counts ignored"
    );
}

/// Wire to concrete `ImageResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_image_response(wire: &[u8]) -> Result<crate::codec::ir::image::ImageResp, CodecError> {
    let v = leaf_document(wire, "invalid Gemini image answer", CodecError::Malformed)?;
    if v.member(FIELD_USAGE_METADATA).is_some() {
        note_unbilled_usage_metadata();
    }
    let predictions = v
        .member(FIELD_PREDICTIONS)
        .filter(|predictions| predictions.is_array())
        .ok_or_else(|| {
            CodecError::Malformed("image response requires a predictions array".into())
        })?;
    // Read straight into the answer the IR keeps.
    let mut answer = crate::codec::ir::image::ImageResp::default();
    for prediction in predictions.elems() {
        let [b64, url, rai, mime] = prediction.pick([
            FIELD_BYTES_BASE64_ENCODED,
            "gcsUri",
            "raiFilteredReason",
            FIELD_MIME_TYPE,
        ]);
        let b64 = b64.and_then(Raw::str);
        let url = url.and_then(Raw::str);
        if b64.is_none() && url.is_none() {
            if rai.and_then(Raw::str).is_some() {
                continue;
            }
            return Err(CodecError::Malformed(
                "image prediction requires bytesBase64Encoded, gcsUri or raiFilteredReason".into(),
            ));
        }
        answer.images.push(crate::codec::framework::ImageOutput {
            b64: b64.map(Str::decode),
            url: url.map(Str::decode),
            mime_type: mime.and_then(Raw::str).map(Str::decode),
            ..Default::default()
        });
    }

    // Billed per image whatever `usageMetadata` said (noted above).
    answer.cost_basis = Some(crate::codec::ir::image::CostBasis {
        count: u32::try_from(answer.images.len()).unwrap_or(u32::MAX),
        ..Default::default()
    });
    Ok(answer)
}

fn embedding_task_type(request: Raw<'_>) -> Option<Str<'_>> {
    // Gemini's current configuration field takes precedence over the deprecated top-level field.
    let names = [keys::TASK_TYPE, "task_type"];
    aliased_at(
        request,
        &[["embedContentConfig", "embed_content_config"], names],
    )
    .and_then(Raw::str)
    .or_else(|| aliased_at(request, &[names]).and_then(Raw::str))
    .filter(|role| !role.is("TASK_TYPE_UNSPECIFIED"))
}

fn embedding_dimensions(request: Raw<'_>) -> Result<Option<u32>, IngressReject> {
    let names = [FIELD_OUTPUT_DIMENSIONALITY, "output_dimensionality"];
    let Some(value) = aliased_at(
        request,
        &[["embedContentConfig", "embed_content_config"], names],
    )
    .or_else(|| aliased_at(request, &[names])) else {
        return Ok(None);
    };
    crate::codec::usage_count::read_count_u64(value)
        .and_then(|d| u32::try_from(d).ok())
        .map(Some)
        .ok_or_else(|| {
            IngressReject::BadRequest(
                "outputDimensionality must be an unsigned 32-bit integer".into(),
            )
        })
}

/// Whether two task types name the same task (or both none).
fn same_task_type(a: Option<Str<'_>>, b: Option<Str<'_>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.decoded().eq(b.decoded()),
        _ => false,
    }
}

/// Wire to concrete `EmbeddingsReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::embeddings::EmbeddingsReq, IngressReject> {
    let wire = leaf_document(
        body,
        "invalid Gemini embeddings body",
        IngressReject::BadRequest,
    )?;
    // Read straight into the request the IR keeps: one text per `EmbedContentRequest`.
    let mut read = crate::codec::ir::embeddings::EmbeddingsReq::default();
    let EmbInput::Text(texts) = &mut read.input;
    // `:batchEmbedContents` carries `requests[]`, each an `EmbedContentRequest`; `:embedContent` is
    // one. A translated batch may have only one task type or dimension setting.
    let (options, mixed_task_types, mixed_dimensions) = match wire
        .member(FIELD_REQUESTS)
        .filter(|requests| requests.is_array())
    {
        Some(requests) => {
            let first = requests.elems().next().unwrap_or(wire);
            let task = embedding_task_type(first);
            read.dimensions = embedding_dimensions(first)?;
            let mut mixed_tasks = false;
            let mut mixed_dimensions = false;
            for request in requests.elems() {
                mixed_tasks |= !same_task_type(embedding_task_type(request), task);
                mixed_dimensions |= embedding_dimensions(request)? != read.dimensions;
                push_joined_text(leaf_at(request, &[keys::CONTENT, FIELD_PARTS]), texts);
            }
            if texts.is_empty() || texts.iter().any(String::is_empty) {
                return Err(IngressReject::BadRequest(
                    "batchEmbedContents requires `requests[].content.parts[].text`".into(),
                ));
            }
            (first, mixed_tasks, mixed_dimensions)
        }
        None => {
            read.dimensions = embedding_dimensions(wire)?;
            push_joined_text(leaf_at(wire, &[keys::CONTENT, FIELD_PARTS]), texts);
            if texts.iter().any(String::is_empty) {
                return Err(IngressReject::BadRequest(
                    "embedContent requires `content.parts[].text`".into(),
                ));
            }
            (wire, false, false)
        }
    };
    read.task_type = embedding_task_type(options).map(Str::decode);
    read.origin = EmbeddingsOrigin::Gemini {
        mixed_task_types,
        mixed_dimensions,
    };
    read.title = options
        .member(keys::TITLE)
        .and_then(Raw::str)
        .map(Str::decode);
    read.encoding_formats.push(EncFmt::Float);
    Ok(read)
}

/// Wire to concrete `EmbeddingsResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_response(
    wire: &[u8],
) -> Result<crate::codec::ir::embeddings::EmbeddingsResp, CodecError> {
    let v = leaf_document(
        wire,
        "invalid Gemini embeddings answer",
        CodecError::Malformed,
    )?;
    let mut answer = EmbeddingsResp::default();
    match v.pick([keys::EMBEDDING, FIELD_EMBEDDINGS]) {
        [Some(item), None] => answer.embeddings.push(read_embedding(item, 0)?),
        [None, Some(items)] if items.is_array() => {
            for (index, item) in items.elems().enumerate() {
                answer.embeddings.push(read_embedding(item, index)?);
            }
            if answer.embeddings.is_empty() {
                return Err(CodecError::Malformed(
                    "empty Gemini embeddings batch".into(),
                ));
            }
        }
        _ => {
            return Err(CodecError::Malformed(
                "invalid Gemini embeddings answer".into(),
            ))
        }
    }
    answer.usage = read_embeddings_usage(v);
    Ok(answer)
}

fn read_embedding(raw: Raw<'_>, index: usize) -> Result<EmbeddingItem, CodecError> {
    let malformed = || CodecError::Malformed("invalid Gemini embedding values".into());
    let values = raw
        .member(FIELD_VALUES)
        .filter(|values| values.is_array())
        .ok_or_else(malformed)?;
    let mut item = EmbeddingItem {
        index,
        ..Default::default()
    };
    item.vectors
        .insert(EncFmt::Float, VectorData::Float(Vec::new()));
    if let Some(VectorData::Float(coordinates)) = item.vectors.get_mut(&EncFmt::Float) {
        for value in values.elems() {
            let coordinate = value.as_f64().ok_or_else(malformed)? as f32;
            if !coordinate.is_finite() {
                return Err(malformed());
            }
            coordinates.push(coordinate);
        }
    }
    Ok(item)
}

/// Count usage independently of vector decoding so a refused vector still reports provider work.
fn read_embeddings_usage(v: Raw<'_>) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    crate::codec::usage_count::token_usage(
        COUNT_LABEL,
        v.member(FIELD_USAGE_METADATA),
        &[(
            FIELD_PROMPT_TOKEN_COUNT,
            crate::codec::ir::open_class::INPUT_CLASS,
        )],
    )
}

/// This dialect's row of the leaf-op `(operation, protocol)` dispatch, carried on `super::ENTRY`.
pub(crate) const LEAF: crate::codec::leaf_codec::LeafCodecs =
    crate::codec::leaf_codec::LeafCodecs {
        embeddings: Some(LeafCodec {
            write_request: write_embeddings_request,
            write_response: write_embeddings_response,
            #[cfg(test)]
            read_request: read_embeddings_request,
            #[cfg(test)]
            read_response: read_embeddings_response,
        }),
        image: Some(LeafCodec {
            write_request: write_image_request,
            write_response: write_image_response,
            #[cfg(test)]
            read_request: read_image_request,
            #[cfg(test)]
            read_response: read_image_response,
        }),
        transcription: Some(LeafCodec {
            write_request: write_transcription_request,
            write_response: write_transcription_response,
            #[cfg(test)]
            read_request: read_transcription_request,
            #[cfg(test)]
            read_response: read_transcription_response,
        }),
        speech: Some(LeafCodec {
            write_request: write_speech_request,
            write_response: write_speech_response,
            #[cfg(test)]
            read_request: read_speech_request,
            #[cfg(test)]
            read_response: read_speech_response,
        }),
        ..crate::codec::leaf_codec::LeafCodecs::NONE
    };
