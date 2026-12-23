// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plane's own pure seams (`crate::plane`): the LEDGER rows a far end's units become, the far end's
//! head and core's REFUSAL as the plane reads them, and the operator reason an ATTEMPT carries. The
//! request/upstream/piece/end flows run through the SDK's safe test host in the plugin crate's
//! `tests/flows.rs`.

use super::*;
use busbar_plugin_sdk::plane::{tag, RefusalRec};
use busbar_plugin_sdk::records::{tag as rtag, Reply, U32Rec, Writer};
use busbar_plugin_sdk::typed::plane::Staged;
use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

use crate::exchange::reply::{Fault, Units};

fn rows(units: &Units) -> Vec<(&'static str, u64)> {
    usage_rows(units)
        .iter()
        .map(|r| (r.class, r.total_micros))
        .collect()
}

/// Ports the door's `counts_are_the_far_ends_tokens_in_the_tails_class_order_...`: nothing before the
/// far end states a count, then the four token classes in declared order, reported.
#[test]
fn the_token_classes_are_stated_in_order_and_nothing_before_one_is_reported() {
    assert!(usage_rows(&Units::default()).is_empty());
    let units = Units {
        tokens_in: 7,
        tokens_out: 3,
        cache_read: 2,
        cache_write: 1,
        ..Units::default()
    };
    assert_eq!(
        rows(&units),
        vec![
            ("input", 7_000_000),
            ("output", 3_000_000),
            ("cache_read", 2_000_000),
            ("cache_write", 1_000_000),
        ]
    );
    // Every row the plane states is one it read, a whole count in millionths.
    assert!(usage_rows(&units)
        .iter()
        .all(|r| r.total_micros % ledger::MICROS == 0));
    let stated_zero = Units {
        stated: true,
        ..Units::default()
    };
    assert_eq!(
        rows(&stated_zero).len(),
        4,
        "a far end that stated zero tokens is reported as zero, not as nothing"
    );
}

/// Ports `an_open_count_is_reported_in_its_declared_class_and_never_dropped`.
#[test]
fn an_open_count_is_stated_in_its_declared_class_and_an_unknown_one_never_under_another() {
    let open = Units {
        open: std::collections::BTreeMap::from([("search_units".to_string(), 12)]),
        ..Units::default()
    };
    assert_eq!(rows(&open), vec![("search_units", 12_000_000)]);
    let both = Units {
        tokens_in: 5,
        ..open.clone()
    };
    let classes: Vec<&str> = usage_rows(&both).iter().map(|r| r.class).collect();
    assert_eq!(
        classes,
        [
            "input",
            "output",
            "cache_read",
            "cache_write",
            "search_units"
        ]
    );
    let unknown = Units {
        open: std::collections::BTreeMap::from([("nothing_stated".to_string(), 3)]),
        ..Units::default()
    };
    assert!(
        usage_rows(&unknown).is_empty(),
        "a class the plane does not state is warned, never counted under another class"
    );
}

/// Ports `every_open_class_becomes_one_reported_count_at_its_tail_index`: every open class becomes one
/// reported row, and every class a row can name is one this plane declares (D_LEDGER), so core
/// never meets an undeclared class.
#[test]
fn every_open_class_becomes_one_declared_reported_row() {
    let declared: Vec<&str> = crate::describe::ledger_things().collect();
    for class in describe::TOKEN_CLASSES
        .iter()
        .chain(std::iter::once(&FEE_CLASS))
    {
        assert!(declared.contains(class), "{class} is declared");
    }
    for (class, _) in crate::codec::ir::open_class::OPEN_CLASSES {
        let units = Units {
            open: std::collections::BTreeMap::from([((*class).to_string(), 7)]),
            ..Units::default()
        };
        assert_eq!(rows(&units), vec![(*class, 7_000_000)], "{class}");
        assert!(declared.contains(class), "{class} is declared");
    }
}

/// An exact count is stated in millionths, fraction kept, and one outside the store's
/// range is refused, never floored or replaced.
#[test]
fn an_exact_count_keeps_its_fraction_and_one_out_of_range_is_refused() {
    use busbar_plugin_sdk::count::Count;
    let exact = |pairs: &[(&str, &str)]| Units {
        exact_counts: Some(std::sync::Arc::new(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), Count::parse(v).unwrap()))
                .collect(),
        )),
        ..Units::default()
    };
    let units = exact(&[("input", "27"), ("output", "27.1")]);
    let got = usage_rows(&units);
    assert_eq!(
        got.iter()
            .map(|r| (r.class, r.total_micros))
            .collect::<Vec<_>>(),
        vec![("input", 27_000_000), ("output", 27_100_000)]
    );
    for row in &got {
        assert_eq!(
            row.count().unwrap(),
            units.exact_counts.as_ref().unwrap()[row.class]
        );
    }
    let negative = exact(&[("input", "-1"), ("output", "2")]);
    assert_eq!(
        usage_rows(&negative)
            .iter()
            .map(|r| r.class)
            .collect::<Vec<_>>(),
        ["output"],
        "a negative count is refused, the others stand"
    );
}

