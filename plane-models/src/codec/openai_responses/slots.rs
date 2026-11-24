// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Responses spelling of the typed IR slots: what the reader fills and the writer emits for each
//! request / block slot the dialect can carry.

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

use super::*;
use crate::codec::wire::{Arr, Obj, Raw, Scratch, Str};

/// IR-08. `input_image.detail` → the IR detail. An unknown word is dropped with a warn rather than
/// coerced onto a fidelity the caller did not ask for. `auto` is no ask: InputImageContent requires
/// `detail`, so every Responses image states it, and `auto` is every image dialect's default; it
/// reads as no detail, so a Responses caller's image reaches an OpenAI Chat or Cohere far end as
/// any other caller's does (no `image_url.detail`) and a dialect with no detail drops nothing. The
/// Responses writer states `auto` again for an image with no detail.
pub(super) fn read_image_detail(item: Raw<'_>) -> Option<crate::codec::ir::IrImageDetail> {
    use crate::codec::ir::IrImageDetail as D;
    let word = item.member(keys::DETAIL)?.str()?;
    if word.is("auto") {
        return None;
    }
    let detail = if word.is("low") {
        Some(D::Low)
    } else if word.is("high") {
        Some(D::High)
    } else {
        None
    };
    if detail.is_none() {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::wire("input[].content[].detail"),
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [detail = word.plain().unwrap_or(""),],
            "dropping unknown input_image.detail on Responses ir parse: the word is not one of \
             auto/low/high; the image survives, its detail hint does not"
        );
    }
    detail
}

/// IR-17. Which reasoning array a Responses `reasoning` item filled: `content[]` alone is full
/// reasoning, `summary[]` alone a summary.
pub(super) fn reasoning_kind(item: Raw<'_>) -> Option<crate::codec::ir::IrThinkingKind> {
    let has_text = |key: &str| {
        item.member(key).is_some_and(|arr| {
            arr.elems().any(|part| {
                part.member(keys::TEXT)
                    .and_then(Raw::str)
                    .is_some_and(|text| !text.is_empty())
            })
        })
    };
    match (has_text(keys::CONTENT), has_text(SUMMARY)) {
        (true, false) => Some(crate::codec::ir::IrThinkingKind::Full),
        (false, true) => Some(crate::codec::ir::IrThinkingKind::Summary),
        _ => None,
    }
}

/// IR-17 writer half: the `content` / `summary` members of a written `reasoning` item, in key order. A
/// `Summary` fills `summary[]` alone; everything else is full reasoning: `content[]` with an empty
/// `summary[]`.
pub(super) fn write_reasoning_text(
    text: &str,
    kind: Option<crate::codec::ir::IrThinkingKind>,
    obj: &mut Obj<'_, '_>,
) {
    if kind == Some(crate::codec::ir::IrThinkingKind::Summary) {
        if let Some(mut summary) = obj.arr(SUMMARY) {
            let mut part = summary.obj();
            part.str(keys::TEXT, text);
            part.str(keys::TYPE, SUMMARY_TEXT);
            part.close();
            summary.close();
        }
    } else {
        if let Some(mut content) = obj.arr(keys::CONTENT) {
            let mut part = content.obj();
            part.str(keys::TEXT, text);
            part.str(keys::TYPE, CONTENT_TYPE_REASONING_TEXT);
            part.close();
            content.close();
        }
        if let Some(summary) = obj.arr(SUMMARY) {
            summary.close();
        }
    }
}

/// IR-18 (RSP-13). Whether a thinking signature may be written as `encrypted_content`: only a blob
/// OpenAI minted (or of unknown origin, the pre-slot behaviour).
pub(super) fn own_signature(origin: Option<crate::codec::ir::IrSignatureOrigin>) -> bool {
    matches!(
        origin,
        None | Some(crate::codec::ir::IrSignatureOrigin::OpenAi)
    )
}

