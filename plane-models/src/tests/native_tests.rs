// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Native Gemini Interactions on the MIN-3 intents (`crate::plane::native`), their pure seams: the
//! record a run is stored under, the binding it pins, the class names its usage is stated under, the
//! core answers a FROM_CORE piece carries, and the plane's own fail-closed answers. The intent flows
//! (WORK, LOOKUP, deferred FORWARD, USAGE + RUN_USAGE) run in the plugin crate's tests.

use super::*;
use crate::common::tree::{self, json, JsonValueMutTrait, Value};
use busbar_plugin_abi::records::Reply;

fn record() -> Record {
    Record {
        v: RECORD_V,
        model: "gemini-live".to_owned(),
        upstream: "google-a".to_owned(),
        wire_model: "gemini-2.5-pro".to_owned(),
        account_namespace: "acct".to_owned(),
        pricing_mode: "standard".to_owned(),
        work: "work-1".to_owned(),
        id: "interaction-1".to_owned(),
        intent: "intent-1".to_owned(),
        claim_generation: None,
        delete_intent: None,
        content: Content::Untracked,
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

/// The binding a stored run pins is the one it was created under: its run id, account, route entry,
/// wire model and tier, with the tier's own classes; a record that does not read as a binding is
/// refused, never re-bound.
#[test]
fn a_records_binding_is_the_one_it_was_created_under() {
    let binding = record().binding().expect("the record binds");
    assert_eq!(binding.run, "work-1");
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
            work: "w".repeat(129),
            ..record()
        },
    ] {
        assert!(broken.binding().is_err(), "{broken:?}");
    }
}

/// Usage is stated under class names: the four token classes by index, then the native tier classes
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

/// 1.5.5's fail-closed answer when core cannot open durable work: 503 `UNAVAILABLE`.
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
/// target, and the first lookup's value.
#[test]
fn core_answers_read_their_work_and_hit() {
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
    assert_eq!(answers.hit.as_deref(), Some(stored.as_slice()));

    let none = read_core(Reply::new().as_bytes()).unwrap();
    assert!(none.work.is_none() && none.hit.is_none());
}

/// A create's WORK_OPEN states the run's lifetime once (WK_LIFETIME, U32Rec with `_r` 0), within core's
/// 1..=RUN_LIFETIME_MAX_S (30 days).
#[test]
fn a_work_open_states_the_run_lifetime_within_thirty_days() {
    assert!((1..=plane::RUN_LIFETIME_MAX_S).contains(&RUN_LIFETIME_S));
    let mut bytes = Reply::new();
    put_work(
        &mut bytes,
        plane::WORK_OPEN,
        &[(tag::WK_TARGET, "/_busbar/llm/interactions/x")],
        Some(RUN_LIFETIME_S),
    )
    .unwrap();
    let record = Records::new(bytes.as_bytes()).next().unwrap().unwrap();
    assert_eq!(record.tag, tag::WORK);
    let (work, tail) = record.pod_tail::<WorkRec>().unwrap();
    assert_eq!(work.op, plane::WORK_OPEN);
    let lifetimes: Vec<u32> = Records::new(tail)
        .map(|nested| nested.unwrap())
        .filter(|nested| nested.tag == tag::WK_LIFETIME)
        .map(|nested| {
            let rec = nested.pod::<busbar_plugin_abi::records::U32Rec>().unwrap();
            assert_eq!(rec._r, 0);
            rec.value
        })
        .collect();
    assert_eq!(lifetimes, [RUN_LIFETIME_S]);
}

/// A format-1 record (a custody scope, no run id) is not a run this plane can bill: it is refused,
/// never re-bound to a run it does not name.
#[test]
fn a_format_1_record_with_a_custody_scope_and_no_run_is_not_trusted() {
    let mut value: Value = tree::read(&tree::bytes(&record()));
    value.as_object_mut().unwrap().remove(&"work");
    value["scope"] = json!("ab".repeat(32));
    value["v"] = json!(1);
    assert!(busbar_contract::json::from_value::<Record>(&value).is_err());
}

/// A final usage that fails while being stated states NO USAGE row: rows without their RUN_USAGE
/// would bill the answering request, and the open run would be billed again by its next read. Two
/// failures after a first class is ready: a later class no plane declares, and a digest the host
/// cannot take (no crypto service).
#[test]
fn a_final_that_fails_while_being_stated_states_no_usage_row() {
    use busbar_plugin_abi::host::HostFns;
    static HOST: Host = Host::new(
        0,
        HostFns {
            now: None,
            mono: None,
            random: None,
            crypto: None,
            log: None,
            log_level: None,
            grow: None,
            deployment: None,
            service: None,
        },
    );
    let row = |class: u32| Observation {
        event_key: b"[\"acct\",\"run-1\"]".to_vec(),
        component: b"prompt".to_vec(),
        counts: std::collections::BTreeMap::from([(class, busbar_contract::Count::from(1_u64))]),
        revision: None,
        evidence: b"protected/ref".to_vec(),
    };
    for rows in [vec![row(0), row(u32::MAX)], vec![row(0), row(1)]] {
        let mut out = Reply::new();
        assert!(put_run_usage(&HOST, &mut out, "work-1", &rows, b"snapshot").is_err());
        assert!(
            out.as_bytes().is_empty(),
            "nothing may leave before the whole statement is ready ({} bytes left)",
            out.as_bytes().len()
        );
    }
}

/// A run's statement is one unit: a writer with room for its first record only (or a few bytes more)
/// gets nothing, never a USAGE row without its RUN_USAGE (that would bill the answering request, and
/// the run again by its next read); with room for all, every record arrives.
#[test]
fn a_statement_that_does_not_fit_leaves_the_answer_byte_identical() {
    use busbar_plugin_abi::records::{record_size, Fixed};
    let mut staged = Reply::new();
    staged
        .put_pod_tail(
            tag::USAGE,
            &UsageRec {
                amount: 7,
                scale: 0,
                source: plane::SRC_REPORTED,
            },
            b"input",
        )
        .unwrap();
    staged.put(tag::RUN_USAGE, b"statement").unwrap();
    let first = record_size(std::mem::size_of::<UsageRec>() + 5).unwrap();
    for room in [first, first + 8] {
        let mut backing = vec![0u8; room];
        let mut out = Fixed::new(&mut backing);
        assert!(put_statement(&mut out, &staged).is_err(), "{room}");
        assert_eq!(out.len(), 0, "{room}: nothing left");
        drop(out);
        assert!(backing.iter().all(|b| *b == 0), "{room}: byte-identical");
    }
    let mut whole = Reply::new();
    put_statement(&mut whole, &staged).unwrap();
    assert_eq!(whole.as_bytes(), staged.as_bytes());
}
