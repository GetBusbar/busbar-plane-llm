//! Gemini citation offsets (UTF-8 bytes on the wire, characters in the IR) and the
//! `citationMetadata` / `groundingMetadata` read and write.

use super::{
    FIELD_CITATION_METADATA, FIELD_CITATION_SOURCES, FIELD_END_INDEX, FIELD_PARTS,
    FIELD_RETRIEVED_CONTEXT, FIELD_START_INDEX, FIELD_THOUGHT, FIELD_URI,
};
use crate::codec::keys;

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

/// Map a candidate's `citationMetadata.citationSources[]` to neutral [`crate::codec::ir::IrCitation`]s.
pub(super) fn read_gemini_citations(
    candidate: &serde_json::Value,
    anchor_text: Option<&str>,
) -> Vec<crate::codec::ir::IrCitation> {
    read_citations_at(candidate, &Anchor::text(anchor_text))
}

/// The stream's read: `text` is the answer streamed so far and `marks` the index kept as it grew
/// ([`extend_char_marks`]), so a citation chunk converts without walking the answer.
pub(super) fn read_gemini_streamed_citations(
    candidate: &serde_json::Value,
    text: &str,
    marks: &[usize],
    state: &mut GeminiCitationState,
    sources_emitted: &mut usize,
) -> Result<Vec<crate::codec::ir::IrCitation>, Vec<crate::codec::ir::IrCitation>> {
    let anchor = Anchor {
        text: Some(text),
        index: std::cell::OnceCell::from(GeminiCharIndex::from_marks(text, marks)),
    };

    let sources = candidate
        .get(FIELD_CITATION_METADATA)
        .and_then(|metadata| metadata.get(FIELD_CITATION_SOURCES))
        .and_then(serde_json::Value::as_array);
    let mut out = sources.map_or_else(Vec::new, |sources| {
        let fresh = sources.get(*sources_emitted..).unwrap_or_default();
        *sources_emitted = (*sources_emitted).max(sources.len());
        read_citation_sources(fresh, &anchor)
    });
    if state.overflowed {
        return state.retention_loss(out);
    }
    let gm = candidate.get(FIELD_GROUNDING_METADATA);
    let new_chunks = gm
        .and_then(|g| g.get(FIELD_GROUNDING_CHUNKS))
        .and_then(|v| v.as_array());
    let accepted_from = state.chunks.len();
    for chunk in new_chunks.into_iter().flatten() {
        if !state.retain(chunk_size(chunk)) {
            break;
        }
        state.chunks.push(chunk.clone());
    }
    let supports = gm
        .and_then(|g| g.get("groundingSupports"))
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let source_count = out.len();
    if supports.is_empty() {
        if !state.overflowed {
            // Only this call's new chunks are eligible for source-only grounding output.
            extend_grounding_citations_at(
                candidate,
                &anchor,
                Some(&state.chunks[accepted_from..]),
                None,
                &mut out,
            );
        }
    } else {
        let fresh = supports
            .iter()
            .map(GroundingSupport::borrow)
            .map_while(|support| {
                let bytes = chunk_size(&support);
                if bytes > MAX_GROUNDING_CLONE_BYTES {
                    retain_grounding(&mut state.retained_bytes, &mut state.overflowed, bytes);
                    return None;
                }
                // This key is owned by the response-wide deduplication set. The view itself
                // borrows both wire fields; it never builds or clones an identity tree.
                let Ok(key) = crate::codec::json::legacy::to_string(&support) else {
                    state.overflowed = true;
                    return None;
                };
                if state.supports.contains(&key) {
                    return Some(None);
                }
                if !retain_grounding(&mut state.retained_bytes, &mut state.overflowed, key.len()) {
                    return None;
                }
                state.supports.insert(key);
                Some(Some(support))
            })
            .flatten();
        extend_grounding_supports_at(
            fresh,
            &state.chunks,
            &anchor,
            None,
            Some(&|part, offset, end| {
                GeminiCitationState::byte_offset(&state.parts, part, offset, end)
            }),
            &mut out,
        );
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
    char_start: usize,
    chars: usize,
    block: usize,
    block_start: usize,
}

/// Private Gemini stream state: the wire's global chunk registry and Part-to-answer coordinates.
#[derive(Debug, Clone, Default)]
pub(crate) struct GeminiCitationState {
    /// Last text index and answer-relative start after its active index was retired.
    pub(super) last_closed_text: Option<(usize, usize)>,
    chunks: Vec<serde_json::Value>,
    supports: std::collections::BTreeSet<String>,
    parts: std::collections::BTreeMap<usize, Vec<PartSpan>>,
    blocks: std::collections::BTreeMap<usize, (usize, usize, usize)>,
    retained_bytes: usize,
    overflowed: bool,
    loss_reported: bool,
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
                last.chars += chars;
                self.blocks.insert(
                    last.char_start,
                    (last.char_start + last.chars, last.block, last.block_start),
                );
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
            char_start,
            chars,
            block,
            block_start,
        });
        self.blocks
            .insert(char_start, (char_start + chars, block, block_start));
    }

    fn byte_offset(
        parts: &std::collections::BTreeMap<usize, Vec<PartSpan>>,
        part: usize,
        offset: i64,
        end: bool,
    ) -> Option<i64> {
        let Some(spans) = parts.get(&part) else {
            return (part == 0 && parts.is_empty()).then_some(offset);
        };
        let offset = usize::try_from(offset.max(0)).ok()?;

        let span = spans
            .get(spans.partition_point(|s| {
                if end {
                    offset > s.part_start + s.bytes
                } else {
                    offset >= s.part_start + s.bytes
                }
            }))
            .or_else(|| spans.last())?;
        Some((span.answer_start + offset.saturating_sub(span.part_start).min(span.bytes)) as i64)
    }

    pub(super) fn owner(&self, char_offset: i64) -> Option<(usize, usize)> {
        let char_offset = usize::try_from(char_offset.max(0)).ok()?;
        self.blocks
            .range(..=char_offset)
            .next_back()
            .filter(|(_, (end, _, _))| char_offset < *end)
            .map(|(_, (_, block, start))| (*block, *start))
    }
}

