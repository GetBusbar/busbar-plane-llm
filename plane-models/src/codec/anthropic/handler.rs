// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Anthropic `RequestHandler`: Messages (chat) and its token count (Anthropic ships no
//! embeddings/images/audio API here); every other operation stays `None` = no-handler 404.

use crate::codec::cells::{
    CodecError, CodecHost, EgressCtx, IngressReject, OperationHandler, RequestHandler,
    UsageTapFault,
};
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::billing::TokenUsage;

/// Endpoint paths — each appears on BOTH the egress side (`upstream_path`) and the ingress match
/// (`resolve_operation`); single-sourced so the two sides cannot drift.
const PATH_MESSAGES: &str = "/v1/messages";
const PATH_COUNT_TOKENS: &str = "/v1/messages/count_tokens";

/// Anthropic's token count (`POST /v1/messages/count_tokens`): a Messages request whose answer is
/// the far end's `{"input_tokens": n}`. This dialect's own verb (its constant lives here, never in
/// the shared vocabulary).
pub(crate) const COUNT_TOKENS: OpVerb = OpVerb::Verb {
    name: "count_tokens",
};

/// The caller's message when the member core reached cannot count tokens (another dialect, the
/// invoke envelope, a path base or a fixed path). The walk ends on it only when no member could.
pub(crate) const NO_COUNTING_MEMBER: &str = "This model's pool has no member that counts tokens.";

pub struct AnthropicRequestHandler;
/// This protocol's OWN chat instance — delete this line (and the registry arm) and this
/// protocol's chat 404s via the standard no-handler path; everything else keeps working.
static CHAT: crate::codec::ir::chat_handle::ChatOperation =
    crate::codec::ir::chat_handle::ChatOperation(super::VENDOR_NAME);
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
    /// The caller's document is a Messages body: read where it lies by the chat reader's byte read,
    /// no tree built.
    fn read_request_doc(
        &self,
        doc: crate::codec::proto_codec::Doc<'_>,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        CHAT.read_request(doc.raw().bytes(), crate::codec::protocol::APPLICATION_JSON)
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

/// A count is available only at this dialect's unmodified native endpoint.
pub(crate) fn count_refusal(
    op: OpVerb,
    target: &str,
    modified: bool,
) -> Option<(&'static str, &'static str)> {
    (op == COUNT_TOKENS && (target != super::VENDOR_NAME || modified)).then_some((
        NO_COUNTING_MEMBER,
        "token count needs an anthropic member at its own messages path",
    ))
}

impl RequestHandler for AnthropicRequestHandler {
    dialect_identity!(super::VENDOR_NAME);
    fn write_upstream_path(&self, ctx: &EgressCtx, out: &mut String) {
        if ctx.operation == COUNT_TOKENS {
            // Only a lane that `counts_tokens` is sent a count: no path base reaches here.
            out.push_str(PATH_COUNT_TOKENS);
            return;
        }
        match ctx.path_base {
            Some(base) => {
                let verb = if ctx.stream {
                    "streamRawPredict"
                } else {
                    "rawPredict"
                };
                out.push_str(base);
                out.push('/');
                crate::codec::framework::push_model_path(out, ctx.model);
                out.push(':');
                out.push_str(verb);
            }

            None => out.push_str(PATH_MESSAGES),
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
