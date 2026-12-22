// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cohere v2 protocol reader/writer implementation.

use crate::codec::ir::{IrCohereCitation, IrStreamEvent};
use crate::codec::json::{legacy, Map, Value};
use crate::codec::keys;
use crate::codec::protocol::*;
#[cfg(test)]
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::json::json;
#[cfg(test)]
use busbar_plugin_sdk::upstream::StatusClass;
use http::StatusCode;

use super::proto_codec::*;

use super::proto_codec::{Protocol, ProtocolReader, ProtocolWriter};

pub mod handler;
mod provider;
pub(super) mod routes;
#[rustfmt::skip]
#[path = "map.gen.rs"]
mod map;
mod reader;
pub(super) use reader::response_usage_only;
mod writer;

/// Build this dialect's wire codec. A fresh instance per resolution (the writer carries per-stream
/// mutable state).
pub fn protocol() -> Protocol {
    Protocol::new(VENDOR_NAME, CohereReader, CohereWriter::new())
}

/// Router detection: the v2/v1 chat paths (`/v2/chat`, `/v1/chat`, rung 8) and the v2 embed/rerank
/// paths (`/v2/embed`, `/v2/rerank`, rung 9).
fn claims(
    _h: crate::codec::protocol::HeadFields<'_>,
    path: &str,
) -> Option<crate::codec::protocol::ClaimStrength> {
    use crate::codec::protocol::ClaimStrength;
    if path.ends_with("/v2/chat") || path.ends_with("/v1/chat") {
        return Some(ClaimStrength(8));
    }
    if path.ends_with("/v2/embed") || path.ends_with("/v2/rerank") {
        return Some(ClaimStrength(9));
    }
    None
}

/// Headerless residual detection: an exact `/v2/chat` names Cohere (rung 50).
fn residual_claims(path: &str) -> Option<crate::codec::protocol::ClaimStrength> {
    if path == "/v2/chat" {
        return Some(crate::codec::protocol::ClaimStrength(50));
    }
    None
}

/// Cohere's declaration.
pub const DECL: ProtocolDecl = ProtocolDecl {
    provider: &provider::PROVIDER,
    projection: crate::codec::ir::projection::MESSAGES,
    name: VENDOR_NAME,
    codec: dialect_codec!(VENDOR_NAME),
    handler: Some(&handler::CohereRequestHandler),
    verbs: &[
        crate::sdk::operation::OpVerb::CHAT,
        crate::sdk::operation::OpVerb::EMBEDDINGS,
        crate::sdk::operation::OpVerb::RERANK,
    ],
    #[cfg(test)]
    head_keys: super::proto_codec::LLM_CHAT_HEAD_KEYS,
    streaming_content_type: Some(crate::codec::protocol::TEXT_EVENT_STREAM),
    array_stream_shim_key: None,

    native_tool_id_prefix: None,
    stream_usage_requires_opt_in: false,
    requires_max_tokens: false,
    #[cfg(test)]
    stop_sequence_cap: Some((5, "Cohere")),
    cache_markers_model_gated: false,
    fills_thought_signature: false,
    frame_after_message_start: None,
    max_cache_control_breakpoints: None,
    #[cfg(test)]
    quota_exceeded_status: http::StatusCode::TOO_MANY_REQUESTS.as_u16(),
    ingress_is_eventstream: false,
    emits_sse_done_terminator: false,

    max_citations_per_delta: Some(1),

    egress_user_agent: "cohere-python/5.11.0",
    has_model_in_url: false,
    auth_failure_status_and_kind: (
        http::StatusCode::UNAUTHORIZED.as_u16(),
        crate::codec::protocol::ERR_TYPE_AUTHENTICATION,
    ),
    ingress_relayed_response_header_names: &[],
    auth_failure_message: "invalid api token",
    has_native_path_not_found: false,
    egress_stream_accept: crate::codec::protocol::TEXT_EVENT_STREAM,

    models_list_envelope: None,
    model_object: None,
    claims: Some(claims),
    residual_claims: Some(residual_claims),
    residual_default: false,
    vendor_response_metadata: None,

    list_models_fingerprint_headers: &[],
    static_headers: &[],
};

/// This dialect's registration (its one line is in `crate::codec::DIALECTS`).
pub(crate) const ENTRY: super::proto_codec::DialectEntry = super::proto_codec::DialectEntry {
    decl: &DECL,
    protocol,
    with_writer: |f| {
        let w = CohereWriter::new();
        f(&w)
    },
    with_reader: |f| f(&CohereReader),
    leaf: &handler::LEAF,
};

/// Upstream URL path for the Cohere v2 chat endpoint (mirrors `PATH_UPSTREAM` in openai_chat.rs and anthropic.rs).
const PATH_UPSTREAM: &str = "/v2/chat";

const CITATION_CONTENT_INDEX: &str = "content_index";

fn read_cohere_citation_with_scratch<'a, J: crate::codec::ir::JsonBridge<'a>>(
    entry: J,
    scratch: &mut crate::codec::wire::Scratch,
) -> Option<crate::codec::ir::IrCitation> {
    let start_index = entry.member(keys::START).and_then(|v| v.as_i64());
    let end_index = entry.member(keys::END).and_then(|v| v.as_i64());
    let cited_text = entry
        .member(keys::TEXT)
        .and_then(|v| v.string())
        .filter(|s| !s.is_empty());
    if start_index.is_none()
        && end_index.is_none()
        && cited_text.is_none()
        && entry.member(SOURCES).is_none()
    {
        return None;
    }

    let group = entry
        .capture_json(scratch)
        .map(crate::codec::ir::IrJson::from);
    let mut citation = crate::codec::ir::IrCitation {
        kind: Some(std::borrow::Cow::Borrowed("web_search_result_location")),
        cited_text,
        start_index,
        end_index,
        cohere: Some(IrCohereCitation {
            group,
            answer_start: 0,
        }),
        ..Default::default()
    };
    let mut first_source = None;
    for_each_cohere_document_source(&citation, |url, title| {
        if first_source.is_none() {
            first_source = Some((
                url.map(std::borrow::Cow::into_owned),
                title.map(std::borrow::Cow::into_owned),
            ));
        }
    });
    if let Some((url, title)) = first_source {
        citation.url = url;
        citation.title = title;
    }
    Some(citation)
}

fn read_cohere_citation<'a, J: crate::codec::ir::JsonBridge<'a>>(
    entry: J,
) -> Option<crate::codec::ir::IrCitation> {
    let mut scratch = crate::codec::wire::Scratch::default();
    read_cohere_citation_with_scratch(entry, &mut scratch)
}

fn read_cohere_citations<'a, J: crate::codec::ir::JsonBridge<'a>>(
    citations: J,
) -> Vec<crate::codec::ir::IrCitation> {
    if citations.kind() != crate::codec::wire::Kind::Array {
        return Vec::new();
    }
    let mut scratch = crate::codec::wire::Scratch::default();
    citations
        .elems()
        .filter_map(|entry| read_cohere_citation_with_scratch(entry, &mut scratch))
        .collect()
}

fn for_each_cohere_document_source_json<'a, J: crate::codec::wire::Json<'a>>(
    raw: J,
    mut f: impl FnMut(Option<std::borrow::Cow<'a, str>>, Option<std::borrow::Cow<'a, str>>),
) {
    use crate::codec::wire::{Json, Kind};
    let Some(sources) = raw.member(SOURCES).filter(|s| s.kind() == Kind::Array) else {
        return;
    };
    for source in sources.elems() {
        match source.member(keys::TYPE) {
            Some(kind) if kind.text_is(keys::DOCUMENT) => {}
            None if source.member("tool_output").is_none() => {}
            _ => continue,
        }
        let Some(doc) = source
            .member(keys::DOCUMENT)
            .filter(|d| d.kind() == Kind::Object)
        else {
            continue;
        };
        let url = doc
            .member(keys::URL)
            .and_then(Json::text)
            .filter(|s| !s.is_empty());
        let title = doc
            .member(keys::TITLE)
            .and_then(Json::text)
            .filter(|s| !s.is_empty());
        if url.is_some() || title.is_some() {
            f(url, title);
        }
    }
}

