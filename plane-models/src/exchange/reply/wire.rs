//! The reply's byte helpers: pure functions the answer path calls between its reads and writes, one
//! copy shared by the served path and the plane.

use std::collections::BTreeMap;

use crate::codec::framework::KIND_TIMEOUT;
use crate::codec::framework::PROVIDER_CODE_CONTEXT_LENGTH;
use crate::codec::protocol::{
    HeadFields, ProtocolDecl, KIND_API_ERROR, KIND_AUTHENTICATION, KIND_INVALID_REQUEST,
    KIND_OVERLOADED, KIND_PERMISSION, KIND_RATE_LIMIT,
};
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::billing::{Billing, TokenUsage};
use busbar_plugin_sdk::upstream::StatusClass;

use crate::codec::DECLS;
use crate::exchange::decl;

/// The message a far-end error with no readable message of its own is answered with.
pub const GENERIC_REJECTED_DETAIL: &str = "The request could not be processed.";

/// The message an answer that could not be relayed is answered with: a transfer that failed, a
/// body over the translation cap, or a shape the caller's dialect cannot be written from.
pub const GENERIC_RESPONSE_ERROR_DETAIL: &str =
    "An internal error occurred while processing the response.";

/// The message a stream cut after its first byte ends on.
pub const MID_STREAM_GENERIC_DETAIL: &str = crate::codec::framework::STREAM_ABORT_DETAIL;

/// The content type `d` declares for a streamed answer.
fn stream_ct(d: &ProtocolDecl) -> Option<&'static str> {
    d.streaming_content_type
}

/// True for a content type that carries an incremental answer: a content type some dialect
/// declares for a streamed answer.
#[must_use]
pub fn is_stream_content_type(ct: &str) -> bool {
    let media_type = ct
        .as_bytes()
        .iter()
        .position(|&b| b == b';')
        .map_or(ct, |i| &ct[..i])
        .trim();
    if media_type.eq_ignore_ascii_case(crate::codec::protocol::APPLICATION_JSON) {
        return false;
    }
    DECLS
        .iter()
        .filter_map(|d| stream_ct(d))
        .any(|p| media_type.eq_ignore_ascii_case(p))
}

/// The content type the caller's dialect expects on a streamed answer, or `None` for a dialect the
/// plane does not hold (the far end's content type is then kept).
#[must_use]
pub fn ingress_stream_content_type(ingress: &str) -> Option<&'static str> {
    decl(ingress).and_then(stream_ct)
}

/// Whether busbar governs the answer head field `name` (compared without case) for a caller of
/// `dialect`: the far end's echo of busbar's own credential or tenant, or the operator's own
/// account state (its cookies, its rate-limit headers), never relayed.
#[must_use]
pub fn governed_response(dialect: &str, name: &str) -> bool {
    if crate::dialect::account_scoped_response(name) {
        return true;
    }
    if dialect == crate::codec::registry::PROTO_OPENAI {
        return name.eq_ignore_ascii_case("openai-organization")
            || name.eq_ignore_ascii_case("openai-project");
    }
    crate::dialect::dialect(dialect).is_some_and(|d| {
        d.governed_response_headers
            .iter()
            .any(|g| name.eq_ignore_ascii_case(g))
    })
}

/// Visit every far-end head field that relays onto a same-dialect answer (valid header token name,
/// not governed for `dialect`, and not already present in `own_names`).
pub(crate) fn for_each_relayed_far_head<'a>(
    dialect: &str,
    own_names: &[&str],
    far_head: HeadFields<'a>,
    mut f: impl FnMut(&'a str, &'a [u8]),
) {
    for (name, value) in far_head {
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        if !is_valid_head_name(name)
            || governed_response(dialect, name)
            || own_names
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            continue;
        }
        f(name, value);
    }
}

/// Relay the far end's head onto a same-dialect answer (busbar is invisible to the caller too): each
/// far field in order, under a name the answer's own `fields` do not already carry, except those the
/// dialect governs ([`governed_response`]).
pub fn relay_far_head(
    dialect: &str,
    fields: &mut Vec<(String, Vec<u8>)>,
    far_head: HeadFields<'_>,
) {
    let own = fields.len();
    for (name, value) in far_head {
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        if !is_valid_head_name(name)
            || governed_response(dialect, name)
            || fields[..own]
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
        {
            continue;
        }
        fields.push((name.to_ascii_lowercase(), value.to_vec()));
    }
}

/// The far-end head field names a caller of `ingress` has relayed verbatim on a same-dialect
/// answer; the first is the primary request id.
#[must_use]
pub fn ingress_relayed_response_header_names(ingress: &str) -> &'static [&'static str] {
    decl(ingress).map_or(&[], |d| d.ingress_relayed_response_header_names)
}

