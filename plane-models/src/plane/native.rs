// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Native Interactions on the MIN-3 intents (IF §8.6 mapping rows, §12.4, §12.24; round 18
//! deferred FORWARD). Provider semantics stay here; ownership, billing, recovery and prices are core's:
//!
//! - **Create** (`POST /v1beta/interactions`): the model must be opted in (`interactions.models`). The
//!   plane opens durable work for the run (WORK(WORK_OPEN): its poll target on the ROUTE_RECOVERY route
//!   and the run's lifetime, [`RUN_LIFETIME_S`]) before any paid send; refused = 503, no dispatch (fail
//!   closed). The work reference core answers is the RUN ID: core binds the payer to it, the plane never
//!   sees or states a payer. The deferred FORWARD naming the model (and, for a continuation, pinning the
//!   original member) rides beside the WORK_OPEN: core holds the work until it admits the unit, once, on
//!   the walk stated before it; the paid send waits for the run id (a member reached first is declined).
//!   A create the plane will not serve names its model to core first (FORWARD, W_MEMBER, nothing else):
//!   only a body whose model cannot be read is refused before core judged the model; any other refusal
//!   is held, every member core admits is declined unsent, and the caller reads it when the walk ends.
//! - **Stored operations** (GET, DELETE, `:cancel` by interaction id) and **continuations**
//!   (`previous_interaction_id`): LOOKUP(LK_CALLER) of the stored record; a miss (another caller's
//!   interaction misses by scope) = 404, before any usage is read. The deferred FORWARD pins the member
//!   that created it (W_UPSTREAM): a stored operation never fails over.
//! - **Recovery polls** (core's scheduler on ROUTE_RECOVERY, RQ_RECOVERY, `PlaneReq.work`): WORK(WORK_FIND)
//!   confirms the work and its target, LOOKUP reads the intent's record, and a create whose provider id was
//!   never learned is refused (automatic resubmission is forbidden). Otherwise the poll retrieves the run
//!   while core's work is live, whatever the plane's record says (core settles the work, not the plane).
//! - **Usage**: whichever answer reads a terminal snapshot with complete usage (the create's, a caller's
//!   GET or resumed stream, or a recovery poll) states its components as LEDGER rows by class plus ONE
//!   RUN_USAGE naming the run (the record's `work`) and the snapshot's evidence digest. The answer does not
//!   wait: core bills the run once by its receipt, and settles the work when the receipt commits. A
//!   terminal snapshot whose usage cannot be read states the usage-unread mark (LEDGER_UNREAD), never an
//!   estimate and never zero as if read; the run stays open for a later read or core's ceiling.
//!   A run's statement (its LEDGER rows and RUN_USAGE) is one unit: staged whole, then handed to the
//!   answer in one `Writer::put_records`, so a row never leaves without its RUN_USAGE.
//! - **A create that does not succeed**: only a definite provider refusal (a 4xx other than 408)
//!   proves the provider started nothing: the create's own run (a continuation's too: it is new work)
//!   is closed with an empty final. An ambiguous answer (a 408, a 5xx, a far end cut, a stream the
//!   plane cannot follow, a 2xx naming no valid id) proves nothing: a run whose provider id the
//!   plane learned stays open for a later read or core's ceiling; one whose provider never named it
//!   can never be read, so it settles at zero WITH the unread mark at once (empty RUN_USAGE plus
//!   LEDGER_UNREAD, one statement). A crash after the paid send and before the provider id is
//!   published leaves a recorded run with no provider id: core closes it at its ceiling with the
//!   unread mark (the published crash loss of one in-flight unit; designer 1A (b)).
//! - **A failed record publication**: the held answer is dropped whole, its request fee included
//!   (R13), but the run's statement it carried rides the failure answer: RUN_USAGE is keyed by core's
//!   work id, not by the plane's index, so a finished run's bill is never dropped with the index.
//! - **A caller that leaves**: the notice (P_CLIENT_GONE, a detached session's) is no answer to anything
//!   this session asked and changes nothing: the run, its record and its bill are not the caller's
//!   connection. Whatever is still owed when core ends the session is stated by [`Native::end`].
//! - **Request fee**: every caller answer that opens under a success status (create, GET, cancel,
//!   DELETE, whole or streamed) states `per_request` 1 once, by the relay's rule (`fee_incurred`); it is
//!   the request's, never the run's usage, and stays on the unit beside any RUN_USAGE. A recovery poll
//!   (RQ_RECOVERY) and a refused or failed answer state none.
//!
//! Records (the plane's namespace, scoped to the caller by core): `ix/<interaction id>` and
//! `in/<intent>` hold the frozen [`Record`] (format 2: the run id, no custody scope). An ambiguous
//! public index counts unresolved public claims.

use busbar_plugin_sdk::fail::{failed, refused, Fail};
use busbar_plugin_sdk::host::{Digest, Hash, HostExt as _};
use busbar_plugin_sdk::plane;
use busbar_plugin_sdk::secure::SecureVec;
use busbar_plugin_sdk::typed::plane::{Answer, Answers, Body, Out, Req, Sink, Staged, Target};
use busbar_plugin_sdk::typed::{Ctx, Full};
use serde::{Deserialize, Serialize};

use crate::codec::wire::stage::wipe_vec;
use crate::describe::{self, id};
use crate::exchange::attempt::{self, FarRequest};
use crate::exchange::refuse::{self, Rendered};
use crate::exchange::reply::extend_wiped;
use crate::host::PlaneHost;
use crate::observations::inline::Inline;
use crate::observations::interactions::{
    self, Binding, Create, Evidence, Normalized, Observation, Operation, Unserved, MAX_ID,
};
use crate::observations::native_request::{self, Continuation, NativeModel};
use crate::observations::native_stream::{NativeStream, StreamFrame, StreamIssue, StreamMode};
use crate::observations::profiles;
use crate::settings::Settings;

mod index;
use self::index::{Change, Publication};

use super::lane;
use super::{put_audit, put_rendered, put_respond, WipedAnswer};

use crate::codec::registry::INTERACTIONS_DIALECT;
/// The largest buffered provider answer.
const MAX_RESPONSE: usize = 1024 * 1024;
/// The refusal of every native operation while no model is opted in.
const NOT_ENABLED: &str = "native interactions are not enabled";
/// The recovery poll target prefix ([`crate::codec::ir::surface::RECOVERY_PATH`]).
const RECOVERY_PREFIX: &str = "/_busbar/llm/interactions/";
/// The record key prefixes.
const KEY_INTERACTION: &str = "ix/";
const KEY_INTENT: &str = "in/";
/// A record of a run still in flight never expires; a settled one is kept this long (seconds).
/// "Settled" is the plane's own record state; core owns the run's billing and settles its work.
const SETTLED_TTL_S: u64 = 30 * 24 * 3_600;
/// The audit action of an answer whose usage could not be settled (outcome `degraded`).
const USAGE_UNRESOLVED: &str = "interaction.usage_unresolved";
/// A create whose run core did not record (no WORK reference): no paid send.
const NO_RUN: &str = "host durable run recovery is required";
const DELETE_PENDING: &str = "provider deletion outcome requires reconciliation";
const DELETE_UNAVAILABLE: &str = "could not reserve the original interaction for deletion";
const DELETED_RECOVERY: &str =
    "provider interaction was deleted; original accounting requires reconciliation";
/// Intent ids (`check`) this module states.
const CHECK_WORK: u32 = 1;
/// The run's lifetime stated at WORK_OPEN (seconds): core follows the work this long, then closes the run
/// once with its own usage-unread mark (expired: core's word, never on the wire). Core refuses 0 and
/// anything above `plane::RUN_LIFETIME_MAX_S` (30 days; BUSBAR-7116). A provider fact (how long a run and
/// its stored snapshot can stay readable), not an operator setting.
pub(crate) const RUN_LIFETIME_S: u32 = 7 * 24 * 3_600;
const _: () = assert!(RUN_LIFETIME_S >= 1 && RUN_LIFETIME_S <= plane::RUN_LIFETIME_MAX_S);
/// The record format this plane writes (2: the run id `work`, no custody scope).
const RECORD_V: u32 = 2;
/// A WK_REF is at most this many bytes (§12.24): core's one bound, `plane::WK_REF_MAX`.
const MAX_WORK_REF: usize = plane::WK_REF_MAX;
/// The `Normalized::Pending` reason of a run that has not reached a terminal snapshot: not unresolved,
/// just not final yet.
const NOT_TERMINAL: &str = "run has no authoritative terminal snapshot";

/// Provider content and economic settlement have independent lifetimes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Content {
    /// Legacy records did not retain a private content tombstone.
    #[default]
    Untracked,
    Bound,
    Deleted,
    /// Deletion was confirmed while the original usage was outstanding. A later final
    /// observation alone is insufficient to release this record's retention.
    DeletedWithPendingUsage,
}

impl Content {
    fn deleted(self) -> bool {
        matches!(self, Self::Deleted | Self::DeletedWithPendingUsage)
    }

    fn untracked(&self) -> bool {
        *self == Self::Untracked
    }
}

/// A deletion may have left the process. Keep its original retention until its outcome is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DeleteIntent {
    generation: String,
    unsettled: bool,
}