fn for_each_cohere_document_source<'a>(
    citation: &'a crate::codec::ir::IrCitation,
    f: impl FnMut(Option<std::borrow::Cow<'a, str>>, Option<std::borrow::Cow<'a, str>>),
) {
    let Some(raw) = citation.cohere_group() else {
        return;
    };
    match raw.canon() {
        Some(canon) => for_each_cohere_document_source_json(canon.raw(), f),
        None => for_each_cohere_document_source_json(raw.tree(), f),
    }
}

fn cohere_text_citation(citation: &crate::codec::ir::IrCitation) -> bool {
    use crate::codec::wire::Json;
    let Some(raw) = citation.cohere_group() else {
        return true;
    };
    match raw.canon() {
        Some(canon) => canon
            .raw()
            .member(keys::TYPE)
            .is_none_or(|kind| kind.text_is("TEXT_CONTENT")),
        None => raw
            .tree()
            .get(keys::TYPE)
            .is_none_or(|kind| kind.as_str() == Some("TEXT_CONTENT")),
    }
}

fn cohere_citation_index(citation: &crate::codec::ir::IrCitation) -> Option<Option<usize>> {
    let raw = citation.cohere_group()?;
    match raw.canon() {
        Some(canon) => canon
            .raw()
            .member(CITATION_CONTENT_INDEX)
            .map(|index| index.as_u64().and_then(|index| usize::try_from(index).ok())),
        None => raw
            .tree()
            .get(CITATION_CONTENT_INDEX)
            .map(|index| index.as_u64().and_then(|index| usize::try_from(index).ok())),
    }
}

fn note_citation_drop(path: &'static str, message: &'static str) {
    crate::codec::drops::note(crate::codec::drops::Dropped::new(
        path,
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        message,
    ));
}

fn note_cohere_citation_projection(
    citation: &crate::codec::ir::IrCitation,
    source_path: &'static str,
    has_text: bool,
) {
    use crate::codec::drops::Direction;
    if citation.cohere.is_none() {
        return;
    }
    let loss = crate::codec::drops::with_target(|direction, target| {
        match (direction, target) {
            (Direction::Request, PROTO_OPENAI | PROTO_GEMINI) =>
                Some("dropping Cohere citation history because the target request has no citation carrier"),
            (_, PROTO_ANTHROPIC) =>
                Some("dropping Cohere citations because Anthropic requires a native citation source locator"),
            (_, PROTO_BEDROCK) if !has_text =>
                Some("dropping Cohere citations because Bedrock requires associated visible text"),
            (_, PROTO_OPENAI | PROTO_RESPONSES) => {
                let has_span = citation.start_index.zip(citation.end_index).is_some()
                    || citation.cited_text.is_some();
                let mut any_none_url = false;
                let mut any_some_url = false;
                for_each_cohere_document_source(citation, |url, _| {
                    if url.is_some() {
                        any_some_url = true;
                    } else {
                        any_none_url = true;
                    }
                });
                if !has_text || !has_span {
                    Some("dropping a Cohere citation without a visible text span required by OpenAI URL annotations")
                } else if any_none_url || !any_some_url {
                    Some("dropping a Cohere citation source without a URL required by OpenAI URL annotations")
                } else {
                    None
                }
            }
            _ => None,
        }
    }).flatten();
    if let Some(message) = loss {
        note_citation_drop(source_path, message);
    }
}

fn set_cohere_answer_start(citation: &mut crate::codec::ir::IrCitation, start: i64) {
    if let Some(source) = citation.cohere.as_mut() {
        source.answer_start = start as usize;
    }
}

fn clear_cohere_citation_span(citation: &mut crate::codec::ir::IrCitation) {
    citation.start_index = None;
    citation.end_index = None;
    citation.cited_text = None;
}

fn retain_cohere_citation_only(citation: &mut crate::codec::ir::IrCitation) {
    clear_cohere_citation_span(citation);
    citation.url = None;
    citation.title = None;
}

/// The first source shares the native group. Additional sources are neutral citations with no
/// raw payload. Native Cohere writers skip them because that payload already carries every source.
fn push_cohere_citation(
    out: &mut Vec<crate::codec::ir::IrCitation>,
    citation: crate::codec::ir::IrCitation,
) {
    let first = out.len();
    if citation.url.is_some() || citation.title.is_some() {
        let mut idx = 0usize;
        for_each_cohere_document_source(&citation, |url, title| {
            idx += 1;
            if idx == 1 {
                return;
            }
            out.push(crate::codec::ir::IrCitation {
                kind: citation.kind.clone(),
                cited_text: citation.cited_text.clone(),
                title: title.map(std::borrow::Cow::into_owned),
                url: url.map(std::borrow::Cow::into_owned),
                start_index: citation.start_index,
                end_index: citation.end_index,
                cohere: citation.cohere.as_ref().map(|source| IrCohereCitation {
                    group: None,
                    answer_start: source.answer_start,
                }),
                ..Default::default()
            });
        });
    }
    out.insert(first, citation);
}

/// Precomputed Unicode boundaries make both block selection and clipped text extraction
/// independent of the amount of answer text preceding a citation.
struct CohereCitationRange {
    block: usize,
    base: i64,
    end: i64,
    byte_offsets: Vec<usize>,
}

fn cohere_citation_ranges(blocks: &[crate::codec::ir::IrBlock]) -> Vec<CohereCitationRange> {
    let mut base = 0i64;
    blocks
        .iter()
        .enumerate()
        .filter_map(|(block, value)| {
            let crate::codec::ir::IrBlock::Text { text, .. } = value else {
                return None;
            };
            let mut byte_offsets: Vec<_> = text.char_indices().map(|(offset, _)| offset).collect();
            let end = base.saturating_add(byte_offsets.len() as i64);
            byte_offsets.push(text.len());
            let range = CohereCitationRange {
                block,
                base,
                end,
                byte_offsets,
            };
            base = end;
            Some(range)
        })
        .collect()
}

fn cohere_citation_overlap(
    ranges: &[CohereCitationRange],
    start: i64,
    stop: i64,
) -> &[CohereCitationRange] {
    let first = ranges.partition_point(|range| range.end <= start);
    let count = ranges[first..].partition_point(|range| range.base < stop);
    &ranges[first..first + count]
}

