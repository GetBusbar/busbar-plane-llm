//! Converse `Citation` projection: the neutral [`crate::codec::ir::IrCitation`] to and from the Bedrock
//! `Citation` object and the buffered `citationsContent` block.

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

/// Project an [`crate::codec::ir::IrCitation`] into the Converse `Citation` object, the same field
/// set the streaming `citation` delta carries, so one helper serves both paths.
use crate::codec::json::{Map, Value};
use crate::codec::keys;
use crate::codec::wire::{Json, Kind};
use busbar_contract::json::{json, JsonContainerTrait, JsonValueTrait};
pub(super) fn write_bedrock_citation(c: &crate::codec::ir::IrCitation) -> Option<Value> {
    let mut obj = Map::new();

    let title = c.title.as_deref().filter(|s| !s.is_empty());
    let url = c.url.as_deref().filter(|s| !s.is_empty());
    if let Some(t) = title {
        obj.insert(keys::TITLE, json!(t));
    }

    if let Some(quoted) = c.cited_text.as_deref().filter(|s| !s.is_empty()) {
        obj.insert(super::SOURCE_CONTENT, json!([{ (keys::TEXT): quoted }]));
    }

    let answer_text_offsets = c.kind.as_deref() == Some("web_search_result_location")
        || (c.kind.is_none() && url.is_some());
    let char_offsets = !answer_text_offsets
        && !matches!(
            c.kind.as_deref(),
            Some(keys::PAGE_LOCATION)
                | Some(keys::CONTENT_BLOCK_LOCATION)
                | Some(keys::SEARCH_RESULT_LOCATION)
        );
    if answer_text_offsets && (c.start_index.is_some() || c.end_index.is_some()) {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::TEXT,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [dropped = 1,],
            "dropping answer-text citation offsets on a bedrock egress: the web location carries \
             the source URL but has no answer-text span"
        );
    }
    let mut located = false;
    if char_offsets {
        if let (Some(start), Some(end)) = (c.start_index, c.end_index) {
            if start >= 0 && end >= start {
                obj.insert(
                    super::LOCATION,
                    json!({
                        (super::DOCUMENT_CHAR): {
                            (super::DOCUMENT_INDEX): c.document_index.unwrap_or(0).max(0),
                            (keys::START): start,
                            (keys::END): end,
                        }
                    }),
                );
                located = true;
            }
        }
    }

    let document_location = match c.kind.as_deref() {
        Some(keys::PAGE_LOCATION) => Some("documentPage"),
        Some(keys::CONTENT_BLOCK_LOCATION) => Some("documentChunk"),
        _ => None,
    };
    if let Some(member) = document_location {
        if let (Some(index), Some(start), Some(end)) =
            (c.document_index, c.start_index, c.end_index)
        {
            if index >= 0 && start >= 0 && end >= start {
                obj.insert(
                    super::LOCATION,
                    json!({
                        (member): {
                            (super::DOCUMENT_INDEX): index,
                            (keys::START): start,
                            (keys::END): end,
                        }
                    }),
                );
                located = true;
            }
        }
    }

    if !located && c.kind.as_deref() == Some(keys::SEARCH_RESULT_LOCATION) {
        if let (Some(idx), Some(start), Some(end)) = (c.document_index, c.start_index, c.end_index)
        {
            if idx >= 0 && start >= 0 && end >= start {
                obj.insert(
                    super::LOCATION,
                    json!({
                        (super::SEARCH_RESULT_LOCATION_CAMEL): {
                            (super::SEARCH_RESULT_INDEX): idx,
                            (keys::START): start,
                            (keys::END): end,
                        }
                    }),
                );
                located = true;
            }
        }
    }

    if c.kind.as_deref() == Some(keys::SEARCH_RESULT_LOCATION) {
        if let Some(source) = c.url.as_deref() {
            obj.insert(keys::SOURCE, json!(source));
        }
    } else if let Some(u) = url {
        if located {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TEXT,
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [url = %u, ],
                "dropping citation `url` on a bedrock egress: the Converse `CitationLocation` is a \
                 union and this citation's document member already fills it");
        } else {
            let mut web = Map::new();
            web.insert(keys::URL, json!(u));
            if let Some(d) = c.domain.as_deref().filter(|d| !d.is_empty()) {
                web.insert(keys::DOMAIN, json!(d));
            }
            obj.insert(super::LOCATION, json!({ (keys::WEB): Value::from(web) }));
        }
    }

    (!obj.is_empty()).then_some(Value::from(obj))
}

