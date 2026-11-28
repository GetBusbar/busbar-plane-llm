// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! SAME PROTOCOL, SAME BYTES (site C62: pages/planes/llm.astro, data/plugins.ts): a call whose caller and
//! member speak the same protocol is forwarded byte for byte; only credentials and headers change. Driven
//! through the SDK's safe test host exactly as the kernel's session task drives the plane, once per
//! protocol the plane serves (openai chat, anthropic messages, openai responses, cohere v2, gemini,
//! bedrock converse).
//!
//! What it holds the plane to, per protocol:
//! - the body the member is sent is the caller's own bytes: unknown members, key order, whitespace,
//!   escapes and a 1 MiB member kept;
//! - the answer body the caller reads is the member's own bytes, and for a streamed answer each piece
//!   the member sent reaches the caller as the same bytes, in order (a boundary inside an event too);
//! - the request head fields that differ are exactly the governed ones: every credential carrier any
//!   dialect reads, the tenant selectors, the hop-by-hop fields, cookies and `accept` (busbar writes its
//!   own); the upstream credential is core's to set from the provider, never the plane's;
//! - the answer head fields that differ are exactly the governed ones: the hop-by-hop fields, cookies,
//!   the account rate-limit families and the dialect's own tenant ids.
//!
//! The body IS rewritten where the member's wire model is not the caller's name for it (a pool entry
//! mapping the caller's model to another `upstream_model`): a body-model protocol then has its `model`
//! member's value replaced and nothing else (a byte splice, checked as a structural diff and as bytes);
//! a path-model protocol (gemini, bedrock) carries the model in its path and its body is unchanged.

use std::sync::Arc;

use busbar_plugin_sdk::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_sdk::records::Reply;
use busbar_plugin_sdk::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::encode_upstream_head;
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::PortError;
use serde_json::Value;

/// `describe::id`: the routes `PlaneReq.route` carries.
mod route {
    pub const MESSAGES: u32 = 1;
    pub const CHAT: u32 = 2;
    pub const RESPONSES: u32 = 3;
    pub const COHERE: u32 = 4;
    pub const GEMINI_BETA: u32 = 5;
    pub const BEDROCK: u32 = 7;
}

const CANONICAL: &[u8] = br#"{"format": 2}"#;

/// 1 MiB.
const MIB: usize = 1 << 20;

#[derive(Default)]
struct Told {
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    attempts: Vec<(u32, u32, u64)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Header(name, value) => self.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt {
                verdict,
                class,
                retry_after_s,
                ..
            } => self.attempts.push((verdict, class, retry_after_s)),
            _ => {}
        }
    }

    fn header(&self, name: &str) -> Option<&[u8]> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }

    fn names(&self) -> Vec<String> {
        self.headers
            .iter()
            .map(|(n, _)| n.to_ascii_lowercase())
            .collect()
    }
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

fn port() -> Arc<dyn PlanePort> {
    let harness =
        Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new()).unwrap_or_else(|refusal| {
            panic!("same_protocol_bytes: the image was refused: {refusal:?}")
        });
    harness
        .open_plane("models", CANONICAL)
        .unwrap_or_else(|error| panic!("same_protocol_bytes: open: {error:?}"))
}

fn pairs<'a>(head: &'a [(&'a str, &'a str)]) -> Vec<Pair<'a>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// One same-protocol lane: the route and URL its caller posts to (whole and streamed), the member core
/// chose, the dialect's prompt, and how its stream is framed.
#[derive(Clone, Copy)]
struct Lane {
    dialect: &'static str,
    route: u32,
    /// `{m}` is the caller's model name in the path (path-model protocols).
    target: &'static str,
    stream_target: &'static str,
    stream_query: &'static str,
    /// The caller's model names the route in the body.
    body_model: bool,
    /// The dialect's own head fields every caller sends.
    head: &'static [(&'static str, &'static str)],
    /// The smallest prompt the dialect reads (top-level members, no braces).
    prompt: &'static str,
    /// The member's stream content type.
    stream_type: &'static str,
    /// The dialect's own tenant ids an answer head never relays.
    governed_answer: &'static [&'static str],
}

