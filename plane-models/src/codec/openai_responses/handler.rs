// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! OpenAI Responses `RequestHandler`. Chat-only (the `/v1/responses` conversational API); non-chat
//! operations stay `None` = no-handler 404.

use crate::codec::cells::EgressCtx;
use crate::codec::cells::RequestHandler;
use crate::sdk::operation::OpVerb;

/// Endpoint paths — each appears on BOTH the egress side (`upstream_path`) and the ingress match
/// (`resolve_operation`); single-sourced so the two sides cannot drift.
const PATH_RESPONSES: &str = "/v1/responses";

pub struct ResponsesRequestHandler;
/// This protocol's OWN chat instance — delete this line (and the registry arm) and this
/// protocol's chat 404s via the standard no-handler path; everything else keeps working.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(super::VENDOR_NAME);

/// THE RESPONSES API'S ROW OF THE SUPPORT MATRIX — one verb; every other verb is the standard
/// no-handler 404.
static CELLS: &[crate::codec::cells::Cell] = &[(OpVerb::CHAT, &CHAT)];

impl RequestHandler for ResponsesRequestHandler {
    dialect_identity!(super::VENDOR_NAME);
    fn write_upstream_path(&self, _ctx: &EgressCtx, out: &mut String) {
        out.push_str(PATH_RESPONSES);
    }
    fn resolve_operation(&self, path: &str, _body: &[u8]) -> Option<OpVerb> {
        path.ends_with(PATH_RESPONSES).then_some(OpVerb::CHAT)
    }
}

#[cfg(test)]
#[path = "tests/handler_tests.rs"]
mod tests;
