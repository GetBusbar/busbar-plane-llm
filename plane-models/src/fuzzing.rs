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
    "/v1/audio/translations",
    "/v1/responses",
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/p/v1/messages",
    "/anthropic/m/v1/messages",
    "/v1/ag-ui/p",
    "/v1/ui-message-stream/p",
    "/v2/chat",
    "/v2/embed",
    "/v2/rerank",
    "/v1beta/models/m:generateContent",
    "/v1beta/models/m:streamGenerateContent",
    "/v1beta/models/m:embedContent",
    "/v1beta/models/m:batchEmbedContents",
    "/model/m/invoke",
    "/model/m/invoke-with-response-stream",
    "/model/m/converse",
    "/model/m/converse-stream",
    "/model/m/count-tokens",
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

/// SR5's differential pair: one arrival's outcome as the door reads it, compared between the span
/// scan ([`arrival_scan`], production) and the tree read it replaced ([`arrival_dom`]). Equal for every
/// input: the same refusal (its reason, status, envelope, kind and text, byte for byte), or the same
/// accepted facts.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArrivalOutcome {
    /// The door refused the arrival.
    Refused {
        /// The refusal's stable reason ([`arrive::Decline`] as its number).
        why: u32,
        /// Its status.
        status: u16,
        /// The dialect envelope it is answered in.
        envelope: &'static str,
        /// Its error kind token.
        kind: &'static str,
        /// Its message text.
        message: String,
    },
    /// The door served the arrival.
    Accepted {
        /// The dialect it speaks.
        dialect: &'static str,
        /// The operation it asks for.
        operation: &'static str,
        /// The model it names.
        model: String,
        /// The body is JSON.
        json: bool,
        /// The caller asked for a stream.
        wants_stream: bool,
        /// The caller opted into streamed usage.
        client_include_usage: bool,
        /// The bytes a unit forwards.
        body: Vec<u8>,
    },
}

/// The fuzz's catalogue: an optional default model for routes that make `model` optional.
struct Door<'a>(Option<&'a str>);

impl arrive::Catalogue for Door<'_> {
    fn default_model(&self) -> Option<&str> {
        self.0
    }
}

fn outcome(
    dom: bool,
    path: &str,
    content_type: &str,
    body: &[u8],
    default_model: Option<&str>,
) -> ArrivalOutcome {
    let fields: crate::codec::protocol::HeadFields<'_> =
        &[(b"content-type", content_type.as_bytes())];
    match arrive::arrive_with(dom, "POST", path, fields, body, &Door(default_model)) {
        Err(d) => ArrivalOutcome::Refused {
            why: d.why as u32,
            status: d.status,
            envelope: d.envelope,
            kind: d.kind,
            message: d.message.into_owned(),
        },
        Ok(a) => {
            let intent = crate::exchange::attempt::intent_of(&a);
            ArrivalOutcome::Accepted {
                dialect: a.dialect,
                operation: a.operation.name(),
                model: a.model.as_str().to_owned(),
                json: a.is_json(),
                wants_stream: intent.wants_stream,
                client_include_usage: intent.client_include_usage,
                body: a.body.to_vec(),
            }
        }
    }
}

/// SR5 scan path: the production door ([`arrive::arrive`]) on one arrival.
#[doc(hidden)]
#[must_use]
pub fn arrival_scan(
    path: &str,
    content_type: &str,
    body: &[u8],
    default_model: Option<&str>,
) -> ArrivalOutcome {
    outcome(false, path, content_type, body, default_model)
}

/// SR5 DOM path: the tree read the scan replaced (`arrive_with` with `dom`) on one arrival.
#[doc(hidden)]
#[must_use]
pub fn arrival_dom(
    path: &str,
    content_type: &str,
    body: &[u8],
    default_model: Option<&str>,
) -> ArrivalOutcome {
    outcome(true, path, content_type, body, default_model)
}

/// SR5 validator, scan side: whether the span scan accepts `body` as one JSON document.
#[doc(hidden)]
#[must_use]
pub fn json_valid_scan(body: &[u8]) -> bool {
    arrive::scan::valid(body)
}

/// SR5 validator, DOM side: whether the tree read the door used accepts `body`.
#[doc(hidden)]
#[must_use]
pub fn json_valid_dom(body: &[u8]) -> bool {
    crate::codec::json::legacy::parse::<serde_json::Value>(body).is_ok()
}

/// The paths [`read_arrival`] selects from, for a differential target that picks its own.
#[doc(hidden)]
#[must_use]
pub fn arrival_paths() -> &'static [&'static str] {
    PATHS
}

/// SR5 ASK-1's differential pair: what the END usage read of a buffered same-dialect chat answer
/// finds, compared between the in-place read ([`usage_scan`], production) and the tree read it
/// replaced ([`usage_dom`]). Equal for every dialect and every body: the same failure signal, the
/// same usage (or the same tap fault), the same refused flag, and the same OUTPUT document.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageOutcome {
    /// The far end reported a failure in the body (billing reads none of it).
    pub failed: bool,
    /// The usage the tap read or recovered, or its fault (`decode`, `bad_json`,
    /// `unknown_protocol`).
    pub usage: Result<Option<busbar_plugin_sdk::billing::TokenUsage>, &'static str>,
    /// The dialect's reader refused the body (any usage given was recovered, not read).
    pub refused: bool,
    /// The OUTPUT document of the answer's IR, when the reader read one.
    pub output: Option<Vec<u8>>,
}