/// The request-id head field a caller of `ingress` reads on its answer: the far end's own id when
/// one was captured, else a minted one; `None` for a dialect that carries none.
#[must_use]
pub fn response_request_id(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    upstream_request_id: Option<&str>,
) -> Option<(&'static str, String)> {
    decl(ingress)
        .and_then(|d| d.dialect())
        .and_then(|di| di.ingress_response_request_id(host, upstream_request_id))
}

/// The first value of the head field `name` in `head`, the name matched in any case.
#[must_use]
pub fn head_value<'a>(head: HeadFields<'a>, name: &str) -> Option<&'a [u8]> {
    head.iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name.as_bytes()))
        .map(|(_, v)| *v)
}

/// A head field's value as text: visible ASCII and the tab, else `None`.
#[must_use]
pub fn head_text(value: &[u8]) -> Option<&str> {
    value
        .iter()
        .all(|b| *b == b'\t' || (0x20..0x7f).contains(b))
        .then(|| std::str::from_utf8(value).ok())
        .flatten()
}

const NAME_BYTE_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut b = 0usize;
    while b < 256 {
        let c = b as u8;
        lut[b] = c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            );
        b += 1;
    }
    lut
};

/// Whether `b` may appear in a head field name (a token character).
#[inline]
fn name_byte(b: u8) -> bool {
    NAME_BYTE_LUT[usize::from(b)]
}

/// Whether `name` is a valid non-empty HTTP header token name.
#[must_use]
pub(crate) fn is_valid_head_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(name_byte)
}

/// A head field as a caller reads it: the name in its wire (lower-case) form, so a dialect may
/// declare a relayed field the way its vendor spells it.
#[must_use]
pub fn head_field(name: &str, value: &[u8]) -> Option<(String, Vec<u8>)> {
    is_valid_head_name(name).then(|| (name.to_ascii_lowercase(), value.to_vec()))
}

/// The error kind a far-end status is reshaped into for a caller of another dialect: the native
/// discriminant a single-vendor API uses for that status.
#[must_use]
pub fn cross_protocol_error_kind(status: u16) -> &'static str {
    match status {
        401 => KIND_AUTHENTICATION,
        403 => KIND_PERMISSION,
        429 => KIND_RATE_LIMIT,
        503 => KIND_OVERLOADED,
        408 | 504 => KIND_TIMEOUT,
        500..=599 => KIND_API_ERROR,
        _ => KIND_INVALID_REQUEST,
    }
}

/// The error kind a client-fault far-end error is reshaped with, by its class.
#[must_use]
pub fn client_fault_kind(class: StatusClass) -> &'static str {
    match class {
        StatusClass::ContextLength => PROVIDER_CODE_CONTEXT_LENGTH,
        StatusClass::ClientError => KIND_INVALID_REQUEST,
        StatusClass::RateLimit
        | StatusClass::Overloaded
        | StatusClass::ServerError
        | StatusClass::Timeout
        | StatusClass::Network
        | StatusClass::Auth
        | StatusClass::Billing => KIND_INVALID_REQUEST,
    }
}

/// The human message of a far-end error body (`error.message`, else a top-level `message`), or
/// `None` when the body is not JSON or names none.
#[must_use]
pub fn extract_error_message(bytes: &[u8]) -> Option<String> {
    use crate::codec::wire::{Raw, Str};
    let body = crate::codec::wire::document(bytes).ok()?;
    body.at(&["error", "message"])
        .and_then(Raw::str)
        .or_else(|| body.member("message").and_then(Raw::str))
        .map(Str::decode)
}

/// The kind and message a far-end error of `status` is reshaped with for a caller of another
/// dialect: its own message when it has one, else the generic one.
#[must_use]
pub fn cross_protocol_error(status: u16, bytes: &[u8]) -> (&'static str, String) {
    let kind = cross_protocol_error_kind(status);
    let msg = extract_error_message(bytes).unwrap_or_else(|| GENERIC_REJECTED_DETAIL.to_string());
    (kind, msg)
}

