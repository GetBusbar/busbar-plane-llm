// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OpenAI `RequestHandler` and its OperationHandlers. OperationHandlers are pure codecs — wire ↔ IR,
//! both directions, nothing else: moderation, embeddings, images, audio, and chat each get one.

// TODO(cold): not yet marked request-path. Its refusals carry decoder text and a formatted count,
// which need the central `cold` module; it also still walks the serde_json DOM.

use crate::codec::cells::{CodecError, IngressReject, RequestHandler};
use crate::codec::ir::moderation::{
    ModerationInput, ModerationReq, ModerationResp, ModerationResult,
};
use crate::codec::ir::StatedTokenTotal;
use crate::codec::keys;
use crate::codec::leaf_codec::LeafCodec;

#[cfg(test)]
use crate::codec::cells::OperationHandler;
use crate::codec::cells::{EgressCtx, WireBody};
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::bounded::SlabBytes;
use bytes::Bytes;
use serde::Serialize;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Endpoint paths — each appears on BOTH the egress side (`upstream_path`) and the ingress match
/// (`resolve_operation`); single-sourced so the two sides cannot drift.
const PATH_CHAT_COMPLETIONS: &str = "/v1/chat/completions";
const PATH_EMBEDDINGS: &str = "/v1/embeddings";
const PATH_MODERATIONS: &str = "/v1/moderations";
const PATH_IMAGES_GENERATIONS: &str = "/v1/images/generations";
pub(crate) const PATH_AUDIO_TRANSCRIPTIONS: &str = "/v1/audio/transcriptions";
/// Translation into English: the transcription form on its own path. Request preparation
/// preserves this intent for cross-dialect calls, and the OpenAI path uses it on generated paths.
pub(crate) const PATH_AUDIO_TRANSLATIONS: &str = "/v1/audio/translations";
const PATH_AUDIO_SPEECH: &str = "/v1/audio/speech";

pub struct OpenAiRequestHandler;
/// This protocol's OWN chat instance — delete this line (and the registry arm) and this
/// protocol's chat 404s via the standard no-handler path; everything else keeps working.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(super::VENDOR_NAME);

static MODERATION: OpenAiModeration = OpenAiModeration;
static EMBEDDINGS: OpenAiEmbeddings = OpenAiEmbeddings;
static IMAGE: OpenAiImage = OpenAiImage;
static TRANSCRIPTION: OpenAiTranscription = OpenAiTranscription;
static SPEECH: OpenAiSpeech = OpenAiSpeech;

/// OPENAI'S ROW OF THE SUPPORT MATRIX — the verbs this protocol speaks, as data. A verb absent from
/// this table is the standard no-handler 404, which is what the enumerated `None` arm used to say:
/// OpenAI ships no rerank surface, and a verb this dialect does not speak has no row, so the pair
/// is unrepresentable rather than refused at runtime.
static CELLS: &[crate::codec::cells::Cell] = &[
    (OpVerb::CHAT, &CHAT),
    (OpVerb::MODERATION, &MODERATION),
    (OpVerb::EMBEDDINGS, &EMBEDDINGS),
    (OpVerb::IMAGE, &IMAGE),
    (OpVerb::TRANSCRIPTION, &TRANSCRIPTION),
    (OpVerb::SPEECH, &SPEECH),
];

/// The egress half of the path constants above; `resolve_operation` reads the same constants on the
/// ingress side, so the two directions cannot drift.
static PATHS: &[(OpVerb, &str)] = &[
    (OpVerb::CHAT, PATH_CHAT_COMPLETIONS),
    (OpVerb::EMBEDDINGS, PATH_EMBEDDINGS),
    (OpVerb::MODERATION, PATH_MODERATIONS),
    (OpVerb::IMAGE, PATH_IMAGES_GENERATIONS),
    (OpVerb::TRANSCRIPTION, PATH_AUDIO_TRANSCRIPTIONS),
    (OpVerb::SPEECH, PATH_AUDIO_SPEECH),
];

impl RequestHandler for OpenAiRequestHandler {
    dialect_identity!(super::VENDOR_NAME);
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String) {
        out.push_str(
            crate::codec::framework::path_of(PATHS, ctx.operation).unwrap_or(PATH_CHAT_COMPLETIONS),
        );
    }
    fn resolve_operation(&self, path: &str, _body: &[u8]) -> Option<OpVerb> {
        if path.ends_with(PATH_CHAT_COMPLETIONS) {
            Some(OpVerb::CHAT)
        } else if path.ends_with(PATH_EMBEDDINGS) {
            Some(OpVerb::EMBEDDINGS)
        } else if path.ends_with(PATH_MODERATIONS) {
            Some(OpVerb::MODERATION)
        } else if path.contains("/v1/images/") {
            Some(OpVerb::IMAGE)
        } else if path.ends_with(PATH_AUDIO_TRANSCRIPTIONS)
            || path.ends_with(PATH_AUDIO_TRANSLATIONS)
        {
            Some(OpVerb::TRANSCRIPTION)
        } else if path.ends_with(PATH_AUDIO_SPEECH) {
            Some(OpVerb::SPEECH)
        } else {
            None
        }
    }
}

use crate::codec::framework::MediaBlob;
use crate::codec::framework::MediaPayload;
use crate::codec::ir::audio::{SpeechReq, SpeechResp, TranscriptionReq, TranscriptionResp};
use busbar_plugin_sdk::billing::Billing;
use busbar_plugin_sdk::media::base64_decode;

/// An owned capture of a visited field for the multipart parser's regression assertions.
#[cfg(test)]
struct MultipartField<'a> {
    name: String,
    value: &'a [u8],
}

#[cfg(test)]
fn parse_multipart<'a>(body: &'a [u8], content_type: &str) -> Vec<MultipartField<'a>> {
    let mut fields = Vec::new();
    let complete = crate::codec::multipart::visit_transcription_fields(
        content_type,
        body,
        |name, _, value| {
            fields.push(MultipartField {
                name: name.to_string(),
                value,
            });
        },
    );
    if !complete {
        fields.clear();
    }
    fields
}

/// Sanitize a client-supplied MIME type before it enters the IR: a MIME type is `type/subtype`
///
/// The value is everything before the first control character, with non-ASCII characters dropped
/// and surrounding spaces trimmed (the only whitespace left once controls are cut off). A clean
/// ASCII type, the normal case, is borrowed as is; only a type carrying non-ASCII is copied.
fn sanitize_mime_type(raw: &str) -> Cow<'_, str> {
    let head = raw.find(char::is_control).map_or(raw, |end| &raw[..end]);
    let core = head.trim_matches(|c: char| c == ' ' || !c.is_ascii());
    if core.is_empty() {
        Cow::Borrowed(keys::APPLICATION_OCTET_STREAM)
    } else if core.is_ascii() {
        Cow::Borrowed(core)
    } else {
        // TODO(cold): only a malformed (non-ASCII) MIME type is copied, to repair it.
        let repaired: String = core.chars().filter(char::is_ascii).collect();
        Cow::Owned(repaired)
    }
}

/// Decode an audio blob at the egress boundary. A failed decode is an unwritable-body sentinel,
/// never an empty audio part in an otherwise successful form or response.
fn decode_ir_b64(s: &str) -> Option<SlabBytes> {
    let decoded = base64_decode(s);
    if decoded.is_none() {
        crate::codec::plane_error!(
            "B64 audio payload in the IR failed to decode at egress — a reader's base64 \
             validation invariant was violated; refusing the audio write"
        );
    }
    decoded
}

