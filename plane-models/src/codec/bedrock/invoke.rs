//! The invoke-model envelope, sans I/O: an Anthropic Messages exchange carried over Amazon Bedrock's
//! `InvokeModel` / `InvokeModelWithResponseStream`.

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

use std::borrow::Cow;

use crate::codec::protocol::HeadFields;
use serde::Serialize;

use crate::codec::ir::eventstream::{drain_frames_signaled, DrainStatus};
use busbar_plugin_sdk::spans::{self, Edit};

/// The protocol a model names to be served over the envelope.
pub const PROTOCOL: &str = "bedrock-invoke";

/// The API version the envelope's body states, as the JSON string it is stated in.
const VERSION_JSON: &[u8] = b"\"bedrock-2023-05-31\"";
/// The body member that states it.
const VERSION_KEY: &str = "anthropic_version";
/// The body member the caller's beta flags ride in.
const BETA_KEY: &str = "anthropic_beta";
/// The head field the caller's beta flags arrive in.
const BETA_FIELD: &str = "anthropic-beta";
/// The head field the Messages API version arrives in; the envelope states it in the body.
const VERSION_FIELD: &str = "anthropic-version";
/// The content type of a streamed answer on the wire.
pub const EVENTSTREAM: &str = "application/vnd.amazon.eventstream";
/// The frame that carries one stream event.
const CHUNK: &str = "chunk";
/// The head field a refusal names its exception in.
const ERROR_TYPE_FIELD: &str = "x-amzn-errortype";

/// The far end's target for `model`, as written before encoding, onto the end of `target`.
pub fn write_path(model: &str, stream: bool, target: &mut String) {
    let op = if stream {
        "invoke-with-response-stream"
    } else {
        "invoke"
    };
    target.reserve("/model//".len() + model.len() + op.len());
    target.push_str("/model/");
    target.push_str(model);
    target.push('/');
    target.push_str(op);
}

/// One head field: its name and its value bytes.
pub type HeadField = (String, Vec<u8>);

/// The far request's head fields over the envelope: the Messages API version is not sent (the body
/// states the envelope's), the caller's beta flags are taken out to ride in the body, and a streamed
/// answer is asked for in the event-stream framing.
#[must_use]
pub fn fields(mut fields: Vec<HeadField>, stream: bool) -> Vec<HeadField> {
    let mut kept = 0;
    for at in 0..fields.len() {
        let (name, value) = &mut fields[at];
        if name.eq_ignore_ascii_case(VERSION_FIELD) || name.eq_ignore_ascii_case(BETA_FIELD) {
            continue;
        }
        if stream && name.eq_ignore_ascii_case("accept") {
            value.clear();
            value.extend_from_slice(EVENTSTREAM.as_bytes());
        }
        fields.swap(kept, at);
        kept += 1;
    }
    fields.truncate(kept);
    fields
}

/// The far request's body over the envelope, a byte-level edit of the Messages body (never a
/// re-serialization): `model` and `stream` removed, `anthropic_version` stated, and the caller's beta
/// flags (each field's comma-separated list, in order) as `anthropic_beta`.
#[must_use]
pub fn body(messages: &[u8], beta: &[Vec<u8>]) -> Option<Vec<u8>> {
    body_with_beta(messages, beta.iter().map(Vec::as_slice))
}

/// Prepare the envelope body directly from the caller's beta fields, before they are removed
/// from the far head. The field values stay borrowed; no intermediate beta list is gathered.
#[must_use]
pub fn body_from_fields(messages: &[u8], fields: &[HeadField]) -> Option<Vec<u8>> {
    body_with_beta(
        messages,
        fields
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(BETA_FIELD))
            .map(|(_, value)| value.as_slice()),
    )
}

/// Each beta flag of the caller's fields (each field a comma-separated list), in order, trimmed and
/// never empty, handed to `each` straight from the borrowed field text.
fn each_flag<'a>(
    beta: impl Iterator<Item = &'a [u8]>,
    mut each: impl FnMut(&str) -> Option<()>,
) -> Option<()> {
    for field in beta {
        let text = String::from_utf8_lossy(field);
        for flag in text.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            each(flag)?;
        }
    }
    Some(())
}