/// IR-10 (RSP-15). The Responses `tool_choice:{type:"allowed_tools", mode, tools:[…]}` form to the IR
/// `(tool_choice, allowed_tools)` pair: the listed function tool names pushed on `into`, and `Auto`
/// (`mode:"auto"` or absent) / `Required` (`mode:"required"`).
pub(super) fn read_allowed_tools(
    o: Raw<'_>,
    into: &mut Vec<String>,
) -> Option<crate::codec::ir::IrToolChoice> {
    if !o
        .member(keys::TYPE)
        .and_then(Raw::str)
        .is_some_and(|t| t.is(keys::ALLOWED_TOOLS))
    {
        return None;
    }
    let choice = if o
        .member(keys::MODE)
        .and_then(Raw::str)
        .is_some_and(|m| m.is(keys::REQUIRED))
    {
        crate::codec::ir::IrToolChoice::Required
    } else {
        crate::codec::ir::IrToolChoice::Auto
    };
    for tool in o.member(keys::TOOLS).into_iter().flat_map(Raw::elems) {
        let [kind, name] = tool.pick([keys::TYPE, keys::NAME]);
        let kind = kind.and_then(Raw::str);
        match (
            kind.is_some_and(|k| k.is(keys::FUNCTION)),
            name.and_then(Raw::str),
        ) {
            (true, Some(name)) => into.push(name.decode()),
            _ => crate::codec::drops::writer_drop!(
                crate::codec::drops::wire("tool_choice.tools[]"),
                &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                [tool_type = kind.and_then(Str::plain).unwrap_or(""),],
                "dropping a non-function entry from a Responses allowed_tools tool_choice on ir \
                 parse: the IR subset names function tools only"
            ),
        }
    }
    Some(choice)
}

/// IR-10 writer half: the subset as the Responses `allowed_tools` tool choice. `Required` →
/// `mode:"required"`; anything else (`Auto`, or no directive) → `mode:"auto"`.
pub(super) fn write_allowed_tools(
    names: &[String],
    choice: Option<&crate::codec::ir::IrToolChoice>,
    out: &mut Vec<u8>,
) {
    let mode = if choice == Some(&crate::codec::ir::IrToolChoice::Required) {
        keys::REQUIRED
    } else {
        keys::AUTO
    };
    let mut obj = Obj::open(out);
    obj.str(keys::MODE, mode);
    if let Some(mut tools) = obj.arr(keys::TOOLS) {
        for name in names {
            let mut tool = tools.obj();
            tool.str(keys::NAME, name);
            tool.str(keys::TYPE, keys::FUNCTION);
            tool.close();
        }
        tools.close();
    }
    obj.str(keys::TYPE, keys::ALLOWED_TOOLS);
    obj.close();
}

/// The members a Responses `web_search` tool carries that the IR models.
const WEB_SEARCH_KEYS: [&str; 4] = [
    keys::TYPE,
    FILTERS,
    keys::USER_LOCATION,
    keys::SEARCH_CONTEXT_SIZE,
];

/// The members of the custom tool the IR models, beside its `type`.
const CUSTOM_KEYS: [&str; 4] = [keys::NAME, keys::DESCRIPTION, keys::FORMAT, keys::TYPE];

/// How many members the object `value` holds (the last of a repeated name, as a tree counts), and
/// whether any is named outside `allowed`.
fn members_within(value: Raw<'_>, allowed: &[&str], sc: &mut Scratch) -> Option<usize> {
    let mut count = 0usize;
    let mut foreign = false;
    value.each_member(sc, |key, _, _| {
        count += 1;
        foreign = foreign || !allowed.iter().any(|name| key.is(name));
        !foreign
    });
    (!foreign).then_some(count)
}

/// The `low` / `medium` / `high` word of a verbosity.
fn verbosity(word: Str<'_>) -> Option<crate::codec::ir::IrVerbosity> {
    use crate::codec::ir::IrVerbosity as V;
    if word.is("low") {
        Some(V::Low)
    } else if word.is("medium") {
        Some(V::Medium)
    } else if word.is("high") {
        Some(V::High)
    } else {
        None
    }
}

