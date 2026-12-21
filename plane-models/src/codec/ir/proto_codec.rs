// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The concrete wire-codec surface that names LLM IR types: `ProtocolReader` / `ProtocolWriter` /
//! `StreamFraming` / `PassthroughFraming`, the `Protocol` bundle and `protocol_for`, the
//! neutral-seam forwarder `DialectRef`, and the cross-protocol tool-id remap.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use http::StatusCode;

/// A lane's request-shape capabilities, handed to [`ProtocolWriter::write_request_into`].
use crate::codec::egress_prep::LaneCaps;
use crate::codec::protocol::{ArrayStreamFramer, DialectCodec, IrError};

use crate::codec::ir::IrStreamEvent;
pub use crate::codec::registry::{
    PROTO_ANTHROPIC, PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES,
};

pub(crate) fn entropy_error() -> IrError {
    IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
        provider_signal: Some("identifier entropy unavailable".into()),
        retry_after: None,
    }
}

/// Preserve a writer failure across the contract's infallible buffered-stream handle seam.
pub(crate) struct CheckedEntropy<'a> {
    host: &'a dyn crate::codec::cells::CodecHost,
    failed: std::sync::atomic::AtomicBool,
}

impl<'a> CheckedEntropy<'a> {
    pub(crate) fn new(host: &'a dyn crate::codec::cells::CodecHost) -> Self {
        Self {
            host,
            failed: std::sync::atomic::AtomicBool::new(false),
        }
    }
    pub(crate) fn failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl crate::codec::cells::CodecHost for CheckedEntropy<'_> {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        if self.failed() || !self.host.fill_entropy(out) {
            self.failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            false
        } else {
            true
        }
    }
    fn wall_clock_now(&self) -> Option<u64> {
        self.host.wall_clock_now()
    }
    fn monotonic_ns(&self) -> Option<u64> {
        self.host.monotonic_ns()
    }
}
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;

/// Top-level body keys the six chat dialects point-read on the pre-materialized path: `model`
#[cfg(test)]
pub const LLM_CHAT_HEAD_KEYS: &[&str] = &["model", "stream", "stream_options", "system"];

#[cfg(test)]
#[path = "../tests/protocol_fixtures.rs"]
mod protocol_fixtures;

/// Reported stream accounting whose unrelated content metadata could not become an IR event.
/// This carries no content, role, identity, stop reason or success indication.
#[derive(Debug)]
pub enum ReportedStreamUsage {
    /// Counts reported at stream start, retained for later terminal usage backfill.
    Start(crate::codec::ir::IrUsage),
    /// A later cumulative report, folded without creating a terminal content event.
    Trailing(crate::codec::ir::IrUsage),
}

/// The egress lane a request is written for ([`ProtocolWriter::write_request_into`]): its dialect,
/// its resolved wire `model` (`""` when model-blind), its declared capabilities and the router's
/// shaping of the body for it.
#[derive(Debug, Clone, Copy)]
pub struct EgressLane<'a> {
    /// The egress dialect's name.
    pub egress: &'a str,
    /// The lane's resolved wire model.
    pub model: &'a str,
    /// The lane's declared request-shape capabilities.
    pub caps: &'a LaneCaps,
    /// What the router applies to the body for this far end.
    pub shape: crate::sdk::codec::EgressShape,
}

/// Why a byte write ([`ProtocolWriter::write_request_into`], [`ProtocolWriter::write_response_into`])
/// wrote no document. Whatever it had begun to write is left in the buffer for the caller to drop.
#[derive(Debug)]
pub enum WriteRefusal {
    /// The dialect cannot carry this payload, and says why.
    Ir(IrError),
    /// The document does not cross: it does not serialize, or nests past the contract's bound.
    Unencodable,
    /// The bridge could not read back the document it was handed (an internal fault).
    Internal,
}

/// The wire frames one IR stream event became ([`ProtocolWriter::write_response_frames`]): each an
/// event name and its JSON data, written into one buffer a stream keeps and clears per event.
#[derive(Debug, Default)]
pub struct Frames {
    bytes: Vec<u8>,
    spans: Vec<FrameSpan>,
}

/// One frame of [`Frames`]: `bytes[start..name_end]` is its event name (UTF-8, copied from a
/// `&str`), `bytes[name_end..end]` its data.
#[derive(Debug, Clone, Copy)]
struct FrameSpan {
    start: usize,
    name_end: usize,
    end: usize,
}

impl Frames {
    /// Forget every frame, keeping the buffers.
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.spans.clear();
    }

    #[inline(never)]
    fn begin_frame(&mut self, event: &str) -> (usize, usize) {
        let start = self.bytes.len();
        self.bytes.extend_from_slice(event.as_bytes());
        (start, self.bytes.len())
    }

    #[inline(never)]
    fn end_frame(&mut self, start: usize, name_end: usize) {
        self.spans.push(FrameSpan {
            start,
            name_end,
            end: self.bytes.len(),
        });
    }

    /// Append one frame named `event` whose data `write` writes onto the buffer it is handed.
    pub fn push(&mut self, event: &str, write: impl FnOnce(&mut Vec<u8>)) {
        let (start, name_end) = self.begin_frame(event);
        write(&mut self.bytes);
        self.end_frame(start, name_end);
    }

    /// Append one frame whose data is a shared tree, written as the SSE framer writes it (the tree
    /// bridge; a writer that writes bytes calls [`Self::push`]).
    #[inline(never)]
    pub fn push_tree(&mut self, event: &str, data: &serde_json::Value) {
        self.push(event, |out| {
            crate::codec::json::legacy::write_into(out, data)
        });
    }

    /// How many frames there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Each frame's event name and data, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &[u8])> + '_ {
        self.spans.iter().map(|span| {
            (
                std::str::from_utf8(&self.bytes[span.start..span.name_end]).unwrap_or_default(),
                &self.bytes[span.name_end..span.end],
            )
        })
    }
}

/// Why [`ProtocolReader::read_request_body`] read no request, or
/// [`ProtocolReader::read_response_body`] no response.
#[derive(Debug)]
pub enum BodyRefused {
    /// The body is not one JSON document (the shared tree's parser said so).
    Tree(serde_json::Error),
    /// The body is not one JSON document within the plane's bounds (the wire reader's check).
    Document(crate::codec::wire::read::Refused),
    /// The document is not a request this dialect reads.
    Ir(IrError),
}

/// The deepest nesting serde_json's default reader reads: its recursion limit refuses the 128th
/// nested container. [`ProtocolReader::read_response_body`] refuses deeper bodies as that reader
/// does, though the plane's own bound (`MAX_JSON_DEPTH`) reads one more.
const SERDE_DEFAULT_DEPTH: usize = 127;

/// A request body read with every number keeping the caller's lexeme (`1e2` stays `1e2`, `-0` stays
/// `-0`): the plane's tree of it, and the serde tree the shared carry helpers still take (read from
/// the first, so the same document). `None` for a body the default tree read takes: one the serde
/// reader refuses, or nests past its recursion limit ([`SERDE_DEFAULT_DEPTH`]); the caller then reads
/// it as [`read_request_tree`], so every refusal keeps the parser's text.
#[must_use]
pub fn request_trees(body: &[u8]) -> Option<(crate::codec::json::Value, serde_json::Value)> {
    if busbar_plugin_sdk::json::exceeds_max_depth(body, SERDE_DEFAULT_DEPTH)
        || !crate::codec::wire::scan::valid(body)
    {
        return None;
    }
    let exact = crate::codec::json::parse::<crate::codec::json::Value>(body).ok()?;
    let wire = crate::codec::json::legacy::from_contract(&exact)?;
    Some((exact, wire))
}

/// [`ProtocolReader::read_request_body`]'s default (and a reader's fallback for a body it does not
/// read in place): the body read by the shared tree's parser, whose refusal it keeps, and its
/// document handed to [`ProtocolReader::read_request_doc`] with that tree kept as the bridge tree.
///
/// # Errors
#[cold]
#[inline(never)]
fn parse_request_tree(
    body: &[u8],
) -> Result<
    (
        crate::codec::wire::Raw<'_>,
        std::sync::OnceLock<Option<serde_json::Value>>,
    ),
    BodyRefused,
> {
    let tree: serde_json::Value = serde_json::from_slice(body).map_err(BodyRefused::Tree)?;
    let raw = crate::codec::wire::document(body).map_err(BodyRefused::Document)?;
    Ok((raw, std::sync::OnceLock::from(Some(tree))))
}

/// As [`ProtocolReader::read_request_body`].
#[cold]
#[inline(never)]
pub fn read_request_tree<R: ProtocolReader + ?Sized>(
    reader: &R,
    body: &[u8],
) -> Result<crate::codec::ir::IrRequest, BodyRefused> {
    let (raw, cell) = parse_request_tree(body)?;
    reader
        .read_request_doc(Doc::new(raw, &cell))
        .map_err(BodyRefused::Ir)
}

#[cold]
#[inline(never)]
fn parse_response_tree(body: &[u8]) -> Result<TreeCell, BodyRefused> {
    let tree: serde_json::Value = serde_json::from_slice(body).map_err(BodyRefused::Tree)?;
    Ok(TreeCell::from(tree))
}

#[cold]
#[inline(never)]
fn answer_doc_from_cell<'a>(body: &'a [u8], cell: &'a TreeCell) -> AnswerDoc<'a> {
    AnswerDoc::read(body, cell).unwrap_or(AnswerDoc {
        raw: crate::codec::wire::Raw::new(body),
        bytes: body,
        mask: None,
        tree: cell,
    })
}

/// [`ProtocolReader::read_response_answer`]'s default (and [`ProtocolReader::read_response_body`]'s
/// for a body past serde_json's default depth): the body read by the shared tree's parser, whose
/// refusal it keeps, and its view handed to [`ProtocolReader::read_response_doc`] with that tree
/// kept as the bridge tree. A reader that reads the answer in place falls back to it for a body it
/// does not read so (cold: a body that is not one JSON document).
///
/// # Errors
/// As [`ProtocolReader::read_response_body`].
#[cold]
#[inline(never)]
pub fn read_response_tree<R: ProtocolReader + ?Sized>(
    reader: &R,
    host: &dyn crate::codec::cells::CodecHost,
    body: &[u8],
) -> Result<crate::codec::ir::IrResponse, BodyRefused> {
    let cell = parse_response_tree(body)?;
    let answer = answer_doc_from_cell(body, &cell);
    reader
        .read_response_doc(host, answer)
        .map_err(BodyRefused::Ir)
}

/// The operation bridge (`OperationHandler::read_request_doc`'s default; Stage B: native): the
/// document's shared tree written as `serde_json` writes it, the bytes the operation's reader was
/// handed before. `None`: the tree reader refuses the document.
#[cold]
#[inline(never)]
#[must_use]
pub fn bridge_doc_bytes(doc: Doc<'_>) -> Option<Vec<u8>> {
    doc.tree().and_then(|tree| serde_json::to_vec(tree).ok())
}

thread_local! {
    /// Answer bridge staging buffer, taken out for one read and wiped/capped on drop.
    static BRIDGE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

/// RAII borrow of [`BRIDGE`]: wipes used bytes, drops oversized buffers (`> SCRATCH_KEEP_BYTES`),
/// and returns the buffer to TLS on normal completion, error, or unwind.
struct BridgeGuard(Vec<u8>);

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        crate::codec::wire::stage::release_scratch_vec(&mut self.0);
        let buf = std::mem::take(&mut self.0);
        let _ = BRIDGE.try_with(|slot| slot.set(buf));
    }
}

#[cold]
#[inline(never)]
fn with_bridge_answer_bytes(
    answer: AnswerDoc<'_>,
    read: &mut dyn FnMut(&[u8]),
) -> Result<(), String> {
    // Taken out for the read: a bridge nested inside `read` finds an empty buffer, never a lent one.
    let mut bytes = BridgeGuard(BRIDGE.take());
    bytes.0.clear();
    serde_json::to_writer(&mut bytes.0, answer.tree())
        .map(|()| read(&bytes.0))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) fn bridge_capacity() -> usize {
    BRIDGE.with(|slot| {
        let buf = slot.take();
        let cap = buf.capacity();
        slot.set(buf);
        cap
    })
}

