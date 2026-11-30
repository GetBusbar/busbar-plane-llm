// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Per-stream working data shared with the wire readers.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub(crate) struct PartSpan {
    pub(crate) part_start: usize,
    pub(crate) answer_start: usize,
    pub(crate) bytes: usize,
    pub(crate) block: usize,
}

/// Private Gemini stream state: the wire's global chunk registry and Part-to-answer coordinates.
#[derive(Debug, Clone, Default)]
pub(crate) struct CitationState {
    /// Last text index and answer-relative start after its active index was retired.
    pub(crate) last_closed_text: Option<(usize, usize)>,
    /// Each grounding chunk as the IR keeps it: canonical text.
    pub(crate) chunks: Vec<crate::codec::json::RawJson>,
    // Count occurrences within each list: a replay must preserve its original multiplicity.
    pub(crate) source_lists: usize,
    // Keyed by the source's captured text, which the registry owns (its identity).
    pub(crate) sources: BTreeMap<crate::codec::json::RawJson, SourceOccurrences>,
    pub(crate) source_loss_reported: bool,
    // Source offsets are valid only inside the contiguous text with recorded block ownership.
    pub(crate) indexed_bytes: usize,
    pub(crate) text_truncated: bool,
    // A support is a segment/chunk association. The same index may support several segments,
    // and a later registry entry resolves each waiting association exactly once.
    // Each kept segment by its identity's hash and its index in `segments` (the one copy).
    pub(crate) segment_ids: BTreeSet<(u64, usize)>,
    pub(crate) segments: Vec<crate::codec::json::RawJson>,
    pub(crate) linked: BTreeSet<(usize, usize)>,
    pub(crate) pending: BTreeMap<usize, Vec<usize>>,
    // Chunk is known. Wake each link only when its native Part has the required byte extent.
    pub(crate) pending_text: BTreeMap<(usize, u64), Vec<(usize, usize)>>,
    pub(crate) text_ready: Vec<(usize, usize)>,
    pub(crate) parts: std::collections::BTreeMap<usize, Vec<PartSpan>>,
    pub(crate) blocks: BTreeMap<usize, (usize, usize)>,
    pub(crate) retained_bytes: usize,
    pub(crate) overflowed: bool,
    pub(crate) loss_reported: bool,
    /// One frame's citations before they are projected onto its blocks: reused by every frame,
    /// emptied as they are projected.
    pub(crate) frame_citations: Vec<crate::codec::ir::IrCitation>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SourceOccurrences {
    pub(crate) list: usize,
    pub(crate) count: usize,
    pub(crate) emitted: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShellEnvironment {
    Local,
    Container(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallFact {
    pub(crate) kind: usize,
    pub(crate) container: Option<String>,
    pub(crate) environment: Option<ShellEnvironment>,
    pub(crate) final_status: Option<&'static str>,
}
#[derive(Debug, Clone, Default)]
pub(crate) struct ItemBindings {
    pub(crate) positions: BTreeMap<u64, (String, Option<String>)>,
    pub(crate) identities: BTreeMap<String, (String, u64)>,
}

/// Bounded call metadata observed on one provider stream. Payloads are never retained.
/// A completed event can survive a cut stream, and a final snapshot refines the same identities.
#[derive(Debug, Clone, Default)]
pub(crate) struct StreamCalls {
    pub(crate) items: BTreeMap<String, CallFact>,
    pub(crate) bindings: ItemBindings,
    pub(crate) snapshot: bool,
    pub(crate) refused: bool,
}
