// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The Anthropic spelling of the typed request slots: hosted (server) tools, service tier and the slots Anthropic cannot carry.

use super::Value;
use crate::codec::json::legacy;
use crate::codec::keys;
use busbar_contract::json::{JsonContainerTrait, JsonValueTrait};

/// Validate the policy fields this reader promotes, before any optional projection can erase them.
pub(super) fn validate_hosted_tool(tool: &Value) -> Result<(), super::IrError> {
    if !tool.is_object() {
        return Ok(());
    }
    let obj = tool;
    let Some(kind) = obj.get(keys::TYPE).and_then(|v| v.as_str()) else {
        return Ok(());
    };
    if !kind.starts_with(HOSTED_TYPE_PREFIX_WEB_SEARCH)
        && !kind.starts_with(HOSTED_TYPE_PREFIX_WEB_FETCH)
    {
        return Ok(());
    }
    if obj.get(super::MAX_USES).is_some_and(|value| {
        !value.is_null() && value.as_u64().and_then(|n| u32::try_from(n).ok()).is_none()
    }) {
        return Err(super::ir_parse_error());
    }
    for key in [keys::ALLOWED_DOMAINS, super::BLOCKED_DOMAINS] {
        if obj.get(key).is_some_and(|value| {
            !value.is_null()
                && !value
                    .as_array()
                    .is_some_and(|items| items.iter().all(|item| item.is_str()))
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

/// An Anthropic server tool of a KIND the IR models → [`crate::codec::ir::IrHostedTool`] (IR-11, ANT-13).
pub(super) fn read_hosted_tool(tool_val: &Value) -> Option<crate::codec::ir::IrHostedTool> {
    let obj = tool_val.is_object().then_some(tool_val)?;
    let ty = obj.get(keys::TYPE)?.as_str()?;
    let max_uses = || {
        obj.get(super::MAX_USES)
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
    };
    let domains = |k: &str| -> Vec<String> {
        obj.get(k)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|d| d.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    if ty.starts_with(HOSTED_TYPE_PREFIX_WEB_SEARCH) {
        // The IR's member reader takes the serde tree (a bridge at that boundary, #13 F4 deletes it).
        let user_location = obj
            .get(keys::USER_LOCATION)
            .filter(|v| v.is_object())
            .and_then(legacy::from_contract)
            .and_then(|v| {
                v.as_object()
                    .map(crate::codec::ir::IrUserLocation::read_members)
            });
        Some(crate::codec::ir::IrHostedTool::WebSearch(
            crate::codec::ir::IrWebSearch {
                max_uses: max_uses(),
                allowed_domains: domains(keys::ALLOWED_DOMAINS),
                blocked_domains: domains(super::BLOCKED_DOMAINS),
                user_location,
                search_context_size: None,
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