#[derive(Debug, Clone, Default)]
struct CohereCitationBudget {
    bytes: usize,
    items: usize,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CohereStreamCitations {
    content_index: Option<usize>,
    block_start: i64,
    answer_chars: i64,
    budget: CohereCitationBudget,
}

impl CohereCitationBudget {
    fn charge(&mut self, bytes: usize, items: usize) -> Result<(), IrError> {
        self.bytes = self.bytes.saturating_add(bytes);
        self.items = self.items.saturating_add(items);
        if self.bytes > crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT || self.items > 65536
        {
            return Err(crate::codec::dialect::ir_parse_error());
        }
        Ok(())
    }
}

fn cohere_citation_cost(citation: &crate::codec::ir::IrCitation) -> Result<usize, IrError> {
    fn value_cost<'a, J: crate::codec::wire::Json<'a>>(
        value: J,
        budget: &mut CohereCitationBudget,
        depth: usize,
    ) -> Result<(), IrError> {
        use crate::codec::wire::Kind;
        if depth > 128 {
            return Err(crate::codec::dialect::ir_parse_error());
        }
        budget.charge(std::mem::size_of::<serde_json::Value>(), 0)?;
        match value.kind() {
            Kind::String => {
                if let Some(text) = value.text() {
                    budget.charge(text.len(), 0)?;
                }
            }
            Kind::Array => {
                for elem in value.elems() {
                    value_cost(elem, budget, depth + 1)?;
                }
            }
            Kind::Object => {
                let mut err = None;
                value.tree_members(|key, val| {
                    if err.is_some() {
                        return;
                    }
                    if let Err(e) = budget
                        .charge(key.len().saturating_add(128), 0)
                        .and_then(|()| value_cost(val, budget, depth + 1))
                    {
                        err = Some(e);
                    }
                });
                if let Some(e) = err {
                    return Err(e);
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut budget = CohereCitationBudget::default();
    budget.charge(std::mem::size_of::<crate::codec::ir::IrCitation>(), 0)?;
    if let Some(kind) = citation.kind.as_deref() {
        budget.charge(kind.len(), 0)?;
    }
    for text in [
        &citation.cited_text,
        &citation.title,
        &citation.url,
        &citation.encrypted_index,
        &citation.domain,
    ]
    .into_iter()
    .flatten()
    {
        budget.charge(text.len(), 0)?;
    }
    if let Some(file) = &citation.file {
        for text in [&file.file_id, &file.filename].into_iter().flatten() {
            budget.charge(text.len(), 0)?;
        }
    }
    for raw in citation.raw.iter().chain(citation.cohere_group()) {
        match raw.canon() {
            Some(canon) => value_cost(canon.raw(), &mut budget, 0)?,
            None => value_cost(raw.tree(), &mut budget, 0)?,
        }
    }
    Ok(budget.bytes)
}

/// Weigh every source and every retained span before expanding the group.
fn charge_cohere_citation(
    budget: &mut CohereCitationBudget,
    citation: &crate::codec::ir::IrCitation,
    copies: usize,
) -> Result<usize, IrError> {
    let mut bytes = cohere_citation_cost(citation)?;
    let mut items = 1usize;
    if citation.url.is_some() || citation.title.is_some() {
        let overhead = std::mem::size_of::<crate::codec::ir::IrCitation>()
            .saturating_add(citation.kind.as_deref().map_or(0, str::len))
            .saturating_add(citation.cited_text.as_ref().map_or(0, String::len));
        let mut idx = 0usize;
        for_each_cohere_document_source(citation, |url, title| {
            idx += 1;
            if idx == 1 {
                return;
            }
            bytes = bytes
                .saturating_add(overhead)
                .saturating_add(url.as_deref().map_or(0, str::len))
                .saturating_add(title.as_deref().map_or(0, str::len));
            items = items.saturating_add(1);
        });
    }
    budget.charge(bytes.saturating_mul(copies), items.saturating_mul(copies))?;
    Ok(items)
}

/// Distribute unindexed message-global spans across text blocks. Indexed spans address the
/// original Cohere part, even when a preceding part was filtered or a tool plan was folded.
fn attach_cohere_citations(
    blocks: &mut Vec<crate::codec::ir::IrBlock>,
    citations: Vec<crate::codec::ir::IrCitation>,
    budget: &mut CohereCitationBudget,
    text_parts: &[Option<usize>],
    source_path: &'static str,
) -> Result<bool, IrError> {
    use crate::codec::ir::IrBlock;
    if citations.is_empty() {
        return Ok(false);
    }
    let ranges = cohere_citation_ranges(blocks);
    let mut carrier = Vec::new();
    for mut citation in citations {
        let location = cohere_citation_index(&citation);
        let addressed = location
            .flatten()
            .and_then(|index| text_parts.get(index).copied().flatten());
        if !cohere_text_citation(&citation) || (location.is_some() && addressed.is_none()) {
            note_citation_drop(
                source_path,
                "dropping a Cohere citation outside visible text on cross-protocol translation",
            );
            retain_cohere_citation_only(&mut citation);
            charge_cohere_citation(budget, &citation, 1)?;
            if let Some(range) = ranges.first() {
                let IrBlock::Text { citations, .. } = &mut blocks[range.block] else {
                    unreachable!();
                };
                citations.push(citation);
            } else {
                carrier.push(citation);
            }
            continue;
        }
        if let Some(block) = addressed {
            let range = &ranges[ranges
                .binary_search_by_key(&block, |range| range.block)
                .expect("indexed text part has citation coordinates")];
            let IrBlock::Text { citations, .. } = &mut blocks[block] else {
                unreachable!();
            };
            let text_len = range.end - range.base;
            if text_len == 0 {
                clear_cohere_citation_span(&mut citation);
            } else if citation
                .start_index
                .zip(citation.end_index)
                .is_some_and(|(start, end)| start < 0 || end < start || end > text_len)
            {
                citation.start_index = None;
                citation.end_index = None;
            }
            set_cohere_answer_start(&mut citation, range.base);
            note_cohere_citation_projection(&citation, source_path, text_len > 0);
            charge_cohere_citation(budget, &citation, 1)?;
            push_cohere_citation(citations, citation);
            continue;
        }

        let span = citation
            .start_index
            .zip(citation.end_index)
            .filter(|(start, end)| *start >= 0 && end >= start);
        let overlaps = span
            .map(|(start, stop)| cohere_citation_overlap(&ranges, start, stop))
            .unwrap_or(&[]);
        if overlaps.is_empty() && citation.cohere.is_some() {
            citation.start_index = None;
            citation.end_index = None;
        }
        note_cohere_citation_projection(
            &citation,
            source_path,
            ranges.last().is_some_and(|range| range.end > 0),
        );
        let items = charge_cohere_citation(budget, &citation, overlaps.len().max(1))?;
        if let Some((start, stop)) = span.filter(|_| !overlaps.is_empty()) {
            // Account for replacement quoted text before cloning any citation metadata.
            for range in overlaps {
                if start < range.base || stop > range.end {
                    let left = (start.max(range.base) - range.base) as usize;
                    let right = (stop.min(range.end) - range.base) as usize;
                    let bytes = range.byte_offsets[right] - range.byte_offsets[left];
                    budget.charge(bytes.saturating_mul(items), 0)?;
                }
            }
            for range in overlaps {
                let IrBlock::Text {
                    text, citations, ..
                } = &mut blocks[range.block]
                else {
                    unreachable!();
                };
                let local_start = start.max(range.base) - range.base;
                let local_end = stop.min(range.end) - range.base;
                let mut local = citation.clone();
                local.start_index = Some(local_start);
                local.end_index = Some(local_end);
                set_cohere_answer_start(&mut local, range.base);
                if start < range.base || stop > range.end {
                    local.cited_text = Some(
                        text[range.byte_offsets[local_start as usize]
                            ..range.byte_offsets[local_end as usize]]
                            .to_string(),
                    );
                }
                push_cohere_citation(citations, local);
            }
        } else if let Some(first) = ranges.first() {
            if let IrBlock::Text { citations, .. } = &mut blocks[first.block] {
                push_cohere_citation(citations, citation);
            }
        } else {
            push_cohere_citation(&mut carrier, citation);
        }
    }
    let added_carrier = !carrier.is_empty();
    if added_carrier {
        blocks.push(IrBlock::Text {
            text: String::new(),
            cache_control: None,
            citations: carrier,
            refusal: false,
        });
    }
    Ok(added_carrier)
}

/// Project a neutral [`crate::codec::ir::IrCitation`] into Cohere v2's citation object, the inverse
/// of [`read_cohere_citations`].
fn write_cohere_citation(
    c: &crate::codec::ir::IrCitation,
    span: Option<(i64, i64)>,
) -> Option<Value> {
    if c.is_cohere_source_projection() {
        return None;
    }
    if let Some(raw) = c.cohere_group() {
        let mut raw = raw.tree().clone();
        let span = span.filter(|_| raw.get(CITATION_CONTENT_INDEX).is_none());
        if let (Some(object), Some((start, end))) = (raw.as_object_mut(), span) {
            object.insert(keys::START.to_owned(), json!(start));
            object.insert(keys::END.to_owned(), json!(end));
            if let Some(text) = &c.cited_text {
                object.insert(keys::TEXT.to_owned(), json!(text));
            }
        }
        return Some(raw);
    }
    let mut obj = Map::new();
    if let Some((start, end)) = span {
        obj.insert(keys::START.to_owned(), json!(start));
        obj.insert(keys::END.to_owned(), json!(end));
    } else if c.start_index.is_some() || c.end_index.is_some() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping unanchored citation coordinates on Cohere egress"
        );
    }
    if let Some(t) = &c.cited_text {
        obj.insert(keys::TEXT.to_owned(), json!(t));
    }
    let mut source = Map::new();
    if let Some(u) = &c.url {
        source.insert(keys::URL.to_owned(), json!(u));
    }
    if let Some(t) = &c.title {
        source.insert(keys::TITLE.to_owned(), json!(t));
    }
    if !source.is_empty() {
        obj.insert(
            SOURCES.to_owned(),
            json!([{ (keys::TYPE): keys::DOCUMENT, (keys::DOCUMENT): Value::from(source) }]),
        );
    }
    if obj.is_empty() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::member("citations"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping citation with no Cohere representation"
        );
        None
    } else {
        Some(Value::from(obj))
    }
}

/// Cohere citations address the concatenated answer, while IR offsets are local to a text block.
fn write_cohere_citations(blocks: &[crate::codec::ir::IrBlock]) -> Vec<Value> {
    let mut base = 0usize;
    let mut out = Vec::new();
    for block in blocks {
        if let crate::codec::ir::IrBlock::Text {
            text, citations, ..
        } = block
        {
            let mut spans = crate::codec::url_citation_wire::QuoteSpans::new(text);
            out.extend(citations.iter().filter_map(|citation| {
                write_cohere_citation(citation, spans.span(base, citation))
            }));
            base = base.saturating_add(text.chars().count());
        }
    }
    out
}

/// A projected citation must carry some meaning in the target wire; never substitute `{}` for
/// a foreign citation whose fields this writer cannot represent.
fn citation_representable(citation: &crate::codec::ir::IrCitation) -> bool {
    citation.cohere.is_some()
        || (matches!(
            citation.kind.as_deref(),
            None | Some("web_search_result_location")
        ) && citation
            .start_index
            .zip(citation.end_index)
            .is_some_and(|(s, e)| s >= 0 && e >= s))
        || [&citation.cited_text, &citation.url, &citation.title]
            .iter()
            .any(|value| value.as_ref().is_some_and(|value| !value.is_empty()))
}

fn response_projection_error() -> IrError {
    IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ServerError,
        provider_signal: Some("Cohere response loses tool or citation meaning".into()),
        retry_after: None,
    }
}

/// The `vendor` tag on an [`crate::codec::ir::IrImageSource::Vendor`] this protocol produces: a Cohere
/// v2 tool-result `document`, whose `data` is an arbitrary string map, not bytes with a mime type,
/// so it has no neutral base64/url form.
const VENDOR_NAME: &str = "cohere";

const BINARY: &str = "binary";

const CLASSIFICATIONS: &str = "classifications";

const EMBEDDINGS: &str = "embeddings";

const EMBEDDING_TYPES: &str = "embedding_types";

const FLOAT: &str = "float";

const INPUT_TYPE: &str = "input_type";

const INT8: &str = "int8";

const MAX_TOKENS_PER_DOC: &str = "max_tokens_per_doc";

const OUTPUT_DIMENSION: &str = "output_dimension";

const SOURCES: &str = "sources";

const STRICT_TOOLS: &str = "strict_tools";

const SOURCE_GROUNDING_DOCUMENT: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "documents[]",
    };
