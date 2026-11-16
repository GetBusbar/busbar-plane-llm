// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! EVERY EGRESS REFUSAL IS AUDITED. A request the far end's dialect cannot carry is refused before
//! dial with 400 `invalid_request` — never sent with the directive silently dropped — and the
//! ATTEMPT answer carries exactly one `rejected` `egress.unrepresentable` row naming the reason and
//! the member: the kernel's refused-unspent trigger (the caller's head, an `AUDIT_REJECTED` row, no
//! `EMIT_TO_FAR_END`), so nothing is billed and the request-rate slot is released.

use std::sync::Arc;

use crate::plane_door;
use busbar_contract::abi::mechanism::call::{AbiStr, Blob, Field, Outcome, Span, BLOB_OCTETS};
use busbar_contract::abi::plane::{
    slot, ArriveIn, ArriveOut, OnPieceIn, OnPieceOut, OutField, PlaneOpenIn, PlaneOpenOut,
    RecordWrite, UnitCount, AUDIT_REJECTED, EMIT_DONE, EMIT_TO_FAR_END, FROM_KERNEL, RECORD_AUDIT,
    VERDICT_NONE, VERDICT_RETRY,
};
use busbar_contract::abi::sdk::test_support::zeroed as z;
use busbar_plugin_loader::dispatch::kinds::plane::Plane;
use busbar_plugin_loader::dispatch::{
    in_head, load_linked, out_head, Bind, DispatchConfig, Dispatcher, Frame, LinkedRow, NoSink,
    Plugin,
};

fn octets(b: &'static [u8]) -> Blob {
    Blob {
        ptr: b.as_ptr(),
        len: b.len(),
        fmt: BLOB_OCTETS,
        flags: 0,
    }
}

const fn text(b: &'static [u8]) -> AbiStr {
    AbiStr {
        ptr: b.as_ptr(),
        len: b.len(),
    }
}

const fn field(name: &'static [u8], value: &'static [u8]) -> Field {
    Field {
        name: text(name),
        value: text(value),
    }
}

/// An Anthropic lane without native structured outputs, one with them, a Responses lane without
/// `responses_cache_ttl`; one pool holding the two Anthropic lanes.
const SETTINGS: &[u8] = br#"{
    "providers": {
        "plain": { "protocol": "anthropic", "base_url": "https://plain.example" },
        "native": { "protocol": "anthropic", "base_url": "https://native.example",
                    "native_structured_output": true },
        "resp": { "protocol": "responses", "base_url": "https://resp.example" }
    },
    "models": {
        "plain-m": { "provider": "plain" },
        "native-m": { "provider": "native" },
        "resp-m": { "provider": "resp" }
    },
    "pools": { "p": { "members": ["native-m", "plain-m"] }, "r": { "members": ["resp-m"] } }
}"#;
/// An Anthropic caller's head.
const ANTHROPIC_CALLER: &[Field] = &[
    field(b"content-type", b"application/json"),
    field(b"anthropic-version", b"2023-06-01"),
];
/// Any other dialect's caller head: no `anthropic-version`, whose header claim outranks the
/// `/v1/chat/completions`, `/v1/responses` and Gemini path claims (`codec/anthropic/mod.rs`), so an
/// OpenAI or Gemini caller sending it would be read as Anthropic and refused before any attempt.
const CALLER: &[Field] = &[field(b"content-type", b"application/json")];

/// The head a caller of the dialect `target` names sends.
fn caller_for(target: &[u8]) -> &'static [Field] {
    if target.ends_with(b"/v1/messages") {
        ANTHROPIC_CALLER
    } else {
        CALLER
    }
}

