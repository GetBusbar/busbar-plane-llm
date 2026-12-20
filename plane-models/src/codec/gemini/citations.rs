//! Gemini citation offsets (UTF-8 bytes on the wire, characters in the IR) and the
//! `citationMetadata` / `groundingMetadata` read and write.

use super::{
    FIELD_CITATION_METADATA, FIELD_CITATION_SOURCES, FIELD_END_INDEX, FIELD_PARTS,
    FIELD_RETRIEVED_CONTEXT, FIELD_START_INDEX, FIELD_THOUGHT, FIELD_URI,
};
use crate::codec::ir::stream_state::{CitationState, PartSpan, SourceOccurrences};
use crate::codec::ir::{IrCitation, IrGeminiCitationSource, IrJson};
use crate::codec::json::RawJson;
use crate::codec::keys;
use crate::codec::wire::{Raw, Scratch, Str};
use std::collections::BTreeMap;

/// Byte-to-character offset index for one response text, built in one ordered pass over
/// `char_indices()` and answering each citation offset by binary search.
pub(super) struct GeminiCharIndex<'a> {
    text: &'a str,
    /// Byte offset of character `k * CHAR_MARK_STRIDE` for every such character, ascending. A lookup
    /// binary-searches the marks and walks at most one stride, so it holds one `usize` per stride.
    marks: std::borrow::Cow<'a, [usize]>,
}

/// Characters between two marks of a [`GeminiCharIndex`].
pub(super) const CHAR_MARK_STRIDE: usize = 64;

#[cfg(test)]
include!("tests/citations_chars_walked_helper.rs");

#[inline]
fn walked(n: usize) {
    #[cfg(test)]
    CHARS_WALKED.with(|w| w.set(w.get().saturating_add(n)));
    let _ = n;
}

/// Extend the marks of an append-only text by `appended`, the bytes now following the `base` bytes
/// already indexed (`chars` characters).
pub(super) fn extend_char_marks(
    marks: &mut Vec<usize>,
    chars: &mut usize,
    base: usize,
    appended: &str,
) {
    for (b, _) in appended.char_indices() {
        if chars.is_multiple_of(CHAR_MARK_STRIDE) {
            marks.push(base + b);
        }
        *chars += 1;
    }
    walked(appended.len());
}

impl<'a> GeminiCharIndex<'a> {
    /// The single ordered pass; `char_indices()` ascends, so the marks are sorted by construction.
    /// The marks are written straight into the index's own storage.
    pub(super) fn build(text: &'a str) -> Self {
        let mut index = Self {
            text,
            marks: std::borrow::Cow::Owned(Vec::new()),
        };
        if let std::borrow::Cow::Owned(marks) = &mut index.marks {
            let mut chars = 0;
            extend_char_marks(marks, &mut chars, 0, text);
        }
        index
    }

    /// The index over a stream's anchor text whose marks were kept as it grew
    /// ([`extend_char_marks`]); no walk of the text.
    pub(super) fn from_marks(text: &'a str, marks: &'a [usize]) -> Self {
        Self {
            text,
            marks: std::borrow::Cow::Borrowed(marks),
        }
    }

    /// The character offset for a wire byte offset.
    pub(super) fn char_offset(&self, byte_idx: i64) -> i64 {
        let target = (byte_idx.max(0) as usize).min(self.text.len());

        let k = self.marks.partition_point(|&s| s <= target);
        if k == 0 {
            return 0;
        }
        let base = self.marks[k - 1];
        let mut before = (k - 1) * CHAR_MARK_STRIDE;
        let mut boundary = target == self.text.len();

        let mut steps = 0usize;
        for (b, _) in self.text[base..].char_indices() {
            steps += 1;
            let start = base + b;
            if start >= target {
                boundary = boundary || start == target;
                break;
            }
            before += 1;
        }
        walked(steps);
        if boundary {
            before as i64
        } else {
            before.saturating_sub(1) as i64
        }
    }

    /// The byte offset of a character offset (inverse; `gemini_char_offset_to_byte`'s answer): a
    /// negative offset clamps to 0, one at or past the character count to `text.len()`.
    pub(super) fn byte_offset(&self, char_idx: i64) -> i64 {
        let c = char_idx.max(0) as usize;
        let Some(&base) = self.marks.get(c / CHAR_MARK_STRIDE) else {
            return self.text.len() as i64;
        };
        let within = c % CHAR_MARK_STRIDE;
        walked(within + 1);
        match self.text[base..].char_indices().nth(within) {
            Some((b, _)) => (base + b) as i64,
            None => self.text.len() as i64,
        }
    }
}

/// [`read_gemini_streamed_citations_into`] as a list of its own: `Err` holds the citations of a
/// read that first lost retention.
#[cfg(test)]
pub(super) fn read_gemini_streamed_citations(
    candidate: Raw<'_>,
    text: &str,
    marks: &[usize],
    state: &mut CitationState,
    cloned_bytes: &mut usize,
    scratch: &mut Scratch,
) -> Result<Vec<crate::codec::ir::IrCitation>, Vec<crate::codec::ir::IrCitation>> {
    let mut out = Vec::new();
    if read_gemini_streamed_citations_into(
        candidate,
        text,
        marks,
        state,
        cloned_bytes,
        scratch,
        &mut out,
    ) {
        Err(out)
    } else {
        Ok(out)
    }
}