/// One stored record (`ix/<id>`, `in/<intent>`), format 2: the run it is (core's work reference), the
/// binding it was created under, which member served it, and where it stands. Who pays is core's: the
/// record names no payer and no custody scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    /// Record format ([`RECORD_V`]).
    pub v: u32,
    /// The route entry (the model the caller named) the run was created on.
    pub model: String,
    /// The configured member that served it.
    pub upstream: String,
    /// The model the far end was sent.
    pub wire_model: String,
    /// The provider account namespace frozen at creation.
    pub account_namespace: String,
    /// The provider service tier frozen at creation.
    pub pricing_mode: String,
    /// The run id: the work reference (WK_REF text form) core answered to this run's WORK_OPEN. Its
    /// final usage is stated under this id (RUN_USAGE), by whichever request reads it.
    pub work: String,
    /// The provider interaction id (empty before the provider answered).
    #[serde(default)]
    pub id: String,
    /// The durable-work intent the run was created under.
    #[serde(default)]
    pub intent: String,
    /// Generation of the public ambiguity marker counting this private intent's live claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_generation: Option<String>,
    /// The operation allowed to issue a single provider DELETE for this binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_intent: Option<DeleteIntent>,
    /// A confirmed deletion prevents further provider retrieval through this intent.
    #[serde(default, skip_serializing_if = "Content::untracked")]
    pub content: Content,
    /// `live`, `final` (its final usage was stated) or `deleted`.
    pub state: String,
}

impl Record {
    /// The binding this record pins, for the attempt's checks and the usage normalizer.
    fn binding(&self) -> Result<Binding, &'static str> {
        let classes = profiles::text_classes(&self.pricing_mode)?;
        // An empty run id reads as a binding but bills nothing: every check of a run refuses it.
        if self.work.len() > MAX_WORK_REF {
            return Err("invalid stored run");
        }
        Ok(Binding {
            run: self.work.clone(),
            account_namespace: Inline::new(&self.account_namespace)
                .ok_or("invalid stored account namespace")?,
            route_entry: Inline::new(&self.model).ok_or("invalid stored model")?,
            model: Inline::new(&self.wire_model).ok_or("invalid stored model")?,
            pricing_mode: std::borrow::Cow::Owned(self.pricing_mode.clone()),
            usage_schema: std::borrow::Cow::Borrowed(interactions::USAGE_SCHEMA),
            input_class: classes.input,
            cache_read_class: classes.cache_read,
            output_class: classes.output,
            tool_use_class: None,
            priced_classes: std::borrow::Cow::Borrowed(profiles::priced_classes(
                &self.pricing_mode,
            )?),
        })
    }

    fn settled(&self) -> bool {
        self.state != "live"
    }
}

/// Where a native session stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// A create waits for its work (P_WORK).
    Opening,
    /// A stored operation or continuation waits for its record (P_LOOKUP).
    Lookup,
    /// A recovery poll waits for its work (P_WORK).
    FindWork,
    /// A recovery poll waits for its intent's record (P_LOOKUP).
    FindIntent(Inline<64>),
    /// A legacy private row did not record deletion. Check its original public singleton.
    FindLegacyContent,
    /// Reads the public and private snapshots for the deletion reservation.
    ReadDelete,
    /// The first FORWARD accompanied the reservation. No head is allowed before APPLIED.
    ArmingDelete,
    /// This session owns the reservation and has not supplied a DELETE head.
    DeleteReady,
    /// A create the plane refuses named its model: core judges it first, and every member it admits is
    /// declined unsent, so the caller reads the plane's refusal only once core admitted the model.
    Refusing,
    /// Forwarded: the far end's answer is read.
    Forwarded,
    /// The client's answer is written.
    Done,
}

/// One native Interactions session.
pub struct Native {
    op: Operation,
    create: Option<Create>,
    body: bytes::Bytes,
    recovery: bool,
    stage: Stage,
    caller: Vec<(String, Vec<u8>)>,
    /// The record a stored operation, continuation or recovery found.
    found: Option<Record>,
    /// This run's record (a create's, once its work is open; a stored run's, as found).
    record: Option<Record>,
    publication: Option<Box<Publication>>,
    change: Option<Change>,
    /// A create bound its provider id and stated its final usage in the same answer: once the bind
    /// commits, the record also moves to `final`.
    finalize: bool,
    /// The work reference core answered (a create's WORK_OPEN) or polled (a recovery's `PlaneReq.work`).
    work_ref: Option<String>,
    /// What the far end answered.
    status: u16,
    fields: Vec<(String, Vec<u8>)>,
    response: Vec<u8>,
    stream: Option<Box<StreamState>>,
    /// A refusal the plane kept for the caller should core's walk end without a member it can send to.
    refused: Option<Rendered>,
    /// A create's refusal (status, why), held until core admitted the model it names ([`Stage::Refusing`]).
    judged: Option<(u16, &'static str)>,
    /// The request fee is this session's to state: a billed route (`route_bills`) and a caller's request,
    /// never a recovery poll (RQ_RECOVERY: core's read of a run, not a caller's request).
    bills: bool,
    /// The run statement the answer now held carries (its LEDGER rows and RUN_USAGE, as staged): should
    /// that answer's record publication fail, this alone rides the failure answer, never its fee.
    statement: Option<Staged>,
}

/// The far end's buffered answer and the caller's own head values are wiped whole when the session ends,
/// on every path (the body it keeps is wiped by its owner, [`kept_body`]; a held answer by [`Staged`]).
impl Drop for Native {
    fn drop(&mut self) {
        wipe_vec(&mut self.response);
        for (_, value) in &mut self.caller {
            wipe_vec(value);
        }
    }
}

/// A streamed answer's state.
struct StreamState {
    parser: Option<NativeStream>,
    frames: Vec<StreamFrame>,
    prelude: Vec<u8>,
    terminal: Vec<u8>,
    created: Option<Inline<MAX_ID>>,
    head_sent: bool,
}

/// The frames a stream still holds are wiped whole when it ends, is cut or is given up on.
impl Drop for StreamState {
    fn drop(&mut self) {
        wipe_vec(&mut self.prelude);
        wipe_vec(&mut self.terminal);
        for frame in &mut self.frames {
            wipe_vec(&mut frame.wire);
        }
    }
}

/// The live frames of one piece on their way into the answer: each wiped whole once this is dropped, on
/// every path out.
#[derive(Default)]
struct LiveFrames(Vec<Vec<u8>>);

impl Drop for LiveFrames {
    fn drop(&mut self) {
        for wire in &mut self.0 {
            wipe_vec(wire);
        }
    }
}

/// A gemini error envelope answered by the plane itself.
fn refusal(host: &PlaneHost<'_>, status: u16, message: &str) -> Rendered {
    let kind = match status {
        404 => crate::codec::protocol::KIND_NOT_FOUND,
        400 => crate::codec::protocol::KIND_INVALID_REQUEST,
        _ => crate::codec::protocol::KIND_OVERLOADED,
    };
    refuse::render(host, INTERACTIONS_DIALECT, status, kind, message, 0)
}

/// 1.5.5's fail-closed answer: 503 in Gemini's `UNAVAILABLE` shape.
fn unavailable(message: &str) -> Rendered {
    let body = serde_json::to_vec(
        &serde_json::json!({"error":{"code":503,"status":"UNAVAILABLE","message":message}}),
    )
    .unwrap_or_default();
    Rendered {
        status: 503,
        fields: vec![(
            "content-type".to_owned(),
            crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
        )],
        body,
    }
}

/// The class name of a declared class index (the 1.5.5 billable-class order: the four token classes, then
/// the native tier classes from [`profiles::FIRST_CLASS`]).
fn class_name(index: u32) -> Option<&'static str> {
    let index = usize::try_from(index).ok()?;
    if let Some(name) = describe::TOKEN_CLASSES.get(index) {
        return Some(name);
    }
    profiles::CLASSES
        .get(index.checked_sub(profiles::FIRST_CLASS)?)
        .copied()
}

/// Core writes this fact only if no attempt of the exhausted walk sent a request.
fn walk_unsent(bytes: &[u8]) -> Result<bool, Fail> {
    use busbar_plugin_sdk::fail::{fact::FACT_UNSENT, unsent};
    for answer in Answers::new(bytes) {
        if let Answer::Fact(key, value) = answer? {
            if key == FACT_UNSENT {
                return Ok(
                    (u64::from(unsent::UN_NO_ATTEMPT)..=u64::from(unsent::UN_OPEN_REFUSED))
                        .contains(&value),
                );
            }
        }
    }
    Ok(false)
}

/// One record key: `prefix` then `name`.
fn key(prefix: &str, name: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(prefix.len() + name.len());
    key.extend_from_slice(prefix.as_bytes());
    key.extend_from_slice(name.as_bytes());
    key
}

/// LOOKUP(LK_CALLER) of one key.
fn put_lookup(out: &mut Out<'_, '_>, key: &[u8]) -> Result<(), Fail> {
    out.lookup(plane::LK_CALLER, 1, key)?;
    Ok(())
}

/// STORE(LK_CALLER) of one record.
fn put_store(out: &mut Out<'_, '_>, key: &[u8], record: &Record) -> Result<(), Fail> {
    let value = serde_json::to_vec(record).map_err(|_| Fail::failed(failed::F_INTERNAL))?;
    u32::try_from(key.len()).map_err(|_| Fail::failed(failed::F_LIMIT))?;
    let ttl_s = if record.settled() { SETTLED_TTL_S } else { 0 };
    out.store(plane::LK_CALLER, ttl_s, key, &value)?;
    Ok(())
}