const SOURCE_MESSAGE_CONTENT: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content",
};
const SOURCE_MESSAGE_TEXT: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=text",
};
const SOURCE_MESSAGE_IMAGE: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=image_url",
};
const SOURCE_MESSAGE_DOCUMENT: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=document",
};
const SOURCE_MESSAGE_THINKING: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].content[].type=thinking",
};
const SOURCE_MESSAGE_TOOL_PLAN: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].tool_plan",
};
const SOURCE_MESSAGE_CITATIONS: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].citations",
};
const SOURCE_MESSAGE_TOOL_CALL: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "messages[].tool_calls[]",
};
const SOURCE_RESPONSE_TOOL_PLAN: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "message.tool_plan",
    };
const SOURCE_RESPONSE_TEXT: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "message.content[].type=text",
};
const SOURCE_RESPONSE_THINKING: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "message.content[].type=thinking",
};
const SOURCE_RESPONSE_CITATIONS: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "message.citations",
    };
const SOURCE_RESPONSE_TOOL_CALL: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "message.tool_calls[]",
    };

const SOURCE_STREAM_THINKING_START: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "content-start.delta.message.content",
    };
const SOURCE_STREAM_THINKING_DELTA: crate::codec::ir::IrBlockSource =
    crate::codec::ir::IrBlockSource {
        dialect: VENDOR_NAME,
        path: "content-delta.delta.message.content",
    };
const SOURCE_STREAM_TEXT_START: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "content-start",
};
const SOURCE_STREAM_TEXT_DELTA: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "content-delta",
};
const SOURCE_STREAM_TOOL_PLAN: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "tool-plan-delta",
};
const SOURCE_STREAM_CITATIONS: &str = "type=citation-start.delta.message.citations";

const SOURCE_STREAM_TOOL_CALL: crate::codec::ir::IrBlockSource = crate::codec::ir::IrBlockSource {
    dialect: VENDOR_NAME,
    path: "tool-call-start",
};
/// The Cohere v2 request content grammar (`codec::drops`). A part of any other kind is named as
/// dropped on a translate attempt.
const REQUEST_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["messages[]", "content[]"],
    tag: Some(keys::TYPE),
    modelled: &[keys::TEXT, keys::IMAGE_URL, keys::DOCUMENT, keys::THINKING],
    companions: &[],
}];

/// IR request members the reader carries by code from a path no map-file row names.
const REQUEST_CODE_NAMES: &[(&str, &str)] = &[
    (crate::codec::drops::name::REASONING, keys::THINKING),
    (
        crate::codec::drops::name::THINKING_BUDGET,
        "thinking.token_budget",
    ),
];

const RESPONSE_BLOCKS: &[crate::codec::drops::Blocks] = &[crate::codec::drops::Blocks {
    at: &["message", "content[]"],
    tag: Some(keys::TYPE),
    modelled: &[keys::TEXT, keys::THINKING],
    companions: &[],
}];

/// What this dialect's answers carry beyond its map file's rows (drop walk, design F3 "Drops").
const RESPONSE_CODE: &[&str] = &["usage.cached_tokens", "model"];
const STREAM_CODE: &[&str] = &[];

/// Answer paths inside a carried subtree that its code does not carry (where a coarse map row covers them).
const RESPONSE_DROPS: &[&str] = &["message.citations[].sources[].type=tool.tool_output"];
const STREAM_DROPS: &[&str] =
    &["type=citation-start.delta.message.citations.sources[].type=tool.tool_output"];

const TEXTS: &str = "texts";

const TOKEN_BUDGET: &str = "token_budget";

const TOOL_PLAN: &str = "tool_plan";

const TRUNCATE: &str = "truncate";

const UBINARY: &str = "ubinary";

const UINT8: &str = "uint8";

/// Cap on distinct tool-call frame indices in `state.open_tools` for one stream. The set is never
/// shrunk (each tool's IR block index stays stable, see `state.tool_ir_index`), so an upstream
/// streaming unbounded distinct `tool-call-start` indices would grow it without bound.
const MAX_TRACKED_TOOL_FRAMES: usize = 4096;

/// Sentinel recorded in `state.open_tools` the first time a text block opens, encoding that "a text
/// block has occupied IR index 0 this stream" so tool blocks stay off index 0 even after the text
/// block closes (`text_block_open` reverts on `content-end`).
const TEXT_BLOCK_SEEN_SENTINEL: usize = usize::MAX;

/// Bound on the upstream-controlled stream-frame `index` at every tool-call read site, matching
/// `MAX_TRACKED_TOOL_FRAMES`: it keeps every recorded `frame_idx` far below
/// `TEXT_BLOCK_SEEN_SENTINEL` and leaves realistic streams (small sequential indices) alone.
const MAX_TOOL_FRAME_INDEX: u64 = MAX_TRACKED_TOOL_FRAMES as u64;

const ET_MESSAGE_START: &str = "message-start";
const ET_MESSAGE_END: &str = "message-end";
const ET_CONTENT_START: &str = "content-start";
const ET_CONTENT_DELTA: &str = "content-delta";
/// Stream `type` of the tool-plan-delta event, the streamed `message.tool_plan` (the assistant's
/// pre-tool-call reasoning): one token per frame ahead of `tool-call-start`, text at
/// `delta.message.tool_plan`.
const ET_TOOL_PLAN_DELTA: &str = "tool-plan-delta";

/// Cohere v2's streamed-citation frame. The writer once suppressed streamed citations on the belief
/// there was no such frame, so a grounded answer had sources non-streaming but not streaming.
const ET_CITATION_START: &str = "citation-start";
/// Stream `type` of the citation-end event, the structural close that pairs with each
/// `citation-start` (docs.cohere.com/v2/docs/streaming).
const ET_CITATION_END: &str = "citation-end";
const ET_CONTENT_END: &str = "content-end";
const ET_TOOL_CALL_START: &str = "tool-call-start";
const ET_TOOL_CALL_DELTA: &str = "tool-call-delta";
const ET_TOOL_CALL_END: &str = "tool-call-end";