/// The stream's read: `text` is the answer streamed so far and `marks` the index kept as it grew
/// ([`extend_char_marks`]), so a citation chunk converts without walking the answer. The citations
/// are appended to `out` (the stream's reused per-frame list); `true` when this read is the first to
/// lose retention, a loss the caller reports.
pub(super) fn read_gemini_streamed_citations_into(
    candidate: Raw<'_>,
    text: &str,
    marks: &[usize],
    state: &mut CitationState,
    cloned_bytes: &mut usize,
    scratch: &mut Scratch,
    out: &mut Vec<crate::codec::ir::IrCitation>,
) -> bool {
    let anchor = Anchor {
        text: Some(text),
        index: std::cell::OnceCell::from(GeminiCharIndex::from_marks(text, marks)),
    };

    let sources = array(
        candidate
            .member(FIELD_CITATION_METADATA)
            .and_then(|metadata| metadata.member(FIELD_CITATION_SOURCES)),
    );
    if let Some(sources) = sources {
        state.read_sources(sources, &anchor, out, scratch);
    }
    if state.overflowed {
        return state.retention_loss();
    }
    let gm = candidate.member(FIELD_GROUNDING_METADATA);
    let new_chunks = array(gm.and_then(|g| g.member(FIELD_GROUNDING_CHUNKS)));
    let accepted_from = state.chunks.len();
    let mut ready = std::mem::take(&mut state.text_ready);
    // Gemini numbers groundingChunks across all responses in delivery order. Equal chunks,
    // including entries in byte-identical declarations, still occupy separate positions.
    for chunk in new_chunks.into_iter().flat_map(Raw::elems) {
        let chunk = captured(chunk, scratch);
        if !state.retain(chunk_size(&chunk)) {
            break;
        }
        let index = state.chunks.len();
        state.chunks.push(chunk);
        if let Some(segments) = state.pending.remove(&index) {
            for segment in segments {
                state.wait_for_text((index, segment), &mut ready);
            }
        }
    }
    let supports = array(gm.and_then(|g| g.member("groundingSupports")));
    let supports_empty = supports.is_none_or(|s| s.elems().next().is_none());
    let source_count = out.len();
    for support in supports.into_iter().flat_map(Raw::elems) {
        state.register_support(GroundingSupport::borrow(support), &mut ready, scratch);
        if state.overflowed {
            break;
        }
    }
    if !state.overflowed {
        if supports_empty {
            // New registry entries already matched to a pending span need no source-only copy.
            for (i, chunk) in state.chunks.iter().enumerate().skip(accepted_from) {
                if state
                    .linked
                    .range((i, 0)..=(i, usize::MAX))
                    .next()
                    .is_none()
                    && !push_grounding_source(chunk, cloned_bytes, out)
                {
                    break;
                }
            }
        }
        for (chunk, segment) in ready {
            if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
                break;
            }
            state.emit_grounding(
                chunk,
                segment,
                anchor.index().expect("stream answer"),
                out,
                cloned_bytes,
            );
        }
        if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
            report_grounding_clone_loss();
        }
    }
    if state.overflowed {
        // A later support can exhaust retention after earlier ones appended citations. Keep
        // legacy sources, but never expose partial grounding from a lossy call.
        out.truncate(source_count);
        return state.retention_loss();
    }
    false
}