/// The operation bridge (`OperationHandler::read_response_doc`'s default; Stage B: native): `read`
/// is handed the answer's bridge tree written as `serde_json` writes it, the bytes the operation's
/// reader was handed before. The bytes are written into this thread's bridge buffer, reused across
/// answers and cleared per use, so the bridge grows no fresh buffer per answer.
///
/// # Errors
/// The serializer's refusal text.
pub fn read_bridge_answer<R>(
    answer: AnswerDoc<'_>,
    read: impl FnOnce(&[u8]) -> R,
) -> Result<R, String> {
    let mut read = Some(read);
    let mut out = None;
    with_bridge_answer_bytes(answer, &mut |bytes| {
        if let Some(f) = read.take() {
            out = Some(f(bytes));
        }
    })?;
    Ok(out.expect("bridge callback ran once"))
}

/// Test-only: a test's answer tree as the bytes and kept bridge tree an [`AnswerDoc`] reads.
#[cfg(test)]
pub(crate) fn tree_view_answer(body: &serde_json::Value) -> (Vec<u8>, TreeCell) {
    (
        crate::codec::json::legacy::to_vec(body).unwrap_or_default(),
        TreeCell::from(body.clone()),
    )
}

/// Test-only: a test's frame tree as the data and kept bridge tree a [`StreamFrame`] reads.
#[cfg(test)]
fn tree_view_frame(data: &serde_json::Value) -> (String, TreeCell) {
    (
        crate::codec::json::legacy::to_string(data).unwrap_or_default(),
        TreeCell::from(data.clone()),
    )
}

/// SR5 ASK-1: the checked document of an answer, to be read where it lies: `None` unless the shared
/// tree's reader accepts the body (`scan::valid`, its exact refusal set) and the plane's document
/// check does too. A reader takes the default tree read for a `None` body (cold), so every body
/// reads as its tree read reads it.
#[must_use]
pub fn answer_document(body: &[u8]) -> Option<crate::codec::wire::Raw<'_>> {
    let (start, end) = crate::codec::wire::scan::valid_span(body)?;
    Some(crate::codec::wire::Raw::new(&body[start..end]))
}

/// SR5 ASK-1: one value of an answer, read where it lies (a span of [`answer_document`]) or in the
/// plane's tree (the tree read), for a whole-answer reader written once over both. A member the
/// reader still hands to a shared tree reader is [`AnswerValue::tree`]: the member itself in a
/// tree; read from the member's own span for a span (the same parser over the same bytes, so the
/// same subtree), never the whole answer.
pub trait AnswerValue<'a>: crate::codec::wire::Json<'a> {
    /// The value as the plane's tree.
    fn tree(self) -> std::borrow::Cow<'a, crate::codec::json::Value>;
}

impl<'a> AnswerValue<'a> for &'a crate::codec::json::Value {
    fn tree(self) -> std::borrow::Cow<'a, crate::codec::json::Value> {
        std::borrow::Cow::Borrowed(self)
    }
}

impl<'a> AnswerValue<'a> for crate::codec::wire::Raw<'a> {
    fn tree(self) -> std::borrow::Cow<'a, crate::codec::json::Value> {
        std::borrow::Cow::Owned(
            crate::codec::json::parse::<crate::codec::json::Value>(self.bytes())
                .unwrap_or_default(),
        )
    }
}

/// The plane's tree of a whole answer the shared tree holds (`legacy::to_contract`): the tree read
/// of the readers that read the plane's tree (anthropic, responses, cohere), counted in test builds.
/// SR5 ASK-1: their in-place read never takes it.
#[must_use]
pub fn whole_answer_tree(body: &serde_json::Value) -> Option<crate::codec::json::Value> {
    #[cfg(test)]
    answer_tree_count::bump();
    crate::codec::json::legacy::to_contract(body)
}

/// Test-only: how many whole-answer trees of the plane's kind were built on this thread
/// ([`whole_answer_tree`]). SR5 ASK-1: an answer read over spans builds none.
#[cfg(test)]
pub(crate) mod answer_tree_count {
    use std::cell::Cell;

    thread_local! {
        static BUILDS: Cell<usize> = const { Cell::new(0) };
    }

    /// One whole-answer tree was built.
    pub(crate) fn bump() {
        BUILDS.with(|b| b.set(b.get() + 1));
    }

    /// The count since the last [`reset`].
    pub(crate) fn builds() -> usize {
        BUILDS.with(Cell::get)
    }

    /// Start counting from zero.
    pub(crate) fn reset() {
        BUILDS.with(|b| b.set(0));
    }
}

// ------------------------------------------------------------------------------------------------
// A2 RESPONSE READ VIEWS (#13 F4 flip, read side). A view is the checked document where it lies
// (`raw()`, read through `crate::codec::wire::Json`) plus a shared tree built lazily, at most once,
// by the SAME parser and preparation as the tree the reader was handed before (`tree()`, the bridge
// the default reader methods take). Acceptance is decided by a scan with the tree parser's exact
// refusal set, so a frame or answer the tree read refused is still refused, at the same point; once
// every consumer reads `raw()`, `tree()` is never called and nothing builds a DOM.
// ------------------------------------------------------------------------------------------------

/// The cell a view's bridge tree is built into, once. Whoever holds the bytes owns it (one per
/// frame, one per answer) and lends it to the view.
pub type TreeCell = std::sync::OnceLock<serde_json::Value>;

/// The value of `bytes` as it lies, outer JSON whitespace removed, when the shared tree's parser
/// (`legacy::parse::<Value>`) accepts them: `scan::valid` refuses exactly what that parser refuses
/// and allocates nothing.
fn checked_value(bytes: &[u8]) -> Option<crate::codec::wire::Raw<'_>> {
    if !crate::codec::wire::scan::valid(bytes) {
        return None;
    }
    let ws = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let start = bytes.iter().position(|b| !ws(b))?;
    let end = bytes.iter().rposition(|b| !ws(b))?;
    bytes.get(start..=end).map(crate::codec::wire::Raw::new)
}

/// serde_json's arbitrary-precision number marker: an object whose first key decodes to it is read
/// by `serde_json::from_slice::<Value>` (the event-stream payload parser) as a number.
const SERDE_NUMBER_TOKEN: &[u8] = b"$serde_json::private::Number";

/// How a [`StreamFrame`]'s bridge tree is built: exactly as the stream built the tree it handed out.
#[derive(Clone, Copy)]
enum FrameTree<'a> {
    /// An SSE frame's data: `legacy::parse_str`, then the egress dialect's `prepare_stream_event`.
    Sse { egress: &'a str },
    /// An AWS event-stream payload: `serde_json::from_slice`, its `:event-type` header folded in as
    /// the object's `type` member.
    EventStream,
}

/// One far-end stream frame as the response readers are handed it: its event name, its data as a
/// checked document ([`Self::raw`]) and the bridge tree ([`Self::tree`]).
///
/// The bridge tree is the tree the stream built before the view: for an SSE frame the egress
/// dialect's `prepare_stream_event` applied (a Responses frame's top-level `type` set to the event
/// name, its ambiguous usage masked); for an event-stream payload the `:event-type` header folded in
/// as `type`. [`Self::raw`] is the data as the far end wrote it, with neither: a native reader takes
/// the event name from [`Self::event`] and applies the same rules itself.
#[derive(Clone, Copy)]
pub struct StreamFrame<'a> {
    raw: crate::codec::wire::Raw<'a>,
    bytes: &'a [u8],
    event: &'a str,
    build: FrameTree<'a>,
    tree: &'a TreeCell,
}

impl<'a> StreamFrame<'a> {
    /// The SSE frame `data` of `egress`'s stream named `event`, when the shared tree's parser
    /// (`legacy::parse_str::<Value>`) accepts it; `None` exactly where that parse failed.
    #[must_use]
    pub fn sse(egress: &'a str, event: &'a str, data: &'a str, tree: &'a TreeCell) -> Option<Self> {
        Some(Self {
            raw: checked_value(data.as_bytes())?,
            bytes: data.as_bytes(),
            event,
            build: FrameTree::Sse { egress },
            tree,
        })
    }

    /// The event-stream `payload` named `event`, when `serde_json::from_slice::<Value>` accepts it;
    /// `None` exactly where that parse failed. Its acceptance differs from the shared tree parser's
    /// only past serde_json's recursion limit and on its number marker key, so a payload nested that
    /// deep is refused, and one that may spell the marker (cold: the marker itself, or a `\u` escape
    /// that may spell any key) is decided by that parser, whose tree is kept as the bridge tree.
    #[must_use]
    pub fn eventstream(event: &'a str, payload: &'a [u8], tree: &'a TreeCell) -> Option<Self> {
        if busbar_plugin_sdk::json::exceeds_max_depth(payload, SERDE_DEFAULT_DEPTH) {
            return None;
        }
        let raw = checked_value(payload)?;
        let frame = Self {
            raw,
            bytes: payload,
            event,
            build: FrameTree::EventStream,
            tree,
        };
        if contains(payload, SERDE_NUMBER_TOKEN) || contains(payload, b"\\u") {
            let built = frame.build_tree()?;
            let _ = tree.set(built);
        }
        Some(frame)
    }

    /// The frame's event name (the SSE `event:` line, the Responses name read from the data, or the
    /// event-stream `:event-type` header).
    #[must_use]
    pub fn event(self) -> &'a str {
        self.event
    }

    /// The frame's data, checked, as it lies.
    #[must_use]
    pub fn raw(self) -> crate::codec::wire::Raw<'a> {
        self.raw
    }

    /// The bridge tree (see the type's docs), built on first use and shared by every later caller.
    /// TRANSITIONAL: the tree readers' bridge; Stage C deletes it.
    #[cold]
    #[must_use]
    pub fn tree(self) -> &'a serde_json::Value {
        self.tree
            .get_or_init(|| self.build_tree().unwrap_or(serde_json::Value::Null))
    }

    /// The tree exactly as the stream built it before the view (the parse reads the checked value:
    /// outer whitespace parses alike). `None` only where the parser refuses, which a constructed
    /// view has ruled out (the event-stream cold path excepted, which asks it).
    #[cold]
    #[inline(never)]
    fn build_tree(self) -> Option<serde_json::Value> {
        match self.build {
            FrameTree::Sse { egress } => {
                let mut value =
                    crate::codec::json::legacy::parse::<serde_json::Value>(self.raw().bytes())
                        .ok()?;
                crate::codec::registry::prepare_stream_event(
                    egress, self.bytes, self.event, &mut value,
                );
                Some(value)
            }
            FrameTree::EventStream => {
                let mut value =
                    serde_json::from_slice::<serde_json::Value>(self.raw().bytes()).ok()?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert(
                        "type".to_string(),
                        serde_json::Value::String(self.event.to_string()),
                    );
                }
                Some(value)
            }
        }
    }
}

/// Whether `needle` occurs in `haystack`.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// A whole far-end answer as the response readers are handed it: the body as a checked document
/// ([`Self::raw`]) and the bridge tree ([`Self::tree`]): `legacy::parse::<Value>`, then, for a
/// [`Self::masked`] answer, the egress dialect's `mask_ambiguous_usage`, exactly the tree the
/// exchange built before the view.
#[derive(Clone, Copy)]
pub struct AnswerDoc<'a> {
    raw: crate::codec::wire::Raw<'a>,
    bytes: &'a [u8],
    mask: Option<&'a str>,
    tree: &'a TreeCell,
}

impl<'a> AnswerDoc<'a> {
    /// The answer `bytes`, when the shared tree's parser (`legacy::parse::<Value>`) accepts them;
    /// `None` exactly where that parse failed.
    #[must_use]
    pub fn read(bytes: &'a [u8], tree: &'a TreeCell) -> Option<Self> {
        Some(Self {
            raw: checked_value(bytes)?,
            bytes,
            mask: None,
            tree,
        })
    }

    /// The same answer, its bridge tree masked as `egress` masks its ambiguous usage.
    #[must_use]
    pub fn masked(self, egress: &'a str) -> Self {
        Self {
            mask: Some(egress),
            ..self
        }
    }

