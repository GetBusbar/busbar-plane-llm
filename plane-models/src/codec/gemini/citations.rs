//! Gemini citation offsets (UTF-8 bytes on the wire, characters in the IR) and the
//! `citationMetadata` / `groundingMetadata` read and write.

use super::{
    FIELD_CITATION_METADATA, FIELD_CITATION_SOURCES, FIELD_END_INDEX, FIELD_PARTS,
    FIELD_RETRIEVED_CONTEXT, FIELD_START_INDEX, FIELD_THOUGHT, FIELD_URI,
};
use crate::codec::ir::{IrCitation, IrGeminiCitationSource};
use crate::codec::keys;
use std::collections::{BTreeMap, BTreeSet};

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
    pub(super) fn build(text: &'a str) -> Self {
        let mut marks = Vec::new();
        let mut chars = 0;
        extend_char_marks(&mut marks, &mut chars, 0, text);
        Self {
            text,
            marks: std::borrow::Cow::Owned(marks),
        }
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

/// The stream's read: `text` is the answer streamed so far and `marks` the index kept as it grew
/// ([`extend_char_marks`]), so a citation chunk converts without walking the answer.
pub(super) fn read_gemini_streamed_citations(
    candidate: &serde_json::Value,
    text: &str,
    marks: &[usize],
    state: &mut GeminiCitationState,
    cloned_bytes: &mut usize,
) -> Result<Vec<crate::codec::ir::IrCitation>, Vec<crate::codec::ir::IrCitation>> {
    let anchor = Anchor {
        text: Some(text),
        index: std::cell::OnceCell::from(GeminiCharIndex::from_marks(text, marks)),
    };

    let sources = candidate
        .get(FIELD_CITATION_METADATA)
        .and_then(|metadata| metadata.get(FIELD_CITATION_SOURCES))
        .and_then(serde_json::Value::as_array);
    let mut out = Vec::new();
    if let Some(sources) = sources {
        state.read_sources(sources, &anchor, &mut out);
    }
    if state.overflowed {
        return state.retention_loss(out);
    }
    let gm = candidate.get(FIELD_GROUNDING_METADATA);
    let new_chunks = gm
        .and_then(|g| g.get(FIELD_GROUNDING_CHUNKS))
        .and_then(|v| v.as_array());
    let accepted_from = state.chunks.len();
    let mut ready = std::mem::take(&mut state.text_ready);
    // Gemini numbers groundingChunks across all responses in delivery order. Equal chunks,
    // including entries in byte-identical declarations, still occupy separate positions.
    for chunk in new_chunks.into_iter().flatten() {
        if !state.retain(chunk_size(chunk)) {
            break;
        }
        let index = state.chunks.len();
        state.chunks.push(chunk.clone());
        if let Some(segments) = state.pending.remove(&index) {
            for segment in segments {
                state.wait_for_text((index, segment), &mut ready);
            }
        }
    }
    let supports = gm
        .and_then(|g| g.get("groundingSupports"))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let source_count = out.len();
    for support in supports {
        state.register_support(GroundingSupport::borrow(support), &mut ready);
        if state.overflowed {
            break;
        }
    }
    if !state.overflowed {
        if supports.is_empty() {
            // New registry entries already matched to a pending span need no source-only copy.
            for (i, chunk) in state.chunks.iter().enumerate().skip(accepted_from) {
                if state
                    .linked
                    .range((i, 0)..=(i, usize::MAX))
                    .next()
                    .is_none()
                {
                    if !push_grounding_source(chunk, cloned_bytes, &mut out) {
                        break;
                    }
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
                &mut out,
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
        return state.retention_loss(out);
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct PartSpan {
    part_start: usize,
    answer_start: usize,
    bytes: usize,
    block: usize,
}

/// Private Gemini stream state: the wire's global chunk registry and Part-to-answer coordinates.
#[derive(Debug, Clone, Default)]
pub(crate) struct GeminiCitationState {
    /// Last text index and answer-relative start after its active index was retired.
    pub(super) last_closed_text: Option<(usize, usize)>,
    chunks: Vec<serde_json::Value>,
    // Count occurrences within each list: a replay must preserve its original multiplicity.
    source_lists: usize,
    sources: BTreeMap<String, SourceOccurrences>,
    source_loss_reported: bool,
    // Source offsets are valid only inside the contiguous text with recorded block ownership.
    indexed_bytes: usize,
    text_truncated: bool,
    // A support is a segment/chunk association. The same index may support several segments,
    // and a later registry entry resolves each waiting association exactly once.
    segment_ids: BTreeMap<String, usize>,
    segments: Vec<serde_json::Value>,
    linked: BTreeSet<(usize, usize)>,
    pending: BTreeMap<usize, Vec<usize>>,
    // Chunk is known. Wake each link only when its native Part has the required byte extent.
    pending_text: BTreeMap<(usize, u64), Vec<(usize, usize)>>,
    text_ready: Vec<(usize, usize)>,
    parts: std::collections::BTreeMap<usize, Vec<PartSpan>>,
    pub(super) blocks: TextBlockRanges,
    retained_bytes: usize,
    overflowed: bool,
    loss_reported: bool,
}

#[derive(Clone, Debug, Default)]
struct SourceOccurrences {
    list: usize,
    count: usize,
    emitted: usize,
}

impl GeminiCitationState {
    fn retention_loss(
        &mut self,
        citations: Vec<crate::codec::ir::IrCitation>,
    ) -> Result<Vec<crate::codec::ir::IrCitation>, Vec<crate::codec::ir::IrCitation>> {
        if self.loss_reported {
            Ok(citations)
        } else {
            self.loss_reported = true;
            Err(citations)
        }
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
        sources: &[serde_json::Value],
        anchor: &Anchor<'_>,
        out: &mut Vec<crate::codec::ir::IrCitation>,
    ) {
        self.source_lists += 1;
        for source in sources {
            if self.text_truncated || self.overflowed {
                let retained = self.indexed_bytes as u64;
                if source
                    .get(FIELD_START_INDEX)
                    .and_then(|v| v.as_u64())
                    .is_some_and(|start| start >= retained)
                    || source
                        .get(FIELD_END_INDEX)
                        .and_then(|v| v.as_u64())
                        .is_some_and(|end| end > retained)
                {
                    self.report_source_loss(
                        "citation coordinates exceed the retained answer prefix",
                    );
                    continue;
                }
            }
            let size = chunk_size(source);
            if size <= MAX_GROUNDING_CLONE_BYTES {
                let key = crate::codec::json::legacy::to_string(source).expect("JSON value");
                let entry = match self.sources.entry(key) {
                    std::collections::btree_map::Entry::Occupied(entry) => Some(entry.into_mut()),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let bytes = size + std::mem::size_of::<(String, SourceOccurrences)>();
                        reserve_bytes(&mut self.retained_bytes, bytes)
                            .then(|| entry.insert(SourceOccurrences::default()))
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
                        out.push(read_citation_source(source, anchor));
                    }
                    continue;
                }
            }
            self.report_source_loss("citation identity exceeds the stream retention limit");
        }
    }

    fn register_support(&mut self, support: GroundingSupport<'_>, ready: &mut Vec<(usize, usize)>) {
        let mut indices = support.chunk_indices().peekable();
        if indices.peek().is_none() {
            return;
        }
        let segment = support.segment.unwrap_or(&serde_json::Value::Null);
        let size = chunk_size(segment);
        if size > MAX_GROUNDING_CLONE_BYTES {
            self.overflowed = true;
            return;
        }
        let key = crate::codec::json::legacy::to_string(segment).expect("JSON value");
        let segment_id = if let Some(&id) = self.segment_ids.get(&key) {
            id
        } else {
            if !self.retain(size * 2 + std::mem::size_of::<serde_json::Value>()) {
                return;
            }
            let id = self.segments.len();
            self.segments.push(segment.clone());
            self.segment_ids.insert(key, id);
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
        let segment = &self.segments[link.1];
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
        let segment = &self.segments[segment];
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
            .get(keys::TEXT)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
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

fn segment_offsets(segment: &serde_json::Value) -> (Option<u64>, Option<u64>) {
    let offset = |key| {
        segment
            .get(key)
            .and_then(|v| v.as_i64())
            .map(|n| n.max(0) as u64)
    };
    (offset(FIELD_START_INDEX), offset(FIELD_END_INDEX))
}

fn segment_part(segment: &serde_json::Value) -> usize {
    segment.get("partIndex").map_or(0, |v| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX)
    })
}

struct GroundingSupport<'a> {
    indices: Option<&'a serde_json::Value>,
    segment: Option<&'a serde_json::Value>,
}

impl<'a> GroundingSupport<'a> {
    fn chunk_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.indices
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| usize::try_from(v.as_u64()?).ok())
    }

    fn borrow(support: &'a serde_json::Value) -> Self {
        Self {
            indices: support.get("groundingChunkIndices"),
            segment: support.get("segment"),
        }
    }
}

fn chunk_size(value: &(impl serde::Serialize + ?Sized)) -> usize {
    let mut count = ByteCount(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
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

fn read_citations_at(
    candidate: &serde_json::Value,
    anchor: &Anchor<'_>,
    cloned_bytes: &mut usize,
) -> Vec<IrCitation> {
    let mut out = candidate
        .get(FIELD_CITATION_METADATA)
        .and_then(|m| m.get(FIELD_CITATION_SOURCES))
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .map(|src| read_citation_source(src, anchor))
        .collect();
    extend_grounding_citations_at(candidate, anchor, &mut out, cloned_bytes);
    out
}

/// Keep the complete native source identity along with its neutral coordinates.
fn read_citation_source(src: &serde_json::Value, anchor: &Anchor<'_>) -> IrCitation {
    let char_index = anchor.index();
    let raw_start = src.get(FIELD_START_INDEX).and_then(|v| v.as_i64());
    let raw_end = src.get(FIELD_END_INDEX).and_then(|v| v.as_i64());
    let (start_index, end_index) = match char_index {
        Some(idx) => (
            raw_start.map(|b| idx.char_offset(b)),
            raw_end.map(|b| idx.char_offset(b)),
        ),

        None => (raw_start, raw_end),
    };
    crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(keys::WEB_SEARCH_RESULT_LOCATION.to_string()),
        cited_text: None,
        title: src
            .get(keys::TITLE)
            .and_then(|v| v.as_str())
            .map(str::to_string),
        url: src
            .get(FIELD_URI)
            .and_then(|v| v.as_str())
            .map(str::to_string),
        document_index: None,
        start_index,
        end_index,
        encrypted_index: None,
        raw: Some(src.clone()),
        gemini_source: Some(IrGeminiCitationSource::Original),
        ..Default::default()
    }
}

/// A candidate's grounding member, and its list of grounding chunks.
pub(super) const FIELD_GROUNDING_METADATA: &str = "groundingMetadata";
const FIELD_GROUNDING_CHUNKS: &str = "groundingChunks";

/// Most bytes of grounding chunks and cited text one candidate may clone into citations.
const MAX_GROUNDING_CLONE_BYTES: usize = 8 * 1024 * 1024;

/// An [`std::io::Write`] that only counts what it is handed.
struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
include!("tests/citations_read_gemini_grounding_citations_helper.rs");

/// Append into the operation's final citation vector, shared with the legacy source slot.
fn extend_grounding_citations_at(
    candidate: &serde_json::Value,
    anchor: &Anchor<'_>,
    out: &mut Vec<IrCitation>,
    cloned_bytes: &mut usize,
) {
    let Some(gm) = candidate.get(FIELD_GROUNDING_METADATA) else {
        return;
    };
    let chunks = gm
        .get(FIELD_GROUNDING_CHUNKS)
        .and_then(|c| c.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    if chunks.is_empty() {
        return;
    }

    let supports = gm
        .get("groundingSupports")
        .and_then(|s| s.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    if supports.is_empty() {
        for chunk in chunks {
            if !push_grounding_source(chunk, cloned_bytes, out) {
                report_grounding_clone_loss();
                break;
            }
        }
        return;
    }
    let parts = candidate
        .get(keys::CONTENT)
        .and_then(|c| c.get(FIELD_PARTS))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice);
    extend_grounding_supports_at(
        supports.iter().map(GroundingSupport::borrow),
        chunks,
        anchor,
        parts,
        out,
        cloned_bytes,
    );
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
    chunk: &serde_json::Value,
    cloned_bytes: &mut usize,
    out: &mut Vec<crate::codec::ir::IrCitation>,
) -> bool {
    *cloned_bytes = cloned_bytes.saturating_add(chunk_size(chunk));
    if *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
        return false;
    }
    let (url, title) = grounding_chunk_source(chunk);
    if url.is_none() && title.is_none() {
        return true;
    }
    out.push(crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(keys::WEB_SEARCH_RESULT_LOCATION.to_string()),
        cited_text: None,
        title,
        url,
        document_index: None,
        start_index: None,
        end_index: None,
        encrypted_index: None,
        raw: Some(chunk.clone()),
        ..Default::default()
    });

    true
}

fn grounding_chunk_source(chunk: &serde_json::Value) -> (Option<String>, Option<String>) {
    let inner = chunk
        .get(keys::WEB)
        .or_else(|| chunk.get(FIELD_RETRIEVED_CONTEXT))
        .unwrap_or(chunk);
    (
        inner
            .get(FIELD_URI)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        inner
            .get(keys::TITLE)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    )
}

/// Convert the available segment/chunk links into citations under the shared clone budget.
fn extend_grounding_supports_at<'a>(
    supports: impl Iterator<Item = GroundingSupport<'a>>,
    chunks: &[serde_json::Value],
    anchor: &Anchor<'_>,
    parts: Option<&[serde_json::Value]>,
    out: &mut Vec<crate::codec::ir::IrCitation>,
    cloned_bytes: &mut usize,
) {
    let mut supports = supports.peekable();
    if supports.peek().is_none() {
        return;
    }
    let mut prefix = 0usize;
    let part_starts: Option<Vec<Option<(usize, usize)>>> = parts.map(|parts| {
        parts
            .iter()
            .map(|part| {
                let text = part
                    .get(keys::TEXT)
                    .and_then(|v| v.as_str())
                    .filter(|_| part.get(FIELD_THOUGHT).and_then(|v| v.as_bool()) != Some(true));
                text.map(|text| {
                    let start = prefix;
                    prefix += text.len();
                    (start, text.len())
                })
            })
            .collect()
    });
    let char_index = anchor.index();

    // The support (numbered from 1) that last cited each chunk: a chunk index repeated inside one
    // support is read once, with no per-support set.
    let mut cited_by = vec![0; chunks.len()];
    for (support_no, support) in (1usize..).zip(supports) {
        if chunks.is_empty() || *cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
            break;
        }
        let segment = support.segment;
        let part = segment
            .and_then(|s| s.get("partIndex"))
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
                .and_then(|s| s.get(FIELD_START_INDEX))
                .and_then(|v| v.as_i64()),
        );
        let end = convert(
            segment
                .and_then(|s| s.get(FIELD_END_INDEX))
                .and_then(|v| v.as_i64()),
        );
        let cited_text = segment
            .and_then(|s| s.get(keys::TEXT))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        for i in support.chunk_indices() {
            let Some(chunk) = chunks.get(i) else {
                continue;
            };

            if cited_by[i] == support_no {
                continue;
            }
            cited_by[i] = support_no;
            if !push_grounding_span(chunk, (start, end), cited_text, cloned_bytes, out) {
                break;
            }
        }
    }
}

