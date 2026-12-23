// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LLM PLANE on the MIN-3 plugin interface (IF §8.6): the `Open` and `Plane` impls over the sans-I/O
//! exchange ([`crate::exchange`]) and the six dialect codecs ([`crate::codec`]).
//!
//! - `request` reads one arrival in its dialect and answers FORWARD with what core chooses candidates by
//!   (W_MEMBER, W_STREAM, W_STICKY on RQ_AFFINITY) and, on RQ_PROJECT, the hook projection (PJ_*
//!   facts, the `max_tokens` PROJECT_FIELD and one CONVERSATION); an arrival the plane refuses is
//!   answered locally in the caller's envelope. The webhook receiver answers locally; native
//!   Interactions run their own session ([`native`]).
//! - `upstream` writes one attempt for the member core chose (`Target`, [`lane`]): its method, path, head
//!   fields and body; a member this plane will not write to is declined (ATTEMPT(ATT_DECLINE)).
//! - `piece` reads the far end's answer through the reply engine: a failure before the client response is
//!   classified for core's walk (ATTEMPT(ATT_RETRY | ATT_HARD | ATT_RELAY, FC_*, retry_after)), a success
//!   is written to the client, and the far end's usage is stated cumulatively (USAGE) with the request fee
//!   once the client's answer opens under a success status.
//! - `render` answers a core refusal or the model catalog in the caller's dialect; `rewrite` applies a
//!   hook's CONVERSATION; `probe` health-probes one member.

pub mod lane;
pub mod native;

use std::borrow::Cow;
#[cfg(test)]
use std::collections::BTreeMap;
use std::sync::Arc;

use busbar_plugin_sdk::fail::{fact, refused, Fail};
use busbar_plugin_sdk::host::HostExt as _;
use busbar_plugin_sdk::plane;
use busbar_plugin_sdk::plugin::{BootLines, Describe, Endpoints, Lanes};
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::typed::plane::{Answer, Answers, Body, Out, Plane, Req, Sink, Target};
use busbar_plugin_sdk::typed::{Ctx, Full, Plugin, Settled};
use busbar_plugin_sdk::upstream::{Disposition, StatusClass};

use crate::codec::wire::stage::wipe_vec;
use crate::describe::{self, id, FEE_CLASS, TOKEN_CLASSES};
use crate::exchange::arrive::{self, envelope_for, Arrived, Catalogue};
use crate::exchange::attempt::{self, stream_intent_arrived, StreamIntent};
use crate::exchange::refuse::{self, Rendered};
use crate::exchange::reply::{
    wipe_owned, At, Fault, Piece, Reply, ReplyCtx, Units, Unread, UsageUpdate, Verdict, MID_STREAM,
};
use crate::exchange::shaping::Lane;
use crate::exchange::{catalog, handler_of, probe, project, webhook};
use crate::host::PlaneHost;
use crate::ledger;
use crate::migrate;
use crate::settings::Settings;

use lane::{Params, TargetView};

/// The class of the audit row a dropped control or wire path writes (outcome `degraded`).
const DROPPED_CONTROL: &str = "egress.control_unrepresentable";
/// The class of the audit row an egress refusal writes (outcome `rejected`): the request was refused
/// before dial because the member's dialect cannot carry it.
const EGRESS_UNREPRESENTABLE: &str = "egress.unrepresentable";
/// The class of the audit row a stream synthesised from a whole answer writes (outcome `applied`).
pub(crate) const STREAM_SYNTHESIZED: &str = "egress.stream_synthesized";
/// The class of the audit row a refused usage count writes (outcome `rejected`): a present count the
/// plane could not represent is refused, never replaced by a floor.
const COUNT_REFUSED: &str = "usage.count_refused";
/// An audit row's resource text is at most this many bytes (IF §8.6 AuditRec).
const AUDIT_RESOURCE_MAX: usize = 256;
/// At most this many distinct (dialect, reason) pairs are remembered for the unread-usage WARN; both sets
/// are closed and far smaller, so the bound only keeps the set finite. Past it every case logs at debug.
const UNREAD_WARN_KEYS: usize = 64;
/// An ATTEMPT's operator reason is cut to this many bytes.
const REASON_MAX: usize = 512;

/// Head fields that frame one hop's transfer: core's transport writes its own, so none is relayed.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// ONE OPENED INSTANCE: its settings, the canonical bag `open` converted them to (when the bag it was
/// given was older), and the log bridge every call binds in TLS.
pub struct Llm {
    settings: Settings,
    write_back: Option<Vec<u8>>,
    cx: Ctx<'static>,
    lanes: lane::LaneCache,
}

impl std::fmt::Debug for Llm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Llm")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// One request's state, from `request` (or `probe`) to `end`.
pub struct Session {
    kind: Kind,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Kind::Relay(relay) = std::mem::replace(&mut self.kind, Kind::Local) {
            recycle_relay(relay);
        }
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match &self.kind {
            Kind::Local => "local",
            Kind::FastOpenAi(_) => "fast_openai",
            Kind::Relay(_) => "relay",
            Kind::Native(_) => "native",
            Kind::Probe(_) => "probe",
            Kind::Pools => "pools",
        };
        f.debug_struct("Session").field("kind", &kind).finish()
    }
}

enum Kind {
    /// Answered by the plane itself (a refusal, a webhook acknowledgement): nothing more follows.
    Local,
    /// Single-pass zero-relay passthrough for canonical same-dialect OpenAI Chat requests.
    /// Lazily promotes to `Kind::Relay` on failover, rewrite, non-2xx, streaming, multi-chunk,
    /// error, or edge-case usage.
    FastOpenAi(FastOpenAi),
    /// A dialect request forwarded to the members core chooses.
    Relay(Box<Relay>),
    /// A native Interactions request.
    Native(Box<native::Native>),
    /// A health probe of one member.
    Probe(Box<ProbeState>),
    /// The `pools` admin view, waiting for core's answers to its MEMBER_SET_HEALTH intents (P_SET).
    Pools,
}

/// Lightweight inline session for canonical same-dialect OpenAI Chat passthrough.
struct FastOpenAi {
    lane: Arc<Lane>,
    body: bytes::Bytes,
    model_span: (usize, usize),
    content_type: Cow<'static, str>,
    /// Present only when the caller sent forwardable non-governed headers beyond default
    /// `content-type: application/json`; preserves pinned `SecureVec` Q24 custody.
    caller: Option<Box<Caller>>,
    translate_cap: usize,
    started: Option<u64>,
    caller_owned: bool,
    bills: bool,
    responded: bool,
    ended: bool,
    fee: bool,
    final_usage: Option<crate::codec::chat_handle::FastExactTokens>,
}

/// Promote a [`Kind::FastOpenAi`] session into a full [`Kind::Relay`] on any slow event.
fn promote_fast_openai(s: &mut Session) -> Option<&mut Box<Relay>> {
    if !matches!(s.kind, Kind::FastOpenAi(_)) {
        return None;
    }
    let Kind::FastOpenAi(fast) = std::mem::replace(&mut s.kind, Kind::Local) else {
        unreachable!("checked FastOpenAi")
    };
    let arrived = Arrived::from_fast_openai(fast.body, fast.model_span, fast.content_type);
    let caller = fast.caller.map(|c| *c).unwrap_or_else(Caller::empty);
    let mut relay = take_relay(arrived, caller, StreamIntent::default(), fast.bills, false);
    relay.lane = Some(fast.lane);
    relay.translate_cap = fast.translate_cap;
    relay.started = fast.started;
    relay.caller_owned = fast.caller_owned;
    relay.dialed = true;
    relay.responded = fast.responded;
    relay.ended = fast.ended;
    relay.fee = fast.fee;
    if let Some(tokens) = fast.final_usage {
        relay.units = Some(Units::of_fast(tokens));
    }
    s.kind = Kind::Relay(relay);
    match &mut s.kind {
        Kind::Relay(relay) => Some(relay),
        _ => None,
    }
}

/// A probe's far end and what it answered.
struct ProbeState {
    status: u16,
}

const CALLER_STACK_HEADERS: usize = 16;

struct CallerEnds {
    len: u8,
    inline: [(u32, u32); CALLER_STACK_HEADERS],
    heap: Option<Vec<(usize, usize)>>,
}

/// Borrow `req`'s head fields into a 16-field stack buffer (falling back to a `Vec` for larger
/// heads) without allocating or copying into a [`Caller`].
fn with_req_fields<R>(
    req: &Req<'_>,
    f: impl FnOnce(crate::codec::protocol::HeadFields<'_>) -> R,
) -> R {
    let pairs = req.headers();
    let len = pairs.len();
    if len <= CALLER_STACK_HEADERS {
        let mut buf: [(&[u8], &[u8]); CALLER_STACK_HEADERS] = [(b"", b""); CALLER_STACK_HEADERS];
        for (slot, (name, value)) in buf[..len].iter_mut().zip(pairs) {
            *slot = (name.as_bytes(), value);
        }
        return f(&buf[..len]);
    }
    let mut fields = Vec::with_capacity(len);
    for (name, value) in pairs {
        fields.push((name.as_bytes(), value));
    }
    f(&fields)
}

/// The caller's head fields, kept for every attempt in one `SecureVec` (pinned heap custody so
/// moves never leave unwiped copies on the stack) with inline offset metadata for up to 16 fields.
struct Caller {
    bytes: busbar_plugin_sdk::secure::SecureVec,
    ends: CallerEnds,
}

impl Caller {
    fn empty() -> Self {
        Self {
            bytes: busbar_plugin_sdk::secure::SecureVec::new(),
            ends: CallerEnds {
                len: 0,
                inline: [(0, 0); CALLER_STACK_HEADERS],
                heap: None,
            },
        }
    }

    fn of(req: &Req<'_>) -> Caller {
        Self::of_pairs(req.headers())
    }

    /// Capture only forwardable (non-governed, non-`accept`) caller headers in `SecureVec`
    /// custody, never copying credential/hop-by-hop headers that `HeadPlan` always drops.
    fn of_forwarded(req: &Req<'_>) -> Caller {
        let pairs = req.headers();
        let mut count = 0usize;
        let mut size = 0usize;
        for (name, value) in pairs.clone() {
            if attempt::governed(name) || name.eq_ignore_ascii_case("accept") {
                continue;
            }
            count += 1;
            size += name.len() + value.len();
        }
        if count == 0 {
            return Self::empty();
        }
        let mut bytes = busbar_plugin_sdk::secure::SecureVec::with_capacity(size)
            .unwrap_or_else(|_| busbar_plugin_sdk::secure::SecureVec::new());
        if count <= CALLER_STACK_HEADERS && u32::try_from(size).is_ok() {
            let mut slots = [(0u32, 0u32); CALLER_STACK_HEADERS];
            let mut len = 0u8;
            for (name, value) in pairs {
                if attempt::governed(name) || name.eq_ignore_ascii_case("accept") {
                    continue;
                }
                bytes.extend_from_slice(name.as_bytes());
                let name_end = bytes.len() as u32;
                bytes.extend_from_slice(value);
                let end = bytes.len() as u32;
                slots[usize::from(len)] = (name_end, end);
                len += 1;
            }
            return Caller {
                bytes,
                ends: CallerEnds {
                    len,
                    inline: slots,
                    heap: None,
                },
            };
        }
        let mut ends = Vec::with_capacity(count);
        for (name, value) in pairs {
            if attempt::governed(name) || name.eq_ignore_ascii_case("accept") {
                continue;
            }
            bytes.extend_from_slice(name.as_bytes());
            let name_end = bytes.len();
            bytes.extend_from_slice(value);
            ends.push((name_end, bytes.len()));
        }
        Caller {
            bytes,
            ends: CallerEnds {
                len: 0,
                inline: [(0, 0); CALLER_STACK_HEADERS],
                heap: Some(ends),
            },
        }
    }

    fn of_pairs<'a>(pairs: impl ExactSizeIterator<Item = (&'a str, &'a [u8])> + Clone) -> Caller {
        let count = pairs.len();
        let size: usize = pairs
            .clone()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        let mut bytes = busbar_plugin_sdk::secure::SecureVec::with_capacity(size)
            .unwrap_or_else(|_| busbar_plugin_sdk::secure::SecureVec::new());
        if count <= CALLER_STACK_HEADERS && u32::try_from(size).is_ok() {
            let mut slots = [(0u32, 0u32); CALLER_STACK_HEADERS];
            let mut len = 0u8;
            for (name, value) in pairs {
                bytes.extend_from_slice(name.as_bytes());
                let name_end = bytes.len() as u32;
                bytes.extend_from_slice(value);
                let end = bytes.len() as u32;
                slots[usize::from(len)] = (name_end, end);
                len += 1;
            }
            return Caller {
                bytes,
                ends: CallerEnds {
                    len,
                    inline: slots,
                    heap: None,
                },
            };
        }
        let mut ends = Vec::with_capacity(count);
        for (name, value) in pairs {
            bytes.extend_from_slice(name.as_bytes());
            let name_end = bytes.len();
            bytes.extend_from_slice(value);
            ends.push((name_end, bytes.len()));
        }
        Caller {
            bytes,
            ends: CallerEnds {
                len: 0,
                inline: [(0, 0); CALLER_STACK_HEADERS],
                heap: Some(ends),
            },
        }
    }

    fn with_fields<R>(&self, f: impl FnOnce(crate::codec::protocol::HeadFields<'_>) -> R) -> R {
        if let Some(ends) = &self.ends.heap {
            if ends.len() <= CALLER_STACK_HEADERS {
                let mut buf: [(&[u8], &[u8]); CALLER_STACK_HEADERS] =
                    [(b"", b""); CALLER_STACK_HEADERS];
                let mut start = 0;
                for (slot, &(name_end, end)) in buf.iter_mut().zip(ends) {
                    *slot = (&self.bytes[start..name_end], &self.bytes[name_end..end]);
                    start = end;
                }
                return f(&buf[..ends.len()]);
            }
            let mut start = 0;
            let fields: Vec<(&[u8], &[u8])> = ends
                .iter()
                .map(|&(name_end, end)| {
                    let field = (&self.bytes[start..name_end], &self.bytes[name_end..end]);
                    start = end;
                    field
                })
                .collect();
            return f(&fields);
        }
        let len = usize::from(self.ends.len);
        let mut buf: [(&[u8], &[u8]); CALLER_STACK_HEADERS] = [(b"", b""); CALLER_STACK_HEADERS];
        let mut start = 0usize;
        for (slot, &(name_end, end)) in buf[..len].iter_mut().zip(&self.ends.inline[..len]) {
            let name_end = name_end as usize;
            let end = end as usize;
            *slot = (&self.bytes[start..name_end], &self.bytes[name_end..end]);
            start = end;
        }
        f(&buf[..len])
    }
}

/// A forwarded request: the arrival, what the current attempt wrote, and the far end's answer so far.
struct Relay {
    arrived: Arrived,
    caller: Caller,
    intent: StreamIntent,
    /// The current attempt's lane (set by `upstream`).
    lane: Option<Arc<Lane>>,
    /// The translation cap snapshotted when the current attempt started.
    translate_cap: usize,
    /// Whether the current attempt presented the caller's own upstream credential
    /// (`Target::flags()` carries `plane::TGT_CALLER_OWNED`, set by core).
    caller_owned: bool,
    /// The current attempt's dropped controls, audited with the far end's first piece.
    dropped_controls: Vec<String>,
    /// The current attempt's answer.
    reply: Option<Reply>,
    /// The far end's status and `Retry-After`, read off its head.
    far_status: u16,
    retry_after_s: u64,
    /// The monotonic clock at the attempt's start.
    started: Option<u64>,
    /// The client's response has begun (RESPOND written).
    responded: bool,
    /// The client's response is complete (END written).
    ended: bool,
    /// The route opens a unit and its far end bills the answer (`route_bills`): only then are usage
    /// and the fee stated.
    bills: bool,
    /// The request fee was incurred: the client's answer opened under a success status.
    fee: bool,
    /// The unit's LEDGER_UNREAD record is stated (INTERFACE-MOVE row 11): set once, never reset, so a
    /// unit carries one.
    unread_stated: bool,
    /// The current attempt's last cumulative units.
    units: Option<Units>,
    /// The current attempt's last amounts published to core, including authoritative withdrawals.
    reported_classes: ReportedClassesTracker,
    /// What the request's earlier attempts reported before they failed, summed by class. Core keeps one
    /// running total per class for the whole request, so every row a later attempt states stands on
    /// top of these ([`with_prior`]).
    prior: UsageRows,
    /// The last failure the plane classified: written if core's walk ends on it.
    failure: Option<WipedAnswer>,
    /// An attempt this plane declined because the member's dialect cannot carry the request: written
    /// (and audited) if core's walk ends without a member that can.
    refused: Option<(WipedAnswer, Cow<'static, str>)>,
    /// Whether `Plane::rewrite` replaced the request body (never emit `UP_BODY_UNCHANGED` when true).
    rewrote: bool,
    /// A member's request was written for core to send: the walk did not end refused-unspent, whatever an
    /// earlier or later member declined.
    dialed: bool,
    /// OUTPUT-GATE: core set RQ_OUTPUT (an output gate screens this unit): each attempt's answer keeps its
    /// OUTPUT document from the IR, stated with the to-client END. `false` = today's path, nothing kept.
    screens_output: bool,
}

/// A rendered answer this plane holds: its body (a completion, a far end's error quoting the prompt) is
/// wiped whole when it is dropped, on every path.
struct WipedAnswer(Rendered);

impl std::ops::Deref for WipedAnswer {
    type Target = Rendered;

    fn deref(&self) -> &Rendered {
        &self.0
    }
}

impl Drop for WipedAnswer {
    fn drop(&mut self) {
        wipe_vec(&mut self.0.body);
    }
}

/// A piece's bytes while they are written: the ones this plane built are wiped on every path out; the
/// ones core lent are core's.
struct Carried<'a>(Cow<'a, [u8]>);

impl Drop for Carried<'_> {
    fn drop(&mut self) {
        wipe_owned(&mut self.0);
    }
}

