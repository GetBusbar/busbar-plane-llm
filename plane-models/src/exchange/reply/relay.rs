//! A far end's success answer relayed as it arrives: a stream (SSE or binary event stream), or a
//! same-dialect whole body relayed verbatim.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::codec::cells::{OperationHandler, UsageTapFault};
use crate::codec::protocol::ArrayStreamFramer;
use busbar_plugin_sdk::billing::{Billing, TokenUsage};

#[path = "gemini_array.rs"]
mod gemini_array;
use gemini_array::GeminiArray;

#[path = "root_usage.rs"]
mod root_usage;

use super::{extend_wiped, wire};
use crate::codec::ir::proto_stream::StreamTranslate;
use crate::codec::proto_codec::{PROTO_GEMINI, PROTO_OPENAI};
use crate::codec::usage_tail::StopKeyScanner;
use crate::codec::wire::stage::wipe_vec;
use crate::codec::DECLS;
use crate::exchange::decl;

/// Where a relayed answer's content type comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    /// `application/json`: a stream reframed into a JSON array.
    Json,
    /// The caller's own content type for a streamed answer: a stream reframed across dialects.
    Ingress(&'static str),
    /// The far end's content type, as it arrived (or none when it sent none).
    Far,
}

/// Whether the far end's success answer is taken whole rather than relayed: a non-stream answer
/// that crosses dialects, or one that answers a caller who asked for an event stream (OWNER
/// 2026-10-27: busbar answers in the caller's dialect AND mode, so that caller reads its stream
/// synthesised from the body, within one dialect too).
#[must_use]
pub fn takes_whole(ingress: &str, egress: &str, far_is_stream: bool, wants_stream: bool) -> bool {
    !far_is_stream && (ingress != egress || wants_stream)
}

/// The content type a relayed answer wears.
#[must_use]
pub fn content_type(
    ingress: &str,
    egress: &str,
    far_is_stream: bool,
    json_array: bool,
) -> ContentType {
    if json_array && far_is_stream {
        return ContentType::Json;
    }
    match (ingress != egress && far_is_stream)
        .then(|| wire::ingress_stream_content_type(ingress))
        .flatten()
    {
        Some(ct) => ContentType::Ingress(ct),
        None => ContentType::Far,
    }
}

/// What one far-end piece became.
#[derive(Debug, PartialEq, Eq)]
pub enum Fed<'a> {
    /// The caller reads these bytes (the far end's own, borrowed, when relayed untouched).
    Bytes(Cow<'a, [u8]>),
    /// No complete frame yet.
    Nothing,
}

/// How a relayed answer ended cleanly.
#[derive(Debug, PartialEq)]
pub struct End {
    /// Output facts from the complete response IR, only when an output gate requested them.
    pub output: Option<Vec<u8>>,
    /// The caller's terminator and any deferred frames.
    pub bytes: Vec<u8>,
    /// The far end's stream failed after the caller had bytes (its reader saw a terminal error, or
    /// the reframing gave up): the reason the far end's standing records, once.
    pub stream_fault: Option<&'static str>,
    /// A same-dialect whole body whose own stop reason says the generation failed.
    pub generation_failed: bool,
    /// The answer ended in an error rather than a completion.
    pub failed: bool,
    /// The token usage (only when metering).
    pub usage: Option<TokenUsage>,
    /// Inline plain whole-integer exact usage for the zero-alloc OpenAI fast path.
    pub(crate) fast_usage: Option<crate::codec::chat_handle::FastExactTokens>,
    /// Every open class the body counted beside its tokens (only when metering).
    pub open_units: BTreeMap<String, u64>,
    /// The far-end wire paths a translated stream dropped (design F3 "Drops"), each warned once:
    /// the host records one audit row per path.
    pub dropped: Vec<String>,
    /// Why the usage tap could not read a same-dialect whole body (only when metering): returned
    /// as data for the kernel to count, never reported from here.
    pub tap_fault: Option<UsageTapFault>,
    /// Why the answer's usage could not be read, when none of it could (only when metering). Owner
    /// rule UNREADABLE USAGE: such usage is never estimated; the plane states no usage class for it
    /// and marks the unit with this reason.
    pub unread: Option<super::Unread>,
}

/// How a relayed answer was cut: by the far end's transport, or by the stream's ceiling.
#[derive(Debug, PartialEq)]
pub struct Cut {
    /// The caller's in-band error, for a stream cut after its first byte; `None` ends the caller's
    /// body without one.
    pub bytes: Option<Vec<u8>>,
    /// The reason the far end's standing records.
    pub reason: &'static str,
    /// The usage the answer had incurred up to the cut.
    pub usage: Option<TokenUsage>,
    /// A terminal provider error had already made this usage nonpayable.
    pub refund_usage: bool,
    /// Independently measured leaf-operation classes on a complete native body.
    pub open_units: BTreeMap<String, u64>,
    /// `Truncated` when the cut came before any of the answer's usage was read (only when metering):
    /// the plane states LEDGER_UNREAD LU_TRUNCATED for it, never a guess over the bytes relayed.
    pub unread: Option<super::Unread>,
}

/// THE RELAY of one far-end success answer.
pub struct Relay {
    keeps_output: bool,
    ingress: &'static str,
    ingress_eventstream: bool,
    far_is_stream: bool,
    handler: &'static dyn OperationHandler,
    chat_usage: bool,
    image_usage: bool,
    openai_embeddings: bool,
    meter: bool,
    translate_cap: usize,
    translate: Option<Box<StreamTranslate>>,
    json_array: Option<Box<dyn ArrayStreamFramer>>,
    /// The bounded copy of a whole answer's body. Grown by [`extend_wiped`] and wiped with the relay; a
    /// release hands the allocation itself to the caller's piece, whose owner wipes it.
    nonstream_buf: Vec<u8>,
    nonstream_buf_truncated: bool,
    /// Cached `(buf_len, span_start, span_end)` from `scan::valid_span(&nonstream_buf)` when an
    /// intermediate `streamed_usage_update` already validated the buffered whole body.
    nonstream_valid: Option<(usize, usize, usize)>,
    /// The buffered whole body's root nesting, walked piece by piece, so it is validated once its root
    /// value closes rather than on every piece that happens to end at an inner `}`.
    root_depth: RootDepth,
    defer_nonstream: bool,
    root_usage_enabled: bool,
    root_usage: Option<Box<root_usage::RootUsage>>,
    probe_gemini_array: bool,
    native_array: Option<Box<GeminiArray>>,
    stop_scan_enabled: bool,
    stop_scan: Option<Box<StopKeyScanner>>,
    upstream_failed: bool,
    first_byte: bool,
    /// The translator's usage as [`Relay::streamed_usage_update`] last reported it, so a piece that
    /// moved no count re-derives nothing.
    reported_usage: Option<Box<crate::codec::ir::IrUsage>>,
}

/// The answer's body goes with the relay on every path that ends it; the translator wipes its own.
impl Drop for Relay {
    fn drop(&mut self) {
        wipe_vec(&mut self.nonstream_buf);
    }
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relay")
            .field("ingress", &self.ingress)
            .field("far_is_stream", &self.far_is_stream)
            .field("translates", &self.translate.is_some())
            .field("first_byte", &self.first_byte)
            .finish_non_exhaustive()
    }
}

/// What a relay is opened with.
#[derive(Clone, Copy)]
pub struct RelayCtx<'a> {
    /// The caller's dialect.
    pub ingress: &'a str,
    /// The far end's dialect.
    pub egress: &'a str,
    /// The far end answered a stream.
    pub far_is_stream: bool,
    /// The caller asked for its stream as a JSON array.
    pub json_array: bool,
    /// The caller asked for usage in the stream itself.
    pub client_include_usage: bool,
    /// The caller's request, when it was JSON (a dialect whose stream mirrors request members
    /// reads them).
    pub request: Option<crate::codec::proto_codec::Doc<'a>>,
    /// The caller's operation, as the caller's dialect serves it.
    pub handler: &'static dyn OperationHandler,
    /// Read usage from a bounded prefix and incremental root-member projection, including when
    /// a same-dialect body exceeds the prefix cap. Off, bytes relay without reading usage.
    pub meter: bool,
    /// The TRANSLATION CAP the plane enforces, the one its settings carry: the bound on the
    /// same-dialect prefix and each independently retained billing member, and on what the
    /// translator's writer accumulates. The root projection retains at most seven such members.
    pub translate_cap: usize,
    /// Fills the model only when a cross-protocol stream names none, using only the name the
    /// caller sent. A model the far end reports is passed through unchanged. Empty within one
    /// dialect, which reports only what the far end said.
    pub reported_model: &'a str,
}

