// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! End-to-end plane test for `Target.flags` `TGT_CALLER_OWNED`: a BYOK/passthrough caller's 401 or
//! 403 must relay verbatim with `ATT_RELAY` / `FC_CLIENT` instead of tripping the shared lane's
//! circuit breaker (`ATT_HARD` / `FC_AUTH`), and a subsequent operator-owned attempt on the same
//! session must reset `caller_owned` to `false`.

use std::sync::Arc;

use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease};
use busbar_plugin_sdk::ffi::image::Admitted;
use busbar_plugin_sdk::host::{Ctx, Host, HostFns};
use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
use busbar_plugin_sdk::plane::{
    pack, slot, tag as ptag, Marker, PlaneReq, Target, ATT_HARD, ATT_RELAY, CALLER_HOLDER, FC_AUTH,
    FC_CLIENT, FROM_UPSTREAM, P_BODY, P_END, P_HEAD, TGT_CALLER_OWNED,
};
use busbar_plugin_sdk::records::{tag, Records, Reply, U32Rec, Writer};
use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

const WALL_NS: u64 = 1_767_225_600_000_000_000;
const MONO_NS: u64 = 1_000_000_000;
const MAX_OUT: usize = 1 << 20;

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
    let image = Admitted::linked(&busbar_plane_models::PLUGIN).expect("linked image");
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
    match image.open::<Marker>(&HOST, b"{}".to_vec(), 0, &mut lease) {
        OpenAnswer::Done(Status::OK, Some(inst)) => Arc::new(inst),
        _ => panic!("expected clean open"),
    }
}

fn head_bytes(status: u32) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        tag::H_STATUS,
        &U32Rec {
            value: status,
            _r: 0,
        },
    )
    .expect("status");
    r.put_pair(tag::PAIR, "content-type", b"application/json")
        .expect("pair");
    r.as_bytes().to_vec()
}

fn call_out(f: impl FnOnce(&mut OutLease) -> Status) -> (Status, Vec<u8>) {
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
    let status = f(&mut lease);
    let bytes = lease.with_answer(<[u8]>::to_vec);
    (status, bytes)
}

