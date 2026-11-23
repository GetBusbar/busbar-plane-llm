// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Per-stream working data shared with the wire readers.

use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub(crate) struct PartSpan {
    pub(crate) part_start: usize,
    pub(crate) answer_start: usize,
    pub(crate) bytes: usize,
    pub(crate) char_start: usize,
    pub(crate) chars: usize,
    pub(crate) block: usize,
    pub(crate) block_start: usize,
}

/// Private Gemini stream state: the wire's global chunk registry and Part-to-answer coordinates.
#[derive(Debug, Clone, Default)]
pub(crate) struct CitationState {
    pub(crate) chunks: Vec<serde_json::Value>,
    pub(crate) supports: std::collections::BTreeSet<String>,
    pub(crate) parts: std::collections::BTreeMap<usize, Vec<PartSpan>>,
    pub(crate) blocks: std::collections::BTreeMap<usize, (usize, usize, usize)>,
    pub(crate) retained_bytes: usize,
    pub(crate) overflowed: bool,
    pub(crate) loss_reported: bool,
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
/// Bounded call metadata observed on one provider stream. Payloads are never retained.
/// A completed event can survive a cut stream, and a final snapshot refines the same identities.
#[derive(Debug, Clone, Default)]
pub(crate) struct StreamCalls {
    pub(crate) items: BTreeMap<String, CallFact>,
    pub(crate) indices: BTreeMap<u64, String>,
    pub(crate) snapshot: bool,
    pub(crate) refused: bool,
}
