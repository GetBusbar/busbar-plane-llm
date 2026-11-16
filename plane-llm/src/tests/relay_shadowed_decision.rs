// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! F-RELAY-MODEL (owner ruling Q10): A RELAY NEVER FORWARDS A SHADOWED DECISION. busbar reads the
//! last of a repeated JSON member; a far end that reads the first would serve (and the caller would
//! be billed, budgeted and screened for) another request than the one busbar decided on. So a
//! same-dialect body that repeats a member busbar decides on (`model`, `stream`, the output cap, and
//! the other routing, budget, end-user and prompt members) is refused before dial with 400
//! `invalid_request`, on the fast path (`needs_no_splice`) and the splice path alike, and the ATTEMPT
//! answer carries exactly one `rejected` `egress.unrepresentable` row naming the member: the
//! kernel's refused-unspent trigger (the caller's head, an `AUDIT_REJECTED` row, no
//! `EMIT_TO_FAR_END`), so nothing is billed.

use std::sync::Arc;

use crate::plane_door;
use busbar_contract::abi::mechanism::call::{AbiStr, Blob, Field, Outcome, Span, BLOB_OCTETS};
use busbar_contract::abi::plane::{
    slot, ArriveIn, ArriveOut, OnPieceIn, OnPieceOut, OutField, PlaneOpenIn, PlaneOpenOut,
    RecordWrite, UnitCount, AUDIT_REJECTED, EMIT_DONE, EMIT_TO_FAR_END, FROM_KERNEL, RECORD_AUDIT,
    VERDICT_NONE,
};
use busbar_contract::abi::sdk::test_support::zeroed as z;
use busbar_plugin_loader::dispatch::kinds::plane::Plane;
use busbar_plugin_loader::dispatch::{
    in_head, load_linked, out_head, Bind, DispatchConfig, Dispatcher, Frame, LinkedRow, NoSink,
    Plugin,
};

fn octets(b: &[u8]) -> Blob {
    Blob {
        ptr: b.as_ptr(),
        len: b.len(),
        fmt: BLOB_OCTETS,
        flags: 0,
    }
}

fn text(b: &[u8]) -> AbiStr {
    AbiStr {
        ptr: b.as_ptr(),
        len: b.len(),
    }
}

const fn field(name: &'static [u8], value: &'static [u8]) -> Field {
    Field {
        name: AbiStr {
            ptr: name.as_ptr(),
            len: name.len(),
        },
        value: AbiStr {
            ptr: value.as_ptr(),
            len: value.len(),
        },
    }
}

/// One far end per dialect, each under a pool of its own.
const SETTINGS: &[u8] = br#"{
    "providers": {
        "oa": { "protocol": "openai", "base_url": "https://oa.example" },
        "an": { "protocol": "anthropic", "base_url": "https://an.example" },
        "rs": { "protocol": "responses", "base_url": "https://rs.example" },
        "co": { "protocol": "cohere", "base_url": "https://co.example" },
        "ge": { "protocol": "gemini", "base_url": "https://ge.example" },
        "br": { "protocol": "bedrock", "base_url": "https://bedrock-runtime.us-east-1.amazonaws.com" }
    },
    "models": {
        "oa-m": { "provider": "oa" },
        "an-m": { "provider": "an" },
        "rs-m": { "provider": "rs" },
        "co-m": { "provider": "co" },
        "ge-m": { "provider": "ge" },
        "br-m": { "provider": "br" }
    },
    "pools": {
        "oa-p": { "members": ["oa-m"] },
        "an-p": { "members": ["an-m"] },
        "rs-p": { "members": ["rs-m"] },
        "co-p": { "members": ["co-m"] }
    }
}"#;

const JSON_HEAD: &[Field] = &[field(b"content-type", b"application/json")];
const ANTHROPIC_HEAD: &[Field] = &[
    field(b"content-type", b"application/json"),
    field(b"anthropic-version", b"2023-06-01"),
];

/// A same-dialect lane: its dialect, the URL its caller posts to, the caller's head, its member
/// (whose wire model is its own name) and the pool holding it.
#[derive(Clone, Copy)]
struct Lane {
    dialect: &'static str,
    target: &'static str,
    head: &'static [Field],
    member: &'static str,
    pool: &'static str,
}