#[test]
fn an_exact_snapshot_replaces_a_whole_report_and_a_refund_withdraws_it() {
    // Every row is a total in millionths; the exact snapshot replaces the prior whole report in place.
    use busbar_plugin_sdk::count::Count;

    let mut keys = BTreeMap::new();
    let whole = Units {
        tokens_in: 5,
        ..Units::default()
    };
    let exact = Units {
        exact_counts: Some(std::sync::Arc::new(BTreeMap::from([(
            "input".to_owned(),
            Count::parse("3.5").unwrap(),
        )]))),
        ..Units::default()
    };
    let units = |rows: Vec<UsageRow>| {
        rows.into_iter()
            .filter(|r| r.class == "input")
            .map(|r| r.total_micros)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        units(reconcile_usage_rows(&mut keys, Some(&whole), UsageUpdate::Retain).0),
        [5_000_000]
    );
    let after = [3_500_000];
    let (rows, decreases) = reconcile_usage_rows(&mut keys, Some(&exact), UsageUpdate::Snapshot);
    assert!(decreases);
    assert_eq!(units(rows), after);
    assert_eq!(units(final_usage_rows(Some(&exact), &keys)), after);
    let (rows, decreases) = reconcile_usage_rows(&mut keys, None, UsageUpdate::Refund);
    assert!(decreases);
    assert_eq!(units(rows), [0]);
    assert_eq!(units(final_usage_rows(None, &keys)), [0]);
}

#[test]
fn the_far_ends_head_reads_its_status_fields_and_retry_advice() {
    let mut head = Reply::new();
    head.put_pod(rtag::H_STATUS, &U32Rec { value: 429, _r: 0 })
        .unwrap();
    head.put_pair(rtag::PAIR, "content-type", b"application/json")
        .unwrap();
    head.put_pair(rtag::PAIR, "Retry-After", b" 30 ").unwrap();
    let read = head_of(head.as_bytes()).unwrap();
    assert_eq!(read.status, 429);
    assert_eq!(read.retry_after_s, 30);
    assert_eq!(read.fields.len(), 2);

    let mut no_status = Reply::new();
    no_status
        .put_pair(rtag::PAIR, "content-type", b"text/plain")
        .unwrap();
    assert!(
        head_of(no_status.as_bytes()).is_err(),
        "a head with no status is the far end's protocol failure"
    );
}

#[test]
fn retry_after_http_dates_apply_the_gregorian_month_bounds() {
    for (date, expected) in [
        ("Tue, 29 Feb 2000 00:00:00 GMT", Some(951_782_400)),
        ("Thu, 29 Feb 2024 00:00:00 GMT", Some(1_709_164_800)),
        ("Mon, 29 Feb 2100 00:00:00 GMT", None),
        ("Tue, 30 Feb 2024 00:00:00 GMT", None),
        ("Fri, 31 Apr 2026 00:00:00 GMT", None),
    ] {
        let mut head = Reply::new();
        head.put_pod(rtag::H_STATUS, &U32Rec { value: 429, _r: 0 })
            .unwrap();
        head.put_pair(rtag::PAIR, "Retry-After", date.as_bytes())
            .unwrap();
        let read = head_of(head.as_bytes()).unwrap();
        assert_eq!(read.retry_at_unix, expected, "{date}");
    }
}

#[test]
fn cores_refusal_reads_its_status_code_and_text() {
    let mut bytes = Reply::new();
    bytes
        .put_pod_tail(
            tag::REFUSAL,
            &RefusalRec {
                status: 404,
                code: refused::R_NOT_FOUND,
            },
            b"no such model",
        )
        .unwrap();
    let refusal = refusal_of(bytes.as_bytes()).unwrap();
    assert_eq!(
        (refusal.status, refusal.code, refusal.text),
        (404, refused::R_NOT_FOUND, "no such model")
    );
    assert_eq!(
        refusal_of(Reply::new().as_bytes()).unwrap_err().code(),
        refused::R_INVALID,
        "nothing to render is refused"
    );
}

