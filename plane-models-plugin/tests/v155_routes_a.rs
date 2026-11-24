// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The v1.5.5 one-shot routes on the plane interface: `POST /v1/embeddings`, `POST /v1/moderations` and
//! `POST /v1/images/generations`, served as v1.5.5 served them (its `handlers/openai.rs` codecs, its
//! `billing.rs` units), driven through the SDK's safe test host exactly as the kernel's session task drives
//! the plane (request, `upstream` for the member core chose, FROM_UPSTREAM pieces, P_EXHAUSTED, `end`).
//!
//! What v1.5.5 did and these hold: each route names its model in the body and walks core's pools like
//! chat (a body with no model is refused at the door, nothing forwarded); the attempt is written for the
//! member's own dialect, wire model and path; the answer reaches the caller in the OpenAI shape. Money:
//! embeddings bill the far end's input tokens (`Billing::Tokens`), moderation bills no tokens (`Billing::
//! Flat`, the request still metered), a dall-e answer bills its image count (`Billing::Images`) and a
//! gpt-image-1 answer its reported tokens instead; every delivered answer carries the request fee, a
//! failed or refused one carries nothing. Moderation is served only by the OpenAI dialect (1.5.5's other
//! dialects had no moderation handler): a member of another dialect is declined, never sent to.

use std::sync::Arc;

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::{encode_refusal, encode_upstream_head};
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::{FactRef, PortError};
use serde_json::Value;

/// `describe::id`: the routes `PlaneReq.route` carries.
const EMBEDDINGS: u32 = 17;
const MODERATIONS: u32 = 18;
const IMAGES: u32 = 19;
const GEMINI_BETA: u32 = 5;

const EMBEDDINGS_PATH: &str = "/v1/embeddings";
const MODERATIONS_PATH: &str = "/v1/moderations";
const IMAGES_PATH: &str = "/v1/images/generations";

const CANONICAL: &[u8] = br#"{"format": 2}"#;
const JSON: &[(&str, &str)] = &[("content-type", "application/json")];

#[derive(Default)]
struct Told {
    status: Option<u16>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    model: Option<String>,
    stream: bool,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    attempts: Vec<(u32, u32)>,
    usage: Vec<(String, u64, u32)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::Want(code, FactRef::Text(model)) if code == p::W_MEMBER => {
                self.model = Some(model.to_owned());
            }
            PlaneOut::Want(code, FactRef::U(n)) if code == p::W_STREAM => self.stream = n == 1,
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt { verdict, class, .. } => self.attempts.push((verdict, class)),
            PlaneOut::Usage {
                class,
                amount,
                source,
                ..
            } => self.usage.push((class.to_owned(), amount, source)),
            _ => {}
        }
    }

    /// The last USAGE stated for `class` (each states the running total and replaces the last).
    fn usage_of(&self, class: &str) -> Option<u64> {
        self.usage
            .iter()
            .rev()
            .find(|(c, ..)| c == class)
            .map(|(_, amount, _)| *amount)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn sent(&self) -> Value {
        serde_json::from_slice(self.up_body.as_deref().expect("a body for the far end"))
            .expect("the far end's body is JSON")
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
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("v155_routes_a: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", CANONICAL)
        .unwrap_or_else(|error| panic!("v155_routes_a: open: {error:?}"))
}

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
    attempt: u32,
}

