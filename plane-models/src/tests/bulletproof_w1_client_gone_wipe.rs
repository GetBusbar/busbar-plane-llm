// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `P_CLIENT_GONE` through the linked plugin image: a caller that leaves before the far end reported
//! its final usage still settles what was read, marked `LEDGER_UNREAD(LU_TRUNCATED)` exactly once,
//! with no further client bytes; a caller that leaves after the final report is never marked.
//!
//! Core's calling side is the sdk's `host` feature, which this crate enables as `golden` (on in a
//! workspace test build and with `--features golden`).
#![cfg(feature = "golden")]

use std::sync::Arc;

use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
use busbar_plugin_sdk::ffi::image::Admitted;
use busbar_plugin_sdk::host::{Ctx, Host, HostFns};
use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
use busbar_plugin_sdk::plane::{
    pack, slot, tag as ptag, Marker, PlaneReq, Target, CALLER_HOLDER, FROM_CORE, FROM_UPSTREAM,
    P_BODY, P_CLIENT_GONE, P_END, P_HEAD,
};
use busbar_plugin_sdk::records::{tag, Records, Reply, U32Rec, Writer};
use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

use crate::describe::id;
use crate::ledger::LU_TRUNCATED;

const WALL_NS: u64 = 1_767_225_600_000_000_000;
const MONO_NS: u64 = 1_000_000_000;
const MAX_OUT: usize = 1 << 20;

const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";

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

fn open_instance() -> Arc<Instance<Marker>> {
    let image = Admitted::linked(&crate::PLUGIN).expect("linked image");
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
    match image.open::<Marker>(&HOST, b"{}".to_vec(), 0, &mut lease) {
        OpenAnswer::Done(Status::OK, Some(inst)) => Arc::new(inst),
        _ => panic!("expected clean open"),
    }
}

fn head_bytes(status: u32, content_type: &str) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        tag::H_STATUS,
        &U32Rec {
            value: status,
            _r: 0,
        },
    )
    .expect("status");
    r.put_pair(tag::PAIR, "content-type", content_type.as_bytes())
        .expect("pair");
    r.as_bytes().to_vec()
}

/// One crossing: it must answer OK; what it answered.
fn call_out(f: impl FnOnce(&mut OutLease) -> Status) -> Vec<u8> {
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
    let status = f(&mut lease);
    assert_eq!(status, Status::OK);
    lease.with_answer(<[u8]>::to_vec)
}

/// One request forwarded to one member, its far end not yet answering.
struct Exchange {
    session: Session<Marker>,
}

impl Exchange {
    fn open(route: u32, path: &str, far: &str, body: &str) -> Self {
        let inst = open_instance();
        let headers = [Pair {
            name: Str::new("content-type"),
            value: Bytes::new(b"application/json"),
        }];
        let req = PlaneReq {
            route,
            flags: 0,
            auth: CALLER_HOLDER,
            _r: 0,
            method: Str::new("POST"),
            path: Str::new(path),
            query: Str::new(""),
            headers: Slice::new(&headers),
            identity: Bytes::new(&[]),
            request_id: 7,
            carrier: 0,
            work: Str::new(""),
            ticket_record: Bytes::new(&[]),
        };
        let mut session = None;
        call_out(|lease| {
            pack::request(MONO_NS, &req, Bytes::new(body.as_bytes()), |call| {
                let (status, opened) = inst.open_session(slot::request, call, lease);
                session = opened;
                status
            })
        });
        let mut session = session.expect("session opened");
        let target = Target {
            attempt: 1,
            flags: 0,
            protocol: Str::new(far),
            member: Str::new("m1"),
            base_path: Str::new(""),
            upstream: Str::new("o"),
            provider: Str::new("{}"),
            params: Slice::new(&[]),
            admission: Bytes::new(&[]),
        };
        let written = call_out(|lease| {
            pack::upstream(MONO_NS, &target, |call| {
                session.call(slot::upstream, call, lease)
            })
        });
        assert_eq!(count(&written, ptag::ATTEMPT), 0, "the member is dialled");
        Exchange { session }
    }

    fn piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Vec<u8> {
        call_out(|lease| {
            pack::piece(MONO_NS, from, 0, flags, Bytes::new(bytes), |call| {
                self.session.call(slot::piece, call, lease)
            })
        })
    }

    fn head(&mut self, content_type: &str) -> Vec<u8> {
        self.piece(FROM_UPSTREAM, P_HEAD, &head_bytes(200, content_type))
    }