    /// The answer, checked, as it lies.
    #[must_use]
    pub fn raw(self) -> crate::codec::wire::Raw<'a> {
        self.raw
    }

    /// The answer's bytes as received.
    #[must_use]
    pub fn bytes(self) -> &'a [u8] {
        self.bytes
    }

    /// The bridge tree, built on first use and shared by every later caller. TRANSITIONAL: the tree
    /// readers' bridge; Stage C deletes it.
    #[cold]
    #[must_use]
    pub fn tree(self) -> &'a serde_json::Value {
        self.tree.get_or_init(|| {
            let mut value =
                crate::codec::json::legacy::parse::<serde_json::Value>(self.raw().bytes())
                    .unwrap_or(serde_json::Value::Null);
            if let Some(egress) = self.mask {
                crate::codec::registry::mask_ambiguous_usage(egress, self.bytes(), &mut value);
            }
            value
        })
    }
}

// ---- A2 request-body read seam: the caller's checked document and the one lazily shared bridge
// tree beside it. Every reader of the caller's request takes a [`Doc`]; the tree methods it bridges
// to stay until every reader reads the document natively (#13 F4 Stage C deletes them). ----

/// The caller's request body as a checked document: the bytes as they lie (always the
/// authoritative document), read natively through [`crate::codec::wire::Json`], and beside them
/// the one bridge tree a not-yet-native reader asks for, read on first need and kept, so the body
/// is parsed into a tree at most once however many readers bridge (none, once every reader is
/// native).
#[derive(Clone, Copy)]
pub struct Doc<'a> {
    raw: crate::codec::wire::Raw<'a>,
    tree: &'a std::sync::OnceLock<Option<serde_json::Value>>,
}

impl<'a> Doc<'a> {
    /// The document `raw` (checked: [`crate::codec::wire::document`], or a body the arrival's scan
    /// accepted), its bridge tree kept in `tree` once read (a tree already there is the one read).
    #[must_use]
    pub const fn new(
        raw: crate::codec::wire::Raw<'a>,
        tree: &'a std::sync::OnceLock<Option<serde_json::Value>>,
    ) -> Self {
        Self { raw, tree }
    }

    /// The document where it lies.
    #[must_use]
    pub const fn raw(self) -> crate::codec::wire::Raw<'a> {
        self.raw
    }

    /// BRIDGE ONLY: the document as the plane's request tree, read by the door's own tree reader
    /// (`legacy::parse`) on the first ask and kept for every later one. `None` when that reader
    /// refuses it (a checked document never is).
    #[cold]
    #[inline(never)]
    #[must_use]
    pub fn tree(self) -> Option<&'a serde_json::Value> {
        let raw = self.raw;
        self.tree
            .get_or_init(|| {
                counted_dom();
                crate::codec::json::legacy::parse(raw.bytes()).ok()
            })
            .as_ref()
    }
}

impl core::fmt::Debug for Doc<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.raw.fmt(f)
    }
}

/// An owned request document and its bridge tree: a document the plane writes itself (a
/// multipart field echoed as JSON), or a test's.
#[derive(Debug, Default)]
pub struct DocBuf {
    bytes: Vec<u8>,
    tree: std::sync::OnceLock<Option<serde_json::Value>>,
}

impl DocBuf {
    /// `bytes` held as a document, its tree read on first need.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            tree: std::sync::OnceLock::new(),
        }
    }

    /// Test-only: the document of `tree` as the plane writes it, `tree` itself kept as its bridge
    /// tree (so a bridging reader reads exactly the tree the test built).
    #[cfg(test)]
    #[must_use]
    pub fn of_tree(tree: &serde_json::Value) -> Self {
        Self {
            bytes: crate::codec::json::legacy::to_vec(tree).unwrap_or_default(),
            tree: std::sync::OnceLock::from(Some(tree.clone())),
        }
    }

    /// The document; `None` when the bytes are not one JSON document within the plane's bounds.
    #[must_use]
    pub fn doc(&self) -> Option<Doc<'_>> {
        crate::codec::wire::document(&self.bytes)
            .ok()
            .map(|raw| Doc::new(raw, &self.tree))
    }
}

/// The checked document of `bytes` read with the acceptance of the serde reader a caller read them
/// with before (`serde_json::from_slice`, its recursion limit [`SERDE_DEFAULT_DEPTH`] included), so a
/// reader moved onto the document refuses exactly what it refused: `None` for bytes that reader
/// refuses. Builds no tree.
#[must_use]
pub fn serde_document(bytes: &[u8]) -> Option<crate::codec::wire::Raw<'_>> {
    if busbar_plugin_sdk::json::exceeds_max_depth(bytes, SERDE_DEFAULT_DEPTH)
        || !crate::codec::wire::scan::valid(bytes)
    {
        return None;
    }
    crate::codec::wire::Raw::checked(bytes)
}

/// What a writer's hook rewrite did to the caller's body
/// ([`ProtocolWriter::rewrite_ingress_body_into`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewriteOutcome {
    /// The rewrite has nowhere to go in this body; the body is untouched.
    Refused,
    /// The rewrite applies and leaves every member as it was; nothing was written.
    Unchanged,
    /// The rewritten body was written into the buffer.
    Written,
}

/// The tree bridge of a hook rewrite (the default of
/// [`ProtocolWriter::rewrite_ingress_body_into`]): the body's
/// shared tree and the reply's `messages`/`tools` read as trees, `apply` edits the body's members
/// in place, and every member it changed or removed is spliced into the caller's bytes in `out`
/// (the members it left alone keep their bytes).
pub fn rewrite_by_tree(
    body: Doc<'_>,
    messages: Option<crate::codec::wire::Raw<'_>>,
    tools: Option<crate::codec::wire::Raw<'_>>,
    out: &mut Vec<u8>,
    apply: impl FnOnce(
        &mut serde_json::Map<String, serde_json::Value>,
        &[serde_json::Value],
        &[serde_json::Value],
    ) -> bool,
) -> RewriteOutcome {
    let mut apply = Some(apply);
    rewrite_by_tree_dyn(body, messages, tools, out, &mut |obj, m, t| {
        apply.take().is_some_and(|f| f(obj, m, t))
    })
}

type TreeApply<'a> = dyn FnMut(
        &mut serde_json::Map<String, serde_json::Value>,
        &[serde_json::Value],
        &[serde_json::Value],
    ) -> bool
    + 'a;

#[cold]
#[inline(never)]
fn rewrite_by_tree_dyn(
    body: Doc<'_>,
    messages: Option<crate::codec::wire::Raw<'_>>,
    tools: Option<crate::codec::wire::Raw<'_>>,
    out: &mut Vec<u8>,
    apply: &mut TreeApply<'_>,
) -> RewriteOutcome {
    use busbar_plugin_sdk::spans;
    let list = |items: Option<crate::codec::wire::Raw<'_>>| match items {
        Some(items) if items.is_array() => {
            serde_json::from_slice::<Vec<serde_json::Value>>(items.bytes()).ok()
        }
        _ => Some(Vec::new()),
    };
    let (Some(messages), Some(tools)) = (list(messages), list(tools)) else {
        return RewriteOutcome::Refused;
    };
    let Some(before) = body.tree().and_then(serde_json::Value::as_object) else {
        return RewriteOutcome::Refused;
    };
    let mut obj = before.clone();
    if !apply(&mut obj, &messages, &tools) {
        return RewriteOutcome::Refused;
    }
    let mut set = Vec::new();
    for (key, value) in &obj {
        if before.get(key) != Some(value) {
            match crate::codec::json::legacy::to_vec(value) {
                Ok(bytes) => set.push((key.as_str(), bytes)),
                Err(_) => return RewriteOutcome::Refused,
            }
        }
    }
    let mut edits: Vec<spans::Edit<'_>> = set
        .into_iter()
        .map(|(key, bytes)| spans::Edit::Set(key, bytes.into()))
        .collect();
    edits.extend(
        before
            .keys()
            .filter(|key| !obj.contains_key(key.as_str()))
            .map(|key| spans::Edit::Remove(key.as_str())),
    );
    if edits.is_empty() {
        return RewriteOutcome::Unchanged;
    }
    match spans::apply_top(body.raw().bytes(), &edits) {
        Some(written) => {
            *out = written;
            RewriteOutcome::Written
        }
        None => RewriteOutcome::Refused,
    }
}

/// A hook rewrite that gives the body's top-level `key` the JSON value `write` writes (into the
/// caller's `out`, used first as the value's buffer), every other byte of the body as it lies:
/// [`RewriteOutcome::Unchanged`] when the member already reads the same,
/// [`RewriteOutcome::Refused`] when the body is not one object.
pub fn rewrite_member_into(
    body: Doc<'_>,
    key: &str,
    out: &mut Vec<u8>,
    write: impl FnOnce(&mut Vec<u8>),
) -> RewriteOutcome {
    out.clear();
    write(out);
    finish_rewrite_member(body, key, out)
}

#[inline(never)]
fn finish_rewrite_member(body: Doc<'_>, key: &str, out: &mut Vec<u8>) -> RewriteOutcome {
    let value = core::mem::take(out);
    let value = value.as_slice();
    let raw = body.raw();
    if !raw.is_object() {
        return RewriteOutcome::Refused;
    }
    let Ok(new) = crate::codec::wire::document(value) else {
        return RewriteOutcome::Refused;
    };
    if raw.member(key).is_some_and(|old| old.same(new)) {
        return RewriteOutcome::Unchanged;
    }
    match busbar_plugin_sdk::spans::apply_top(
        raw.bytes(),
        &[busbar_plugin_sdk::spans::Edit::Set(key, value.into())],
    ) {
        Some(written) => {
            *out = written;
            RewriteOutcome::Written
        }
        None => RewriteOutcome::Refused,
    }
}

/// The default hook rewrite over a body's tree ([`ProtocolWriter::rewrite_ingress_body_into`]):
/// a `messages` array is replaced by the reply's and its `tools` are appended (a `tools` array
/// created when absent). `false`: the body has no `messages` array; it is left untouched.
fn rewrite_messages_and_tools(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    messages: &[serde_json::Value],
    tools: &[serde_json::Value],
) -> bool {
    if !obj.get("messages").is_some_and(serde_json::Value::is_array) {
        return false;
    }
    obj.insert(
        "messages".to_string(),
        serde_json::Value::Array(messages.to_vec()),
    );
    if !tools.is_empty() {
        match obj
            .get_mut("tools")
            .and_then(serde_json::Value::as_array_mut)
        {
            Some(existing) => existing.extend(tools.iter().cloned()),
            None => {
                obj.insert(
                    "tools".to_string(),
                    serde_json::Value::Array(tools.to_vec()),
                );
            }
        }
    }
    true
}

// ---- end of the A2 request-body read seam block ----

// ---- Stage C byte-seam helpers: the default error envelope, the bridges a writer still building
// trees calls from its byte methods (Stage B: native), and the test-only tree views. ----

/// The default native error envelope, `{"error":{"message":..,"type":..}}`, appended to `out`
/// (the bytes the tree default wrote: members in key order, strings escaped as the tree writer
/// escapes them).
fn write_default_error_envelope(kind: &str, message: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(b"{\"error\":{\"message\":");
    crate::codec::wire::put_str(out, message);
    out.extend_from_slice(b",\"type\":");
    crate::codec::wire::put_str(out, kind);
    out.extend_from_slice(b"}}");
}

/// The minimum probe request `ping` for `model` through `writer`'s own request write, the model
/// named as a lane that names it in the body would (no other router shaping).
pub fn probe_body_of<W: ProtocolWriter + ?Sized>(
    writer: &W,
    host: &dyn crate::codec::cells::CodecHost,
    ping: &crate::codec::ir::IrRequest,
    model: &str,
) -> Vec<u8> {
    let caps = LaneCaps::default();
    let lane = EgressLane {
        egress: "",
        model,
        caps: &caps,
        shape: crate::sdk::codec::EgressShape {
            names_model: true,
            path_base: false,
        },
    };
    let mut out = Vec::new();
    match writer.write_request_into(host, ping, &lane, &mut out) {
        Ok(()) => out,
        Err(_) => Vec::new(),
    }
}