fn body_with_beta<'a>(
    messages: &[u8],
    beta: impl Iterator<Item = &'a [u8]> + Clone,
) -> Option<Vec<u8>> {
    let mut flags = 0_usize;
    each_flag(beta.clone(), |_| {
        flags += 1;
        Some(())
    })?;
    // With flags the caller's own `anthropic_beta` member is replaced by the one written below.
    let edits = [
        Edit::Remove("model"),
        Edit::Remove("stream"),
        Edit::Set(VERSION_KEY, Cow::Borrowed(VERSION_JSON)),
        Edit::Remove(BETA_KEY),
    ];
    let stated = if flags == 0 { 3 } else { 4 };
    let mut out = spans::apply_top(messages, &edits[..stated])?;
    if flags == 0 {
        return Some(out);
    }
    // The flags as one JSON array member written straight into the body being returned: appended
    // past the end, then rotated in front of the object's closing brace (and any trailing space).
    let close = out.iter().rposition(|b| *b == b'}')?;
    let tail = out.len() - close;
    out.push(b',');
    serde_json::to_writer(&mut out, BETA_KEY).ok()?;
    out.extend_from_slice(b":[");
    let mut first = true;
    each_flag(beta, |flag| {
        if !first {
            out.push(b',');
        }
        first = false;
        serde_json::to_writer(&mut out, flag).ok()
    })?;
    out.push(b']');
    out[close..].rotate_left(tail);
    Some(out)
}

/// The Anthropic dialect's error kind for each Bedrock exception name, the name matched in any case.
const KINDS: [(&str, &str); 9] = [
    ("validationexception", "invalid_request_error"),
    ("accessdeniedexception", "permission_error"),
    ("unrecognizedclientexception", "permission_error"),
    ("resourcenotfoundexception", "not_found_error"),
    ("throttlingexception", "rate_limit_error"),
    ("servicequotaexceededexception", "rate_limit_error"),
    ("serviceunavailableexception", "overloaded_error"),
    ("modelnotreadyexception", "overloaded_error"),
    ("modeltimeoutexception", "timeout_error"),
];

/// The Anthropic dialect's error kind for a Bedrock exception name (`ValidationException`, or the
/// event-stream form `validationException`, with or without a `:…` suffix).
fn kind_of(exception: &str) -> &'static str {
    let name = exception.split(':').next().unwrap_or("").trim();
    for (exception, kind) in KINDS {
        if name.eq_ignore_ascii_case(exception) {
            return kind;
        }
    }
    "api_error"
}

/// The Anthropic dialect's error envelope, its members in the order the JSON tree it replaces
/// wrote them (sorted): `{"error": {"message", "type"}, "type": "error"}`.
#[derive(Serialize)]
struct Envelope<'a> {
    error: EnvelopeError<'a>,
    #[serde(rename = "type")]
    kind: &'static str,
}

/// The envelope's `error` member.
#[derive(Serialize)]
struct EnvelopeError<'a> {
    message: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
}

/// The Anthropic dialect's borrowed error envelope for a refusal's `kind` and `message`.
fn envelope<'a>(kind: &'a str, message: &'a str) -> Envelope<'a> {
    Envelope {
        error: EnvelopeError { message, kind },
        kind: "error",
    }
}

/// A refused answer's body, re-stated in the Anthropic dialect's error envelope from Bedrock's
/// `{"message": …}` and its `x-amzn-ErrorType` field.
#[cfg(test)]
#[must_use]
pub fn error_body(head: HeadFields<'_>, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if restate_error(head, body, &mut out) {
        out
    } else {
        body.to_vec()
    }
}

