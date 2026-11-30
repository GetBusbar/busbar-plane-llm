// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The wire golden recorder for a plane (test code, after the engine's busbar-plugin-test `golden`): drives this
//! plugin's linked image through its real entries, the crossings core makes (describe, check, open, then the plane
//! methods on one session at a time), and records every answer byte for byte, one line per crossing:
//! `<label> <status> <len> <bytes>`. An answer of up to 4 KiB is written in hex; a longer one by two FNV-1a 64
//! digests of its bytes. Equal transcripts are identical wire bytes. The host serves no clock, no entropy and no
//! crypto, so a transcript never depends on time or keys; every call carries the same monotonic reading.

use std::fmt::Write as _;
use std::sync::Arc;

use busbar_plugin_sdk::ffi::header::OPEN_DRY_RUN;
use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
use busbar_plugin_sdk::ffi::image::Admitted;
use busbar_plugin_sdk::ffi::LinkedPlugin;
use busbar_plugin_sdk::host::{Host, HostFns};
use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
use busbar_plugin_sdk::plane::{pack, slot, Marker, PlaneReq, Target};
use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

/// Answers every crypto call "unsupported".
struct NoCrypto;

impl HostCrypto for NoCrypto {
    fn crypto(_: &Req<'_>) -> CryptoOut {
        CryptoOut::written(0, |_| Err(1))
    }
    fn random(_: &mut [u8]) -> Result<(), u32> {
        Err(1)
    }
    fn hmac_sha256_parts(_: &[u8], _: &[&[u8]]) -> Result<[u8; 32], u32> {
        Err(1)
    }
    fn digest_stream(_: u32) -> Result<Box<dyn StreamDigest>, u32> {
        Err(1)
    }
}

/// The SDK's host table with no clocks and no entropy.
static HOST: Host = Host::new(
    0,
    HostFns {
        now: None,
        mono: None,
        random: None,
        ..*host::<NoCrypto>().fns()
    },
);

/// The one monotonic reading every call carries.
const MONO_NS: u64 = 1_000_000_000;
/// The answer block every crossing writes into (16 MiB, the reply cap).
const MAX_OUT: usize = 16 << 20;
/// Answers longer than this are recorded by digest.
const HEX_MAX: usize = 4096;

fn fnv(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// One crossing, recorded as a line.
fn cross(log: &mut String, label: &str, f: impl FnOnce(&mut OutLease) -> Status) {
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("an out lease");
    let status = f(&mut lease);
    let bytes = lease.with_answer(<[u8]>::to_vec);
    let _ = write!(log, "{label} {} {} ", status.0, bytes.len());
    if bytes.len() <= HEX_MAX {
        for b in &recorded(label, &bytes) {
            let _ = write!(log, "{b:02x}");
        }
    } else {
        let _ = write!(
            log,
            "fnv:{:016x}:{:016x}",
            fnv(0xcbf2_9ce4_8422_2325, &bytes),
            fnv(0x8422_2325_cbf2_9ce4, &bytes)
        );
    }
    log.push('\n');
}

/// The answer as recorded. An `open` answer's INSTANCE record body is the boxed instance's heap address (a per-run
/// handle), so it is written as a fixed zero placeholder; the records are parsed and every other byte is kept.
fn recorded(label: &str, answer: &[u8]) -> Vec<u8> {
    let mut bytes = answer.to_vec();
    if label != "open" && !label.starts_with("open.") {
        return bytes;
    }
    let mut at = 0;
    while let Some((rec_tag, len)) = record_head(&bytes, at) {
        let body = at + 8;
        if rec_tag == busbar_plugin_sdk::records::tag::INSTANCE && len == 8 {
            if let Some(inst) = bytes.get_mut(body..body + 8) {
                inst.fill(0);
            }
        }
        at = body + len.next_multiple_of(8);
    }
    bytes
}

/// The record head at `at` (tag u16, reserved u16, body length u32; native-endian): its tag and body length.
fn record_head(bytes: &[u8], at: usize) -> Option<(u16, usize)> {
    let rec_tag = u16::from_ne_bytes(bytes.get(at..at + 2)?.try_into().ok()?);
    let len = u32::from_ne_bytes(bytes.get(at + 4..at + 8)?.try_into().ok()?);
    Some((rec_tag, usize::try_from(len).ok()?))
}

/// A client request as core hands it.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub route: u32,
    pub flags: u32,
    pub auth: u32,
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub headers: &'a [(&'a str, &'a [u8])],
    pub body: &'a [u8],
}

/// A member core chose.
#[derive(Clone, Copy)]
pub struct Member<'a> {
    pub attempt: u32,
    pub flags: u32,
    pub protocol: &'a str,
    pub member: &'a str,
    pub upstream: &'a str,
    pub provider: &'a str,
}

