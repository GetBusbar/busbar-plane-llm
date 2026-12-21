// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `url_citation` `annotations` wire to IR-citation mapping shared by the Chat and Responses
//! codecs, in a module named for the mechanism so neither dialect imports the other (design F3
//! self-contained).

use crate::codec::wire::{DynJson, Json};
use std::borrow::Cow;

/// Write Responses `url_citation` annotations (flat `UrlCitationBody`) onto `list` in member name
/// order, with no tree built.
pub fn write_url_annotations(
    list: &mut crate::codec::wire::Arr<'_>,
    text: &str,
    base: usize,
    citations: &[crate::codec::ir::IrCitation],
) {
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Some((start, end)) = citation_span(text, base, c) else {
            continue;
        };
        let mut entry = list.obj();
        entry.i64("end_index", end);
        entry.i64("start_index", start);
        entry.str("title", citation_title(c, url));
        entry.str("type", "url_citation");
        entry.str("url", url);
        entry.close();
    }
}

/// Build a Responses `annotations` array from the IR citations annotating a span of assistant text
/// (the flat `UrlCitationBody`).
#[cfg(test)]
pub fn url_annotations(
    text: &str,
    base: usize,
    citations: &[crate::codec::ir::IrCitation],
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Some((start, end)) = citation_span(text, base, c) else {
            continue;
        };
        out.push(serde_json::json!({
            "type": "url_citation",
            "url": url,
            "title": citation_title(c, url),
            "start_index": start,
            "end_index": end,
        }));
    }
    out
}

/// Build a Chat `annotations` array. Same citation rules as [`url_annotations`], different shape.
/// Test view of [`write_chat_url_annotations`]: the entries it writes, read back.
#[cfg(test)]
pub fn chat_url_annotations(
    text: &str,
    base: usize,
    citations: &[crate::codec::ir::IrCitation],
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut list = crate::codec::wire::Arr::open(&mut out);
    write_chat_url_annotations(&mut list, text, base, citations);
    list.close();
    serde_json::from_slice(&out).unwrap_or_default()
}

/// The Chat `annotations` entries written onto `list` (members in name order), with no tree built.
/// Same citation rules as [`url_annotations`], different shape: `{type, url_citation:{url, title,
/// start_index?, end_index?}}`.
pub fn write_chat_url_annotations(
    list: &mut crate::codec::wire::Arr<'_>,
    text: &str,
    base: usize,
    citations: &[crate::codec::ir::IrCitation],
) {
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let span = citation_span(text, base, c);
        if c.cohere.is_some() && span.is_none() {
            continue;
        }
        let mut entry = list.obj();
        entry.str("type", "url_citation");
        if let Some(mut uc) = entry.obj("url_citation") {
            if let Some((start, end)) = span {
                uc.i64("end_index", end);
                uc.i64("start_index", start);
            }
            uc.str("title", citation_title(c, url));
            uc.str("url", url);
            uc.close();
        }
        entry.close();
    }
}

/// Chat annotations use message-global offsets, including for citations on later Cohere parts.
pub(crate) fn chat_stream_url_annotations(
    citations: &[crate::codec::ir::IrCitation],
) -> Vec<serde_json::Value> {
    chat_annotations(
        "",
        |citation| {
            citation
                .cohere
                .as_ref()
                .map_or(citation.gemini_answer_start, |source| source.answer_start)
        },
        citations,
    )
}

fn chat_annotations(
    text: &str,
    base: impl Fn(&crate::codec::ir::IrCitation) -> usize,
    citations: &[crate::codec::ir::IrCitation],
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let span = citation_span(text, base(c), c);
        if c.cohere.is_some() && span.is_none() {
            continue;
        }
        let mut uc = serde_json::Map::new();
        uc.insert("url".to_string(), serde_json::Value::from(url));
        uc.insert(
            "title".to_string(),
            serde_json::Value::from(citation_title(c, url)),
        );
        if let Some((start, end)) = span {
            uc.insert("start_index".to_string(), serde_json::Value::from(start));
            uc.insert("end_index".to_string(), serde_json::Value::from(end));
        }
        out.push(serde_json::json!({
            "type": "url_citation",
            "url_citation": serde_json::Value::Object(uc),
        }));
    }
    out
}

/// `title` falls back to the url: the same datum re-presented, and what a client renders anyway.
fn citation_title<'a>(c: &'a crate::codec::ir::IrCitation, url: &'a str) -> &'a str {
    c.title.as_deref().filter(|t| !t.is_empty()).unwrap_or(url)
}

