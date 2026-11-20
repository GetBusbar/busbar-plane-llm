// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Anthropic `RequestHandler`: Messages (chat) and its token count (Anthropic ships no
//! embeddings/images/audio API here); every other operation stays `None` = no-handler 404.

use crate::codec::cells::{
    CodecError, CodecHost, EgressCtx, IngressReject, OperationHandler, RequestHandler,
    UsageTapFault,
};
use crate::exchange::shaping::Lane;
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::operation::{OpShape, OpVerb};
use busbar_contract::billing::TokenUsage;

/// Endpoint paths — each appears on BOTH the egress side (`upstream_path`) and the ingress match
/// (`resolve_operation`); single-sourced so the two sides cannot drift.
const PATH_MESSAGES: &str = "/v1/messages";
const PATH_COUNT_TOKENS: &str = "/v1/messages/count_tokens";

/// Anthropic's token count (`POST /v1/messages/count_tokens`): a Messages request whose answer is
/// the far end's `{"input_tokens": n}`. This dialect's own verb (its constant lives here, never in
/// the shared vocabulary).
pub(crate) const COUNT_TOKENS: OpVerb = OpVerb::Verb {
    op: OpShape::Invoke,
    name: "count_tokens",
};

/// The caller's message when the member core reached cannot count tokens (another dialect, the
/// invoke envelope, a path base or a fixed path). The walk ends on it only when no member could.
pub(crate) const NO_COUNTING_MEMBER: &str = "This model's pool has no member that counts tokens.";

pub struct AnthropicRequestHandler;
/// This protocol's OWN chat instance — delete this line (and the registry arm) and this
/// protocol's chat 404s via the standard no-handler path; everything else keeps working.
static CHAT: super::super::chat_handle::ChatOperation =
    super::super::chat_handle::ChatOperation(super::VENDOR_NAME);
static COUNT: CountTokens = CountTokens;

/// Anthropic's row of the support matrix: two verbs. Every other verb is the standard no-handler 404.
static CELLS: &[crate::codec::cells::Cell] = &[(OpVerb::CHAT, &CHAT), (COUNT_TOKENS, &COUNT)];

/// The token count's cell. Its request is a Messages request (read by the chat reader, so hooks see
/// the same content a chat would send); its answer is relayed byte for byte and never metered:
/// Anthropic does not bill a count, so the cell reports no usage and nothing estimates one.
struct CountTokens;

impl OperationHandler for CountTokens {
    fn extract_usage(
        &self,
        _host: &dyn CodecHost,
        _ingress_protocol: &str,
        _body: &[u8],
    ) -> Result<Option<TokenUsage>, UsageTapFault> {
        Ok(None)
    }
    fn read_request(
        &self,
        body: &[u8],
        content_type: &str,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        CHAT.read_request(body, content_type)
    }
    fn read_response(
        &self,
        _host: &dyn CodecHost,
        _wire: &[u8],
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        Err(CodecError::Malformed(
            "a token count is relayed, never read".into(),
        ))
    }
}

/// Whether `lane` counts tokens: an Anthropic far end at its own Messages path. The invoke envelope,
/// a path base (Vertex) and an operator's fixed path name no count endpoint, so none is guessed.
pub(crate) fn counts_tokens(lane: &Lane) -> bool {
    lane.dialect == super::VENDOR_NAME
        && !lane.invoke
        && lane.path.is_none()
        && lane.path_base.is_none()
}

impl RequestHandler for AnthropicRequestHandler {
    dialect_identity!(super::VENDOR_NAME);
    fn upstream_path(&self, ctx: &EgressCtx) -> String {
        if ctx.operation == COUNT_TOKENS {
            // Only a lane that `counts_tokens` is sent a count: no path base reaches here.
            return PATH_COUNT_TOKENS.into();
        }
        match ctx.path_base {
            Some(base) => {
                let verb = if ctx.stream {
                    "streamRawPredict"
                } else {
                    "rawPredict"
                };
                format!("{base}/{}:{verb}", ctx.model)
            }

            None => PATH_MESSAGES.into(),
        }
    }
    fn resolve_operation(&self, path: &str, _body: &[u8]) -> Option<OpVerb> {
        if path.ends_with(PATH_COUNT_TOKENS) {
            return Some(COUNT_TOKENS);
        }
        path.ends_with(PATH_MESSAGES).then_some(OpVerb::CHAT)
    }
}

#[cfg(test)]
#[path = "tests/handler_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/count_tokens_tests.rs"]
mod count_tokens_tests;
