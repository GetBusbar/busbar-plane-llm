//! The Gemini JSON-array stream framer (`:streamGenerateContent` without `?alt=sse`).

use super::*;

/// Re-frame a Gemini SSE response stream as the JSON-array format a native `:streamGenerateContent`
pub struct GeminiJsonArrayFramer {
    /// The SSE frame reassembler the upstream bytes accumulate in.
    frames: SseFrames,
    /// Whether the opening `[` (and, for each later object, the separating `,`) has been emitted.
    started: bool,
    /// Set once `finish` has emitted the closing `]`, so a second `finish` is a no-op.
    finished: bool,
    /// Abandon the stream on a malformed data frame or when reassembly grows past the cap.
    aborted: bool,
    /// The re-spelling buffers the array members are written through, kept for the stream.
    scratch: crate::codec::wire::Scratch,
}

impl Default for GeminiJsonArrayFramer {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiJsonArrayFramer {
    pub const MAX_BUF: usize = crate::codec::eventstream::MAX_FRAME_BYTES;

    pub fn new() -> Self {
        Self {
            frames: SseFrames::new(),
            started: false,
            finished: false,
            aborted: false,
            scratch: crate::codec::wire::Scratch::default(),
        }
    }

    /// Feed a chunk of Gemini SSE bytes; append to `out` the JSON-array bytes for the complete frames
    /// now available (nothing for a partial frame, or frames with no data payload yet).
    fn feed_into(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if self.aborted || self.finished {
            return;
        }
        self.frames.push(chunk);
        while let Some(frame) = self.frames.next_frame() {
            if write_array_frame(frame, &mut self.started, out, &mut self.scratch).is_err() {
                self.aborted = true;
                break;
            }
        }

        if self.frames.pending() > Self::MAX_BUF {
            self.aborted = true;
            self.frames = SseFrames::new();
        }
    }

    /// Call once at end-of-stream. Appends the closing `]` (and the opening `[` too, as `[]`, if no
    /// chunk was seen) so the body is always a parseable array.
    fn finish_into(&mut self, out: &mut Vec<u8>) {
        if self.finished {
            return;
        }
        let buffer = self.frames.buffer();
        let pending = &buffer[buffer.len() - self.frames.pending()..];
        if !self.aborted && crate::codec::dialect::sse_ends_in_final_blank_cr(pending) {
            self.aborted =
                write_array_frame(pending, &mut self.started, out, &mut self.scratch).is_err();
        } else if pending.iter().any(|byte| !byte.is_ascii_whitespace()) {
            self.aborted = true;
        }
        if self.aborted {
            self.finish_with_error_into(500, GRPC_INTERNAL, "Internal error encountered.", out);
        } else {
            self.finished = true;
            if !self.started {
                out.push(b'[');
            }
            out.push(b']');
        }
    }

    /// Close the array when this framer sits downstream of a cross-protocol [`StreamTranslate`]
    /// (gemini ingress, non-gemini egress).
    fn finish_for_translate_into(&mut self, translate_aborted: bool, out: &mut Vec<u8>) {
        if self.finished {
            return;
        }
        if translate_aborted || self.aborted {
            self.finish_with_error_into(500, GRPC_INTERNAL, "Internal error encountered.", out);
            return;
        }
        self.finish_into(out);
    }

    /// Terminate the array with a trailing Gemini-shaped error element, then `]`. Used on a mid-stream
    /// transport failure (and internal abort): the in-band error must itself be a valid array element,
    /// a `{"error":{"code","message","status"}}` object matching `google.rpc.Status` (as
    /// `GeminiWriter::write_error` emits). Raw SSE `event:`/`data:` text here once spliced non-JSON
    /// into the array (an unparseable body and a protocol tell). Idempotent.
    fn finish_with_error_into(
        &mut self,
        code: u16,
        status: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.started {
            out.push(b',');
        } else {
            out.push(b'[');
            self.started = true;
        }
        let err = ErrorElement {
            error: ErrorStatus {
                code,
                message,
                status,
            },
        };
        // Serializing two borrowed structs of a u16 and two strs into a Vec cannot fail.
        let _ = serde_json::to_writer(&mut *out, &err);
        out.push(b']');
    }
}

/// The framer's answers as owned bytes, for the tests that read one call's output at a time.
#[cfg(test)]
impl GeminiJsonArrayFramer {
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        self.feed_into(chunk, &mut out);
        out
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.finish_into(&mut out);
        out
    }

    pub fn finish_for_translate(&mut self, translate_aborted: bool) -> Vec<u8> {
        let mut out = Vec::new();
        self.finish_for_translate_into(translate_aborted, &mut out);
        out
    }

    pub fn finish_with_error(&mut self, code: u16, status: &str, message: &str) -> Vec<u8> {
        let mut out = Vec::new();
        self.finish_with_error_into(code, status, message, &mut out);
        out
    }
}

/// Write one complete SSE event as an array member, ignoring keepalives and the done marker.
fn write_array_frame(
    frame: &[u8],
    started: &mut bool,
    out: &mut Vec<u8>,
    scratch: &mut crate::codec::wire::Scratch,
) -> Result<(), ()> {
    let Some((_event_type, data_str)) =
        crate::codec::dialect::parse_sse_frame_checked(frame).map_err(|_| ())?
    else {
        return Ok(());
    };
    if data_str.is_empty() || data_str == crate::codec::dialect::SSE_DONE_SENTINEL {
        return Ok(());
    }
    let data = crate::codec::wire::document(data_str.as_bytes()).map_err(|_| ())?;
    let mark = out.len();
    out.push(if *started { b',' } else { b'[' });
    if !crate::codec::wire::respell(data, out, scratch) {
        out.truncate(mark);
        return Err(());
    }
    *started = true;
    Ok(())
}

/// The in-band `{"error":{"code","message","status"}}` element (`google.rpc.Status`), written
/// straight into the framer's output in the key order the wire carries.
#[derive(serde::Serialize)]
struct ErrorElement<'a> {
    error: ErrorStatus<'a>,
}

#[derive(serde::Serialize)]
struct ErrorStatus<'a> {
    code: u16,
    message: &'a str,
    status: &'a str,
}

impl crate::codec::protocol::ArrayStreamFramer for GeminiJsonArrayFramer {
    fn feed(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        self.feed_into(chunk, out);
    }

    fn finish_for_translate(&mut self, translate_aborted: bool, out: &mut Vec<u8>) {
        self.finish_for_translate_into(translate_aborted, out);
    }

    fn finish_with_server_error(&mut self, message: &str, out: &mut Vec<u8>) {
        self.finish_with_error_into(500, GRPC_INTERNAL, message, out);
    }
}