/// The router's model rewrite on a tree it shapes: a top-level `"model"` string inserted or
/// overwritten with `model`; whether the body changed.
fn rewrite_model_in_tree(body: &mut serde_json::Value, model: &str) -> bool {
    if let Some(obj) = body.as_object_mut() {
        if obj.get("model").and_then(|m| m.as_str()) == Some(model) {
            return false;
        }
        obj.insert("model".to_string(), serde_json::Value::from(model));
        return true;
    }
    false
}

/// A whole answer's `metrics.latencyMs` written into a tree the router holds (Bedrock's
/// per-response metrics): kept when the far end stated an integer one, else the attempt's elapsed
/// time (`0` when the host measured none).
fn inject_latency_metrics(value: &mut serde_json::Value, elapsed_ms: Option<u64>) {
    const FIELD_METRICS: &str = "metrics";
    const FIELD_LATENCY_MS: &str = "latencyMs";
    if value
        .get(FIELD_METRICS)
        .and_then(|m| m.get(FIELD_LATENCY_MS))
        .is_some_and(|ms| ms.is_u64() || ms.is_i64())
    {
        return;
    }
    if let Some(members) = value.as_object_mut() {
        let mut metrics = Vec::new();
        let mut object = crate::codec::wire::Obj::open(&mut metrics);
        object.u64(FIELD_LATENCY_MS, elapsed_ms.unwrap_or(0));
        object.close();
        members.insert(
            String::from(FIELD_METRICS),
            crate::codec::json::legacy::parse(&metrics).unwrap_or_default(),
        );
    }
}

/// Test-only: how many request-body JSON trees (DOMs) this thread's arrivals have built, so a test
/// proves which paths build none (SR5: a same-dialect passthrough builds none).
#[cfg(test)]
pub(crate) mod dom_count {
    use std::cell::Cell;

    thread_local! {
        static BUILDS: Cell<usize> = const { Cell::new(0) };
    }

    /// One request-body DOM was built.
    pub(crate) fn bump() {
        BUILDS.with(|b| b.set(b.get() + 1));
    }

    /// The count since the last [`reset`].
    pub(crate) fn builds() -> usize {
        BUILDS.with(Cell::get)
    }

    /// Start counting from zero.
    pub(crate) fn reset() {
        BUILDS.with(|b| b.set(0));
    }
}

/// Count one request-body DOM build (test builds only).
#[inline]
pub(crate) fn counted_dom() {
    #[cfg(test)]
    dom_count::bump();
}
/// Each frame of `frames` read back as a tree (the tree views of the byte stream write; a frame
/// that does not read back is `null`).
#[cfg(test)]
fn frames_as_trees(frames: &Frames) -> Vec<(String, serde_json::Value)> {
    frames
        .iter()
        .map(|(event, data)| {
            (
                event.to_string(),
                crate::codec::json::legacy::parse::<serde_json::Value>(data).unwrap_or_default(),
            )
        })
        .collect()
}

/// The refusal a test-only tree view answers when the byte write's document does not read back.
#[cfg(test)]
fn tree_view_refusal() -> IrError {
    IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ClientError,
        provider_signal: Some("request encoding failed".into()),
        retry_after: None,
    }
}

/// ProtocolReader extracts signals from wire responses (Stage 1a + 1b): provider-specific
/// normalizers that feed the breaker's Stage 2 classifier.
pub trait ProtocolReader: Send + Sync {
    /// Decode the failure carried in a binary frame header.
    fn framed_error_class(&self, _code: &str) -> busbar_plugin_sdk::upstream::StatusClass {
        busbar_plugin_sdk::upstream::StatusClass::ServerError
    }
    /// Extract raw error info from HTTP response without classifying.
    fn extract_error(
        &self,
        status: StatusCode,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError;

    /// Extract with response heads where the wire protocol carries its identity there.
    fn extract_error_with_head(
        &self,
        status: StatusCode,
        _head: crate::codec::protocol::HeadFields<'_>,
        body: &[u8],
    ) -> crate::sdk::upstream::RawUpstreamError {
        self.extract_error(status, body)
    }

    /// Classify a response into a canonical signal in one call (`extract_error` +
    /// `normalize_raw_error`).
    #[cfg(test)]
    fn classify(&self, status: StatusCode, body: &[u8]) -> CanonicalSignal {
        crate::codec::test_host::classified(&self.extract_error(status, body))
    }

    /// Test-only tree view of [`Self::read_request_doc`]: the test's tree, written as the plane
    /// writes it and kept as the document's bridge tree.
    ///
    /// # Errors
    /// As [`Self::read_request_doc`].
    #[cfg(test)]
    fn read_request(
        &self,
        body: &serde_json::Value,
    ) -> Result<crate::codec::ir::IrRequest, IrError> {
        let buf = DocBuf::of_tree(body);
        match buf.doc() {
            Some(doc) => self.read_request_doc(doc),
            None => Err(crate::codec::dialect::ir_parse_error()),
        }
    }

    /// Read an IR request from the caller's body bytes. The default reads them as
    /// [`read_request_tree`] does and hands the document to [`Self::read_request_doc`].
    ///
    /// # Errors
    /// [`BodyRefused`]: the body is not one JSON document, or this dialect cannot read it.
    fn read_request_body(&self, body: &[u8]) -> Result<crate::codec::ir::IrRequest, BodyRefused> {
        read_request_tree(self, body)
    }

    /// Read an IR request from the caller's checked document. A reader still reading trees reads
    /// the document's shared tree (`doc.tree()`, read once, kept; Stage B: native).
    ///
    /// # Errors
    /// The dialect's refusal.
    fn read_request_doc(&self, doc: Doc<'_>) -> Result<crate::codec::ir::IrRequest, IrError>;

    /// Recover neutral token totals from the original prefix of a non-stream response cut by its
    /// transport.
    fn recover_truncated_usage(
        &self,
        _tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        None
    }

    /// This dialect's non-stream stop-reason field, located structurally (a member name, quotes
    /// included, at a container depth; see [`crate::codec::usage_tail::StopKey`]), which the relay's
    /// incremental [`crate::codec::usage_tail::StopKeyScanner`] reads.
    fn stop_reason_key(&self) -> Option<crate::codec::usage_tail::StopKey> {
        None
    }

    /// Map a raw stop-reason token found under [`Self::stop_reason_key`] exactly as
    /// [`Self::read_response_doc`] maps it.
    fn stop_reason_of_token(&self, _token: &str) -> Option<crate::codec::ir::IrStopReason> {
        None
    }

    /// Test-only tree view of [`Self::recover_response_usage_doc`].
    #[cfg(test)]
    fn recover_response_usage(
        &self,
        body: &serde_json::Value,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        let (bytes, cell) = tree_view_answer(body);
        AnswerDoc::read(&bytes, &cell).and_then(|answer| self.recover_response_usage_doc(answer))
    }

    /// Test-only tree view of [`Self::recover_frame_usage`].
    #[cfg(test)]
    fn recover_stream_usage(
        &self,
        event_type: &str,
        data: &serde_json::Value,
    ) -> Option<ReportedStreamUsage> {
        let (text, cell) = tree_view_frame(data);
        StreamFrame::sse("", event_type, &text, &cell)
            .and_then(|frame| self.recover_frame_usage(frame))
    }

    /// Test-only tree view of one frame's first IR event ([`Self::read_response_events`]).
    #[cfg(test)]
    fn read_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        event_type: &str,
        data: &serde_json::Value,
    ) -> Option<IrStreamEvent> {
        let mut state = crate::codec::ir::StreamDecodeState::default();
        self.read_response_events(host, event_type, data, &mut state)
            .into_iter()
            .next()
    }

    /// Test-only tree view of [`Self::read_response_frame_events`].
    #[cfg(test)]
    fn read_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        event_type: &str,
        data: &serde_json::Value,
        state: &mut crate::codec::ir::StreamDecodeState,
    ) -> Vec<IrStreamEvent> {
        let (text, cell) = tree_view_frame(data);
        let mut events = Vec::new();
        if let Some(frame) = StreamFrame::sse("", event_type, &text, &cell) {
            self.read_response_frame_events(host, frame, state, &mut events);
        }
        events
    }

    /// Whether an event-stream header names a modeled event whose payload must be decoded.
    /// Unknown normal events may carry a future payload format and are skipped before JSON parsing.
    fn reads_eventstream_event(&self, _event_type: &str) -> bool {
        true
    }

    /// The same-dialect read probe. A same-dialect stream relays bytes and reads each frame only for
    /// what the far end reported (the usage it bills) and its terminal error.
    fn same_proto_reads(&self, _event_type: &str, _payload: &[u8]) -> bool {
        true
    }

    /// Test-only tree view of [`Self::read_response_doc`].
    ///
    /// # Errors
    /// As [`Self::read_response_doc`].
    #[cfg(test)]
    fn read_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &serde_json::Value,
    ) -> Result<crate::codec::ir::IrResponse, IrError> {
        let (bytes, cell) = tree_view_answer(body);
        match AnswerDoc::read(&bytes, &cell) {
            Some(answer) => self.read_response_doc(host, answer),
            None => Err(crate::codec::dialect::ir_parse_error()),
        }
    }

    /// Read a whole (non-streaming) response from the provider's body bytes (the crossing read,
    /// the Gemini array answer). A body nested as deep as serde_json's default recursion limit
    /// refuses ([`SERDE_DEFAULT_DEPTH`]) is read by the default tree read, which refuses it as it
    /// always has; every other body goes to [`Self::read_response_answer`]. Readers override that,
    /// not this.
    ///
    /// # Errors
    /// [`BodyRefused`]: the body is not one JSON document, or this dialect cannot read it.
    fn read_response_body(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, BodyRefused> {
        if busbar_plugin_sdk::json::exceeds_max_depth(body, SERDE_DEFAULT_DEPTH) {
            return read_response_tree(self, host, body);
        }
        self.read_response_answer(host, body)
    }

    /// Read a whole response from its bytes within the plane's own bound (the END usage tap reads
    /// with this, as its tree read reads to that bound). The default reads them as
    /// [`read_response_tree`] does and hands the answer to [`Self::read_response_doc`]; a reader
    /// that reads the answer where it lies (design `DESIGN-plane-llm.md` 1.3, W0; SR5 ASK-1)
    /// overrides it.
    ///
    /// # Errors
    /// As [`Self::read_response_body`].
    fn read_response_answer(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
    ) -> Result<crate::codec::ir::IrResponse, BodyRefused> {
        read_response_tree(self, host, body)
    }

    /// Read a whole response whose bytes were already accepted by [`crate::codec::wire::scan::valid_span`],
    /// taking its trimmed [`crate::codec::wire::Raw`] document directly so the body is not scanned twice.
    ///
    /// # Errors
    /// As [`Self::read_response_answer`].
    fn read_response_validated(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        body: &[u8],
        _doc: crate::codec::wire::Raw<'_>,
    ) -> Result<crate::codec::ir::IrResponse, BodyRefused> {
        self.read_response_answer(host, body)
    }

    // --------------------------------------------------------------------------------------------
    // RESPONSE READ SEAM (#13 F4, Stage C): readers are handed the borrowed views ([`StreamFrame`],
    // [`AnswerDoc`]). A reader still reading trees reads the view's lazily built tree (`tree()`,
    // parsed at most once per frame or answer; Stage B: native, reading `raw()`).
    // --------------------------------------------------------------------------------------------

    /// One far-end stream frame read into 0..n IR stream events, threading per-request decode
    /// state (Anthropic is 1:1 and ignores it; OpenAI's flat stream synthesizes block boundaries
    /// from it), appended to `out`: the caller's reused per-frame list, emptied before the read.
    fn read_response_frame_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        frame: StreamFrame<'_>,
        state: &mut crate::codec::ir::StreamDecodeState,
        out: &mut Vec<IrStreamEvent>,
    );

    /// Independently read native reported work when a parsed stream frame produced no
    /// usage-bearing content IR. The default reads none.
    fn recover_frame_usage(&self, _frame: StreamFrame<'_>) -> Option<ReportedStreamUsage> {
        None
    }

    /// Read a whole (non-streaming) response from its view.
    ///
    /// # Errors
    /// The dialect's refusal.
    fn read_response_doc(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        answer: AnswerDoc<'_>,
    ) -> Result<crate::codec::ir::IrResponse, IrError>;

    /// Independently read a complete response's reported usage after its content failed
    /// decoding. The default reads none.
    fn recover_response_usage_doc(
        &self,
        _answer: AnswerDoc<'_>,
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        None
    }

    // ---- end of the response read seam ----

    /// IR-18: the model family that minted the reasoning signatures this reader emits as
    /// `IrDelta::SignatureDelta` on a stream (a delta has no origin of its own).
    fn stream_signature_origin(
        &self,
        _state: &crate::codec::ir::StreamDecodeState,
    ) -> Option<crate::codec::ir::IrSignatureOrigin> {
        None
    }

    /// Clone this reader as a trait object.
    fn clone_box(&self) -> Box<dyn ProtocolReader>;

    /// What a translate attempt cannot carry (`codec::drops`), declared per dialect as data.
    fn grammar(&self) -> &'static crate::codec::ir::drops::Grammar {
        &crate::codec::ir::drops::Grammar::NONE
    }
}