/// A relay's translator and JSON-array framer, before the relay is opened over them.
pub type Parts = (Option<StreamTranslate>, Option<Box<dyn ArrayStreamFramer>>);

/// The translator for the dialect pair of a far end's answer (a stream reframed across dialects, or
/// re-emitted byte-exact within one), told the caller's usage opt-in and request; and the JSON-array
/// framer for a caller that asked for its stream as an array.
#[must_use]
pub fn parts(ctx: &RelayCtx<'_>) -> Parts {
    let translate = crate::codec::ir::proto_stream::new_stream_translator_on(
        ctx.ingress,
        ctx.egress,
        ctx.far_is_stream,
        ctx.translate_cap,
    )
    .map(|mut t| {
        t.set_client_include_usage(ctx.client_include_usage);
        if let Some(body) = ctx.request {
            t.set_request_echo_doc(body);
        }
        if ctx.ingress != ctx.egress && !ctx.reported_model.is_empty() {
            t.set_reported_model(ctx.reported_model);
        }
        t
    });
    let json_array = (ctx.json_array && ctx.far_is_stream)
        .then(|| {
            decl(ctx.ingress)
                .and_then(|d| d.dialect())
                .and_then(|dc| dc.make_array_stream_framer())
        })
        .flatten();
    (translate, json_array)
}

impl Relay {
    /// OPEN the relay.
    #[must_use]
    pub fn new(ctx: RelayCtx<'_>) -> Self {
        let (translate, json_array) = parts(&ctx);
        Self::from_parts(
            ctx.ingress,
            ctx.far_is_stream,
            ctx.handler,
            ctx.meter,
            ctx.translate_cap,
            translate,
            json_array,
        )
    }

    /// Open with the known operation so chat classification and billing share one decode.
    #[must_use]
    pub fn new_for_operation(ctx: RelayCtx<'_>, operation: crate::sdk::operation::OpVerb) -> Self {
        let mut relay = Self::new(ctx);
        relay.chat_usage = operation == crate::sdk::operation::OpVerb::CHAT;
        relay.image_usage = operation == crate::sdk::operation::OpVerb::IMAGE;
        relay.openai_embeddings =
            relay.ingress == PROTO_OPENAI && operation == crate::sdk::operation::OpVerb::EMBEDDINGS;
        relay
    }

    /// OPEN the relay over a translator and a framer already made (see [`parts`]), its same-dialect
    /// usage copy bounded at the plane's `translate_cap`.
    #[must_use]
    fn from_parts(
        ingress: &str,
        far_is_stream: bool,
        handler: &'static dyn OperationHandler,
        meter: bool,
        translate_cap: usize,
        translate: Option<StreamTranslate>,
        json_array: Option<Box<dyn ArrayStreamFramer>>,
    ) -> Self {
        let ingress_decl = decl(ingress);
        let root_usage_enabled = !far_is_stream && handler.taps_usage() && meter;
        let stop_key = (!far_is_stream && translate.is_none())
            .then(|| {
                crate::codec::proto_codec::with_reader(ingress, |r| r.stop_reason_key()).flatten()
            })
            .flatten();
        let stop_scan_enabled = stop_key.is_some();
        // When `nonstream_buf` retains the prefix (metered whole answers), both `RootUsage` and
        // `StopKeyScanner` are built lazily only if the buffer overflows its cap or `end`/`cut`
        // needs them. Unmetered whole answers do not buffer `nonstream_buf`, so `stop_scan` runs
        // eagerly there.
        let stop_scan = if !root_usage_enabled {
            stop_key.and_then(StopKeyScanner::new).map(Box::new)
        } else {
            None
        };
        Relay {
            keeps_output: false,
            ingress: ingress_decl
                .map(|d| d.name)
                .or_else(|| DECLS.iter().find(|d| d.residual_default).map(|d| d.name))
                .unwrap_or_default(),
            ingress_eventstream: ingress_decl.is_some_and(|d| d.ingress_is_eventstream),
            far_is_stream,
            handler,
            chat_usage: false,
            image_usage: false,
            openai_embeddings: false,
            meter,
            translate_cap,
            translate: translate.map(Box::new),
            json_array,
            nonstream_buf: Vec::new(),
            nonstream_buf_truncated: false,
            nonstream_valid: None,
            root_depth: RootDepth::default(),
            defer_nonstream: false,
            root_usage_enabled,
            root_usage: None,
            probe_gemini_array: false,
            native_array: None,
            stop_scan_enabled,
            stop_scan,
            upstream_failed: false,
            first_byte: false,
            reported_usage: None,
        }
    }

    fn new_root_usage(&self) -> root_usage::RootUsage {
        if self.ingress == PROTO_OPENAI {
            root_usage::RootUsage::openai(self.translate_cap)
        } else {
            root_usage::RootUsage::new(self.translate_cap)
        }
    }

    fn ensure_root_usage(&mut self) -> Option<&mut root_usage::RootUsage> {
        if !self.root_usage_enabled {
            return None;
        }
        if self.root_usage.is_none() {
            let mut scan = self.new_root_usage();
            scan.feed(&self.nonstream_buf);
            self.root_usage = Some(Box::new(scan));
        }
        self.root_usage.as_deref_mut()
    }

    fn ensure_stop_scan(&mut self) -> Option<&mut StopKeyScanner> {
        if !self.stop_scan_enabled {
            return None;
        }
        if self.stop_scan.is_none() {
            let mut scan =
                crate::codec::proto_codec::with_reader(self.ingress, |r| r.stop_reason_key())
                    .flatten()
                    .and_then(StopKeyScanner::new)?;
            scan.feed(&self.nonstream_buf);
            self.stop_scan = Some(Box::new(scan));
        }
        self.stop_scan.as_deref_mut()
    }

    /// Hand the stream's translator the request id the caller's head states, so a terminal error
    /// frame names it rather than minting its own. A no-op on a relay with no translator.
    pub fn set_stream_request_id(&mut self, id: &str) {
        if let Some(t) = self.translate.as_deref_mut() {
            t.set_stream_request_id(id);
        }
    }

    /// Hold a metered whole answer in its existing bounded usage copy until its
    /// report is checked. Larger answers retain the ordinary lossless relay.
    pub(super) fn defer_nonstream(&mut self) {
        self.defer_nonstream = !self.far_is_stream && self.handler.taps_usage() && self.meter;
    }

    /// The route requested native Gemini JSON-array framing. An over-budget whitespace
    /// prefix can already have been forwarded before the first non-whitespace byte arrives.
    pub(super) fn probe_native_gemini_array(&mut self) {
        self.probe_gemini_array = true;
    }

    pub(super) fn native_gemini_array(&self) -> bool {
        self.native_array.is_some()
    }

    pub(super) fn append_array_refusals(&mut self, refused: &mut Vec<String>) {
        if let Some(array) = &mut self.native_array {
            for cause in array.take_observed_refusals() {
                if !refused.contains(&cause) {
                    refused.push(cause);
                }
            }
        }
    }

    pub(super) fn defers_head(&self) -> bool {
        self.defer_nonstream
    }

    /// Retain output facts from the same IR decode used to inspect whole-response usage.
    pub(super) fn keep_output(&mut self) {
        self.keeps_output = true;
    }

