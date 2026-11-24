// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Native Interactions on the MIN-3 intents (IF §8.6 mapping rows, §12.4, §12.24; round 18
//! deferred FORWARD). Provider semantics stay here; ownership, custody, recovery and prices are core's:
//!
//! - **Create** (`POST /v1beta/interactions`): the model must be opted in (`interactions.models`). The
//!   plane opens durable work for the run (WORK(WORK_OPEN), its poll target on the ROUTE_RECOVERY route)
//!   and usage-observation custody (OBS_SCOPE(OBS_CREATE), requiring the tier's priced classes) before any
//!   paid send; either refused = 503, no dispatch (fail closed, as 1.5.5 refused without core recovery).
//!   Then the deferred FORWARD names the model (and, for a continuation, pins the original member).
//!   A create the plane will not serve names its model to core first (FORWARD, W_MEMBER, nothing else):
//!   only a body whose model cannot be read is refused before core judged the model; any other refusal
//!   is held, every member core admits is declined unsent, and the caller reads it when the walk ends.
//! - **Stored operations** (GET, DELETE, `:cancel` by interaction id) and **continuations**
//!   (`previous_interaction_id`): LOOKUP(LK_CALLER) of the stored record; a miss (another caller's
//!   interaction misses by scope) = 404. A live run's custody is reattached (OBS_SCOPE(OBS_ATTACH)) and the
//!   deferred FORWARD pins the member that created it (W_UPSTREAM): a stored operation never fails over.
//! - **Recovery polls** (core's scheduler on ROUTE_RECOVERY, RQ_RECOVERY, `PlaneReq.work`): WORK(WORK_FIND)
//!   confirms the work and its target, LOOKUP reads the intent's record, and a create whose provider id was
//!   never learned is refused (automatic resubmission is forbidden). Otherwise the poll retrieves the run.
//! - **Usage**: a terminal snapshot with complete usage is normalized into one OBSERVE(OBS_FINAL) per
//!   economic component; the client's answer waits for P_OBSERVED, and an accepted final closes custody and
//!   settles the work. Unresolved evidence is audited degraded, never billed as zero.
//!
//! Records (the plane's namespace, scoped to the caller by core): `ix/<interaction id>` and
//! `in/<intent>` hold the frozen [`Record`]. An ambiguous public index counts unresolved public claims.

use busbar_plugin_abi::fail::{failed, refused, Fail};
use busbar_plugin_abi::host::{Hash, Host, HostExt};
use busbar_plugin_abi::plane::{
    self, tag, Forward, LookupHit, LookupRec, ObsReceipt, ObsScopeAns, ObsScopeRec, ObserveRec,
    PlaneReq, StoreRec, Target, UsageRec, WorkAns, WorkRec,
};
use busbar_plugin_abi::records::{tag as rtag, Out, Records, Reply, Writer};
use serde::{Deserialize, Serialize};

use crate::describe::{self, id};
use crate::exchange::attempt::{self, FarRequest};
use crate::exchange::refuse::{self, Rendered};
use crate::host::PlaneHost;
use crate::observations::inline::Inline;
use crate::observations::interactions::{
    self, Binding, Create, Evidence, Normalized, Observation, Operation, ScopeId, Unserved, MAX_ID,
};
use crate::observations::native_request::{self, Continuation, NativeModel};
use crate::observations::native_stream::{NativeStream, StreamFrame, StreamIssue, StreamMode};
use crate::observations::profiles;
use crate::settings::Settings;

mod index;
use self::index::{Change, Publication};

use super::lane;
use super::{put_audit, put_rendered, put_respond};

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
const SETTLED_TTL_S: u64 = 30 * 24 * 3_600;
/// The audit action of an answer whose usage could not be settled (outcome `degraded`).
const USAGE_UNRESOLVED: &str = "interaction.usage_unresolved";
const DELETE_PENDING: &str = "provider deletion outcome requires reconciliation";
const DELETE_UNAVAILABLE: &str = "could not reserve the original interaction for deletion";
const DELETED_RECOVERY: &str =
    "provider interaction was deleted; original accounting requires reconciliation";
/// Intent ids (`check`) this module states.
const CHECK_WORK: u32 = 1;
const CHECK_SCOPE: u32 = 2;
/// The `Normalized::Pending` reason of a run that has not reached a terminal snapshot: not unresolved,
/// just not final yet.
const NOT_TERMINAL: &str = "run has no authoritative terminal snapshot";
/// An OBS_EVIDENCE is at most this many bytes.
const EVIDENCE_MAX: usize = 256;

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

/// One stored record (`ix/<id>`, `in/<intent>`): the binding a run was created under, which member served
/// it, and where it stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    /// Record format.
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
    /// The custody scope, hex.
    pub scope: String,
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
    /// `live`, `final` (its usage settled) or `deleted`.
    pub state: String,
}

