// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Response-stream translation: the concrete `StreamTranslate` and its factory, driven by the
//! relay (`exchange::reply::relay`).

use crate::codec::framework::STREAM_ABORT_DETAIL;
use crate::codec::ir::dialect::{
    line_spans, parse_sse_frame_checked, sse_data_start, write_sse_frame_bytes, SSE_DONE_FRAME,
    SSE_DONE_SENTINEL,
};
use crate::codec::ir::{IrDelta, IrStreamEvent};
use crate::codec::protocol::{find_frame_terminator, IrError};
use crate::codec::registry::{self, BedrockGeminiStream, RedactedStream, RedactedStreamError};

use super::proto_codec::{protocol_for, Protocol, SameProtoEdit, StreamFraming, ToolIdRemap};
use std::borrow::Cow;

/// The terminal error a mid-stream upstream failure records when its reader carried no signal.
const UPSTREAM_STREAM_ERROR: &str = "upstream stream error";

/// The byte order mark an SSE stream may open with (WHATWG HTML 9.2.5: one is ignored).
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Whether an object of the JSON document `data` names a member twice, at any depth: one scan for a
/// document the plane reads. Text the scan refuses (not JSON, or past its bounds) is judged by the
/// slower check, which tells a repeated name from a syntax error.
fn repeats_a_member(data: &[u8]) -> bool {
    match crate::codec::wire::scan::unique_keys(data) {
        Some(unique) => !unique,
        None => crate::codec::json::validate_unique_json(data).is_err_and(|e| e.is_data()),
    }
}

/// One frame's bytes onto `out`: a binary event-stream frame for an event-stream ingress, else SSE.
fn frame_bytes(out: &mut Vec<u8>, eventstream: bool, event_type: &str, data: &[u8]) {
    if eventstream {
        out.extend_from_slice(&crate::codec::eventstream::encode_frame(event_type, data));
    } else {
        write_sse_frame_bytes(out, event_type, data);
    }
}

/// Pure cross-protocol response-stream translator. Feed egress-protocol SSE bytes, get ingress
/// SSE bytes: `egress.reader().read_response_events` (wire to IR, stateful fan-out) composed with
/// `ingress.writer().write_response_event` (IR to wire).
pub struct StreamTranslate {
    ingress: Protocol,
    egress: Protocol,
    pub decode: crate::codec::ir::StreamDecodeState,
    pub buf: Vec<u8>,
    /// How far into `buf` we have scanned for a frame terminator; scanning only the tail keeps
    /// `feed()` linear when one large frame arrives in many small chunks.
    pub scanned: usize,
    /// A same-protocol stream relayed as it arrives: how many leading bytes of `buf` (an unfinished
    /// frame, kept to be read) the caller already has.
    forwarded_ahead: usize,
    /// The stream was abandoned after the caller was sent part of a frame that will never end.
    caller_mid_frame: bool,
    /// The SSE stream's first frame has been read: only that one may open with a byte order mark.
    past_first_frame: bool,
    /// Set once the reassembly buffer exceeds `MAX_BUF` with no complete frame: the stream is
    /// abandoned so an upstream that never emits a terminator cannot exhaust memory.
    pub aborted: bool,
    /// A raw OpenAI Chat SSE terminator seals translation and accounting for this turn.
    chat_upstream_done: bool,
    /// The first accepted Responses terminal has been decoded and accounted for.
    responses_upstream_done: bool,
    /// The far end's stream reached its own terminal (designer 1A, l6): one fact for every dialect, set by
    /// [`Self::note_source_frame`] and a Chat `[DONE]`, read by [`Self::source_ended`].
    source_ended: bool,
    /// ingress == "openai": the stream must end with `data: [DONE]\n\n`.
    emit_done: bool,
    /// egress == "bedrock": frames are binary `application/vnd.amazon.eventstream`, not SSE.
    pub egress_eventstream: bool,
    /// ingress == "bedrock": the client is an AWS SDK, so each event is packed into a binary
    /// eventstream frame (valid CRC32), not SSE.
    pub ingress_eventstream: bool,
    /// The host's monotonic reading (ns) when the first byte was fed, for a real `metrics.latencyMs`
    started_at: Option<u64>,
    /// Per-stream ingress-keyed framing state. The protocol-specific stream-shape decisions (OpenAI
    /// per-chunk identity replay and `include_usage` un-fold, Bedrock messageStop/metadata deferral
    /// and finish flush) live behind this vtable in the owning protocol's module
    /// ([`StreamFraming`]).
    framing: Box<dyn StreamFraming>,
    /// The frames one translated event became, kept across events so the buffer is reused.
    frames: crate::codec::proto_codec::Frames,
    /// A frame the framing rewrote as bytes, and its trailing frame (reused across frames).
    frame_edit: Vec<u8>,
    frame_trailing: Vec<u8>,
    /// One far-end frame's IR events, read into this list (reused across frames, emptied per read).
    frame_events: Vec<IrStreamEvent>,
    bedrock_gemini: Option<BedrockGeminiStream>,
    bedrock_redacted: Option<RedactedStream>,
    /// A terminal frame was emitted by the Bedrock-to-Anthropic redacted block translator.
    bedrock_redacted_terminal: Option<RedactedStreamError>,
    /// Cross-protocol tool-id native remap: reshapes each egress `tool_use` id (OpenAI `call_…`) to
    /// the ingress client's native shape (Anthropic `toolu_…`) so a foreign id never reaches the
    /// client.
    tool_id_remap: ToolIdRemap,
    /// The events fed to `translate_ir_event` come from an answer that already went through the
    /// ingress preparation pass, so their tool ids are in the client's shape and must not be
    /// reshaped again.
    ir_already_prepared: bool,
    /// A same-dialect whole answer re-emitted as its own stream: the far end's `id`/`created` ride
    /// through on `MessageStart`, as on the relayed stream. Never set on a live stream.
    keep_identity: bool,
    /// Input-token usage captured at `MessageStart.usage`, carried to the terminal `MessageDelta`.
    start_usage: Option<crate::codec::ir::IrUsage>,
    /// Set once a terminal `MessageStop` was emitted. Guards against a trailing `MessageDelta`
    message_stopped: bool,
    /// Same-protocol universal-translate mode (Change B step 2): ingress == egress, built via
    /// [`StreamTranslate::new_same_proto`].
    same_proto: bool,
    /// The terminal IR-derived usage (Change A "A-tap"), accumulated from the
    /// `MessageStart`/`MessageDelta`/`MessageStop` events after the Anthropic start-usage backfill,
    /// so it has the real prompt and completion counts for every protocol.
    last_usage: Option<crate::codec::ir::IrUsage>,
    /// A genuine terminal error seen mid-stream, set when a reader emits an
    /// [`crate::codec::ir::IrStreamEvent::Error`] (Anthropic `error`, OpenAI in-band `{"error":...}`,
    /// Responses `response.failed`, Bedrock `*Exception`).
    terminal_error: Option<Cow<'static, str>>,
    /// Stop writing after a local encoding failure while continuing to read upstream usage.
    encoding_failed: bool,
    /// An upstream terminal error retains its refund semantics even if encoding also fails.
    upstream_error: bool,
    /// Terminal-usage fold (see `StreamFraming::folds_terminal_usage`). Gemini may report
    /// cumulative usage after the stop reason, so also defer Chat framing for a live Gemini source.
    pending_terminal: Option<(
        crate::codec::ir::IrStopReason,
        Option<String>,
        crate::codec::ir::IrUsage,
        Option<crate::codec::ir::IrStopDetail>,
    )>,
    pending_stop: bool,
    /// IR block indices whose BlockStart was translated and BlockStop has not.
    open_blocks: std::collections::BTreeMap<usize, bool>,
    /// The open tool blocks whose call has named no arguments yet.
    tools_without_input: std::collections::BTreeSet<usize>,
    /// The model a cross-protocol stream reports when the far end names none: the name the caller
    /// sent ([`StreamTranslate::set_reported_model`]). Never set on a same-protocol stream.
    reported_model: Option<String>,
    /// Test-only: counts the SSE frames whose bridge tree was built (the one DOM parse a frame may
    /// take, [`super::proto_codec::StreamFrame::tree`]), proving the same-proto read probe elides
    /// the parse for frames with no usage or failure.
    #[cfg(test)]
    pub decode_calls: std::cell::Cell<usize>,
}

impl StreamTranslate {
    /// Build a translator for an ingress to egress pair. `None` if either protocol is unknown or
    /// ingress == egress (the caller does native passthrough).
    pub fn new(ingress: &str, egress: &str) -> Option<Self> {
        if ingress == egress {
            return None;
        }
        Self::build(ingress, egress, false)
    }

    /// Build a same-protocol universal translator (Change B step 2). Unlike [`new`] it returns `Some`
    pub fn new_same_proto(proto: &str) -> Option<Self> {
        Self::build(proto, proto, true)
    }

    /// Shared body of [`new`] and [`new_same_proto`]; `same_proto` selects the verbatim re-emit path in `feed`.
    fn build(ingress: &str, egress: &str, same_proto: bool) -> Option<Self> {
        let ingress_proto = protocol_for(ingress)?;
        let egress_proto = protocol_for(egress)?;

        let emit_done = ingress_proto
            .decl()
            .is_some_and(|d| d.emits_sse_done_terminator);
        let ingress_eventstream = ingress_proto
            .decl()
            .is_some_and(|d| d.ingress_is_eventstream);
        let egress_eventstream = egress_proto
            .decl()
            .is_some_and(|d| d.ingress_is_eventstream);

        let carries_tool_signatures = ingress_proto.writer().carries_tool_signatures();
        let framing = ingress_proto.writer().new_stream_framing();
        let bedrock_gemini =
            (ingress == "bedrock" && egress == "gemini").then(BedrockGeminiStream::default);
        let bedrock_redacted =
            (ingress == "anthropic" && egress == "bedrock").then(RedactedStream::default);
        Some(Self {
            ingress: ingress_proto,
            egress: egress_proto,
            decode: crate::codec::ir::StreamDecodeState {
                carries_tool_signatures,
                ..Default::default()
            },
            buf: Vec::new(),
            scanned: 0,
            forwarded_ahead: 0,
            caller_mid_frame: false,
            past_first_frame: false,
            aborted: false,
            chat_upstream_done: false,
            responses_upstream_done: false,
            source_ended: false,
            emit_done,
            egress_eventstream,
            ingress_eventstream,
            started_at: None,
            framing,
            frames: crate::codec::proto_codec::Frames::default(),
            frame_edit: Vec::new(),
            frame_trailing: Vec::new(),
            frame_events: Vec::new(),
            bedrock_gemini,
            bedrock_redacted,
            bedrock_redacted_terminal: None,
            tool_id_remap: ToolIdRemap::default(),

            ir_already_prepared: false,
            keep_identity: false,
            start_usage: None,
            message_stopped: false,
            same_proto,
            last_usage: None,
            terminal_error: None,
            encoding_failed: false,
            upstream_error: false,
            pending_terminal: None,
            pending_stop: false,
            open_blocks: std::collections::BTreeMap::new(),
            tools_without_input: std::collections::BTreeSet::new(),
            reported_model: None,
            #[cfg(test)]
            decode_calls: std::cell::Cell::new(0),
        })
    }

    /// The translator whose encoding accumulators are bounded by `cap`, the
    /// translation cap the plane enforces (`limits.request_body_max_bytes`).
    #[must_use]
    pub fn with_translate_cap(mut self, cap: usize) -> Self {
        self.ingress.writer().set_translate_cap(cap);
        self.decode.chat_stream_tools.cap = cap;
        if let Some(staging) = &mut self.bedrock_gemini {
            staging.cap = cap;
        }
        if let Some(staging) = &mut self.bedrock_redacted {
            staging.cap = cap;
        }
        self
    }

    /// Record whether the client opted into streaming usage (`stream_options.include_usage ==
    /// true`) and forward it to the ingress framing.
    pub fn set_client_include_usage(&mut self, include: bool) {
        self.framing.set_client_include_usage(include);
    }

    /// Forward the original ingress request body to the ingress writer for the stream's life.
    pub fn set_request_echo(&mut self, ingress_request_body: &serde_json::Value) {
        // The echo the IR kept is a tree: written once as the document the writer reads (cold: a
        // buffered answer re-emitted as a stream).
        let buf = crate::codec::proto_codec::DocBuf::new(
            crate::codec::json::legacy::to_vec(ingress_request_body).unwrap_or_default(),
        );
        if let Some(doc) = buf.doc() {
            self.ingress.writer().set_request_echo_doc(doc);
        }
    }