/// `value` when it is an array.
fn array(value: Option<Raw<'_>>) -> Option<Raw<'_>> {
    value.filter(|value| value.is_array())
}

/// A value of the candidate as the IR keeps it: its canonical text (`null` when unreadable).
fn captured(value: Raw<'_>, scratch: &mut Scratch) -> RawJson {
    RawJson::capture(value, scratch).unwrap_or_else(RawJson::null)
}

/// What a kept value weighs against the grounding bounds: its canonical text's length (the size
/// the tree it replaced serialized to).
fn chunk_size(value: &RawJson) -> usize {
    value.canon().bytes().len()
}

/// A kept value's canonical text, the identity a repeated source or segment is known by.
fn identity(value: &RawJson) -> &str {
    core::str::from_utf8(value.canon().bytes()).unwrap_or_default()
}

/// What one retained segment weighs beside its text (the tree node it once was).
const SEGMENT_NODE_BYTES: usize = 4 * std::mem::size_of::<usize>();

/// The hash a retained segment is indexed by: one fixed-seed hash of its identity, for this
/// stream's index only (never on the wire).
fn segment_hash(identity: &str) -> u64 {
    use std::hash::BuildHasher as _;
    foldhash::fast::FixedState::default().hash_one(identity)
}

impl CitationState {
    /// Whether this retention loss is the stream's first, the one its caller reports.
    fn retention_loss(&mut self) -> bool {
        !std::mem::replace(&mut self.loss_reported, true)
    }

    fn retain(&mut self, bytes: usize) -> bool {
        retain_grounding(&mut self.retained_bytes, &mut self.overflowed, bytes)
    }

    pub(super) fn retain_text_fragment(&mut self, retained: usize, incoming: usize) -> bool {
        self.text_truncated |= self.overflowed
            || retained.saturating_add(incoming)
                > crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT;
        !self.text_truncated
    }

    fn report_source_loss(&mut self, reason: &'static str) {
        if !self.source_loss_reported {
            self.source_loss_reported = true;
            crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("candidates[].citationMetadata.citationSources"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [],
                "{reason}"
            );
        }
    }

    fn read_sources(
        &mut self,
        sources: Raw<'_>,
        anchor: &Anchor<'_>,
        out: &mut Vec<crate::codec::ir::IrCitation>,
        scratch: &mut Scratch,
    ) {
        self.source_lists += 1;
        for source in sources.elems() {
            if self.text_truncated || self.overflowed {
                let retained = self.indexed_bytes as u64;
                if source
                    .member(FIELD_START_INDEX)
                    .and_then(Raw::as_u64)
                    .is_some_and(|start| start >= retained)
                    || source
                        .member(FIELD_END_INDEX)
                        .and_then(Raw::as_u64)
                        .is_some_and(|end| end > retained)
                {
                    self.report_source_loss(
                        "citation coordinates exceed the retained answer prefix",
                    );
                    continue;
                }
            }
            let text = captured(source, scratch);
            let size = chunk_size(&text);
            if size <= MAX_GROUNDING_CLONE_BYTES {
                // The registry owns a new source's captured text (its identity); the citation
                // emitted for it holds the IR's own copy. A repeat's capture moves into its
                // citation.
                let (entry, text) = if self.sources.contains_key(identity(&text).as_bytes()) {
                    (self.sources.get_mut(identity(&text).as_bytes()), text)
                } else {
                    let bytes = size + std::mem::size_of::<(String, SourceOccurrences)>();
                    if reserve_bytes(&mut self.retained_bytes, bytes) {
                        let cited = text.clone();
                        (Some(self.sources.entry(text).or_default()), cited)
                    } else {
                        (None, text)
                    }
                };
                if let Some(entry) = entry {
                    if entry.list != self.source_lists {
                        entry.list = self.source_lists;
                        entry.count = 0;
                    }
                    entry.count += 1;
                    if entry.count > entry.emitted {
                        entry.emitted = entry.count;
                        out.push(read_citation_source(source, text, anchor));
                    }
                    continue;
                }
            }
            self.report_source_loss("citation identity exceeds the stream retention limit");
        }
    }

    fn register_support(
        &mut self,
        support: GroundingSupport<'_>,
        ready: &mut Vec<(usize, usize)>,
        scratch: &mut Scratch,
    ) {
        let mut indices = support.chunk_indices().peekable();
        if indices.peek().is_none() {
            return;
        }
        let segment = captured(support.segment.unwrap_or(Raw::new(b"null")), scratch);
        let size = chunk_size(&segment);
        if size > MAX_GROUNDING_CLONE_BYTES {
            self.overflowed = true;
            return;
        }
        // A segment is known by its identity's hash, confirmed against the kept segment itself: the
        // identity is held once, in `segments`. (Its retention charge is the bound it always was.)
        let hash = segment_hash(identity(&segment));
        let known = self
            .segment_ids
            .range((hash, 0)..=(hash, usize::MAX))
            .map(|&(_, id)| id)
            .find(|&id| {
                self.segments
                    .get(id)
                    .is_some_and(|kept| identity(kept) == identity(&segment))
            });
        let segment_id = if let Some(id) = known {
            id
        } else {
            if !self.retain(size * 2 + SEGMENT_NODE_BYTES) {
                return;
            }
            let id = self.segments.len();
            self.segment_ids.insert((hash, id));
            self.segments.push(segment);
            id
        };
        for index in indices {
            let link = (index, segment_id);
            if self.linked.contains(&link) {
                continue;
            }
            if !self.retain(std::mem::size_of::<(
                (usize, usize),
                (usize, u64),
                Vec<(usize, usize)>,
                (usize, usize),
            )>()) {
                break;
            }
            self.linked.insert(link);
            if index < self.chunks.len() {
                self.wait_for_text(link, ready);
            } else {
                self.pending.entry(index).or_default().push(segment_id);
            }
        }
    }

    fn wait_for_text(&mut self, link: (usize, usize), ready: &mut Vec<(usize, usize)>) {
        let segment = self.segments[link.1].canon().raw();
        let (start, end) = segment_offsets(segment);
        if let Some(required) = start.into_iter().chain(end).max() {
            let part = segment_part(segment);
            let available = self
                .parts
                .get(&part)
                .and_then(|spans| spans.last())
                .map(|s| (s.part_start + s.bytes) as u64);
            if available.is_none_or(|available| available < required) {
                self.pending_text
                    .entry((part, required))
                    .or_default()
                    .push(link);
                return;
            }
        }
        ready.push(link);
    }

    fn release_text_links(&mut self, part: usize, available: usize) {
        while let Some((&key, _)) = self
            .pending_text
            .range((part, 0)..=(part, available as u64))
            .next()
        {
            if let Some(links) = self.pending_text.remove(&key) {
                self.text_ready.extend(links);
            }
        }
    }

    fn emit_grounding(
        &self,
        chunk: usize,
        segment: usize,
        index: &GeminiCharIndex<'_>,
        out: &mut Vec<IrCitation>,
        cloned_bytes: &mut usize,
    ) {
        let chunk = &self.chunks[chunk];
        let segment = self.segments[segment].canon().raw();
        let spans = self
            .parts
            .get(&segment_part(segment))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let (start, end) = segment_offsets(segment);
        // Every stated endpoint reached the retained native-Part length before this link woke.
        let start = start.map(|offset| offset as usize);
        let end = end.map(|offset| offset as usize);
        let quote = segment
            .member(keys::TEXT)
            .and_then(Raw::str)
            .filter(|s| !s.is_empty())
            .map(Str::decode);
        let quote = quote.as_deref();
        if let (Some(start), Some(end)) = (start, end) {
            if start < end {
                let first = spans.partition_point(|s| s.part_start + s.bytes <= start);
                let fragments = spans[first..]
                    .iter()
                    .take_while(|span| span.part_start < end);
                let split = spans
                    .get(first + 1)
                    .is_some_and(|next| next.part_start < end);
                for (ordinal, span) in fragments.enumerate() {
                    if ordinal > 0 {
                        *cloned_bytes =
                            cloned_bytes.saturating_add(std::mem::size_of::<IrCitation>());
                    }
                    let lo = start.max(span.part_start);
                    let hi = end.min(span.part_start + span.bytes);
                    let from = index.char_offset((span.answer_start + lo - span.part_start) as i64);
                    let to = index.char_offset((span.answer_start + hi - span.part_start) as i64);
                    let text = if split {
                        quote.and_then(|q| {
                            q.get(lo - start..hi - start)
                                .filter(|_| q.len() == end - start)
                        })
                    } else {
                        quote
                    };
                    if !push_grounding_span(chunk, (Some(from), Some(to)), text, cloned_bytes, out)
                    {
                        break;
                    }
                }
                return;
            }
        }
        // For a point at the end of a Part, use the last fragment's end. An interior
        // boundary is the next fragment's start, including when another Part intervenes.
        let point = |offset: usize| {
            let span = spans
                .get(spans.partition_point(|s| s.part_start + s.bytes <= offset))
                .or_else(|| spans.last())?;
            Some(index.char_offset(
                (span.answer_start + offset.saturating_sub(span.part_start).min(span.bytes)) as i64,
            ))
        };
        push_grounding_span(
            chunk,
            (start.and_then(point), end.and_then(point)),
            quote,
            cloned_bytes,
            out,
        );
    }

    pub(super) fn record_part(
        &mut self,
        part: usize,
        answer: (usize, usize),
        block: (usize, usize),
        length: (usize, usize),
    ) {
        let (answer_start, char_start) = answer;
        let (block, block_start) = block;
        let (bytes, chars) = length;
        if self.overflowed {
            return;
        }
        if let Some(last) = self.parts.get_mut(&part).and_then(|p| p.last_mut()) {
            if last.answer_start + last.bytes == answer_start && last.block == block {
                last.bytes += bytes;
                let available = last.part_start + last.bytes;
                self.blocks.insert(block_start, (char_start + chars, block));
                self.indexed_bytes = answer_start + bytes;
                self.release_text_links(part, available);
                return;
            }
        }
        if !self.retain(
            std::mem::size_of::<PartSpan>() + std::mem::size_of::<(usize, usize, usize, usize)>(),
        ) {
            return;
        }
        let spans = self.parts.entry(part).or_default();
        let part_start = spans.last().map_or(0, |s| s.part_start + s.bytes);
        spans.push(PartSpan {
            part_start,
            answer_start,
            bytes,
            block,
        });
        self.blocks.insert(block_start, (char_start + chars, block));
        self.indexed_bytes = answer_start + bytes;
        self.release_text_links(part, part_start + bytes);
    }

    pub(crate) fn has_unresolved_supports(&self) -> bool {
        !self.overflowed && (!self.pending.is_empty() || !self.pending_text.is_empty())
    }
}

fn retain_grounding(retained_bytes: &mut usize, overflowed: &mut bool, bytes: usize) -> bool {
    *overflowed |= !reserve_bytes(retained_bytes, bytes);
    !*overflowed
}

fn reserve_bytes(used: &mut usize, amount: usize) -> bool {
    let next = used.saturating_add(amount);
    if next > MAX_GROUNDING_CLONE_BYTES {
        return false;
    }
    *used = next;
    true
}

fn segment_offsets(segment: Raw<'_>) -> (Option<u64>, Option<u64>) {
    let offset = |key| {
        segment
            .member(key)
            .and_then(Raw::as_i64)
            .map(|n| n.max(0) as u64)
    };
    (offset(FIELD_START_INDEX), offset(FIELD_END_INDEX))
}

fn segment_part(segment: Raw<'_>) -> usize {
    segment.member("partIndex").map_or(0, |v| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX)
    })
}

