// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Gemini `RequestHandler` + cells. Embeddings via `models/{id}:embedContent`.

use super::{
    COUNT_LABEL, FIELD_ASPECT_RATIO, FIELD_BYTES_BASE64_ENCODED, FIELD_CACHED_CONTENT_TOKEN_COUNT,
    FIELD_CANDIDATES, FIELD_CANDIDATES_TOKEN_COUNT, FIELD_CONTENTS, FIELD_FINISH_REASON,
    FIELD_GENERATE_CONTENT, FIELD_GENERATION_CONFIG, FIELD_GUIDANCE_SCALE, FIELD_INLINE_DATA,
    FIELD_INLINE_DATA_SNAKE, FIELD_MIME_TYPE, FIELD_MIME_TYPE_SNAKE, FIELD_NEGATIVE_PROMPT,
    FIELD_OUTPUT_DIMENSIONALITY, FIELD_PARTS, FIELD_PERSON_GENERATION, FIELD_PREDICTIONS,
    FIELD_PROMPT_TOKEN_COUNT, FIELD_RESPONSE_MODALITIES, FIELD_SAMPLE_COUNT,
    FIELD_SAMPLE_IMAGE_SIZE, FIELD_STREAM_GENERATE_CONTENT, FIELD_TOTAL_TOKEN_COUNT,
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
use crate::codec::wire::{self, Raw, Str};
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::bounded::SlabBytes;
use busbar_plugin_sdk::media::base64_encode;
use bytes::Bytes;
use serde_json::{json, Value};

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
    fn upstream_path(&self, ctx: &EgressCtx) -> String {
        let m = ctx.model;

        let base = ctx.path_base.unwrap_or("/v1beta/models");
        if let Some(action) = crate::codec::framework::path_of(ACTIONS, ctx.operation) {
            return format!("{base}/{m}:{action}");
        }

        let stream_aware =
            [OpVerb::CHAT, OpVerb::TRANSCRIPTION, OpVerb::SPEECH].contains(&ctx.operation);
        if stream_aware && ctx.stream {
            // The plane reads a Gemini far end's stream only as server-sent events (the JSON-array
            // framer re-frames those events for a caller that asked for an array), so a stream is
            // always asked for with `alt=sse`, whoever the caller is.
            let (key, value) = super::STREAM_QUERY;
            return format!("{base}/{m}:{FIELD_STREAM_GENERATE_CONTENT}?{key}={value}");
        }
        format!("{base}/{m}:{FIELD_GENERATE_CONTENT}")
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
            let audio_out = request
                .at(&[FIELD_GENERATION_CONFIG, FIELD_RESPONSE_MODALITIES])
                .is_some_and(|modalities| {
                    modalities
                        .elems()
                        .any(|value| value.str().is_some_and(|mode| mode.is(GEMINI_AUDIO)))
                });
            if audio_out {
                return Some(OpVerb::SPEECH);
            }
            if content_parts(request)
                .filter_map(inline_data)
                .any(|data| audio_mime(data).is_some())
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
        .filter(|(model, action)| !model.is_empty() && !action.is_empty())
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
        let value: Value = crate::codec::json::legacy::parse(body).ok()?;
        transcription_usage(&value)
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
/// `inlineData` (`{mimeType, data}`, the discovery document's spelling).
pub fn write_transcription_request(r: &crate::codec::ir::audio::TranscriptionReq) -> Bytes {
    let (mime, data) = match &r.audio {
        Some(blob) => (blob.mime_type.as_str(), b64_payload(&blob.payload)),
        None => ("", std::borrow::Cow::Borrowed("")),
    };

    let instruction: std::borrow::Cow<'_, str> = match r.target_language.as_deref() {
        None => TRANSCRIBE_INSTRUCTION.into(),
        Some("en") => TRANSLATE_INSTRUCTION.into(),
        Some(language) => format!("Translate the following audio into {language} text.").into(),
    };
    let mut parts = vec![json!({ (keys::TEXT): instruction })];

    if let Some(prompt) = &r.prompt {
        if !prompt.is_empty() {
            parts.push(json!({ (keys::TEXT): prompt }));
        }
    }
    parts.push(json!({ (FIELD_INLINE_DATA): { (FIELD_MIME_TYPE): mime, (keys::DATA): data } }));
    let mut body = json!({ (FIELD_CONTENTS): [{ (keys::ROLE): keys::USER, (FIELD_PARTS): null }] });
    // Moved into its slot: `json!` would serialize a second copy of the parts and their audio.
    body[FIELD_CONTENTS][0][FIELD_PARTS] = Value::Array(parts);

    if let Some(t) = r.temperature {
        body[FIELD_GENERATION_CONFIG] = json!({ "temperature": t });
    }
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// IR to Gemini transcription response wire ([`GeminiTranscription::write_response`]).
pub fn write_transcription_response(r: &crate::codec::ir::audio::TranscriptionResp) -> WireBody {
    let mut body = json!({
        (FIELD_CANDIDATES): [{
            (keys::CONTENT): { (FIELD_PARTS): [{ (keys::TEXT): r.text }], (keys::ROLE): keys::MODEL },
            (FIELD_FINISH_REASON): GEMINI_FINISH_STOP,
        }],
    });

    if let Some(busbar_plugin_sdk::billing::Billing::Tokens(t)) = &r.usage {
        // Google's `promptTokenCount` includes the cached slice, so the uncached input and the
        // cache classes are summed back into it; `candidatesTokenCount` carries `output`, which
        // includes thinking, as the chat echo does. The tool-use prompt tokens are their own class,
        // never input, so they never echo inside the prompt (transcription requests carry no
        // tools; the term is not re-emitted here).
        body[FIELD_USAGE_METADATA] = json!({
            (FIELD_PROMPT_TOKEN_COUNT): r.wire_input_tokens(t),
            (FIELD_CANDIDATES_TOKEN_COUNT): crate::codec::usage_count::wire_token_count(t, "output", t.output),
            (FIELD_TOTAL_TOKEN_COUNT): r.wire_total_tokens(t),
        });
        if let Some(cached) = t.cache_read {
            body[FIELD_USAGE_METADATA][FIELD_CACHED_CONTENT_TOKEN_COUNT] =
                crate::codec::usage_count::wire_token_count(t, "cache_read", cached);
        }
    }
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

/// Gemini speech (TTS): `models/{id}:generateContent` with `responseModalities: [AUDIO]`. It returns
/// inline base64 audio in its JSON response.
struct GeminiSpeech;

leaf_op! {
    GeminiSpeech: COUNT_LABEL,
    SpeechReqHandle = read_speech_request,
    SpeechRespHandle = read_speech_response;
}

/// The `text` parts of the parts array at `pointer`, joined (empty when there are none).
fn joined_text(v: &Value, pointer: &str) -> String {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get(keys::TEXT).and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// One named prebuilt speaker: `{voiceConfig: {prebuiltVoiceConfig: {voiceName}}}` (the single
/// speaker's config, and each multi-speaker entry's beside its `speaker`).
fn prebuilt_speaker(name: &str) -> Value {
    json!({ "voiceConfig": { "prebuiltVoiceConfig": { "voiceName": name } } })
}

/// IR to Gemini TTS request wire ([`GeminiSpeech::write_request`]).
pub fn write_speech_request(r: &crate::codec::ir::audio::SpeechReq) -> Bytes {
    let speech_config = if r.speakers.is_empty() {
        prebuilt_speaker(&r.timbre)
    } else {
        let configs: Vec<Value> = r
            .speakers
            .iter()
            .map(|(speaker, timbre)| {
                let mut config = prebuilt_speaker(timbre);
                config[keys::SPEAKER] = json!(speaker);
                config
            })
            .collect();
        json!({ "multiSpeakerVoiceConfig": { "speakerVoiceConfigs": configs } })
    };

    let text = match &r.instructions {
        Some(instr) if !instr.trim().is_empty() => {
            std::borrow::Cow::Owned(format!("{}: {}", instr.trim(), r.input))
        }
        _ => std::borrow::Cow::Borrowed(r.input.as_str()),
    };
    let mut body = json!({
        (FIELD_CONTENTS): [{ (keys::ROLE): keys::USER, (FIELD_PARTS): [{ (keys::TEXT): text }]}],
        (FIELD_GENERATION_CONFIG): { (FIELD_RESPONSE_MODALITIES): [GEMINI_AUDIO], "speechConfig": null },
    });
    body[FIELD_GENERATION_CONFIG]["speechConfig"] = speech_config;
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// IR to Gemini TTS response wire ([`GeminiSpeech::write_response`]).
pub fn write_speech_response(r: &SpeechResp) -> WireBody {
    let (data, mime) = match &r.audio {
        Some(blob) => (b64_payload(&blob.payload), blob.mime_type.as_str()),
        None => (std::borrow::Cow::Borrowed(""), keys::AUDIO_MPEG),
    };
    let body = json!({
        (FIELD_CANDIDATES): [{
            (keys::CONTENT): { (FIELD_PARTS): [{ (FIELD_INLINE_DATA): { (FIELD_MIME_TYPE): mime, (keys::DATA): data } }], (keys::ROLE): keys::MODEL },
            (FIELD_FINISH_REASON): GEMINI_FINISH_STOP,
        }],
    });
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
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
    let mut params = json!({ (FIELD_SAMPLE_COUNT): r.n.unwrap_or(1) });

    if let Some(a) = &r.aspect_ratio {
        params[FIELD_ASPECT_RATIO] = json!(a);
    }
    if let Some(p) = &r.person_generation {
        params[FIELD_PERSON_GENERATION] = json!(p);
    }

    if let Some(neg) = &r.negative_prompt {
        params[FIELD_NEGATIVE_PROMPT] = json!(neg);
    }
    if let Some(seed) = r.seed {
        params[keys::SEED] = json!(seed);
    }
    if let Some(g) = r.guidance_scale {
        params[FIELD_GUIDANCE_SCALE] = json!(g);
    }
    if let Some(tier) = &r.image_size_tier {
        params[FIELD_SAMPLE_IMAGE_SIZE] = json!(tier);
    }
    let mut body = json!({
        "instances": [{ "prompt": r.prompt.as_deref().unwrap_or_default() }],
        (keys::PARAMETERS): null,
    });
    body[keys::PARAMETERS] = params;
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// IR to Imagen `:predict` response wire ([`GeminiImage::write_response`]).
pub fn write_image_response(r: &crate::codec::ir::image::ImageResp) -> WireBody {
    let predictions: Option<Vec<Value>> = r
        .images
        .iter()
        .map(|img| {
            let b64 = img.b64.as_deref().filter(|b64| valid_prediction_bytes(b64));
            let gcs_uri = img.url.as_deref().filter(|url| is_gcs_object_uri(url));
            if b64.is_none() && gcs_uri.is_none() {
                return None;
            }
            let mut p = json!({});
            if let Some(b64) = b64 {
                p[FIELD_BYTES_BASE64_ENCODED] = json!(b64);
            }
            if let Some(gcs_uri) = gcs_uri {
                p["gcsUri"] = json!(gcs_uri);
            }
            p[FIELD_MIME_TYPE] = json!(img.mime_type.as_deref().unwrap_or("image/png"));
            Some(p)
        })
        .collect();

    let Some(predictions) = predictions else {
        return WireBody::json(SlabBytes::default());
    };
    let body = json!({ (FIELD_PREDICTIONS): predictions });
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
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

/// Gemini embeddings (`models/{id}:embedContent`). Single content in, `embedding.values` out.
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
        let value: Value = crate::codec::json::legacy::parse(body)
            .map_err(|_| crate::codec::cells::UsageTapFault::Decode)?;
        Ok(read_embeddings_usage(&value))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let value: Value = crate::codec::json::legacy::parse(body).ok()?;
        read_embeddings_usage(&value).map(busbar_plugin_sdk::billing::Billing::Tokens)
    }
}

/// IR to Gemini `:embedContent` request wire (the embeddings `OperationHandler::write_request`).
pub fn write_embeddings_request(r: &EmbeddingsReq) -> Bytes {
    let EmbInput::Text(v) = &r.input;
    if v.len() > 1 {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member(keys::INPUT),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [dropped = v.len() - 1,],
            "Gemini :embedContent takes one input; embedding only the first of a \
             multi-input request (the rest are not sent)"
        );
    }
    let text = v.first().map_or("", String::as_str);

    let mut body = json!({ (keys::CONTENT): { (FIELD_PARTS): [{ (keys::TEXT): text }] } });
    if let Some(d) = r.dimensions {
        body[FIELD_OUTPUT_DIMENSIONALITY] = json!(d);
    }
    if let Some(t) = r.gemini_task_type() {
        body[keys::TASK_TYPE] = json!(t);
    }
    if let Some(t) = &r.title {
        body[keys::TITLE] = json!(t);
    }
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

fn float_values(item: &EmbeddingItem) -> Option<&[f32]> {
    match item.vectors.get(&EncFmt::Float) {
        Some(VectorData::Float(v)) => Some(v.as_slice()),
        _ => None,
    }
}

fn batch_embeddings(items: &[EmbeddingItem], expected: usize) -> Option<Vec<Value>> {
    if items.len() != expected {
        return None;
    }
    let mut slots = vec![None; expected];
    for item in items {
        let slot = slots.get_mut(item.index)?;
        if slot.replace(float_values(item)?).is_some() {
            return None;
        }
    }
    slots
        .into_iter()
        .map(|slot| slot.map(|values| json!({ (FIELD_VALUES): values })))
        .collect()
}

/// IR to Gemini embeddings response wire (the embeddings `OperationHandler::write_response`): an
/// `EmbedContentResponse` (`embedding.values`), or, for a caller's `:batchEmbedContents`, a
/// `BatchEmbedContentsResponse` (`embeddings[].values`, one per request, in request order).
pub fn write_embeddings_response(r: &EmbeddingsResp) -> WireBody {
    let body = if let Some(expected) = r.gemini_batch_count {
        let Some(embeddings) = batch_embeddings(&r.embeddings, expected) else {
            return WireBody::json(SlabBytes::default());
        };
        json!({ (FIELD_EMBEDDINGS): embeddings })
    } else {
        let Some(values) = r.embeddings.first().and_then(float_values) else {
            return WireBody::json(SlabBytes::default());
        };
        json!({ (keys::EMBEDDING): { (FIELD_VALUES): values } })
    };
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

#[cfg(test)]
#[path = "tests/handler_tests.rs"]
mod tests;

/// The most containers serde_json reads by default (its recursion limit refuses the 128th): the
/// depth past which a request reader answers with serde_json's own text. Distinct from the plane's
/// own bound, [`crate::codec::json::MAX_JSON_DEPTH`] (128), which a document read accepts.
const SERDE_JSON_DEPTH_LIMIT: usize = 127;

/// Wire to concrete `TranscriptionReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_transcription_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::audio::TranscriptionReq, IngressReject> {
    // A body that is not one readable document, or that nests past serde_json's default recursion
    // limit, is refused with the parser's own text, as every other request reader answers it (and as
    // this reader did before it read in place, e4e291a3). The tree is built only to name that text.
    let request = match wire::document(body) {
        Ok(request)
            if !busbar_plugin_sdk::json::exceeds_max_depth(body, SERDE_JSON_DEPTH_LIMIT) =>
        {
            request
        }
        _ => {
            return Err(IngressReject::BadRequest(
                serde_json::from_slice::<Value>(body).err().map_or_else(
                    || "invalid Gemini transcription body".to_owned(),
                    |e| e.to_string(),
                ),
            ))
        }
    };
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
    let temperature = request
        .at(&[FIELD_GENERATION_CONFIG, "temperature"])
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
/// same-dialect relay tap, so both seams bill the same.
fn transcription_usage(v: &Value) -> Result<Option<crate::codec::ir::IrUsage>, CodecError> {
    v.get(FIELD_USAGE_METADATA)
        .map(|_| super::usage::read_gemini_usage(v))
        .transpose()
        .map_err(|e| CodecError::Malformed(format!("{e:?}")))
}

/// Wire to concrete `TranscriptionResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_transcription_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::TranscriptionResp, CodecError> {
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let mut visible = v
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get(FIELD_THOUGHT).and_then(Value::as_bool) != Some(true))
        .filter_map(|part| part.get(keys::TEXT).and_then(Value::as_str));
    let mut text = visible
        .next()
        .ok_or_else(|| {
            CodecError::Malformed("gemini transcription response has no visible text part".into())
        })?
        .to_owned();
    for part in visible {
        text.push_str(part);
    }
    let usage = transcription_usage(&v)?;

    Ok(TranscriptionResp {
        text,
        prompt_counts_refused: usage
            .as_ref()
            .map(|u| u.detail.token_count_refusals.any_prompt()),
        stated_token_total: usage
            .as_ref()
            .map_or(Default::default(), |u| u.detail.stated_token_total),
        usage: usage.map(|u| busbar_plugin_sdk::billing::Billing::Tokens(u.to_token_usage())),
        ..Default::default()
    })
}

/// Wire to concrete `SpeechReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_speech_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::audio::SpeechReq, IngressReject> {
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let input = joined_text(&wire, "/contents/0/parts");
    if input.is_empty() {
        return Err(IngressReject::BadRequest(
            "speech requires a text part".into(),
        ));
    }
    let timbre = wire
        .pointer("/generationConfig/speechConfig/voiceConfig/prebuiltVoiceConfig/voiceName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let speakers = wire
        .pointer("/generationConfig/speechConfig/multiSpeakerVoiceConfig/speakerVoiceConfigs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let speaker = c.get(keys::SPEAKER).and_then(Value::as_str)?;
                    let timbre_name = c
                        .pointer("/voiceConfig/prebuiltVoiceConfig/voiceName")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    Some((speaker.to_string(), timbre_name.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(crate::codec::ir::audio::SpeechReq {
        input,
        timbre,
        speakers,
        // Gemini's TTS answer is always headerless 16-bit 24 kHz mono PCM (the
        // `audio/L16;codec=pcm;rate=24000` `read_speech_response` defaults to): OpenAI's `pcm`. A
        // writer that names a format asks for the bytes this caller reads, not its own default.
        response_format: Some(GEMINI_SPEECH_FORMAT.to_owned()),
        ..Default::default()
    })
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
        let value = value.trim_ascii();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        if key.trim_ascii().eq_ignore_ascii_case("codec") {
            if !value.eq_ignore_ascii_case("pcm") || codec.replace(value).is_some() {
                return None;
            }
            continue;
        }
        let number: u32 = value.parse().ok().filter(|&number| number > 0)?;
        let previous = match key.trim_ascii().to_ascii_lowercase().as_str() {
            "rate" => rate.replace(number),
            "channels" => channels.replace(number),
            "bits" | "bit-depth" | "bit_depth" => bit_depth.replace(number),
            _ => return None,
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

/// Wire to concrete `SpeechResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_speech_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::SpeechResp, CodecError> {
    let v: Value =
        serde_json::from_slice(wire).map_err(|error| CodecError::Malformed(error.to_string()))?;
    let mut audio_parts = v
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|part| part.get(FIELD_THOUGHT).and_then(Value::as_bool) != Some(true))
        .filter_map(|part| {
            part.get(FIELD_INLINE_DATA)
                .or_else(|| part.get(FIELD_INLINE_DATA_SNAKE))
        })
        .filter_map(|inline| {
            let mime = inline
                .get(FIELD_MIME_TYPE)
                .or_else(|| inline.get(FIELD_MIME_TYPE_SNAKE))
                .map_or(Some(DEFAULT_SPEECH_MIME), Value::as_str);
            let data = inline
                .get(keys::DATA)
                .and_then(Value::as_str)
                .unwrap_or_default();
            match mime {
                Some(mime) if super::starts_with_ascii_ci(mime, "audio/") => Some(Ok((mime, data))),
                Some(_) => None,
                None => Some(Err(CodecError::Malformed(
                    "gemini speech part has an invalid MIME type".into(),
                ))),
            }
        });
    let (mime, data) = audio_parts.next().transpose()?.ok_or_else(|| {
        CodecError::Malformed("gemini speech response carries no visible inline audio".into())
    })?;
    let read_audio = |data: &str| {
        busbar_plugin_sdk::media::base64_decode(data)
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| {
                CodecError::Malformed("gemini speech part has no valid audio bytes".into())
            })
    };
    let first = read_audio(data)?;
    let format = speech_pcm_format(mime);
    let payload = if let Some(second) = audio_parts.next().transpose()? {
        // Only compatible headerless PCM can be joined without decoding multiple clips.
        let Some(format) = format else {
            return Err(CodecError::Malformed(
                "gemini speech response carries multiple clips without a known raw PCM format"
                    .into(),
            ));
        };
        let mut bytes = first.to_vec();
        for part in std::iter::once(Ok(second)).chain(audio_parts) {
            let (next_mime, next_data) = part?;
            if speech_pcm_format(next_mime) != Some(format) {
                return Err(CodecError::Malformed(
                    "gemini speech parts use different or unknown audio formats".into(),
                ));
            }
            bytes.extend_from_slice(&read_audio(next_data)?);
        }
        MediaPayload::Bytes(SlabBytes::from(bytes))
    } else {
        MediaPayload::B64(data.to_owned())
    };
    let pcm = format.map(|(_, params)| params);
    Ok(SpeechResp {
        audio: Some(MediaBlob {
            payload,
            mime_type: mime.to_owned(),
            pcm,
        }),

        usage: Some(busbar_plugin_sdk::billing::Billing::Flat),
        ..Default::default()
    })
}

/// Wire to concrete `ImageReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_image_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::image::ImageReq, IngressReject> {
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let params = wire.get(keys::PARAMETERS);
    let param = |key: &str| params.and_then(|p| p.get(key));
    Ok(crate::codec::ir::image::ImageReq {
        from_gemini_predict: true,
        prompt: wire
            .pointer("/instances/0/prompt")
            .and_then(Value::as_str)
            .map(str::to_string),
        n: param(FIELD_SAMPLE_COUNT)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        aspect_ratio: param(FIELD_ASPECT_RATIO)
            .and_then(Value::as_str)
            .map(str::to_string),
        person_generation: param(FIELD_PERSON_GENERATION)
            .and_then(Value::as_str)
            .map(str::to_string),

        negative_prompt: param(FIELD_NEGATIVE_PROMPT)
            .and_then(Value::as_str)
            .map(str::to_string),
        seed: param(keys::SEED).and_then(Value::as_u64),
        guidance_scale: param(FIELD_GUIDANCE_SCALE)
            .and_then(Value::as_f64)
            .map(|f| {
                let value = f as f32;
                value.is_finite().then_some(value).ok_or_else(|| {
                    IngressReject::BadRequest("guidance scale exceeds the finite f32 range".into())
                })
            })
            .transpose()?,
        image_size_tier: param(FIELD_SAMPLE_IMAGE_SIZE)
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    })
}

/// Imagen (`:predict`) is priced per image: a `usageMetadata` member on its answer is not the
/// charge, so its counts are never read for billing. Logged once per answer, on the warning
/// channel, so the ignored member is never silent.
pub(crate) fn note_unbilled_usage_metadata() {
    tracing::warn!(
        vendor = "gemini",
        "usageMetadata on an Imagen :predict answer is not a billing basis: billed per image, \
         its counts ignored"
    );
}

/// Wire to concrete `ImageResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_image_response(wire: &[u8]) -> Result<crate::codec::ir::image::ImageResp, CodecError> {
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    if v.get(FIELD_USAGE_METADATA).is_some() {
        note_unbilled_usage_metadata();
    }
    let predictions = v
        .get(FIELD_PREDICTIONS)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CodecError::Malformed("image response requires a predictions array".into())
        })?;
    let mut images = Vec::new();
    for prediction in predictions {
        let b64 = prediction
            .get(FIELD_BYTES_BASE64_ENCODED)
            .and_then(Value::as_str);
        let url = prediction.get("gcsUri").and_then(Value::as_str);
        if b64.is_none() && url.is_none() {
            if prediction
                .get("raiFilteredReason")
                .and_then(Value::as_str)
                .is_some()
            {
                continue;
            }
            return Err(CodecError::Malformed(
                "image prediction requires bytesBase64Encoded, gcsUri or raiFilteredReason".into(),
            ));
        }
        images.push(crate::codec::framework::ImageOutput {
            b64: b64.map(str::to_string),
            url: url.map(str::to_string),
            mime_type: prediction
                .get(FIELD_MIME_TYPE)
                .and_then(Value::as_str)
                .map(str::to_string),
            ..Default::default()
        });
    }

    // Billed per image whatever `usageMetadata` said (noted above).
    let cost_basis = Some(crate::codec::ir::image::CostBasis {
        count: u32::try_from(images.len()).unwrap_or(u32::MAX),
        ..Default::default()
    });
    Ok(crate::codec::ir::image::ImageResp {
        images,
        cost_basis,
        ..Default::default()
    })
}

fn embedding_task_type(request: &Value) -> Option<&str> {
    // Gemini's current configuration field takes precedence over the deprecated top-level field.
    request
        .get("embedContentConfig")
        .and_then(|config| config.get(keys::TASK_TYPE))
        .and_then(Value::as_str)
        .or_else(|| request.get(keys::TASK_TYPE).and_then(Value::as_str))
        .filter(|role| *role != "TASK_TYPE_UNSPECIFIED")
}

/// Wire to concrete `EmbeddingsReq`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::embeddings::EmbeddingsReq, IngressReject> {
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    // `:batchEmbedContents` carries `requests[]`, each an `EmbedContentRequest`; `:embedContent` is
    // one. Read the first request's options and check whether one task type can cover the batch.
    let (texts, options, mixed_task_types) =
        match wire.get(FIELD_REQUESTS).and_then(Value::as_array) {
            Some(requests) => {
                let texts: Vec<String> = requests
                    .iter()
                    .map(|request| joined_text(request, "/content/parts"))
                    .collect();
                if texts.is_empty() || texts.iter().any(String::is_empty) {
                    return Err(IngressReject::BadRequest(
                        "batchEmbedContents requires `requests[].content.parts[].text`".into(),
                    ));
                }
                let first = requests.first().unwrap_or(&wire);
                let first_task_type = embedding_task_type(first);
                let mixed = requests
                    .iter()
                    .skip(1)
                    .any(|request| embedding_task_type(request) != first_task_type);
                (texts, first, mixed)
            }
            None => {
                let text = joined_text(&wire, "/content/parts");
                if text.is_empty() {
                    return Err(IngressReject::BadRequest(
                        "embedContent requires `content.parts[].text`".into(),
                    ));
                }
                (vec![text], &wire, false)
            }
        };
    Ok(crate::codec::ir::embeddings::EmbeddingsReq {
        input: EmbInput::Text(texts),
        task_type: embedding_task_type(options).map(str::to_string),
        origin: EmbeddingsOrigin::Gemini { mixed_task_types },
        title: options
            .get(keys::TITLE)
            .and_then(Value::as_str)
            .map(str::to_string),
        dimensions: options
            .get(FIELD_OUTPUT_DIMENSIONALITY)
            .and_then(Value::as_u64)
            .and_then(|d| u32::try_from(d).ok()),
        encoding_formats: vec![EncFmt::Float],
        ..Default::default()
    })
}

/// Wire to concrete `EmbeddingsResp`, shared by the leaf-op handle and the `leaf_codec` read dispatch.
pub fn read_embeddings_response(
    wire: &[u8],
) -> Result<crate::codec::ir::embeddings::EmbeddingsResp, CodecError> {
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let mut item = EmbeddingItem::default();
    let malformed = || CodecError::Malformed("invalid Gemini embedding values".to_string());
    let values = v
        .get(keys::EMBEDDING)
        .and_then(|e| e.get(FIELD_VALUES))
        .and_then(Value::as_array)
        .ok_or_else(malformed)?;
    let coordinates = values
        .iter()
        .map(|value| {
            let coordinate = value.as_f64().ok_or_else(malformed)? as f32;
            coordinate
                .is_finite()
                .then_some(coordinate)
                .ok_or_else(malformed)
        })
        .collect::<Result<Vec<_>, _>>()?;
    item.vectors
        .insert(EncFmt::Float, VectorData::Float(coordinates));
    let usage = read_embeddings_usage(&v);
    Ok(EmbeddingsResp {
        embeddings: vec![item],
        usage,
        ..Default::default()
    })
}

/// Count usage independently of vector decoding so a refused vector still reports provider work.
fn read_embeddings_usage(v: &Value) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    crate::codec::usage_count::token_usage(
        COUNT_LABEL,
        v.get(FIELD_USAGE_METADATA),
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
