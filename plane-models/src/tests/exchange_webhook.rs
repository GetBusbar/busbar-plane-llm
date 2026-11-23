// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The OpenAI Responses webhook receiver, ported from the retiring engine crate's
//! `openai_responses_webhook.rs` onto this plane: the instance's own `webhooks` member switches it
//! on, core verifies the sender (the route is CALLER_SIGNED, bound to the operator's auth instances),
//! and the plane reads the delivery and acknowledges it.

use crate::exchange::webhook::{ack, is_receiver, read_event, Event, Webhooks, MALFORMED, PATH};
use crate::migrate::settle;

const ON: &[u8] = br#"{"format":2,"webhooks":{"openai_responses":true}}"#;

fn webhooks(bag: &[u8]) -> Webhooks {
    settle(bag).expect("the bag reads").settings.webhooks
}

#[test]
fn the_receiver_is_off_unless_its_member_switches_it_on() {
    for bag in [
        &b""[..],
        b"{}",
        br#"{"format":2}"#,
        br#"{"webhooks":{}}"#,
        br#"{"format":2,"webhooks":{"openai_responses":false}}"#,
        br#"{"format":2,"webhooks":null}"#,
    ] {
        assert_eq!(
            webhooks(bag),
            Webhooks::default(),
            "{}",
            String::from_utf8_lossy(bag)
        );
    }
}

#[test]
fn switched_on_the_receiver_is_one_core_verified_post_route() {
    assert!(webhooks(ON).openai_responses);
    assert!(
        webhooks(br#"{"webhooks":{"openai_responses":true}}"#).openai_responses,
        "the 1.5.5 section converts with the switch kept"
    );
    let routes: Vec<_> = crate::describe::ROUTES
        .iter()
        .filter(|r| r.path == PATH)
        .collect();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].methods, crate::describe::POST);
    assert_eq!(routes[0].caller, busbar_plugin_abi::plane::CALLER_SIGNED);
    assert_eq!(
        routes[0].flags, 0,
        "a data route, not an admin or catalog one"
    );
    assert_eq!(
        routes[0].admission,
        crate::route_record::Admission::free(),
        "signed: scope none, money none (the unbilled signed-ingress path)"
    );
}

#[test]
fn a_member_that_does_not_read_is_refused_naming_it() {
    use busbar_plugin_abi::fail::refused;
    for bag in [
        &br#"{"format":2,"webhooks":{"openai_respones":true}}"#[..],
        br#"{"webhooks":{"openai_respones":true}}"#,
    ] {
        let err = settle(bag).expect_err("a misspelt receiver is refused, never silently off");
        assert_eq!(err.code(), refused::R_CONFIG);
        assert!(err.text().contains("openai_respones"), "{}", err.text());
    }
    let err = settle(br#"{"format":2,"webhooks":{"openai_responses":"yes"}}"#)
        .expect_err("a wrong-typed switch is refused");
    assert_eq!(err.code(), refused::R_CONFIG);
}

#[test]
fn only_a_post_on_the_exact_path_is_a_delivery() {
    assert!(is_receiver("POST", PATH));
    assert!(!is_receiver("GET", PATH));
    assert!(!is_receiver("POST", "/v1/llm/webhooks/openai/x"));
    assert!(!is_receiver("POST", "/v1/responses"));
}

#[test]
fn a_delivery_is_read_and_acknowledged_with_its_correlation_id() {
    let body = br#"{"id":"evt_1","type":"response.completed","created_at":1719000000,
        "data":{"id":"resp_abc","extra":1},"unknown":true}"#;
    let event = read_event(body).expect("a well-formed delivery reads");
    assert_eq!(
        event,
        Event {
            event_type: "response.completed".into(),
            response_id: "resp_abc".into(),
        }
    );
    let mut acked = Vec::new();
    ack(&event, &mut acked);
    assert_eq!(
        acked,
        br#"{"received":true,"response_id":"resp_abc","type":"response.completed"}"#.to_vec(),
        "the acknowledgement the receiver this ports answered"
    );
}

#[test]
fn a_delivery_missing_or_mistyping_what_it_must_carry_is_refused() {
    for body in [
        &b"not json"[..],
        b"[]",
        br#"{"data":{"id":"resp_1"}}"#,
        br#"{"type":"","data":{"id":"resp_1"}}"#,
        br#"{"type":"response.completed"}"#,
        br#"{"type":"response.completed","data":"resp_1"}"#,
        br#"{"type":"response.completed","data":{"id":""}}"#,
        br#"{"type":"response.completed","data":{"id":7}}"#,
        br#"{"id":7,"type":"response.completed","data":{"id":"resp_1"}}"#,
        br#"{"created_at":"soon","type":"response.completed","data":{"id":"resp_1"}}"#,
    ] {
        assert_eq!(
            read_event(body),
            Err(MALFORMED),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}

/// LEGACY `crates/busbar-llm/src/tests/webhook_tests.rs::body_tolerates_absent_and_unknown_fields`
#[test]
fn a_delivery_without_its_optional_fields_reads_and_a_numeric_type_does_not() {
    let lenient = br#"{"type":"response.failed","data":{"id":"resp_1","status":"failed"},
        "some_future_field":{"nested":true}}"#;
    assert_eq!(
        read_event(lenient),
        Ok(Event {
            event_type: "response.failed".into(),
            response_id: "resp_1".into(),
        })
    );
    assert_eq!(
        read_event(br#"{"type":5,"data":{"id":"resp_1"}}"#),
        Err(MALFORMED)
    );
}