pub trait ProtocolWriter: Send + Sync {
    /// A client needs an explicit terminal IR event to distinguish completion from a cut.
    fn requires_terminal_event(&self) -> bool {
        false
    }

    /// The client carries opaque signatures on tool calls between turns.
    fn carries_tool_signatures(&self) -> bool {
        false
    }

    /// The delta member a plain text delta of stream block `index` is written under, when this
    /// writer's whole answer to that event is the one chunk [`StreamFraming::write_text_chunk`]
    /// frames; `None` (the default) sends every event through
    /// [`Self::write_response_frames`].
    fn stream_text_delta_key(&self, _index: usize) -> Option<&'static str> {
        None
    }

    /// Frame a plain text delta of stream block `index` straight onto `out` as SSE, byte-identical
    /// to [`Self::write_response_frames`] under this writer's own (pass-through) framing and the
    /// SSE frame; `false` (the default): nothing written, the general path frames it.
    fn write_text_delta_sse(&self, _index: usize, _text: &str, _out: &mut Vec<u8>) -> bool {
        false
    }

    /// The upstream path suffix (e.g. "/v1/messages").
    fn upstream_path(&self) -> &str;

    /// THE UPSTREAM PATH for `model`, knowing whether the caller wants a stream, appended to `out`.
    /// The default is [`Self::upstream_path`]; Gemini embeds the model and the stream mode
    /// (`:streamGenerateContent?alt=sse` vs `:generateContent`), Bedrock the model.
    fn write_upstream_path(&self, model: &str, stream: bool, out: &mut String) {
        let _ = (model, stream);
        out.push_str(self.upstream_path());
    }

    /// [`Self::write_upstream_path`] as a fresh string (test view).
    #[cfg(test)]
    fn upstream_path_for_stream(&self, model: &str, stream: bool) -> String {
        let mut out = String::new();
        self.write_upstream_path(model, stream, &mut out);
        out
    }

    /// [`Self::write_upstream_path`] for a single answer, as a fresh string (test view).
    #[cfg(test)]
    fn upstream_path_for(&self, model: &str) -> String {
        self.upstream_path_for_stream(model, false)
    }

    /// Whether this dialect's request body names the model (the router writes the lane's wire
    /// model there, [`rewrite_model_in_tree`] on a tree it shapes). `BedrockWriter` answers `false`:
    /// its model is in the URL.
    fn body_names_model(&self) -> bool {
        true
    }

    /// Test view of the router's model rewrite: [`rewrite_model_in_tree`] when the body names the
    /// model.
    #[cfg(test)]
    fn rewrite_model_if_needed(&self, body: &mut serde_json::Value, model: &str) -> bool {
        self.body_names_model() && rewrite_model_in_tree(body, model)
    }

    /// Test-only tree view of the request write: [`Self::try_write_request_for_lane`], a refusal
    /// read as `null`.
    #[cfg(test)]
    fn write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &LaneCaps,
    ) -> serde_json::Value {
        self.try_write_request_for_lane(host, req, model, caps)
            .unwrap_or_default()
    }

    /// The model-blind, default-capabilities write (test-only tree view).
    #[cfg(test)]
    fn write_request(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
    ) -> serde_json::Value {
        self.write_request_for_lane(host, req, "", &LaneCaps::default())
    }

    /// Whether this dialect's request carries an input image's fidelity (IR-08, `image_url.detail`).
    fn carries_image_detail(&self) -> bool {
        true
    }

    /// The caller controls this writer drops for `req` on cross-protocol egress to a lane with the
    /// declared [`LaneCaps`] (no native representation), appended to `out`: the set
    /// [`Self::write_request_into`] drops. The default drops none.
    fn dropped_egress_controls_for_lane(
        &self,
        req: &crate::codec::ir::IrRequest,
        caps: &LaneCaps,
        out: &mut Vec<&'static str>,
    ) {
        let _ = (req, caps, out);
    }

    /// [`Self::dropped_egress_controls_for_lane`] for `caps`, as a fresh list (test view).
    #[cfg(test)]
    fn dropped_egress_controls_with(
        &self,
        req: &crate::codec::ir::IrRequest,
        caps: &LaneCaps,
    ) -> Vec<&'static str> {
        let mut out = Vec::new();
        self.dropped_egress_controls_for_lane(req, caps, &mut out);
        out
    }

    /// [`Self::dropped_egress_controls_for_lane`] for the default lane, as a fresh list (test view).
    #[cfg(test)]
    fn dropped_egress_controls(&self, req: &crate::codec::ir::IrRequest) -> Vec<&'static str> {
        let mut out = Vec::new();
        self.dropped_egress_controls_for_lane(req, &LaneCaps::default(), &mut out);
        out
    }

    /// Perform the dialect’s `path_base` body reshape,
    /// returning whether the body changed.
    fn reshape_for_path_base(&self, _body: &mut serde_json::Value) -> bool {
        false
    }

    /// IR-18: whether this dialect's signature carrier reads a signature minted by `origin` as its
    /// own.
    fn reads_signature_origin_as_own(&self, _origin: crate::codec::ir::IrSignatureOrigin) -> bool {
        true
    }

    /// Test-only tree view of one event's first frame ([`Self::write_response_events`]).
    #[cfg(test)]
    fn write_response_event(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Option<(String, serde_json::Value)> {
        self.write_response_events(host, ev).into_iter().next()
    }

    /// Test-only tree view of one event's frames ([`Self::try_write_response_events`], a refusal
    /// read as no frames).
    #[cfg(test)]
    fn write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Vec<(String, serde_json::Value)> {
        self.try_write_response_events(host, ev).unwrap_or_default()
    }

    /// Test-only tree view of one IR stream event's frames: those [`Self::write_response_frames`]
    /// wrote, read back.
    ///
    /// # Errors
    /// As [`Self::write_response_frames`].
    #[cfg(test)]
    fn try_write_response_events(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
    ) -> Result<Vec<(String, serde_json::Value)>, IrError> {
        let mut frames = Frames::default();
        self.write_response_frames(host, ev, &mut frames)?;
        Ok(frames_as_trees(&frames))
    }

    /// Test-only tree view of the request write: [`Self::write_request_into`] for a lane with no
    /// router shaping, read back.
    ///
    /// # Errors
    /// The dialect's refusal; an unencodable document as [`tree_view_refusal`].
    #[cfg(test)]
    fn try_write_request_for_lane(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &LaneCaps,
    ) -> Result<serde_json::Value, IrError> {
        let lane = EgressLane {
            egress: "",
            model,
            caps,
            shape: crate::sdk::codec::EgressShape::default(),
        };
        let mut out = Vec::new();
        match self.write_request_into(host, req, &lane, &mut out) {
            Ok(()) => crate::codec::json::legacy::parse::<serde_json::Value>(&out)
                .map_err(|_| tree_view_refusal()),
            Err(WriteRefusal::Ir(error)) => Err(error),
            Err(_) => Err(tree_view_refusal()),
        }
    }

    /// Test-only tree view of the whole-answer write: [`Self::write_response_into`] with no
    /// metrics, read back.
    ///
    /// # Errors
    /// The dialect's refusal; an unencodable document as [`tree_view_refusal`].
    #[cfg(test)]
    fn try_write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<serde_json::Value, IrError> {
        let mut out = Vec::new();
        match self.write_response_into(host, resp, None, &mut out) {
            Ok(()) => crate::codec::json::legacy::parse::<serde_json::Value>(&out)
                .map_err(|_| tree_view_refusal()),
            Err(WriteRefusal::Ir(error)) => Err(error),
            Err(_) => Err(tree_view_refusal()),
        }
    }

    /// Test-only: [`Self::try_write_request_for_lane`] as the contract's tree.
    ///
    /// # Errors
    /// As [`Self::try_write_request_for_lane`].
    #[cfg(test)]
    fn try_write_request_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        model: &str,
        caps: &LaneCaps,
    ) -> Result<Option<busbar_plugin_sdk::json::Value>, IrError> {
        self.try_write_request_for_lane(host, req, model, caps)
            .map(|tree| crate::codec::json::legacy::to_contract(&tree))
    }

    /// Test-only: [`Self::try_write_response`] as the contract's tree.
    ///
    /// # Errors
    /// As [`Self::try_write_response`].
    #[cfg(test)]
    fn try_write_response_contract(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> Result<Option<busbar_plugin_sdk::json::Value>, IrError> {
        self.try_write_response(host, resp)
            .map(|tree| crate::codec::json::legacy::to_contract(&tree))
    }

    /// THE REQUEST WRITE, as bytes: the final egress body for `lane` written onto `out`, the
    /// router's shaping applied in place (the shim keys never written, the lane's `model` and the
    /// `path_base` members written where the tree writer's key order puts them).
    ///
    /// # Errors
    /// [`WriteRefusal`]: the dialect refused the request, or the document does not cross.
    fn write_request_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        req: &crate::codec::ir::IrRequest,
        lane: &EgressLane<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal>;

    /// THE WHOLE-ANSWER WRITE, as bytes: the caller's answer written onto `out`, with `metrics`
    /// (when the caller asked for them) in place.
    ///
    /// # Errors
    /// [`WriteRefusal`]: the dialect refused the answer, or the document does not cross.
    fn write_response_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
        metrics: Option<crate::sdk::codec::ResponseMetrics>,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteRefusal>;

    /// THE STREAM WRITE, as bytes: one IR stream event's wire frames appended to `out`, each
    /// frame's data written as the SSE framer writes it.
    ///
    /// # Errors
    /// The dialect's refusal: an error contributes no frames.
    fn write_response_frames(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ev: &IrStreamEvent,
        out: &mut Frames,
    ) -> Result<(), IrError>;

    /// An encoding error on an already-open stream as this dialect's native error frame, appended
    /// to `out`; `false` (the default): the dialect has none.
    fn encoding_error_frame_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _error: &IrError,
        _out: &mut Frames,
    ) -> bool {
        false
    }

    /// Render a router/forward/auth-layer error as this protocol's native error envelope, appended
    /// to `out`, so a client on the vendor's SDK gets the typed exception it expects. The default
    /// writes `{"error":{"message":..,"type":..}}`.
    fn write_error_into(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _status: u16,
        kind: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        write_default_error_envelope(kind, message, out);
    }

    /// A local encoding refusal, independent of stream identity, appended to `out`. A dialect's
    /// optional error correlation id may be absent when its entropy is unavailable. The default is
    /// [`Self::write_error_into`] for a 500 `server_error`.
    fn encoding_failure_into(&self, host: &dyn crate::codec::cells::CodecHost, out: &mut Vec<u8>) {
        self.write_error_into(
            host,
            500,
            "server_error",
            "identifier entropy unavailable",
            out,
        );
    }

    /// A mid-stream terminal `IrError` framed as this protocol's native in-band stream-error
    /// event, appended to `out`; `false` when the dialect frames none. The default is the first
    /// frame [`Self::write_response_frames`] writes for the error event, or, when that refuses, an
    /// `error` frame carrying [`Self::write_error_into`]'s 500 envelope.
    fn write_error_frame_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
        out: &mut Frames,
    ) -> bool {
        let mut frames = Frames::default();
        match self.write_response_frames(host, &IrStreamEvent::Error(err.clone()), &mut frames) {
            Ok(()) => match frames.iter().next() {
                Some((event, data)) => {
                    out.push(event, |buf| buf.extend_from_slice(data));
                    true
                }
                None => false,
            },
            Err(_) => {
                let message = err
                    .provider_signal
                    .as_deref()
                    .unwrap_or("upstream stream error");
                out.push("error", |buf| {
                    self.write_error_into(host, 500, "server_error", message, buf);
                });
                true
            }
        }
    }

    /// A refusal's whole native answer as bytes: the [`Self::write_error_into`] envelope appended
    /// to `out` and its [`Self::attach_error_response_headers`] head fields added to `headers`.
    /// `false`: no envelope was written (the caller answers its agnostic envelope).
    fn write_error_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        headers: &mut http::HeaderMap,
        out: &mut Vec<u8>,
    ) -> bool {
        let mark = out.len();
        self.write_error_into(host, status, kind, message, out);
        if out.len() == mark {
            return false;
        }
        self.attach_error_response_headers(host, headers, kind, &out[mark..]);
        true
    }

    /// Test-only tree view of [`Self::encoding_error_frame_into`].
    #[cfg(test)]
    fn encoding_error_frame(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        error: &IrError,
    ) -> Option<(String, serde_json::Value)> {
        let mut frames = Frames::default();
        if !self.encoding_error_frame_into(host, error, &mut frames) {
            return None;
        }
        frames_as_trees(&frames).into_iter().next()
    }

    /// Test-only tree view of [`Self::encoding_failure_into`].
    #[cfg(test)]
    fn encoding_failure(&self, host: &dyn crate::codec::cells::CodecHost) -> serde_json::Value {
        let mut out = Vec::new();
        self.encoding_failure_into(host, &mut out);
        crate::codec::json::legacy::parse::<serde_json::Value>(&out).unwrap_or_default()
    }

    /// Map a mid-stream `IrError` to a modeled-exception pair `(exception_name, message)` for
    /// protocols whose stream signals errors with an out-of-band exception frame.
    fn write_response_exception(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _err: &IrError,
    ) -> Option<(String, String)> {
        None
    }

    /// Test-only tree view of [`Self::write_error_frame_into`].
    #[cfg(test)]
    fn write_error_frame(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
    ) -> Option<(String, serde_json::Value)> {
        let mut frames = Frames::default();
        if !self.write_error_frame_into(host, err, &mut frames) {
            return None;
        }
        frames_as_trees(&frames).into_iter().next()
    }

    /// Test-only tree view of the whole-answer write ([`Self::try_write_response`], a refusal read
    /// as `null`).
    #[cfg(test)]
    fn write_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        resp: &crate::codec::ir::IrResponse,
    ) -> serde_json::Value {
        self.try_write_response(host, resp).unwrap_or_default()
    }

    /// Test-only tree view of [`Self::write_error_into`].
    #[cfg(test)]
    fn write_error(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        let mut out = Vec::new();
        self.write_error_into(host, status, kind, message, &mut out);
        crate::codec::json::legacy::parse::<serde_json::Value>(&out).unwrap_or_default()
    }

    /// Test-only: [`Self::write_error`] with the entropy for any minted identifier handed in by the
    /// caller.
    #[cfg(test)]
    fn write_error_from_entropy(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        _entropy: &[u8],
    ) -> serde_json::Value {
        self.write_error(host, status, kind, message)
    }

    /// Attach protocol-specific response headers a native endpoint always carries on an error
    /// response, given the written `envelope` (one JSON document) and canonical `kind`.
    fn attach_error_response_headers(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _headers: &mut http::HeaderMap,
        _kind: &str,
        _envelope: &[u8],
    ) {
    }

    /// When a Bedrock-ingress client asked for a stream but the upstream answered with a buffered
    /// (non-SSE) 2xx, the translated `IrResponse` must be re-emitted as native binary eventstream
    /// frames: a `ConverseStream` decoder cannot parse a bare JSON body. The frames are written onto
    /// `out` (the caller's buffer); `false` (nothing written) when the dialect has no such form.
    fn write_buffered_as_stream(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ir: &crate::codec::ir::IrResponse,
        _elapsed_ms: Option<u64>,
        _out: &mut Vec<u8>,
    ) -> bool {
        false
    }

    /// [`Self::write_buffered_as_stream`] as bytes of their own (`None`: no stream form).
    #[cfg(test)]
    fn wrap_buffered_as_stream(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        ir: &crate::codec::ir::IrResponse,
        elapsed_ms: Option<u64>,
    ) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.write_buffered_as_stream(host, ir, elapsed_ms, &mut out)
            .then_some(out)
    }

    /// Whether this dialect's whole answer carries a per-response `metrics.latencyMs` (Bedrock):
    /// the router writes it into a translated tree it holds ([`inject_latency_metrics`]).
    fn carries_response_metrics(&self) -> bool {
        false
    }

    /// Test view of the metrics injection into a tree: [`inject_latency_metrics`] when the dialect
    /// carries them.
    #[cfg(test)]
    fn inject_response_metrics(&self, value: &mut serde_json::Value, elapsed_ms: Option<u64>) {
        if self.carries_response_metrics() {
            inject_latency_metrics(value, elapsed_ms);
        }
    }

    /// The request-id response header (name, value) to attach to a 2xx/relay response on this
    /// protocol's ingress path, or `None`.
    fn ingress_response_request_id(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _upstream_request_id: Option<&str>,
    ) -> Option<(&'static str, String)> {
        None
    }

    /// Test-only tree view of the one-token "ping" probe request (`ir_encode::ping_request`)
    /// through this dialect's own request write.
    #[cfg(test)]
    fn probe_request(&self, host: &dyn crate::codec::cells::CodecHost) -> serde_json::Value {
        self.write_request(host, &crate::codec::ir_encode::ping_request())
    }

    /// The dialect's minimum probe request for the selected model, written as a real request is
    /// ([`probe_body_of`] over `ir_encode::ping_request`).
    fn probe_body(&self, host: &dyn crate::codec::cells::CodecHost, model: &str) -> Vec<u8> {
        probe_body_of(self, host, &crate::codec::ir_encode::ping_request(), model)
    }

    /// Build the per-stream framing state for this protocol as an ingress (client-facing) writer.
    fn new_stream_framing(&self) -> Box<dyn StreamFraming> {
        Box::new(PassthroughFraming)
    }

    /// Build this protocol's array-stream framer (the JSON-array reframer for a stream delivered as
    /// `[{...},{...}]` instead of SSE), or `None`.
    fn make_array_stream_framer(&self) -> Option<Box<dyn ArrayStreamFramer>> {
        None
    }

    /// Capture the caller's checked request document so this writer can mirror client-set values
    /// the spec requires on the response (OpenAI Responses: `temperature`, `top_p`,
    /// `instructions`, `metadata`, `tool_choice`, `parallel_tool_calls`, `tools`). The default
    /// keeps nothing.
    fn set_request_echo_doc(&self, _ingress_request_body: Doc<'_>) {}

    /// Test-only: [`Self::set_request_echo_doc`] over a test's tree.
    #[cfg(test)]
    fn set_request_echo(&self, ingress_request_body: &serde_json::Value) {
        let buf = DocBuf::of_tree(ingress_request_body);
        if let Some(doc) = buf.doc() {
            self.set_request_echo_doc(doc);
        }
    }

    /// Apply a hook's rewrite reply (its `messages` and `tools`, each an array or absent) to the
    /// caller's body of this dialect, the rewritten body written into `out`. The default replaces
    /// a `messages` array and appends `tools` ([`rewrite_messages_and_tools`], over the body's
    /// shared tree through [`rewrite_by_tree`]).
    fn rewrite_ingress_body_into(
        &self,
        body: Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> RewriteOutcome {
        rewrite_by_tree(body, messages, tools, out, rewrite_messages_and_tools)
    }

    // ---- end of the A2 request-body readers ----

    /// Hand this writer the model a cross-protocol stream reports when the far end names none (the
    /// name the caller sent), for a writer that names the model on frames written before any
    /// `MessageStart` (OpenAI Responses `response.failed`). A model the far end reports wins.
    fn set_reported_model(&self, _model: &str) {}

    /// Hand this writer the request id the caller's answer head states; a terminal error frame that
    /// names a request id names this one.
    fn set_stream_request_id(&self, _id: &str) {}

    /// A same-dialect frame relayed byte-exact past this writer: latch whatever identity a later
    /// synthesized frame must continue. Bounded, never allocating per frame.
    fn observe_relayed_frame(&self, _event_type: &str, _data: &str) {}

    /// Hand this writer the translation cap its plane enforces (`limits.request_body_max_bytes`): the
    /// byte ceiling any one per-item accumulator may reach over a stream.
    fn set_translate_cap(&self, _cap: usize) {}

    /// Retire a source text block while keeping its client item available for citations that
    /// Gemini may send later. Its eventual BlockStop finalizes the item at transport EOF.
    fn defer_text_stop_for_citations(&self, _index: usize) -> bool {
        false
    }

    /// Clone this writer as a trait object.
    fn clone_box(&self) -> Box<dyn ProtocolWriter>;
}

/// Per-stream, ingress-keyed framing state for the shared [`StreamTranslate`], the vtable seam that
/// keeps the translator from naming any protocol's wire shape: the OpenAI per-chunk identity replay
/// and include_usage un-fold, and the Bedrock messageStop/metadata deferral and finish flush, live
/// behind this trait in the owning protocol's module.
pub trait StreamFraming: Send {
    /// Text-delta seam: frame one plain text delta (`key` its delta member, `text` its text) onto
    /// `out` exactly as the writer's chunk, [`Self::edit_frame_bytes`] and the SSE frame together
    /// would, without building the chunk. `false`: this framing has no such path, nothing written.
    fn write_text_chunk(&mut self, _key: &'static str, _text: &str, _out: &mut Vec<u8>) -> bool {
        false
    }

    /// The frame edit, called for each frame [`ProtocolWriter::write_response_frames`] wrote: write
    /// the frame's final data into `out` and answer `true`, or answer `false` to send the writer's
    /// data unchanged (the default). A trailing frame under the same event name (the include_usage
    /// un-fold) goes into `trailing`. `elapsed_ms` is the event's latency on an event-stream
    /// ingress, else `None`.
    fn edit_frame_bytes(
        &mut self,
        _event_type: &str,
        _data: &[u8],
        _elapsed_ms: Option<u64>,
        _out: &mut Vec<u8>,
        _trailing: &mut Vec<u8>,
    ) -> bool {
        false
    }

    /// Test-only tree form of the OpenAI chunk edit (identity replay, include_usage un-fold) the
    /// stream now applies as bytes in [`Self::edit_frame_bytes`]; tests compare the two.
    #[cfg(test)]
    fn on_egress_chunk(&mut self, _chunk: &mut serde_json::Value) -> Option<serde_json::Value> {
        None
    }

    /// Test-only tree form of the Bedrock metadata-metrics edit the stream now applies as bytes
    /// in [`Self::edit_frame_bytes`].
    #[cfg(test)]
    fn inject_streaming_metrics(
        &self,
        _event_type: &str,
        _data: &mut serde_json::Value,
        _elapsed_ms: Option<u64>,
    ) {
    }

    /// Whether to write a message delta after folding its usage into the stream totals.
    fn emit_message_delta(&mut self, _has_stop_reason: bool) -> bool {
        true
    }

    /// Finish seam, called on clean end of stream with the final folded usage.
    fn on_finish(
        &mut self,
        _usage: Option<&crate::codec::ir::IrUsage>,
    ) -> Option<crate::codec::ir::IrStreamEvent> {
        None
    }

    /// Stream-abort seam (eventstream ingress): the error type name this ingress emits as the
    /// terminal frame on an aborted stream (buffer overflow / malformed prelude).
    fn abort_exception_type(&self) -> Option<&'static str> {
        None
    }

    /// Terminal-usage-fold seam (plain SSE ingresses: Anthropic/Gemini/Cohere/Responses). These carry
    /// usage in one terminal `message_delta`.
    fn folds_terminal_usage(&self) -> bool {
        true
    }

    /// Client-intent seam (OpenAI ingress): whether the original client request had
    /// `stream_options.include_usage == true`.
    fn set_client_include_usage(&mut self, _include: bool) {}

    /// Same-protocol edit seam (OpenAI ingress). The same-protocol path re-emits each upstream frame
    /// byte for byte and never routes it through [`Self::edit_frame_bytes`].
    fn same_proto_edit(&self, _payload: &[u8]) -> SameProtoEdit {
        SameProtoEdit::Keep
    }

    /// Whether [`Self::same_proto_edit`] may answer anything but [`SameProtoEdit::Keep`] on this
    /// stream. `false`: every frame is relayed as it came, so a same-protocol stream hands the caller
    /// each piece the far end sent as it arrives (a piece boundary inside a frame too), and reads its
    /// frames on the side.
    fn same_proto_edits(&self) -> bool {
        false
    }
}

