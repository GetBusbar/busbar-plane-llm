// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The llm plane's flows, driven through the SDK's safe test host: the image is admitted and opened by
//! `busbar_plugin_test::suites::harness::Harness` and driven through its `PlanePort` exactly as the kernel's
//! session task drives it (request, `upstream` for the member core chose, FROM_UPSTREAM pieces, FROM_CORE
//! P_EXHAUSTED, `end`, `render`, `probe`). No `unsafe`.
//!
//! What it holds the plane to: a forwarded arrival states the wants core chooses by; an attempt is written
//! for the member's own dialect, wire model and path; the far end's answer reaches the caller in the
//! caller's dialect with its cumulative usage and the request fee; a failure is classified for core's walk
//! (ATTEMPT) and, when the walk ends on it, written; a member the plane will not send to is declined
//! (ATTEMPT(ATT_DECLINE)) and, when no member could carry the request, the caller reads a 400 with exactly
//! one `rejected` `egress.unrepresentable` row naming why: refused-unspent. The shadowed-decision cases are
//! F-RELAY-MODEL (owner ruling Q10, GetBusbar/busbar-plane-llm#8), ported from the deleted door test
//! `relay_shadowed_decision.rs`; the egress cases are ported from `egress_refusal_audit.rs`.

use std::sync::Arc;

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::{encode_catalog, encode_refusal, encode_upstream_head};
use busbar_ports::plane::{route_who, PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::{FactRef, PortError};
use serde_json::Value;

/// `describe::id`: the routes `PlaneReq.route` carries.
mod route {
    pub const MESSAGES: u32 = 1;
    pub const CHAT: u32 = 2;
    pub const RESPONSES: u32 = 3;
    pub const COHERE: u32 = 4;
    pub const GEMINI_BETA: u32 = 5;
    pub const BEDROCK: u32 = 7;
    pub const CATALOG: u32 = 8;
    pub const WEBHOOK: u32 = 11;
    pub const INTERACTIONS: u32 = 12;
    pub const NAMED: u32 = 15;
    pub const ADHOC: u32 = 16;
    pub const COUNT_TOKENS: u32 = 27;
}

const CANONICAL: &[u8] = br#"{"format": 2}"#;

// ---- what the plane told core ----

#[derive(Default)]
struct Told {
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    model: Option<String>,
    stream: bool,
    max_tokens: Option<u64>,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    attempts: Vec<(u32, u32, u64, String)>,
    usage: Vec<(String, u64, u32, u32)>,
    usage_after_end: bool,
    usage_after_body: bool,
    audits: Vec<(u32, String, String)>,
    probe_ok: Option<u64>,
    /// USAGE_UNREAD reasons (INTERFACE-MOVE row 11), in order.
    unread: Vec<u8>,
    /// Every W_PROVIDER word stated (the walk's provider constraint, plane revision 3), in order.
    providers: Vec<String>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Header(name, value) => self.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::Want(code, FactRef::Text(model)) if code == p::W_MEMBER => {
                self.model = Some(model.to_owned());
            }
            PlaneOut::Want(code, FactRef::U(n)) if code == p::W_STREAM => self.stream = n == 1,
            PlaneOut::Want(code, FactRef::Text(word)) if code == p::W_PROVIDER => {
                self.providers.push(word.to_owned());
            }
            PlaneOut::ProjectField("max_tokens", cap) => {
                self.max_tokens = Some(cap.parse().expect("a decimal cap"));
            }
            PlaneOut::Fact(code, FactRef::U(n)) if code == p::F_PROBE_OK => self.probe_ok = Some(n),
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt {
                verdict,
                class,
                retry_after_s,
                reason,
            } => self
                .attempts
                .push((verdict, class, retry_after_s, reason.to_owned())),
            PlaneOut::Usage {
                class,
                amount,
                scale,
                source,
            } => {
                self.usage_after_end |= self.ended;
                self.usage_after_body |= !self.body.is_empty();
                self.usage.push((class.to_owned(), amount, scale, source));
            }
            PlaneOut::Audit {
                verdict,
                action,
                resource,
            } => self
                .audits
                .push((verdict, action.to_owned(), resource.to_owned())),
            PlaneOut::UsageUnread { reason } => self.unread.push(reason),
            _ => {}
        }
    }

    /// The last USAGE stated for `class` (each states the running total and replaces the last).
    fn usage_of(&self, class: &str) -> Option<u64> {
        self.usage
            .iter()
            .rev()
            .find(|(c, ..)| c == class)
            .map(|(_, amount, ..)| *amount)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

// ---- the core this file plays ----

fn port(config: &[u8]) -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("flows: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", config)
        .unwrap_or_else(|error| panic!("flows: open: {error:?}"))
}

const JSON: &[(&str, &str)] = &[("content-type", "application/json")];
const ANTHROPIC_HEAD: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("anthropic-version", "2023-06-01"),
];

fn pairs(head: &[(&'static str, &'static str)]) -> Vec<Pair<'static>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// One request in flight.
struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    told: Told,
}

impl Flight {
    /// One arrival: `body` POSTed (or `method`) to `path` on `route`, with the caller's `head`.
    fn open(
        port: &Arc<dyn PlanePort>,
        route: u32,
        method: &str,
        path: &str,
        head: &[(&'static str, &'static str)],
        body: &[u8],
    ) -> Flight {
        Flight::open_as(port, route, CALLER_HOLDER, method, path, head, body)
    }

    /// One arrival core admitted under the caller class `auth` (`PlaneReq.auth`).
    fn open_as(
        port: &Arc<dyn PlanePort>,
        route: u32,
        auth: u32,
        method: &str,
        path: &str,
        head: &[(&'static str, &'static str)],
        body: &[u8],
    ) -> Flight {
        let heads = pairs(head);
        let req = PlaneIn {
            route,
            flags: 0,
            auth,
            method,
            path,
            query: "",
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work: "",
            ticket_record: &[],
        };
        Self::request(port, &req, body)
    }

    fn request(port: &Arc<dyn PlanePort>, req: &PlaneIn<'_>, body: &[u8]) -> Flight {
        let mut told = Told::default();
        let session = port
            .request(req, body, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("flows: request {}: {}", req.path, why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            told,
        }
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached `upstream` (a member speaking `dialect`, sent `model`, with plane keys `provider`).
    /// Answers what this attempt told core.
    fn upstream(
        &mut self,
        attempt: u32,
        dialect: &str,
        model: &str,
        upstream: &str,
        provider: &str,
    ) -> Told {
        let target = TargetIn {
            attempt,
            flags: 0,
            protocol: dialect,
            member: model,
            base_path: "",
            upstream,
            provider,
            params: &[],
            admission: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("flows: upstream: {}", why(&error)));
        told
    }

    /// The far end's answer on exchange 0: a head with `status` and `head`, `body`, then its end.
    fn feed(&mut self, status: u16, head: &[(&'static str, &'static str)], body: &[u8]) -> Told {
        let mut bytes = Reply::new();
        encode_upstream_head(&mut bytes, status, &pairs(head), None, None).expect("a head fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        for (flags, piece) in [
            (p::P_HEAD, bytes.as_bytes()),
            (p::P_BODY, body),
            (p::P_END, &[][..]),
        ] {
            port.piece(
                self.session(),
                p::FROM_UPSTREAM,
                0,
                flags,
                piece,
                &mut |out| told.take(out),
            )
            .unwrap_or_else(|error| panic!("flows: piece(FROM_UPSTREAM): {}", why(&error)));
        }
        told
    }

    /// Core's walk ended without a member that served: P_EXHAUSTED with core's refusal.
    fn exhausted(&mut self) -> Told {
        let mut refusal = Reply::new();
        encode_refusal(&mut refusal, 503, refused::R_NO_ROUTE, "no member served")
            .expect("a refusal fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.piece(
            self.session(),
            p::FROM_CORE,
            0,
            p::P_EXHAUSTED,
            refusal.as_bytes(),
            &mut |out| told.take(out),
        )
        .unwrap_or_else(|error| panic!("flows: piece(P_EXHAUSTED): {}", why(&error)));
        told
    }

    /// Core ended the request on its own refusal (`status`, `code`, `text`) before any member: P_EXHAUSTED.
    fn refused_by_core(&mut self, status: u16, code: u32, text: &str) -> Told {
        let mut refusal = Reply::new();
        encode_refusal(&mut refusal, status, code, text).expect("a refusal fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.piece(
            self.session(),
            p::FROM_CORE,
            0,
            p::P_EXHAUSTED,
            refusal.as_bytes(),
            &mut |out| told.take(out),
        )
        .unwrap_or_else(|error| panic!("flows: piece(P_EXHAUSTED): {}", why(&error)));
        told
    }

    fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("flows: end: {}", why(&error)));
        told
    }
}

// ---- the relay ----

#[test]
fn null_legacy_chat_cap_preserves_the_route_fact_and_anthropic_limit() {
    let port = port(CANONICAL);
    let heads = pairs(JSON);
    let req = PlaneIn {
        route: route::CHAT,
        flags: p::RQ_PROJECT,
        auth: CALLER_HOLDER,
        method: "POST",
        path: "/v1/chat/completions",
        query: "",
        headers: &heads,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut flight = Flight::request(
        &port, &req,
        br#"{"model":"claude","max_tokens":null,"max_completion_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert_eq!(flight.told.max_tokens, Some(16));
    let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
    let sent: Value =
        serde_json::from_slice(attempt.up_body.as_deref().expect("a body")).expect("JSON");
    assert_eq!(sent["max_tokens"], 16);
}

/// An OpenAI caller served by an Anthropic member: FORWARD names the model, the attempt is the member's
/// own Messages request for its wire model, and the answer reaches the caller as a chat completion with
/// the far end's usage and the request fee.
#[test]
fn a_cross_dialect_request_is_forwarded_written_for_the_member_and_answered_in_the_callers_dialect()
{
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"claude","max_tokens":64,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert!(flight.told.forward, "the arrival is forwarded");
    assert_eq!(flight.told.model.as_deref(), Some("claude"));
    // The cap is no routing want: it is stated only in the hook projection, which this arrival
    // did not ask for.
    assert_eq!(flight.told.max_tokens, None);
    assert!(!flight.told.stream);
    assert!(flight.told.status.is_none(), "nothing answered yet");

    let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(
        attempt
            .up_path
            .as_deref()
            .is_some_and(|path| path.ends_with("/v1/messages")),
        "{:?}",
        attempt.up_path
    );
    let sent: Value =
        serde_json::from_slice(attempt.up_body.as_deref().expect("a body")).expect("JSON");
    assert_eq!(sent["model"], "claude-wire", "the member's wire model");
    assert_eq!(sent["max_tokens"], 64);
    assert_eq!(sent["messages"][0]["role"], "user");

    let answer = flight.feed(
        200,
        JSON,
        br#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-wire",
            "content":[{"type":"text","text":"hi there"}],"stop_reason":"end_turn",
            "stop_sequence":null,"usage":{"input_tokens":7,"output_tokens":3}}"#,
    );
    assert_eq!(answer.status, Some(200));
    assert!(answer.ended);
    let body = answer.json();
    assert_eq!(body["object"], "chat.completion", "{}", answer.text());
    assert_eq!(body["choices"][0]["message"]["content"], "hi there");
    let last = flight.end();
    let mut all = answer;
    all.usage.extend(last.usage);
    assert_eq!(all.usage_of("input"), Some(7));
    assert_eq!(all.usage_of("output"), Some(3));
    assert_eq!(all.usage_of("per_request"), Some(1), "the request fee");
    assert!(all
        .usage
        .iter()
        .all(|(_, _, _, source)| *source == p::SRC_REPORTED));
}

/// A rate-limited far end is classified for core's walk (ATTEMPT RETRY, its class and retry advice), not
/// shown to the caller; when the walk ends on it, the caller reads it in its own dialect.
#[test]
fn a_throttled_member_is_retried_by_core_and_written_when_the_walk_ends_on_it() {
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"claude","messages":[{"role":"user","content":"hi"}]}"#,
    );
    let _ = flight.upstream(0, "anthropic", "", "an", "{}");
    let failed = flight.feed(
        429,
        &[("content-type", "application/json"), ("retry-after", "7")],
        br#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
    );
    assert_eq!(failed.status, None, "the caller reads nothing yet");
    assert_eq!(failed.attempts.len(), 1, "{:?}", failed.attempts);
    let (verdict, class, retry_after, _) = &failed.attempts[0];
    assert_eq!(
        (*verdict, *class, *retry_after),
        (p::ATT_RETRY, p::FC_RATE_LIMIT, 7)
    );
    let last = flight.exhausted();
    assert_eq!(last.status, Some(429));
    assert!(last.ended);
    assert!(last.json()["error"].is_object(), "{}", last.text());
    let end = flight.end();
    assert_eq!(
        end.usage_of("per_request"),
        None,
        "no fee for a failed request"
    );
}

fn flight_after_buffered_failed_generation(port: &Arc<dyn PlanePort>) -> Flight {
    let mut flight = Flight::open(
        port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"gpt","max_tokens":64,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert!(flight.told.forward);
    let attempt = flight.upstream(0, "responses", "gpt-wire", "rs", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert!(attempt.up_body.is_some());
    let failed = flight.feed(
        200,
        JSON,
        br#"{"id":"resp_failed","status":"failed","output":[],
            "error":{"code":"server_error","message":"failed turn"},
            "usage":{"input_tokens":5,"output_tokens":2,"total_tokens":7}}"#,
    );
    assert!(failed.status.is_none() && !failed.ended);
    assert!(failed.usage.is_empty());
    assert_eq!(failed.attempts.len(), 1, "{:?}", failed.attempts);
    let (verdict, class, _, reason) = &failed.attempts[0];
    assert_eq!((*verdict, *class), (p::ATT_RETRY, p::FC_SERVER));
    assert!(reason.contains("upstream-generation-failed"), "{reason}");
    flight
}

#[test]
fn exhaustion_on_a_buffered_failed_generation_reports_its_usage_without_a_fee() {
    let port = port(CANONICAL);
    let mut flight = flight_after_buffered_failed_generation(&port);
    let last = flight.exhausted();
    assert_eq!(last.status, Some(502));
    assert!(last.ended && !last.usage_after_end);
    assert!(last.json()["error"].is_object(), "{}", last.text());
    assert_eq!(last.usage_of("input"), Some(5));
    assert_eq!(last.usage_of("output"), Some(2));
    assert_eq!(last.usage_of("per_request"), None);
    assert!(last
        .usage
        .iter()
        .all(|(_, _, _, source)| *source == p::SRC_REPORTED));
    assert_eq!(flight.end().usage, last.usage);
}

#[test]
fn a_successful_retry_reports_only_its_own_usage_and_fee() {
    let port = port(CANONICAL);
    let mut flight = flight_after_buffered_failed_generation(&port);
    let attempt = flight.upstream(1, "anthropic", "claude-wire", "an", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert!(attempt.up_body.is_some());
    let answer = flight.feed(
        200,
        JSON,
        br#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-wire",
            "content":[{"type":"text","text":"hi there"}],"stop_reason":"end_turn",
            "stop_sequence":null,"usage":{"input_tokens":7,"output_tokens":3}}"#,
    );
    assert_eq!(answer.status, Some(200));
    assert!(answer.ended);
    assert_eq!(answer.usage_of("input"), Some(7));
    assert_eq!(answer.usage_of("output"), Some(3));
    assert_eq!(answer.usage_of("per_request"), Some(1));
    assert_eq!(flight.end().usage, answer.usage);
}

#[test]
fn a_later_retryable_failure_replaces_the_saved_response_and_its_usage() {
    let port = port(CANONICAL);
    for (upstream_status, body, caller_status, input, output) in [
        (
            200,
            br#"{"id":"resp_later","status":"failed","output":[],
                "error":{"code":"server_error","message":"failed turn"},
                "usage":{"input_tokens":11,"output_tokens":4,"total_tokens":15}}"#
                .as_slice(),
            502,
            Some(11),
            Some(4),
        ),
        (
            429,
            br#"{"error":{"code":"rate_limit_exceeded","message":"slow down"}}"#.as_slice(),
            429,
            None,
            None,
        ),
    ] {
        let mut flight = flight_after_buffered_failed_generation(&port);
        let attempt = flight.upstream(1, "responses", "gpt-wire", "rs-later", "{}");
        assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
        assert!(attempt.up_body.is_some());
        let failed = flight.feed(upstream_status, JSON, body);
        assert!(failed.status.is_none() && !failed.ended);
        assert!(failed.usage.is_empty());
        assert_eq!(failed.attempts.len(), 1, "{:?}", failed.attempts);
        assert_eq!(failed.attempts[0].0, p::ATT_RETRY);
        let last = flight.exhausted();
        assert_eq!(last.status, Some(caller_status));
        assert!(last.ended && !last.usage_after_end);
        assert_eq!(last.usage_of("input"), input);
        assert_eq!(last.usage_of("output"), output);
        assert_eq!(last.usage_of("per_request"), None);
        assert_eq!(flight.end().usage, last.usage);
    }
}