impl Flight {
    fn open(port: &Arc<dyn PlanePort>, route: u32, method: &str, path: &str, body: &str) -> Flight {
        let heads = pairs(JSON);
        let req = PlaneIn {
            route,
            flags: 0,
            auth: CALLER_HOLDER,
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
        let mut told = Told::default();
        let session = port
            .request(&req, body.as_bytes(), &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_a: request {path}: {}", why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            told,
            attempt: 0,
        }
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached a member speaking `dialect`, sent `model`.
    fn upstream(&mut self, dialect: &str, model: &str) -> Told {
        let target = TargetIn {
            attempt: self.attempt,
            flags: 0,
            protocol: dialect,
            member: model,
            base_path: "",
            upstream: "member",
            provider: "{}",
            params: &[],
            admission: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_a: upstream: {}", why(&error)));
        told
    }

    /// The far end's answer: a JSON head with `status`, `body`, then its end.
    fn feed(&mut self, status: u16, body: &str) -> Told {
        let mut head = Reply::new();
        encode_upstream_head(&mut head, status, &pairs(JSON), None, None).expect("a head fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        for (flags, piece) in [
            (p::P_HEAD, head.as_bytes()),
            (p::P_BODY, body.as_bytes()),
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
            .unwrap_or_else(|error| panic!("v155_routes_a: piece: {}", why(&error)));
        }
        told
    }

    /// Core's walk ended without a member that served.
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
        .unwrap_or_else(|error| panic!("v155_routes_a: piece(P_EXHAUSTED): {}", why(&error)));
        told
    }

    fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_a: end: {}", why(&error)));
        told
    }
}

/// The far end's answer and the session's end, as one record of what core was told.
fn answered(mut flight: Flight, status: u16, body: &str) -> Told {
    let mut answer = flight.feed(status, body);
    let last = flight.end();
    answer.usage.extend(last.usage);
    answer
}

/// An arrival forwarded for `model`, never streamed, nothing answered yet.
fn assert_forwarded_for(flight: &Flight, model: &str) {
    assert!(
        flight.told.forward,
        "the arrival is forwarded, not refused at the door ({:?} {})",
        flight.told.status,
        flight.told.text()
    );
    assert_eq!(flight.told.model.as_deref(), Some(model));
    assert!(!flight.told.stream, "a one-shot operation never streams");
    assert!(flight.told.status.is_none(), "nothing answered yet");
}

/// The attempt went to the far end as `POST <path>` with no ATTEMPT verdict.
fn assert_sent_to(attempt: &Told, path: &str) {
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(
        attempt
            .up_path
            .as_deref()
            .is_some_and(|p| p.ends_with(path)),
        "{:?}",
        attempt.up_path
    );
}

/// Every stated count is the far end's report.
fn assert_reported(told: &Told) {
    assert!(
        told.usage
            .iter()
            .all(|(_, _, source)| *source == p::SRC_REPORTED),
        "{:?}",
        told.usage
    );
}

// ---- POST /v1/embeddings ----

/// v1.5.5 `OpenAiEmbeddings`: the request is the member's own embeddings request for its wire model, the
/// answer is an OpenAI `list` of `embedding` objects, and it bills `usage.prompt_tokens` as input tokens
/// (`Billing::Tokens`) with the request fee.
#[test]
fn v155_routes_a_embeddings_bill_the_far_ends_input_tokens_and_the_fee() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        EMBEDDINGS,
        "POST",
        EMBEDDINGS_PATH,
        r#"{"model":"emb","input":["alpha","beta"],"encoding_format":"float"}"#,
    );
    assert_forwarded_for(&flight, "emb");

    let attempt = flight.upstream("openai", "text-embedding-3-small");
    assert_sent_to(&attempt, EMBEDDINGS_PATH);
    let sent = attempt.sent();
    assert_eq!(
        sent["model"], "text-embedding-3-small",
        "the member's wire model"
    );
    assert_eq!(sent["input"], serde_json::json!(["alpha", "beta"]));

    let answer = answered(
        flight,
        200,
        r#"{"object":"list","model":"text-embedding-3-small",
            "data":[{"object":"embedding","index":0,"embedding":[0.25,-0.5]},
                    {"object":"embedding","index":1,"embedding":[0.75,1.0]}],
            "usage":{"prompt_tokens":5,"total_tokens":5}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    let body = answer.json();
    assert_eq!(body["object"], "list", "{}", answer.text());
    assert_eq!(body["data"][0]["object"], "embedding");
    assert_eq!(body["data"][1]["index"], 1);
    assert_eq!(
        body["data"][0]["embedding"],
        serde_json::json!([0.25, -0.5])
    );
    assert_eq!(answer.usage_of("input"), Some(5), "{:?}", answer.usage);
    // 1.5.5 billed `output: 0`; the far end states no output count, so none is stated or a zero one.
    assert!(
        matches!(answer.usage_of("output"), None | Some(0)),
        "{:?}",
        answer.usage
    );
    assert_eq!(answer.usage_of("per_request"), Some(1), "the request fee");
    assert_reported(&answer);
}

