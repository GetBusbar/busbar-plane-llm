// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The wire golden recorder for a plane (test code, after the engine's busbar-plugin-test `golden`): drives this
//! plugin's linked image through its real entries, the crossings core makes (describe, check, open, then the plane
//! methods on one session at a time), and records every answer byte for byte, one line per crossing:
//! `<label> <status> <len> <bytes>`. An answer of up to 4 KiB is written in hex. `describe`, and any longer answer,
//! is written as `<label> <status> <len> items=<n>` and then one line per record, `<label>.item<i> <tag> <len>
//! <bytes>`, each record whole (its head, body and padding: the items joined are the answer). Only a record longer
//! than 4 KiB is written by two FNV-1a 64 digests of its bytes. Equal transcripts are identical wire bytes.
//!
//! The host is deterministic: the wall clock and the monotonic clock read fixed values, `random` answers a
//! counter's mix (the counter restarts with every scenario), and the crypto bodies answer a mix of their inputs, so
//! the ids a plane mints (a chat completion's, a stream's, a run's intent) are minted and a transcript depends only
//! on the image.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

use busbar_plugin_sdk::ffi::header::OPEN_DRY_RUN;
use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
use busbar_plugin_sdk::ffi::image::Admitted;
use busbar_plugin_sdk::ffi::LinkedPlugin;
use busbar_plugin_sdk::host::{Ctx, Host, HostFns};
use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
use busbar_plugin_sdk::plane::{pack, slot, Marker, PlaneReq, Target};
use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

/// The fixed wall clock: 2026-01-01T00:00:00Z in nanoseconds.
const WALL_NS: u64 = 1_767_225_600_000_000_000;
/// The fixed monotonic clock, and the reading every call carries.
const MONO_NS: u64 = 1_000_000_000;
/// The answer block every crossing writes into (16 MiB, the reply cap).
const MAX_OUT: usize = 16 << 20;
/// Answers longer than this are itemized; records longer than this are digested.
const HEX_MAX: usize = 4096;

/// The `random` calls made since the scenario began.
static DRAWS: AtomicU64 = AtomicU64::new(0);