const JSON_HEAD: &[(&str, &str)] = &[("content-type", "application/json")];
const ANTHROPIC_HEAD: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("anthropic-version", "2023-06-01"),
];

const LANES: [Lane; 6] = [
    Lane {
        dialect: "openai",
        route: route::CHAT,
        target: "/v1/chat/completions",
        stream_target: "/v1/chat/completions",
        stream_query: "",
        body_model: true,
        head: JSON_HEAD,
        prompt: r#""messages" : [ {"role":"user", "content":"hi"} ]"#,
        stream_type: "text/event-stream",
        governed_answer: &["openai-organization", "openai-project"],
    },
    Lane {
        dialect: "anthropic",
        route: route::MESSAGES,
        target: "/v1/messages",
        stream_target: "/v1/messages",
        stream_query: "",
        body_model: true,
        head: ANTHROPIC_HEAD,
        prompt: r#""max_tokens" : 16, "messages" : [ {"role":"user", "content":"hi"} ]"#,
        stream_type: "text/event-stream",
        governed_answer: &["anthropic-organization-id"],
    },
    Lane {
        dialect: "responses",
        route: route::RESPONSES,
        target: "/v1/responses",
        stream_target: "/v1/responses",
        stream_query: "",
        body_model: true,
        head: JSON_HEAD,
        prompt: r#""input" : "hi""#,
        stream_type: "text/event-stream",
        governed_answer: &["openai-organization", "openai-project"],
    },
    Lane {
        dialect: "cohere",
        route: route::COHERE,
        target: "/v2/chat",
        stream_target: "/v2/chat",
        stream_query: "",
        body_model: true,
        head: JSON_HEAD,
        prompt: r#""messages" : [ {"role":"user", "content":"hi"} ]"#,
        stream_type: "text/event-stream",
        governed_answer: &[],
    },
    Lane {
        dialect: "gemini",
        route: route::GEMINI_BETA,
        target: "/v1beta/models/{m}:generateContent",
        stream_target: "/v1beta/models/{m}:streamGenerateContent",
        stream_query: "alt=sse",
        body_model: false,
        head: JSON_HEAD,
        prompt: r#""contents" : [ {"role":"user", "parts":[{"text":"hi"}]} ]"#,
        stream_type: "text/event-stream",
        governed_answer: &[],
    },
    Lane {
        dialect: "bedrock",
        route: route::BEDROCK,
        target: "/model/{m}/converse",
        stream_target: "/model/{m}/converse-stream",
        stream_query: "",
        body_model: false,
        head: JSON_HEAD,
        prompt: r#""messages" : [ {"role":"user", "content":[{"text":"hi"}]} ]"#,
        stream_type: "application/vnd.amazon.eventstream",
        governed_answer: &[],
    },
];

/// The credential carriers a caller of `dialect` sends: its own, as its SDK writes them. A real caller
/// never sends another dialect's (`x-goog-api-key`, `x-api-key` and an AWS4 `authorization` each make the
/// router detect that dialect, whatever the path), so the lanes together cover every governed field.
fn credentials(dialect: &str) -> &'static [(&'static str, &'static str)] {
    match dialect {
        "anthropic" => &[
            ("authorization", "Bearer bb-caller-key"),
            ("x-api-key", "bb-caller-key"),
        ],
        "gemini" => &[
            ("authorization", "Bearer bb-caller-key"),
            ("x-goog-api-key", "bb-caller-key"),
            ("x-goog-user-project", "caller-project"),
        ],
        "bedrock" => &[
            ("authorization", "Bearer bb-caller-key"),
            ("x-amz-date", "20261120T000000Z"),
            ("x-amz-content-sha256", "UNSIGNED-PAYLOAD"),
            ("x-amz-security-token", "caller-session"),
        ],
        _ => &[
            ("authorization", "Bearer bb-caller-key"),
            ("api-key", "bb-caller-key"),
        ],
    }
}

