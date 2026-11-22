// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Anthropic's native error envelope. (Its egress credential is not built here: the dialect
//! DECLARES its scheme on `DECL` and the kernel presents the lane credential under it.)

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

use super::*;
use crate::codec::json::write_into;
use crate::codec::keys;
use serde::Serialize;

/// The envelope, its members declared in key order (a struct is written in declaration order).
#[derive(Serialize)]
struct Envelope<'a> {
    error: ErrorBody<'a>,
    request_id: Option<&'a str>,
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    message: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
}

impl AnthropicWriter {
    /// Write the native error envelope for a resolved `error.type` onto `out`. Native bodies carry a
    /// top-level `request_id`; busbar mints one since its absence is a tell (`null` when the host has
    /// no entropy to mint it from).
    pub(super) fn write_error_envelope(
        host: &dyn crate::codec::cells::CodecHost,
        error_type: &str,
        message: &str,
        out: &mut Vec<u8>,
    ) {
        let request_id = Self::envelope_request_id(host);
        write_into(
            out,
            &Envelope {
                error: ErrorBody {
                    message,
                    kind: error_type,
                },
                request_id: request_id.as_deref(),
                kind: keys::ERROR_WORD,
            },
        );
    }
}