/// Cohere v2 `finish_reason` for a normal end-of-turn completion.
const COHERE_FINISH_COMPLETE: &str = "COMPLETE";
/// Cohere v2 `finish_reason` for a content-moderation stop.
const COHERE_FINISH_ERROR_TOXIC: &str = "ERROR_TOXIC";
/// Cohere v2 `finish_reason` for an infrastructure/generic error stop.
const COHERE_FINISH_ERROR: &str = "ERROR";
/// Cohere v2 `finish_reason` for a stop-sequence stop.
const COHERE_FINISH_STOP_SEQUENCE: &str = "STOP_SEQUENCE";
/// Cohere v2 `finish_reason` for a tool-call stop.
const COHERE_FINISH_TOOL_CALL: &str = "TOOL_CALL";
/// Cohere v2 `finish_reason` for a max-tokens stop.
const COHERE_FINISH_MAX_TOKENS: &str = "MAX_TOKENS";

/// Cohere v2 `tool_choice` value requiring at least one tool call.
const COHERE_TOOL_CHOICE_REQUIRED: &str = "REQUIRED";
/// Cohere v2 `tool_choice` value forbidding all tool calls.
const COHERE_TOOL_CHOICE_NONE: &str = "NONE";

/// Preserve absent-index compatibility, but reject malformed or out-of-range identities
/// rather than aliasing them to another tool call.
fn cohere_frame_index_raw(data: crate::codec::wire::Raw<'_>) -> Result<usize, IrError> {
    let Some(value) = data.member(keys::INDEX) else {
        return Ok(0);
    };
    value
        .as_u64()
        .filter(|index| *index <= MAX_TOOL_FRAME_INDEX)
        .and_then(|index| usize::try_from(index).ok())
        .ok_or_else(crate::codec::dialect::ir_parse_error)
}

/// Normalize Cohere v2's `tool_choice` (a top-level enum string) into the IR union so a forced
/// directive survives the seam instead of degrading to `auto`.
fn read_cohere_tool_choice_raw(
    val: Option<crate::codec::wire::Raw<'_>>,
) -> Option<crate::codec::ir::IrToolChoice> {
    use crate::codec::wire::Json as _;
    match val?.text()?.as_ref() {
        COHERE_TOOL_CHOICE_REQUIRED => Some(crate::codec::ir::IrToolChoice::Required),
        COHERE_TOOL_CHOICE_NONE => Some(crate::codec::ir::IrToolChoice::None),
        _ => None,
    }
}

/// Read a Cohere v2 `response_format` into [`crate::codec::ir::IrResponseFormat`] from checked
/// wire bytes (`Raw`), capturing `json_schema` without building a DOM tree.
fn read_cohere_response_format_raw(
    v: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> Option<crate::codec::ir::IrResponseFormat> {
    use crate::codec::wire::Json;
    if !v.is_object() {
        return None;
    }
    let [ty_val, js_val, schema_val] = v.pick([keys::TYPE, keys::JSON_SCHEMA, "schema"]);
    match ty_val.and_then(Json::text).as_deref() {
        Some(keys::TEXT) => Some(crate::codec::ir::IrResponseFormat::bare(false, None)),
        Some(_) => {
            let schema = js_val
                .filter(|s| s.is_object())
                .or(schema_val)
                .and_then(|s| crate::codec::json::RawJson::capture(s, scratch))
                .map(crate::codec::ir::IrJson::from);
            Some(crate::codec::ir::IrResponseFormat {
                json: true,
                schema,
                name: None,
                strict: None,
                description: None,
            })
        }
        None => None,
    }
}

/// Project [`crate::codec::ir::IrResponseFormat`] into Cohere v2's `response_format`; the only code that builds it.
/// Write [`crate::codec::ir::IrResponseFormat`] as Cohere v2's `response_format` straight into
/// `out` in member name order.
fn write_cohere_response_format_into(rf: &crate::codec::ir::IrResponseFormat, out: &mut Vec<u8>) {
    use crate::codec::wire::Obj;
    let mut obj = Obj::open(out);
    if !rf.json {
        obj.str(keys::TYPE, keys::TEXT);
    } else {
        if let Some(schema) = &rf.schema {
            if let Some(slot) = obj.key(keys::JSON_SCHEMA) {
                crate::codec::json::write_into(slot, schema.tree());
            }
        }
        obj.str(keys::TYPE, keys::JSON_OBJECT);
    }
    obj.close();
}

/// Read Cohere v2's request `thinking` into the IR reasoning ask from checked wire bytes (`Raw`).
fn read_cohere_reasoning_raw(
    v: Option<crate::codec::wire::Raw<'_>>,
) -> Option<crate::codec::ir::IrReasoningAsk> {
    use crate::codec::wire::Json;
    let t = v.filter(|v| v.is_object())?;
    let [ty_val, budget_val] = t.pick([keys::TYPE, TOKEN_BUDGET]);
    match ty_val.and_then(Json::text).as_deref() {
        Some(keys::ENABLED) => {}
        Some(keys::DISABLED) => return Some(crate::codec::ir::IrReasoningAsk::Off),
        _ => return None,
    }
    match budget_val.filter(|budget| !budget.is_null()) {
        None => Some(crate::codec::ir::IrReasoningAsk::Dynamic),
        Some(b) => b
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(crate::codec::ir::IrReasoningAsk::Budget),
    }
}

/// Write the IR reasoning ask as Cohere v2's `thinking` straight into `out` in member name order,
/// inverse of [`read_cohere_reasoning`].
fn write_cohere_reasoning_into(
    ask: crate::codec::ir::IrReasoningAsk,
    table: [u32; 4],
    out: &mut Vec<u8>,
) {
    use crate::codec::wire::Obj;
    let mut obj = Obj::open(out);
    match ask {
        crate::codec::ir::IrReasoningAsk::Off => {
            obj.str(keys::TYPE, keys::DISABLED);
        }
        other => {
            if let Some(budget) = other.to_budget(table) {
                obj.u64(TOKEN_BUDGET, u64::from(budget));
            }
            obj.str(keys::TYPE, keys::ENABLED);
        }
    }
    obj.close();
}

/// Read a Cohere v2 document from checked wire bytes (`Raw`) into [`crate::codec::ir::IrBlock::Media`].
fn read_cohere_document_raw(
    doc: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::ir::IrBlock {
    use crate::codec::wire::Json;
    let text_document = |text: &str, name: Option<&str>| crate::codec::ir::IrBlock::Media {
        kind: crate::codec::ir::IrMediaKind::Document,
        source: crate::codec::ir::IrImageSource::Base64 {
            media_type: keys::TEXT_PLAIN.to_string(),
            data: busbar_plugin_sdk::media::base64_encode(text.as_bytes()),
        },
        name: name.filter(|s| !s.is_empty()).map(String::from),
        cache_control: None,
        citations: None,
        context: None,
    };
    if let Some(text) = doc.text() {
        return text_document(&text, None);
    }
    let [id_val, data_val] = if doc.is_object() {
        doc.pick([keys::ID, keys::DATA])
    } else {
        [None, None]
    };
    let id = id_val.and_then(Json::text).filter(|s| !s.is_empty());
    if let Some(text) = data_val.and_then(Json::text) {
        return text_document(&text, id.as_deref());
    }
    if let Some(d) = data_val.filter(|d| d.is_object()) {
        let [title_val, text_val] = d.pick([keys::TITLE, keys::TEXT]);
        let title = title_val.and_then(Json::text).filter(|s| !s.is_empty());
        let name = title.as_deref().or(id.as_deref());
        let mut plain = true;
        d.each_member(scratch, |k, v, _| {
            if !((k.is(keys::TEXT) || k.is(keys::TITLE)) && v.is_string()) {
                plain = false;
                return false;
            }
            true
        });
        if plain {
            if let Some(text) = text_val.and_then(Json::text) {
                return text_document(&text, name);
            }
        }
        let mut out = Vec::new();
        let _ = crate::codec::wire::respell(d, &mut out, scratch);
        let serialized = String::from_utf8(out).unwrap_or_default();
        return text_document(&serialized, name);
    }
    let value = crate::codec::json::RawJson::capture(doc, scratch)
        .map(crate::codec::ir::IrJson::from)
        .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
    crate::codec::ir::IrBlock::Media {
        kind: crate::codec::ir::IrMediaKind::Document,
        source: crate::codec::ir::IrImageSource::Vendor {
            vendor: VENDOR_NAME,
            value,
        },
        name: id.map(std::borrow::Cow::into_owned),
        cache_control: None,
        citations: None,
        context: None,
    }
}

/// Read the `detail` of a Cohere v2 `image_url` object (`"auto"|"low"|"high"`) from checked wire
/// bytes (`Raw`).
fn read_cohere_image_detail_raw(
    image_url: Option<crate::codec::wire::Raw<'_>>,
) -> Option<crate::codec::ir::IrImageDetail> {
    use crate::codec::wire::Json as _;
    let word = image_url?.member(keys::DETAIL)?.text()?;
    let detail = crate::codec::ir::IrImageDetail::parse(&word);
    if detail.is_none() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("messages[].content[].image_url.detail"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [detail = %word,],
            "cohere: dropping an unknown image_url.detail word (not auto/low/high)"
        );
    }
    detail
}

/// Read a Cohere v2 tool-result `document` part (`{"id"?: "...", "data": ...}`) from checked wire
/// bytes (`Raw`).
fn read_cohere_tool_result_document_raw(
    doc: crate::codec::wire::Raw<'_>,
    scratch: &mut crate::codec::wire::Scratch,
) -> crate::codec::ir::IrBlock {
    use crate::codec::wire::{Raw, Str};
    let [id_val, data_val] = if doc.is_object() {
        doc.pick([keys::ID, keys::DATA])
    } else {
        [None, None]
    };
    match data_val {
        Some(data) if data.is_string() => {
            crate::codec::ir::IrBlock::text(data.str().map_or_else(String::new, Str::decode))
        }
        Some(data) if !data.is_null() => {
            let captured = crate::codec::json::RawJson::capture(data, scratch)
                .map(crate::codec::ir::IrJson::from)
                .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
            crate::codec::ir::IrBlock::Json(captured)
        }
        _ => {
            let captured = crate::codec::json::RawJson::capture(doc, scratch)
                .map(crate::codec::ir::IrJson::from)
                .unwrap_or_else(|| crate::codec::json::RawJson::null().into());
            crate::codec::ir::IrBlock::Media {
                kind: crate::codec::ir::IrMediaKind::Document,
                source: crate::codec::ir::IrImageSource::Vendor {
                    vendor: VENDOR_NAME,
                    value: captured,
                },
                name: id_val
                    .and_then(Raw::str)
                    .filter(|s| !s.is_empty())
                    .map(Str::decode),
                cache_control: None,
                citations: None,
                context: None,
            }
        }
    }
}

/// The document object shared by top-level `documents` and tool-result document parts.
/// Write a Cohere v2 document (`{"data": {"text": ..., "title"?: ...}}` or native vendor JSON)
/// straight into `out`, returning `true` when representable.
fn write_cohere_document_into(
    source: &crate::codec::ir::IrImageSource,
    name: Option<&str>,
    out: &mut Vec<u8>,
) -> bool {
    use crate::codec::wire::Obj;
    match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value } if *vendor == VENDOR_NAME => {
            crate::codec::json::write_into(out, value.tree());
            true
        }
        crate::codec::ir::IrImageSource::Base64 { media_type, data }
            if media_type
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("text/")) =>
        {
            let Some(bytes) = busbar_plugin_sdk::media::base64_decode(data) else {
                return false;
            };
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return false;
            };
            let mut root = Obj::open(out);
            if let Some(mut d) = root.obj(keys::DATA) {
                d.str(keys::TEXT, text);
                if let Some(n) = name.filter(|s| !s.is_empty()) {
                    d.str(keys::TITLE, n);
                }
                d.close();
            }
            root.close();
            true
        }
        _ => false,
    }
}