fn run_upstream_error(
    inst: &Arc<Instance<Marker>>,
    target_flags: u32,
    upstream_status: u32,
    upstream_body: &[u8],
) -> Vec<u8> {
    let req_body = br#"{"model":"m1","messages":[{"role":"user","content":"hi"}]}"#;
    let headers = [Pair {
        name: Str::new("content-type"),
        value: Bytes::new(b"application/json"),
    }];
    let req = PlaneReq {
        route: 2,
        flags: 0,
        auth: CALLER_HOLDER,
        _r: 0,
        method: Str::new("POST"),
        path: Str::new("/v1/chat/completions"),
        query: Str::new(""),
        headers: Slice::new(&headers),
        identity: Bytes::new(&[]),
        request_id: 7,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    let mut session = None;
    let (status, _) = call_out(|lease| {
        pack::request(MONO_NS, &req, Bytes::new(req_body), |call| {
            let (st, s) = inst.open_session(slot::request, call, lease);
            session = s;
            st
        })
    });
    assert_eq!(status, Status::OK);
    let mut session = session.expect("session opened");

    let target = Target {
        attempt: 1,
        flags: target_flags,
        protocol: Str::new("openai"),
        member: Str::new("m1"),
        base_path: Str::new(""),
        upstream: Str::new("o"),
        provider: Str::new("{}"),
        params: Slice::new(&[]),
        admission: Bytes::new(&[]),
    };
    let (status, _) = call_out(|lease| {
        pack::upstream(MONO_NS, &target, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(status, Status::OK);

    let head = head_bytes(upstream_status);
    let (status, _) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&head),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(status, Status::OK);

    let (status, answer) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(upstream_body),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(status, Status::OK);
    answer
}

fn attempt_of(bytes: &[u8]) -> Option<(u32, u32)> {
    Records::new(bytes)
        .map(|r| r.expect("framed record"))
        .find(|r| r.tag == ptag::ATTEMPT)
        .map(|r| {
            let verdict = u32::from_le_bytes(r.body[0..4].try_into().expect("verdict"));
            let class = u32::from_le_bytes(r.body[4..8].try_into().expect("class"));
            (verdict, class)
        })
}

fn respond_status(bytes: &[u8]) -> Option<u32> {
    Records::new(bytes)
        .map(|r| r.expect("framed record"))
        .find(|r| r.tag == ptag::RESPOND)
        .map(|r| u32::from_le_bytes(r.body[0..4].try_into().expect("status")))
}

fn response_body(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for rec in Records::new(bytes) {
        let rec = rec.expect("framed record");
        if rec.tag == ptag::BODY {
            out.extend_from_slice(rec.body);
        }
    }
    out
}

#[test]
fn caller_owned_401_and_403_relay_verbatim_without_tripping_circuit_breaker() {
    let inst = open_instance();
    for (status, body) in [
        (
            401_u32,
            br#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#
                .as_slice(),
        ),
        (
            403_u32,
            br#"{"error":{"message":"Caller key lacks model access","type":"permission_error","code":"model_not_allowed"}}"#
                .as_slice(),
        ),
    ] {
        let answer = run_upstream_error(&inst, TGT_CALLER_OWNED, status, body);
        assert_eq!(
            attempt_of(&answer),
            Some((ATT_RELAY, FC_CLIENT)),
            "BYOK {status} must not emit ATT_HARD/FC_AUTH"
        );
        assert_eq!(
            respond_status(&answer),
            Some(status),
            "BYOK {status} must relay upstream status"
        );
        assert_eq!(
            response_body(&answer),
            body,
            "BYOK {status} must relay upstream body verbatim"
        );
    }

    // Operator-owned attempts (TGT_CALLER_OWNED unset) still classify 401 as ATT_HARD / FC_AUTH.
    let op_body = br#"{"error":{"message":"Operator key revoked","type":"authentication_error"}}"#;
    let op_answer = run_upstream_error(&inst, 0, 401, op_body);
    assert_eq!(attempt_of(&op_answer), Some((ATT_HARD, FC_AUTH)));
    assert_eq!(respond_status(&op_answer), None);
}

#[test]
fn caller_owned_flag_resets_between_attempts_on_one_session() {
    let inst = open_instance();
    let req_body = br#"{"model":"m1","messages":[{"role":"user","content":"hi"}]}"#;
    let headers = [Pair {
        name: Str::new("content-type"),
        value: Bytes::new(b"application/json"),
    }];
    let req = PlaneReq {
        route: 2,
        flags: 0,
        auth: CALLER_HOLDER,
        _r: 0,
        method: Str::new("POST"),
        path: Str::new("/v1/chat/completions"),
        query: Str::new(""),
        headers: Slice::new(&headers),
        identity: Bytes::new(&[]),
        request_id: 9,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    let mut session = None;
    let (status, _) = call_out(|lease| {
        pack::request(MONO_NS, &req, Bytes::new(req_body), |call| {
            let (st, s) = inst.open_session(slot::request, call, lease);
            session = s;
            st
        })
    });
    assert_eq!(status, Status::OK);
    let mut session = session.expect("session opened");

    // Attempt 1: caller-owned target, fails with transient 503 so the walk continues.
    let target1 = Target {
        attempt: 1,
        flags: TGT_CALLER_OWNED,
        protocol: Str::new("openai"),
        member: Str::new("m1"),
        base_path: Str::new(""),
        upstream: Str::new("o1"),
        provider: Str::new("{}"),
        params: Slice::new(&[]),
        admission: Bytes::new(&[]),
    };
    let (st, _) = call_out(|lease| {
        pack::upstream(MONO_NS, &target1, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let h503 = head_bytes(503);
    let (st, _) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&h503),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let (st, _) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(br#"{"error":{"message":"overloaded"}}"#),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);

    // Attempt 2: operator-owned target (flags = 0), fails with 401 -> must NOT inherit caller_owned.
    let target2 = Target {
        attempt: 2,
        flags: 0,
        protocol: Str::new("openai"),
        member: Str::new("m1"),
        base_path: Str::new(""),
        upstream: Str::new("o2"),
        provider: Str::new("{}"),
        params: Slice::new(&[]),
        admission: Bytes::new(&[]),
    };
    let (st, _) = call_out(|lease| {
        pack::upstream(MONO_NS, &target2, |call| {
            session.call(slot::upstream, call, lease)
        })
    });
    assert_eq!(st, Status::OK);
    let h401 = head_bytes(401);
    let (st, _) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_HEAD,
            Bytes::new(&h401),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    let (st, answer2) = call_out(|lease| {
        pack::piece(
            MONO_NS,
            FROM_UPSTREAM,
            0,
            P_BODY | P_END,
            Bytes::new(br#"{"error":{"message":"operator key bad"}}"#),
            |call| session.call(slot::piece, call, lease),
        )
    });
    assert_eq!(st, Status::OK);
    assert_eq!(attempt_of(&answer2), Some((ATT_HARD, FC_AUTH)));
    assert_eq!(respond_status(&answer2), None);
}