/// The caller's own head beside the dialect's and its credentials: the tenant selectors, hop-by-hop
/// fields, a cookie and `accept`, plus fields only the caller knows.
const CALLER_EXTRA: &[(&str, &str)] = &[
    ("openai-organization", "org-caller"),
    ("openai-project", "proj-caller"),
    ("proxy-authorization", "Basic Y2FsbGVyOmtleQ=="),
    ("cookie", "session=caller"),
    ("connection", "keep-alive"),
    ("keep-alive", "timeout=5"),
    ("te", "trailers"),
    ("upgrade", "h2c"),
    ("accept", "application/x-caller"),
    ("user-agent", "caller-sdk/1.0"),
    ("x-caller-trace", "trace-7f3a"),
    ("x-stainless-retry-count", "0"),
];

/// The request head fields the plane never hands a far end (the documented list): the final message of the
/// card lists them from here.
const GOVERNED_REQUEST: &[&str] = &[
    "authorization",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "x-goog-user-project",
    "x-amz-date",
    "x-amz-content-sha256",
    "x-amz-security-token",
    "openai-organization",
    "openai-project",
    "proxy-authorization",
    "cookie",
    "connection",
    "keep-alive",
    "te",
    "upgrade",
];

/// The member's answer head: fields only it knows, beside the ones no caller reads.
const FAR_HEAD_EXTRA: &[(&str, &str)] = &[
    ("x-far-trace", "far-91c2"),
    ("x-far-processing-ms", "42"),
    ("set-cookie", "__cf_bm=operator; Path=/"),
    ("x-ratelimit-remaining-tokens", "1999"),
    ("anthropic-ratelimit-requests-limit", "50"),
    ("openai-organization", "org-operator"),
    ("openai-project", "proj-operator"),
    ("anthropic-organization-id", "operator-org"),
    ("connection", "keep-alive"),
    ("keep-alive", "timeout=5"),
];

/// The answer head fields no caller reads, whatever the dialect.
const GOVERNED_ANSWER_ALL: &[&str] = &[
    "set-cookie",
    "x-ratelimit-remaining-tokens",
    "anthropic-ratelimit-requests-limit",
    "connection",
    "keep-alive",
];

/// One request in flight.
struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    told: Told,
}