/// `POST /v1/messages/count_tokens` (Anthropic conformance): forwarded on the body's model, sent to the
/// Anthropic member's own count path with its wire model, and the provider's count relayed unchanged.
/// Anthropic does not bill a count, so no USAGE is stated (not even the request fee). A member of another
/// dialect is declined, and a walk that ends there reads the Anthropic 400 naming why, audited once.
#[test]
fn a_token_count_is_relayed_unchanged_never_billed_and_refused_where_no_member_counts() {
    const COUNT: &[u8] = br#"{"model":"claude","messages":[{"role":"user","content":"hi"}]}"#;
    let port = port(CANONICAL);
    let open = || {
        Flight::open(
            &port,
            route::COUNT_TOKENS,
            "POST",
            "/v1/messages/count_tokens",
            ANTHROPIC_HEAD,
            COUNT,
        )
    };
    let mut flight = open();
    assert!(
        flight.told.forward,
        "the count is forwarded: {:?} {}",
        flight.told.status,
        flight.told.text()
    );
    assert_eq!(flight.told.model.as_deref(), Some("claude"));
    assert!(!flight.told.stream);

    let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert_eq!(
        attempt.up_path.as_deref(),
        Some("/v1/messages/count_tokens")
    );
    let sent: Value =
        serde_json::from_slice(attempt.up_body.as_deref().expect("a body")).expect("JSON");
    assert_eq!(sent["model"], "claude-wire", "the member's wire model");
    assert!(sent.get("max_tokens").is_none(), "nothing is added");

    let far: &[u8] = br#"{"input_tokens": 12}"#;
    let answer = flight.feed(200, JSON, far);
    assert_eq!(answer.status, Some(200));
    assert!(answer.ended);
    assert_eq!(answer.body, far, "the provider's count, byte for byte");
    let last = flight.end();
    assert!(
        answer.usage.is_empty() && last.usage.is_empty(),
        "a count is never billed: {:?} {:?}",
        answer.usage,
        last.usage
    );

    let mut flight = open();
    let attempt = flight.upstream(0, "openai", "gpt", "oa", "{}");
    assert!(attempt.up_body.is_none() && attempt.up_method.is_none());
    assert_eq!(attempt.attempts.len(), 1, "{:?}", attempt.attempts);
    assert_eq!(
        (attempt.attempts[0].0, attempt.attempts[0].1),
        (p::ATT_DECLINE, p::FC_CLIENT)
    );
    let last = flight.exhausted();
    assert_eq!(last.status, Some(400));
    assert!(last.ended);
    let body = last.json();
    assert_eq!(body["type"], "error", "{}", last.text());
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("no member that counts tokens")),
        "{}",
        last.text()
    );
    assert_eq!(last.audits.len(), 1, "{:?}", last.audits);
    assert_eq!(last.audits[0].0, p::AUDIT_REJECTED);
    assert_eq!(last.audits[0].1, "egress.unrepresentable");
    let end = flight.end();
    assert!(
        last.usage.is_empty() && end.usage.is_empty(),
        "nothing is billed"
    );
}

// ---- F-RELAY-MODEL: a relay never forwards a shadowed decision ----

/// A same-dialect lane: the route and URL its caller posts to, the caller's head, its member (whose wire
/// model is its own name) and the route name core resolves to that member (a pool).
#[derive(Clone, Copy)]
struct Lane {
    dialect: &'static str,
    route: u32,
    target: &'static str,
    head: &'static [(&'static str, &'static str)],
    member: &'static str,
    pool: &'static str,
}

const OPENAI: Lane = Lane {
    dialect: "openai",
    route: route::CHAT,
    target: "/v1/chat/completions",
    head: JSON,
    member: "oa-m",
    pool: "oa-p",
};
const ANTHROPIC: Lane = Lane {
    dialect: "anthropic",
    route: route::MESSAGES,
    target: "/v1/messages",
    head: ANTHROPIC_HEAD,
    member: "an-m",
    pool: "an-p",
};
const RESPONSES: Lane = Lane {
    dialect: "responses",
    route: route::RESPONSES,
    target: "/v1/responses",
    head: JSON,
    member: "rs-m",
    pool: "rs-p",
};
const COHERE: Lane = Lane {
    dialect: "cohere",
    route: route::COHERE,
    target: "/v2/chat",
    head: JSON,
    member: "co-m",
    pool: "co-p",
};
const GEMINI: Lane = Lane {
    dialect: "gemini",
    route: route::GEMINI_BETA,
    target: "/v1beta/models/ge-m:generateContent",
    head: JSON,
    member: "ge-m",
    pool: "ge-m",
};
const BEDROCK: Lane = Lane {
    dialect: "bedrock",
    route: route::BEDROCK,
    target: "/model/br-m/converse",
    head: JSON,
    member: "br-m",
    pool: "br-m",
};

/// The body-model lanes: the body's `model` names the route.
const BODY_MODEL: [Lane; 4] = [OPENAI, ANTHROPIC, RESPONSES, COHERE];

/// The smallest prompt each body-model dialect reads.
fn prompt(lane: Lane) -> &'static str {
    match lane.dialect {
        "anthropic" => r#""max_tokens":16,"messages":[{"role":"user","content":"hi"}]"#,
        "responses" => r#""input":"hi""#,
        _ => r#""messages":[{"role":"user","content":"hi"}]"#,
    }
}

/// `body` arrives on `lane` and core chose the lane's member (its wire model its own name): the plane's
/// arrival, and what its attempt told core.
fn send(port: &Arc<dyn PlanePort>, lane: Lane, body: &str) -> (Flight, Told) {
    let mut flight = Flight::open(
        port,
        lane.route,
        "POST",
        lane.target,
        lane.head,
        body.as_bytes(),
    );
    assert!(
        flight.told.forward,
        "{} {body}: the arrival is forwarded, not refused at the door ({:?} {})",
        lane.dialect,
        flight.told.status,
        flight.told.text()
    );
    let attempt = flight.upstream(0, "", lane.member, lane.member, "{}");
    (flight, attempt)
}

/// The refused-unspent shape: the member declined with nothing for the far end, then (the walk ended)
/// a 400 for the caller and exactly one `rejected` `egress.unrepresentable` row naming the repeated
/// `member` and ending `on <dialect> member <member>`.
fn assert_refused(port: &Arc<dyn PlanePort>, lane: Lane, member: &str, body: &str) {
    let ctx = format!("{} {body}", lane.dialect);
    let (mut flight, attempt) = send(port, lane, body);
    assert!(
        attempt.up_body.is_none() && attempt.up_method.is_none(),
        "a shadowed `{member}` reached the far end: {ctx}"
    );
    assert_eq!(attempt.attempts.len(), 1, "{ctx}");
    assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE, "{ctx}");
    assert_eq!(
        attempt.attempts[0].1,
        p::FC_CLIENT,
        "no failover strike: {ctx}"
    );
    let last = flight.exhausted();
    assert_eq!(last.status, Some(400), "{ctx}");
    assert!(last.ended, "{ctx}");
    assert_eq!(last.audits.len(), 1, "{ctx}: {:?}", last.audits);
    let (verdict, action, resource) = &last.audits[0];
    assert_eq!(*verdict, p::AUDIT_REJECTED, "{ctx}");
    assert_eq!(action, "egress.unrepresentable", "{ctx}");
    assert!(
        resource.contains(&format!("`{member}`")),
        "the row names `{member}`: {ctx}: {resource}"
    );
    assert!(
        resource.ends_with(&format!(" on {} member {}", lane.dialect, lane.member)),
        "{ctx}: {resource}"
    );
    assert!(
        !last.text().contains(lane.member),
        "the member is named only in the audit row: {ctx}"
    );
    let end = flight.end();
    assert_eq!(
        end.usage_of("per_request"),
        None,
        "nothing is billed: {ctx}"
    );
}

/// The forwarded shape: the request goes to the far end, no refusal row.
fn assert_forwarded(port: &Arc<dyn PlanePort>, lane: Lane, body: &str) {
    let (flight, attempt) = send(port, lane, body);
    assert!(
        attempt.up_body.is_some() && attempt.attempts.is_empty(),
        "{} {body}: {:?}",
        lane.dialect,
        attempt.attempts
    );
    assert!(
        attempt.audits.iter().all(|a| a.0 != p::AUDIT_REJECTED),
        "{} {body}",
        lane.dialect
    );
    let _ = flight.end();
}

/// `{"model":"dear","model":"<member>"}` is decided on `<member>` (busbar reads the last); a first-wins far
/// end would serve `dear`. Every body-model dialect; the escaped twin `model` too; reached directly (no
/// splice) and through the pool (the splice path).
#[test]
fn relay_never_forwards_a_shadowed_model() {
    let port = port(CANONICAL);
    for lane in BODY_MODEL {
        let p = prompt(lane);
        for body in [
            format!(
                r#"{{"model":"the-dearest-model","model":"{}",{p}}}"#,
                lane.member
            ),
            format!(
                r#"{{"mod\u0065l":"the-dearest-model","model":"{}",{p}}}"#,
                lane.member
            ),
            format!(
                r#"{{"model":"{}",{p},"model":"{}"}}"#,
                lane.member, lane.member
            ),
            format!(
                r#"{{"model":"the-dearest-model",{p},"model":"{}"}}"#,
                lane.pool
            ),
        ] {
            assert_refused(&port, lane, "model", &body);
        }
    }
}

/// A repeated `stream`: busbar frames, taps and bills by the last; a first-wins far end answers in the
/// other mode. Every body-model dialect, both paths.
#[test]
fn relay_never_forwards_a_shadowed_stream() {
    let port = port(CANONICAL);
    for lane in BODY_MODEL {
        let p = prompt(lane);
        for route in [lane.member, lane.pool] {
            for body in [
                format!(r#"{{"model":"{route}","stream":true,{p},"stream":false}}"#),
                format!(r#"{{"stream":false,"model":"{route}",{p},"stream":true}}"#),
            ] {
                assert_refused(&port, lane, "stream", &body);
            }
        }
    }
}

/// A repeated output cap: busbar budgets by the last; a first-wins far end generates up to the first.
/// Each dialect's own cap, repeated inside its object or as the whole object.
#[test]
fn relay_never_forwards_a_shadowed_max_tokens() {
    let port = port(CANONICAL);
    let msgs = r#""messages":[{"role":"user","content":"hi"}]"#;
    let cases: Vec<(Lane, &str, String)> = vec![
        (
            OPENAI,
            "max_tokens",
            format!(r#"{{"model":"oa-m","max_tokens":100000,{msgs},"max_tokens":16}}"#),
        ),
        (
            OPENAI,
            "max_completion_tokens",
            format!(
                r#"{{"model":"oa-p","max_completion_tokens":100000,{msgs},"max_completion_tokens":16}}"#
            ),
        ),
        (
            ANTHROPIC,
            "max_tokens",
            format!(r#"{{"model":"an-m","max_tokens":100000,{msgs},"max_tokens":16}}"#),
        ),
        (
            ANTHROPIC,
            "max_tokens",
            format!(r#"{{"model":"an-p","max_tokens":100000,{msgs},"max_tokens":16}}"#),
        ),
        (
            RESPONSES,
            "max_output_tokens",
            r#"{"model":"rs-m","max_output_tokens":100000,"input":"hi","max_output_tokens":16}"#
                .to_string(),
        ),
        (
            RESPONSES,
            "max_output_tokens",
            r#"{"model":"rs-p","max_output_tokens":100000,"input":"hi","max_output_tokens":16}"#
                .to_string(),
        ),
        (
            COHERE,
            "max_tokens",
            format!(r#"{{"model":"co-m","max_tokens":100000,{msgs},"max_tokens":16}}"#),
        ),
        (
            GEMINI,
            "generationConfig.maxOutputTokens",
            r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],
                "generationConfig":{"maxOutputTokens":100000,"maxOutputTokens":16}}"#
                .to_string(),
        ),
        (
            GEMINI,
            "generationConfig",
            r#"{"generationConfig":{"maxOutputTokens":100000},
                "contents":[{"role":"user","parts":[{"text":"hi"}]}],
                "generationConfig":{"maxOutputTokens":16}}"#
                .to_string(),
        ),
        (
            BEDROCK,
            "inferenceConfig.maxTokens",
            r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}],
                "inferenceConfig":{"maxTokens":100000,"maxTokens":16}}"#
                .to_string(),
        ),
        (
            BEDROCK,
            "inferenceConfig",
            r#"{"inferenceConfig":{"maxTokens":100000},
                "messages":[{"role":"user","content":[{"text":"hi"}]}],
                "inferenceConfig":{"maxTokens":16}}"#
                .to_string(),
        ),
    ];
    for (lane, member, body) in cases {
        assert_refused(&port, lane, member, &body);
    }
}

/// Every other member busbar decides on: the usage opt-in it meters by, the end user it limits by, the
/// affinity key and prompt the hooks screen and estimate, and the lane-pinned cache controls.
#[test]
fn relay_never_forwards_a_shadowed_decision_member() {
    let port = port(CANONICAL);
    let msgs = r#""messages":[{"role":"user","content":"hi"}]"#;
    let gem = r#""contents":[{"role":"user","parts":[{"text":"hi"}]}]"#;
    let cases: Vec<(Lane, &str, String)> = vec![
        (
            OPENAI,
            "stream_options",
            format!(
                r#"{{"model":"oa-m","stream":true,"stream_options":{{"include_usage":false}},{msgs},"stream_options":{{"include_usage":true}}}}"#
            ),
        ),
        (
            OPENAI,
            "stream_options.include_usage",
            format!(
                r#"{{"model":"oa-m","stream":true,"stream_options":{{"include_usage":false,"include_usage":true}},{msgs}}}"#
            ),
        ),
        (
            OPENAI,
            "user",
            format!(r#"{{"model":"oa-m","user":"mallory",{msgs},"user":"alice"}}"#),
        ),
        (
            OPENAI,
            "messages",
            format!(
                r#"{{"model":"oa-p","messages":[{{"role":"user","content":"screened out"}}],{msgs}}}"#
            ),
        ),
        (
            OPENAI,
            "tools",
            format!(
                r#"{{"model":"oa-m","tools":[{{"type":"function","function":{{"name":"f"}}}}],{msgs},"tools":[]}}"#
            ),
        ),
        (
            ANTHROPIC,
            "system",
            format!(r#"{{"model":"an-m","max_tokens":16,"system":"a","system":"b",{msgs}}}"#),
        ),
        (
            ANTHROPIC,
            "metadata",
            format!(
                r#"{{"model":"an-m","max_tokens":16,"metadata":{{"user_id":"mallory"}},{msgs},"metadata":{{"user_id":"alice"}}}}"#
            ),
        ),
        (
            ANTHROPIC,
            "metadata.user_id",
            format!(
                r#"{{"model":"an-m","max_tokens":16,"metadata":{{"user_id":"mallory","user_id":"alice"}},{msgs}}}"#
            ),
        ),
        (
            RESPONSES,
            "input",
            r#"{"model":"rs-m","input":"screened out","input":"hi"}"#.to_string(),
        ),
        (
            RESPONSES,
            "instructions",
            r#"{"model":"rs-m","instructions":"a","input":"hi","instructions":"b"}"#.to_string(),
        ),
        (
            RESPONSES,
            "prompt_cache_retention",
            r#"{"model":"rs-m","input":"hi","prompt_cache_retention":"24h","prompt_cache_retention":"in_memory"}"#
                .to_string(),
        ),
        (
            COHERE,
            "messages",
            format!(
                r#"{{"model":"co-m","messages":[{{"role":"user","content":"screened out"}}],{msgs}}}"#
            ),
        ),
        (
            GEMINI,
            "contents",
            format!(r#"{{"contents":[{{"role":"user","parts":[{{"text":"screened out"}}]}}],{gem}}}"#),
        ),
        (
            GEMINI,
            "systemInstruction",
            format!(
                r#"{{"systemInstruction":{{"parts":[{{"text":"a"}}]}},{gem},"systemInstruction":{{"parts":[{{"text":"b"}}]}}}}"#
            ),
        ),
        (
            BEDROCK,
            "system",
            r#"{"system":[{"text":"a"}],"messages":[{"role":"user","content":[{"text":"hi"}]}],"system":[{"text":"b"}]}"#
                .to_string(),
        ),
    ];
    for (lane, member, body) in cases {
        assert_refused(&port, lane, member, &body);
    }
}

/// Guard: a body that repeats nothing busbar decides on still goes to the far end on every lane, on both
/// paths (a nested `model` is not the route); a repeated member busbar never reads (`temperature`) is the
/// far end's to judge on a lane that does not refuse every repeat.
#[test]
fn relay_still_forwards_a_body_with_no_shadowed_decision() {
    let port = port(CANONICAL);
    for lane in BODY_MODEL {
        let p = prompt(lane);
        for route in [lane.member, lane.pool] {
            let body = format!(
                r#"{{"model":"{route}","stream":false,{p},"metadata":{{"user_id":"alice"}},"zz":{{"model":"inner"}}}}"#
            );
            assert_forwarded(&port, lane, &body);
        }
    }
    for (lane, body) in [
        (
            GEMINI,
            r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":16}}"#,
        ),
        (
            BEDROCK,
            r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}],"inferenceConfig":{"maxTokens":16}}"#,
        ),
        (
            OPENAI,
            r#"{"model":"oa-m","temperature":0.1,"messages":[{"role":"user","content":"hi"}],"temperature":0.2}"#,
        ),
    ] {
        assert_forwarded(&port, lane, body);
    }
}

// ---- egress refusals: a member that cannot carry the request is declined, refused-unspent ----

const NON_NATIVE: &str = "JSON output mode is not supported on this Anthropic lane";
const SCHEMA_LESS: &str = "JSON output mode without a schema is not supported on Anthropic";
/// A member whose provider entry declares native structured outputs.
const NATIVE_KEYS: &str = r#"{"native_structured_output": true}"#;