impl Relay {
    fn lane(&self) -> Option<&Lane> {
        self.lane.as_deref()
    }

    /// Let go of the caller's request body, and its bridge tree, once no attempt can be written from it
    /// again and nothing reads it: a stream runs for minutes, and the body would stay pinned beside it.
    /// Before the caller's answer opens core may still walk to another member, which is written from it.
    /// A speech answer is metered by the request's own characters at its end, so it keeps the body until
    /// then.
    fn release_spent_request(&mut self) {
        use crate::sdk::operation::OpVerb;
        let spent = self.ended || (self.responded && self.arrived.operation != OpVerb::SPEECH);
        if spent && !self.arrived.body.is_empty() {
            self.arrived.release_tree();
            self.arrived.body = bytes::Bytes::new();
        }
    }

    /// End the current attempt's own accounting: what it published to core joins what the earlier
    /// attempts reported, and the next attempt starts from nothing. Whether it had published anything.
    fn carry_attempt(&mut self) -> bool {
        self.units = None;
        let own = tracked_usage_rows(&self.reported_classes);
        if own.is_empty() {
            return false;
        }
        self.reported_classes = ReportedClassesTracker::new();
        self.prior = with_prior(&self.prior, own);
        true
    }
}

const RELAY_POOL_CAP: usize = 32;

/// A pooled relay keeps its box, so taking one from the pool moves a pointer and allocates nothing.
type PooledRelay = Box<Relay>;

thread_local! {
    static RELAY_POOL: std::cell::RefCell<Vec<PooledRelay>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn take_relay(
    arrived: Arrived,
    caller: Caller,
    intent: StreamIntent,
    bills: bool,
    screens_output: bool,
) -> Box<Relay> {
    if let Ok(Some(mut boxed)) = RELAY_POOL.try_with(|pool| pool.borrow_mut().pop()) {
        boxed.arrived = arrived;
        boxed.caller = caller;
        boxed.intent = intent;
        boxed.bills = bills;
        boxed.screens_output = screens_output;
        return boxed;
    }
    Box::new(Relay {
        arrived,
        caller,
        intent,
        lane: None,
        translate_cap: 0,
        caller_owned: false,
        dropped_controls: Vec::new(),
        reply: None,
        far_status: 0,
        retry_after_s: 0,
        started: None,
        responded: false,
        ended: false,
        bills,
        fee: false,
        unread_stated: false,
        units: None,
        reported_classes: ReportedClassesTracker::new(),
        prior: UsageRows::new(),
        failure: None,
        refused: None,
        rewrote: false,
        dialed: false,
        screens_output,
    })
}

/// Reset and wipe all per-request state before returning the outer `Box<Relay>` to this thread's
/// bounded pool (`RELAY_POOL_CAP` slots). Replacing `arrived` and `caller` runs `LazyDom::drop`
/// (tree wipe), `CompactModel::drop` (model wipe), and `SecureVec::drop` (caller header wipe);
/// dropping `reply` wipes its `CompactHead` (inline and overflow), its held body, its relay's
/// buffers and its OUTPUT document; dropping `failure` and `refused` wipes their rendered bodies
/// ([`WipedAnswer`]). No buffer of the request is kept.
fn recycle_relay(mut relay: Box<Relay>) {
    relay.arrived = Arrived::empty();
    relay.caller = Caller::empty();
    relay.intent = StreamIntent::default();
    relay.lane = None;
    relay.translate_cap = 0;
    relay.caller_owned = false;
    if relay.dropped_controls.capacity() > 8 {
        relay.dropped_controls = Vec::new();
    } else {
        relay.dropped_controls.clear();
    }
    relay.reply = None;
    relay.far_status = 0;
    relay.retry_after_s = 0;
    relay.started = None;
    relay.responded = false;
    relay.ended = false;
    relay.bills = false;
    relay.fee = false;
    relay.unread_stated = false;
    relay.units = None;
    relay.reported_classes = ReportedClassesTracker::new();
    relay.prior = UsageRows::new();
    relay.failure = None;
    relay.refused = None;
    relay.rewrote = false;
    relay.dialed = false;
    relay.screens_output = false;
    let _ = RELAY_POOL.try_with(|pool| {
        let mut pool = pool.borrow_mut();
        if pool.len() < RELAY_POOL_CAP {
            pool.push(relay);
        }
    });
}

/// The plane checks no catalogue at the door (which models and providers exist is core's, and an
/// ad-hoc route's provider is judged by core's walk, W_PROVIDER); it knows only the operator's default model for the arrival's route (`default_models`), when configured.
struct NoCatalogue<'a> {
    default_model: Option<&'a str>,
}

impl Catalogue for NoCatalogue<'_> {
    fn default_model(&self) -> Option<&str> {
        self.default_model
    }
}

impl Plugin for Llm {
    const SCHEMA: &'static str = crate::describe::INSTANCE_SCHEMA;

    fn open(cx: Ctx<'static>, settings: &[u8]) -> Result<Self, Fail> {
        let settled = migrate::settle(settings)?;
        // What the conversion changed that the operator must know of (a renamed 1.5.5 pool) reaches
        // core's log under this instance.
        {
            let _bridge = crate::sdk::log::enter(cx, crate::describe::ERRORS);
            for line in &settled.report {
                crate::plane_warn!("{line}");
            }
        }
        Ok(Llm {
            settings: settled.settings,
            write_back: settled.write_back,
            cx,
            lanes: lane::LaneCache::default(),
        })
    }

    /// The canonical bag, when `open` converted an older one (core writes it back).
    fn settled(&self, out: &mut Settled<'_, '_>) -> Result<(), Full> {
        match &self.write_back {
            Some(bag) => out.config(bag),
            None => Ok(()),
        }
    }

    /// DRY_RUN: the bag reads (current or older). No endpoint: every dial is core's (its members).
    fn check_settled(
        _cx: Ctx<'static>,
        settings: &[u8],
        out: &mut Settled<'_, '_>,
    ) -> Result<(), Full> {
        let converted = migrate::settle(settings).map_err(|_| Full)?;
        match converted.write_back {
            Some(bag) => out.config(&bag),
            None => Ok(()),
        }
    }

    fn check(_cx: Ctx<'static>, settings: &[u8], _ends: &mut Endpoints<'_>) -> Result<(), Fail> {
        migrate::settle(settings).map(|_| ())
    }

    /// D295: the boot lines this bag means (models, exhaustion policies, the summary and the pools), over the
    /// lanes core holds. Core ran `check` over this same bag first; a bag that does not settle narrates nothing.
    fn narrate(
        _cx: Ctx<'_>,
        settings: &[u8],
        lanes: Lanes<'_>,
        lines: &mut BootLines<'_>,
    ) -> Result<(), Full> {
        match migrate::settle(settings) {
            Ok(settled) => crate::narrate::narrate(&settled.settings.pools, lanes, lines),
            Err(_) => Ok(()),
        }
    }

    fn describe(d: &mut Describe<'_>) {
        describe::describe(d);
    }
}

impl Plane for Llm {
    type Session = Session;

    fn request(
        &self,
        cx: Ctx<'_>,
        req: &Req<'_>,
        body: Body<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<Session, Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        self.request_in(cx, req, body, out)
    }

    fn upstream(
        &self,
        cx: Ctx<'_>,
        s: &mut Session,
        target: &Target<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        self.upstream_in(cx, s, target, out)
    }

    fn piece(
        &self,
        cx: Ctx<'_>,
        s: &mut Session,
        piece: busbar_plugin_sdk::typed::plane::Piece<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let (from, exchange, flags, bytes) = (piece.from, piece.exchange, piece.flags, piece.bytes);
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        if matches!(s.kind, Kind::Pools) && from == plane::FROM_CORE && flags & plane::P_SET != 0 {
            s.kind = Kind::Local;
            let view = self.settings.pools.pools_view_answered(bytes);
            admin_json(&view, out)?;
            out.finish_closed()?;
            return Ok(());
        }
        if matches!(s.kind, Kind::FastOpenAi(_)) && exchange == 0 {
            return self.fast_openai_piece(cx, s, piece, out);
        }
        match &mut s.kind {
            Kind::Relay(relay) if exchange == 0 => self.relay_piece(cx, relay, piece, out),
            Kind::Native(native) => {
                native.piece(cx, &self.settings, from, exchange, flags, bytes, out)
            }
            Kind::Probe(probe) if from == plane::FROM_UPSTREAM && flags & plane::P_HEAD != 0 => {
                let (head_bytes, _) = piece.head_and_body().ok_or_else(|| {
                    Fail::failed_because(
                        busbar_plugin_sdk::fail::failed::F_PROTOCOL,
                        "malformed coalesced upstream head",
                    )
                })?;
                probe.status = head_status_of(head_bytes)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn end(&self, cx: Ctx<'_>, mut s: Session, out: &mut Out<'_, '_>) -> Result<(), Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        match &mut s.kind {
            Kind::FastOpenAi(fast) => {
                if fast.bills {
                    if let Some(tokens) = fast.final_usage {
                        emit_fast_usage_ledger(out, tokens, fast.fee)?;
                    } else if fast.fee {
                        out.ledger(FEE_CLASS, ledger::MICROS)?;
                    }
                }
                Ok(())
            }
            Kind::Relay(relay) => {
                let rows = final_usage_rows_inline(relay.units.as_ref(), &relay.reported_classes);
                let rows = with_prior(&relay.prior, rows);
                put_usage_rows(out, rows.as_slice(), relay.fee)?;
                Ok(())
            }
            Kind::Native(_) => {
                if let Kind::Native(native) = std::mem::replace(&mut s.kind, Kind::Local) {
                    return native.end(cx, out);
                }
                Ok(())
            }
            Kind::Probe(probe) => {
                out.fact(
                    plane::F_PROBE_OK,
                    u64::from((200..300).contains(&probe.status)),
                )?;
                Ok(())
            }
            Kind::Local | Kind::Pools => Ok(()),
        }
    }

    /// A request-stage hook's REWRITE (CONVERSATION JSON), applied to the request in its own dialect; every
    /// later attempt is written from the rewritten request. A rewrite with nowhere to go in this
    /// operation's body is REFUSED R_INVALID, and core keeps the original.
    fn rewrite(
        &self,
        _cx: Ctx<'_>,
        s: &mut Session,
        conversation: &[u8],
        _out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        if matches!(s.kind, Kind::FastOpenAi(_)) {
            let _ = promote_fast_openai(s);
        }
        let Kind::Relay(relay) = &mut s.kind else {
            return Err(Fail::refused_because(
                refused::R_INVALID,
                "this request takes no rewrite",
            ));
        };
        match project::apply_rewrite_keeping(&mut relay.arrived, conversation) {
            Some(_) => {
                relay.rewrote = true;
                Ok(())
            }
            None => Err(Fail::refused_because(
                refused::R_INVALID,
                "the rewrite does not fit this request's body",
            )),
        }
    }

    /// A core decision in the caller's dialect (derived from the route, path and head): a REFUSAL, or the
    /// model listing of a catalog route over the names core shows the caller.
    fn render(
        &self,
        cx: Ctx<'_>,
        req: &Req<'_>,
        what: u32,
        arg: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        let host = PlaneHost::new(cx);
        with_req_fields(req, |fields| match what {
            plane::RENDER_REFUSAL => {
                let refusal = refusal_of(arg)?;
                // The head and path first (a caller's SigV4 head reads as Bedrock anywhere), then
                // the dialect the route itself states its refusals in, then the residual default.
                let envelope = arrive::detect(req.path(), fields)
                    .or_else(|| crate::codec::registry::refusal_protocol(req.route()))
                    .unwrap_or_else(|| envelope_for(req.path()));
                let rendered = self
                    .openai_model_refusal(req, envelope, fields, arg, &refusal)
                    .unwrap_or_else(|| {
                        refuse::core_refusal(
                            &host,
                            envelope,
                            refusal.code,
                            refusal.status,
                            refusal.text,
                            0,
                        )
                    });
                put_rendered(out, &rendered)?;
                Ok(())
            }
            plane::RENDER_CATALOG => {
                let selected = crate::discovery::selected(req.path(), req.query(), fields);
                if let Err(message) = selected {
                    let envelope = catalog::dialect(req.path(), fields)
                        .map_or(crate::codec::registry::CATALOG_DEFAULT, |dialect| {
                            dialect.name
                        });
                    let rendered = refuse::render(
                        &host,
                        envelope,
                        400,
                        crate::codec::protocol::KIND_INVALID_REQUEST,
                        message,
                        0,
                    );
                    put_rendered(out, &rendered)?;
                    return Ok(());
                }
                let mut names = Vec::new();
                for answer in Answers::new(arg) {
                    // One CAT_MEMBER per granted member (the retired CAT_MODEL is not read).
                    if let Answer::CatMember(name) = answer? {
                        names.push(name.to_owned());
                    }
                }
                if selected == Ok(true) {
                    let rendered = match self.settings.discovery.codex.render(&names) {
                        Ok(body) => Rendered {
                            status: 200,
                            fields: vec![
                                ("content-type".to_owned(), b"application/json".to_vec()),
                                ("cache-control".to_owned(), b"private, no-store".to_vec()),
                            ],
                            body,
                        },
                        Err(message) => refuse::render(
                            &host,
                            crate::codec::registry::CATALOG_DEFAULT,
                            500,
                            crate::codec::protocol::KIND_API_ERROR,
                            message,
                            0,
                        ),
                    };
                    put_rendered(out, &rendered)?;
                    return Ok(());
                }
                let listing = catalog::render_listing(&host, req.path(), fields, &names);
                put_rendered(out, &listing)?;
                Ok(())
            }
            _ => Err(Fail::unsupported()),
        })
    }

    /// A health probe of one member: the dialect's minimal request for the member's wire model; `end`
    /// states whether it answered with a success.
    fn probe(
        &self,
        cx: Ctx<'_>,
        target: &Target<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<Session, Fail> {
        let _bridge = crate::sdk::log::enter(self.cx, crate::describe::ERRORS);
        let view = target_view(target);
        let lane = self
            .lanes
            .get_or_build(&view, "", view.member)
            .map_err(|why| Fail::refused_because(refused::R_UNSUPPORTED, why.0))?;
        let request = probe::request(&PlaneHost::new(cx), &lane).ok_or_else(|| {
            Fail::refused_because(
                refused::R_UNSUPPORTED,
                "this member's path cannot be probed",
            )
        })?;
        out.method(request.verb)?;
        out.path(&request.target)?;
        for (name, value) in &request.fields {
            out.pair(name, value)?;
        }
        out.up_body(&request.body)?;
        Ok(Session {
            kind: Kind::Probe(Box::new(ProbeState { status: 0 })),
        })
    }
}

/// The `Target` as the lane reader takes it.
fn target_view<'a>(target: &Target<'a>) -> TargetView<'a> {
    TargetView {
        protocol: target.protocol(),
        member: target.member(),
        base_path: target.base_path(),
        upstream: target.upstream(),
        provider: target.provider(),
        params: Params::read(target.params()),
    }
}

/// A host-provided `CandidateTarget` as the lane reader takes it.
fn candidate_target_view<'a>(cand: &plane::CandidateTarget<'a>) -> TargetView<'a> {
    TargetView {
        protocol: cand.protocol,
        member: cand.member,
        base_path: cand.base_path,
        upstream: cand.upstream,
        provider: cand.provider,
        params: Params::read(cand.params()),
    }
}