/// What a same-protocol relay does to one upstream frame on its way to the client
/// ([`StreamFraming::same_proto_edit`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameProtoEdit {
    /// Re-emit the frame verbatim.
    Keep,
    /// Drop the whole frame.
    Drop,
    /// Re-emit the frame with its top-level `usage` member removed.
    StripUsage,
}

/// A stream writer's per-stream state behind one lock. Writers are `&self` and `Sync` (the
/// [`ProtocolWriter`] trait), so inter-event state lives here.
pub struct StreamCell<T>(std::sync::Mutex<T>);

impl<T> StreamCell<T> {
    /// The cell over `state` (a `const` writer builds its fresh state here).
    pub const fn new(state: T) -> Self {
        StreamCell(std::sync::Mutex::new(state))
    }

    /// The state, locked.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<T: Clone> Clone for StreamCell<T> {
    fn clone(&self) -> Self {
        StreamCell::new(self.lock().clone())
    }
}

/// Stable dense wire indices for blocks this writer actually emits. Closed mappings remain for
/// late citations and cloned stream writers. Isolated event callers that supplied no message start
/// retain their historical input indices; a real message starts dense allocation at zero.
#[derive(Clone)]
pub(crate) struct EmittedBlockIndices {
    indices: std::collections::BTreeMap<usize, usize>,
    finished: bool,
    started: bool,
}

