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
use crate::codec::json::Value;
use crate::codec::keys;
use crate::codec::wire::{Json, Kind};
use busbar_contract::json::{JsonContainerTrait, JsonValueTrait};
/// A borrowed projection shared by buffered and streaming writes. Deciding the union member
/// records each drop once; writing it never allocates a member tree or copies citation strings.
pub(super) struct Citation<'a> {
    title: Option<&'a str>,
    quoted: Option<&'a str>,
    source: Option<&'a str>,
    location: Option<Location<'a>>,
}

enum Location<'a> {
    Document {
        member: &'static str,
        index: i64,
        start: i64,
        end: i64,
    },
    Search {
        index: i64,
        start: i64,
        end: i64,
    },
    Web {
        url: &'a str,
        domain: Option<&'a str>,
    },
}

impl<'a> Citation<'a> {
    pub(super) fn project(c: &'a crate::codec::ir::IrCitation) -> Option<Self> {
        let title = c.title.as_deref().filter(|s| !s.is_empty());
        let quoted = c.cited_text.as_deref().filter(|s| !s.is_empty());
        let url = c.url.as_deref().filter(|s| !s.is_empty());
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
        let span = c
            .start_index
            .zip(c.end_index)
            .filter(|(start, end)| *start >= 0 && end >= start);
        let mut location = if char_offsets {
            span.map(|(start, end)| Location::Document {
                member: super::DOCUMENT_CHAR,
                index: c.document_index.unwrap_or(0).max(0),
                start,
                end,
            })
        } else {
            None
        };
        if let Some((index, (start, end))) = c.document_index.filter(|index| *index >= 0).zip(span)
        {
            location = match c.kind.as_deref() {
                Some(keys::PAGE_LOCATION) => Some(Location::Document {
                    member: "documentPage",
                    index,
                    start,
                    end,
                }),
                Some(keys::CONTENT_BLOCK_LOCATION) => Some(Location::Document {
                    member: "documentChunk",
                    index,
                    start,
                    end,
                }),
                Some(keys::SEARCH_RESULT_LOCATION) => Some(Location::Search { index, start, end }),
                _ => location,
            };
        }
        let source = if c.kind.as_deref() == Some(keys::SEARCH_RESULT_LOCATION) {
            c.url.as_deref()
        } else {
            if let Some(url) = url {
                if location.is_some() {
                    crate::codec::drops::writer_drop!(
                        crate::codec::drops::TEXT,
                        &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                        [url = %url, ],
                        "dropping citation `url` on a bedrock egress: the Converse `CitationLocation` is a \
                         union and this citation's document member already fills it"
                    );
                } else {
                    location = Some(Location::Web {
                        url,
                        domain: c.domain.as_deref().filter(|d| !d.is_empty()),
                    });
                }
            }
            None
        };
        (title.is_some() || quoted.is_some() || source.is_some() || location.is_some()).then_some(
            Self {
                title,
                quoted,
                source,
                location,
            },
        )
    }

    pub(super) fn write(&self, out: &mut Vec<u8>) {
        use crate::codec::wire::{Arr, Obj};
        let mut obj = Obj::open(out);
        if let Some(location) = &self.location {
            if let Some(mut loc) = obj.obj(super::LOCATION) {
                match location {
                    Location::Document {
                        member,
                        index,
                        start,
                        end,
                    } => {
                        if let Some(mut span) = loc.obj(member) {
                            span.i64(super::DOCUMENT_INDEX, *index);
                            span.i64(keys::END, *end);
                            span.i64(keys::START, *start);
                            span.close();
                        }
                    }
                    Location::Search { index, start, end } => {
                        if let Some(mut span) = loc.obj(super::SEARCH_RESULT_LOCATION_CAMEL) {
                            span.i64(keys::END, *end);
                            span.i64(super::SEARCH_RESULT_INDEX, *index);
                            span.i64(keys::START, *start);
                            span.close();
                        }
                    }
                    Location::Web { url, domain } => {
                        if let Some(mut web) = loc.obj(keys::WEB) {
                            if let Some(domain) = domain {
                                web.str(keys::DOMAIN, domain);
                            }
                            web.str(keys::URL, url);
                            web.close();
                        }
                    }
                }
                loc.close();
            }
        }
        if let Some(source) = self.source {
            obj.str(keys::SOURCE, source);
        }
        if let Some(quoted) = self.quoted {
            if let Some(out) = obj.key(super::SOURCE_CONTENT) {
                let mut content = Arr::open(out);
                let mut text = Obj::open(content.item());
                text.str(keys::TEXT, quoted);
                text.close();
                content.close();
            }
        }
        if let Some(title) = self.title {
            obj.str(keys::TITLE, title);
        }
        obj.close();
    }
}

/// The tree API still used by the request writer and its callers. The final tree is read from
/// the same borrowed projection the buffered response writes directly into its output.
pub(super) fn write_bedrock_citation(c: &crate::codec::ir::IrCitation) -> Option<Value> {
    let citation = Citation::project(c)?;
    let mut out = Vec::new();
    citation.write(&mut out);
    crate::codec::json::parse(&out).ok()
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