impl Flight {
    fn open(
        port: &Arc<dyn PlanePort>,
        route: u32,
        path: &str,
        query: &str,
        head: &[(&str, &str)],
        body: &[u8],
    ) -> Flight {
        let heads = pairs(head);
        let req = PlaneIn {
            route,
            flags: 0,
            auth: CALLER_HOLDER,
            method: "POST",
            path,
            query,
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work: "",
            ticket_record: &[],
        };
        let mut told = Told::default();
        let session = port
            .request(&req, body, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("request {path}: {}", why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            told,
        }
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached the member `member` (wire model `model`).
    fn upstream(&mut self, model: &str, member: &str) -> Told {
        let target = TargetIn {
            attempt: 0,
            flags: 0,
            protocol: "",
            member: model,
            base_path: "",
            upstream: member,
            provider: "{}",
            params: &[],
            admission: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("upstream: {}", why(&error)));
        told
    }

    /// One piece of the member's answer on exchange 0.
    fn piece(&mut self, flags: u32, bytes: &[u8]) -> Told {
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.piece(
            self.session(),
            p::FROM_UPSTREAM,
            0,
            flags,
            bytes,
            &mut |out| told.take(out),
        )
        .unwrap_or_else(|error| panic!("piece(FROM_UPSTREAM): {}", why(&error)));
        told
    }

    fn head(&mut self, status: u16, head: &[(&str, &str)]) -> Told {
        let mut bytes = Reply::new();
        encode_upstream_head(&mut bytes, status, &pairs(head), None, None).expect("a head fits");
        self.piece(p::P_HEAD, bytes.as_bytes())
    }

    fn end(mut self) {
        let session = self.session.take().expect("the session is open");
        self.port
            .end(session, &mut |_| {})
            .unwrap_or_else(|error| panic!("end: {}", why(&error)));
    }
}

/// The caller's path for `lane` naming `model` (path-model protocols).
fn path_of(template: &str, model: &str) -> String {
    template.replace("{m}", model)
}

/// A body only the caller could have written: unknown members first and nested, the model in the middle,
/// irregular whitespace (a tab, a CRLF), every JSON escape form and a 1 MiB unknown member last.
fn odd_body(lane: Lane, model: &str, stream: &str) -> Vec<u8> {
    let model = if lane.body_model {
        format!(r#" "model" :"{model}" ,"#)
    } else {
        String::new()
    };
    let mut body = format!(
        "{{ \"zz_unknown\" : {{\"b\":1, \"a\" : [3,2 ,1], \"n\":null}},\t\"aa_unknown\":true,\r\n{model} {prompt} ,\n  \"x_escapes\": \"caf\\u00e9 \\\"q\\\" \\\\ \\/ \\b\\f\\n\\r\\t \\ud83d\\ude00 \u{e9}\"{stream},\n \"x_pad\" : \"",
        prompt = lane.prompt,
    );
    body.extend(std::iter::repeat_n('p', MIB));
    body.push_str("\"   }\n");
    body.into_bytes()
}

/// The caller's head on `lane`: the dialect's own fields, its credentials, then [`CALLER_EXTRA`].
fn caller_head(lane: Lane) -> Vec<(&'static str, &'static str)> {
    lane.head
        .iter()
        .chain(credentials(lane.dialect))
        .chain(CALLER_EXTRA)
        .copied()
        .collect()
}

/// The request head fields the plane wrote for the member: none governed, every one only the caller knows
/// with the caller's value, and `accept` busbar's own.
fn assert_request_head(lane: Lane, attempt: &Told) {
    let names = attempt.names();
    for governed in GOVERNED_REQUEST {
        assert!(
            !names.iter().any(|n| n == governed),
            "{}: the governed request field `{governed}` reached the member: {names:?}",
            lane.dialect
        );
    }
    for (name, value) in [
        ("x-caller-trace", "trace-7f3a"),
        ("x-stainless-retry-count", "0"),
        ("user-agent", "caller-sdk/1.0"),
    ] {
        assert_eq!(
            attempt.header(name),
            Some(value.as_bytes()),
            "{}: the caller's `{name}` is forwarded unchanged: {names:?}",
            lane.dialect
        );
    }
    for (name, value) in lane.head {
        assert_eq!(
            attempt.header(name),
            Some(value.as_bytes()),
            "{}: the caller's `{name}` is forwarded unchanged: {names:?}",
            lane.dialect
        );
    }
    assert_ne!(
        attempt.header("accept"),
        Some(&b"application/x-caller"[..]),
        "{}: `accept` is busbar's own",
        lane.dialect
    );
}

/// The answer head the caller read: every member field the dialect does not govern, with its value; none
/// it governs.
fn assert_answer_head(lane: Lane, answer: &Told) {
    let names = answer.names();
    for (name, value) in FAR_HEAD_EXTRA {
        let governed = GOVERNED_ANSWER_ALL.contains(name) || lane.governed_answer.contains(name);
        if governed {
            assert!(
                answer.header(name).is_none(),
                "{}: the governed answer field `{name}` reached the caller: {names:?}",
                lane.dialect
            );
        } else {
            assert_eq!(
                answer.header(name),
                Some(value.as_bytes()),
                "{}: the member's `{name}` reaches the caller unchanged: {names:?}",
                lane.dialect
            );
        }
    }
}

/// A whole answer the member writes in `lane`'s own dialect, with members and spacing only it chose.
fn whole_answer(lane: Lane, model: &str) -> Vec<u8> {
    match lane.dialect {
        "openai" => format!(
            "{{\"id\":\"chatcmpl-1\", \"object\":\"chat.completion\",\"created\":1,\"model\":\"{model}\",\n \"x_far\":{{\"k\":[1, 2]}},\"choices\":[{{\"index\":0,\"message\":{{\"role\":\"assistant\",\"content\":\"caf\\u00e9 \\ud83d\\ude00\"}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}}}"
        ),
        "anthropic" => format!(
            "{{\"id\":\"msg_1\",\"type\":\"message\", \"role\":\"assistant\",\"model\":\"{model}\",\"x_far\":true,\n\"content\":[{{\"type\":\"text\",\"text\":\"caf\\u00e9 \\ud83d\\ude00\"}}],\"stop_reason\":\"end_turn\",\"stop_sequence\":null,\"usage\":{{\"input_tokens\":3,\"output_tokens\":2}}}}"
        ),
        "responses" => format!(
            "{{\"id\":\"resp_1\",\"object\":\"response\", \"created_at\":1,\"status\":\"completed\",\"model\":\"{model}\",\"x_far\":[],\n\"output\":[{{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"completed\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"caf\\u00e9\",\"annotations\":[]}}]}}],\"usage\":{{\"input_tokens\":3,\"output_tokens\":2,\"total_tokens\":5}}}}"
        ),
        "cohere" => "{\"id\":\"c-1\", \"finish_reason\":\"COMPLETE\",\"x_far\":1,\n\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"caf\\u00e9\"}]},\"usage\":{\"billed_units\":{\"input_tokens\":3,\"output_tokens\":2},\"tokens\":{\"input_tokens\":3,\"output_tokens\":2}}}".to_owned(),
        "gemini" => format!(
            "{{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"caf\\u00e9\"}}],\"role\":\"model\"}},\"finishReason\":\"STOP\",\"index\":0}}], \"x_far\":{{}},\n\"usageMetadata\":{{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"totalTokenCount\":5}},\"modelVersion\":\"{model}\"}}"
        ),
        "bedrock" => "{\"output\":{\"message\":{\"role\":\"assistant\",\"content\":[{\"text\":\"caf\\u00e9\"}]}}, \"x_far\":null,\n\"stopReason\":\"end_turn\",\"usage\":{\"inputTokens\":3,\"outputTokens\":2,\"totalTokens\":5},\"metrics\":{\"latencyMs\":7}}".to_owned(),
        other => panic!("no whole answer for {other}"),
    }
    .into_bytes()
}

// ---- the AWS event stream framing (bedrock's stream), so its pieces are real frames ----

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320), as the event stream frame carries it.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// One event stream message: `:event-type`, `:content-type` and `:message-type` string headers (type 7),
/// then the JSON payload.
fn event_frame(event: &str, payload: &str) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [
        (":event-type", event),
        (":content-type", "application/json"),
        (":message-type", "event"),
    ] {
        headers.push(u8::try_from(name.len()).expect("a short name"));
        headers.extend_from_slice(name.as_bytes());
        headers.push(7);
        headers.extend_from_slice(
            &u16::try_from(value.len())
                .expect("a short value")
                .to_be_bytes(),
        );
        headers.extend_from_slice(value.as_bytes());
    }
    let total = 12 + headers.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&u32::try_from(total).expect("a small frame").to_be_bytes());
    frame.extend_from_slice(
        &u32::try_from(headers.len())
            .expect("small headers")
            .to_be_bytes(),
    );
    let prelude = crc32(&frame);
    frame.extend_from_slice(&prelude.to_be_bytes());
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload.as_bytes());
    let message = crc32(&frame);
    frame.extend_from_slice(&message.to_be_bytes());
    frame
}

