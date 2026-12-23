// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! End-to-end tests for Single-Ask ABI (`D_SINGLE_ASK`, plane revision 4) on `busbar-plane-llm`:
//! - `describe` advertises `D_SINGLE_ASK` (`0x01D0`) once with an empty body.
//! - Single-ask passthrough (`openai>openai`): 2 FFI calls (`request` + `piece(P_HEAD|P_BODY|P_END)`),
//!   emitting `UP_BODY_UNCHANGED`, `CL_BODY_UNCHANGED`, final `LEDGER` rows, and `FINISH_CLOSED`,
//!   with byte-for-byte parity against the multi-call path.
//! - Single-ask cross-protocol (`anthropic>openai`): inline request translation (`UP_BODY`) and
//!   coalesced response translation (`BODY` + `LEDGER` + `END` + `FINISH_CLOSED`), with parity
//!   against the multi-call path.
//! - Target mismatch, speculative inline failure, and failover fallback to `Plane::upstream`.
//! - Unchanged-body safety invariants (`Plane::rewrite`, streaming `include_usage` injection,
//!   model alias rewrite, multi-chunk streaming).
//! - `FINISH_CLOSED` placement rules validated against `host_side::codec::plane::answer::walk`.

use std::collections::BTreeMap;
use std::sync::Arc;

use busbar_plugin_sdk::fail::refused;
use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
use busbar_plugin_sdk::ffi::image::Admitted;
use busbar_plugin_sdk::host::{Ctx, Host, HostFns};
#[cfg(not(feature = "answer-slab"))]
use busbar_plugin_sdk::host_side::codec::plane::answer::{walk, Held};
use busbar_plugin_sdk::host_side::codec::plane::answer::{Call, Silent};
use busbar_plugin_sdk::host_side::codec::plane::out::PlaneOut;
use busbar_plugin_sdk::host_side::codec::plane::usage::Declaration;
use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
use busbar_plugin_sdk::plane::{
    encode_candidate_target, pack, slot, tag as ptag, Marker, MemberSetAns, PlaneReq, RefusalRec,
    Target, ATT_HARD, ATT_RELAY, ATT_RETRY, CALLER_HOLDER, CALLER_SIGNED, FC_AUTH, FC_CLIENT,
    FC_SERVER, FROM_CORE, FROM_UPSTREAM, P_BODY, P_END, P_EXHAUSTED, P_HEAD, P_SET,
    RQ_INLINE_TARGET, TGT_CALLER_OWNED,
};
use busbar_plugin_sdk::records::{tag as rtag, Records, Reply, U32Rec, Writer};
use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

const WALL_NS: u64 = 1_767_225_600_000_000_000;
const MONO_NS: u64 = 1_000_000_000;
const MAX_OUT: usize = 1 << 20;

const CONFIG: &[u8] = br#"{"format":5,"models":{"m1":{"provider":"p1"},"m2":{"provider":"p1"}},"fast":{"members":["m1","m2"]},"webhooks":{"openai_responses":true}}"#;

const OPENAI_REQ: &[u8] =
    br#"{"model":"m1","messages":[{"role":"user","content":"Hello, world"}]}"#;
const OPENAI_RESP: &[u8] = br#"{"id":"chatcmpl-1","object":"chat.completion","created":1767225600,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"Hi there!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}}"#;
const ANTHROPIC_REQ: &[u8] =
    br#"{"model":"m1","max_tokens":64,"messages":[{"role":"user","content":"Hello, world"}]}"#;

struct FixedCrypto;
struct FixedStream;

impl StreamDigest for FixedStream {
    fn update(&mut self, _data: &[u8]) {}
    fn finish(self: Box<Self>) -> CryptoOut {
        CryptoOut::written(32, |dst| {
            dst.fill(0x5a);
            Ok(())
        })
    }
}

impl HostCrypto for FixedCrypto {
    fn crypto(_r: &Req<'_>) -> CryptoOut {
        CryptoOut::written(32, |dst| {
            dst.fill(0x5a);
            Ok(())
        })
    }
    fn random(out: &mut [u8]) -> Result<(), u32> {
        out.fill(0x33);
        Ok(())
    }
    fn hmac_sha256_parts(_key: &[u8], _parts: &[&[u8]]) -> Result<[u8; 32], u32> {
        Ok([0x5a; 32])
    }
    fn digest_stream(_alg: u32) -> Result<Box<dyn StreamDigest>, u32> {
        Ok(Box::new(FixedStream))
    }
}

extern "C" fn fixed_now(_: Ctx<'_>) -> u64 {
    WALL_NS
}

extern "C" fn fixed_mono(_: Ctx<'_>) -> u64 {
    MONO_NS
}

const BASE: Host = host::<FixedCrypto>();
static HOST: Host = Host::new(
    0,
    HostFns {
        now: Some(fixed_now),
        mono: Some(fixed_mono),
        ..*BASE.fns()
    },
);

fn open_instance(settings: &[u8]) -> Arc<Instance<Marker>> {
    let image = Admitted::linked(&busbar_plane_models::PLUGIN).expect("linked image");
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
    match image.open::<Marker>(&HOST, settings.to_vec(), 0, &mut lease) {
        OpenAnswer::Done(Status::OK, Some(inst)) => Arc::new(inst),
        _ => panic!("expected clean open"),
    }
}

fn call_out(f: impl for<'loan> FnOnce(&mut OutLease<'loan>) -> Status) -> (Status, Vec<u8>) {
    let mut buf = vec![0_u8; MAX_OUT];
    busbar_plugin_sdk::host_side::entry::guard_fixed(1, 0, &mut buf, |lease| {
        let status = f(lease);
        let bytes = lease.with_answer(<[u8]>::to_vec);
        (status, bytes)
    })
    .expect("host entry guard")
}

/// Strip the leading `TOKEN` record (16 bytes) when an opener returned a live session, so the
/// remaining record stream can be validated by `answer::walk(Call::Request, ...)`.
fn strip_leading_token(answer: &[u8]) -> &[u8] {
    match Records::new(answer).next() {
        Some(Ok(rec)) if rec.tag == rtag::TOKEN => {
            let skip = 8 + rec.body.len().next_multiple_of(8);
            &answer[skip..]
        }
        _ => answer,
    }
}

/// Validate `answer` with the real host codec placement rules (including `AnswerSlab` when enabled).
fn validate_answer(call: Call, piece_flags: u32, answer: &[u8]) {
    let slice = if call == Call::Request {
        strip_leading_token(answer)
    } else {
        answer
    };
    #[cfg(feature = "answer-slab")]
    {
        busbar_plugin_sdk::host_side::codec::plane::answer::decode_recording(
            call,
            false,
            Declaration::legacy()
                .with_piece_flags(piece_flags)
                .with_answer_slab(true),
            Records::new(slice),
            &mut |_| {},
            &mut |_| {},
            &mut Silent,
        )
        .unwrap_or_else(|err| panic!("invalid {call:?} answer: {err:?}"));
    }
    #[cfg(not(feature = "answer-slab"))]
    {
        walk(
            call,
            false,
            Declaration::legacy().with_piece_flags(piece_flags),
            Records::new(slice),
            &mut Silent,
            &mut |_| {},
        )
        .unwrap_or_else(|err| panic!("invalid {call:?} answer: {err:?}"));
    }
}

fn target_for<'a>(protocol: &'a str, member: &'a str, upstream: &'a str) -> Target<'a> {
    Target {
        attempt: 1,
        flags: 0,
        protocol: Str::new(protocol),
        member: Str::new(member),
        base_path: Str::new(""),
        upstream: Str::new(upstream),
        provider: Str::new("{}"),
        params: Slice::new(&[]),
        admission: Bytes::new(&[]),
    }
}

fn candidate_identity(target: &Target<'_>) -> Vec<u8> {
    let mut r = Reply::new();
    encode_candidate_target(&mut r, target).expect("encode candidate target");
    r.as_bytes().to_vec()
}

fn head_records(status: u32, content_type: &str) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        rtag::H_STATUS,
        &U32Rec {
            value: status,
            _r: 0,
        },
    )
    .expect("status");
    r.put_pair(rtag::PAIR, "content-type", content_type.as_bytes())
        .expect("content-type");
    r.as_bytes().to_vec()
}

fn coalesced_head_body(status: u32, content_type: &str, body: &[u8]) -> Vec<u8> {
    let head = head_records(status, content_type);
    let head_len = u32::try_from(head.len()).expect("head fits u32");
    let mut buf = Vec::with_capacity(4 + head.len() + body.len());
    buf.extend_from_slice(&head_len.to_le_bytes());
    buf.extend_from_slice(&head);
    buf.extend_from_slice(body);
    buf
}

