// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The model admitted at the door is the model the far end is sent: no framing of the request lets
//! a second one past it, and no body the door owns outlives its last holder unwiped.

use crate::common::tree::{self, json, Value};
use crate::exchange::arrive::{arrive, Arrived, Decline, Declined};
use crate::exchange::attempt::{build, relay_request};
use crate::exchange::multipart::multipart_field;
use crate::exchange::shaping::Shaping;

const TRANSCRIPTIONS: &str = "/v1/audio/transcriptions";
const FORM_B: &str = "multipart/form-data; boundary=B";

/// A JSON chat body naming a model other than the pool its path names.
const EXPENSIVE_CHAT: &[u8] =
    br#"{"model":"claude-opus-4","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}"#;

fn arrive_as(target: &str, content_type: &str, body: &[u8]) -> Result<Arrived, Declined> {
    let fields = [(b"content-type".as_slice(), content_type.as_bytes())];
    arrive("POST", target, &fields, body, &())
}

/// Assert the arrival is the caller's 400, for the reason `why`.
fn refused(target: &str, content_type: &str, body: &[u8], why: Decline) {
    match arrive_as(target, content_type, body) {
        Ok(a) => panic!("{target} as {content_type:?}: admitted as {}", a.model),
        Err(d) => assert_eq!(
            (d.why, d.status, d.kind),
            (why, 400, "invalid_request_error"),
            "{target} as {content_type:?}"
        ),
    }
}

/// A form framed by `boundary`, each part its header lines and its value.
fn form(boundary: &str, parts: &[(&str, &str)]) -> Vec<u8> {
    let mut body = String::new();
    for (headers, value) in parts {
        body.push_str(&format!("--{boundary}\r\n{headers}\r\n\r\n{value}\r\n"));
    }
    body.push_str(&format!("--{boundary}--\r\n"));
    body.into_bytes()
}

const MODEL_PART: (&str, &str) = ("Content-Disposition: form-data; name=\"model\"", "cheap");
const FILE_PART: (&str, &str) = (
    "Content-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav",
    "RIFFDATA",
);

/// One `dialect` far end serving pool member `cheap` as `wire`.
fn cheap_lane(dialect: &str, wire: &str) -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": { "far": { "protocol": dialect, "base_url": "https://far.example" } },
        "models": { "cheap": { "provider": "far", "upstream_model": wire } },
        "pools": { "p": { "members": ["cheap"] } }
    })))
    .expect("reads")
}

#[test]
fn a_boundary_longer_than_rfc_2046_admits_is_refused() {
    for len in [71, 500, 8192] {
        let boundary = "b".repeat(len);
        let body = form(&boundary, &[MODEL_PART, FILE_PART]);
        for content_type in [
            format!("multipart/form-data; boundary={boundary}"),
            format!("multipart/form-data; boundary=\"{boundary}\""),
        ] {
            refused(TRANSCRIPTIONS, &content_type, &body, Decline::MissingModel);
            refused(
                "/v1/audio/translations",
                &content_type,
                &body,
                Decline::MissingModel,
            );
        }
    }
}

#[test]
fn every_boundary_length_rfc_2046_admits_is_read() {
    for len in [1, 2, 69, 70] {
        let boundary = "b".repeat(len);
        let body = form(&boundary, &[MODEL_PART, FILE_PART]);
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let arrived = arrive_as(TRANSCRIPTIONS, &content_type, &body).expect("a legal boundary");
        assert_eq!(arrived.model, "cheap", "{len}");
    }
}

#[test]
fn a_boundary_a_far_end_could_trim_or_decode_otherwise_is_refused() {
    for boundary in ["B ", "\u{e9}"] {
        let body = form(boundary, &[MODEL_PART, FILE_PART]);
        let content_type = format!("multipart/form-data; boundary=\"{boundary}\"");
        assert_eq!(
            multipart_field(&content_type, &body, "model"),
            None,
            "{boundary:?}"
        );
    }
    let body = form("B ", &[MODEL_PART, FILE_PART]);
    refused(
        TRANSCRIPTIONS,
        "multipart/form-data; boundary=\"B \"",
        &body,
        Decline::MissingModel,
    );
}