impl Llm {
    /// Admission refusals arrive without a session. Core lends the original request as a BODY record.
    fn openai_model_refusal(
        &self,
        req: &Req<'_>,
        envelope: &str,
        fields: crate::codec::protocol::HeadFields<'_>,
        arg: &[u8],
        refusal: &Refusal<'_>,
    ) -> Option<Rendered> {
        if refusal.code != refused::R_NOT_FOUND
            || refusal.status != 404
            || !refuse::uses_openai_model_error(envelope)
            || req.method() != "POST"
        {
            return None;
        }
        let body = Answers::new(arg).find_map(|answer| match answer {
            Ok(Answer::Body(body)) => Some(body),
            _ => None,
        })?;
        let model = arrive::request_body_model(
            envelope,
            req.path(),
            fields,
            body,
            self.settings.default_models.for_route(req.route()),
        )?;
        Some(refuse::openai_model_error(&model))
    }

    fn request_in(
        &self,
        cx: Ctx<'_>,
        req: &Req<'_>,
        lent: Body<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<Session, Fail> {
        let host = PlaneHost::new(cx);
        let body = lent.get();
        match req.route() {
            id::WEBHOOK => self.webhook(&host, req, body, out),
            id::ADMIN_POOLS | id::ADMIN_MODELS => self.admin_view(req.route(), out),
            id::INTERACTIONS | id::INTERACTION | id::RECOVERY => {
                native::request(cx, &self.settings, req, lent, out).map(|native| Session {
                    kind: Kind::Native(Box::new(native)),
                })
            }
            id::CATALOG | id::CATALOG_BETA | id::MODEL => Err(Fail::refused_because(
                refused::R_NOT_FOUND,
                "a model listing is answered by core",
            )),
            _ => {
                if let Some(res) = self.try_fast_openai_request(cx, req, &lent, body, out) {
                    return res;
                }
                // SR5c: core lent the body past the call: keep that memory, not a copy.
                let kept = lent.hold().map(bytes::Bytes::from_owner);
                self.arrival(cx, &host, req, body, kept, out)
            }
        }
    }

    /// Single-pass zero-relay passthrough for canonical same-dialect OpenAI Chat requests
    /// (`POST /v1/chat/completions`, no query, no hook/affinity/output flags, matching candidate
    /// target with no alias/options/statics/cache-partition requirements). Returns `None` to fall
    /// through to the full `arrival` path with zero records emitted.
    fn try_fast_openai_request(
        &self,
        cx: Ctx<'_>,
        req: &Req<'_>,
        lent: &Body<'_>,
        body: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Option<Result<Session, Fail>> {
        use crate::codec::registry::PROTO_OPENAI;
        if req.method() != "POST"
            || req.path() != "/v1/chat/completions"
            || !req.query().is_empty()
            || req.flags() & (plane::RQ_PROJECT | plane::RQ_AFFINITY | plane::RQ_OUTPUT) != 0
        {
            return None;
        }
        let cand = req.candidate_target()?;
        if cand.attempt != 1 || (!cand.protocol.is_empty() && cand.protocol != PROTO_OPENAI) {
            return None;
        }

        // Single pass over caller headers: mirror `arrive::detect` higher-priority checks, extract
        // first `content-type`, and check whether any non-governed header beyond default JSON
        // `content-type` must be forwarded and retained in `SecureVec` custody.
        let mut saw_auth = false;
        let mut saw_ct = false;
        let mut ct_cow: Cow<'static, str> = Cow::Borrowed("");
        let mut has_extra_headers = false;
        for (name, value) in req.headers() {
            let valid_text = value
                .iter()
                .all(|&b| (b >= 0x20 && b != 0x7f) || b == b'\t');
            if valid_text {
                if !saw_auth && name.eq_ignore_ascii_case("authorization") {
                    saw_auth = true;
                    if value.is_ascii() && value.starts_with(b"AWS4-HMAC-SHA256") {
                        return None;
                    }
                } else if name.eq_ignore_ascii_case("anthropic-version")
                    || name.eq_ignore_ascii_case("anthropic-beta")
                    || name.eq_ignore_ascii_case("x-goog-api-key")
                    || name.eq_ignore_ascii_case("x-api-key")
                {
                    return None;
                }
            }
            if !saw_ct && name.eq_ignore_ascii_case("content-type") {
                if !valid_text {
                    return None;
                }
                saw_ct = true;
                let ct_text = std::str::from_utf8(value).ok()?;
                if !arrive::json_or_unspecified(crate::codec::ir::media_type_essence(ct_text)) {
                    return None;
                }
                ct_cow = arrive::intern_content_type(ct_text);
            }
            if !attempt::governed(name)
                && !name.eq_ignore_ascii_case("accept")
                && !(name.eq_ignore_ascii_case("content-type") && value == b"application/json")
            {
                has_extra_headers = true;
            }
        }

        // Single pass over body: validates UTF-8 + RFC 8259 + MAX_JSON_DEPTH + L17-04 unique keys
        // + prompt-cache keys + router shims + plain model + non-streaming intent.
        let scanned = crate::codec::wire::scan::validate_openai_request_fast(body)?;
        if !scanned.object
            || !scanned.unique_keys
            || !scanned.non_streaming
            || scanned.may_have_router_shim
            || scanned.may_carry_cache_controls
        {
            return None;
        }
        let (ms, me) = scanned.plain_model?;
        let model = std::str::from_utf8(body.get(ms..me)?).ok()?;
        if model != cand.member && model != cand.upstream && !self.settings.pools.has_pool(model) {
            return None;
        }

        let view = candidate_target_view(&cand);
        let lane = self.lanes.get_or_build(&view, PROTO_OPENAI, model).ok()?;
        if lane.dialect != PROTO_OPENAI
            || lane.invoke
            || lane.path.is_some()
            || lane.path_base.is_some()
            || lane.caps.requires_cache_partitions()
            || !lane.options.is_empty()
            || !lane.statics.is_empty()
            || lane.wire_model() != model
        {
            return None;
        }

        if let Err(err) = emit_fast_openai_request_out(out, req, model, has_extra_headers) {
            return Some(Err(err));
        }

        let caller = if has_extra_headers {
            Some(Box::new(Caller::of_forwarded(req)))
        } else {
            None
        };
        let held_body = lent
            .hold()
            .map(bytes::Bytes::from_owner)
            .unwrap_or_else(|| arrive::copied(body));
        let translate_cap = self
            .settings
            .request_body_max_bytes
            .unwrap_or(crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT);
        let started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
        Some(Ok(Session {
            kind: Kind::FastOpenAi(FastOpenAi {
                lane,
                body: held_body,
                model_span: (ms, me),
                content_type: ct_cow,
                caller,
                translate_cap,
                started,
                caller_owned: target_caller_owned(cand.flags),
                bills: route_bills(req.route()),
                responded: false,
                ended: false,
                fee: false,
                final_usage: None,
            }),
        }))
    }

    /// Single-pass zero-relay response path for [`Kind::FastOpenAi`]: emits `RESPOND`, filtered
    /// headers, `CL_BODY_UNCHANGED`, inline ledger rows, `END`, and `FINISH_CLOSED` directly
    /// without constructing `Reply`, `CompactHead`, `Piece`, or `Units`. Any non-2xx, streaming,
    /// multi-chunk, error, or edge-case response lazily promotes to `Kind::Relay`.
    fn fast_openai_piece(
        &self,
        cx: Ctx<'_>,
        s: &mut Session,
        piece: busbar_plugin_sdk::typed::plane::Piece<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        const COALESCED_OK: u32 = plane::P_HEAD | plane::P_BODY | plane::P_END;

        if let Kind::FastOpenAi(fast) = &mut s.kind {
            if fast.ended {
                return Ok(());
            }
            if piece.from == plane::FROM_UPSTREAM && piece.flags == COALESCED_OK {
                let (head_bytes, body_bytes) = piece.head_and_body().ok_or_else(|| {
                    Fail::failed_because(
                        busbar_plugin_sdk::fail::failed::F_PROTOCOL,
                        "malformed coalesced upstream head",
                    )
                })?;
                if body_bytes.len() <= fast.translate_cap {
                    let mut status = 0u16;
                    let mut ct: Option<&[u8]> = None;
                    for answer in Answers::new(head_bytes) {
                        match answer? {
                            Answer::HeadStatus(code) => {
                                status = u16::try_from(code).unwrap_or(0);
                            }
                            Answer::Pair(name, value)
                                if ct.is_none() && name.eq_ignore_ascii_case("content-type") =>
                            {
                                ct = Some(value);
                            }
                            _ => {}
                        }
                    }
                    let far_is_stream = ct
                        .and_then(crate::exchange::reply::wire::head_text)
                        .is_some_and(crate::exchange::reply::wire::is_stream_content_type);
                    if (200..300).contains(&status) && !far_is_stream {
                        let (failed, tapped, refused) =
                            crate::codec::registry::inspect_openai_response_fast(body_bytes);
                        if !failed && !refused {
                            if let Ok(Some(crate::codec::chat_handle::FastUsage::Fast(tokens))) =
                                tapped
                            {
                                let tokens_fit = tokens
                                    .input
                                    .is_none_or(|n| ledger::whole(n).is_some())
                                    && tokens.output.is_none_or(|n| ledger::whole(n).is_some())
                                    && tokens.cache_read.is_none_or(|n| ledger::whole(n).is_some());
                                if !tokens.is_empty() && tokens_fit {
                                    emit_fast_openai_piece_out(
                                        out, status, ct, head_bytes, body_bytes, tokens, fast.bills,
                                    )?;
                                    fast.responded = true;
                                    fast.ended = true;
                                    fast.body = bytes::Bytes::new();
                                    if fast.bills {
                                        fast.final_usage = Some(tokens);
                                        fast.fee = true;
                                    }
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(relay) = promote_fast_openai(s) {
            return self.relay_piece(cx, relay, piece, out);
        }
        Ok(())
    }

    /// Whether a host-provided single-ask candidate target plausibly matches `arrived` for
    /// speculative inline upstream formatting inside `Plane::request`.
    fn candidate_matches(&self, arrived: &Arrived, cand: &plane::CandidateTarget<'_>) -> bool {
        cand.attempt == 1
            && (arrived.model.is_empty()
                || arrived.model == cand.member
                || arrived.model == cand.upstream
                || self.settings.pools.has_pool(&arrived.model))
    }

    /// A dialect arrival: FORWARD with its wants (plus speculative inline upstream records when a
    /// matching single-ask candidate target is present), or the plane's own refusal in the caller's
    /// envelope.
    fn arrival(
        &self,
        cx: Ctx<'_>,
        host: &PlaneHost<'_>,
        req: &Req<'_>,
        body: &[u8],
        kept: Option<bytes::Bytes>,
        out: &mut Out<'_, '_>,
    ) -> Result<Session, Fail> {
        let target = target_of(req);
        let arrival = with_req_fields(req, |fields| {
            let door = NoCatalogue {
                default_model: self.settings.default_models.for_route(req.route()),
            };
            match kept {
                Some(kept) => arrive::arrive_kept(req.method(), &target, fields, kept, &door),
                None => arrive::arrive(req.method(), &target, fields, body, &door),
            }
        });
        let arrived = match arrival {
            Ok(arrived) => arrived,
            Err(declined) => {
                put_rendered(out, &refuse::declined(host, &declined))?;
                out.finish_closed()?;
                return Ok(Session { kind: Kind::Local });
            }
        };
        let caller = Caller::of(req);
        let handler = handler_of(&arrived);
        let intent = handler
            .map(|h| stream_intent_arrived(h, &arrived))
            .unwrap_or_default();
        let flags = if intent.wants_stream {
            plane::FWD_STREAM
        } else {
            0
        };
        out.forward(flags)?;
        if !arrived.model.is_empty() {
            out.fact_text(plane::W_MEMBER, &arrived.model)?;
        }
        // The ad-hoc route's provider word, stated as the walk's provider constraint (W_PROVIDER, plane revision
        // 3; 2A-sec RULING S-LLM-PROVIDER-MISMATCH): core walks only the members that provider serves and refuses
        // a provider none of them is served by before any dial. This plane judges no word.
        if let Some(provider) = &arrived.adhoc_provider {
            out.fact_text(plane::W_PROVIDER, provider)?;
        }
        out.fact_text(crate::describe::FACT_INGRESS, arrived.dialect)?;
        out.fact_text(crate::describe::FACT_OP, arrived.operation.name())?;
        if intent.wants_stream {
            out.fact(plane::W_STREAM, 1)?;
        }
        if req.flags() & plane::RQ_AFFINITY != 0 {
            let key = handler.and_then(|h| match h.affinity_member() {
                Some(member) => {
                    use crate::codec::wire::Json as _;
                    arrived
                        .top_member(member)
                        .and_then(|s| s.text())
                        .filter(|s| !s.is_empty())
                }
                None => arrived
                    .intent_view()
                    .and_then(|body| h.body_affinity_key(body)),
            });
            if let Some(key) = key.filter(|key| !key.is_empty() && key.len() <= 256) {
                out.fact_text(plane::W_STICKY, &key)?;
            }
        }
        if req.flags() & plane::RQ_PROJECT != 0 {
            let view = project::Shown(project::project(&arrived));
            put_projection(out, &arrived.model, &view.0)?;
        }
        let mut relay = take_relay(
            arrived,
            caller,
            intent,
            route_bills(req.route()),
            req.flags() & plane::RQ_OUTPUT != 0,
        );
        if req.flags() & plane::RQ_PROJECT == 0 {
            if let Some(cand) = req.candidate_target() {
                if self.candidate_matches(&relay.arrived, &cand) {
                    let view = candidate_target_view(&cand);
                    self.write_upstream_for_view(
                        cx, host, &mut relay, &view, cand.flags, true, out,
                    )?;
                }
            }
        }
        Ok(Session {
            kind: Kind::Relay(relay),
        })
    }

    /// An admin view of the plane's own block (ROUTE_ADMIN, ARCH D4): core ran its admin chain; the plane
    /// answers the pools or the models of its `pools:` block as JSON. The pools view first asks core how
    /// each pool is doing now (one MEMBER_SET_HEALTH per pool) and answers on core's P_SET piece.
    fn admin_view(&self, route: u32, out: &mut Out<'_, '_>) -> Result<Session, Fail> {
        let view = if route == id::ADMIN_POOLS {
            if self.settings.pools.state_pool_health(out)? > 0 {
                return Ok(Session { kind: Kind::Pools });
            }
            self.settings.pools.pools_view()
        } else {
            self.settings.pools.models_view()
        };
        admin_json(&view, out)?;
        out.finish_closed()?;
        Ok(Session { kind: Kind::Local })
    }

    /// The OpenAI Responses webhook receiver: core verified the sender (PlaneReq.auth CALLER_SIGNED: the
    /// route's bound auth instance checked the Standard Webhooks signature over the exact body and claimed
    /// the webhook-id against replay); the plane acknowledges a delivery that reads, refuses one that
    /// does not, refuses with the one 401 any delivery core did not admit as a signed sender, and serves
    /// nothing when the instance's `webhooks` section did not switch the receiver on.
    fn webhook(
        &self,
        host: &PlaneHost<'_>,
        req: &Req<'_>,
        body: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<Session, Fail> {
        use crate::codec::registry::WEBHOOK_DIALECT;
        let rendered = if !self.settings.webhooks.enabled()
            || !webhook::is_receiver(req.method(), req.path())
        {
            refuse::render(
                host,
                WEBHOOK_DIALECT,
                404,
                crate::codec::protocol::KIND_NOT_FOUND,
                "no webhook receiver is served here",
                0,
            )
        } else if !webhook_sender_admitted(req.auth()) {
            refuse::render(
                host,
                WEBHOOK_DIALECT,
                401,
                crate::codec::protocol::KIND_AUTHENTICATION,
                webhook::UNVERIFIED,
                0,
            )
        } else {
            match webhook::read_event(body) {
                Ok(event) => {
                    let mut ack = Vec::new();
                    webhook::ack(&event, &mut ack);
                    Rendered {
                        status: 200,
                        fields: vec![(
                            "content-type".to_owned(),
                            crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
                        )],
                        body: ack,
                    }
                }
                Err(message) => refuse::declined(
                    host,
                    &arrive::Declined {
                        why: arrive::Decline::WebhookBody,
                        status: 400,
                        envelope: WEBHOOK_DIALECT,
                        kind: crate::codec::protocol::KIND_INVALID_REQUEST,
                        message: Cow::Borrowed(message),
                        entry: None,
                    },
                ),
            }
        };
        put_rendered(out, &rendered)?;
        out.finish_closed()?;
        Ok(Session { kind: Kind::Local })
    }

    fn upstream_in(
        &self,
        cx: Ctx<'_>,
        s: &mut Session,
        target: &Target<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let host = PlaneHost::new(cx);
        if matches!(s.kind, Kind::FastOpenAi(_)) {
            let _ = promote_fast_openai(s);
        }
        let relay = match &mut s.kind {
            Kind::Relay(relay) => relay,
            Kind::Native(native) => return native.upstream(cx, &self.settings, target, out),
            _ => return decline(out, plane::FC_PROTOCOL, "the request has no upstream"),
        };
        if relay.ended {
            // The caller left between attempts and the unit is settled ([`client_gone`]): a member dialled
            // now would be paid for work no one reads and nothing states.
            return decline(out, plane::FC_CLIENT, "the client's answer has ended");
        }
        let view = target_view(target);
        self.write_upstream_for_view(cx, &host, relay, &view, target.flags(), false, out)
    }

    /// Build and emit exchange 0 upstream records for `view`.
    /// When `inline` is true (speculative formatting inside `Plane::request`), any unservable lane
    /// or refusal omits all upstream records without mutating `relay` attempt state or emitting
    /// `ATTEMPT(ATT_DECLINE)`, so core falls back cleanly to `Plane::upstream`.
    #[allow(clippy::too_many_arguments)]
    fn write_upstream_for_view(
        &self,
        cx: Ctx<'_>,
        host: &PlaneHost<'_>,
        relay: &mut Relay,
        view: &TargetView<'_>,
        target_flags: u32,
        inline: bool,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let lane = match self
            .lanes
            .get_or_build(view, relay.arrived.dialect, &relay.arrived.model)
        {
            Ok(lane) => lane,
            Err(why) => {
                if inline {
                    return Ok(());
                }
                return decline(out, plane::FC_PROTOCOL, &why.0);
            }
        };
        // An ad-hoc route's provider word is not judged here: `lane.provider` is core's
        // `Target.upstream`, the walked member's name (the model's own member), never its provider
        // entry, so no comparison with the path's word can be made by this plane.
        if !inline {
            // An attempt core gave up on without its own end keeps what it had already published. An
            // inline build is the request's first: nothing came before it.
            relay.carry_attempt();
        }
        let translate_cap = self
            .settings
            .request_body_max_bytes
            .unwrap_or(crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT);
        let requires_unique_json = crate::codec::registry::requires_unique_json(lane.dialect);
        let arrived_ptr = relay.arrived.body.as_ptr();
        let arrived_len = relay.arrived.body.len();
        let arrived_has_path_model = relay.arrived.path_model.is_some();
        let arrived_unique = requires_unique_json && relay.arrived.unique_json();
        let built = match attempt::build_for_lane(
            host,
            &mut relay.arrived,
            relay.intent,
            &lane,
            lane.reasoning,
            self.settings.default_max_tokens,
            self.settings.reasoning_budgets,
            translate_cap,
        ) {
            Ok(built) => built,
            Err(refusal) => {
                if inline {
                    return Ok(());
                }
                relay.caller_owned = target_caller_owned(target_flags);
                relay.reply = None;
                relay.far_status = 0;
                relay.retry_after_s = 0;
                relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
                relay.lane = Some(Arc::clone(&lane));
                relay.translate_cap = translate_cap;
                return self.declined_attempt(host, relay, &refusal, out);
            }
        };
        if lane.invoke {
            let request = match relay
                .caller
                .with_fields(|fields| built.into_far_request(&lane, fields))
            {
                Ok(request) => request,
                Err(refusal) => {
                    if inline {
                        return Ok(());
                    }
                    relay.caller_owned = target_caller_owned(target_flags);
                    relay.reply = None;
                    relay.far_status = 0;
                    relay.retry_after_s = 0;
                    relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
                    relay.lane = Some(Arc::clone(&lane));
                    relay.translate_cap = translate_cap;
                    return self.declined_attempt(host, relay, &refusal, out);
                }
            };
            if requires_unique_json
                && crate::codec::json::validate_unique_json(&request.body).is_err()
            {
                if inline {
                    return Ok(());
                }
                relay.caller_owned = target_caller_owned(target_flags);
                relay.reply = None;
                relay.far_status = 0;
                relay.retry_after_s = 0;
                relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
                relay.lane = Some(Arc::clone(&lane));
                relay.translate_cap = translate_cap;
                let refusal = attempt::Answer {
                    status: 400,
                    envelope: relay.arrived.dialect,
                    kind: crate::codec::protocol::KIND_INVALID_REQUEST,
                    message: "ambiguous or malformed request JSON".into(),
                    audit: Some("ambiguous or malformed request JSON".into()),
                };
                return self.declined_attempt(host, relay, &refusal, out);
            }
            relay.caller_owned = target_caller_owned(target_flags);
            relay.reply = None;
            relay.far_status = 0;
            relay.retry_after_s = 0;
            relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
            relay.lane = Some(Arc::clone(&lane));
            relay.translate_cap = translate_cap;
            out.method(request.verb)?;
            out.path(&request.target)?;
            for (name, value) in &request.fields {
                out.pair(name, value)?;
            }
            out.up_body(&request.body)?;
            relay.dropped_controls = request.dropped_controls;
            relay.dialed = true;
            return Ok(());
        }
        let body_matches_arrived =
            built.body.as_ptr() == arrived_ptr && built.body.len() == arrived_len;
        if requires_unique_json {
            let body_unique = built.unique_verified
                || if body_matches_arrived {
                    arrived_unique
                } else {
                    crate::codec::json::validate_unique_json(&built.body).is_ok()
                };
            if !body_unique {
                drop(built);
                if inline {
                    return Ok(());
                }
                relay.caller_owned = target_caller_owned(target_flags);
                relay.reply = None;
                relay.far_status = 0;
                relay.retry_after_s = 0;
                relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
                relay.lane = Some(Arc::clone(&lane));
                relay.translate_cap = translate_cap;
                let refusal = attempt::Answer {
                    status: 400,
                    envelope: relay.arrived.dialect,
                    kind: crate::codec::protocol::KIND_INVALID_REQUEST,
                    message: "ambiguous or malformed request JSON".into(),
                    audit: Some("ambiguous or malformed request JSON".into()),
                };
                return self.declined_attempt(host, relay, &refusal, out);
            }
        }
        relay.caller_owned = target_caller_owned(target_flags);
        relay.reply = None;
        relay.far_status = 0;
        relay.retry_after_s = 0;
        relay.started = Some(cx.services().mono_ns()).filter(|n| *n != 0);
        relay.lane = Some(Arc::clone(&lane));
        relay.translate_cap = translate_cap;
        out.method(built.verb)?;
        out.path(&built.target)?;
        relay.caller.with_fields(|fields| {
            built.emit_fields(&lane, fields, |name, value| out.pair(name, value))
        })?;
        // Emit UP_BODY_UNCHANGED only when the upstream body is byte-identical to the client's
        // original request body (never after Plane::rewrite or path-model splicing, and only
        // after unique-JSON validation above has passed).
        let body_unchanged_from_client =
            built.pristine && body_matches_arrived && !relay.rewrote && !arrived_has_path_model;
        if body_unchanged_from_client {
            out.up_body_unchanged()?;
        } else {
            out.up_body(&built.body)?;
        }
        relay.dropped_controls = built.dropped_controls;
        relay.dialed = true;
        Ok(())
    }

    /// An attempt the member's dialect cannot carry: declined, its refusal kept for the caller should core
    /// find no member that can (then written and audited, refused-unspent).
    fn declined_attempt(
        &self,
        host: &PlaneHost<'_>,
        relay: &mut Relay,
        refusal: &attempt::Answer,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let rendered = WipedAnswer(refuse::answered(host, refusal));
        let reason = refusal
            .audit
            .clone()
            .unwrap_or_else(|| refusal.message.clone());
        decline(out, plane::FC_CLIENT, &reason)?;
        relay.refused = Some((rendered, reason));
        Ok(())
    }

    /// One piece of exchange 0 of a forwarded request.
    fn relay_piece(
        &self,
        cx: Ctx<'_>,
        relay: &mut Relay,
        piece: busbar_plugin_sdk::typed::plane::Piece<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let host = PlaneHost::new(cx);
        match piece.from {
            plane::FROM_UPSTREAM => {
                if relay.ended {
                    return Ok(());
                }
                let flags = piece.flags;
                let (head_bytes, body_bytes) = if flags & plane::P_HEAD != 0 {
                    let (head, body) = piece.head_and_body().ok_or_else(|| {
                        Fail::failed_because(
                            busbar_plugin_sdk::fail::failed::F_PROTOCOL,
                            "malformed coalesced upstream head",
                        )
                    })?;
                    (Some(head), body)
                } else if flags & plane::P_BODY != 0 && flags & plane::P_ERROR == 0 {
                    (None, piece.bytes)
                } else {
                    (None, &[][..])
                };
                // The attempt's dropped controls are audited once, with its first piece.
                if !relay.dropped_controls.is_empty() {
                    let dialect = relay.lane().map_or("", |l| l.dialect);
                    for control in std::mem::take(&mut relay.dropped_controls) {
                        put_audit(
                            out,
                            plane::AUDIT_DEGRADED,
                            DROPPED_CONTROL,
                            &[&control, " on ", dialect],
                        )?;
                    }
                }
                // The cap and the lane come from the generation the attempt was written from, not the live settings.
                let Some(lane) = relay.lane.as_deref() else {
                    return decline(out, plane::FC_PROTOCOL, "the far end answered no attempt");
                };
                let translate_cap = relay.translate_cap;
                if let Some(head_bytes) = head_bytes {
                    let (meta, mut reply) = {
                        let ctx = ReplyCtx {
                            arrived: &relay.arrived,
                            lane,
                            intent: relay.intent,
                            caller_owned: relay.caller_owned,
                            translate_cap,
                        };
                        with_far_head(head_bytes, |meta, fields| {
                            Ok((meta, Reply::new(&host, &ctx, meta.status, fields)))
                        })?
                    };
                    // `Reply::new` may materialize the bridge tree once to latch request-echo fields
                    // (OpenAI Responses / caller streams); release and wipe it before streaming body
                    // chunks so the parsed request DOM never lives across the reply stream.
                    relay.arrived.release_tree();
                    relay.far_status = meta.status;
                    relay.retry_after_s = meta.retry_after(|| cx.services().now_s());
                    if relay.screens_output {
                        reply.keep_output();
                    }
                    relay.reply = Some(reply);
                }
                let body_flags = flags & !plane::P_HEAD;
                if body_flags & plane::P_BODY != 0 && body_flags & plane::P_ERROR == 0 {
                    let mut remaining = body_bytes;
                    let mut split_any = false;
                    while let Some(split) = relay.reply.as_ref().and_then(|reply| {
                        reply.gemini_padding_split(
                            remaining,
                            translate_cap,
                            body_flags & plane::P_END != 0,
                        )
                    }) {
                        split_any = true;
                        let (prefix, suffix) = remaining.split_at(split);
                        self.far_body_piece(
                            cx,
                            &host,
                            relay,
                            body_flags & !plane::P_END,
                            prefix,
                            &[],
                            out,
                        )?;
                        remaining = suffix;
                    }
                    let raw_body = if split_any { &[][..] } else { body_bytes };
                    return self
                        .far_body_piece(cx, &host, relay, body_flags, remaining, raw_body, out);
                }
                self.far_body_piece(cx, &host, relay, body_flags, &[], &[], out)
            }
            plane::FROM_CORE if piece.flags & plane::P_CLIENT_GONE != 0 => {
                client_gone(&host, relay, out)
            }
            plane::FROM_CORE if piece.flags & plane::P_EXHAUSTED != 0 => {
                exhausted(&host, relay, piece.bytes, out)
            }
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn far_body_piece(
        &self,
        cx: Ctx<'_>,
        host: &PlaneHost<'_>,
        relay: &mut Relay,
        flags: u32,
        body: &[u8],
        raw_body: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        if relay.ended {
            return Ok(());
        }
        let Some(lane) = relay.lane.as_deref() else {
            return decline(out, plane::FC_PROTOCOL, "the far end answered no attempt");
        };
        let translate_cap = relay.translate_cap;
        let ctx = ReplyCtx {
            arrived: &relay.arrived,
            lane,
            intent: relay.intent,
            caller_owned: relay.caller_owned,
            translate_cap,
        };
        let Some(reply) = relay.reply.as_mut() else {
            return Ok(());
        };
        let last = flags & plane::P_END != 0;
        let whole_end = reply.takes_time(last);
        // The one piece this call answers with. Its bytes are lent from core's own (`body`) whenever the reply
        // relays them unchanged, and are written to `out` from there (or skipped via CL_BODY_UNCHANGED): no copy
        // of a relayed chunk is kept.
        let (plane_head, piece) = if flags & plane::P_ERROR != 0 {
            // The far end failed after its head (the bytes are core's REFUSAL): the answer is cut.
            let mut cut = reply.cut(host, &ctx, true);
            if matches!(cut.fault, Some(Fault::Transient(_))) && relay.responded {
                // The caller's answer began: it reads its dialect's in-band failure bytes. A caller whose
                // document names no event a failed stream ends on is then cut: END (and the OUTPUT riding
                // it) is withheld, so core ends its transfer without an orderly end (UnexpectedEof,
                // listener_native_data.rs) and it never reads as a whole stream. write_piece still writes
                // the bytes and the usage.
                if failed_stream_is_cut(ctx.arrived, &cut) {
                    relay.ended = true;
                }
                cut.fault = None;
            }
            let head = cut
                .head
                .take()
                .map(crate::exchange::reply::PlaneHead::Owned);
            (head, cut)
        } else if flags & plane::P_BODY != 0 || last {
            let time = if whole_end {
                At {
                    now_s: cx.services().now_s(),
                    elapsed_ms: relay
                        .started
                        .map(|s| cx.services().mono_ns().saturating_sub(s) / 1_000_000),
                }
            } else {
                At::default()
            };
            reply.feed_for_plane(host, &ctx, body, last, time)
        } else {
            return Ok(());
        };
        let dialect = lane.dialect;
        let window = lane.context_max;
        let res = write_piece(
            relay, plane_head, piece, raw_body, last, dialect, window, out,
        );
        if last {
            relay.arrived.release_tree();
        }
        if res.is_ok() {
            relay.release_spent_request();
        }
        res
    }
}

/// Whether a stream the far end cut after the caller's answer began ends the caller's response cut, with no
/// END: the cut ended on the generic in-band failure bytes ([`MID_STREAM`]: no terminal error of the far end
/// was relayed before it), the caller's document names no event a failed stream ends on (OpenAI chat,
/// Gemini's SSE stream and JSON array, Bedrock, Cohere; the xdialect cases state `failed: {"cut": true}`),
/// and the cut wrote those bytes. A streamed far end re-framed into a Gemini array caller's array writes
/// them as a closing `google.rpc.Status` element and `]`, a whole array, so it too is cut. A native Gemini
/// array relayed as the far end sent it writes none (relay.rs `cut`): its body is left an unclosed array,
/// which already reads as no whole answer, and keeps END. An Anthropic caller reads its `error` event and a
/// Responses caller its `response.failed`, then END.
fn failed_stream_is_cut(arrived: &Arrived, cut: &Piece<'_>) -> bool {
    use crate::codec::proto_codec::{PROTO_ANTHROPIC, PROTO_RESPONSES};
    cut.fault == Some(Fault::Transient(MID_STREAM))
        && arrived.dialect != PROTO_ANTHROPIC
        && arrived.dialect != PROTO_RESPONSES
        && !cut.bytes.is_empty()
}

/// The attempt verdict a failed piece states for core's walk, or `None` when the piece is the caller's to
/// read now (a success, or a failure that is the caller's own, written with ATT_RELAY).
pub(crate) fn attempt_of(piece: &Piece<'_>) -> Option<(u32, u32)> {
    match (piece.verdict, piece.fault) {
        (Verdict::Retry | Verdict::Hard, Some(Fault::Judged { disposition, class })) => {
            let class = class.map_or_else(|| class_of_disposition(disposition), fc_of);
            Some(match disposition {
                Disposition::ClientFault => (plane::ATT_RELAY, class),
                Disposition::HardDown => (plane::ATT_HARD, class),
                Disposition::TransientUpstream | Disposition::ContextLength => {
                    (plane::ATT_RETRY, class)
                }
            })
        }
        // A success that failed after its head, before the client's response began: another member may
        // serve the request.
        (Verdict::Hard, Some(Fault::Transient(reason))) => Some((
            plane::ATT_RETRY,
            if reason == "untranslatable-2xx" {
                plane::FC_PROTOCOL
            } else {
                plane::FC_SERVER
            },
        )),
        // A request this plane cannot translate within its caps: the caller's to read.
        (Verdict::Hard, None) => Some((plane::ATT_RELAY, plane::FC_CLIENT)),
        _ => None,
    }
}

/// The `FC_*` class of a far end's status class.
fn fc_of(class: StatusClass) -> u32 {
    match class {
        StatusClass::RateLimit => plane::FC_RATE_LIMIT,
        StatusClass::Overloaded => plane::FC_OVERLOADED,
        StatusClass::ServerError | StatusClass::Network => plane::FC_SERVER,
        StatusClass::Timeout => plane::FC_TIMEOUT,
        StatusClass::Auth => plane::FC_AUTH,
        StatusClass::Billing => plane::FC_BILLING,
        StatusClass::ClientError => plane::FC_CLIENT,
        StatusClass::ContextLength => plane::FC_CONTEXT_LENGTH,
    }
}

/// The class of a judged failure that names none (the caller's own credential refused).
fn class_of_disposition(disposition: Disposition) -> u32 {
    match disposition {
        Disposition::ClientFault => plane::FC_CLIENT,
        Disposition::HardDown => plane::FC_AUTH,
        Disposition::TransientUpstream => plane::FC_SERVER,
        Disposition::ContextLength => plane::FC_CONTEXT_LENGTH,
    }
}

/// The need a size refusal raises for the later members of the walk (W_NEEDS, `context_max=<window + 1>`):
/// the far end refused the request as too large for its context window, so only a member whose window is
/// larger may serve it, and core's capacity rule skips every member whose `context_max` is not. The
/// refusal itself stays FC_CONTEXT_LENGTH (not the member's fault, never benched). `None` for any other
/// verdict or class, for an answer the caller reads (ATT_RELAY), and for a member that states no window
/// (`window`, the `context_max` core forwards as a member param): then nothing is raised.
pub(crate) fn size_need(verdict: u32, class: u32, window: Option<usize>) -> Option<String> {
    if class != plane::FC_CONTEXT_LENGTH || !matches!(verdict, plane::ATT_RETRY | plane::ATT_HARD) {
        return None;
    }
    let larger = u64::try_from(window?).ok()?.checked_add(1)?;
    Some(format!("{}={larger}", describe::CONTEXT_MAX))
}

/// The reason a judged failure states to the operator (the far-end fault reading, carried to core's
/// breaker record): an exhausted account, a refused own credential, or another hard-down.
fn fault_reason(fault: Option<&Fault>, status: u16) -> String {
    match fault {
        Some(Fault::Judged {
            disposition: Disposition::HardDown,
            class,
        }) => match class {
            Some(StatusClass::Billing) => "billing / insufficient balance".to_owned(),
            Some(StatusClass::Auth) => format!("auth rejected (HTTP {status})"),
            _ => format!("request rejected (HTTP {status})"),
        },
        Some(Fault::Judged { class, .. }) => format!(
            "upstream failed (HTTP {status}, {})",
            class.map_or("unclassified", StatusClass::token)
        ),
        Some(Fault::Transient(reason)) => {
            format!("upstream answer failed after its head ({reason})")
        }
        None => format!("upstream answer not deliverable (HTTP {status})"),
    }
}

/// Write one reply piece: a failure before the client's response is classified for core's walk (and kept
/// for the caller should the walk end on it), a size refusal raising a larger `window` for the later members
/// ([`size_need`]) and its reported usage stated with it ([`settle_attempt`]); everything else reaches the
/// client.
#[allow(clippy::too_many_arguments)]
fn write_piece(
    relay: &mut Relay,
    plane_head: Option<crate::exchange::reply::PlaneHead>,
    mut piece: Piece<'_>,
    raw_body: &[u8],
    last: bool,
    dialect: &'static str,
    window: Option<usize>,
    out: &mut Out<'_, '_>,
) -> Result<(), Fail> {
    let mut carried = Carried(std::mem::take(&mut piece.bytes));
    // A finished generation the caller cannot read (past the translation cap, or untranslatable) states
    // no units on its piece; what it owes is stated on the unit from here.
    let owed = relay.reply.as_mut().and_then(Reply::take_owed);
    let is_owed = owed.is_some();
    if let Some(owed) = owed {
        piece.units = owed.units;
        piece.unread = owed.unread;
    }
    for refusal in &piece.units.refused_counts {
        crate::plane_warn!(%refusal, "exact usage ingress REFUSED; no floor substitutes for the count");
        put_audit(out, plane::AUDIT_REJECTED, COUNT_REFUSED, &[refusal])?;
    }
    if !relay.responded {
        if let Some((verdict, class)) = attempt_of(&piece) {
            let reason = fault_reason(piece.fault.as_ref(), relay.far_status);
            out.attempt(
                verdict,
                class,
                relay.retry_after_s,
                cut(&reason, REASON_MAX),
            )?;
            // A size refusal: the later members must have a larger window than this one (GENERIC-MEMBERS L4).
            if let Some(need) = size_need(verdict, class, window) {
                out.fact_text(plane::W_NEEDS, &need)?;
            }
            settle_attempt(relay, &piece, is_owed, dialect, out)?;
            let rendered = WipedAnswer(Rendered {
                status: plane_head.as_ref().map_or(502, |h| h.status()),
                fields: plane_head
                    .map(crate::exchange::reply::PlaneHead::into_fields)
                    .unwrap_or_default(),
                body: std::mem::take(&mut carried.0).into_owned(),
            });
            if verdict == plane::ATT_RELAY {
                put_rendered(out, &rendered)?;
                relay.responded = true;
                relay.ended = true;
                if last {
                    out.finish_closed()?;
                }
            } else {
                relay.failure = Some(rendered);
            }
            return Ok(());
        }
    }
    for path in &piece.dropped {
        put_audit(
            out,
            plane::AUDIT_DEGRADED,
            DROPPED_CONTROL,
            &[path, " from ", dialect],
        )?;
    }
    if piece.synthesized {
        put_audit(
            out,
            plane::AUDIT_APPLIED,
            STREAM_SYNTHESIZED,
            &[
                "stream synthesised from a non-stream upstream (",
                dialect,
                " answered whole)",
            ],
        )?;
    }
    let has_head = plane_head.is_some();
    if let Some(head) = &plane_head {
        if !relay.responded {
            put_respond_plane(out, head)?;
            relay.responded = true;
            relay.fee |= fee_incurred(relay.bills, head.status());
        }
    }
    // MONEY, INTERFACE-MOVE rows 11 + 20: a delivered, billed answer none of whose usage could be read
    // states no usage class (never an estimate or a floor; the request fee stays exactly as it is) and
    // one LEDGER_UNREAD record naming why (LU_TRUNCATED or LU_UNREADABLE), once per unit. An answer cut
    // before its final report (LU_TRUNCATED) states the mark also beside the rows it did read: those rows
    // stand as stated and the mark says the rest never came (designer 1A, l2).
    // A count refused for passing what a total holds is usage that exists and was not billed: it is stated
    // as LEDGER_UNREAD (the rows that fit stand), never dropped without the mark.
    let (piece_rows, overflow) = collect_usage_rows(&piece.units);
    let unread = piece
        .unread
        .or(overflow.then_some(Unread::Decode))
        .filter(|reason| {
            relay.bills
                && relay.fee
                && !relay.unread_stated
                && (*reason == Unread::Truncated
                    || overflow
                    || (piece_rows.is_empty()
                        && relay
                            .units
                            .as_ref()
                            .is_none_or(|units| !units_have_any_row(units))))
        });
    let mut after_body = None;
    if relay.bills && piece.usage_update == UsageUpdate::Refund {
        let (rows, _) = reconcile_usage_rows_inline(
            &mut relay.reported_classes,
            UsageRows::new(),
            piece.usage_update,
        );
        relay.units = None;
        // The refund is this attempt's own: what the earlier ones reported stands.
        put_usage_rows(out, with_prior(&relay.prior, rows).as_slice(), relay.fee)?;
    } else if relay.bills && !units_empty(&piece.units) {
        // The head also writes the fee row. Otherwise, an identical cumulative report is already
        // on file in core.
        if has_head || relay.units.as_ref() != Some(&piece.units) {
            let (rows, decreases) = reconcile_usage_rows_inline(
                &mut relay.reported_classes,
                piece_rows,
                piece.usage_update,
            );
            let rows = with_prior(&relay.prior, rows);
            // A client may cancel as soon as it sees this body. Publish the whole corrected
            // snapshot, including any withdrawals, before exposing the contradicting evidence.
            if decreases {
                put_usage_rows(out, rows.as_slice(), relay.fee)?;
            } else {
                after_body = Some(rows);
            }
            relay.units = Some(piece.units);
        }
    } else if relay.fee && has_head {
        let rows = relay
            .units
            .as_ref()
            .map(|units| collect_usage_rows(units).0)
            .unwrap_or_else(UsageRows::new);
        after_body = Some(with_prior(&relay.prior, rows));
    }
    if !carried.0.is_empty() && relay.responded {
        if !raw_body.is_empty()
            && carried.0.as_ptr() == raw_body.as_ptr()
            && carried.0.len() == raw_body.len()
        {
            out.body_unchanged()?;
        } else {
            out.body(&carried.0)?;
        }
    }
    if let Some(rows) = after_body {
        put_usage_rows(out, rows.as_slice(), relay.fee)?;
    }
    if let Some(unread) = unread {
        log_unread(dialect, unread.reason());
        out.ledger_unread(unread.wire_reason())?;
        relay.unread_stated = true;
    }
    if piece.done && relay.responded && !relay.ended {
        // OUTPUT-GATE: the answer's OUTPUT document rides the answer that carries END (core holds the
        // attempt's records until then and gates it); only an answer kept under RQ_OUTPUT has one.
        if let Some(document) = relay.reply.as_mut().and_then(Reply::take_output) {
            // Wiped once written, and when it does not fit.
            out.output(&SecureVec::from(document))?;
        }
        out.end()?;
        relay.ended = true;
        if last {
            out.finish_closed()?;
        }
    }
    Ok(())
}

/// An attempt that ended before the caller's answer opened: state the usage its far end reported beside the
/// attempt's verdict, and keep it under whatever a later attempt states. The far end bills a generation it
/// finished whether or not the caller could read it, and core's walk may end on another member's answer. A
/// failed attempt never incurs the request fee.
///
/// `owed` says the piece's units are a finished generation's that delivered nothing ([`Reply::take_owed`]):
/// only then does its unread usage mark the unit. An attempt cut before its answer opened stays unmarked, for
/// the walk goes on.
fn settle_attempt(
    relay: &mut Relay,
    piece: &Piece<'_>,
    owed: bool,
    dialect: &'static str,
    out: &mut impl Sink,
) -> Result<(), Fail> {
    if !relay.bills {
        return Ok(());
    }
    let (rows, overflow) = collect_usage_rows(&piece.units);
    let unread = piece
        .unread
        .filter(|_| owed)
        .or(overflow.then_some(Unread::Decode))
        .filter(|_| !relay.unread_stated);
    if piece.usage_update == UsageUpdate::Refund {
        reconcile_usage_rows_inline(
            &mut relay.reported_classes,
            UsageRows::new(),
            piece.usage_update,
        );
    } else if !units_empty(&piece.units) {
        reconcile_usage_rows_inline(&mut relay.reported_classes, rows, piece.usage_update);
    }
    if relay.carry_attempt() {
        put_usage_rows(out, relay.prior.as_slice(), false)?;
    }
    if let Some(unread) = unread {
        log_unread(dialect, unread.reason());
        out.ledger_unread(unread.wire_reason())?;
        relay.unread_stated = true;
    }
    Ok(())
}

/// The caller left (`P_CLIENT_GONE`) while its answer was still being read: settle the unit now, from what
/// the far end reported so far, and write nothing for the caller (no RESPOND, BODY or END). The rows are the
/// unit's final ones; an answer whose final report had not come is marked LEDGER_UNREAD(LU_TRUNCATED), so a
/// disconnect never leaves the work unstated ([`Reply::client_gone`]).
///
/// The unit is settled once: a caller that leaves after its answer ended, a repeated notice, a far-end piece
/// still in flight and `end` all find nothing left to state. The fee is stated only when the answer had
/// opened; a buffered answer the caller never saw a byte of still owes the far end's usage, and so does every
/// earlier attempt that failed ([`settle_attempt`]).
fn client_gone(host: &PlaneHost<'_>, relay: &mut Relay, out: &mut impl Sink) -> Result<(), Fail> {
    if relay.ended {
        return Ok(());
    }
    relay.ended = true;
    let settled = match (relay.lane.as_deref(), relay.reply.as_mut()) {
        (Some(lane), Some(reply)) => {
            let ctx = ReplyCtx {
                arrived: &relay.arrived,
                lane,
                intent: relay.intent,
                caller_owned: relay.caller_owned,
                translate_cap: relay.translate_cap,
            };
            Some((reply.client_gone(host, &ctx), lane.dialect))
        }
        _ => None,
    };
    relay.reply = None;
    relay.release_spent_request();
    let (piece, dialect) = settled.unwrap_or_default();
    for refusal in &piece.units.refused_counts {
        let audited = relay
            .units
            .as_ref()
            .is_some_and(|units| units.refused_counts.contains(refusal));
        if !audited {
            crate::plane_warn!(%refusal, "exact usage ingress REFUSED; no floor substitutes for the count");
            put_audit(out, plane::AUDIT_REJECTED, COUNT_REFUSED, &[refusal])?;
        }
    }
    if !relay.bills {
        return Ok(());
    }
    let refunds = piece.usage_update == UsageUpdate::Refund;
    let (rows, overflow) = collect_usage_rows(&piece.units);
    // [`write_piece`]'s rule, but for the fee: an answer still held had not opened, and is owed.
    let unread = piece
        .unread
        .or(overflow.then_some(Unread::Decode))
        .filter(|reason| {
            !relay.unread_stated
                && (*reason == Unread::Truncated
                    || overflow
                    || (rows.is_empty()
                        && relay
                            .units
                            .as_ref()
                            .is_none_or(|units| !units_have_any_row(units))))
        });
    if refunds {
        reconcile_usage_rows_inline(
            &mut relay.reported_classes,
            UsageRows::new(),
            piece.usage_update,
        );
        relay.units = None;
    } else if !units_empty(&piece.units) {
        reconcile_usage_rows_inline(&mut relay.reported_classes, rows, piece.usage_update);
        relay.units = Some(piece.units);
    }
    let rows = final_usage_rows_inline(relay.units.as_ref(), &relay.reported_classes);
    let rows = with_prior(&relay.prior, rows);
    put_usage_rows(out, rows.as_slice(), relay.fee)?;
    if let Some(unread) = unread {
        log_unread(dialect, unread.reason());
        out.ledger_unread(unread.wire_reason())?;
        relay.unread_stated = true;
    }
    // Stated whole: `end` has nothing to repeat.
    relay.units = None;
    relay.reported_classes = ReportedClassesTracker::new();
    relay.prior = UsageRows::new();
    relay.fee = false;
    Ok(())
}

/// Core stopped trying (P_EXHAUSTED): the caller reads the last failure this plane classified, else the
/// refusal of a request no member's dialect could carry (audited, refused-unspent; never once a member
/// was dialled), else core's own refusal in the caller's dialect.
fn exhausted(
    host: &PlaneHost<'_>,
    relay: &mut Relay,
    bytes: &[u8],
    out: &mut Out<'_, '_>,
) -> Result<(), Fail> {
    if relay.responded || relay.ended {
        return Ok(());
    }
    if let Some(failure) = &relay.failure {
        // Every failed attempt's usage is already stated beside its own verdict ([`settle_attempt`]).
        put_rendered(out, failure)?;
        relay.failure = None;
    } else if let Some((rendered, reason)) = relay.refused.take().filter(|_| !relay.dialed) {
        let dialect = relay.lane().map_or("", |l| l.dialect);
        let member = relay.lane().map_or("", |l| l.provider.as_str());
        put_audit(
            out,
            plane::AUDIT_REJECTED,
            EGRESS_UNREPRESENTABLE,
            &[&reason, " on ", dialect, " member ", member],
        )?;
        put_rendered(out, &rendered)?;
    } else {
        let refusal = refusal_of(bytes)?;
        let rendered = if refusal.code == refused::R_NOT_FOUND {
            let a = &relay.arrived;
            if refusal.status == 404 && refuse::uses_openai_model_error(a.dialect) {
                refuse::openai_model_error(&a.model)
            } else {
                let shaped = a
                    .path_model
                    .as_ref()
                    .and_then(|p| p.model_not_found_message(&a.model));
                refuse::render(
                    host,
                    a.dialect,
                    refusal.status,
                    crate::codec::protocol::KIND_NOT_FOUND,
                    &refuse::model_not_found(&a.model, shaped.as_deref()),
                    0,
                )
            }
        } else {
            refuse::core_refusal(
                host,
                relay.arrived.dialect,
                refusal.code,
                refusal.status,
                refusal.text,
                0,
            )
        };
        put_rendered(out, &rendered)?;
    }
    relay.responded = true;
    relay.ended = true;
    relay.release_spent_request();
    Ok(())
}

/// The request target (path and query) of a request, borrowed when no query is present.
fn target_of<'a>(req: &'a Req<'_>) -> Cow<'a, str> {
    let (path, query) = (req.path(), req.query());
    if query.is_empty() {
        Cow::Borrowed(path)
    } else {
        let mut target = String::with_capacity(path.len() + 1 + query.len());
        target.push_str(path);
        target.push('?');
        target.push_str(query);
        Cow::Owned(target)
    }
}

/// Whether the plane states usage and the request fee on `route`: a declared route that opens a unit and
/// charges a money unit (D_ROUTE_CHARGES not stated, or naming at least one class; not the token count,
/// whose unit is counted but never priced). A route this plane does not declare keeps billing, so no
/// request escapes its unit by its id.
fn route_bills(route: u32) -> bool {
    if route == id::CHAT {
        return true;
    }
    describe::ROUTES
        .iter()
        .find(|r| r.id == route)
        .is_none_or(|r| {
            r.admission.money == crate::route_record::Money::Unit
                && r.charges.is_none_or(|names| !names.is_empty())
        })
}

/// Emit all request-stage records for a fast same-dialect OpenAI Chat passthrough.
/// Under feature `answer-slab`, encodes into one atomic core 2.3 `AnswerSlab`, falling back
/// cleanly to the legacy record stream on `Err(Full)` (zero bytes written on failure).
fn emit_fast_openai_request_out(
    out: &mut Out<'_, '_>,
    req: &Req<'_>,
    model: &str,
    has_extra_headers: bool,
) -> Result<(), Fail> {
    #[cfg(feature = "answer-slab")]
    if try_emit_fast_openai_request_slab(out, req, model, has_extra_headers).is_ok() {
        return Ok(());
    }
    out.forward(0)?;
    out.fact_text(plane::W_MEMBER, model)?;
    out.fact_text(
        crate::describe::FACT_INGRESS,
        crate::codec::registry::PROTO_OPENAI,
    )?;
    out.fact_text(
        crate::describe::FACT_OP,
        crate::sdk::operation::OpVerb::CHAT.name(),
    )?;
    out.method("POST")?;
    out.path("/v1/chat/completions")?;
    if !has_extra_headers {
        out.pair("content-type", b"application/json")?;
        out.pair(
            "user-agent",
            crate::codec::registry::OPENAI_EGRESS_USER_AGENT.as_bytes(),
        )?;
        out.pair("accept", b"application/json")?;
    } else {
        attempt::emit_fast_openai_headers(req.headers(), |name, value| out.pair(name, value))?;
    }
    out.up_body_unchanged()?;
    Ok(())
}

/// Encode the `FastOpenAi` request crossing into one atomic `AnswerSlab` (`op::PLANE_REQUEST`),
/// preserving strict Q24 secret custody via `SlabBuilder::pair_known` / `pair`.
#[cfg(feature = "answer-slab")]
fn try_emit_fast_openai_request_slab(
    out: &mut Out<'_, '_>,
    req: &Req<'_>,
    model: &str,
    has_extra_headers: bool,
) -> Result<(), Full> {
    use busbar_plugin_sdk::slab::{flags, known_header, method, op, pair_flags, SlabBuilder};

    if !has_extra_headers {
        let mut slab = SlabBuilder::new(op::PLANE_REQUEST);
        slab.flag(flags::FORWARD | flags::UP_BODY_UNCHANGED)
            .method(method::POST)
            .path("/v1/chat/completions")
            .fact_text(plane::W_MEMBER, model)
            .fact_text(
                crate::describe::FACT_INGRESS,
                crate::codec::registry::PROTO_OPENAI,
            )
            .fact_text(
                crate::describe::FACT_OP,
                crate::sdk::operation::OpVerb::CHAT.name(),
            )
            .pair_known(
                known_header::CONTENT_TYPE,
                b"application/json",
                pair_flags::UPSTREAM | pair_flags::PUBLIC,
            )
            .pair_known(
                known_header::USER_AGENT,
                crate::codec::registry::OPENAI_EGRESS_USER_AGENT.as_bytes(),
                pair_flags::UPSTREAM,
            )
            .pair_known(
                known_header::ACCEPT,
                b"application/json",
                pair_flags::UPSTREAM | pair_flags::PUBLIC,
            );
        return out.write_slab(&slab);
    }

    let mut name_stack = [0u8; 256];
    let mut name_stack_len = 0usize;
    let mut name_heap: Option<Vec<u8>> = None;
    let mut pairs_stack: [(u16, usize, usize, &[u8]); 16] = [(0, 0, 0, b""); 16];
    let mut pairs_len = 0usize;
    let mut pairs_spill: Vec<(u16, usize, usize, &[u8])> = Vec::new();

    let _ = attempt::emit_fast_openai_headers(req.headers(), |name, value| {
        let known_id = known_header::from_str(name);
        let entry = if known_id != known_header::NONE {
            (known_id, 0, 0, value)
        } else {
            let nb = name.as_bytes();
            let (start, end) = if let Some(heap) = &mut name_heap {
                let s = heap.len();
                heap.extend_from_slice(nb);
                (s, heap.len())
            } else if name_stack_len + nb.len() <= name_stack.len() {
                let s = name_stack_len;
                name_stack[s..s + nb.len()].copy_from_slice(nb);
                name_stack_len += nb.len();
                (s, name_stack_len)
            } else {
                let mut heap = Vec::with_capacity(name_stack_len + nb.len());
                heap.extend_from_slice(&name_stack[..name_stack_len]);
                let s = heap.len();
                heap.extend_from_slice(nb);
                let e = heap.len();
                name_heap = Some(heap);
                (s, e)
            };
            (known_header::NONE, start, end, value)
        };
        if pairs_len < pairs_stack.len() {
            pairs_stack[pairs_len] = entry;
            pairs_len += 1;
        } else {
            pairs_spill.push(entry);
        }
        Ok::<(), std::convert::Infallible>(())
    });

    let names_bytes: &[u8] = match &name_heap {
        Some(heap) => heap.as_slice(),
        None => &name_stack[..name_stack_len],
    };
    let mut slab = SlabBuilder::new(op::PLANE_REQUEST);
    slab.flag(flags::FORWARD | flags::UP_BODY_UNCHANGED)
        .method(method::POST)
        .path("/v1/chat/completions")
        .fact_text(plane::W_MEMBER, model)
        .fact_text(
            crate::describe::FACT_INGRESS,
            crate::codec::registry::PROTO_OPENAI,
        )
        .fact_text(
            crate::describe::FACT_OP,
            crate::sdk::operation::OpVerb::CHAT.name(),
        );
    for &(known_id, ns, ne, value) in pairs_stack[..pairs_len].iter().chain(&pairs_spill) {
        if known_id != known_header::NONE {
            slab.pair_known(known_id, value, pair_flags::UPSTREAM);
        } else {
            let name = std::str::from_utf8(&names_bytes[ns..ne])
                .expect("ASCII-lowercased UTF-8 header name");
            slab.pair(name, value, pair_flags::UPSTREAM);
        }
    }
    out.write_slab(&slab)
}

/// Emit all response-stage records for a fast same-dialect OpenAI Chat coalesced 2xx reply.
/// Note: `PROTO_OPENAI` carries no plane-synthesized request-id header (`request_id_pair` returns
/// `None`; core stamps `x-request-id` when absent, while any upstream `x-request-id` relays below).
/// Under feature `answer-slab`, encodes into one atomic core 2.3 `AnswerSlab`, falling back
/// cleanly to the legacy record stream on `Err(Full)` (zero bytes written on failure).
fn emit_fast_openai_piece_out(
    out: &mut Out<'_, '_>,
    status: u16,
    ct: Option<&[u8]>,
    head_bytes: &[u8],
    body_bytes: &[u8],
    tokens: crate::codec::chat_handle::FastExactTokens,
    bills: bool,
) -> Result<(), Fail> {
    #[cfg(feature = "answer-slab")]
    if try_emit_fast_openai_piece_slab(out, status, ct, head_bytes, body_bytes, tokens, bills)? {
        return Ok(());
    }
    use crate::codec::registry::PROTO_OPENAI;
    use crate::exchange::reply::wire;
    out.respond(u32::from(status), 0)?;
    if let Some(ct) = ct {
        out.pair("content-type", ct)?;
    }
    for answer in Answers::new(head_bytes) {
        if let Answer::Pair(name, value) = answer? {
            if name.eq_ignore_ascii_case("content-type")
                || !wire::is_valid_head_name(name)
                || wire::governed_response(PROTO_OPENAI, name)
                || HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h))
            {
                continue;
            }
            attempt::emit_lower_name(name, value, &mut |lower, val| out.pair(lower, val))?;
        }
    }
    if !body_bytes.is_empty() {
        out.body_unchanged()?;
    }
    if bills {
        emit_fast_usage_ledger(out, tokens, true)?;
    }
    out.end()?;
    out.finish_closed()?;
    Ok(())
}

/// Encode the `FastOpenAi` coalesced 2xx response crossing into one atomic `AnswerSlab`
/// (`op::PLANE_PIECE_UPSTREAM`), returning `Ok(false)` on `Full` so the caller can fall back
/// cleanly to legacy records with zero bytes written.
#[cfg(feature = "answer-slab")]
fn try_emit_fast_openai_piece_slab(
    out: &mut Out<'_, '_>,
    status: u16,
    ct: Option<&[u8]>,
    head_bytes: &[u8],
    body_bytes: &[u8],
    tokens: crate::codec::chat_handle::FastExactTokens,
    bills: bool,
) -> Result<bool, Fail> {
    use crate::codec::registry::PROTO_OPENAI;
    use crate::exchange::reply::wire;
    use busbar_plugin_sdk::slab::{flags, known_header, op, pair_flags, SlabBuilder};

    let mut name_stack = [0u8; 256];
    let mut name_stack_len = 0usize;
    let mut name_heap: Option<Vec<u8>> = None;
    type RespPair<'a> = (u16, Option<&'a str>, usize, usize, &'a [u8]);
    let mut pairs_stack: [RespPair<'_>; 16] = [(0, None, 0, 0, b""); 16];
    let mut pairs_len = 0usize;
    let mut pairs_spill: Vec<RespPair<'_>> = Vec::new();

    for answer in Answers::new(head_bytes) {
        if let Answer::Pair(name, value) = answer? {
            if name.eq_ignore_ascii_case("content-type")
                || !wire::is_valid_head_name(name)
                || wire::governed_response(PROTO_OPENAI, name)
                || HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h))
            {
                continue;
            }
            let known_id = known_header::from_str(name);
            let entry = if known_id != known_header::NONE {
                (known_id, None, 0, 0, value)
            } else if !name.bytes().any(|b| b.is_ascii_uppercase()) {
                (known_header::NONE, Some(name), 0, 0, value)
            } else {
                let nb = name.as_bytes();
                let (start, end) = if let Some(heap) = &mut name_heap {
                    let s = heap.len();
                    heap.extend(nb.iter().map(u8::to_ascii_lowercase));
                    (s, heap.len())
                } else if name_stack_len + nb.len() <= name_stack.len() {
                    let s = name_stack_len;
                    for (dst, &src) in name_stack[s..s + nb.len()].iter_mut().zip(nb) {
                        *dst = src.to_ascii_lowercase();
                    }
                    name_stack_len += nb.len();
                    (s, name_stack_len)
                } else {
                    let mut heap = Vec::with_capacity(name_stack_len + nb.len());
                    heap.extend_from_slice(&name_stack[..name_stack_len]);
                    let s = heap.len();
                    heap.extend(nb.iter().map(u8::to_ascii_lowercase));
                    let e = heap.len();
                    name_heap = Some(heap);
                    (s, e)
                };
                (known_header::NONE, None, start, end, value)
            };
            if pairs_len < pairs_stack.len() {
                pairs_stack[pairs_len] = entry;
                pairs_len += 1;
            } else {
                pairs_spill.push(entry);
            }
        }
    }

    let names_bytes: &[u8] = match &name_heap {
        Some(heap) => heap.as_slice(),
        None => &name_stack[..name_stack_len],
    };
    let mut slab = SlabBuilder::new(op::PLANE_PIECE_UPSTREAM);
    slab.status(status).flag(flags::END | flags::FINISH_CLOSED);
    if !body_bytes.is_empty() {
        slab.flag(flags::CL_BODY_UNCHANGED);
    }
    if let Some(ct) = ct {
        slab.pair_known(known_header::CONTENT_TYPE, ct, pair_flags::PUBLIC);
    }
    for &(known_id, borrowed_name, ns, ne, value) in
        pairs_stack[..pairs_len].iter().chain(&pairs_spill)
    {
        if known_id != known_header::NONE {
            slab.pair_known(known_id, value, 0);
        } else if let Some(name) = borrowed_name {
            slab.pair(name, value, 0);
        } else {
            let name = std::str::from_utf8(&names_bytes[ns..ne])
                .expect("ASCII-lowercased UTF-8 header name");
            slab.pair(name, value, 0);
        }
    }
    if bills {
        if let Some(micros) = tokens.input.and_then(ledger::whole) {
            slab.usage(TOKEN_CLASSES[0], micros);
        }
        if let Some(micros) = tokens.output.and_then(ledger::whole) {
            slab.usage(TOKEN_CLASSES[1], micros);
        }
        if let Some(micros) = tokens.cache_read.and_then(ledger::whole) {
            slab.usage(TOKEN_CLASSES[2], micros);
        }
        slab.usage(FEE_CLASS, ledger::MICROS);
    }
    Ok(out.write_slab(&slab).is_ok())
}

/// Emit inline exact token ledger rows and optional request fee without building `UsageRows`.
fn emit_fast_usage_ledger(
    out: &mut impl Sink,
    tokens: crate::codec::chat_handle::FastExactTokens,
    fee: bool,
) -> Result<(), Full> {
    if let Some(micros) = tokens.input.and_then(ledger::whole) {
        out.ledger(TOKEN_CLASSES[0], micros)?;
    }
    if let Some(micros) = tokens.output.and_then(ledger::whole) {
        out.ledger(TOKEN_CLASSES[1], micros)?;
    }
    if let Some(micros) = tokens.cache_read.and_then(ledger::whole) {
        out.ledger(TOKEN_CLASSES[2], micros)?;
    }
    if fee {
        out.ledger(FEE_CLASS, ledger::MICROS)?;
    }
    Ok(())
}

/// Whether the request fee is incurred: on a billed route (`bills`, [`route_bills`]), the client's answer
/// opened under a success `status`. The one rule for every answer that states the fee (the relay's
/// head, a native Interactions answer); the fee row itself is [`put_usage_rows`]'s.
fn fee_incurred(bills: bool, status: u16) -> bool {
    bills && (200..=299).contains(&status)
}

/// Whether `units` states nothing.
pub(crate) fn units_empty(units: &Units) -> bool {
    units.fast_exact.is_none()
        && units.exact_counts.is_none()
        && !units.stated
        && units.tokens_in == 0
        && units.tokens_out == 0
        && units.cache_read == 0
        && units.cache_write == 0
        && units.open.is_empty()
}

/// One LEDGER row the plane states for a class: the request's running total in millionths (1 token =
/// 1_000_000), as the far end reported it. Core keeps the latest per class and bills the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UsageRow {
    /// The billable class (a declared D_LEDGER thing).
    pub class: &'static str,
    /// The running total, in millionths.
    pub total_micros: u64,
}

#[cfg(test)]
impl UsageRow {
    /// The row's total as an exact count (the tests compare rows as counts).
    pub(crate) fn count(
        &self,
    ) -> Result<busbar_plugin_sdk::count::Count, busbar_plugin_sdk::count::CountError> {
        busbar_plugin_sdk::count::Count::from_stored(i128::from(self.total_micros), 6)
    }
}

const INLINE_USAGE_ROWS: usize = 8;

/// Stack-backed buffer for per-piece LEDGER rows (zero heap allocation up to 8 classes).
struct UsageRows {
    len: u8,
    inline: [UsageRow; INLINE_USAGE_ROWS],
    heap: Option<Vec<UsageRow>>,
}

impl UsageRows {
    const EMPTY_ROW: UsageRow = UsageRow {
        class: "",
        total_micros: 0,
    };

    fn new() -> Self {
        Self {
            len: 0,
            inline: [Self::EMPTY_ROW; INLINE_USAGE_ROWS],
            heap: None,
        }
    }

    fn push(&mut self, row: UsageRow) {
        if let Some(vec) = &mut self.heap {
            vec.push(row);
            return;
        }
        let len = usize::from(self.len);
        if len < INLINE_USAGE_ROWS {
            self.inline[len] = row;
            self.len += 1;
        } else {
            let mut vec = Vec::with_capacity(INLINE_USAGE_ROWS * 2);
            vec.extend_from_slice(&self.inline);
            vec.push(row);
            self.heap = Some(vec);
        }
    }

    fn as_slice(&self) -> &[UsageRow] {
        match &self.heap {
            Some(vec) => vec,
            None => &self.inline[..usize::from(self.len)],
        }
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    fn into_vec(self) -> Vec<UsageRow> {
        match self.heap {
            Some(vec) => vec,
            None => self.inline[..usize::from(self.len)].to_vec(),
        }
    }
}

/// The far end's cumulative units as LEDGER rows, in declared class order: the token classes, then each
/// open class it counted. A count outside what a total holds is refused (logged here; audited where the
/// piece carried it), never floored.
#[cfg(test)]
pub(crate) fn usage_rows(units: &Units) -> Vec<UsageRow> {
    collect_usage_rows(units).0.into_vec()
}

/// Build [`UsageRows`] once and report whether any count was refused for passing what a total holds.
fn collect_usage_rows(units: &Units) -> (UsageRows, bool) {
    let mut refused = false;
    // INTERFACE-MOVE row 20: every row is one the far end reported; usage the plane could not read is
    // stated with LEDGER_UNREAD, never as an estimate or a floor.
    let mut rows = UsageRows::new();
    if let Some(fast) = units.fast_exact {
        if let Some(inp) = fast.input {
            refused |= !push_whole(&mut rows, TOKEN_CLASSES[0], inp);
        }
        if let Some(out_tok) = fast.output {
            refused |= !push_whole(&mut rows, TOKEN_CLASSES[1], out_tok);
        }
        if let Some(cr) = fast.cache_read {
            refused |= !push_whole(&mut rows, TOKEN_CLASSES[2], cr);
        }
        return (rows, refused);
    }
    if let Some(exact) = &units.exact_counts {
        let mut matched = 0usize;
        for &class in &TOKEN_CLASSES {
            let Some(count) = exact.get(class) else {
                continue;
            };
            matched += 1;
            match u64::try_from(count.micros()) {
                Ok(total_micros) if count.fits_a_64_bit_column() => {
                    rows.push(UsageRow {
                        class,
                        total_micros,
                    });
                }
                _ => {
                    refused = true;
                    crate::plane_warn!(class, "usage count REFUSED at declared store range");
                }
            }
        }
        if matched < exact.len() {
            for &(class, _) in crate::codec::ir::open_class::OPEN_CLASSES {
                let Some(count) = exact.get(class) else {
                    continue;
                };
                match u64::try_from(count.micros()) {
                    Ok(total_micros) if count.fits_a_64_bit_column() => {
                        rows.push(UsageRow {
                            class,
                            total_micros,
                        });
                    }
                    _ => {
                        refused = true;
                        crate::plane_warn!(class, "usage count REFUSED at declared store range");
                    }
                }
            }
        }
        return (rows, refused);
    }
    let tokens = [
        units.tokens_in,
        units.tokens_out,
        units.cache_read,
        units.cache_write,
    ];
    if units.stated || tokens.iter().any(|&n| n != 0) {
        for (&class, count) in TOKEN_CLASSES.iter().zip(tokens) {
            refused |= !push_whole(&mut rows, class, count);
        }
    }
    for (name, &count) in &units.open {
        match crate::codec::ir::open_class::OPEN_CLASSES
            .iter()
            .find(|(class, _)| class == name)
        {
            Some(&(class, _)) => refused |= !push_whole(&mut rows, class, count),
            None => {
                crate::plane_warn!(class = %name, "an open count names a class the plane does not state");
            }
        }
    }
    (rows, refused)
}

/// Whether `units` yields at least one valid LEDGER row without allocating.
fn units_have_any_row(units: &Units) -> bool {
    if let Some(fast) = units.fast_exact {
        return [fast.input, fast.output, fast.cache_read]
            .into_iter()
            .flatten()
            .any(|count| ledger::whole(count).is_some());
    }
    if let Some(exact) = &units.exact_counts {
        let mut matched = 0usize;
        for &class in &TOKEN_CLASSES {
            if let Some(c) = exact.get(class) {
                matched += 1;
                if u64::try_from(c.micros()).is_ok() && c.fits_a_64_bit_column() {
                    return true;
                }
            }
        }
        if matched < exact.len() {
            return crate::codec::ir::open_class::OPEN_CLASSES
                .iter()
                .any(|&(class, _)| {
                    exact.get(class).is_some_and(|c| {
                        u64::try_from(c.micros()).is_ok() && c.fits_a_64_bit_column()
                    })
                });
        }
        return false;
    }
    let tokens = [
        units.tokens_in,
        units.tokens_out,
        units.cache_read,
        units.cache_write,
    ];
    if (units.stated || tokens.iter().any(|&n| n != 0))
        && tokens.iter().any(|&count| ledger::whole(count).is_some())
    {
        return true;
    }
    units.open.iter().any(|(name, &count)| {
        ledger::whole(count).is_some()
            && crate::codec::ir::open_class::OPEN_CLASSES
                .iter()
                .any(|(class, _)| class == name)
    })
}

/// A whole-unit `count` of `class` as a row; one past what a total holds is refused, never floored.
fn push_whole(rows: &mut UsageRows, class: &'static str, count: u64) -> bool {
    match ledger::whole(count) {
        Some(total_micros) => {
            rows.push(UsageRow {
                class,
                total_micros,
            });
            true
        }
        None => {
            crate::plane_warn!(class, "usage count REFUSED at declared store range");
            false
        }
    }
}

/// Sorted inline-backed map of the total last stated for each class (`None` once withdrawn).
struct ReportedClassesTracker {
    len: u8,
    inline: [(&'static str, Option<u64>); INLINE_USAGE_ROWS],
    heap: Option<Vec<(&'static str, Option<u64>)>>,
}

impl ReportedClassesTracker {
    fn new() -> Self {
        Self {
            len: 0,
            inline: [("", None); INLINE_USAGE_ROWS],
            heap: None,
        }
    }

    fn insert(&mut self, class: &'static str, total: Option<u64>) -> Option<Option<u64>> {
        if let Some(vec) = &mut self.heap {
            return match vec.binary_search_by_key(&class, |&(k, _)| k) {
                Ok(i) => Some(std::mem::replace(&mut vec[i].1, total)),
                Err(pos) => {
                    vec.insert(pos, (class, total));
                    None
                }
            };
        }
        let len = usize::from(self.len);
        match self.inline[..len].binary_search_by_key(&class, |&(k, _)| k) {
            Ok(i) => Some(std::mem::replace(&mut self.inline[i].1, total)),
            Err(pos) => {
                if len < INLINE_USAGE_ROWS {
                    self.inline.copy_within(pos..len, pos + 1);
                    self.inline[pos] = (class, total);
                    self.len += 1;
                } else {
                    let mut vec = Vec::with_capacity(INLINE_USAGE_ROWS * 2);
                    vec.extend_from_slice(&self.inline[..pos]);
                    vec.push((class, total));
                    vec.extend_from_slice(&self.inline[pos..]);
                    self.heap = Some(vec);
                }
                None
            }
        }
    }

    fn as_slice(&self) -> &[(&'static str, Option<u64>)] {
        match &self.heap {
            Some(vec) => vec,
            None => &self.inline[..usize::from(self.len)],
        }
    }

    fn as_mut_slice(&mut self) -> &mut [(&'static str, Option<u64>)] {
        match &mut self.heap {
            Some(vec) => vec,
            None => &mut self.inline[..usize::from(self.len)],
        }
    }
}

/// Reconcile pre-built `rows` against previously published class totals without re-building rows.
fn reconcile_usage_rows_inline(
    reported_classes: &mut ReportedClassesTracker,
    mut rows: UsageRows,
    update: UsageUpdate,
) -> (UsageRows, bool) {
    let mut decreases = false;
    for row in rows.as_slice() {
        let prior = reported_classes.insert(row.class, Some(row.total_micros));
        decreases |= prior.flatten().is_some_and(|old| old > row.total_micros);
    }
    if update != UsageUpdate::Retain {
        let reported = rows.len();
        for (class, total) in reported_classes.as_mut_slice() {
            let class = *class;
            if total.is_some()
                && !rows.as_slice()[..reported]
                    .iter()
                    .any(|row| row.class == class)
            {
                decreases |= total.take().is_some_and(|old| old > 0);
                rows.push(zero_usage_row(class));
            }
        }
    }
    (rows, decreases)
}

fn final_usage_rows_inline(
    units: Option<&Units>,
    reported_classes: &ReportedClassesTracker,
) -> UsageRows {
    let mut rows = units
        .map(|u| collect_usage_rows(u).0)
        .unwrap_or_else(UsageRows::new);
    for &(class, total) in reported_classes.as_slice() {
        if total.is_none() {
            rows.push(zero_usage_row(class));
        }
    }
    rows
}

/// What core has on file from the current attempt: each class it published, at its last total (zero once
/// withdrawn).
fn tracked_usage_rows(reported_classes: &ReportedClassesTracker) -> UsageRows {
    let mut rows = UsageRows::new();
    for &(class, total) in reported_classes.as_slice() {
        rows.push(UsageRow {
            class,
            total_micros: total.unwrap_or(0),
        });
    }
    rows
}

/// `rows` of the current attempt as the request's running totals: each on top of what the earlier attempts
/// reported for its class (`prior`), then every class only they reported. The sum stays inside what a total
/// holds.
fn with_prior(prior: &UsageRows, rows: UsageRows) -> UsageRows {
    if prior.is_empty() {
        return rows;
    }
    let mut totals = UsageRows::new();
    for row in rows.as_slice() {
        let before = prior
            .as_slice()
            .iter()
            .find(|earlier| earlier.class == row.class)
            .map_or(0, |earlier| earlier.total_micros);
        let total = row.total_micros.saturating_add(before);
        totals.push(UsageRow {
            class: row.class,
            total_micros: total.min(i64::MAX.unsigned_abs()),
        });
    }
    for earlier in prior.as_slice() {
        if !rows.as_slice().iter().any(|r| r.class == earlier.class) {
            totals.push(*earlier);
        }
    }
    totals
}

/// The total last stated for each class; `None` once a refund or snapshot took it back to zero.
#[cfg(test)]
type ReportedClasses = BTreeMap<&'static str, Option<u64>>;

/// Core keeps the latest total per class, so a class a later authoritative snapshot or a refund leaves out
/// is stated again as zero (a lower total). A later explicit report restores its key, even at zero.
#[cfg(test)]
fn reconcile_usage_rows(
    reported_classes: &mut ReportedClasses,
    units: Option<&Units>,
    update: UsageUpdate,
) -> (Vec<UsageRow>, bool) {
    let mut rows = units.map(usage_rows).unwrap_or_default();
    let mut decreases = false;
    for row in &rows {
        let prior = reported_classes.insert(row.class, Some(row.total_micros));
        decreases |= prior.flatten().is_some_and(|old| old > row.total_micros);
    }
    if update != UsageUpdate::Retain {
        let reported = rows.len();
        for (&class, total) in reported_classes {
            if total.is_some() && !rows[..reported].iter().any(|row| row.class == class) {
                decreases |= total.take().is_some_and(|old| old > 0);
                rows.push(zero_usage_row(class));
            }
        }
    }
    (rows, decreases)
}

#[cfg(test)]
fn final_usage_rows(units: Option<&Units>, reported_classes: &ReportedClasses) -> Vec<UsageRow> {
    let mut rows = units.map(usage_rows).unwrap_or_default();
    rows.extend(
        reported_classes
            .iter()
            .filter(|(_, total)| total.is_none())
            .map(|(&class, _)| zero_usage_row(class)),
    );
    rows
}

fn zero_usage_row(class: &'static str) -> UsageRow {
    UsageRow {
        class,
        total_micros: 0,
    }
}

/// The far end's cumulative units as LEDGER rows (each states the running total of its class and core keeps
/// the latest; [`collect_usage_rows`]), and the request fee once it is incurred.
#[cfg(test)]
pub(crate) fn put_usage(out: &mut impl Sink, units: Option<&Units>, fee: bool) -> Result<(), Full> {
    let rows = units
        .map(|u| collect_usage_rows(u).0)
        .unwrap_or_else(UsageRows::new);
    put_usage_rows(out, rows.as_slice(), fee)
}

fn put_usage_rows(out: &mut impl Sink, rows: &[UsageRow], fee: bool) -> Result<(), Full> {
    for row in rows {
        out.ledger(row.class, row.total_micros)?;
    }
    if fee {
        out.ledger(FEE_CLASS, ledger::MICROS)?;
    }
    Ok(())
}

/// One AUDIT row: the action, then the resource made of `parts` (at most [`AUDIT_RESOURCE_MAX`] bytes).
pub(crate) fn put_audit(
    out: &mut impl Sink,
    verdict: u32,
    action: &str,
    parts: &[&str],
) -> Result<(), Full> {
    let mut resource = String::new();
    for part in parts {
        resource.push_str(part);
    }
    out.audit(verdict, action, cut(&resource, AUDIT_RESOURCE_MAX))
}

/// Log one answer's unread usage: a WARN the first time this process sees the pair, debug after it.
fn log_unread(dialect: &'static str, reason: &'static str) {
    if unread_warn_fresh(dialect, reason) {
        crate::plane_warn!(
            dialect,
            reason,
            "usage of a delivered answer could not be read; the unit states the request fee, \
             no usage class (never an estimate) and LEDGER_UNREAD; later cases of this dialect \
             and reason log at debug"
        );
    } else {
        crate::plane_debug!(
            dialect,
            reason,
            "usage of a delivered answer could not be read"
        );
    }
}

/// Whether an unread usage of `dialect` and `reason` is the first this process saw (it WARNs; every later
/// one logs at debug), so a provider format change across many requests writes one WARN line per pair.
/// Memory only: one short list of `&'static` pairs behind a lock, no store, no wait.
fn unread_warn_fresh(dialect: &'static str, reason: &'static str) -> bool {
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<Vec<(&'static str, &'static str)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(Vec::new()));
    let mut seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fresh_pair(&mut seen, dialect, reason)
}

/// [`unread_warn_fresh`] over a given set: `true` (and remembered) for a pair not seen yet while the set
/// holds fewer than [`UNREAD_WARN_KEYS`]; `false` for a seen pair and for every pair once it is full.
fn fresh_pair(
    seen: &mut Vec<(&'static str, &'static str)>,
    dialect: &'static str,
    reason: &'static str,
) -> bool {
    if seen.len() >= UNREAD_WARN_KEYS || seen.contains(&(dialect, reason)) {
        return false;
    }
    seen.push((dialect, reason));
    true
}

/// `text` cut to at most `max` bytes, at a character boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// RESPOND and the client's head fields (every field but the hop-by-hop ones core's transport frames).
pub(crate) fn put_respond(
    out: &mut impl Sink,
    status: u16,
    fields: &[(String, Vec<u8>)],
) -> Result<(), Full> {
    out.respond(u32::from(status), 0)?;
    for (name, value) in fields {
        if HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h)) {
            continue;
        }
        out.pair(name, value)?;
    }
    Ok(())
}

/// RESPOND and the client's head fields from a [`crate::exchange::reply::PlaneHead`], streaming
/// borrowed pairs without allocating `Vec<(String, Vec<u8>)>`.
fn put_respond_plane(
    out: &mut impl Sink,
    head: &crate::exchange::reply::PlaneHead,
) -> Result<(), Full> {
    out.respond(u32::from(head.status()), 0)?;
    head.for_each_pair(|name, value| {
        if HOP_BY_HOP.iter().any(|h| name.eq_ignore_ascii_case(h)) {
            return Ok(());
        }
        out.pair(name, value)
    })
}

/// An admin view's answer: 200, the view as JSON, never cached.
fn admin_json(view: &serde_json::Value, out: &mut Out<'_, '_>) -> Result<(), Fail> {
    let body = crate::codec::json::legacy::to_vec(view)
        .map_err(|_| Fail::failed(busbar_plugin_sdk::fail::failed::F_INTERNAL))?;
    let rendered = Rendered {
        status: 200,
        fields: vec![
            (
                "content-type".to_owned(),
                crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
            ),
            ("cache-control".to_owned(), b"private, no-store".to_vec()),
        ],
        body,
    };
    put_rendered(out, &rendered)?;
    Ok(())
}

/// A whole answer to the client: RESPOND, its head, its body and END.
pub(crate) fn put_rendered(out: &mut impl Sink, rendered: &Rendered) -> Result<(), Full> {
    put_respond(out, rendered.status, &rendered.fields)?;
    if !rendered.body.is_empty() {
        out.body(&rendered.body)?;
    }
    out.end()
}

/// ATTEMPT(ATT_DECLINE) alone: this member is not one the plane will send to.
fn decline(out: &mut Out<'_, '_>, class: u32, reason: &str) -> Result<(), Fail> {
    out.attempt(plane::ATT_DECLINE, class, 0, cut(reason, REASON_MAX))?;
    Ok(())
}

/// RQ_PROJECT: the hook projection (IF §4.1 PJ_* facts; the client's output cap, tool count, turn count
/// and system chars as this plane's own PROJECT_FIELDs; and one CONVERSATION) of the request as the caller sent it.
fn put_projection(
    out: &mut Out<'_, '_>,
    model: &str,
    view: &project::HookView,
) -> Result<(), Fail> {
    if !model.is_empty() {
        out.fact_text(fact::PJ_MEMBER, model)?;
    }
    let system_chars = view.system.as_deref().map_or(0, |s| s.chars().count());
    out.fact(fact::PJ_TOTAL_CHARS, view.text_chars as u64)?;
    out.project_field(
        describe::FIELD_MESSAGE_COUNT,
        view.turn_count.to_string().as_bytes(),
    )?;
    out.project_field(
        describe::FIELD_TOOL_COUNT,
        view.tool_count.to_string().as_bytes(),
    )?;
    out.project_field(
        describe::FIELD_SYSTEM_CHARS,
        system_chars.to_string().as_bytes(),
    )?;
    out.fact(fact::PJ_STREAM, u64::from(view.stream))?;
    if let Some(cap) = view.max_tokens {
        // The client's output cap, under the name a hook reads it by (no generic key carries it).
        out.project_field(describe::FIELD_MAX_TOKENS, cap.to_string().as_bytes())?;
    }
    if let Some(user) = view.end_user.as_deref() {
        out.fact_text(fact::PJ_END_USER, user)?;
    }
    out.fact(fact::PJ_TEXT_COMPLETE, u64::from(view.text_complete))?;
    let mut messages = Vec::with_capacity(view.turns.len());
    for (role, text) in &view.turns {
        messages.push(serde_json::json!({"role": role, "content": text}));
    }
    let mut object = serde_json::Map::new();
    object.insert("messages".into(), serde_json::Value::Array(messages));
    if let Some(system) = view.system.as_deref() {
        object.insert("system".into(), serde_json::Value::from(system));
    }
    // The prompt twice over, as a tree and as its text: both are wiped, written or not.
    let conversation = serde_json::Value::Object(object);
    let written = crate::codec::json::legacy::to_vec(&conversation).map(SecureVec::from);
    crate::codec::ir::ir_json::wipe_json_value(conversation);
    let bytes = written.map_err(|_| Fail::failed(busbar_plugin_sdk::fail::failed::F_INTERNAL))?;
    out.conversation(&bytes)?;
    Ok(())
}

/// Status and `Retry-After` metadata read off a far end's head.
#[derive(Clone, Copy, Debug)]
struct HeadMeta {
    status: u16,
    retry_after_s: u64,
    /// `Retry-After` written as an HTTP-date: the Unix second it names. The seconds to wait are that
    /// second less the host's clock, read by the caller only when this is set.
    retry_at_unix: Option<u64>,
}

impl HeadMeta {
    /// The seconds the far end asks the caller to wait: `Retry-After` as delta-seconds, or as an
    /// HTTP-date against `now_s` (the host's clock, read only for that form); 0 when absent or unread.
    fn retry_after(self, now_s: impl FnOnce() -> u64) -> u64 {
        match self.retry_at_unix {
            Some(at) => at.saturating_sub(now_s()),
            None => self.retry_after_s,
        }
    }
}

/// A far end's head as `piece` reads it: its status, `Retry-After` and fields.
pub(crate) struct Head<'a> {
    pub status: u16,
    #[cfg(test)]
    pub retry_after_s: u64,
    /// `Retry-After` written as an HTTP-date: the Unix second it names.
    #[cfg(test)]
    pub retry_at_unix: Option<u64>,
    pub fields: Vec<(&'a str, &'a [u8])>,
}

/// The Unix second of an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`, RFC 9110 section 5.6.7), or
/// `None` for any other text.
fn imf_fixdate_unix(text: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut words = text.split_ascii_whitespace();
    let (day_name, day, month, year, clock, zone) = (
        words.next()?,
        words.next()?,
        words.next()?,
        words.next()?,
        words.next()?,
        words.next()?,
    );
    if words.next().is_some() || zone != "GMT" || !day_name.ends_with(',') {
        return None;
    }
    let day: i64 = day.parse().ok()?;
    let month = i64::try_from(MONTHS.iter().position(|m| *m == month)?).ok()? + 1;
    if year.len() != 4 || !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = year.parse().ok()?;
    let mut parts = clock.split(':');
    let hour: u64 = parts.next()?.parse().ok()?;
    let minute: u64 = parts.next()?.parse().ok()?;
    let second: u64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = u64::try_from(crate::calendar::epoch_days(year, month, day)?).ok()?;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Read only the status of a FROM_UPSTREAM P_HEAD without allocating a fields vector.
fn head_status_of(bytes: &[u8]) -> Result<u16, Fail> {
    let mut status = 0u16;
    for answer in Answers::new(bytes) {
        if let Answer::HeadStatus(code) = answer? {
            status = u16::try_from(code).unwrap_or(0);
        }
    }
    if status == 0 {
        return Err(Fail::failed_because(
            busbar_plugin_sdk::fail::failed::F_PROTOCOL,
            "the far end's head states no status",
        ));
    }
    Ok(status)
}

/// Read a FROM_UPSTREAM P_HEAD into a borrowed 16-field stack buffer (with heap fallback when
/// more than 16 fields arrive) and invoke `f` with `(meta, fields)`.
fn with_far_head<R>(
    bytes: &[u8],
    f: impl FnOnce(HeadMeta, crate::codec::protocol::HeadFields<'_>) -> Result<R, Fail>,
) -> Result<R, Fail> {
    const STACK: usize = 16;
    let mut meta = HeadMeta {
        status: 0,
        retry_after_s: 0,
        retry_at_unix: None,
    };
    let mut inline: [(&[u8], &[u8]); STACK] = [(b"", b""); STACK];
    let mut inline_len: usize = 0;
    let mut heap: Option<Vec<(&[u8], &[u8])>> = None;
    for answer in Answers::new(bytes) {
        match answer? {
            Answer::HeadStatus(code) => {
                meta.status = u16::try_from(code).unwrap_or(0);
            }
            Answer::Pair(name, value) => {
                if name.eq_ignore_ascii_case("retry-after") {
                    let text = std::str::from_utf8(value).ok().map(str::trim);
                    match text.and_then(|v| v.parse().ok()) {
                        Some(secs) => meta.retry_after_s = secs,
                        None => meta.retry_at_unix = text.and_then(imf_fixdate_unix),
                    }
                }
                let pair = (name.as_bytes(), value);
                if let Some(vec) = heap.as_mut() {
                    vec.push(pair);
                } else if inline_len < STACK {
                    inline[inline_len] = pair;
                    inline_len += 1;
                } else {
                    let mut vec = Vec::with_capacity(STACK * 2);
                    vec.extend_from_slice(&inline);
                    vec.push(pair);
                    heap = Some(vec);
                }
            }
            _ => {}
        }
    }
    if meta.status == 0 {
        return Err(Fail::failed_because(
            busbar_plugin_sdk::fail::failed::F_PROTOCOL,
            "the far end's head states no status",
        ));
    }
    match heap.as_deref() {
        Some(fields) => f(meta, fields),
        None => f(meta, &inline[..inline_len]),
    }
}

/// Read a FROM_UPSTREAM P_HEAD: H_STATUS, then PAIR* (and core's generic facts, skipped).
pub(crate) fn head_of(bytes: &[u8]) -> Result<Head<'_>, Fail> {
    let mut head = Head {
        status: 0,
        #[cfg(test)]
        retry_after_s: 0,
        #[cfg(test)]
        retry_at_unix: None,
        fields: Vec::new(),
    };
    for answer in Answers::new(bytes) {
        match answer? {
            Answer::HeadStatus(status) => {
                head.status = u16::try_from(status).unwrap_or(0);
            }
            Answer::Pair(name, value) => {
                #[cfg(test)]
                if name.eq_ignore_ascii_case("retry-after") {
                    let text = std::str::from_utf8(value).ok().map(str::trim);
                    match text.and_then(|v| v.parse().ok()) {
                        Some(secs) => head.retry_after_s = secs,
                        None => head.retry_at_unix = text.and_then(imf_fixdate_unix),
                    }
                }
                head.fields.push((name, value));
            }
            _ => {}
        }
    }
    if head.status == 0 {
        return Err(Fail::failed_because(
            busbar_plugin_sdk::fail::failed::F_PROTOCOL,
            "the far end's head states no status",
        ));
    }
    Ok(head)
}

/// The one REFUSAL core handed (render's arg, or P_EXHAUSTED's bytes).
#[derive(Debug)]
pub(crate) struct Refusal<'a> {
    pub status: u16,
    pub code: u32,
    pub text: &'a str,
}

/// Read the one REFUSAL record of `bytes`.
pub(crate) fn refusal_of(bytes: &[u8]) -> Result<Refusal<'_>, Fail> {
    for answer in Answers::new(bytes) {
        if let Answer::Refusal { status, code, text } = answer? {
            let text = std::str::from_utf8(text).map_err(|_| {
                Fail::refused_because(refused::R_INVALID, "a refusal's text is not UTF-8")
            })?;
            return Ok(Refusal {
                status: u16::try_from(status).unwrap_or(500),
                code,
                text,
            });
        }
    }
    Err(Fail::refused_because(
        refused::R_INVALID,
        "no REFUSAL record to render",
    ))
}

#[cfg(test)]
#[path = "tests/plane_tests.rs"]
mod tests;

/// Whether core marked this attempt as carrying the caller's own upstream credential
/// (`Target::flags()` has `plane::TGT_CALLER_OWNED` set).
fn target_caller_owned(flags: u32) -> bool {
    flags & plane::TGT_CALLER_OWNED != 0
}

/// Whether core admitted this request as a signed sender, the only caller the OpenAI webhook
/// receiver serves (every other `PlaneReq.auth` is the one 401): exactly `CALLER_SIGNED`, never a bit
/// test, so no other class number and no mix that holds its bits passes for a signature.
fn webhook_sender_admitted(auth: u32) -> bool {
    auth == plane::CALLER_SIGNED
}