fn door() -> (Dispatcher, Plugin<Plane>) {
    let d = Dispatcher::new(
        DispatchConfig::default(),
        busbar_contract::services::test_caller_binding(),
    );
    let row = LinkedRow::of(plane_door::door).expect("the linked door states its Statement");
    let p = load_linked(
        &row,
        Bind {
            instance: Arc::from("the-instance"),
            max_inflight_cap: 64,
            sink: Arc::new(NoSink),
            dispatcher: d.adopter(),
            conns: busbar_plugin_loader::dispatch::ConnTable::Probe,
        },
    )
    .expect("the linked door loads");
    let mut i: PlaneOpenIn = z();
    i.open.head = in_head();
    (i.open.generation, i.open.settings) = (1, octets(SETTINGS));
    let mut o: PlaneOpenOut = z();
    o.open.head = out_head();
    let (opened, _) = p.open(&mut Frame::new(i, o));
    assert_eq!(opened.outcome, Outcome::Ready, "the door opens");
    for s in [slot::HYDRATE, slot::START] {
        let mut g = Frame::new(
            busbar_contract::abi::mechanism::lifecycle::GenIn {
                head: in_head(),
                generation: 1,
            },
            out_head(),
        );
        assert_eq!(p.call(s, &mut g).outcome, Outcome::Ready);
    }
    (d, p)
}

fn arrive(p: &Plugin<Plane>, unit: u64, target: &'static [u8], body: &'static [u8]) {
    let mut a: Frame<ArriveIn, ArriveOut> = Frame::new(z(), z());
    (a.input.head, a.out.head) = (in_head(), out_head());
    (a.input.unit, a.input.method, a.input.target) = (unit, text(b"POST"), text(target));
    let caller = caller_for(target);
    (a.input.fields, a.input.fields_len) = (caller.as_ptr(), caller.len());
    a.input.body = octets(body);
    assert_eq!(
        p.call(slot::ARRIVE, &mut a).outcome,
        Outcome::Ready,
        "arrives"
    );
}

/// The ATTEMPT piece's answer, with the audit rows it asked the kernel to write.
#[derive(Debug)]
struct Attempted {
    outcome: Outcome,
    verdict: u32,
    status: u32,
    done: bool,
    to_far_end: bool,
    emitted: String,
    /// `(kind, op, action, resource)`.
    records: Vec<(u32, u32, String, String)>,
}

fn attempt(p: &Plugin<Plane>, unit: u64, member: &'static [u8], pool: &'static [u8]) -> Attempted {
    let (mut reply, mut units, mut fields, mut arena, mut records) = (
        vec![0_u8; 8192],
        [z::<UnitCount>(); 8],
        [z::<OutField>(); 16],
        vec![0_u8; 8192],
        [z::<RecordWrite>(); 8],
    );
    let mut i: OnPieceIn = z();
    i.head = in_head();
    (i.unit, i.from, i.flags, i.bytes) = (unit, FROM_KERNEL, 0, octets(b""));
    (i.attempt_no, i.member, i.pool) = (1, text(member), text(pool));
    (i.reply_buf, i.reply_cap) = (reply.as_mut_ptr(), reply.len());
    (i.units_buf, i.units_cap) = (units.as_mut_ptr(), units.len());
    (i.fields_buf, i.fields_cap) = (fields.as_mut_ptr(), fields.len());
    (i.arena_buf, i.arena_cap) = (arena.as_mut_ptr(), arena.len());
    (i.records_buf, i.records_cap) = (records.as_mut_ptr(), records.len());
    let mut o: OnPieceOut = z();
    o.head = out_head();
    let mut f = Frame::new(i, o);
    let called = p.call(slot::ON_PIECE, &mut f);
    let at = |s: Span| {
        String::from_utf8_lossy(&arena[s.offset as usize..(s.offset + s.len) as usize]).into_owned()
    };
    Attempted {
        outcome: called.outcome,
        verdict: f.out.verdict,
        status: f.out.reply_status,
        done: f.out.flags & EMIT_DONE != 0,
        to_far_end: f.out.flags & EMIT_TO_FAR_END != 0,
        emitted: String::from_utf8_lossy(&reply[..f.out.emitted as usize]).into_owned(),
        records: records[..f.out.records_written as usize]
            .iter()
            .map(|r| (r.kind, r.op, at(r.key), at(r.value)))
            .collect(),
    }
}