/// v1.5.5 bridged an OpenAI embeddings caller to a Cohere member through the IR: the attempt is Cohere's
/// own `/v2/embed`, the answer comes back in the OpenAI shape, and Cohere's `meta.billed_units` bill.
#[test]
fn v155_routes_a_embeddings_cross_dialect_reach_a_cohere_member_and_bill_its_units() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        EMBEDDINGS,
        "POST",
        EMBEDDINGS_PATH,
        r#"{"model":"emb","input":"alpha"}"#,
    );
    assert_forwarded_for(&flight, "emb");

    let attempt = flight.upstream("cohere", "embed-v4.0");
    assert_sent_to(&attempt, "/v2/embed");
    let sent = attempt.sent();
    assert_eq!(sent["model"], "embed-v4.0");
    assert_eq!(sent["texts"], serde_json::json!(["alpha"]));

    let answer = answered(
        flight,
        200,
        r#"{"id":"e1","response_type":"embeddings_by_type","texts":["alpha"],
            "embeddings":{"float":[[0.5,0.25]]},
            "meta":{"billed_units":{"input_tokens":4}}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    let body = answer.json();
    assert_eq!(body["object"], "list", "{}", answer.text());
    assert_eq!(body["data"][0]["embedding"], serde_json::json!([0.5, 0.25]));
    assert_eq!(answer.usage_of("input"), Some(4), "{:?}", answer.usage);
    assert_eq!(answer.usage_of("per_request"), Some(1));
    assert_reported(&answer);
}

// ---- POST /v1/moderations ----

/// v1.5.5 `OpenAiModeration`: the far end's `results` reach the caller; moderation is `Billing::Flat`, so
/// no token class is stated, and the delivered request still carries its fee (1.5.5 metered it).
#[test]
fn v155_routes_a_moderations_bill_the_fee_and_no_tokens() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        MODERATIONS,
        "POST",
        MODERATIONS_PATH,
        r#"{"model":"mod","input":"is this fine?"}"#,
    );
    assert_forwarded_for(&flight, "mod");

    let attempt = flight.upstream("openai", "omni-moderation-latest");
    assert_sent_to(&attempt, MODERATIONS_PATH);
    let sent = attempt.sent();
    assert_eq!(sent["model"], "omni-moderation-latest");
    assert_eq!(sent["input"], "is this fine?");

    let answer = answered(
        flight,
        200,
        r#"{"id":"modr-1","model":"omni-moderation-latest",
            "results":[{"flagged":false,"categories":{"violence":false},
                        "category_scores":{"violence":0.01}}]}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    let body = answer.json();
    assert_eq!(body["results"][0]["flagged"], false, "{}", answer.text());
    assert_eq!(body["results"][0]["categories"]["violence"], false);
    for class in ["input", "output", "cache_read", "cache_write", "images"] {
        assert_eq!(answer.usage_of(class), None, "{class}: {:?}", answer.usage);
    }
    assert_eq!(answer.usage_of("per_request"), Some(1), "the request fee");
    assert_reported(&answer);
}

/// 1.5.5 served moderation on the OpenAI dialect only: a member of another dialect is declined (no
/// failover strike) and never sent to; when the walk ends there the caller reads a 4xx and nothing bills.
#[test]
fn v155_routes_a_moderations_are_never_sent_to_a_dialect_without_moderation() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        MODERATIONS,
        "POST",
        MODERATIONS_PATH,
        r#"{"model":"mod","input":"hi"}"#,
    );
    assert_forwarded_for(&flight, "mod");
    let attempt = flight.upstream("anthropic", "claude-wire");
    assert!(
        attempt.up_body.is_none() && attempt.up_method.is_none(),
        "a moderation reached an anthropic far end"
    );
    assert_eq!(attempt.attempts.len(), 1, "{:?}", attempt.attempts);
    assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE);
    let last = flight.exhausted();
    assert!(
        last.status.is_some_and(|s| (400..500).contains(&s)),
        "{:?} {}",
        last.status,
        last.text()
    );
    assert!(last.ended);
    let end = flight.end();
    assert_eq!(end.usage_of("per_request"), None, "nothing is billed");
    assert!(end.usage.is_empty(), "{:?}", end.usage);
}