/// IR-11. A Responses hosted tool the IR models neutrally: `web_search` / `web_search_preview` to
/// `WebSearch`, `code_interpreter` on an auto container to `CodeExecution`, a `custom` tool.
pub(super) fn read_hosted_tool(
    tool: Raw<'_>,
    sc: &mut Scratch,
) -> Option<crate::codec::ir::IrHostedTool> {
    if !tool.is_object() {
        return None;
    }
    let kind = tool.member(keys::TYPE)?.str()?;
    let responses_version = ["web_search_2025_08_26", "web_search_preview_2025_03_11"]
        .into_iter()
        .find(|version| kind.is(version));
    if kind.is(keys::WEB_SEARCH) || kind.is("web_search_preview") || responses_version.is_some() {
        members_within(tool, &WEB_SEARCH_KEYS, sc)?;
        let [filters, location, size] =
            tool.pick([FILTERS, keys::USER_LOCATION, keys::SEARCH_CONTEXT_SIZE]);
        let mut search = crate::codec::ir::IrWebSearch {
            responses_version,
            ..Default::default()
        };
        if let Some(filters) = filters.filter(|f| !f.is_null()) {
            if !filters.is_object() {
                return None;
            }
            members_within(filters, &[keys::ALLOWED_DOMAINS], sc)?;
            for domain in filters
                .member(keys::ALLOWED_DOMAINS)
                .into_iter()
                .flat_map(Raw::elems)
            {
                if let Some(domain) = domain.str() {
                    search.allowed_domains.push(domain.decode());
                }
            }
        }
        if let Some(location) = location.filter(|l| !l.is_null()) {
            if !location.is_object() {
                return None;
            }
            let [city, region, country, timezone] = location.pick(USER_LOCATION_MEMBERS);
            let word = |member: Option<Raw<'_>>| member.and_then(Raw::str).map(Str::decode);
            search.user_location = Some(crate::codec::ir::IrUserLocation {
                city: word(city),
                region: word(region),
                country: word(country),
                timezone: word(timezone),
            });
        }
        if let Some(size) = size.filter(|s| !s.is_null()) {
            search.search_context_size = Some(verbosity(size.str()?)?);
        }
        Some(crate::codec::ir::IrHostedTool::WebSearch(search))
    } else if kind.is(CODE_INTERPRETER) {
        let auto_container = tool.member(keys::CONTAINER).is_some_and(|container| {
            container
                .member(keys::TYPE)
                .and_then(Raw::str)
                .is_some_and(|t| t.is(keys::AUTO))
                && container.is_object()
                && members_within(container, &[keys::TYPE], sc) == Some(1)
        });
        let members = members_within(tool, &[keys::TYPE, keys::CONTAINER], sc);
        (auto_container && members == Some(2))
            .then_some(crate::codec::ir::IrHostedTool::CodeExecution)
    } else if kind.is(keys::CUSTOM) {
        members_within(tool, &CUSTOM_KEYS, sc)?;
        let [name, description, format] = tool.pick([keys::NAME, keys::DESCRIPTION, keys::FORMAT]);
        let name = name?.str().filter(|n| !n.is_empty())?.decode();
        let description = match description {
            None => None,
            Some(d) if d.is_null() => None,
            Some(d) => Some(d.str()?.decode()),
        };
        // The grammar rides verbatim: captured once as the IR's pass-through text.
        let format = match format.filter(|f| !f.is_null()) {
            None => None,
            Some(format) => Some(crate::codec::json::RawJson::capture(format, sc)?),
        };
        Some(crate::codec::ir::IrHostedTool::Custom(
            crate::codec::ir::IrCustomTool {
                name,
                description,
                format,
            },
        ))
    } else {
        None
    }
}