/// A refused answer's body re-stated in the Anthropic dialect's error envelope from Bedrock's
/// `{"message": …}` and its `x-amzn-ErrorType` field, written onto the end of `out`. `false`, with
/// `out` untouched, when the body is already in that envelope: it is read as it came, with no copy.
#[must_use]
pub fn restate_error(head: HeadFields<'_>, body: &[u8], out: &mut Vec<u8>) -> bool {
    if last_str(body, "type").as_deref() == Some("error") {
        return false;
    }
    let exception = head
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(ERROR_TYPE_FIELD.as_bytes()))
        .map(|(_, v)| String::from_utf8_lossy(v))
        .unwrap_or_default();
    let message = message_member(body).unwrap_or_else(|| String::from_utf8_lossy(body));
    crate::codec::json::legacy::write_into(out, &envelope(kind_of(&exception), &message));
    true
}

/// One streamed answer's re-framing: AWS event-stream frames in, the Anthropic dialect's own
/// server-sent events out. Each `chunk` frame's base64 `bytes` decode to one Anthropic stream event,
/// written as `event: <its type>` and `data: <its bytes>`; an exception frame becomes the dialect's
/// `error` event; a malformed frame ends the stream with one. Bytes of a frame not yet whole wait.
#[derive(Debug, Default)]
pub struct Transcoder {
    pending: Vec<u8>,
    /// The server-sent events of the piece being re-framed, cleared per piece.
    framed: Vec<u8>,
    /// A multi-line chunk event written on one line, cleared per event.
    compacted: Vec<u8>,
    ended: bool,
    truncated_at_eof: bool,
}

impl Transcoder {
    /// A fresh re-framing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The server-sent events from the frames completed by `bytes`. At explicit EOF, an
    /// incomplete frame ends the stream with an error. Give the output buffer back with
    /// [`Transcoder::reuse`] after reading it so the next piece can use the same storage.
    pub fn feed(&mut self, bytes: &[u8], last: bool) -> Vec<u8> {
        self.framed.clear();
        self.truncated_at_eof = false;
        self.reframe(bytes);
        if last {
            if !self.ended && !self.pending.is_empty() {
                self.truncated_at_eof = true;
                self.malformed_frame();
            }
            self.pending.clear();
            self.ended = true;
        }
        std::mem::take(&mut self.framed)
    }

    /// Whether the uncommitted wire prefix contains an incomplete frame.
    pub(crate) fn has_pending_frame(&self) -> bool {
        !self.ended && !self.pending.is_empty()
    }

    /// Whether explicit EOF interrupted a frame.
    pub(crate) fn truncated_at_eof(&self) -> bool {
        self.truncated_at_eof
    }

    /// Take back the storage `feed` handed over, to be written into by the next piece.
    pub fn reuse(&mut self, framed: Vec<u8>) {
        self.framed = framed;
    }

    /// Re-frame `bytes` into `self.framed`.
    fn reframe(&mut self, bytes: &[u8]) {
        if self.ended {
            return;
        }
        self.pending.extend_from_slice(bytes);
        let (frames, status, _) = drain_frames_signaled(&mut self.pending, None);
        for frame in frames {
            let crate::codec::ir::eventstream::DecodedFrame {
                event_type,
                payload,
                error,
            } = frame;
            if let Some(error) = error {
                let message: Cow<'_, str> = match error.message {
                    Some(message) => Cow::Owned(message),
                    None if payload.is_empty() => Cow::Borrowed("AWS event-stream error"),
                    None => String::from_utf8_lossy(&payload),
                };
                sse_error(
                    &mut self.framed,
                    kind_of(error.code.as_deref().unwrap_or("")),
                    &message,
                );
                self.ended = true;
                return;
            }
            if event_type == CHUNK {
                let Some(event) = chunk_event(&payload, &mut self.compacted) else {
                    sse_error(
                        &mut self.framed,
                        "api_error",
                        "malformed InvokeModel stream chunk",
                    );
                    self.ended = true;
                    return;
                };
                let kind = last_str(event.as_slice(), "type").unwrap_or_default();
                if kind.is_empty() || kind.contains(['\r', '\n']) {
                    sse_error(
                        &mut self.framed,
                        "api_error",
                        "malformed InvokeModel stream event type",
                    );
                    self.ended = true;
                    return;
                }
                sse(&mut self.framed, &kind, event.as_slice());
            } else if !event_type.is_empty() {
                let message =
                    message_member(&payload).unwrap_or_else(|| String::from_utf8_lossy(&payload));
                sse_error(&mut self.framed, kind_of(&event_type), &message);
                self.ended = true;
                return;
            }
        }
        if status == DrainStatus::MalformedPrelude {
            self.malformed_frame();
        }
    }

    fn malformed_frame(&mut self) {
        sse_error(
            &mut self.framed,
            "api_error",
            "malformed InvokeModel stream frame",
        );
        self.ended = true;
    }
}