// ---- POST /v1/images/generations ----

/// v1.5.5 `OpenAiImage`, a dall-e answer: no usage object, so it bills per image (`Billing::Images`, the
/// `images` class) with the request fee, and the images reach the caller.
#[test]
fn v155_routes_a_images_bill_per_image_without_a_usage_object() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        IMAGES,
        "POST",
        IMAGES_PATH,
        r#"{"model":"img","prompt":"a lighthouse","n":2,"size":"1024x1024"}"#,
    );
    assert_forwarded_for(&flight, "img");

    let attempt = flight.upstream("openai", "dall-e-3");
    assert_sent_to(&attempt, IMAGES_PATH);
    let sent = attempt.sent();
    assert_eq!(sent["model"], "dall-e-3");
    assert_eq!(sent["prompt"], "a lighthouse");
    assert_eq!(sent["n"], 2);
    assert_eq!(sent["size"], "1024x1024");

    let answer = answered(
        flight,
        200,
        r#"{"created":1700000000,"data":[{"url":"https://images.example/1"},
                                        {"url":"https://images.example/2"}]}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    let body = answer.json();
    assert_eq!(
        body["data"][0]["url"],
        "https://images.example/1",
        "{}",
        answer.text()
    );
    assert_eq!(body["data"][1]["url"], "https://images.example/2");
    assert_eq!(answer.usage_of("images"), Some(2), "{:?}", answer.usage);
    assert_eq!(
        answer.usage_of("input"),
        None,
        "no token count was reported"
    );
    assert_eq!(answer.usage_of("per_request"), Some(1), "the request fee");
    assert_reported(&answer);
}

fn gemini_image_flight(port: &Arc<dyn PlanePort>) -> Flight {
    let flight = Flight::open(
        port,
        GEMINI_BETA,
        "POST",
        "/v1beta/models/image-alias:predict",
        r#"{"instances":[{"prompt":"a lighthouse"}]}"#,
    );
    assert_forwarded_for(&flight, "image-alias");
    flight
}

#[test]
fn gemini_predict_requests_bytes_only_on_models_that_accept_the_format() {
    let port = port();
    for (model, format) in [
        ("dall-e-2", Some("b64_json")),
        ("dall-e-3", Some("b64_json")),
        ("gpt-image-1", None),
        ("dall-e-3-compatible", None),
    ] {
        let mut flight = gemini_image_flight(&port);
        let attempt = flight.upstream("openai", model);
        assert_sent_to(&attempt, IMAGES_PATH);
        let sent = attempt.sent();
        assert_eq!(sent["model"], model);
        assert_eq!(sent["response_format"].as_str(), format, "{sent}");
        let _ = flight.end();
    }
}

#[test]
fn gemini_predict_labels_openai_images_with_the_reported_format() {
    let port = port();
    for (format, mime, data) in [
        ("jpeg", "image/jpeg", "/9j/2wBDAAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQH/wAALCAABAAEBAREA/8QAJgABAAAAAAAAAAAAAAAAAAAAABABAAAAAAAAAAAAAAAAAAAAAP/aAAgBAQAAPwA//9k="),
        ("webp", "image/webp", "UklGRhoAAABXRUJQVlA4TA0AAAAvAAAAEAcQERGIiP4HAA=="),
    ] {
        let mut flight = gemini_image_flight(&port);
        assert_sent_to(&flight.upstream("openai", "gpt-image-1"), IMAGES_PATH);
        let response = serde_json::json!({"created": 1,"data":[{"b64_json":data}],"output_format":format});
        let answer = answered(flight, 200, &response.to_string());
        assert_eq!(answer.status, Some(200));
        assert_eq!(answer.json()["predictions"],serde_json::json!([{"bytesBase64Encoded":data,"mimeType":mime}]));
    }
}