    /// The writer's request echo over the caller's checked document (A2 request-body read seam).
    pub fn set_request_echo_doc(
        &mut self,
        ingress_request_body: crate::codec::proto_codec::Doc<'_>,
    ) {
        self.ingress
            .writer()
            .set_request_echo_doc(ingress_request_body);
    }

    /// Hand a cross-protocol stream the model it reports when the far end names none (the name the
    /// caller sent), and forward it to the ingress writer. Fill-only: a `MessageStart` model the far
    /// end reports passes through unchanged. A no-op on a same-protocol stream, which stays
    /// byte-exact, and for an empty name.
    pub fn set_reported_model(&mut self, model: &str) {
        if self.same_proto || model.is_empty() {
            return;
        }
        self.reported_model = Some(model.to_string());
        self.ingress.writer().set_reported_model(model);
    }

    /// Hand the ingress writer the request id the caller's answer head states, so a terminal error
    /// frame names the stream's own id. Same-dialect and cross-protocol alike: the head id is the
    /// caller's id in both.
    pub fn set_stream_request_id(&mut self, id: &str) {
        self.ingress.writer().set_stream_request_id(id);
    }

    /// Translate one egress event `(event_type, payload)` into ingress wire bytes, advancing the
    /// decode state.
    fn translate_event(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        frame: super::proto_codec::StreamFrame<'_>,
        out: &mut Vec<u8>,
    ) {
        if self.egress.name_static() == super::proto_codec::PROTO_OPENAI
            && (self.encoding_failed || self.upstream_error)
        {
            self.recover_unread_stream_usage(frame, &[]);
            if let Some(error) = registry::chat_stream_error(frame) {
                self.record_upstream_error(error.provider_signal);
            }
            return;
        }
        let ingress_name = self.ingress.name_static();

        let seam = crate::codec::ir::drops::Seam {
            direction: crate::codec::ir::drops::Direction::Response,
            ingress: ingress_name,
            egress: self.egress.name_static(),
        };
        let reader = self.egress.reader();
        let staging = self.bedrock_redacted.as_mut();
        let open_blocks = &self.open_blocks;
        // The frame's events are read into the stream's reused list, then drained out of it.
        let mut events = std::mem::take(&mut self.frame_events);
        events.clear();
        let read = crate::codec::ir::drops::read_stream_frame(
            seam,
            reader,
            frame,
            &mut self.decode,
            |state| {
                if let Some(staging) = staging {
                    if staging.read(frame.event(), frame.raw(), state, open_blocks, &mut events)? {
                        return Ok(());
                    }
                    // Not staged: the reader reads the frame afresh.
                    events.clear();
                }
                reader.read_response_frame_events(host, frame, state, &mut events);
                Ok(())
            },
        );
        if let Err(error) = read {
            self.frame_events = events;
            self.recover_unread_stream_usage(frame, &[]);
            self.fail_bedrock_redacted(host, error, out);
            return;
        }
        self.recover_unread_stream_usage(frame, &events);
        if let Some(detail) = self.decode.chat_stream_tools.failure {
            self.frame_events = events;
            self.fail_chat_stream(host, detail, out);
            return;
        }
        let failed_before_frame = self.upstream_error;
        let mut saw_stop = false;
        for ev in events.drain(..) {
            let is_stop = matches!(ev, IrStreamEvent::MessageStop);
            saw_stop |= is_stop;
            if !failed_before_frame && self.upstream_error && !self.message_stopped && is_stop {
                self.message_stopped = true;
                self.emit_ir_event(host, &ev, out);
            } else {
                self.translate_ir_event(host, ingress_name, ev, out);
            }
        }
        self.frame_events = events;
        self.note_source_frame(saw_stop);
        self.capture_responses_frame(frame, saw_stop);
    }

    /// Note a far-end frame its dialect's reader closed the message on (`closed`): that dialect's own
    /// terminal (designer 1A, l6), its final report behind it: Anthropic `message_stop`, a Responses
    /// terminal, a Gemini `finishReason` or prompt block, Cohere `message-end`, the Bedrock `metadata` after
    /// `messageStop`. A dialect whose stream ends at a `[DONE]` sentinel (OpenAI Chat, whose reader closes
    /// the message at `finish_reason`, ahead of its usage chunk) ends at the sentinel only (`drain_sse`).
    fn note_source_frame(&mut self, closed: bool) {
        if closed
            && !self
                .egress
                .decl()
                .is_some_and(|d| d.emits_sse_done_terminator)
        {
            self.source_ended = true;
        }
    }

    fn finish_chat_done(&mut self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        if self.encoding_failed || self.upstream_error {
            return;
        }
        let events = registry::chat_stream_done(&mut self.decode);
        if let Some(detail) = self.decode.chat_stream_tools.failure {
            self.fail_chat_stream(host, detail, out);
            return;
        }
        for event in events {
            self.translate_ir_event(host, self.ingress.name_static(), event, out);
        }
    }

    fn fail_chat_stream(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        detail: &'static str,
        out: &mut Vec<u8>,
    ) {
        if self.encoding_failed || self.upstream_error {
            return;
        }
        self.decode.chat_stream_tools.fail(detail);
        self.fail_local_stream(host, detail, out);
    }

    /// Emit the caller's terminal failure once while keeping the upstream open for usage.
    fn fail_local_stream(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        detail: &'static str,
        out: &mut Vec<u8>,
    ) {
        self.bedrock_gemini = None;
        self.close_failed_blocks(host, out);
        self.pending_terminal = None;
        self.pending_stop = false;
        self.terminal_error = Some(Cow::Borrowed(detail));
        let error = IrError {
            class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
            provider_signal: Some(String::from(detail)),
            retry_after: None,
        };
        let exception = self
            .ingress_eventstream
            .then(|| self.ingress.writer().write_response_exception(host, &error))
            .flatten();
        if let Some((event, message)) = exception {
            out.extend_from_slice(&crate::codec::eventstream::encode_exception_frame(
                &event, &message,
            ));
        } else {
            self.emit_ir_event(host, &IrStreamEvent::Error(error), out);
        }
        self.encoding_failed = true;
    }

    fn fail_bedrock_redacted(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        error: RedactedStreamError,
        out: &mut Vec<u8>,
    ) {
        self.bedrock_redacted = None;
        let detail = error.detail();
        let err = IrError {
            class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
            provider_signal: Some(detail.to_owned()),
            retry_after: None,
        };
        if matches!(error, RedactedStreamError::Limit) {
            self.close_failed_blocks(host, out);
            self.encoding_failed = true;
            self.terminal_error = Some(Cow::Borrowed(detail));
            let mut frames = std::mem::take(&mut self.frames);
            frames.clear();
            if self.terminal_error_frame_into(host, &err, &mut frames) {
                if let Some((event, data)) = frames.iter().next() {
                    write_sse_frame_bytes(out, event, data);
                }
            }
            self.frames = frames;
        } else {
            self.translate_ir_event(
                host,
                self.ingress.name_static(),
                IrStreamEvent::Error(err),
                out,
            );
        }
        self.bedrock_redacted_terminal = Some(error);
    }

    /// Far-end wire paths this stream dropped on its way to the caller, each warned once; the host
    /// records one audit row per path at stream end.
    pub fn dropped(&self) -> &[String] {
        &self.decode.dropped
    }

    /// Run one decoded IR event through the cross-protocol pipeline (tool-id remap, identity strip,
    /// usage backfill and A-tap, framing seams, ingress writer) and append the framed bytes to
    /// `out`.
    fn translate_ir_event(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ingress_name: &'static str,
        mut ev: crate::codec::ir::IrStreamEvent,
        out: &mut Vec<u8>,
    ) {
        if !self.ir_already_prepared && !self.encoding_failed && !self.upstream_error {
            if let Err(detail) = self.tool_id_remap.remap_event(ingress_name, &mut ev) {
                self.decode.chat_stream_tools.discard();
                self.fail_local_stream(host, detail, out);
                return;
            }

            if let crate::codec::ir::IrStreamEvent::BlockDelta {
                delta: crate::codec::ir::IrDelta::SignatureDelta(sig),
                index,
            } = &mut ev
            {
                if self.open_blocks.get(index) != Some(&true) {
                    let origin = self.egress.reader().stream_signature_origin(&self.decode);
                    let writer = self.ingress.writer();
                    *sig = crate::codec::ir::sig_envelope::for_client(sig, origin, |o| {
                        writer.reads_signature_origin_as_own(o)
                    });
                }
            }
        }

        if let crate::codec::ir::IrStreamEvent::MessageStart {
            id,
            created,
            usage,
            model,
            ..
        } = &mut ev
        {
            if !self.same_proto && model.as_deref().is_none_or(str::is_empty) {
                if let Some(reported) = &self.reported_model {
                    *model = Some(reported.clone());
                }
            }
            if let Some(u) = usage {
                if !self.usage_sealed() {
                    self.start_usage = Some(u.clone());

                    self.fold_reported_usage(u);
                }
            }
            if !self.keep_identity {
                *id = None;
                *created = None;
            }
        }

        if let crate::codec::ir::IrStreamEvent::MessageDelta { usage, .. } = &mut ev {
            if !self.usage_sealed() {
                if let Some(start) = &self.start_usage {
                    backfill_from_start_usage(usage, start, self.last_usage.as_ref());
                }

                self.fold_reported_usage(usage);
                if usage.detail.openai_prompt == crate::codec::ir::OpenAiPromptReport::Sparse {
                    if let Some(settled) = &self.last_usage {
                        crate::codec::ir::cache_writes::copy_prompt_counts(usage, settled);
                    }
                }
                use crate::codec::ir::StatedTokenTotal;
                if usage.detail.stated_token_total == StatedTokenTotal::Absent {
                    if let Some(prior) = self.usage().filter(|prior| {
                        prior.detail.stated_token_total == StatedTokenTotal::Refused
                    }) {
                        usage.detail.stated_token_total = StatedTokenTotal::Refused;
                        if let Some(reason) = &prior.detail.openai_total_refusal {
                            if usage.detail.refused_counts.len() < 64
                                && !usage.detail.refused_counts.contains(reason)
                            {
                                usage.detail.refused_counts.push(reason.clone());
                            }
                            usage.detail.openai_total_refusal = Some(reason.clone());
                        }
                    }
                }
            }
        }

        if self.upstream_error || self.bedrock_redacted_terminal.is_some() {
            return;
        }

        if let crate::codec::ir::IrStreamEvent::Error(err) = &ev {
            self.bedrock_gemini = None;
            self.bedrock_redacted = None;
            self.close_failed_blocks(host, out);
            self.record_upstream_error(err.provider_signal.clone());
            self.pending_terminal = None;
            self.pending_stop = false;
        }

        if self.ingress_eventstream {
            if self.encoding_failed {
                return;
            }
            if let crate::codec::ir::IrStreamEvent::Error(err) = &ev {
                if let Some((exc_name, message)) =
                    self.ingress.writer().write_response_exception(host, err)
                {
                    out.extend_from_slice(&crate::codec::eventstream::encode_exception_frame(
                        &exc_name, &message,
                    ));
                    return;
                }
            }
        }

        let close_gemini_tool = if let Some(staging) = &mut self.bedrock_gemini {
            ev = match staging.stage(ev) {
                Ok(Some(event)) => event,
                Ok(None) => return,
                Err(()) => {
                    self.bedrock_gemini = None;
                    self.encoding_failed = true;
                    let detail = "Bedrock response stream staging limit exceeded";
                    self.terminal_error = Some(Cow::Borrowed(detail));
                    if let Some(name) = self.framing.abort_exception_type() {
                        out.extend_from_slice(&crate::codec::eventstream::encode_exception_frame(
                            name, detail,
                        ));
                    }
                    return;
                }
            };
            // For a Gemini functionCall, one delta contains the entire argument object.
            // Close an unstaged tool before any subsequent block is written.
            match &ev {
                IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::InputJsonDelta(_),
                } => Some(*index),
                _ => None,
            }
        } else {
            None
        };

