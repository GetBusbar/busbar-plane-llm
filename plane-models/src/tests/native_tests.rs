// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Native Gemini Interactions on the MIN-3 intents (`crate::plane::native`), their pure seams: the
//! record a run is stored under, the binding it pins, the class names its usage is observed under, the
//! core answers a FROM_CORE piece carries, and the plane's own fail-closed answers. The intent flows
//! (WORK, OBS_SCOPE, LOOKUP, deferred FORWARD, OBSERVE) run in the plugin crate's `tests/flows.rs`.

use super::*;
use crate::common::tree::{self, json, JsonValueMutTrait, Value};
use busbar_plugin_abi::records::Reply;

fn record() -> Record {
    Record {
        v: 1,
        model: "gemini-live".to_owned(),
        upstream: "google-a".to_owned(),
        wire_model: "gemini-2.5-pro".to_owned(),
        account_namespace: "acct".to_owned(),
        pricing_mode: "standard".to_owned(),
        scope: "ab".repeat(32),
        id: "interaction-1".to_owned(),
        intent: "intent-1".to_owned(),
        state: "live".to_owned(),
    }
}

#[test]
fn a_record_round_trips_and_refuses_a_member_it_does_not_know() {
    let stored = tree::bytes(&record());
    let read: Record = tree::read_as(&stored);
    assert_eq!(read, record());
    let mut value: Value = tree::read(&stored);
    value["owner"] = json!("someone");
    assert!(
        busbar_contract::json::from_value::<Record>(&value).is_err(),
        "a record carrying an unknown member is not trusted"
    );
    let mut early = busbar_contract::json::to_value(&record()).unwrap();
    let object = early.as_object_mut().unwrap();
    object.remove(&"id");
    object.remove(&"intent");
    let early: Record = busbar_contract::json::from_value(&early).unwrap();
    assert!(
        early.id.is_empty() && early.intent.is_empty(),
        "a run the provider has not yet named reads with no id"
    );
}

#[test]
fn a_live_record_is_unsettled_and_a_final_or_deleted_one_is_settled() {
    assert!(!record().settled());
    for state in ["final", "deleted"] {
        let r = Record {
            state: state.to_owned(),
            ..record()
        };
        assert!(r.settled(), "{state}");
    }
}

/// The binding a stored run pins is the one it was created under: its scope, account, route entry,
/// wire model and tier, with the tier's own classes; a record that does not read as a binding is
/// refused, never re-bound.
#[test]
fn a_records_binding_is_the_one_it_was_created_under() {
    let binding = record().binding().expect("the record binds");
    assert_eq!(binding.scope, [0xab; 32]);
    assert_eq!(binding.pricing_mode, "standard");
    let classes = profiles::text_classes("standard").unwrap();
    assert_eq!(binding.input_class, classes.input);
    assert_eq!(binding.output_class, classes.output);
    assert_eq!(binding.cache_read_class, classes.cache_read);

    let flex = Record {
        pricing_mode: "flex".to_owned(),
        ..record()
    }
    .binding()
    .expect("flex binds");
    assert_eq!(
        flex.input_class,
        profiles::text_classes("flex").unwrap().input
    );

    for broken in [
        Record {
            pricing_mode: "turbo".to_owned(),
            ..record()
        },
        Record {
            scope: "zz".repeat(32),
            ..record()
        },
        Record {
            scope: "ab".to_owned(),
            ..record()
        },
    ] {
        assert!(broken.binding().is_err(), "{broken:?}");
    }
}

/// Usage is observed under class names: the four token classes by index, then the native tier classes
/// from their first index; no other index names a class.
#[test]
fn a_class_index_names_a_token_or_tier_class_and_nothing_else() {
    for (index, name) in describe::TOKEN_CLASSES.iter().enumerate() {
        assert_eq!(class_name(u32::try_from(index).unwrap()), Some(*name));
    }
    for (offset, name) in profiles::CLASSES.iter().enumerate() {
        let index = u32::try_from(profiles::FIRST_CLASS + offset).unwrap();
        assert_eq!(class_name(index), Some(*name));
    }
    let first = u32::try_from(profiles::FIRST_CLASS).unwrap();
    for index in [4, first - 1, first + 6, u32::MAX] {
        assert_eq!(class_name(index), None, "{index}");
    }
}

#[test]
fn record_keys_are_the_prefix_then_the_name() {
    assert_eq!(key(KEY_INTERACTION, "abc"), b"ix/abc");
    assert_eq!(key(KEY_INTENT, "w-1"), b"in/w-1");
}