/// The operator reason an ATTEMPT carries: an exhausted account, a refused own credential and any other
/// hard-down in the breaker's neutral words; a retryable failure names its class.
#[test]
fn an_attempts_reason_is_the_far_end_fault_reading_in_neutral_words() {
    let judged = |disposition, class| Fault::Judged {
        disposition,
        class: Some(class),
    };
    assert_eq!(
        fault_reason(
            Some(&judged(Disposition::HardDown, StatusClass::Billing)),
            402
        ),
        "billing / insufficient balance"
    );
    assert_eq!(
        fault_reason(Some(&judged(Disposition::HardDown, StatusClass::Auth)), 401),
        "auth rejected (HTTP 401)"
    );
    assert_eq!(
        fault_reason(
            Some(&judged(Disposition::HardDown, StatusClass::ClientError)),
            404
        ),
        "request rejected (HTTP 404)"
    );
    assert!(fault_reason(
        Some(&judged(
            Disposition::TransientUpstream,
            StatusClass::RateLimit
        )),
        429
    )
    .starts_with("upstream failed (HTTP 429"));
    assert!(fault_reason(None, 502).contains("502"));
}

#[test]
fn a_reason_or_resource_is_cut_at_a_character_boundary() {
    let text = "é".repeat(400);
    let short = cut(&text, REASON_MAX);
    assert!(short.len() <= REASON_MAX);
    assert!(text.starts_with(short));
    assert_eq!(cut("short", REASON_MAX), "short");
}

/// The declaration of the dialect named `name`, from the one table the plane serves through.
fn decl_named(name: &str) -> Option<&'static crate::codec::protocol::ProtocolDecl> {
    crate::codec::DECLS.iter().copied().find(|d| d.name == name)
}

/// The six dialects 1.5.5 shipped, by the names its registry keyed them under.
const SHIPPED_DIALECTS: [&str; 6] = [
    "openai",
    "anthropic",
    "gemini",
    "bedrock",
    "cohere",
    "responses",
];

/// LEGACY `crates/busbar-llm/src/engine/tests/dialect_registry_facts_tests.rs::registry_resolves_openai_and_its_moderation_handler`
/// (moved from the deleted door's tests).
#[test]
fn registry_resolves_openai_and_its_moderation_handler() {
    use crate::sdk::operation::OpVerb;
    let handler = decl_named("openai")
        .and_then(|d| d.handler)
        .expect("the shipped protocol's handler is registered");
    assert_eq!(handler.protocol_name(), "openai");
    assert!(handler.operation_handler(OpVerb::MODERATION).is_some());
    assert!(
        decl_named("zzz-unknown").is_none(),
        "unknown protocol -> None"
    );
}

/// LEGACY `crates/busbar-llm/src/engine/tests/dialect_registry_facts_tests.rs::every_protocol_serves_chat_via_its_request_handler`
/// (moved from the deleted door's tests).
#[test]
fn every_protocol_serves_chat_via_its_request_handler() {
    use crate::sdk::operation::OpVerb;
    for proto in SHIPPED_DIALECTS {
        let handler = decl_named(proto)
            .and_then(|d| d.handler)
            .unwrap_or_else(|| panic!("{proto}: protocol registered"));
        assert_eq!(handler.protocol_name(), proto);
        assert!(
            handler.operation_handler(OpVerb::CHAT).is_some(),
            "{proto} must serve chat via operation_handler(Chat)"
        );
    }
    let mut stated: Vec<&str> = crate::dialect::DIALECTS.iter().map(|d| d.name).collect();
    stated.sort();
    let mut shipped = SHIPPED_DIALECTS.to_vec();
    shipped.sort();
    assert_eq!(
        stated, shipped,
        "the plane states exactly the six shipped dialects"
    );
}