/// The refused-unspent shape: a 400 head for the caller, the walk ended, nothing for the far end,
/// and exactly one `rejected` `egress.unrepresentable` row whose resource is `<reason> on
/// <dialect> member <member>`.
fn assert_refused(a: &Attempted, reason: &str, on: &str) {
    assert_refused_as(a, reason, on, "invalid_request");
}

/// [`assert_refused`] for a caller whose dialect spells the invalid-request kind `wire_kind` (Gemini's
/// error envelope states it as the `INVALID_ARGUMENT` status).
fn assert_refused_as(a: &Attempted, reason: &str, on: &str, wire_kind: &str) {
    assert_eq!(a.outcome, Outcome::Ready, "{a:?}");
    assert_eq!(a.status, 400, "{a:?}");
    assert!(a.done && !a.to_far_end, "{a:?}");
    assert_eq!(a.verdict, VERDICT_NONE, "no failover strike: {a:?}");
    assert_ne!(a.verdict, VERDICT_RETRY);
    assert!(a.emitted.contains(wire_kind), "{a:?}");
    assert_eq!(a.records.len(), 1, "{a:?}");
    let (kind, op, action, resource) = &a.records[0];
    assert_eq!((*kind, *op), (AUDIT_REJECTED, RECORD_AUDIT), "{a:?}");
    assert_eq!(action, "egress.unrepresentable");
    assert!(resource.contains(reason), "{resource}");
    assert!(resource.ends_with(on), "{resource}");
    assert!(
        !a.emitted.contains("member"),
        "the member is named only in the audit row: {a:?}"
    );
}

const NON_NATIVE: &str = "JSON output mode is not supported on this Anthropic lane";
const SCHEMA_LESS: &str = "JSON output mode without a schema is not supported on Anthropic";

/// (1) RED: a JSON-schema `response_format` onto a lane without native structured outputs was
/// SENT with the directive dropped (200 prose, a degraded row). It is refused, audited, unspent.
#[test]
fn a_json_schema_on_a_non_native_anthropic_lane_is_refused_and_audited() {
    let (_d, p) = door();
    arrive(
        &p,
        1,
        b"/v1/chat/completions",
        br#"{"model":"p","messages":[{"role":"user","content":"hi"}],
            "response_format":{"type":"json_schema","json_schema":{"name":"o","schema":{"type":"object"}}}}"#,
    );
    let a = attempt(&p, 1, b"plain-m", b"p");
    assert_refused(&a, NON_NATIVE, "on anthropic member plain-m");
    assert!(a.emitted.contains("native_structured_output"), "{a:?}");
    assert!(a.emitted.contains("JSON output mode"), "{a:?}");
}

/// (2) `json_object` has no Anthropic form: refused on the non-native AND the native lane.
#[test]
fn json_object_is_refused_on_every_anthropic_lane() {
    let body: &[u8] = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],
        "response_format":{"type":"json_object"}}"#;
    let (_d, p) = door();
    arrive(&p, 2, b"/v1/chat/completions", body);
    assert_refused(
        &attempt(&p, 2, b"plain-m", b"p"),
        NON_NATIVE,
        "on anthropic member plain-m",
    );
    arrive(&p, 3, b"/v1/chat/completions", body);
    assert_refused(
        &attempt(&p, 3, b"native-m", b"p"),
        SCHEMA_LESS,
        "on anthropic member native-m",
    );
}

/// (2b) Every ingress JSON mode reaches the same rule: Gemini `responseMimeType` with no schema
/// and Responses `text.format: json_object` are schema-less on a native lane.
#[test]
fn schema_less_json_from_gemini_and_responses_is_refused_on_a_native_lane() {
    let (_d, p) = door();
    arrive(
        &p,
        4,
        b"/v1beta/models/p:generateContent",
        br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}],
            "generationConfig":{"responseMimeType":"application/json"}}"#,
    );
    assert_refused_as(
        &attempt(&p, 4, b"native-m", b"p"),
        SCHEMA_LESS,
        "on anthropic member native-m",
        "INVALID_ARGUMENT",
    );
    arrive(
        &p,
        5,
        b"/v1/responses",
        br#"{"model":"p","input":"hi","text":{"format":{"type":"json_object"}}}"#,
    );
    assert_refused(
        &attempt(&p, 5, b"native-m", b"p"),
        SCHEMA_LESS,
        "on anthropic member native-m",
    );
}