/// One egress case: the caller's arrival, the member core chose (its dialect, name, plane keys), and the
/// reason and row suffix the refusal must carry; `kind` is how the caller's dialect spells the
/// invalid-request kind.
struct Egress {
    route: u32,
    path: &'static str,
    body: &'static str,
    dialect: &'static str,
    member: &'static str,
    keys: &'static str,
    reason: &'static str,
    on: &'static str,
    kind: &'static str,
}

fn assert_declined_and_refused(port: &Arc<dyn PlanePort>, case: &Egress) -> Told {
    let head = if case.path == "/v1/messages" {
        ANTHROPIC_HEAD
    } else {
        JSON
    };
    let mut flight = Flight::open(
        port,
        case.route,
        "POST",
        case.path,
        head,
        case.body.as_bytes(),
    );
    assert!(
        flight.told.forward,
        "{}: {}",
        case.reason,
        flight.told.text()
    );
    let attempt = flight.upstream(0, case.dialect, "", case.member, case.keys);
    assert!(attempt.up_body.is_none(), "{}: sent", case.reason);
    assert_eq!(attempt.attempts.len(), 1, "{}", case.reason);
    assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE, "{}", case.reason);
    assert_ne!(attempt.attempts[0].0, p::ATT_RETRY);
    let last = flight.exhausted();
    assert_eq!(last.status, Some(400), "{}", case.reason);
    assert!(
        last.text().contains(case.kind),
        "{}: {}",
        case.reason,
        last.text()
    );
    assert_eq!(last.audits.len(), 1, "{}: {:?}", case.reason, last.audits);
    let (verdict, action, resource) = &last.audits[0];
    assert_eq!(*verdict, p::AUDIT_REJECTED);
    assert_eq!(action, "egress.unrepresentable");
    assert!(resource.contains(case.reason), "{resource}");
    assert!(resource.ends_with(case.on), "{resource}");
    assert!(
        !last.text().contains("member"),
        "the member is named only in the audit row: {}",
        last.text()
    );
    let _ = flight.end();
    last
}

#[test]
fn a_request_no_member_can_carry_is_refused_unspent_and_audited_with_its_reason() {
    let port = port(CANONICAL);
    let cases = [
        // A JSON-schema output mode onto a lane without native structured outputs.
        Egress {
            route: route::CHAT,
            path: "/v1/chat/completions",
            body: r#"{"model":"p","messages":[{"role":"user","content":"hi"}],
                "response_format":{"type":"json_schema","json_schema":{"name":"o","schema":{"type":"object"}}}}"#,
            dialect: "anthropic",
            member: "plain-m",
            keys: "{}",
            reason: NON_NATIVE,
            on: "on anthropic member plain-m",
            kind: "invalid_request",
        },
        // `json_object` has no Anthropic form: refused on the non-native AND the native lane.
        Egress {
            route: route::CHAT,
            path: "/v1/chat/completions",
            body: r#"{"model":"p","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_object"}}"#,
            dialect: "anthropic",
            member: "plain-m",
            keys: "{}",
            reason: NON_NATIVE,
            on: "on anthropic member plain-m",
            kind: "invalid_request",
        },
        Egress {
            route: route::CHAT,
            path: "/v1/chat/completions",
            body: r#"{"model":"p","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_object"}}"#,
            dialect: "anthropic",
            member: "native-m",
            keys: NATIVE_KEYS,
            reason: SCHEMA_LESS,
            on: "on anthropic member native-m",
            kind: "invalid_request",
        },
        // Every ingress JSON mode reaches the same rule.
        Egress {
            route: route::GEMINI_BETA,
            path: "/v1beta/models/p:generateContent",
            body: r#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],
                "generationConfig":{"responseMimeType":"application/json"}}"#,
            dialect: "anthropic",
            member: "native-m",
            keys: NATIVE_KEYS,
            reason: SCHEMA_LESS,
            on: "on anthropic member native-m",
            kind: "INVALID_ARGUMENT",
        },
        Egress {
            route: route::RESPONSES,
            path: "/v1/responses",
            body: r#"{"model":"p","input":"hi","text":{"format":{"type":"json_object"}}}"#,
            dialect: "anthropic",
            member: "native-m",
            keys: NATIVE_KEYS,
            reason: SCHEMA_LESS,
            on: "on anthropic member native-m",
            kind: "invalid_request",
        },
        // Another class through the same path, with its own reason.
        Egress {
            route: route::CHAT,
            path: "/v1/chat/completions",
            body: r#"{"model":"p","messages":[{"role":"user","content":"hi"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function",
                 "function":{"name":"f","arguments":"[1,2]"}}]},
                {"role":"tool","tool_call_id":"c1","content":"ok"}]}"#,
            dialect: "anthropic",
            member: "plain-m",
            keys: "{}",
            reason: "Anthropic tool input must be a JSON object",
            on: "on anthropic member plain-m",
            kind: "invalid_request",
        },
        // Prompt-cache controls, across dialects and within one. Across dialects a control drops with
        // a warn, except an opt-out whose drop would bill what the request declined.
        Egress {
            route: route::RESPONSES,
            path: "/v1/responses",
            body: r#"{"model":"p","input":"hi","prompt_cache_options":{"prewarm":true}}"#,
            dialect: "anthropic",
            member: "plain-m",
            keys: "{}",
            reason: "prompt_cache_options.prewarm cannot cross protocol dialects: the far end would generate and bill output the request opted out of",
            on: "on anthropic member plain-m",
            kind: "invalid_request",
        },
        Egress {
            route: route::RESPONSES,
            path: "/v1/responses",
            body: r#"{"model":"r","input":"hi","prompt_cache_retention":"1h"}"#,
            dialect: "responses",
            member: "resp-m",
            keys: "{}",
            reason: "prompt_cache_retention must be in_memory or 24h",
            on: "on responses member resp-m",
            kind: "invalid_request",
        },
        // The Anthropic-lane duplicate-key refusal of a relayed body (a member busbar does not decide on).
        Egress {
            route: route::MESSAGES,
            path: "/v1/messages",
            body: r#"{"model":"p","max_tokens":16,"temperature":0.1,"temperature":0.2,"messages":[{"role":"user","content":"hi"}]}"#,
            dialect: "",
            member: "plain-m",
            keys: "{}",
            reason: "ambiguous or malformed request JSON",
            on: "ambiguous or malformed request JSON on anthropic member plain-m",
            kind: "invalid_request",
        },
    ];
    for (index, case) in cases.iter().enumerate() {
        let last = assert_declined_and_refused(&port, case);
        if index == 0 {
            assert!(
                last.text().contains("native_structured_output"),
                "{}",
                last.text()
            );
            assert!(last.text().contains("JSON output mode"), "{}", last.text());
        }
    }
}

#[test]
fn a_small_chat_output_cap_declines_responses_and_reaches_a_capable_member() {
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"p","messages":[{"role":"user","content":"hi"}],"max_completion_tokens":5}"#,
    );
    let declined = flight.upstream(0, "responses", "gpt-wire", "rs", "{}");
    assert_eq!(declined.attempts.len(), 1);
    assert_eq!(declined.attempts[0].0, p::ATT_DECLINE);
    assert!(declined.up_body.is_none());
    assert!(declined.usage.is_empty());
    let served = flight.upstream(1, "openai", "gpt-wire", "oa", "{}");
    assert!(served.attempts.is_empty());
    let sent: serde_json::Value =
        serde_json::from_slice(served.up_body.as_deref().expect("fallback sends")).unwrap();
    assert_eq!(sent["max_completion_tokens"], 5);
    let _ = flight.end();
}

/// MIN-3: a declined member is not one the plane will send to, so core's walk goes on to the next; the
/// native member carries the schema (1.5.5 ended the walk on the first; NO-BACKPORT).
#[test]
fn a_declined_member_leaves_the_walk_to_a_member_that_can_carry_the_request() {
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"p","messages":[{"role":"user","content":"hi"}],
            "response_format":{"type":"json_schema","json_schema":{"name":"o","schema":{"type":"object"}}}}"#,
    );
    let declined = flight.upstream(0, "anthropic", "", "plain-m", "{}");
    assert_eq!(declined.attempts.len(), 1);
    assert_eq!(declined.attempts[0].0, p::ATT_DECLINE);
    assert!(declined.up_body.is_none());
    let served = flight.upstream(1, "anthropic", "", "native-m", NATIVE_KEYS);
    assert!(served.attempts.is_empty(), "{:?}", served.attempts);
    assert!(
        served.up_body.is_some(),
        "the native member is sent the request"
    );
    assert!(served.audits.iter().all(|a| a.0 != p::AUDIT_REJECTED));
    let _ = flight.end();
}

// ---- local answers, renders and probes ----

#[test]
fn an_arrival_the_plane_cannot_read_is_answered_locally_in_the_callers_dialect() {
    let port = port(CANONICAL);
    let flight = Flight::open(
        &port,
        route::MESSAGES,
        "POST",
        "/v1/messages",
        ANTHROPIC_HEAD,
        b"{not json",
    );
    assert!(!flight.told.forward);
    assert_eq!(flight.told.status, Some(400));
    assert!(flight.told.ended);
    assert_eq!(
        flight.told.json()["type"],
        "error",
        "{}",
        flight.told.text()
    );
    let _ = flight.end();
}

/// One native model opted in (`gemini-pinned`).
const NATIVE: &[u8] = br#"{"format": 2, "interactions": {"models": {"gemini-pinned": {"account_namespace": "acct", "pricing_modes": ["standard"]}}}}"#;

#[test]
fn interactions_create_projects_the_native_prompt_only_when_requested() {
    use busbar_plugin_abi::fail::fact;
    let port = port(NATIVE);
    let heads = pairs(JSON);
    let body = br#"{"model":"gemini-pinned","input":"h\u00e9","system_instruction":"go","stream":true,"generation_config":{"max_output_tokens":17}}"#;
    let continuation = br#"{"model":"gemini-pinned","input":"h\u00e9","system_instruction":"go","stream":true,"previous_interaction_id":"prior","generation_config":{"max_output_tokens":17}}"#;
    for (flags, body, complete) in [
        (p::RQ_PROJECT, body.as_slice(), 1),
        (p::RQ_PROJECT, continuation.as_slice(), 0),
        (0, body.as_slice(), 1),
    ] {
        let req = PlaneIn {
            route: route::INTERACTIONS,
            flags,
            auth: CALLER_HOLDER,
            method: "POST",
            path: "/v1beta/interactions",
            query: "",
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work: "",
            ticket_record: &[],
        };
        let mut facts = std::collections::BTreeMap::new();
        let mut model = None;
        let mut fields = std::collections::BTreeMap::new();
        let mut conversation = None;
        let session = port
            .request(&req, body, &mut |out| match out {
                PlaneOut::Fact(key, FactRef::U(n)) => {
                    facts.insert(key, n);
                }
                PlaneOut::Fact(fact::PJ_MEMBER, FactRef::Text(s)) => model = Some(s.to_owned()),
                PlaneOut::ProjectField(name, value) => {
                    fields.insert(name.to_owned(), value.to_owned());
                }
                PlaneOut::Conversation(bytes) => {
                    conversation = Some(serde_json::from_slice::<Value>(bytes).unwrap())
                }
                _ => {}
            })
            .unwrap();
        port.end(session, &mut |_| {}).unwrap();
        if flags == 0 {
            assert!(
                facts.is_empty() && fields.is_empty() && model.is_none() && conversation.is_none()
            );
        } else {
            assert_eq!(model.as_deref(), Some("gemini-pinned"));
            assert_eq!(facts[&fact::PJ_TOTAL_CHARS], 4);
            assert_eq!(facts[&fact::PJ_SYSTEM_CHARS], 2);
            assert_eq!(facts[&fact::PJ_MESSAGE_COUNT], 1);
            assert_eq!(fields["tool_count"], "0");
            assert_eq!(facts[&fact::PJ_STREAM], 1);
            assert_eq!(fields["max_tokens"], "17");
            assert_eq!(facts[&fact::PJ_TEXT_COMPLETE], complete);
            assert_eq!(
                conversation.unwrap(),
                serde_json::json!({
                    "system": "go", "messages": [{"role":"user","content":"hé"}]
                })
            );
        }
    }
}

/// A native Interactions create names its model to core before the plane judges anything else in the
/// body: FORWARD with W_MEMBER is all the request turn states. A model core does not grant ends on
/// core's refusal and the plane states nothing more; a member core admits is declined unsent and the
/// caller then reads the plane's own 400. A body whose model cannot be read is the one refusal that
/// comes first. Native Interactions stay refused until a model is opted in (the first case).
#[test]
fn interactions_names_the_model_before_judging_the_body() {
    let cases: [(&[u8], &[u8], &str); 5] = [
        (
            CANONICAL,
            br#"{"model":"gemini-2.5-pro","input":"hi"}"#,
            "native interactions are not enabled",
        ),
        (
            NATIVE,
            br#"{"model":"gemini-2.5-pro","input":"hi"}"#,
            "native model is not enabled",
        ),
        (
            NATIVE,
            br#"{"model":"gemini-pinned","input":"hi","store":false}"#,
            "observation accounting requires stored execution",
        ),
        (
            NATIVE,
            br#"{"model":"gemini-pinned","input":"hi","agent":"deep-research"}"#,
            "unsupported agent or continuation-token variant",
        ),
        (
            NATIVE,
            br#"{"model":"gemini-pinned","input":"hi","tools":[]}"#,
            "unsupported native tool, modality or request field",
        ),
    ];
    for (config, body, why) in cases {
        let port = port(config);
        let model = serde_json::from_slice::<Value>(body).expect("the case is JSON")["model"]
            .as_str()
            .expect("the case names a model")
            .to_owned();
        let open = || {
            Flight::open(
                &port,
                route::INTERACTIONS,
                "POST",
                "/v1beta/interactions",
                JSON,
                body,
            )
        };

        // Core does not grant the model: its refusal is the caller's answer, nothing more is stated.
        let mut flight = open();
        assert!(
            flight.told.forward,
            "{why}: the model is named before the body is judged: {:?} {}",
            flight.told.status,
            flight.told.text()
        );
        assert_eq!(flight.told.model.as_deref(), Some(model.as_str()), "{why}");
        assert!(
            flight.told.status.is_none()
                && flight.told.body.is_empty()
                && !flight.told.ended
                && flight.told.attempts.is_empty()
                && flight.told.audits.is_empty(),
            "{why}: nothing is answered before core judged the model: {}",
            flight.told.text()
        );
        let denied = flight.refused_by_core(403, refused::R_DENIED, "the key is not granted");
        assert_eq!(denied.status, Some(403), "{why}: {}", denied.text());
        assert!(!denied.text().contains(why), "{why}: {}", denied.text());
        assert!(
            !denied.forward
                && denied.model.is_none()
                && denied.attempts.is_empty()
                && denied.up_body.is_none()
                && denied.usage.is_empty()
                && denied.audits.is_empty(),
            "{why}: the plane stated more after core refused"
        );
        let _ = flight.end();

        // Core admits the model: the member is declined unsent and the caller reads the plane's 400.
        let mut flight = open();
        let attempt = flight.upstream(0, "gemini", "", "gemini-member", "{}");
        assert!(attempt.up_body.is_none(), "{why}: sent");
        assert_eq!(attempt.attempts.len(), 1, "{why}");
        assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE, "{why}");
        assert_eq!(attempt.attempts[0].1, p::FC_CLIENT, "{why}");
        let last = flight.exhausted();
        assert_eq!(last.status, Some(400), "{why}: {}", last.text());
        assert!(last.text().contains(why), "{why}: {}", last.text());
        let _ = flight.end();
    }

    // A body whose model cannot be read is refused before core is told anything.
    for body in [&b"{not json"[..], br#"{"input":"hi"}"#] {
        let port = port(NATIVE);
        let flight = Flight::open(
            &port,
            route::INTERACTIONS,
            "POST",
            "/v1beta/interactions",
            JSON,
            body,
        );
        assert!(!flight.told.forward, "{}", flight.told.text());
        assert!(flight.told.model.is_none());
        assert_eq!(flight.told.status, Some(400), "{}", flight.told.text());
        let _ = flight.end();
    }
}