/// Read one Cohere v2 `LogprobItem` (`{"text", "token_ids", "logprobs"}`) into
/// [`crate::codec::ir::IrTokenLogprob`] (COH-13 / COH-14).
fn read_cohere_logprob(item: &Value) -> Option<crate::codec::ir::IrTokenLogprob> {
    let text = item.get(keys::TEXT)?.as_str()?;
    let lps = item.get(keys::LOGPROBS)?.as_array()?;
    if lps.is_empty() {
        return None;
    }
    let logprob = lps.iter().map(|v| v.as_f64()).sum::<Option<f64>>()?;
    Some(crate::codec::ir::IrTokenLogprob {
        token: text.to_string(),
        logprob,
        bytes: None,
        bytes_null: false,
        top: Vec::new(),
    })
}

/// Cohere v2 `finish_reason` to canonical [`crate::codec::ir::IrStopReason`]; the only read-side
/// place that knows the vocabulary.
fn read_cohere_stop_reason(token: &str) -> crate::codec::ir::IrStopReason {
    use crate::codec::ir::IrStopReason as S;
    match token {
        COHERE_FINISH_COMPLETE => S::EndTurn,
        COHERE_FINISH_MAX_TOKENS => S::MaxTokens,
        COHERE_FINISH_TOOL_CALL => S::ToolUse,
        COHERE_FINISH_STOP_SEQUENCE => S::StopSequence,

        COHERE_FINISH_ERROR_TOXIC => S::Safety,
        COHERE_FINISH_ERROR => S::Error,

        _ => S::Other,
    }
}

/// Map a canonical IR stop reason to a valid Cohere v2 `finish_reason`. `ERROR` is first-class
/// (reader `ERROR` to `S::Error`, writer back).
fn write_cohere_stop_reason(reason: crate::codec::ir::IrStopReason) -> &'static str {
    use crate::codec::ir::IrStopReason as S;
    match reason {
        S::EndTurn => COHERE_FINISH_COMPLETE,
        S::StopSequence => COHERE_FINISH_STOP_SEQUENCE,
        S::MaxTokens => COHERE_FINISH_MAX_TOKENS,
        S::ToolUse => COHERE_FINISH_TOOL_CALL,
        S::Safety | S::Error => COHERE_FINISH_ERROR,
        S::Refusal | S::PauseTurn | S::Other => COHERE_FINISH_COMPLETE,
    }
}

/// Cohere's `usage.tokens.input_tokens` for an IR usage: the whole prompt. The IR's `input_tokens`
fn cohere_prompt_tokens(usage: &crate::codec::ir::IrUsage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.cache_read_input_tokens.unwrap_or(0))
        .saturating_add(usage.cache_creation_input_tokens.unwrap_or(0))
}

/// Format 16 bytes as a UUID-shaped (8-4-4-4-12 lowercase hex) token. Native Cohere v2 chat ids are
/// bare RFC-4122 UUIDv4s with no prefix (version nibble `4` opening group 3, variant `10xx` opening
/// group 4), so a synthesized id must match to stay indistinguishable.
fn format_uuid_layout(bytes: &[u8; 16]) -> String {
    let s = busbar_plugin_sdk::codec::hex_lower(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &s[0..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..32]
    )
}

/// Synthesize a Cohere-shaped response id where the backend supplied none (cross-protocol). Native
/// ids are bare RFC-4122 UUIDv4s, so this emits a proper v4: all 128 bits from the host CSPRNG, the
/// version nibble forced to `4` and the variant bits to `10xx`, with no embedded timestamp (an
/// earlier `secs << 32` layout leaked the server clock).
fn synthesize_cohere_id(host: &dyn crate::codec::cells::CodecHost) -> Result<String, IrError> {
    let mut bytes = [0u8; 16];
    if !host.fill_entropy(&mut bytes) {
        return Err(entropy_error());
    }

    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    Ok(format_uuid_layout(&bytes))
}

/// Number of reserved tool, thinking, and subsequent text frames (excludes the
/// first text slot recorded by `TEXT_BLOCK_SEEN_SENTINEL`).
fn cohere_tracked_tool_count(state: &crate::codec::ir::StreamDecodeState) -> usize {
    state.open_tools.len() - usize::from(state.open_tools.contains(&TEXT_BLOCK_SEEN_SENTINEL))
}

/// Record a `tool-call-start` for wire `frame_idx`, ASSIGNING it a stable IR block index, and return
/// that index.
fn cohere_assign_tool_ir_index(
    state: &mut crate::codec::ir::StreamDecodeState,
    frame_idx: usize,
) -> Option<usize> {
    if state.tool_ir_index.get(&frame_idx).copied().is_some() {
        return None;
    }
    let tracked = cohere_tracked_tool_count(state);

    if tracked >= MAX_TRACKED_TOOL_FRAMES {
        return None;
    }
    let base = usize::from(state.open_tools.contains(&TEXT_BLOCK_SEEN_SENTINEL));
    let ir_index = base + tracked;
    state.open_tools.insert(frame_idx);
    state.tool_ir_index.insert(frame_idx, ir_index);
    Some(ir_index)
}