const OPENAI: Lane = Lane {
    dialect: "openai",
    target: "/v1/chat/completions",
    head: JSON_HEAD,
    member: "oa-m",
    pool: "oa-p",
};
const ANTHROPIC: Lane = Lane {
    dialect: "anthropic",
    target: "/v1/messages",
    head: ANTHROPIC_HEAD,
    member: "an-m",
    pool: "an-p",
};
const RESPONSES: Lane = Lane {
    dialect: "responses",
    target: "/v1/responses",
    head: JSON_HEAD,
    member: "rs-m",
    pool: "rs-p",
};
const COHERE: Lane = Lane {
    dialect: "cohere",
    target: "/v2/chat",
    head: JSON_HEAD,
    member: "co-m",
    pool: "co-p",
};
const GEMINI: Lane = Lane {
    dialect: "gemini",
    target: "/v1beta/models/ge-m:generateContent",
    head: JSON_HEAD,
    member: "ge-m",
    pool: "ge-m",
};
const BEDROCK: Lane = Lane {
    dialect: "bedrock",
    target: "/model/br-m/converse",
    head: JSON_HEAD,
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

fn arrive(p: &Plugin<Plane>, unit: u64, lane: Lane, body: &str) {
    let mut a: Frame<ArriveIn, ArriveOut> = Frame::new(z(), z());
    (a.input.head, a.out.head) = (in_head(), out_head());
    (a.input.unit, a.input.method, a.input.target) =
        (unit, text(b"POST"), text(lane.target.as_bytes()));
    (a.input.fields, a.input.fields_len) = (lane.head.as_ptr(), lane.head.len());
    a.input.body = octets(body.as_bytes());
    assert_eq!(
        p.call(slot::ARRIVE, &mut a).outcome,
        Outcome::Ready,
        "{} arrives: {body}",
        lane.dialect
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

fn attempt(p: &Plugin<Plane>, unit: u64, member: &str, pool: &str) -> Attempted {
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
    (i.attempt_no, i.member, i.pool) = (1, text(member.as_bytes()), text(pool.as_bytes()));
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

/// One unit: `body` arrives on `lane` and is attempted on its member, reached directly (`via` the
/// member's own name: the fast path) or through its pool (the splice path).
struct Units {
    p: Plugin<Plane>,
    _d: Dispatcher,
    next: u64,
}

impl Units {
    fn new() -> Self {
        let (d, p) = door();
        Units { p, _d: d, next: 0 }
    }

    fn send(&mut self, lane: Lane, body: &str) -> Attempted {
        self.next += 1;
        arrive(&self.p, self.next, lane, body);
        attempt(&self.p, self.next, lane.member, lane.pool)
    }
}

/// The refused-unspent shape: a 400 for the caller, the walk ended, nothing for the far end, and
/// exactly one `rejected` `egress.unrepresentable` row naming the repeated `member` and ending
/// `on <dialect> member <member>`.
fn assert_refused(a: &Attempted, lane: Lane, member: &str, body: &str) {
    let ctx = format!("{} {body}: {a:?}", lane.dialect);
    assert!(
        !a.to_far_end,
        "a shadowed `{member}` reached the far end: {ctx}"
    );
    assert_eq!(a.outcome, Outcome::Ready, "{ctx}");
    assert_eq!(a.status, 400, "{ctx}");
    assert!(a.done, "{ctx}");
    assert_eq!(a.verdict, VERDICT_NONE, "no failover strike: {ctx}");
    assert!(!a.emitted.is_empty(), "the caller is answered: {ctx}");
    assert_eq!(a.records.len(), 1, "{ctx}");
    let (kind, op, action, resource) = &a.records[0];
    assert_eq!((*kind, *op), (AUDIT_REJECTED, RECORD_AUDIT), "{ctx}");
    assert_eq!(action, "egress.unrepresentable", "{ctx}");
    assert!(
        resource.contains(&format!("`{member}`")),
        "the row names `{member}`: {ctx}"
    );
    assert!(
        resource.ends_with(&format!(" on {} member {}", lane.dialect, lane.member)),
        "{ctx}"
    );
    assert!(
        !a.emitted.contains(lane.member),
        "the member is named only in the audit row: {ctx}"
    );
}

/// The forwarded shape: the request goes to the far end, no refusal row.
fn assert_forwarded(a: &Attempted, lane: Lane, body: &str) {
    assert!(a.to_far_end && !a.done, "{} {body}: {a:?}", lane.dialect);
    assert!(
        a.records.iter().all(|r| r.0 != AUDIT_REJECTED),
        "{} {body}: {a:?}",
        lane.dialect
    );
}

/// RED on dev: `{"model":"dear","model":"<member>"}` routed and billed on `<member>` (busbar reads
/// the last) went out byte for byte (`needs_no_splice` checked only the last `model`), so a
/// first-wins far end served `dear`. Every body-model dialect; the escaped twin `model` too;
/// directly (fast path) and through the pool (splice path).
#[test]
fn relay_never_forwards_a_shadowed_model() {
    let mut u = Units::new();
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
            let a = u.send(lane, &body);
            assert_refused(&a, lane, "model", &body);
        }
    }
}

/// Sibling: a repeated `stream` (busbar frames, taps and bills by the last; a first-wins far end
/// answers in the other mode). Every body-model dialect, both paths.
#[test]
fn relay_never_forwards_a_shadowed_stream() {
    let mut u = Units::new();
    for lane in BODY_MODEL {
        let p = prompt(lane);
        for route in [lane.member, lane.pool] {
            for body in [
                format!(r#"{{"model":"{route}","stream":true,{p},"stream":false}}"#),
                format!(r#"{{"stream":false,"model":"{route}",{p},"stream":true}}"#),
            ] {
                let a = u.send(lane, &body);
                assert_refused(&a, lane, "stream", &body);
            }
        }
    }
}

/// Sibling: a repeated output cap (busbar budgets by the last; a first-wins far end generates up to
/// the first). Each dialect's own cap: `max_tokens` (and openai's `max_completion_tokens`,
/// responses' `max_output_tokens`), gemini's `generationConfig.maxOutputTokens` and bedrock's
/// `inferenceConfig.maxTokens`, repeated inside their object or as the whole object.
#[test]
fn relay_never_forwards_a_shadowed_max_tokens() {
    let mut u = Units::new();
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
        let a = u.send(lane, &body);
        assert_refused(&a, lane, member, &body);
    }
}

/// Sibling: every other member busbar decides on. The usage opt-in it meters by
/// (`stream_options`, `stream_options.include_usage`), the end user it limits by (`user`,
/// `metadata`, `metadata.user_id`), the affinity key and prompt the hooks screen and estimate
/// (`system`, `messages`, `input`, `instructions`, `contents`, `systemInstruction`, `tools`) and
/// the lane-pinned cache controls (`prompt_cache_retention`, `prompt_cache_options`).
#[test]
fn relay_never_forwards_a_shadowed_decision_member() {
    let mut u = Units::new();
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
            format!(r#"{{"model":"oa-m","tools":[{{"type":"function","function":{{"name":"f"}}}}],{msgs},"tools":[]}}"#),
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
        let a = u.send(lane, &body);
        assert_refused(&a, lane, member, &body);
    }
}

/// Guard: a body that repeats nothing busbar decides on still goes to the far end on every lane,
/// on both paths (a nested `model` is not the route); a repeated member busbar never reads
/// (`temperature`) is the far end's to judge, on a lane that does not refuse every repeat.
#[test]
fn relay_still_forwards_a_body_with_no_shadowed_decision() {
    let mut u = Units::new();
    for lane in BODY_MODEL {
        let p = prompt(lane);
        for route in [lane.member, lane.pool] {
            let body = format!(
                r#"{{"model":"{route}","stream":false,{p},"metadata":{{"user_id":"alice"}},"zz":{{"model":"inner"}}}}"#
            );
            let a = u.send(lane, &body);
            assert_forwarded(&a, lane, &body);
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
        let a = u.send(lane, body);
        assert_forwarded(&a, lane, body);
    }
}