#[test]
fn the_openai_webhook_receiver_serves_nothing_until_switched_on_and_refuses_what_does_not_read() {
    let off = port(CANONICAL);
    let flight = Flight::open_as(
        &off,
        route::WEBHOOK,
        route_who::SIGNED_INGRESS,
        "POST",
        "/v1/llm/webhooks/openai",
        JSON,
        b"{}",
    );
    assert_eq!(flight.told.status, Some(404));
    let _ = flight.end();
    let on = port(br#"{"format": 2, "webhooks": {"openai_responses": true}}"#);
    let flight = Flight::open_as(
        &on,
        route::WEBHOOK,
        route_who::SIGNED_INGRESS,
        "POST",
        "/v1/llm/webhooks/openai",
        JSON,
        b"{}",
    );
    assert_eq!(flight.told.status, Some(400), "{}", flight.told.text());
    let _ = flight.end();
}

/// SIGNED INGRESS (COMPLIANCE L3): OpenAI signs each delivery per Standard Webhooks (webhook-id,
/// webhook-timestamp, webhook-signature over id.timestamp.body); core verifies that signature over the
/// exact body and claims the webhook-id against replay before the plane sees a byte. The plane serves
/// a delivery only when core says it admitted this request as a signed sender (CALLER_SIGNED).
/// These flows drive the host plane port, so `PlaneIn.auth` is core's own admission class
/// (`busbar_ports::plane::route_who`); the loader hands the plane the caller class (`PlaneReq.auth`,
/// CALLER_*), SIGNED_INGRESS as CALLER_SIGNED (engine 37431ef0ba, ruling RED-FIRST-E01-P2-ROUTES).
const DELIVERY: &[u8] =
    br#"{"id":"evt_1","type":"response.completed","created_at":1719000000,"data":{"id":"resp_abc"}}"#;

#[test]
fn an_openai_webhook_delivery_core_verified_as_signed_is_acknowledged() {
    let on = port(br#"{"format": 2, "webhooks": {"openai_responses": true}}"#);
    let incomplete: &[u8] = br#"{"id":"evt_2","object":"event","type":"response.incomplete","created_at":1719000001,"data":{"id":"resp_abc"}}"#;
    for (delivery, kind) in [
        (DELIVERY, "response.completed"),
        (incomplete, "response.incomplete"),
    ] {
        let flight = Flight::open_as(
            &on,
            route::WEBHOOK,
            route_who::SIGNED_INGRESS,
            "POST",
            "/v1/llm/webhooks/openai",
            JSON,
            delivery,
        );
        assert_eq!(flight.told.status, Some(200), "{}", flight.told.text());
        assert!(!flight.told.forward, "a delivery is answered here");
        assert_eq!(
            flight.told.text(),
            format!(r#"{{"received":true,"response_id":"resp_abc","type":"{kind}"}}"#)
        );
        let _ = flight.end();
    }
}

#[test]
fn an_openai_webhook_delivery_core_did_not_verify_as_signed_is_refused_401_and_never_acknowledged()
{
    let on = port(br#"{"format": 2, "webhooks": {"openai_responses": true}}"#);
    for auth in [
        // Every admission core runs a request under but a signed sender: the plane is told nobody (0),
        // CALLER_HOLDER (principal, ticket, operator), CALLER_ANYONE (optional) or CALLER_PUBLIC
        // (public), so every caller class the plane can be told but CALLER_SIGNED is refused.
        0,
        route_who::PRINCIPAL,
        route_who::OPTIONAL,
        route_who::PUBLIC,
        route_who::TICKET,
        route_who::OPERATOR,
        route_who::PRINCIPAL | route_who::TICKET,
        route_who::PRINCIPAL | route_who::OPERATOR,
        // The plane's own class number stated where core's admission belongs is no signature.
        p::CALLER_SIGNED,
        CALLER_HOLDER | p::CALLER_SIGNED,
    ] {
        let flight = Flight::open_as(
            &on,
            route::WEBHOOK,
            auth,
            "POST",
            "/v1/llm/webhooks/openai",
            JSON,
            DELIVERY,
        );
        assert_eq!(
            flight.told.status,
            Some(401),
            "auth {auth}: {}",
            flight.told.text()
        );
        assert!(!flight.told.forward, "auth {auth}");
        assert!(
            !flight.told.text().contains("received"),
            "auth {auth}: an unverified delivery is never acknowledged: {}",
            flight.told.text()
        );
        let _ = flight.end();
    }
}

fn render(port: &Arc<dyn PlanePort>, path: &str, what: u32, arg: &[u8]) -> Told {
    let heads = pairs(JSON);
    let req = PlaneIn {
        route: route::CATALOG,
        flags: 0,
        auth: CALLER_HOLDER,
        method: "GET",
        path,
        query: "",
        headers: &heads,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut told = Told::default();
    port.render(&req, what, arg, &mut |out| told.take(out))
        .unwrap_or_else(|error| panic!("flows: render: {}", why(&error)));
    told
}

/// Core's refusal renders in the dialect the path names, with that dialect's vendor status for an
/// unauthenticated call; the catalog renders the names core shows the caller.
#[test]
fn core_refusals_and_the_catalog_render_in_the_callers_dialect() {
    let port = port(CANONICAL);
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        401,
        refused::R_AUTH_REQUIRED,
        "unauthenticated",
    )
    .expect("a refusal fits");
    let gemini = render(
        &port,
        "/v1beta/models/m:generateContent",
        p::RENDER_REFUSAL,
        refusal.as_bytes(),
    );
    assert_eq!(
        gemini.status,
        Some(400),
        "gemini answers an unauthenticated call 400"
    );
    assert_eq!(gemini.json()["error"]["status"], "INVALID_ARGUMENT");
    let openai = render(
        &port,
        "/v1/chat/completions",
        p::RENDER_REFUSAL,
        refusal.as_bytes(),
    );
    assert_eq!(openai.status, Some(401));
    assert!(openai.ended);

    let mut names = Reply::new();
    encode_catalog(&mut names, &["model-b", "model-a"]).expect("a catalog fits");
    let listing = render(&port, "/v1/models", p::RENDER_CATALOG, names.as_bytes());
    assert_eq!(listing.status, Some(200));
    let body = listing.json();
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, ["model-b", "model-a"], "in the order core handed them");
}

/// A health probe writes the member dialect's minimal request; `end` states whether it answered 2xx.
#[test]
fn a_probe_states_whether_the_member_answered() {
    let port = port(CANONICAL);
    for (dialect, path, status, ok) in [
        ("openai", "/v1/chat/completions", 200, 1),
        ("openai", "/v1/chat/completions", 500, 0),
        ("responses", "/v1/responses", 200, 1),
    ] {
        let target = TargetIn {
            attempt: 0,
            flags: 0,
            protocol: dialect,
            member: "gpt-4o",
            base_path: "",
            upstream: "oa",
            provider: "{}",
            params: &[],
            admission: &[],
        };
        let mut told = Told::default();
        let mut session = port
            .probe(&target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("flows: probe: {}", why(&error)));
        assert_eq!(told.up_method.as_deref(), Some("POST"));
        assert_eq!(told.up_path.as_deref(), Some(path));
        if dialect == "responses" {
            let body: serde_json::Value =
                serde_json::from_slice(told.up_body.as_deref().expect("probe body")).unwrap();
            assert_eq!(body["max_output_tokens"], 16);
            assert_eq!(body["model"], "gpt-4o");
        }
        let mut head = Reply::new();
        encode_upstream_head(&mut head, status, &pairs(JSON), None, None).expect("a head fits");
        port.piece(
            &mut session,
            p::FROM_UPSTREAM,
            0,
            p::P_HEAD,
            head.as_bytes(),
            &mut |out| told.take(out),
        )
        .unwrap_or_else(|error| panic!("flows: probe piece: {}", why(&error)));
        let mut last = Told::default();
        port.end(session, &mut |out| last.take(out))
            .unwrap_or_else(|error| panic!("flows: probe end: {}", why(&error)));
        assert_eq!(last.probe_ok, Some(ok), "{status}");
    }
}

/// One piece of a far end's answer, fed alone: what the plane told core for it.
fn piece(flight: &mut Flight, flags: u32, bytes: &[u8]) -> Told {
    let port = Arc::clone(&flight.port);
    let mut told = Told::default();
    port.piece(
        flight.session(),
        p::FROM_UPSTREAM,
        0,
        flags,
        bytes,
        &mut |out| told.take(out),
    )
    .unwrap_or_else(|error| panic!("flows: piece(FROM_UPSTREAM): {}", why(&error)));
    told
}

const HOSTED_RESPONSES_REQUEST: &[u8] = br#"{"model":"gpt","input":"hi"}"#;
const HOSTED_RESPONSES_STREAM: &[u8] = br#"{"model":"gpt","stream":true,"input":"hi"}"#;
const HOSTED_ANTHROPIC_STREAM: &[u8] =
    br#"{"model":"gpt","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;

fn hosted_responses_flight(port: &Arc<dyn PlanePort>, caller: Lane, request: &[u8]) -> Flight {
    let mut flight = Flight::open(
        port,
        caller.route,
        "POST",
        caller.target,
        caller.head,
        request,
    );
    let attempt = flight.upstream(0, "responses", "gpt-wire", "rs", "{}");
    assert!(attempt.attempts.is_empty() && attempt.up_body.is_some());
    flight
}

// Required members of the pinned Response, ResponseUsage, OutputMessage and OutputTextContent.
fn hosted_response(status: &str, output: Value) -> Value {
    let mut response = serde_json::json!({
        "id":"resp_fixture","object":"response","created_at":1,"model":"gpt-wire","status":status,
        "error":null,"incomplete_details":null,"instructions":null,"tools":[],"output":output,
        "parallel_tool_calls":true,"metadata":{},"tool_choice":"auto","temperature":1,"top_p":1
    });
    if status == "completed" {
        response["completed_at"] = Value::from(2);
        response["usage"] = serde_json::json!({
            "input_tokens":11,"input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0},
            "output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":13
        });
    }
    response
}

fn hosted_message(id: &str) -> Value {
    serde_json::json!({"id":id,"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":"done","annotations":[],"logprobs":[]}]})
}

#[test]
fn responses_image_partitions_and_hosted_shell_counts_reach_buffered_and_synthesized_replies() {
    use serde_json::json;

    let port = port(CANONICAL);
    let action = json!({"commands":["pwd"],"timeout_ms":null,"max_output_length":null});
    let output = json!([
        hosted_message("msg"),
        {"type":"shell_call","id":"sh1","call_id":"call1","action":action,"status":"completed",
         "environment":{"type":"container_reference","container_id":"c1"}},
        {"type":"shell_call","id":"sh2","call_id":"call2","action":action,"status":"incomplete",
         "environment":null}
    ]);
    for (image, input_rows, output_tokens) in [
        (
            json!({"input_tokens":"bad","output_tokens":7}),
            vec![],
            Some(7),
        ),
        (
            json!({"input_tokens":10,"input_tokens_details":{"text_tokens":8,"image_tokens":2},
                "cached_tokens":6,"cached_tokens_details":{"cached_text_tokens":1},"output_tokens":7}),
            vec![],
            Some(7),
        ),
        (
            json!({"input_tokens":10,"input_tokens_details":{"text_tokens":8,"image_tokens":2},
                "cached_tokens":6,"cached_tokens_details":{"cached_image_tokens":2},"output_tokens":"bad"}),
            vec![
                ("image_tool_uncached_input_tokens", 4),
                ("image_tool_cached_input_tokens", 6),
            ],
            None,
        ),
        (
            json!({"input_tokens_details":{"text_tokens":8},"cached_tokens":6,
                   "cached_tokens_details":{"cached_text_tokens":1},"output_tokens":7,"total_tokens":17}),
            vec![],
            Some(7),
        ),
        (
            json!({"input_tokens":"bad","output_tokens":7,"total_tokens":5}),
            vec![],
            None,
        ),
        (
            json!({"input_tokens":10,"output_tokens":7,"total_tokens":"bad"}),
            vec![("image_tool_input_cache_unknown_tokens", 10)],
            Some(7),
        ),
        (
            json!({"input_tokens":10,"output_tokens":7,"total_tokens":13}),
            vec![],
            None,
        ),
    ] {
        let mut response = hosted_response("completed", output.clone());
        response["tool_usage"] = json!({"image_gen":image});
        let wire = serde_json::to_vec(&response).unwrap();
        for (caller, request) in [
            (RESPONSES, HOSTED_RESPONSES_REQUEST),
            (ANTHROPIC, HOSTED_ANTHROPIC_STREAM),
        ] {
            let mut flight = hosted_responses_flight(&port, caller, request);
            let delivered = flight.feed(200, JSON, &wire);
            assert_eq!(delivered.status, Some(200));
            if caller.route == RESPONSES.route {
                assert_eq!(delivered.body, wire);
            } else {
                assert!(delivered.text().contains("event: message_stop"));
            }
            for settlement in [delivered, flight.end()] {
                assert_eq!(settlement.usage_of("input"), Some(11));
                assert_eq!(settlement.usage_of("output"), Some(2));
                assert_eq!(settlement.usage_of("hosted_shell_completed_calls"), Some(1));
                assert_eq!(
                    settlement.usage_of("image_tool_output_tokens"),
                    output_tokens
                );
                let mut expected = input_rows.clone();
                if let Some(n) = output_tokens {
                    expected.push(("image_tool_output_tokens", n));
                }
                let mut actual: Vec<_> = settlement
                    .usage
                    .iter()
                    .filter(|(class, _, _, _)| class.starts_with("image_tool_"))
                    .map(|(class, n, scale, source)| {
                        assert_eq!((*scale, *source), (0, p::SRC_REPORTED));
                        (class.as_str(), *n)
                    })
                    .collect();
                expected.sort_unstable();
                actual.sort_unstable();
                assert_eq!(actual, expected, "{image}");
            }
        }
    }
}

#[test]
fn responses_buffered_repeated_item_id_at_different_positions_refuses_call_counts() {
    let port = port(CANONICAL);
    let image = serde_json::json!({"type":"image_generation_call","id":"ig1",
        "status":"completed","result":"Zg=="});
    let response = hosted_response("completed", serde_json::json!([image, image]));
    let wire = serde_json::to_vec(&response).unwrap();
    let mut flight = hosted_responses_flight(&port, RESPONSES, HOSTED_RESPONSES_REQUEST);
    let delivered = flight.feed(200, JSON, &wire);
    assert_eq!(delivered.body, wire);
    for report in [delivered, flight.end()] {
        assert_eq!(report.usage_of("image_generation_completed_calls"), None);
        assert_eq!(report.usage_of("input"), Some(11));
        assert_eq!(report.usage_of("output"), Some(2));
    }
}

fn hosted_responses_stream(port: &Arc<dyn PlanePort>, caller: Lane, request: &[u8]) -> Flight {
    let mut flight = hosted_responses_flight(port, caller, request);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .unwrap();
    let _ = piece(&mut flight, p::P_HEAD, head.as_bytes());
    let opened = serde_json::json!({"type":"response.created","sequence_number":0,
        "response":hosted_response("in_progress",serde_json::json!([]))});
    let _ = piece(
        &mut flight,
        p::P_BODY,
        format!("data: {opened}\n\n").as_bytes(),
    );
    flight
}

#[test]
fn responses_completed_item_replay_keeps_its_original_output_index_on_a_cut() {
    const CLASS: &str = "image_generation_completed_calls";
    let port = port(CANONICAL);
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        503,
        refused::R_NO_ROUTE,
        "upstream transfer cut",
    )
    .unwrap();
    let event = |index, sequence| {
        let data = serde_json::json!({"type":"response.image_generation_call.completed",
            "output_index":index,"item_id":"ig1","sequence_number":sequence});
        format!("data: {data}\n\n")
    };
    for (caller, request) in [
        (RESPONSES, HOSTED_RESPONSES_STREAM),
        (ANTHROPIC, HOSTED_ANTHROPIC_STREAM),
    ] {
        for (replay_index, expected) in [(0, 1), (1, 0)] {
            let mut flight = hosted_responses_stream(&port, caller, request);
            let first = piece(&mut flight, p::P_BODY, event(0, 1).as_bytes());
            assert_eq!(first.usage_of(CLASS), Some(1));
            let replay = piece(&mut flight, p::P_BODY, event(replay_index, 2).as_bytes());
            if replay_index != 0 {
                assert_eq!(replay.usage_of(CLASS), Some(0));
                if caller.route == RESPONSES.route {
                    assert!(!replay.body.is_empty() && !replay.usage_after_body);
                }
            }
            assert!(piece(&mut flight, p::P_ERROR, refusal.as_bytes()).ended);
            let settled = flight.end();
            assert_eq!(settled.usage_of(CLASS), Some(expected));
            assert_eq!(settled.usage_of("per_request"), Some(1));
        }
    }
}

