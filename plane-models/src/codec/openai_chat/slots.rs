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
const TOOL_CHOICE_ALLOWED_TOOLS: &str = "allowed_tools";

/// IR-10: the allowed-tools subset of `tool_choice`, then the `tool_choice` fidelity park.
pub(super) fn read_tool_choice_slots(
    obj: &serde_json::Map<String, serde_json::Value>,
    ir: &mut IrRequest,
) {
    if let Some((names, mode)) = obj.get(keys::TOOL_CHOICE).and_then(read_allowed_tools) {
        ir.allowed_tools = Some(names);
        ir.tool_choice = Some(mode);
    }
    if let Some(raw) = obj.get(keys::TOOL_CHOICE) {
        // The caller's member crosses as the writer would spell it, or it is parked verbatim.
        let mut mine = Vec::new();
        if has_tool_choice(ir) {
            write_tool_choice_into(ir, &mut mine);
        }
        let mut theirs = Vec::new();
        crate::codec::json::legacy::write_into(&mut theirs, raw);
        if mine != theirs {
            super::cold::park_tool_choice(ir, raw);
        }
    }
}

/// OAI-09: a Chat `{"type":"custom","custom":{name, description?, format?}}`
pub(super) fn read_custom_tool(tool: &serde_json::Value) -> Option<IrHostedTool> {
    let obj = tool.as_object()?;
    if obj.get(keys::TYPE).and_then(|t| t.as_str()) != Some(keys::CUSTOM)
        || obj.keys().any(|k| k != keys::TYPE && k != keys::CUSTOM)
    {
        return None;
    }
    crate::codec::ir::IrCustomTool::read_members(obj.get(keys::CUSTOM)?.as_object()?, &[])
        .map(IrHostedTool::Custom)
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
pub(crate) fn read_modalities(v: &serde_json::Value, ir: &mut IrRequest) {
    ir.output_modalities = None;
    let Some(arr) = v.as_array() else {
        return;
    };
    let mut words = Vec::new();
    for entry in arr {
        match entry.as_str().and_then(IrModality::parse) {
            Some(word) => words.push(word),
            None => return,
        }
    }
    ir.output_modalities = Some(words);
}

/// Hook (`modalities`, IR-19). Chat accepts `text` and `audio`. `audio` output also REQUIRES the
/// `audio` request member (the voice and format), which is a vendor catalogue the IR does not carry
/// — so it is written only when the Chat caller's own `audio` member rides alongside (same
/// dialect); cross-protocol it is dropped with a warn rather than sent as a request OpenAI rejects.
pub(crate) fn write_modalities(req: &IrRequest) -> Option<serde_json::Value> {
    let has_audio_member = req.extra.contains_key(super::AUDIO);
    let mut bytes = Vec::new();
    let mut list = crate::codec::wire::Arr::open(&mut bytes);
    for m in req.output_modalities.as_deref()? {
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
        return None;
    }
    crate::codec::json::legacy::parse(&bytes).ok()
}

/// Hook (`web_search_options`, IR-11): Chat `web_search_options{search_context_size,
/// user_location:{type:"approximate", approximate:{city, region, country, timezone}}}` → the
/// neutral web search.
pub(crate) fn read_web_search(v: &serde_json::Value, ir: &mut IrRequest) {
    let Some(o) = v.as_object() else {
        return;
    };
    let search_context_size = o
        .get(keys::SEARCH_CONTEXT_SIZE)
        .and_then(|s| s.as_str())
        .and_then(IrVerbosity::parse);
    let user_location = o
        .get(keys::USER_LOCATION)
        .and_then(|l| l.get(IrUserLocation::TYPE_APPROXIMATE))
        .and_then(|a| a.as_object())
        .map(IrUserLocation::read_members);
    ir.hosted_tools.push(IrHostedTool::WebSearch(IrWebSearch {
        search_context_size,
        user_location,
        ..Default::default()
    }));
}

/// Hook (`web_search_options`, IR-11): the first hosted web search, in Chat's one member. A second
/// search, and every hosted kind Chat has no built-in for, is dropped with a warn; a custom tool is
/// a `tools[]` entry (`write_custom_tools_into`), not this member.
pub(crate) fn write_web_search(req: &IrRequest) -> Option<serde_json::Value> {
    let mut written = None;
    for tool in &req.hosted_tools {
        match tool {
            IrHostedTool::WebSearch(search) if written.is_none() => {
                written = Some(web_search_options(search));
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
fn web_search_options(search: &IrWebSearch) -> serde_json::Value {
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
    let mut bytes = Vec::new();
    let mut options = crate::codec::wire::Obj::open(&mut bytes);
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
            location.close();
        }
    }
    options.close();
    // The hook still hands the carry a tree (Stage C flips it to these bytes).
    crate::codec::json::legacy::parse(&bytes).unwrap_or_default()
}

/// Chat `tool_choice:{type:"allowed_tools", allowed_tools:{mode, tools:[{type:"function",
/// function:{name}}]}}` → (the FUNCTION tool names, the directive).
fn read_allowed_tools(v: &serde_json::Value) -> Option<(Vec<String>, IrToolChoice)> {
    if v.get(keys::TYPE).and_then(|t| t.as_str()) != Some(TOOL_CHOICE_ALLOWED_TOOLS) {
        return None;
    }
    let at = v.get(TOOL_CHOICE_ALLOWED_TOOLS)?;
    let mode = match at.get(keys::MODE).and_then(|m| m.as_str())? {
        keys::AUTO => IrToolChoice::Auto,
        keys::REQUIRED => IrToolChoice::Required,
        _ => return None,
    };
    let mut names = Vec::new();
    for tool in at.get(keys::TOOLS)?.as_array()? {
        if tool.get(keys::TYPE).and_then(|x| x.as_str()) != Some(super::TOOL_TYPE_FUNCTION) {
            continue;
        }
        if let Some(name) = tool
            .get(keys::FUNCTION)
            .and_then(|f| f.get(keys::NAME))
            .and_then(|n| n.as_str())
        {
            names.push(String::from(name));
        }
    }
    (!names.is_empty()).then_some((names, mode))
}