#[test]
fn a_retained_answer_never_grows_past_its_limit() {
    let mut held = Vec::new();
    append(&mut held, &vec![b'x'; MAX_RESPONSE]).expect("at the limit");
    assert!(append(&mut held, b"y").is_err());
    assert_eq!(held.len(), MAX_RESPONSE, "the refused bytes were not kept");
}

#[test]
fn a_failed_stream_ends_on_one_error_event() {
    let mut bytes = Vec::new();
    error_event("upstream failed", &mut bytes);
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.starts_with("event: error\ndata: "));
    assert!(text.ends_with("\n\n"));
    let data: Value = tree::read_str(
        text.trim_end()
            .strip_prefix("event: error\ndata: ")
            .unwrap(),
    );
    assert_eq!(data["error"]["message"], "upstream failed");
    assert_eq!(data["event_type"], "error");
}

/// 1.5.5's fail-closed answer when core cannot open durable work or custody: 503 `UNAVAILABLE`.
#[test]
fn the_fail_closed_answer_is_gemini_unavailable() {
    let r = unavailable("custody refused");
    assert_eq!(r.status, 503);
    let body: Value = tree::read(&r.body);
    assert_eq!(body["error"]["status"], "UNAVAILABLE");
    assert_eq!(body["error"]["code"], 503);
    assert_eq!(body["error"]["message"], "custody refused");
}

/// A FROM_CORE piece's answers, as the session reads them: the work's status, state, reference and
/// target, the custody scope, the first lookup's value, and every observation receipt.
#[test]
fn core_answers_read_their_work_scope_hit_and_receipts() {
    let mut bytes = Reply::new();
    let mut work_tail = Reply::new();
    work_tail.put_text(tag::WK_REF, "w-1").unwrap();
    work_tail
        .put_text(tag::WK_TARGET, "/_busbar/llm/interactions/w-1")
        .unwrap();
    bytes
        .put_pod_tail(
            tag::WORK_ANS,
            &WorkAns {
                check: CHECK_WORK,
                status: 0,
                state: 1,
                _r: 0,
            },
            work_tail.as_bytes(),
        )
        .unwrap();
    bytes
        .put_pod_tail(
            tag::OBS_SCOPE_ANS,
            &ObsScopeAns {
                check: CHECK_SCOPE,
                status: 0,
            },
            &[7; 32],
        )
        .unwrap();
    let stored = tree::bytes(&record());
    let mut hit = b"ix/interaction-1".to_vec();
    hit.extend_from_slice(&stored);
    bytes
        .put_pod_tail(
            tag::LOOKUP_HIT,
            &LookupHit {
                lookup: 0,
                key_len: 16,
            },
            &hit,
        )
        .unwrap();
    for status in [0, 3] {
        bytes
            .put_pod_tail(tag::OBS_RECEIPT, &ObsReceipt { check: 1, status }, &[])
            .unwrap();
    }
    let answers = read_core(bytes.as_bytes()).unwrap();
    assert_eq!(
        answers.work,
        Some((
            0,
            1,
            Some("w-1".to_owned()),
            Some("/_busbar/llm/interactions/w-1".to_owned())
        ))
    );
    assert_eq!(answers.scope, Some((0, Some([7; 32]))));
    assert_eq!(answers.hit.as_deref(), Some(stored.as_slice()));
    assert_eq!(answers.receipts, [0, 3]);

    let none = read_core(Reply::new().as_bytes()).unwrap();
    assert!(none.work.is_none() && none.scope.is_none() && none.hit.is_none());
}