#[test]
fn responses_terminal_output_withdraws_conflicting_call_counts_in_one_snapshot() {
    use serde_json::json;
    const CLASS: &str = "image_generation_completed_calls";
    let frame = |data: &Value| format!("data: {data}\n\n");
    let call = frame(&json!({"type":"response.image_generation_call.completed",
        "sequence_number":1,"output_index":0,"item_id":"ig1"}));
    let prior_message = frame(
        &json!({"type":"response.output_item.done","sequence_number":2,
        "output_index":1,"item":hosted_message("msg")}),
    );
    let image = |id: &str| json!({"type":"image_generation_call","id":id,"status":"completed","result":"Zg=="});
    let response = |output: Value| {
        let mut data = hosted_response("completed", output);
        data["tool_usage"] = json!({"image_gen":{"output_tokens":7}});
        data
    };
    let mut absent_output = response(Value::Null);
    absent_output.as_object_mut().unwrap().remove("output");
    let port = port(CANONICAL);
    for (caller, request) in [
        (RESPONSES, HOSTED_RESPONSES_STREAM),
        (ANTHROPIC, HOSTED_ANTHROPIC_STREAM),
    ] {
        for (include_message, snapshot, expected) in [
            (false, None, 1),
            (false, Some(Value::Null), 0),
            (false, Some(json!(false)), 0),
            (false, Some(json!([])), 0),
            (false, Some(absent_output.clone()), 1),
            (false, Some(response(json!([image("ig1")]))), 1),
            (
                false,
                Some(response(json!([image("ig1"), image("ig1")]))),
                0,
            ),
            (
                false,
                Some(response(json!([hosted_message("different")]))),
                0,
            ),
            (false, Some(response(json!([hosted_message("ig1")]))), 0),
            (false, Some(response(json!([]))), 0),
            (false, Some(response(json!([{}]))), 0),
            (false, Some(response(Value::Null)), 0),
            (false, Some(response(json!(false))), 0),
            (false, Some(response(json!("duplicate-test"))), 0),
            (
                true,
                Some(response(json!([image("ig1"), hosted_message("msg")]))),
                1,
            ),
            (
                true,
                Some(response(json!([image("ig1"), image("different")]))),
                0,
            ),
            (true, Some(response(json!([image("ig1"), image("msg")]))), 0),
        ] {
            let reports_usage = snapshot.as_ref().is_some_and(|r| r.get("usage").is_some());
            let mut terminal = json!({"type":"response.completed","sequence_number":3});
            if let Some(snapshot) = snapshot {
                terminal["response"] = snapshot;
            }
            // Exercise the raw duplicate-key mask, which precedes the parsed metering view.
            let terminal = frame(&terminal).replace(
                r#""output":"duplicate-test""#,
                &format!(r#""output":[],"output":[{}]"#, image("ig1")),
            );
            let mut flight = hosted_responses_stream(&port, caller, request);
            let initial = piece(&mut flight, p::P_BODY, call.as_bytes());
            assert_eq!(initial.usage_of(CLASS), Some(1));
            if include_message {
                let _ = piece(&mut flight, p::P_BODY, prior_message.as_bytes());
            }
            // Translated streams release their terminal bytes at EOF. Core sees a genuine
            // BODY in this callback for both dialects.
            let corrected = piece(&mut flight, p::P_BODY | p::P_END, terminal.as_bytes());
            assert!(corrected.ended && !corrected.body.is_empty(), "{terminal}");
            if expected == 0 {
                assert_eq!(corrected.usage_of(CLASS), Some(0), "{terminal}");
                assert!(!corrected.usage_after_body, "{terminal}");
            }
            let settled = flight.end();
            assert_eq!(settled.usage_of(CLASS), Some(expected), "{terminal}");
            assert_eq!(settled.usage_of("per_request"), Some(1));
            if reports_usage {
                for settlement in [corrected, settled] {
                    assert_eq!(settlement.usage_of("image_tool_output_tokens"), Some(7));
                    assert_eq!(settlement.usage_of("input"), Some(11));
                    assert_eq!(settlement.usage_of("output"), Some(2));
                }
            }
        }
    }
}

#[test]
fn a_responses_stream_refunds_only_published_usage_after_a_provider_failure() {
    const OPEN: &[u8] = b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_failed\",\"model\":\"gpt-wire\"}}\n\n";
    const CALLS: &[u8] = concat!(
        r#"data: {"type":"response.image_generation_call.completed","output_index":0,"item_id":"ig_one"}"#, "\n\n",
        r#"data: {"type":"response.output_item.done","output_index":1,"item":{"type":"code_interpreter_call","id":"ci_one","status":"completed","container_id":"cntr_one"}}"#, "\n\n",
    ).as_bytes();
    const FAILED: &[u8] = b"data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_failed\",\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"provider failure\"},\"usage\":{\"input_tokens\":7,\"output_tokens\":3},\"output\":[{\"type\":\"image_generation_call\",\"id\":\"ig_one\",\"status\":\"completed\"},{\"type\":\"code_interpreter_call\",\"id\":\"ci_one\",\"status\":\"completed\",\"container_id\":\"cntr_one\"},{\"type\":\"image_generation_call\",\"id\":\"ig_final\",\"status\":\"completed\"}]}}\n\n";
    const TOOL_CLASSES: [&str; 2] = [
        "image_generation_completed_calls",
        "code_interpreter_completed_calls",
    ];

    let port = port(CANONICAL);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        503,
        refused::R_NO_ROUTE,
        "upstream transfer cut",
    )
    .expect("a refusal fits");

    for (caller, request) in [
        (RESPONSES, br#"{"model":"gpt","stream":true,"input":"hi"}"#.as_slice()),
        (ANTHROPIC, br#"{"model":"gpt","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#.as_slice()),
    ] {
        for (terminal, payload) in [(p::P_END, &[][..]), (p::P_ERROR, refusal.as_bytes())] {
            let mut flight = Flight::open(
                &port, caller.route, "POST", caller.target, caller.head, request,
            );
            assert!(flight.told.stream && flight.told.forward);
            let attempt = flight.upstream(0, "responses", "gpt-wire", "rs", "{}");
            assert!(attempt.attempts.is_empty() && attempt.up_body.is_some());

            let upstream_head = piece(&mut flight, p::P_HEAD, head.as_bytes());
            let open = piece(&mut flight, p::P_BODY, OPEN);
            assert_eq!(open.status, Some(200));
            let evidence = piece(&mut flight, p::P_BODY, CALLS);
            for class in TOOL_CLASSES {
                assert_eq!(evidence.usage_of(class), Some(1), "{:?}", evidence.usage);
            }
            let failed = piece(&mut flight, p::P_BODY, FAILED);
            assert!(!failed.usage_after_body && !failed.body.is_empty());
            let sealed = piece(&mut flight, terminal, payload);
            assert!(sealed.ended && !sealed.usage_after_end);
            assert!(!open.ended && !evidence.ended && !failed.ended);

            let end = flight.end();
            for (callback, withdraw_tools) in [(&failed, true), (&sealed, false), (&end, true)] {
                let mut expected = vec![("per_request", 1, 0, p::SRC_REPORTED)];
                if withdraw_tools {
                    expected.extend(TOOL_CLASSES.map(|class| (class, 0, 0, p::SRC_REPORTED)));
                }
                let mut rows: Vec<_> = callback.usage.iter()
                    .map(|(class, amount, scale, source)| (class.as_str(), *amount, *scale, *source))
                    .collect();
                rows.sort_unstable();
                expected.sort_unstable();
                assert_eq!(rows, expected);
            }
            let callbacks = [
                (&upstream_head, 0),
                (&open, 0),
                (&evidence, 1),
                (&failed, 0),
                (&sealed, 0),
                (&end, 0),
            ];
            for (callback, expected_amount) in callbacks {
                assert!(callback.attempts.is_empty(), "{:?}", callback.attempts);
                for (class, amount, scale, source) in &callback.usage {
                    if class != "per_request" {
                        assert!(TOOL_CLASSES.contains(&class.as_str()), "{:?}", callback.usage);
                        assert_eq!((*scale, *source), (0, p::SRC_REPORTED));
                        assert_eq!(*amount, expected_amount, "{:?}", callback.usage);
                    }
                }
            }

            let body: Vec<u8> = callbacks
                .iter()
                .flat_map(|(callback, _)| callback.body.iter().copied())
                .collect();
            if caller.dialect == "responses" {
                assert_eq!(body, [OPEN, CALLS, FAILED].concat());
            } else {
                let text = String::from_utf8_lossy(&body);
                assert_eq!(text.matches("event: error\n").count(), 1, "{text}");
                assert!(text.contains("server_error"), "{text}");
                assert!(sealed.body.is_empty(), "{}", sealed.text());
            }
        }
    }
}

/// USAGE is cumulative and core keeps the last value per class, so a translated stream states its usage when
/// the far end first reports it and again when it moves: never the same totals again on every chunk between.
#[test]
fn a_translated_stream_states_its_usage_when_it_moves_not_on_every_chunk() {
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"claude","max_tokens":64,"stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert!(flight.told.stream, "the caller asked for a stream");
    let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);

    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let [message_start, content @ .., terminal]: [&[u8]; 5] = [
        b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-wire\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
        b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" there\"}}\n\n",
        b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ];

    let mut writes: Vec<Vec<(String, u64, u32, u32)>> = Vec::new();
    let mut text = String::new();
    let first = piece(&mut flight, p::P_HEAD, head.as_bytes());
    writes.push(first.usage);
    let start = piece(&mut flight, p::P_BODY, message_start);
    assert_eq!(start.usage_of("input"), Some(10), "message_start");
    assert_eq!(start.usage_of("output"), Some(1), "message_start");
    text.push_str(&start.text());
    writes.push(start.usage);
    for chunk in content {
        let told = piece(&mut flight, p::P_BODY, chunk);
        text.push_str(&told.text());
        writes.push(told.usage);
    }
    let finish = piece(&mut flight, p::P_BODY, terminal);
    assert_eq!(finish.usage_of("output"), Some(5), "message_delta");
    text.push_str(&finish.text());
    writes.push(finish.usage);
    let last = piece(&mut flight, p::P_END, &[]);
    text.push_str(&last.text());
    writes.push(last.usage);

    // The caller read the whole answer, in its own dialect.
    assert!(
        text.contains("Hel") && text.contains("lo") && text.contains(" there"),
        "{text}"
    );

    // The token rows of each piece that wrote any (the fee row rides with them and never moves).
    let tokens: Vec<Vec<(String, u64, u32, u32)>> = writes
        .iter()
        .map(|rows| {
            rows.iter()
                .filter(|(class, ..)| class != "per_request")
                .cloned()
                .collect::<Vec<_>>()
        })
        .filter(|rows| !rows.is_empty())
        .collect();
    assert!(
        !tokens.is_empty(),
        "the stream stated its usage: {writes:?}"
    );
    for pair in tokens.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "a piece wrote the totals the piece before it had already written: {writes:?}"
        );
    }

    // What core bills is the last value per class.
    let mut all = Told::default();
    all.usage = writes.into_iter().flatten().collect();
    let end = flight.end();
    all.usage.extend(end.usage);
    assert_eq!(all.usage_of("input"), Some(10));
    assert_eq!(all.usage_of("output"), Some(5));
    assert_eq!(all.usage_of("per_request"), Some(1), "the request fee");
}

/// XD-MIDSTREAM: a far end that fails mid-stream after the caller's answer began. Every caller reads
/// its dialect's in-band failure bytes; a caller whose document ends a failed stream with an event
/// of its own (Anthropic `error`, Responses `response.failed`) then reads END, and one whose document
/// names no failed ending (OpenAI chat, Cohere: `failed: {"cut": true}` in the xdialect cases) is cut:
/// no END, so core ends its transfer without an orderly end and it never reads as a whole stream.
#[test]
fn a_stream_failing_after_the_answer_began_ends_as_the_callers_document_ends_a_failed_one() {
    let port = port(CANONICAL);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        502,
        refused::R_NO_ROUTE,
        "the upstream failed before its reply ended",
    )
    .expect("a refusal fits");
    let opened: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-wire\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";
    for (caller, request, cut) in [
        (
            OPENAI,
            r#"{"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            true,
        ),
        (
            COHERE,
            r#"{"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            true,
        ),
        (
            ANTHROPIC,
            r#"{"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            false,
        ),
        (
            RESPONSES,
            r#"{"model":"claude","max_output_tokens":64,"stream":true,"input":"hi"}"#,
            false,
        ),
    ] {
        let ctx = caller.dialect;
        let mut flight = Flight::open(
            &port,
            caller.route,
            "POST",
            caller.target,
            caller.head,
            request.as_bytes(),
        );
        assert!(flight.told.stream && flight.told.forward, "{ctx}");
        let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
        assert!(attempt.attempts.is_empty(), "{ctx}: {:?}", attempt.attempts);
        let mut began = piece(&mut flight, p::P_HEAD, head.as_bytes());
        let body = piece(&mut flight, p::P_BODY, opened);
        began.status = began.status.or(body.status);
        assert_eq!(began.status, Some(200), "{ctx}: the caller's answer began");
        assert!(!body.ended, "{ctx}");
        let failed = piece(&mut flight, p::P_ERROR, refusal.as_bytes());
        assert!(failed.attempts.is_empty(), "{ctx}: {:?}", failed.attempts);
        assert!(
            !failed.body.is_empty(),
            "{ctx}: the caller reads its dialect's in-band failure"
        );
        assert_eq!(
            failed.ended,
            !cut,
            "{ctx}: END after the failure only where the caller's document ends a failed stream with an event ({})",
            failed.text()
        );
        let end = flight.end();
        assert!(
            !end.ended,
            "{ctx}: nothing ends the stream after the failure"
        );
    }
}

/// XD-MIDSTREAM m1 (designer 1A money half, 23:22): withholding END changes only the caller's framing,
/// never the money. The same far-end cut after `message_start` (input 10, output 1) bills the same for an
/// OpenAI caller (cut: no END) and an Anthropic caller (its `error` event, then END): the request fee 1,
/// input 10, output 1, and ONE USAGE_UNREAD UR_TRUNCATED (the final report never came, l2/l6).
#[test]
fn a_stream_failing_after_the_answer_began_bills_alike_whether_or_not_the_caller_reads_end() {
    let port = port(CANONICAL);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        502,
        refused::R_NO_ROUTE,
        "the upstream failed before its reply ended",
    )
    .expect("a refusal fits");
    let request: &[u8] =
        br#"{"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let mut billed = Vec::new();
    for (caller, cut) in [(OPENAI, true), (ANTHROPIC, false)] {
        let ctx = caller.dialect;
        let mut flight = Flight::open(
            &port,
            caller.route,
            "POST",
            caller.target,
            caller.head,
            request,
        );
        assert!(flight.told.stream && flight.told.forward, "{ctx}");
        let mut all = std::mem::take(&mut flight.told);
        let attempt = flight.upstream(0, "anthropic", "claude-wire", "an", "{}");
        assert!(attempt.attempts.is_empty(), "{ctx}: {:?}", attempt.attempts);
        absorb(&mut all, attempt);
        absorb(&mut all, piece(&mut flight, p::P_HEAD, head.as_bytes()));
        absorb(&mut all, piece(&mut flight, p::P_BODY, ANTHROPIC_START));
        absorb(&mut all, piece(&mut flight, p::P_BODY, ANTHROPIC_TEXT));
        absorb(&mut all, piece(&mut flight, p::P_ERROR, refusal.as_bytes()));
        absorb(&mut all, flight.end());
        assert_eq!(all.status, Some(200), "{ctx}: delivered");
        assert_eq!(
            all.ended, !cut,
            "{ctx}: END only where the document ends a failed stream"
        );
        assert_eq!(
            all.usage_of("per_request"),
            Some(1),
            "{ctx}: the fee: {:?}",
            all.usage
        );
        assert_eq!(all.usage_of("input"), Some(10), "{ctx}: {:?}", all.usage);
        assert_eq!(all.usage_of("output"), Some(1), "{ctx}: {:?}", all.usage);
        assert_eq!(
            all.unread,
            [p::UR_TRUNCATED],
            "{ctx}: one USAGE_UNREAD, beside the rows read"
        );
        billed.push((
            ctx,
            ["per_request", "input", "output"].map(|class| all.usage_of(class)),
            all.unread,
        ));
    }
    assert_eq!(
        (&billed[0].1, &billed[0].2),
        (&billed[1].1, &billed[1].2),
        "{} and {} callers bill the same cut alike",
        billed[0].0,
        billed[1].0
    );
}

/// XD-GEMINI-MIDSTREAM: the failing run of e2e_xdialect_llm_part_10 (loop 40759, plane-llm pin be22a741)
/// for a Gemini SSE caller (`:streamGenerateContent?alt=sse`, the xdialect case's `failed: {"cut": true}`,
/// `end: {"close": true}`): every far end cut mid-stream, the caller read a whole stream ("the caller's
/// stream ends as a whole stream ends", gemini->{anthropic,bedrock,cohere,gemini,openai,responses}). A
/// Gemini SSE caller's document names no event a failed stream ends on, and the close IS its whole
/// ending, so after the in-band failure bytes it must read no END (core then ends its transfer cut), for
/// a translated far end (anthropic) and a same-dialect one (gemini) alike. A Gemini JSON-array caller
/// (no `alt=sse`) is cut alike (XD-PART10, below).
#[test]
fn a_gemini_sse_stream_failing_after_the_answer_began_is_cut_with_no_end() {
    let port = port(CANONICAL);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        502,
        refused::R_NO_ROUTE,
        "the upstream failed before its reply ended",
    )
    .expect("a refusal fits");
    let anthropic_opened: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-wire\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";
    let gemini_opened: &[u8] = b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Te\"}]},\"index\":0}],\"modelVersion\":\"ge-m\"}\n\n";
    let heads = pairs(JSON);
    for (far, path, member, upstream, opened) in [
        (
            "anthropic",
            "/v1beta/models/claude:streamGenerateContent",
            "claude-wire",
            "an",
            anthropic_opened,
        ),
        (
            "gemini",
            "/v1beta/models/ge-m:streamGenerateContent",
            "ge-m",
            "ge-m",
            gemini_opened,
        ),
    ] {
        let ctx = format!("gemini sse caller -> {far}");
        let req = PlaneIn {
            route: route::GEMINI_BETA,
            flags: 0,
            auth: CALLER_HOLDER,
            method: "POST",
            path,
            query: "alt=sse",
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work: "",
            ticket_record: &[],
        };
        let mut flight = Flight::request(
            &port,
            &req,
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":64}}"#,
        );
        assert!(flight.told.stream && flight.told.forward, "{ctx}");
        let attempt = flight.upstream(0, far, member, upstream, "{}");
        assert!(attempt.attempts.is_empty(), "{ctx}: {:?}", attempt.attempts);
        let mut began = piece(&mut flight, p::P_HEAD, head.as_bytes());
        let body = piece(&mut flight, p::P_BODY, opened);
        began.status = began.status.or(body.status);
        began.headers.extend(body.headers.iter().cloned());
        assert_eq!(began.status, Some(200), "{ctx}: the caller's answer began");
        assert!(
            began
                .headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("content-type")
                    && value.starts_with(b"text/event-stream")),
            "{ctx}: an `alt=sse` caller reads an event stream, not a JSON array: {:?}",
            began.headers
        );
        assert!(!body.ended, "{ctx}");
        let failed = piece(&mut flight, p::P_ERROR, refusal.as_bytes());
        assert!(failed.attempts.is_empty(), "{ctx}: {:?}", failed.attempts);
        assert!(
            !failed.body.is_empty(),
            "{ctx}: the caller reads its dialect's in-band failure"
        );
        assert!(
            !failed.ended,
            "{ctx}: a Gemini SSE caller's document names no failed ending (its close is its whole ending): no END after the failure ({})",
            failed.text()
        );
        let end = flight.end();
        assert!(
            !end.ended,
            "{ctx}: nothing ends the stream after the failure"
        );
    }
}