/// Validate `body` as one JSON document without building a full DOM tree, then parse ONLY the
/// last top-level `usage` member (if present) into a `serde_json::Value`.
fn usage_subtree(body: &[u8]) -> Result<Option<Value>, crate::codec::cells::UsageTapFault> {
    let (start, end) = crate::codec::wire::scan::valid_span(body)
        .ok_or(crate::codec::cells::UsageTapFault::Decode)?;
    let doc = crate::codec::wire::Raw::new(&body[start..end]);
    Ok(doc
        .member(keys::USAGE)
        .map(crate::codec::json::legacy::tree))
}

/// Transcription (STT): multipart audio IN → `{text}` OUT.
struct OpenAiTranscription;

leaf_op! {
    OpenAiTranscription: super::VENDOR_NAME,
    TranscriptionReqHandle = read_transcription_request,
    TranscriptionRespHandle = read_transcription_response;
    // Metered in its own dialect as across one (money = ledger quantity x rate
    // card). A same-dialect transcription's body is buffered so the relay reads the
    // usage the answer reports: whisper's duration as `audio_ms`, a token-metered model's tokens
    // under the token classes, exactly what the translated path already ledgers.
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        let Some((start, end)) = crate::codec::wire::scan::valid_span(body) else {
            return Ok(None);
        };
        let doc = crate::codec::wire::Raw::new(&body[start..end]);
        let [text, usage] = doc.pick([keys::TEXT, keys::USAGE]);
        if !text.is_some_and(crate::codec::wire::Raw::is_string) {
            return Ok(None);
        }
        let Some(usage) = usage else {
            return Ok(None);
        };
        let usage_val = crate::codec::json::legacy::tree(usage);
        match parse_transcription_usage(body, &usage_val) {
            Ok(Some(ParsedTranscriptionUsage {
                billing: Billing::Tokens(tokens),
                ..
            })) => Ok(Some(tokens)),
            Ok(_) => Ok(None),
            Err(_) => Err(crate::codec::cells::UsageTapFault::Decode),
        }
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<Billing> {
        let usage = usage_subtree(body).ok().flatten()?;
        parse_transcription_usage(body, &usage)
            .ok()
            .flatten()
            .map(|usage| usage.billing)
    }
    fn egress_request_content_type(&self) -> &'static str {
        // write_request rebuilds the multipart form around `TRANSCRIPTION_BOUNDARY`.
        TRANSCRIPTION_CONTENT_TYPE
    }
}

/// The multipart boundary the transcription egress form is framed with: a constant, so the
/// plugin keeps no process-global state for it (a plugin holds no process-global state) and the
/// upstream receives the same bytes each time.
pub const TRANSCRIPTION_BOUNDARY: &str = "----busbaraudioMIME";

/// The Content-Type the transcription egress form is declared with; names [`TRANSCRIPTION_BOUNDARY`].
const TRANSCRIPTION_CONTENT_TYPE: &str = "multipart/form-data; boundary=----busbaraudioMIME";

/// Does `part` contain the multipart delimiter, i.e. can splicing it into a body framed with
/// `boundary` terminate its own part and start a new one? The delimiter is `--{boundary}` at the
/// start of the part or right after any `\n`, matched in place.
fn part_carries_delimiter(part: &[u8], boundary: &str) -> bool {
    let boundary = boundary.as_bytes();
    let delimiter_at = |at: &[u8]| {
        at.strip_prefix(b"--")
            .is_some_and(|rest| rest.starts_with(boundary))
    };
    delimiter_at(part)
        || part
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'\n' && delimiter_at(&part[i + 1..]))
}

/// The extension OpenAI reads a transcription upload's format from, by the part's stated audio
/// type (`/audio/transcriptions` `file`: flac, mp3, mp4, mpeg, mpga, m4a, ogg, wav, webm); `None` for
/// a type with no listed extension, which keeps the bare name.
fn transcription_file_extension(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    let mut buf = [0u8; super::ASCII_LOWER_MAX];
    match super::ascii_lower(essence, &mut buf)? {
        "audio/flac" | "audio/x-flac" => Some("flac"),
        keys::AUDIO_MPEG | "audio/mp3" | "audio/mpeg3" | "audio/x-mpeg-3" | "audio/mpga" => {
            Some("mp3")
        }
        "audio/mp4" => Some("mp4"),
        "audio/m4a" | "audio/x-m4a" => Some("m4a"),
        "audio/ogg" | "audio/opus" => Some("ogg"),
        super::AUDIO_WAV | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => Some(keys::WAV),
        "audio/webm" => Some("webm"),
        _ => None,
    }
}

/// Append a part's opening lines up to its closing name quote:
/// `--{boundary}\r\nContent-Disposition: form-data; name="{name}"`.
fn push_part_head(out: &mut Vec<u8>, boundary: &str, name: &str) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"\"");
}

/// IR → openai multipart transcription request wire (the body of
/// [`OpenAiTranscription::write_request`], moved behind the `(transcription, openai)` key).
pub fn write_transcription_request(r: &TranscriptionReq) -> Bytes {
    use std::io::Write as _;
    let boundary = TRANSCRIPTION_BOUNDARY;
    if [
        Some(r.model.as_str()),
        r.source_language.as_deref(),
        r.prompt.as_deref(),
        r.response_format.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| part_carries_delimiter(value.as_bytes(), boundary))
    {
        crate::codec::plane_warn!(
            "openai transcription egress: text field carries multipart delimiter; refusing request"
        );
        return Bytes::new();
    }
    let mut out: Vec<u8> = Vec::new();
    let mut push_field = |name: &str, val: &str| {
        push_part_head(&mut out, boundary, name);
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(val.as_bytes());
        out.extend_from_slice(b"\r\n");
    };
    push_field(keys::MODEL, &r.model);

    if let Some(lang) = &r.source_language {
        push_field(super::LANGUAGE, lang);
    }
    if let Some(prompt) = &r.prompt {
        push_field(keys::PROMPT, prompt);
    }
    if let Some(fmt) = &r.response_format {
        push_field(keys::RESPONSE_FORMAT, fmt);
    }

    if let Some(t) = r.temperature {
        push_part_head(&mut out, boundary, keys::TEMPERATURE);
        out.extend_from_slice(b"\r\n\r\n");
        // Writing into a `Vec<u8>` cannot fail.
        let _ = write!(out, "{t}");
        out.extend_from_slice(b"\r\n");
    }
    if let Some(blob) = &r.audio {
        let bytes = match &blob.payload {
            MediaPayload::Bytes(b) => b.clone(),
            MediaPayload::B64(s) => {
                let Some(decoded) = decode_ir_b64(s) else {
                    return Bytes::new();
                };
                decoded
            }
        };

        let safe_mime = sanitize_mime_type(&blob.mime_type);

        if part_carries_delimiter(&bytes, boundary) {
            crate::codec::plane_warn!(
                "openai transcription egress: audio part carries the multipart delimiter; \
                 refusing the request rather than emitting a body it could inject parts into"
            );
            return Bytes::new();
        }
        push_part_head(&mut out, boundary, "file");
        // RULED 2A-sec 19:53 (4): a written form has no caller filename (a caller's own one is
        // relayed unchanged on the same-dialect path), so the part is named `audio` with the
        // stated type's extension, from which OpenAI reads the upload's format.
        out.extend_from_slice(b"; filename=\"audio");
        if let Some(extension) = transcription_file_extension(&safe_mime) {
            out.push(b'.');
            out.extend_from_slice(extension.as_bytes());
        }
        out.extend_from_slice(b"\"\r\nContent-Type: ");
        out.extend_from_slice(safe_mime.as_bytes());
        out.extend_from_slice(b"\r\n\r\n");
        out.extend_from_slice(&bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    Bytes::from(out)
}

/// A borrowed slice serialized as a JSON array of each element's wire view, built per element as
/// the serializer walks it (no intermediate array).
struct SeqWire<'a, T, W>(&'a [T], fn(&'a T) -> W);

impl<T, W> SeqWire<'_, T, W> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T, W: Serialize> Serialize for SeqWire<'_, T, W> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.0.iter().map(self.1))
    }
}

