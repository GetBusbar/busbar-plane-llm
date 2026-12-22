// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The LLM plane's own AWS event-stream (`application/vnd.amazon.eventstream`) frame codec (#83a
//! SD-3): only the Bedrock dialect and its stream translator speak it. CRC32 is `crc32fast`
//! (CRC-32/ISO-HDLC); the drift test beside this module holds every encoded frame byte-identical to
//! the frames the host's (now deleted) copy wrote.
//!
//! [`FrameReader`] decodes ordinary events and header-only AWS errors for both production stream
//! consumers, each frame borrowed from the buffer it lies in; `drain_frames_signaled` collects them
//! owned. A trailing partial frame stays buffered. Both CRCs are checked: the prelude's before its
//! lengths are used, the message's before the frame is handed out.
//! Tests also use event/payload projections of the same decoder.
//!
//! The `event_type` is normally the `:event-type` header. A mid-stream modeled exception instead
//! carries `:message-type: exception` and `:exception-type: <Name>` with no `:event-type`; for those
//! the exception name is normalized to the Smithy union-member form (first letter lowercased, e.g.
//! `internalServerException`) so it matches the reader's exception arms and surfaces as an error
//! rather than a dropped typeless frame.
//!
//! [`encode_frame`](crate::codec::eventstream::encode_frame) is the production encoder (exact
//! inverse of the decoder) for Bedrock ingress streaming: a native AWS SDK client needs byte-exact
//! frames with valid CRC32.
//! Frame layout:
//! ```text
//!   [total_len: u32 BE][headers_len: u32 BE][prelude_crc: u32 BE]
//!   [headers: headers_len bytes]
//!   [payload: total_len - headers_len - 16 bytes]
//!   [message_crc: u32 BE]
//! ```
//! Header: `[name_len: u8][name][value_type: u8][value]`. Bedrock uses string headers (type 7):
//! `[value_len: u16 BE][value]`.

/// Upper bound on one event-stream frame. ConverseStream frames are small JSON deltas, so a larger
/// declared `total_len` is a malformed or hostile prelude; the cap stops it driving unbounded
/// buffering.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

use crate::codec::diagnostics::diag_debug;
use crate::codec::diagnostics::{
    EVENTSTREAM_EVENTTYPE_HEADER_OVERSIZE, EVENTSTREAM_EXCEPTIONTYPE_HEADER_OVERSIZE,
    EVENTSTREAM_FRAME_OVERSIZE,
};
use std::borrow::Cow;

/// Why a [`FrameReader`] pass stopped. The egress reassembler (`StreamTranslate::feed`)
/// keys off this explicit abandonment signal; inferring an abort from an emptied buffer is fragile,
/// since a clean full drain also leaves it empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainStatus {
    /// Every complete frame was consumed and the decoder stopped cleanly (buffer empty or holding a
    /// trailing partial frame). The stream is healthy; feed more bytes and call again.
    Ok,
    /// A malformed prelude (out-of-range `total_len`, or `headers_len` too large for the frame), or a
    /// prelude or message whose CRC32 does not match. The stream is unrecoverable: the buffer is
    /// cleared and the caller must abandon it.
    MalformedPrelude,
}

/// Drain every complete frame from `buf`, returning `(event_type, payload_bytes)` pairs and a
/// [`DrainStatus`]. [`DrainStatus::MalformedPrelude`] is the explicit abort signal: the buffer is
/// cleared (unrecoverable).
#[cfg(test)]
pub fn drain_frames_checked(
    buf: &mut Vec<u8>,
    consumed_sink: Option<&mut Vec<u8>>,
) -> (Vec<(String, Vec<u8>)>, DrainStatus, usize) {
    drain_frames_counted(buf, consumed_sink, &mut DrainWork::default())
}

/// A decoded frame retaining an explicit AWS error independently of its optional JSON payload.
pub(crate) struct DecodedFrame {
    pub event_type: String,
    pub payload: Vec<u8>,
    pub error: Option<FrameError>,
}

/// `:message-type: error` is a failure even when its code is unknown or absent.
pub(crate) struct FrameError {
    pub code: Option<String>,
    pub message: Option<String>,
}