fn push_grounding_span(
    chunk: &serde_json::Value,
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
    let (url, title) = grounding_chunk_source(chunk);
    if url.is_none() && title.is_none() {
        return true;
    }
    out.push(crate::codec::ir::IrCitation {
        domain: None,
        kind: Some(keys::WEB_SEARCH_RESULT_LOCATION.to_string()),
        cited_text: cited_text.map(String::from),
        title,
        url,
        document_index: None,
        start_index: start,
        end_index: end,
        encrypted_index: None,

        raw: Some(chunk.clone()),
        ..Default::default()
    });
    true
}

/// Visible character start -> (exclusive character end, IR block index).
pub(super) type TextBlockRanges = BTreeMap<usize, (usize, usize)>;

/// Project a candidate-wide citation into the half-open intersection with each visible text
/// block. Every original source keeps its wire object on the first fragment for Gemini replay.
pub(super) fn project_citations(
    citations: Vec<IrCitation>,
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
                    + c.kind.as_ref().map_or(0, String::len);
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
                            cited_text: quote.map(str::to_owned),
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
    candidate: &serde_json::Value,
    content: &mut [crate::codec::ir::IrBlock],
) {
    if candidate.get(FIELD_CITATION_METADATA).is_none()
        && candidate.get(FIELD_GROUNDING_METADATA).is_none()
    {
        return;
    }
    let mut text = String::new();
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
                text.push_str(part);
            }
        }
    }
    let Some(first) = first else { return };
    let anchor = Anchor::text(Some(&text));
    let mut cloned_bytes = 0;
    let citations = read_citations_at(candidate, &anchor, &mut cloned_bytes);
    if citations.is_empty() {
        return;
    }
    // An empty span at EOF belongs on the final block. Unanchored sources use the first block.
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
        citations,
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

