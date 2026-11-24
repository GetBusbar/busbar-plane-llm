// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CF8-LLM-MODEL-OPTIONAL: the OpenAI specification makes the body's `model` optional on `POST
//! /v1/moderations`, `POST /v1/images/generations` and `POST /v1/responses` (the server chooses). The
//! plane chooses nothing on its own: with no `default_models` entry for the operation, a body naming
//! no model is refused at the door exactly as before (400 `Missing required parameter: 'model'.`,
//! nothing forwarded, nothing billed). With one, the arrival is forwarded naming the configured model
//! or pool, exactly as if the body had named it: core judges that name (grant, admission, walk,
//! pricing), the attempt carries the member's wire model, and the usage is the named request's. No
//! other operation takes a default, and a body that names a model keeps its own.
//!
//! Driven through the SDK's safe test host as `tests/v155_routes_a.rs` drives the same routes. No
//! `unsafe`.

use std::sync::Arc;

use busbar_plugin_abi::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::encode_upstream_head;
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::{FactRef, PortError};
use serde_json::Value;

/// `describe::id`: the routes `PlaneReq.route` carries.
const CHAT: u32 = 2;
const RESPONSES: u32 = 3;
const EMBEDDINGS: u32 = 17;
const MODERATIONS: u32 = 18;
const IMAGES: u32 = 19;

const CHAT_PATH: &str = "/v1/chat/completions";
const RESPONSES_PATH: &str = "/v1/responses";
const EMBEDDINGS_PATH: &str = "/v1/embeddings";
const MODERATIONS_PATH: &str = "/v1/moderations";
const IMAGES_PATH: &str = "/v1/images/generations";

/// The block with models and a pool, and no `default_models`: every model-less body stays refused.
const UNCONFIGURED: &[u8] = br#"{"format": 5,
    "models": {"mod": {"provider": "oa"}, "mod-b": {"provider": "oa"},
               "img": {"provider": "oa"}, "resp": {"provider": "oa"}},
    "smart": {"members": ["resp"]}}"#;

/// The same block with a default for each of the three model-optional operations (the responses one a
/// pool).
const CONFIGURED: &[u8] = br#"{"format": 5,
    "models": {"mod": {"provider": "oa"}, "mod-b": {"provider": "oa"},
               "img": {"provider": "oa"}, "resp": {"provider": "oa"}},
    "smart": {"members": ["resp"]},
    "default_models": {"moderations": "mod", "images_generations": "img", "responses": "smart"}}"#;

const JSON: &[(&str, &str)] = &[("content-type", "application/json")];

const MISSING_MODEL: &str = "Missing required parameter: 'model'.";

#[derive(Default)]
struct Told {
    status: Option<u16>,
    body: Vec<u8>,
    forward: bool,
    model: Option<String>,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    usage: Vec<(String, u64, u32)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::Want(code, FactRef::Text(model)) if code == p::W_MEMBER => {
                self.model = Some(model.to_owned());
            }
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Usage {
                class,
                amount,
                source,
                ..
            } => self.usage.push((class.to_owned(), amount, source)),
            _ => {}
        }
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

fn harness() -> Harness {
    Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("default_models: the image was refused: {refusal:?}"))
}

fn port(bag: &[u8]) -> Arc<dyn PlanePort> {
    harness()
        .open_plane("models", bag)
        .unwrap_or_else(|error| panic!("default_models: open: {error:?}"))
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
}