/// XD-PART10: the failing run of e2e_xdialect_llm_part_10 (loop 40817) for a Gemini JSON-array caller
/// (`:streamGenerateContent` without `alt=sse`; chat_text_array.json states `framing: "json-array"`,
/// `end: {"close": true}`, `failed: {"cut": true}`). Every far end cut mid-stream, the caller read a
/// complete chunked body holding a whole array `[..,{"error":{..}}]` ("the caller's stream ends as a
/// whole stream ends", gemini->{anthropic,bedrock,cohere,gemini,openai,responses}). A streamed far end
/// is re-framed into the caller's array, and its cut closes that array with the in-band
/// `google.rpc.Status` element and `]`; the Gemini document names no element a failed stream ends on,
/// so after those bytes the caller must read no END (core then ends its transfer cut), for a translated
/// far end (anthropic) and a same-dialect one (gemini) alike.
#[test]
fn a_gemini_json_array_stream_failing_after_the_answer_began_is_cut_with_no_end() {
    let port = port(CANONICAL);
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    let mut refusal = Reply::new();
    encode_refusal(
        &mut refusal,
        502,
        refused::R_NO_ROUTE,
        "the upstream failed before its reply ended",
    )
    .expect("a refusal fits");
    let anthropic_opened: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-wire\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";
    let gemini_opened: &[u8] = b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Te\"}]},\"index\":0}],\"modelVersion\":\"ge-m\"}\n\n";
    for (far, path, member, upstream, opened) in [
        (
            "anthropic",
            "/v1beta/models/claude:streamGenerateContent",
            "claude-wire",
            "an",
            anthropic_opened,
        ),
        (
            "gemini",
            "/v1beta/models/ge-m:streamGenerateContent",
            "ge-m",
            "ge-m",
            gemini_opened,
        ),
    ] {
        let ctx = format!("gemini json-array caller -> {far}");
        let mut flight = Flight::open(
            &port,
            route::GEMINI_BETA,
            "POST",
            path,
            JSON,
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],"generationConfig":{"maxOutputTokens":64}}"#,
        );
        assert!(flight.told.stream && flight.told.forward, "{ctx}");
        let attempt = flight.upstream(0, far, member, upstream, "{}");
        assert!(attempt.attempts.is_empty(), "{ctx}: {:?}", attempt.attempts);
        let mut began = piece(&mut flight, p::P_HEAD, head.as_bytes());
        let body = piece(&mut flight, p::P_BODY, opened);
        began.status = began.status.or(body.status);
        began.headers.extend(body.headers.iter().cloned());
        assert_eq!(began.status, Some(200), "{ctx}: the caller's answer began");
        assert!(
            began
                .headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("content-type")
                    && value.starts_with(b"application/json")),
            "{ctx}: a caller without `alt=sse` reads a JSON array: {:?}",
            began.headers
        );
        assert!(
            [began.body.as_slice(), body.body.as_slice()]
                .concat()
                .starts_with(b"["),
            "{ctx}: the array opened ({})",
            body.text()
        );
        assert!(!body.ended, "{ctx}");
        let failed = piece(&mut flight, p::P_ERROR, refusal.as_bytes());
        assert!(failed.attempts.is_empty(), "{ctx}: {:?}", failed.attempts);
        assert!(
            failed.text().contains("\"error\""),
            "{ctx}: the caller reads its dialect's in-band failure element ({})",
            failed.text()
        );
        assert!(
            !failed.ended,
            "{ctx}: a Gemini array caller's document names no failed ending (its close is its whole ending): no END after the failure ({})",
            failed.text()
        );
        let end = flight.end();
        assert!(
            !end.ended,
            "{ctx}: nothing ends the stream after the failure"
        );
    }
}
#[test]
fn a_translated_openai_prompt_snapshot_withdraws_previously_billed_cache_classes() {
    let port = port(CANONICAL);
    let shapes = [
        (
            serde_json::json!({"cached_tokens": 2}),
            3,
            &[("cache_read", 2)][..],
        ),
        (
            serde_json::json!({"cached_tokens": 2, "cache_write_tokens": 1}),
            2,
            &[("cache_read", 2), ("cache_write", 1)][..],
        ),
        (
            serde_json::json!({
                "cached_tokens": 2,
                "cache_write_tokens": 2,
                "cache_write_tokens_details": {"ttl_30m_tokens": 1, "ttl_12h_tokens": 1}
            }),
            1,
            &[
                ("cache_read", 2),
                ("cache_write_30m", 1),
                ("cache_write_12h", 1),
            ][..],
        ),
    ];

    for (details, initial_input, withdrawn) in shapes {
        let mut flight = Flight::open(
            &port,
            route::RESPONSES,
            "POST",
            "/v1/responses",
            JSON,
            br#"{"model":"p","input":"hi","stream":true}"#,
        );
        assert!(flight.told.forward && flight.told.stream);
        let arrival = std::mem::take(&mut flight.told);
        let attempt = flight.upstream(0, "openai", "gpt-5.6", "oa", "{}");
        assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
        assert_eq!(attempt.up_path.as_deref(), Some("/v1/chat/completions"));

        let mut head = Reply::new();
        encode_upstream_head(
            &mut head,
            200,
            &pairs(&[("content-type", "text/event-stream")]),
            None,
            None,
        )
        .expect("a head fits");
        let head = piece(&mut flight, p::P_HEAD, head.as_bytes());
        let opened = piece(
            &mut flight,
            p::P_BODY,
            b"data: {\"id\":\"chatcmpl-cache\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-5.6\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}],\"usage\":null}\n\n",
        );
        let first = serde_json::json!({
            "id": "chatcmpl-cache", "object": "chat.completion.chunk", "created": 1,
            "model": "gpt-5.6",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6,
                "prompt_tokens_details": details
            }
        });
        let first = piece(
            &mut flight,
            p::P_BODY,
            format!("data: {first}\n\n").as_bytes(),
        );
        assert_eq!(first.usage_of("input"), Some(initial_input));
        assert_eq!(first.usage_of("output"), Some(1));
        for &(class, amount) in withdrawn {
            assert!(
                first
                    .usage
                    .contains(&(class.to_owned(), amount, 0, p::SRC_REPORTED)),
                "{class}: {:?}",
                first.usage
            );
        }

        let corrected = piece(
            &mut flight,
            p::P_BODY,
            b"data: {\"id\":\"chatcmpl-cache\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-5.6\",\"choices\":[],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\ndata: [DONE]\n\n",
        );
        let finished = piece(&mut flight, p::P_END, &[]);
        assert!(finished.ended, "the caller received END");
        assert!(!finished.usage_after_end);
        let end = flight.end();

        assert_eq!(corrected.usage_of("input"), Some(5));
        assert_eq!(corrected.usage_of("output"), Some(2));
        for &(class, _) in withdrawn {
            assert!(
                corrected
                    .usage
                    .contains(&(class.to_owned(), 0, 0, p::SRC_REPORTED)),
                "the correction must replace the previously published {class}: {:?}",
                corrected.usage
            );
        }

        let mut latest = std::collections::BTreeMap::new();
        let mut answer = Vec::new();
        for callback in [
            arrival, attempt, head, opened, first, corrected, finished, end,
        ] {
            answer.extend(callback.body);
            for (class, amount, scale, source) in callback.usage {
                latest.insert((class, source), (amount, scale));
            }
        }
        let reported = |class: &str| latest.get(&(class.to_owned(), p::SRC_REPORTED)).copied();
        assert_eq!(reported("input"), Some((5, 0)));
        assert_eq!(reported("output"), Some((2, 0)));
        assert_eq!(reported("per_request"), Some((1, 0)));
        for &(class, _) in withdrawn {
            assert_eq!(reported(class), Some((0, 0)), "{class}: {latest:?}");
        }

        let terminal = std::str::from_utf8(&answer)
            .expect("Responses SSE")
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|frame| frame["type"] == "response.completed")
            .expect("translated Responses completion");
        let usage = &terminal["response"]["usage"];
        assert_eq!(usage["input_tokens"], 5);
        assert_eq!(usage["output_tokens"], 2);
        assert_eq!(usage["total_tokens"], 7);
        assert_eq!(usage["input_tokens_details"]["cached_tokens"], 0);
        assert_eq!(usage["input_tokens_details"]["cache_write_tokens"], 0);
        assert!(usage["input_tokens_details"]
            .get("cache_write_tokens_details")
            .is_none());
    }
}

fn native_gemini_array_flight(port: &Arc<dyn PlanePort>) -> Flight {
    let mut flight = Flight::open(
        port,
        route::GEMINI_BETA,
        "POST",
        "/v1beta/models/ge-m:streamGenerateContent",
        JSON,
        br#"{"contents":[{"parts":[{"text":"hi"}]}]}"#,
    );
    let attempted = flight.upstream(0, "gemini", "ge-m", "ge-m", "{}");
    assert!(attempted.attempts.is_empty());
    let mut head = Reply::new();
    encode_upstream_head(&mut head, 200, &pairs(JSON), None, None).unwrap();
    piece(&mut flight, p::P_HEAD, head.as_bytes());
    flight
}