#[test]
fn a_part_that_repeats_its_disposition_cannot_hide_a_second_model() {
    for headers in [
        "Content-Disposition: form-data; name=\"note\"\r\n\
         Content-Disposition: form-data; name=\"model\"",
        "Content-Disposition: form-data; name=\"note\"\r\n\
         X-Note: between\r\n\
         content-disposition : form-data; name=\"model\"",
        "X-Note: a\nContent-Disposition: form-data; name=\"model\"\r\n\
         Content-Disposition: form-data; name=\"note\"",
    ] {
        let body = form("B", &[MODEL_PART, (headers, "expensive"), FILE_PART]);
        refused(TRANSCRIPTIONS, FORM_B, &body, Decline::MissingModel);
        assert_eq!(
            multipart_field(FORM_B, &body, "model"),
            None,
            "the transcription reader refuses the part too: {headers}"
        );
    }
}

#[test]
fn only_form_data_carries_a_transcription_model() {
    let body = form("B", &[MODEL_PART, FILE_PART]);
    for subtype in ["mixed", "related", "alternative", "form-datax"] {
        let content_type = format!("multipart/{subtype}; boundary=B");
        refused(TRANSCRIPTIONS, &content_type, &body, Decline::MissingModel);
    }
}

#[test]
fn a_form_is_no_body_for_a_json_operation() {
    let body = form("B", &[MODEL_PART, FILE_PART]);
    for target in [
        "/v1/chat/completions",
        "/v1/embeddings",
        "/v1/images/generations",
        "/v1/messages",
    ] {
        refused(target, FORM_B, &body, Decline::MissingModel);
    }
}

#[test]
fn a_path_named_pool_refuses_a_body_its_content_type_does_not_call_json() {
    for target in ["/cheap/v1/messages", "/far/cheap/v1/messages"] {
        for content_type in [
            "text/plain",
            "text/plain; charset=utf-8",
            "application/octet-stream",
            "application/jsonp",
            "application/x-www-form-urlencoded",
            FORM_B,
        ] {
            refused(target, content_type, EXPENSIVE_CHAT, Decline::BodyParse);
        }
    }
    refused(
        "/model/cheap/invoke",
        "text/plain",
        br#"{"inputText":"hello"}"#,
        Decline::BodyParse,
    );
}

#[test]
fn a_body_named_model_still_refuses_a_body_that_is_not_called_json() {
    refused(
        "/v1/chat/completions",
        "text/plain",
        br#"{"model":"gpt","messages":[]}"#,
        Decline::MissingModel,
    );
}

#[test]
fn a_path_named_pool_sends_its_own_model_whatever_the_body_names() {
    let shaping = cheap_lane("anthropic", "claude-haiku");
    for content_type in ["application/json", "Application/JSON; charset=utf-8", ""] {
        let arrived =
            arrive_as("/cheap/v1/messages", content_type, EXPENSIVE_CHAT).expect("a JSON body");
        assert_eq!(arrived.model, "cheap", "{content_type:?}");
        assert!(arrived.is_json(), "{content_type:?}");
        let fields = [(b"content-type".as_slice(), content_type.as_bytes())];
        let host = crate::codec::test_host::HOST;
        let sent = build(host, &arrived, &fields, &shaping, "p", "cheap").expect("built");
        let sent: Value = tree::read(&sent.body);
        assert_eq!(sent["model"], "claude-haiku", "{content_type:?}");
    }
}

#[test]
fn a_relay_never_sends_a_body_it_cannot_write_the_lane_model_into() {
    for dialect in ["anthropic", "openai"] {
        let shaping = cheap_lane(dialect, "wire");
        let lane = shaping.lane("cheap").expect("the lane");
        for content_type in ["text/plain", "multipart/mixed; boundary=B"] {
            let refusal = relay_request(lane.shape(), content_type, EXPENSIVE_CHAT)
                .expect_err("the caller's model must not be relayed");
            assert_eq!(
                (refusal.status, refusal.envelope),
                (400, dialect),
                "{content_type}"
            );
            assert!(refusal.audit.is_some(), "{content_type}: audited");
        }
    }
}

/// A `Bytes` over an owner reports itself never unique; one over a plain vector, which nothing
/// wipes, reports itself unique while it has one holder.
#[test]
fn a_body_the_door_owns_is_held_by_an_owner_that_wipes_it() {
    let copied = arrive_as("/cheap/v1/messages", "application/json", EXPENSIVE_CHAT)
        .expect("a borrowed body is copied");
    assert_eq!(copied.body, EXPENSIVE_CHAT);
    assert!(!copied.body.is_unique(), "the door's copy");

    let spliced = arrive_as(
        "/v1beta/models/cheap:generateContent",
        "application/json",
        br#"{"contents":[]}"#,
    )
    .expect("a path-model body is spliced");
    let body: Value = tree::read(&spliced.body);
    assert_eq!(body["model"], "cheap");
    assert!(!spliced.body.is_unique(), "the spliced body");
}