/// Native source objects carry their original candidate-wide byte coordinates verbatim.
pub(super) fn native_citation_source(
    c: &crate::codec::ir::IrCitation,
) -> Option<&serde_json::Value> {
    c.raw.as_ref().filter(|raw| {
        c.gemini_source == Some(IrGeminiCitationSource::Original)
            || raw.get(FIELD_URI).is_some()
            || raw.get(FIELD_START_INDEX).is_some()
            || raw.get(FIELD_END_INDEX).is_some()
    })
}

/// Map a neutral [`crate::codec::ir::IrCitation`] to a Gemini `citationSources[]` entry.
pub(super) fn write_gemini_citation(
    c: &crate::codec::ir::IrCitation,
    span: Option<(i64, i64)>,
) -> Option<serde_json::Value> {
    if c.gemini_source == Some(IrGeminiCitationSource::Continuation) {
        return None;
    }
    if let Some(raw) = native_citation_source(c) {
        return Some(raw.clone());
    }
    let mut obj = serde_json::Map::new();
    if let Some((start, end)) = span {
        obj.insert(FIELD_START_INDEX.to_string(), serde_json::json!(start));
        obj.insert(FIELD_END_INDEX.to_string(), serde_json::json!(end));
    } else if c.start_index.is_some() || c.end_index.is_some() || c.cited_text.is_some() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping unanchored citation coordinates on Gemini egress"
        );
    }
    if let Some(u) = &c.url {
        obj.insert(FIELD_URI.to_string(), serde_json::json!(u));
    }
    if let Some(t) = &c.title {
        obj.insert(keys::TITLE.to_string(), serde_json::json!(t));
    }

    if let Some(d) = c
        .raw
        .as_ref()
        .and_then(|r| r.get(keys::WEB).or_else(|| r.get(FIELD_RETRIEVED_CONTEXT)))
        .and_then(|w| w.get(keys::DOMAIN))
        .and_then(|d| d.as_str())
    {
        obj.insert(keys::DOMAIN.to_string(), serde_json::json!(d));
    }
    if obj.is_empty() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping citation with no Gemini representation"
        );
        None
    } else {
        Some(serde_json::Value::Object(obj))
    }
}

/// A grounded candidate's `groundingMetadata.groundingChunks[].web` as the IR's hosted web-search
/// record (DF-MAP item 2): each web chunk's `uri` and `title` as a result.
pub(super) fn read_grounding_record(
    candidate: &serde_json::Value,
) -> Option<crate::codec::ir::IrBlock> {
    // These results and strings are the hosted record's final IR ownership, not an
    // intermediate representation: the provider document is released after this read.
    let results: Vec<crate::codec::ir::IrSearchResult> = candidate
        .get(FIELD_GROUNDING_METADATA)?
        .get(FIELD_GROUNDING_CHUNKS)?
        .as_array()?
        .iter()
        .filter_map(|chunk| {
            let web = chunk.get(keys::WEB)?;
            Some(crate::codec::ir::IrSearchResult {
                url: web.get(FIELD_URI)?.as_str()?.to_string(),
                title: web
                    .get(keys::TITLE)
                    .and_then(|t| t.as_str())
                    .map(String::from),
                snippet: None,
            })
        })
        .collect();
    (!results.is_empty()).then_some(crate::codec::ir::IrBlock::HostedToolRecord {
        kind: crate::codec::ir::IrHostedToolKind::WebSearch,
        call_id: None,
        status: None,
        results,
    })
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