/// Resolve a citation's character span within `text`, shifted by `base`; shared by both shapes so the
/// offset rules cannot drift.
pub(crate) fn citation_span(
    text: &str,
    base: usize,
    c: &crate::codec::ir::IrCitation,
) -> Option<(i64, i64)> {
    let text_span_kind = matches!(c.kind.as_deref(), None | Some("web_search_result_location"));
    let carried = if text_span_kind {
        (c.start_index, c.end_index)
    } else {
        (None, None)
    };
    match carried {
        (Some(s), Some(e)) if s >= 0 && e >= s => {
            Some((s.saturating_add(base as i64), e.saturating_add(base as i64)))
        }

        _ => c
            .cited_text
            .as_deref()
            .filter(|q| !q.is_empty())
            .and_then(|q| {
                let first = text.find(q)?;
                let next_start = first + text[first..].chars().next()?.len_utf8();
                if text[next_start..].contains(q) {
                    return None;
                }
                let start_ch = text[..first].chars().count();
                let len_ch = q.chars().count();
                Some(((base + start_ch) as i64, (base + start_ch + len_ch) as i64))
            }),
    }
}

/// Read an OpenAI-family `annotations` array (`url_citation` entries) into IR citations, shared by
/// the Chat and Responses readers (mirroring `url_annotations` in the write direction).
/// Read in place from a span or a tree alike ([`Json`]).
pub fn read_url_annotations<'a, J: Json<'a>>(annotations: J) -> Vec<crate::codec::ir::IrCitation> {
    read_url_annotations_dyn(&annotations)
}

#[inline(never)]
fn read_url_annotations_dyn(annotations: &dyn DynJson<'_>) -> Vec<crate::codec::ir::IrCitation> {
    let mut out = Vec::new();
    let mut push_citation = |citation: &dyn DynJson<'_>| {
        let mut url = None;
        citation.with_member("url", &mut |v| {
            url = v.text().filter(|u| !u.is_empty()).map(Cow::into_owned);
        });
        let Some(url) = url else {
            return;
        };
        let mut title = None;
        citation.with_member("title", &mut |v| {
            title = v.text().filter(|t| !t.is_empty()).map(Cow::into_owned);
        });
        let mut start = None;
        citation.with_member("start_index", &mut |v| start = v.as_i64());
        let mut end = None;
        citation.with_member("end_index", &mut |v| end = v.as_i64());
        let (start_index, end_index) = match (start, end) {
            (Some(s), Some(e)) if s >= 0 && e >= s => (Some(s), Some(e)),
            _ => (None, None),
        };
        out.push(crate::codec::ir::IrCitation {
            domain: None,
            kind: Some(std::borrow::Cow::Borrowed("web_search_result_location")),
            cited_text: None,
            title,
            url: Some(url),
            document_index: None,
            start_index,
            end_index,
            encrypted_index: None,
            raw: None,
            ..Default::default()
        });
    };
    annotations.for_each_elem_while(&mut |entry| {
        let mut is_url_citation = false;
        entry.with_member("type", &mut |t| {
            is_url_citation = t.text_is("url_citation");
        });
        if is_url_citation {
            let had_nested = entry.with_member("url_citation", &mut |nested| {
                push_citation(nested);
            });
            if !had_nested {
                push_citation(entry);
            }
        }
        true
    });
    out
}

/// The OpenAI Files API id an IR attachment references, if any (SHR-03). OpenAI Chat
/// (`file.file_id`) and Responses (`input_file.file_id`, `input_image.file_id`) name one namespace,
/// the organisation's Files uploads, but each reader tags the opaque
/// [`crate::codec::ir::IrImageSource::Vendor`] with its own dialect name (`"openai"`, `"responses"`)
/// and each writer re-emitted only its own tag, so a Chat caller's uploaded PDF never reached a
/// Responses lane (or back) though the id is valid on both.
pub fn files_api_id(source: &crate::codec::ir::IrImageSource) -> Option<&str> {
    match source {
        crate::codec::ir::IrImageSource::Vendor { vendor, value }
            if FILES_API_VENDOR_TAGS.contains(vendor) =>
        {
            value
                .tree()
                .get("file_id")
                .and_then(|i| i.as_str())
                .filter(|id| !id.is_empty())
        }
        _ => None,
    }
}

/// The `Vendor` tags naming the OpenAI Files namespace (the Chat and Responses readers'), kept in
/// step with their `VENDOR_NAME` consts by `openai_file_vendor_tags_are_the_dialect_names`.
pub const FILES_API_VENDOR_TAGS: [&str; 2] = ["openai", "responses"];
