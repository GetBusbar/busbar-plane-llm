// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `resp_…` id mint. Private to this module: the only mints are the sanctioned ones below
//! (UPG-A26c: a stream's terminal frame continues the response id it opened with).

use super::*;

/// Synthesize a `resp_<opaque base62>` id for cross-protocol responses where the backend supplied
/// none.
fn mint_response_id(host: &dyn crate::codec::cells::CodecHost) -> Result<String, IrError> {
    Ok(format!(
        "{}{}",
        RESPONSE_ID_PREFIX,
        synth_token::<RESPONSE_ID_TOKEN_LEN>(host)?
    ))
}

impl ResponsesWriter {
    /// The `response.id` a `MessageStart` writes: the one already latched (unless this is the
    /// opening frame), else the id the IR states, else a fresh mint. The opening mint IS the
    /// stream's id.
    pub(super) fn opening_response_id(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        opening: bool,
        stated: Option<&String>,
    ) -> Result<String, IrError> {
        self.carried_response_id()
            .filter(|_| !opening)
            .or_else(|| stated.cloned())
            .map(Ok)
            .unwrap_or_else(|| mint_response_id(host))
    }

    /// The captured `response.id` for a terminal lifecycle frame, minted only when nothing was
    /// latched (a terminal frame before any `MessageStart` or relayed `response.created`).
    pub(super) fn carried_or_mint_response_id(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
    ) -> Result<String, IrError> {
        self.carried_response_id()
            .map_or_else(|| mint_response_id(host), Ok)
    }

    /// The `id` of a whole (non-stream) body: the one the IR states, else a fresh mint (a whole
    /// body has no earlier frame to agree with).
    pub(super) fn whole_body_response_id(
        host: &dyn crate::codec::cells::CodecHost,
        stated: Option<String>,
    ) -> Result<String, IrError> {
        stated.map(Ok).unwrap_or_else(|| mint_response_id(host))
    }
}

/// The raw `resp_` mint, for the tests that exercise the minter itself.
#[cfg(test)]
pub(super) fn minted_response_id(
    host: &dyn crate::codec::cells::CodecHost,
) -> Result<String, IrError> {
    mint_response_id(host)
}