fn retain_grounding(retained_bytes: &mut usize, overflowed: &mut bool, bytes: usize) -> bool {
    *retained_bytes = retained_bytes.saturating_add(bytes);
    *overflowed |= *retained_bytes > MAX_GROUNDING_CLONE_BYTES;
    !*overflowed
}

/// The two identity members, in the legacy key order, borrowed until final IR/state ownership.
/// Missing members serialize as null, just like the previous identity object.
#[derive(serde::Serialize)]
struct GroundingSupport<'a> {
    #[serde(rename = "groundingChunkIndices")]
    indices: Option<&'a serde_json::Value>,
    segment: Option<&'a serde_json::Value>,
}

impl<'a> GroundingSupport<'a> {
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
) -> Vec<crate::codec::ir::IrCitation> {
    let sources = candidate
        .get(FIELD_CITATION_METADATA)
        .and_then(|m| m.get(FIELD_CITATION_SOURCES))
        .and_then(|s| s.as_array());
    let Some(sources) = sources else {
        return grounding_citations_at(candidate, anchor, None, None);
    };

    let mut out = read_citation_sources(sources, anchor);
    extend_grounding_citations_at(candidate, anchor, None, None, &mut out);
    out
}

/// Borrow the source list directly; each item owns only what its final IR citation keeps.
fn read_citation_sources(
    sources: &[serde_json::Value],
    anchor: &Anchor<'_>,
) -> Vec<crate::codec::ir::IrCitation> {
    let char_index = anchor.index();
    sources
        .iter()
        .map(move |src| {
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
                ..Default::default()
            }
        })
        .collect()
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

fn grounding_citations_at(
    candidate: &serde_json::Value,
    anchor: &Anchor<'_>,
    accumulated_chunks: Option<&[serde_json::Value]>,
    part_offset: Option<&dyn Fn(usize, i64, bool) -> Option<i64>>,
) -> Vec<crate::codec::ir::IrCitation> {
    let mut out = Vec::new();
    extend_grounding_citations_at(candidate, anchor, accumulated_chunks, part_offset, &mut out);
    out
}