/// Every whole frame of `buf`, owned, for a consumer that keeps them past the buffer: read by
/// [`FrameReader`], then taken off the front of `buf` in one edit.
pub(crate) fn drain_frames_signaled(
    buf: &mut Vec<u8>,
    consumed_sink: Option<&mut Vec<u8>>,
) -> (Vec<DecodedFrame>, DrainStatus, usize) {
    drain_frames_signaled_counted(buf, consumed_sink, &mut DrainWork::default())
}

/// The work one drain pass did on its buffer, counted where done: the measure the complexity test
/// holds the drain to, instead of wall-clock time (Law 8: count work units, not time).
///
/// `scanned` is bytes walked as complete frames; `edits` buffer edits; `shifted` bytes those edits
/// moved (a front `drain` memmoves the tail). Every edit goes through [`consume_front`] /
/// [`clear_all`], so a per-frame editor shows `edits == frames` and `shifted` quadratic in frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DrainWork {
    pub frames: usize,
    pub scanned: usize,
    pub edits: usize,
    pub shifted: usize,
}

#[cfg(test)]
include!("../tests/eventstream_drainwork_helper.rs");

/// Remove the first `n` bytes of `buf`, counting the edit and the tail bytes it moves.
fn consume_front(buf: &mut Vec<u8>, n: usize, work: &mut DrainWork) {
    work.edits += 1;
    work.shifted += buf.len() - n;
    buf.drain(..n);
}

/// Empty `buf`, counting the edit (it moves nothing).
fn clear_all(buf: &mut Vec<u8>, work: &mut DrainWork) {
    work.edits += 1;
    buf.clear();
}

/// [`drain_frames_checked`], counting its buffer work into `work`.
#[cfg(test)]
pub(crate) fn drain_frames_counted(
    buf: &mut Vec<u8>,
    consumed_sink: Option<&mut Vec<u8>>,
    work: &mut DrainWork,
) -> (Vec<(String, Vec<u8>)>, DrainStatus, usize) {
    let (frames, status, consumed) = drain_frames_signaled_counted(buf, consumed_sink, work);
    (
        frames
            .into_iter()
            .map(|f| (f.event_type, f.payload))
            .collect(),
        status,
        consumed,
    )
}

fn drain_frames_signaled_counted(
    buf: &mut Vec<u8>,
    consumed_sink: Option<&mut Vec<u8>>,
    work: &mut DrainWork,
) -> (Vec<DecodedFrame>, DrainStatus, usize) {
    let mut reader = FrameReader::new(buf);
    let out: Vec<DecodedFrame> = reader
        .by_ref()
        .map(|frame| DecodedFrame {
            event_type: frame.event_type.into_owned(),
            payload: frame.payload.to_vec(),
            error: frame.error,
        })
        .collect();
    let (status, consumed) = (reader.status(), reader.consumed());
    if let Some(sink) = consumed_sink {
        sink.extend_from_slice(&buf[..consumed]);
    }
    work.frames += out.len();
    work.scanned += consumed;

    match status {
        DrainStatus::Ok => consume_front(buf, consumed, work),
        DrainStatus::MalformedPrelude => clear_all(buf, work),
    }
    (out, status, consumed)
}

/// One whole frame where it lies in the buffer it was read from. Only an exception's or an error's
/// name is copied (its first letter is lowered), and an error's code and message.
pub(crate) struct FrameView<'a> {
    pub event_type: Cow<'a, str>,
    pub payload: &'a [u8],
    pub error: Option<FrameError>,
}

/// The whole frames of a buffer, in order, up to a trailing partial frame or the first malformed
/// one. The buffer is not edited: once the walk ends, [`Self::consumed`] says how much of its front
/// the frames took and [`Self::status`] whether the rest can still be read.
pub(crate) struct FrameReader<'a> {
    buf: &'a [u8],
    pos: usize,
    status: DrainStatus,
}