/// The member's streamed answer in `lane`'s own framing, as the pieces core hands the plane. Each SSE
/// stream has one piece boundary inside an event, not only between events.
fn stream_pieces(lane: Lane, model: &str) -> Vec<Vec<u8>> {
    let sse = |events: &[String], split_at: usize| -> Vec<Vec<u8>> {
        let mut pieces: Vec<Vec<u8>> = Vec::new();
        for (i, event) in events.iter().enumerate() {
            if i == split_at {
                let (a, b) = event.as_bytes().split_at(event.len() / 2);
                pieces.push(a.to_vec());
                pieces.push(b.to_vec());
            } else {
                pieces.push(event.as_bytes().to_vec());
            }
        }
        pieces
    };
    match lane.dialect {
        "openai" => sse(
            &[
                format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"Hel\"}},\"finish_reason\":null}}]}}\n\n"),
                format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"lo \\u00e9\"}},\"finish_reason\":null}}]}}\n\n"),
                format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{model}\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n"),
                format!("data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"{model}\",\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}}}\n\n"),
                "data: [DONE]\n\n".to_owned(),
            ],
            1,
        ),
        "anthropic" => sse(
            &[
                format!("event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"{model}\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":3,\"output_tokens\":1}}}}}}\n\n"),
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_owned(),
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\\u00e9\"}}\n\n".to_owned(),
                "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_owned(),
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n".to_owned(),
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_owned(),
            ],
            2,
        ),
        "responses" => sse(
            &[
                format!("event: response.created\ndata: {{\"type\":\"response.created\",\"sequence_number\":0,\"response\":{{\"id\":\"resp_1\",\"object\":\"response\",\"created_at\":1,\"status\":\"in_progress\",\"model\":\"{model}\",\"output\":[]}}}}\n\n"),
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"Hel\\u00e9\"}\n\n".to_owned(),
                format!("event: response.completed\ndata: {{\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{{\"id\":\"resp_1\",\"object\":\"response\",\"created_at\":1,\"status\":\"completed\",\"model\":\"{model}\",\"output\":[{{\"type\":\"message\",\"id\":\"msg_1\",\"status\":\"completed\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"Hel\\u00e9\",\"annotations\":[]}}]}}],\"usage\":{{\"input_tokens\":3,\"output_tokens\":2,\"total_tokens\":5}}}}}}\n\n"),
            ],
            1,
        ),
        "cohere" => sse(
            &[
                "event: message-start\ndata: {\"id\":\"c-1\",\"type\":\"message-start\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[]}}}\n\n".to_owned(),
                "event: content-start\ndata: {\"type\":\"content-start\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"type\":\"text\",\"text\":\"\"}}}}\n\n".to_owned(),
                "event: content-delta\ndata: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"Hel\\u00e9\"}}}}\n\n".to_owned(),
                "event: content-end\ndata: {\"type\":\"content-end\",\"index\":0}\n\n".to_owned(),
                "event: message-end\ndata: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"billed_units\":{\"input_tokens\":3,\"output_tokens\":2},\"tokens\":{\"input_tokens\":3,\"output_tokens\":2}}}}\n\n".to_owned(),
            ],
            2,
        ),
        "gemini" => sse(
            &[
                format!("data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"Hel\"}}],\"role\":\"model\"}},\"index\":0}}],\"usageMetadata\":{{\"promptTokenCount\":3,\"candidatesTokenCount\":1,\"totalTokenCount\":4}},\"modelVersion\":\"{model}\"}}\r\n\r\n"),
                format!("data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"lo \\u00e9\"}}],\"role\":\"model\"}},\"finishReason\":\"STOP\",\"index\":0}}],\"usageMetadata\":{{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"totalTokenCount\":5}},\"modelVersion\":\"{model}\"}}\r\n\r\n"),
            ],
            0,
        ),
        "bedrock" => {
            let frames = [
                event_frame("messageStart", r#"{"role":"assistant"}"#),
                event_frame(
                    "contentBlockDelta",
                    r#"{"contentBlockIndex":0,"delta":{"text":"Hel\u00e9"}}"#,
                ),
                event_frame("contentBlockStop", r#"{"contentBlockIndex":0}"#),
                event_frame("messageStop", r#"{"stopReason":"end_turn"}"#),
                event_frame(
                    "metadata",
                    r#"{"usage":{"inputTokens":3,"outputTokens":2,"totalTokens":5},"metrics":{"latencyMs":7}}"#,
                ),
            ];
            // One boundary inside a frame: the second frame's prelude arrives with the first.
            let mut pieces = Vec::new();
            let mut first = frames[0].clone();
            first.extend_from_slice(&frames[1][..6]);
            pieces.push(first);
            pieces.push(frames[1][6..].to_vec());
            pieces.extend(frames[2..].iter().cloned());
            pieces
        }
        other => panic!("no stream for {other}"),
    }
}

/// The member's head on a success: its content type and [`FAR_HEAD_EXTRA`].
fn far_head(content_type: &'static str) -> Vec<(&'static str, &'static str)> {
    std::iter::once(("content-type", content_type))
        .chain(FAR_HEAD_EXTRA.iter().copied())
        .collect()
}

/// A whole same-protocol call: the member is sent the caller's exact bytes with only the governed head
/// fields changed, and the caller reads the member's exact answer with only the governed fields changed.
#[test]
fn a_same_protocol_call_is_forwarded_byte_for_byte_and_answered_byte_for_byte() {
    let port = port();
    for lane in LANES {
        let member = format!("{}-m", &lane.dialect[..2]);
        let sent = odd_body(lane, &member, "");
        assert!(sent.len() > MIB, "the body carries 1 MiB");
        let head = caller_head(lane);
        let path = path_of(lane.target, &member);
        let mut flight = Flight::open(&port, lane.route, &path, "", &head, &sent);
        assert!(
            flight.told.forward,
            "{}: forwarded, not refused at the door ({:?} {})",
            lane.dialect,
            flight.told.status,
            String::from_utf8_lossy(&flight.told.body)
        );
        let attempt = flight.upstream(&member, &member);
        assert!(
            attempt.attempts.is_empty(),
            "{}: the member is written to, not declined: {:?}",
            lane.dialect,
            attempt.attempts
        );
        let received = attempt.up_body.as_deref().expect("a body");
        assert!(
            received == sent.as_slice(),
            "{}: the member received other bytes than the caller sent ({} vs {} bytes; first difference at {:?})",
            lane.dialect,
            received.len(),
            sent.len(),
            received.iter().zip(&sent).position(|(a, b)| a != b)
        );
        assert_request_head(lane, &attempt);

        let far = whole_answer(lane, &member);
        let opened = flight.head(200, &far_head("application/json"));
        let mut answer = flight.piece(p::P_BODY, &far);
        let last = flight.piece(p::P_END, &[]);
        // A metered whole answer is held until its end, so its usage report (and a failed generation,
        // which another member may still serve) is read before the caller's response begins: the
        // head may come with the END piece, beside the body.
        assert!(
            [&opened, &answer, &last]
                .iter()
                .filter(|told| told.status.is_some())
                .count()
                == 1,
            "{}: the caller's response begins once",
            lane.dialect
        );
        answer.status = answer.status.or(opened.status).or(last.status);
        let mut head_fields = opened.headers;
        head_fields.extend(std::mem::take(&mut answer.headers));
        head_fields.extend(last.headers.iter().cloned());
        answer.headers = head_fields;
        let mut body = opened.body;
        body.extend_from_slice(&answer.body);
        body.extend_from_slice(&last.body);
        assert_eq!(answer.status, Some(200), "{}", lane.dialect);
        assert!(
            body == far,
            "{}: the caller read other bytes than the member answered: {}",
            lane.dialect,
            String::from_utf8_lossy(&body)
        );
        assert_answer_head(lane, &answer);
        flight.end();
    }
}

/// A streamed same-protocol call: the caller's stream request is sent as its own bytes, and every piece
/// the member answers reaches the caller as the same bytes, piece for piece, in order.
#[test]
fn a_same_protocol_stream_reaches_the_caller_piece_for_piece() {
    let port = port();
    for lane in LANES {
        let member = format!("{}-m", &lane.dialect[..2]);
        // The caller asked for usage itself where its dialect asks (openai): nothing is added for metering.
        let stream = match lane.dialect {
            "openai" => r#", "stream" : true, "stream_options":{"include_usage":true}"#,
            "gemini" | "bedrock" => "",
            _ => r#", "stream" : true"#,
        };
        let sent = odd_body(lane, &member, stream);
        let head = caller_head(lane);
        let path = path_of(lane.stream_target, &member);
        let mut flight = Flight::open(&port, lane.route, &path, lane.stream_query, &head, &sent);
        assert!(flight.told.forward, "{}: forwarded", lane.dialect);
        let attempt = flight.upstream(&member, &member);
        assert!(
            attempt.attempts.is_empty(),
            "{}: {:?}",
            lane.dialect,
            attempt.attempts
        );
        assert!(
            attempt.up_body.as_deref() == Some(sent.as_slice()),
            "{}: the member received other bytes than the caller's stream request",
            lane.dialect
        );

        let opened = flight.head(200, &far_head(lane.stream_type));
        let mut read = opened.body.clone();
        assert!(
            opened.body.is_empty(),
            "{}: the head carries no body bytes",
            lane.dialect
        );
        for (i, piece) in stream_pieces(lane, &member).iter().enumerate() {
            let told = flight.piece(p::P_BODY, piece);
            assert!(
                told.attempts.is_empty(),
                "{} piece {i}: {:?}",
                lane.dialect,
                told.attempts
            );
            assert!(
                told.body == *piece,
                "{} piece {i}: the caller read {:?}, the member sent {:?}",
                lane.dialect,
                String::from_utf8_lossy(&told.body),
                String::from_utf8_lossy(piece)
            );
            read.extend_from_slice(&told.body);
        }
        let last = flight.piece(p::P_END, &[]);
        assert!(
            last.body.is_empty(),
            "{}: nothing is written after the member's last piece: {:?}",
            lane.dialect,
            String::from_utf8_lossy(&last.body)
        );
        assert_eq!(
            read,
            stream_pieces(lane, &member).concat(),
            "{}",
            lane.dialect
        );
        flight.end();
    }
}

/// THE CASES THAT REWRITE: a pool entry maps the caller's model name to another `upstream_model`. A
/// body-model protocol has exactly its `model` member's value replaced (a byte splice: every other byte,
/// order and spacing kept); a path-model protocol takes the wire model in its path and its body is the
/// caller's own.
#[test]
fn a_mapped_model_rewrites_only_the_model_member() {
    let port = port();
    for lane in LANES {
        let alias = format!("{}-alias", &lane.dialect[..2]);
        let wire = format!("{}-wire-model", &lane.dialect[..2]);
        let sent = odd_body(lane, &alias, "");
        let head = caller_head(lane);
        let path = path_of(lane.target, &alias);
        let mut flight = Flight::open(&port, lane.route, &path, "", &head, &sent);
        assert!(flight.told.forward, "{}: forwarded", lane.dialect);
        let attempt = flight.upstream(&wire, &alias);
        assert!(
            attempt.attempts.is_empty(),
            "{}: {:?}",
            lane.dialect,
            attempt.attempts
        );
        let received = attempt.up_body.expect("a body");
        if lane.body_model {
            let mut expected_value: Value = serde_json::from_slice(&sent).expect("JSON");
            expected_value["model"] = Value::String(wire.clone());
            let received_value: Value = serde_json::from_slice(&received).expect("JSON");
            assert_eq!(
                received_value, expected_value,
                "{}: the structural diff is the model member only",
                lane.dialect
            );
            let spliced = String::from_utf8(sent.clone())
                .expect("UTF-8")
                .replacen(&format!("\"{alias}\""), &format!("\"{wire}\""), 1)
                .into_bytes();
            assert!(
                received == spliced,
                "{}: only the model value's bytes change",
                lane.dialect
            );
        } else {
            assert!(
                received == sent,
                "{}: a path-model body is the caller's own",
                lane.dialect
            );
            assert!(
                attempt
                    .up_path
                    .as_deref()
                    .is_some_and(|p| p.contains(&wire) && !p.contains(&alias)),
                "{}: the wire model is in the path: {:?}",
                lane.dialect,
                attempt.up_path
            );
        }
        flight.end();
    }
}