/// LEGACY `crates/busbar-llm/src/engine/tests/dialect_registry_facts_tests.rs::chat_declares_its_capabilities`
/// (moved from the deleted door's tests).
#[test]
fn chat_declares_its_capabilities() {
    use crate::sdk::operation::OpVerb;
    let chat = decl_named("openai")
        .and_then(|d| d.handler)
        .and_then(|h| h.operation_handler(OpVerb::CHAT))
        .expect("the shipped protocol serves chat");
    assert!(chat.streaming(), "chat streams");
    assert!(chat.taps_usage(), "chat bills tokens from the body");
    assert!(
        chat.wants_stream(crate::codec::wire::doc(r#"{"stream": true}"#)),
        "chat reads the stream boolean"
    );
    assert!(!chat.wants_stream(crate::codec::wire::doc("{}")));
    assert!(!chat.wants_stream(crate::codec::wire::doc(r#"{"stream": false}"#)));
    assert_eq!(
        chat.body_affinity_key(crate::codec::wire::doc(r#"{"system": "you are helpful"}"#))
            .as_deref(),
        Some("you are helpful")
    );
    assert_eq!(
        chat.body_affinity_key(crate::codec::wire::doc(r#"{"system": ""}"#)),
        None
    );
}

/// THE TOKEN COUNT MOVES NO MONEY on the unit it opens (owner ruling, 19 Nov): core counts it against
/// the request limits and audits it, but Anthropic bills nothing for a count, so the plane states no
/// usage and no request fee for it. Messages on the same unit admission still bill; a route this plane
/// never declared keeps billing (fail-closed: an unknown route is never served free).
#[test]
fn count_tokens_states_no_usage_and_no_fee_on_the_unit_it_opens() {
    assert!(!route_bills(id::COUNT_TOKENS), "a count is never billed");
    assert!(
        !route_bills(id::BEDROCK_COUNT_TOKENS),
        "a Bedrock count is never billed"
    );
    assert!(route_bills(id::MESSAGES), "a message bills");
    assert!(route_bills(id::NAMED) && route_bills(id::MODERATIONS));
    assert!(!route_bills(id::CATALOG), "a listing opens no unit");
    let undeclared = describe::ROUTES.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    assert!(route_bills(undeclared), "an undeclared route keeps billing");
}

/// GENERIC-MEMBERS L4: a size refusal (FC_CONTEXT_LENGTH, the walk goes on) raises the need
/// `context_max=<the refused window + 1>`, so core's capacity rule skips every later member whose window is
/// not larger. A member with no window raises nothing (core walks on as it did), and no other verdict or
/// class raises a need: a relayed answer is the caller's, every other failure is not about size.
#[test]
fn a_size_refusal_raises_a_larger_window_for_the_later_members() {
    use busbar_plugin_sdk::plane::{
        ATT_HARD, ATT_OK, ATT_RELAY, ATT_RETRY, FC_CLIENT, FC_CONTEXT_LENGTH, FC_RATE_LIMIT,
        FC_SERVER,
    };
    assert_eq!(
        size_need(ATT_RETRY, FC_CONTEXT_LENGTH, Some(128_000)).as_deref(),
        Some("context_max=128001")
    );
    assert_eq!(
        size_need(ATT_HARD, FC_CONTEXT_LENGTH, Some(0)).as_deref(),
        Some("context_max=1")
    );
    assert_eq!(size_need(ATT_RETRY, FC_CONTEXT_LENGTH, None), None);
    for (verdict, class) in [
        (ATT_RELAY, FC_CONTEXT_LENGTH),
        (ATT_OK, FC_CONTEXT_LENGTH),
        (ATT_RETRY, FC_SERVER),
        (ATT_RETRY, FC_RATE_LIMIT),
        (ATT_RELAY, FC_CLIENT),
    ] {
        assert_eq!(
            size_need(verdict, class, Some(1000)),
            None,
            "{verdict} {class}"
        );
    }
    // The need's name is the want key the plane declares (D_WANT_KEY), and the text is the
    // `<want-key>=<decimal u64>` shape core reads.
    let need = size_need(ATT_RETRY, FC_CONTEXT_LENGTH, Some(1000)).expect("a need");
    let (name, least) = need.split_once('=').expect("name=value");
    assert!(describe::WANT_KEYS.contains(&name));
    assert_eq!(least.parse::<u64>(), Ok(1001));
    // A window with no larger u64 raises nothing.
    if usize::BITS >= 64 {
        assert_eq!(
            size_need(ATT_RETRY, FC_CONTEXT_LENGTH, Some(usize::MAX)),
            None
        );
    }
}

/// The far end's context-length answer is still FC_CONTEXT_LENGTH with the walk going on, and that verdict
/// is exactly the one that raises the need.
#[test]
fn the_context_length_verdict_is_the_one_that_raises_the_need() {
    use busbar_plugin_sdk::plane::{ATT_RETRY, FC_CONTEXT_LENGTH};
    let (verdict, class) = (ATT_RETRY, fc_of(StatusClass::ContextLength));
    assert_eq!(class, FC_CONTEXT_LENGTH);
    assert_eq!(
        class_of_disposition(Disposition::ContextLength),
        FC_CONTEXT_LENGTH
    );
    assert!(size_need(verdict, class, Some(8192)).is_some());
}

/// 2A-sec c1 (PLT-LLM row 17): the webhook receiver serves exactly a `PlaneReq.auth` of
/// `CALLER_SIGNED`. The retired signed-ingress bit (16), the other old mask bits (4, 8, 32), a mix
/// holding the signed class's bits and every other caller class are refused (the one 401).
#[test]
fn the_webhook_receiver_serves_exactly_caller_signed() {
    assert!(webhook_sender_admitted(plane::CALLER_SIGNED));
    for auth in [
        0,
        4,
        8,
        16,
        32,
        plane::CALLER_HOLDER,
        plane::CALLER_ANYONE,
        plane::CALLER_PUBLIC,
        // HOLDER | SIGNED alone is 3, CALLER_SIGNED itself; with the retired bit it is no signature.
        plane::CALLER_HOLDER | plane::CALLER_SIGNED | 16,
        plane::CALLER_SIGNED | 4,
        u32::MAX,
    ] {
        assert!(
            !webhook_sender_admitted(auth),
            "auth {auth} is no signed sender and is refused 401"
        );
    }
}

/// The LEDGER rows of a writer, as (thing, total_micros): the row is the total (u64) and
/// the thing as tail.
fn ledger_rows(out: &Staged) -> Vec<(String, u64)> {
    use busbar_plugin_sdk::records::Records;
    Records::new(out.as_bytes())
        .map(|r| r.expect("framed"))
        .filter(|r| r.tag == busbar_plugin_sdk::records::tag::LEDGER)
        .map(|r| {
            let total = u64::from_le_bytes(r.body[..8].try_into().unwrap());
            (String::from_utf8(r.body[8..].to_vec()).unwrap(), total)
        })
        .collect()
}

/// A refund states a LOWER total (zero), never a negative or a flag: core keeps the latest row per thing
/// and bills the lower one. The request fee, still incurred, stays stated whole.
#[test]
fn a_refund_states_a_lower_total_and_the_fee_stays_whole() {
    let mut keys = BTreeMap::new();
    let units = Units {
        tokens_in: 5,
        tokens_out: 2,
        ..Units::default()
    };
    let mut out = Staged::new();
    let (rows, _) = reconcile_usage_rows(&mut keys, Some(&units), UsageUpdate::Retain);
    put_usage_rows(&mut out, &rows, true).unwrap();
    let (rows, decreases) = reconcile_usage_rows(&mut keys, None, UsageUpdate::Refund);
    assert!(decreases);
    put_usage_rows(&mut out, &rows, true).unwrap();
    let stated = ledger_rows(&out);
    let last = |thing: &str| stated.iter().rev().find(|(t, _)| t == thing).unwrap().1;
    assert_eq!(last("input"), 0, "{stated:?}");
    assert_eq!(last("output"), 0, "{stated:?}");
    assert_eq!(last(FEE_CLASS), 1_000_000, "{stated:?}");
    assert!(stated.iter().any(|(t, n)| t == "input" && *n == 5_000_000));
}

/// A total stated twice is the same row twice: stating it again changes nothing for a core that keeps the
/// latest row per thing, so the plane need not remember what it said.
#[test]
fn a_total_stated_twice_is_the_same_row() {
    let units = Units {
        tokens_in: 7,
        tokens_out: 3,
        ..Units::default()
    };
    let (mut once, mut twice) = (Staged::new(), Staged::new());
    put_usage(&mut once, Some(&units), true).unwrap();
    put_usage(&mut twice, Some(&units), true).unwrap();
    put_usage(&mut twice, Some(&units), true).unwrap();
    let one = ledger_rows(&once);
    let mut latest = BTreeMap::new();
    for (thing, total) in ledger_rows(&twice) {
        latest.insert(thing, total);
    }
    assert_eq!(latest.into_iter().collect::<Vec<_>>(), {
        let mut sorted = one.clone();
        sorted.sort();
        sorted
    });
}

/// `Target::flags()` bit `TGT_CALLER_OWNED` alone selects caller-owned failure handling; unrelated
/// flag bits such as `TGT_SIGHT` never activate it.
#[test]
fn target_caller_owned_reads_only_the_caller_owned_flag_bit() {
    assert!(!target_caller_owned(0));
    assert!(!target_caller_owned(plane::TGT_SIGHT));
    assert!(target_caller_owned(plane::TGT_CALLER_OWNED));
    assert!(target_caller_owned(
        plane::TGT_SIGHT | plane::TGT_CALLER_OWNED
    ));
}

/// Inline [`ReportedClassesTracker`] + [`UsageRows`] match the reference `BTreeMap` reconciliation
/// across `Retain`, `Snapshot`, `Refund`, and heap spillover past `INLINE_USAGE_ROWS`.
#[test]
fn inline_reported_classes_tracker_matches_btreemap_including_overflow() {
    use busbar_plugin_sdk::count::Count;

    let mut btree = BTreeMap::new();
    let mut tracker = ReportedClassesTracker::new();

    // Build a report with > 8 declared classes to exercise both inline storage and heap spillover.
    let mut exact = BTreeMap::new();
    for (idx, &class) in describe::TOKEN_CLASSES
        .iter()
        .chain(
            crate::codec::ir::open_class::OPEN_CLASSES
                .iter()
                .map(|(c, _)| c),
        )
        .take(10)
        .enumerate()
    {
        exact.insert(
            class.to_owned(),
            Count::from_integer(i128::try_from(idx + 1).unwrap()).unwrap(),
        );
    }
    let big = Units {
        exact_counts: Some(std::sync::Arc::new(exact)),
        ..Units::default()
    };
    let smaller = Units {
        exact_counts: Some(std::sync::Arc::new(BTreeMap::from([
            ("input".to_owned(), Count::from_integer(1).unwrap()),
            ("output".to_owned(), Count::from_integer(1).unwrap()),
        ]))),
        ..Units::default()
    };

    for (units, update) in [
        (Some(&big), UsageUpdate::Retain),
        (Some(&smaller), UsageUpdate::Snapshot),
        (None, UsageUpdate::Refund),
    ] {
        let (expected_rows, expected_dec) = reconcile_usage_rows(&mut btree, units, update);
        let built = units
            .map(|u| collect_usage_rows(u).0)
            .unwrap_or_else(UsageRows::new);
        let (actual_rows, actual_dec) = reconcile_usage_rows_inline(&mut tracker, built, update);
        assert_eq!(actual_dec, expected_dec);
        assert_eq!(actual_rows.as_slice(), expected_rows.as_slice());
        assert_eq!(
            final_usage_rows_inline(units, &tracker).as_slice(),
            final_usage_rows(units, &btree).as_slice()
        );
    }
}

/// [`with_far_head`] handles the 16-header inline fast path and spills seamlessly to a heap buffer
/// for larger response heads while preserving status, `Retry-After`, and exact header order.
#[test]
fn with_far_head_handles_inline_and_large_header_fallback() {
    for count in [2usize, 16, 20] {
        let mut head = Reply::new();
        head.put_pod(rtag::H_STATUS, &U32Rec { value: 200, _r: 0 })
            .unwrap();
        head.put_pair(rtag::PAIR, "Retry-After", b"12").unwrap();
        for i in 1..count {
            let name = format!("x-custom-{i}");
            let value = format!("v-{i}");
            head.put_pair(rtag::PAIR, &name, value.as_bytes()).unwrap();
        }
        assert_eq!(head_status_of(head.as_bytes()).unwrap(), 200);
        let seen = with_far_head(head.as_bytes(), |meta, fields| {
            assert_eq!(meta.status, 200);
            assert_eq!(meta.retry_after_s, 12);
            assert_eq!(meta.retry_at_unix, None);
            assert_eq!(meta.retry_after(|| 0), 12);
            assert_eq!(fields.len(), count);
            assert_eq!(fields[0], (&b"Retry-After"[..], &b"12"[..]));
            let last_name = format!("x-custom-{}", count - 1);
            let last_val = format!("v-{}", count - 1);
            assert_eq!(
                fields[count - 1],
                (last_name.as_bytes(), last_val.as_bytes())
            );
            Ok(fields.len())
        })
        .unwrap();
        assert_eq!(seen, count);
    }
}

/// `candidate_target_view` translates a decoded `CandidateTarget` into the same `TargetView`
/// (including `Params`) used by `LaneCache` and `upstream_in`, and `pools::Block::has_pool`
/// distinguishes configured pools from models and reserved keys.
#[test]
fn candidate_target_view_and_pool_matching_preserve_target_semantics() {
    use busbar_plugin_sdk::plane::{decode_candidate_target, encode_candidate_target, Target};
    use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Str};

    let params = [
        Pair {
            name: Str::new("default_max_tokens"),
            value: Bytes::new(b"4096"),
        },
        Pair {
            name: Str::new("reasoning"),
            value: Bytes::new(b"true"),
        },
        Pair {
            name: Str::new("prompt_caching"),
            value: Bytes::new(b"true"),
        },
        Pair {
            name: Str::new("context_max"),
            value: Bytes::new(b"128000"),
        },
    ];
    let raw_target = Target {
        attempt: 1,
        flags: 0,
        protocol: Str::new("openai"),
        member: Str::new("gpt-4o-2024-08-06"),
        base_path: Str::new("/v1"),
        upstream: Str::new("gpt-4o-alias"),
        provider: Str::new("{}"),
        params: Slice::new(&params),
        admission: Bytes::new(&[]),
    };
    let mut rec = Reply::new();
    encode_candidate_target(&mut rec, &raw_target).expect("encode candidate");
    let body = busbar_plugin_sdk::records::Records::new(rec.as_bytes())
        .map(|r| r.expect("framed"))
        .find(|r| r.tag == tag::CANDIDATE_TARGET)
        .expect("CANDIDATE_TARGET record")
        .body;
    let cand = decode_candidate_target(body).expect("decode candidate");
    let view = candidate_target_view(&cand);
    assert_eq!(view.protocol, "openai");
    assert_eq!(view.member, "gpt-4o-2024-08-06");
    assert_eq!(view.base_path, "/v1");
    assert_eq!(view.upstream, "gpt-4o-alias");
    assert_eq!(view.provider, "{}");
    assert_eq!(view.params.default_max_tokens, Some(4096));
    assert!(view.params.reasoning);
    assert!(view.params.prompt_caching);
    assert_eq!(view.params.context_max, Some(128_000));

    let settings_json: serde_json::Value = serde_json::from_slice(
        br#"{"format":5,"models":{"m1":{"provider":"p1"}},"fast":{"members":["m1"]}}"#,
    )
    .expect("json");
    let settings = Settings::read(settings_json).expect("settings");
    assert!(settings.pools.has_pool("fast"));
    assert!(!settings.pools.has_pool("m1"));
    assert!(!settings.pools.has_pool("models"));
    assert!(!settings.pools.has_pool("limits"));
    assert!(!settings.pools.has_pool("missing"));
}

/// Q24 custody canary: sensitive custom caller headers at 511/512/513 total bytes and 16/17
/// header counts stay inside one `SecureVec` heap allocation across return-by-value, move into
/// `Box<Relay>`, and drop/recycle (no movable inline byte array that could leave stack copies).
#[test]
fn caller_headers_keep_secure_vec_custody_across_moves_and_boundaries() {
    assert!(
        std::mem::size_of::<Caller>() < 256,
        "Caller must not embed a movable inline secret byte buffer"
    );

    #[inline(never)]
    fn build_and_return(pairs: &[(&str, &[u8])]) -> (Caller, usize) {
        let caller = Caller::of_pairs(pairs.iter().copied());
        let ptr = caller.bytes.as_ptr() as usize;
        (caller, ptr)
    }

    // 511, 512, and 513 total header bytes with a sensitive custom header canary.
    const CANARY: &[u8] = b"sk-canary-custody-9f2a7c1d";
    for total_bytes in [511usize, 512, 513] {
        let name = "x-custom-secret";
        let pad_len = total_bytes - name.len() - CANARY.len();
        let mut value = Vec::with_capacity(CANARY.len() + pad_len);
        value.extend_from_slice(CANARY);
        value.resize(CANARY.len() + pad_len, b'z');
        let pairs = [(name, value.as_slice())];

        let (caller, ptr_before_return) = build_and_return(&pairs);
        assert_eq!(
            caller.bytes.as_ptr() as usize,
            ptr_before_return,
            "return-by-value must move SecureVec pointer without copying secret bytes ({total_bytes}B)"
        );
        assert!(caller.ends.heap.is_none());

        let relay = take_relay(
            Arrived::empty(),
            caller,
            StreamIntent::default(),
            false,
            false,
        );
        assert_eq!(
            relay.caller.bytes.as_ptr() as usize,
            ptr_before_return,
            "move into Box<Relay> must keep SecureVec pointer unchanged ({total_bytes}B)"
        );
        relay.caller.with_fields(|fields| {
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0], (name.as_bytes(), value.as_slice()));
        });
        recycle_relay(relay);

        let recycled = take_relay(
            Arrived::empty(),
            Caller::empty(),
            StreamIntent::default(),
            false,
            false,
        );
        assert!(recycled.caller.bytes.is_empty());
        recycled
            .caller
            .with_fields(|fields| assert!(fields.is_empty()));
        recycle_relay(recycled);
    }

    // 16 (inline ends boundary) and 17 (heap ends spill) headers with sensitive canary.
    for count in [16usize, 17] {
        let owned: Vec<(String, Vec<u8>)> = (0..count)
            .map(|i| {
                if i == 0 {
                    ("x-custom-secret".to_owned(), CANARY.to_vec())
                } else {
                    (format!("x-hdr-{i}"), format!("val-{i}").into_bytes())
                }
            })
            .collect();
        let pairs: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_slice()))
            .collect();

        let (caller, ptr_before_return) = build_and_return(&pairs);
        assert_eq!(
            caller.bytes.as_ptr() as usize,
            ptr_before_return,
            "SecureVec pointer must not move across return ({count} headers)"
        );
        assert_eq!(caller.ends.heap.is_some(), count > CALLER_STACK_HEADERS);

        let relay = take_relay(
            Arrived::empty(),
            caller,
            StreamIntent::default(),
            false,
            false,
        );
        assert_eq!(relay.caller.bytes.as_ptr() as usize, ptr_before_return);
        relay.caller.with_fields(|fields| {
            assert_eq!(fields.len(), count);
            assert_eq!(fields[0], (&b"x-custom-secret"[..], CANARY));
            let last_name = format!("x-hdr-{}", count - 1);
            let last_val = format!("val-{}", count - 1);
            assert_eq!(
                fields[count - 1],
                (last_name.as_bytes(), last_val.as_bytes())
            );
        });
        recycle_relay(relay);
    }
}

#[test]
fn promote_fast_openai_preserves_state_and_secure_vec_custody() {
    use crate::codec::chat_handle::FastExactTokens;
    use crate::codec::egress_prep::LaneCaps;
    use crate::codec::registry::PROTO_OPENAI;
    use crate::exchange::shaping::Lane;

    const CANARY: &[u8] = b"sk-fast-promote-secret-canary";
    let caller = Box::new(Caller::of_pairs([("x-custom-secret", CANARY)].into_iter()));
    let ptr_before = caller.bytes.as_ptr() as usize;

    let raw_body = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    let model_start = raw_body
        .windows(6)
        .position(|w| w == b"gpt-4o")
        .expect("model span");
    let model_span = (model_start, model_start + 6);

    let lane = Arc::new(Lane {
        model: "gpt-4o".to_owned(),
        provider: "openai".to_owned(),
        dialect: PROTO_OPENAI,
        path: None,
        path_base: None,
        options: Vec::new(),
        upstream_model: None,
        default_max_tokens: None,
        context_max: None,
        reasoning: false,
        prompt_caching: false,
        caps: LaneCaps::default(),
        error_map: foldhash::HashMap::default(),
        statics: &[],
        invoke: false,
    });
    let tokens = FastExactTokens {
        input: Some(12),
        output: Some(7),
        cache_read: Some(3),
    };

    let mut session = Session {
        kind: Kind::FastOpenAi(FastOpenAi {
            lane: Arc::clone(&lane),
            body: bytes::Bytes::copy_from_slice(raw_body),
            model_span,
            content_type: Cow::Borrowed("application/json"),
            caller: Some(caller),
            translate_cap: 1024 * 1024,
            started: Some(1_234_567_890),
            caller_owned: true,
            bills: true,
            responded: true,
            ended: true,
            fee: true,
            final_usage: Some(tokens),
        }),
    };

    let relay = promote_fast_openai(&mut session).expect("promotes to Relay");
    assert_eq!(relay.arrived.dialect, PROTO_OPENAI);
    assert_eq!(relay.arrived.operation, crate::sdk::operation::OpVerb::CHAT);
    assert_eq!(relay.arrived.model, "gpt-4o");
    assert_eq!(relay.arrived.content_type, "application/json");
    assert_eq!(relay.arrived.body.as_ref(), raw_body);
    assert!(relay.arrived.unique_json());
    assert!(relay.dialed);
    assert_eq!(relay.started, Some(1_234_567_890));
    assert!(relay.caller_owned);
    assert!(relay.bills);
    assert!(relay.responded);
    assert!(relay.ended);
    assert!(relay.fee);
    assert_eq!(relay.lane.as_deref().map(Lane::wire_model), Some("gpt-4o"));
    assert_eq!(
        relay.caller.bytes.as_ptr() as usize,
        ptr_before,
        "promotion must preserve pinned SecureVec custody without copying secret bytes"
    );
    relay.caller.with_fields(|fields| {
        assert_eq!(fields, &[(&b"x-custom-secret"[..], CANARY)]);
    });
    let units = relay.units.as_ref().expect("final usage preserved");
    assert_eq!(units.fast_exact, Some(tokens));
    assert_eq!(
        (units.tokens_in, units.tokens_out, units.cache_read),
        (12, 7, 3)
    );
}