    fn body(&mut self, text: &str) -> Vec<u8> {
        self.piece(FROM_UPSTREAM, P_BODY, text.as_bytes())
    }

    fn gone(&mut self) -> Vec<u8> {
        self.piece(FROM_CORE, P_CLIENT_GONE, &[])
    }

    fn end(self) -> Vec<u8> {
        call_out(|lease| pack::end(MONO_NS, |call| self.session.end(slot::end, call, lease)))
    }

    /// Every way core can still reach a settled session: the notice again, a far-end piece already in
    /// flight, its end, and `end`. None states a row, a mark or a client byte.
    fn assert_settled(mut self) {
        let late = [
            self.gone(),
            self.body("late bytes"),
            self.piece(FROM_UPSTREAM, P_END, &[]),
            self.gone(),
            self.end(),
        ];
        for (n, answer) in late.iter().enumerate() {
            assert!(rows(answer).is_empty(), "late answer {n} repeats a row");
            assert!(marks(answer).is_empty(), "late answer {n} repeats the mark");
            assert_no_client_bytes(answer);
        }
    }
}

fn count(answer: &[u8], wanted: u16) -> usize {
    Records::new(answer)
        .map(|r| r.expect("framed record"))
        .filter(|r| r.tag == wanted)
        .count()
}

/// The LEDGER rows of `answer`, in order.
fn rows(answer: &[u8]) -> Vec<(String, u64)> {
    Records::new(answer)
        .map(|r| r.expect("framed record"))
        .filter(|r| r.tag == tag::LEDGER)
        .map(|r| {
            let (total, class) = r.body.split_at(8);
            (
                String::from_utf8(class.to_vec()).expect("class name"),
                u64::from_le_bytes(total.try_into().expect("total")),
            )
        })
        .collect()
}

/// The last total `answer` states for `class` (core keeps the latest).
fn total(answer: &[u8], class: &str) -> Option<u64> {
    rows(answer)
        .into_iter()
        .rev()
        .find_map(|(name, total)| (name == class).then_some(total))
}

/// The LEDGER_UNREAD reasons of `answer`.
fn marks(answer: &[u8]) -> Vec<u8> {
    Records::new(answer)
        .map(|r| r.expect("framed record"))
        .filter(|r| r.tag == tag::LEDGER_UNREAD)
        .map(|r| r.body[0])
        .collect()
}

fn assert_no_client_bytes(answer: &[u8]) {
    for (name, wanted) in [
        ("RESPOND", ptag::RESPOND),
        ("BODY", ptag::BODY),
        ("CL_BODY_UNCHANGED", ptag::CL_BODY_UNCHANGED),
        ("END", ptag::END),
    ] {
        assert_eq!(count(answer, wanted), 0, "{name} after the client left");
    }
}

const CHAT_STREAM: &str = concat!(
    r#"{"model":"m1","stream":true,"#,
    r#""messages":[{"role":"user","content":"hi"}]}"#,
);
const CHAT_WHOLE: &str = concat!(
    r#"{"model":"m1","#,
    r#""messages":[{"role":"user","content":"hi"}]}"#,
);
const MESSAGES_STREAM: &str = concat!(
    r#"{"model":"m1","max_tokens":64,"stream":true,"#,
    r#""messages":[{"role":"user","content":"hi"}]}"#,
);

/// One content chunk of a chat stream: no usage, no finish reason, no `[DONE]`.
const CHAT_DELTA: &str = concat!(
    r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"m1","#,
    r#""choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"#,
    r#""finish_reason":null}]}"#,
    "\n\n",
);

/// The opening of a messages stream: its input tokens, never its final output count.
const MESSAGE_START: &str = concat!(
    "event: message_start\n",
    r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","#,
    r#""role":"assistant","model":"m1","content":[],"stop_reason":null,"stop_sequence":null,"#,
    r#""usage":{"input_tokens":42,"output_tokens":1}}}"#,
    "\n\n",
    "event: content_block_start\n",
    r#"data: {"type":"content_block_start","index":0,"#,
    r#""content_block":{"type":"text","text":""}}"#,
    "\n\n",
);

const MESSAGE_DELTA: &str = concat!(
    "event: content_block_delta\n",
    r#"data: {"type":"content_block_delta","index":0,"#,
    r#""delta":{"type":"text_delta","text":"Hello"}}"#,
    "\n\n",
);

const WHOLE_CHAT: &str = concat!(
    r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"m1","#,
    r#""choices":[{"index":0,"message":{"role":"assistant","content":"Hello"},"#,
    r#""finish_reason":"stop"}],"#,
    r#""usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}"#,
);