impl Record {
    /// The binding this record pins, for the attempt's checks and the usage normalizer.
    fn binding(&self) -> Result<Binding, &'static str> {
        let classes = profiles::text_classes(&self.pricing_mode)?;
        let mut scope: ScopeId = [0; 32];
        hex::decode_to_slice(&self.scope, &mut scope).map_err(|_| "invalid stored scope")?;
        Ok(Binding {
            scope,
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
    /// A create waits for its work and custody (P_WORK, P_OBSERVED).
    Opening,
    /// A stored operation or continuation waits for its record (P_LOOKUP).
    Lookup,
    /// A recovery poll waits for its work (P_WORK).
    FindWork,
    /// A recovery poll waits for its intent's record (P_LOOKUP).
    FindIntent(Inline<64>),
    /// A legacy private row did not record deletion. Check its original public singleton.
    FindLegacyContent,
    /// A live run's custody is being reattached (P_OBSERVED).
    Attaching,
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
    /// The answer waits for its final observation receipts (P_OBSERVED).
    Observing,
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
    /// This run's record (a create's, once its custody is open; a stored run's, as found).
    record: Option<Record>,
    publication: Option<Box<Publication>>,
    change: Option<Change>,
    work_ref: Option<String>,
    /// The custody scope this session holds (a create's new one, or a stored run's reattached one).
    scope: Option<ScopeId>,
    /// What the far end answered.
    status: u16,
    fields: Vec<(String, Vec<u8>)>,
    response: Vec<u8>,
    stream: Option<Box<StreamState>>,
    /// The answer held until the final observation is receipted.
    held: Option<Held>,
    /// The final observation settles the run: close custody and settle the work once receipted.
    settles: bool,
    /// A refusal the plane kept for the caller should core's walk end without a member it can send to.
    refused: Option<Rendered>,
    /// A create's refusal (status, why), held until core admitted the model it names ([`Stage::Refusing`]).
    judged: Option<(u16, &'static str)>,
}

/// What a session holds back until its final observation is receipted.
enum Held {
    /// A whole answer, not yet headed.
    Whole(Rendered),
    /// A stream's terminal bytes, after its head and the frames already written.
    Tail(Vec<u8>),
}

/// Whether a terminal snapshot's usage is being observed or the answer may go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settle {
    /// OBSERVE was stated: hold the answer for its receipts.
    Observing,
    /// Nothing to observe (a run still in flight, or evidence that does not settle, audited).
    Now,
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
    use busbar_plugin_abi::fail::{fact::FACT_UNSENT, unsent};
    for item in Records::new(bytes) {
        let item = item?;
        if item.tag == rtag::FACT {
            let fact = item.pod::<busbar_plugin_abi::records::FactRec>()?;
            if fact.key == FACT_UNSENT {
                return Ok(
                    (u64::from(unsent::UN_NO_ATTEMPT)..=u64::from(unsent::UN_OPEN_REFUSED))
                        .contains(&fact.value),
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
fn put_lookup(out: &mut Out<'_>, key: &[u8]) -> Result<(), Fail> {
    out.put_pod_tail(
        tag::LOOKUP,
        &LookupRec {
            flags: plane::LK_CALLER,
            limit: 1,
        },
        key,
    )?;
    Ok(())
}

/// STORE(LK_CALLER) of one record.
fn put_store(out: &mut Out<'_>, key: &[u8], record: &Record) -> Result<(), Fail> {
    let value = serde_json::to_vec(record).map_err(|_| Fail::failed(failed::F_INTERNAL))?;
    let mut tail = Vec::with_capacity(key.len() + value.len());
    tail.extend_from_slice(key);
    tail.extend_from_slice(&value);
    out.put_pod_tail(
        tag::STORE,
        &StoreRec {
            flags: plane::LK_CALLER,
            key_len: u32::try_from(key.len()).map_err(|_| Fail::failed(failed::F_LIMIT))?,
            ttl_s: if record.settled() { SETTLED_TTL_S } else { 0 },
        },
        &tail,
    )?;
    Ok(())
}

/// WORK(op) with its nested texts.
fn put_work(out: &mut impl Writer, op: u32, texts: &[(u16, &str)]) -> Result<(), Fail> {
    let mut tail = Reply::new();
    for (t, text) in texts {
        tail.put_text(*t, text)?;
    }
    out.put_pod_tail(
        tag::WORK,
        &WorkRec {
            check: CHECK_WORK,
            op,
        },
        tail.as_bytes(),
    )?;
    Ok(())
}

/// OBS_SCOPE(op) with its scope id (ATTACH, CLOSE) and the classes it requires priced.
fn put_scope(
    out: &mut impl Writer,
    op: u32,
    scope: Option<&ScopeId>,
    require: impl IntoIterator<Item = u32>,
) -> Result<(), Fail> {
    let mut tail = Reply::new();
    if let Some(scope) = scope {
        tail.put(tag::OBS_SCOPE_ID, scope)?;
    }
    for class in require.into_iter().filter_map(class_name) {
        tail.put_text(tag::OBS_REQUIRE, class)?;
    }
    out.put_pod_tail(
        tag::OBS_SCOPE,
        &ObsScopeRec {
            check: CHECK_SCOPE,
            op,
        },
        tail.as_bytes(),
    )?;
    Ok(())
}

/// One OBSERVE(OBS_FINAL) per economic component. The event identity is the SHA-256 of the run's
/// economic key, the same for every component and every replay of one run.
fn put_observations(h: &Host, out: &mut impl Writer, rows: &[Observation]) -> Result<(), Fail> {
    for (check, row) in (10_u32..).zip(rows) {
        let event = h.digest(Hash::Sha256, &row.event_key)?;
        let mut tail = Reply::new();
        tail.put(tag::OBS_SCOPE_ID, &row.scope)?;
        tail.put(tag::OBS_EVENT, event.as_slice())?;
        tail.put(tag::OBS_COMPONENT, &row.component)?;
        for (class, count) in &row.counts {
            let Some(name) = class_name(*class) else {
                return Err(Fail::failed_because(
                    failed::F_INTERNAL,
                    "an observed class is not declared",
                ));
            };
            let micros = count.micros();
            let (amount, scale) = if micros % 1_000_000 == 0 {
                (micros / 1_000_000, 0)
            } else {
                (micros, 6)
            };
            let amount = u64::try_from(amount).map_err(|_| Fail::failed(failed::F_LIMIT))?;
            tail.put_pod_tail(
                tag::OBS_COUNT,
                &UsageRec {
                    amount,
                    scale,
                    source: plane::SRC_REPORTED,
                },
                name.as_bytes(),
            )?;
        }
        if !row.evidence.is_empty() && row.evidence.len() <= EVIDENCE_MAX {
            tail.put(tag::OBS_EVIDENCE, &row.evidence)?;
        }
        out.put_pod_tail(
            tag::OBSERVE,
            &ObserveRec {
                check,
                state: plane::OBS_FINAL,
                rated_subject: 0,
                _r: 0,
                revision_order: 0,
            },
            tail.as_bytes(),
        )?;
    }
    Ok(())
}

/// The core answers one FROM_CORE piece carries.
#[derive(Default)]
struct CoreAnswers {
    work: Option<(u32, u32, Option<String>, Option<String>)>,
    scope: Option<(u32, Option<ScopeId>)>,
    hit: Option<Vec<u8>>,
    receipts: Vec<u32>,
}

fn read_core(bytes: &[u8]) -> Result<CoreAnswers, Fail> {
    let mut answers = CoreAnswers::default();
    for record in Records::new(bytes) {
        let record = record?;
        match record.tag {
            tag::WORK_ANS => {
                let (ans, tail) = record.pod_tail::<WorkAns>()?;
                let (mut reference, mut target) = (None, None);
                for nested in Records::new(tail) {
                    let nested = nested?;
                    match nested.tag {
                        tag::WK_REF => reference = Some(nested.text()?.to_owned()),
                        tag::WK_TARGET => target = Some(nested.text()?.to_owned()),
                        _ => {}
                    }
                }
                answers.work = Some((ans.status, ans.state, reference, target));
            }
            tag::OBS_SCOPE_ANS => {
                let (ans, tail) = record.pod_tail::<ObsScopeAns>()?;
                let scope = <ScopeId>::try_from(tail).ok();
                answers.scope = Some((ans.status, scope));
            }
            tag::LOOKUP_HIT => {
                let (hit, tail) = record.pod_tail::<LookupHit>()?;
                if hit.lookup == 0 {
                    let at = usize::try_from(hit.key_len).unwrap_or(usize::MAX);
                    if let Some(value) = tail.get(at..) {
                        answers.hit = Some(value.to_vec());
                    }
                }
            }
            tag::OBS_RECEIPT => {
                let (receipt, _) = record.pod_tail::<ObsReceipt>()?;
                answers.receipts.push(receipt.status);
            }
            _ => {}
        }
    }
    Ok(answers)
}

/// Start one native request (see the module doc).
pub fn request(
    h: &Host,
    settings: &Settings,
    req: &PlaneReq<'_>,
    body: &[u8],
    out: &mut Out<'_>,
) -> Result<Native, Fail> {
    let host = PlaneHost::new(h);
    let caller: Vec<(String, Vec<u8>)> = req
        .headers
        .get()
        .iter()
        .map(|p| (p.name.get().to_owned(), p.value.get().to_vec()))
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
        work_ref: None,
        scope: None,
        status: 0,
        fields: Vec::new(),
        response: Vec::new(),
        stream: None,
        held: None,
        settles: false,
        refused: None,
        judged: None,
    };
    let enabled = !settings.native.models.is_empty();
    if req.route == id::RECOVERY {
        if !enabled {
            put_rendered(out, &refusal(&host, 400, NOT_ENABLED))?;
            return Ok(native);
        }
        let work = req.work.get();
        if req.flags & plane::RQ_RECOVERY == 0 || work.is_empty() || work.len() > 128 {
            put_rendered(out, &refusal(&host, 400, "invalid native recovery poll"))?;
            return Ok(native);
        }
        native.recovery = true;
        native.op = Operation::Get {
            id: String::new(),
            stream: false,
            last_event_id: None,
        };
        put_work(out, plane::WORK_FIND, &[(tag::WK_REF, work)])?;
        native.work_ref = Some(work.to_owned());
        native.stage = Stage::FindWork;
        return Ok(native);
    }
    let target = super::target_of(req);
    let op = match interactions::operation(req.method.get(), &target) {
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
            if req.flags & plane::RQ_PROJECT != 0 {
                // The stored predecessor of a continuation is outside the text supplied on this request.
                let view = super::project::from_ir(
                    &prompt,
                    create.previous_interaction_id.is_none(),
                    create.stream,
                );
                super::put_projection(out, create.model.as_str(), &view)?;
            }
            native.body = bytes::Bytes::copy_from_slice(body);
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
    /// A create's durable work and custody, before any paid send.
    fn open(&mut self, h: &Host, opt_in: &NativeModel, out: &mut Out<'_>) -> Result<(), Fail> {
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
        let intent = hex::encode(h.random::<32>()?);
        let mut poll = String::with_capacity(RECOVERY_PREFIX.len() + intent.len());
        poll.push_str(RECOVERY_PREFIX);
        poll.push_str(&intent);
        let classes = profiles::priced_classes(create.pricing_mode)
            .map_err(|why| Fail::refused_because(refused::R_INVALID, why))?;
        put_work(out, plane::WORK_OPEN, &[(tag::WK_TARGET, &poll)])?;
        put_scope(out, plane::OBS_CREATE, None, classes.iter().copied())?;
        self.record = Some(Record {
            v: 1,
            model: create.model.as_str().to_owned(),
            upstream: String::new(),
            wire_model: String::new(),
            account_namespace: opt_in.account_namespace.clone(),
            pricing_mode: create.pricing_mode.to_owned(),
            scope: String::new(),
            id: String::new(),
            intent,
            claim_generation: None,
            delete_intent: None,
            content: Content::Untracked,
            state: "live".to_owned(),
        });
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
        out: &mut Out<'_>,
    ) -> Result<(), Fail> {
        out.put_pod(tag::FORWARD, &Forward { flags: 0, _r: 0 })?;
        out.put_fact_text(plane::W_MEMBER, model)?;
        self.judged = Some((status, why));
        self.stage = Stage::Refusing;
        Ok(())
    }

    /// The deferred FORWARD: the model, the stream want, and the member pin of a stored run.
    fn forward(&mut self, out: &mut Out<'_>) -> Result<(), Fail> {
        let streaming = match &self.op {
            Operation::Create => self.create.as_ref().is_some_and(|c| c.stream),
            Operation::Get { stream, .. } => *stream,
            _ => false,
        };
        let flags = if streaming { plane::FWD_STREAM } else { 0 };
        out.put_pod(tag::FORWARD, &Forward { flags, _r: 0 })?;
        let model = self
            .found
            .as_ref()
            .map(|r| r.model.as_str())
            .or_else(|| self.record.as_ref().map(|r| r.model.as_str()))
            .or_else(|| self.create.as_ref().map(|create| create.model.as_str()))
            .unwrap_or_default();
        if !model.is_empty() {
            out.put_fact_text(plane::W_MEMBER, model)?;
        }
        if streaming {
            out.put_fact(plane::W_STREAM, 1)?;
        }
        if let Some(found) = &self.found {
            if !found.upstream.is_empty() {
                out.put_fact_text(plane::W_UPSTREAM, &found.upstream)?;
            }
        }
        self.stage = Stage::Forwarded;
        Ok(())
    }

    fn forward_stored(&mut self, h: &Host, out: &mut Out<'_>) -> Result<(), Fail> {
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
            generation: hex::encode(h.random::<32>()?),
            unsettled: !row.settled(),
        });
        let publication = Publication::new(Change::ArmDelete, row.clone(), Reply::new(), false);
        publication.lookup(out)?;
        self.publication = Some(Box::new(publication));
        self.stage = Stage::ReadDelete;
        Ok(())
    }

    /// Answer the client now and end the session's work.
    fn answer(&mut self, out: &mut impl Writer, rendered: &Rendered) -> Result<(), Fail> {
        put_rendered(out, rendered)?;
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
        h: &Host,
        settings: &Settings,
        from: u32,
        exchange: u32,
        flags: u32,
        bytes: &[u8],
        out: &mut Out<'_>,
    ) -> Result<(), Fail> {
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
                Ok(true) => index::send(&publication.held, out),
                Ok(false) => {
                    self.publication = Some(publication);
                    Ok(())
                }
                Err(_) => self.failed(
                    out,
                    "native interaction record publication failed",
                    publication.head_sent,
                ),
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
                let mut held = Reply::new();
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
            (plane::FROM_CORE, Stage::Attaching) => {
                let answers = read_core(bytes)?;
                match answers.scope {
                    Some((plane::OBS_READY, Some(scope))) => {
                        self.scope = Some(scope);
                        self.forward_stored(h, out)
                    }
                    _ => self.answer(out, &unavailable("usage observation custody unavailable")),
                }
            }
            (plane::FROM_CORE, Stage::Observing) => {
                let head_sent = self.stream.as_ref().is_some_and(|stream| stream.head_sent);
                let mut held = Reply::new();
                self.receipted(h, bytes, &mut held)?;
                self.publish_or_send(held, head_sent, out)
            }
            (plane::FROM_UPSTREAM, Stage::Forwarded) if exchange == 0 => {
                let may_publish = self.record.as_ref().is_some_and(|r| r.id.is_empty())
                    || matches!(self.op, Operation::Delete { .. });
                if may_publish {
                    let head_sent = self.stream.as_ref().is_some_and(|stream| stream.head_sent);
                    let mut held = Reply::new();
                    self.far_end(h, flags, bytes, &mut held)?;
                    self.publish_or_send(held, head_sent, out)
                } else {
                    self.far_end(h, flags, bytes, out)
                }
            }
            _ => Ok(()),
        }
    }

    /// A create's work and custody answered.
    fn opened(&mut self, bytes: &[u8], out: &mut Out<'_>) -> Result<(), Fail> {
        let answers = read_core(bytes)?;
        if let Some((0, _, Some(reference), _)) = &answers.work {
            self.work_ref = Some(reference.clone());
        }
        if let Some((plane::OBS_READY, Some(scope))) = answers.scope {
            self.scope = Some(scope);
        }
        let (Some(_), Some(scope)) = (&self.work_ref, self.scope) else {
            // Fail closed: no paid send without core's recovery and custody. What was opened is released.
            if let Some(reference) = self.work_ref.take() {
                put_work(out, plane::WORK_SETTLE, &[(tag::WK_REF, &reference)])?;
            }
            if let Some(scope) = self.scope.take() {
                put_scope(out, plane::OBS_CLOSE, Some(&scope), [])?;
            }
            return self.answer(
                out,
                &unavailable("host durable recovery and usage custody are required"),
            );
        };
        if let Some(record) = self.record.as_mut() {
            record.scope = hex::encode(scope);
            let key = key(KEY_INTENT, &record.intent);
            let record = record.clone();
            put_store(out, &key, &record)?;
        }
        self.forward(out)
    }

    /// Refuse a stored operation now; a continuation's refusal waits for core to admit the model it names.
    fn refuse(
        &mut self,
        host: &PlaneHost<'_>,
        status: u16,
        why: &'static str,
        out: &mut Out<'_>,
    ) -> Result<(), Fail> {
        match self.create.as_ref().map(|create| create.model) {
            Some(model) => self.refuse_admitted(model.as_str(), status, why, out),
            None => self.answer(out, &refusal(host, status, why)),
        }
    }

    /// A stored operation's or continuation's record answered.
    fn looked_up(
        &mut self,
        h: &Host,
        host: &PlaneHost<'_>,
        settings: &Settings,
        bytes: &[u8],
        out: &mut Out<'_>,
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
            Ok(index::Public::Run(record)) => record,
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
            // A continuation is a new paid run: new work and new custody, never the predecessor's scope.
            return self.open(h, &opt_in, out);
        }
        let live = !record.settled();
        let scope = record.binding().ok().map(|b| b.scope);
        let require = record
            .binding()
            .ok()
            .into_iter()
            .flat_map(|b| b.required_classes());
        self.record = Some(record.clone());
        self.found = Some(record);
        match (live, scope) {
            (true, Some(scope)) => {
                put_scope(out, plane::OBS_ATTACH, Some(&scope), require)?;
                self.stage = Stage::Attaching;
                Ok(())
            }
            _ => self.forward_stored(h, out),
        }
    }

    /// A recovery poll's work answered.
    fn found_work(&mut self, bytes: &[u8], out: &mut Out<'_>) -> Result<(), Fail> {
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
    fn found_intent(&mut self, intent: &str, bytes: &[u8], out: &mut Out<'_>) -> Result<(), Fail> {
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

    fn found_legacy_content(&mut self, bytes: &[u8], out: &mut Out<'_>) -> Result<(), Fail> {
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
                let mut held = Reply::new();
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

    fn resume_recovery(&mut self, record: Record, out: &mut Out<'_>) -> Result<(), Fail> {
        if record.settled() {
            // The run's usage already settled: the work is done, nothing is retrieved again.
            if let Some(reference) = self.work_ref.take() {
                put_work(out, plane::WORK_SETTLE, &[(tag::WK_REF, &reference)])?;
            }
            return self.answer(
                out,
                &Rendered {
                    status: 204,
                    fields: Vec::new(),
                    body: Vec::new(),
                },
            );
        }
        self.op = Operation::Get {
            id: record.id.clone(),
            stream: false,
            last_event_id: None,
        };
        let binding = record
            .binding()
            .map_err(|why| Fail::failed_because(failed::F_INTERNAL, why))?;
        self.record = Some(record.clone());
        self.found = Some(record);
        put_scope(
            out,
            plane::OBS_ATTACH,
            Some(&binding.scope),
            binding.required_classes(),
        )?;
        self.stage = Stage::Attaching;
        Ok(())
    }

    /// Encode the attempt on the member core chose (pinned for a stored run).
    pub fn upstream(
        &mut self,
        h: &Host,
        settings: &Settings,
        target: &Target<'_>,
        out: &mut Out<'_>,
    ) -> Result<(), Fail> {
        let host = PlaneHost::new(h);
        let prepared = match self.judged {
            Some((status, why)) => Err((status, why)),
            None if matches!(self.op, Operation::Delete { .. })
                && self.stage != Stage::DeleteReady =>
            {
                Err((503, DELETE_UNAVAILABLE))
            }
            None => self.prepare(settings, target).map_err(|why| (400, why)),
        };
        match prepared {
            Ok(request) => {
                out.put_text(rtag::H_METHOD, request.verb)?;
                out.put_text(rtag::H_PATH, &request.target)?;
                for (name, value) in &request.fields {
                    out.put_pair(rtag::PAIR, name, value)?;
                }
                if !request.body.is_empty() {
                    out.put(tag::UP_BODY, &request.body)?;
                }
                if matches!(self.op, Operation::Delete { .. }) {
                    self.stage = Stage::Forwarded;
                }
                Ok(())
            }
            Err((status, why)) => {
                self.refused = Some(refusal(&host, status, why));
                out.put_pod_tail(
                    tag::ATTEMPT,
                    &plane::AttemptRec {
                        verdict: plane::ATT_DECLINE,
                        class: plane::FC_CLIENT,
                        retry_after_s: 0,
                    },
                    why.as_bytes(),
                )?;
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
        h: &Host,
        flags: u32,
        bytes: &[u8],
        out: &mut impl Writer,
    ) -> Result<(), Fail> {
        if flags & plane::P_HEAD != 0 {
            let head = super::head_of(bytes)?;
            self.status = head.status;
            self.fields = head
                .fields
                .iter()
                .filter(|(n, _)| {
                    !n.eq_ignore_ascii_case("content-length")
                        && !n.eq_ignore_ascii_case("transfer-encoding")
                        && !n.eq_ignore_ascii_case("connection")
                })
                .map(|(n, v)| ((*n).to_owned(), v.to_vec()))
                .collect();
            if !(200..300).contains(&self.status) {
                // A provider error is the provider's own answer, read whole.
                self.stream = None;
            }
        }
        if flags & plane::P_ERROR != 0 {
            return self.interrupted(
                out,
                "native upstream response interrupted; accounting remains unresolved",
            );
        }
        let body = if flags & plane::P_BODY != 0 && flags & plane::P_HEAD == 0 {
            bytes
        } else {
            &[][..]
        };
        let last = flags & plane::P_END != 0;
        if self.stream.is_some() {
            return self.stream_piece(h, body, last, out);
        }
        if self.response.len().saturating_add(body.len()) > MAX_RESPONSE {
            return self.interrupted(
                out,
                "native response exceeds buffered limit; accounting remains unresolved",
            );
        }
        self.response.extend_from_slice(body);
        if !last {
            return Ok(());
        }
        self.whole(h, out)
    }

    /// A buffered answer, complete.
    fn whole(&mut self, h: &Host, out: &mut impl Writer) -> Result<(), Fail> {
        let body = std::mem::take(&mut self.response);
        let rendered = Rendered {
            status: self.status,
            fields: std::mem::take(&mut self.fields),
            body,
        };
        if !(200..300).contains(&self.status) {
            // The run was not created (or the stored operation failed): nothing paid to recover.
            if self.create.is_some() && self.found.is_none() {
                self.release(out)?;
            }
            return self.answer(out, &rendered);
        }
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
                    v.get("id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .filter(|id| interactions::valid_id(id));
            let Some(id) = id else {
                put_audit(
                    out,
                    plane::AUDIT_DEGRADED,
                    USAGE_UNRESOLVED,
                    &["provider response names no interaction id"],
                )?;
                return self.answer(out, &rendered);
            };
            self.bind(&id);
        }
        let profile = native_request::final_text_profile(&rendered.body).is_ok();
        match self.settle_usage(h, out, rendered.status, &rendered.body, profile)? {
            Settle::Observing => {
                self.held = Some(Held::Whole(rendered));
                Ok(())
            }
            Settle::Now => self.answer(out, &rendered),
        }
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
        held: Reply,
        head_sent: bool,
        out: &mut Out<'_>,
    ) -> Result<(), Fail> {
        let Some(change) = self.change.take() else {
            return index::send(&held, out);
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

    /// Settle a terminal snapshot's usage (`body`, answered under `status`): OBSERVE each component (the
    /// caller holds its answer for the receipts), or nothing to observe (a run still in flight, or evidence
    /// that does not settle, audited degraded).
    fn settle_usage(
        &mut self,
        h: &Host,
        out: &mut impl Writer,
        status: u16,
        body: &[u8],
        profile: bool,
    ) -> Result<Settle, Fail> {
        let record = self.record.clone();
        let normalized = match (&record, self.scope) {
            (Some(record), Some(_)) if !record.id.is_empty() => match record.binding() {
                Ok(mut binding) => {
                    if let Some(scope) = self.scope {
                        binding.scope = scope;
                    }
                    let evidence = format!("{}:{}", interactions::USAGE_SCHEMA, record.id);
                    interactions::normalize(
                        &binding,
                        Evidence {
                            known_id: Some(record.id.as_str()),
                            http_status: status,
                            body,
                            evidence_ref: evidence.as_bytes(),
                        },
                    )
                }
                Err(_) => Normalized::Unattributed,
            },
            _ => Normalized::Unattributed,
        };
        match normalized {
            Normalized::Final { observations, .. } if profile => {
                put_observations(h, out, &observations)?;
                self.settles = true;
                self.stage = Stage::Observing;
                Ok(Settle::Observing)
            }
            Normalized::Pending(NOT_TERMINAL) => Ok(Settle::Now),
            _ => {
                put_audit(
                    out,
                    plane::AUDIT_DEGRADED,
                    USAGE_UNRESOLVED,
                    &["terminal provider response lacks supported complete usage evidence"],
                )?;
                Ok(Settle::Now)
            }
        }
    }

    /// The final observation's receipts: write the held answer; an accepted final settles the run.
    fn receipted(&mut self, h: &Host, bytes: &[u8], out: &mut impl Writer) -> Result<(), Fail> {
        let _ = h;
        let answers = read_core(bytes)?;
        let accepted = !answers.receipts.is_empty()
            && answers.receipts.iter().all(|s| *s == plane::OBS_ACCEPTED);
        if accepted && self.settles {
            self.change = Some(Change::Final);
        } else {
            put_audit(
                out,
                plane::AUDIT_DEGRADED,
                USAGE_UNRESOLVED,
                &["final usage observation was not accepted; custody is kept for reconciliation"],
            )?;
        }
        match self.held.take() {
            Some(Held::Whole(held)) => put_rendered(out, &held)?,
            Some(Held::Tail(tail)) => {
                if !tail.is_empty() {
                    out.put(tag::BODY, &tail)?;
                }
                out.put(tag::END, &[])?;
            }
            None => {}
        }
        if accepted && self.settles {
            if let Some(scope) = self.scope.take() {
                put_scope(out, plane::OBS_CLOSE, Some(&scope), [])?;
            }
            if let Some(reference) = self.work_ref.take() {
                put_work(out, plane::WORK_SETTLE, &[(tag::WK_REF, &reference)])?;
            }
        }
        self.stage = Stage::Done;
        Ok(())
    }

    /// Release what a create opened when no paid run exists.
    fn release(&mut self, out: &mut impl Writer) -> Result<(), Fail> {
        if let Some(scope) = self.scope.take() {
            put_scope(out, plane::OBS_CLOSE, Some(&scope), [])?;
        }
        if let Some(reference) = self.work_ref.take() {
            put_work(out, plane::WORK_SETTLE, &[(tag::WK_REF, &reference)])?;
        }
        Ok(())
    }

    /// The far end failed mid-answer: accounting stays unresolved (custody and work are kept for core's
    /// reconciliation); the client reads the failure in its stream, or a 503.
    fn interrupted(&mut self, out: &mut impl Writer, message: &str) -> Result<(), Fail> {
        let head_sent = self.stream.as_ref().is_some_and(|s| s.head_sent);
        self.failed(out, message, head_sent)
    }

    /// [`Self::interrupted`], knowing whether the client's head was already written.
    fn failed(
        &mut self,
        out: &mut impl Writer,
        message: &str,
        head_sent: bool,
    ) -> Result<(), Fail> {
        put_audit(out, plane::AUDIT_DEGRADED, USAGE_UNRESOLVED, &[message])?;
        self.stream = None;
        if head_sent {
            let mut event = Vec::new();
            error_event(message, &mut event);
            out.put(tag::BODY, &event)?;
            out.put(tag::END, &[])?;
            self.stage = Stage::Done;
            Ok(())
        } else {
            self.answer(out, &unavailable(message))
        }
    }

    /// Bind validated creation before processing later frames in the same callback.
    fn add_frames(
        &mut self,
        state: &mut StreamState,
        output: &mut Vec<Vec<u8>>,
        frames: impl Iterator<Item = StreamFrame>,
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
                output.push(frame.wire);
            } else {
                append(&mut state.prelude, &frame.wire)?;
            }
        }
        Ok(())
    }

    /// One streamed piece: forward frames once the run's provider id is bound; hold the terminal frames
    /// until the final observation is receipted.
    fn stream_piece(
        &mut self,
        h: &Host,
        body: &[u8],
        last: bool,
        out: &mut impl Writer,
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
            Err(message) => self.failed(out, message, head_sent),
        }
    }

    fn stream_step(
        &mut self,
        h: &Host,
        state: &mut StreamState,
        body: &[u8],
        last: bool,
        out: &mut impl Writer,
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
        let mut output = Vec::new();
        let mut frames = std::mem::take(&mut state.frames);
        if !body.is_empty() {
            let parsed = state
                .parser
                .as_mut()
                .ok_or("native stream already ended")?
                .push_into(body, &mut frames);
            self.add_frames(state, &mut output, frames.drain(..))?;
            parsed.map_err(|_| "native stream exceeds bounded framing")?;
        }
        let mut completion = None;
        if last {
            let parser = state.parser.take().ok_or("native stream already ended")?;
            let binding = self
                .record
                .as_ref()
                .map(|record| (record.wire_model.as_str(), record.pricing_mode.as_str()));
            let done = parser.finish_into(&mut frames, binding);
            self.add_frames(state, &mut output, frames.drain(..))?;
            // A partial line cannot precede the locally generated terminal error as a complete SSE event.
            if done.terminal.is_some() {
                append(&mut state.terminal, &done.tail)?;
            }
            completion = Some(done);
        }
        state.frames = frames;
        let bound = self.record.as_ref().is_some_and(|r| !r.id.is_empty());
        if !bound && !last {
            return Ok(());
        }
        if !bound {
            return Err("native stream ended without attributable provider identity");
        }
        let prelude = std::mem::take(&mut state.prelude);
        let has_output = !prelude.is_empty() || !output.is_empty();
        if !state.head_sent && (has_output || last) {
            put_respond(out, self.status, &self.fields).map_err(|_| "answer does not fit")?;
            state.head_sent = true;
        }
        if has_output {
            // The writer reserves the whole BODY before copying any frame. First-ID
            // publication can then hold this answer until its conditional write succeeds.
            let parts: Vec<_> = std::iter::once(prelude.as_slice())
                .chain(output.iter().map(Vec::as_slice))
                .collect();
            out.put_parts(tag::BODY, &parts)
                .map_err(|_| "answer does not fit")?;
        }
        let Some(completion) = completion else {
            return Ok(());
        };
        let mut tail = std::mem::take(&mut state.terminal);
        let Some(terminal) = completion.terminal else {
            error_event(
                "native stream ended without authoritative completion",
                &mut tail,
            );
            put_audit(
                out,
                plane::AUDIT_DEGRADED,
                USAGE_UNRESOLVED,
                &["stream does not establish supported complete final usage evidence"],
            )
            .map_err(|_| "answer does not fit")?;
            out.put(tag::BODY, &tail)
                .map_err(|_| "answer does not fit")?;
            out.put(tag::END, &[]).map_err(|_| "answer does not fit")?;
            self.stage = Stage::Done;
            return Ok(());
        };
        let supported = matches!(
            completion.profile,
            crate::observations::native_stream::ProfileVerdict::Supported(_)
        );
        let status = self.status;
        match self.settle_usage(h, out, status, &terminal.interaction, supported) {
            Ok(Settle::Observing) => {
                // The tail goes once the final observation is receipted: never a second RESPOND.
                self.held = Some(Held::Tail(tail));
                Ok(())
            }
            Ok(Settle::Now) => {
                out.put(tag::BODY, &tail)
                    .map_err(|_| "answer does not fit")?;
                out.put(tag::END, &[]).map_err(|_| "answer does not fit")?;
                self.stage = Stage::Done;
                Ok(())
            }
            Err(_) => Err("cannot settle the stream's usage"),
        }
    }

    /// The session is over: any final observation still unanswered was stated; nothing more is owed.
    pub fn end(self, _h: &Host, _out: &mut Out<'_>) -> Result<(), Fail> {
        Ok(())
    }
}

fn append(target: &mut Vec<u8>, bytes: &[u8]) -> Result<(), &'static str> {
    if target.len().saturating_add(bytes.len()) > MAX_RESPONSE {
        return Err("native stream retention limit exceeded");
    }
    target.extend_from_slice(bytes);
    Ok(())
}

/// The SSE error event a failed native stream ends on, appended to `bytes`.
fn error_event(message: &str, bytes: &mut Vec<u8>) {
    bytes.extend_from_slice(b"event: error\ndata: ");
    let event = serde_json::to_vec(&serde_json::json!({"event_type":"error","error":{"code":"internal_error","message":message}})).unwrap_or_default();
    bytes.extend_from_slice(&event);
    bytes.extend_from_slice(b"\n\n");
}

#[cfg(test)]
#[path = "../tests/native_tests.rs"]
mod tests;