    /// FEED one far-end piece. The second value is `true` on the one piece that first pushed the
    /// retained prefix of a same-dialect whole body over the cap. Billing members continue to be
    /// captured independently with bounded memory and original-root custody.
    pub fn feed<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        chunk: &'a [u8],
    ) -> (Fed<'a>, bool) {
        self.first_byte = true;
        if self.probe_gemini_array {
            if let Some(first) = chunk
                .iter()
                .find(|b| !matches!(**b, b' ' | b'\t' | b'\r' | b'\n'))
            {
                self.probe_gemini_array = false;
                if *first == b'[' {
                    self.native_array = Some(Box::new(GeminiArray::new(self.translate_cap)));
                    self.root_usage_enabled = false;
                    self.root_usage = None;
                    self.stop_scan_enabled = false;
                    self.stop_scan = None;
                    self.nonstream_valid = None;
                }
            }
        }
        if let Some(array) = &mut self.native_array {
            array.feed(chunk);
            // The whole-body tap can have deferred exactly the whitespace before '['.
            // Release it once, alongside the first native array bytes.
            if std::mem::take(&mut self.defer_nonstream) && !self.nonstream_buf.is_empty() {
                let mut prefix = std::mem::take(&mut self.nonstream_buf);
                extend_wiped(&mut prefix, chunk);
                return (Fed::Bytes(Cow::Owned(prefix)), false);
            }
            return (Fed::Bytes(Cow::Borrowed(chunk)), false);
        }
        if let Some(t) = self.translate.as_deref_mut() {
            let out = t.feed_borrowed(host, chunk);
            if let Some(framer) = self.json_array.as_mut() {
                let mut framed = Vec::new();
                framer.feed(&out, &mut framed);
                return (bytes_or_nothing(framed), false);
            }
            return (cow_or_nothing(out), false);
        }
        let mut truncated_now = false;
        if self.root_usage_enabled {
            let cap = self.translate_cap;
            // A held buffer released at its cap is moved out, so a truncated tap holds no more.
            let available = if self.nonstream_buf_truncated {
                0
            } else {
                cap.saturating_sub(self.nonstream_buf.len())
            };
            if chunk.len() > available && !self.nonstream_buf_truncated {
                if let Some(scan) = self.ensure_root_usage() {
                    scan.feed(chunk);
                }
                if let Some(scan) = self.ensure_stop_scan() {
                    scan.feed(chunk);
                }
                extend_wiped(&mut self.nonstream_buf, &chunk[..available]);
                self.nonstream_buf_truncated = true;
                self.nonstream_valid = None;
                truncated_now = true;
            } else if self.nonstream_buf_truncated {
                if let Some(scan) = &mut self.root_usage {
                    scan.feed(chunk);
                }
                if let Some(scan) = self.stop_scan.as_deref_mut() {
                    scan.feed(chunk);
                }
            } else {
                if let Some(scan) = &mut self.root_usage {
                    scan.feed(chunk);
                }
                if let Some(scan) = self.stop_scan.as_deref_mut() {
                    scan.feed(chunk);
                }
                extend_wiped(&mut self.nonstream_buf, chunk);
                self.root_depth.feed(chunk);
                if !chunk.is_empty() {
                    self.nonstream_valid = None;
                }
            }
            if self.defer_nonstream {
                if !self.nonstream_buf_truncated {
                    return (Fed::Nothing, false);
                }
                self.defer_nonstream = false;
                // What the tap held up to its cap goes out as it is: the buffer is moved, not copied.
                let mut released = std::mem::take(&mut self.nonstream_buf);
                extend_wiped(&mut released, &chunk[available..]);
                return (Fed::Bytes(Cow::Owned(released)), truncated_now);
            }
        } else if let Some(scan) = self.stop_scan.as_deref_mut() {
            scan.feed(chunk);
        }
        if let Some(framer) = self.json_array.as_mut() {
            let mut framed = Vec::new();
            framer.feed(chunk, &mut framed);
            return (bytes_or_nothing(framed), truncated_now);
        }
        (Fed::Bytes(Cow::Borrowed(chunk)), truncated_now)
    }

    /// FEED the final far-end piece and END the relay cleanly in one step.
    ///
    /// When a same-dialect whole answer arrives in one piece within `translate_cap`, inspects the
    /// borrowed slice in place with zero body copies and returns it borrowed. Preserves the exact
    /// same-dialect verbatim relay contract of [`Self::feed`] + [`Self::end`]: malformed JSON is
    /// surfaced via `tap_fault`/`unread` (`BadJson`) while the far end's bytes still relay with
    /// `stream_fault: None` (502 rejection applies only to cross-dialect/streaming whole-body
    /// synthesis or pre-commit transport cuts).
    pub(super) fn feed_end<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        chunk: &'a [u8],
    ) -> (Fed<'a>, End) {
        let single_whole = !self.probe_gemini_array
            && self.native_array.is_none()
            && self.translate.is_none()
            && self.json_array.is_none()
            && !self.far_is_stream
            && self.root_usage_enabled
            && self.root_usage.is_none()
            && self.stop_scan.is_none()
            && !self.nonstream_buf_truncated
            && self.nonstream_buf.is_empty()
            && chunk.len() <= self.translate_cap;
        if !single_whole {
            let (fed, _) = self.feed(host, chunk);
            let end = self.end(host);
            return (fed, end);
        }
        self.first_byte = true;
        self.defer_nonstream = false;
        let operation = if self.chat_usage {
            crate::sdk::operation::OpVerb::CHAT
        } else if self.image_usage {
            crate::sdk::operation::OpVerb::IMAGE
        } else if self.openai_embeddings {
            crate::sdk::operation::OpVerb::EMBEDDINGS
        } else {
            crate::sdk::operation::OpVerb::RERANK
        };
        inspect_single_whole(
            host,
            self.ingress,
            self.handler,
            operation,
            self.translate_cap,
            self.keeps_output,
            chunk,
        )
    }

    /// Inspect a complete, untruncated same-dialect non-stream response body for usage, output
    /// screening, and unread/fault status.
    fn inspect_whole_buf(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        buf: &[u8],
        validated_span: Option<(usize, usize)>,
    ) -> WholeInspection {
        inspect_whole_buf_with(
            host,
            self.ingress,
            self.handler,
            self.chat_usage,
            self.image_usage,
            self.openai_embeddings,
            self.keeps_output,
            buf,
            validated_span,
            false,
        )
    }

    /// END the relay cleanly: the far end's body is complete.
    pub fn end(&mut self, host: &dyn crate::codec::cells::CodecHost) -> End {
        if let Some(array) = &self.native_array {
            let stream_fault = array.fault(false);
            return End {
                output: None,
                bytes: Vec::new(),
                stream_fault,
                generation_failed: array.failed_generation(),
                failed: stream_fault.is_some(),
                usage: array.usage().map(crate::codec::ir::IrUsage::to_token_usage),
                fast_usage: None,
                open_units: BTreeMap::new(),
                dropped: Vec::new(),
                tap_fault: None,
                // Designer 1A, l6 + (b): an array whose far end never reached its own terminal was interrupted:
                // TRUNCATED, also beside the rows it read (they stand). One that ended and carried no
                // usageMetadata at all: stated UNREADABLE, never estimated. No mark after its terminal.
                unread: if !self.meter {
                    None
                } else if !array.ended() {
                    Some(super::Unread::Truncated)
                } else if array.usage().is_none() {
                    Some(super::Unread::Absent)
                } else {
                    None
                },
            };
        }
        let mut tail = self
            .translate
            .as_mut()
            .map(|t| t.finish(host))
            .unwrap_or_default();
        let defer = std::mem::take(&mut self.defer_nonstream);
        let move_deferred_buf = defer && tail.is_empty() && self.json_array.is_none();
        if defer && !move_deferred_buf {
            extend_wiped(&mut tail, &self.nonstream_buf);
        }
        let translate_aborted = self.translate.as_deref().is_some_and(|t| t.aborted());
        let encoding_failed = self
            .translate
            .as_ref()
            .is_some_and(|t| t.local_encoding_failure());
        let stream_terminal_error = self
            .translate
            .as_ref()
            .and_then(|t| t.terminal_error())
            .is_some();
        let stream_fault =
            (self.far_is_stream && self.first_byte)
                .then_some(())
                .and(if encoding_failed {
                    Some("stream-translate-abort")
                } else if stream_terminal_error {
                    Some("stream-terminal-error")
                } else if translate_aborted {
                    Some("stream-translate-abort")
                } else {
                    None
                });
        let mut bytes = if let Some(framer) = self.json_array.as_mut() {
            let mut wrapped = Vec::new();
            if !translate_aborted {
                framer.feed(&tail, &mut wrapped);
            }
            framer.finish_for_translate(translate_aborted, &mut wrapped);
            wipe_vec(&mut tail);
            wrapped
        } else {
            tail
        };
        if self.stop_scan.is_none() && self.stop_scan_enabled && !self.nonstream_buf.is_empty() {
            let _ = self.ensure_stop_scan();
        }
        let generation_failed = self
            .stop_scan
            .as_ref()
            .and_then(|scan| scan.token())
            .and_then(|token| {
                crate::codec::proto_codec::with_reader(self.ingress, |r| {
                    r.stop_reason_of_token(token)
                })
                .flatten()
            })
            == Some(crate::codec::ir::IrStopReason::Error);
        if self.chat_usage
            && self.ingress == PROTO_GEMINI
            && self.root_usage_enabled
            && self.root_usage.is_none()
            && !self.nonstream_buf.is_empty()
        {
            let _ = self.ensure_root_usage();
        }
        let mut open_billing: Option<Billing> = None;
        let mut tap_fault = None;
        let mut output = None;
        // Why none of the answer's usage could be read, when none could. Owner rule UNREADABLE
        // USAGE: such usage is never estimated (no floor over the bytes in hand, at any size); the
        // plane states no usage class for it and marks the unit with this reason.
        let mut unread = None;
        let usage = if !self.meter {
            None
        } else if let Some(t) = self.translate.as_deref() {
            // What the far end's readers read before any fault, and nothing else.
            let usage = t.usage().map(|u| u.to_token_usage());
            let refused = t.terminal_error() == Some(crate::codec::framework::SIGNAL_IR_PARSE);
            if usage.is_none() && refused {
                // No usage event arrived: the readers refused the stream.
                unread = Some(super::Unread::Decode);
            } else if !t.source_ended() {
                // Designer 1A, l6 + (b): the far end never reached its own terminal (one fact for every
                // dialect): the answer was interrupted and its final report never came. TRUNCATED, also
                // beside the rows it read (they stand as stated), never UNREADABLE.
                unread = Some(super::Unread::Truncated);
            } else if usage.as_ref().is_none_or(reads_nothing) {
                // It ended and carried no usage: stated, never estimated. No mark after its terminal else.
                // A Chat finish frame naming no usage is read as an empty report (the far end stated
                // nothing): it reads nothing, so it is the same unread answer, never a silent zero. A
                // usage block the far end did send reads its zero counts and is not marked (l3).
                unread = Some(super::Unread::Absent);
            }
            usage
        } else if self.ambiguous_gemini_chat_usage() || self.ambiguous_retained_gemini_usage() {
            tap_fault = Some(UsageTapFault::BadJson);
            unread = Some(super::Unread::BadJson);
            None
        } else if !self.far_is_stream && self.nonstream_buf_truncated {
            wipe_vec(&mut self.nonstream_buf);
            // The tap kept only what fit under its cap: what the complete root it projected reports,
            // and nothing else. No usage readable in it is the `truncated` mark, never a floor.
            match self.projected_billing(host) {
                (Some(Billing::Tokens(tokens)), recovered) => {
                    let projected = || {
                        self.root_usage
                            .as_deref()
                            .and_then(root_usage::RootUsage::finish)
                            .is_some_and(|root| self.reports_usage(&root))
                    };
                    // Usage the tap did not read from the projected root (its reader refused it, or its
                    // tap faulted) takes no block-present excuse (designer 1A, l8); a chat usage member
                    // read whole is read, its reported zero stands (c1).
                    if usage_unread(Some(&tokens), recovered, projected) {
                        unread = Some(super::Unread::Truncated);
                    }
                    Some(tokens)
                }
                (None, _) => {
                    unread = Some(super::Unread::Truncated);
                    None
                }
                (other, _) => {
                    open_billing = other;
                    None
                }
            }
        } else if !self.far_is_stream && !self.nonstream_buf.is_empty() {
            let validated_span = self
                .nonstream_valid
                .take()
                .and_then(|(len, s, e)| (len == self.nonstream_buf.len()).then_some((s, e)));
            let mut buf = std::mem::take(&mut self.nonstream_buf);
            let inspected = self.inspect_whole_buf(host, &buf, validated_span);
            open_billing = inspected.open_billing;
            tap_fault = inspected.tap_fault;
            output = inspected.output;
            unread = inspected.unread;
            if move_deferred_buf {
                bytes = buf;
            } else {
                wipe_vec(&mut buf);
            }
            inspected.usage
        } else if !self.far_is_stream && self.handler.taps_usage() {
            // An empty 2xx body of an operation whose answer carries its usage: no usage arrived (designer
            // 1A, l4). Never a silent zero.
            unread = Some(super::Unread::Absent);
            None
        } else {
            None
        };
        if move_deferred_buf && bytes.is_empty() && !self.nonstream_buf.is_empty() {
            bytes = std::mem::take(&mut self.nonstream_buf);
        }
        let failed = self
            .translate
            .as_ref()
            .and_then(|t| t.terminal_error())
            .is_some()
            || translate_aborted
            || generation_failed;
        // A stream that ended interrupted (its translation stopped at a frame it could not carry) before its
        // far end's terminal is TRUNCATED, not UNREADABLE (designer 1A, l2): the source_ended rule above (l6),
        // the one mark of the answer, never a second.
        End {
            output,
            bytes,
            stream_fault,
            generation_failed,
            failed,
            usage,
            fast_usage: None,
            open_units: wire::open_units_of(&open_billing),
            dropped: self
                .translate
                .as_ref()
                .map(|t| t.dropped().to_vec())
                .unwrap_or_default(),
            tap_fault,
            unread,
        }
    }

    /// An accepted Responses terminal supplies the stream outcome even if the transport cuts.
    pub(super) fn responses_source_ended(&self) -> bool {
        self.translate
            .as_deref()
            .is_some_and(StreamTranslate::responses_source_ended)
    }

    /// CUT the relay: the far end's transport failed (`transport`), or the stream's ceiling
    /// expired.
    pub fn cut(&mut self, host: &dyn crate::codec::cells::CodecHost, transport: bool) -> Cut {
        if let Some(array) = &self.native_array {
            // Already-forwarded bytes can end inside an arbitrary JSON string; appending
            // an SSE error or an array element there would corrupt the caller's wire bytes.
            return Cut {
                bytes: None,
                reason: array.fault(true).unwrap_or("mid-stream"),
                usage: array.usage().map(crate::codec::ir::IrUsage::to_token_usage),
                refund_usage: array.refunds(),
                open_units: BTreeMap::new(),
                // The usage read so far stands; the cut array's final report never came.
                unread: if array.refunds() {
                    None
                } else {
                    self.cut_unread()
                },
            };
        }
        let had_first = self.first_byte;
        if had_first && self.far_is_stream {
            let usage = self.streamed_usage(host);
            if let Some((reason, keep_usage)) = self
                .translate
                .as_deref_mut()
                .and_then(StreamTranslate::terminal_fault_for_cut)
            {
                return Cut {
                    bytes: self.json_array.as_mut().map(|framer| {
                        let mut closing = Vec::new();
                        framer.finish_for_translate(false, &mut closing);
                        closing
                    }),
                    reason,
                    unread: if keep_usage { self.cut_unread() } else { None },
                    usage: if keep_usage { usage } else { None },
                    refund_usage: !keep_usage,
                    open_units: BTreeMap::new(),
                };
            }
            let mid_frame = self
                .translate
                .as_deref()
                .is_some_and(StreamTranslate::caller_mid_frame);
            let bytes = match self.json_array.as_mut() {
                Some(framer) => {
                    let mut closing = Vec::new();
                    framer.finish_with_server_error(wire::MID_STREAM_GENERIC_DETAIL, &mut closing);
                    Some(closing)
                }
                // Nothing written inside a binary frame can be read as a frame.
                None if mid_frame && self.ingress_eventstream => None,
                None => {
                    let error = wire::mid_stream_error_bytes(
                        host,
                        self.ingress,
                        self.ingress_eventstream,
                        wire::MID_STREAM_GENERIC_DETAIL,
                        self.translate.as_deref_mut(),
                    );
                    if mid_frame {
                        // End the caller's partial frame, so the error opens a fresh one.
                        let mut fresh = Vec::with_capacity(error.len() + 2);
                        fresh.extend_from_slice(b"\n\n");
                        fresh.extend_from_slice(&error);
                        Some(fresh)
                    } else {
                        Some(error)
                    }
                }
            };
            return Cut {
                bytes,
                reason: super::MID_STREAM,
                unread: self.cut_unread(),
                usage,
                refund_usage: false,
                open_units: BTreeMap::new(),
            };
        }
        self.upstream_failed = had_first && transport;
        if self.upstream_failed
            && !self.far_is_stream
            && self.root_usage_enabled
            && self.root_usage.is_none()
            && !self.nonstream_buf.is_empty()
        {
            let _ = self.ensure_root_usage();
        }
        let billing = self.incurred_billing(host);
        let open_units = wire::open_units_of(&billing);
        let usage = match billing {
            Some(Billing::Tokens(tokens)) => Some(tokens),
            _ => None,
        };
        Cut {
            bytes: self.defer_nonstream.then(|| self.nonstream_buf.clone()),
            reason: if had_first {
                "mid-body-transport"
            } else {
                "pre-first-byte-transport"
            },
            refund_usage: false,
            unread: self.cut_unread(),
            usage,
            open_units,
        }
    }

    /// The LEDGER_UNREAD reason of a cut answer (designer 1A, l2): `Truncated` whenever the relay meters, also
    /// when part of the usage was read: the rows read stand as stated and the mark says the final report never
    /// came (partial and unmarked would be a silent undercharge). `None` only when the far end's stream had
    /// already reached its own terminal ([`StreamTranslate::source_ended`]): its final report is behind it.
    /// Owner rule UNREADABLE USAGE: the bytes relayed before the cut are never turned into a token guess.
    fn cut_unread(&self) -> Option<super::Unread> {
        (self.meter && !self.source_ended()).then_some(super::Unread::Truncated)
    }

    /// The far end's answer reached its own terminal (designer 1A, l6): one fact for every dialect the plane
    /// serves, read one way. A stream's is its translator's ([`StreamTranslate::source_ended`]: an OpenAI
    /// Chat `[DONE]`, a Responses terminal, Anthropic `message_stop`, a Gemini `finishReason`, Cohere
    /// `message-end`, Bedrock `metadata`), same dialect or translated; a native Gemini array's is Gemini's
    /// own or its closing `]`. A whole body has none to read: never ended before its relay ends.
    fn source_ended(&self) -> bool {
        self.translate
            .as_deref()
            .is_some_and(StreamTranslate::source_ended)
            || self
                .native_array
                .as_ref()
                .is_some_and(|array| array.ended())
    }

    /// The far end answered a stream, which reports its usage in the stream itself.
    pub(super) fn is_stream(&self) -> bool {
        self.far_is_stream
    }

    /// The answer is complete as it stands, whatever its transfer does next: a stream (or a native Gemini
    /// array) past its own terminal, or a metered whole body whose root value closed. A body that states no
    /// usage of its own has no such end to read.
    pub(super) fn answer_complete(&self) -> bool {
        if self.source_ended() || self.responses_source_ended() {
            return true;
        }
        if self.far_is_stream || self.translate.is_some() || !self.root_usage_enabled {
            return false;
        }
        if self.nonstream_buf_truncated {
            return self
                .root_usage
                .as_deref()
                .and_then(root_usage::RootUsage::finish)
                .is_some();
        }
        crate::codec::wire::scan::valid_span(&self.nonstream_buf).is_some()
    }

    /// Whether the stream's terminal error is its far end's failed generation: the far dialect's own
    /// stop token that reads as one (a Gemini `MALFORMED_FUNCTION_CALL`, a Cohere `ERROR`), which its
    /// reader surfaces as an error beside the reported usage, which is billed.
    #[must_use]
    pub(super) fn failed_generation(&self) -> bool {
        self.translate
            .as_deref()
            .is_some_and(StreamTranslate::provider_failed_generation)
            || self
                .native_array
                .as_ref()
                .is_some_and(|array| array.failed_generation())
    }

    pub(super) fn provider_refunds_usage(&self) -> bool {
        self.translate
            .as_deref()
            .is_some_and(StreamTranslate::provider_refunds_usage)
            || self
                .native_array
                .as_ref()
                .is_some_and(|array| array.refunds())
    }

    /// The usage a stream's readers have read so far. A whole answer also exposes
    /// a refused report as soon as its original JSON root completes, before the
    /// final body bytes can escape while transport EOF is still pending.
    /// OpenAI embeddings and OpenAI or Imagen images use their own operation's count fields.
    #[must_use]
    fn streamed_usage(&self, host: &dyn crate::codec::cells::CodecHost) -> Option<TokenUsage> {
        if let Some(t) = &self.translate {
            return t.usage().map(|u| u.to_token_usage());
        }
        if self.ambiguous_gemini_chat_usage() {
            return None;
        }
        self.root_usage
            .as_deref()
            .and_then(root_usage::RootUsage::finish)
            .and_then(|body| {
                if self.image_op_reads_usage() || self.openai_embeddings {
                    match self.handler.recover_response_billing(host, &body) {
                        Some(Billing::Tokens(tokens)) => Some(tokens),
                        _ => None,
                    }
                } else {
                    wire::reported_usage(self.ingress, &body)
                }
            })
            .filter(|usage| !usage.refused_counts.is_empty())
    }

    /// [`Self::streamed_usage`] when it may differ from what this call last answered, `None` when a
    /// translated stream's usage has not moved since (the caller's units already state it).
    pub fn streamed_usage_update(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
    ) -> Option<TokenUsage> {
        let now = if let Some(t) = &self.translate {
            // The reply owns withdrawal of previously published classes on this terminal.
            // Its usage snapshot cannot introduce new charges from the same failed event.
            if t.responses_source_ended()
                && t.terminal_error().is_some()
                && !t.local_encoding_failure()
                && !t.provider_failed_generation()
            {
                return None;
            }
            t.usage()
        } else if let Some(array) = &self.native_array {
            array.usage()
        } else {
            return self.streamed_usage_nonstream(host);
        };
        if now == self.reported_usage.as_deref() {
            return None;
        }
        // The report's own copy is rewritten where it lies: a moving count allocates no second one.
        match (now, self.reported_usage.as_deref_mut()) {
            (Some(now), Some(held)) => crate::codec::usage_count::refresh_usage(held, now),
            _ => self.reported_usage = now.cloned().map(Box::new),
        }
        now.map(crate::codec::ir::IrUsage::to_token_usage)
    }

    fn streamed_usage_nonstream(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
    ) -> Option<TokenUsage> {
        if self.root_usage.is_some() {
            return self.streamed_usage(host);
        }
        if !self.root_usage_enabled || self.nonstream_buf_truncated || self.nonstream_buf.is_empty()
        {
            return None;
        }
        if !looks_like_complete_object(&self.nonstream_buf) {
            return None;
        }
        if self.chat_usage && self.ingress == PROTO_GEMINI {
            let _ = self.ensure_root_usage();
            return self.streamed_usage(host);
        }
        // Past its root's close a body takes only whitespace or stops being one document, so it is
        // judged once: a later piece neither changes the verdict nor re-reads the usage.
        if !self.root_depth.may_be_complete()
            || std::mem::replace(&mut self.root_depth.judged, true)
        {
            return None;
        }
        let span = match self.nonstream_valid {
            Some((len, s, e)) if len == self.nonstream_buf.len() => Some((s, e)),
            _ => {
                let sp = crate::codec::wire::scan::valid_span(&self.nonstream_buf);
                if let Some((s, e)) = sp {
                    self.nonstream_valid = Some((self.nonstream_buf.len(), s, e));
                }
                sp
            }
        };
        span?;
        let usage = if self.image_op_reads_usage() || self.openai_embeddings {
            match self
                .handler
                .recover_response_billing(host, &self.nonstream_buf)
            {
                Some(Billing::Tokens(tokens)) => Some(tokens),
                _ => None,
            }
        } else {
            wire::reported_usage(self.ingress, &self.nonstream_buf)
        };
        usage.filter(|u| !u.refused_counts.is_empty())
    }

    fn ambiguous_gemini_chat_usage(&self) -> bool {
        self.chat_usage
            && self.ingress == PROTO_GEMINI
            && self
                .root_usage
                .as_deref()
                .is_some_and(root_usage::RootUsage::ambiguous_gemini_usage)
    }

    /// If a large scalar stopped the bounded projection, the retained complete document can
    /// still establish uniqueness without materializing unrelated fields.
    fn ambiguous_retained_gemini_usage(&self) -> bool {
        if !self.chat_usage
            || self.ingress != PROTO_GEMINI
            || self.nonstream_buf_truncated
            || !self
                .root_usage
                .as_deref()
                .is_some_and(root_usage::RootUsage::stopped)
        {
            return false;
        }
        self.ambiguous_retained_gemini_usage_body()
    }

    fn ambiguous_retained_gemini_usage_body(&self) -> bool {
        ambiguous_retained_gemini_usage_in(&self.nonstream_buf)
    }

    /// Recover billing only from a complete, validated root after the wire body exceeded the cap. The
    /// second value says the billing was RECOVERED (see [`Self::billing_from_projection`]).
    fn projected_billing(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
    ) -> (Option<Billing>, bool) {
        let Some(scan) = self.root_usage.as_deref() else {
            return (None, false);
        };
        let Some(root) = scan.finish() else {
            return (None, false);
        };
        self.billing_from_projection(host, scan, &root)
    }

    /// The billing a projected root states, and whether it was RECOVERED: the tap did not read it (the
    /// tap faulted, or the dialect's reader refused the root), so a usage block that reads nothing in it
    /// takes no block-present excuse (designer 1A, l8). On chat, a kept `usage` member the dialect's usage
    /// reader reads whole is read, not recovered: the reader's refusal of a root the projection stripped of
    /// its `choices` is no refusal of the answer (designer 1A, c1).
    fn billing_from_projection(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        scan: &root_usage::RootUsage,
        buf: &[u8],
    ) -> (Option<Billing>, bool) {
        if self.chat_usage {
            let (failed, tapped, refused) =
                crate::codec::chat_handle::inspect_response_usage_validated(
                    host,
                    self.ingress,
                    buf,
                    None,
                    false,
                    |_| {},
                );
            if failed {
                return (None, false);
            }
            // The projection keeps no `choices`, so the chat reader refuses every projected root: that
            // refusal is the projection's, not the answer's. Usage the dialect's usage reader reads whole
            // from the kept `usage` member (the tap parsed the root and its reader ran, no count refused)
            // is READ, never recovered, and a reported zero stands (designer 1A, c1). Only a tap that
            // faulted before any reader ran, or a member that did not read whole, is recovered (l8).
            let reader_ran = tapped.is_ok() || refused;
            let usage = tapped
                .ok()
                .flatten()
                .or_else(|| wire::reported_usage(self.ingress, buf));
            let read_whole =
                reader_ran && usage.as_ref().is_some_and(|u| u.refused_counts.is_empty());
            return (usage.map(Billing::Tokens), !read_whole);
        }
        if far_reported_failure(host, self.ingress, buf) {
            return (None, false);
        }
        let tapped = self.handler.extract_usage(host, self.ingress, buf);
        let recovered = !matches!(tapped, Ok(Some(_)));
        let billing = tapped
            .ok()
            .flatten()
            .map(Billing::Tokens)
            .or_else(|| self.handler.recover_response_billing(host, buf))
            .or_else(|| {
                if self.image_usage {
                    self.note_unbilled_usage_metadata();
                    scan.image_count(self.ingress).map(|count| Billing::Images {
                        count,
                        size: None,
                        quality: None,
                    })
                } else {
                    wire::reported_usage(self.ingress, buf).map(Billing::Tokens)
                }
            });
        (billing, recovered)
    }

    /// The usage an answer that ended early had incurred: what a stream's readers accumulated; for a
    /// same-dialect whole body the far end cut, only the usage the bytes in hand report (never a
    /// floor).
    /// An OpenAI or Imagen image body is read by its op handler, never the chat dialect's usage
    /// table: an Imagen `usageMetadata` bills nothing (and is noted).
    #[cfg(test)]
    #[must_use]
    pub fn incurred_usage(&self, host: &dyn crate::codec::cells::CodecHost) -> Option<TokenUsage> {
        match self.incurred_billing(host) {
            Some(Billing::Tokens(tokens)) => Some(tokens),
            _ => None,
        }
    }

    fn incurred_billing(&self, host: &dyn crate::codec::cells::CodecHost) -> Option<Billing> {
        if let Some(array) = &self.native_array {
            return array.usage().map(|u| Billing::Tokens(u.to_token_usage()));
        }
        if let Some(t) = self.translate.as_deref() {
            return t.usage().map(|u| Billing::Tokens(u.to_token_usage()));
        }
        if !self.upstream_failed || self.far_is_stream {
            return None;
        }
        let local_scan = (self.root_usage.is_none()
            && self.root_usage_enabled
            && !self.nonstream_buf.is_empty())
        .then(|| {
            let mut scan = self.new_root_usage();
            scan.feed(&self.nonstream_buf);
            scan
        });
        let scan_ref = self.root_usage.as_deref().or(local_scan.as_ref());
        let ambiguous_gemini = self.chat_usage
            && self.ingress == PROTO_GEMINI
            && scan_ref.is_some_and(root_usage::RootUsage::ambiguous_gemini_usage);
        let ambiguous_retained = self.chat_usage
            && self.ingress == PROTO_GEMINI
            && !self.nonstream_buf_truncated
            && scan_ref.is_some_and(root_usage::RootUsage::stopped)
            && self.ambiguous_retained_gemini_usage_body();
        if ambiguous_gemini || ambiguous_retained {
            return None;
        }
        if let Some(scan) = scan_ref {
            if let Some(buf) = scan.finish() {
                // A cut answer is marked by its cut (`cut_unread`), whatever it recovered.
                return self.billing_from_projection(host, scan, &buf).0;
            }
        }
        if self.nonstream_buf_truncated || self.nonstream_buf.is_empty() {
            return None;
        }
        if self.image_op_reads_usage() {
            if scan_ref.is_some_and(root_usage::RootUsage::usage_metadata_seen) {
                crate::codec::registry::note_unbilled_image_metadata(self.ingress);
            }
            // For an incomplete root only an explicitly reported token measure is recoverable.
            return self
                .handler
                .recover_response_billing(host, &self.nonstream_buf)
                .filter(|billing| matches!(billing, Billing::Tokens(_)));
        }
        self.prefix_usage(&self.nonstream_buf).map(Billing::Tokens)
    }

    fn prefix_usage(&self, buf: &[u8]) -> Option<TokenUsage> {
        if self.openai_embeddings {
            crate::codec::registry::truncated_embeddings_usage(buf)
        } else {
            wire::reported_usage(self.ingress, buf)
        }
    }

    /// Whether the far end's answer `body` carries its dialect's usage block at its root, read whole, whatever
    /// counts it names (designer 1A, l3): a far end that REPORTS zero reported its usage.
    fn reports_usage(&self, body: &[u8]) -> bool {
        wire::reported_usage(self.ingress, body).is_some()
    }

    /// An image answer whose usage only its op handler reads: OpenAI `usage` (tokens, refusals
    /// included) and Imagen (none). Bedrock image relays keep the dialect's reading.
    fn image_op_reads_usage(&self) -> bool {
        use crate::codec::ir::provider::ImageArray;
        self.image_usage
            && matches!(
                crate::codec::decl_of(self.ingress).and_then(|d| d.provider.image_array),
                Some(ImageArray::Data | ImageArray::Predictions)
            )
    }

    /// Note an Imagen answer's ignored `usageMetadata` where no reader runs on its full body (the
    /// over-cap image count, a cut): seen on the root scan, oversized or `null` included.
    fn note_unbilled_usage_metadata(&self) {
        if self.image_usage
            && self
                .root_usage
                .as_deref()
                .is_some_and(root_usage::RootUsage::usage_metadata_seen)
        {
            crate::codec::registry::note_unbilled_image_metadata(self.ingress);
        }
    }
}