        // Responses publishes annotations on the finalized output_text part. A Gemini source
        // may still revise citations for earlier text after other blocks or its finish reason.
        let late_text_citations = self.egress.name_static() == super::proto_codec::PROTO_GEMINI
            && ingress_name == super::proto_codec::PROTO_RESPONSES
            && !self.ir_already_prepared;
        if late_text_citations {
            if let IrStreamEvent::BlockStop { index } = &ev {
                if self.ingress.writer().defer_text_stop_for_citations(*index) {
                    return;
                }
            }
        }

        if matches!(
            ev,
            crate::codec::ir::IrStreamEvent::MessageDelta {
                stop_reason: Some(_),
                ..
            } | crate::codec::ir::IrStreamEvent::MessageStop
        ) && !late_text_citations
        {
            self.close_open_blocks(host, out);
        }

        if self.framing.folds_terminal_usage()
            || (!self.ir_already_prepared
                && self.egress.name_static() == super::proto_codec::PROTO_GEMINI)
        {
            match &ev {
                crate::codec::ir::IrStreamEvent::MessageDelta {
                    stop_reason: Some(reason),
                    usage,
                    stop_sequence,
                    stop_detail,
                } => {
                    if !self.usage_sealed() {
                        match self.pending_terminal.as_mut() {
                            Some((_, _, acc, _)) => merge_trailing_usage(acc, usage),
                            None => {
                                self.pending_terminal = Some((
                                    *reason,
                                    stop_sequence.clone(),
                                    usage.clone(),
                                    stop_detail.clone(),
                                ))
                            }
                        }
                    }
                    return;
                }
                crate::codec::ir::IrStreamEvent::MessageStop if self.pending_terminal.is_some() => {
                    self.pending_stop = true;
                    return;
                }
                crate::codec::ir::IrStreamEvent::MessageDelta {
                    stop_reason: None,
                    usage,
                    ..
                } if self.pending_terminal.is_some() => {
                    if !self.usage_sealed() {
                        if let Some((_, _, acc, _)) = self.pending_terminal.as_mut() {
                            merge_trailing_usage(acc, usage);
                        }
                    }
                    return;
                }
                _ => {}
            }
        }
        if let crate::codec::ir::IrStreamEvent::MessageDelta { stop_reason, .. } = &ev {
            // Cohere turns a reasonless delta into a terminal event. Its final delta
            // carries the cumulative Chat counts.
            let defer_chat_usage = self.egress.name_static() == super::proto_codec::PROTO_OPENAI
                && stop_reason.is_none()
                && ingress_name == super::proto_codec::PROTO_COHERE;
            if defer_chat_usage
                || self.message_stopped
                || !self.framing.emit_message_delta(stop_reason.is_some())
            {
                return;
            }
        }
        if matches!(ev, crate::codec::ir::IrStreamEvent::MessageStop) {
            self.message_stopped = true;
        }