#[test]
fn cumulative_decreases_precede_body_across_usage_scales() {
    let port = port(CANONICAL);
    let mut flight = native_gemini_array_flight(&port);
    for (bytes, amount, scale, after_body) in [
        (
            br#"[{"usageMetadata":{"promptTokenCount":4}}"#.as_slice(),
            4,
            0,
            true,
        ),
        (
            br#",{"usageMetadata":{"promptTokenCount":3.5}}"#,
            3_500_000,
            6,
            false,
        ),
        (br#",{"usageMetadata":{"promptTokenCount":5}}"#, 5, 0, true),
        (
            br#",{"usageMetadata":{"promptTokenCount":0}}]"#,
            0,
            0,
            false,
        ),
    ] {
        let sent = piece(&mut flight, p::P_BODY, bytes);
        assert_eq!(sent.body, bytes);
        assert_eq!(sent.usage_after_body, after_body);
        assert!(sent.usage.iter().any(|(class, n, s, src)| class == "input"
            && (*n, *s, *src) == (amount, scale, p::SRC_REPORTED)));
    }
    assert!(piece(&mut flight, p::P_END, &[]).ended);
    assert_eq!(flight.end().usage_of("input"), Some(0));
}

#[test]
fn native_gemini_json_array_streams_bytes_and_reconciles_exact_frame_reports() {
    let port = port(CANONICAL);
    for terminal in [p::P_END, p::P_ERROR] {
        let mut flight = native_gemini_array_flight(&port);
        let space = piece(&mut flight, p::P_BODY, b" \n");
        let first = br#"[{"usageMetadata":{"promptTokenCount":9.25,"cachedContentTokenCount":2,"candidatesTokenCount":4}}"#;
        let sent = piece(&mut flight, p::P_BODY, first);
        let mut received = space.body;
        received.extend_from_slice(&sent.body);
        assert_eq!(received, [b" \n".as_slice(), first].concat());
        assert!(sent
            .usage
            .iter()
            .any(|(class, n, scale, source)| class == "input"
                && (*n, *scale, *source) == (7_250_000, 6, p::SRC_REPORTED)));
        assert_eq!(sent.usage_of("cache_read"), Some(2));
        let invalid = br#",{"usageMetadata":{"candidatesTokenCount":"bad"}}"#;
        let refused = piece(&mut flight, p::P_BODY, invalid);
        assert_eq!(refused.body.as_slice(), invalid);
        assert!(refused
            .audits
            .iter()
            .any(|(_, action, _)| action == "usage.count_refused"));
        let corrected = br#",{"usageMetadata":{"candidatesTokenCount":2}}"#;
        let updated = piece(&mut flight, p::P_BODY, corrected);
        assert_eq!(updated.body.as_slice(), corrected);
        assert_eq!(updated.usage_of("output"), Some(2));
        if terminal == p::P_END {
            assert_eq!(piece(&mut flight, p::P_BODY, b"]").body.as_slice(), b"]");
        } else {
            let partial = br#",{"usageMetadata":{"promptTokenCount":999}"#;
            assert_eq!(
                piece(&mut flight, p::P_BODY, partial).body.as_slice(),
                partial
            );
        }
        let ended = piece(&mut flight, terminal, &[]);
        assert!(ended.ended);
        assert!(ended.body.is_empty());
        let final_usage = flight.end();
        assert_eq!(final_usage.usage_of("output"), Some(2));
        assert_eq!(final_usage.usage_of("cache_read"), Some(2));
        assert!(final_usage
            .usage
            .iter()
            .all(|(_, _, _, source)| *source == p::SRC_REPORTED));
    }
}

#[test]
fn native_gemini_array_refunds_provider_errors_and_keeps_failed_generation_work() {
    let port = port(CANONICAL);
    for (terminal_frame, refunds) in [
        (
            br#",{"error":{"code":500,"message":"failed"}}]"#.as_slice(),
            true,
        ),
        (
            br#",{"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}]"#,
            false,
        ),
    ] {
        for end in [p::P_END, p::P_ERROR] {
            let mut flight = native_gemini_array_flight(&port);
            let initial = piece(
                &mut flight,
                p::P_BODY,
                br#"[{"usageMetadata":{"promptTokenCount":11}}"#,
            );
            assert_eq!(initial.usage_of("input"), Some(11));
            let signal = piece(&mut flight, p::P_BODY, terminal_frame);
            assert_eq!(signal.body, terminal_frame);
            if refunds {
                assert_eq!(signal.usage_of("input"), Some(0));
            }
            let ended = piece(&mut flight, end, &[]);
            assert!(ended.ended);
            assert!(ended.body.is_empty());
            assert_eq!(
                flight.end().usage_of("input"),
                Some(if refunds { 0 } else { 11 })
            );
        }
    }
}

#[test]
fn native_gemini_array_without_usage_has_no_byte_based_token_charge() {
    let port = port(CANONICAL);
    let mut flight = native_gemini_array_flight(&port);
    let native =
        br#"[{"candidates":[{"content":{"parts":[{"text":"answer"}]},"finishReason":"STOP"}]}]"#;
    let answer = piece(&mut flight, p::P_BODY | p::P_END, native);
    assert_eq!(answer.status, Some(200));
    assert_eq!(answer.body.as_slice(), native);
    assert!(answer.ended);
    let final_usage = flight.end();
    assert_eq!(final_usage.usage_of("per_request"), Some(1));
    assert!(final_usage
        .usage
        .iter()
        .all(|(_, _, _, source)| *source == p::SRC_REPORTED));
    assert!(!final_usage
        .usage
        .iter()
        .any(|(class, amount, _, _)| class != "per_request" && *amount != 0));
}

#[test]
fn native_gemini_faults_commit_and_settle_identically_on_split_and_coalesced_eof() {
    let port = port(CANONICAL);
    let report = br#"[{"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":3}}"#;
    for (tail, refunds) in [
        (
            br#",{"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}]"#.as_slice(),
            false,
        ),
        (br#",{"usageMetadata":{"promptTokenCount":900}"#, false),
        (br#",,{"usageMetadata":{"promptTokenCount":900}}]"#, false),
        (br#",{"error":{"code":500}}]"#, true),
    ] {
        let raw = [report.as_slice(), tail].concat();
        for split in [false, true] {
            let mut flight = native_gemini_array_flight(&port);
            let mut observed = Vec::new();
            if split {
                observed.push(piece(&mut flight, p::P_BODY, report));
                observed.push(piece(&mut flight, p::P_BODY, tail));
                observed.push(piece(&mut flight, p::P_END, &[]));
            } else {
                observed.push(piece(&mut flight, p::P_BODY | p::P_END, &raw));
            }
            assert_eq!(
                observed
                    .iter()
                    .filter_map(|told| told.status)
                    .collect::<Vec<_>>(),
                [200]
            );
            assert_eq!(observed.iter().filter(|told| told.ended).count(), 1);
            assert!(observed.iter().all(|told| told.attempts.is_empty()));
            let body: Vec<u8> = observed
                .iter()
                .flat_map(|told| told.body.iter().copied())
                .collect();
            assert_eq!(body, raw);
            let settled = flight.end();
            assert_eq!(settled.usage_of("per_request"), Some(1));
            // A refund can withdraw previously published rows or have no rows to withdraw.
            assert_eq!(
                settled.usage_of("input").unwrap_or(0),
                if refunds { 0 } else { 11 }
            );
            assert_eq!(
                settled.usage_of("output").unwrap_or(0),
                if refunds { 0 } else { 3 }
            );
            assert!(settled
                .usage
                .iter()
                .all(|(_, _, _, source)| *source == p::SRC_REPORTED));
        }
    }
}

#[test]
fn native_gemini_array_audits_a_long_refused_count_and_accepts_the_next_correction() {
    let port = port(CANONICAL);
    let digits = "9".repeat(180);
    let correction =
        format!(r#",{{"ignored":-1.5e+{digits},"usageMetadata":{{"promptTokenCount":{digits}}}}}"#);
    let valid = br#",{"usageMetadata":{"promptTokenCount":7}}]"#;
    for separate in [false, true] {
        let mut flight = native_gemini_array_flight(&port);
        let first = piece(
            &mut flight,
            p::P_BODY,
            br#"[{"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":3}}"#,
        );
        assert_eq!(first.usage_of("input"), Some(11));
        let mut audits = Vec::new();
        let last = if separate {
            let refused = piece(&mut flight, p::P_BODY, correction.as_bytes());
            assert_eq!(refused.usage_of("input"), Some(0));
            assert_eq!(refused.usage_of("output"), Some(3));
            audits.extend(refused.audits);
            piece(&mut flight, p::P_BODY | p::P_END, valid)
        } else {
            let joined = [correction.as_bytes(), valid.as_slice()].concat();
            piece(&mut flight, p::P_BODY | p::P_END, &joined)
        };
        audits.extend(last.audits);
        assert!(audits
            .iter()
            .any(|(_, action, detail)| action == "usage.count_refused"
                && detail.contains("promptTokenCount")));
        assert!(last.ended);
        let settled = flight.end();
        assert_eq!(settled.usage_of("input"), Some(7));
        assert_eq!(settled.usage_of("output"), Some(3));
    }
}

/// S-LLM-PROVIDER-MISMATCH (PT1 item 35; 2A-sec RULING 25 Nov 03:05): `POST /{provider}/{model}/v1/messages`
/// states its provider word to core as the walk's provider constraint (W_PROVIDER, plane revision 3), once,
/// beside its model: core then walks only the members that provider serves, and refuses a provider none of
/// the model's members is served by before any dial. Every other door states none: the one-segment form and
/// the dialect's own path name no provider.
#[test]
fn adhoc_route_states_its_provider_word_as_the_walks_provider_constraint() {
    const BODY: &[u8] = br#"{"max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    const MODEL_BODY: &[u8] =
        br#"{"model":"m","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    let port = port(CANONICAL);
    let told = |route: u32, path: &str, body: &[u8]| {
        let flight = Flight::open(&port, route, "POST", path, ANTHROPIC_HEAD, body);
        assert!(
            flight.told.forward,
            "{path}: forwarded: {}",
            flight.told.text()
        );
        assert_eq!(flight.told.model.as_deref(), Some("m"), "{path}");
        flight.told.providers.clone()
    };
    assert_eq!(told(route::ADHOC, "/wrong/m/v1/messages", BODY), ["wrong"]);
    assert_eq!(told(route::ADHOC, "/right/m/v1/messages", BODY), ["right"]);
    assert!(told(route::NAMED, "/m/v1/messages", BODY).is_empty());
    assert!(told(route::MESSAGES, "/v1/messages", MODEL_BODY).is_empty());
}

/// `POST /{provider}/{model}/v1/messages` is written to the member core's walk chose for the model. The
/// path's provider word is not judged by this plane: core's `Target.upstream` names the walked member,
/// never its provider entry (the check is core's to make: S-LLM-PROVIDER-MISMATCH, DESIGNER NEEDED).
/// The one-segment form is unaffected.
#[test]
fn adhoc_route_is_written_to_the_member_core_chose_whatever_the_provider_word() {
    const BODY: &[u8] = br#"{"max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    let port = port(CANONICAL);
    let open = |path: &str, route: u32| {
        let flight = Flight::open(&port, route, "POST", path, ANTHROPIC_HEAD, BODY);
        assert!(
            flight.told.forward,
            "{path}: forwarded: {:?} {}",
            flight.told.status,
            flight.told.text()
        );
        assert_eq!(flight.told.model.as_deref(), Some("m"), "{path}");
        flight
    };

    // Core's walk reaches member `right` whatever word the path names.
    let mut flight = open("/wrong/m/v1/messages", route::ADHOC);
    let attempt = flight.upstream(0, "anthropic", "m", "right", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(attempt.up_body.is_some());

    let mut flight = open("/right/m/v1/messages", route::ADHOC);
    let attempt = flight.upstream(0, "anthropic", "m", "right", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(attempt.up_body.is_some());

    // The one-segment form names no provider: unaffected.
    let mut flight = open("/m/v1/messages", route::NAMED);
    let attempt = flight.upstream(0, "anthropic", "m", "right", "{}");
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert!(attempt.up_body.is_some());
}

// ---- usage the far end's answer does not let the plane read (INTERFACE-MOVE rows 11 + 20) ----

/// `describe::id::EMBEDDINGS`: an operation route whose usage the op handler reads (not the chat reader).
const EMBEDDINGS: u32 = 17;

/// Everything `part` told core, added to `all` in order.
fn absorb(all: &mut Told, part: Told) {
    all.status = all.status.or(part.status);
    all.ended |= part.ended;
    all.body.extend(part.body);
    all.attempts.extend(part.attempts);
    all.usage.extend(part.usage);
    all.audits.extend(part.audits);
    all.unread.extend(part.unread);
}

/// ONE UNIT, one dialect, non-stream: an OpenAI caller on `route` (`path`, asking `request`) served by
/// an OpenAI member. The far end answers `status` with `body` in `chunk`-byte pieces, then its end; a
/// failure is the walk's last (P_EXHAUSTED writes it). Answers everything the plane told core, from the
/// arrival to the unit's end.
fn same_dialect_unit(
    port: &Arc<dyn PlanePort>,
    (route, path, request): (u32, &str, &[u8]),
    status: u16,
    body: &[u8],
    chunk: usize,
) -> Told {
    let mut flight = Flight::open(port, route, "POST", path, JSON, request);
    assert!(flight.told.forward, "{path}: the arrival is forwarded");
    let mut all = std::mem::take(&mut flight.told);
    let attempt = flight.upstream(0, "openai", "gpt-wire", "oa", "{}");
    assert!(
        attempt.attempts.is_empty(),
        "{path}: {:?}",
        attempt.attempts
    );
    absorb(&mut all, attempt);
    let mut head = Reply::new();
    encode_upstream_head(&mut head, status, &pairs(JSON), None, None).expect("a head fits");
    absorb(&mut all, piece(&mut flight, p::P_HEAD, head.as_bytes()));
    for bytes in body.chunks(chunk.max(1)) {
        absorb(&mut all, piece(&mut flight, p::P_BODY, bytes));
    }
    absorb(&mut all, piece(&mut flight, p::P_END, &[]));
    if !(200..=299).contains(&status) {
        absorb(&mut all, flight.exhausted());
    }
    absorb(&mut all, flight.end());
    all
}

/// The chat route of [`same_dialect_unit`].
const CHAT_UNIT: (u32, &str, &[u8]) = (
    route::CHAT,
    "/v1/chat/completions",
    br#"{"model":"gpt","messages":[{"role":"user","content":"hi"}]}"#,
);

/// The embeddings route of [`same_dialect_unit`].
const EMBEDDINGS_UNIT: (u32, &str, &[u8]) = (
    EMBEDDINGS,
    "/v1/embeddings",
    br#"{"model":"gpt","input":["alpha"]}"#,
);

/// The unit stated no usage class but the request fee, and the fee as 1: nothing was estimated, and
/// every USAGE row is SRC_REPORTED (the estimate and floor sources are retired).
fn assert_fee_only(unit: &Told, ctx: &str) {
    assert!(
        unit.usage.iter().all(|(class, ..)| class == "per_request"),
        "{ctx}: no usage class is stated for usage nobody read: {:?}",
        unit.usage
    );
    assert!(
        unit.usage
            .iter()
            .all(|(_, amount, _, source)| *amount == 1 && *source == p::SRC_REPORTED),
        "{ctx}: the fee is 1, reported: {:?}",
        unit.usage
    );
    assert_eq!(unit.usage_of("per_request"), Some(1), "{ctx}: the fee");
}

/// A same-dialect chat body cut before its value ends: the usage tap cannot read it and no usage prefix
/// is recoverable.
const CUT_SHORT_CHAT: &[u8] = br#"{"id":"chatcmpl-cut","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{"index":0,"message":{"role":"assistant","content":"ok"}"#;

/// MONEY, INTERFACE-MOVE rows 11 + 20 (under the cap): a delivered same-dialect 2xx whose usage cannot be
/// read is never estimated. A body the tap could not decode used to bill a floor (output = delivered
/// bytes / 4, at least 1) nobody measured; now the unit states NO usage class, the request fee exactly as
/// before (1), and one USAGE_UNREAD record with UR_UNREADABLE, in every piece size. Chat (the chat
/// reader's tap) and embeddings (the op handler's tap) both.
#[test]
fn an_unreadable_usage_under_the_cap_states_the_fee_and_usage_unread_once() {
    let port = port(CANONICAL);
    for (unit_route, body) in [
        (CHAT_UNIT, b"not json".as_slice()),
        (
            CHAT_UNIT,
            b"not json, but a complete same-dialect answer".as_slice(),
        ),
        (EMBEDDINGS_UNIT, b"not json".as_slice()),
    ] {
        for chunk in [1, 7, body.len()] {
            let ctx = format!(
                "{} {} in {chunk}-byte pieces",
                unit_route.1,
                String::from_utf8_lossy(body)
            );
            let unit = same_dialect_unit(&port, unit_route, 200, body, chunk);
            assert_eq!(unit.status, Some(200), "{ctx}: delivered");
            assert!(unit.ended, "{ctx}: the caller's answer ended");
            assert_fee_only(&unit, &ctx);
            assert_eq!(unit.unread, [p::UR_UNREADABLE], "{ctx}: one USAGE_UNREAD");
        }
    }
}

/// MONEY, INTERFACE-MOVE rows 11 + 20 (over the cap): the one rule holds whatever the size. A
/// same-dialect 2xx body past the usage tap's cap whose root holds no readable usage states no usage
/// class, the fee once, and one USAGE_UNREAD record with UR_TRUNCATED (the tap kept only what fit).
#[test]
fn an_unreadable_usage_over_the_cap_states_the_fee_and_usage_unread_truncated() {
    let port = port(br#"{"format": 2, "limits": {"request_body_max_bytes": 256}}"#);
    let body = format!(
        r#"{{"id":"chatcmpl-big","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}]}}"#,
        "x".repeat(2048)
    );
    let body = body.as_bytes();
    for chunk in [64, 512, body.len()] {
        let ctx = format!("over the cap in {chunk}-byte pieces");
        let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body, chunk);
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert!(unit.ended, "{ctx}: the caller's answer ended");
        assert_eq!(unit.body, body, "{ctx}: the body relays verbatim");
        assert_fee_only(&unit, &ctx);
        assert_eq!(unit.unread, [p::UR_TRUNCATED], "{ctx}: one USAGE_UNREAD");
    }
}

/// A readable usage block states its figures and no USAGE_UNREAD; a failed (non-2xx) answer, even one
/// whose body is unreadable, states no fee and no USAGE_UNREAD.
#[test]
fn a_readable_or_failed_answer_states_no_usage_unread() {
    let port = port(CANONICAL);
    let readable = br#"{"id":"chatcmpl-ok","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#;
    let unit = same_dialect_unit(&port, CHAT_UNIT, 200, readable, readable.len());
    assert_eq!(unit.usage_of("output"), Some(2), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("per_request"), Some(1), "the fee");
    assert!(unit.unread.is_empty(), "{:?}", unit.unread);
    for body in [
        br#"{"error":{"message":"boom","type":"server_error"}}"#.as_slice(),
        CUT_SHORT_CHAT,
        b"not json".as_slice(),
    ] {
        let ctx = String::from_utf8_lossy(body).into_owned();
        let unit = same_dialect_unit(&port, CHAT_UNIT, 500, body, body.len());
        assert!(unit.unread.is_empty(), "500 {ctx}: {:?}", unit.unread);
        assert_eq!(unit.usage_of("per_request"), None, "500 {ctx}: no fee");
    }
}

/// MONEY, INTERFACE-MOVE rows 11 + 20: a same-dialect body the far end cut before its value ended (the
/// transfer stopped short of the usage block) is the answer cut before its usage arrived: the fee, no
/// usage class, and one USAGE_UNREAD record with UR_TRUNCATED, in every piece size.
#[test]
fn a_body_cut_short_states_the_fee_and_usage_unread_truncated() {
    let port = port(CANONICAL);
    for chunk in [1, 7, CUT_SHORT_CHAT.len()] {
        let ctx = format!("a cut-short chat body in {chunk}-byte pieces");
        let unit = same_dialect_unit(&port, CHAT_UNIT, 200, CUT_SHORT_CHAT, chunk);
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert_fee_only(&unit, &ctx);
        assert_eq!(unit.unread, [p::UR_TRUNCATED], "{ctx}: one USAGE_UNREAD");
    }
}

/// ONE STREAMED UNIT, one dialect: an OpenAI chat caller asking a stream, served by an OpenAI member
/// that sends `frames` as its SSE body, then `terminal` (P_END, or P_ERROR: the transfer was cut).
/// Answers everything the plane told core, from the arrival to the unit's end.
fn same_dialect_stream(port: &Arc<dyn PlanePort>, frames: &[&[u8]], terminal: u32) -> Told {
    let mut flight = Flight::open(
        port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"gpt","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert!(flight.told.forward, "the arrival is forwarded");
    let mut all = std::mem::take(&mut flight.told);
    absorb(
        &mut all,
        flight.upstream(0, "openai", "gpt-wire", "oa", "{}"),
    );
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    absorb(&mut all, piece(&mut flight, p::P_HEAD, head.as_bytes()));
    for frame in frames {
        absorb(&mut all, piece(&mut flight, p::P_BODY, frame));
    }
    let mut payload = Reply::new();
    if terminal == p::P_ERROR {
        encode_refusal(
            &mut payload,
            503,
            refused::R_NO_ROUTE,
            "upstream transfer cut",
        )
        .expect("a refusal fits");
    }
    absorb(&mut all, piece(&mut flight, terminal, payload.as_bytes()));
    absorb(&mut all, flight.end());
    all
}

const STREAM_TEXT: &[u8] = b"data: {\"id\":\"chatcmpl-s\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-wire\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";
const STREAM_STOP: &[u8] = b"data: {\"id\":\"chatcmpl-s\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-wire\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const STREAM_USAGE: &[u8] = b"data: {\"id\":\"chatcmpl-s\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-wire\",\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n";
const STREAM_DONE: &[u8] = b"data: [DONE]\n\n";

/// MONEY, INTERFACE-MOVE rows 11 + 20: a stream the far end's transfer cut (P_ERROR) before any usage
/// arrived states the fee, no usage class (never a guess over the bytes relayed), and one USAGE_UNREAD
/// record with UR_TRUNCATED.
#[test]
fn a_stream_cut_before_its_usage_states_usage_unread_truncated() {
    let port = port(CANONICAL);
    let unit = same_dialect_stream(&port, &[STREAM_TEXT], p::P_ERROR);
    assert_eq!(unit.status, Some(200), "delivered");
    assert_fee_only(&unit, "a cut stream");
    assert_eq!(unit.unread, [p::UR_TRUNCATED], "one USAGE_UNREAD");
}

/// MONEY, INTERFACE-MOVE rows 11 + 20: a stream that ended cleanly and never carried a usage block
/// states the fee, no usage class, and one USAGE_UNREAD record with UR_UNREADABLE.
#[test]
fn a_stream_without_usage_states_usage_unread_unreadable() {
    let port = port(CANONICAL);
    let unit = same_dialect_stream(&port, &[STREAM_TEXT, STREAM_STOP, STREAM_DONE], p::P_END);
    assert_eq!(unit.status, Some(200), "delivered");
    assert_fee_only(&unit, "a stream without usage");
    assert_eq!(unit.unread, [p::UR_UNREADABLE], "one USAGE_UNREAD");
}

/// A stream whose far end reported its usage states exactly the reported figures (SRC_REPORTED) and no
/// USAGE_UNREAD, whether it ended cleanly or was cut after the usage arrived.
#[test]
fn a_stream_with_reported_usage_states_it_unchanged_and_no_usage_unread() {
    let port = port(CANONICAL);
    for terminal in [p::P_END, p::P_ERROR] {
        let unit = same_dialect_stream(
            &port,
            &[STREAM_TEXT, STREAM_STOP, STREAM_USAGE, STREAM_DONE],
            terminal,
        );
        assert_eq!(
            unit.usage_of("input"),
            Some(3),
            "{terminal}: {:?}",
            unit.usage
        );
        assert_eq!(
            unit.usage_of("output"),
            Some(2),
            "{terminal}: {:?}",
            unit.usage
        );
        assert!(
            unit.usage
                .iter()
                .all(|(.., source)| *source == p::SRC_REPORTED),
            "{terminal}: {:?}",
            unit.usage
        );
        assert!(unit.unread.is_empty(), "{terminal}: {:?}", unit.unread);
    }
}

/// ONE TRANSLATED STREAMED UNIT: an OpenAI chat caller asking a stream, served by an Anthropic member that
/// sends `frames` as its SSE body, then `terminal` (P_END, or P_ERROR: the transfer was cut). Answers
/// everything the plane told core, from the arrival to the unit's end.
fn anthropic_stream_unit(port: &Arc<dyn PlanePort>, frames: &[&[u8]], terminal: u32) -> Told {
    let mut flight = Flight::open(
        port,
        route::CHAT,
        "POST",
        "/v1/chat/completions",
        JSON,
        br#"{"model":"claude","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    assert!(flight.told.forward, "the arrival is forwarded");
    let mut all = std::mem::take(&mut flight.told);
    absorb(
        &mut all,
        flight.upstream(0, "anthropic", "claude-wire", "an", "{}"),
    );
    let mut head = Reply::new();
    encode_upstream_head(
        &mut head,
        200,
        &pairs(&[("content-type", "text/event-stream")]),
        None,
        None,
    )
    .expect("a head fits");
    absorb(&mut all, piece(&mut flight, p::P_HEAD, head.as_bytes()));
    for frame in frames {
        absorb(&mut all, piece(&mut flight, p::P_BODY, frame));
    }
    let mut payload = Reply::new();
    if terminal == p::P_ERROR {
        encode_refusal(
            &mut payload,
            503,
            refused::R_NO_ROUTE,
            "upstream transfer cut",
        )
        .expect("a refusal fits");
    }
    absorb(&mut all, piece(&mut flight, terminal, payload.as_bytes()));
    absorb(&mut all, flight.end());
    all
}

/// Anthropic's `message_start`: the input count and the output so far (the final output count rides the
/// later `message_delta`).
const ANTHROPIC_START: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-wire\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n";
const ANTHROPIC_TEXT: &[u8] = b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n";
/// A frame naming one key twice: the Anthropic reader refuses it and the translation ends there (the stream
/// ends interrupted, `stream-translate-abort`); nothing after it is read.
const ANTHROPIC_DUPLICATE_KEY: &[u8] = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n";

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l2): a CUT metered success states ONE USAGE_UNREAD UR_TRUNCATED
/// also when part of its usage was read: the rows read stand as stated (input 10, output 1 from
/// `message_start`), and the mark says the final report (`message_delta`) never came. Partial and unmarked
/// would be a silent undercharge.
#[test]
fn a_stream_cut_after_part_of_its_usage_states_the_rows_read_and_usage_unread_truncated() {
    let port = port(CANONICAL);
    let unit = anthropic_stream_unit(&port, &[ANTHROPIC_START, ANTHROPIC_TEXT], p::P_ERROR);
    assert_eq!(unit.status, Some(200), "delivered");
    assert_eq!(unit.usage_of("input"), Some(10), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("output"), Some(1), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("per_request"), Some(1), "the fee");
    assert!(
        unit.usage
            .iter()
            .all(|(.., source)| *source == p::SRC_REPORTED),
        "{:?}",
        unit.usage
    );
    assert_eq!(
        unit.unread,
        [p::UR_TRUNCATED],
        "one USAGE_UNREAD, beside the rows read"
    );
}

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l2): a stream that ended interrupted (its translation stopped
/// at a frame it could not read: `stream-translate-abort`) before any usage arrived was cut before its usage:
/// the fee, no usage class, and ONE USAGE_UNREAD UR_TRUNCATED, not UR_UNREADABLE.
#[test]
fn a_stream_that_ended_interrupted_before_its_usage_states_usage_unread_truncated() {
    let port = port(CANONICAL);
    let unit = anthropic_stream_unit(&port, &[ANTHROPIC_DUPLICATE_KEY], p::P_END);
    assert_eq!(unit.status, Some(200), "delivered");
    assert_fee_only(&unit, "an interrupted stream");
    assert_eq!(
        unit.unread,
        [p::UR_TRUNCATED],
        "one USAGE_UNREAD, truncated, not unreadable"
    );
}

/// Anthropic's final report and its own terminal: the text block's close, `message_delta` (the final
/// output count) and `message_stop`.
const ANTHROPIC_FINAL: &[u8] = b"event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l6 + (b)): source_ended is one fact for every dialect served. An
/// answer that read rows but whose far end never reached its own terminal (the transfer ended without it) was
/// interrupted: the rows read stand as stated and ONE USAGE_UNREAD UR_TRUNCATED says the final report never
/// came. An Anthropic stream that read only `message_start` (input 10, output 1); an OpenAI chat stream that read
/// its usage chunk but never its `[DONE]`.
#[test]
fn an_answer_that_read_rows_but_not_its_far_ends_terminal_states_usage_unread_truncated() {
    let port = port(CANONICAL);
    for (ctx, unit, input, output) in [
        (
            "anthropic, message_start only",
            anthropic_stream_unit(&port, &[ANTHROPIC_START, ANTHROPIC_TEXT], p::P_END),
            10,
            1,
        ),
        (
            "openai chat, usage read, no [DONE]",
            same_dialect_stream(&port, &[STREAM_TEXT, STREAM_STOP, STREAM_USAGE], p::P_END),
            3,
            2,
        ),
    ] {
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert_eq!(
            unit.usage_of("input"),
            Some(input),
            "{ctx}: {:?}",
            unit.usage
        );
        assert_eq!(
            unit.usage_of("output"),
            Some(output),
            "{ctx}: {:?}",
            unit.usage
        );
        assert_eq!(unit.usage_of("per_request"), Some(1), "{ctx}: the fee");
        assert_eq!(
            unit.unread,
            [p::UR_TRUNCATED],
            "{ctx}: one USAGE_UNREAD, beside the rows read"
        );
    }
}

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l6 + (a)): no mark after the far end's own terminal, in every
/// dialect. An Anthropic stream whose `message_stop` was read and whose transfer was cut after it states its
/// final report (input 10, output 5) and no USAGE_UNREAD, as an OpenAI chat stream cut after its `[DONE]` does.
#[test]
fn a_stream_cut_after_its_far_ends_own_terminal_states_no_usage_unread() {
    let port = port(CANONICAL);
    let unit = anthropic_stream_unit(
        &port,
        &[ANTHROPIC_START, ANTHROPIC_TEXT, ANTHROPIC_FINAL],
        p::P_ERROR,
    );
    assert_eq!(unit.status, Some(200), "delivered");
    assert_eq!(unit.usage_of("input"), Some(10), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("output"), Some(5), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("per_request"), Some(1), "the fee");
    assert!(
        unit.unread.is_empty(),
        "no mark after message_stop: {:?}",
        unit.unread
    );
}

/// A same-dialect chat answer whose far end REPORTS zero in every count it states.
const ZERO_USAGE_CHAT: &[u8] = br#"{"id":"chatcmpl-zero","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}"#;
/// A same-dialect chat answer whose far end reports a usage block holding only its zero total (a far end
/// that leaves its zero counts out).
const ZERO_TOTAL_CHAT: &[u8] = br#"{"id":"chatcmpl-zero","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":{"total_tokens":0}}"#;

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l3): a far end that REPORTS zero is read. A usage block that is
/// present states its zero rows (the counts it names, as reported) and NO USAGE_UNREAD, whether it names its
/// zero counts or only its zero total; only an answer with no usage block at all is unread. Never a false
/// degraded row per call.
#[test]
fn a_far_end_that_reports_zero_is_read_its_zero_rows_stand_and_no_usage_unread() {
    let port = port(CANONICAL);
    for body in [ZERO_USAGE_CHAT, ZERO_TOTAL_CHAT] {
        for chunk in [1, 7, body.len()] {
            let ctx = format!(
                "{} in {chunk}-byte pieces",
                String::from_utf8_lossy(&body[body.len() - 64..])
            );
            let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body, chunk);
            assert_eq!(unit.status, Some(200), "{ctx}: delivered");
            assert_eq!(unit.usage_of("per_request"), Some(1), "{ctx}: the fee");
            assert!(
                unit.usage.iter().all(|(class, amount, _, source)| {
                    *source == p::SRC_REPORTED && (class == "per_request" || *amount == 0)
                }),
                "{ctx}: zero rows as reported: {:?}",
                unit.usage
            );
            assert!(
                unit.unread.is_empty(),
                "{ctx}: a reported zero is read: {:?}",
                unit.unread
            );
        }
    }
    let unit = same_dialect_unit(
        &port,
        CHAT_UNIT,
        200,
        ZERO_USAGE_CHAT,
        ZERO_USAGE_CHAT.len(),
    );
    assert_eq!(unit.usage_of("input"), Some(0), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("output"), Some(0), "{:?}", unit.usage);
}

/// [`ZERO_TOTAL_CHAT`] with one stray closing brace after its root: the usage tap cannot read the body (a
/// faulted tap, bad JSON), while the dialect's own root scan still finds the usage block naming its zero total.
const FAULTED_ZERO_TOTAL_CHAT: &[u8] = br#"{"id":"chatcmpl-zero","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{"index":0,"message":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":{"total_tokens":0}}}"#;

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l7): a faulted tap never takes l3's block-present excuse. A body
/// the usage tap could not read states the fee, no usage class and ONE USAGE_UNREAD UR_UNREADABLE, even when
/// the root scan finds a usage block that reads nothing: only a tap that read the block is excused (l3).
#[test]
fn a_faulted_tap_never_takes_the_block_present_excuse() {
    let port = port(CANONICAL);
    let body = FAULTED_ZERO_TOTAL_CHAT;
    for chunk in [1, 7, body.len()] {
        let ctx = format!("a faulted tap over a zero-total block in {chunk}-byte pieces");
        let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body, chunk);
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert!(unit.ended, "{ctx}: the caller's answer ended");
        assert_fee_only(&unit, &ctx);
        assert_eq!(
            unit.unread,
            [p::UR_UNREADABLE],
            "{ctx}: one USAGE_UNREAD, the faulted tap takes no excuse"
        );
    }
}

/// A same-dialect embeddings answer with one stray closing brace after its root: the operation's usage tap
/// cannot parse it (a faulted tap, decode) and its reader refuses it, while the usage block recovered from
/// the bytes in hand names only its zero total: it reads nothing.
const FAULTED_ZERO_TOTAL_EMBEDDINGS: &[u8] = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.5]}],"model":"gpt-wire","usage":{"total_tokens":0}}}"#;

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l8): "a faulted tap or refused body whose recovered usage reads
/// nothing is unread, never a silent zero." A non-chat answer (embeddings, the operation's own tap) whose
/// tap faulted and whose recovered usage reads nothing states the fee, no usage class and ONE USAGE_UNREAD
/// UR_UNREADABLE (the body is complete, not cut short).
#[test]
fn a_faulted_non_chat_tap_whose_recovered_usage_reads_nothing_is_unread() {
    let port = port(CANONICAL);
    let body = FAULTED_ZERO_TOTAL_EMBEDDINGS;
    for chunk in [1, 7, body.len()] {
        let ctx =
            format!("a faulted embeddings tap over a zero-total block in {chunk}-byte pieces");
        let unit = same_dialect_unit(&port, EMBEDDINGS_UNIT, 200, body, chunk);
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert!(unit.ended, "{ctx}: the caller's answer ended");
        assert_eq!(
            unit.unread,
            [p::UR_UNREADABLE],
            "{ctx}: one USAGE_UNREAD, never a silent zero"
        );
        assert_fee_only(&unit, &ctx);
    }
}