/// (2c) A refusal of another class through the same chat-handle path writes the same row, with
/// its own reason: a tool call whose input is not an object.
#[test]
fn an_unrepresentable_tool_input_is_audited_with_its_own_reason() {
    let (_d, p) = door();
    arrive(
        &p,
        6,
        b"/v1/chat/completions",
        br#"{"model":"p","messages":[{"role":"user","content":"hi"},
            {"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function",
             "function":{"name":"f","arguments":"[1,2]"}}]},
            {"role":"tool","tool_call_id":"c1","content":"ok"}]}"#,
    );
    assert_refused(
        &attempt(&p, 6, b"plain-m", b"p"),
        "Anthropic tool input must be a JSON object",
        "on anthropic member plain-m",
    );
}

/// (2e) Prompt-cache-control refusals, across dialects and on a same-dialect lane, write the row.
#[test]
fn prompt_cache_control_refusals_are_audited_across_and_within_a_dialect() {
    let (_d, p) = door();
    arrive(
        &p,
        7,
        b"/v1/responses",
        br#"{"model":"p","input":"hi","prompt_cache_retention":"24h"}"#,
    );
    assert_refused(
        &attempt(&p, 7, b"plain-m", b"p"),
        "prompt cache lifetime controls cannot cross protocol dialects",
        "on anthropic member plain-m",
    );
    arrive(
        &p,
        8,
        b"/v1/responses",
        br#"{"model":"r","input":"hi","prompt_cache_retention":"1h"}"#,
    );
    assert_refused(
        &attempt(&p, 8, b"resp-m", b"r"),
        "prompt_cache_retention must be in_memory or 24h",
        "on responses member resp-m",
    );
}

/// (2f) The Anthropic-lane duplicate-key refusal of a relayed caller body writes the row. The
/// repeated member is one busbar does not decide on (`temperature`): a repeated decided member
/// (`max_tokens`) is refused on every lane by the relay itself (`relay_shadowed_decision`).
#[test]
fn a_duplicate_key_anthropic_body_is_refused_and_audited() {
    let (_d, p) = door();
    arrive(
        &p,
        9,
        b"/v1/messages",
        br#"{"model":"p","max_tokens":16,"temperature":0.1,"temperature":0.2,"messages":[{"role":"user","content":"hi"}]}"#,
    );
    let a = attempt(&p, 9, b"plain-m", b"p");
    assert_refused(
        &a,
        "ambiguous or malformed request JSON",
        "ambiguous or malformed request JSON on anthropic member plain-m",
    );
}

/// (3) In a pool mixing native and non-native members, the walk that picks the non-native one
/// ends there (no retry verdict, no breaker strike); the native one carries the schema.
#[test]
fn a_mixed_pool_ends_on_the_non_native_member_and_serves_on_the_native_one() {
    let body: &[u8] = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],
        "response_format":{"type":"json_schema","json_schema":{"name":"o","schema":{"type":"object"}}}}"#;
    let (_d, p) = door();
    arrive(&p, 10, b"/v1/chat/completions", body);
    let a = attempt(&p, 10, b"plain-m", b"p");
    assert_refused(&a, NON_NATIVE, "on anthropic member plain-m");
    arrive(&p, 11, b"/v1/chat/completions", body);
    let served = attempt(&p, 11, b"native-m", b"p");
    assert!(served.to_far_end && !served.done, "{served:?}");
    assert!(
        served.records.iter().all(|r| r.0 != AUDIT_REJECTED),
        "{served:?}"
    );
}