/// One nested text of a WORK intent.
enum WorkText<'a> {
    Ref(&'a str),
    Target(&'a str),
}

/// WORK(op) with its nested texts and, for WORK_OPEN, the run's lifetime in seconds (nested
/// WK_LIFETIME, U32Rec).
/// Object-safe sink for native sessions: collapses `Out` and `Staged` callers onto one compiled
/// body instead of monomorphizing the 15 session handlers twice at `opt-level = 3`.
trait NativeSink {
    fn sink_body(&mut self, bytes: &[u8]) -> Result<(), Full>;
    fn sink_body_parts(&mut self, parts: &[&[u8]]) -> Result<(), Full>;
    fn sink_end(&mut self) -> Result<(), Full>;
    fn sink_ledger_unread(&mut self, reason: u8) -> Result<(), Full>;
    fn sink_staged(&mut self, staged: &Staged) -> Result<(), Full>;
    fn sink_work(&mut self, check: u32, op: u32, tail: &Staged) -> Result<(), Full>;
    fn sink_rendered(&mut self, rendered: &Rendered) -> Result<(), Full>;
    fn sink_respond(&mut self, status: u16, fields: &[(String, Vec<u8>)]) -> Result<(), Full>;
    fn sink_audit(&mut self, verdict: u32, action: &str, parts: &[&str]) -> Result<(), Full>;
    fn sink_fee(&mut self, fee: bool) -> Result<(), Full>;
    fn sink_store(&mut self, ttl_s: u64, key: &[u8], value: &[u8]) -> Result<(), Full>;
}

impl<T: Sink> NativeSink for T {
    fn sink_body(&mut self, bytes: &[u8]) -> Result<(), Full> {
        Sink::body(self, bytes)
    }

    fn sink_body_parts(&mut self, parts: &[&[u8]]) -> Result<(), Full> {
        Sink::body_parts(self, parts)
    }

    fn sink_end(&mut self) -> Result<(), Full> {
        Sink::end(self)
    }

    fn sink_ledger_unread(&mut self, reason: u8) -> Result<(), Full> {
        Sink::ledger_unread(self, reason)
    }

    fn sink_staged(&mut self, staged: &Staged) -> Result<(), Full> {
        Sink::staged(self, staged)
    }

    fn sink_work(&mut self, check: u32, op: u32, tail: &Staged) -> Result<(), Full> {
        Sink::work(self, check, op, tail)
    }

    fn sink_rendered(&mut self, rendered: &Rendered) -> Result<(), Full> {
        put_rendered(self, rendered)
    }

    fn sink_respond(&mut self, status: u16, fields: &[(String, Vec<u8>)]) -> Result<(), Full> {
        put_respond(self, status, fields)
    }

    fn sink_audit(&mut self, verdict: u32, action: &str, parts: &[&str]) -> Result<(), Full> {
        put_audit(self, verdict, action, parts)
    }

    fn sink_fee(&mut self, fee: bool) -> Result<(), Full> {
        super::put_usage_rows(self, &[], fee)
    }

    fn sink_store(&mut self, ttl_s: u64, key: &[u8], value: &[u8]) -> Result<(), Full> {
        Sink::store(self, plane::LK_CALLER, ttl_s, key, value)
    }
}

impl dyn NativeSink + '_ {
    #[inline(never)]
    fn body(&mut self, bytes: &[u8]) -> Result<(), Full> {
        self.sink_body(bytes)
    }

    #[inline(never)]
    fn body_parts(&mut self, parts: &[&[u8]]) -> Result<(), Full> {
        self.sink_body_parts(parts)
    }

    #[inline(never)]
    fn end(&mut self) -> Result<(), Full> {
        self.sink_end()
    }

    #[inline(never)]
    fn ledger_unread(&mut self, reason: u8) -> Result<(), Full> {
        self.sink_ledger_unread(reason)
    }

    #[inline(never)]
    fn staged(&mut self, staged: &Staged) -> Result<(), Full> {
        self.sink_staged(staged)
    }

    #[inline(never)]
    fn work(&mut self, check: u32, op: u32, tail: &Staged) -> Result<(), Full> {
        self.sink_work(check, op, tail)
    }

    #[inline(never)]
    fn rendered(&mut self, rendered: &Rendered) -> Result<(), Full> {
        self.sink_rendered(rendered)
    }

    #[inline(never)]
    fn respond(&mut self, status: u16, fields: &[(String, Vec<u8>)]) -> Result<(), Full> {
        self.sink_respond(status, fields)
    }

    #[inline(never)]
    fn audit(&mut self, verdict: u32, action: &str, parts: &[&str]) -> Result<(), Full> {
        self.sink_audit(verdict, action, parts)
    }

    #[inline(never)]
    fn fee(&mut self, fee: bool) -> Result<(), Full> {
        self.sink_fee(fee)
    }

    /// STORE(LK_CALLER) of one record, kept `ttl_s` seconds.
    #[inline(never)]
    fn store(&mut self, ttl_s: u64, key: &[u8], value: &[u8]) -> Result<(), Full> {
        self.sink_store(ttl_s, key, value)
    }
}