impl EmittedBlockIndices {
    pub(crate) const fn new() -> Self {
        Self {
            indices: std::collections::BTreeMap::new(),
            finished: true,
            started: false,
        }
    }

    /// A duplicate start in an active stream retains its mappings and identity.
    pub(crate) fn begin(&mut self) -> bool {
        if self.started && !self.finished {
            return false;
        }
        self.indices.clear();
        self.finished = false;
        self.started = true;
        true
    }

    pub(crate) fn open(&mut self, index: usize) -> usize {
        let next = if self.started {
            self.indices.len()
        } else {
            index
        };
        *self.indices.entry(index).or_insert(next)
    }

    pub(crate) fn wire(&self, index: usize) -> usize {
        self.mapped(index).unwrap_or(index)
    }

    pub(crate) fn mapped(&self, index: usize) -> Option<usize> {
        self.indices.get(&index).copied()
    }

    pub(crate) fn finish(&mut self) {
        self.finished = true;
    }
}

/// Inert default [`StreamFraming`] for every protocol whose ingress stream has no per-stream
/// framing quirk (Anthropic/Gemini/Cohere/Responses).
pub struct PassthroughFraming;

impl StreamFraming for PassthroughFraming {}

/// Bundled Protocol with name + reader + writer.
pub struct Protocol {
    name: &'static str,

    pub reader: Box<dyn ProtocolReader>,
    pub writer: Box<dyn ProtocolWriter>,
}

impl Clone for Box<dyn ProtocolReader> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

impl Clone for Box<dyn ProtocolWriter> {
    fn clone(&self) -> Self {
        self.clone_box()
    }
}

impl Clone for Protocol {
    fn clone(&self) -> Self {
        Protocol {
            name: self.name,
            reader: self.reader.clone(),
            writer: self.writer.clone(),
        }
    }
}

impl Protocol {
    pub fn new<R, W>(name: &'static str, reader: R, writer: W) -> Self
    where
        R: ProtocolReader + 'static,
        W: ProtocolWriter + 'static,
    {
        Self {
            name,
            reader: Box::new(reader),
            writer: Box::new(writer),
        }
    }

    /// The protocol name as the registry's interned `&'static str`, so a caller outliving the
    /// borrowed lookup key (e.g. a stream body holding the ingress protocol) holds it without allocating.
    pub fn name_static(&self) -> &'static str {
        self.name
    }

    /// This protocol's declaration (the constant facts core reads by field). Always `Some` for a
    /// registered codec protocol; the `Option` mirrors [`crate::codec::decl_of`].
    pub fn decl(&self) -> Option<&'static crate::codec::protocol::ProtocolDecl> {
        crate::codec::decl_of(self.name)
    }

    /// Returns the reader for this protocol.
    pub fn reader(&self) -> &dyn ProtocolReader {
        self.reader.as_ref()
    }

    /// Returns the writer for this protocol.
    pub fn writer(&self) -> &dyn ProtocolWriter {
        self.writer.as_ref()
    }
}

/// Build this protocol's wire codec by name, a `Protocol` instance for paths that translate.
pub fn protocol_for(name: &str) -> Option<Protocol> {
    entry_of(name).map(|d| (d.protocol)())
}

/// One dialect's registration: everything this plane resolves by name, declared in the dialect's
/// own module.
pub struct DialectEntry {
    /// The dialect's declaration (its name is the registry key).
    pub decl: &'static crate::codec::protocol::ProtocolDecl,
    /// Build the dialect's wire codec: a fresh instance per resolution ([`protocol_for`]).
    pub protocol: fn() -> Protocol,
    /// Hand a fresh writer, built on the stack, to the callback ([`with_writer`]).
    pub with_writer: WithWriter,
    /// Hand the (stateless) reader to the callback ([`with_reader`]).
    pub with_reader: WithReader,
    /// The dialect's row of the leaf-op `(operation, protocol)` dispatch.
    pub leaf: &'static crate::codec::leaf_codec::LeafCodecs,
}

/// A dialect's stack-writer callback: builds a fresh writer and hands it to the closure.
pub type WithWriter = fn(&mut dyn FnMut(&dyn ProtocolWriter));

/// A dialect's reader callback: hands its (stateless) reader to the closure.
pub type WithReader = fn(&mut dyn FnMut(&dyn ProtocolReader));

/// The registration of the dialect named `name`, read off [`crate::codec::DIALECTS`]. `None` for a
/// name this plane does not register.
pub fn entry_of(name: &str) -> Option<&'static DialectEntry> {
    crate::codec::DIALECTS
        .iter()
        .copied()
        .chain(crate::codec::registry::CALLERS.iter().map(|c| c.entry))
        .find(|d| d.decl.name == name)
}

/// Run `f` against the named dialect's writer built on the stack, with no `Protocol` and no `Box`.
pub fn with_writer<T>(name: &str, f: impl FnOnce(&dyn ProtocolWriter) -> T) -> Option<T> {
    let entry = entry_of(name)?;
    let mut f = Some(f);
    let mut out = None;
    (entry.with_writer)(&mut |w| out = f.take().map(|f| f(w)));
    out
}

/// The reader twin of [`with_writer`]: the named dialect's reader on the stack (readers are unit
/// structs, so this is a pure dispatch).
pub fn with_reader<T>(name: &str, f: impl FnOnce(&dyn ProtocolReader) -> T) -> Option<T> {
    let entry = entry_of(name)?;
    let mut f = Some(f);
    let mut out = None;
    (entry.with_reader)(&mut |r| out = f.take().map(|f| f(r)));
    out
}

/// The same protocol-local extraction with borrowed response heads, consumed synchronously.
pub fn protocol_error_with_head(
    name: &str,
    status: u16,
    head: crate::codec::protocol::HeadFields<'_>,
    body: &[u8],
) -> crate::sdk::upstream::RawUpstreamError {
    with_reader(name, |r| {
        r.extract_error_with_head(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            head,
            body,
        )
    })
    .unwrap_or_else(|| crate::sdk::upstream::RawUpstreamError::from_status(status))
}

pub struct DialectRef(&'static str);

/// Construct the neutral [`DialectCodec`] facade for a named dialect, `const` so each dialect's
/// `ProtocolDecl::codec` can point at a `static` of it.
pub const fn dialect_ref(name: &'static str) -> DialectRef {
    DialectRef(name)
}

impl DialectCodec for DialectRef {
    fn probe_body(&self, host: &dyn crate::codec::cells::CodecHost, model: &str) -> Vec<u8> {
        with_writer(self.0, |w| w.probe_body(host, model)).unwrap_or_default()
    }
    fn recover_truncated_usage(
        &self,
        tail: &[u8],
    ) -> Option<busbar_plugin_sdk::billing::TokenUsage> {
        with_reader(self.0, |r| r.recover_truncated_usage(tail)).flatten()
    }
    fn ingress_response_request_id(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        upstream_request_id: Option<&str>,
    ) -> Option<(&'static str, String)> {
        with_writer(self.0, |w| {
            w.ingress_response_request_id(host, upstream_request_id)
        })
        .flatten()
    }
    #[cfg(test)]
    fn write_error(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
    ) -> serde_json::Value {
        with_writer(self.0, |w| w.write_error(host, status, kind, message)).unwrap_or_default()
    }
    fn write_response_exception(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
    ) -> Option<(String, String)> {
        with_writer(self.0, |w| w.write_response_exception(host, err)).flatten()
    }
    fn inject_response_metrics(&self, value: &mut serde_json::Value, elapsed_ms: Option<u64>) {
        if with_writer(self.0, |w| w.carries_response_metrics()).unwrap_or(false) {
            inject_latency_metrics(value, elapsed_ms);
        }
    }
    fn write_error_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        status: u16,
        kind: &str,
        message: &str,
        fields: &mut Vec<(String, Vec<u8>)>,
        out: &mut Vec<u8>,
    ) -> bool {
        let mut headers = http::HeaderMap::new();
        let written = with_writer(self.0, |w| {
            w.write_error_response(host, status, kind, message, &mut headers, out)
        });
        fields.extend(
            headers
                .iter()
                .map(|(n, v)| (n.as_str().to_string(), v.as_bytes().to_vec())),
        );
        // No writer by this name: the envelope is the empty tree, written as `null` (as the tree
        // path wrote it).
        written.unwrap_or_else(|| {
            out.extend_from_slice(b"null");
            true
        })
    }
    fn write_error_frame_into(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        err: &IrError,
        out: &mut Frames,
    ) -> bool {
        with_writer(self.0, |w| w.write_error_frame_into(host, err, out)).unwrap_or(false)
    }
    #[cfg(test)]
    fn error_response_fields(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        kind: &str,
        envelope: &serde_json::Value,
    ) -> Vec<(String, Vec<u8>)> {
        let mut headers = http::HeaderMap::new();
        let envelope = crate::codec::json::legacy::to_vec(envelope).unwrap_or_default();
        with_writer(self.0, |w| {
            w.attach_error_response_headers(host, &mut headers, kind, &envelope)
        });
        headers
            .iter()
            .map(|(n, v)| (n.as_str().to_string(), v.as_bytes().to_vec()))
            .collect()
    }
    fn make_array_stream_framer(&self) -> Option<Box<dyn ArrayStreamFramer>> {
        with_writer(self.0, |w| w.make_array_stream_framer()).flatten()
    }
    fn write_upstream_path(&self, model: &str, stream: bool, out: &mut String) {
        with_writer(self.0, |w| w.write_upstream_path(model, stream, out));
    }
    fn rewrite_model_if_needed(&self, body: &mut serde_json::Value, model: &str) -> bool {
        with_writer(self.0, |w| w.body_names_model()).unwrap_or(false)
            && rewrite_model_in_tree(body, model)
    }
    fn reshape_for_path_base(&self, body: &mut serde_json::Value) -> bool {
        with_writer(self.0, |w| w.reshape_for_path_base(body)).unwrap_or(false)
    }
    // A2 request-body read seam forwarder.
    fn rewrite_ingress_body_into(
        &self,
        body: Doc<'_>,
        messages: Option<crate::codec::wire::Raw<'_>>,
        tools: Option<crate::codec::wire::Raw<'_>>,
        out: &mut Vec<u8>,
    ) -> RewriteOutcome {
        with_writer(self.0, |w| {
            w.rewrite_ingress_body_into(body, messages, tools, out)
        })
        .unwrap_or(RewriteOutcome::Refused)
    }
}