impl<'a> FrameReader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            status: DrainStatus::Ok,
        }
    }

    /// Why the walk stopped (or that it has not).
    pub(crate) fn status(&self) -> DrainStatus {
        self.status
    }

    /// How many leading bytes of the buffer the frames read so far take.
    pub(crate) fn consumed(&self) -> usize {
        self.pos
    }
}

impl<'a> Iterator for FrameReader<'a> {
    type Item = FrameView<'a>;

    fn next(&mut self) -> Option<FrameView<'a>> {
        if self.status != DrainStatus::Ok {
            return None;
        }
        let buf = self.buf;
        let (frame, headers_len) = match first_frame(buf.get(self.pos..)?) {
            Ok(found) => found?,
            Err(status) => {
                self.status = status;
                return None;
            }
        };
        self.pos += frame.len();
        let (headers, payload) = frame[PRELUDE_LEN..frame.len() - CRC_BYTES].split_at(headers_len);
        let parsed = parse_frame_headers(headers);
        Some(FrameView {
            event_type: event_type_of(&parsed),
            payload,
            error: (parsed.message_type == Some(MSG_TYPE_ERROR)).then(|| frame_error(&parsed)),
        })
    }
}

/// The frame `rem` opens with, whole, and the length of its headers; `None` while it is partial.
///
/// # Errors
/// [`DrainStatus::MalformedPrelude`]: a length out of range, or a CRC32 that does not match. The
/// prelude's is checked before its lengths are used, so a corrupt length is never waited on.
fn first_frame(rem: &[u8]) -> Result<Option<(&[u8], usize)>, DrainStatus> {
    let Some(prelude) = rem.first_chunk::<PRELUDE_LEN>() else {
        return Ok(None);
    };
    let word = |at: usize| {
        u32::from_be_bytes([
            prelude[at],
            prelude[at + 1],
            prelude[at + 2],
            prelude[at + 3],
        ])
    };
    let (total_len, headers_len) = (word(0) as usize, word(4) as usize);
    if crc32fast::hash(&prelude[..8]) != word(8)
        || !(MIN_FRAME_BYTES..=MAX_FRAME_BYTES).contains(&total_len)
        || headers_len > total_len - MIN_FRAME_BYTES
    {
        return Err(DrainStatus::MalformedPrelude);
    }
    let Some(frame) = rem.get(..total_len) else {
        return Ok(None);
    };
    let (message, crc) = frame.split_at(total_len - CRC_BYTES);
    if crc != crc32fast::hash(message).to_be_bytes() {
        return Err(DrainStatus::MalformedPrelude);
    }
    Ok(Some((frame, headers_len)))
}

#[cfg(test)]
include!("../tests/eventstream_drain_frames_helper.rs");

/// The framing headers the production decoder reads: `:event-type`, plus `:message-type` and
/// `:exception-type` that a modeled-exception frame carries instead. All optional strings, borrowed
/// from the frame's header block.
#[derive(Default)]
struct FrameHeaders<'a> {
    event_type: Option<&'a str>,
    message_type: Option<&'a str>,
    exception_type: Option<&'a str>,
    error_code: Option<&'a str>,
    error_message: Option<&'a str>,
}

/// The explicit AWS error a `:message-type: error` frame carries, owned past its frame.
fn frame_error(parsed: &FrameHeaders<'_>) -> FrameError {
    // TODO(cold): an error frame's code and message outlive the drained buffer.
    FrameError {
        code: parsed.error_code.map(str::to_string),
        message: parsed.error_message.map(str::to_string),
    }
}

#[cfg(test)]
include!("../tests/eventstream_event_type_for_frame_helper.rs");

/// [`event_type_of`], owned.
#[cfg(test)]
fn event_type_from_headers(parsed: &FrameHeaders<'_>) -> String {
    event_type_of(parsed).into_owned()
}