/// The JSON object `json`'s string member `key` (its last occurrence, as a last-wins reader sees
/// it), borrowed when it carries no escape; `None` when `json` is not an object, or the member is
/// absent or not a string. Every other member is skipped unread (no JSON tree).
fn last_str<'a>(json: &'a [u8], key: &str) -> Option<Cow<'a, str>> {
    raw_str(last_raw(json, key)?)
}

/// A Bedrock error's `message` member, else its `Message` member, as a string: the first of the two
/// that is present decides, so a present non-string `message` reads as no message at all.
fn message_member(json: &[u8]) -> Option<Cow<'_, str>> {
    raw_str(last_raw(json, "message").or_else(|| last_raw(json, "Message"))?)
}

/// The JSON object `json`'s member `key` (its last occurrence), unparsed; `None` when `json` is not
/// one JSON object or the member is absent. Every other member is skipped unread (no JSON tree).
fn last_raw<'a>(json: &'a [u8], key: &str) -> Option<&'a serde_json::value::RawValue> {
    use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};
    use serde_json::value::RawValue;

    /// A key, read as whether it is the one sought.
    struct KeyIs<'k>(&'k str);
    impl<'de> DeserializeSeed<'de> for KeyIs<'_> {
        type Value = bool;
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
            d.deserialize_str(self)
        }
    }
    impl Visitor<'_> for KeyIs<'_> {
        type Value = bool;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a member name")
        }
        fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<bool, E> {
            Ok(name == self.0)
        }
    }

    /// The object's members, the sought one kept unparsed.
    struct Last<'k>(&'k str);
    impl<'de> Visitor<'de> for Last<'_> {
        type Value = Option<&'de RawValue>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut found = None;
            while let Some(hit) = map.next_key_seed(KeyIs(self.0))? {
                if hit {
                    found = Some(map.next_value::<&'de RawValue>()?);
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(json);
    let raw = de.deserialize_map(Last(key)).ok()?;
    de.end().ok()?;
    raw
}

/// One unparsed JSON value as a string, borrowed when it carries no escape; `None` when it is not a
/// string.
fn raw_str(raw: &serde_json::value::RawValue) -> Option<Cow<'_, str>> {
    /// One JSON string, borrowed when it carries no escape.
    #[derive(serde::Deserialize)]
    struct Text<'a>(#[serde(borrow)] Cow<'a, str>);

    if !raw.get().starts_with('"') {
        return None;
    }
    let Text(text) = serde_json::from_str(raw.get()).ok()?;
    Some(text)
}

/// One `chunk` frame's event: its `bytes` member, base64-decoded. An event that spans lines is
/// written on one (staged in `compacted`, the re-framing's reused buffer), since a server-sent
/// event's data is one line here.
fn chunk_event(
    payload: &[u8],
    compacted: &mut Vec<u8>,
) -> Option<busbar_plugin_sdk::bounded::SlabBytes> {
    let encoded = last_str(payload, "bytes")?;
    let event = busbar_plugin_sdk::media::base64_decode(&encoded)?;
    let bytes = event.as_slice();
    busbar_plugin_sdk::json::parse_foreign::<serde::de::IgnoredAny>(bytes).ok()?;
    if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        compact(bytes, compacted);
        return Some(busbar_plugin_sdk::bounded::SlabBytes::from(
            compacted.as_slice(),
        ));
    }
    Some(event)
}

