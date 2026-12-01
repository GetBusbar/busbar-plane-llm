// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The irregular half of the typed IR request slots on the OpenAI Chat Completions wire.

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

use crate::codec::ir::{
    IrHostedTool, IrModality, IrRequest, IrToolChoice, IrUserLocation, IrVerbosity, IrWebSearch,
};
use crate::codec::keys;

/// The `tool_choice.type` of a Chat allowed-tools subset.
pub(super) const TOOL_CHOICE_ALLOWED_TOOLS: &str = "allowed_tools";

/// IR-10: the allowed-tools subset of `tool_choice`, read off the caller's member where it lies;
/// `true` when the member does not cross as the writer would spell it, so the reader parks it
/// verbatim (its fidelity park, beside the reader's other parked members). The writer's spelling of
/// the member is staged in the read's `scratch` text.
pub(super) fn read_tool_choice_slots(
    tool_choice: Option<crate::codec::wire::Raw<'_>>,
    ir: &mut IrRequest,
    scratch: &mut crate::codec::wire::Scratch,
) -> bool {
    let Some(raw) = tool_choice else {
        return false;
    };
    read_allowed_tools(raw, ir);
    // The caller's member crosses as the writer would spell it, or it is parked verbatim.
    scratch.text.clear();
    if has_tool_choice(ir) {
        write_tool_choice_into(ir, &mut scratch.text);
    }
    !crate::codec::wire::document(&scratch.text).is_ok_and(|written| written.same(raw))
}

/// OAI-09: a Chat `{"type":"custom","custom":{name, description?, format?}}`
pub(super) fn read_custom_tool(tool: crate::codec::wire::Raw<'_>) -> Option<IrHostedTool> {
    if !tool.is_object()
        || tool
            .member(keys::TYPE)
            .is_none_or(|t| !is_text(t, keys::CUSTOM))
    {
        return None;
    }
    let mut foreign = false;
    let _ = tool.each_member(&mut crate::codec::wire::Scratch::default(), |key, _, _| {
        foreign |= !key.is(keys::TYPE) && !key.is(keys::CUSTOM);
        !foreign
    });
    if foreign {
        return None;
    }
    crate::codec::ir::IrCustomTool::read_json(tool.member(keys::CUSTOM)?, &[])
        .map(IrHostedTool::Custom)
}
/// Whether `v` is the string `want`.
fn is_text(v: crate::codec::wire::Raw<'_>, want: &str) -> bool {
    v.str().is_some_and(|s| s.is(want))
}

/// Chat `tool_choice:{type:"allowed_tools", allowed_tools:{mode, tools:[{type:"function",
/// function:{name}}]}}` → the FUNCTION tool names, read straight into `ir.allowed_tools`, and the
/// directive into `ir.tool_choice`. Neither is touched unless the subset names a function.
fn read_allowed_tools(v: crate::codec::wire::Raw<'_>, ir: &mut IrRequest) -> Option<()> {
    if v.member(keys::TYPE)
        .is_none_or(|t| !is_text(t, TOOL_CHOICE_ALLOWED_TOOLS))
    {
        return None;
    }
    let at = v.member(TOOL_CHOICE_ALLOWED_TOOLS)?;
    let mode = at.member(keys::MODE)?;
    let mode = if is_text(mode, keys::AUTO) {
        IrToolChoice::Auto
    } else if is_text(mode, keys::REQUIRED) {
        IrToolChoice::Required
    } else {
        return None;
    };
    let tools = at.member(keys::TOOLS).filter(|t| t.is_array())?;
    let before = ir.allowed_tools.take();
    let names = ir.allowed_tools.insert(Vec::new());
    for tool in tools.elems() {
        if tool
            .member(keys::TYPE)
            .is_none_or(|t| !is_text(t, super::TOOL_TYPE_FUNCTION))
        {
            continue;
        }
        if let Some(name) = tool
            .member(keys::FUNCTION)
            .and_then(|f| f.member(keys::NAME))
            .and_then(|n| n.str())
        {
            names.push(name.decode());
        }
    }
    if names.is_empty() {
        ir.allowed_tools = before;
        return None;
    }
    ir.tool_choice = Some(mode);
    Some(())
}

/// Whether the IR carries a custom tool (a Chat `tools[]` entry of its own).
pub(super) fn has_custom_tools(req: &IrRequest) -> bool {
    req.hosted_tools
        .iter()
        .any(|tool| matches!(tool, IrHostedTool::Custom(_)))
}