fn put_work(
    out: &mut dyn NativeSink,
    op: u32,
    texts: &[WorkText<'_>],
    lifetime_s: Option<u32>,
) -> Result<(), Fail> {
    let mut tail = Staged::new();
    for text in texts {
        match text {
            WorkText::Ref(reference) => tail.wk_ref(reference)?,
            WorkText::Target(target) => tail.wk_target(target)?,
        }
    }
    if let Some(seconds) = lifetime_s {
        tail.wk_lifetime(seconds)?;
    }
    out.work(CHECK_WORK, op, &tail)?;
    Ok(())
}

/// A run's final usage, stated once per answer: one LEDGER row per class (the components of one class
/// summed, since USAGE is one running total per class: thoughts bill on the output class), then ONE
/// RUN_USAGE naming the run and the SHA-256 of the snapshot the usage was read from. Core bills these
/// rows to the run's payer, never to the stating request, exactly once by the run's receipt.
///
/// All or nothing: the statement is staged whole ([`run_statement`]) and handed to `out` in one
/// [`put_statement`]; on any failure `out` is untouched. A LEDGER row that left without its RUN_USAGE
/// would bill the answering request, and the open run would be billed again by its next read. Returns
/// the statement, for the session to keep while its answer is held.
fn put_run_usage(
    h: Ctx<'_>,
    out: &mut dyn NativeSink,
    run: &str,
    rows: &[Observation],
    evidence: &[u8],
) -> Result<Staged, Fail> {
    let staged = run_statement(h, run, rows, evidence)?;
    put_statement(out, &staged)?;
    Ok(staged)
}

/// [`put_run_usage`]'s statement, staged: every class checked, every row and the RUN_USAGE written to
/// its own buffer and the digest taken before anything reaches an answer.
fn run_statement(
    h: Ctx<'_>,
    run: &str,
    rows: &[Observation],
    evidence: &[u8],
) -> Result<Staged, Fail> {
    let mut staged = Staged::new();
    let mut classes = std::collections::BTreeMap::new();
    for row in rows {
        for (class, count) in &row.counts {
            let total = classes
                .entry(*class)
                .or_insert(busbar_plugin_sdk::count::Count::ZERO);
            *total = total
                .checked_add(*count)
                .map_err(|_| Fail::failed(failed::F_LIMIT))?;
        }
    }
    for (class, count) in &classes {
        let Some(name) = class_name(*class) else {
            return Err(Fail::failed_because(
                failed::F_INTERNAL,
                "a final usage class is not declared",
            ));
        };
        let total_micros =
            u64::try_from(count.micros()).map_err(|_| Fail::failed(failed::F_LIMIT))?;
        staged.ledger(name, total_micros)?;
    }
    let mut digest = Digest::empty();
    h.services()
        .digest_into(Hash::Sha256, evidence, &mut digest)?;
    let mut tail = Staged::new();
    // The run id rides WK_REF (the reference core answered at WORK_OPEN); the digest is recorded,
    // never compared: the receipt is (run, class, count) only.
    tail.wk_ref(run)?;
    tail.ru_evidence(digest.as_slice())?;
    staged.run_usage(&tail)?;
    Ok(staged)
}

/// The one hand-off of a staged statement (LEDGER rows and their RUN_USAGE, or an empty final and its
/// unread mark) to an answer: ONE append, room for every record checked first, so a writer that fills
/// between two records takes none of them (a LEDGER row never leaves without its RUN_USAGE).
fn put_statement(out: &mut dyn NativeSink, staged: &Staged) -> Result<(), Fail> {
    out.staged(staged)?;
    Ok(())
}

/// The one form of "this usage could not be read" (LEDGER_UNREAD, reason LU_UNREADABLE: a terminal
/// snapshot the plane read whose usage it cannot state, or a create whose provider never named its run,
/// settled at zero beside it): never an estimate, never a zero stated as if read. LU_TRUNCATED is not
/// this plane's to state for a run: a cut answer of a named run leaves the run readable later.
fn put_unread(out: &mut dyn NativeSink) -> Result<(), Fail> {
    out.ledger_unread(crate::ledger::LU_UNREADABLE)?;
    Ok(())
}

/// The core answers one FROM_CORE piece carries.
#[derive(Default)]
struct CoreAnswers {
    work: Option<(u32, u32, Option<String>, Option<String>)>,
    hit: Option<Vec<u8>>,
}

fn read_core(bytes: &[u8]) -> Result<CoreAnswers, Fail> {
    let mut answers = CoreAnswers::default();
    for answer in Answers::new(bytes) {
        match answer? {
            Answer::WorkAns {
                status,
                state,
                nested,
                ..
            } => {
                let (mut reference, mut target) = (None, None);
                for inner in nested {
                    match inner? {
                        Answer::WkRef(text) => reference = Some(text.to_owned()),
                        Answer::WkTarget(text) => target = Some(text.to_owned()),
                        _ => {}
                    }
                }
                answers.work = Some((status, state, reference, target));
            }
            Answer::LookupHit {
                lookup: 0, value, ..
            } => answers.hit = Some(value.to_vec()),
            _ => {}
        }
    }
    Ok(answers)
}

/// Start one native request (see the module doc).
pub fn request(
    h: Ctx<'_>,
    settings: &Settings,
    req: &Req<'_>,
    lent: Body<'_>,
    out: &mut Out<'_, '_>,
) -> Result<Native, Fail> {
    let body = lent.get();
    let host = PlaneHost::new(h);
    let caller: Vec<(String, Vec<u8>)> = req
        .headers()
        .map(|(name, value)| (name.to_owned(), value.to_vec()))
        .collect();
    let mut native = Native {
        op: Operation::Create,
        create: None,
        body: bytes::Bytes::new(),
        recovery: false,
        stage: Stage::Done,
        caller,
        found: None,
        record: None,
        publication: None,
        change: None,
        finalize: false,
        work_ref: None,
        status: 0,
        fields: Vec::new(),
        response: Vec::new(),
        stream: None,
        refused: None,
        judged: None,
        bills: super::route_bills(req.route()) && req.flags() & plane::RQ_RECOVERY == 0,
        statement: None,
    };
    let enabled = !settings.native.models.is_empty();
    if req.route() == id::RECOVERY {
        if !enabled {
            put_rendered(out, &refusal(&host, 400, NOT_ENABLED))?;
            return Ok(native);
        }
        let work = req.work();
        if req.flags() & plane::RQ_RECOVERY == 0 || work.is_empty() || work.len() > MAX_WORK_REF {
            put_rendered(out, &refusal(&host, 400, "invalid native recovery poll"))?;
            return Ok(native);
        }
        native.recovery = true;
        native.op = Operation::Get {
            id: String::new(),
            stream: false,
            last_event_id: None,
        };
        put_work(out, plane::WORK_FIND, &[WorkText::Ref(work)], None)?;
        native.work_ref = Some(work.to_owned());
        native.stage = Stage::FindWork;
        return Ok(native);
    }
    let target = super::target_of(req);
    let op = match interactions::operation(req.method(), &target) {
        Ok(op) => op,
        Err(message) => {
            let message = if enabled { message } else { NOT_ENABLED };
            put_rendered(out, &refusal(&host, 400, message))?;
            return Ok(native);
        }
    };
    native.op = op.clone();
    match &op {
        Operation::Create => {
            // The model is read and named to core before anything else in the body is judged: a body
            // whose model cannot be read is the one refusal answered first.
            let arrival = match interactions::arrive(body) {
                Ok(arrival) => arrival,
                Err(message) => {
                    put_rendered(out, &refusal(&host, 400, message))?;
                    return Ok(native);
                }
            };
            let served = match arrival {
                Err(Unserved { model, .. })
                | Ok(interactions::CreateRequest {
                    create: Create { model, .. },
                    ..
                }) if !enabled => Err(Unserved {
                    model,
                    why: NOT_ENABLED,
                }),
                Err(unserved) => Err(unserved),
                Ok(read) => match settings.native.models.get(read.create.model.as_str()) {
                    Some(opt_in) => {
                        let model = read.create.model;
                        read.prompt()
                            .map(|prompt| (read.create, prompt, opt_in))
                            .map_err(|why| Unserved { model, why })
                    }
                    None => Err(Unserved {
                        model: read.create.model,
                        why: "native model is not enabled",
                    }),
                },
            };
            let (create, prompt, opt_in) = match served {
                Ok(served) => served,
                Err(unserved) => {
                    native.refuse_admitted(unserved.model.as_str(), 400, unserved.why, out)?;
                    return Ok(native);
                }
            };
            if req.flags() & plane::RQ_PROJECT != 0 {
                // The stored predecessor of a continuation is outside the text supplied on this request.
                let view = super::project::from_ir(
                    &prompt,
                    create.previous_interaction_id.is_none(),
                    create.stream,
                );
                super::put_projection(out, create.model.as_str(), &view)?;
            }
            // SR5c: core lent the body past the call: keep that memory, not a copy.
            let held = lent.hold().map(bytes::Bytes::from_owner);
            native.body = kept_body(body, held);
            let opt_in = opt_in.clone();
            let previous = create.previous_interaction_id;
            native.create = Some(create);
            match previous {
                Some(previous) => {
                    put_lookup(out, &key(KEY_INTERACTION, previous.as_str()))?;
                    native.stage = Stage::Lookup;
                }
                None => native.open(h, &opt_in, out)?,
            }
        }
        Operation::Get { id, .. } | Operation::Cancel { id } | Operation::Delete { id } => {
            if !enabled {
                put_rendered(out, &refusal(&host, 400, NOT_ENABLED))?;
                return Ok(native);
            }
            if !body.is_empty() {
                put_rendered(
                    out,
                    &refusal(
                        &host,
                        400,
                        "stored interaction operation does not accept a body",
                    ),
                )?;
                return Ok(native);
            }
            put_lookup(out, &key(KEY_INTERACTION, id))?;
            native.stage = Stage::Lookup;
        }
    }
    Ok(native)
}

impl Native {
    /// A create's durable work (the run id and its lifetime), before any paid send.
    fn open(
        &mut self,
        h: Ctx<'_>,
        opt_in: &NativeModel,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let Some(create) = &self.create else {
            return Err(Fail::failed(failed::F_INTERNAL));
        };
        let profile =
            native_request::check_create_profile(opt_in, create, &self.body).and_then(|()| {
                match &self.found {
                    Some(previous) => {
                        native_request::check_binding_profile(opt_in, &previous.binding()?)
                    }
                    None => Ok(()),
                }
            });
        if let Err(why) = profile {
            // Keep the requested model, streaming want and original continuation member
            // for core's admission. Every admitted candidate is declined without a head.
            self.forward(out)?;
            self.judged = Some((400, why));
            self.stage = Stage::Refusing;
            return Ok(());
        }
        let intent = busbar_plugin_sdk::codec::hex_lower(&h.services().random::<32>()?);
        let mut poll = String::with_capacity(RECOVERY_PREFIX.len() + intent.len());
        poll.push_str(RECOVERY_PREFIX);
        poll.push_str(&intent);
        // The tier must name priced classes; core proves their prices at config apply, not per request.
        profiles::priced_classes(create.pricing_mode)
            .map_err(|why| Fail::refused_because(refused::R_INVALID, why))?;
        put_work(
            out,
            plane::WORK_OPEN,
            &[WorkText::Target(&poll)],
            Some(RUN_LIFETIME_S),
        )?;
        self.record = Some(Record {
            v: RECORD_V,
            model: create.model.as_str().to_owned(),
            upstream: String::new(),
            wire_model: String::new(),
            account_namespace: opt_in.account_namespace.clone(),
            pricing_mode: create.pricing_mode.to_owned(),
            work: String::new(),
            id: String::new(),
            intent,
            claim_generation: None,
            delete_intent: None,
            content: Content::Untracked,
            state: "live".to_owned(),
        });
        // The walk rides beside the work: core holds the WORK_OPEN until it admits the unit, and admits it
        // once, on the walk stated before it. The paid send waits for the run id ([`Native::upstream`]).
        self.forward(out)?;
        self.stage = Stage::Opening;
        Ok(())
    }

    /// A create the plane will not serve: name its model to core (FORWARD, W_MEMBER) and hold the refusal.
    /// Core judges the model first; a member it admits is declined unsent ([`Native::upstream`]) and the
    /// caller reads this refusal when the walk ends. A model core does not admit is core's answer alone.
    fn refuse_admitted(
        &mut self,
        model: &str,
        status: u16,
        why: &'static str,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        out.forward(0)?;
        out.fact_text(plane::W_MEMBER, model)?;
        self.judged = Some((status, why));
        self.stage = Stage::Refusing;
        Ok(())
    }

    /// The deferred FORWARD: the model, the stream want, and the member pin of a stored run.
    fn forward(&mut self, out: &mut Out<'_, '_>) -> Result<(), Fail> {
        let streaming = match &self.op {
            Operation::Create => self.create.as_ref().is_some_and(|c| c.stream),
            Operation::Get { stream, .. } => *stream,
            _ => false,
        };
        let flags = if streaming { plane::FWD_STREAM } else { 0 };
        out.forward(flags)?;
        let model = self
            .found
            .as_ref()
            .map(|r| r.model.as_str())
            .or_else(|| self.record.as_ref().map(|r| r.model.as_str()))
            .or_else(|| self.create.as_ref().map(|create| create.model.as_str()))
            .unwrap_or_default();
        if !model.is_empty() {
            out.fact_text(plane::W_MEMBER, model)?;
        }
        if streaming {
            out.fact(plane::W_STREAM, 1)?;
        }
        if let Some(found) = &self.found {
            if !found.upstream.is_empty() {
                out.fact_text(plane::W_UPSTREAM, &found.upstream)?;
            }
        }
        self.stage = Stage::Forwarded;
        Ok(())
    }

    fn forward_stored(&mut self, h: Ctx<'_>, out: &mut Out<'_, '_>) -> Result<(), Fail> {
        if !matches!(self.op, Operation::Delete { .. }) {
            return self.forward(out);
        }
        let row = self
            .record
            .as_mut()
            .ok_or_else(|| Fail::failed(failed::F_INTERNAL))?;
        if row.intent.is_empty() {
            return self.answer(out, &unavailable(DELETE_UNAVAILABLE));
        }
        row.delete_intent = Some(DeleteIntent {
            generation: busbar_plugin_sdk::codec::hex_lower(&h.services().random::<32>()?),
            unsettled: !row.settled(),
        });
        let publication = Publication::new(Change::ArmDelete, row.clone(), Staged::new(), false);
        publication.lookup(out)?;
        self.publication = Some(Box::new(publication));
        self.stage = Stage::ReadDelete;
        Ok(())
    }

    /// Answer the client now and end the session's work.
    fn answer(&mut self, out: &mut dyn NativeSink, rendered: &Rendered) -> Result<(), Fail> {
        out.rendered(rendered)?;
        self.stage = Stage::Done;
        Ok(())
    }

    /// One piece of a native session.
    #[allow(
        clippy::too_many_arguments,
        reason = "the plane kind's piece arguments"
    )]
    pub fn piece(
        &mut self,
        h: Ctx<'_>,
        settings: &Settings,
        from: u32,
        exchange: u32,
        flags: u32,
        bytes: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        if from == plane::FROM_CORE && flags & plane::P_CLIENT_GONE != 0 {
            // Not the answer a stage or a pending publication waits for: read as one, it would fail the
            // record's commit or the run's WORK. The session goes on; core drops what the caller would
            // have read, and [`Self::end`] states what is still owed.
            return Ok(());
        }
        let host = PlaneHost::new(h);
        if let Some(mut publication) = self.publication.take() {
            let result = publication.advance(from, flags, bytes, out);
            if self.stage == Stage::ReadDelete {
                return match result {
                    Ok(false) => {
                        self.forward(out)?;
                        self.stage = Stage::ArmingDelete;
                        self.publication = Some(publication);
                        Ok(())
                    }
                    _ => self.answer(out, &unavailable(DELETE_UNAVAILABLE)),
                };
            }
            if self.stage == Stage::ArmingDelete {
                if matches!(result, Ok(true)) {
                    self.stage = Stage::DeleteReady;
                } else {
                    // The deferred walk is already authorized. Decline it at upstream().
                    self.stage = Stage::Refusing;
                    self.judged = Some((503, DELETE_UNAVAILABLE));
                }
                return Ok(());
            }
            return match result {
                Ok(true) if self.finalize && publication.change() == Change::Bind => {
                    // The run's id is published; its final usage, stated in the same answer, now marks
                    // the record final. The answer is still held until that write commits.
                    self.finalize = false;
                    let record = self
                        .record
                        .clone()
                        .ok_or(Fail::failed(failed::F_INTERNAL))?;
                    let held = std::mem::replace(&mut publication.held, Staged::new());
                    let next = Publication::new(Change::Final, record, held, publication.head_sent);
                    next.lookup(out)?;
                    self.publication = Some(Box::new(next));
                    Ok(())
                }
                Ok(true) => {
                    index::send(&publication.held, out)?;
                    self.statement = None;
                    Ok(())
                }
                Ok(false) => {
                    self.publication = Some(publication);
                    Ok(())
                }
                Err(_) => {
                    // The held answer is dropped whole, its request fee included (R13). The record's
                    // publication failed, not the run: the run's statement is keyed by core's work id,
                    // so it alone rides the failure answer (a bill never dropped with the index).
                    if let Some(statement) = self.statement.take() {
                        put_statement(out, &statement)?;
                    }
                    self.failed(
                        h,
                        out,
                        "native interaction record publication failed",
                        publication.head_sent,
                    )
                }
            };
        }
        if self.stage == Stage::Done {
            return Ok(());
        }
        if from == plane::FROM_CORE && flags & plane::P_EXHAUSTED != 0 {
            let rendered = match self.refused.take() {
                Some(rendered) => rendered,
                None => {
                    let core = super::refusal_of(bytes)?;
                    refuse::core_refusal(
                        &host,
                        INTERACTIONS_DIALECT,
                        core.code,
                        core.status,
                        core.text,
                        0,
                    )
                }
            };
            if matches!(self.op, Operation::Delete { .. })
                && (self.stage == Stage::DeleteReady
                    || (self.stage == Stage::Forwarded && walk_unsent(bytes)?))
            {
                self.change = Some(Change::UndoDelete);
                let mut held = Staged::new();
                self.answer(&mut held, &rendered)?;
                return self.publish_or_send(held, false, out);
            }
            if self.create.is_some() && self.work_ref.is_some() {
                // Core opened a run for this create and nothing will name it again: settle it now. A walk
                // that sent nothing used nothing; otherwise what the far end did is not known.
                let mut held = Staged::new();
                if walk_unsent(bytes)? {
                    self.release(h, &mut held, &[])?;
                } else {
                    self.abandon(h, &mut held, &[])?;
                }
                self.answer(&mut held, &rendered)?;
                return self.publish_or_send(held, false, out);
            }
            return self.answer(out, &rendered);
        }
        match (from, self.stage) {
            (plane::FROM_CORE, Stage::Opening) => self.opened(bytes, out),
            (plane::FROM_CORE, Stage::Lookup) => self.looked_up(h, &host, settings, bytes, out),
            (plane::FROM_CORE, Stage::FindWork) => self.found_work(bytes, out),
            (plane::FROM_CORE, Stage::FindIntent(intent)) if flags & plane::P_LOOKUP != 0 => {
                self.found_intent(intent.as_str(), bytes, out)
            }
            (plane::FROM_CORE, Stage::FindLegacyContent) if flags & plane::P_LOOKUP != 0 => {
                self.found_legacy_content(bytes, out)
            }
            (plane::FROM_UPSTREAM, Stage::Forwarded) if exchange == 0 => {
                // Every far-end piece is held: a first bind, a deletion, or a run's final usage can
                // each publish the record before the answer leaves.
                let head_sent = self.stream.as_ref().is_some_and(|stream| stream.head_sent);
                let mut held = Staged::new();
                self.far_end(h, flags, bytes, &mut held)?;
                self.publish_or_send(held, head_sent, out)
            }
            _ => Ok(()),
        }
    }

    /// A create's work answered: its reference is the run id.
    fn opened(&mut self, bytes: &[u8], out: &mut Out<'_, '_>) -> Result<(), Fail> {
        let answers = read_core(bytes)?;
        let reference = match answers.work {
            Some((0, _, Some(reference), _))
                if !reference.is_empty() && reference.len() <= MAX_WORK_REF =>
            {
                reference
            }
            // Fail closed: no paid send without a recorded run (core opened nothing to release). The walk
            // is already stated (beside the WORK_OPEN), so the refusal is held: every member core admits is
            // declined unsent and the caller reads it when the walk ends.
            _ => {
                self.judged = Some((503, NO_RUN));
                self.stage = Stage::Refusing;
                return Ok(());
            }
        };
        if let Some(record) = self.record.as_mut() {
            reference.clone_into(&mut record.work);
            let key = key(KEY_INTENT, &record.intent);
            let record = record.clone();
            put_store(out, &key, &record)?;
        }
        self.work_ref = Some(reference);
        self.stage = Stage::Forwarded;
        Ok(())
    }

    /// Refuse a stored operation now; a continuation's refusal waits for core to admit the model it names.
    fn refuse(
        &mut self,
        host: &PlaneHost<'_>,
        status: u16,
        why: &'static str,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        match self.create.as_ref().map(|create| create.model) {
            Some(model) => self.refuse_admitted(model.as_str(), status, why, out),
            None => self.answer(out, &refusal(host, status, why)),
        }
    }

    /// A stored operation's or continuation's record answered.
    fn looked_up(
        &mut self,
        h: Ctx<'_>,
        host: &PlaneHost<'_>,
        settings: &Settings,
        bytes: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let id = match &self.op {
            Operation::Create => self
                .create
                .as_ref()
                .and_then(|create| create.previous_interaction_id.as_ref())
                .map(|previous| previous.as_str()),
            Operation::Get { id, .. } | Operation::Cancel { id } | Operation::Delete { id } => {
                Some(id.as_str())
            }
        }
        .ok_or_else(|| Fail::failed(failed::F_INTERNAL))?;
        let record = match index::read_public(id, bytes) {
            Ok(index::Public::Run(record)) => *record,
            Err(_) => {
                return self.refuse(
                    host,
                    503,
                    "original interaction binding is unavailable",
                    out,
                )
            }
            Ok(index::Public::Missing) => {
                return self.refuse(
                    host,
                    404,
                    "interaction is not attributable to this caller",
                    out,
                )
            }
            Ok(index::Public::Ambiguous) => {
                return self.refuse(
                    host,
                    409,
                    "interaction ID is ambiguous for this caller",
                    out,
                )
            }
        };
        if !settings.native.models.contains_key(&record.model) {
            return self.refuse(host, 400, "original native model is not enabled", out);
        }
        if record.delete_intent.is_some() {
            return self.refuse(host, 503, DELETE_PENDING, out);
        }
        if record.state == "deleted" && !matches!(self.op, Operation::Delete { .. }) {
            return self.refuse(host, 404, "interaction was deleted", out);
        }
        if let Some(create) = &self.create {
            if create.model.as_str() != record.model {
                return self.refuse(host, 400, "continuation must use original route", out);
            }
            let opt_in = settings
                .native
                .models
                .get(create.model.as_str())
                .cloned()
                .ok_or_else(|| Fail::failed(failed::F_INTERNAL))?;
            self.found = Some(record);
            // A continuation is a new paid run: new work (a new run id), never the predecessor's.
            return self.open(h, &opt_in, out);
        }
        // The stored run is served under its own record: a read of its terminal snapshot states its
        // usage under the record's run id, whoever reads it (another caller already missed above).
        self.record = Some(record.clone());
        self.found = Some(record);
        self.forward_stored(h, out)
    }

    /// A recovery poll's work answered.
    fn found_work(&mut self, bytes: &[u8], out: &mut Out<'_, '_>) -> Result<(), Fail> {
        let answers = read_core(bytes)?;
        let Some((0, state, _, Some(target))) = answers.work else {
            return self.answer(out, &unavailable("original recovery work unavailable"));
        };
        if state == plane::WORK_SETTLED {
            return self.answer(
                out,
                &Rendered {
                    status: 204,
                    fields: Vec::new(),
                    body: Vec::new(),
                },
            );
        }
        let intent = target.strip_prefix(RECOVERY_PREFIX).unwrap_or_default();
        if state != plane::WORK_LIVE
            || intent.len() != 64
            || !intent
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return self.answer(
                out,
                &unavailable("recovery work target differs from original intent"),
            );
        }
        put_lookup(out, &key(KEY_INTENT, intent))?;
        self.stage =
            Stage::FindIntent(Inline::new(intent).ok_or_else(|| Fail::failed(failed::F_INTERNAL))?);
        Ok(())
    }

    /// A recovery poll's intent record answered.
    fn found_intent(
        &mut self,
        intent: &str,
        bytes: &[u8],
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let Ok(Some(record)) = index::read_private(intent, bytes) else {
            return self.answer(
                out,
                &unavailable("recovery intent is not attributable to this caller"),
            );
        };
        if record.delete_intent.is_some() {
            return self.answer(out, &unavailable(DELETE_PENDING));
        }
        if record.content.deleted() || record.state == "deleted" {
            return self.answer(out, &unavailable(DELETED_RECOVERY));
        }
        if record.id.is_empty() || !interactions::valid_id(&record.id) {
            return self.answer(
                out,
                &unavailable("lost create has no provider ID; automatic resubmission forbidden"),
            );
        }
        if record.content == Content::Untracked {
            put_lookup(out, &key(KEY_INTERACTION, &record.id))?;
            self.record = Some(record);
            self.stage = Stage::FindLegacyContent;
            return Ok(());
        }
        self.resume_recovery(record, out)
    }

    fn found_legacy_content(&mut self, bytes: &[u8], out: &mut Out<'_, '_>) -> Result<(), Fail> {
        let record = self
            .record
            .take()
            .ok_or_else(|| Fail::failed(failed::F_INTERNAL))?;
        match index::read_public(&record.id, bytes) {
            Ok(index::Public::Run(public))
                if index::same_public_run(&public, &record) && public.delete_intent.is_some() =>
            {
                self.answer(out, &unavailable(DELETE_PENDING))
            }
            Ok(index::Public::Run(public))
                if public.state == "deleted" && index::same_public_run(&public, &record) =>
            {
                // The authenticated old tombstone positively identifies this run. Repair only its
                // private intent; all index updates recheck both caller-scoped rows under CAS.
                self.record = Some(record);
                self.change = Some(Change::Delete);
                let mut held = Staged::new();
                self.answer(&mut held, &unavailable(DELETED_RECOVERY))?;
                self.publish_or_send(held, false, out)
            }
            // Ambiguous or reassigned public IDs never grant another account's run. The private
            // intent still pins its own scope and destination for recovery.
            Ok(index::Public::Run(_) | index::Public::Ambiguous) => {
                self.resume_recovery(record, out)
            }
            // A failed read looks like a miss. Neither proves whether the old content was deleted.
            _ => self.answer(
                out,
                &unavailable("legacy interaction content disposition is unavailable"),
            ),
        }
    }

    fn resume_recovery(&mut self, record: Record, out: &mut Out<'_, '_>) -> Result<(), Fail> {
        // Core polls only while the run's work is live, and core alone settles it (when the run's
        // receipt commits): a record already `final` may have stated a usage whose commit was lost, so
        // the poll reads and states it again; the receipt makes it one bill.
        if self.work_ref.as_deref() != Some(record.work.as_str()) {
            return self.answer(
                out,
                &unavailable("recovery work differs from the run's record"),
            );
        }
        self.op = Operation::Get {
            id: record.id.clone(),
            stream: false,
            last_event_id: None,
        };
        record
            .binding()
            .map_err(|why| Fail::failed_because(failed::F_INTERNAL, why))?;
        self.record = Some(record.clone());
        self.found = Some(record);
        self.forward(out)
    }

    /// Encode the attempt on the member core chose (pinned for a stored run).
    pub fn upstream(
        &mut self,
        h: Ctx<'_>,
        settings: &Settings,
        target: &Target<'_>,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let host = PlaneHost::new(h);
        let prepared = match self.judged {
            Some((status, why)) => Err((status, why)),
            None if matches!(self.op, Operation::Delete { .. })
                && self.stage != Stage::DeleteReady =>
            {
                Err((503, DELETE_UNAVAILABLE))
            }
            // A create's walk is stated beside its WORK_OPEN: until core answered the work with a run id
            // (`opened`), nothing is sent.
            None if matches!(self.op, Operation::Create) && self.stage != Stage::Forwarded => {
                Err((503, NO_RUN))
            }
            None => self.prepare(settings, target).map_err(|why| (400, why)),
        };
        match prepared {
            Ok(request) => {
                // The refusal kept from a member declined earlier says nothing of the one now sent to.
                self.refused = None;
                out.method(request.verb)?;
                out.path(&request.target)?;
                for (name, value) in &request.fields {
                    out.pair(name, value)?;
                }
                if !request.body.is_empty() {
                    out.up_body(&request.body)?;
                }
                if matches!(self.op, Operation::Delete { .. }) {
                    self.stage = Stage::Forwarded;
                }
                Ok(())
            }
            Err((status, why)) => {
                self.refused = Some(refusal(&host, status, why));
                out.attempt(plane::ATT_DECLINE, plane::FC_CLIENT, 0, why)?;
                Ok(())
            }
        }
    }

    fn prepare(
        &mut self,
        settings: &Settings,
        target: &Target<'_>,
    ) -> Result<FarRequest, &'static str> {
        let entry = self
            .record
            .as_ref()
            .map(|r| r.model.clone())
            .ok_or("missing native binding")?;
        let opt_in = settings
            .native
            .models
            .get(&entry)
            .ok_or("selected native model not enabled")?;
        let view = super::target_view(target);
        let lane = lane::of_target(&view, INTERACTIONS_DIALECT, &entry)
            .map_err(|_| "selected native model missing")?;
        let mut request = if let Some(create) = &self.create {
            // The new run's record names the member that serves it and the model it was sent.
            if let Some(record) = self.record.as_mut() {
                view.upstream.clone_into(&mut record.upstream);
                lane.wire_model().clone_into(&mut record.wire_model);
            }
            let predecessor = self.found.as_ref().map(Record::binding).transpose()?;
            let continuation = match (&self.found, &predecessor) {
                (Some(found), Some(binding)) => Some(Continuation {
                    id: found.id.as_str(),
                    binding,
                }),
                _ => None,
            };
            native_request::prepare_create(&lane, opt_in, create, self.body.clone(), continuation)?
        } else {
            let binding = self
                .found
                .as_ref()
                .ok_or("missing authenticated original run")?
                .binding()?;
            native_request::prepare_stored(&lane, opt_in, &binding, &self.op)?
        };
        request.fields = attempt::native_forward_fields(
            &lane,
            request.fields,
            self.caller
                .iter()
                .map(|(name, value)| (name.as_bytes(), value.as_slice())),
        );
        if self.streaming() {
            let mode = match &self.op {
                Operation::Get {
                    last_event_id: Some(_),
                    ..
                } => StreamMode::Replay,
                _ => StreamMode::Fresh,
            };
            let expected = self
                .found
                .as_ref()
                .map(|r| r.id.as_str())
                .filter(|id| !id.is_empty());
            let expected = if self.create.is_some() {
                None
            } else {
                expected
            };
            let parser =
                NativeStream::new(mode, expected).map_err(|_| "invalid native stream identity")?;
            self.stream = Some(Box::new(StreamState {
                parser: Some(parser),
                frames: Vec::new(),
                prelude: Vec::new(),
                terminal: Vec::new(),
                created: None,
                head_sent: false,
            }));
        }
        Ok(request)
    }

    fn streaming(&self) -> bool {
        match &self.op {
            Operation::Create => self.create.as_ref().is_some_and(|c| c.stream),
            Operation::Get { stream, .. } => *stream,
            _ => false,
        }
    }

    /// The far end's answer, piece by piece.
    fn far_end(
        &mut self,
        h: Ctx<'_>,
        flags: u32,
        bytes: &[u8],
        out: &mut dyn NativeSink,
    ) -> Result<(), Fail> {
        let body = if flags & plane::P_HEAD != 0 {
            let (head_bytes, body_bytes) =
                plane::split_head_body(flags, bytes).ok_or_else(|| {
                    Fail::failed_because(failed::F_PROTOCOL, "malformed coalesced upstream head")
                })?;
            let head = super::head_of(head_bytes)?;
            self.status = head.status;
            self.fields = filter_native_response_headers(&head.fields);
            if !(200..300).contains(&self.status) {
                // A provider error is the provider's own answer, read whole.
                self.stream = None;
            }
            body_bytes
        } else if flags & plane::P_BODY != 0 && flags & plane::P_ERROR == 0 {
            bytes
        } else {
            &[][..]
        };
        if flags & plane::P_ERROR != 0 {
            return self.interrupted(
                h,
                out,
                "native upstream response interrupted; accounting remains unresolved",
            );
        }
        let last = flags & plane::P_END != 0;
        if self.stream.is_some() {
            return self.stream_piece(h, body, last, out);
        }
        if self.response.len().saturating_add(body.len()) > MAX_RESPONSE {
            return self.interrupted(
                h,
                out,
                "native response exceeds buffered limit; accounting remains unresolved",
            );
        }
        extend_wiped(&mut self.response, body);
        if !last {
            return Ok(());
        }
        self.whole(h, out)
    }

    /// A buffered answer, complete.
    fn whole(&mut self, h: Ctx<'_>, out: &mut dyn NativeSink) -> Result<(), Fail> {
        // Wiped when it is dropped, on every path below.
        let rendered = WipedAnswer(Rendered {
            status: self.status,
            fields: std::mem::take(&mut self.fields),
            body: std::mem::take(&mut self.response),
        });
        if !(200..300).contains(&self.status) {
            // A create's own run (a continuation's too: its create is new work) is closed by its own
            // answer. Only a definite refusal (a 4xx other than 408: a timed-out request may have
            // started the run) proves the provider started nothing: an empty final. Anything else is
            // ambiguous: the run stays open if its provider named it, else it settles at zero with the
            // unread mark ([`Self::abandon`]). A stored operation's failure states no usage; a DELETE
            // the provider definitely refused deleted nothing, so its reservation is released.
            let refused = (400..500).contains(&self.status) && self.status != 408;
            if self.create.is_some() {
                if refused {
                    self.release(h, out, &rendered.body)?;
                } else {
                    self.abandon(h, out, &rendered.body)?;
                }
            } else if refused && matches!(self.op, Operation::Delete { .. }) {
                self.change = Some(Change::UndoDelete);
            }
            return self.answer(out, &rendered);
        }
        let mismatch = self.create.is_none()
            && !matches!(self.op, Operation::Delete { .. })
            && self
                .record
                .as_ref()
                .map(|r| r.id.as_str())
                .filter(|id| !id.is_empty())
                .zip(response_interaction_id(&rendered.body))
                .is_some_and(|(expected, returned)| {
                    returned != expected || !interactions::valid_id(&returned)
                });
        if mismatch {
            put_unread(out)?;
            return self.interrupted(h, out, "provider response interaction identity mismatch");
        }
        // The client's answer opens under this success status: the request fee, once, in this answer.
        self.put_fee(out, rendered.status)?;
        if matches!(self.op, Operation::Delete { .. }) {
            // A completed 200 or empty-success 204 confirms deletion. An acceptance
            // or another unspecified 2xx still relays raw and leaves disposition pending.
            if matches!(self.status, 200 | 204) {
                self.change = Some(Change::Delete);
            }
            return self.answer(out, &rendered);
        }
        if self.create.is_some() {
            let id = serde_json::from_slice::<serde_json::Value>(&rendered.body)
                .ok()
                .and_then(|v| {
                    let id = v
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    // The tree is a copy of the whole answer.
                    crate::codec::ir::ir_json::wipe_json_value(v);
                    id
                })
                .filter(|id| interactions::valid_id(id));
            let Some(id) = id else {
                out.audit(
                    plane::AUDIT_DEGRADED,
                    USAGE_UNRESOLVED,
                    &["provider response names no interaction id"],
                )?;
                // The same unnamed run as a stream that ends unbound: no read can ever state it, so it
                // settles at zero with the unread mark. The fee above stays: the answer opened.
                self.abandon(h, out, &rendered.body)?;
                return self.answer(out, &rendered);
            };
            self.bind(&id);
        }
        let profile = native_request::final_text_profile(&rendered.body).is_ok();
        self.settle_usage(h, out, rendered.status, &rendered.body, profile)?;
        self.answer(out, &rendered)
    }

    /// The provider ID is local until the public claim and private intent commit atomically.
    fn bind(&mut self, id: &str) {
        if let Some(record) = self.record.as_mut() {
            if record.id != id {
                id.clone_into(&mut record.id);
                self.change = Some(Change::Bind);
            }
        }
    }

    fn publish_or_send(
        &mut self,
        held: Staged,
        head_sent: bool,
        out: &mut Out<'_, '_>,
    ) -> Result<(), Fail> {
        let Some(change) = self.change.take() else {
            index::send(&held, out)?;
            self.statement = None;
            return Ok(());
        };
        let record = self
            .record
            .clone()
            .ok_or(Fail::failed(failed::F_INTERNAL))?;
        let publication = Publication::new(change, record, held, head_sent);
        publication.lookup(out)?;
        self.publication = Some(Box::new(publication));
        Ok(())
    }

    /// Settle a terminal snapshot's usage (`body`, answered under `status`), without waiting for core:
    /// complete usage is stated once as LEDGER rows plus the run's RUN_USAGE ([`put_run_usage`]) and the
    /// record moves to `final`; a run still in flight states nothing; a snapshot whose usage cannot be
    /// read states the usage-unread mark and leaves the run open (a later read, or core's ceiling, closes
    /// it); a response that names no run of this caller is audited degraded.
    fn settle_usage(
        &mut self,
        h: Ctx<'_>,
        out: &mut dyn NativeSink,
        status: u16,
        body: &[u8],
        profile: bool,
    ) -> Result<(), Fail> {
        let record = self.record.clone();
        let (normalized, run) = match &record {
            Some(record) if !record.id.is_empty() => match record.binding() {
                Ok(binding) => {
                    let evidence = format!("{}:{}", interactions::USAGE_SCHEMA, record.id);
                    let normalized = interactions::normalize(
                        &binding,
                        Evidence {
                            known_id: Some(record.id.as_str()),
                            http_status: status,
                            body,
                            evidence_ref: evidence.as_bytes(),
                        },
                    );
                    (normalized, binding.run)
                }
                Err(_) => (Normalized::Unattributed, String::new()),
            },
            _ => (Normalized::Unattributed, String::new()),
        };
        match normalized {
            Normalized::Final { observations, .. } if profile => {
                self.statement = Some(put_run_usage(h, out, &run, &observations, body)?);
                self.mark_final();
                Ok(())
            }
            Normalized::Pending(NOT_TERMINAL) => Ok(()),
            Normalized::Final { .. } | Normalized::Pending(_) => put_unread(out),
            Normalized::Unattributed | Normalized::RetrievalFailed => {
                out.audit(
                    plane::AUDIT_DEGRADED,
                    USAGE_UNRESOLVED,
                    &["provider response names no run of this caller"],
                )?;
                Ok(())
            }
        }
    }

    /// The run's final usage was stated: its record moves to `final` (after the first bind, when this
    /// answer also binds the provider id). Only the plane's record: core settles the work itself.
    fn mark_final(&mut self) {
        if !self.record.as_ref().is_some_and(|r| r.state == "live") {
            return;
        }
        match self.change {
            None => self.change = Some(Change::Final),
            Some(Change::Bind) => self.finalize = true,
            Some(_) => {}
        }
    }

    /// The request fee of a caller's answer opening under `status`, by the relay's rule
    /// ([`super::fee_incurred`]) and as the relay states it ([`super::put_usage_rows`]): a request's fee,
    /// never the run's usage (core keeps it on this unit beside a RUN_USAGE). Called where the answer
    /// opens, once per answer; a held answer that never leaves (a failed publication) takes it along:
    /// the fee is dropped with it, never forwarded (only the run's statement is, [`Self::statement`]).
    fn put_fee(&self, out: &mut dyn NativeSink, status: u16) -> Result<(), Full> {
        out.fee(super::fee_incurred(self.bills, status))
    }

    /// A create the provider definitely refused (a 4xx other than 408) started no paid run: its own run
    /// is closed once, with no usage (an empty final), so core settles the work and bills nothing beyond
    /// the create. Never for an ambiguous answer: the receipt would make the zero final.
    fn release(
        &mut self,
        h: Ctx<'_>,
        out: &mut dyn NativeSink,
        evidence: &[u8],
    ) -> Result<(), Fail> {
        if let Some(reference) = self.work_ref.take() {
            self.statement = Some(put_run_usage(h, out, &reference, &[], evidence)?);
            self.expire_unnamed(out)?;
        }
        Ok(())
    }

    /// The private row of a create whose run was settled before its provider named it: written again as
    /// settled, so that it expires. It was stored live, without an expiry, when core opened the run, and
    /// no later answer names it.
    fn expire_unnamed(&self, out: &mut dyn NativeSink) -> Result<(), Fail> {
        let Some(record) = self.record.as_ref().filter(|r| r.id.is_empty()) else {
            return Ok(());
        };
        let mut row = record.clone();
        "final".clone_into(&mut row.state);
        let value = serde_json::to_vec(&row).map_err(|_| Fail::failed(failed::F_INTERNAL))?;
        out.store(SETTLED_TTL_S, &key(KEY_INTENT, &row.intent), &value)?;
        Ok(())
    }

    /// An ambiguous create (a 408, a 5xx, a cut, a stream the plane cannot follow, a 2xx naming no
    /// valid id) whose provider never named its run: no read can ever state it (a recovery poll
    /// refuses a create with no provider id), so its run settles now at zero WITH the unread mark,
    /// one statement (an empty RUN_USAGE plus LEDGER_UNREAD), never a zero as if read. A run the
    /// provider named (its id bound, published or not) stays open for a later read or core's
    /// ceiling. Anything but a create states nothing here.
    fn abandon(
        &mut self,
        h: Ctx<'_>,
        out: &mut dyn NativeSink,
        evidence: &[u8],
    ) -> Result<(), Fail> {
        if self.create.is_none() || self.record.as_ref().is_some_and(|r| !r.id.is_empty()) {
            return Ok(());
        }
        let Some(reference) = self.work_ref.take() else {
            return Ok(());
        };
        let mut staged = run_statement(h, &reference, &[], evidence)?;
        put_unread(&mut staged)?;
        put_statement(out, &staged)?;
        self.statement = Some(staged);
        self.expire_unnamed(out)
    }

    /// The far end failed mid-answer: accounting stays unresolved (a named run stays open for a later
    /// read or core's ceiling, [`Self::abandon`] settles an unnamed one); the client reads the failure in
    /// its stream, or a 503.
    fn interrupted(
        &mut self,
        h: Ctx<'_>,
        out: &mut dyn NativeSink,
        message: &str,
    ) -> Result<(), Fail> {
        let head_sent = self.stream.as_ref().is_some_and(|s| s.head_sent);
        self.failed(h, out, message, head_sent)
    }

    /// [`Self::interrupted`], knowing whether the client's head was already written.
    fn failed(
        &mut self,
        h: Ctx<'_>,
        out: &mut dyn NativeSink,
        message: &str,
        head_sent: bool,
    ) -> Result<(), Fail> {
        out.audit(plane::AUDIT_DEGRADED, USAGE_UNRESOLVED, &[message])?;
        self.abandon(h, out, &[])?;
        self.stream = None;
        if head_sent {
            let mut event = Vec::new();
            error_event(message, &mut event);
            out.body(&event)?;
            out.end()?;
            self.stage = Stage::Done;
            Ok(())
        } else {
            self.answer(out, &unavailable(message))
        }
    }

    /// Take the frames the parser wrote into `state.frames`. Every frame not handed on in `output` is
    /// wiped, whether or not all were taken, and the list is left empty for the next piece.
    fn add_frames(
        &mut self,
        state: &mut StreamState,
        output: &mut LiveFrames,
    ) -> Result<(), &'static str> {
        let mut frames = std::mem::take(&mut state.frames);
        let added = self.take_frames(state, output, &mut frames);
        for frame in &mut frames {
            wipe_vec(&mut frame.wire);
        }
        frames.clear();
        state.frames = frames;
        added
    }

    /// Bind validated creation before processing later frames in the same callback.
    fn take_frames(
        &mut self,
        state: &mut StreamState,
        output: &mut LiveFrames,
        frames: &mut [StreamFrame],
    ) -> Result<(), &'static str> {
        for frame in frames {
            if matches!(
                frame.issue,
                Some(
                    StreamIssue::IdentityMismatch
                        | StreamIssue::ModelMismatch
                        | StreamIssue::InvalidUtf8
                        | StreamIssue::MalformedEvent
                        | StreamIssue::SizeLimit
                        | StreamIssue::StateLimit
                )
            ) {
                return Err("native stream contains invalid identity or event evidence");
            }
            if let Some(id) = frame.created_id {
                if state.created.is_some_and(|old| old != id) {
                    return Err("native stream changed identity");
                }
                if self.create.is_some() {
                    self.bind(id.as_str());
                }
                state.created = Some(id);
            }
            if frame.terminal {
                append(&mut state.terminal, &frame.wire)?;
            } else if self.record.as_ref().is_some_and(|r| !r.id.is_empty()) {
                // Live frames belong to this answer. They may include a previous piece's
                // incomplete frame as well as every complete frame in the new input.
                output.0.push(std::mem::take(&mut frame.wire));
            } else {
                append(&mut state.prelude, &frame.wire)?;
            }
        }
        Ok(())
    }

    /// One streamed piece: forward frames once the run's provider id is bound; the terminal frames go
    /// with the run's final usage.
    fn stream_piece(
        &mut self,
        h: Ctx<'_>,
        body: &[u8],
        last: bool,
        out: &mut dyn NativeSink,
    ) -> Result<(), Fail> {
        let Some(mut state) = self.stream.take() else {
            return Ok(());
        };
        let result = self.stream_step(h, &mut state, body, last, out);
        let head_sent = state.head_sent;
        if self.stage != Stage::Done {
            self.stream = Some(state);
        }
        match result {
            Ok(()) => Ok(()),
            Err(message) => self.failed(h, out, message, head_sent),
        }
    }

    fn stream_step(
        &mut self,
        h: Ctx<'_>,
        state: &mut StreamState,
        body: &[u8],
        last: bool,
        out: &mut dyn NativeSink,
    ) -> Result<(), &'static str> {
        if !state.head_sent && state.prelude.is_empty() && !body.is_empty() {
            let event_stream = self.fields.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("content-type")
                    && std::str::from_utf8(value).ok().is_some_and(|v| {
                        v.split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case("text/event-stream")
                    })
            });
            if !event_stream {
                return Err("native stream did not return event-stream framing");
            }
        }
        let mut output = LiveFrames::default();
        if !body.is_empty() {
            let parsed = state
                .parser
                .as_mut()
                .ok_or("native stream already ended")?
                .push_into(body, &mut state.frames);
            self.add_frames(state, &mut output)?;
            parsed.map_err(|_| "native stream exceeds bounded framing")?;
        }
        let mut completion = None;
        if last {
            let parser = state.parser.take().ok_or("native stream already ended")?;
            let binding = self
                .record
                .as_ref()
                .map(|record| (record.wire_model.as_str(), record.pricing_mode.as_str()));
            let done = parser.finish_into(&mut state.frames, binding);
            // The completion's own copies of the answer, wiped when dropped on every path below.
            let tail = SecureVec::from(done.tail);
            let interaction = done
                .terminal
                .map(|terminal| SecureVec::from(terminal.interaction));
            self.add_frames(state, &mut output)?;
            // A partial line cannot precede the locally generated terminal error as a complete SSE event.
            if interaction.is_some() {
                append(&mut state.terminal, &tail)?;
            }
            completion = Some((interaction, done.profile));
        }
        let bound = self.record.as_ref().is_some_and(|r| !r.id.is_empty());
        if !bound && !last {
            return Ok(());
        }
        if !bound {
            return Err("native stream ended without attributable provider identity");
        }
        let has_output = !state.prelude.is_empty() || !output.0.is_empty();
        if !state.head_sent && (has_output || last) {
            out.respond(self.status, &self.fields)
                .map_err(|_| "answer does not fit")?;
            state.head_sent = true;
            // The client's answer opened (once: the head is written once): the request fee.
            self.put_fee(out, self.status)
                .map_err(|_| "answer does not fit")?;
        }
        if has_output {
            // The writer reserves the whole BODY before copying any frame. First-ID
            // publication can then hold this answer until its conditional write succeeds.
            let parts: Vec<_> = std::iter::once(state.prelude.as_slice())
                .chain(output.0.iter().map(Vec::as_slice))
                .collect();
            out.body_parts(&parts).map_err(|_| "answer does not fit")?;
        }
        if !state.prelude.is_empty() {
            // Written once, above.
            wipe_vec(&mut state.prelude);
        }
        let Some((interaction, profile)) = completion else {
            return Ok(());
        };
        // The terminal frames stay in `state`, which wipes them when it is dropped.
        let Some(interaction) = interaction else {
            error_event(
                "native stream ended without authoritative completion",
                &mut state.terminal,
            );
            out.audit(
                plane::AUDIT_DEGRADED,
                USAGE_UNRESOLVED,
                &["stream does not establish supported complete final usage evidence"],
            )
            .map_err(|_| "answer does not fit")?;
            out.body(&state.terminal)
                .map_err(|_| "answer does not fit")?;
            out.end().map_err(|_| "answer does not fit")?;
            self.stage = Stage::Done;
            return Ok(());
        };
        let supported = matches!(
            profile,
            crate::observations::native_stream::ProfileVerdict::Supported(_)
        );
        let status = self.status;
        // The run's usage is stated beside the terminal frames; the tail is never held for core.
        self.settle_usage(h, out, status, &interaction, supported)
            .map_err(|_| "cannot settle the stream's usage")?;
        out.body(&state.terminal)
            .map_err(|_| "answer does not fit")?;
        out.end().map_err(|_| "answer does not fit")?;
        self.stage = Stage::Done;
        Ok(())
    }

    /// The session is over. A run's final usage, if read, was stated in an answer that left, unless core
    /// ended the session (its caller left, its deadline passed) while that answer waited for its record's
    /// commit: the run's statement is then stated here, alone, once. A create cut after its far end began
    /// to answer and before it named its run settles as any other cut does ([`Self::abandon`]).
    pub fn end(mut self, h: Ctx<'_>, out: &mut Out<'_, '_>) -> Result<(), Fail> {
        if let Some(statement) = self.statement.take() {
            return put_statement(out, &statement);
        }
        if self.stage == Stage::Forwarded && self.status != 0 {
            return self.abandon(h, out, &[]);
        }
        Ok(())
    }
}

