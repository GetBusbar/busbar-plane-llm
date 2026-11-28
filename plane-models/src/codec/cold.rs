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
    match serde_json::from_slice::<serde_json::Value>(body) {
        Err(error) => format!("{error}"),
        Ok(_) => format!("{fallback}"),
    }
}