/// Result of inspecting a complete, untruncated same-dialect non-stream response body.
#[derive(Default)]
struct WholeInspection {
    usage: Option<TokenUsage>,
    fast_usage: Option<crate::codec::chat_handle::FastExactTokens>,
    open_billing: Option<Billing>,
    tap_fault: Option<UsageTapFault>,
    output: Option<Vec<u8>>,
    unread: Option<super::Unread>,
}

fn ambiguous_retained_gemini_usage_in(body: &[u8]) -> bool {
    let Ok(doc) = crate::codec::wire::document(body) else {
        return false;
    };
    let mut seen = false;
    let mut ambiguous = false;
    let bytes = doc.bytes();
    let _ = busbar_plugin_sdk::spans::scan(bytes, 0, |member| {
        if member.is("usageMetadata") {
            ambiguous |= seen
                || crate::codec::json::validate_unique_json(
                    &bytes[member.value_start..member.value_end],
                )
                .is_err();
            seen = true;
        }
    });
    ambiguous
}

/// Inspect a complete single-chunk same-dialect non-stream response body without allocating a
/// `Relay`. Shared by [`Relay::feed_end`] and [`super::Reply`]'s fast same-dialect path.
pub(super) fn inspect_single_whole<'a>(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &'static str,
    handler: &'static dyn OperationHandler,
    operation: crate::sdk::operation::OpVerb,
    translate_cap: usize,
    keeps_output: bool,
    chunk: &'a [u8],
) -> (Fed<'a>, End) {
    let chat_usage = operation == crate::sdk::operation::OpVerb::CHAT;
    let image_usage = operation == crate::sdk::operation::OpVerb::IMAGE;
    let openai_embeddings =
        ingress == PROTO_OPENAI && operation == crate::sdk::operation::OpVerb::EMBEDDINGS;
    let fed = if chunk.is_empty() {
        Fed::Nothing
    } else {
        Fed::Bytes(Cow::Borrowed(chunk))
    };
    let generation_failed = if !chunk.is_empty() && ingress != PROTO_OPENAI {
        let stop_key =
            crate::codec::proto_codec::with_reader(ingress, |r| r.stop_reason_key()).flatten();
        if let Some(key) = stop_key {
            let mut scan = StopKeyScanner::new(key);
            if let Some(s) = scan.as_mut() {
                s.feed(chunk);
            }
            scan.as_ref().and_then(|s| s.token()).and_then(|token| {
                crate::codec::proto_codec::with_reader(ingress, |r| r.stop_reason_of_token(token))
                    .flatten()
            }) == Some(crate::codec::ir::IrStopReason::Error)
        } else {
            false
        }
    } else {
        false
    };
    if chat_usage && ingress == PROTO_GEMINI && !chunk.is_empty() {
        let mut scan = root_usage::RootUsage::new(translate_cap);
        scan.feed(chunk);
        let ambiguous = scan.ambiguous_gemini_usage()
            || (scan.stopped() && ambiguous_retained_gemini_usage_in(chunk));
        if ambiguous {
            return (
                fed,
                End {
                    output: None,
                    bytes: Vec::new(),
                    stream_fault: None,
                    generation_failed,
                    failed: generation_failed,
                    usage: None,
                    fast_usage: None,
                    open_units: BTreeMap::new(),
                    dropped: Vec::new(),
                    tap_fault: Some(UsageTapFault::BadJson),
                    unread: Some(super::Unread::BadJson),
                },
            );
        }
    }
    let inspected = if chunk.is_empty() {
        WholeInspection {
            unread: Some(super::Unread::Absent),
            ..Default::default()
        }
    } else {
        inspect_whole_buf_with(
            host,
            ingress,
            handler,
            chat_usage,
            image_usage,
            openai_embeddings,
            keeps_output,
            chunk,
            None,
            true,
        )
    };
    (
        fed,
        End {
            output: inspected.output,
            bytes: Vec::new(),
            stream_fault: None,
            generation_failed,
            failed: generation_failed,
            usage: inspected.usage,
            fast_usage: inspected.fast_usage,
            open_units: wire::open_units_of(&inspected.open_billing),
            dropped: Vec::new(),
            tap_fault: inspected.tap_fault,
            unread: inspected.unread,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn inspect_whole_buf_with(
    host: &dyn crate::codec::cells::CodecHost,
    ingress: &'static str,
    handler: &'static dyn OperationHandler,
    chat_usage: bool,
    image_usage: bool,
    openai_embeddings: bool,
    keeps_output: bool,
    buf: &[u8],
    validated_span: Option<(usize, usize)>,
    allow_fast: bool,
) -> WholeInspection {
    let mut out = WholeInspection::default();
    if chat_usage {
        if allow_fast && !keeps_output {
            if let Some((failed, tapped, refused)) =
                crate::codec::chat_handle::inspect_response_usage_validated_fast(
                    ingress,
                    buf,
                    validated_span,
                )
            {
                if !failed {
                    out.tap_fault = tapped.as_ref().err().copied();
                    let recovered = refused || out.tap_fault.is_some();
                    match tapped {
                        Ok(Some(crate::codec::chat_handle::FastUsage::Fast(fast))) => {
                            if fast.is_empty()
                                && (recovered || wire::reported_usage(ingress, buf).is_none())
                            {
                                out.unread = Some(if cut_short(buf) {
                                    super::Unread::Truncated
                                } else if refused {
                                    out.tap_fault
                                        .map_or(super::Unread::Decode, super::Unread::from)
                                } else {
                                    out.tap_fault
                                        .map_or(super::Unread::Absent, super::Unread::from)
                                });
                            }
                            out.fast_usage = Some(fast);
                        }
                        other => {
                            let usage = other
                                .ok()
                                .flatten()
                                .map(crate::codec::chat_handle::FastUsage::into_token_usage)
                                .or_else(|| wire::reported_usage(ingress, buf));
                            if usage_unread(usage.as_ref(), recovered, || {
                                wire::reported_usage(ingress, buf).is_some()
                            }) {
                                out.unread = Some(if cut_short(buf) {
                                    super::Unread::Truncated
                                } else if refused {
                                    out.tap_fault
                                        .map_or(super::Unread::Decode, super::Unread::from)
                                } else {
                                    out.tap_fault
                                        .map_or(super::Unread::Absent, super::Unread::from)
                                });
                            }
                            out.usage = usage;
                        }
                    }
                }
                return out;
            }
        }
        let (failed, tapped, refused) = crate::codec::chat_handle::inspect_response_usage_validated(
            host,
            ingress,
            buf,
            validated_span,
            keeps_output,
            |ir| {
                if keeps_output {
                    out.output = super::output::document(ir);
                }
            },
        );
        if !failed {
            out.tap_fault = tapped.as_ref().err().copied();
            // A body the tap could not read bills only what the dialect's own scan finds
            // the far end reported in the bytes in hand: never a floor.
            let usage = tapped
                .ok()
                .flatten()
                .or_else(|| wire::reported_usage(ingress, buf));
            // A faulted tap (designer 1A, l7) or a body its reader refused (l8) never takes the
            // block-present excuse: what it gives was recovered, never read.
            let recovered = refused || out.tap_fault.is_some();
            if usage_unread(usage.as_ref(), recovered, || {
                wire::reported_usage(ingress, buf).is_some()
            }) {
                // A body that ends before its value does was cut before its usage arrived.
                out.unread = Some(if cut_short(buf) {
                    super::Unread::Truncated
                } else if refused {
                    out.tap_fault
                        .map_or(super::Unread::Decode, super::Unread::from)
                } else {
                    out.tap_fault
                        .map_or(super::Unread::Absent, super::Unread::from)
                });
            }
            out.usage = usage;
        }
    } else if !far_reported_failure(host, ingress, buf) {
        let tapped = handler.extract_usage(host, ingress, buf);
        out.tap_fault = tapped.as_ref().err().copied();
        // Whether the tap READ the answer's usage: any usage given below otherwise was recovered.
        let read_by_tap = matches!(tapped, Ok(Some(_)));
        let mut refused_body = false;
        let usage = tapped.ok().flatten().or_else(|| {
            match handler.read_response(host, buf) {
                // Designer 1A, l9: the operation reader's Tokens billing is the unit's usage
                // under the same rule (rows read stand; reading nothing is marked below), never
                // parked where `open_units_of` drops it.
                Ok(read) => match read.billing() {
                    Some(Billing::Tokens(tokens)) => Some(tokens),
                    billing => {
                        out.open_billing = billing;
                        None
                    }
                },

                Err(_) if image_usage => {
                    // The op reader refused the body: the tap's decode fault, whether
                    // or not the op's own tap read it (an Imagen tap reads nothing).
                    out.tap_fault.get_or_insert(UsageTapFault::Decode);
                    match handler.recover_response_billing(host, buf) {
                        Some(Billing::Tokens(tokens)) => Some(tokens),
                        billing => {
                            out.open_billing = billing;
                            None
                        }
                    }
                }
                // The op reader refused the body: only what the far end reported in the
                // bytes in hand, never a floor.
                Err(_) => {
                    refused_body = true;
                    if openai_embeddings {
                        crate::codec::registry::truncated_embeddings_usage(buf)
                    } else {
                        wire::reported_usage(ingress, buf)
                    }
                }
            }
        });
        // A complete answer the operation read that carries no usage and no open billing is unread
        // too (designer 1A, l4: an embeddings or audio answer without usage): never a silent zero.
        // So is one whose usage the tap did not read (a faulted tap, a refused body) and whose
        // recovered usage reads nothing (designer 1A, l8).
        let recovered_nothing = |usage: &TokenUsage| !read_by_tap && reads_nothing(usage);
        let bills_nothing = match (&usage, &out.open_billing) {
            (Some(usage), _) => recovered_nothing(usage),
            (None, None) => true,
            (None, Some(Billing::Tokens(usage))) => recovered_nothing(usage),
            (None, Some(_)) => false,
        };
        if bills_nothing {
            out.unread = Some(if refused_body && cut_short(buf) {
                super::Unread::Truncated
            } else if refused_body || out.tap_fault.is_some() {
                out.tap_fault
                    .map_or(super::Unread::Decode, super::Unread::from)
            } else {
                super::Unread::Absent
            });
        }
        out.usage = usage;
    }
    out
}

/// The far end reported the failure itself: the whole body reads, in its dialect's own reader, as a
/// failure the far end stated (a Responses `status: "failed"`), not as a body the reader could not
/// read (`ir_parse`: bad JSON, a shape it does not know, or a usage count it refuses).
fn far_reported_failure(
    host: &dyn crate::codec::cells::CodecHost,
    protocol: &str,
    buf: &[u8],
) -> bool {
    let tree = crate::codec::proto_codec::TreeCell::new();
    let Some(answer) = crate::codec::proto_codec::AnswerDoc::read(buf, &tree) else {
        return false;
    };
    crate::codec::proto_codec::protocol_for(protocol).is_some_and(|p| {
        p.reader().read_response_doc(host, answer).is_err_and(|e| {
            e.provider_signal.as_deref() != Some(crate::codec::framework::SIGNAL_IR_PARSE)
        })
    })
}

/// Whether a stream ended interrupted: a local translation abort, or a native array the far end left
/// unclosed. Its incurred work still bills; usage it never read was cut before it arrived.
pub(super) fn interrupted(stream_fault: Option<&str>) -> bool {
    matches!(stream_fault, Some("stream-translate-abort" | "mid-stream"))
}

/// A JSON body that ends before its value does: the far end's transfer stopped short. Neither a
/// cut-short body nor a complete unreadable one bills a floor: both bill only what the dialect's scan
/// finds reported; a cut-short one with nothing read is marked `Truncated`, any other `Unreadable`.
fn cut_short(buf: &[u8]) -> bool {
    busbar_plugin_sdk::json::parse_foreign::<serde::de::IgnoredAny>(buf).is_err_and(|e| e.is_eof())
}

/// An incremental walk of a whole body's root nesting: whether the bytes fed so far could be one
/// complete JSON container, so the O(n) validation runs on that prefix alone.
#[derive(Debug, Default)]
struct RootDepth {
    depth: u32,
    in_string: bool,
    escaped: bool,
    /// The root container closed.
    closed: bool,
    /// A byte no single container document holds: a scalar root, a stray closer, or a byte past
    /// the root's close that is not whitespace.
    broken: bool,
    /// The closed body was validated and its usage read.
    judged: bool,
}

impl RootDepth {
    fn feed(&mut self, chunk: &[u8]) {
        for &c in chunk {
            if self.broken {
                return;
            }
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if c == b'\\' {
                    self.escaped = true;
                } else if c == b'"' {
                    self.in_string = false;
                }
                continue;
            }
            match c {
                b' ' | b'\t' | b'\r' | b'\n' => {}
                _ if self.closed => self.broken = true,
                b'{' | b'[' => self.depth = self.depth.saturating_add(1),
                b'}' | b']' => match self.depth.checked_sub(1) {
                    Some(depth) => {
                        self.depth = depth;
                        self.closed = depth == 0;
                    }
                    None => self.broken = true,
                },
                _ if self.depth == 0 => self.broken = true,
                b'"' => self.in_string = true,
                _ => {}
            }
        }
    }

    fn may_be_complete(&self) -> bool {
        self.closed && !self.broken
    }
}

fn looks_like_complete_object(buf: &[u8]) -> bool {
    let first = buf
        .iter()
        .find(|b| !matches!(**b, b' ' | b'\t' | b'\r' | b'\n'));
    let last = buf
        .iter()
        .rev()
        .find(|b| !matches!(**b, b' ' | b'\t' | b'\r' | b'\n'));
    matches!((first, last), (Some(b'{'), Some(b'}')))
}

fn bytes_or_nothing<'a>(out: Vec<u8>) -> Fed<'a> {
    cow_or_nothing(Cow::Owned(out))
}

fn cow_or_nothing(out: Cow<'_, [u8]>) -> Fed<'_> {
    if out.is_empty() {
        Fed::Nothing
    } else {
        Fed::Bytes(out)
    }
}

/// Whether the answer's usage is unread (designer 1A, l3): none was read, or what was read holds nothing
/// ([`reads_nothing`]) AND the answer carried no usage block (`block_present`, asked only then). A far end
/// that REPORTS zero is read: its block's zero rows stand and nothing is marked. That excuse is for a block
/// the tap READ: usage that was `recovered` (a faulted tap, designer 1A, l7; a body its reader refused, l8)
/// never takes it, so recovered usage that reads nothing is unread whatever the root scan finds.
fn usage_unread(
    usage: Option<&TokenUsage>,
    recovered: bool,
    block_present: impl FnOnce() -> bool,
) -> bool {
    usage.is_none_or(|usage| reads_nothing(usage) && (recovered || !block_present()))
}

/// Whether `usage` holds nothing the far end stated: no count read (exact or whole), none refused.
/// A reader that found no usage block in an answer answers this shape, and so does a block that names no
/// count (a far end that leaves its zero counts out): [`usage_unread`] tells them apart.
fn reads_nothing(usage: &TokenUsage) -> bool {
    usage.refused_counts.is_empty()
        && usage.exact_counts.as_ref().is_none_or(BTreeMap::is_empty)
        && usage.input == 0
        && usage.output == 0
        && usage.cache_read.is_none()
        && usage.cache_creation.is_none()
        && usage.open_units.is_empty()
}

#[cfg(test)]
mod cut_short_tests {
    use super::cut_short;

    #[test]
    fn a_body_that_ends_before_its_value_is_cut_short() {
        assert!(cut_short(b"[1,2"));
        assert!(cut_short(b"{\"a\":"));
    }

    #[test]
    fn a_complete_or_malformed_body_is_not_cut_short() {
        assert!(!cut_short(b"{\"a\":1}"));
        assert!(!cut_short(b"[1,}"));
    }

    #[test]
    fn a_body_nested_beyond_the_depth_bound_is_refused_as_too_deep_not_cut_short() {
        let deep = "[".repeat(10_000);
        assert!(!cut_short(deep.as_bytes()));
    }
}

/// DEPTH GOLDEN (REVIEW-A B1): a body cut short at a nesting of 128 is still told cut short; at
/// 129 it is refused as too deep first (the facade's bound in `parse_foreign`).
#[cfg(test)]
mod cut_short_depth_golden_tests {
    use super::cut_short;

    #[test]
    fn a_body_cut_short_at_depth_128_is_cut_short_and_at_129_is_too_deep() {
        assert!(cut_short("[".repeat(127).as_bytes()));
        assert!(cut_short("[".repeat(128).as_bytes()));
        assert!(!cut_short("[".repeat(129).as_bytes()));
    }
}

#[cfg(test)]
#[path = "relay_hotpath_tests.rs"]
mod hotpath_tests;