fn filter_native_response_headers(fields: &[(&str, &[u8])]) -> Vec<(String, Vec<u8>)> {
    fields
        .iter()
        .filter(|(n, _)| {
            !n.eq_ignore_ascii_case("content-length")
                && !n.eq_ignore_ascii_case("transfer-encoding")
                && !n.eq_ignore_ascii_case("connection")
                && !crate::exchange::reply::wire::governed_response(
                    crate::codec::registry::INTERACTIONS_DIALECT,
                    n,
                )
        })
        .map(|(n, v)| ((*n).to_owned(), v.to_vec()))
        .collect()
}

fn response_interaction_id(body: &[u8]) -> Option<String> {
    let root = crate::codec::wire::document(body).ok()?;
    let [event_type, interaction, id] = root.pick(["event_type", "interaction", "id"]);
    let target = if event_type.is_some() {
        interaction.and_then(|obj| obj.member("id"))
    } else {
        id
    };
    target.and_then(|v| v.str()).map(|s| s.decode())
}

fn append(target: &mut Vec<u8>, bytes: &[u8]) -> Result<(), &'static str> {
    if target.len().saturating_add(bytes.len()) > MAX_RESPONSE {
        return Err("native stream retention limit exceeded");
    }
    extend_wiped(target, bytes);
    Ok(())
}

/// The SSE error event a failed native stream ends on, appended to `bytes`.
fn error_event(message: &str, bytes: &mut Vec<u8>) {
    extend_wiped(bytes, b"event: error\ndata: ");
    let event = serde_json::to_vec(&serde_json::json!({"event_type":"error","error":{"code":"internal_error","message":message}})).unwrap_or_default();
    extend_wiped(bytes, &event);
    extend_wiped(bytes, b"\n\n");
}

#[cfg(test)]
#[path = "../tests/native_tests.rs"]
mod tests;

/// The body a create's session keeps (its upstream request is built from it later): the memory
/// core lent past the call when it is `held` (SR5c, `plane::hold_body`), else the door's one copy.
pub(crate) fn kept_body(body: &[u8], held: Option<bytes::Bytes>) -> bytes::Bytes {
    held.unwrap_or_else(|| crate::exchange::arrive::copied(body))
}