/// The `tools[]` entries for the IR's custom tools, in the Chat spelling, written onto `tools`.
pub(super) fn write_custom_tools_into(req: &IrRequest, tools: &mut crate::codec::wire::Arr<'_>) {
    for tool in &req.hosted_tools {
        let IrHostedTool::Custom(custom) = tool else {
            continue;
        };
        let mut entry = tools.obj();
        if let Some(mut members) = entry.obj(keys::CUSTOM) {
            if let Some(description) = &custom.description {
                members.str(keys::DESCRIPTION, description);
            }
            if let Some(format) = &custom.format {
                members.canon(keys::FORMAT, format.canon());
            }
            members.str(keys::NAME, &custom.name);
            members.close();
        }
        entry.str(keys::TYPE, keys::CUSTOM);
        entry.close();
    }
}

/// The hosted-tool kinds the Chat writer cannot express (for `dropped_egress_controls`): each
/// kind once, in the order of its first appearance, read straight off the request.
pub(super) fn dropped_hosted_kinds(req: &IrRequest) -> impl Iterator<Item = &'static str> + '_ {
    let first = |dropped: fn(&IrHostedTool) -> bool| {
        req.hosted_tools
            .iter()
            .position(dropped)
            .map(|at| (at, req.hosted_tools[at].kind_str()))
    };
    let mut kinds = [
        first(|tool| matches!(tool, IrHostedTool::CodeExecution)),
        first(|tool| matches!(tool, IrHostedTool::WebFetch(_))),
    ];
    if matches!(kinds, [Some((code_at, _)), Some((fetch_at, _))] if fetch_at < code_at) {
        kinds.swap(0, 1);
    }
    kinds.into_iter().flatten().map(|(_, kind)| kind)
}

/// Whether the IR names a Chat `tool_choice` (before the writer's no-tools guard): the allowed-tools
/// subset (IR-10) or the plain directive.
pub(super) fn has_tool_choice(req: &IrRequest) -> bool {
    req.allowed_tools.is_some() || req.tool_choice.is_some()
}

/// The Chat `tool_choice` the writer emits for `req` (when [`has_tool_choice`]): the allowed-tools
/// subset when one is set (IR-10), else the plain directive, written onto `out`.
pub(super) fn write_tool_choice_into(req: &IrRequest, out: &mut Vec<u8>) {
    if let Some(names) = &req.allowed_tools {
        let mode = match req.tool_choice {
            Some(IrToolChoice::Required) => keys::REQUIRED,
            _ => keys::AUTO,
        };
        let mut choice = crate::codec::wire::Obj::open(out);
        if let Some(mut allowed) = choice.obj(TOOL_CHOICE_ALLOWED_TOOLS) {
            allowed.str(keys::MODE, mode);
            if let Some(mut tools) = allowed.arr(keys::TOOLS) {
                for name in names {
                    write_function_choice(tools.item(), name);
                }
                tools.close();
            }
            allowed.close();
        }
        choice.str(keys::TYPE, TOOL_CHOICE_ALLOWED_TOOLS);
        choice.close();
        return;
    }
    match req.tool_choice.as_ref() {
        Some(IrToolChoice::Auto) => crate::codec::wire::put_str(out, keys::AUTO),
        Some(IrToolChoice::None) => crate::codec::wire::put_str(out, keys::NONE_WORD),
        Some(IrToolChoice::Required) => crate::codec::wire::put_str(out, keys::REQUIRED),
        Some(IrToolChoice::Tool { name }) => write_function_choice(out, name),
        None => {}
    }
}

/// `{"function":{"name":..},"type":"function"}` onto `out`.
fn write_function_choice(out: &mut Vec<u8>, name: &str) {
    let mut entry = crate::codec::wire::Obj::open(out);
    if let Some(mut function) = entry.obj(keys::FUNCTION) {
        function.str(keys::NAME, name);
        function.close();
    }
    entry.str(keys::TYPE, super::TOOL_TYPE_FUNCTION);
    entry.close();
}

/// Hook (`modalities`, IR-19): every entry must be a known word, else the slot is left absent.
pub(crate) fn read_modalities<'a, J: crate::codec::wire::Json<'a>>(v: J, ir: &mut IrRequest) {
    ir.output_modalities = None;
    if v.kind() != crate::codec::wire::Kind::Array {
        return;
    }
    // Read straight into the slot; one unknown word leaves it absent.
    let words = ir.output_modalities.insert(Vec::new());
    for entry in v.elems() {
        match entry.text().as_deref().and_then(IrModality::parse) {
            Some(word) => words.push(word),
            None => {
                ir.output_modalities = None;
                return;
            }
        }
    }
}