/// `{"url": ..}`, the object an OpenAI `image_url` member carries.
#[derive(Serialize)]
struct UrlWire<'a> {
    url: &'a str,
}

/// The OpenAI token-usage object of a leaf answer. Members are declared in the wire's key order
/// (sorted, as the serialized map always was).
#[derive(Serialize)]
struct TokenUsageWire<T> {
    input_tokens: T,
    output_tokens: T,
    total_tokens: T,
    #[serde(rename = "type")]
    kind: &'static str,
}

/// The whisper duration usage object, `{"seconds": .., "type": "duration"}`.
#[derive(Serialize)]
struct DurationUsageWire<'a> {
    seconds: &'a busbar_plugin_sdk::count::Count,
    #[serde(rename = "type")]
    kind: &'static str,
}

/// A transcription answer's `usage`, borrowed from its billing: only the duration and token
/// shapes have a wire form (the writer omits `usage` for any other).
struct TranscriptionUsageWire<'a> {
    billing: &'a Billing,
    response: &'a TranscriptionResp,
}

impl Serialize for TranscriptionUsageWire<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.billing {
            Billing::Duration { seconds } => DurationUsageWire {
                seconds,
                kind: super::W_DURATION,
            }
            .serialize(s),
            Billing::Tokens(t) => TokenUsageWire {
                input_tokens: self.response.wire_openai_input_tokens(t),
                output_tokens: crate::codec::usage_count::wire_token_count(t, "output", t.output),
                total_tokens: self.response.wire_total_tokens(t),
                kind: "tokens",
            }
            .serialize(s),
            _ => s.serialize_none(),
        }
    }
}

/// One transcription segment on the wire, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct SegmentWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    avg_logprob: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compression_ratio: Option<f64>,
    end: f64,
    id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    no_speech_prob: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker: Option<&'a str>,
    start: f64,
    text: &'a str,
}

fn segment_wire(s: &crate::codec::ir::audio::Segment) -> SegmentWire<'_> {
    SegmentWire {
        avg_logprob: s.avg_logprob,
        compression_ratio: s.compression_ratio,
        end: s.end,
        id: s.id,
        no_speech_prob: s.no_speech_prob,
        speaker: s.speaker.as_deref(),
        start: s.start,
        text: &s.text,
    }
}

/// One transcription word on the wire, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct WordWire<'a> {
    end: f64,
    start: f64,
    word: &'a str,
}

fn word_wire(w: &crate::codec::ir::audio::Word) -> WordWire<'_> {
    WordWire {
        end: w.end,
        start: w.start,
        word: &w.word,
    }
}

/// The OpenAI transcription JSON answer, borrowed from the IR and serialized straight into the
/// body (members in the wire's key order).
#[derive(Serialize)]
struct TranscriptionBodyWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'a str>,
    #[serde(skip_serializing_if = "SeqWire::is_empty")]
    segments: SeqWire<'a, crate::codec::ir::audio::Segment, SegmentWire<'a>>,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<TranscriptionUsageWire<'a>>,
    #[serde(skip_serializing_if = "SeqWire::is_empty")]
    words: SeqWire<'a, crate::codec::ir::audio::Word, WordWire<'a>>,
}

/// IR → openai transcription response wire (the body of [`OpenAiTranscription::write_response`], moved
/// behind the `(transcription, openai)` key).
pub fn write_transcription_response(r: &TranscriptionResp) -> WireBody {
    if matches!(
        r.response_format.as_deref(),
        Some(keys::TEXT | "srt" | "vtt")
    ) {
        return WireBody::typed(SlabBytes::from(r.text.as_bytes()), "text/plain");
    }
    let body = TranscriptionBodyWire {
        duration: r.duration_seconds,
        language: r.detected_language.as_deref(),
        segments: SeqWire(&r.segments, segment_wire),
        text: &r.text,
        usage: r
            .usage
            .as_ref()
            .filter(|u| matches!(u, Billing::Duration { .. } | Billing::Tokens(_)))
            .map(|billing| TranscriptionUsageWire {
                billing,
                response: r,
            }),
        words: SeqWire(&r.words, word_wire),
    };
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

struct ParsedTranscriptionUsage {
    billing: Billing,
    prompt_counts_refused: Option<bool>,
    stated_token_total: StatedTokenTotal,
}

/// OpenAI transcription duration or token usage, shared by the response codec and billing tap.
fn parse_transcription_usage(
    wire: &[u8],
    u: &Value,
) -> Result<Option<ParsedTranscriptionUsage>, CodecError> {
    match u.get(keys::TYPE).and_then(Value::as_str) {
        Some(super::W_DURATION) => {
            if u.get(super::SECONDS).is_none() {
                return Ok(None);
            }
            // TODO(cold): the malformed-usage refusal names the bad count.
            let seconds = busbar_plugin_sdk::count::Count::read_at(wire, "/usage/seconds")
                .map_err(|e| CodecError::Malformed(format!("usage.seconds: {e}")))?
                .ok_or_else(|| {
                    CodecError::Malformed("usage.seconds: located then lost".to_string())
                })?;
            Ok(Some(ParsedTranscriptionUsage {
                billing: Billing::Duration { seconds },
                prompt_counts_refused: None,
                stated_token_total: StatedTokenTotal::Absent,
            }))
        }

        _ => {
            use crate::codec::usage_count::{
                read_usage, stated_total_note, CountRead, CountSlot, UsageCount,
            };
            const TOKEN_COUNTS: &[UsageCount] = &[
                (CountSlot::Input, CountRead::Zero(&[keys::INPUT_TOKENS])),
                (CountSlot::Output, CountRead::Zero(&[keys::OUTPUT_TOKENS])),
            ];
            let mut measured = read_usage(super::VENDOR_NAME, Some(u), TOKEN_COUNTS)
                .map_err(|error| CodecError::Malformed(format!("{error:?}")))?;
            measured.detail.usage_identity_note = stated_total_note(
                super::VENDOR_NAME,
                "openai.transcription.usage",
                u.get(keys::TOTAL_TOKENS),
                &mut measured,
            );
            Ok(Some(ParsedTranscriptionUsage {
                billing: Billing::Tokens(measured.to_token_usage()),
                prompt_counts_refused: Some(measured.detail.token_count_refusals.input),
                stated_token_total: measured.detail.stated_token_total,
            }))
        }
    }
}

/// Speech (TTS): `{input}` IN → binary audio OUT.
struct OpenAiSpeech;

leaf_op! {
    OpenAiSpeech: super::VENDOR_NAME,
    SpeechReqHandle = read_speech_request,
    SpeechRespHandle = read_speech_response;
    // PCM samples that happen to parse as JSON must still reach the caller byte for byte.
    fn read_response_doc(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        answer: crate::codec::proto_codec::AnswerDoc<'_>,
    ) -> Result<Box<dyn crate::sdk::ir::handle::IrHandle>, CodecError> {
        self.read_response(host, answer.bytes())
    }
}

/// The OpenAI speech (TTS) request, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct SpeechRequestWire<'a> {
    input: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<&'a str>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f32>,
    voice: &'a str,
}