/// A multi-line event written on one line into `flat` (cleared first): the event's own bytes without
/// its line breaks. The event is valid JSON already, where a raw line break can only be space
/// between tokens (inside a string it is escaped), so dropping them leaves the same value and every
/// other byte as it came.
fn compact(event: &[u8], flat: &mut Vec<u8>) {
    flat.clear();
    for run in event.split(|b| matches!(b, b'\n' | b'\r')) {
        flat.extend_from_slice(run);
    }
}

/// One server-sent event, the data written as it came.
fn sse(out: &mut Vec<u8>, event: &str, data: &[u8]) {
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(event.as_bytes());
    out.extend_from_slice(b"\ndata: ");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\n\n");
}

/// Write a refusal directly into the event output, without an intermediate JSON body.
fn sse_error(out: &mut Vec<u8>, kind: &str, message: &str) {
    out.extend_from_slice(b"event: error\ndata: ");
    crate::codec::json::legacy::write_into(out, &envelope(kind, message));
    out.extend_from_slice(b"\n\n");
}

#[cfg(test)]
#[path = "../../exchange/tests/audit_malformed_invoke_tests.rs"]
mod audit_malformed_invoke_tests;

#[cfg(test)]
mod utf8_validity_tests {
    use super::chunk_event;

    #[test]
    fn a_chunk_event_with_invalid_utf8_inside_a_string_is_refused() {
        // `{"a":"\xff"}`, base64: DEP-3, the validity check reads every byte, skipped strings included.
        assert!(chunk_event(br#"{"bytes":"eyJhIjoi/yJ9"}"#, &mut Vec::new()).is_none());
        // The same event with a valid string is accepted.
        assert!(chunk_event(br#"{"bytes":"eyJhIjoieCJ9"}"#, &mut Vec::new()).is_some());
    }
}

/// DEPTH GOLDENS (REVIEW-A B1, DES-PLANE-JSON r3 §4.1), asserted against the reader in use today.
#[cfg(test)]
mod depth_golden_tests {
    use super::{chunk_event, last_raw};

    fn nested(depth: usize) -> String {
        format!("{}{}", "[".repeat(depth), "]".repeat(depth))
    }

    /// `last_raw` reads its member at a total nesting of 127 and of 128 (the top-level object
    /// counts as one), kept or skipped alike.
    #[test]
    fn last_raw_reads_a_member_at_depth_127_and_128() {
        for inner in [126, 127] {
            let kept = format!(r#"{{"a":{}}}"#, nested(inner));
            assert_eq!(
                last_raw(kept.as_bytes(), "a").map(|raw| raw.get().to_owned()),
                Some(nested(inner)),
                "kept at {}",
                inner + 1
            );
            let skipped = format!(r#"{{"x":{},"a":"m"}}"#, nested(inner));
            assert_eq!(
                last_raw(skipped.as_bytes(), "a").map(|raw| raw.get().to_owned()),
                Some(r#""m""#.to_owned()),
                "skipped at {}",
                inner + 1
            );
        }
    }

    /// A chunk's event passes its validity check up to depth 128 and is refused at 129 (the
    /// facade's bound, which `parse_foreign` has applied since a60a9ff).
    #[test]
    fn a_chunk_event_is_valid_to_depth_128_and_refused_at_129() {
        let chunk = |event: &str| {
            format!(
                r#"{{"bytes":"{}"}}"#,
                busbar_plugin_sdk::media::base64_encode(event.as_bytes())
            )
        };
        for depth in [127, 128] {
            let event = chunk_event(chunk(&nested(depth)).as_bytes(), &mut Vec::new())
                .expect("valid event");
            assert_eq!(event.as_slice(), nested(depth).as_bytes(), "{depth}");
        }
        assert!(chunk_event(chunk(&nested(129)).as_bytes(), &mut Vec::new()).is_none());
    }
}