        if let Some(max_per_event) = self.ingress.decl().and_then(|d| d.max_citations_per_delta) {
            if let crate::codec::ir::IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::CitationsDelta(citations),
            } = &ev
            {
                if citations.len() > max_per_event {
                    for chunk in citations.chunks(max_per_event) {
                        let single = crate::codec::ir::IrStreamEvent::BlockDelta {
                            index: *index,
                            delta: crate::codec::ir::IrDelta::CitationsDelta(chunk.to_vec()),
                        };
                        self.emit_ir_event(host, &single, out);
                    }
                    return;
                }
            }
        }

        let is_message_start = matches!(ev, crate::codec::ir::IrStreamEvent::MessageStart { .. });
        self.emit_ir_event(host, &ev, out);
        if let Some(index) = close_gemini_tool {
            self.emit_ir_event(host, &IrStreamEvent::BlockStop { index }, out);
        }

        if is_message_start && !self.encoding_failed {
            if let Some(frame) = self
                .ingress
                .decl()
                .and_then(|d| d.frame_after_message_start)
            {
                out.extend_from_slice(frame);
            }
        }
    }

    /// Re-emit a buffered (non-stream) 2xx as the ingress dialect's native stream, for a client that
    /// asked to stream when the upstream answered with one JSON body its stream decoder cannot parse.
    pub fn synthesize_from_response(
        host: &dyn crate::codec::cells::CodecHost,
        ingress: &str,
        ir: &crate::codec::ir::IrResponse,
        translate_cap: usize,
    ) -> Option<Vec<u8>> {
        Self::synthesize(host, ingress, ir, translate_cap, false)
    }

    /// Re-emit a same-dialect whole answer as its own stream: the far end's id/created ride through,
    /// as on the relayed stream.
    pub fn resynthesize_own_answer(
        host: &dyn crate::codec::cells::CodecHost,
        ingress: &str,
        ir: &crate::codec::ir::IrResponse,
        translate_cap: usize,
    ) -> Option<Vec<u8>> {
        Self::synthesize(host, ingress, ir, translate_cap, true)
    }

    /// Shared body of [`Self::synthesize_from_response`] and [`Self::resynthesize_own_answer`].
    fn synthesize(
        host: &dyn crate::codec::cells::CodecHost,
        ingress: &str,
        ir: &crate::codec::ir::IrResponse,
        translate_cap: usize,
        keep_identity: bool,
    ) -> Option<Vec<u8>> {
        let mut st = Self::build(ingress, ingress, false)?.with_translate_cap(translate_cap);
        if st.ingress_eventstream {
            return None;
        }

        if let Some(request) = ir.request_echo.as_ref() {
            st.set_request_echo(request);
            st.set_client_include_usage(
                request
                    .pointer("/stream_options/include_usage")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            );
        }

        st.ir_already_prepared = true;
        st.keep_identity = keep_identity;
        let (events, origins) =
            response_to_ir_events_with_origins(ir, st.decode.carries_tool_signatures);
        st.decode.block_origins = origins;
        let ingress_name = st.ingress.name_static();
        let mut out: Vec<u8> = Vec::new();
        for ev in events {
            st.translate_ir_event(host, ingress_name, ev, &mut out);
        }
        out.extend_from_slice(&st.finish(host));
        Some(out)
    }

    /// True once the egress dialect has emitted its own final wire terminal and no later frame
    /// may alter settled billing usage. Gemini may send trailing usage after `finishReason`,
    /// and OpenAI Chat settles on `[DONE]` (`chat_upstream_done`).
    fn usage_sealed(&self) -> bool {
        self.source_ended
            && !matches!(
                self.egress.name_static(),
                super::proto_codec::PROTO_GEMINI | super::proto_codec::PROTO_OPENAI
            )
    }

    /// Fold a far-end-reported usage into `last_usage`, the billing source: the one per-field
    /// non-zero/`Some`-wins merge (shared with the terminal-usage fold), so the cross- and
    /// same-protocol A-taps cannot drift and the detail buckets ride along.
    fn fold_reported_usage(&mut self, reported: &crate::codec::ir::IrUsage) {
        if self.decode.gemini_usage.latest().is_some() || self.usage_sealed() {
            return;
        }
        let acc = self
            .last_usage
            .get_or_insert_with(crate::codec::ir::IrUsage::default);
        merge_trailing_usage(acc, reported);
    }

    /// Recover accounting only when the content reader could not carry a report. A normal
    /// usage-bearing IR event keeps its existing read, warning, backfill and writer path.
    fn recover_unread_stream_usage(
        &mut self,
        frame: super::proto_codec::StreamFrame<'_>,
        events: &[crate::codec::ir::IrStreamEvent],
    ) {
        if self.usage_sealed()
            || events.iter().any(|event| {
                matches!(
                    event,
                    crate::codec::ir::IrStreamEvent::MessageStart { usage: Some(_), .. }
                        | crate::codec::ir::IrStreamEvent::MessageDelta { .. }
                )
            })
        {
            return;
        }
        match self.egress.reader().recover_frame_usage(frame) {
            Some(super::proto_codec::ReportedStreamUsage::Start(usage)) => {
                self.start_usage = Some(usage.clone());
                self.fold_reported_usage(&usage);
            }
            Some(super::proto_codec::ReportedStreamUsage::Trailing(mut usage)) => {
                if let Some(start) = &self.start_usage {
                    backfill_from_start_usage(&mut usage, start, self.last_usage.as_ref());
                }
                self.fold_reported_usage(&usage);
            }
            None => {}
        }
    }

    // Account for the complete accepted terminal frame before sealing its source.
    fn capture_responses_frame(
        &mut self,
        frame: super::proto_codec::StreamFrame<'_>,
        saw_stop: bool,
    ) {
        if registry::has_terminal_usage_snapshot(self.egress.name_static()) {
            registry::capture_tool_usage(
                self.egress.name_static(),
                frame,
                saw_stop,
                &mut self.decode,
                &mut self.last_usage,
            );
            self.responses_upstream_done |= saw_stop;
        }
    }

    /// Same-protocol usage side-channel (Change B step 2): runs only the egress reader and the
    /// start-usage/backfill/`last_usage` accumulation of `translate_event`, with no remap, identity
    /// strip, writer or reframe, since the original bytes re-emit verbatim.
    fn extract_usage_only(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        frame: super::proto_codec::StreamFrame<'_>,
    ) {
        if self.egress.name_static() == super::proto_codec::PROTO_OPENAI {
            if let Some(error) = registry::chat_stream_error(frame) {
                self.record_upstream_error(error.provider_signal);
            }
            if let Some(usage) = registry::chat_stream_usage(frame) {
                self.fold_reported_usage(&usage);
            }
            return;
        }
        if self.egress.name_static() == super::proto_codec::PROTO_GEMINI {
            if let Some(error) =
                registry::observe_stream_frame_usage(frame, &mut self.decode.gemini_usage)
            {
                self.record_upstream_error(error.provider_signal);
            }
            // Gemini's own terminal, read by the same rule its translated reader closes the message on.
            self.note_source_frame(self.decode.gemini_usage.ended());
            return;
        }
        // The frame's events are read into the stream's reused list, then drained out of it.
        let mut events = std::mem::take(&mut self.frame_events);
        events.clear();
        self.egress
            .reader()
            .read_response_frame_events(host, frame, &mut self.decode, &mut events);
        self.recover_unread_stream_usage(frame, &events);
        let mut saw_stop = false;
        for ev in events.drain(..) {
            saw_stop |= matches!(ev, IrStreamEvent::MessageStop);
            if let crate::codec::ir::IrStreamEvent::MessageStart { usage: Some(u), .. } = &ev {
                if !self.usage_sealed() {
                    self.start_usage = Some(u.clone());
                    self.fold_reported_usage(u);
                }
            }

            if let crate::codec::ir::IrStreamEvent::Error(err) = &ev {
                self.record_upstream_error(err.provider_signal.clone());
            }
            if let crate::codec::ir::IrStreamEvent::MessageDelta { usage, .. } = &ev {
                if !self.usage_sealed() {
                    let mut trailing = usage.clone();
                    if let Some(start) = &self.start_usage {
                        backfill_from_start_usage(&mut trailing, start, self.last_usage.as_ref());
                    }
                    self.fold_reported_usage(&trailing);
                }
            }
        }
        self.frame_events = events;
        self.note_source_frame(saw_stop);
        self.capture_responses_frame(frame, saw_stop);
    }

    /// A same-protocol frame its view refused, relayed verbatim all the same: when only its nesting
    /// was past the bound, read it again with the containers past the bound as `null`
    /// ([`crate::codec::json::prune_past_depth`]), so its usage and terminal are accounted for by the
    /// dialect's own reader, wherever in the frame that dialect reports them. A frame that is not
    /// well formed reports nothing, as before.
    #[cold]
    #[inline(never)]
    fn recover_deep_frame_usage(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        event_type: &str,
        data: &str,
    ) {
        // The deepest nesting each view reads: an event-stream payload's parser stops one short.
        let bound = crate::codec::json::MAX_JSON_DEPTH;
        let keep = bound - usize::from(self.egress_eventstream);
        let Some(mut pruned) = crate::codec::json::prune_past_depth(data, keep) else {
            return;
        };
        let egress = self.egress.name_static();
        // The duplicate-key check could not read the whole frame either.
        let unambiguous = !registry::requires_unique_json(egress)
            || crate::codec::json::validate_unique_json(pruned.as_bytes()).is_ok();
        if unambiguous {
            let tree = super::proto_codec::TreeCell::new();
            let view = if self.egress_eventstream {
                super::proto_codec::StreamFrame::eventstream(event_type, pruned.as_bytes(), &tree)
            } else {
                super::proto_codec::StreamFrame::sse(egress, event_type, &pruned, &tree)
            };
            if let Some(view) = view {
                self.extract_usage_only(host, view);
            }
        }
        crate::codec::wire::stage::wipe_string(&mut pruned);
    }

    /// Test-only: count the frame whose bridge tree `tree` holds, when a consumer built it.
    #[cfg(test)]
    fn count_tree_build(&self, tree: &super::proto_codec::TreeCell) {
        if tree.get().is_some() {
            self.decode_calls.set(self.decode_calls.get() + 1);
        }
    }

    fn record_upstream_error(&mut self, signal: Option<String>) {
        self.upstream_error = true;
        self.terminal_error = Some(signal.map_or(Cow::Borrowed(UPSTREAM_STREAM_ERROR), Cow::Owned));
    }

    /// Write one IR event through the ingress writer and append its framed bytes to `out`. Branches
    /// only on transport (binary frame vs SSE); every protocol-specific per-frame decision (a native
    /// usage frame's real latency, per-chunk SSE identity) goes through the [`StreamFraming`] vtable.
    fn emit_ir_event(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &crate::codec::ir::IrStreamEvent,
        out: &mut Vec<u8>,
    ) {
        if self.encoding_failed {
            return;
        }

        match ev {
            crate::codec::ir::IrStreamEvent::BlockStart { index, block, .. } => {
                let tool = matches!(block, crate::codec::ir::IrBlockMeta::ToolUse { .. });
                self.open_blocks.insert(*index, tool);
                if tool {
                    self.tools_without_input.insert(*index);
                }
            }
            crate::codec::ir::IrStreamEvent::BlockDelta {
                index,
                delta: crate::codec::ir::IrDelta::InputJsonDelta(text),
            } if text.bytes().any(|byte| !byte.is_ascii_whitespace()) => {
                self.tools_without_input.remove(index);
            }
            crate::codec::ir::IrStreamEvent::BlockStop { index } => {
                // A call that named no arguments takes none: its input is the empty object, never
                // text a client cannot parse. An event-stream client reads a call with no input
                // delta as that object itself.
                if self.tools_without_input.remove(index) && !self.ingress_eventstream {
                    self.emit_ir_event(
                        host,
                        &crate::codec::ir::IrStreamEvent::BlockDelta {
                            index: *index,
                            delta: crate::codec::ir::IrDelta::InputJsonDelta(String::from("{}")),
                        },
                        out,
                    );
                    if self.encoding_failed {
                        return;
                    }
                }
                self.open_blocks.remove(index);
            }
            _ => {}
        }

        // A plain text delta the ingress frames by hand: its one chunk, with no drop to note.
        if let crate::codec::ir::IrStreamEvent::BlockDelta {
            index,
            delta: crate::codec::ir::IrDelta::TextDelta(text),
        } = ev
        {
            if !self.ingress_eventstream {
                let writer = self.ingress.writer();
                if writer.write_text_delta_sse(*index, text, out) {
                    return;
                }
                if let Some(key) = writer.stream_text_delta_key(*index) {
                    if self.framing.write_text_chunk(key, text, out) {
                        return;
                    }
                }
            }
        }

        let origin = match ev {
            crate::codec::ir::IrStreamEvent::BlockStart { index, .. }
            | crate::codec::ir::IrStreamEvent::BlockDelta { index, .. }
            | crate::codec::ir::IrStreamEvent::BlockStop { index } => {
                self.decode.block_origins.get(index).cloned()
            }
            _ => None,
        };
        // Every stream takes the writer's bytes into the frame buffer it keeps; the framing edits
        // each frame's bytes (`edit_frame_bytes`).
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        let write =
            |writer: &dyn crate::codec::proto_codec::ProtocolWriter,
             frames: &mut crate::codec::proto_codec::Frames|
             -> Result<(), IrError> { writer.write_response_frames(host, ev, frames) };
        let encoded = if self.ingress.name_static() == self.egress.name_static() {
            crate::codec::ir::drops::with_block_origin(origin.as_ref(), || {
                write(self.ingress.writer(), &mut frames)
            })
        } else {
            let mut dropped = std::mem::take(&mut self.decode.dropped);
            let seam = crate::codec::ir::drops::Seam {
                direction: crate::codec::ir::drops::Direction::Response,
                ingress: self.ingress.name_static(),
                egress: self.egress.name_static(),
            };
            let encoded = crate::codec::ir::drops::scope_more(seam, &mut dropped, || {
                crate::codec::ir::drops::with_block_origin(origin.as_ref(), || {
                    write(self.ingress.writer(), &mut frames)
                })
            });
            self.decode.dropped = dropped;
            encoded
        };
        if let Err(error) = encoded {
            self.bedrock_redacted = None;
            frames.clear();
            let native = self
                .ingress
                .writer()
                .encoding_error_frame_into(host, &error, &mut frames);
            self.encoding_failed = true;
            if self.terminal_error.is_none() {
                self.terminal_error = error.provider_signal.map(Cow::Owned);
            }

            if native {
                for (kind, frame) in frames.iter() {
                    write_sse_frame_bytes(out, kind, frame);
                }
                self.frames = frames;
                return;
            }
            out.extend_from_slice(b"event: error\ndata: ");
            if let crate::codec::ir::IrStreamEvent::Error(original) = ev {
                self.ingress.writer().write_error_into(
                    host,
                    500,
                    "server_error",
                    original
                        .provider_signal
                        .as_deref()
                        .unwrap_or(UPSTREAM_STREAM_ERROR),
                    out,
                );
            } else {
                self.ingress.writer().encoding_failure_into(host, out);
            }
            out.extend_from_slice(b"\n\n");
            self.frames = frames;
            return;
        }
        let produced = !frames.is_empty();
        // One clock read per translated event: every frame it fans out to carries the same latency.
        let elapsed_ms = if self.ingress_eventstream && produced {
            self.started_at
                .zip(host.monotonic_ns())
                .map(|(start, now)| now.saturating_sub(start) / 1_000_000)
        } else {
            None
        };
        let mut edited = std::mem::take(&mut self.frame_edit);
        let mut trailing = std::mem::take(&mut self.frame_trailing);
        for (out_et, written) in frames.iter() {
            edited.clear();
            trailing.clear();
            let data = if self.framing.edit_frame_bytes(
                out_et,
                written,
                elapsed_ms,
                &mut edited,
                &mut trailing,
            ) {
                edited.as_slice()
            } else {
                written
            };
            frame_bytes(out, self.ingress_eventstream, out_et, data);
            if !trailing.is_empty() {
                frame_bytes(out, self.ingress_eventstream, out_et, &trailing);
            }
        }
        self.frame_edit = edited;
        self.frame_trailing = trailing;
        self.frames = frames;
    }

    /// Close every block awaiting a stop. `mem::take` first so re-entrant `emit_ir_event` calls
    /// cannot re-insert (idempotent).
    fn close_open_blocks(&mut self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        for (index, _) in std::mem::take(&mut self.open_blocks) {
            self.emit_ir_event(
                host,
                &crate::codec::ir::IrStreamEvent::BlockStop { index },
                out,
            );
        }
    }

    /// Close already-visible non-tool blocks on an upstream failure. Stopping a deferred tool
    /// can emit a runnable call, so discard those entries instead of completing them.
    fn close_failed_blocks(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        out: &mut Vec<u8>,
    ) {
        self.tools_without_input.clear();
        for (index, tool) in std::mem::take(&mut self.open_blocks) {
            if !tool {
                self.emit_ir_event(
                    host,
                    &crate::codec::ir::IrStreamEvent::BlockStop { index },
                    out,
                );
            }
        }
    }

    /// Write the blocks held back for a Bedrock caller of a Gemini stream, and return the stop
    /// reason held with them. A stream cut short (`cut`) keeps its calls back: only its text and
    /// reasoning reach the caller, never a call that could be run.
    fn flush_staged_blocks(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        cut: bool,
        out: &mut Vec<u8>,
    ) -> Option<crate::codec::ir::IrStopReason> {
        let (first_index, blocks, stop_reason) = self.bedrock_gemini.take()?.finish();
        for (slot, block) in blocks.into_iter().enumerate() {
            let index = first_index + slot;
            if let Some((block, refusal)) = block.start {
                if cut && matches!(block, crate::codec::ir::IrBlockMeta::ToolUse { .. }) {
                    continue;
                }
                self.emit_ir_event(
                    host,
                    &IrStreamEvent::BlockStart {
                        index,
                        block,
                        refusal,
                    },
                    out,
                );
            }
            for delta in block.deltas {
                self.emit_ir_event(host, &IrStreamEvent::BlockDelta { index, delta }, out);
            }
            self.emit_ir_event(host, &IrStreamEvent::BlockStop { index }, out);
        }
        stop_reason
    }

    /// Hard cap on the reassembly buffer, so an upstream that never emits a frame terminator cannot
    /// exhaust memory.
    pub const MAX_BUF: usize = crate::codec::eventstream::MAX_FRAME_BYTES;

    /// Feed a chunk of egress SSE bytes; return translated ingress bytes for the complete frames now
    /// available (empty for a partial frame).
    #[cfg(test)]
    pub fn feed(&mut self, host: &dyn crate::codec::cells::CodecHost, chunk: &[u8]) -> Vec<u8> {
        self.feed_borrowed(host, chunk).into_owned()
    }

    /// [`Self::feed`], borrowing where it can: a same-protocol SSE piece on a frame boundary
    /// (nothing buffered) needing no edit is answered as `chunk[..consumed]` with no copy; only an
    /// unterminated tail is copied into the reassembly buffer.
    pub fn feed_borrowed<'a>(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        chunk: &'a [u8],
    ) -> Cow<'a, [u8]> {
        if self.aborted || (self.chat_upstream_done && !self.same_proto) {
            return Cow::Borrowed(&[]);
        }

        if self.responses_upstream_done {
            return Cow::Borrowed(if self.same_proto { chunk } else { &[] });
        }
        if self.started_at.is_none() && self.ingress_eventstream {
            self.started_at = host.monotonic_ns();
        }
        // SAME PROTOCOL, SAME BYTES: a same-protocol stream whose framing edits no frame hands the
        // caller each piece the far end sent, as it arrives (a piece boundary inside a frame too).
        // Its frames are still reassembled on the side, so usage and a terminal failure are read as
        // before; `forwarded_ahead` counts the unfinished frame's bytes the caller already has.
        let relays_pieces = self.same_proto && !self.framing.same_proto_edits();
        let ahead = std::mem::take(&mut self.forwarded_ahead);
        if self.egress_eventstream {
            let retained = self.buf.len();
            let (framed, valid) = self.feed_eventstream(host, chunk, !relays_pieces);
            if !relays_pieces {
                return Cow::Owned(framed);
            }
            if self.aborted {
                // A malformed frame: only the valid frames this piece completed reach the caller, less
                // the part of them it already has; never the malformed remainder.
                self.caller_mid_frame = ahead > valid;
                let end = valid.saturating_sub(retained);
                let start = ahead.saturating_sub(retained).min(end);
                return Cow::Borrowed(chunk.get(start..end).unwrap_or_default());
            }
            self.forwarded_ahead = self.buf.len();
            return Cow::Borrowed(chunk);
        }

        let mut buf = std::mem::take(&mut self.buf);
        let fresh = buf.is_empty();
        let (consumed, edited) = if fresh {
            self.drain_sse(host, chunk, false)
        } else {
            buf.extend_from_slice(chunk);
            self.drain_sse(host, &buf, false)
        };
        let out = match edited {
            Some(out) => Cow::Owned(out),
            None if relays_pieces && !self.aborted => Cow::Borrowed(chunk),
            None if fresh => Cow::Borrowed(&chunk[..consumed]),
            // An abort while relaying pieces: the frames read up to it, less what the caller has.
            None if relays_pieces => Cow::Owned(
                buf.get(ahead..consumed)
                    .map(<[u8]>::to_vec)
                    .unwrap_or_default(),
            ),
            None => Cow::Owned(buf[..consumed].to_vec()),
        };

        if self.aborted {
            crate::codec::wire::stage::wipe_vec(&mut buf);
            return out;
        }
        if fresh {
            buf.extend_from_slice(&chunk[consumed..]);
        } else {
            buf.drain(..consumed);
        }
        self.scanned = buf.len();
        self.buf = buf;
        if self.buf.len() > Self::MAX_BUF {
            self.abort();
            // The piece is relayed all the same: the caller holds the start of the oversized frame.
            self.caller_mid_frame = relays_pieces;
        }
        if relays_pieces {
            self.forwarded_ahead = self.buf.len();
        }
        out
    }

    /// Whether the caller was last sent part of a frame: what is written to it next must first end
    /// that frame, and cannot in a binary framing.
    pub(crate) fn caller_mid_frame(&self) -> bool {
        self.caller_mid_frame || self.forwarded_ahead > 0
    }

    /// Egress is binary AWS event-stream framing (Bedrock ConverseStream). The event name is in the
    /// `:event-type` header, not the payload; the Bedrock reader keys off a `type` field, so the
    /// header is folded into the payload. Returns the bytes for the caller (a same-protocol stream's
    /// complete frames only when `copy_frames`) and the length of the valid frames drained.
    fn feed_eventstream(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        chunk: &[u8],
        copy_frames: bool,
    ) -> (Vec<u8>, usize) {
        self.buf.extend_from_slice(chunk);
        let mut out: Vec<u8> = Vec::new();

        // Taken out while its frames are read where they lie: put back, less those frames, below.
        let mut buf = std::mem::take(&mut self.buf);
        let mut frames = crate::codec::eventstream::FrameReader::new(&buf);
        for frame in frames.by_ref() {
            let crate::codec::eventstream::FrameView {
                event_type,
                payload,
                error,
            } = frame;
            if self.bedrock_redacted_terminal.is_some()
                && event_type != registry::BEDROCK_METADATA_EVENT
            {
                continue;
            }
            if let Some(error) = error {
                // TODO(cold): an AWS error frame with no code or message still names its failure.
                let err = IrError {
                    class: self.egress.reader().framed_error_class(&event_type),
                    provider_signal: error
                        .message
                        .or(error.code)
                        .or_else(|| Some("AWS event-stream error".to_string())),
                    retry_after: None,
                };
                if self.same_proto {
                    self.upstream_error = true;
                    self.terminal_error = err.provider_signal.map(Cow::Owned);
                } else {
                    self.translate_ir_event(
                        host,
                        self.ingress.name_static(),
                        crate::codec::ir::IrStreamEvent::Error(err),
                        &mut out,
                    );
                }
                continue;
            }

            if !self.egress.reader().reads_eventstream_event(&event_type) {
                if !self.same_proto {
                    let seam = crate::codec::ir::drops::Seam {
                        direction: crate::codec::ir::drops::Direction::Response,
                        ingress: self.ingress.name_static(),
                        egress: self.egress.name_static(),
                    };
                    // The header alone names this loss; future payloads need not be JSON.
                    crate::codec::ir::drops::scope_more(seam, &mut self.decode.dropped, || {
                        crate::codec::ir::drops::note(crate::codec::ir::drops::Dropped::new(
                            event_type.into_owned(),
                            &crate::codec::ir::diagnostics::IR_DROP_UNMODELED_KEYS,
                            crate::codec::ir::drops::UNMAPPED_ANSWER_MEMBER,
                        ));
                    });
                }
                continue;
            }
            if self.same_proto && !self.egress.reader().same_proto_reads(&event_type, payload) {
                continue;
            }
            // The payload's view: refused exactly where its tree parse refused; the tree (the
            // `:event-type` header folded in as `type`) is built only for a consumer that bridges.
            let tree = super::proto_codec::TreeCell::new();
            let Some(frame) =
                super::proto_codec::StreamFrame::eventstream(&event_type, payload, &tree)
            else {
                if !self.same_proto {
                    self.abort();
                    break;
                }
                if let Ok(data) = std::str::from_utf8(payload) {
                    self.recover_deep_frame_usage(host, &event_type, data);
                }
                continue;
            };
            if self.same_proto {
                self.extract_usage_only(host, frame);
            } else {
                self.translate_event(host, frame, &mut out);
            }
        }

        let (status, consumed) = (frames.status(), frames.consumed());
        if self.same_proto && copy_frames {
            out.extend_from_slice(&buf[..consumed]);
        }
        if status == crate::codec::eventstream::DrainStatus::MalformedPrelude {
            self.abort();
        }
        if self.aborted {
            crate::codec::wire::stage::wipe_vec(&mut buf);
            return (out, consumed);
        }
        buf.drain(..consumed);
        self.buf = buf;
        if self.buf.len() > Self::MAX_BUF {
            self.abort();
        }
        (out, consumed)
    }

    /// Drain every complete blank-line-delimited SSE frame of `src` (the buffer, or a piece on a
    /// frame boundary).
    fn drain_sse(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        src: &[u8],
        eof: bool,
    ) -> (usize, Option<Vec<u8>>) {
        let is_chat = self.egress.name_static() == super::proto_codec::PROTO_OPENAI;
        let is_responses = self.egress.name_static() == super::proto_codec::PROTO_RESPONSES;
        let mut consumed = 0usize;
        let mut out: Vec<u8> = Vec::new();

        let mut emit_from = 0usize;
        let mut edited = !self.same_proto;
        loop {
            if self.responses_upstream_done {
                consumed = src.len();
                break;
            }
            let search_from = self.scanned.saturating_sub(3).max(consumed).min(src.len());
            let end = match find_frame_terminator(&src[search_from..]) {
                Some((rel, len)) => search_from + rel + len,
                None if eof
                    && crate::codec::dialect::sse_ends_in_final_blank_cr(&src[consumed..]) =>
                {
                    src.len()
                }
                None => break,
            };
            let frame_start = consumed;
            if !self.same_proto && out.capacity() == 0 {
                // One allocation for the piece's translated frames, sized for an event's usual
                // growth across dialects, rather than a doubling per frame.
                out.reserve(
                    (src.len() - frame_start)
                        .saturating_mul(2)
                        .saturating_add(64),
                );
            }
            let frame = &src[frame_start..end];
            consumed = end;
            self.scanned = end;
            // The stream may open with one byte order mark, which belongs to no field.
            let first = !std::mem::replace(&mut self.past_first_frame, true);
            let fields = if first {
                frame.strip_prefix(UTF8_BOM).unwrap_or(frame)
            } else {
                frame
            };
            let (event_type, data) = match parse_sse_frame_checked(fields) {
                Ok(Some(frame)) => frame,
                Err(_) if is_chat && !self.same_proto => {
                    self.fail_chat_stream(host, STREAM_ABORT_DETAIL, &mut out);
                    continue;
                }
                Err(_) if !self.same_proto => {
                    self.abort();
                    break;
                }
                Ok(None) | Err(_) => continue,
            };
            if data == SSE_DONE_SENTINEL {
                if is_chat {
                    self.chat_upstream_done = true;
                    self.source_ended = true;
                    if !self.same_proto {
                        self.finish_chat_done(host, &mut out);
                        consumed = src.len();
                        break;
                    }
                }
                continue;
            }
            if data.is_empty() {
                continue;
            }
            let event_type = if is_responses {
                registry::responses_stream_event_name(event_type, &data)
            } else {
                event_type.map(Cow::Borrowed)
            };
            let event_type = event_type.as_deref().unwrap_or_default();
            if registry::requires_unique_json(self.egress.name_static())
                && repeats_a_member(data.as_bytes())
            {
                // Never let a later duplicate value turn ambiguous usage into a measured count. Only a
                // duplicate key (a data error) is ambiguous: a frame that is not JSON at all is relayed
                // verbatim on a same-protocol stream and aborts a translated one at its own parse.
                self.abort();
                break;
            }
            // The frame's view: refused exactly where its tree parse refused (one scan, no tree);
            // the tree (`prepare_stream_event` applied) is built once, only if a consumer bridges.
            let tree = super::proto_codec::TreeCell::new();
            if !self.same_proto {
                let Some(view) = super::proto_codec::StreamFrame::sse(
                    self.egress.name_static(),
                    event_type,
                    &data,
                    &tree,
                ) else {
                    if self.egress.name_static() == super::proto_codec::PROTO_OPENAI {
                        self.fail_chat_stream(host, STREAM_ABORT_DETAIL, &mut out);
                        continue;
                    }
                    self.abort();
                    break;
                };
                self.translate_event(host, view, &mut out);
                #[cfg(test)]
                self.count_tree_build(&tree);
                continue;
            }
            self.ingress
                .writer()
                .observe_relayed_frame(event_type, &data);
            let reads = !self.chat_upstream_done
                && self
                    .egress
                    .reader()
                    .same_proto_reads(event_type, data.as_bytes());
            if reads {
                let Some(view) = super::proto_codec::StreamFrame::sse(
                    self.egress.name_static(),
                    event_type,
                    &data,
                    &tree,
                ) else {
                    // Relayed all the same, so the usage it reports is still owed.
                    self.recover_deep_frame_usage(host, event_type, &data);
                    continue;
                };
                self.extract_usage_only(host, view);
                #[cfg(test)]
                self.count_tree_build(&tree);
            }

            let edit = self.framing.same_proto_edit(data.as_bytes());
            // A frame not read above is checked before it is edited: one scan of its bytes, which
            // allocates nothing. Every chunk of an opted-out caller's stream comes through here.
            if edit == SameProtoEdit::Keep
                || (!reads && crate::codec::wire::document(data.as_bytes()).is_err())
            {
                continue;
            }
            if !edited {
                // One allocation for the piece's edited frames: an edit only ever removes bytes.
                out.reserve(src.len() - emit_from);
            }
            edited = true;
            out.extend_from_slice(&src[emit_from..frame_start]);
            if edit == SameProtoEdit::StripUsage {
                out.extend_from_slice(&frame[..frame.len() - fields.len()]);
                rewrite_frame_strip_usage(&mut out, fields, &data);
            }
            emit_from = end;
        }
        if self.same_proto && edited {
            out.extend_from_slice(&src[emit_from..consumed]);
        }
        (consumed, edited.then_some(out))
    }

    /// True once this translator abandoned its stream (reassembly buffer past [`Self::MAX_BUF`] with
    /// no terminator, a malformed egress event-stream prelude, or invalid translated JSON), so the happy-path terminal events
    /// were never produced and further `feed`s are no-ops.
    pub fn aborted(&self) -> bool {
        self.aborted
    }

    /// Usage reported by the far end so far. Gemini's raw-field snapshot supersedes the generic
    /// IR-event fold, which cannot distinguish absent fields from corrected counts or refusals.
    pub fn usage(&self) -> Option<&crate::codec::ir::IrUsage> {
        self.decode
            .gemini_usage
            .latest()
            .or(self.last_usage.as_ref())
    }

    /// The Responses decoder accepted and accounted for a terminal event.
    pub(crate) fn responses_source_ended(&self) -> bool {
        self.responses_upstream_done
    }

    /// The far end's stream reached its own terminal (designer 1A, l6): one fact for every dialect, same
    /// dialect or translated: an OpenAI Chat `[DONE]`, else the far-end frame its dialect's reader closes
    /// the message on ([`Self::note_source_frame`]). Its final usage report, if any, is behind it, so a
    /// transport cut after it cut nothing the money reads; a stream that ended before it was interrupted.
    pub(crate) fn source_ended(&self) -> bool {
        self.source_ended
    }

    /// The terminal stream error message, or `None` for a clean stream (Change A). The
    /// `FirstByteBody` stream-end arm reads it for breaker disposition (non-`None` records a breaker
    /// transient and suppresses token billing).
    pub fn terminal_error(&self) -> Option<&str> {
        self.terminal_error.as_deref()
    }

    /// A local encoding failure is a translation abort that retains reported work. An upstream
    /// terminal error keeps the reply's existing refund semantics instead.
    pub fn local_encoding_failure(&self) -> bool {
        self.encoding_failed && !self.upstream_error
    }

    /// Whether the provider's own generation-failure signal keeps reported work payable.
    pub(crate) fn provider_failed_generation(&self) -> bool {
        if self.egress.name_static() == super::proto_codec::PROTO_GEMINI {
            return self.decode.gemini_usage.failure() == Some(registry::StreamFailure::Generation);
        }
        self.terminal_error()
            .and_then(|signal| self.egress.reader().stop_reason_of_token(signal))
            == Some(crate::codec::ir::IrStopReason::Error)
    }

    /// A nonpayable provider error is already known while the stream is open.
    pub(crate) fn provider_refunds_usage(&self) -> bool {
        self.upstream_error
            && self.bedrock_redacted_terminal.is_none()
            && !self.provider_failed_generation()
    }

    /// Drop pending calls on a transport cut. If a terminal error was already sent, keep its
    /// disposition and avoid sending a duplicate terminal frame. The second value controls
    /// whether the reported usage is settled.
    pub(crate) fn terminal_fault_for_cut(&mut self) -> Option<(&'static str, bool)> {
        self.decode.chat_stream_tools.discard();
        if let Some(error) = &self.bedrock_redacted_terminal {
            let reason = if matches!(error, RedactedStreamError::Limit) {
                "stream-translate-abort"
            } else {
                "stream-terminal-error"
            };
            return Some((reason, true));
        }
        if self.upstream_error {
            return Some(("stream-terminal-error", self.provider_failed_generation()));
        }
        if self.local_encoding_failure() {
            return Some(("stream-translate-abort", true));
        }
        None
    }

    /// Frame a terminal mid-stream error through the live ingress writer this translator has driven
    /// since the first frame, the one that latched the stream's identity (test view of
    /// [`Self::terminal_error_frame_into`]).
    #[cfg(test)]
    pub fn terminal_error_frame(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
    ) -> Option<(String, serde_json::Value)> {
        self.bedrock_redacted = None;
        self.ingress.writer().write_error_frame(host, err)
    }

    /// Frame a terminal mid-stream error through the live ingress writer this translator has driven
    /// since the first frame, the one that latched the stream's identity, appending it to `out`;
    /// `false` when the writer frames none.
    pub fn terminal_error_frame_into(
        &mut self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
        out: &mut crate::codec::proto_codec::Frames,
    ) -> bool {
        self.bedrock_redacted = None;
        self.ingress.writer().write_error_frame_into(host, err, out)
    }

    /// Abandon the stream as unrecoverable: wipe and release the reassembly buffer, set `aborted`
    /// so further `feed()` is a no-op, and let `finish()` emit the ingress-native terminal error
    /// frame.
    fn abort(&mut self) {
        self.aborted = true;
        self.decode.chat_stream_tools.discard();
        self.bedrock_gemini = None;
        self.bedrock_redacted = None;
        crate::codec::wire::stage::wipe_vec(&mut self.buf);
        self.buf = Vec::new();
        self.scanned = 0;
        self.forwarded_ahead = 0;
    }

    /// Call once at end-of-stream to flush the ingress protocol's remaining frames.
    pub fn finish(&mut self, host: &dyn crate::codec::cells::CodecHost) -> Vec<u8> {
        let mut out = Vec::new();
        if !self.aborted
            && !self.egress_eventstream
            && crate::codec::dialect::sse_ends_in_final_blank_cr(&self.buf)
        {
            // Read the final event once. An unedited native relay has already delivered
            // its pending bytes, including the terminator, as each piece arrived.
            let mut pending = std::mem::take(&mut self.buf);
            let ahead = std::mem::take(&mut self.forwarded_ahead);
            let (consumed, edited) = self.drain_sse(host, &pending, true);
            debug_assert_eq!(consumed, pending.len());
            if let Some(frames) = edited {
                out = frames;
            } else if ahead == 0 {
                out = std::mem::take(&mut pending);
            } else {
                out.extend_from_slice(&pending[ahead..consumed]);
            }
            crate::codec::wire::stage::wipe_vec(&mut pending);
            self.scanned = 0;
        }

        // The sentinel ends the answer whether or not its blank line came before the close.
        if !self.aborted
            && !self.chat_upstream_done
            && self.egress.name_static() == super::proto_codec::PROTO_OPENAI
            && matches!(
                parse_sse_frame_checked(&self.buf),
                Ok(Some((_, data))) if data.trim() == SSE_DONE_SENTINEL
            )
        {
            if self.same_proto {
                // Relayed as it came, less what the caller already has.
                out.extend_from_slice(self.buf.get(self.forwarded_ahead..).unwrap_or_default());
            }
            crate::codec::wire::stage::wipe_vec(&mut self.buf);
            self.scanned = 0;
            self.forwarded_ahead = 0;
            self.chat_upstream_done = true;
            self.source_ended = true;
            if !self.same_proto {
                self.finish_chat_done(host, &mut out);
            }
        }

        if !self.same_proto && self.egress.name_static() == super::proto_codec::PROTO_OPENAI {
            if self.decode.chat_stream_tools.has_pending() || !self.decode.open_tools.is_empty() {
                self.fail_chat_stream(
                    host,
                    "OpenAI stream ended with an unfinished tool call",
                    &mut out,
                );
            } else if self.buf.iter().any(|byte| !byte.is_ascii_whitespace()) {
                self.fail_chat_stream(host, STREAM_ABORT_DETAIL, &mut out);
            }
        }
        self.decode.chat_stream_tools.discard();

        if self
            .bedrock_redacted
            .take()
            .is_some_and(|staging| staging.incomplete())
        {
            self.fail_bedrock_redacted(host, RedactedStreamError::Incomplete, &mut out);
            return out;
        }

        if !self.same_proto && (self.upstream_error || self.encoding_failed) {
            if self.emit_done {
                out.extend_from_slice(SSE_DONE_FRAME);
            }
            return out;
        }

        if !self.same_proto
            && self.egress.name_static() == super::proto_codec::PROTO_GEMINI
            && self.buf.iter().any(|byte| !byte.is_ascii_whitespace())
        {
            self.abort();
        }

        // A translated stream whose far end never reached its own terminal was cut short, whatever
        // dialect it spoke: it is never closed as a completed answer.
        if (self.ingress.writer().requires_terminal_event()
            || (!self.same_proto && !self.source_ended))
            && !self.message_stopped
            && !self.pending_stop
        {
            self.aborted = true;
        }
        if self.aborted {
            const ABORT_DETAIL: &str = STREAM_ABORT_DETAIL;
            if !self.same_proto {
                self.flush_staged_blocks(host, true, &mut out);
                self.close_failed_blocks(host, &mut out);
            }
            if let Some(exc_type) = self.framing.abort_exception_type() {
                if self.caller_mid_frame() {
                    // Nothing written inside a binary frame can be read as a frame.
                    return out;
                }
                out.extend_from_slice(&crate::codec::eventstream::encode_exception_frame(
                    exc_type,
                    ABORT_DETAIL,
                ));
                return out;
            }
            if self.caller_mid_frame() {
                // End the frame the caller holds the start of, so the error opens a fresh one.
                out.extend_from_slice(b"\n\n");
            }

            // TODO(cold): an aborted stream closes on its abort detail.
            let err = IrError {
                class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
                provider_signal: Some(ABORT_DETAIL.to_string()),
                retry_after: None,
            };
            let ev = crate::codec::ir::IrStreamEvent::Error(err);
            self.emit_ir_event(host, &ev, &mut out);

            if self.emit_done {
                out.extend_from_slice(SSE_DONE_FRAME);
            }
            return out;
        }

        if self.same_proto {
            return out;
        }

        if self.decode.gemini_citations.has_unresolved_supports() {
            let seam = crate::codec::drops::Seam {
                direction: crate::codec::drops::Direction::Response,
                ingress: self.ingress.name_static(),
                egress: self.egress.name_static(),
            };
            crate::codec::drops::scope_more(seam, &mut self.decode.dropped, || {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::wire("candidates[].groundingMetadata.groundingSupports"),
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "grounding support references a chunk or text range missing at end of stream"
                );
            });
        }

        let bedrock_stop = self.flush_staged_blocks(host, false, &mut out);

        self.close_open_blocks(host, &mut out);
        if let Some(stop_reason) = bedrock_stop {
            if self.framing.emit_message_delta(true) {
                // Gemini's original usage was folded before staging. This delta only writes stop.
                self.emit_ir_event(
                    host,
                    &IrStreamEvent::MessageDelta {
                        stop_reason: Some(stop_reason),
                        stop_sequence: None,
                        stop_detail: None,
                        usage: crate::codec::ir::IrUsage::default(),
                    },
                    &mut out,
                );
                self.message_stopped = true;
                self.emit_ir_event(host, &IrStreamEvent::MessageStop, &mut out);
            }
        }

        let usage = self
            .decode
            .gemini_usage
            .latest()
            .or(self.last_usage.as_ref());
        if let Some(trailing) = self.framing.on_finish(usage) {
            self.emit_ir_event(host, &trailing, &mut out);
        }

        if let Some((reason, stop_sequence, usage, stop_detail)) = self.pending_terminal.take() {
            let usage = if self.egress.name_static() == super::proto_codec::PROTO_OPENAI {
                self.last_usage.clone().unwrap_or(usage)
            } else {
                self.decode.gemini_usage.latest().cloned().unwrap_or(usage)
            };
            self.emit_ir_event(
                host,
                &crate::codec::ir::IrStreamEvent::MessageDelta {
                    stop_reason: Some(reason),
                    stop_sequence,
                    usage,
                    stop_detail,
                },
                &mut out,
            );
            if self.pending_stop {
                self.emit_ir_event(
                    host,
                    &crate::codec::ir::IrStreamEvent::MessageStop,
                    &mut out,
                );
            }
        }
        if self.emit_done {
            out.extend_from_slice(SSE_DONE_FRAME);
        }
        out
    }
}