/// The fuzz's codec host: fixed entropy, no clock.
struct FuzzHost;

impl crate::codec::cells::CodecHost for FuzzHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }

    fn wall_clock_now(&self) -> Option<u64> {
        None
    }
}

/// The chat dialects the usage tap reads; every one reads the answer in place (SR5 ASK-1).
const USAGE_DIALECTS: &[&str] = &[
    crate::codec::registry::PROTO_OPENAI,
    crate::codec::registry::PROTO_GEMINI,
    crate::codec::registry::PROTO_ANTHROPIC,
    crate::codec::registry::PROTO_RESPONSES,
    crate::codec::registry::PROTO_BEDROCK,
    crate::codec::registry::PROTO_COHERE,
];

fn usage_outcome(dom: bool, dialect: &str, body: &[u8]) -> UsageOutcome {
    use crate::codec::cells::UsageTapFault;
    let mut output = None;
    let (failed, tapped, refused) = crate::codec::chat_handle::inspect_response_usage_with(
        dom,
        &FuzzHost,
        dialect,
        body,
        |ir| output = crate::exchange::reply::output::document(ir),
    );
    UsageOutcome {
        failed,
        usage: tapped.map_err(|fault| match fault {
            UsageTapFault::Decode => "decode",
            UsageTapFault::BadJson => "bad_json",
            UsageTapFault::UnknownProtocol => "unknown_protocol",
        }),
        refused,
        output,
    }
}

/// SR5 ASK-1 scan path: the production END usage read of `body` as a `dialect` chat answer.
#[doc(hidden)]
#[must_use]
pub fn usage_scan(dialect: &str, body: &[u8]) -> UsageOutcome {
    usage_outcome(false, dialect, body)
}

/// SR5 ASK-1 DOM path: the tree read the in-place read replaced, on the same answer.
#[doc(hidden)]
#[must_use]
pub fn usage_dom(dialect: &str, body: &[u8]) -> UsageOutcome {
    usage_outcome(true, dialect, body)
}

/// The dialects [`usage_scan`] and [`usage_dom`] are fuzzed over, by the first fuzz byte.
#[doc(hidden)]
#[must_use]
pub fn usage_dialects() -> &'static [&'static str] {
    USAGE_DIALECTS
}

/// The whole-answer read's differential pair (the crossing read, the Gemini array answer): what
/// `read_response_body` reads from an answer's bytes ([`whole_scan`], production: the in-place
/// readers behind serde's default depth guard) against the tree read it replaced ([`whole_dom`]:
/// `serde_json::from_slice`, the dialect's accounting mask, `read_response`). Equal for every
/// dialect and every body: the same usage, IR stop reason and OUTPUT document, or the same refusal
/// text (`chat_handle::refused_text`, the words a refused crossing read answers with).
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WholeOutcome(
    pub  Result<
        (
            busbar_plugin_sdk::billing::TokenUsage,
            String,
            Option<Vec<u8>>,
        ),
        String,
    >,
);

fn whole_outcome(
    body: &[u8],
    read: Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused>,
) -> WholeOutcome {
    WholeOutcome(match read {
        Ok(ir) => Ok((
            ir.usage.to_token_usage(),
            format!("{:?}", ir.stop_reason),
            crate::exchange::reply::output::document(&ir),
        )),
        Err(refused) => Err(crate::codec::chat_handle::refused_text(body, &refused)),
    })
}

/// The production whole-answer read of `body` as a `dialect` chat answer.
#[doc(hidden)]
#[must_use]
pub fn whole_scan(dialect: &str, body: &[u8]) -> WholeOutcome {
    let p = crate::codec::proto_codec::protocol_for(dialect).expect("a chat dialect");
    whole_outcome(body, p.reader().read_response_body(&FuzzHost, body))
}

/// The tree read the whole-answer read replaced, on the same answer.
#[doc(hidden)]
#[must_use]
pub fn whole_dom(dialect: &str, body: &[u8]) -> WholeOutcome {
    use crate::codec::proto_codec::BodyRefused;
    let p = crate::codec::proto_codec::protocol_for(dialect).expect("a chat dialect");
    let read = serde_json::from_slice::<serde_json::Value>(body)
        .map_err(BodyRefused::Tree)
        .and_then(|_: serde_json::Value| {
            // The masked view's bridge tree is this tree read and masked again, as before.
            let cell = crate::codec::proto_codec::TreeCell::new();
            match crate::codec::proto_codec::AnswerDoc::read(body, &cell) {
                Some(answer) => p
                    .reader()
                    .read_response_doc(&FuzzHost, answer.masked(dialect))
                    .map_err(BodyRefused::Ir),
                None => Err(BodyRefused::Ir(crate::codec::dialect::ir_parse_error())),
            }
        });
    whole_outcome(body, read)
}
