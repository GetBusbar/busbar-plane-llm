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
    let mut spans = QuoteSpans::new(text);
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Some((start, end)) = spans.span(base, c) else {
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
    let mut spans = QuoteSpans::new(text);
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let Some((start, end)) = spans.span(base, c) else {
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
    let mut spans = QuoteSpans::new(text);
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let span = spans.span(base, c);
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
    let mut spans = QuoteSpans::new(text);
    for c in citations {
        let Some(url) = c.url.as_deref().filter(|u| !u.is_empty()) else {
            continue;
        };
        let span = spans.span(base(c), c);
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

/// One citation's character span within `text`, shifted by `base`, with no bound on the search: the
/// reference [`QuoteSpans`], which every writer asks, is tested against.
#[cfg(test)]
fn citation_span(text: &str, base: usize, c: &crate::codec::ir::IrCitation) -> Option<(i64, i64)> {
    carried_span(base, c).or_else(|| Some(shifted(base, quote_place(text, quote_of(c)?)?)))
}

/// The span the citation itself carries, shifted by `base`.
fn carried_span(base: usize, c: &crate::codec::ir::IrCitation) -> Option<(i64, i64)> {
    if !matches!(c.kind.as_deref(), None | Some("web_search_result_location")) {
        return None;
    }
    let (s, e) = c.start_index.zip(c.end_index)?;
    (s >= 0 && e >= s).then(|| (s.saturating_add(base as i64), e.saturating_add(base as i64)))
}

/// The text the citation quotes, when it quotes any.
fn quote_of(c: &crate::codec::ir::IrCitation) -> Option<&str> {
    c.cited_text.as_deref().filter(|q| !q.is_empty())
}

/// Where `quote` lies in `text`, as its first character and one past its last; `None` when it is
/// not there, or there more than once (an overlapping repeat included).
fn quote_place(text: &str, quote: &str) -> Option<(usize, usize)> {
    let first = text.find(quote)?;
    let next_start = first + text[first..].chars().next()?.len_utf8();
    if text[next_start..].contains(quote) {
        return None;
    }
    let start = text[..first].chars().count();
    Some((start, start + quote.chars().count()))
}

fn shifted(base: usize, (start, end): (usize, usize)) -> (i64, i64) {
    ((base + start) as i64, (base + end) as i64)
}

/// How many times over a text may be searched for the quotes of its citations.
const SEARCHES_PER_TEXT: usize = 64;

/// What may be searched whatever the text's length, so a short text places every quote it holds.
const SEARCH_FLOOR_BYTES: usize = 8 * 1024 * 1024;

/// The spans of one text's citations. Each quote is looked for once however many citations repeat
/// it, and the searching is bounded: a far end chooses both the text and how many quotes there
/// are. A quote met once the bound is spent has no span, as one that is not in the text has none.
pub(crate) struct QuoteSpans<'a> {
    text: &'a str,
    placed: foldhash::HashMap<&'a str, Option<(usize, usize)>>,
    /// The bytes that may still be searched.
    left: usize,
}

/// The bytes that may be searched for the quotes of a text of `len` bytes.
fn search_bound(len: usize) -> usize {
    len.saturating_mul(SEARCHES_PER_TEXT)
        .saturating_add(SEARCH_FLOOR_BYTES)
}

impl<'a> QuoteSpans<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self::resume(text, 0)
    }

    /// [`Self::new`] for a text whose citations arrive in several lists, as a stream's do: `spent`
    /// is what [`Self::spent`] said after the list before, when the text may have been shorter.
    pub(crate) fn resume(text: &'a str, spent: usize) -> Self {
        Self {
            text,
            placed: foldhash::HashMap::default(),
            left: search_bound(text.len()).saturating_sub(spent),
        }
    }

    /// The bytes searched so far, those [`Self::resume`] was given included.
    pub(crate) fn spent(&self) -> usize {
        search_bound(self.text.len()).saturating_sub(self.left)
    }

    /// The character span of `c` in this text, shifted by `base`: the one it carries, else where
    /// the text it quotes lies.
    pub(crate) fn span(
        &mut self,
        base: usize,
        c: &'a crate::codec::ir::IrCitation,
    ) -> Option<(i64, i64)> {
        if let Some(carried) = carried_span(base, c) {
            return Some(carried);
        }
        let quote = quote_of(c)?;
        if quote.len() > self.text.len() {
            return None;
        }
        let place = match self.placed.get(quote) {
            Some(place) => *place,
            None => {
                self.left = self.left.checked_sub(self.text.len())?;
                let place = quote_place(self.text, quote);
                self.placed.insert(quote, place);
                place
            }
        };
        Some(shifted(base, place?))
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

#[cfg(test)]
mod quote_spans_tests {
    use super::{citation_span, QuoteSpans, SEARCHES_PER_TEXT, SEARCH_FLOOR_BYTES};
    use crate::codec::ir::IrCitation;

    fn quoting(quote: &str) -> IrCitation {
        IrCitation {
            cited_text: Some(quote.to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn a_list_places_each_citation_where_one_alone_is_placed() {
        let text = "h\u{e9}llo w\u{f6}rld h\u{e9}llo aaa";
        let mut citations: Vec<IrCitation> = ["w\u{f6}rld", "h\u{e9}llo", "aa", "", "absent"]
            .into_iter()
            .chain(["w\u{f6}rld", "h\u{e9}llo", text, "aaa"])
            .map(quoting)
            .collect();
        for (start, end) in [(2, 5), (5, 2), (-1, 4)] {
            citations.push(IrCitation {
                start_index: Some(start),
                end_index: Some(end),
                ..quoting("w\u{f6}rld")
            });
        }
        let mut spans = QuoteSpans::new(text);
        for citation in &citations {
            assert_eq!(
                spans.span(7, citation),
                citation_span(text, 7, citation),
                "{citation:?}"
            );
        }
        assert_eq!(spans.span(0, &citations[0]), Some((6, 11)));
    }

    #[test]
    fn a_repeated_quote_is_looked_for_once_and_the_searching_is_bounded() {
        let text = "x".repeat(SEARCH_FLOOR_BYTES / 4);
        let (absent, carried) = (
            quoting("y"),
            IrCitation {
                start_index: Some(1),
                end_index: Some(2),
                ..Default::default()
            },
        );
        let mut spans = QuoteSpans::new(&text);
        let whole = spans.left;
        assert_eq!(whole, text.len() * (SEARCHES_PER_TEXT + 4));
        for _ in 0..3 {
            assert_eq!(spans.span(0, &absent), None);
        }
        assert_eq!(whole - spans.left, text.len(), "one search");

        let present = "ab";
        let held = quoting("b");
        let mut spans = QuoteSpans::new(present);
        spans.left = present.len() - 1;
        assert_eq!(spans.span(0, &held), None, "the bound is spent");
        assert_eq!(
            spans.span(0, &carried),
            Some((1, 2)),
            "a carried span is not searched for"
        );
    }

    #[test]
    fn the_bound_holds_over_every_list_of_a_growing_text() {
        let mut text = "x".repeat(SEARCH_FLOOR_BYTES / 4);
        let absent = quoting("y");
        let mut spent = 0;
        for searches in 1..=SEARCHES_PER_TEXT + 4 {
            let mut spans = QuoteSpans::resume(&text, spent);
            assert_eq!(spans.span(0, &absent), None);
            spent = spans.spent();
            assert_eq!(spent, searches * text.len());
        }
        let held = quoting("xy");
        {
            let mut spans = QuoteSpans::resume(&text, spent);
            assert_eq!(spans.span(0, &held), None);
            assert_eq!(spans.spent(), spent, "the bound is spent: no search");
        }

        // The bound grows with the text.
        let end = text.len() as i64;
        text.push('y');
        let mut spans = QuoteSpans::resume(&text, spent);
        assert_eq!(spans.left, SEARCHES_PER_TEXT);
        spans.left = text.len();
        assert_eq!(spans.span(0, &held), Some((end - 1, end + 1)));
    }
}