#[test]
fn rejected_creates_release_only_the_current_runs_work_and_custody() {
    for continuation in [false, true] {
        let mut run = rejection_run(true, continuation);
        let predecessor = run.found.clone();
        let current = run.record.clone();
        let mut out = Reply::new();
        run.status = 0;
        let head = response_head(400);
        run.accept_head(head.as_bytes(), &mut out).unwrap();
        assert!(run.scope.is_none() && run.work_ref.is_none());
        assert_eq!(run.found, predecessor, "the predecessor is untouched");
        assert_eq!(run.record, current, "no stored record is rewritten");
        let rows: Vec<_> = Records::new(out.as_bytes()).map(Result::unwrap).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].tag, tag::OBS_SCOPE);
        let (scope, tail) = rows[0].pod_tail::<ObsScopeRec>().unwrap();
        assert_eq!(scope.op, plane::OBS_CLOSE);
        let scope = Records::new(tail).next().unwrap().unwrap();
        assert_eq!(scope.tag, tag::OBS_SCOPE_ID);
        assert_eq!(scope.body, &[0xcd; 32]);
        assert_eq!(rows[1].tag, tag::WORK);
        let (work, tail) = rows[1].pod_tail::<WorkRec>().unwrap();
        assert_eq!(work.op, plane::WORK_SETTLE);
        let reference = Records::new(tail).next().unwrap().unwrap();
        assert_eq!(reference.tag, tag::WK_REF);
        assert_eq!(reference.text().unwrap(), "new-work");
        let mut again = Reply::new();
        run.release_rejected_create(&mut again).unwrap();
        assert!(again.as_bytes().is_empty());
    }
    let mut get = rejection_run(false, true);
    let mut out = Reply::new();
    get.release_rejected_create(&mut out).unwrap();
    assert!(out.as_bytes().is_empty());
    assert_eq!(get.scope, Some([0xcd; 32]));
    assert_eq!(get.work_ref.as_deref(), Some("new-work"));
}

fn response_head(status: u32) -> Reply {
    let mut head = Reply::new();
    head.put_pod(
        rtag::H_STATUS,
        &busbar_plugin_abi::records::U32Rec {
            value: status,
            _r: 0,
        },
    )
    .unwrap();
    head
}

fn rejection_run(create: bool, continuation: bool) -> Native {
    Native {
        op: if create {
            Operation::Create
        } else {
            Operation::Get {
                id: "interaction-1".into(),
                stream: false,
                last_event_id: None,
            }
        },
        create: create.then(|| Create {
            model: Inline::new("gemini-live").unwrap(),
            pricing_mode: "standard",
            previous_interaction_id: continuation.then(|| Inline::new("interaction-1").unwrap()),
            background: false,
            stream: false,
        }),
        body: Vec::new(),
        recovery: false,
        stage: Stage::Forwarded,
        caller: Vec::new(),
        found: continuation.then(record),
        record: Some(record()),
        work_ref: Some("new-work".into()),
        scope: Some([0xcd; 32]),
        status: 400,
        fields: Vec::new(),
        response: Vec::new(),
        stream: None,
        held: None,
        settles: false,
        refused: None,
    }
}

#[test]
fn response_identity_keeps_multiline_code_and_dollar_text_off_the_tree_path() {
    // A body-sized quoted code answer must not be copied merely to read its short root id.
    let text = "line one\n\tprint(\"$price\")\r\nC:\\tmp\\answer\n".repeat(16_000);
    let body = serde_json::to_vec(&serde_json::json!({
        "id": "interaction-ordinary",
        "output_text": text,
    }))
    .unwrap();
    assert!(!response_id_needs_tree(&body));
    assert_eq!(response_id(&body).as_deref(), Some("interaction-ordinary"));
    for body in [
        br#"{"id":"ordinary","text":"$shell $serde_json::ordinary \n \t \r \b \f \/ \" \\"}"#
            .as_slice(),
        br#"{"id":"first","id":"last","text":"line one\nline two"}"#,
    ] {
        assert!(!response_id_needs_tree(body));
        let prior = serde_json::from_slice::<serde_json::Value>(body).unwrap();
        assert_eq!(response_id(body).as_deref(), prior["id"].as_str());
    }
    // Unicode escapes (including invalid surrogates), special aliases and depth still use serde.
    for body in [
        br#"{"id":"good","text":"\ud800"}"#.as_slice(),
        br#"{"\u0069d":"escaped"}"#,
        br#"{"id":"good","content":{"$serde_json::private::Number":"bad"}}"#,
        br#"{"$serde_json::private::RawValue":"{\"id\":\"embedded\"}"}"#,
    ] {
        assert!(response_id_needs_tree(body));
    }
    let nested = format!(
        "{{\"id\":\"deep\",\"content\":{}0{}}}",
        "[".repeat(65),
        "]".repeat(65)
    );
    assert!(response_id_needs_tree(nested.as_bytes()));
}