/// One step of a scenario.
pub enum Op<'a> {
    /// Open a session (`request`).
    Request(Request<'a>),
    /// Open a probe session.
    Probe(Member<'a>),
    Upstream(Member<'a>),
    /// from, exchange, flags, bytes.
    Piece(u32, u32, u32, Vec<u8>),
    Rewrite(&'a [u8]),
    End,
    /// Sessionless: request, what, arg.
    Render(Request<'a>, u32, Vec<u8>),
}

fn with_req<R>(r: &Request<'_>, f: impl FnOnce(&PlaneReq<'_>) -> R) -> R {
    let pairs: Vec<Pair<'_>> = r
        .headers
        .iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v),
        })
        .collect();
    let req = PlaneReq {
        route: r.route,
        flags: r.flags,
        auth: r.auth,
        _r: 0,
        method: Str::new(r.method),
        path: Str::new(r.path),
        query: Str::new(r.query),
        headers: Slice::new(&pairs),
        identity: Bytes::new(&[]),
        request_id: 7,
        carrier: 0,
        work: Str::new(""),
        ticket_record: Bytes::new(&[]),
    };
    f(&req)
}

fn with_target<R>(m: &Member<'_>, f: impl FnOnce(&Target<'_>) -> R) -> R {
    let target = Target {
        attempt: m.attempt,
        flags: m.flags,
        protocol: Str::new(m.protocol),
        member: Str::new(m.member),
        base_path: Str::new(""),
        upstream: Str::new(m.upstream),
        provider: Str::new(m.provider),
        params: Slice::new(&[]),
        admission: Bytes::new(&[]),
    };
    f(&target)
}

/// A plane image's transcript: describe; check, then open, with `settings`; then each scenario in turn, each on its
/// own session (a scenario's `End` ends it; an unended session is dropped).
pub fn plane(
    plugin: &'static LinkedPlugin,
    settings: &[u8],
    scenarios: &[(&str, Vec<Op<'_>>)],
) -> String {
    let mut log = String::new();
    let image = Admitted::linked(plugin).expect("a linked image");
    cross(&mut log, "describe", |lease| image.describe(&HOST, lease));
    let open = |flags, lease: &mut OutLease, inst: &mut Option<Instance<Marker>>| match image
        .open::<Marker>(&HOST, settings.to_vec(), flags, lease)
    {
        OpenAnswer::Done(status, opened) => {
            *inst = opened;
            status
        }
        OpenAnswer::Chain(_) => Status::FAULT,
    };
    cross(&mut log, "check", |lease| {
        open(OPEN_DRY_RUN, lease, &mut None)
    });
    let mut inst = None;
    cross(&mut log, "open", |lease| open(0, lease, &mut inst));
    let Some(inst) = inst.map(Arc::new) else {
        return log;
    };
    for (name, ops) in scenarios {
        let mut session: Option<Session<Marker>> = None;
        for (n, op) in ops.iter().enumerate() {
            let label = format!("{name}.{n}");
            cross(&mut log, &label, |lease| match op {
                Op::Request(r) => with_req(r, |req| {
                    pack::request(MONO_NS, req, Bytes::new(r.body), |call| {
                        let (status, s) = inst.open_session(slot::request, call, lease);
                        session = s;
                        status
                    })
                }),
                Op::Probe(m) => with_target(m, |t| {
                    pack::probe(MONO_NS, t, |call| {
                        let (status, s) = inst.open_session(slot::probe, call, lease);
                        session = s;
                        status
                    })
                }),
                Op::Upstream(m) => match session.as_mut() {
                    Some(s) => with_target(m, |t| {
                        pack::upstream(MONO_NS, t, |call| s.call(slot::upstream, call, lease))
                    }),
                    None => Status::FAULT,
                },
                Op::Piece(from, exchange, flags, bytes) => match session.as_mut() {
                    Some(s) => pack::piece(
                        MONO_NS,
                        *from,
                        *exchange,
                        *flags,
                        Bytes::new(bytes),
                        |call| s.call(slot::piece, call, lease),
                    ),
                    None => Status::FAULT,
                },
                Op::Rewrite(conversation) => match session.as_mut() {
                    Some(s) => pack::rewrite(MONO_NS, Bytes::new(conversation), |call| {
                        s.call(slot::rewrite, call, lease)
                    }),
                    None => Status::FAULT,
                },
                Op::End => match session.take() {
                    Some(s) => pack::end(MONO_NS, |call| s.end(slot::end, call, lease)),
                    None => Status::FAULT,
                },
                Op::Render(r, what, arg) => with_req(r, |req| {
                    pack::render(MONO_NS, req, *what, Bytes::new(arg), |call| {
                        inst.call(slot::render, call, lease)
                    })
                }),
            });
        }
    }
    log
}