impl Flight {
    fn open(port: &Arc<dyn PlanePort>, route: u32, path: &str, body: &str) -> Flight {
        let heads = pairs(JSON);
        let req = PlaneIn {
            route,
            flags: 0,
            auth: CALLER_HOLDER,
            method: "POST",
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
            .unwrap_or_else(|error| panic!("default_models: request {path}: {}", why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            told,
        }
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached a member speaking `dialect`, sent `model`.
    fn upstream(&mut self, dialect: &str, model: &str) -> Told {
        let target = TargetIn {
            attempt: 0,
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
            .unwrap_or_else(|error| panic!("default_models: upstream: {}", why(&error)));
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
            .unwrap_or_else(|error| panic!("default_models: piece: {}", why(&error)));
        }
        told
    }

    fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("default_models: end: {}", why(&error)));
        told
    }
}

/// The door's missing-model refusal: 400 in the OpenAI envelope with v1.5.5's sentence, nothing
/// forwarded, nothing billed.
fn assert_refused_missing_model(flight: Flight, path: &str) {
    assert!(!flight.told.forward, "{path}: forwarded without a model");
    assert_eq!(
        flight.told.status,
        Some(400),
        "{path}: {}",
        flight.told.text()
    );
    assert_eq!(
        flight.told.json()["error"]["message"],
        MISSING_MODEL,
        "{path}: {}",
        flight.told.text()
    );
    let end = flight.end();
    assert!(end.usage.is_empty(), "{path}: billed: {:?}", end.usage);
}

/// An arrival forwarded naming `model` (the W_MEMBER core judges), nothing answered yet.
fn assert_forwarded_for(flight: &Flight, model: &str, path: &str) {
    assert!(
        flight.told.forward,
        "{path}: the arrival is forwarded, not refused at the door ({:?} {})",
        flight.told.status,
        flight.told.text()
    );
    assert_eq!(flight.told.model.as_deref(), Some(model), "{path}");
    assert!(flight.told.status.is_none(), "{path}: nothing answered yet");
}

/// The attempt went to the far end as `POST <path>` carrying the member's wire model `wire`.
fn assert_sent(attempt: &Told, path: &str, wire: &str) -> Value {
    assert_eq!(attempt.up_method.as_deref(), Some("POST"), "{path}");
    assert!(
        attempt
            .up_path
            .as_deref()
            .is_some_and(|sent| sent.ends_with(path)),
        "{path}: {:?}",
        attempt.up_path
    );
    let sent = attempt.sent();
    assert_eq!(sent["model"], wire, "{path}: {sent}");
    sent
}

/// One moderation through the member `omni-moderation-latest`, answered 200: what the far end was
/// sent, and every usage stated (the answer's and the end's).
fn moderation(port: &Arc<dyn PlanePort>, body: &str, member: &str) -> (Value, Told) {
    let mut flight = Flight::open(port, MODERATIONS, MODERATIONS_PATH, body);
    assert_forwarded_for(&flight, member, MODERATIONS_PATH);
    let attempt = flight.upstream("openai", "omni-moderation-latest");
    let sent = assert_sent(&attempt, MODERATIONS_PATH, "omni-moderation-latest");
    let mut answer = flight.feed(
        200,
        r#"{"id":"modr-1","model":"omni-moderation-latest",
            "results":[{"flagged":false,"categories":{"violence":false},
                        "category_scores":{"violence":0.01}}]}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    let end = flight.end();
    answer.usage.extend(end.usage);
    (sent, answer)
}

/// Unconfigured, the refusal stays: a model-less moderation (and image, and response) is the 400 it
/// always was. The plane never invents a model.
#[test]
fn a_model_less_moderation_is_refused_when_no_default_is_configured() {
    let port = port(UNCONFIGURED);
    for (route, path, body) in [
        (
            MODERATIONS,
            MODERATIONS_PATH,
            r#"{"input":"is this fine?"}"#,
        ),
        (IMAGES, IMAGES_PATH, r#"{"prompt":"a lighthouse"}"#),
        (RESPONSES, RESPONSES_PATH, r#"{"input":"hello"}"#),
    ] {
        assert_refused_missing_model(Flight::open(&port, route, path, body), path);
    }
}

/// Configured, a model-less moderation routes to the default exactly as a body naming it does: the
/// same member for core to judge, the same bytes to the far end (the member's wire model spliced in),
/// the same usage.
#[test]
fn a_model_less_moderation_routes_to_the_configured_default_as_if_named() {
    let port = port(CONFIGURED);
    let (defaulted_sent, defaulted) = moderation(&port, r#"{"input":"is this fine?"}"#, "mod");
    let (named_sent, named) =
        moderation(&port, r#"{"model":"mod","input":"is this fine?"}"#, "mod");
    assert_eq!(defaulted_sent, named_sent, "the far end reads one request");
    assert_eq!(defaulted_sent["input"], "is this fine?");
    assert_eq!(
        defaulted.usage, named.usage,
        "the usage is exactly the named model's"
    );
    assert!(
        defaulted
            .usage
            .iter()
            .any(|(class, ..)| class == "per_request"),
        "the delivered request carries its fee: {:?}",
        defaulted.usage
    );
}

/// Configured, a model-less image generation and a model-less response route to their own defaults (a
/// pool for responses), each attempt carrying its member's wire model.
#[test]
fn a_model_less_image_and_response_route_to_their_own_defaults() {
    let port = port(CONFIGURED);
    let mut images = Flight::open(
        &port,
        IMAGES,
        IMAGES_PATH,
        r#"{"prompt":"a lighthouse","n":1}"#,
    );
    assert_forwarded_for(&images, "img", IMAGES_PATH);
    let attempt = images.upstream("openai", "dall-e-2");
    let sent = assert_sent(&attempt, IMAGES_PATH, "dall-e-2");
    assert_eq!(sent["prompt"], "a lighthouse");
    let answer = images.feed(
        200,
        r#"{"created":1700000000,"data":[{"url":"https://images.example/1"}]}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    let _ = images.end();

    let mut responses = Flight::open(&port, RESPONSES, RESPONSES_PATH, r#"{"input":"hello"}"#);
    assert_forwarded_for(&responses, "smart", RESPONSES_PATH);
    let attempt = responses.upstream("responses", "gpt-4o-mini");
    let sent = assert_sent(&attempt, RESPONSES_PATH, "gpt-4o-mini");
    assert_eq!(sent["input"], "hello");
}

/// A body that names its model keeps it: the default is read only when the body names none.
#[test]
fn a_body_naming_a_model_keeps_it_over_the_default() {
    let port = port(CONFIGURED);
    let flight = Flight::open(
        &port,
        MODERATIONS,
        MODERATIONS_PATH,
        r#"{"model":"mod-b","input":"hi"}"#,
    );
    assert_forwarded_for(&flight, "mod-b", MODERATIONS_PATH);
}

/// Exactly the three operations: with every default configured, a model-less chat completion and a
/// model-less embedding stay refused; a `model` written empty, null or not a string is no request for
/// the default and stays refused too.
#[test]
fn no_other_operation_and_no_malformed_model_takes_a_default() {
    let port = port(CONFIGURED);
    for (route, path, body) in [
        (
            CHAT,
            CHAT_PATH,
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        (EMBEDDINGS, EMBEDDINGS_PATH, r#"{"input":"alpha"}"#),
        (
            MODERATIONS,
            MODERATIONS_PATH,
            r#"{"model":"","input":"hi"}"#,
        ),
        (
            MODERATIONS,
            MODERATIONS_PATH,
            r#"{"model":null,"input":"hi"}"#,
        ),
        (IMAGES, IMAGES_PATH, r#"{"model":7,"prompt":"x"}"#),
    ] {
        assert_refused_missing_model(Flight::open(&port, route, path, body), path);
    }
}

/// A default the block does not serve, or one for an operation the specification does not make
/// model-optional, is refused when the instance opens: nothing is guessed at request time.
#[test]
fn a_default_nothing_serves_or_for_another_operation_refuses_the_open() {
    for bag in [
        br#"{"format": 5, "models": {"mod": {"provider": "oa"}},
             "default_models": {"moderations": "nope"}}"#
            .as_slice(),
        br#"{"format": 5, "models": {"mod": {"provider": "oa"}},
             "default_models": {"chat": "mod"}}"#,
        br#"{"format": 5, "models": {"mod": {"provider": "oa"}},
             "default_models": {"responses": ""}}"#,
    ] {
        let opened = harness().open_plane("models", bag);
        assert!(
            opened.is_err(),
            "opened with {}",
            String::from_utf8_lossy(bag)
        );
    }
}
