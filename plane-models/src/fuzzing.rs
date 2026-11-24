// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The fuzz crate's one door, built only under the `fuzzing` feature (which only `fuzz/` enables).
//!
//! The dialect codecs are crate-internal, so the fuzz crate cannot name them. This runs the plane's own
//! arrival path on an untrusted request: [`crate::exchange::arrive::arrive`] (dialect, operation and
//! model detection, body parse) then [`crate::exchange::project::project`] (the dialect's request
//! reader, as the plane calls it on every arrival). No codec internal is made public and no production
//! code path is changed.

use crate::exchange::{arrive, project};

/// Request paths covering every dialect and leaf operation, selected by the first fuzz byte.
const PATHS: &[&str] = &[
    "/v1/chat/completions",
    "/v1/embeddings",
    "/v1/moderations",
    "/v1/images/generations",
    "/v1/audio/speech",
    "/v1/audio/transcriptions",
    "/v1/rerank",
    "/v1/responses",
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v2/chat",
    "/v2/embed",
    "/v2/rerank",
    "/v1beta/models/m:generateContent",
    "/v1beta/models/m:streamGenerateContent",
    "/v1beta/models/m:embedContent",
    "/v1beta/models/m:batchEmbedContents",
    "/model/m/invoke",
    "/model/m/converse",
    "/model/m/converse-stream",
];

/// Read `data` as one untrusted request: byte 0 picks the path and the content type, the rest is the
/// body. Arbitrary bytes must never panic; a refusal is an ordinary result.
#[doc(hidden)]
pub fn read_arrival(data: &[u8]) {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let path = PATHS[usize::from(first & 0x7f) % PATHS.len()];
    let content_type = if first & 0x80 != 0 {
        "application/json"
    } else {
        "application/octet-stream"
    };
    let fields: crate::codec::protocol::HeadFields<'_> =
        &[(b"content-type", content_type.as_bytes())];
    if let Ok(arrived) = arrive::arrive("POST", path, fields, body, &()) {
        let _ = project::project(&arrived);
    }
}