#[derive(Clone, Copy)]
struct GroundingSupport<'a> {
    indices: Option<Raw<'a>>,
    segment: Option<Raw<'a>>,
}

impl<'a> GroundingSupport<'a> {
    fn chunk_indices(&self) -> impl Iterator<Item = usize> + 'a {
        array(self.indices)
            .into_iter()
            .flat_map(Raw::elems)
            .filter_map(|v| usize::try_from(v.as_u64()?).ok())
    }

    fn borrow(support: Raw<'a>) -> Self {
        let [indices, segment] = support.pick(["groundingChunkIndices", "segment"]);
        Self { indices, segment }
    }
}

/// The text a candidate's offsets convert against, indexed on first use (once for both citation
/// slots) or already indexed by the stream.
struct Anchor<'a> {
    text: Option<&'a str>,
    index: std::cell::OnceCell<GeminiCharIndex<'a>>,
}

impl<'a> Anchor<'a> {
    fn text(text: Option<&'a str>) -> Self {
        Self {
            text,
            index: std::cell::OnceCell::new(),
        }
    }

    fn index(&self) -> Option<&GeminiCharIndex<'a>> {
        let text = self.text?;
        Some(self.index.get_or_init(|| GeminiCharIndex::build(text)))
    }
}

/// The most a reused citation buffer keeps between answers, in bytes (`64 KiB`): one an outsized
/// answer grew past it is wiped and dropped rather than held by the thread.
const WORK_KEEP_BYTES: usize = crate::codec::wire::stage::SCRATCH_KEEP_BYTES;

/// Clear `buf` and drop its allocation when capacity exceeds [`WORK_KEEP_BYTES`].
fn kept_room<T>(buf: &mut Vec<T>) {
    buf.clear();
    if buf.capacity().saturating_mul(std::mem::size_of::<T>()) > WORK_KEEP_BYTES {
        *buf = Vec::new();
    }
}

/// Wipe any owned strings and captured raw JSON held by an un-drained citation before dropping it.
fn wipe_citation(citation: &mut IrCitation) {
    if let Some(s) = citation.cited_text.as_mut() {
        crate::codec::wire::stage::wipe_string(s);
    }
    if let Some(s) = citation.title.as_mut() {
        crate::codec::wire::stage::wipe_string(s);
    }
    if let Some(s) = citation.url.as_mut() {
        crate::codec::wire::stage::wipe_string(s);
    }
    if let Some(s) = citation.encrypted_index.as_mut() {
        crate::codec::wire::stage::wipe_string(s);
    }
    if let Some(s) = citation.domain.as_mut() {
        crate::codec::wire::stage::wipe_string(s);
    }
    if let Some(raw) = citation.raw.as_mut() {
        raw.wipe();
    }
}

/// A buffered answer's citation work: its visible text joined (the offsets' anchor) and its
/// citations before they are projected onto the text blocks. Reused by every answer this thread
/// reads and cleared per use; taken out via [`AnswerWorkGuard`] and wiped, capped, and returned on
/// drop.
#[derive(Default)]
struct AnswerWork {
    text: String,
    citations: Vec<IrCitation>,
}

/// A candidate's grounding work: the chunks a support cites by index (each captured once), each
/// Part's visible-text (character prefix, length), and the support that last cited each chunk.
/// Reused and cleared as [`AnswerWork`] is, via [`GroundingWorkGuard`].
#[derive(Default)]
struct GroundingWork {
    kept: Vec<RawJson>,
    starts: Vec<Option<(usize, usize)>>,
    cited_by: Vec<usize>,
}