/// IR → openai speech (TTS) request wire (the body of [`OpenAiSpeech::write_request`], moved behind
/// the `(speech, openai)` key).
pub fn write_speech_request(r: &SpeechReq) -> Bytes {
    let body = SpeechRequestWire {
        input: &r.input,
        instructions: r.instructions.as_deref(),
        model: &r.model,
        response_format: r.response_format.as_deref(),
        speed: r.speed,
        voice: &r.timbre,
    };
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// IR → openai speech (TTS) response wire (the body of [`OpenAiSpeech::write_response`], moved behind
/// the `(speech, openai)` key): raw audio bytes with the blob's own content-type.
pub fn write_speech_response(r: &SpeechResp) -> WireBody {
    let Some(blob) = &r.audio else {
        return WireBody::json(SlabBytes::default());
    };
    let bytes = match &blob.payload {
        MediaPayload::Bytes(b) => b.clone(),
        MediaPayload::B64(s) => {
            let Some(decoded) = decode_ir_b64(s) else {
                return WireBody::json(SlabBytes::default());
            };
            decoded
        }
    };
    // Headerless 24 kHz 16-bit mono PCM (Gemini TTS's `audio/L16;codec=pcm;rate=24000`, which the
    // Gemini reader states as such) is OpenAI's own `pcm` format byte for byte: it is labelled as
    // OpenAI labels that format, `audio/pcm`.
    let openai_pcm = crate::codec::framework::PcmParams {
        sample_rate: 24000,
        channels: 1,
        bit_depth: 16,
    };
    if blob.pcm == Some(openai_pcm) {
        return WireBody::typed(bytes, OPENAI_PCM);
    }
    WireBody::typed(bytes, &sanitize_mime_type(&blob.mime_type))
}

/// The media type OpenAI's speech endpoint answers its `pcm` response format with.
const OPENAI_PCM: &str = "audio/pcm";

use crate::codec::ir::embeddings::{
    EmbInput, EmbeddingItem, EmbeddingsReq, EmbeddingsResp, EncFmt, VectorData,
};

/// openai embeddings wire → IR (used when openai is the INGRESS of a cross-protocol call).
struct OpenAiEmbeddings;

leaf_op! {
    OpenAiEmbeddings: super::VENDOR_NAME,
    EmbeddingsReqHandle = read_embeddings_request,
    EmbeddingsRespHandle = read_embeddings_response;
    // Token-metered: buffer the same-protocol non-stream 2xx body so the default
    // `extract_usage` can read the `usage` object and bill the virtual key's TPM/spend
    // (the cross-protocol path already bills; this closes the same-protocol gap).
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        let usage = usage_subtree(body)?;
        Ok(read_embeddings_usage(usage.as_ref()).map(|usage| usage.to_token_usage()))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::Billing> {
        let usage = usage_subtree(body).ok().flatten()?;
        read_embeddings_usage(Some(&usage)).map(|usage| Billing::Tokens(usage.to_token_usage()))
    }

}

/// An OpenAI embeddings `input`: one string, or an array of strings.
#[derive(Serialize)]
#[serde(untagged)]
enum EmbeddingsInputWire<'a> {
    One(&'a str),
    Many(&'a [String]),
}

/// The OpenAI embeddings request, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct EmbeddingsRequestWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding_format: Option<&'static str>,
    input: EmbeddingsInputWire<'a>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<&'a str>,
}

/// IR → openai embeddings request wire (the body of [`OpenAiEmbeddings::write_request`], moved behind
/// the `(embeddings, openai)` key).
pub fn write_embeddings_request(r: &EmbeddingsReq) -> Bytes {
    let input = match &r.input {
        EmbInput::Text(v) if v.len() == 1 => EmbeddingsInputWire::One(&v[0]),
        EmbInput::Text(v) => EmbeddingsInputWire::Many(v),
    };
    let body = EmbeddingsRequestWire {
        dimensions: r.dimensions,
        encoding_format: r
            .encoding_formats
            .contains(&EncFmt::Base64)
            .then_some(keys::BASE64),
        input,
        model: &r.model,
        user: r.user.as_deref(),
    };
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// One embedding vector on the wire: floats, base64 text, or integers.
#[derive(Serialize)]
#[serde(untagged)]
enum VectorWire<'a> {
    Floats(&'a [f32]),
    Text(&'a str),
    Ints(&'a [i32]),
}

/// One `data` entry of an OpenAI embeddings answer (members in the wire's key order).
#[derive(Serialize)]
struct EmbeddingWire<'a> {
    embedding: VectorWire<'a>,
    index: usize,
    object: &'static str,
}

/// The float vector when the item has one; otherwise its first vector if that is base64 or
/// integers; otherwise an empty array.
fn embedding_wire(item: &EmbeddingItem) -> EmbeddingWire<'_> {
    let embedding = match item.vectors.get(&EncFmt::Float) {
        Some(VectorData::Float(f)) => VectorWire::Floats(f),
        _ => match item.vectors.values().next() {
            Some(VectorData::Base64(b)) => VectorWire::Text(b),
            Some(VectorData::Int(v)) => VectorWire::Ints(v),
            _ => VectorWire::Floats(&[]),
        },
    };
    EmbeddingWire {
        embedding,
        index: item.index,
        object: keys::EMBEDDING,
    }
}

/// The OpenAI embeddings `usage` object (members in the wire's key order).
#[derive(Serialize)]
struct EmbeddingsUsageWire<T> {
    prompt_tokens: T,
    total_tokens: T,
}

/// The OpenAI embeddings answer, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct EmbeddingsResponseWire<'a, T> {
    data: SeqWire<'a, EmbeddingItem, EmbeddingWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    object: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<EmbeddingsUsageWire<T>>,
}

/// IR → openai embeddings response wire (the body of [`OpenAiEmbeddings::write_response`], moved
/// behind the `(embeddings, openai)` key).
pub fn write_embeddings_response(r: &EmbeddingsResp) -> WireBody {
    let body = EmbeddingsResponseWire {
        data: SeqWire(&r.embeddings, embedding_wire),
        model: r.model.as_deref(),
        object: super::LIST,
        usage: r.usage.as_ref().map(|u| EmbeddingsUsageWire {
            prompt_tokens: match r.prompt_count_refused {
                Some(true) => Value::Null,
                Some(false) => {
                    crate::codec::usage_count::wire_known_token_sum(u, &["input"], u.input)
                }
                None => crate::codec::usage_count::wire_token_count(u, "input", u.input),
            },
            total_tokens: r.stated_token_total.wire_total(u),
        }),
    };
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

use crate::codec::framework::ImageOutput;
use crate::codec::ir::image::{ImageOp, ImageReq, ImageResp, ImageSize};

struct OpenAiImage;

leaf_op! {
    OpenAiImage: super::VENDOR_NAME,
    ImageReqHandle = read_image_request,
    ImageRespHandle = read_image_response;
    // Buffer the same-protocol non-stream 2xx body so the default `extract_usage` runs this op's
    // reader: a gpt-image-1 answer's reported tokens bill as `input` / `output` (a present
    // unreadable count is refused; see `read_image_usage`), and an answer with no count-bearing
    // `usage` bills its `images` count.
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault> {
        let (start, end) = crate::codec::wire::scan::valid_span(body)
            .ok_or(crate::codec::cells::UsageTapFault::Decode)?;
        let doc = crate::codec::wire::Raw::new(&body[start..end]);
        let [data, usage] = doc.pick([keys::DATA, keys::USAGE]);
        let Some(data) = data.filter(|d| d.is_array()) else {
            return Err(crate::codec::cells::UsageTapFault::Decode);
        };
        for entry in data.elems() {
            let [b64, url] = entry.pick([super::B64_JSON, keys::URL]);
            if !b64.is_some_and(crate::codec::wire::Raw::is_string)
                && !url.is_some_and(crate::codec::wire::Raw::is_string)
            {
                return Err(crate::codec::cells::UsageTapFault::Decode);
            }
        }
        let usage = usage.map(crate::codec::json::legacy::tree);
        Ok(read_image_usage_member(usage.as_ref()))
    }
    fn recover_response_billing(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Option<Billing> {
        let usage = usage_subtree(body).ok().flatten()?;
        read_image_usage_member(Some(&usage)).map(Billing::Tokens)
    }

}

/// An OpenAI image `size`: `"{width}x{height}"`, written straight into the body, or `"auto"`.
struct ImageSizeWire(ImageSize);

impl Serialize for ImageSizeWire {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            ImageSize::Wh { width, height } => s.collect_str(&format_args!("{width}x{height}")),
            ImageSize::Auto => s.serialize_str(keys::AUTO),
        }
    }
}

/// The OpenAI image generation request, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct ImageRequestWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<&'a str>,
    model: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    moderation: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_compression: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_format: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<ImageSizeWire>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<&'a str>,
}