#[test]
fn response_identity_matches_the_previous_tree_read_without_retaining_payloads() {
    let mut cases = vec![
        br#"{"$serde_json::private::RawValue":"{\"id\":\"embedded\"}"}"#.to_vec(),
        br#"{"id":"good","content":{"$serde_json::private::Number":"bad"}}"#.to_vec(),
        br#"{"id":"interaction-1"}"#.to_vec(),
        br#" {"\u0069d":"interaction\u002d2","content":{"id":"nested"}} "#.to_vec(),
        br#"{"id":"first","\u0069d":"last"}"#.to_vec(),
        br#"{"id":"first","id":null}"#.to_vec(),
        br#"{"id":false}"#.to_vec(),
        br#"{"id":3}"#.to_vec(),
        br#"{"id":{}}"#.to_vec(),
        br#"{"id":[]}"#.to_vec(),
        br#"{"content":{"id":"nested"}}"#.to_vec(),
        br#"[{"id":"nested"}]"#.to_vec(),
        br#"{"id":""}"#.to_vec(),
        br#"{"id":".."}"#.to_vec(),
        br#"{"id":"bad/id"}"#.to_vec(),
        br#"{"id":"good","content":"\ud800"}"#.to_vec(),
        br#"{"id":"good","content":1e400}"#.to_vec(),
        br#"{"id":"good"} trailing"#.to_vec(),
        br#"{"id":"good","content":"unfinished"#.to_vec(),
        b"{\"id\":\"good\",\"content\":\"\xff\"}".to_vec(),
    ];
    for depth in [126, 127, 128, 129] {
        cases.push(
            format!(
                "{{\"id\":\"good\",\"content\":{}0{}}}",
                "[".repeat(depth),
                "]".repeat(depth)
            )
            .into_bytes(),
        );
    }
    cases.push(format!("{{\"id\":\"{}\"}}", "x".repeat(193)).into_bytes());
    cases.push(
        format!(
            "{{\"id\":\"good\",\"content\":\"{}\",\"files\":[\"{}\"]}}",
            "x".repeat(400_000),
            "y".repeat(400_000)
        )
        .into_bytes(),
    );
    for body in cases {
        let prior = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|id| interactions::valid_id(id));
        assert_eq!(response_id(&body), prior, "body length {}", body.len());
    }
    assert_eq!(
        response_id(br#"{"id":"first","\u0069d":"last"}"#).as_deref(),
        Some("last")
    );
}

#[test]
fn rejected_create_head_releases_before_an_error_body_can_be_cut_or_exceed_the_cap() {
    for continuation in [false, true] {
        for status in [400, 429, 503] {
            for oversized in [false, true] {
                let mut run = rejection_run(true, continuation);
                run.status = 0;
                let predecessor = run.found.clone();
                let head = response_head(status);
                let mut out = Reply::new();
                run.accept_head(head.as_bytes(), &mut out).unwrap();
                assert!(
                    run.scope.is_none() && run.work_ref.is_none(),
                    "released before any body"
                );
                assert_eq!(Records::new(out.as_bytes()).count(), 2);
                // No whole() call: a truncated body never completes; an oversized one is refused.
                if oversized {
                    assert!(append(&mut run.response, &vec![b'x'; MAX_RESPONSE + 1]).is_err());
                } else {
                    append(&mut run.response, b"{\"error\":").unwrap();
                }
                assert!(run.scope.is_none() && run.work_ref.is_none());
                assert_eq!(run.found, predecessor);
                // The whole-response cleanup is harmless after the head has already released.
                let mut whole = Reply::new();
                run.release_rejected_create(&mut whole).unwrap();
                assert!(whole.as_bytes().is_empty());
            }
        }
    }
}

#[test]
fn no_final_rejection_keeps_create_custody_and_work_unresolved() {
    for continuation in [false, true] {
        for status in [0, 100, 103, 200, 202] {
            let mut run = rejection_run(true, continuation);
            run.status = 0;
            let mut out = Reply::new();
            if status != 0 {
                let head = response_head(status);
                run.accept_head(head.as_bytes(), &mut out).unwrap();
            }
            run.release_rejected_create(&mut out).unwrap();
            assert!(out.as_bytes().is_empty(), "status {status}");
            assert_eq!(run.scope, Some([0xcd; 32]));
            assert_eq!(run.work_ref.as_deref(), Some("new-work"));
        }
    }
    let mut get = rejection_run(false, true);
    let head = response_head(404);
    let mut out = Reply::new();
    get.accept_head(head.as_bytes(), &mut out).unwrap();
    assert!(out.as_bytes().is_empty());
    assert_eq!(get.scope, Some([0xcd; 32]));
    assert_eq!(get.work_ref.as_deref(), Some("new-work"));
}