fn has_tag(answer: &[u8], want: u16) -> bool {
    Records::new(strip_leading_token(answer))
        .map(|r| r.expect("framed record"))
        .any(|r| r.tag == want)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DecodedUpstream {
    method: Option<String>,
    path: Option<String>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    saw_up_body_unchanged: bool,
    saw_up_body: bool,
}

fn decode_upstream(call: Call, answer: &[u8], client_body: &[u8]) -> DecodedUpstream {
    let slice = if call == Call::Request {
        strip_leading_token(answer)
    } else {
        answer
    };
    let mut out = DecodedUpstream::default();
    let mut handle = |item: PlaneOut<'_>| match item {
        PlaneOut::UpMethod(m) => out.method = Some(m.to_owned()),
        PlaneOut::UpPath(p) => out.path = Some(p.to_owned()),
        PlaneOut::Header(k, v) => out.headers.push((k.to_owned(), v.to_vec())),
        PlaneOut::UpBody(b) => {
            out.saw_up_body = true;
            out.body.extend_from_slice(b);
        }
        PlaneOut::UpBodyUnchanged => {
            out.saw_up_body_unchanged = true;
            out.body.extend_from_slice(client_body);
        }
        _ => {}
    };
    #[cfg(feature = "answer-slab")]
    {
        busbar_plugin_sdk::host_side::codec::plane::answer::decode_recording(
            call,
            false,
            Declaration::legacy().with_answer_slab(true),
            Records::new(slice),
            &mut handle,
            &mut |_| {},
            &mut Silent,
        )
        .expect("valid upstream answer");
    }
    #[cfg(not(feature = "answer-slab"))]
    {
        walk(
            call,
            false,
            Declaration::legacy(),
            Records::new(slice),
            &mut Silent,
            &mut |held| {
                if let Held::Out(item) = held {
                    handle(item);
                }
            },
        )
        .expect("valid upstream answer");
    }
    out
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DecodedClient {
    status: Option<u32>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ledger: BTreeMap<String, u64>,
    ended: bool,
    finish_closed: bool,
    saw_body_unchanged: bool,
    saw_body: bool,
    attempt: Option<(u32, u32)>,
}

fn absorb_client(
    decoded: &mut DecodedClient,
    call: Call,
    piece_flags: u32,
    answer: &[u8],
    raw_upstream_body: &[u8],
) {
    let slice = if call == Call::Request {
        strip_leading_token(answer)
    } else {
        answer
    };
    let mut handle = |item: PlaneOut<'_>| match item {
        PlaneOut::Respond { status, .. } => decoded.status = Some(u32::from(status)),
        PlaneOut::Header(k, v) => decoded.headers.push((k.to_owned(), v.to_vec())),
        PlaneOut::Body(b) => {
            decoded.saw_body = true;
            decoded.body.extend_from_slice(b);
        }
        PlaneOut::BodyUnchanged => {
            decoded.saw_body_unchanged = true;
            decoded.body.extend_from_slice(raw_upstream_body);
        }
        PlaneOut::Ledger {
            thing,
            total_micros,
        } => {
            decoded.ledger.insert(thing.to_owned(), total_micros);
        }
        PlaneOut::End => decoded.ended = true,
        PlaneOut::FinishClosed => decoded.finish_closed = true,
        PlaneOut::Attempt { verdict, class, .. } => {
            decoded.attempt = Some((verdict, class));
        }
        _ => {}
    };
    #[cfg(feature = "answer-slab")]
    {
        busbar_plugin_sdk::host_side::codec::plane::answer::decode_recording(
            call,
            false,
            Declaration::legacy()
                .with_piece_flags(piece_flags)
                .with_answer_slab(true),
            Records::new(slice),
            &mut handle,
            &mut |_| {},
            &mut Silent,
        )
        .expect("valid client answer");
    }
    #[cfg(not(feature = "answer-slab"))]
    {
        walk(
            call,
            false,
            Declaration::legacy().with_piece_flags(piece_flags),
            Records::new(slice),
            &mut Silent,
            &mut |held| {
                if let Held::Out(item) = held {
                    handle(item);
                }
            },
        )
        .expect("valid client answer");
    }
}