/// IR → openai image request wire (the body of [`OpenAiImage::write_request`], moved behind the
/// `(image, openai)` key).
pub fn write_image_request(r: &ImageReq) -> Bytes {
    let response_format = r.response_format.as_deref().or_else(|| {
        (r.from_gemini_predict && matches!(r.model.as_str(), "dall-e-2" | "dall-e-3"))
            .then_some(super::B64_JSON)
    });
    let body = ImageRequestWire {
        background: r.background.as_deref(),
        model: &r.model,
        moderation: r.moderation.as_deref(),
        n: r.n,
        output_compression: r.output_compression,
        output_format: r.output_format.as_deref(),
        prompt: r.prompt.as_deref(),
        quality: r.quality.as_deref(),
        response_format,
        size: r.size.map(ImageSizeWire),
        style: r.style.as_deref(),
        user: r.user.as_deref(),
    };
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// One `data` entry of an OpenAI image answer (members in the wire's key order).
#[derive(Serialize)]
struct ImageDataWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    b64_json: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revised_prompt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<&'a str>,
}

fn image_data_wire(img: &ImageOutput) -> ImageDataWire<'_> {
    ImageDataWire {
        b64_json: img.b64.as_deref(),
        revised_prompt: img.revised_prompt.as_deref(),
        url: img.url.as_deref(),
    }
}

/// The OpenAI image `usage` object: each count as the billed-count seam writes it (a refused count
/// is `null`, never 0).
#[derive(Serialize)]
struct ImageUsageWire {
    input_tokens: Value,
    output_tokens: Value,
    total_tokens: Value,
}

/// The OpenAI image answer, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct ImageResponseWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    created: Option<u64>,
    data: SeqWire<'a, ImageOutput, ImageDataWire<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<ImageUsageWire>,
}

/// IR → openai image response wire (the body of [`OpenAiImage::write_response`], moved behind the
/// `(image, openai)` key).
pub fn write_image_response(r: &ImageResp) -> WireBody {
    let body = ImageResponseWire {
        created: r.created,
        data: SeqWire(&r.images, image_data_wire),
        usage: r.usage.as_ref().map(|u| ImageUsageWire {
            input_tokens: crate::codec::usage_count::wire_token_count(
                u,
                crate::codec::ir::open_class::INPUT_CLASS,
                u.input,
            ),
            output_tokens: crate::codec::usage_count::wire_token_count(
                u,
                crate::codec::ir::open_class::OUTPUT_CLASS,
                u.output,
            ),
            total_tokens: crate::codec::usage_count::wire_token_total(u),
        }),
    };
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

struct OpenAiModeration;

leaf_op! {
    OpenAiModeration: super::VENDOR_NAME,
    ModerationReqHandle = read_moderation_request,
    ModerationRespHandle = read_moderation_response;
}

/// The OpenAI moderation request, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct ModerationRequestWire<'a> {
    input: ModerationInputWire<'a>,
    model: &'a str,
}

/// IR → openai moderation request wire (the body of [`OpenAiModeration::write_request`], moved behind
/// the `(moderation, openai)` key).
fn write_moderation_request(r: &ModerationReq) -> Bytes {
    let body = ModerationRequestWire {
        input: ModerationInputWire(&r.input),
        model: &r.model,
    };
    Bytes::from(crate::codec::json::legacy::to_vec(&body).unwrap_or_default())
}

/// One OpenAI moderation result, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct ModerationResultWire<'a> {
    categories: &'a BTreeMap<String, bool>,
    category_applied_input_types: &'a BTreeMap<String, Vec<String>>,
    category_scores: &'a BTreeMap<String, f64>,
    flagged: bool,
}

fn moderation_result_wire(res: &ModerationResult) -> ModerationResultWire<'_> {
    ModerationResultWire {
        categories: &res.categories,
        category_applied_input_types: &res.applied_input_types,
        category_scores: &res.category_scores,
        flagged: res.flagged,
    }
}

/// The OpenAI moderation answer, borrowed from the IR (members in the wire's key order).
#[derive(Serialize)]
struct ModerationResponseWire<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    results: SeqWire<'a, ModerationResult, ModerationResultWire<'a>>,
}

/// IR → openai moderation response wire (the body of [`OpenAiModeration::write_response`], moved
/// behind the `(moderation, openai)` key).
fn write_moderation_response(r: &ModerationResp) -> WireBody {
    let body = ModerationResponseWire {
        id: r.id.as_deref(),
        model: r.model.as_deref(),
        results: SeqWire(&r.results, moderation_result_wire),
    };
    WireBody::json(SlabBytes::from(
        crate::codec::json::legacy::to_vec(&body).unwrap_or_default(),
    ))
}

