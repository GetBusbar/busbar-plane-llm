// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Safe native plane session mechanics shared by source-owned assertions.

use std::sync::Arc;

use busbar_plugin_abi::fail::fact;
use busbar_plugin_abi::plane::AUTH_PRINCIPAL;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_loader::ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_plugin_loader::ports::{FactRef, PortError};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use serde_json::Value;

/// `describe::id`: the routes `PlaneReq.route` carries.
pub mod route {
    pub const MESSAGES: u32 = 1;
    pub const CHAT: u32 = 2;
    pub const RESPONSES: u32 = 3;
    pub const COHERE: u32 = 4;
    pub const GEMINI_BETA: u32 = 5;
    pub const BEDROCK: u32 = 7;
}

pub const CANONICAL: &[u8] = br#"{"format": 2}"#;

// ---- what the plane told core ----

#[derive(Clone, Default)]
pub struct Told {
    pub body: Vec<u8>,
    pub forward: bool,
    pub max_tokens: Option<u32>,
    pub up_body: Option<Vec<u8>>,
    pub conversation: Option<Value>,
    pub total_chars: usize,
    pub message_count: usize,
    pub end_user: Option<String>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Conversation(bytes) => {
                self.conversation = Some(serde_json::from_slice(bytes).expect("conversation JSON"))
            }
            PlaneOut::Fact(code, FactRef::U(n)) if code == fact::PJ_TOTAL_CHARS => {
                self.total_chars = usize::try_from(n).expect("projection count fits usize")
            }
            PlaneOut::Fact(code, FactRef::U(n)) if code == fact::PJ_MESSAGE_COUNT => {
                self.message_count = usize::try_from(n).expect("projection count fits usize")
            }
            PlaneOut::Fact(code, FactRef::Text(user)) if code == fact::PJ_END_USER => {
                self.end_user = Some(user.to_owned())
            }

            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::Fact(code, FactRef::U(n)) if code == fact::PJ_MAX_TOKENS => {
                self.max_tokens = Some(u32::try_from(n).expect("projected cap fits u32"));
            }
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            _ => {}
        }
    }

    pub fn text(&self) -> String {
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

pub fn port(config: &[u8]) -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_llm::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("source proofs: the image was refused: {refusal:?}"));
    harness
        .open_plane("llm", config)
        .unwrap_or_else(|error| panic!("source proofs: open: {error:?}"))
}

pub const JSON: &[(&str, &str)] = &[("content-type", "application/json")];
pub const ANTHROPIC_HEAD: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("anthropic-version", "2023-06-01"),
];

fn pairs<'a>(head: &[(&'a str, &'a str)]) -> Vec<Pair<'a>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// One request in flight.
pub struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    pub told: Told,
}

impl Flight {
    pub fn open_flags(
        port: &Arc<dyn PlanePort>,
        route: u32,
        method: &str,
        path: &str,
        head: &[(&str, &str)],
        body: &[u8],
        flags: u32,
    ) -> Flight {
        let heads = pairs(head);

        let req = PlaneIn {
            route,
            flags,
            auth: AUTH_PRINCIPAL,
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
            .request(&req, body, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("source proofs: request {path}: {}", why(&error)));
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
    pub fn upstream(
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
            dialect,
            model,
            base_path: "",
            upstream,
            provider,
            params: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("source proofs: upstream: {}", why(&error)));
        told
    }

    pub fn rewrite(&mut self, conversation: &[u8]) -> Told {
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.rewrite(self.session(), conversation, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("rewrite: {}", why(&error)));
        told
    }

    pub fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("source proofs: end: {}", why(&error)));
        told
    }
}