/// Resolve the current text block index, assigning the first text slot on first appearance.
/// An explicit start after closure assigns a fresh reserved slot before calling this helper.
fn cohere_text_ir_index(state: &mut crate::codec::ir::StreamDecodeState) -> usize {
    let ti = state
        .text_index
        .unwrap_or_else(|| cohere_tracked_tool_count(state));
    state.text_index = Some(ti);
    state.open_tools.insert(TEXT_BLOCK_SEEN_SENTINEL);
    ti
}

/// First key of the reserved range a streamed `thinking` CONTENT block is recorded under in
/// `state.open_tools` / `state.tool_ir_index`.
const THINKING_FRAME_BASE: usize = usize::MAX / 2;
const TEXT_FRAME_BASE: usize = THINKING_FRAME_BASE / 2;

/// The IR index of the `thinking` content block that is open right now, if one is. A thinking
/// content block is open when `thinking_block_open` is set WITHOUT `text_block_open`; the two set
/// together mean the leading `tool-plan-delta` block, which rides the text slot instead.
fn cohere_open_thinking_index(state: &crate::codec::ir::StreamDecodeState) -> Option<usize> {
    if state.thinking_block_open && !state.text_block_open {
        state
            .tool_ir_index
            .range(THINKING_FRAME_BASE..)
            .next_back()
            .map(|(_, ir)| *ir)
    } else {
        None
    }
}

/// Open a new `thinking` content block: claim its IR index and emit its `BlockStart`. `None` (and
/// nothing emitted) only when the per-stream frame cap is reached.
fn cohere_open_thinking_block(
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
    source: &'static crate::codec::ir::IrBlockSource,
) -> Option<usize> {
    let seen = state.tool_ir_index.range(THINKING_FRAME_BASE..).count();
    let index = cohere_assign_tool_ir_index(state, THINKING_FRAME_BASE.saturating_add(seen))?;
    state.thinking_block_open = true;
    state
        .block_origins
        .insert(index, crate::codec::ir::IrBlockOrigin::at(source));
    out.push(IrStreamEvent::BlockStart {
        index,
        block: crate::codec::ir::IrBlockMeta::Thinking { kind: None },
        refusal: false,
    });
    Some(index)
}

/// Close the open `thinking` content block, if there is one.
fn cohere_close_thinking_block(
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if let Some(index) = cohere_open_thinking_index(state) {
        state.thinking_block_open = false;
        out.push(IrStreamEvent::BlockStop { index });
    }
}

/// Close the text slot (the answer's text block, or the leading `tool-plan-delta` block that rides
/// it) at its assigned index. Late deltas remain suppressed; an explicit new content start
/// may reset the latch only after reserving a fresh index.
fn cohere_close_text_slot(
    state: &mut crate::codec::ir::StreamDecodeState,
    out: &mut Vec<IrStreamEvent>,
) {
    if state.text_block_open {
        state.text_block_open = false;
        state.text_block_closed = true;

        state.thinking_block_open = false;
        out.push(IrStreamEvent::BlockStop {
            index: state.text_index.unwrap_or(0),
        });
    }
}

/// The `thinking` text a Cohere content object carries, when the object IS a thinking part: its
/// `type` says so, or (a real Cohere `content-delta`, which carries no `type`) it has a `thinking`
/// member and no `text` member.
fn cohere_thinking_part_raw(
    content: crate::codec::wire::Raw<'_>,
) -> Option<std::borrow::Cow<'_, str>> {
    use crate::codec::wire::Json;
    if !content.is_object() {
        return None;
    }
    let [ty_val, thinking_val, text_val] = content.pick([keys::TYPE, keys::THINKING, keys::TEXT]);
    let ty = ty_val.and_then(crate::codec::wire::Raw::str);
    let is_thinking = ty.is_some_and(|t| t.is(keys::THINKING))
        || (ty.is_none() && thinking_val.is_some() && text_val.is_none());
    is_thinking.then(|| {
        thinking_val
            .and_then(Json::text)
            .unwrap_or(std::borrow::Cow::Borrowed(""))
    })
}

#[derive(Clone)]
pub struct CohereReader;

impl CohereReader {
    /// True when the upstream error body carries Cohere v2's oversized-request ("context length
    /// exceeded") phrasing.
    fn body_signals_context_length(body: &[u8]) -> bool {
        let has = |needle: &str| lossy_lower_contains(body, needle);
        has("too many tokens")
            || (has("too long") && (has(keys::TOKEN) || has(keys::CONTEXT) || has("input")))
            || has("token limit")
            || (has("exceeds") && has(keys::CONTEXT))
            || (has(keys::MAXIMUM) && has(keys::TOKEN))
    }
}

/// Whether `String::from_utf8_lossy(body).to_lowercase()` contains `needle` (lowercase ASCII, at
/// most 32 bytes), without building either string: the lossy chars are lowered one at a time and
/// streamed through a KMP matcher. Each invalid UTF-8 run reads as one U+FFFD, exactly as the
/// lossy decode does.
fn lossy_lower_contains(body: &[u8], needle: &str) -> bool {
    let n = needle.as_bytes();
    debug_assert!(!n.is_empty() && n.len() <= 32 && !n.iter().any(u8::is_ascii_uppercase));
    let mut fail = [0usize; 32];
    let mut k = 0;
    for i in 1..n.len() {
        while k > 0 && n[i] != n[k] {
            k = fail[k - 1];
        }
        if n[i] == n[k] {
            k += 1;
        }
        fail[i] = k;
    }
    let mut m = 0;
    let chars = body.utf8_chunks().flat_map(|chunk| {
        let replacement = (!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER);
        chunk.valid().chars().chain(replacement)
    });
    for c in chars.flat_map(char::to_lowercase) {
        while m > 0 && u32::from(c) != u32::from(n[m]) {
            m = fail[m - 1];
        }
        if u32::from(c) == u32::from(n[m]) {
            m += 1;
            if m == n.len() {
                return true;
            }
        }
    }
    false
}

#[derive(Clone)]
pub struct CohereWriter {
    stream: StreamCell<CohereStream>,
}

/// A Cohere stream's per-stream state (see [`CohereWriter`]).
#[derive(Clone)]
struct CohereStream {
    block_indices: crate::codec::proto_codec::EmittedBlockIndices,
    /// IR block indices for which this writer emitted a `tool-call-start` frame. The IR
    /// `BlockStop` carries only the integer index (no block kind), but a native Cohere v2 stream
    /// closes a tool-call block with `tool-call-end` and a text-content block with `content-end`.
    /// Emitting `content-end` for ALL `BlockStop` events — as a prior revision did — closed a
    /// tool-call block with the text-content close event, so a native Cohere SDK that distinguishes
    /// content events from tool-call events by type mis-decoded the stream. Track
    /// the tool-call opens here so `BlockStop` emits `tool-call-end` for a tool index and
    /// `content-end` for a text (or any non-tool) index. Per-stream INSTANCE state, mirroring the
    /// Responses writer's `open_tool_indices`.
    open_tool_indices: std::collections::BTreeSet<usize>,
    /// Per-stream set of text-block indices that emitted a `content-start` frame, so the matching
    /// `BlockStop` emits `content-end` ONLY for a block that actually opened. Cross-protocol blocks
    /// that carry no opening frame (redacted thinking / Image — see the `BlockStart` arm, which maps them to
    /// `None`) are never recorded here, so their `BlockStop` emits NOTHING rather than an orphan
    /// `content-end` with no matching `content-start`. Mirrors the Gemini writer's
    /// no-frame-for-untracked-index behavior.
    open_text_indices: std::collections::BTreeSet<usize>,
    /// THIS STREAM'S `id`, minted ONCE and replayed on every later `message-start`.
    ///
    /// A stream is not guaranteed to carry exactly one `MessageStart`: the Anthropic reader emits
    /// it 1:1 with the upstream frame rather than gating it, so a cohere-egress stream fed from an
    /// Anthropic ingress can see two. Without this cell the second synthesized a FRESH id, so one
    /// message announced itself twice under two different identities. A native Cohere stream's id
    /// is fixed for the message, so the first one wins.
    stream_id: Option<String>,
    /// Bounded answer anchors for streamed block-local citation offsets.
    citation_blocks: std::collections::BTreeMap<usize, CohereCitationBlock>,
    next_citation_index: usize,
    answer_chars: usize,
    citation_bytes: usize,
    citation_truncated: bool,
    translate_cap: usize,
}