/// The event name a frame is read by: its `:event-type`, or for an exception or an error frame the
/// failure's union-member token.
fn event_type_of<'a>(parsed: &FrameHeaders<'a>) -> Cow<'a, str> {
    let token = match parsed.message_type {
        Some(MSG_TYPE_ERROR) => parsed.error_code.map(bare_error_token),
        Some(MSG_TYPE_EXCEPTION) => parsed.exception_type.map(bare_error_token),
        _ => None,
    };
    match token {
        Some(token) if token.starts_with(|first: char| first.is_ascii_uppercase()) => {
            // TODO(cold): a failure's name is lowered into the reader's token.
            let mut name = String::from(token);
            lowercase_first(&mut name);
            Cow::Owned(name)
        }
        Some(token) => Cow::Borrowed(token),
        None => Cow::Borrowed(parsed.event_type.unwrap_or_default()),
    }
}

/// An AWS failure-name header (`:exception-type` or `:error-code`) without its namespace /
/// shape-ARN qualification; [`lowercase_first`] then makes it the reader's union-member token.
fn bare_error_token(raw: &str) -> &str {
    raw.rsplit(['#', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(raw)
}

/// Lowercase only the first character in place (`InternalServerException` to
/// `internalServerException`), mapping the PascalCase `:exception-type` to the Smithy union-member
/// token the reader keys on. Only an ASCII first byte changes, as `char::to_ascii_lowercase` does.
fn lowercase_first(s: &mut str) {
    if let Some(first) = s.get_mut(..1) {
        first.make_ascii_lowercase();
    }
}

/// Scan the header block for the `:event-type`, `:message-type` and `:exception-type` string
/// headers.
fn parse_frame_headers(mut h: &[u8]) -> FrameHeaders<'_> {
    let mut found = FrameHeaders::default();
    while !h.is_empty() {
        let Some(&name_len_byte) = h.first() else {
            break;
        };
        let name_len = name_len_byte as usize;
        if h.len() < 1 + name_len + 1 {
            break;
        }
        let name = &h[1..1 + name_len];
        let value_type = h[1 + name_len];
        let mut p = 1 + name_len + 1;

        let fixed_width: Option<usize> = match value_type {
            0 | 1 => Some(0),
            2 => Some(1),
            3 => Some(2),
            4 => Some(4),
            5 => Some(8),
            8 => Some(8),
            9 => Some(16),
            _ => None,
        };
        let value: Option<&[u8]> = match value_type {
            6 | HDR_TYPE_STRING => {
                if h.len() < p + 2 {
                    break;
                }
                let vlen = u16::from_be_bytes([h[p], h[p + 1]]) as usize;
                p += 2;
                if h.len() < p + vlen {
                    break;
                }
                let v = &h[p..p + vlen];
                p += vlen;
                Some(v)
            }
            _ => match fixed_width {
                Some(w) => {
                    if h.len() < p + w {
                        break;
                    }
                    p += w;
                    None
                }

                None => break,
            },
        };

        if let Some(v) = value.and_then(|v| std::str::from_utf8(v).ok()) {
            match name {
                n if n == HDR_EVENT_TYPE.as_bytes() => found.event_type = Some(v),
                n if n == HDR_MESSAGE_TYPE.as_bytes() => found.message_type = Some(v),
                n if n == HDR_EXCEPTION_TYPE.as_bytes() => found.exception_type = Some(v),
                n if n == HDR_ERROR_CODE.as_bytes() => found.error_code = Some(v),
                n if n == HDR_ERROR_MESSAGE.as_bytes() => found.error_message = Some(v),
                _ => {}
            }
        }
        h = &h[p..];
    }
    found
}

/// Append one `[name_len:u8][name][value_type:u8 = 7][value_len:u16 BE][value]` string header. The
/// spec caps a name at 255 bytes and a string value at 65535; current callers pass short ASCII, so
/// the limits never fire in practice.
#[must_use]
fn push_string_header(headers: &mut Vec<u8>, name: &str, value: &str) -> bool {
    if name.len() > u8::MAX as usize || value.len() > u16::MAX as usize {
        return false;
    }
    headers.push(name.len() as u8);
    headers.extend_from_slice(name.as_bytes());
    headers.push(HDR_TYPE_STRING);
    headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
    headers.extend_from_slice(value.as_bytes());
    true
}

/// Encode one AWS event-stream message with both CRC32 values required by SDK clients.
///
/// Wire layout:
/// ```text
///   [total_len:u32 BE][headers_len:u32 BE][prelude_crc:u32 BE = CRC32(first 8 bytes)]
///   [headers][payload]
///   [message_crc:u32 BE = CRC32(byte 0 .. end of payload)]
/// ```
/// A ConverseStream frame carries three string headers: `:event-type`, `:content-type`
/// (`application/json`) and `:message-type` (`event`). On the streaming hot path: arithmetic is
/// `u64`-widened and bounded by `MAX_FRAME_BYTES`, so no cast wraps and it never panics.
pub fn encode_frame(event_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    write_frame(event_type, &mut frame, |out| {
        let total_len = out.len() as u64 + payload.len() as u64 + CRC_BYTES as u64;
        if !frame_size_ok(total_len) {
            return false;
        }
        out.extend_from_slice(payload);
        true
    });
    frame
}

/// Append a normal frame directly to the operation's output. `write_payload` serializes into
/// that output after the headers; a failed payload or an oversized frame rolls back only this
/// frame, leaving earlier frames intact.
pub fn write_frame(
    event_type: &str,
    out: &mut Vec<u8>,
    write_payload: impl FnOnce(&mut Vec<u8>) -> bool,
) {
    let start = out.len();
    out.resize(start + PRELUDE_LEN, 0);

    if !push_string_header(out, HDR_EVENT_TYPE, event_type)
        || !push_string_header(
            out,
            HDR_CONTENT_TYPE,
            crate::codec::protocol::APPLICATION_JSON,
        )
        || !push_string_header(out, HDR_MESSAGE_TYPE, MSG_TYPE_EVENT)
    {
        diag_debug!(
            EVENTSTREAM_EVENTTYPE_HEADER_OVERSIZE,
            event_type_len = event_type.len(),
            "event-stream :event-type header exceeds the type-7 string cap; dropping frame"
        );
        out.truncate(start);
        return;
    }
    let headers_len = (out.len() - start - PRELUDE_LEN) as u64;
    if !write_payload(out) {
        out.truncate(start);
        return;
    }
    close_written_frame(out, start, headers_len);
}

/// Backfill a frame already written at `start`, then checksum only that frame's bytes.
fn close_written_frame(out: &mut Vec<u8>, start: usize, headers_len: u64) {
    let total_len = (out.len() - start) as u64 + CRC_BYTES as u64;
    if !frame_size_ok(total_len) {
        out.truncate(start);
        return;
    }

    out[start..start + 4].copy_from_slice(&(total_len as u32).to_be_bytes());
    out[start + 4..start + 8].copy_from_slice(&(headers_len as u32).to_be_bytes());
    let prelude_crc = crc32fast::hash(&out[start..start + 8]);
    out[start + 8..start + PRELUDE_LEN].copy_from_slice(&prelude_crc.to_be_bytes());
    let message_crc = crc32fast::hash(&out[start..]);
    out.extend_from_slice(&message_crc.to_be_bytes());
}

/// Encode a modeled-exception event-stream message for a native Bedrock SDK client: AWS signals a
/// mid-stream error with `:message-type: exception` and an `:exception-type` naming the Converse
/// exception (e.g. `InternalServerException`, `ModelStreamErrorException`); the payload is the JSON
/// `{"message": ...}` body. A Bedrock-ingress stream must emit this on a mid-stream upstream failure,
/// not SSE `event: error` text, which makes an undecodable prelude/CRC for the SDK.
pub fn encode_exception_frame(exception_type: &str, message: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(message.len().saturating_add(16));
    let mut obj = crate::codec::wire::Obj::open(&mut payload);
    obj.str(crate::codec::keys::MESSAGE, message);
    obj.close();
    let payload = payload.as_slice();

    let mut frame = frame_open();
    let exception_pushed = push_string_header(&mut frame, HDR_EXCEPTION_TYPE, exception_type);
    if exception_pushed && !exception_type.is_empty() {
        // The `:exception-type` value is the union-member token: its first ASCII letter lowered in
        // place, as `lowercase_first` does.
        let first = frame.len() - exception_type.len();
        frame[first].make_ascii_lowercase();
    }
    if !exception_pushed
        || !push_string_header(
            &mut frame,
            HDR_CONTENT_TYPE,
            crate::codec::protocol::APPLICATION_JSON,
        )
        || !push_string_header(&mut frame, HDR_MESSAGE_TYPE, MSG_TYPE_EXCEPTION)
    {
        diag_debug!(
            EVENTSTREAM_EXCEPTIONTYPE_HEADER_OVERSIZE,
            exception_type_len = exception_type.len(),
            "event-stream :exception-type header exceeds the type-7 string cap; dropping frame"
        );
        return Vec::new();
    }
    frame_close(frame, payload)
}

/// Length of the fixed event-stream prelude: `total_len:u32 + headers_len:u32 + prelude_crc:u32`.
const PRELUDE_LEN: usize = 12;

/// Length of the trailing CRC32 message checksum appended to every frame.
const CRC_BYTES: usize = 4;

/// Minimum valid frame size: prelude + message CRC, with zero-length headers and payload.
const MIN_FRAME_BYTES: usize = PRELUDE_LEN + CRC_BYTES;

/// AWS event-stream header name for the event type (normal frames).
const HDR_EVENT_TYPE: &str = ":event-type";

/// AWS event-stream header name for the content MIME type.
const HDR_CONTENT_TYPE: &str = ":content-type";

/// AWS event-stream header name for the message type discriminator (`event` or `exception`).
const HDR_MESSAGE_TYPE: &str = ":message-type";

/// AWS event-stream header name for the modeled-exception type (exception frames only).
const HDR_EXCEPTION_TYPE: &str = ":exception-type";

/// `:message-type` value for a normal Bedrock event frame.
const MSG_TYPE_EVENT: &str = "event";

/// `:message-type` value for an AWS mid-stream modeled-exception frame.
const MSG_TYPE_EXCEPTION: &str = "exception";

/// `:message-type` value for an AWS mid-stream ERROR frame — the UNMODELED sibling of an exception
/// frame.
const MSG_TYPE_ERROR: &str = "error";

/// AWS event-stream header name for the error code (error frames only).
const HDR_ERROR_CODE: &str = ":error-code";

/// The message on a header-only unmodeled failure.
const HDR_ERROR_MESSAGE: &str = ":error-message";

/// AWS event-stream value-type byte for a UTF-8 string header (type 7 per the spec).
const HDR_TYPE_STRING: u8 = 7;

/// Open a frame buffer with the 12-byte prelude (`total_len`, `headers_len`, `prelude_crc`) reserved
/// as a zeroed placeholder.
fn frame_open() -> Vec<u8> {
    vec![0u8; PRELUDE_LEN]
}

/// Close a frame from [`frame_open`] after its headers are appended: backfill the prelude
/// (`total_len`, `headers_len`, real `prelude_crc`), append `payload`, then the real `message_crc`.
fn frame_close(mut frame: Vec<u8>, payload: &[u8]) -> Vec<u8> {
    let headers_len = (frame.len() - PRELUDE_LEN) as u64;

    let total_len = PRELUDE_LEN as u64 + headers_len + payload.len() as u64 + CRC_BYTES as u64;
    if !frame_size_ok(total_len) {
        return Vec::new();
    }

    frame.reserve(payload.len() + CRC_BYTES);
    frame.extend_from_slice(payload);
    close_written_frame(&mut frame, 0, headers_len);
    frame
}

fn frame_size_ok(total_len: u64) -> bool {
    if total_len <= MAX_FRAME_BYTES as u64 {
        return true;
    }
    diag_debug!(
        EVENTSTREAM_FRAME_OVERSIZE,
        total_len,
        cap = MAX_FRAME_BYTES,
        "event-stream frame exceeds MAX_FRAME_BYTES; dropping"
    );
    false
}

#[cfg(test)]
#[path = "../tests/eventstream_drift_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/eventstream_tests.rs"]
mod unit_tests;

#[cfg(test)]
#[path = "../tests/eventstream_member_tests.rs"]
mod member_tests;