fn open_request(
    inst: &Arc<Instance<Marker>>,
    route: u32,
    path: &str,
    flags: u32,
    auth: u32,
    identity: &[u8],
    body: &[u8],
) -> (Status, Option<Session<Marker>>, Vec<u8>) {
    let headers = [Pair {
        name: Str::new("content-type"),
        value: Bytes::new(b"application/json"),
    }];
    let req = PlaneReq {
        route,
        flags,
        auth,
        _r: 0,
        method: Str::new("POST"),
        path: Str::new(path),
        query: Str::new(""),
        headers: Slice::new(&headers),
        identity: Bytes::new(identity),
        request_id: 42,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    let mut session = None;
    let (status, answer) = call_out(|lease| {
        pack::request(MONO_NS, &req, Bytes::new(body), |call| {
            let (st, s) = inst.open_session(slot::request, call, lease);
            session = s;
            st
        })
    });
    (status, session, answer)
}

#[test]
fn describe_advertises_d_single_ask_once_with_empty_body() {
    let image = Admitted::linked(&busbar_plane_models::PLUGIN).expect("linked image");
    let (status, desc) = call_out(|lease| image.describe(&HOST, lease));
    assert_eq!(status, Status::OK);
    let hits: Vec<_> = Records::new(&desc)
        .map(|r| r.expect("framed record"))
        .filter(|r| r.tag == ptag::D_SINGLE_ASK)
        .collect();
    assert_eq!(hits.len(), 1, "D_SINGLE_ASK must be emitted once");
    assert!(hits[0].body.is_empty(), "D_SINGLE_ASK body must be empty");
}

#[test]
fn single_ask_passthrough_openai_to_openai_two_calls_and_parity() {
    let inst = open_instance(CONFIG);
    let target = target_for("openai", "m1", "m1");
    let id_bytes = candidate_identity(&target);

    // Path A: Single-ask (2 FFI calls total: request + coalesced piece, zero Plane::end).
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_bytes,
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("forwarded request opens session");
    let sa_up = decode_upstream(Call::Request, &req_ans, OPENAI_REQ);
    assert!(sa_up.saw_up_body_unchanged, "must emit UP_BODY_UNCHANGED");
    assert!(!sa_up.saw_up_body, "must not copy body across FFI");
    assert_eq!(sa_up.method.as_deref(), Some("POST"));
    assert_eq!(sa_up.path.as_deref(), Some("/v1/chat/completions"));
    assert_eq!(sa_up.body, OPENAI_REQ);

    let combined = coalesced_head_body(200, "application/json", OPENAI_RESP);
    let (st, piece_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&combined),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut sa_client = DecodedClient::default();
    absorb_client(
        &mut sa_client,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &piece_ans,
        OPENAI_RESP,
    );
    assert!(sa_client.saw_body_unchanged, "must emit CL_BODY_UNCHANGED");
    assert!(
        !sa_client.saw_body,
        "must not emit BODY alongside unchanged"
    );
    assert!(sa_client.ended, "must emit END");
    assert!(sa_client.finish_closed, "must emit FINISH_CLOSED");
    assert!(
        session.is_retired(),
        "FINISH_CLOSED must auto-retire the host Session handle"
    );
    assert_eq!(sa_client.status, Some(200));
    assert_eq!(sa_client.body, OPENAI_RESP);
    assert_eq!(sa_client.ledger.get("input"), Some(&12_000_000));
    assert_eq!(sa_client.ledger.get("output"), Some(&5_000_000));
    assert_eq!(sa_client.ledger.get("per_request"), Some(&1_000_000));
    // Retire the host handle without calling Plane::end or cancel.
    session.retire();

    // Path B: Legacy multi-call (request + upstream + piece(P_HEAD) + piece(P_BODY|P_END)).
    let (st, multi_session, multi_req) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        0,
        CALLER_HOLDER,
        &[],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    validate_answer(Call::Request, 0, &multi_req);
    let mut multi_session = multi_session.expect("multi session");

    let (st, up_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &target, |call| {
            multi_session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let multi_up = decode_upstream(Call::Upstream, &up_ans, OPENAI_REQ);
    assert_eq!(
        sa_up, multi_up,
        "inline upstream must match Plane::upstream"
    );

    let head = head_records(200, "application/json");
    let (st, head_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&head),
            |call| multi_session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut multi_client = DecodedClient::default();
    absorb_client(
        &mut multi_client,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD,
        &head_ans,
        &[],
    );
    let (st, body_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(OPENAI_RESP),
            |call| multi_session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    absorb_client(
        &mut multi_client,
        Call::Piece(FROM_UPSTREAM),
        P_BODY | P_END,
        &body_ans,
        OPENAI_RESP,
    );
    if multi_client.finish_closed {
        multi_session.retire();
    } else {
        let (st, end_ans) =
            call_out(|lease| pack::end(MONO_NS, |call| multi_session.end(slot::end, call, lease)));
        assert_eq!(st, Status::OK);
        absorb_client(&mut multi_client, Call::End, 0, &end_ans, &[]);
    }
    assert_eq!(sa_client.status, multi_client.status);
    assert_eq!(sa_client.headers, multi_client.headers);
    assert_eq!(sa_client.body, multi_client.body);
    assert_eq!(sa_client.ledger, multi_client.ledger);
    assert_eq!(sa_client.ended, multi_client.ended);
}

#[test]
fn single_ask_cross_protocol_anthropic_to_openai_two_calls_and_parity() {
    let inst = open_instance(CONFIG);
    let target = target_for("openai", "m1", "m1");
    let id_bytes = candidate_identity(&target);

    // Single-ask cross-protocol: Anthropic request translated inline to OpenAI in Call::Request.
    let (st, session, req_ans) = open_request(
        &inst,
        1,
        "/v1/messages",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_bytes,
        ANTHROPIC_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let sa_up = decode_upstream(Call::Request, &req_ans, ANTHROPIC_REQ);
    assert!(sa_up.saw_up_body, "translated request must emit UP_BODY");
    assert!(
        !sa_up.saw_up_body_unchanged,
        "translated request must never emit UP_BODY_UNCHANGED"
    );
    assert_eq!(sa_up.path.as_deref(), Some("/v1/chat/completions"));

    let combined = coalesced_head_body(200, "application/json", OPENAI_RESP);
    let (st, piece_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&combined),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut sa_client = DecodedClient::default();
    absorb_client(
        &mut sa_client,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &piece_ans,
        OPENAI_RESP,
    );
    assert!(sa_client.saw_body, "translated response must emit BODY");
    assert!(
        !sa_client.saw_body_unchanged,
        "translated response must never emit CL_BODY_UNCHANGED"
    );
    assert!(sa_client.ended);
    assert!(sa_client.finish_closed);
    assert!(session.is_retired());
    assert_eq!(sa_client.status, Some(200));
    assert_eq!(sa_client.ledger.get("input"), Some(&12_000_000));
    assert_eq!(sa_client.ledger.get("output"), Some(&5_000_000));
    assert_eq!(sa_client.ledger.get("per_request"), Some(&1_000_000));
    session.retire();

    // Multi-call parity check for anthropic>openai.
    let (st, multi_session, _) = open_request(
        &inst,
        1,
        "/v1/messages",
        0,
        CALLER_HOLDER,
        &[],
        ANTHROPIC_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut multi_session = multi_session.expect("multi session");
    let (st, up_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &target, |call| {
            multi_session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let multi_up = decode_upstream(Call::Upstream, &up_ans, ANTHROPIC_REQ);
    assert_eq!(sa_up, multi_up);

    let head = head_records(200, "application/json");
    let (st, head_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&head),
            |call| multi_session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut multi_client = DecodedClient::default();
    absorb_client(
        &mut multi_client,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD,
        &head_ans,
        &[],
    );
    let (st, body_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(OPENAI_RESP),
            |call| multi_session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    absorb_client(
        &mut multi_client,
        Call::Piece(FROM_UPSTREAM),
        P_BODY | P_END,
        &body_ans,
        OPENAI_RESP,
    );
    if multi_client.finish_closed {
        multi_session.retire();
    } else {
        let (st, end_ans) =
            call_out(|lease| pack::end(MONO_NS, |call| multi_session.end(slot::end, call, lease)));
        assert_eq!(st, Status::OK);
        absorb_client(&mut multi_client, Call::End, 0, &end_ans, &[]);
    }
    assert_eq!(sa_client.status, multi_client.status);
    assert_eq!(sa_client.headers, multi_client.headers);
    assert_eq!(sa_client.body, multi_client.body);
    assert_eq!(sa_client.ledger, multi_client.ledger);
}

#[test]
fn target_mismatch_and_inline_errors_fall_back_cleanly_to_upstream() {
    let inst = open_instance(CONFIG);

    // 1. Model mismatch: client asks for "m2", candidate is "m1". Must omit inline upstream.
    let cand_m1 = target_for("openai", "m1", "m1");
    let id_m1 = candidate_identity(&cand_m1);
    let req_m2 = br#"{"model":"m2","messages":[{"role":"user","content":"hi"}]}"#;
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_m1,
        req_m2,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let up = decode_upstream(Call::Request, &req_ans, req_m2);
    assert!(up.method.is_none(), "mismatch must emit no inline method");
    assert!(up.path.is_none(), "mismatch must emit no inline path");
    assert!(!up.saw_up_body && !up.saw_up_body_unchanged);

    // Core then invokes Plane::upstream with the walked target "m2".
    let target_m2 = target_for("openai", "m2", "m2");
    let (st, up_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &target_m2, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let up2 = decode_upstream(Call::Upstream, &up_ans, req_m2);
    assert!(up2.saw_up_body_unchanged);
    assert_eq!(up2.path.as_deref(), Some("/v1/chat/completions"));
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);

    // 2. Unservable candidate dialect: request must omit inline upstream and emit NO ATT_DECLINE.
    let bad_cand = target_for("unknown-dialect", "m1", "m1");
    let id_bad = candidate_identity(&bad_cand);
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_bad,
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    validate_answer(Call::Request, 0, &req_ans);
    assert!(!has_tag(&req_ans, ptag::ATTEMPT));
    assert!(!has_tag(&req_ans, ptag::UP_BODY));
    assert!(!has_tag(&req_ans, ptag::UP_BODY_UNCHANGED));
    // Subsequent upstream(bad_cand) properly declines.
    let (st, decl_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &bad_cand, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    validate_answer(Call::Upstream, 0, &decl_ans);
    assert!(has_tag(&decl_ans, ptag::ATTEMPT));
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);

    // 3. Duplicate-key JSON request (L17-04): speculative inline upstream must fail cleanly
    //    without emitting UP_BODY_UNCHANGED or ATT_DECLINE; Plane::upstream handles the decline.
    let dup_req = br#"{"model":"m1","model":"m1","messages":[{"role":"user","content":"hi"}]}"#;
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_m1,
        dup_req,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    validate_answer(Call::Request, 0, &req_ans);
    assert!(!has_tag(&req_ans, ptag::ATTEMPT));
    assert!(!has_tag(&req_ans, ptag::UP_BODY));
    assert!(!has_tag(&req_ans, ptag::UP_BODY_UNCHANGED));
    let (st, decl_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &cand_m1, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    validate_answer(Call::Upstream, 0, &decl_ans);
    assert!(has_tag(&decl_ans, ptag::ATTEMPT));
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);
}

#[test]
fn failover_after_speculative_inline_upstream_recovers_on_second_attempt() {
    let inst = open_instance(CONFIG);
    let cand_m1 = target_for("openai", "m1", "m1");
    let id_m1 = candidate_identity(&cand_m1);
    let pool_req = br#"{"model":"fast","messages":[{"role":"user","content":"hi"}]}"#;

    // Pool "fast" matches candidate m1; model is rewritten ("fast" -> "m1"), so UP_BODY is emitted.
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_m1,
        pool_req,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let up1 = decode_upstream(Call::Request, &req_ans, pool_req);
    assert!(up1.saw_up_body, "alias rewrite must emit UP_BODY");
    assert!(
        !up1.saw_up_body_unchanged,
        "alias rewrite must never emit UP_BODY_UNCHANGED"
    );

    // Attempt 1 (m1) fails with 503: emits ATT_RETRY and MUST NOT emit FINISH_CLOSED.
    let err_503 = coalesced_head_body(
        503,
        "application/json",
        br#"{"error":{"message":"overloaded"}}"#,
    );
    let (st, p1_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&err_503),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c1 = DecodedClient::default();
    absorb_client(
        &mut c1,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p1_ans,
        &[],
    );
    assert_eq!(c1.attempt, Some((ATT_RETRY, FC_SERVER)));
    assert!(
        !c1.finish_closed,
        "ATT_RETRY must keep session open for failover"
    );

    // Attempt 2 (m2): host calls Plane::upstream(m2), then m2 succeeds with 200.
    let mut target_m2 = target_for("openai", "m2", "m2");
    target_m2.attempt = 2;
    let (st, up2_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &target_m2, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    validate_answer(Call::Upstream, 0, &up2_ans);

    let ok_200 = coalesced_head_body(200, "application/json", OPENAI_RESP);
    let (st, p2_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&ok_200),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c2 = DecodedClient::default();
    absorb_client(
        &mut c2,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p2_ans,
        OPENAI_RESP,
    );
    assert_eq!(c2.status, Some(200));
    assert!(c2.saw_body_unchanged);
    assert!(c2.ended);
    assert!(c2.finish_closed);
    session.retire();
}

#[test]
fn unchanged_body_markers_respect_rewrite_and_stream_injection_invariants() {
    let inst = open_instance(CONFIG);
    let target = target_for("openai", "m1", "m1");
    let id_bytes = candidate_identity(&target);

    // 1. After Plane::rewrite, upstream() MUST emit UP_BODY (never UP_BODY_UNCHANGED).
    let (st, session, _) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        0,
        CALLER_HOLDER,
        &[],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let rewrite = br#"{"messages":[{"role":"user","content":"Rewritten prompt"}]}"#;
    let (st, _) = call_out(|lease| {
        pack::rewrite(MONO_NS, Bytes::new(rewrite), |call| {
            session.call(slot::rewrite, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let (st, up_ans) = call_out(|lease| {
        pack::upstream(MONO_NS, &target, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let up = decode_upstream(Call::Upstream, &up_ans, OPENAI_REQ);
    assert!(up.saw_up_body, "rewritten body must emit UP_BODY");
    assert!(
        !up.saw_up_body_unchanged,
        "rewritten body must never emit UP_BODY_UNCHANGED"
    );
    assert!(
        String::from_utf8_lossy(&up.body).contains("Rewritten prompt"),
        "upstream body must reflect rewrite"
    );
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);

    // 2. Streaming openai>openai WITHOUT stream_options.include_usage injects it -> UP_BODY.
    let stream_no_opt =
        br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_bytes,
        stream_no_opt,
    );
    assert_eq!(st, Status::OK);
    let session = session.expect("session");
    let up = decode_upstream(Call::Request, &req_ans, stream_no_opt);
    assert!(up.saw_up_body, "include_usage injection must emit UP_BODY");
    assert!(!up.saw_up_body_unchanged);
    assert!(String::from_utf8_lossy(&up.body).contains("include_usage"));
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);

    // 3. Streaming openai>openai WITH stream_options.include_usage:true -> UP_BODY_UNCHANGED,
    //    and multi-chunk SSE response emits CL_BODY_UNCHANGED on each chunk and FINISH_CLOSED
    //    only on the final P_END chunk.
    let stream_with_opt = br#"{"model":"m1","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#;
    let (st, session, req_ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        RQ_INLINE_TARGET,
        CALLER_HOLDER,
        &id_bytes,
        stream_with_opt,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let up = decode_upstream(Call::Request, &req_ans, stream_with_opt);
    assert!(up.saw_up_body_unchanged);
    assert!(!up.saw_up_body);

    let chunk1 = b"data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1767225600,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n";
    let first = coalesced_head_body(200, "text/event-stream", chunk1);
    let (st, p1_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY,
            Bytes::new(&first),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c1 = DecodedClient::default();
    absorb_client(
        &mut c1,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY,
        &p1_ans,
        chunk1,
    );
    assert!(c1.saw_body_unchanged);
    assert!(!c1.ended);
    assert!(
        !c1.finish_closed,
        "non-final P_HEAD|P_BODY must not emit FINISH_CLOSED"
    );

    let chunk2 = b"data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1767225600,\"model\":\"m1\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\ndata: [DONE]\n\n";
    let (st, p2_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(chunk2),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c2 = DecodedClient::default();
    absorb_client(
        &mut c2,
        Call::Piece(FROM_UPSTREAM),
        P_BODY | P_END,
        &p2_ans,
        chunk2,
    );
    assert!(c2.saw_body_unchanged);
    assert!(c2.ended);
    assert!(c2.finish_closed);
    assert_eq!(c2.ledger.get("input"), Some(&4_000_000));
    assert_eq!(c2.ledger.get("output"), Some(&2_000_000));
    session.retire();
}

#[test]
fn finish_closed_placement_rules_for_local_admin_webhook_and_errors() {
    let inst = open_instance(CONFIG);

    // 1. Local refusal in request (malformed JSON -> 400): emits FINISH_CLOSED, zero session slot.
    let (st, session, ans) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        0,
        CALLER_HOLDER,
        &[],
        b"{not json",
    );
    assert_eq!(st, Status::OK);
    assert!(
        session.is_none(),
        "local refusal must retire session inside request"
    );
    let mut c = DecodedClient::default();
    absorb_client(&mut c, Call::Request, 0, &ans, &[]);
    assert_eq!(c.status, Some(400));
    assert!(c.ended);
    assert!(c.finish_closed);

    // 2. Local webhook ack in request: emits FINISH_CLOSED, zero session slot.
    let webhook_body = br#"{"id":"evt_1","object":"event","created_at":1752000000,"type":"response.completed","data":{"id":"resp_1"}}"#;
    let (st, session, ans) = open_request(
        &inst,
        11,
        "/v1/llm/webhooks/openai",
        0,
        CALLER_SIGNED,
        &[],
        webhook_body,
    );
    assert_eq!(st, Status::OK);
    assert!(session.is_none(), "webhook ack must retire session");
    let mut c = DecodedClient::default();
    absorb_client(&mut c, Call::Request, 0, &ans, &[]);
    assert_eq!(c.status, Some(200));
    assert!(c.ended);
    assert!(c.finish_closed);

    // 3. Admin /models view in request: emits FINISH_CLOSED, zero session slot.
    let req_models = PlaneReq {
        route: 26,
        flags: 0,
        auth: CALLER_HOLDER,
        _r: 0,
        method: Str::new("GET"),
        path: Str::new("/models"),
        query: Str::new(""),
        headers: Slice::new(&[]),
        identity: Bytes::new(&[]),
        request_id: 43,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    let mut models_session = None;
    let (st, ans) = call_out(|lease| {
        pack::request(MONO_NS, &req_models, Bytes::new(&[]), |call| {
            let (status, s) = inst.open_session(slot::request, call, lease);
            models_session = s;
            status
        })
    });
    assert_eq!(st, Status::OK);
    assert!(models_session.is_none());
    let mut c = DecodedClient::default();
    absorb_client(&mut c, Call::Request, 0, &ans, &[]);
    assert_eq!(c.status, Some(200));
    assert!(c.finish_closed);

    // 4. Admin /pools with configured pools: emits MEMBER_SET_HEALTH WITHOUT FINISH_CLOSED,
    //    then P_SET piece emits JSON + FINISH_CLOSED.
    let req_pools = PlaneReq {
        route: 25,
        flags: 0,
        auth: CALLER_HOLDER,
        _r: 0,
        method: Str::new("GET"),
        path: Str::new("/pools"),
        query: Str::new(""),
        headers: Slice::new(&[]),
        identity: Bytes::new(&[]),
        request_id: 44,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    let mut pools_session = None;
    let (st, ans) = call_out(|lease| {
        pack::request(MONO_NS, &req_pools, Bytes::new(&[]), |call| {
            let (status, s) = inst.open_session(slot::request, call, lease);
            pools_session = s;
            status
        })
    });
    assert_eq!(st, Status::OK);
    validate_answer(Call::Request, 0, &ans);
    assert!(!has_tag(&ans, ptag::FINISH_CLOSED));
    let mut pools_session = pools_session.expect("pools view awaits P_SET");

    let mut set_ans = Reply::new();
    set_ans
        .put_pod(
            ptag::MEMBER_SET_HEALTH_ANS,
            &MemberSetAns {
                check: 0,
                status: 0,
                usable: 1,
                _r: 0,
                inflight: 0,
                trip_count: 0,
            },
        )
        .expect("set health ans");
    let (st, pset_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_CORE,
            0,
            P_SET,
            Bytes::new(set_ans.as_bytes()),
            |call| pools_session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c = DecodedClient::default();
    absorb_client(&mut c, Call::Piece(FROM_CORE), P_SET, &pset_ans, &[]);
    assert_eq!(c.status, Some(200));
    assert!(c.ended);
    assert!(c.finish_closed);
    pools_session.retire();

    // 5. ATT_RELAY (BYOK 401) on P_END emits FINISH_CLOSED; ATT_HARD (operator 401) does NOT,
    //    and P_EXHAUSTED keeps session on normal Plane::end().
    let (st, session, _) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        0,
        CALLER_HOLDER,
        &[],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let mut byok_target = target_for("openai", "m1", "m1");
    byok_target.flags = TGT_CALLER_OWNED;
    let (st, _) = call_out(|lease| {
        pack::upstream(MONO_NS, &byok_target, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let err_401 = coalesced_head_body(
        401,
        "application/json",
        br#"{"error":{"message":"invalid key","type":"invalid_request_error"}}"#,
    );
    let (st, p_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&err_401),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c = DecodedClient::default();
    absorb_client(
        &mut c,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p_ans,
        &[],
    );
    assert_eq!(c.attempt, Some((ATT_RELAY, FC_CLIENT)));
    assert_eq!(c.status, Some(401));
    assert!(c.ended);
    assert!(c.finish_closed);
    session.retire();

    // Operator 401 -> ATT_HARD (no FINISH_CLOSED), then P_EXHAUSTED -> normal end().
    let (st, session, _) = open_request(
        &inst,
        2,
        "/v1/chat/completions",
        0,
        CALLER_HOLDER,
        &[],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut session = session.expect("session");
    let op_target = target_for("openai", "m1", "m1");
    let (st, _) = call_out(|lease| {
        pack::upstream(MONO_NS, &op_target, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let (st, p_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&err_401),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c = DecodedClient::default();
    absorb_client(
        &mut c,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p_ans,
        &[],
    );
    assert_eq!(c.attempt, Some((ATT_HARD, FC_AUTH)));
    assert!(
        !c.finish_closed,
        "ATT_HARD must not emit FINISH_CLOSED while walk may continue"
    );

    let mut ref_buf = Reply::new();
    ref_buf
        .put_pod_tail(
            ptag::REFUSAL,
            &RefusalRec {
                status: 503,
                code: refused::R_NO_ROUTE,
            },
            b"exhausted",
        )
        .expect("refusal");
    let (st, ex_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_CORE,
            0,
            P_EXHAUSTED,
            Bytes::new(ref_buf.as_bytes()),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut ex_c = DecodedClient::default();
    absorb_client(&mut ex_c, Call::Piece(FROM_CORE), P_EXHAUSTED, &ex_ans, &[]);
    assert_eq!(ex_c.status, Some(401));
    assert!(ex_c.ended);
    assert!(!ex_c.finish_closed);
    let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| session.end(slot::end, call, lease)));
    assert_eq!(st, Status::OK);
}

#[test]
fn fast_openai_passthrough_full_differential_parity_and_promotion() {
    fn open_req_headers(
        inst: &Arc<Instance<Marker>>,
        flags: u32,
        identity: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
    ) -> (Status, Option<Session<Marker>>, Vec<u8>) {
        let pairs: Vec<Pair<'_>> = headers
            .iter()
            .map(|&(k, v)| Pair {
                name: Str::new(k),
                value: Bytes::new(v),
            })
            .collect();
        let req = PlaneReq {
            route: 2,
            flags,
            auth: CALLER_HOLDER,
            _r: 0,
            method: Str::new("POST"),
            path: Str::new("/v1/chat/completions"),
            query: Str::new(""),
            headers: Slice::new(&pairs),
            identity: Bytes::new(identity),
            request_id: 99,
            carrier: 0,
            work: Str::new(""),
            ticket_record: Bytes::new(&[]),
        };
        let mut session = None;
        let (status, answer) = call_out(|lease| {
            pack::request(MONO_NS, &req, Bytes::new(body), |call| {
                let (st, s) = inst.open_session(slot::request, call, lease);
                session = s;
                st
            })
        });
        (status, session, answer)
    }

    fn head_with_pairs(status: u32, pairs: &[(&str, &[u8])]) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod(
            rtag::H_STATUS,
            &U32Rec {
                value: status,
                _r: 0,
            },
        )
        .expect("status");
        for &(k, v) in pairs {
            r.put_pair(rtag::PAIR, k, v).expect("pair");
        }
        r.as_bytes().to_vec()
    }

    fn coalesced_with_pairs(status: u32, pairs: &[(&str, &[u8])], body: &[u8]) -> Vec<u8> {
        let head = head_with_pairs(status, pairs);
        let head_len = u32::try_from(head.len()).expect("head fits u32");
        let mut buf = Vec::with_capacity(4 + head.len() + body.len());
        buf.extend_from_slice(&head_len.to_le_bytes());
        buf.extend_from_slice(&head);
        buf.extend_from_slice(body);
        buf
    }

    let inst = open_instance(CONFIG);
    let target = target_for("openai", "m1", "m1");
    let id_bytes = candidate_identity(&target);
    let resp_cached = br#"{"id":"chatcmpl-diff","object":"chat.completion","created":1767225600,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":7,"total_tokens":27,"prompt_tokens_details":{"cached_tokens":8}}}"#;

    let req_headers: &[(&str, &[u8])] = &[
        ("Content-Type", b"application/json; charset=utf-8"),
        ("Content-Type", b"text/plain"),
        ("Authorization", b"Bearer sk-caller-secret"),
        ("OpenAI-Organization", b"org-caller"),
        ("Accept", b"*/*"),
        ("User-Agent", b"custom-sdk/1.0"),
        ("X-Trace-Id", b"trace-abc"),
    ];

    // Case 1: Full request + response differential parity with and without upstream x-request-id.
    type HeaderPair<'a> = (&'a str, &'a [u8]);
    let resp_header_cases: &[&[HeaderPair<'_>]] = &[
        &[
            ("Content-Type", b"application/json"),
            ("OpenAI-Organization", b"org-secret"),
            ("X-RateLimit-Remaining", b"42"),
            ("Connection", b"keep-alive"),
            ("X-Custom-Resp", b"val-1"),
        ],
        &[
            ("X-Custom-First", b"before-ct"),
            ("Content-Type", b"application/json; charset=utf-8"),
            ("X-Request-Id", b"req_upstream_777"),
            ("OpenAI-Project", b"proj-secret"),
            ("X-Custom-Resp", b"val-2"),
        ],
    ];

    for &resp_headers in resp_header_cases {
        // FastOpenAi path (RQ_INLINE_TARGET + coalesced piece).
        let (st, fast_session, fast_req) =
            open_req_headers(&inst, RQ_INLINE_TARGET, &id_bytes, req_headers, OPENAI_REQ);
        assert_eq!(st, Status::OK);
        let mut fast_session = fast_session.expect("fast session");
        let fast_up = decode_upstream(Call::Request, &fast_req, OPENAI_REQ);
        assert!(fast_up.saw_up_body_unchanged);

        let coalesced = coalesced_with_pairs(200, resp_headers, resp_cached);
        let (st, fast_piece) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_HEAD | P_BODY | P_END,
                Bytes::new(&coalesced),
                |call| fast_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK);
        let mut fast_client = DecodedClient::default();
        absorb_client(
            &mut fast_client,
            Call::Piece(FROM_UPSTREAM),
            P_HEAD | P_BODY | P_END,
            &fast_piece,
            resp_cached,
        );
        assert!(fast_client.finish_closed);
        assert!(fast_session.is_retired());
        fast_session.retire();

        // Relay path (no RQ_INLINE_TARGET -> Plane::upstream -> P_HEAD + P_BODY|P_END -> Plane::end).
        let (st, relay_session, relay_req) =
            open_req_headers(&inst, 0, &[], req_headers, OPENAI_REQ);
        assert_eq!(st, Status::OK);
        validate_answer(Call::Request, 0, &relay_req);
        let mut relay_session = relay_session.expect("relay session");

        let (st, relay_up_ans) = call_out(|lease| {
            pack::upstream(MONO_NS, &target, |call| {
                relay_session.call(slot::upstream, call, lease)
            })
        });
        assert_eq!(st, Status::OK);
        let relay_up = decode_upstream(Call::Upstream, &relay_up_ans, OPENAI_REQ);
        assert_eq!(
            fast_up, relay_up,
            "FastOpenAi request records must match Relay byte-for-byte"
        );

        let head = head_with_pairs(200, resp_headers);
        let (st, head_ans) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_HEAD,
                Bytes::new(&head),
                |call| relay_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK);
        let mut relay_client = DecodedClient::default();
        absorb_client(
            &mut relay_client,
            Call::Piece(FROM_UPSTREAM),
            P_HEAD,
            &head_ans,
            &[],
        );

        let (st, body_ans) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_BODY | P_END,
                Bytes::new(resp_cached),
                |call| relay_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK);
        absorb_client(
            &mut relay_client,
            Call::Piece(FROM_UPSTREAM),
            P_BODY | P_END,
            &body_ans,
            resp_cached,
        );
        if relay_client.finish_closed {
            relay_session.retire();
        } else {
            let (st, end_ans) = call_out(|lease| {
                pack::end(MONO_NS + 5_000_000, |call| {
                    relay_session.end(slot::end, call, lease)
                })
            });
            assert_eq!(st, Status::OK);
            absorb_client(&mut relay_client, Call::End, 0, &end_ans, &[]);
        }

        assert_eq!(fast_client.status, relay_client.status);
        assert_eq!(fast_client.headers, relay_client.headers);
        assert_eq!(fast_client.body, relay_client.body);
        assert_eq!(fast_client.ledger, relay_client.ledger);
        assert_eq!(fast_client.ended, relay_client.ended);
        assert_eq!(fast_client.ledger.get("input"), Some(&12_000_000));
        assert_eq!(fast_client.ledger.get("cache_read"), Some(&8_000_000));
        assert_eq!(fast_client.ledger.get("output"), Some(&7_000_000));
        assert_eq!(fast_client.ledger.get("per_request"), Some(&1_000_000));
    }

    // Case 2: Lazy promotion on retryable 503 + failover to m2 preserves forwarded caller headers.
    let (st, session, _) =
        open_req_headers(&inst, RQ_INLINE_TARGET, &id_bytes, req_headers, OPENAI_REQ);
    assert_eq!(st, Status::OK);
    let mut session = session.expect("fast session");
    let err_503 = coalesced_with_pairs(
        503,
        &[("content-type", b"application/json")],
        br#"{"error":{"message":"overloaded","type":"server_error"}}"#,
    );
    let (st, p1) = call_out(|lease| {
        pack::piece(
            MONO_NS + 2_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&err_503),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c1 = DecodedClient::default();
    absorb_client(
        &mut c1,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p1,
        &[],
    );
    assert_eq!(c1.attempt, Some((ATT_RETRY, FC_SERVER)));
    assert!(!c1.finish_closed);

    let target_m2 = target_for("openai", "m2", "m2");
    let (st, up2_ans) = call_out(|lease| {
        pack::upstream(MONO_NS + 3_000_000, &target_m2, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let up2 = decode_upstream(Call::Upstream, &up2_ans, OPENAI_REQ);
    assert!(
        up2.headers
            .iter()
            .any(|(k, v)| k == "x-trace-id" && v == b"trace-abc"),
        "promoted failover must preserve custom forwarded header"
    );
    assert!(
        !up2.headers.iter().any(|(k, _)| k == "authorization"),
        "promoted failover must never leak governed credential header"
    );
    let ok_m2 = coalesced_with_pairs(200, &[("content-type", b"application/json")], resp_cached);
    let (st, p2) = call_out(|lease| {
        pack::piece(
            MONO_NS + 6_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&ok_m2),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c2 = DecodedClient::default();
    absorb_client(
        &mut c2,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p2,
        resp_cached,
    );
    assert_eq!(c2.status, Some(200));
    assert!(c2.ended && c2.finish_closed);
    session.retire();

    // Case 3: Lazy promotion on split non-coalesced response (P_HEAD then P_BODY|P_END).
    let (st, session, _) =
        open_req_headers(&inst, RQ_INLINE_TARGET, &id_bytes, req_headers, OPENAI_REQ);
    assert_eq!(st, Status::OK);
    let mut session = session.expect("fast session");
    let split_head = head_with_pairs(200, &[("content-type", b"application/json")]);
    let (st, sh_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS + 4_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&split_head),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut split_client = DecodedClient::default();
    absorb_client(
        &mut split_client,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD,
        &sh_ans,
        &[],
    );
    let (st, sb_ans) = call_out(|lease| {
        pack::piece(
            MONO_NS + 5_000_000,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(resp_cached),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    absorb_client(
        &mut split_client,
        Call::Piece(FROM_UPSTREAM),
        P_BODY | P_END,
        &sb_ans,
        resp_cached,
    );
    if split_client.finish_closed {
        session.retire();
    } else {
        let (st, end_ans) = call_out(|lease| {
            pack::end(MONO_NS + 5_000_000, |call| {
                session.end(slot::end, call, lease)
            })
        });
        assert_eq!(st, Status::OK);
        absorb_client(&mut split_client, Call::End, 0, &end_ans, &[]);
    }
    assert_eq!(split_client.status, Some(200));
    assert_eq!(split_client.body, resp_cached);
    assert!(split_client.ended);
    assert_eq!(split_client.ledger.get("input"), Some(&12_000_000));
    assert_eq!(split_client.ledger.get("cache_read"), Some(&8_000_000));
    assert_eq!(split_client.ledger.get("output"), Some(&7_000_000));
    assert_eq!(split_client.ledger.get("per_request"), Some(&1_000_000));
}

#[cfg(feature = "answer-slab")]
#[test]
fn describe_advertises_d_answer_slab_once_with_empty_body() {
    let image = Admitted::linked(&busbar_plane_models::PLUGIN).expect("linked image");
    let (status, desc) = call_out(|lease| image.describe(&HOST, lease));
    assert_eq!(status, Status::OK);
    let hits: Vec<_> = Records::new(&desc)
        .map(|r| r.expect("framed record"))
        .filter(|r| r.tag == ptag::D_ANSWER_SLAB)
        .collect();
    assert_eq!(hits.len(), 1, "D_ANSWER_SLAB must be emitted once");
    assert!(hits[0].body.is_empty(), "D_ANSWER_SLAB body must be empty");
}

#[cfg(feature = "answer-slab")]
#[test]
fn answer_slab_fast_openai_differential_parity_q24_and_rollback() {
    use busbar_plugin_sdk::host_side::codec::plane::answer::decode_recording;
    use busbar_plugin_sdk::host_side::codec::plane::out::FactRef;
    use busbar_plugin_sdk::slab::{op, pair_flags, validate_slab};

    #[derive(Debug, Default, PartialEq, Eq)]
    struct FullRequestOut {
        forward: Option<bool>,
        wants: Vec<(u32, String)>,
        facts: Vec<(u32, String)>,
        method: Option<String>,
        path: Option<String>,
        headers: Vec<(String, Vec<u8>)>,
        up_body_unchanged: bool,
    }

    fn decode_full_request(call: Call, answer: &[u8]) -> FullRequestOut {
        let slice = if call == Call::Request {
            strip_leading_token(answer)
        } else {
            answer
        };
        let mut out = FullRequestOut::default();
        decode_recording(
            call,
            false,
            Declaration::legacy().with_answer_slab(true),
            Records::new(slice),
            &mut |item| match item {
                PlaneOut::Forward { stream } => out.forward = Some(stream),
                PlaneOut::Want(k, FactRef::Text(v)) => out.wants.push((k, v.to_owned())),
                PlaneOut::Fact(k, FactRef::Text(v)) => out.facts.push((k, v.to_owned())),
                PlaneOut::UpMethod(m) => out.method = Some(m.to_owned()),
                PlaneOut::UpPath(p) => out.path = Some(p.to_owned()),
                PlaneOut::Header(k, v) => out.headers.push((k.to_owned(), v.to_vec())),
                PlaneOut::UpBodyUnchanged => out.up_body_unchanged = true,
                _ => {}
            },
            &mut |_| {},
            &mut Silent,
        )
        .expect("valid request answer");
        out
    }

    fn call_out_cap(
        cap: usize,
        f: impl for<'loan> FnOnce(&mut OutLease<'loan>) -> Status,
    ) -> (Status, Vec<u8>) {
        let mut buf = vec![0_u8; cap];
        busbar_plugin_sdk::host_side::entry::guard_fixed(1, 0, &mut buf, |lease| {
            let status = f(lease);
            let bytes = lease.with_answer(<[u8]>::to_vec);
            (status, bytes)
        })
        .expect("host entry guard")
    }

    fn open_req_with_cap(
        inst: &Arc<Instance<Marker>>,
        cap: usize,
        flags: u32,
        identity: &[u8],
        headers: &[(&str, &[u8])],
        body: &[u8],
    ) -> (Status, Option<Session<Marker>>, Vec<u8>) {
        let pairs: Vec<Pair<'_>> = headers
            .iter()
            .map(|&(k, v)| Pair {
                name: Str::new(k),
                value: Bytes::new(v),
            })
            .collect();
        let req = PlaneReq {
            route: 2,
            flags,
            auth: CALLER_HOLDER,
            _r: 0,
            method: Str::new("POST"),
            path: Str::new("/v1/chat/completions"),
            query: Str::new(""),
            headers: Slice::new(&pairs),
            identity: Bytes::new(identity),
            request_id: 101,
            carrier: 0,
            work: Str::new(""),
            ticket_record: Bytes::new(&[]),
        };
        let mut session = None;
        let (status, answer) = call_out_cap(cap, |lease| {
            pack::request(MONO_NS, &req, Bytes::new(body), |call| {
                let (st, s) = inst.open_session(slot::request, call, lease);
                session = s;
                st
            })
        });
        (status, session, answer)
    }

    fn head_with_pairs(status: u32, pairs: &[(&str, &[u8])]) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod(
            rtag::H_STATUS,
            &U32Rec {
                value: status,
                _r: 0,
            },
        )
        .expect("status");
        for &(k, v) in pairs {
            r.put_pair(rtag::PAIR, k, v).expect("pair");
        }
        r.as_bytes().to_vec()
    }

    fn coalesced_with_pairs(status: u32, pairs: &[(&str, &[u8])], body: &[u8]) -> Vec<u8> {
        let head = head_with_pairs(status, pairs);
        let head_len = u32::try_from(head.len()).expect("head fits u32");
        let mut buf = Vec::with_capacity(4 + head.len() + body.len());
        buf.extend_from_slice(&head_len.to_le_bytes());
        buf.extend_from_slice(&head);
        buf.extend_from_slice(body);
        buf
    }

    let inst = open_instance(CONFIG);
    let target = target_for("openai", "m1", "m1");
    let id_bytes = candidate_identity(&target);
    let resp_cached = br#"{"id":"chatcmpl-slab","object":"chat.completion","created":1767225600,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":7,"total_tokens":27,"prompt_tokens_details":{"cached_tokens":8}}}"#;

    type HeaderPair<'a> = (&'a str, &'a [u8]);
    type RequestCase<'a> = (&'a str, &'a [HeaderPair<'a>]);

    let req_cases: &[RequestCase<'_>] = &[
        ("default headers", &[("content-type", b"application/json")]),
        (
            "extra mixed-case and governed headers",
            &[
                ("Content-Type", b"application/json; charset=utf-8"),
                ("Authorization", b"Bearer sk-secret"),
                ("OpenAI-Organization", b"org-caller"),
                ("Accept", b"*/*"),
                ("User-Agent", b"slab-sdk/1.0"),
                ("X-Trace-Id", b"trace-slab-42"),
            ],
        ),
    ];

    let resp_headers: &[HeaderPair<'_>] = &[
        ("Content-Type", b"application/json"),
        ("X-Request-Id", b"req_slab_999"),
        ("OpenAI-Organization", b"org-secret"),
        ("Connection", b"keep-alive"),
        ("X-Custom-Resp", b"secret-resp-val"),
    ];

    for &(label, req_headers) in req_cases {
        // 1. FastOpenAi AnswerSlab path (request + coalesced piece).
        let (st, fast_session, fast_req) = open_req_with_cap(
            &inst,
            MAX_OUT,
            RQ_INLINE_TARGET,
            &id_bytes,
            req_headers,
            OPENAI_REQ,
        );
        assert_eq!(st, Status::OK, "{label}: fast request status");
        let mut fast_session = fast_session.expect("fast session");

        // Verify exactly one ANSWER_SLAB record and inspect Q24 secret custody spans.
        let req_recs: Vec<_> = Records::new(strip_leading_token(&fast_req))
            .map(|r| r.expect("framed record"))
            .collect();
        assert_eq!(
            req_recs.len(),
            1,
            "{label}: fast request must emit one slab record"
        );
        assert_eq!(req_recs[0].tag, rtag::ANSWER_SLAB);
        let req_slab = validate_slab(req_recs[0].body).expect("valid request slab");
        assert_eq!(req_slab.header().op, op::PLANE_REQUEST);
        for (name, _, slot) in req_slab.pairs() {
            assert_ne!(
                slot.flags & pair_flags::UPSTREAM,
                0,
                "{label}: request pair `{name}` must set UPSTREAM"
            );
            if matches!(name, "content-type" | "accept") {
                assert_ne!(slot.flags & pair_flags::PUBLIC, 0);
                assert!(
                    slot.value.off + slot.value.len <= req_slab.header().secret_at,
                    "{label}: public header `{name}` must sit below secret_at"
                );
            } else {
                assert_eq!(slot.flags & pair_flags::PUBLIC, 0);
                assert!(
                    slot.value.off >= req_slab.header().secret_at,
                    "{label}: non-public header `{name}` must sit at or above secret_at (Q24)"
                );
            }
        }

        let coalesced = coalesced_with_pairs(200, resp_headers, resp_cached);
        let (st, fast_piece) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_HEAD | P_BODY | P_END,
                Bytes::new(&coalesced),
                |call| fast_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK, "{label}: fast piece status");
        let piece_recs: Vec<_> = Records::new(&fast_piece)
            .map(|r| r.expect("framed record"))
            .collect();
        assert_eq!(
            piece_recs.len(),
            1,
            "{label}: fast piece must emit one slab record"
        );
        assert_eq!(piece_recs[0].tag, rtag::ANSWER_SLAB);
        let piece_slab = validate_slab(piece_recs[0].body).expect("valid piece slab");
        assert_eq!(piece_slab.header().op, op::PLANE_PIECE_UPSTREAM);
        for (name, _, slot) in piece_slab.pairs() {
            assert_eq!(slot.flags & pair_flags::UPSTREAM, 0);
            if matches!(name, "content-type" | "x-request-id") {
                assert_ne!(slot.flags & pair_flags::PUBLIC, 0);
                assert!(slot.value.off + slot.value.len <= piece_slab.header().secret_at);
            } else {
                assert_eq!(slot.flags & pair_flags::PUBLIC, 0);
                assert!(
                    slot.value.off >= piece_slab.header().secret_at,
                    "{label}: non-public response header `{name}` must sit at or above secret_at"
                );
            }
        }

        let slab_req_out = decode_full_request(Call::Request, &fast_req);
        let mut slab_client = DecodedClient::default();
        absorb_client(
            &mut slab_client,
            Call::Piece(FROM_UPSTREAM),
            P_HEAD | P_BODY | P_END,
            &fast_piece,
            resp_cached,
        );
        assert!(slab_client.finish_closed);
        assert!(fast_session.is_retired());
        fast_session.retire();

        // 2. Legacy Relay path (no RQ_INLINE_TARGET) for full host-decoded parity comparison.
        let (st, relay_session, relay_req) =
            open_req_with_cap(&inst, MAX_OUT, 0, &[], req_headers, OPENAI_REQ);
        assert_eq!(st, Status::OK);
        let mut relay_session = relay_session.expect("relay session");
        let mut relay_full = decode_full_request(Call::Request, &relay_req);

        let (st, relay_up_ans) = call_out(|lease| {
            pack::upstream(MONO_NS, &target, |call| {
                relay_session.call(slot::upstream, call, lease)
            })
        });
        assert_eq!(st, Status::OK);
        let relay_up_out = decode_full_request(Call::Upstream, &relay_up_ans);
        relay_full.method = relay_up_out.method;
        relay_full.path = relay_up_out.path;
        relay_full.headers = relay_up_out.headers;
        relay_full.up_body_unchanged = relay_up_out.up_body_unchanged;
        assert_eq!(
            slab_req_out, relay_full,
            "{label}: AnswerSlab request actions must match Relay byte-for-byte"
        );

        let head = head_with_pairs(200, resp_headers);
        let (st, head_ans) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_HEAD,
                Bytes::new(&head),
                |call| relay_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK);
        let mut relay_client = DecodedClient::default();
        absorb_client(
            &mut relay_client,
            Call::Piece(FROM_UPSTREAM),
            P_HEAD,
            &head_ans,
            &[],
        );
        let (st, body_ans) = call_out(|lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_BODY | P_END,
                Bytes::new(resp_cached),
                |call| relay_session.call(slot::piece, call, lease),
            )
        });
        assert_eq!(st, Status::OK);
        absorb_client(
            &mut relay_client,
            Call::Piece(FROM_UPSTREAM),
            P_BODY | P_END,
            &body_ans,
            resp_cached,
        );
        if relay_client.finish_closed {
            relay_session.retire();
        } else {
            let (st, end_ans) = call_out(|lease| {
                pack::end(MONO_NS + 5_000_000, |call| {
                    relay_session.end(slot::end, call, lease)
                })
            });
            assert_eq!(st, Status::OK);
            absorb_client(&mut relay_client, Call::End, 0, &end_ans, &[]);
        }
        assert_eq!(slab_client.status, relay_client.status);
        assert_eq!(slab_client.headers, relay_client.headers);
        assert_eq!(slab_client.body, relay_client.body);
        assert_eq!(slab_client.ledger, relay_client.ledger);
        assert_eq!(slab_client.ended, relay_client.ended);
    }

    // 3. Full rollback: shrink OutLease capacity so AnswerSlab hits Err(Full) and falls back
    //    cleanly to legacy records with zero partial bytes and identical decoded PlaneOut.
    let (st, full_sess, full_req) = open_req_with_cap(
        &inst,
        MAX_OUT,
        RQ_INLINE_TARGET,
        &id_bytes,
        &[("content-type", b"application/json")],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let slab_len = full_req.len();
    let expected_req = decode_full_request(Call::Request, &full_req);
    if let Some(s) = full_sess {
        let (st, _) = call_out(|lease| pack::end(MONO_NS, |call| s.end(slot::end, call, lease)));
        assert_eq!(st, Status::OK);
    }
    let mut saw_fallback = false;
    for cap in (slab_len.saturating_sub(96)..slab_len).step_by(8) {
        let (st, sess, ans) = open_req_with_cap(
            &inst,
            cap,
            RQ_INLINE_TARGET,
            &id_bytes,
            &[("content-type", b"application/json")],
            OPENAI_REQ,
        );
        if st == Status::OK {
            let recs: Vec<_> = Records::new(strip_leading_token(&ans))
                .map(|r| r.expect("framed record"))
                .collect();
            assert!(
                recs.iter().all(|r| r.tag != rtag::ANSWER_SLAB),
                "fallback at cap={cap} must emit legacy records, not ANSWER_SLAB"
            );
            assert_eq!(
                decode_full_request(Call::Request, &ans),
                expected_req,
                "legacy rollback at cap={cap} must match slab PlaneOut"
            );
            if let Some(s) = sess {
                let (st, _) =
                    call_out(|lease| pack::end(MONO_NS, |call| s.end(slot::end, call, lease)));
                assert_eq!(st, Status::OK);
            }
            saw_fallback = true;
            break;
        }
    }
    assert!(
        saw_fallback,
        "tight OutLease capacity below slab_len={slab_len} must exercise clean Err(Full) fallback"
    );

    // 3b. Full rollback on coalesced response piece: shrink OutLease capacity below the response
    //     AnswerSlab length so write_slab hits Err(Full) and falls back cleanly to legacy records
    //     with exact usage + per_request fee rows and session retirement.
    let minimal_coalesced =
        coalesced_with_pairs(200, &[("content-type", b"application/json")], resp_cached);
    let (st, ref_sess, _) = open_req_with_cap(
        &inst,
        MAX_OUT,
        RQ_INLINE_TARGET,
        &id_bytes,
        &[("content-type", b"application/json")],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    let mut ref_sess = ref_sess.expect("ref piece session");
    let (st, ref_piece) = call_out(|lease| {
        pack::piece(
            MONO_NS + 5_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&minimal_coalesced),
            |call| ref_sess.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    assert!(has_tag(&ref_piece, rtag::ANSWER_SLAB));
    let piece_slab_len = ref_piece.len();
    let mut expected_piece = DecodedClient::default();
    absorb_client(
        &mut expected_piece,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &ref_piece,
        resp_cached,
    );
    assert!(ref_sess.is_retired());
    ref_sess.retire();

    let mut saw_piece_fallback = false;
    for cap in (piece_slab_len.saturating_sub(96)..piece_slab_len).step_by(8) {
        let (st, sess, _) = open_req_with_cap(
            &inst,
            MAX_OUT,
            RQ_INLINE_TARGET,
            &id_bytes,
            &[("content-type", b"application/json")],
            OPENAI_REQ,
        );
        assert_eq!(st, Status::OK);
        let mut sess = sess.expect("piece fallback session");
        let (st, ans) = call_out_cap(cap, |lease| {
            pack::piece(
                MONO_NS + 5_000_000,
                FROM_UPSTREAM,
                0,
                P_HEAD | P_BODY | P_END,
                Bytes::new(&minimal_coalesced),
                |call| sess.call(slot::piece, call, lease),
            )
        });
        if st == Status::OK {
            let recs: Vec<_> = Records::new(&ans)
                .map(|r| r.expect("framed record"))
                .collect();
            assert!(
                recs.iter().all(|r| r.tag != rtag::ANSWER_SLAB),
                "response fallback at cap={cap} must emit legacy records, not ANSWER_SLAB"
            );
            let mut got = DecodedClient::default();
            absorb_client(
                &mut got,
                Call::Piece(FROM_UPSTREAM),
                P_HEAD | P_BODY | P_END,
                &ans,
                resp_cached,
            );
            assert_eq!(
                got, expected_piece,
                "legacy response rollback at cap={cap} must match slab PlaneOut"
            );
            assert_eq!(got.ledger.get("input"), Some(&12_000_000));
            assert_eq!(got.ledger.get("cache_read"), Some(&8_000_000));
            assert_eq!(got.ledger.get("output"), Some(&7_000_000));
            assert_eq!(got.ledger.get("per_request"), Some(&1_000_000));
            assert!(got.finish_closed);
            assert!(
                sess.is_retired(),
                "legacy response rollback must still retire the session via FINISH_CLOSED"
            );
            sess.retire();
            saw_piece_fallback = true;
            break;
        }
        let (end_st, _) =
            call_out(|lease| pack::end(MONO_NS, |call| sess.end(slot::end, call, lease)));
        assert_eq!(end_st, Status::OK);
    }
    assert!(
        saw_piece_fallback,
        "tight OutLease capacity below piece_slab_len={piece_slab_len} must exercise clean response Err(Full) fallback"
    );

    // 4. Promotion after an AnswerSlab request (retryable 503 -> failover to m2).
    let (st, promo_sess, promo_req) = open_req_with_cap(
        &inst,
        MAX_OUT,
        RQ_INLINE_TARGET,
        &id_bytes,
        &[
            ("Content-Type", b"application/json"),
            ("X-Trace-Id", b"trace-slab-promo"),
        ],
        OPENAI_REQ,
    );
    assert_eq!(st, Status::OK);
    assert!(has_tag(&promo_req, rtag::ANSWER_SLAB));
    let mut promo_sess = promo_sess.expect("promoted session");
    let err_503 = coalesced_with_pairs(
        503,
        &[("content-type", b"application/json")],
        br#"{"error":{"message":"overloaded","type":"server_error"}}"#,
    );
    let (st, p1) = call_out(|lease| {
        pack::piece(
            MONO_NS + 2_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&err_503),
            |call| promo_sess.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c1 = DecodedClient::default();
    absorb_client(
        &mut c1,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p1,
        &[],
    );
    assert_eq!(c1.attempt, Some((ATT_RETRY, FC_SERVER)));
    assert!(!c1.finish_closed);

    let target_m2 = target_for("openai", "m2", "m2");
    let (st, up2_ans) = call_out(|lease| {
        pack::upstream(MONO_NS + 3_000_000, &target_m2, |call| {
            promo_sess.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let up2 = decode_upstream(Call::Upstream, &up2_ans, OPENAI_REQ);
    assert!(
        up2.headers
            .iter()
            .any(|(k, v)| k == "x-trace-id" && v == b"trace-slab-promo"),
        "promotion after AnswerSlab request must preserve forwarded headers"
    );
    let ok_m2 = coalesced_with_pairs(200, &[("content-type", b"application/json")], resp_cached);
    let (st, p2) = call_out(|lease| {
        pack::piece(
            MONO_NS + 6_000_000,
            FROM_UPSTREAM,
            0,
            P_HEAD | P_BODY | P_END,
            Bytes::new(&ok_m2),
            |call| promo_sess.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let mut c2 = DecodedClient::default();
    absorb_client(
        &mut c2,
        Call::Piece(FROM_UPSTREAM),
        P_HEAD | P_BODY | P_END,
        &p2,
        resp_cached,
    );
    assert_eq!(c2.status, Some(200));
    assert!(c2.ended && c2.finish_closed);
    promo_sess.retire();
}