/// The bytes a stream cut after its first byte ends on, in the caller's own framing: a modeled
/// exception frame for a binary event-stream caller, else the caller's in-band error event, asked of
/// the live translator first (so the frame continues the stream's identity) and the dialect second; a
/// dialect the plane does not hold, or one framing no in-band error, gets a bare `data:` frame.
#[must_use]
pub fn mid_stream_error_bytes(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &str,
    ingress_eventstream: bool,
    message: &str,
    translate: Option<&mut crate::codec::proto_stream::StreamTranslate>,
) -> Vec<u8> {
    let err = CanonicalSignal {
        class: StatusClass::ServerError,
        provider_signal: Some(message.to_string()),
        retry_after: None,
    };
    let Some(dialect) = decl(ingress).and_then(|d| d.dialect()) else {
        return agnostic_stream_error_frame(message);
    };
    if ingress_eventstream {
        if let Some((exc_name, msg)) = dialect.write_response_exception(host, &err) {
            return crate::codec::eventstream::encode_exception_frame(&exc_name, &msg);
        }
    }
    let mut frames = crate::codec::proto_codec::Frames::default();
    let framed = translate.is_some_and(|t| t.terminal_error_frame_into(host, &err, &mut frames))
        || dialect.write_error_frame_into(host, &err, &mut frames);
    let frame = frames.iter().next().filter(|_| framed);
    match frame {
        Some((event_type, data)) => {
            let mut out = Vec::new();
            // A frame whose data did not serialize carries the agnostic envelope instead.
            if data.is_empty() {
                super::super::refuse::write_agnostic_envelope_into(
                    &mut out,
                    KIND_API_ERROR,
                    message,
                );
                let envelope = core::mem::take(&mut out);
                crate::codec::dialect::write_sse_frame_bytes(&mut out, event_type, &envelope);
            } else {
                crate::codec::dialect::write_sse_frame_bytes(&mut out, event_type, data);
            }
            out
        }
        None => agnostic_stream_error_frame(message),
    }
}

/// The dialect-free terminal stream error frame: a bare `data:` frame over the agnostic envelope.
#[must_use]
pub fn agnostic_stream_error_frame(message: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 56);
    out.extend_from_slice(b"data: ");
    super::super::refuse::write_agnostic_envelope_into(&mut out, KIND_API_ERROR, message);
    out.extend_from_slice(b"\n\n");
    out
}

/// The usage the far end reported in the bytes in hand (the dialect's own scan for its usage
/// object), and nothing else.
#[must_use]
pub fn reported_usage(protocol: &str, buf: &[u8]) -> Option<TokenUsage> {
    decl(protocol)
        .and_then(|d| d.dialect())
        .and_then(|di| di.recover_truncated_usage(buf))
}

/// The token figures of a delivery's billing, or `None` for a billing that counts no tokens.
#[must_use]
pub fn token_usage_of(usage: &Option<Billing>) -> Option<TokenUsage> {
    match usage {
        Some(Billing::Tokens(t)) => Some(t.clone()),
        Some(Billing::Duration { .. })
        | Some(Billing::Characters { .. })
        | Some(Billing::Images { .. })
        | Some(Billing::Counted { .. })
        | Some(Billing::Flat)
        | None => None,
    }
}

/// Return the non-token usage counts by open class. A `Billing::Tokens` holds no open class here: its
/// figures are the unit's usage through [`token_usage_of`] (or the relay's own `usage`), which every
/// answer-side caller states beside this (designer 1A, l9: an operation reader's Tokens billing is never
/// dropped silently). `Flat` and `None` count no unit.
#[must_use]
pub fn open_units_of(usage: &Option<Billing>) -> BTreeMap<String, u64> {
    use crate::codec::ir::open_class::{add, AUDIO_MS_CLASS, CHARACTERS_CLASS, IMAGES_CLASS};
    let mut open = BTreeMap::new();
    match usage {
        Some(Billing::Counted { class, count }) => {
            open.insert(class.clone(), *count);
        }
        Some(Billing::Images { count, .. }) => add(&mut open, IMAGES_CLASS, u64::from(*count)),
        Some(Billing::Characters { count }) => add(&mut open, CHARACTERS_CLASS, *count),
        Some(Billing::Duration { seconds }) => {
            let ms = seconds.micros().max(0) / 1_000;
            add(
                &mut open,
                AUDIO_MS_CLASS,
                u64::try_from(ms).unwrap_or(u64::MAX),
            );
        }
        Some(Billing::Tokens(_)) | Some(Billing::Flat) | None => {}
    }
    open
}

/// Whether the far end reported this whole answer's generation as failed: its dialect's reader
/// reads the stop reason as the error reason.
#[must_use]
#[cfg(test)]
pub fn generation_failed(
    host: &dyn crate::codec::cells::CodecHost,
    egress: &str,
    rv: &serde_json::Value,
) -> bool {
    crate::codec::proto_codec::with_reader(egress, |r| r.read_response(host, rv))
        .and_then(Result::ok)
        .is_some_and(|ir| ir.stop_reason == Some(crate::codec::ir::IrStopReason::Error))
}

pub(super) fn stream_headers(name: &str) -> impl Iterator<Item = (String, Vec<u8>)> {
    crate::codec::registry::stream_headers(name)
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.as_bytes().to_vec()))
}
