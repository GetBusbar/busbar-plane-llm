// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The sanctioned cold module of the request-path codecs beside it (`gemini`): refusal text, built
//! only when a request or answer is refused, out of line.

/// The text of a refusal (a parser's error, a static reason).
#[cold]
#[inline(never)]
pub(crate) fn refusal(reason: impl core::fmt::Display) -> String {
    format!("{reason}")
}

/// The debug text of a refusal (a typed error with no display).
#[cold]
#[inline(never)]
pub(crate) fn refusal_debug(reason: impl core::fmt::Debug) -> String {
    format!("{reason:?}")
}

/// The text a refused JSON body is answered with: the default serde reader's own words (as every
/// reader answers a body it cannot read), else `fallback` when that reader takes it.
#[cold]
#[inline(never)]
pub(crate) fn parser_refusal(body: &[u8], fallback: &'static str) -> String {
    match crate::codec::json::legacy::serde_refusal(body) {
        Some(error) => format!("{error}"),
        None => String::from(fallback),
    }
}

/// The refusal of a body the IR reader cannot read: a client error carrying the `ir_parse` lane
/// signal.
#[cold]
#[inline(never)]
pub(crate) fn ir_parse_error() -> crate::codec::protocol::IrError {
    crate::codec::protocol::IrError {
        class: busbar_plugin_sdk::upstream::StatusClass::ClientError,
        provider_signal: Some(refusal(crate::codec::framework::SIGNAL_IR_PARSE)),
        retry_after: None,
    }
}