/// A stream's buffers hold the answer it carried: each is wiped whole (`0..capacity`) before its
/// allocation is freed. Kept JSON ([`crate::codec::json::RawJson`]) wipes itself.
impl Drop for StreamTranslate {
    fn drop(&mut self) {
        use crate::codec::wire::stage::{wipe_string, wipe_vec};
        wipe_vec(&mut self.buf);
        wipe_vec(&mut self.frame_edit);
        wipe_vec(&mut self.frame_trailing);
        // The frames lend their buffer to one more frame, which writes nothing but the wipe.
        self.frames.clear();
        self.frames.push("", wipe_vec);
        for event in &mut self.frame_events {
            if let IrStreamEvent::BlockDelta {
                delta:
                    IrDelta::TextDelta(text)
                    | IrDelta::ThinkingDelta(text)
                    | IrDelta::InputJsonDelta(text)
                    | IrDelta::SignatureDelta(text)
                    | IrDelta::RedactedReasoningDelta(text),
                ..
            } = event
            {
                wipe_string(text);
            }
        }
        if let Some((_, Some(stop_sequence), _, _)) = &mut self.pending_terminal {
            wipe_string(stop_sequence);
        }
    }
}

/// Fan a whole (buffered) response out into the IR events a live stream of the same completion
/// carries: `MessageStart`, per block a `BlockStart`, delta(s) and `BlockStop`, then the terminal
/// `MessageDelta` and `MessageStop`, so the ingress writer sees the live-path shape.
#[cfg(test)]
pub fn response_to_ir_events(
    ir: &crate::codec::ir::IrResponse,
) -> Vec<crate::codec::ir::IrStreamEvent> {
    response_to_ir_events_with_origins(ir, false).0
}