fn parse_input(v: Option<&Value>) -> Result<Vec<ModerationInput>, IngressReject> {
    match v {
        Some(Value::String(s)) => Ok(vec![ModerationInput::Text(s.clone())]),
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|item| match item {
                Value::String(s) => Ok(ModerationInput::Text(s.clone())),
                Value::Object(o) => match o.get(keys::TYPE).and_then(Value::as_str) {
                    Some(keys::IMAGE_URL) => o
                        .get(keys::IMAGE_URL)
                        .and_then(|iu| iu.get(keys::URL))
                        .and_then(Value::as_str)
                        .map(|u| ModerationInput::ImageUrl(u.to_string()))
                        .ok_or_else(|| IngressReject::BadRequest("image_url missing url".into())),
                    _ => o
                        .get(keys::TEXT)
                        .and_then(Value::as_str)
                        .map(|t| ModerationInput::Text(t.to_string()))
                        .ok_or_else(|| IngressReject::BadRequest("input item missing text".into())),
                },
                _ => Err(IngressReject::BadRequest("invalid input item".into())),
            })
            .collect(),
        _ => Err(IngressReject::BadRequest(
            "moderation request missing `input`".into(),
        )),
    }
}

/// One item of an OpenAI moderation `input` array (members in the wire's key order).
#[derive(Serialize)]
#[serde(untagged)]
enum ModerationPartWire<'a> {
    Text {
        text: &'a str,
        #[serde(rename = "type")]
        kind: &'static str,
    },
    Image {
        image_url: UrlWire<'a>,
        #[serde(rename = "type")]
        kind: &'static str,
    },
}

/// An OpenAI moderation `input`: a lone text input is the bare string, anything else an array of
/// typed parts.
struct ModerationInputWire<'a>(&'a [ModerationInput]);

impl Serialize for ModerationInputWire<'_> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if let [ModerationInput::Text(text)] = self.0 {
            return s.serialize_str(text);
        }
        s.collect_seq(self.0.iter().map(|i| match i {
            ModerationInput::Text(text) => ModerationPartWire::Text {
                text,
                kind: keys::TEXT,
            },
            ModerationInput::ImageUrl(url) => ModerationPartWire::Image {
                image_url: UrlWire { url },
                kind: keys::IMAGE_URL,
            },
        }))
    }
}

fn parse_result(v: &Value) -> Result<ModerationResult, CodecError> {
    Ok(ModerationResult {
        flagged: v
            .get(super::FLAGGED)
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                CodecError::Malformed("moderation result requires a boolean flagged verdict".into())
            })?,
        categories: obj_map(v.get(super::CATEGORIES), |x| x.as_bool()),
        category_scores: obj_map(v.get(super::CATEGORY_SCORES), |x| x.as_f64()),
        applied_input_types: obj_map(v.get(super::CATEGORY_APPLIED_INPUT_TYPES), |x| {
            x.as_array().map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
        }),
    })
}

fn obj_map<T>(v: Option<&Value>, f: impl Fn(&Value) -> Option<T>) -> BTreeMap<String, T> {
    v.and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, val)| f(val).map(|t| (k.clone(), t)))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "tests/handler_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/speech_mime_regression_tests.rs"]
mod speech_mime_regression_tests;

/// Wire -> concrete `TranscriptionReq` parse, extracted from the `OperationHandler::read_request`
pub fn read_transcription_request(
    body: &[u8],
    content_type: &str,
) -> Result<crate::codec::ir::audio::TranscriptionReq, IngressReject> {
    let mut req = TranscriptionReq::default();
    let complete = crate::codec::multipart::visit_transcription_fields(
        content_type,
        body,
        |name, content_type, value| match name.known(&[
            keys::MODEL,
            super::LANGUAGE,
            keys::PROMPT,
            keys::RESPONSE_FORMAT,
            keys::TEMPERATURE,
            super::FILE,
        ]) {
            Some(keys::MODEL) => req.model = String::from_utf8_lossy(value).trim().to_string(),
            Some(super::LANGUAGE) => {
                req.source_language = Some(String::from_utf8_lossy(value).trim().to_string())
            }
            Some(keys::PROMPT) => req.prompt = Some(String::from_utf8_lossy(value).into_owned()),
            Some(keys::RESPONSE_FORMAT) => {
                req.response_format = Some(String::from_utf8_lossy(value).trim().to_string())
            }
            Some(keys::TEMPERATURE) => {
                req.temperature = String::from_utf8_lossy(value).trim().parse().ok()
            }
            Some(super::FILE) => {
                req.audio = Some(MediaBlob {
                    payload: MediaPayload::Bytes(SlabBytes::from(value)),
                    mime_type: content_type
                        .map_or(
                            Cow::Borrowed(keys::APPLICATION_OCTET_STREAM),
                            sanitize_mime_type,
                        )
                        .into_owned(),
                    pcm: None,
                })
            }
            _ => {}
        },
    );
    if !complete || req.audio.is_none() {
        return Err(IngressReject::BadRequest(
            "transcription requires a file part".into(),
        ));
    }
    Ok(req)
}

/// Wire -> concrete `TranscriptionResp` parse, extracted from the `OperationHandler::read_response`
pub fn read_transcription_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::TranscriptionResp, CodecError> {
    let v = match serde_json::from_slice::<Value>(wire) {
        Ok(v) if v.get(keys::TEXT).is_some_and(Value::is_string) => v,

        _ => {
            return Ok(TranscriptionResp {
                text: String::from_utf8_lossy(wire).into_owned(),
                response_format: Some(keys::TEXT.to_string()),
                ..Default::default()
            });
        }
    };
    let text = v
        .get(keys::TEXT)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let segments = v
        .get(super::SEGMENTS)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|s| crate::codec::ir::audio::Segment {
                    id: s.get(keys::ID).and_then(Value::as_i64).unwrap_or(0),
                    start: s.get(keys::START).and_then(Value::as_f64).unwrap_or(0.0),
                    end: s.get(keys::END).and_then(Value::as_f64).unwrap_or(0.0),
                    text: s
                        .get(keys::TEXT)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    avg_logprob: s.get(super::AVG_LOGPROB).and_then(Value::as_f64),
                    no_speech_prob: s.get(super::NO_SPEECH_PROB).and_then(Value::as_f64),
                    compression_ratio: s.get(super::COMPRESSION_RATIO).and_then(Value::as_f64),
                    speaker: s
                        .get(keys::SPEAKER)
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default();
    let words = v
        .get(super::W_WORDS)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|w| crate::codec::ir::audio::Word {
                    word: w
                        .get(super::WORD)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    start: w.get(keys::START).and_then(Value::as_f64).unwrap_or(0.0),
                    end: w.get(keys::END).and_then(Value::as_f64).unwrap_or(0.0),
                })
                .collect()
        })
        .unwrap_or_default();
    let measured = v
        .get(keys::USAGE)
        .map(|u| parse_transcription_usage(wire, u))
        .transpose()?
        .flatten();
    Ok(TranscriptionResp {
        text,
        detected_language: v
            .get(super::LANGUAGE)
            .and_then(Value::as_str)
            .map(str::to_string),
        duration_seconds: v.get(super::W_DURATION).and_then(Value::as_f64),
        segments,
        words,
        prompt_counts_refused: measured.as_ref().and_then(|u| u.prompt_counts_refused),
        stated_token_total: measured
            .as_ref()
            .map_or(StatedTokenTotal::Absent, |u| u.stated_token_total),
        usage: measured.map(|u| u.billing),
        ..Default::default()
    })
}