/// The ingress protocol's native tool-call id prefix, used by [`ToolIdRemap`] to reshape a foreign
/// egress tool id.
pub fn native_tool_id_prefix(protocol_name: &str) -> Option<&'static str> {
    crate::codec::decl_of(protocol_name).and_then(|d| d.native_tool_id_prefix)
}

/// Marker segment in a busbar-minted tool id, so the request-side reverse can tell a reshaped id from
/// a client-authored one and recover the original egress id with no cross-request state.
pub const TOOL_ID_REMAP_MARKER: &str = "bb1";

// Vendored botocore ToolUseId: 1..=64 characters matching [a-zA-Z0-9_.:-]+.
const BEDROCK_TOOL_ID_MAX: usize = 64;
const BEDROCK_LITERAL: char = '.';
const BEDROCK_BASE64: char = ':';
const BEDROCK_ESCAPE: char = '_';
const BEDROCK_TOOL_ID_REFUSAL: &str = "tool call ID cannot be represented in a Bedrock toolUseId";

fn bedrock_id_literal(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn bedrock_hex_limit(prefix: &str) -> usize {
    (BEDROCK_TOOL_ID_MAX - prefix.len() - TOOL_ID_REMAP_MARKER.len()) / 2
}

/// Per-request / per-stream tool-id remap, applied only at the cross-protocol seam (ingress !=
/// egress); same-protocol passthrough never constructs one.
///
/// Forward (response): a foreign egress tool id usually becomes `<prefix><MARKER><hex(egress_id)>`, so
/// an OpenAI `call_…` reaches an Anthropic client as a native `toolu_…` (a foreign one is a proxy
/// tell). The encoding is a pure function of the id, so the remap keeps no state: each id is
/// rewritten in place in its own buffer. Once hex exceeds Bedrock's wire limit, valid native
/// IDs can pass through. Nonhex tags inside the existing bb1 namespace distinguish literals,
/// unpadded base64url, and escaped native IDs. Unrepresentable IDs refuse translation.
///
/// Reverse (next request): the client echoes the native id in a `tool_result`;
/// [`decode_native_tool_id`] decodes the marked payload to the original egress id. An id
/// without the marker is client-authored (or same-protocol) and passes through.
#[derive(Default)]
pub struct ToolIdRemap {}

/// The retention bound a [`ToolIdRemap`] must stay under. It retains nothing, so it is trivially met.
#[cfg(test)]
pub const TOOL_ID_REMAP_MAX_MEMO: usize = crate::codec::ir::dialect::MAX_OPEN_TOOL_CALLS;

/// Rewrite `id` in place to `<prefix><MARKER><lowercase hex(id)>`, growing its own buffer (no second
/// string). Hex digits are written from the back: the hex pair of byte `i` lands at
/// `head + 2i >= i`, so every source byte is read before its slot is overwritten.
fn encode_native_in_place(prefix: &str, id: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let head = prefix.len() + TOOL_ID_REMAP_MARKER.len();
    let len = id.len();
    let mut bytes = std::mem::take(id).into_bytes();
    bytes.resize(head + 2 * len, 0);
    for i in (0..len).rev() {
        let b = bytes[i];
        bytes[head + 2 * i] = HEX[usize::from(b >> 4)];
        bytes[head + 2 * i + 1] = HEX[usize::from(b & 0x0f)];
    }
    bytes[..prefix.len()].copy_from_slice(prefix.as_bytes());
    bytes[prefix.len()..head].copy_from_slice(TOOL_ID_REMAP_MARKER.as_bytes());
    // Always valid: the prefix and marker are `&str` and the tail is ASCII hex.
    *id = String::from_utf8(bytes).unwrap_or_default();
}

impl ToolIdRemap {
    /// Reshape one egress tool id into the ingress protocol's native form (deterministic).
    #[cfg(test)]
    pub fn native_for(&mut self, ingress_protocol: &str, egress_id: &str) -> String {
        let mut id = String::from(egress_id);
        self.remap_id(ingress_protocol, &mut id)
            .expect("representable test tool ID");
        id
    }

    /// Reshape one egress tool id, in place, into the ingress protocol's native form.
    pub fn remap_id(
        &mut self,
        ingress_protocol: &str,
        id: &mut String,
    ) -> Result<(), &'static str> {
        let Some(prefix) = native_tool_id_prefix(ingress_protocol) else {
            return Ok(());
        };
        if ingress_protocol == PROTO_BEDROCK && id.is_empty() {
            return Err(BEDROCK_TOOL_ID_REFUSAL);
        }
        if ingress_protocol != PROTO_BEDROCK || id.len() <= bedrock_hex_limit(prefix) {
            encode_native_in_place(prefix, id);
            return Ok(());
        }

        if id.len() > BEDROCK_TOOL_ID_MAX {
            return Err(BEDROCK_TOOL_ID_REFUSAL);
        }
        let literal = bedrock_id_literal(id);
        let head = prefix.len() + TOOL_ID_REMAP_MARKER.len();
        if literal && id.starts_with(prefix) {
            if decode_native_tool_id(ingress_protocol, id).is_some() {
                // A genuine provider ID that looks minted must survive the one decode on
                // the next request. Insert one escape, including for an already escaped ID.
                if id.len() == BEDROCK_TOOL_ID_MAX {
                    return Err(BEDROCK_TOOL_ID_REFUSAL);
                }
                id.insert(head, BEDROCK_ESCAPE);
            }
            return Ok(());
        }

        let capacity = BEDROCK_TOOL_ID_MAX - head - 1;
        if id.len() > capacity {
            return Err(BEDROCK_TOOL_ID_REFUSAL);
        }
        let marker = if literal {
            BEDROCK_LITERAL
        } else if id.len() <= capacity * 3 / 4 {
            *id = URL_SAFE_NO_PAD.encode(id.as_bytes());
            BEDROCK_BASE64
        } else {
            return Err(BEDROCK_TOOL_ID_REFUSAL);
        };
        id.insert(0, marker);
        id.insert_str(0, TOOL_ID_REMAP_MARKER);
        id.insert_str(0, prefix);
        Ok(())
    }

    /// Rewrite every tool id in a non-stream `IrResponse` to the ingress-native form (in place).
    pub fn remap_response(
        &mut self,
        ingress_protocol: &str,
        ir: &mut crate::codec::ir::IrResponse,
    ) -> Result<(), &'static str> {
        for block in &mut ir.content {
            self.remap_block(ingress_protocol, block)?;
        }
        Ok(())
    }

    /// Rewrite every tool id in a streaming `IrStreamEvent` to the ingress-native form (in place).
    pub fn remap_event(
        &mut self,
        ingress_protocol: &str,
        event: &mut crate::codec::ir::IrStreamEvent,
    ) -> Result<(), &'static str> {
        if let crate::codec::ir::IrStreamEvent::BlockStart {
            block: crate::codec::ir::IrBlockMeta::ToolUse { id, .. },
            ..
        } = event
        {
            self.remap_id(ingress_protocol, id)?;
        }
        Ok(())
    }

    fn remap_block(
        &mut self,
        ingress_protocol: &str,
        block: &mut crate::codec::ir::IrBlock,
    ) -> Result<(), &'static str> {
        match block {
            crate::codec::ir::IrBlock::ToolUse { id, .. } => {
                self.remap_id(ingress_protocol, id)?;
            }
            crate::codec::ir::IrBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => {
                self.remap_id(ingress_protocol, tool_use_id)?;
                for inner in content {
                    self.remap_block(ingress_protocol, inner)?;
                }
            }
            crate::codec::ir::IrBlock::Text { .. }
            | crate::codec::ir::IrBlock::Thinking { .. }
            | crate::codec::ir::IrBlock::Image { .. }
            | crate::codec::ir::IrBlock::Media { .. }
            | crate::codec::ir::IrBlock::Json(_)
            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
        }
        Ok(())
    }
}

/// Recover the original egress tool id from a busbar-reshaped native id (the exact reverse of
/// [`ToolIdRemap::remap_id`]): `Some(original)` when `id` carries the marker after the ingress
/// protocol's own native prefix and the payload is a valid encoding, else `None` (pass through).
pub fn decode_native_tool_id(ingress_protocol: &str, id: &str) -> Option<String> {
    let prefix = native_tool_id_prefix(ingress_protocol)?;
    let payload = id
        .strip_prefix(prefix)?
        .strip_prefix(TOOL_ID_REMAP_MARKER)?;
    if ingress_protocol != PROTO_BEDROCK || id.len() > BEDROCK_TOOL_ID_MAX {
        // Previously emitted oversized bb1 hex IDs in conversation history still reverse.
        return decode_tool_id_hex(payload);
    }

    // Every escape wraps a previously decodable native ID that overflowed legacy hex.
    // Validate the innermost spelling once; on this request unwrap only the outer escape.
    let inner = payload.trim_start_matches(BEDROCK_ESCAPE);
    if let Some(escaped) = payload.strip_prefix(BEDROCK_ESCAPE) {
        let inner_len = prefix.len() + TOOL_ID_REMAP_MARKER.len() + inner.len();
        if inner_len <= bedrock_hex_limit(prefix) {
            return None;
        }
        decode_bedrock_tool_id_payload(prefix, inner)?;
        return Some(format!("{prefix}{TOOL_ID_REMAP_MARKER}{escaped}"));
    }
    decode_bedrock_tool_id_payload(prefix, payload)
}

fn decode_bedrock_tool_id_payload(prefix: &str, payload: &str) -> Option<String> {
    if let Some(literal) = payload.strip_prefix(BEDROCK_LITERAL) {
        return (literal.len() > bedrock_hex_limit(prefix)
            && !literal.starts_with(prefix)
            && bedrock_id_literal(literal))
        .then(|| literal.to_owned());
    }
    if let Some(encoded) = payload.strip_prefix(BEDROCK_BASE64) {
        let original = String::from_utf8(URL_SAFE_NO_PAD.decode(encoded).ok()?).ok()?;
        return (original.len() > bedrock_hex_limit(prefix) && !bedrock_id_literal(&original))
            .then_some(original);
    }
    decode_tool_id_hex(payload)
}

fn decode_tool_id_hex(hexpart: &str) -> Option<String> {
    if hexpart.is_empty() {
        return None;
    }

    if !hexpart
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let bytes = busbar_plugin_sdk::codec::hex_decode(hexpart.as_bytes())?.into_vec();
    String::from_utf8(bytes).ok()
}

/// Walk a request-body IR (messages, blocks, recursing into `ToolResult.content`) and decode any
/// busbar-reshaped tool id to the original egress id, so a `tool_result` echoed after a
/// cross-protocol response references the id the egress backend issued.
pub fn decode_request_tool_ids(
    ingress_protocol: &str,
    messages: &mut [crate::codec::ir::IrMessage],
) {
    fn walk(ingress_protocol: &str, block: &mut crate::codec::ir::IrBlock) {
        match block {
            crate::codec::ir::IrBlock::ToolUse { id, .. } => {
                if let Some(orig) = decode_native_tool_id(ingress_protocol, id) {
                    *id = orig;
                }
            }
            crate::codec::ir::IrBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => {
                if let Some(orig) = decode_native_tool_id(ingress_protocol, tool_use_id) {
                    *tool_use_id = orig;
                }
                for inner in content {
                    walk(ingress_protocol, inner);
                }
            }
            crate::codec::ir::IrBlock::Text { .. }
            | crate::codec::ir::IrBlock::Thinking { .. }
            | crate::codec::ir::IrBlock::Image { .. }
            | crate::codec::ir::IrBlock::Media { .. }
            | crate::codec::ir::IrBlock::Json(_)
            | crate::codec::ir::IrBlock::HostedToolRecord { .. } => {}
        }
    }
    for msg in messages {
        for block in &mut msg.content {
            walk(ingress_protocol, block);
        }
    }
}