/// Hook (`modalities`, IR-19). Chat accepts `text` and `audio`. `audio` output also REQUIRES the
/// `audio` request member (the voice and format), which is a vendor catalogue the IR does not carry
/// — so it is written only when the Chat caller's own `audio` member rides alongside (same
/// dialect); cross-protocol it is dropped with a warn rather than sent as a request OpenAI rejects.
pub(crate) fn write_modalities_into(req: &IrRequest, out: &mut Vec<u8>) -> bool {
    let has_audio_member = req.extra.contains_key(super::AUDIO);
    let Some(modalities) = req.output_modalities.as_deref() else {
        return false;
    };
    let mark = out.len();
    let mut list = crate::codec::wire::Arr::open(out);
    for m in modalities {
        match m {
            IrModality::Text => list.str(m.as_str()),
            IrModality::Audio if has_audio_member => list.str(m.as_str()),
            IrModality::Audio | IrModality::Image => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::OUTPUT_MODALITIES,
                    &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
                    [modality = m.as_str(),],
                    "dropping an output modality on OpenAI Chat egress: Chat produces image output \
                     never, and audio output only beside its own `audio` request member, which \
                     does not cross dialects"
                );
            }
        }
    }
    let empty = list.is_empty();
    list.close();
    if empty {
        out.truncate(mark);
        return false;
    }
    true
}

/// Hook (`web_search_options`, IR-11): Chat `web_search_options{search_context_size,
/// user_location:{type:"approximate", approximate:{city, region, country, timezone}}}` → the
/// neutral web search.
pub(crate) fn read_web_search<'a, J: crate::codec::wire::Json<'a>>(v: J, ir: &mut IrRequest) {
    if v.kind() != crate::codec::wire::Kind::Object {
        return;
    }
    let search_context_size = v
        .member(keys::SEARCH_CONTEXT_SIZE)
        .and_then(J::text)
        .as_deref()
        .and_then(IrVerbosity::parse);
    let user_location = v
        .member(keys::USER_LOCATION)
        .and_then(|l| l.member(IrUserLocation::TYPE_APPROXIMATE))
        .filter(|a| a.kind() == crate::codec::wire::Kind::Object)
        .map(IrUserLocation::read_json);
    ir.hosted_tools.push(IrHostedTool::WebSearch(IrWebSearch {
        search_context_size,
        user_location,
        ..Default::default()
    }));
}

/// Hook (`web_search_options`, IR-11): the first hosted web search, in Chat's one member. A second
/// search, and every hosted kind Chat has no built-in for, is dropped with a warn; a custom tool is
/// a `tools[]` entry (`write_custom_tools_into`), not this member.
pub(crate) fn write_web_search_into(req: &IrRequest, out: &mut Vec<u8>) -> bool {
    let mut written = false;
    for tool in &req.hosted_tools {
        match tool {
            IrHostedTool::WebSearch(search) if !written => {
                web_search_options(search, out);
                written = true;
            }
            IrHostedTool::WebSearch(_) => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOLS,
                    &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                    [],
                    "dropping a second hosted web search on OpenAI Chat egress: Chat has one \
                     `web_search_options` member per request"
                );
            }
            IrHostedTool::CodeExecution | IrHostedTool::WebFetch(_) => {
                crate::codec::drops::writer_drop!(
                    crate::codec::drops::TOOLS,
                    &crate::codec::diagnostics::IR_DROP_HOSTED_TOOLS,
                    [hosted_tool = tool.kind_str(),],
                    "dropping a hosted tool on OpenAI Chat egress: Chat Completions has no \
                     built-in tool of this kind (only web search, as `web_search_options`)"
                );
            }
            IrHostedTool::Custom(_) => {}
        }
    }
    written
}

/// One web search as `web_search_options`. `max_uses` and the domain filters have no Chat member:
fn web_search_options(search: &IrWebSearch, out: &mut Vec<u8>) {
    if search.max_uses.is_some()
        || !search.allowed_domains.is_empty()
        || !search.blocked_domains.is_empty()
    {
        crate::codec::drops::writer_drop!(
            crate::codec::drops::TOOLS,
            &crate::codec::diagnostics::IR_DROP_UNMODELED_KEYS,
            [],
            "dropping web search max_uses / domain filters on OpenAI Chat egress: \
             `web_search_options` has no member for them; the search itself is kept"
        );
    }
    let mut options = crate::codec::wire::Obj::open(out);
    if let Some(size) = search.search_context_size {
        options.str(keys::SEARCH_CONTEXT_SIZE, size.as_str());
    }
    if let Some(loc) = &search.user_location {
        if let Some(mut location) = options.obj(keys::USER_LOCATION) {
            if let Some(mut approximate) = location.obj(IrUserLocation::TYPE_APPROXIMATE) {
                // Key order: city, country, region, timezone.
                for (key, value) in [
                    ("city", &loc.city),
                    ("country", &loc.country),
                    ("region", &loc.region),
                    ("timezone", &loc.timezone),
                ] {
                    if let Some(value) = value {
                        approximate.str(key, value);
                    }
                }
                approximate.close();
            }
            // Members in key order: `approximate`, then `type`.
            location.str(keys::TYPE, IrUserLocation::TYPE_APPROXIMATE);
            location.close();
        }
    }
    options.close();
}
