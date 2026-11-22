//! A far end's success answer relayed as it arrives: a stream (SSE or binary event stream), or a
//! same-dialect whole body relayed verbatim.

use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::codec::cells::{OperationHandler, UsageTapFault};
use crate::codec::protocol::ArrayStreamFramer;
use busbar_contract::billing::{Billing, TokenUsage};
use serde_json::Value;

#[path = "root_usage.rs"]
mod root_usage;

use super::wire;
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::usage_tail::StopKeyScanner;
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
pub fn takes_whole(
    ingress: &str,
    egress: &str,
    far_is_stream: bool,
    wants_event_stream: bool,
) -> bool {
    !far_is_stream && (ingress != egress || wants_event_stream)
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
    /// Every open class the body counted beside its tokens (only when metering).
    pub open_units: BTreeMap<String, u64>,
    /// The far-end wire paths a translated stream dropped (design F3 "Drops"), each warned once:
    /// the host records one audit row per path.
    pub dropped: Vec<String>,
    /// Why the usage tap could not read a same-dialect whole body (only when metering): returned
    /// as data for the kernel to count, never reported from here.
    pub tap_fault: Option<UsageTapFault>,
}

/// How a relayed answer was cut: by the far end's transport, or by the stream's ceiling.
#[derive(Debug, PartialEq)]
pub struct Cut {
    /// The caller's in-band error, for a stream cut after its first byte; `None` ends the caller's
    /// body without one.
    pub bytes: Option<Vec<u8>>,
    /// The reason the far end's standing records.
    pub reason: &'static str,
    /// The caller had bytes: the answer is partial rather than failed.
    pub partial: bool,
    /// The usage the answer had incurred up to the cut.
    pub usage: Option<TokenUsage>,
}