thread_local! {
    static ANSWER_WORK: std::cell::Cell<AnswerWork> = const {
        std::cell::Cell::new(AnswerWork {
            text: String::new(),
            citations: Vec::new(),
        })
    };
    static GROUNDING_WORK: std::cell::Cell<GroundingWork> = const {
        std::cell::Cell::new(GroundingWork {
            kept: Vec::new(),
            starts: Vec::new(),
            cited_by: Vec::new(),
        })
    };
}

/// RAII borrow of [`ANSWER_WORK`]: wipes used answer text and any remaining citations, drops
/// buffers exceeding [`WORK_KEEP_BYTES`], and returns the work to TLS on drop.
struct AnswerWorkGuard(AnswerWork);

impl AnswerWorkGuard {
    /// This thread's answer work, emptied.
    fn take() -> Self {
        let mut work = ANSWER_WORK.take();
        work.text.clear();
        work.citations.clear();
        Self(work)
    }
}

impl Drop for AnswerWorkGuard {
    fn drop(&mut self) {
        crate::codec::wire::stage::release_scratch_string(&mut self.0.text);
        for citation in &mut self.0.citations {
            wipe_citation(citation);
        }
        kept_room(&mut self.0.citations);
        let work = std::mem::take(&mut self.0);
        let _ = ANSWER_WORK.try_with(|slot| slot.set(work));
    }
}

/// RAII borrow of [`GROUNDING_WORK`]: wipes captured grounding chunk bytes, drops buffers
/// exceeding [`WORK_KEEP_BYTES`], and returns the work to TLS on drop.
struct GroundingWorkGuard(GroundingWork);

impl GroundingWorkGuard {
    /// This thread's grounding work, emptied.
    fn take() -> Self {
        let mut work = GROUNDING_WORK.take();
        work.kept.clear();
        work.starts.clear();
        work.cited_by.clear();
        Self(work)
    }
}

impl Drop for GroundingWorkGuard {
    fn drop(&mut self) {
        for raw in &mut self.0.kept {
            raw.wipe();
        }
        kept_room(&mut self.0.kept);
        kept_room(&mut self.0.starts);
        kept_room(&mut self.0.cited_by);
        let work = std::mem::take(&mut self.0);
        let _ = GROUNDING_WORK.try_with(|slot| slot.set(work));
    }
}

#[cfg(test)]
pub(crate) fn citation_work_capacities() -> (usize, usize, usize, usize, usize) {
    let (text_cap, citations_cap) = ANSWER_WORK.with(|slot| {
        let work = slot.take();
        let caps = (
            work.text.capacity(),
            work.citations
                .capacity()
                .saturating_mul(std::mem::size_of::<IrCitation>()),
        );
        slot.set(work);
        caps
    });
    let (kept_cap, starts_cap, cited_by_cap) = GROUNDING_WORK.with(|slot| {
        let work = slot.take();
        let caps = (
            work.kept
                .capacity()
                .saturating_mul(std::mem::size_of::<RawJson>()),
            work.starts
                .capacity()
                .saturating_mul(std::mem::size_of::<Option<(usize, usize)>>()),
            work.cited_by
                .capacity()
                .saturating_mul(std::mem::size_of::<usize>()),
        );
        slot.set(work);
        caps
    });
    (text_cap, citations_cap, kept_cap, starts_cap, cited_by_cap)
}

/// A candidate's citations appended to `out`: its `citationSources[]`, then its grounding.
fn read_citations_into(
    candidate: Raw<'_>,
    anchor: &Anchor<'_>,
    cloned_bytes: &mut usize,
    scratch: &mut Scratch,
    out: &mut Vec<IrCitation>,
) {
    for src in array(
        candidate
            .member(FIELD_CITATION_METADATA)
            .and_then(|m| m.member(FIELD_CITATION_SOURCES)),
    )
    .into_iter()
    .flat_map(Raw::elems)
    {
        let raw = captured(src, scratch);
        out.push(read_citation_source(src, raw, anchor));
    }
    extend_grounding_citations_at(candidate, anchor, out, cloned_bytes, scratch);
}

/// Keep the complete native source identity (`raw`, its canonical text) along with its neutral
/// coordinates.
fn read_citation_source(src: Raw<'_>, raw: RawJson, anchor: &Anchor<'_>) -> IrCitation {
    let char_index = anchor.index();
    let [raw_start, raw_end, title, url] =
        src.pick([FIELD_START_INDEX, FIELD_END_INDEX, keys::TITLE, FIELD_URI]);
    let raw_start = raw_start.and_then(Raw::as_i64);
    let raw_end = raw_end.and_then(Raw::as_i64);
    let (start_index, end_index) = match char_index {
        Some(idx) => (
            raw_start.map(|b| idx.char_offset(b)),
            raw_end.map(|b| idx.char_offset(b)),
        ),

        None => (raw_start, raw_end),
    };
    crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(std::borrow::Cow::Borrowed(keys::WEB_SEARCH_RESULT_LOCATION)),
        cited_text: None,
        title: title.and_then(Raw::str).map(Str::decode),
        url: url.and_then(Raw::str).map(Str::decode),
        document_index: None,
        start_index,
        end_index,
        encrypted_index: None,
        raw: Some(IrJson::from_raw(raw)),
        gemini_source: Some(IrGeminiCitationSource::Original),
        ..Default::default()
    }
}

/// A candidate's grounding member, and its list of grounding chunks.
pub(super) const FIELD_GROUNDING_METADATA: &str = "groundingMetadata";
const FIELD_GROUNDING_CHUNKS: &str = "groundingChunks";

/// Most bytes of grounding chunks and cited text one candidate may clone into citations.
const MAX_GROUNDING_CLONE_BYTES: usize = 8 * 1024 * 1024;

#[cfg(test)]
include!("tests/citations_read_gemini_grounding_citations_helper.rs");

