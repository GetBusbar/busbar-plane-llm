// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Anthropic citations: the location-type union read into and written from the neutral IrCitation.

use super::*;
use crate::codec::keys;

/// Map one raw citation object to a neutral [`crate::codec::ir::IrCitation`], keeping the source
/// verbatim in `raw` so the Anthropic writer re-emits it byte-exact while a cross-protocol writer
/// has the neutral coordinates.
pub(super) fn read_citation(val: &Value) -> crate::codec::ir::IrCitation {
    let kind = val
        .get(keys::TYPE)
        .and_then(|v| v.as_str())
        .map(|kind| std::borrow::Cow::Owned(kind.to_string()));
    let cited_text = val
        .get(super::CITED_TEXT)
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let title = val
        .get(super::DOCUMENT_TITLE)
        .or_else(|| val.get(keys::TITLE))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let url = val
        .get(keys::URL)
        .or_else(|| val.get(keys::SOURCE))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let document_index = val
        .get(super::DOCUMENT_INDEX)
        .or_else(|| val.get(super::SEARCH_RESULT_INDEX))
        .and_then(|v| v.as_i64());

    let start_index = val
        .get(super::START_CHAR_INDEX)
        .or_else(|| val.get(super::START_PAGE_NUMBER))
        .or_else(|| val.get(super::START_BLOCK_INDEX))
        .and_then(|v| v.as_i64());
    let end_index = val
        .get(super::END_CHAR_INDEX)
        .or_else(|| val.get(super::END_PAGE_NUMBER))
        .or_else(|| val.get(super::END_BLOCK_INDEX))
        .and_then(|v| v.as_i64());
    let encrypted_index = val
        .get(super::ENCRYPTED_INDEX)
        .and_then(|v| v.as_str())
        .map(str::to_string);
    crate::codec::ir::IrCitation {
        domain: None,
        kind,
        cited_text,
        title,
        url,
        document_index,
        start_index,
        end_index,
        encrypted_index,

        raw: legacy::from_contract(val).map(crate::codec::ir::IrJson::from_tree),
        ..Default::default()
    }
}

/// True when `raw` is an Anthropic citation object (its `type` is a known variant). Gates the
/// byte-exact passthrough so a foreign `raw` (Gemini `citationSources[]`) is rebuilt from neutral
/// fields.
pub(super) fn is_anthropic_citation_shape(raw: &serde_json::Value) -> bool {
    matches!(
        raw.get(keys::TYPE).and_then(|v| v.as_str()),
        Some(
            CITATION_TYPE_CHAR
                | CITATION_TYPE_PAGE
                | CITATION_TYPE_CONTENT_BLOCK
                | CITATION_TYPE_WEB_SEARCH
                | CITATION_TYPE_SEARCH_RESULT
        )
    )
}

/// Map a neutral [`crate::codec::ir::IrCitation`] straight into `out` as an Anthropic citation
/// JSON object (members in key order). Returns `false` (leaving `out` untouched and recording the
/// drop) when required coordinates are missing.
pub(super) fn put_citation_into(
    c: &crate::codec::ir::IrCitation,
    response: bool,
    out: &mut Vec<u8>,
) -> bool {
    if put_representable_citation(c, response, out) {
        return true;
    }
    crate::codec::drops::writer_drop!(
        crate::codec::drops::member("citations"),
        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
        [],
        "dropping a citation on Anthropic egress: its required source coordinates or opaque index are unavailable"
    );
    false
}

#[cfg(test)]
pub(super) fn write_citation(c: &crate::codec::ir::IrCitation) -> Option<Value> {
    let mut out = Vec::new();
    put_citation_into(c, false, &mut out)
        .then(|| crate::codec::json::parse::<Value>(&out).ok())
        .flatten()
}

#[cfg(test)]
pub(super) fn write_response_citation(c: &crate::codec::ir::IrCitation) -> Option<Value> {
    let mut out = Vec::new();
    put_citation_into(c, true, &mut out)
        .then(|| crate::codec::json::parse::<Value>(&out).ok())
        .flatten()
}