fn response_to_ir_events_with_origins(
    ir: &crate::codec::ir::IrResponse,
    carries_tool_signatures: bool,
) -> (
    Vec<crate::codec::ir::IrStreamEvent>,
    std::collections::BTreeMap<usize, crate::codec::ir::IrBlockOrigin>,
) {
    use crate::codec::ir::{IrBlock, IrBlockMeta, IrDelta, IrStreamEvent};
    let mut events: Vec<IrStreamEvent> = Vec::new();
    let mut origins = std::collections::BTreeMap::new();
    if ir.audio.is_some() {
        crate::codec::ir::drops::writer_drop!(
            crate::codec::ir::drops::wire("choices[].message.audio"),
            &crate::codec::ir::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping native Chat audio during stream synthesis: no streamed IR audio-output carrier"
        );
    }
    events.push(IrStreamEvent::MessageStart {
        role: ir.role,

        usage: None,
        id: ir.id.clone(),
        created: ir.created,
        model: ir.model.clone(),
    });
    let mut index = 0usize;
    let mut logprobs_pending = !ir.logprobs.is_empty();
    for (source_index, block) in ir.content.iter().enumerate() {
        match block {
            IrBlock::Text {
                text,
                citations,
                refusal,
                ..
            } => {
                if let Some(origin) = ir.block_origins.response.get(source_index) {
                    origins.insert(index, origin.clone());
                }
                events.push(IrStreamEvent::BlockStart {
                    index,
                    block: IrBlockMeta::Text,
                    refusal: *refusal,
                });
                events.push(IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::TextDelta(text.clone()),
                });
                if !citations.is_empty() {
                    events.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::CitationsDelta(citations.clone()),
                    });
                }

                if logprobs_pending {
                    logprobs_pending = false;
                    events.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::LogprobsDelta(ir.logprobs.clone()),
                    });
                }
                events.push(IrStreamEvent::BlockStop { index });
                index += 1;
            }
            IrBlock::ToolUse {
                id,
                name,
                input,
                thought_signature,
                ..
            } => {
                if let Some(origin) = ir.block_origins.response.get(source_index) {
                    origins.insert(index, origin.clone());
                }
                events.push(IrStreamEvent::BlockStart {
                    index,
                    block: IrBlockMeta::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                    },
                    refusal: false,
                });
                events.push(IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::InputJsonDelta(
                        crate::codec::ir::dialect::tool_arguments_to_string(input),
                    ),
                });
                if let Some(sig) = thought_signature
                    .as_ref()
                    .filter(|_| carries_tool_signatures)
                {
                    events.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::SignatureDelta(sig.clone()),
                    });
                }
                events.push(IrStreamEvent::BlockStop { index });
                index += 1;
            }
            IrBlock::Thinking {
                text,
                signature,
                redacted,
                kind,
                ..
            } => {
                if let Some(origin) = ir.block_origins.response.get(source_index) {
                    origins.insert(index, origin.clone());
                }
                events.push(IrStreamEvent::BlockStart {
                    index,
                    block: if *redacted {
                        IrBlockMeta::RedactedThinking
                    } else {
                        IrBlockMeta::Thinking { kind: *kind }
                    },
                    refusal: false,
                });
                if *redacted {
                    events.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::RedactedReasoningDelta(text.clone()),
                    });
                } else {
                    events.push(IrStreamEvent::BlockDelta {
                        index,
                        delta: IrDelta::ThinkingDelta(text.clone()),
                    });
                    if let Some(sig) = signature {
                        events.push(IrStreamEvent::BlockDelta {
                            index,
                            delta: IrDelta::SignatureDelta(sig.clone()),
                        });
                    }
                }
                events.push(IrStreamEvent::BlockStop { index });
                index += 1;
            }

            IrBlock::Image { .. } | IrBlock::Media { .. } => {}

            block @ (IrBlock::ToolResult { .. }
            | IrBlock::Json(_)
            | IrBlock::HostedToolRecord { .. }) => {
                let _origin = crate::codec::ir::drops::block_scope(
                    ir.block_origins.response.get(source_index),
                );
                crate::codec::ir::drops::writer_drop!(
                    crate::codec::ir::drops::block(block.kind_name()),
                    &crate::codec::ir::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "dropping an answer block during stream synthesis: no streamed IR analogue"
                );
            }
        }
    }

    for (source_index, block) in ir.content.iter().enumerate() {
        if matches!(block, IrBlock::Image { .. } | IrBlock::Media { .. }) {
            if let Some(origin) = ir.block_origins.response.get(source_index) {
                origins.insert(index, origin.clone());
            }
            events.push(IrStreamEvent::BlockStart {
                index,
                block: IrBlockMeta::Image,
                refusal: false,
            });
            events.push(IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::MediaDelta(Box::new(block.clone())),
            });
            events.push(IrStreamEvent::BlockStop { index });
            index += 1;
        }
    }

    let default_stop = if ir
        .content
        .iter()
        .any(|b| matches!(b, IrBlock::ToolUse { .. }))
    {
        crate::codec::ir::IrStopReason::ToolUse
    } else {
        crate::codec::ir::IrStopReason::EndTurn
    };
    events.push(IrStreamEvent::MessageDelta {
        stop_reason: Some(ir.stop_reason.unwrap_or(default_stop)),
        stop_sequence: ir.stop_sequence.clone(),
        usage: ir.usage.clone(),
        stop_detail: ir.stop_detail.clone(),
    });
    events.push(IrStreamEvent::MessageStop);
    (events, origins)
}