/// Wire -> concrete `SpeechReq` parse, extracted from the `OperationHandler::read_request`
pub fn read_speech_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::audio::SpeechReq, IngressReject> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let get = |k: &str| {
        wire.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(SpeechReq {
        input: get(keys::INPUT),
        model: get(keys::MODEL),
        timbre: get("voice"),
        response_format: wire
            .get(keys::RESPONSE_FORMAT)
            .and_then(Value::as_str)
            .map(|format| std::borrow::Cow::Owned(format.to_string())),
        instructions: wire
            .get(keys::INSTRUCTIONS)
            .and_then(Value::as_str)
            .map(str::to_string),
        speed: wire
            .get(super::SPEED)
            .and_then(Value::as_f64)
            .map(|s| s as f32),
        ..Default::default()
    })
}

/// Wire -> concrete `SpeechResp` parse, extracted from the `OperationHandler::read_response`
pub fn read_speech_response(
    wire: &[u8],
) -> Result<crate::codec::ir::audio::SpeechResp, CodecError> {
    Ok(SpeechResp {
        audio: Some(MediaBlob {
            payload: MediaPayload::Bytes(SlabBytes::from(wire)),
            mime_type: sniff_speech_audio_mime(wire).into(),
            pcm: None,
        }),

        usage: Some(Billing::Flat),
        ..Default::default()
    })
}

/// Recover the audio Content-Type of an OpenAI speech (TTS) response body from its container magic
/// bytes, mapping onto the mime for each `response_format` the endpoint can emit.
fn sniff_speech_audio_mime(wire: &[u8]) -> &'static str {
    if wire.starts_with(b"ID3") {
        keys::AUDIO_MPEG
    } else if wire.starts_with(b"OggS") {
        "audio/opus"
    } else if wire.starts_with(b"fLaC") {
        "audio/flac"
    } else if wire.len() >= 12 && wire[0..4] == *b"RIFF" && wire[8..12] == *b"WAVE" {
        super::AUDIO_WAV
    } else if wire.len() >= 2 && wire[0] == 0xFF && (wire[1] == 0xF1 || wire[1] == 0xF9) {
        "audio/aac"
    } else {
        keys::AUDIO_MPEG
    }
}

/// Wire -> concrete `EmbeddingsReq` parse, extracted from the `OperationHandler::read_request`
pub fn read_embeddings_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::embeddings::EmbeddingsReq, IngressReject> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let model = wire
        .get(keys::MODEL)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let input = match wire.get(keys::INPUT) {
        Some(Value::String(s)) => EmbInput::Text(vec![s.clone()]),
        Some(Value::Array(a)) => {
            if a.is_empty() || !a.iter().all(Value::is_string) {
                return Err(IngressReject::BadRequest(
                    "embeddings `input` must be a string or a non-empty array of strings \
                         (pre-tokenized integer input is not supported)"
                        .into(),
                ));
            }
            EmbInput::Text(
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
            )
        }
        _ => {
            return Err(IngressReject::BadRequest(
                "embeddings request missing `input`".into(),
            ));
        }
    };
    let dimensions = wire
        .get(keys::DIMENSIONS)
        .and_then(Value::as_u64)
        .and_then(|d| u32::try_from(d).ok());
    let encoding_formats = match wire.get(super::ENCODING_FORMAT).and_then(Value::as_str) {
        Some(keys::BASE64) => vec![EncFmt::Base64],
        _ => vec![EncFmt::Float],
    };
    Ok(EmbeddingsReq {
        model,
        input,
        dimensions,
        encoding_formats,
        user: wire
            .get(keys::USER)
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    })
}

/// Wire -> concrete `EmbeddingsResp` parse, extracted from the `OperationHandler::read_response`
pub fn read_embeddings_response(
    wire: &[u8],
) -> Result<crate::codec::ir::embeddings::EmbeddingsResp, CodecError> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let embeddings = v
        .get(keys::DATA)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CodecError::Malformed("OpenAI embeddings response missing data array".into())
        })?
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let index = match d.get(keys::INDEX) {
                None => idx,
                Some(value) => value
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| {
                        CodecError::Malformed("invalid OpenAI embedding index".into())
                    })?,
            };
            let mut item = EmbeddingItem {
                index,
                ..Default::default()
            };
            if let Some(f) = d.get(keys::EMBEDDING).and_then(Value::as_array) {
                let malformed =
                    || CodecError::Malformed("invalid OpenAI embedding component".into());
                let coordinates = f
                    .iter()
                    .map(|value| {
                        let number = value.as_f64().ok_or_else(malformed)? as f32;
                        number.is_finite().then_some(number).ok_or_else(malformed)
                    })
                    .collect::<Result<Vec<_>, CodecError>>()?;
                item.vectors
                    .insert(EncFmt::Float, VectorData::Float(coordinates));
            } else if let Some(b) = d.get(keys::EMBEDDING).and_then(Value::as_str) {
                item.vectors
                    .insert(EncFmt::Base64, VectorData::Base64(b.to_string()));
            } else {
                return Err(CodecError::Malformed(
                    "OpenAI embedding must be an array or base64 string".into(),
                ));
            }
            Ok(item)
        })
        .collect::<Result<Vec<_>, CodecError>>()?;

    let usage = read_embeddings_usage(v.get(keys::USAGE));
    Ok(EmbeddingsResp {
        model: v
            .get(keys::MODEL)
            .and_then(Value::as_str)
            .map(str::to_string),
        object_kind: Some(super::LIST.into()),
        embeddings,
        usage: usage
            .as_ref()
            .map(crate::codec::ir::IrUsage::to_token_usage),
        prompt_count_refused: usage.as_ref().map(|u| u.detail.token_count_refusals.input),
        stated_token_total: usage.map_or(StatedTokenTotal::Absent, |u| u.detail.stated_token_total),
        ..Default::default()
    })
}

/// A complete root usage member can survive a cut before the containing embedding answer ends.
pub(crate) fn truncated_embeddings_usage(
    prefix: &[u8],
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let usage = crate::codec::json::legacy::tree(
        crate::codec::usage_tail::isolate_tail_usage_object(prefix, b"\"usage\"")?,
    );
    read_embeddings_usage(Some(&usage)).map(|u| u.to_token_usage())
}

fn read_embeddings_usage(usage: Option<&Value>) -> Option<crate::codec::ir::IrUsage> {
    use crate::codec::usage_count::{
        read_usage, stated_total_note, CountRead, CountSlot, UsageCount,
    };
    const COUNTS: &[UsageCount] = &[(CountSlot::Input, CountRead::Zero(&[super::PROMPT_TOKENS]))];
    let usage = usage?;
    let mut measured = read_usage(super::VENDOR_NAME, Some(usage), COUNTS).ok()?;
    measured.detail.usage_identity_note = stated_total_note(
        super::VENDOR_NAME,
        "openai.embeddings.usage",
        usage.get(keys::TOTAL_TOKENS),
        &mut measured,
    );
    Some(measured)
}