fn put_representable_citation(
    c: &crate::codec::ir::IrCitation,
    response: bool,
    out: &mut Vec<u8>,
) -> bool {
    if let Some(raw) = c.raw.as_ref() {
        if is_anthropic_citation_shape(raw.tree()) {
            raw.put(Some(out));
            return true;
        }
    }
    let Some(cited_text) = c.cited_text.as_deref() else {
        return false;
    };
    let kind = c.kind.as_deref().unwrap_or(CITATION_TYPE_WEB_SEARCH);
    match kind {
        CITATION_TYPE_CHAR => put_document_location(
            c,
            cited_text,
            CITATION_TYPE_CHAR,
            super::START_CHAR_INDEX,
            super::END_CHAR_INDEX,
            response,
            out,
        ),
        CITATION_TYPE_PAGE => put_document_location(
            c,
            cited_text,
            CITATION_TYPE_PAGE,
            super::START_PAGE_NUMBER,
            super::END_PAGE_NUMBER,
            response,
            out,
        ),
        CITATION_TYPE_CONTENT_BLOCK => put_document_location(
            c,
            cited_text,
            CITATION_TYPE_CONTENT_BLOCK,
            super::START_BLOCK_INDEX,
            super::END_BLOCK_INDEX,
            response,
            out,
        ),
        CITATION_TYPE_SEARCH_RESULT => {
            let Some(index) = c.document_index.filter(|index| *index >= 0) else {
                return false;
            };
            let Some(start) = c.start_index.filter(|index| *index >= 0) else {
                return false;
            };
            let Some(end) = c.end_index.filter(|end| *end > start) else {
                return false;
            };
            let Some(source) = c.url.as_deref() else {
                return false;
            };
            let mut obj = crate::codec::wire::Obj::open(out);
            obj.str(super::CITED_TEXT, cited_text);
            obj.i64(super::END_BLOCK_INDEX, end);
            obj.i64(super::SEARCH_RESULT_INDEX, index);
            obj.str(keys::SOURCE, source);
            obj.i64(super::START_BLOCK_INDEX, start);
            match c.title.as_deref() {
                Some(title) => obj.str(keys::TITLE, title),
                None => obj.null(keys::TITLE),
            }
            obj.str(keys::TYPE, CITATION_TYPE_SEARCH_RESULT);
            obj.close();
            true
        }
        CITATION_TYPE_WEB_SEARCH => {
            let Some(encrypted_index) = c.encrypted_index.as_deref() else {
                return false;
            };
            if c.title
                .as_deref()
                .is_some_and(|title| title.chars().count() > 512 || (!response && title.is_empty()))
            {
                return false;
            }
            let Some(url) = c.url.as_deref() else {
                return false;
            };
            if !response && url.is_empty() {
                return false;
            }
            let mut obj = crate::codec::wire::Obj::open(out);
            obj.str(super::CITED_TEXT, cited_text);
            obj.str(super::ENCRYPTED_INDEX, encrypted_index);
            match c.title.as_deref() {
                Some(title) => obj.str(keys::TITLE, title),
                None => obj.null(keys::TITLE),
            }
            obj.str(keys::TYPE, CITATION_TYPE_WEB_SEARCH);
            obj.str(keys::URL, url);
            obj.close();
            true
        }
        _ => false,
    }
}

/// The members every Anthropic document-location variant shares (`cited_text`, `document_index`,
/// `document_title`, `end_*`, optional `file_id: null` on response, `start_*`, `type`), emitted in
/// sorted key order directly into `out`.
fn put_document_location(
    c: &crate::codec::ir::IrCitation,
    cited_text: &str,
    kind: &str,
    start_key: &str,
    end_key: &str,
    response: bool,
    out: &mut Vec<u8>,
) -> bool {
    if !response
        && c.title
            .as_deref()
            .is_some_and(|title| title.is_empty() || title.chars().count() > 500)
    {
        return false;
    }
    let Some(index) = c.document_index.filter(|index| *index >= 0) else {
        return false;
    };
    let minimum = if start_key == super::START_PAGE_NUMBER {
        1
    } else {
        0
    };
    let Some(start) = c.start_index.filter(|index| *index >= minimum) else {
        return false;
    };
    let Some(end) = c.end_index else {
        return false;
    };
    if start_key == super::START_BLOCK_INDEX && end <= start {
        return false;
    }
    let mut obj = crate::codec::wire::Obj::open(out);
    obj.str(super::CITED_TEXT, cited_text);
    obj.i64(super::DOCUMENT_INDEX, index);
    match c.title.as_deref() {
        Some(title) => obj.str(super::DOCUMENT_TITLE, title),
        None => obj.null(super::DOCUMENT_TITLE),
    }
    obj.i64(end_key, end);
    if response {
        obj.null(keys::FILE_ID);
    }
    obj.i64(start_key, start);
    obj.str(keys::TYPE, kind);
    obj.close();
    true
}