/// Registry-resolved streaming-translator factory, the single seam both the hot (`engine/mod.rs`)
/// and degraded (`engine/walk.rs`) forward paths call so their wiring cannot drift.
pub fn new_stream_translator_on(
    ingress: &str,
    egress: &str,
    is_sse: bool,
    translate_cap: usize,
) -> Option<StreamTranslate> {
    if !is_sse {
        return None;
    }
    let st = if ingress == egress {
        StreamTranslate::new_same_proto(ingress)
    } else {
        StreamTranslate::new(ingress, egress)
    }?;
    Some(st.with_translate_cap(translate_cap))
}

/// Remove the top-level `usage` in the frame's parsed data while retaining its SSE fields and
/// line endings.
fn rewrite_frame_strip_usage(out: &mut Vec<u8>, frame: &[u8], data_str: &str) {
    let Some((cut_start, cut_end)) = crate::codec::ir::dialect::top_level_usage_cut(data_str)
    else {
        out.extend_from_slice(frame);
        return;
    };

    let mut payload_start = 0;
    let mut copied_through = 0;
    for (line_start, line_end) in line_spans(frame) {
        let Some(data_start) = sse_data_start(&frame[line_start..line_end]) else {
            continue;
        };
        let data_start = line_start + data_start;
        let payload_end = payload_start + (line_end - data_start);
        let remove_start = cut_start.max(payload_start);
        let remove_end = cut_end.min(payload_end);
        if remove_start < remove_end {
            let start = data_start + (remove_start - payload_start);
            out.extend_from_slice(&frame[copied_through..start]);
            copied_through = data_start + (remove_end - payload_start);
        }
        if payload_end >= cut_end {
            break;
        }
        // parse_sse_frame puts one LF between data values. Keeping the physical fields
        // and line endings retains that LF as JSON whitespace, even across the cut.
        payload_start = payload_end + 1;
    }
    out.extend_from_slice(&frame[copied_through..]);
}

#[cfg(test)]
#[path = "../tests/rewrite_frame_strip_usage_tests.rs"]
mod rewrite_frame_strip_usage_tests;

/// Fill a sparse usage delta from the message start. Use the newest effective report for prompt
/// constituents because later usage can supply or refuse them independently.
fn backfill_from_start_usage(
    usage: &mut crate::codec::ir::IrUsage,
    start: &crate::codec::ir::IrUsage,
    latest: Option<&crate::codec::ir::IrUsage>,
) {
    use crate::codec::ir::open_class::{
        CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS, TOOL_USE_PROMPT_TOKENS_CLASS,
        UNITEMIZED_TOKENS_CLASS,
    };

    let latest = latest.unwrap_or(start);
    let prompt = &latest.detail;
    let inherit_prompt = !usage.detail.openai_prompt.replaces_prompt();
    let has_input = usage.input_tokens != 0 || usage.has_exact_count("input");
    let has_output = usage.output_tokens != 0 || usage.has_exact_count("output");
    let has_cache_read =
        usage.cache_read_input_tokens.is_some() || usage.has_exact_count("cache_read");
    let has_cache_write =
        usage.cache_creation_input_tokens.is_some() || usage.has_exact_count("cache_write");
    // The tool-use prompt count is its own class: its exact value and its attribution move together.
    let has_tool_use = usage.detail.exact_tool_use_prompt_tokens.is_some()
        || usage.detail.tool_use_prompt_tokens.is_some()
        || usage.has_exact_count(TOOL_USE_PROMPT_TOKENS_CLASS);
    usage.detail.token_count_refusals = usage
        .detail
        .token_count_refusals
        .with_fallback(usage, prompt.token_count_refusals);
    let refused = usage.detail.token_count_refusals;
    if usage.detail.exact_tool_use_prompt_tokens.is_none()
        && usage.detail.tool_use_prompt_tokens.is_none()
        && !usage.detail.token_count_refusals.tool_use
    {
        usage.detail.exact_tool_use_prompt_tokens = prompt.exact_tool_use_prompt_tokens;
        usage.detail.tool_use_prompt_tokens = prompt.tool_use_prompt_tokens;
    }
    // Keep each reported token count and its legacy projection together. Other classes inherit
    // from the latest accumulated report first, then fall back to message_start. Treat a cache
    // write aggregate and its TTL slices as one count.
    let cache_write = |class: &str| {
        matches!(
            class,
            "cache_write" | CACHE_WRITE_12H_CLASS | CACHE_WRITE_30M_CLASS
        )
    };
    let missing = |class: &str| match class {
        "input" => inherit_prompt && !has_input && !refused.input,
        "output" => !has_output && !refused.output,
        "cache_read" => inherit_prompt && !has_cache_read && !refused.cache_read,
        class if cache_write(class) => inherit_prompt && !has_cache_write && !refused.cache_write,
        TOOL_USE_PROMPT_TOKENS_CLASS => !has_tool_use && !refused.tool_use,
        _ => false,
    };
    let token_class = |class: &str| {
        matches!(
            class,
            "input" | "output" | "cache_read" | TOOL_USE_PROMPT_TOKENS_CLASS
        ) || cache_write(class)
    };
    if prompt.exact_counts.is_some() || start.detail.exact_counts.is_some() {
        let exact = usage
            .detail
            .exact_counts
            .get_or_insert_with(Default::default);
        if let Some(counts) = &prompt.exact_counts {
            for (class, count) in counts {
                if missing(class)
                    || (!token_class(class) && class.as_str() != UNITEMIZED_TOKENS_CLASS)
                {
                    exact.entry(class.clone()).or_insert(*count);
                }
            }
        }
        if let Some(start_exact) = &start.detail.exact_counts {
            for (class, count) in start_exact {
                if !token_class(class) && class.as_str() != UNITEMIZED_TOKENS_CLASS {
                    exact.entry(class.clone()).or_insert(*count);
                }
            }
        }
        if exact.contains_key(CACHE_WRITE_30M_CLASS) && exact.contains_key(CACHE_WRITE_12H_CLASS) {
            exact.remove("cache_write");
        }
    }
    for rc in &start.detail.refused_counts {
        if start
            .detail
            .openai_prompt_refusals
            .iter()
            .any(|(_, reason)| reason == rc)
            || start.detail.openai_total_refusal.as_ref() == Some(rc)
        {
            continue;
        }
        if usage.detail.refused_counts.len() >= 64 {
            break;
        }
        if !usage.detail.refused_counts.contains(rc) {
            usage.detail.refused_counts.push(rc.clone());
        }
    }
    if missing("input") {
        usage.input_tokens = latest.input_tokens;
    }
    if missing("output") {
        usage.output_tokens = latest.output_tokens;
    }
    if missing("cache_read") {
        usage.cache_read_input_tokens = latest.cache_read_input_tokens;
    }
    if missing("cache_write") {
        usage.cache_creation_input_tokens = latest.cache_creation_input_tokens;
        let detail = &mut usage.detail;
        detail.cache_creation_5m_input_tokens = detail
            .cache_creation_5m_input_tokens
            .or(prompt.cache_creation_5m_input_tokens);
        detail.cache_creation_1h_input_tokens = detail
            .cache_creation_1h_input_tokens
            .or(prompt.cache_creation_1h_input_tokens);
        detail.cache_creation_30m_input_tokens = detail
            .cache_creation_30m_input_tokens
            .or(prompt.cache_creation_30m_input_tokens);
        detail.cache_creation_12h_input_tokens = detail
            .cache_creation_12h_input_tokens
            .or(prompt.cache_creation_12h_input_tokens);
    }
    clear_refused_token_counts(usage);
}