#[test]
fn gemini_predict_preserves_representable_images_and_empty_arrays() {
    let port = port();
    for (upstream, predictions) in [
        (
            r#"[{"b64_json":"QQ==","url":"https://images.example/1"},
                 {"url":"gs://images.example.com/path/image.png"},
                 {"b64_json":"Qg==","url":"gs://image-bucket/second.png"},
                 {"b64_json":"Qw==","url":"gs://192.168.5.4/x"},
                 {"url":"gs://google-cloud-aiplatform/東京 images/café.png"},
                 {"url":"gs://bucket_name..example.com/.well-known/acme-challenge/caf%C3%A9.png"},
                 {"url":"gs://image-bucket/\u2002"},
                 {"url":"gs://image-bucket/folder/../image\u0085.png"}]"#,
            serde_json::json!([
                {"bytesBase64Encoded":"QQ==","mimeType":"image/png"},
                {"gcsUri":"gs://images.example.com/path/image.png","mimeType":"image/png"},
                {"bytesBase64Encoded":"Qg==","gcsUri":"gs://image-bucket/second.png","mimeType":"image/png"},
                {"bytesBase64Encoded":"Qw==","mimeType":"image/png"},
                {"gcsUri":"gs://google-cloud-aiplatform/東京 images/café.png","mimeType":"image/png"},
                {"gcsUri":"gs://bucket_name..example.com/.well-known/acme-challenge/caf%C3%A9.png","mimeType":"image/png"},
                {"gcsUri":"gs://image-bucket/\u{2002}","mimeType":"image/png"},
                {"gcsUri":"gs://image-bucket/folder/../image\u{0085}.png","mimeType":"image/png"}
            ]),
        ),
        ("[]", serde_json::json!([])),
    ] {
        let mut flight = gemini_image_flight(&port);
        assert_sent_to(&flight.upstream("openai", "dall-e-3"), IMAGES_PATH);
        let answer = answered(flight, 200, &format!(r#"{{"data":{upstream}}}"#));
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        assert_eq!(answer.json()["predictions"], predictions);
        assert_eq!(answer.usage_of("per_request"), Some(1));
        if upstream != "[]" {
            assert_eq!(answer.usage_of("images"), Some(8));
        }
    }
}

#[test]
fn gemini_predict_retries_unrepresentable_image_results_and_bills_the_fallback() {
    let port = port();
    for data in [
        r#"[{"url":"https://images.example/1"}]"#,
        r#"[{"b64_json":"QQ=="},{"url":"https://images.example/1"}]"#,
        r#"[{"url":"gs://image-bucket/"}]"#,
        r#"[{"url":"gs://a/x"}]"#,
        r#"[{"url":"gs://192.168.5.4/x"}]"#,
        r#"[{"url":"gs://.bucket.example.com/x"}]"#,
        r#"[{"url":"gs://bucket+name/x"}]"#,
        r#"[{"url":"gs://010.023.5.004/x"}]"#,
        r#"[{"url":"gs://image-bucket/line\nfeed"}]"#,
        r#"[{"url":"gs://image-bucket/carriage\rreturn"}]"#,
        r#"[{"url":"gs://image-bucket/."}]"#,
        r#"[{"url":"gs://image-bucket/.."}]"#,
        r#"[{"b64_json":"***"}]"#,
    ] {
        let mut flight = gemini_image_flight(&port);
        assert_sent_to(&flight.upstream("openai", "dall-e-3"), IMAGES_PATH);
        let rejected = flight.feed(200, &format!(r#"{{"data":{data}}}"#));
        assert_eq!(rejected.attempts, [(p::ATT_RETRY, p::FC_PROTOCOL)]);
        assert!(rejected.status.is_none() && rejected.body.is_empty());
        assert!(rejected.usage.is_empty(), "{:?}", rejected.usage);

        flight.attempt = 1;
        assert_sent_to(&flight.upstream("openai", "gpt-image-1"), IMAGES_PATH);
        let fallback = answered(flight, 200, r#"{"data":[{"b64_json":"Qg=="}]}"#);
        assert_eq!(fallback.status, Some(200), "{}", fallback.text());
        assert_eq!(
            fallback.json()["predictions"][0]["bytesBase64Encoded"],
            "Qg=="
        );
        assert_eq!(fallback.usage_of("images"), Some(1));
        assert_eq!(fallback.usage_of("per_request"), Some(1));
    }
}

/// v1.5.5 `ImageResp::billing`: a gpt-image-1 answer that reports token usage bills those tokens, and the
/// image count does not bill beside them.
#[test]
fn v155_routes_a_images_bill_reported_tokens_instead_of_the_count() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        IMAGES,
        "POST",
        IMAGES_PATH,
        r#"{"model":"img","prompt":"a lighthouse"}"#,
    );
    assert_forwarded_for(&flight, "img");
    let attempt = flight.upstream("openai", "gpt-image-1");
    assert_sent_to(&attempt, IMAGES_PATH);

    let answer = answered(
        flight,
        200,
        r#"{"created":1700000000,"data":[{"b64_json":"aGVsbG8="}],
            "usage":{"input_tokens":12,"output_tokens":272,"total_tokens":284}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert_eq!(answer.json()["data"][0]["b64_json"], "aGVsbG8=");
    assert_eq!(answer.usage_of("input"), Some(12), "{:?}", answer.usage);
    assert_eq!(answer.usage_of("output"), Some(272));
    assert_eq!(
        answer.usage_of("images"),
        None,
        "the count never bills beside tokens"
    );
    assert_eq!(answer.usage_of("per_request"), Some(1));
    assert_reported(&answer);
}

// ---- the refusals the three routes share ----

/// A body naming no model is refused at the door in the OpenAI envelope (400), nothing is forwarded and
/// nothing bills; a GET on a POST route is the router's 405.
#[test]
fn v155_routes_a_a_request_without_a_model_or_with_the_wrong_method_is_refused_unforwarded() {
    let port = port();
    for (route, path, body) in [
        (EMBEDDINGS, EMBEDDINGS_PATH, r#"{"input":"alpha"}"#),
        (MODERATIONS, MODERATIONS_PATH, r#"{"input":"hi"}"#),
        (IMAGES, IMAGES_PATH, r#"{"prompt":"a lighthouse"}"#),
    ] {
        let flight = Flight::open(&port, route, "POST", path, body);
        assert!(!flight.told.forward, "{path}: forwarded without a model");
        assert_eq!(
            flight.told.status,
            Some(400),
            "{path}: {}",
            flight.told.text()
        );
        assert_eq!(
            flight.told.json()["error"]["type"],
            "invalid_request_error",
            "{path}: {}",
            flight.told.text()
        );
        let end = flight.end();
        assert!(end.usage.is_empty(), "{path}: {:?}", end.usage);

        let flight = Flight::open(&port, route, "GET", path, "");
        assert!(!flight.told.forward, "{path}: GET forwarded");
        assert_eq!(
            flight.told.status,
            Some(405),
            "{path}: {}",
            flight.told.text()
        );
        let end = flight.end();
        assert!(end.usage.is_empty(), "{path}: {:?}", end.usage);
    }
}

/// A far end's failure is not billed: no fee and no units for an answer the caller reads as an error.
#[test]
fn v155_routes_a_a_failed_far_end_bills_nothing() {
    let port = port();
    for (route, path, body) in [
        (
            EMBEDDINGS,
            EMBEDDINGS_PATH,
            r#"{"model":"emb","input":"alpha"}"#,
        ),
        (
            MODERATIONS,
            MODERATIONS_PATH,
            r#"{"model":"mod","input":"hi"}"#,
        ),
        (IMAGES, IMAGES_PATH, r#"{"model":"img","prompt":"x"}"#),
    ] {
        let mut flight = Flight::open(&port, route, "POST", path, body);
        let _ = flight.upstream("openai", "wire");
        let failed = flight.feed(
            400,
            r#"{"error":{"type":"invalid_request_error","message":"bad input"}}"#,
        );
        let mut all = failed;
        if all.status.is_none() {
            all = flight.exhausted();
        }
        assert!(
            all.status.is_some_and(|s| s >= 400),
            "{path}: {:?}",
            all.status
        );
        let end = flight.end();
        assert_eq!(
            end.usage_of("per_request"),
            None,
            "{path}: no fee for a failure"
        );
        assert_eq!(end.usage_of("input"), None, "{path}");
        assert_eq!(end.usage_of("images"), None, "{path}");
    }
}