/// The string members of an `approximate` user location, as the IR names them.
const USER_LOCATION_MEMBERS: [&str; 4] = ["city", "region", "country", "timezone"];

/// IR-11 writer half: a neutral hosted tool in Responses spelling written as the next element of `arr`, or
/// nothing (and `false`) for a kind with no tool here (`WebFetch`), dropped with a warn.
pub(super) fn write_hosted_tool(tool: &crate::codec::ir::IrHostedTool, arr: &mut Arr<'_>) -> bool {
    match tool {
        crate::codec::ir::IrHostedTool::WebSearch(search) => {
            if search.max_uses.is_some() || !search.blocked_domains.is_empty() {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOLS,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [],
                    "responses writer: the web_search tool models no `max_uses` / \
                     `blocked_domains`; dropping them and keeping the tool (lossy-by-target)"
                );
            }
            let mut obj = arr.obj();
            if !search.allowed_domains.is_empty() {
                if let Some(mut filters) = obj.obj(FILTERS) {
                    if let Some(mut domains) = filters.arr(keys::ALLOWED_DOMAINS) {
                        for domain in &search.allowed_domains {
                            domains.str(domain);
                        }
                        domains.close();
                    }
                    filters.close();
                }
            }
            if let Some(size) = search.search_context_size {
                obj.str(keys::SEARCH_CONTEXT_SIZE, size.as_str());
            }
            obj.str(
                keys::TYPE,
                search.responses_version.unwrap_or(keys::WEB_SEARCH),
            );
            if let Some(location) = &search.user_location {
                if let Some(mut loc) = obj.obj(keys::USER_LOCATION) {
                    let words = [
                        ("city", &location.city),
                        ("country", &location.country),
                        ("region", &location.region),
                        ("timezone", &location.timezone),
                    ];
                    for (name, word) in words {
                        if let Some(word) = word {
                            loc.str(name, word);
                        }
                    }
                    loc.str(
                        keys::TYPE,
                        crate::codec::ir::IrUserLocation::TYPE_APPROXIMATE,
                    );
                    loc.close();
                }
            }
            obj.close();
            true
        }
        crate::codec::ir::IrHostedTool::CodeExecution => {
            let mut obj = arr.obj();
            if let Some(mut container) = obj.obj(keys::CONTAINER) {
                container.str(keys::TYPE, keys::AUTO);
                container.close();
            }
            obj.str(keys::TYPE, CODE_INTERPRETER);
            obj.close();
            true
        }
        crate::codec::ir::IrHostedTool::WebFetch(_) => {
            crate::codec::drops::writer_drop!(
                crate::codec::drops::TOOLS,
                &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                [hosted_tool = tool.kind_str(),],
                "responses writer: /v1/responses has no hosted URL-fetch tool; dropping it \
                 (lossy-by-target)"
            );
            false
        }
        crate::codec::ir::IrHostedTool::Custom(custom) => {
            let mut obj = arr.obj();
            if let Some(description) = &custom.description {
                obj.str(keys::DESCRIPTION, description);
            }
            if let Some(format) = &custom.format {
                obj.canon(keys::FORMAT, format.canon());
            }
            obj.str(keys::NAME, &custom.name);
            obj.str(keys::TYPE, keys::CUSTOM);
            obj.close();
            true
        }
    }
}

/// IR-14 reader half: the role of the folded system entries. `Some(Developer)` / `Some(System)` only
/// when every folded `input` entry used that role and no top-level `instructions` was folded beside
/// them (`instructions` names no role, so a mix is unknown); else `None`.
pub(super) fn system_role(
    saw_system: bool,
    saw_developer: bool,
    saw_instructions: bool,
) -> Option<crate::codec::ir::IrSystemRole> {
    match (saw_system, saw_developer, saw_instructions) {
        (false, true, false) => Some(crate::codec::ir::IrSystemRole::Developer),
        (true, false, false) => Some(crate::codec::ir::IrSystemRole::System),
        _ => None,
    }
}