/// Wire -> concrete `ImageReq` parse, extracted from the `OperationHandler::read_request`
pub fn read_image_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::image::ImageReq, IngressReject> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let model = wire
        .get(keys::MODEL)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    if wire.get("image").is_some() {
        return Err(IngressReject::UnsupportedSubOp {
            op: OpVerb::IMAGE,
            model,
        });
    }
    let size = wire.get(super::SIZE).and_then(Value::as_str).and_then(|s| {
        if s == keys::AUTO {
            Some(ImageSize::Auto)
        } else {
            s.split_once('x').and_then(|(w, h)| {
                Some(ImageSize::Wh {
                    width: w.parse().ok()?,
                    height: h.parse().ok()?,
                })
            })
        }
    });
    Ok(ImageReq {
        op: ImageOp::Generate,
        model,
        prompt: wire
            .get(keys::PROMPT)
            .and_then(Value::as_str)
            .map(str::to_string),
        n: wire
            .get(super::W_N)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        size,
        quality: wire
            .get(keys::QUALITY)
            .and_then(Value::as_str)
            .map(str::to_string),
        style: wire
            .get(super::STYLE)
            .and_then(Value::as_str)
            .map(str::to_string),
        response_format: wire
            .get(keys::RESPONSE_FORMAT)
            .and_then(Value::as_str)
            .map(str::to_string),

        background: wire
            .get(super::BACKGROUND)
            .and_then(Value::as_str)
            .map(str::to_string),
        output_format: wire
            .get(keys::OUTPUT_FORMAT)
            .and_then(Value::as_str)
            .map(str::to_string),
        output_compression: wire
            .get(super::OUTPUT_COMPRESSION)
            .and_then(Value::as_u64)
            .and_then(|c| u8::try_from(c).ok()),
        moderation: wire
            .get(keys::MODERATION)
            .and_then(Value::as_str)
            .map(str::to_string),
        user: wire
            .get(keys::USER)
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    })
}

/// A gpt-image-1 answer's `usage`, billed as `input` / `output` tokens through the crate's one
/// billed-count seam ([`crate::codec::usage_count::token_usage`]): a present unreadable count is
/// refused, never read as 0. `null` or absent is no usage; a non-object `usage` is refused, naming
/// `usage`; an object with no input/output count and no refusal (`{}`, a lone `total_tokens`) is no
/// usage, so the answer bills its image count instead (never a silent zero).
fn read_image_usage(v: &Value) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    read_image_usage_member(v.get(keys::USAGE))
}

fn read_image_usage_member(
    usage: Option<&Value>,
) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
    let usage = usage.filter(|u| !u.is_null())?;
    if !usage.is_object() {
        let refusal = crate::codec::usage_count::unreadable(keys::USAGE, usage);
        crate::codec::usage_count::refused_count(super::VENDOR_NAME, &refusal);
        return Some(busbar_plugin_sdk::billing::TokenUsage {
            exact_counts: Some(BTreeMap::new()),
            refused_counts: vec![refusal.to_string()],
            ..Default::default()
        });
    }
    let read = crate::codec::usage_count::token_usage(
        super::VENDOR_NAME,
        Some(usage),
        &[
            (
                keys::INPUT_TOKENS,
                crate::codec::ir::open_class::INPUT_CLASS,
            ),
            (
                keys::OUTPUT_TOKENS,
                crate::codec::ir::open_class::OUTPUT_CLASS,
            ),
        ],
    )?;
    let counted = read.exact_counts.as_ref().is_some_and(|e| !e.is_empty());
    (counted || !read.refused_counts.is_empty()).then_some(read)
}

/// Wire -> concrete `ImageResp` parse, extracted from the `OperationHandler::read_response`
pub fn read_image_response(wire: &[u8]) -> Result<crate::codec::ir::image::ImageResp, CodecError> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let mime_type = match v.get(keys::OUTPUT_FORMAT).and_then(Value::as_str) {
        Some("jpeg") => Some(keys::IMAGE_JPEG),
        Some("webp") => Some("image/webp"),
        Some("png") => Some("image/png"),
        _ => None,
    };
    let images: Vec<ImageOutput> = v
        .get(keys::DATA)
        .and_then(Value::as_array)
        .ok_or_else(|| CodecError::Malformed("image response requires a data array".into()))?
        .iter()
        .map(|d| {
            let b64 = d.get(super::B64_JSON).and_then(Value::as_str);
            let url = d.get(keys::URL).and_then(Value::as_str);
            if b64.is_none() && url.is_none() {
                return Err(CodecError::Malformed(
                    "image response entry requires b64_json or url".into(),
                ));
            }
            Ok(ImageOutput {
                mime_type: mime_type.map(str::to_owned),
                b64: b64.map(str::to_string),
                url: url.map(str::to_string),
                revised_prompt: d
                    .get(super::REVISED_PROMPT)
                    .and_then(Value::as_str)
                    .map(str::to_string),
                ..Default::default()
            })
        })
        .collect::<Result<_, CodecError>>()?;

    // The provider bills a token-priced image as its output tokens: a stated count is the whole
    // charge, so the image count bills only when no count-bearing `usage` was reported.
    let usage = read_image_usage(&v);
    let cost_basis = usage.is_none().then(|| crate::codec::ir::image::CostBasis {
        count: u32::try_from(images.len()).unwrap_or(u32::MAX),
        ..Default::default()
    });
    Ok(ImageResp {
        created: v.get(super::CREATED).and_then(Value::as_u64),
        images,
        usage,
        cost_basis,
        ..Default::default()
    })
}

/// Wire -> concrete `ModerationReq` parse, extracted from the `OperationHandler::read_request`
pub(crate) fn read_moderation_request(
    body: &[u8],
    _content_type: &str,
) -> Result<crate::codec::ir::moderation::ModerationReq, IngressReject> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let wire: Value =
        serde_json::from_slice(body).map_err(|e| IngressReject::BadRequest(e.to_string()))?;
    let model = wire
        .get(keys::MODEL)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let input = parse_input(wire.get(keys::INPUT))?;
    Ok(ModerationReq {
        model,
        input,
        extra: BTreeMap::new(),
    })
}

/// Wire -> concrete `ModerationResp` parse, extracted from the `OperationHandler::read_response`
pub fn read_moderation_response(
    wire: &[u8],
) -> Result<crate::codec::ir::moderation::ModerationResp, CodecError> {
    // TODO(cold): the parse refusal carries the decoder's message.
    let v: Value =
        serde_json::from_slice(wire).map_err(|e| CodecError::Malformed(e.to_string()))?;
    let results = v
        .get(keys::RESULTS)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CodecError::Malformed("moderation response requires a results array".into())
        })?
        .iter()
        .map(parse_result)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ModerationResp {
        id: v.get(keys::ID).and_then(Value::as_str).map(str::to_string),
        model: v
            .get(keys::MODEL)
            .and_then(Value::as_str)
            .map(str::to_string),
        results,
        extra: BTreeMap::new(),
    })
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
        moderation: Some(LeafCodec {
            write_request: write_moderation_request,
            write_response: write_moderation_response,
            #[cfg(test)]
            read_request: read_moderation_request,
            #[cfg(test)]
            read_response: read_moderation_response,
        }),
        ..crate::codec::leaf_codec::LeafCodecs::NONE
    };

#[cfg(test)]
#[path = "tests/audit_embedding_billing_tests.rs"]
mod audit_embedding_billing_tests;