fn fnv(seed: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// FNV-1a 64 over `parts`, seeded by `seed` and `lane`.
fn lane(seed: u64, parts: &[&[u8]], lane: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64 ^ seed ^ lane as u64;
    for byte in parts.iter().copied().flatten() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// `len` bytes of the mix of `parts`.
fn mix(seed: u64, parts: &[&[u8]], len: usize) -> Vec<u8> {
    let mut out = vec![0_u8; len];
    for (n, chunk) in out.chunks_mut(8).enumerate() {
        chunk.copy_from_slice(&lane(seed, parts, n).to_le_bytes()[..chunk.len()]);
    }
    out
}

/// The length of an algorithm's real output (SHA-1 20, MD5 16, SHA-384 48, SHA-512 64, everything else 32 bytes).
fn out_len(n: u32) -> usize {
    use busbar_plugin_sdk::host::alg;
    match n {
        alg::SHA1 | alg::HMAC_SHA1 => 20,
        alg::MD5 => 16,
        alg::SHA384 | alg::HMAC_SHA384 => 48,
        alg::SHA512 | alg::HMAC_SHA512 => 64,
        _ => 32,
    }
}

/// Deterministic crypto bodies: a mix of the inputs, as long as the real output; `random` a counter's mix.
struct GoldenCrypto;

/// A streaming digest that keeps its input and mixes it at the end.
struct GoldenStream {
    alg: u32,
    bytes: Vec<u8>,
}

impl StreamDigest for GoldenStream {
    fn update(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }
    fn finish(self: Box<Self>) -> CryptoOut {
        let out = mix(u64::from(self.alg), &[&self.bytes], out_len(self.alg));
        CryptoOut::written(out.len(), |dst| {
            dst.copy_from_slice(&out);
            Ok(())
        })
    }
}

impl HostCrypto for GoldenCrypto {
    fn crypto(r: &Req<'_>) -> CryptoOut {
        let out = mix(
            u64::from(r.alg),
            &[r.key, r.data, r.aux, r.aad],
            out_len(r.alg),
        );
        CryptoOut::written(out.len(), |dst| {
            dst.copy_from_slice(&out);
            Ok(())
        })
    }
    fn random(out: &mut [u8]) -> Result<(), u32> {
        let draw = DRAWS.fetch_add(1, Relaxed);
        out.copy_from_slice(&mix(0x5eed, &[&draw.to_le_bytes()], out.len()));
        Ok(())
    }
    fn hmac_sha256_parts(key: &[u8], parts: &[&[u8]]) -> Result<[u8; 32], u32> {
        let joined = parts.concat();
        let mut out = [0_u8; 32];
        out.copy_from_slice(&mix(0x4d4143, &[key, &joined], 32));
        Ok(out)
    }
    fn digest_stream(alg: u32) -> Result<Box<dyn StreamDigest>, u32> {
        Ok(Box::new(GoldenStream {
            alg,
            bytes: Vec::new(),
        }))
    }
}

extern "C" fn fixed_now(_: Ctx<'_>) -> u64 {
    WALL_NS
}

extern "C" fn fixed_mono(_: Ctx<'_>) -> u64 {
    MONO_NS
}

/// Core's host table over the golden crypto, with both clocks fixed.
const BASE: Host = host::<GoldenCrypto>();
static HOST: Host = Host::new(
    0,
    HostFns {
        now: Some(fixed_now),
        mono: Some(fixed_mono),
        ..*BASE.fns()
    },
);

fn put_hex(log: &mut String, bytes: &[u8]) {
    for b in bytes {
        let _ = write!(log, "{b:02x}");
    }
}

/// One crossing, recorded as a line (or, itemized, as a line per record).
/// Returns whether the answer carried `FINISH_CLOSED` (session retired inside the call).
fn cross(log: &mut String, label: &str, f: impl FnOnce(&mut OutLease) -> Status) -> bool {
    let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("an out lease");
    let status = f(&mut lease);
    let bytes = recorded(label, &lease.with_answer(<[u8]>::to_vec));
    let finished_closed = answer_has_finish_closed(&bytes);
    let _ = write!(log, "{label} {} {} ", status.0, bytes.len());
    if label != "describe" && bytes.len() <= HEX_MAX {
        put_hex(log, &bytes);
        log.push('\n');
        return finished_closed;
    }
    let (records, rest) = items(&bytes);
    let _ = writeln!(log, "items={}", records.len());
    for (n, (rec_tag, record)) in records.iter().enumerate() {
        let _ = write!(log, "{label}.item{n} {rec_tag:04x} {} ", record.len());
        if record.len() <= HEX_MAX {
            put_hex(log, record);
        } else {
            let _ = write!(
                log,
                "fnv:{:016x}:{:016x}",
                fnv(0xcbf2_9ce4_8422_2325, record),
                fnv(0x8422_2325_cbf2_9ce4, record)
            );
        }
        log.push('\n');
    }
    if !rest.is_empty() {
        let _ = write!(log, "{label}.rest {} ", rest.len());
        put_hex(log, rest);
        log.push('\n');
    }
    finished_closed
}

fn answer_has_finish_closed(bytes: &[u8]) -> bool {
    let mut at = 0;
    while let Some((rec_tag, len)) = record_head(bytes, at) {
        if at + 8 + len > bytes.len() {
            break;
        }
        if rec_tag == busbar_plugin_sdk::plane::tag::FINISH_CLOSED {
            return true;
        }
        at = (at + 8 + len.next_multiple_of(8)).min(bytes.len());
    }
    false
}

/// The records of an answer, each whole (head, body, padding), and the bytes no record head frames.
fn items(bytes: &[u8]) -> (Vec<(u16, &[u8])>, &[u8]) {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some((rec_tag, len)) = record_head(bytes, at) {
        if at + 8 + len > bytes.len() {
            break;
        }
        let end = (at + 8 + len.next_multiple_of(8)).min(bytes.len());
        out.push((rec_tag, &bytes[at..end]));
        at = end;
    }
    (out, &bytes[at..])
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
#[derive(Clone)]
pub struct Request {
    pub route: u32,
    pub flags: u32,
    pub auth: u32,
    pub method: &'static str,
    pub path: String,
    pub query: String,
    pub headers: Vec<(&'static str, Vec<u8>)>,
    pub body: Vec<u8>,
    /// The durable-work reference of a recovery poll (RQ_RECOVERY), else empty.
    pub work: String,
}

/// A member core chose.
#[derive(Clone)]
pub struct Member {
    pub attempt: u32,
    pub protocol: &'static str,
    /// The model the member is sent (`Target.member`).
    pub member: String,
    /// The configured member name (`Target.upstream`).
    pub upstream: &'static str,
    pub provider: &'static str,
    /// The route's configured parameters (`Target.params`).
    pub params: Vec<(&'static str, Vec<u8>)>,
}

/// One step of a scenario.
pub enum Op {
    /// Open a session (`request`).
    Request(Request),
    /// Open a probe session.
    Probe(Member),
    Upstream(Member),
    /// from, exchange, flags, bytes.
    Piece(u32, u32, u32, Vec<u8>),
    Rewrite(Vec<u8>),
    End,
    /// Sessionless: request, what, arg.
    Render(Request, u32, Vec<u8>),
}

fn pairs<'a>(fields: &'a [(&'static str, Vec<u8>)]) -> Vec<Pair<'a>> {
    fields
        .iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v),
        })
        .collect()
}

fn with_req<R>(r: &Request, f: impl FnOnce(&PlaneReq<'_>) -> R) -> R {
    let headers = pairs(&r.headers);
    let req = PlaneReq {
        route: r.route,
        flags: r.flags,
        auth: r.auth,
        _r: 0,
        method: Str::new(r.method),
        path: Str::new(&r.path),
        query: Str::new(&r.query),
        headers: Slice::new(&headers),
        identity: Bytes::new(&[]),
        request_id: 7,
        carrier: 0,
        work: Str::new(&r.work),
        ticket_record: Bytes::new(&[]),
    };
    f(&req)
}

fn with_target<R>(m: &Member, f: impl FnOnce(&Target<'_>) -> R) -> R {
    let params = pairs(&m.params);
    let target = Target {
        attempt: m.attempt,
        flags: 0,
        protocol: Str::new(m.protocol),
        member: Str::new(&m.member),
        base_path: Str::new(""),
        upstream: Str::new(m.upstream),
        provider: Str::new(m.provider),
        params: Slice::new(&params),
        admission: Bytes::new(&[]),
    };
    f(&target)
}

/// A plane image's transcript: describe; check, then open, with `settings`; then each scenario in turn, each on its
/// own session (a scenario's `End` ends it; an unended session is dropped). The host's entropy counter restarts
/// with every scenario, so a scenario's ids do not depend on the scenarios before it.
pub fn plane(
    plugin: &'static LinkedPlugin,
    settings: &[u8],
    scenarios: &[(String, Vec<Op>)],
) -> String {
    let mut log = String::new();
    DRAWS.store(0, Relaxed);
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
        DRAWS.store(0, Relaxed);
        let mut session: Option<Session<Marker>> = None;
        let mut retired = false;
        for (n, op) in ops.iter().enumerate() {
            if matches!(op, Op::End) && retired {
                continue;
            }
            let label = format!("{name}.{n}");
            let closed = cross(&mut log, &label, |lease| match op {
                Op::Request(r) => with_req(r, |req| {
                    pack::request(MONO_NS, req, Bytes::new(&r.body), |call| {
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
            if closed {
                if let Some(mut s) = session.take() {
                    s.retire();
                }
                retired = true;
            }
        }
    }
    log
}