/// Read one Converse `Citation` (buffered `citationsContent.citations[]` entry, or streamed
/// `delta.citation`, the same field set) into [`crate::codec::ir::IrCitation`]; inverse of
/// [`write_bedrock_citation`] (BED-01).
pub(super) fn read_bedrock_citation<'a, J: Json<'a>>(c: J) -> crate::codec::ir::IrCitation {
    let loc = c.member(super::LOCATION);
    let member = |k: &str| {
        loc.and_then(|l| l.member(k))
            .filter(|v| v.kind() == Kind::Object)
    };
    let int = |v: Option<J>, k: &str| v.and_then(|o| o.member(k)).and_then(|n| n.as_i64());

    const OFFSET_LOCATIONS: [(&str, &str, &str); 4] = [
        (super::DOCUMENT_CHAR, "char_location", super::DOCUMENT_INDEX),
        ("documentPage", keys::PAGE_LOCATION, super::DOCUMENT_INDEX),
        (
            "documentChunk",
            keys::CONTENT_BLOCK_LOCATION,
            super::DOCUMENT_INDEX,
        ),
        (
            super::SEARCH_RESULT_LOCATION_CAMEL,
            keys::SEARCH_RESULT_LOCATION,
            super::SEARCH_RESULT_INDEX,
        ),
    ];
    let offsets = OFFSET_LOCATIONS.iter().find_map(|(wire, kind, index)| {
        member(wire).map(|m| {
            (
                Some(*kind),
                int(Some(m), index),
                int(Some(m), keys::START),
                int(Some(m), keys::END),
                if *kind == keys::SEARCH_RESULT_LOCATION {
                    c.member(keys::SOURCE)
                        .and_then(Json::text)
                        .map(std::borrow::Cow::into_owned)
                } else {
                    None
                },
            )
        })
    });
    let (kind, document_index, start_index, end_index, url) =
        offsets.unwrap_or_else(|| match member(keys::WEB) {
            Some(m) => (
                Some("web_search_result_location"),
                None,
                None,
                None,
                m.member(keys::URL)
                    .and_then(Json::text)
                    .map(std::borrow::Cow::into_owned),
            ),
            None => (None, None, None, None, None),
        });
    let domain = member(keys::WEB)
        .and_then(|m| m.member(keys::DOMAIN))
        .and_then(Json::text)
        .map(std::borrow::Cow::into_owned);
    let mut citation = crate::codec::ir::IrCitation {
        domain,
        kind: kind.map(String::from),
        title: c
            .member(keys::TITLE)
            .and_then(Json::text)
            .map(std::borrow::Cow::into_owned),
        url,
        document_index,
        start_index,
        end_index,
        encrypted_index: None,
        raw: None,
        ..Default::default()
    };
    if let Some(parts) = c
        .member(super::SOURCE_CONTENT)
        .filter(|s| s.kind() == Kind::Array)
    {
        for text in parts
            .elems()
            .filter_map(|p| p.member(keys::TEXT).and_then(Json::text))
        {
            // Even an empty text member is a present quote. Append straight into the IR field;
            // there is no temporary list of fragments or second concatenation allocation.
            citation
                .cited_text
                .get_or_insert_with(String::new)
                .push_str(&text);
        }
    }
    citation
}

/// Read a `citationsContent` block (`{content: [{text}], citations: [Citation]}`) into one IR
/// `Text` block with the cited answer text and its citations (BED-01).
pub(super) fn read_bedrock_citations_content<'a, J: Json<'a>>(v: J) -> crate::codec::ir::IrBlock {
    let mut block = crate::codec::ir::IrBlock::Text {
        text: String::new(),
        cache_control: None,
        citations: Vec::new(),
        refusal: false,
    };
    if let crate::codec::ir::IrBlock::Text {
        text, citations, ..
    } = &mut block
    {
        if let Some(parts) = v.member(keys::CONTENT).filter(|c| c.kind() == Kind::Array) {
            for part in parts
                .elems()
                .filter_map(|p| p.member(keys::TEXT).and_then(Json::text))
            {
                text.push_str(&part);
            }
        }
        if let Some(entries) = v
            .member(keys::CITATIONS)
            .filter(|c| c.kind() == Kind::Array)
        {
            citations.extend(entries.elems().map(read_bedrock_citation));
        }
    }
    block
}