/// Append into the operation's final citation vector, shared with the legacy source slot.
fn extend_grounding_citations_at(
    candidate: &serde_json::Value,
    anchor: &Anchor<'_>,
    accumulated_chunks: Option<&[serde_json::Value]>,
    part_offset: Option<&dyn Fn(usize, i64, bool) -> Option<i64>>,
    out: &mut Vec<crate::codec::ir::IrCitation>,
) {
    let Some(gm) = candidate.get(FIELD_GROUNDING_METADATA) else {
        return;
    };
    let chunks = accumulated_chunks.unwrap_or_else(|| {
        gm.get(FIELD_GROUNDING_CHUNKS)
            .and_then(|c| c.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default()
    });
    if chunks.is_empty() {
        return;
    }

    let supports = gm
        .get("groundingSupports")
        .and_then(|s| s.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    if supports.is_empty() {
        let mut cloned_bytes = 0usize;
        for chunk in chunks {
            cloned_bytes = cloned_bytes.saturating_add(chunk_size(chunk));
            if cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
                break;
            }
            let (url, title) = grounding_chunk_source(chunk);
            if url.is_none() && title.is_none() {
                continue;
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
        part_offset,
        out,
    );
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

/// Consume support views directly into the final sink. The iterator may retain stream identities,
/// so it must be drained even after the per-call output clone budget has been exhausted.
fn extend_grounding_supports_at<'a>(
    supports: impl Iterator<Item = GroundingSupport<'a>>,
    chunks: &[serde_json::Value],
    anchor: &Anchor<'_>,
    parts: Option<&[serde_json::Value]>,
    part_offset: Option<&dyn Fn(usize, i64, bool) -> Option<i64>>,
    out: &mut Vec<crate::codec::ir::IrCitation>,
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

    let mut cloned_bytes = 0usize;
    // The support (numbered from 1) that last cited each chunk: a chunk index repeated inside one
    // support is read once, with no per-support set.
    let mut cited_by = vec![0usize; chunks.len()];
    for (support_no, support) in (1usize..).zip(supports) {
        if chunks.is_empty() || cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
            continue;
        }
        let segment = support.segment;
        let part = segment
            .and_then(|s| s.get("partIndex"))
            .map_or(Some(0), |v| {
                v.as_u64().and_then(|i| usize::try_from(i).ok())
            });
        let convert = |offset: Option<i64>, end: bool| {
            offset.and_then(|offset| {
                let part = part?;
                let absolute = if let Some(convert) = part_offset {
                    convert(part, offset, end)?
                } else if let Some(parts) = &part_starts {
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
            false,
        );
        let end = convert(
            segment
                .and_then(|s| s.get(FIELD_END_INDEX))
                .and_then(|v| v.as_i64()),
            true,
        );
        let cited_text = segment
            .and_then(|s| s.get(keys::TEXT))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        for idx in support
            .indices
            .and_then(|v| v.as_array())
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let Some((i, chunk)) = idx
                .as_u64()
                .and_then(|i| chunks.get(i as usize).map(|c| (i as usize, c)))
            else {
                continue;
            };

            if cited_by[i] == support_no {
                continue;
            }
            cited_by[i] = support_no;

            cloned_bytes = cloned_bytes
                .saturating_add(chunk_size(chunk))
                .saturating_add(cited_text.map_or(0, str::len));
            if cloned_bytes > MAX_GROUNDING_CLONE_BYTES {
                break;
            }
            let (url, title) = grounding_chunk_source(chunk);
            if url.is_none() && title.is_none() {
                continue;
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
        }
    }
}

/// Attach a candidate's `citationMetadata.citationSources[]` to the right Text block(s) of `content`,
/// with indices relative to that block's own text.
pub(super) fn attach_gemini_citations_to_text_blocks(
    candidate: &serde_json::Value,
    content: &mut [crate::codec::ir::IrBlock],
) {
    fn block_text(block: &crate::codec::ir::IrBlock) -> Option<&str> {
        match block {
            crate::codec::ir::IrBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        }
    }
    let text_blocks = content.iter().filter(|b| block_text(b).is_some()).count();
    if text_blocks == 0 {
        return;
    }

    let full_text: String = content.iter().filter_map(block_text).collect();

    let citations = read_gemini_citations(candidate, Some(&full_text));
    if citations.is_empty() {
        return;
    }

    let mut block_char_ranges: Vec<(usize, i64, i64)> = Vec::with_capacity(text_blocks);
    let mut cursor: i64 = 0;
    for (content_idx, text) in content
        .iter()
        .enumerate()
        .filter_map(|(i, b)| block_text(b).map(|t| (i, t)))
    {
        let len = text.chars().count() as i64;
        block_char_ranges.push((content_idx, cursor, cursor + len));
        cursor += len;
    }

    for citation in citations {
        let start = citation.start_index.unwrap_or(0);
        let owner = block_char_ranges
            .iter()
            .find(|&&(_, s, e)| start >= s && start < e)
            .or_else(|| block_char_ranges.last());
        let Some(&(content_idx, block_start, _)) = owner else {
            continue;
        };
        let mut relative = citation;
        relative.start_index = relative.start_index.map(|s| s - block_start);
        relative.end_index = relative.end_index.map(|e| e - block_start);
        if let Some(crate::codec::ir::IrBlock::Text {
            citations: block_citations,
            ..
        }) = content.get_mut(content_idx)
        {
            block_citations.push(relative);
        }
    }
}

/// Native source objects carry their original candidate-wide byte coordinates verbatim.
pub(super) fn native_citation_source(
    c: &crate::codec::ir::IrCitation,
) -> Option<&serde_json::Value> {
    c.raw.as_ref().filter(|raw| {
        raw.get(FIELD_URI).is_some()
            || raw.get(FIELD_START_INDEX).is_some()
            || raw.get(FIELD_END_INDEX).is_some()
    })
}

/// Map a neutral [`crate::codec::ir::IrCitation`] to a Gemini `citationSources[]` entry.
pub(super) fn write_gemini_citation(
    c: &crate::codec::ir::IrCitation,
    span: Option<(i64, i64)>,
) -> Option<serde_json::Value> {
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