/// Append into the operation's final citation vector, shared with the legacy source slot.
fn extend_grounding_citations_at(
    candidate: Raw<'_>,
    anchor: &Anchor<'_>,
    out: &mut Vec<IrCitation>,
    cloned_bytes: &mut usize,
    scratch: &mut Scratch,
) {
    let Some(gm) = candidate.member(FIELD_GROUNDING_METADATA) else {
        return;
    };
    let Some(chunks) =
        array(gm.member(FIELD_GROUNDING_CHUNKS)).filter(|chunks| chunks.elems().next().is_some())
    else {
        return;
    };

    let supports = array(gm.member("groundingSupports"));
    if supports.is_none_or(|supports| supports.elems().next().is_none()) {
        for chunk in chunks.elems() {
            if !push_grounding_source(&captured(chunk, scratch), cloned_bytes, out) {
                report_grounding_clone_loss();
                break;
            }
        }
        return;
    }
    // The chunks a support cites by index, each captured once, into the thread's reused work.
    let mut work = GroundingWorkGuard::take();
    for chunk in chunks.elems() {
        work.0.kept.push(captured(chunk, scratch));
    }
    let parts = array(candidate.at(&[keys::CONTENT, FIELD_PARTS]));
    extend_grounding_supports_at(
        supports
            .into_iter()
            .flat_map(Raw::elems)
            .map(GroundingSupport::borrow),
        &mut work.0,
        anchor,
        parts,
        out,
        cloned_bytes,
    );
    drop(work);
    if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
        report_grounding_clone_loss();
    }
}

fn report_grounding_clone_loss() {
    crate::codec::drops::writer_drop!(
        crate::codec::drops::wire("candidates[].groundingMetadata"),
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [],
        "grounding citation copies exceed the candidate output bound"
    );
}

fn push_grounding_source(
    chunk: &RawJson,
    cloned_bytes: &mut usize,
    out: &mut Vec<crate::codec::ir::IrCitation>,
) -> bool {
    *cloned_bytes = cloned_bytes.saturating_add(chunk_size(chunk));
    if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
        return false;
    }
    let (url, title) = grounding_chunk_source(chunk.canon().raw());
    if url.is_none() && title.is_none() {
        return true;
    }
    out.push(crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(std::borrow::Cow::Borrowed(keys::WEB_SEARCH_RESULT_LOCATION)),
        cited_text: None,
        title,
        url,
        document_index: None,
        start_index: None,
        end_index: None,
        encrypted_index: None,
        raw: Some(IrJson::from_raw(chunk.clone())),
        ..Default::default()
    });

    true
}

fn grounding_chunk_source(chunk: Raw<'_>) -> (Option<String>, Option<String>) {
    let inner = chunk
        .member(keys::WEB)
        .or_else(|| chunk.member(FIELD_RETRIEVED_CONTEXT))
        .unwrap_or(chunk);
    let text = |key| {
        inner
            .member(key)
            .and_then(Raw::str)
            .filter(|s| !s.is_empty())
            .map(Str::decode)
    };
    (text(FIELD_URI), text(keys::TITLE))
}

/// Convert the available segment/chunk links into citations under the shared clone budget.
fn extend_grounding_supports_at<'a>(
    supports: impl Iterator<Item = GroundingSupport<'a>>,
    work: &mut GroundingWork,
    anchor: &Anchor<'_>,
    parts: Option<Raw<'_>>,
    out: &mut Vec<crate::codec::ir::IrCitation>,
    cloned_bytes: &mut usize,
) {
    let GroundingWork {
        kept: chunks,
        starts,
        cited_by,
    } = work;
    let chunks: &[RawJson] = chunks;
    let mut supports = supports.peekable();
    if supports.peek().is_none() {
        return;
    }
    let mut prefix = 0usize;
    for part in parts.into_iter().flat_map(Raw::elems) {
        let text = part
            .member(keys::TEXT)
            .and_then(Raw::str)
            .filter(|_| part.member(FIELD_THOUGHT).and_then(Raw::as_bool) != Some(true));
        starts.push(text.map(|text| {
            let len = text.decoded().count();
            let start = prefix;
            prefix += len;
            (start, len)
        }));
    }
    let part_starts: Option<&[Option<(usize, usize)>]> =
        parts.is_some().then_some(starts.as_slice());
    let char_index = anchor.index();

    // The support (numbered from 1) that last cited each chunk: a chunk index repeated inside one
    // support is read once, with no per-support set.
    cited_by.resize(chunks.len(), 0);
    for (support_no, support) in (1usize..).zip(supports) {
        if chunks.is_empty() || *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
            break;
        }
        let segment = support.segment;
        let part = segment
            .and_then(|s| s.member("partIndex"))
            .map_or(Some(0), |v| {
                v.as_u64().and_then(|i| usize::try_from(i).ok())
            });
        let convert = |offset: Option<i64>| {
            offset.and_then(|offset| {
                let part = part?;
                let absolute = if let Some(parts) = &part_starts {
                    let (prefix, len) = parts.get(part).copied().flatten()?;
                    (prefix
                        + usize::try_from(offset.max(0))
                            .unwrap_or(usize::MAX)
                            .min(len)) as i64
                } else {
                    offset
                };
                Some(char_index.map_or(absolute, |idx| idx.char_offset(absolute)))
            })
        };
        let start = convert(
            segment
                .and_then(|s| s.member(FIELD_START_INDEX))
                .and_then(Raw::as_i64),
        );
        let end = convert(
            segment
                .and_then(|s| s.member(FIELD_END_INDEX))
                .and_then(Raw::as_i64),
        );
        let cited_text = segment
            .and_then(|s| s.member(keys::TEXT))
            .and_then(Raw::str)
            .filter(|s| !s.is_empty())
            .map(Str::decode);
        for i in support.chunk_indices() {
            let Some(chunk) = chunks.get(i) else {
                continue;
            };

            if cited_by[i] == support_no {
                continue;
            }
            cited_by[i] = support_no;
            if !push_grounding_span(
                chunk,
                (start, end),
                cited_text.as_deref(),
                cloned_bytes,
                out,
            ) {
                break;
            }
        }
    }
}