/// MONEY, INTERFACE-MOVE rows 11 + 20 (designer 1A, l8): a body past the usage tap's cap bills only its
/// projected root, which the chat reader refuses (it holds no `choices`). When the usage member was not
/// kept whole (here past the projection's cap, so nothing of it is read) the answer is unread: the fee,
/// no usage class and ONE USAGE_UNREAD UR_TRUNCATED, never a silent zero. A member kept and read whole is
/// read, not recovered (designer 1A, c1:
/// [`an_over_cap_chat_answer_whose_kept_usage_member_reads_whole_is_read_not_recovered`]).
#[test]
fn a_refused_body_over_the_cap_whose_recovered_usage_reads_nothing_is_unread() {
    let port = port(br#"{"format": 2, "limits": {"request_body_max_bytes": 256}}"#);
    let body = format!(
        r#"{{"id":"chatcmpl-big","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{{"total_tokens":0,"note":"{}"}}}}"#,
        "x".repeat(2048),
        "y".repeat(512)
    );
    let body = body.as_bytes();
    for chunk in [64, 512, body.len()] {
        let ctx = format!("a refused zero-total root over the cap in {chunk}-byte pieces");
        let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body, chunk);
        assert_eq!(unit.status, Some(200), "{ctx}: delivered");
        assert!(unit.ended, "{ctx}: the caller's answer ended");
        assert_eq!(unit.body, body, "{ctx}: the body relays verbatim");
        assert_eq!(
            unit.unread,
            [p::UR_TRUNCATED],
            "{ctx}: one USAGE_UNREAD, never a silent zero"
        );
        assert_fee_only(&unit, &ctx);
    }
}

/// MONEY, INTERFACE-MOVE rows 11 + 20 (designer 1A, c1): "an over-cap chat answer whose kept usage member
/// reads whole is read, not recovered" (reported zero stands). A body past the usage tap's cap bills only its
/// projected root; the chat reader refuses that root because the projection keeps no `choices`, which is the
/// projection's refusal, not the answer's. A kept `usage` member the dialect's usage reader reads whole is
/// READ: a present zero block stands as l3 rules under the cap (its zero rows as reported, whether it names
/// its zero counts or only its zero total) and NO USAGE_UNREAD.
#[test]
fn an_over_cap_chat_answer_whose_kept_usage_member_reads_whole_is_read_not_recovered() {
    let port = port(br#"{"format": 2, "limits": {"request_body_max_bytes": 256}}"#);
    for usage in [
        r#"{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}"#,
        r#"{"total_tokens":0}"#,
    ] {
        let body = format!(
            r#"{{"id":"chatcmpl-big","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{usage}}}"#,
            "x".repeat(2048)
        );
        let body = body.as_bytes();
        for chunk in [64, 512, body.len()] {
            let ctx = format!("an over-cap answer with usage {usage} in {chunk}-byte pieces");
            let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body, chunk);
            assert_eq!(unit.status, Some(200), "{ctx}: delivered");
            assert!(unit.ended, "{ctx}: the caller's answer ended");
            assert_eq!(unit.body, body, "{ctx}: the body relays verbatim");
            assert_eq!(unit.usage_of("per_request"), Some(1), "{ctx}: the fee");
            assert!(
                unit.usage.iter().all(|(class, amount, _, source)| {
                    *source == p::SRC_REPORTED && (class == "per_request" || *amount == 0)
                }),
                "{ctx}: zero rows as reported: {:?}",
                unit.usage
            );
            assert!(
                unit.unread.is_empty(),
                "{ctx}: a kept usage member read whole is read, not recovered: {:?}",
                unit.unread
            );
        }
    }
    let body = format!(
        r#"{{"id":"chatcmpl-big","object":"chat.completion","created":0,"model":"gpt-wire","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}}}"#,
        "x".repeat(2048)
    );
    let unit = same_dialect_unit(&port, CHAT_UNIT, 200, body.as_bytes(), body.len());
    assert_eq!(unit.usage_of("input"), Some(0), "{:?}", unit.usage);
    assert_eq!(unit.usage_of("output"), Some(0), "{:?}", unit.usage);
}

/// A complete same-dialect embeddings answer that carries no usage at all.
const EMBEDDINGS_NO_USAGE: &[u8] = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.5]}],"model":"gpt-wire"}"#;

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l4): a complete metered success whose operation answer carries
/// no usage and no open billing (an embeddings answer without `usage`, as Bedrock's and some audio answers
/// are; an empty 2xx body) states the fee, no usage class and ONE USAGE_UNREAD UR_UNREADABLE: never a silent
/// zero.
#[test]
fn a_complete_answer_that_carries_no_usage_states_usage_unread_unreadable() {
    let port = port(CANONICAL);
    for (unit_route, body) in [
        (EMBEDDINGS_UNIT, EMBEDDINGS_NO_USAGE),
        (EMBEDDINGS_UNIT, b"".as_slice()),
        (CHAT_UNIT, b"".as_slice()),
    ] {
        for chunk in [1, 7, body.len()] {
            let ctx = format!(
                "{} {} in {chunk}-byte pieces",
                unit_route.1,
                String::from_utf8_lossy(body)
            );
            let unit = same_dialect_unit(&port, unit_route, 200, body, chunk);
            assert_eq!(unit.status, Some(200), "{ctx}: delivered");
            assert!(unit.ended, "{ctx}: the caller's answer ended");
            assert_fee_only(&unit, &ctx);
            assert_eq!(
                unit.unread,
                [p::UR_UNREADABLE],
                "{ctx}: one USAGE_UNREAD, never a silent zero"
            );
        }
    }
}

/// Core's `Target.upstream` is the configured member's name (busbar-plugin-abi `kinds/plane.rs`
/// `Target`: "upstream = the configured upstream (member) name"; engine `port_upstream.rs`
/// `Candidate::with_admission_target` lends `upstream: &self.upstream`, the walked member), never its
/// provider entry. A model `test-model` served by provider `mock` is the member `test-model`, so
/// `POST /mock/test-model/v1/messages` (engine inbound table V76, e2e_checkpoint_settles) reaches the
/// attempt with upstream `test-model` and must be written upstream, not refused as a misnamed provider.
#[test]
fn adhoc_route_is_written_to_the_member_core_chose_named_for_its_model() {
    const BODY: &[u8] = br#"{"max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    let port = port(CANONICAL);
    let mut flight = Flight::open(
        &port,
        route::ADHOC,
        "POST",
        "/mock/m/v1/messages",
        ANTHROPIC_HEAD,
        BODY,
    );
    assert!(
        flight.told.forward,
        "forwarded: {:?} {}",
        flight.told.status,
        flight.told.text()
    );
    assert_eq!(flight.told.model.as_deref(), Some("m"));
    // Core's walk reached the member `m` (the model's own member), on its provider `mock`.
    let attempt = flight.upstream(0, "anthropic", "m", "m", "{}");
    assert!(
        attempt.attempts.is_empty(),
        "the member core chose is never declined for the path's provider word: {:?}",
        attempt.attempts
    );
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(attempt.up_body.is_some(), "the request is written upstream");
}