fn merge_trailing_usage(acc: &mut crate::codec::ir::IrUsage, trailing: &crate::codec::ir::IrUsage) {
    use crate::codec::ir::{open_class::UNITEMIZED_TOKENS_CLASS, StatedTokenTotal};

    let stated = trailing.detail.stated_token_total;
    if stated != StatedTokenTotal::Absent {
        if let Some(prior) = acc.detail.openai_total_refusal.take() {
            acc.detail.refused_counts.retain(|reason| *reason != prior);
        }
        acc.detail
            .openai_total_refusal
            .clone_from(&trailing.detail.openai_total_refusal);
    }
    acc.detail.stated_token_total = stated.with_fallback(acc.detail.stated_token_total);
    acc.detail.token_count_refusals = trailing
        .detail
        .token_count_refusals
        .with_fallback(trailing, acc.detail.token_count_refusals);
    if trailing.input_tokens > 0 || trailing.has_exact_count("input") {
        acc.input_tokens = trailing.input_tokens;
    }
    if trailing.output_tokens > 0 || trailing.has_exact_count("output") {
        acc.output_tokens = trailing.output_tokens;
    }
    if trailing.cache_creation_input_tokens.is_some() || trailing.has_exact_count("cache_write") {
        acc.cache_creation_input_tokens = trailing.cache_creation_input_tokens;
        acc.detail.cache_creation_5m_input_tokens = None;
        acc.detail.cache_creation_1h_input_tokens = None;
        acc.detail.cache_creation_30m_input_tokens = None;
        acc.detail.cache_creation_12h_input_tokens = None;
    }
    if trailing.cache_read_input_tokens.is_some() || trailing.has_exact_count("cache_read") {
        acc.cache_read_input_tokens = trailing.cache_read_input_tokens;
    }
    merge_trailing_usage_detail(&mut acc.detail, &trailing.detail);
    clear_refused_token_counts(acc);

    let prompt_updated = crate::codec::ir::cache_writes::merge_prompt(acc, trailing);
    let refused = trailing.detail.token_count_refusals;
    let updated = stated != StatedTokenTotal::Absent
        || prompt_updated
        || refused.any_prompt()
        || refused.output
        || trailing.input_tokens > 0
        || trailing.output_tokens > 0
        || trailing.cache_creation_input_tokens.is_some()
        || trailing.cache_read_input_tokens.is_some()
        || ["input", "output", "cache_read", "cache_write"]
            .into_iter()
            .any(|class| trailing.has_exact_count(class));
    if updated {
        if let Some(exact) = &mut acc.detail.exact_counts {
            exact.remove(UNITEMIZED_TOKENS_CLASS);
        }
        let refused = acc.detail.token_count_refusals;
        acc.detail.usage_identity_note = match stated {
            StatedTokenTotal::Known {
                count,
                identity,
                reconcile,
            } if (reconcile || prompt_updated && acc.detail.refused_counts.is_empty())
                && !refused.any_prompt()
                && !refused.output =>
            {
                crate::codec::usage_count::reconcile_stated_total(None, identity, count, acc)
            }
            StatedTokenTotal::Absent if !refused.any_prompt() && !refused.output => {
                trailing.detail.usage_identity_note.clone()
            }
            _ => None,
        };
    }
}

fn clear_refused_token_counts(usage: &mut crate::codec::ir::IrUsage) {
    use crate::codec::ir::open_class::{
        CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS, TOOL_USE_PROMPT_TOKENS_CLASS,
    };

    let refused = usage.detail.token_count_refusals;
    if let Some(exact) = &mut usage.detail.exact_counts {
        for (class, refused) in [
            ("input", refused.input),
            ("output", refused.output),
            ("cache_read", refused.cache_read),
            ("cache_write", refused.cache_write),
            (CACHE_WRITE_30M_CLASS, refused.cache_write),
            (CACHE_WRITE_12H_CLASS, refused.cache_write),
            (TOOL_USE_PROMPT_TOKENS_CLASS, refused.tool_use),
        ] {
            if refused {
                exact.remove(class);
            }
        }
    }
    if refused.input {
        usage.input_tokens = 0;
    }
    if refused.output {
        usage.output_tokens = 0;
    }
    if refused.cache_read {
        usage.cache_read_input_tokens = None;
    }
    if refused.cache_write {
        usage.cache_creation_input_tokens = None;
        usage.detail.cache_creation_5m_input_tokens = None;
        usage.detail.cache_creation_1h_input_tokens = None;
        usage.detail.cache_creation_30m_input_tokens = None;
        usage.detail.cache_creation_12h_input_tokens = None;
    }
    if refused.tool_use {
        usage.detail.exact_tool_use_prompt_tokens = None;
        usage.detail.tool_use_prompt_tokens = None;
    }
}

/// The detail half of the fold: every [`crate::codec::ir::IrUsageDetail`] bucket rides the same
/// Some-wins rule.
fn merge_trailing_usage_detail(
    acc: &mut crate::codec::ir::IrUsageDetail,
    trailing: &crate::codec::ir::IrUsageDetail,
) {
    let crate::codec::ir::IrUsageDetail {
        reasoning_tokens,
        cache_creation_5m_input_tokens,
        cache_creation_1h_input_tokens,
        cache_creation_30m_input_tokens,
        cache_creation_12h_input_tokens,
        search_units,
        web_search_requests,
        web_fetch_requests,
        code_execution_requests,
        service_tier,
        input_audio_tokens,
        output_audio_tokens,
        accepted_prediction_tokens,
        rejected_prediction_tokens,
        tool_use_prompt_tokens,
        billed_input_tokens,
        billed_output_tokens,
        billed_classifications,
        usage_identity_note,
        open_units,
        residual_units,
        traffic_type,
        create_time,
        by_modality,
        exact_counts,
        refused_counts,
        token_count_refusals: _,
        stated_token_total: _,
        openai_prompt: _,
        openai_cache_evidence: _,
        openai_prompt_refusals,
        openai_total_refusal: _,
        exact_tool_use_prompt_tokens,
    } = trailing;

    if exact_tool_use_prompt_tokens.is_some() {
        acc.exact_tool_use_prompt_tokens = *exact_tool_use_prompt_tokens;
    }
    if let Some(exact) = exact_counts {
        use crate::codec::ir::open_class::{CACHE_WRITE_12H_CLASS, CACHE_WRITE_30M_CLASS};
        if let Some(previous) = &mut acc.exact_counts {
            if exact.contains_key(CACHE_WRITE_30M_CLASS)
                && exact.contains_key(CACHE_WRITE_12H_CLASS)
            {
                previous.remove("cache_write");
            } else if exact.contains_key("cache_write") {
                previous.remove(CACHE_WRITE_30M_CLASS);
                previous.remove(CACHE_WRITE_12H_CLASS);
            }
        }
        acc.exact_counts
            .get_or_insert_with(Default::default)
            .extend(exact.clone());
    }
    // Cap refused_counts to avoid unbounded growth on long streams that repeat the same
    // refusal in every usage frame. Only distinct messages matter for diagnostics; the
    // vec's non-emptiness gates the null-total signal.
    for rc in refused_counts {
        if acc.refused_counts.len() >= 64 {
            break;
        }
        // The OpenAI prompt projection merges its own scoped reasons with the raw facts.
        if !openai_prompt_refusals
            .iter()
            .any(|(_, reason)| reason == rc)
            && !acc.refused_counts.contains(rc)
        {
            acc.refused_counts.push(rc.clone());
        }
    }

    if reasoning_tokens.is_some() {
        acc.reasoning_tokens = *reasoning_tokens;
    }
    if cache_creation_5m_input_tokens.is_some() {
        acc.cache_creation_5m_input_tokens = *cache_creation_5m_input_tokens;
    }
    if cache_creation_1h_input_tokens.is_some() {
        acc.cache_creation_1h_input_tokens = *cache_creation_1h_input_tokens;
    }
    if cache_creation_30m_input_tokens.is_some() {
        acc.cache_creation_30m_input_tokens = *cache_creation_30m_input_tokens;
    }
    if cache_creation_12h_input_tokens.is_some() {
        acc.cache_creation_12h_input_tokens = *cache_creation_12h_input_tokens;
    }
    if search_units.is_some() {
        acc.search_units = *search_units;
    }

    if web_search_requests.is_some() {
        acc.web_search_requests = *web_search_requests;
    }

    if web_fetch_requests.is_some() {
        acc.web_fetch_requests = *web_fetch_requests;
    }
    if code_execution_requests.is_some() {
        acc.code_execution_requests = *code_execution_requests;
    }

    if service_tier.is_some() {
        acc.service_tier.clone_from(service_tier);
    }

    if by_modality.is_some() {
        acc.by_modality.clone_from(by_modality);
    }

    if input_audio_tokens.is_some() {
        acc.input_audio_tokens = *input_audio_tokens;
    }
    if output_audio_tokens.is_some() {
        acc.output_audio_tokens = *output_audio_tokens;
    }
    if accepted_prediction_tokens.is_some() {
        acc.accepted_prediction_tokens = *accepted_prediction_tokens;
    }
    if rejected_prediction_tokens.is_some() {
        acc.rejected_prediction_tokens = *rejected_prediction_tokens;
    }

    if tool_use_prompt_tokens.is_some() {
        acc.tool_use_prompt_tokens = *tool_use_prompt_tokens;
    }

    if billed_input_tokens.is_some() {
        acc.billed_input_tokens = *billed_input_tokens;
    }
    if billed_output_tokens.is_some() {
        acc.billed_output_tokens = *billed_output_tokens;
    }

    if usage_identity_note.is_some() {
        acc.usage_identity_note.clone_from(usage_identity_note);
    }
    if billed_classifications.is_some() {
        acc.billed_classifications = *billed_classifications;
    }

    if !open_units.is_empty() {
        acc.open_units.clone_from(open_units);
    }

    if !residual_units.is_empty() {
        acc.residual_units.clone_from(residual_units);
    }

    if traffic_type.is_some() {
        acc.traffic_type.clone_from(traffic_type);
    }

    if create_time.is_some() {
        acc.create_time.clone_from(create_time);
    }
}

#[cfg(test)]
#[path = "../tests/merge_trailing_usage_tests.rs"]
mod merge_trailing_usage_tests;

#[cfg(test)]
#[path = "../tests/block_origin_synthesis_tests.rs"]
mod block_origin_synthesis_tests;

#[cfg(test)]
#[path = "../tests/audit_malformed_stream_tests.rs"]
mod audit_malformed_stream_tests;

/// CRIT-06: a same-protocol frame refused for its nesting alone still reports its usage.
#[cfg(test)]
mod deep_frame_tests {
    use super::StreamTranslate;

    const HOST: &dyn crate::codec::cells::CodecHost = crate::codec::test_host::HOST;

    fn nested(depth: usize, inside: &str) -> String {
        format!("{}{inside}{}", "[".repeat(depth), "]".repeat(depth))
    }

    #[test]
    fn only_a_well_formed_frame_past_the_bound_is_recovered() {
        // The frame is one container itself, so 127 more reach the bound and 128 pass it.
        for (x, reads) in [
            (nested(127, ""), false),
            (nested(128, ""), true),
            (nested(150, ""), true),
            (nested(150, "[}"), false),
            (nested(150, "\"open"), false),
            (format!("[bad,{}]", nested(150, "")), false),
        ] {
            let data =
                format!(r#"{{"x":{x},"usage":{{"prompt_tokens":10,"completion_tokens":20}}}}"#);
            let mut stream = StreamTranslate::new_same_proto("openai").expect("a dialect");
            stream.recover_deep_frame_usage(HOST, "", &data);
            assert_eq!(stream.usage().is_some(), reads, "{x}");
        }
    }

    #[test]
    fn a_deep_anthropic_frame_with_a_repeated_member_is_not_measured() {
        let deep = nested(150, "");
        let counted = r#""usage":{"output_tokens":7}"#;
        for (rest, output) in [(String::new(), Some(7)), (format!(",{counted}"), None)] {
            let data = format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn"}},"x":{deep},{counted}{rest}}}"#
            );
            let mut stream = StreamTranslate::new_same_proto("anthropic").expect("a dialect");
            stream.recover_deep_frame_usage(HOST, "message_delta", &data);
            assert_eq!(stream.usage().map(|usage| usage.output_tokens), output);
        }
    }

    #[test]
    fn an_aborted_or_finished_stream_holds_no_buffered_answer() {
        let mut stream = StreamTranslate::new_same_proto("openai").expect("a dialect");
        let _ = stream.feed(HOST, b"data: {\"choices\":[");
        assert!(!stream.buf.is_empty());
        stream.abort();
        assert_eq!(stream.buf.capacity(), 0);

        let mut stream = StreamTranslate::new_same_proto("openai").expect("a dialect");
        let _ = stream.feed(HOST, b"data: {\"choices\":[]}\n\r");
        let _ = stream.finish(HOST);
        assert_eq!(stream.buf.capacity(), 0);
    }
}