fn push_grounding_span(
    chunk: &RawJson,
    (start, end): (Option<i64>, Option<i64>),
    cited_text: Option<&str>,
    cloned_bytes: &mut usize,
    out: &mut Vec<IrCitation>,
) -> bool {
    *cloned_bytes = cloned_bytes
        .saturating_add(chunk_size(chunk))
        .saturating_add(cited_text.map_or(0, str::len));
    if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
        return false;
    }
    let (url, title) = grounding_chunk_source(chunk.canon().raw());
    if url.is_none() && title.is_none() {
        return true;
    }
    out.push(crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(std::borrow::Cow::Borrowed(keys::WEB_SEARCH_RESULT_LOCATION)),
        cited_text: cited_text.map(String::from),
        title,
        url,
        document_index: None,
        start_index: start,
        end_index: end,
        encrypted_index: None,

        raw: Some(IrJson::from_raw(chunk.clone())),
        ..Default::default()
    });
    true
}

/// Visible character start -> (exclusive character end, IR block index).
pub(super) type TextBlockRanges = BTreeMap<usize, (usize, usize)>;

/// Project a candidate-wide citation into the half-open intersection with each visible text
/// block. Every original source keeps its wire object on the first fragment for Gemini replay.
pub(super) fn project_citations(
    citations: impl IntoIterator<Item = IrCitation>,
    blocks: &TextBlockRanges,
    fallback: impl Fn(Option<i64>) -> (usize, usize),
    index: &GeminiCharIndex<'_>,
    cloned_bytes: &mut usize,
    mut emit: impl FnMut(usize, IrCitation),
) {
    for mut c in citations {
        let owner = c.start_index.and_then(|s| {
            let s = usize::try_from(s).ok()?;
            blocks
                .range(..=s)
                .next_back()
                .filter(|(_, (end, _))| s < *end)
        });
        let (block, base, block_end) = owner.map_or_else(
            || {
                let (block, base) = fallback(c.start_index);
                (block, base, None)
            },
            |(&base, &(end, block))| (block, base, Some(end)),
        );
        let end = c.end_index.and_then(|end| usize::try_from(end).ok());
        if let (Some(first_end), Some(end)) = (block_end, end) {
            if first_end < end {
                let start = c.start_index.unwrap_or(0);
                let quote_matches = c.cited_text.as_deref().is_some_and(|quote| {
                    quote
                        == &index.text[index.byte_offset(start) as usize
                            ..index.byte_offset(end as i64) as usize]
                });
                // Only projections multiply the provider input. Avoid copying any raw payload
                // into additional blocks; the original citation keeps its lossless source.
                let copy_size = std::mem::size_of::<IrCitation>()
                    + c.url.as_ref().map_or(0, String::len)
                    + c.title.as_ref().map_or(0, String::len)
                    + c.kind.as_deref().map_or(0, str::len);
                for (&next, &(next_end, next_block)) in blocks.range(first_end..end) {
                    let clipped_end = next_end.min(end);
                    let quote = if quote_matches {
                        Some(
                            &index.text[index.byte_offset(next as i64) as usize
                                ..index.byte_offset(clipped_end as i64) as usize],
                        )
                    } else {
                        c.cited_text.as_deref()
                    };
                    if !reserve_bytes(
                        cloned_bytes,
                        copy_size.saturating_add(quote.map_or(0, str::len)),
                    ) {
                        let path = if c.gemini_source.is_some() {
                            "candidates[].citationMetadata.citationSources"
                        } else {
                            "candidates[].groundingMetadata"
                        };
                        crate::codec::drops::writer_drop!(
                            crate::codec::drops::wire(path),
                            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                            [],
                            "citation fragments exceed the candidate output bound"
                        );
                        break;
                    }
                    emit(
                        next_block,
                        IrCitation {
                            url: c.url.clone(),
                            title: c.title.clone(),
                            kind: c.kind.clone(),
                            cited_text: quote.map(String::from),
                            start_index: Some(0),
                            end_index: Some((clipped_end - next) as i64),
                            gemini_answer_start: next,
                            gemini_source: c
                                .gemini_source
                                .map(|_| IrGeminiCitationSource::Continuation),
                            ..Default::default()
                        },
                    );
                }
                if quote_matches {
                    if let Some(quote) = &mut c.cited_text {
                        quote.truncate(
                            (index.byte_offset(first_end as i64) - index.byte_offset(start))
                                as usize,
                        );
                    }
                }
                c.end_index = Some(first_end as i64);
            }
        }
        c.start_index = c.start_index.map(|s| (s - base as i64).max(0));
        c.end_index = c.end_index.map(|e| (e - base as i64).max(0));
        c.gemini_answer_start = base;
        emit(block, c);
    }
}

pub(super) fn attach_gemini_citations_to_text_blocks(
    candidate: Raw<'_>,
    content: &mut [crate::codec::ir::IrBlock],
    scratch: &mut Scratch,
) {
    if candidate.member(FIELD_CITATION_METADATA).is_none()
        && candidate.member(FIELD_GROUNDING_METADATA).is_none()
    {
        return;
    }
    // The answer's text and its citations are staged in the thread's reused work.
    let mut work = AnswerWorkGuard::take();
    let mut blocks = TextBlockRanges::new();
    let mut chars = 0;
    let mut first = None;
    for (index, block) in content.iter().enumerate() {
        if let crate::codec::ir::IrBlock::Text { text: part, .. } = block {
            first.get_or_insert(index);
            if !part.is_empty() {
                let end = chars + part.chars().count();
                blocks.insert(chars, (end, index));
                chars = end;
                work.0.text.push_str(part);
            }
        }
    }
    if let Some(first) = first {
        let AnswerWork { text, citations } = &mut work.0;
        let anchor = Anchor::text(Some(text.as_str()));
        let mut cloned_bytes = 0;
        read_citations_into(candidate, &anchor, &mut cloned_bytes, scratch, citations);
        if !citations.is_empty() {
            // An empty span at EOF belongs on the final block. Unanchored sources use the first
            // block.
            let fallback = |start: Option<i64>| {
                if start.is_some() {
                    blocks
                        .last_key_value()
                        .map_or((first, 0), |(&base, &(_, i))| (i, base))
                } else {
                    (first, 0)
                }
            };
            project_citations(
                citations.drain(..),
                &blocks,
                fallback,
                anchor.index().expect("buffered answer"),
                &mut cloned_bytes,
                |i, c| {
                    if let crate::codec::ir::IrBlock::Text { citations, .. } = &mut content[i] {
                        citations.push(c);
                    }
                },
            );
        }
    }
    drop(work);
}