#[test]
fn a_client_gone_mid_openai_stream_marks_the_unit_truncated_once() {
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "openai", CHAT_STREAM);
    exchange.head(SSE);
    let relayed = exchange.body(CHAT_DELTA);
    assert_eq!(count(&relayed, ptag::RESPOND), 1, "the answer had begun");
    assert!(marks(&relayed).is_empty());

    let gone = exchange.gone();
    assert_eq!(marks(&gone), [LU_TRUNCATED]);
    assert_eq!(total(&gone, "input"), None, "no count is estimated");
    assert_eq!(total(&gone, "output"), None, "no count is estimated");
    assert_no_client_bytes(&gone);
    exchange.assert_settled();
}

#[test]
fn a_client_gone_mid_translated_stream_settles_the_partial_usage() {
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "anthropic", CHAT_STREAM);
    exchange.head(SSE);
    exchange.body(MESSAGE_START);
    exchange.body(MESSAGE_DELTA);

    let gone = exchange.gone();
    assert_eq!(total(&gone, "input"), Some(42_000_000));
    assert_eq!(marks(&gone), [LU_TRUNCATED]);
    assert_no_client_bytes(&gone);
    exchange.assert_settled();
}

#[test]
fn a_client_gone_on_the_fast_same_dialect_path_marks_the_unit_once() {
    // The far end answered its success head and nothing else: the fast path still holds the answer.
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "openai", CHAT_WHOLE);
    exchange.head(JSON);
    let gone = exchange.gone();
    assert_eq!(marks(&gone), [LU_TRUNCATED]);
    assert!(rows(&gone).is_empty(), "nothing was read and nothing sent");
    assert_no_client_bytes(&gone);
    exchange.assert_settled();

    // Part of the body arrived: the answer is held, its usage never came.
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "openai", CHAT_WHOLE);
    exchange.head(JSON);
    let held = exchange.body(&WHOLE_CHAT[..WHOLE_CHAT.len() / 2]);
    assert_no_client_bytes(&held);
    let gone = exchange.gone();
    assert_eq!(marks(&gone), [LU_TRUNCATED]);
    assert!(rows(&gone).is_empty(), "nothing was read and nothing sent");
    assert_no_client_bytes(&gone);
    exchange.assert_settled();
}

#[test]
fn a_client_gone_mid_anthropic_stream_keeps_the_input_tokens_and_marks_the_rest() {
    let mut exchange = Exchange::open(id::MESSAGES, "/v1/messages", "anthropic", MESSAGES_STREAM);
    exchange.head(SSE);
    let started = exchange.body(MESSAGE_START);
    assert_eq!(total(&started, "input"), Some(42_000_000));
    exchange.body(MESSAGE_DELTA);

    let gone = exchange.gone();
    assert_eq!(total(&gone, "input"), Some(42_000_000));
    assert_eq!(marks(&gone), [LU_TRUNCATED]);
    assert_no_client_bytes(&gone);
    exchange.assert_settled();
}

#[test]
fn a_client_gone_after_the_whole_body_bills_it_without_a_mark() {
    // Every byte of the answer is in hand; only the transfer's own end is outstanding.
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "openai", CHAT_WHOLE);
    exchange.head(JSON);
    exchange.body(WHOLE_CHAT);
    let gone = exchange.gone();
    assert_eq!(total(&gone, "input"), Some(11_000_000));
    assert_eq!(total(&gone, "output"), Some(7_000_000));
    assert!(marks(&gone).is_empty(), "the final usage was read");
    assert_no_client_bytes(&gone);
    exchange.assert_settled();
}

/// An answer that ends with its far end closes the session in the same call (`FINISH_CLOSED`): core has
/// no session left to send the notice or `end` to, so that answer states the whole unit itself.
#[test]
fn a_client_gone_after_the_answer_ended_states_nothing_more() {
    let mut exchange = Exchange::open(id::CHAT, "/v1/chat/completions", "openai", CHAT_WHOLE);
    exchange.head(JSON);
    let answered = exchange.piece(FROM_UPSTREAM, P_BODY | P_END, WHOLE_CHAT.as_bytes());
    assert_eq!(total(&answered, "input"), Some(11_000_000));
    assert_eq!(total(&answered, "output"), Some(7_000_000));
    assert!(marks(&answered).is_empty(), "the final usage was read");
    assert_eq!(count(&answered, ptag::END), 1);
    assert_eq!(count(&answered, ptag::FINISH_CLOSED), 1);
    assert!(
        exchange.session.is_retired(),
        "nothing more can be sent to a finished session"
    );
}