/// THE RELAY of one far-end success answer.
pub struct Relay {
    ingress: &'static str,
    ingress_eventstream: bool,
    far_is_stream: bool,
    handler: &'static dyn OperationHandler,
    chat_usage: bool,
    image_usage: bool,
    meter: bool,
    translate_cap: usize,
    translate: Option<StreamTranslate>,
    json_array: Option<Box<dyn ArrayStreamFramer>>,
    nonstream_buf: Vec<u8>,
    nonstream_buf_truncated: bool,
    defer_nonstream: bool,
    root_usage: Option<root_usage::RootUsage>,
    stop_scan: Option<StopKeyScanner>,
    upstream_bytes: usize,
    upstream_failed: bool,
    first_byte: bool,
    /// The translator's usage as [`Relay::streamed_usage_update`] last reported it, so a piece that
    /// moved no count re-derives nothing.
    reported_usage: Option<crate::codec::ir::IrUsage>,
    /// OUTPUT-GATE: an output gate screens this same-dialect whole answer (RQ_OUTPUT): its usage tap's one
    /// read into the IR also builds its OUTPUT document.
    keeps_output: bool,
    /// OUTPUT-GATE: that document ([`super::output::document`]), from [`Relay::end`] until taken.
    output: Option<Vec<u8>>,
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
    pub request: Option<&'a Value>,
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
    let translate = crate::codec::proto_stream::new_stream_translator_on(
        ctx.ingress,
        ctx.egress,
        ctx.far_is_stream,
        ctx.translate_cap,
    )
    .map(|mut t| {
        t.set_client_include_usage(ctx.client_include_usage);
        if let Some(body) = ctx.request {
            t.set_request_echo(body);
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
        relay
    }

    /// OPEN the relay over a translator and a framer already made (see [`parts`]), its same-dialect
    /// usage copy bounded at the plane's `translate_cap`.
    #[must_use]
    pub fn from_parts(
        ingress: &str,
        far_is_stream: bool,
        handler: &'static dyn OperationHandler,
        meter: bool,
        translate_cap: usize,
        translate: Option<StreamTranslate>,
        json_array: Option<Box<dyn ArrayStreamFramer>>,
    ) -> Self {
        let ingress_decl = decl(ingress);
        let stop_scan = (!far_is_stream && translate.is_none())
            .then(|| {
                crate::codec::proto_codec::with_reader(ingress, |r| r.stop_reason_key())
                    .flatten()
                    .and_then(StopKeyScanner::new)
            })
            .flatten();
        Relay {
            ingress: ingress_decl
                .map(|d| d.name)
                .or_else(|| DECLS.iter().find(|d| d.residual_default).map(|d| d.name))
                .unwrap_or_default(),
            ingress_eventstream: ingress_decl.is_some_and(|d| d.ingress_is_eventstream),
            far_is_stream,
            handler,
            chat_usage: false,
            image_usage: false,
            meter,
            translate_cap,
            translate,
            json_array,
            nonstream_buf: Vec::new(),
            nonstream_buf_truncated: false,
            defer_nonstream: false,
            root_usage: (!far_is_stream && handler.taps_usage() && meter)
                .then(|| root_usage::RootUsage::new(translate_cap)),
            stop_scan,
            upstream_bytes: 0,
            upstream_failed: false,
            first_byte: false,
            reported_usage: None,
            keeps_output: false,
            output: None,
        }
    }

    /// Hand the stream's translator the request id the caller's head states, so a terminal error
    /// frame names it rather than minting its own. A no-op on a relay with no translator.
    pub fn set_stream_request_id(&mut self, id: &str) {
        if let Some(t) = self.translate.as_mut() {
            t.set_stream_request_id(id);
        }
    }

    /// OUTPUT-GATE: an output gate screens this unit (RQ_OUTPUT): keep the IR facts of the far end's stream
    /// (text and refusal deltas, tool call names and argument deltas), same-dialect and translated alike;
    /// for a same-dialect whole answer, the document its usage tap reads from the IR at [`Relay::end`].
    pub fn keep_output(&mut self) {
        match self.translate.as_mut() {
            Some(t) => t.keep_output(),
            None => self.keeps_output = !self.far_is_stream,
        }
    }

    /// OUTPUT-GATE: the stream's facts since the last call, one OUTPUT sequence entry, or a same-dialect
    /// whole answer's document once it ended; `None` when no output gate screens the unit or none was read
    /// (a body over the bounded copy, an answer the IR does not read): core's gate then refuses it.
    pub fn take_output(&mut self) -> Option<Vec<u8>> {
        match self.translate.as_mut() {
            Some(t) => t.take_output(),
            None => self.output.take(),
        }
    }

    /// A far-end byte has arrived.
    #[must_use]
    pub fn had_first(&self) -> bool {
        self.first_byte
    }

    /// Hold a metered whole answer in its existing bounded usage copy until its
    /// report is checked. Larger answers retain the ordinary lossless relay.
    pub(super) fn defer_nonstream(&mut self) {
        self.defer_nonstream = !self.far_is_stream && self.handler.taps_usage() && self.meter;
    }

    pub(super) fn defers_head(&self) -> bool {
        self.defer_nonstream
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
        self.upstream_bytes = self.upstream_bytes.saturating_add(chunk.len());
        if let Some(t) = self.translate.as_mut() {
            let out = t.feed_borrowed(host, chunk);
            if let Some(framer) = self.json_array.as_mut() {
                let framed = framer.feed(&out);
                return (bytes_or_nothing(framed), false);
            }
            return (cow_or_nothing(out), false);
        }
        if let Some(scan) = self.stop_scan.as_mut() {
            scan.feed(chunk);
        }
        let mut truncated_now = false;
        if !self.far_is_stream && self.handler.taps_usage() && self.meter {
            if let Some(scan) = &mut self.root_usage {
                scan.feed(chunk);
            }
            let cap = self.translate_cap;
            let available = cap.saturating_sub(self.nonstream_buf.len());
            self.nonstream_buf
                .extend_from_slice(&chunk[..chunk.len().min(available)]);
            if chunk.len() > available && !self.nonstream_buf_truncated {
                self.nonstream_buf_truncated = true;
                truncated_now = true;
            }
            if self.defer_nonstream {
                if !self.nonstream_buf_truncated {
                    return (Fed::Nothing, false);
                }
                self.defer_nonstream = false;
                let mut released = self.nonstream_buf.clone();
                released.extend_from_slice(&chunk[available..]);
                return (Fed::Bytes(Cow::Owned(released)), truncated_now);
            }
        }
        if let Some(framer) = self.json_array.as_mut() {
            let framed = framer.feed(chunk);
            return (bytes_or_nothing(framed), truncated_now);
        }
        (Fed::Bytes(Cow::Borrowed(chunk)), truncated_now)
    }

    /// END the relay cleanly: the far end's body is complete.
    pub fn end(&mut self, host: &dyn crate::codec::cells::CodecHost) -> End {
        let mut tail = self
            .translate
            .as_mut()
            .map(|t| t.finish(host))
            .unwrap_or_default();
        if self.defer_nonstream {
            tail.extend_from_slice(&self.nonstream_buf);
            self.defer_nonstream = false;
        }
        let translate_aborted = self.translate.as_ref().is_some_and(|t| t.aborted());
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
        let bytes = if let Some(framer) = self.json_array.as_mut() {
            let mut wrapped = if translate_aborted {
                Vec::new()
            } else {
                framer.feed(&tail)
            };
            wrapped.extend_from_slice(&framer.finish_for_translate(translate_aborted));
            wrapped
        } else {
            tail
        };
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
        let mut open_billing: Option<Billing> = None;
        let mut tap_fault = None;
        let usage = if !self.meter {
            None
        } else if let Some(t) = self.translate.as_ref() {
            if t.terminal_error() == Some(crate::codec::framework::SIGNAL_IR_PARSE) {
                fault_unreadable(self.ingress, self.upstream_bytes);
                Some(wire::estimate_usage_from_truncated_tail(
                    self.upstream_bytes,
                ))
            } else {
                t.usage().map(|u| u.to_token_usage())
            }
        } else if !self.far_is_stream && self.nonstream_buf_truncated {
            self.nonstream_buf.clear();
            self.root_usage
                .as_ref()
                .and_then(root_usage::RootUsage::finish)
                .and_then(|buf| {
                    if self.chat_usage {
                        // A body over the bounded copy states no OUTPUT (the root scan is not the answer).
                        let (failed, tapped, _) = crate::codec::chat_handle::inspect_response_usage(
                            host,
                            self.ingress,
                            &buf,
                            false,
                        );
                        return if failed {
                            None
                        } else {
                            tapped
                                .ok()
                                .flatten()
                                .or_else(|| wire::reported_usage(self.ingress, &buf))
                        };
                    }
                    if far_reported_failure(host, self.ingress, &buf) {
                        return None;
                    }
                    let tapped = self.handler.extract_usage(host, self.ingress, &buf);
                    tapped.ok().flatten().or_else(|| {
                        match self.handler.recover_response_billing(host, &buf) {
                            Some(Billing::Tokens(tokens)) => Some(tokens),
                            billing @ Some(_) => {
                                open_billing = billing;
                                None
                            }
                            None if self.image_usage => {
                                self.note_unbilled_usage_metadata();
                                open_billing = self
                                    .root_usage
                                    .as_ref()
                                    .and_then(|scan| scan.image_count(self.ingress))
                                    .map(|count| Billing::Images {
                                        count,
                                        size: None,
                                        quality: None,
                                    });
                                None
                            }
                            None => wire::reported_usage(self.ingress, &buf),
                        }
                    })
                })
        } else if !self.far_is_stream && !self.nonstream_buf.is_empty() {
            let buf = std::mem::take(&mut self.nonstream_buf);
            if self.chat_usage {
                let (failed, tapped, output) = crate::codec::chat_handle::inspect_response_usage(
                    host,
                    self.ingress,
                    &buf,
                    self.keeps_output,
                );
                self.output = output;
                if failed {
                    None
                } else {
                    tap_fault = tapped.as_ref().err().copied();
                    tapped.ok().flatten().or_else(|| {
                        if cut_short(&buf) {
                            wire::reported_usage(self.ingress, &buf)
                        } else {
                            fault_unreadable(self.ingress, buf.len());
                            Some(wire::unrecovered_usage(self.ingress, &buf))
                        }
                    })
                }
            } else if far_reported_failure(host, self.ingress, &buf) {
                None
            } else {
                let tapped = self.handler.extract_usage(host, self.ingress, &buf);
                tap_fault = tapped.as_ref().err().copied();
                tapped
                    .ok()
                    .flatten()
                    .or_else(|| match self.handler.read_response(host, &buf) {
                        Ok(read) => {
                            open_billing = read.billing();
                            None
                        }

                        Err(_) if self.image_usage => {
                            // The op reader refused the body: the tap's decode fault, whether or
                            // not the op's own tap read it (an Imagen tap reads nothing).
                            tap_fault.get_or_insert(UsageTapFault::Decode);
                            match self.handler.recover_response_billing(host, &buf) {
                                Some(Billing::Tokens(tokens)) => Some(tokens),
                                billing => {
                                    open_billing = billing;
                                    None
                                }
                            }
                        }
                        Err(_) if cut_short(&buf) => wire::reported_usage(self.ingress, &buf),
                        Err(_) => {
                            fault_unreadable(self.ingress, buf.len());
                            Some(wire::unrecovered_usage(self.ingress, &buf))
                        }
                    })
            }
        } else {
            None
        };
        let failed = self
            .translate
            .as_ref()
            .and_then(|t| t.terminal_error())
            .is_some()
            || translate_aborted
            || generation_failed;
        End {
            bytes,
            stream_fault,
            generation_failed,
            failed,
            usage,
            open_units: wire::open_units_of(&open_billing),
            dropped: self
                .translate
                .as_ref()
                .map(|t| t.dropped().to_vec())
                .unwrap_or_default(),
            tap_fault,
        }
    }

    /// CUT the relay: the far end's transport failed (`transport`), or the stream's ceiling
    /// expired.
    pub fn cut(&mut self, host: &dyn crate::codec::cells::CodecHost, transport: bool) -> Cut {
        let had_first = self.first_byte;
        if had_first && self.far_is_stream {
            let usage = self.streamed_usage(host);
            let bytes = match self.json_array.as_mut() {
                Some(framer) => framer.finish_with_server_error(wire::MID_STREAM_GENERIC_DETAIL),
                None => wire::mid_stream_error_bytes(
                    host,
                    self.ingress,
                    self.ingress_eventstream,
                    wire::MID_STREAM_GENERIC_DETAIL,
                    self.translate.as_mut(),
                ),
            };
            return Cut {
                bytes: Some(bytes),
                reason: "mid-stream",
                partial: true,
                usage,
            };
        }
        self.upstream_failed = had_first && transport;
        Cut {
            bytes: self.defer_nonstream.then(|| self.nonstream_buf.clone()),
            reason: if had_first {
                "mid-body-transport"
            } else {
                "pre-first-byte-transport"
            },
            partial: had_first,
            usage: self.incurred_usage(host),
        }
    }

    /// The caller had a usable part: a byte of the answer was relayed and nothing failed it (no
    /// reader's terminal error, no translate abort), so a caller that leaves now leaves a partial
    /// answer whose incurred units bill.
    #[must_use]
    pub fn partial(&self) -> bool {
        self.first_byte
            && !self
                .translate
                .as_ref()
                .is_some_and(|t| t.aborted() || t.terminal_error().is_some())
    }

    /// Whether the stream's terminal error is its far end's failed generation: the far dialect's own
    /// stop token that reads as one (a Gemini `MALFORMED_FUNCTION_CALL`, a Cohere `ERROR`), which its
    /// reader surfaces as an error beside the reported usage, which is billed.
    #[must_use]
    pub fn failed_generation(&self, far: &str) -> bool {
        self.translate
            .as_ref()
            .and_then(|t| t.terminal_error())
            .is_some_and(|signal| {
                crate::codec::proto_codec::with_reader(far, |r| r.stop_reason_of_token(signal))
                    .flatten()
                    == Some(crate::codec::ir::IrStopReason::Error)
            })
    }

    /// The usage a stream's readers have read so far. A whole answer also exposes
    /// a refused report as soon as its original JSON root completes, before the
    /// final body bytes can escape while transport EOF is still pending.
    /// An OpenAI or Imagen image answer is judged by its op handler, not the chat dialect's usage
    /// table, so the verdict never depends on how the body was framed.
    #[must_use]
    fn streamed_usage(&self, host: &dyn crate::codec::cells::CodecHost) -> Option<TokenUsage> {
        if let Some(t) = &self.translate {
            return t.usage().map(|u| u.to_token_usage());
        }
        self.root_usage
            .as_ref()
            .and_then(root_usage::RootUsage::finish)
            .and_then(|body| {
                if self.image_op_reads_usage() {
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
        let Some(t) = &self.translate else {
            return self.streamed_usage(host);
        };
        let now = t.usage();
        if now == self.reported_usage.as_ref() {
            return None;
        }
        self.reported_usage = now.cloned();
        now.map(crate::codec::ir::IrUsage::to_token_usage)
    }

    /// The usage an answer that ended early had incurred: what a stream's readers accumulated; for a
    /// same-dialect whole body the far end cut, only the usage the bytes in hand report (never a
    /// floor).
    /// An OpenAI or Imagen image body is read by its op handler, never the chat dialect's usage
    /// table: an Imagen `usageMetadata` bills nothing (and is noted).
    #[must_use]
    pub fn incurred_usage(&self, host: &dyn crate::codec::cells::CodecHost) -> Option<TokenUsage> {
        match self.translate.as_ref() {
            Some(t) => t.usage().map(|u| u.to_token_usage()),
            None if self.upstream_failed
                && !self.far_is_stream
                && !self.nonstream_buf.is_empty()
                && !self.nonstream_buf_truncated =>
            {
                if self.image_op_reads_usage() {
                    self.note_unbilled_usage_metadata();
                    match self
                        .handler
                        .recover_response_billing(host, &self.nonstream_buf)
                    {
                        Some(Billing::Tokens(tokens)) => Some(tokens),
                        _ => None,
                    }
                } else {
                    wire::reported_usage(self.ingress, &self.nonstream_buf)
                }
            }
            None => None,
        }
    }

    /// An image answer whose usage only its op handler reads: OpenAI `usage` (tokens, refusals
    /// included) and Imagen (none). Bedrock image relays keep the dialect's reading.
    fn image_op_reads_usage(&self) -> bool {
        self.image_usage && matches!(self.ingress, "openai" | "gemini")
    }

    /// Note an Imagen answer's ignored `usageMetadata` where no reader runs on its full body (the
    /// over-cap image count, a cut): seen on the root scan, oversized or `null` included.
    fn note_unbilled_usage_metadata(&self) {
        if self.image_usage
            && self.ingress == "gemini"
            && self
                .root_usage
                .as_ref()
                .is_some_and(root_usage::RootUsage::usage_metadata_seen)
        {
            crate::codec::gemini::handler::note_unbilled_usage_metadata();
        }
    }
}

/// The far end reported the failure itself: the whole body reads, in its dialect's own reader, as a
/// failure the far end stated (a Responses `status: "failed"`), not as a body the reader could not
/// read (`ir_parse`: bad JSON, a shape it does not know, or a usage count it refuses).
fn far_reported_failure(
    host: &dyn crate::codec::cells::CodecHost,
    protocol: &str,
    buf: &[u8],
) -> bool {
    let Ok(v) = crate::codec::json::legacy::parse::<Value>(buf) else {
        return false;
    };
    crate::codec::proto_codec::protocol_for(protocol).is_some_and(|p| {
        p.reader().read_response(host, &v).is_err_and(|e| {
            e.provider_signal.as_deref() != Some(crate::codec::framework::SIGNAL_IR_PARSE)
        })
    })
}

/// A JSON body that ends before its value does: the far end's transfer stopped short.
fn cut_short(buf: &[u8]) -> bool {
    busbar_contract::json::parse_foreign::<serde::de::IgnoredAny>(buf).is_err_and(|e| e.is_eof())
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

/// The fault an unreadable usage raises: it is billed (the floor), and it is still a fault.
fn fault_unreadable(protocol: &str, delivered: usize) {
    tracing::warn!(
        protocol,
        delivered,
        "usage is present but unreadable on a delivered response; billing the floor estimate, \
         never 0"
    );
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