/// Whether the citation's kept source object holds `key` (whichever arm holds it).
fn raw_has(raw: &IrJson, key: &str) -> bool {
    match raw.canon() {
        Some(text) => text.raw().member(key).is_some(),
        None => raw.tree().get(key).is_some(),
    }
}

/// Native source objects carry their original candidate-wide byte coordinates verbatim.
pub(super) fn native_citation_source(c: &crate::codec::ir::IrCitation) -> Option<&IrJson> {
    c.raw.as_ref().filter(|raw| {
        c.gemini_source == Some(IrGeminiCitationSource::Original)
            || raw_has(raw, FIELD_URI)
            || raw_has(raw, FIELD_START_INDEX)
            || raw_has(raw, FIELD_END_INDEX)
    })
}

/// The `web` / `retrievedContext` domain a kept source object names.
fn citation_domain(raw: &IrJson) -> Option<std::borrow::Cow<'_, str>> {
    use crate::codec::wire::Json as _;
    match raw.canon() {
        Some(text) => {
            let raw = text.raw();
            raw.member(keys::WEB)
                .or_else(|| raw.member(FIELD_RETRIEVED_CONTEXT))
                .and_then(|w| w.member(keys::DOMAIN))
                .and_then(|d| d.text())
        }
        None => {
            let tree = raw.tree();
            tree.get(keys::WEB)
                .or_else(|| tree.get(FIELD_RETRIEVED_CONTEXT))
                .and_then(|w| w.get(keys::DOMAIN))
                .and_then(|d| d.as_str())
                .map(std::borrow::Cow::Borrowed)
        }
    }
}

/// Map a neutral [`crate::codec::ir::IrCitation`] to a Gemini `citationSources[]` entry, written
/// as the next element of `sources` (members in key order); nothing for a citation Gemini has no
/// form for.
pub(super) fn write_gemini_citation(
    c: &crate::codec::ir::IrCitation,
    span: Option<(i64, i64)>,
    sources: &mut crate::codec::wire::Arr<'_>,
) {
    if c.gemini_source == Some(IrGeminiCitationSource::Continuation) {
        return;
    }
    if let Some(raw) = native_citation_source(c) {
        raw.write_into(sources.item());
        return;
    }
    if span.is_none()
        && (c.start_index.is_some() || c.end_index.is_some() || c.cited_text.is_some())
    {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping unanchored citation coordinates on Gemini egress"
        );
    }
    let domain = c.raw.as_ref().and_then(citation_domain);
    if span.is_none() && c.url.is_none() && c.title.is_none() && domain.is_none() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping citation with no Gemini representation"
        );
        return;
    }
    let mut source = sources.obj();
    if let Some(domain) = &domain {
        source.str(keys::DOMAIN, domain);
    }
    if let Some((start, end)) = span {
        source.i64(FIELD_END_INDEX, end);
        source.i64(FIELD_START_INDEX, start);
    }
    if let Some(t) = &c.title {
        source.str(keys::TITLE, t);
    }
    if let Some(u) = &c.url {
        source.str(FIELD_URI, u);
    }
    source.close();
}

/// A grounded candidate's `groundingMetadata.groundingChunks[].web` as the IR's hosted web-search
/// record (DF-MAP item 2): each web chunk's `uri` and `title` as a result.
pub(super) fn read_grounding_record(candidate: Raw<'_>) -> Option<crate::codec::ir::IrBlock> {
    // These results and strings are the hosted record's final IR ownership, not an
    // intermediate representation: the provider document is released after this read.
    let chunks = array(
        candidate
            .member(FIELD_GROUNDING_METADATA)?
            .member(FIELD_GROUNDING_CHUNKS),
    )?;
    // Read straight into the record the IR keeps.
    let mut record = crate::codec::ir::IrBlock::HostedToolRecord {
        kind: crate::codec::ir::IrHostedToolKind::WebSearch,
        call_id: None,
        status: None,
        results: Vec::new(),
    };
    let crate::codec::ir::IrBlock::HostedToolRecord { results, .. } = &mut record else {
        return None;
    };
    for chunk in chunks.elems() {
        let Some(web) = chunk.member(keys::WEB) else {
            continue;
        };
        let Some(url) = web.member(FIELD_URI).and_then(Raw::str) else {
            continue;
        };
        results.push(crate::codec::ir::IrSearchResult {
            url: url.decode(),
            title: web.member(keys::TITLE).and_then(Raw::str).map(Str::decode),
            snippet: None,
        });
    }
    (!results.is_empty()).then_some(record)
}

/// Write hosted results directly into the candidate's final buffer, borrowing their text.
/// An empty result sequence omits the entire grounding metadata member.
pub(super) fn write_grounding_chunks(
    candidate: &mut crate::codec::wire::Obj<'_, '_>,
    content: &[crate::codec::ir::IrBlock],
) {
    let mut results = content
        .iter()
        .filter_map(|b| match b {
            crate::codec::ir::IrBlock::HostedToolRecord { results, .. } => Some(results),
            _ => None,
        })
        .flatten();
    let Some(first) = results.next() else {
        return;
    };
    if let Some(mut metadata) = candidate.obj(FIELD_GROUNDING_METADATA) {
        if let Some(mut chunks) = metadata.arr(FIELD_GROUNDING_CHUNKS) {
            for result in std::iter::once(first).chain(results) {
                let mut chunk = chunks.obj();
                if let Some(mut web) = chunk.obj(keys::WEB) {
                    if let Some(title) = &result.title {
                        web.str(keys::TITLE, title);
                    }
                    web.str(FIELD_URI, &result.url);
                    web.close();
                }
                chunk.close();
            }
            chunks.close();
        }
        metadata.close();
    }
}
