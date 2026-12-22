// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Anthropic spelling of the typed request slots: hosted (server) tools, service tier and the slots Anthropic cannot carry.

use crate::codec::keys;
use crate::codec::wire::{Json, Kind};

/// Validate the policy fields this reader promotes, before any optional projection can erase them.
pub(super) fn validate_hosted_tool<'a, J: Json<'a>>(tool: J) -> Result<(), super::IrError> {
    if tool.kind() != Kind::Object {
        return Ok(());
    }
    let Some(kind) = tool.member(keys::TYPE).and_then(Json::text) else {
        return Ok(());
    };
    if !kind.starts_with(HOSTED_TYPE_PREFIX_WEB_SEARCH)
        && !kind.starts_with(HOSTED_TYPE_PREFIX_WEB_FETCH)
    {
        return Ok(());
    }
    if tool.member(super::MAX_USES).is_some_and(|value| {
        value.kind() != Kind::Null && value.as_u64().and_then(|n| u32::try_from(n).ok()).is_none()
    }) {
        return Err(super::ir_parse_error());
    }
    for key in [keys::ALLOWED_DOMAINS, super::BLOCKED_DOMAINS] {
        if tool.member(key).is_some_and(|value| {
            value.kind() != Kind::Null
                && (value.kind() != Kind::Array
                    || !value.elems().all(|item| item.kind() == Kind::String))
        }) {
            return Err(super::ir_parse_error());
        }
    }
    Ok(())
}

/// Versioned `type` prefixes of the Anthropic server tools whose KIND the IR models (IR-11). The
/// version suffix names Anthropic's own schema revision and is not carried; the writer picks one.
pub(super) const HOSTED_TYPE_PREFIX_WEB_SEARCH: &str = "web_search_";
pub(super) const HOSTED_TYPE_PREFIX_WEB_FETCH: &str = "web_fetch_";
pub(super) const HOSTED_TYPE_PREFIX_CODE_EXECUTION: &str = "code_execution_";

/// An Anthropic server tool of a KIND the IR models -> [`crate::codec::ir::IrHostedTool`] (IR-11, ANT-13).
pub(super) fn read_hosted_tool<'a, J: Json<'a>>(
    tool_val: J,
) -> Option<crate::codec::ir::IrHostedTool> {
    if tool_val.kind() != Kind::Object {
        return None;
    }
    let ty = tool_val.member(keys::TYPE)?.text()?;
    let max_uses = || {
        tool_val
            .member(super::MAX_USES)
            .and_then(Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    let domains = |k: &str| -> Vec<String> {
        tool_val
            .member(k)
            .filter(|v| v.kind() == Kind::Array)
            .map(|a| a.elems().filter_map(Json::string).collect())
            .unwrap_or_default()
    };
    if ty.starts_with(HOSTED_TYPE_PREFIX_WEB_SEARCH) {
        let user_location = tool_val
            .member(keys::USER_LOCATION)
            .filter(|v| v.kind() == Kind::Object)
            .map(crate::codec::ir::IrUserLocation::read_json);
        Some(crate::codec::ir::IrHostedTool::WebSearch(
            crate::codec::ir::IrWebSearch {
                max_uses: max_uses(),
                allowed_domains: domains(keys::ALLOWED_DOMAINS),
                blocked_domains: domains(super::BLOCKED_DOMAINS),
                user_location,
                ..Default::default()
            },
        ))
    } else if ty.starts_with(HOSTED_TYPE_PREFIX_WEB_FETCH) {
        Some(crate::codec::ir::IrHostedTool::WebFetch(
            crate::codec::ir::IrWebFetch {
                max_uses: max_uses(),
                allowed_domains: domains(keys::ALLOWED_DOMAINS),
                blocked_domains: domains(super::BLOCKED_DOMAINS),
            },
        ))
    } else if ty.starts_with(HOSTED_TYPE_PREFIX_CODE_EXECUTION) {
        Some(crate::codec::ir::IrHostedTool::CodeExecution)
    } else {
        None
    }
}