#[derive(Clone)]
struct CohereCitationBlock {
    base: usize,
    end: usize,
    text: String,
    contiguous: bool,
    /// The bytes searched so far for the quotes of this block's citations, which arrive one a delta.
    searched: usize,
}

/// Test-only value-namespace constructor for [`CohereWriter`]: a `const` and a struct may
/// share a name, so test sites keep writing the bare `CohereWriter` literal. Production
/// builds each writer with [`CohereWriter::new`].
#[cfg(test)]
#[allow(non_upper_case_globals)]
#[allow(clippy::declare_interior_mutable_const)]
pub const CohereWriter: CohereWriter = CohereWriter::new();

impl CohereWriter {
    /// A fresh writer with its own empty per-stream state; production builds one per resolution.
    pub const fn new() -> Self {
        CohereWriter {
            stream: StreamCell::new(CohereStream {
                block_indices: crate::codec::proto_codec::EmittedBlockIndices::new(),
                open_tool_indices: std::collections::BTreeSet::new(),
                open_text_indices: std::collections::BTreeSet::new(),
                stream_id: None,
                citation_blocks: std::collections::BTreeMap::new(),
                next_citation_index: 0,
                answer_chars: 0,
                citation_bytes: 0,
                citation_truncated: false,
                translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
            }),
        }
    }
}

impl Default for CohereWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl CohereWriter {
    fn begin_stream(&self) {
        let mut stream = self.stream.lock();
        if stream.block_indices.begin() {
            stream.open_tool_indices.clear();
            stream.open_text_indices.clear();
            stream.stream_id = None;
            stream.citation_blocks.clear();
            stream.next_citation_index = 0;
            stream.answer_chars = 0;
            stream.citation_bytes = 0;
            stream.citation_truncated = false;
        }
    }

    fn finish_stream(&self) {
        self.stream.lock().block_indices.finish();
    }

    fn next_citation_index(&self) -> Option<usize> {
        let mut stream = self.stream.lock();
        let index = stream.next_citation_index;
        stream.next_citation_index = index.checked_add(1)?;
        Some(index)
    }

    fn wire_index(&self, index: usize) -> usize {
        self.stream.lock().block_indices.wire(index)
    }

    /// THE STREAM'S `id`: the first one wins. Returns the id already captured for this stream if
    /// there is one, otherwise captures a successful `mint()`.
    fn carried_stream_id(
        &self,
        mint: impl FnOnce() -> Result<String, IrError>,
    ) -> Result<String, IrError> {
        if let Some(id) = self.stream.lock().stream_id.clone() {
            return Ok(id);
        }
        let minted = mint();
        let mut stream = self.stream.lock();
        if let Some(id) = &stream.stream_id {
            return Ok(id.clone());
        }
        let id = minted?;
        stream.stream_id = Some(id.clone());
        Ok(id)
    }

    /// Record that a `tool-call-start` frame was emitted at IR block `index`, so the matching
    /// `BlockStop` closes it with `tool-call-end` rather than `content-end`.
    fn mark_tool_open(&self, index: usize) -> usize {
        let mut stream = self.stream.lock();
        stream.open_tool_indices.insert(index);
        stream.block_indices.open(index)
    }

    /// Return true and forget `index` if it was a previously-opened tool-call block; false if no
    /// tool-call block was opened at `index` (e.g. a text block, whose `BlockStop` must emit
    /// `content-end`).
    fn take_tool_open(&self, index: usize) -> bool {
        self.stream.lock().open_tool_indices.remove(&index)
    }

    /// Record that a `content-start` frame was emitted for text block `index`, so the matching
    /// `BlockStop` emits `content-end` for it.
    fn mark_text_open(&self, index: usize) -> usize {
        let mut stream = self.stream.lock();
        stream.open_text_indices.insert(index);
        stream.block_indices.open(index)
    }

    fn record_citation_text(&self, index: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        let chars = text.chars().count();
        let mut stream = self.stream.lock();
        let base = stream.answer_chars;
        let end = base.saturating_add(chars);
        stream.answer_chars = end;
        if let Some(block) = stream.citation_blocks.get_mut(&index) {
            block.contiguous &= block.end == base;
            block.end = end;
        }
        if stream.citation_truncated
            || stream.citation_bytes.saturating_add(text.len()) > stream.translate_cap
        {
            stream.citation_truncated = true;
            return;
        }
        stream.citation_bytes += text.len();
        if let Some(block) = stream.citation_blocks.get_mut(&index) {
            block.text.push_str(text);
        } else {
            stream.citation_blocks.insert(
                index,
                CohereCitationBlock {
                    base,
                    end,
                    text: text.to_string(),
                    contiguous: true,
                    searched: 0,
                },
            );
        }
    }

    fn citation_span(
        &self,
        index: usize,
        citation: &crate::codec::ir::IrCitation,
    ) -> Option<(i64, i64)> {
        let mut stream = self.stream.lock();
        let truncated = stream.citation_truncated;
        let block = stream.citation_blocks.get_mut(&index)?;
        if !block.contiguous {
            return None;
        }
        let text = if truncated { "" } else { block.text.as_str() };
        let mut spans = crate::codec::url_citation_wire::QuoteSpans::resume(text, block.searched);
        let span = spans.span(block.base, citation);
        block.searched = spans.spent();
        span
    }

    fn stream_citation_representable(
        &self,
        index: usize,
        citation: &crate::codec::ir::IrCitation,
    ) -> bool {
        citation_representable(citation)
            && (citation.cohere.is_some()
                || [&citation.cited_text, &citation.url, &citation.title]
                    .iter()
                    .any(|value| value.as_ref().is_some_and(|value| !value.is_empty()))
                || self.citation_span(index, citation).is_some())
    }

    /// Return true and forget `index` if a `content-start` was emitted for that text block; false if
    /// no text block opened at `index` (e.g. a Thinking block that carried no opening frame, whose
    /// `BlockStop` must emit nothing).
    fn take_text_open(&self, index: usize) -> bool {
        self.stream.lock().open_text_indices.remove(&index)
    }
}

#[cfg(test)]
#[path = "tests/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/egress_media_regression_tests.rs"]
mod egress_media_regression_tests;

#[cfg(test)]
#[path = "tests/field_carry_tests.rs"]
mod field_carry_tests;

#[cfg(test)]
#[path = "tests/ir_mapping_tests.rs"]
mod ir_mapping_tests;

#[cfg(test)]
#[path = "tests/ir_round3_tests.rs"]
mod ir_round3_tests;

#[cfg(test)]
#[path = "tests/usage_census_tests.rs"]
mod usage_census_tests;

#[cfg(test)]
#[path = "tests/billed_units_ledger_tests.rs"]
mod billed_units_ledger_tests;

/// The answer slots on the Cohere wire, and the cache-read count row.
#[cfg(test)]
#[path = "tests/df_map_audit_tests.rs"]
mod df_map_audit_tests;

#[cfg(test)]
#[path = "tests/closure_regression_tests.rs"]
mod closure_regression_tests;

#[cfg(test)]
#[path = "tests/continuation_regression_tests.rs"]
mod continuation_regression_tests;

#[cfg(test)]
#[path = "tests/citation_index_regression_tests.rs"]
mod citation_index_regression_tests;

#[cfg(test)]
#[path = "tests/new_findings_tests.rs"]
mod new_findings_tests;

#[cfg(test)]
#[path = "tests/citation_scaling_tests.rs"]
mod citation_scaling_tests;

#[cfg(test)]
#[path = "tests/wire_index_tests.rs"]
mod wire_index_tests;

#[cfg(test)]
#[path = "tests/embedding_bytes_tests.rs"]
mod embedding_bytes_tests;

#[cfg(test)]
#[path = "tests/request_media_tests.rs"]
mod request_media_tests;

#[cfg(test)]
#[path = "tests/citation_group_tests.rs"]
mod citation_group_tests;
