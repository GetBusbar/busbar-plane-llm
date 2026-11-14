// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The LLM plane's door: the plane kind's memory-ABI table (`busbar_contract::abi::plane`) built
//! with the SDK's `plugin_door!` over the exchange's sans-I/O answers ([`crate::exchange`]). [`door`]
//! is the linked door; the same function is the dropped-in door once a `cdylib` exports it
//! (`busbar-plane-llm-plugin`, via `busbar_contract::export_door!`), so the two cannot answer
//! differently.

// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

mod native;

type StaticServices = KindStaticServices<busbar_contract::plugin::markers::PlaneKind>;

type Services = KindServices<busbar_contract::plugin::markers::PlaneKind>;

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use busbar_contract::abi::hook::{REQUEST_HAS_MAX_TOKENS, REQUEST_HAS_TOOLS, REQUEST_STREAM};
use busbar_contract::abi::host::conn::connector::{
    Need, DIRECTION_OUTBOUND, EGRESS_PROVIDER, KEEP_ALL_EXCEPT_DENIED,
};
use busbar_contract::abi::host::service::{ClockReading, MAX_RANDOM_FILL};
use busbar_contract::abi::mechanism::call::{AbiStr, Blob, OutHead, Outcome, Span};
use busbar_contract::abi::mechanism::door::{
    Section, Statement, SECTION_CONSUMED, SECTION_DECLARING,
};
use busbar_contract::abi::mechanism::door::{SECTION_REQUIRED, SECTION_SELECTS};
use busbar_contract::abi::mechanism::extensions;
use busbar_contract::abi::mechanism::lifecycle::GenIn;
use busbar_contract::abi::mechanism::ticket::{CompletionHandle, Ticket};
use busbar_contract::abi::plane::check::check_piece_in;
use busbar_contract::abi::plane::{
    ArriveIn, ArriveOut, BillableClass, DialectAuth, OnPieceIn, OnPieceOut, OpClass, OutField,
    PlaneOpenIn, PlaneSnapshot, PlaneTail, ProjectIn, ProjectOut, RefusalIn, RefusalOut, RouteCost,
    ServeIn, ServeOut, UnitCount, ANSWER_LAYOUT, CANCEL_ABORTED, CANCEL_FAILED, CANCEL_OK_PARTIAL,
    CLAIM_ENTRY, CLAIM_EXACT, CLAIM_PROBE, EMIT_DONE, EMIT_TO_FAR_END, FROM_CALLER, FROM_FAR_END,
    FROM_KERNEL, INGRESS_REQUEST_RESPONSE, INGRESS_RESPONSE_STREAM, PIECE_CUT, PIECE_FIELDS,
    PIECE_FINAL, PIECE_HAS_STATUS, PIECE_LAST, PRINCIPAL_NONE, PRINCIPAL_REQUIRED, REFUSAL_GATE,
    REFUSED_UNSUPPORTED_ACTION, ROUTE_DIRECT, ROUTE_POOL, SHAPE_PIECEWISE, SPAN_ABSENT,
    TAIL_FALLBACK, TAIL_PROBES, UNITS_FLOOR, UNITS_REPORTED, VERDICT_COUNT_REFUSED, VERDICT_HARD,
    VERDICT_NONE, VERDICT_OK, VERDICT_RETRY,
};
use busbar_contract::abi::plane::{CatalogIn, CatalogOut, CLAIM_CATALOG, DIALECT_PROVIDER};
use busbar_contract::abi::plane::{PlaneCancelIn, PlaneCancelOut};
use busbar_contract::abi::plane::{
    RecordWrite, AUDIT_APPLIED, AUDIT_DEGRADED, AUDIT_REJECTED, RECORD_AUDIT,
};
use busbar_contract::abi::plane::{CLAIM_RAW_AFFIX, CLAIM_SIGNED_INGRESS};
use busbar_contract::abi::sdk::door::{abi_str, statement};
use busbar_contract::abi::sdk::life::Refusal;
use busbar_contract::abi::sdk::plane::UnitCancel;
use busbar_contract::abi::sdk::plane_life::{Opened, PlaneLife, Published};
use busbar_contract::abi::sdk::publish::{ClaimSpec, SnapshotSpec};
use busbar_contract::abi::sdk::{
    Generations, Instance, Lent, Out, Safe, SafeSlot, Services as KindServices,
    Services as KindStaticServices,
};
use busbar_contract::abi::transport::{
    FAULT_CALLER, FAULT_HARD, FAULT_NONE, FAULT_RATE_LIMIT, FAULT_TRANSIENT,
};
use busbar_contract::ids::OpClassId;
use busbar_contract::provider_keys::EXT_PROVIDER_KEYS;
use busbar_contract::upstream::{Disposition, StatusClass};
use serde_json::Value;
use std::borrow::Cow;

use crate::dialect::DIALECTS;
use crate::exchange::arrive::{self, envelope_for, Arrived, Declined};
use crate::exchange::attempt::{self, stream_intent, FarRequest, StreamIntent};
use crate::exchange::reply::{At, Fault, Piece, Reply, ReplyCtx, Units, Verdict};
use crate::exchange::shaping::{sections, Shaping};
use crate::exchange::webhook::{self, Webhooks};
use crate::exchange::{handler_of, probe, project, refuse};
use crate::meta::PROVIDER_KEYS;

/// The protocol axis of the door's linked row: the plane's six dialect declarations in operator
/// order, as contract data (`crate::codec::protocol::ProtocolDecl`).
#[cfg(test)]
pub use crate::codec::DECLS as PROTOCOLS;

/// The version the Statement names: the crate's (a test pins the two equal).
pub const VERSION: &str = "1.6.0";

/// The most calls the kernel keeps in flight on one instance.
const MAX_INFLIGHT: u32 = 1024;

/// The human label.
const LABEL: &str = "LLM";
/// One registration of the `pools:` map.
const POOL_NOUN: &str = "pool";

/// The transport claim a far end is reached over.
const TRANSPORT: &str = "http";

const fn section(name: &'static str, flags: u32) -> Section {
    Section {
        name: abi_str(name),
        flags,
        ..Section::ZERO
    }
}

/// `pools:` declared; `providers:`, `models:` and `limits:` read beside it; `webhooks:` its own,
/// opened with as written (the receivers it switches on, [`webhook`]).
const SECTIONS: &[Section] = &[
    section(sections::POOLS, SECTION_DECLARING),
    section(sections::PROVIDERS, SECTION_CONSUMED | SECTION_REQUIRED),
    section(
        sections::MODELS,
        SECTION_CONSUMED | SECTION_REQUIRED | SECTION_SELECTS,
    ),
    section(sections::LIMITS, SECTION_CONSUMED),
    section(webhook::SECTION, 0),
    section(native::SECTION, 0),
];

const OPS: &[OpClassId] = crate::meta::OP_CLASSES;

/// A tail table of `$n` rows, row `i` built by the const fn `$row(i)`.
macro_rules! rows {
    ($ty:ty; $n:expr, $row:ident) => {{
        let mut out = [<$ty>::ZERO; $n];
        let mut i = 0;
        while i < $n {
            out[i] = $row(i);
            i += 1;
        }
        out
    }};
}

const fn dialect(i: usize) -> AbiStr {
    abi_str(DIALECTS[i].name)
}

const fn op(i: usize) -> OpClass {
    let name = abi_str(OPS[i].as_str());
    OpClass { op: name, name }
}

/// The token classes, the one source of this plane's token class names: the first four of the tail's
/// billable classes.
pub(crate) const TOKEN_CLASSES: [&str; 4] = [
    busbar_contract::records::UNIT_INPUT,
    busbar_contract::records::UNIT_OUTPUT,
    busbar_contract::records::UNIT_CACHE_READ,
    busbar_contract::records::UNIT_CACHE_WRITE,
];

const fn billable(i: usize) -> BillableClass {
    BillableClass {
        class: abi_str(TOKEN_CLASSES[i]),
        family: abi_str(busbar_contract::plane::TOKEN_FAMILY),
    }
}

const DIALECT_NAMES: &[AbiStr] = &rows!(AbiStr; DIALECTS.len(), dialect);
const OP_CLASSES: &[OpClass] = &rows!(OpClass; OPS.len(), op);
/// The open classes a far end counts beside its tokens, each `(class, family)`: every name the reply
/// can report in its open counts, from `codec/ir/open_class.rs` (each priced under
/// `rate_card.<model>.units`), so no count is dropped.
pub use crate::codec::ir::open_class::OPEN_CLASSES;

const fn open_class(k: usize) -> BillableClass {
    BillableClass {
        class: abi_str(OPEN_CLASSES[k].0),
        family: abi_str(OPEN_CLASSES[k].1),
    }
}

/// The fee unit the plane counts: one per billable request (`busbar_contract::plane::PER_REQUEST`),
/// reported as 1 exactly where the flat request fee is billed (a reply with a success caller status)
/// and never where it is refunded (the plane's report is the one fee decider).
pub const FEE_CLASS: &str = busbar_contract::plane::PER_REQUEST;
/// [`FEE_CLASS`]'s index in the tail's billable classes.
pub const FEE_CLASS_INDEX: u32 = 19;

// Preserve every historical index, including the request fee. New open classes follow it.
const LEGACY_OPEN_CLASSES: usize = 17;
const APPENDED_OPEN_FIRST: usize =
    crate::observations::profiles::FIRST_CLASS + crate::observations::profiles::CLASSES.len();

const fn open_class_index(k: usize) -> u32 {
    if k >= LEGACY_OPEN_CLASSES {
        return (APPENDED_OPEN_FIRST + k - LEGACY_OPEN_CLASSES) as u32;
    }
    let index = TOKEN_CLASSES.len() + k;
    (index + (index >= FEE_CLASS_INDEX as usize) as usize) as u32
}

/// Billable class `i`: historical tokens/open classes/fee, followed by newly appended classes.
const fn billable_class(i: usize) -> BillableClass {
    if i >= APPENDED_OPEN_FIRST {
        open_class(LEGACY_OPEN_CLASSES + i - APPENDED_OPEN_FIRST)
    } else if i >= crate::observations::profiles::FIRST_CLASS {
        BillableClass {
            class: abi_str(
                crate::observations::profiles::CLASSES
                    [i - crate::observations::profiles::FIRST_CLASS],
            ),
            family: abi_str(busbar_contract::plane::TOKEN_FAMILY),
        }
    } else if i < TOKEN_CLASSES.len() {
        billable(i)
    } else if i < FEE_CLASS_INDEX as usize {
        open_class(i - TOKEN_CLASSES.len())
    } else if i > FEE_CLASS_INDEX as usize {
        open_class(i - TOKEN_CLASSES.len() - 1)
    } else {
        BillableClass {
            class: abi_str(FEE_CLASS),
            family: abi_str("request"),
        }
    }
}

const _: () = assert!(
    TOKEN_CLASSES.len() + LEGACY_OPEN_CLASSES + 1 == crate::observations::profiles::FIRST_CLASS
);
const BILLABLE_CLASSES: &[BillableClass] = &rows!(BillableClass; APPENDED_OPEN_FIRST + OPEN_CLASSES.len() - LEGACY_OPEN_CLASSES, billable_class);
/// The tail's fee units: [`FEE_CLASS`].
const FEE_UNITS: &[AbiStr] = &[abi_str(FEE_CLASS)];

/// The first two entries of `TOKEN_CLASSES` and the token counts returned by `counts`.
const INPUT_TOKEN_CLASS_INDEX: u32 = 0;
const OUTPUT_TOKEN_CLASS_INDEX: u32 = 1;
/// Historical default routing score: the mean of the input and output token prices.
const INPUT_OUTPUT_ROUTE_WEIGHT: f64 = 0.5;
const ROUTE_COST: &[RouteCost] = &[
    RouteCost {
        class: INPUT_TOKEN_CLASS_INDEX,
        _reserved: 0,
        weight: INPUT_OUTPUT_ROUTE_WEIGHT,
    },
    RouteCost {
        class: OUTPUT_TOKEN_CLASS_INDEX,
        _reserved: 0,
        weight: INPUT_OUTPUT_ROUTE_WEIGHT,
    },
];

/// The outbound auth styles the members are bound under: each dialect's default (`egress_style`),
/// then the provider `auth:` overrides the grammar accepts (`api-key` is also a default), each named
/// once.
pub const EGRESS_STYLES: &[&str] = &[
    DIALECTS[1].egress_style,
    DIALECTS[0].egress_style,
    DIALECTS[2].egress_style,
    DIALECTS[3].egress_style,
    "jwt-bearer",
    "oauth-client-credentials",
];
const _: () = assert!(
    const_eq(DIALECTS[1].egress_style, DIALECTS[4].egress_style)
        && const_eq(DIALECTS[1].egress_style, DIALECTS[5].egress_style)
        && !const_eq(DIALECTS[0].egress_style, DIALECTS[1].egress_style)
        && !const_eq(DIALECTS[2].egress_style, DIALECTS[1].egress_style)
        && !const_eq(DIALECTS[3].egress_style, DIALECTS[1].egress_style),
    "EGRESS_STYLES names every dialect's default style, each once"
);

/// The tail's per-dialect flags: a provider's `protocol`
const DIALECT_FLAG: u32 = DIALECT_PROVIDER;

const fn dialect_auth(i: usize) -> DialectAuth {
    let params = DIALECTS[i].egress_params.as_bytes();
    DialectAuth {
        dialect: i as u32,
        flags: DIALECT_FLAG,
        style: abi_str(DIALECTS[i].egress_style),

        params: if params.is_empty() {
            Blob::ABSENT
        } else {
            Blob::json(params)
        },
    }
}

/// The tail's `dialect_auth`: each dialect's default outbound style.
const DIALECT_AUTH: &[DialectAuth] = &rows!(DialectAuth; DIALECTS.len(), dialect_auth);

pub(crate) const fn const_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Response head fields the plane never reads beyond the kernel's strip list: what a far end derives
/// from busbar's own credential and tenant, every dialect's governed response fields (`governed_response_headers`),
/// and the cookies a far end sets for busbar's own connection ([`crate::dialect::ACCOUNT_RESPONSE_HEADERS`]).
pub const DENY_RESPONSE_HEADERS: &[&str] = &[
    DIALECTS[0].governed_response_headers[0],
    DIALECTS[1].governed_response_headers[0],
    DIALECTS[1].governed_response_headers[1],
    crate::dialect::ACCOUNT_RESPONSE_HEADERS[0],
    crate::dialect::ACCOUNT_RESPONSE_HEADERS[1],
];
const DENIED: &[AbiStr] = &[
    abi_str(DENY_RESPONSE_HEADERS[0]),
    abi_str(DENY_RESPONSE_HEADERS[1]),
    abi_str(DENY_RESPONSE_HEADERS[2]),
    abi_str(DENY_RESPONSE_HEADERS[3]),
    abi_str(DENY_RESPONSE_HEADERS[4]),
];

const fn need(auth: &'static str) -> Need {
    let mut n = Need::EMPTY.with_deny_response_headers(DENIED);
    n.direction = DIRECTION_OUTBOUND;
    n.egress_class = EGRESS_PROVIDER;
    n.transport = abi_str(TRANSPORT);
    n.auth = abi_str(auth);
    n.keep_mode = KEEP_ALL_EXCEPT_DENIED;
    n
}

/// The plane's needs: outbound to a configured provider over the claim's transport, one per
/// outbound style a member may be bound under ([`EGRESS_STYLES`]).
pub const NEEDS: &[Need] = &[
    need(EGRESS_STYLES[0]),
    need(EGRESS_STYLES[1]),
    need(EGRESS_STYLES[2]),
    need(EGRESS_STYLES[3]),
    need(EGRESS_STYLES[4]),
    need(EGRESS_STYLES[5]),
];

/// The resource a grant names on this plane: a pool (a key's `allowed_pools`), so the kernel judges a route as named against the caller's grant.
const SCOPE_KINDS: &[AbiStr] = &[abi_str("pool")];

/// Response media types delivered piece by piece through the memory ABI.
const STREAMING_CONTENT_TYPES: &[AbiStr] = &[
    abi_str(crate::codec::protocol::TEXT_EVENT_STREAM),
    abi_str(crate::exchange::invoke::EVENTSTREAM),
];

/// The Statement tail: the plane's static facts.
const TAIL_ROW: PlaneTail = {
    let mut t = PlaneTail::EMPTY
        .with_record_kinds(&[abi_str(crate::observations::lookup::RECORD_KIND)])
        .with_streaming_content_types(STREAMING_CONTENT_TYPES)
        .with_dialects(DIALECT_NAMES)
        .with_dialect_auth(DIALECT_AUTH)
        .with_scope_kinds(SCOPE_KINDS)
        .with_op_classes(OP_CLASSES)
        .with_billable_classes(BILLABLE_CLASSES)
        .with_class_parents(&[
            busbar_contract::abi::plane::ClassParent {
                child: 20,
                parent: 3,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 21,
                parent: 3,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 22,
                parent: 0,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 23,
                parent: 1,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 24,
                parent: 2,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 25,
                parent: 0,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 26,
                parent: 1,
            },
            busbar_contract::abi::plane::ClassParent {
                child: 27,
                parent: 2,
            },
        ])
        .with_fee_units(FEE_UNITS)
        .with_route_cost(ROUTE_COST)
        .with_refusal_statuses(&crate::refusal::REFUSAL_STATUSES);
    t.flags = TAIL_FALLBACK | TAIL_PROBES | busbar_contract::abi::plane::TAIL_AUTHENTICATED_ROUTE;
    t.ingress = INGRESS_REQUEST_RESPONSE | INGRESS_RESPONSE_STREAM;

    t.dispatch_shape = SHAPE_PIECEWISE;

    t.answer_layout = ANSWER_LAYOUT;
    t.scope = abi_str(sections::POOLS);
    t.label = abi_str(LABEL);

    t.subject_noun = abi_str(POOL_NOUN);
    t.admin_noun = abi_str(POOL_NOUN);
    t.cli_help = abi_str(crate::meta::CLI_HELP_TEXT);
    t
};
/// The Statement tail, as the Statement points at it.
pub const TAIL: &PlaneTail = &TAIL_ROW;

/// The Statement's extensions: the plane's provider keys ([`crate::meta::PROVIDER_KEYS`]) under the
/// contract's one key for them, built at compile time.
const PROVIDER_EXTENSION: &[u8] = &extensions::entry::<
    { extensions::entry_len(EXT_PROVIDER_KEYS, PROVIDER_KEYS.as_bytes()) },
>(EXT_PROVIDER_KEYS, PROVIDER_KEYS.as_bytes());
const CONDITIONAL_EXTENSION: &[u8] = &extensions::entry::<
    {
        extensions::entry_len(
            busbar_contract::abi::sdk::plane::conditional::CAPABILITY,
            b"1",
        )
    },
>(
    busbar_contract::abi::sdk::plane::conditional::CAPABILITY,
    b"1",
);
const GUARD_EXTENSION: &[u8] = &extensions::entry::<
    {
        extensions::entry_len(
            busbar_contract::abi::sdk::plane::conditional::REQUIRED_KINDS,
            &[1, 0, 0, 0, 0, 0, 0, 0],
        )
    },
>(
    busbar_contract::abi::sdk::plane::conditional::REQUIRED_KINDS,
    &[1, 0, 0, 0, 0, 0, 0, 0],
);
const OPTIONAL_EXTENSION: &[u8] = &extensions::entry::<
    {
        extensions::entry_len(
            busbar_contract::abi::sdk::plane::conditional::OPTIONAL,
            b"1",
        )
    },
>(
    busbar_contract::abi::sdk::plane::conditional::OPTIONAL,
    b"1",
);
const EXTENSIONS_LEN: usize = PROVIDER_EXTENSION.len()
    + CONDITIONAL_EXTENSION.len()
    + GUARD_EXTENSION.len()
    + OPTIONAL_EXTENSION.len();
pub(crate) const EXTENSIONS: &[u8] = &{
    let mut bytes = [0; EXTENSIONS_LEN];
    let parts = [
        PROVIDER_EXTENSION,
        CONDITIONAL_EXTENSION,
        GUARD_EXTENSION,
        OPTIONAL_EXTENSION,
    ];
    let mut offset = 0;
    let mut part = 0;
    while part < parts.len() {
        let mut i = 0;
        while i < parts[part].len() {
            bytes[offset] = parts[part][i];
            offset += 1;
            i += 1;
        }
        part += 1;
    }
    bytes
};

/// The schema of the lifecycle shaping envelope, separate from dialect requests.
const SETTINGS_SCHEMA: &[u8] = include_bytes!("settings.schema.json");

/// The Statement: the plane's key and version, its sections, its needs, its tail and its extensions.
pub const STATEMENT: Statement = {
    let mut s = statement(crate::meta::KEY, VERSION, MAX_INFLIGHT)
        .with_kind_tail(TAIL)
        .with_sections(SECTIONS)
        .with_needs(NEEDS);
    s.settings_schema = Blob::json(SETTINGS_SCHEMA);
    s.extensions = Blob::of(EXTENSIONS);
    s
};

/// The settings blob read as the plane's tables: `{section: value}` for the sections it reads; an
/// empty blob is no section at all.
pub fn read_settings(settings: &[u8]) -> Result<Shaping, String> {
    crate::exchange::settings::read(settings)
}

/// One answer to one piece, in plain data, before it is written into the host's buffers. Its bytes
/// may borrow the piece they answer (a relayed far-end piece): written straight into the reply
/// buffer, they are copied only when part of them must wait for the next call ([`Pending`]).
#[derive(Debug, Default)]
struct AnswerOf<'a> {
    /// The bytes and fields are bound for the far end; otherwise for the caller.
    to_far_end: bool,
    /// The answer opens the far-end request: its verb and target are the unit's request's.
    request: bool,
    /// The caller's status, on the answer that opens the caller's reply; `0` otherwise.
    status: u32,
    /// Head fields: the far-end request's, or the caller's reply's.
    fields: Fields,
    /// The bytes.
    bytes: Payload<'a>,
    /// The cumulative units.
    units: Vec<UnitCount>,
    /// `VERDICT_*`.
    verdict: u32,
    /// `FAULT_*`: the breaker's reading of this answer, written once, on its first window.
    fault: u8,
    /// The reason that reading states, in neutral words, written with it (empty: none).
    fault_reason: Vec<u8>,
    /// `TAP_FAULT_*`: why the usage tap could not read the body, beside the units; written once,
    /// on the first window, for the kernel to count.
    tap_fault: u8,
    /// The caller's reply is complete.
    done: bool,
    /// The unit's audit rows, each written as a `RECORD_AUDIT` (see [`Answer::audit_rows`]).
    audits: Audits,
}

/// The audit rows an answer writes, `(outcome, action, resource)` each: what a TRANSLATE attempt
/// could not carry (degraded `egress.control_unrepresentable` rows), a stream synthesised from a
/// whole answer ([`STREAM_SYNTHESIZED`]), and a native answer's fixed degraded row. Each row's
/// resource is written straight into the host's arena from the words it is made of.
#[derive(Debug, Default)]
struct Audits {
    /// The request's dropped controls, `<control> on <egress>`, read off the unit's request.
    controls: bool,
    /// A TRANSLATE answer's dropped wire paths, `<path> from <dialect>`.
    paths: Vec<String>,
    /// The stream was synthesised from a whole answer.
    synthesized: bool,
    /// One fixed `(outcome, action, resource)` row.
    fixed: Option<(u32, &'static [u8], &'static [u8])>,
}

/// The action of a dropped control's audit row.
const DROPPED_CONTROL: &[u8] = b"egress.control_unrepresentable";

/// The action of the audit row an egress refusal writes (outcome `rejected`): the request was
/// refused before dial because the far end's dialect cannot carry it.
const EGRESS_UNREPRESENTABLE: &[u8] = b"egress.unrepresentable";

/// The action of the audit row a stream synthesised from a whole answer writes (busbar answers in
/// the caller's dialect and mode, and marks the conversion): its outcome is
/// `applied`, its resource names the far end's dialect.
pub(crate) const STREAM_SYNTHESIZED: &[u8] = b"egress.stream_synthesized";

/// An answer's bytes: the piece's own, borrowed for the call; the plane's, owned; or bytes the unit
/// already holds (its arrival's body), shared.
#[derive(Debug)]
enum Payload<'a> {
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
    Shared(bytes::Bytes),
}

impl Default for Payload<'_> {
    fn default() -> Self {
        Payload::Owned(Vec::new())
    }
}

impl std::ops::Deref for Payload<'_> {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Payload::Borrowed(bytes) => bytes,
            Payload::Owned(bytes) => bytes,
            Payload::Shared(bytes) => bytes,
        }
    }
}

impl From<Vec<u8>> for Payload<'_> {
    fn from(bytes: Vec<u8>) -> Self {
        Payload::Owned(bytes)
    }
}

impl From<bytes::Bytes> for Payload<'_> {
    fn from(bytes: bytes::Bytes) -> Self {
        Payload::Shared(bytes)
    }
}

impl<'a> From<Cow<'a, [u8]>> for Payload<'a> {
    fn from(bytes: Cow<'a, [u8]>) -> Self {
        match bytes {
            Cow::Borrowed(bytes) => Payload::Borrowed(bytes),
            Cow::Owned(bytes) => Payload::Owned(bytes),
        }
    }
}

/// An answer that owns its bytes: one kept across calls.
type Answer = AnswerOf<'static>;

impl AnswerOf<'_> {
    /// The walk ends here: nothing for the far end, nothing more for the caller.
    fn hard() -> Self {
        AnswerOf {
            verdict: VERDICT_HARD,
            done: true,
            ..AnswerOf::default()
        }
    }

    /// This answer with its bytes from `from` on owned, for a later call to go on writing.
    fn rest_owned(self, from: usize) -> Answer {
        let bytes = match self.bytes {
            Payload::Owned(mut bytes) => {
                bytes.drain(..from);
                Payload::Owned(bytes)
            }
            Payload::Shared(bytes) => Payload::Shared(bytes.slice(from..)),
            Payload::Borrowed(bytes) => Payload::Owned(bytes[from..].to_vec()),
        };
        AnswerOf {
            to_far_end: self.to_far_end,
            request: self.request,
            status: self.status,
            fields: self.fields,
            bytes,
            units: self.units,
            verdict: self.verdict,
            fault: self.fault,
            fault_reason: self.fault_reason,
            tap_fault: self.tap_fault,
            done: self.done,
            audits: self.audits,
        }
    }

    /// The answer with the bytes still owed from `sent` on held by the unit: borrowed bytes are
    /// written into the unit's spill buffer (reused across its pieces), owned bytes stay where they
    /// are. Answers the bytes already sent of what is kept, and whether the spill buffer holds them.
    fn detach(self, sent: usize, spill: &mut Vec<u8>) -> (Answer<'static>, usize, bool) {
        let (bytes, sent, spilled) = match self.bytes {
            Cow::Owned(bytes) => (bytes, sent, false),
            Cow::Borrowed(bytes) => {
                let mut kept = std::mem::take(spill);
                kept.clear();
                kept.extend_from_slice(bytes.get(sent..).unwrap_or_default());
                (kept, 0, true)
            }
        };
        let answer = Answer {
            to_far_end: self.to_far_end,
            request: self.request,
            status: self.status,
            fields: self.fields,
            bytes: Cow::Owned(bytes),
            verdict: self.verdict,
            fault: self.fault,
            fault_reason: self.fault_reason,
            tap_fault: self.tap_fault,
            done: self.done,
            audits: self.audits,
        };
        (answer, sent, spilled)
    }
}

/// An answer part-way out.
#[derive(Debug)]
struct PendingOf<'a> {
    answer: AnswerOf<'a>,
    /// Bytes of `answer.bytes` already emitted.
    sent: usize,
    /// The head, fields and units are out.
    opened: bool,
    /// `answer.bytes` is the unit's spill buffer, handed back once delivered.
    spilled: bool,
}

/// An answer part-way out across calls.
type Pending = PendingOf<'static>;

/// What the door keeps for one unit, from its `arrive` to its end.
struct UnitState {
    native: Option<native::Native>,
    /// The generation's tables the unit arrived on.
    shaping: Arc<Shaping>,
    /// The arrival, read once at `arrive`.
    arrived: Option<Arrived>,
    /// The caller's head fields, kept for every attempt's request: each field's name then value,
    /// back to back in one buffer that wipes on every drop path.
    caller: zeroize::Zeroizing<Vec<u8>>,
    /// Each caller field's `(name end, value end)` in [`UnitState::caller`].
    caller_ends: Vec<(usize, usize)>,
    /// The arrival's refusal, rendered from at `refusal`.
    declined: Option<Declined>,
    /// A probe unit: no caller, one member.
    probe: bool,
    /// The current attempt's member.
    member: String,
    /// The request the current attempt wrote.
    request: Option<FarRequest>,
    /// The caller's stream intent, read once per attempt off the request it was written from.
    intent: StreamIntent,
    /// The current attempt's answer.
    reply: Option<Reply>,
    /// The clock at the attempt's start (monotonic nanoseconds).
    started: Option<u64>,
    /// The status the current attempt's far end answered under (`0` before its head).
    far_status: u16,
    /// The answer the driver's re-call is owed.
    pending: Option<Pending>,
    /// The current answer's units, written when it is computed and read when it opens.
    units: Vec<UnitCount>,
    /// The far end's last cumulative counts, as the unit last reported them.
    reported: Vec<UnitCount>,
    /// Bytes a borrowed answer still owed when its call ended, kept for the driver's re-call.
    spill: Vec<u8>,
    /// The caller was answered under a success status: the request's fee unit was incurred.
    fee: bool,
    /// The kernel stated the current attempt's answer will not be failed over (`PIECE_FINAL`): a
    /// retry verdict on it ends the unit like any other done answer.
    final_answer: bool,
    /// A unit the plane answers itself (a webhook delivery, `ROUTE_LOCAL`): no far end, no fee.
    local: bool,
    /// The local unit's acknowledgement, answered on the caller's last piece.
    ack: Option<Vec<u8>>,
}

impl UnitState {
    fn new(shaping: Arc<Shaping>) -> Self {
        UnitState {
            native: None,
            shaping,
            arrived: None,
            caller: zeroize::Zeroizing::new(Vec::new()),
            caller_ends: Vec::new(),
            declined: None,
            probe: false,
            member: String::new(),
            request: None,
            intent: StreamIntent::default(),
            reply: None,
            started: None,
            far_status: 0,
            pending: None,
            units: Vec::new(),
            reported: Vec::new(),
            spill: Vec::new(),
            fee: false,
            final_answer: false,
            local: false,
            ack: None,
        }
    }

    /// Keep one caller head field.
    fn keep_caller_field(&mut self, name: &[u8], value: &[u8]) {
        self.caller.extend_from_slice(name);
        let name_end = self.caller.len();
        self.caller.extend_from_slice(value);
        self.caller_ends.push((name_end, self.caller.len()));
    }

    /// The caller's head fields, in order.
    fn caller_iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut start = 0;
        self.caller_ends.iter().map(move |&(name_end, end)| {
            let field = (&self.caller[start..name_end], &self.caller[name_end..end]);
            start = end;
            field
        })
    }

    /// The caller's head fields as the exchange's readers take them.
    fn caller_fields(&self) -> Vec<(&[u8], &[u8])> {
        self.caller_iter().collect()
    }
}

/// The door's unit book: each unit by the kernel's key from `arrive` to its end, and the ticket its
/// pieces last came on (how a `cancel` naming no unit finds it). Every way a unit ends leaves
/// nothing of it here, its ticket binding included, so neither map grows with the units served.
#[derive(Debug)]
pub struct UnitBook<S> {
    units: foldhash::HashMap<u64, S>,
    tickets: foldhash::HashMap<Ticket, u64>,
    ticket_of: foldhash::HashMap<u64, Ticket>,
}

impl<S> Default for UnitBook<S> {
    fn default() -> Self {
        UnitBook {
            units: foldhash::HashMap::default(),
            tickets: foldhash::HashMap::default(),
            ticket_of: foldhash::HashMap::default(),
        }
    }
}

impl<S> UnitBook<S> {
    /// The unit is held under `unit` (its `arrive`, or its state put back after a call).
    pub fn hold(&mut self, unit: u64, state: S) {
        self.units.insert(unit, state);
    }

    /// The unit leaves the map for a call; its ticket binding stays until it [`UnitBook::ends`].
    pub fn take(&mut self, unit: u64) -> Option<S> {
        self.units.remove(&unit)
    }

    /// The unit's pieces come on `ticket`: a `cancel` on it finds the unit. A ticket the unit came
    /// on before is unbound.
    pub fn bind(&mut self, ticket: Ticket, unit: u64) {
        if let Some(old) = self.ticket_of.insert(unit, ticket) {
            if old != ticket {
                self.tickets.remove(&old);
            }
        }
        self.tickets.insert(ticket, unit);
    }

    /// The unit ended (its reply complete, or refused): its ticket binding goes with it.
    pub fn ends(&mut self, unit: u64) {
        self.units.remove(&unit);
        if let Some(ticket) = self.ticket_of.remove(&unit) {
            self.tickets.remove(&ticket);
        }
    }

    /// A `cancel` of `unit` (the kernel's key the cancel names; `0` names none) else of the unit
    /// bound to `ticket`: that unit leaves the book, its ticket binding with it, and its state is
    /// handed back.
    pub fn cancel(&mut self, UnitCancel { ticket, unit }: UnitCancel) -> Option<S> {
        let unit = if unit == 0 {
            *self.tickets.get(&ticket)?
        } else {
            unit
        };
        if let Some(bound) = self.ticket_of.remove(&unit) {
            self.tickets.remove(&bound);
        }
        self.units.remove(&unit)
    }

    /// What the book holds: `(units, ticket bindings)`.
    #[must_use]
    #[cfg(test)]
    pub fn held(&self) -> (usize, usize) {
        (self.units.len(), self.tickets.len())
    }
}

/// One instance: every live generation's snapshot and tables, the units in flight, and the host's
/// clock.
pub struct LlmDoor {
    leases: busbar_contract::abi::sdk::life::Leases,
    native: crate::observations::native_request::NativeConfig,
    generations: Generations<PlaneSnapshot>,
    shapings: Mutex<BTreeMap<u64, Arc<Shaping>>>,
    units: Mutex<UnitBook<UnitState>>,
    services: Option<StaticServices>,
    /// The receivers the `webhooks:` section switched on at open.
    webhooks: Webhooks,
}

/// A lock, through a poisoning: the maps it guards hold no invariant a panicking holder breaks.
fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LlmDoor {
    /// The newest generation's tables.
    fn current(&self) -> Option<Arc<Shaping>> {
        guard(&self.shapings)
            .last_key_value()
            .map(|(_, s)| Arc::clone(s))
    }

    /// The codec host this instance hands its codecs: the host services it was given at open.
    fn host(&self) -> DoorHost {
        DoorHost(self.services)
    }
}

/// A ticketless handle: the two services a codec reads never pend, so they are called outside any
/// op's ticket (the host runs a ticketless call fresh every time and stores nothing).
const UNTICKETED: CompletionHandle = CompletionHandle {
    ticket: Ticket::NONE,
    ..CompletionHandle::ZERO
};

/// THE DOOR'S CODEC HOST: the [`CodecHost`](crate::codec::cells::CodecHost) this plane's codecs
/// are handed, down their call graph, over the host services the instance was given at open — the
/// host's CSPRNG (`random.fill`, at most [`MAX_RANDOM_FILL`] bytes a call, so a larger draw is
/// several) and the host's wall clock (`clock.now`, whole seconds). A host that serves neither
/// answers each one's failure path: no entropy, no clock.
#[derive(Clone, Copy)]
struct DoorHost(Option<StaticServices>);

impl DoorHost {
    /// One reading of the host's clock; none when the host serves no clock.
    fn clock(&self) -> Option<ClockReading> {
        self.0.and_then(|s| s.clock_now(UNTICKETED).ok())
    }
}

impl crate::codec::cells::CodecHost for DoorHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        let Some(services) = self.0 else {
            return false;
        };
        let most = usize::try_from(MAX_RANDOM_FILL).unwrap_or(usize::MAX);
        out.chunks_mut(most)
            .all(|chunk| services.random_fill(UNTICKETED, chunk).is_ok())
    }

    fn wall_clock_now(&self) -> Option<u64> {
        self.0
            .and_then(|s| s.clock_now(UNTICKETED).ok())
            .map(|reading| reading.wall_ns / 1_000_000_000)
    }

    fn monotonic_ns(&self) -> Option<u64> {
        self.0
            .and_then(|s| s.clock_now(UNTICKETED).ok())
            .map(|reading| reading.mono_ns)
    }
}

/// One claim: its verb, its target, whether the target is exact (else its whole subtree), and the
/// dialect a refusal on it wears before `arrive` has read the arrival.
type ClaimRow = (&'static str, &'static str, bool, &'static str);

/// The verbs the fallback answers on any path (a dialect path hit with another
/// verb reads the dialect's 405 from `arrive`; any other path its not-found).
const FALLBACK_VERBS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

/// The dialects' own paths, each with the dialect its path shape names (the rule
/// [`crate::exchange::arrive::envelope_for`] renders a refusal by): exact where one path is
/// named, the whole subtree where a family is.
const DIALECT_CLAIMS: [ClaimRow; 7] = [
    ("POST", "/v1/messages", true, "anthropic"),
    ("POST", "/v1/chat/completions", true, "openai"),
    ("POST", "/v1/responses", true, "responses"),
    ("POST", "/v2/chat", true, "cohere"),
    ("POST", "/v1beta/models", false, "gemini"),
    ("POST", "/model", false, "bedrock"),
    ("POST", "/v1/models", false, "openai"),
];

/// The Gemini entry span.
const GEMINI_INGRESS: &str = "gemini_ingress";
/// The Bedrock Converse entry span.
const BEDROCK_CONVERSE: &str = "bedrock_converse";
/// The Bedrock Converse stream entry span.
const BEDROCK_CONVERSE_STREAM: &str = "bedrock_converse_stream";
/// No entry span: the request's entry is read here, and it opens none.
const NO_ENTRY: &str = "";

/// The entry facts (`docs/observability.md`, Tracing): which entry span an arrival opens, read by the
/// host in this order ahead of any claim's own, each an entry fact ([`CLAIM_ENTRY`]) that mounts no
/// route, `(target, span)`, rung for rung:
///
/// 1. its named and ad-hoc routes, matched first: `named` records `pool`, `adhoc` records `provider`
///    and `model`;
/// 2. its protocol ladder, head fields first: a SigV4 `authorization` is Bedrock (entry Converse or
///    Converse stream by the path's end, else none); `anthropic-version`, `anthropic-beta` and
///    `x-api-key` are Anthropic (no entry span); `x-goog-api-key` is Gemini;
/// 3. then the path: a Gemini action verb anywhere, the Gemini models surfaces under `/v1/models/`
///    and `/v1beta/models/` (never the bare surface), a path holding `/v1/messages` (Anthropic),
///    then a Converse path (Bedrock).
const ENTRY_FACTS: [(&str, &str); 19] = [
    ("path:/{pool}/v1/messages", "named"),
    ("path:/{provider}/{model}/v1/messages", "adhoc"),
    (
        "field:authorization=AWS4-HMAC-SHA256 path:*/converse",
        BEDROCK_CONVERSE,
    ),
    (
        "field:authorization=AWS4-HMAC-SHA256 path:*/converse-stream",
        BEDROCK_CONVERSE_STREAM,
    ),
    ("field:authorization=AWS4-HMAC-SHA256", NO_ENTRY),
    ("field:anthropic-version", NO_ENTRY),
    ("field:anthropic-beta", NO_ENTRY),
    ("field:x-goog-api-key", GEMINI_INGRESS),
    ("field:x-api-key", NO_ENTRY),
    ("path:*:generateContent*", GEMINI_INGRESS),
    ("path:*:streamGenerateContent*", GEMINI_INGRESS),
    ("path:*:embedContent*", GEMINI_INGRESS),
    ("path:*:batchEmbedContents*", GEMINI_INGRESS),
    ("path:*:predict*", GEMINI_INGRESS),
    ("path:/v1/models/*", GEMINI_INGRESS),
    ("path:/v1beta/models/*", GEMINI_INGRESS),
    ("path:*/v1/messages*", NO_ENTRY),
    ("path:*/converse", BEDROCK_CONVERSE),
    ("path:*/converse-stream", BEDROCK_CONVERSE_STREAM),
];

/// The signed paths: request shapes whose callers sign each request (the bedrock converse surfaces),
/// claimed as raw affixes flagged `CLAIM_SIGNED_INGRESS`.
const SIGNED_CLAIMS: [&str; 2] = ["/model/*/converse", "/model/*/converse-stream"];

/// The list-models catalog routes: `GET` on each listing path,
/// exact, answered with no unit by [`CatalogSlot`] over the names the kernel lists for the caller.
const CATALOG_PATHS: [&str; 2] = [
    crate::exchange::catalog::PATH,
    crate::exchange::catalog::BETA_PATH,
];

/// The plane's claims: [`DIALECT_CLAIMS`], the [`ENTRY_FACTS`], the [`SIGNED_CLAIMS`], the
/// [`CATALOG_PATHS`], then the fallback, a prefix claim on `/` per verb wearing the residual
/// default dialect, appended to `all`.
fn push_claims(all: &mut Vec<ClaimSpec>) {
    let fallback = crate::exchange::arrive::envelope_for("/");
    let dialect_of = |dialect: &str| u16::try_from(dialect_index(dialect)).unwrap_or(0);
    let catalogs = CATALOG_PATHS.iter().map(|&path| {
        let mut claim = ClaimSpec::new("GET", path, TRANSPORT, CLAIM_EXACT | CLAIM_CATALOG);
        claim.refusal_dialect = dialect_of(crate::exchange::arrive::envelope_for(path));
        claim
    });
    let model = std::iter::once({
        let mut claim = ClaimSpec::new(
            "GET",
            crate::exchange::catalog::MODEL_PATH_PREFIX,
            TRANSPORT,
            CLAIM_CATALOG,
        );
        claim.refusal_dialect = dialect_of("openai");
        claim
    });
    let claimed = DIALECT_CLAIMS
        .iter()
        .copied()
        .map(|(verb, target, exact, dialect)| {
            let flags = if exact { CLAIM_EXACT } else { 0 };
            let mut claim = ClaimSpec::new(verb, target, TRANSPORT, flags);
            claim.refusal_dialect = dialect_of(dialect);
            claim
        });
    let entries = ENTRY_FACTS.iter().map(|&(target, span)| {
        ClaimSpec::new("POST", target, TRANSPORT, CLAIM_ENTRY).with_arrival_span(span)
    });
    let signed = SIGNED_CLAIMS.iter().map(|&target| {
        let mut claim = ClaimSpec::new(
            "POST",
            target,
            TRANSPORT,
            CLAIM_RAW_AFFIX | CLAIM_SIGNED_INGRESS,
        );
        claim.refusal_dialect = dialect_of(crate::exchange::arrive::envelope_for(target));
        claim
    });
    let fallbacks = FALLBACK_VERBS.iter().map(|&verb| {
        let mut claim = ClaimSpec::new(verb, "/", TRANSPORT, 0);
        claim.refusal_dialect = dialect_of(fallback);
        claim
    });
    all.extend(
        claimed
            .chain(entries)
            .chain(signed)
            .chain(catalogs)
            .chain(fallbacks),
    );
}

/// The plane's claims ([`push_claims`]) on their own.
#[cfg(test)]
#[must_use]
pub fn claims() -> Vec<ClaimSpec> {
    let mut all = Vec::new();
    push_claims(&mut all);
    all
}

/// The receivers' claims: each webhook receiver its `webhooks:` section switches on, an exact path
/// that ranks above the fallback's prefix claim, appended to `all`.
fn push_webhook_claims(webhooks: Webhooks, all: &mut Vec<ClaimSpec>) {
    if webhooks.openai_responses {
        let mut claim = ClaimSpec::new("POST", webhook::PATH, TRANSPORT, CLAIM_EXACT);
        claim.refusal_dialect = u16::try_from(dialect_index(RESPONSES)).unwrap_or(0);
        all.push(claim);
    }
}

/// The receivers' claims ([`push_webhook_claims`]) on their own.
#[cfg(test)]
#[must_use]
pub fn webhook_claims(webhooks: Webhooks) -> Vec<ClaimSpec> {
    let mut all = Vec::new();
    push_webhook_claims(webhooks, &mut all);
    all
}

/// The dialect a Responses webhook unit and its refusals wear.
const RESPONSES: &str = "responses";

/// The generation's snapshot: the plane's claims, and its receivers' claims.
fn snapshot(webhooks: Webhooks, native_enabled: bool) -> SnapshotSpec {
    let mut spec = SnapshotSpec::default();
    push_claims(&mut spec.claims);
    push_webhook_claims(webhooks, &mut spec.claims);
    native::push_claims(native_enabled, &mut spec.claims);
    spec
}

fn dialect_index(name: &str) -> u32 {
    DIALECTS
        .iter()
        .position(|d| d.name == name)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or(0)
}

/// The route an arrival names: the model it asked for, as the entry inside the plane's own
/// sections, and what that entry is.
#[must_use]
pub fn route_of<'a>(shaping: &Shaping, model: &'a str) -> (u8, &'a str) {
    let class = if shaping.pools.contains_key(model) {
        ROUTE_POOL
    } else {
        ROUTE_DIRECT
    };
    (class, model)
}

fn op_class_index(arrived: &Arrived) -> u32 {
    op_class_of(arrived.operation)
}

/// The index of an operation's class in the tail's op-class list (`0` when it names none).
fn op_class_of(operation: busbar_contract::operation::OpVerb) -> u32 {
    OPS.iter()
        .position(|op| op.as_str() == operation.name())
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or(0)
}

/// The far end's cumulative counts ([`push_counts`]) on their own.
#[cfg(test)]
#[must_use]
pub fn counts(units: &Units) -> Vec<UnitCount> {
    let mut out = Vec::new();
    push_counts(units, &mut out);
    out
}

/// The far end's cumulative counts, in the tail's billable-class order: tokens in, tokens out,
/// cache read, cache write, then each open class it counted ([`OPEN_CLASSES`]), appended to `out`.
fn push_counts(units: &Units, out: &mut Vec<UnitCount>) {
    if let Some(exact) = &units.exact_counts {
        let source = if units.floor {
            UNITS_FLOOR
        } else {
            UNITS_REPORTED
        };
        out.extend(TOKEN_CLASSES.iter().copied().chain(OPEN_CLASSES.iter().map(|(name, _)| *name))
            .enumerate().filter_map(|(class, name)| {
                let count = exact.get(name)?;
                let class = if class < TOKEN_CLASSES.len() { class as u32 } else { open_class_index(class - TOKEN_CLASSES.len()) };
                match UnitCount::from_count(class, source, *count) {
                    Ok(unit) => Some(unit),
                    Err(error) => {
                        tracing::warn!(class = name, %error, "usage count REFUSED at declared store range");
                        None
                    }
                }
            }));
        return;
    }
    let tokens = [
        units.tokens_in,
        units.tokens_out,
        units.cache_read,
        units.cache_write,
    ];
    let source = if units.floor {
        UNITS_FLOOR
    } else {
        UNITS_REPORTED
    };
    if units.stated || tokens.iter().any(|&n| n != 0) {
        out.extend(tokens.iter().zip(0u32..).map(|(&amount, class)| UnitCount {
            class,
            source,
            amount,
        }));
    }
    for (name, &amount) in &units.open {
        match OPEN_CLASSES
            .iter()
            .position(|(class, _)| *class == name.as_str())
        {
            Some(k) => out.push(UnitCount {
                class: open_class_index(k),
                source: UNITS_REPORTED,
                amount,
            }),

            None => {
                tracing::warn!(class = %name, "an open count names a class the plane does not state");
            }
        }
    }
}

/// The breaker's reading of a judged answer (one neutral vocabulary, stated apart from the walk's
/// verdict), recorded per disposition: the caller's own bad input records nothing
/// against the destination; a transient failure counts toward the pool cell's trip. Rate limits
/// retain their declared semantic cause for the host's retry ladder. A refused credential or account trips every cell; a
/// request too large for the window fails over with nothing recorded.
#[must_use]
pub fn breaker_fault(f: Option<&Fault>) -> u8 {
    match f {
        None => FAULT_NONE,
        Some(Fault::Transient(_)) => FAULT_TRANSIENT,
        Some(Fault::Judged {
            disposition: Disposition::TransientUpstream,
            class: Some(StatusClass::RateLimit),
        }) => FAULT_RATE_LIMIT,
        Some(Fault::Judged { disposition, .. }) => match disposition {
            Disposition::ClientFault => FAULT_CALLER,
            Disposition::TransientUpstream => FAULT_TRANSIENT,
            Disposition::HardDown => FAULT_HARD,
            Disposition::ContextLength => FAULT_NONE,
        },
    }
}

/// The reason the breaker's reading states (the far-end fault reading): the plane classifies the
/// far end's answer and states why in neutral words, which the kernel carries verbatim to the
/// breaker's record (the member's down reason and its operator diagnostic): an exhausted account is
/// `billing / insufficient balance`, a refused own credential `auth rejected (HTTP <status>)`, any
/// other hard-down `request rejected (HTTP <status>)`.
#[must_use]
pub fn fault_reason(f: Option<&Fault>, status: u16) -> Option<String> {
    let Some(Fault::Judged {
        disposition: Disposition::HardDown,
        class,
    }) = f
    else {
        return None;
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "error: a hard-down far end's reason is written once, with its fault"
    )]
    let reason = match class {
        Some(StatusClass::Billing) => "billing / insufficient balance".to_string(),
        Some(StatusClass::Auth) => format!("auth rejected (HTTP {status})"),
        _ => format!("request rejected (HTTP {status})"),
    };
    Some(reason)
}

fn verdict(v: Verdict) -> u32 {
    match v {
        Verdict::None => VERDICT_NONE,
        Verdict::Ok => VERDICT_OK,
        Verdict::Retry => VERDICT_RETRY,
        Verdict::Hard => VERDICT_HARD,
    }
}

/// The request's fee unit on `answer` (the plane's report is the one fee decider): incurred when
/// the caller's reply opens under a success status (the fee is refunded for a non-2xx caller
/// status, and only then).
fn fee_unit(unit: &mut UnitState, answer: &mut AnswerOf<'_>) {
    if !answer.units.is_empty() {
        unit.reported.clone_from(&answer.units);
    }
    let incurred = !unit.fee
        && !unit.probe
        && !unit.local
        && !answer.to_far_end
        && (200..=299).contains(&answer.status);
    unit.fee |= incurred;
    if unit.fee && (incurred || counted) {
        unit.units.clone_from(&unit.reported);
        unit.units.push(UnitCount {
            class: FEE_CLASS_INDEX,
            source: UNITS_REPORTED,
            amount: 1,
        });
    }
}

/// The unit's sticky-routing key: the value of
/// the pool's affinity header (`header`, matched case-blind) where the caller sent one readable as
/// text, else the operation's body key (`body_key`: chat's non-empty `system`); `None` = no
/// affinity.
#[must_use]
pub fn affinity_key<'a>(
    header: &str,
    caller: &[(&'a [u8], &'a [u8])],
    handler: Option<&dyn crate::codec::cells::OperationHandler>,
    body: Option<&'a Value>,
) -> Option<&'a str> {
    let visible = |v: &[u8]| v.iter().all(|b| *b == b'\t' || (0x20..0x7f).contains(b));
    caller
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(header.as_bytes()))
        .map(|(_, v)| *v)
        .filter(|v| visible(v))
        .and_then(|v| std::str::from_utf8(v).ok())
        .or_else(|| {
            let (h, b) = (handler?, body?);
            h.body_affinity_key(b)
        })
}

/// A reply piece as the caller's answer.
fn to_caller(piece: Piece<'_>) -> AnswerOf<'_> {
    for refusal in &piece.units.refused_counts {
        tracing::warn!(%refusal, "exact usage ingress REFUSED; no floor substitutes for the count");
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "error: a refused usage count is reported once, with its refusal"
    )]
    let refusal = piece.units.refused_counts.first().cloned().or_else(|| {
        piece
            .units
            .exact_counts
            .as_ref()?
            .iter()
            .find(|(_, count)| count.is_negative() || !count.fits_a_64_bit_column())
            .map(|(class, _)| format!("usage count {class} is outside the declared store range"))
    });
    let refused = refusal.is_some();
    let fault = breaker_fault(piece.fault.as_ref());
    let (status, fields) = piece
        .head
        .map_or((0, Vec::new()), |h| (u32::from(h.status), owned(h.fields)));
    AnswerOf {
        status,
        fields,
        bytes: piece.bytes.into(),
        units: counts(&piece.units),
        verdict: if refused {
            VERDICT_COUNT_REFUSED
        } else {
            verdict(piece.verdict)
        },
        fault,
        fault_reason: refusal.map(String::into_bytes).unwrap_or_default(),
        tap_fault: piece.tap_fault.map_or(
            busbar_contract::abi::plane::TAP_FAULT_NONE,
            crate::codec::cells::UsageTapFault::code,
        ),
        done: piece.done,
        ..Answer::default()
    }
}

/// A far-end reply piece as the caller's answer, with the reason its fault reading states (`status`:
fn far_answer(piece: Piece<'_>, status: u16) -> AnswerOf<'_> {
    let reason = fault_reason(piece.fault.as_ref(), status);
    let mut answer = to_caller(piece, units);
    if answer.verdict != VERDICT_COUNT_REFUSED {
        answer.fault_reason = reason.map(String::into_bytes).unwrap_or_default();
    }
    answer
}

/// A rendered refusal as the caller's whole answer.
fn answered(r: refuse::Rendered) -> Answer<'static> {
    Answer {
        status: u32::from(r.status),
        fields: owned(r.fields),
        bytes: Payload::Owned(r.body),
        done: true,
        ..Answer::default()
    }
}

/// The time-like inputs of a far-end piece, from one reading of the host's clock.
fn at(clock: Option<ClockReading>, started: Option<u64>) -> At {
    match clock {
        Some(c) => At {
            now_s: c.wall_ns / 1_000_000_000,
            elapsed_ms: started.map(|s| c.mono_ns.saturating_sub(s) / 1_000_000),
        },
        None => At::default(),
    }
}

/// One piece of a unit, as `on_piece` lends it.
struct PieceIn<'a> {
    last: bool,
    /// The far end's answer ended without completing (`PIECE_CUT`, on its last piece): its
    /// connection failed or the send's deadline passed after its head.
    cut: bool,
    status: Option<u32>,
    /// The far end's head fields, read only on the piece that carries its status.
    fields: Vec<(&'a [u8], &'a [u8])>,
    bytes: &'a [u8],
    member: &'a [u8],
    pool: &'a [u8],
    passthrough: bool,
}

/// An ATTEMPT: the far-end request for the member the walk picked.
fn attempt(host: &DoorHost, unit: &mut UnitState, piece: &PieceIn<'_>) -> Answer<'static> {
    // The member's name, written into the unit's own buffer (reused across its attempts).
    unit.member.clear();
    unit.member.push_str(&String::from_utf8_lossy(piece.member));
    unit.final_answer = false;
    unit.reply = None;
    unit.request = None;
    unit.far_status = 0;
    unit.started = host.clock().map(|c| c.mono_ns);
    let built = if unit.probe {
        unit.shaping
            .lane(&unit.member)
            .and_then(|lane| probe::request(host, lane))
            .ok_or(None)
    } else if let Some(arrived) = &unit.arrived {
        unit.intent = handler_of(arrived)
            .map(|h| stream_intent(h, arrived.parsed.as_ref()))
            .unwrap_or_default();
        let pool = String::from_utf8_lossy(piece.pool);
        let caller = unit.caller_fields();
        attempt::build(host, arrived, &caller, &unit.shaping, &pool, &unit.member).map_err(Some)
    } else {
        Err(None)
    };
    match built {
        Ok(request) => {
            if unit
                .shaping
                .lane(&unit.member)
                .is_some_and(|l| l.dialect == "anthropic")
                && crate::codec::json::validate_unique_json(&request.body).is_err()
            {
                return refused_unrepresentable(
                    host,
                    unit,
                    &attempt::Answer {
                        status: 400,
                        envelope: unit.arrived.as_ref().map_or("anthropic", |a| a.dialect),
                        kind: crate::codec::protocol::KIND_INVALID_REQUEST,
                        message: "ambiguous or malformed request JSON".into(),
                        audit: Some("ambiguous or malformed request JSON".into()),
                    },
                );
            }
            unit.request = Some(request);
            // The verb, target, head fields and dropped controls are read off `unit.request`.
            Answer {
                to_far_end: true,
                request: true,
                fields: Fields::Request,
                audits: Audits {
                    controls: true,
                    ..Audits::default()
                },
                ..Answer::default()
            }
        }

        Err(Some(refused)) => refused_unrepresentable(host, unit, &refused),
        Err(None) => Answer::hard(),
    }
}

/// An ATTEMPT's refusal as the caller's whole answer. An egress refusal (`refused.audit`) also
/// writes one `rejected` [`EGRESS_UNREPRESENTABLE`] audit row, `<reason> on <egress dialect>
/// member <member>`: every refusal is audited, and the row (with the caller's head and nothing for
/// the far end) is the kernel's refused-unspent trigger. The member is named only in the row.
fn refused_unrepresentable(host: &DoorHost, unit: &UnitState, refused: &attempt::Answer) -> Answer {
    let mut answer = answered(refuse::answered(host, refused));
    if let Some(reason) = &refused.audit {
        let egress = unit.shaping.lane(&unit.member).map_or("", |l| l.dialect);
        answer.audits.push((
            AUDIT_REJECTED,
            EGRESS_UNREPRESENTABLE.to_vec(),
            format!("{reason} on {egress} member {}", unit.member).into_bytes(),
        ));
    }
    answer
}

/// One piece of the far end's answer.
fn far_end<'p>(host: &DoorHost, unit: &mut UnitState, piece: &PieceIn<'p>) -> AnswerOf<'p> {
    let Some(lane) = unit.shaping.lane(&unit.member) else {
        return Answer::hard();
    };

    let Some(arrived) = &unit.arrived else {
        let v = match piece.status {
            None => VERDICT_NONE,
            Some(s) if (200..300).contains(&s) => VERDICT_OK,
            Some(_) => VERDICT_HARD,
        };
        return AnswerOf {
            status: piece.status.unwrap_or(0),
            bytes: Payload::Borrowed(piece.bytes),
            verdict: v,
            done: piece.last,
            ..Answer::default()
        };
    };
    let ctx = ReplyCtx {
        arrived,
        lane,
        intent: unit.intent,
        passthrough: piece.passthrough,
        translate_cap: unit.shaping.translate_cap(),
    };
    if let Some(status) = piece.status {
        unit.far_status = u16::try_from(status).unwrap_or(0);
        unit.reply = Some(Reply::new(host, &ctx, unit.far_status, &piece.fields));
    }
    let Some(reply) = unit.reply.as_mut() else {
        return Answer::hard();
    };
    if piece.cut {
        let arrived = piece.bytes;
        let mut fed = if arrived.is_empty() {
            Piece::default()
        } else {
            reply.feed(host, &ctx, arrived, false, At::default())
        };
        let mut cut = reply.cut(host, &ctx, true);
        if matches!(cut.fault, Some(Fault::Transient(_))) {
            cut.fault = None;
        }

        if !fed.bytes.is_empty() {
            #[expect(
                clippy::disallowed_methods,
                reason = "error: a cut far end's last bytes are joined once, as its answer ends"
            )]
            let mut bytes = std::mem::take(&mut fed.bytes).into_owned();
            bytes.extend_from_slice(&cut.bytes);
            cut.bytes = Cow::Owned(bytes);
        }
        if cut.head.is_none() {
            cut.head = fed.head.take();
        }
        return far_answer(cut, unit.far_status, &mut unit.units);
    }

    let time = if reply.takes_time(piece.last) {
        at(host.clock(), unit.started)
    } else {
        At::default()
    };
    let mut fed = reply.feed(host, &ctx, piece.bytes, piece.last, time);

    let paths = std::mem::take(&mut fed.dropped);
    let synthesized = fed.synthesized;
    let mut answer = far_answer(fed, unit.far_status, &mut unit.units);
    answer.audits = Audits {
        paths,
        synthesized,
        ..Audits::default()
    };
    answer
}

/// The plane's answer to one piece.
fn answer<'p>(
    host: &DoorHost,
    unit: &mut UnitState,
    from: u32,
    piece: &PieceIn<'p>,
) -> AnswerOf<'p> {
    match from {
        FROM_KERNEL => attempt(host, unit, piece),

        FROM_CALLER if unit.local => {
            let ack = piece.last.then(|| unit.ack.take()).flatten();
            ack.map_or_else(Answer::default, |ack| Answer {
                status: 200,
                fields: vec![(
                    b"content-type".to_vec(),
                    crate::codec::protocol::APPLICATION_JSON.as_bytes().to_vec(),
                )],
                bytes: Payload::Owned(ack),
                done: true,
                ..Answer::default()
            })
        }

        FROM_CALLER => Answer {
            to_far_end: true,
            bytes: Payload::Shared(
                unit.request
                    .as_mut()
                    .map(|r| std::mem::take(&mut r.body))
                    .unwrap_or_default(),
            ),
            ..Answer::default()
        },
        FROM_FAR_END => far_end(host, unit, piece),
        _ => Answer::hard(),
    }
}

/// `parts`, back to back in the arena, as one span.
fn span_of(arena: &mut busbar_contract::abi::sdk::HostBuf<'_, u8>, parts: &[&[u8]]) -> Span {
    let mut span = Span::ZERO;
    for (i, part) in parts.iter().enumerate() {
        let at = arena.span(part);
        if i == 0 {
            span.offset = at.offset;
        }
        span.len = span.len.saturating_add(at.len);
    }
    span
}

/// Write the unit's answer's next chunk: its head, fields and units first (FAILED, with the sizes
/// it needs, when they do not fit), then as many bytes as the reply buffer holds, `more = 1` while
/// any are left. A `fresh` answer is the piece's own; else the one the driver's re-call is owed.
/// Whatever the host could not take yet is kept for the re-call.
fn deliver(
    unit: &mut UnitState,
    fresh: Option<AnswerOf<'_>>,
    input: Lent<'_, OnPieceIn>,
    out: &mut Out<'_, OnPieceOut>,
) -> (Outcome, bool) {
    let final_answer = unit.final_answer;
    let Some(mut fresh) = fresh.map(|answer| PendingOf {
        answer,
        sent: 0,
        opened: false,
    }) else {
        let Some(p) = unit.pending.as_mut() else {
            return (Outcome::Fault, false);
        };
        let (outcome, ended, more) = emit(p, final_answer, input, out);
        if !more {
            unit.pending = None;
        }
        return (outcome, ended);
    };
    let (outcome, ended, more) = emit(&mut fresh, final_answer, input, out);
    if more {
        let PendingOf {
            answer,
            sent,
            opened,
        } = fresh;
        unit.pending = Some(Pending {
            answer: answer.rest_owned(sent),
            sent: 0,
            opened,
        });
    }
    (outcome, ended)
}

/// Write `p`'s next chunk (see [`deliver`]); the third value says bytes are left.
fn emit(
    p: &mut PendingOf<'_>,
    final_answer: bool,
    input: Lent<'_, OnPieceIn>,
    out: &mut Out<'_, OnPieceOut>,
) -> (Outcome, bool, bool) {
    if !p.opened {
        let (mut fields, mut units, mut records, mut arena) = (
            input.fields_buf(),
            input.units_buf(),
            input.records_buf(),
            input.arena_buf(),
        );
        let request = p
            .answer
            .request
            .as_ref()
            .map(|(v, t)| (arena.span(v), arena.span(t)));
        for (name, value) in &p.answer.fields {
            fields.push(OutField {
                name: arena.span(name),
                value: arena.span(value),
            });
        }
        units.extend(&p.answer.units);

        let reason = ((p.answer.fault != FAULT_NONE || p.answer.verdict == VERDICT_COUNT_REFUSED)
            && !p.answer.fault_reason.is_empty())
        .then(|| arena.span(&p.answer.fault_reason));
        for (outcome, action, resource) in &p.answer.audits {
            records.push(RecordWrite {
                kind: *outcome,
                op: RECORD_AUDIT,
                key: arena.span(action),
                value: arena.span(resource),
            });
        }
        if busbar_contract::abi::sdk::plane::settle_piece(
            out,
            &fields,
            &units,
            &arena,
            Some(&records),
        ) {
            return (Outcome::Failed, false, true);
        }
        opened = true;
    }
    let rest = answer.bytes.get(sent..).unwrap_or_default();
    let n = input.reply_buf().stream(rest);
    if n == 0 && !rest.is_empty() {
        return (Outcome::Fault, false, true);
    }
    sent += n;
    let more = sent < answer.bytes.len();
    let to_far_end = answer.to_far_end;
    let done = answer.done && !more;

    let retried = p.answer.verdict == VERDICT_RETRY && !final_answer;
    let far = if to_far_end { EMIT_TO_FAR_END } else { 0 };
    out.set(|o| &o.emitted, n as u64);
    out.set(|o| &o.more, u32::from(more));
    out.set(|o| &o.verdict, answer.verdict);

    out.set(|o| &o.fault, std::mem::take(&mut answer.fault));
    out.set(|o| &o.tap_fault, std::mem::take(&mut answer.tap_fault));
    out.set(|o| &o.flags, far | if done { EMIT_DONE } else { 0 });
    (Outcome::Ready, done && !to_far_end && !retried, more)
}

/// Write an answer's head, fields, units and audit rows; `false` when they do not fit.
fn open(
    unit: &UnitState,
    answer: &Answer<'_>,
    input: &Lent<'_, OnPieceIn>,
    out: &mut Out<'_, OnPieceOut>,
) -> bool {
    let (mut fields, mut units, mut records, mut arena) = (
        input.fields_buf(),
        input.units_buf(),
        input.records_buf(),
        input.arena_buf(),
    );
    let request = unit.request.as_ref().filter(|_| answer.request);
    let target = request.map(|r| {
        (
            arena.span(r.verb.as_bytes()),
            arena.span(r.target.as_bytes()),
        )
    });
    let mut field = |name: &[u8], value: &[u8]| {
        let name = arena.span(name);
        let value = arena.span(value);
        fields.push(OutField { name, value });
    };
    match &answer.fields {
        Fields::None => {}
        Fields::Named(named) => named
            .iter()
            .for_each(|(name, value)| field(name.as_bytes(), value)),
        Fields::Flat(flat) => flat.iter().for_each(|(name, value)| field(name, value)),
        Fields::Json => field(
            b"content-type",
            crate::codec::protocol::APPLICATION_JSON.as_bytes(),
        ),
        Fields::Request => {
            if let Some(request) = unit.request.as_ref() {
                request
                    .fields
                    .iter()
                    .for_each(|(name, value)| field(name.as_bytes(), value));
            }
        }
    }
    units.extend(&unit.units);

    let reason = ((answer.fault != FAULT_NONE || answer.verdict == VERDICT_COUNT_REFUSED)
        && !answer.fault_reason.is_empty())
    .then(|| arena.span(&answer.fault_reason));
    let mut audit = |outcome: u32, action: &[u8], resource: &[&[u8]]| {
        let key = arena.span(action);
        let value = span_of(&mut arena, resource);
        records.push(RecordWrite {
            kind: outcome,
            op: RECORD_AUDIT,
            key,
            value,
        });
    };
    let dialect = unit.shaping.lane(&unit.member).map_or("", |l| l.dialect);
    if answer.audits.controls {
        for control in unit.request.iter().flat_map(|r| &r.dropped_controls) {
            audit(
                AUDIT_DEGRADED,
                DROPPED_CONTROL,
                &[control.as_bytes(), b" on ", dialect.as_bytes()],
            );
        }
    }
    for path in &answer.audits.paths {
        audit(
            AUDIT_DEGRADED,
            DROPPED_CONTROL,
            &[path.as_bytes(), b" from ", dialect.as_bytes()],
        );
    }
    if answer.audits.synthesized {
        audit(
            AUDIT_APPLIED,
            STREAM_SYNTHESIZED,
            &[
                b"stream synthesised from a non-stream upstream (",
                dialect.as_bytes(),
                b" answered whole)",
            ],
        );
    }
    if let Some((outcome, action, resource)) = answer.audits.fixed {
        audit(outcome, action, &[resource]);
    }
    if busbar_contract::abi::sdk::plane::settle_piece(out, &fields, &units, &arena, Some(&records))
    {
        return false;
    }
    if let Some((verb, target)) = target {
        out.set(|o| &o.verb, verb);
        out.set(|o| &o.target, target);
    }
    if let Some(reason) = reason {
        out.set(|o| &o.fault_reason, reason);
    }
    out.set(|o| &o.reply_status, answer.status);
    true
}

/// Write an answer's head, fields, units and audit rows; `false` when they do not fit.
fn open(
    unit: &UnitState,
    answer: &Answer<'_>,
    input: &Lent<'_, OnPieceIn>,
    out: &mut Out<'_, OnPieceOut>,
) -> bool {
    let (mut fields, mut units, mut records, mut arena) = (
        input.fields_buf(),
        input.units_buf(),
        input.records_buf(),
        input.arena_buf(),
    );
    let request = unit.request.as_ref().filter(|_| answer.request);
    let target = request.map(|r| {
        (
            arena.span(r.verb.as_bytes()),
            arena.span(r.target.as_bytes()),
        )
    });
    let mut field = |name: &[u8], value: &[u8]| {
        let name = arena.span(name);
        let value = arena.span(value);
        fields.push(OutField { name, value });
    };
    match &answer.fields {
        Fields::None => {}
        Fields::Named(named) => named
            .iter()
            .for_each(|(name, value)| field(name.as_bytes(), value)),
        Fields::Flat(flat) => flat.iter().for_each(|(name, value)| field(name, value)),
        Fields::Json => field(
            b"content-type",
            crate::codec::protocol::APPLICATION_JSON.as_bytes(),
        ),
        Fields::Request => {
            if let Some(request) = unit.request.as_ref() {
                request
                    .fields
                    .iter()
                    .for_each(|(name, value)| field(name.as_bytes(), value));
            }
        }
    }
    units.extend(&unit.units);

    let reason = ((answer.fault != FAULT_NONE || answer.verdict == VERDICT_COUNT_REFUSED)
        && !answer.fault_reason.is_empty())
    .then(|| arena.span(&answer.fault_reason));
    let mut audit = |outcome: u32, action: &[u8], resource: &[&[u8]]| {
        let key = arena.span(action);
        let value = span_of(&mut arena, resource);
        records.push(RecordWrite {
            kind: outcome,
            op: RECORD_AUDIT,
            key,
            value,
        });
    };
    let dialect = unit.shaping.lane(&unit.member).map_or("", |l| l.dialect);
    if answer.audits.controls {
        for control in unit.request.iter().flat_map(|r| &r.dropped_controls) {
            audit(
                AUDIT_DEGRADED,
                DROPPED_CONTROL,
                &[control.as_bytes(), b" on ", dialect.as_bytes()],
            );
        }
    }
    for path in &answer.audits.paths {
        audit(
            AUDIT_DEGRADED,
            DROPPED_CONTROL,
            &[path.as_bytes(), b" from ", dialect.as_bytes()],
        );
    }
    if answer.audits.synthesized {
        audit(
            AUDIT_APPLIED,
            STREAM_SYNTHESIZED,
            &[
                b"stream synthesised from a non-stream upstream (",
                dialect.as_bytes(),
                b" answered whole)",
            ],
        );
    }
    if let Some((outcome, action, resource)) = answer.audits.fixed {
        audit(outcome, action, &[resource]);
    }
    if busbar_contract::abi::sdk::plane::settle_piece(out, &fields, &units, &arena, Some(&records))
    {
        return false;
    }
    if let Some((verb, target)) = target {
        out.set(|o| &o.verb, verb);
        out.set(|o| &o.target, target);
    }
    if let Some(reason) = reason {
        out.set(|o| &o.fault_reason, reason);
    }
    out.set(|o| &o.reply_status, answer.status);
    true
}

/// One slot body on the SDK's safe surface, over this plane's [`LlmDoor`].
macro_rules! slot {
    ($(#[$doc:meta])* $name:ident, $in:ty, $out:ty,
     |$inst:pat_param, $input:pat_param, $o:pat_param| $body:block) => {
        $(#[$doc])*
        #[derive(Debug)]
        pub struct $name;
        impl SafeSlot for $name {
    type Kind = busbar_contract::plugin::markers::PlaneKind;
            type In = $in;
            type Out = $out;
            type State = LlmDoor;
            fn call($inst: Instance<'_, LlmDoor, busbar_contract::plugin::markers::PlaneKind>, $input: Lent<'_, $in>, $o: Out<'_, $out>)
                -> Outcome $body
        }
    };
}

/// The plane's lifecycle on the SDK's [`PlaneLife`] (`lifecycle: plane_life(LlmDoor)`): `tick`,
/// `drive` and `close` are defaults; generic release owns native pending-answer leases. The plane
/// states its settings, what a generation publishes, its tables beside each generation, and its `cancel`.
impl PlaneLife for LlmDoor {
    type Held = ();

    fn leases(&self) -> Option<&busbar_contract::abi::sdk::life::Leases> {
        Some(&self.leases)
    }

    fn generations(&self) -> &Generations<PlaneSnapshot> {
        &self.generations
    }

    /// `validate`: the settings read as the plane's tables, or refused in the reader's words.
    fn validate(settings: &[u8]) -> Result<(), Refusal> {
        read_settings(settings)
            .map(|_| ())
            .map_err(Refusal::refused)
    }

    /// `open`: the instance, its host clock, and the first generation's tables and snapshot; a
    /// failed open answers FAILED with the reader's words in the host's reason buffer.
    fn open(
        input: &Lent<'_, PlaneOpenIn>,
        host: Option<
            busbar_contract::abi::sdk::lent::KindHostLoan<
                '_,
                busbar_contract::plugin::markers::PlaneKind,
            >,
        >,
    ) -> Result<Opened<Self>, Refusal> {
        let open = input.open();
        let shaping = read_settings(open.settings().bytes()).map_err(Refusal::failed)?;
        let webhooks = webhook::from_owned(input.owned().bytes()).map_err(Refusal::failed)?;
        let native = native::config(input.owned().bytes(), &shaping).map_err(Refusal::failed)?;
        // busbar:expect(bp::into_alloc, reason = "boot: the door opens once, on its first generation")
        let shapings = BTreeMap::from([(open.generation(), Arc::new(shaping))]);
        let door = LlmDoor {
            native,
            leases: Default::default(),
            generations: Generations::new(),
            shapings: Mutex::new(shapings),
            units: Mutex::new(UnitBook::default()),
            services: host.and_then(Services::of),
            webhooks,
        };
        let first = Published {
            spec: snapshot(door.webhooks, !door.native.models.is_empty()),
            held: (),
        };
        Ok(Opened { plane: door, first })
    }

    /// `refresh`: the new tables judged and kept for `generation`, and its snapshot.
    fn refresh(&self, settings: &[u8], generation: u64) -> Result<Published<()>, Refusal> {
        let shaping = read_settings(settings).map_err(Refusal::refused)?;
        self.native.validate(&shaping).map_err(Refusal::refused)?;
        guard(&self.shapings).insert(generation, Arc::new(shaping));
        Ok(Published {
            spec: snapshot(self.webhooks, !self.native.models.is_empty()),
            held: (),
        })
    }

    /// `retire`, after the SDK dropped the generation's snapshot: its tables are dropped; a unit
    /// that arrived on them keeps its own hold until it ends.
    fn retire(&self, generation: u64) {
        guard(&self.shapings).remove(&generation);
    }

    /// `cancel`: the cancelled unit (the unit the cancel names, else the one on its ticket) ends;
    /// nothing it owed is delivered.
    fn cancel(
        instance: Instance<'_, Self, busbar_contract::plugin::markers::PlaneKind>,
        input: Lent<'_, PlaneCancelIn>,
        mut out: Out<'_, PlaneCancelOut>,
    ) -> Outcome {
        let cancelled = instance
            .get()
            .and_then(|door| guard(&door.units).cancel(UnitCancel::of(&input)));

        let disposition = match cancelled.as_ref().and_then(|u| u.reply.as_ref()) {
            Some(reply) if reply.partial() => CANCEL_OK_PARTIAL,
            Some(_) => CANCEL_FAILED,
            None => CANCEL_ABORTED,
        };
        out.set(|o| &o.cancel.disposition, disposition);
        Outcome::Ready
    }
}

slot!(
    /// `arrive`: the dialect, the operation and the op class of an arrival, kept with its unit by
    /// the kernel's key; a probe claim needs no principal; a declined arrival is refused with the
    /// its status and keeps its refusal for `refusal`.
    Arrive, ArriveIn, ArriveOut, |instance, input, mut out| {
        let Some(door) = instance.get() else {
            return Outcome::Failed;
        };
        let Some(shaping) = door.current() else {
            return Outcome::Failed;
        };
        let mut unit = UnitState::new(shaping);
        // Sized once, so no secret value is left behind in a buffer outgrown on the way.
        let (count, size) = input.fields().iter().fold((0, 0), |(count, size), field| {
            (count + 1, size + field.name().bytes().len() + field.value().bytes().len())
        });
        unit.caller.reserve_exact(size);
        unit.caller_ends.reserve_exact(count);
        for field in input.fields().iter() {
            unit.keep_caller_field(field.name().bytes(), field.value().bytes());
        }
        if input.claim() == CLAIM_PROBE {
            unit.probe = true;
            out.set(|o| &o.principal_need, PRINCIPAL_NONE);
            guard(&door.units).hold(input.unit(), unit);
            return Outcome::Ready;
        }
        // Borrowed from the lent head when it is UTF-8 (every ordinary request): no copy.
        let method = String::from_utf8_lossy(input.method().bytes());
        let target = String::from_utf8_lossy(input.target().bytes());
        let body = input.body().bytes();
        // A WEBHOOK DELIVERY the `webhooks:` section switched on: the plane answers it itself, after
        // the kernel verified its sender (the line's auth); a body that does not read is refused.
        let path = target.split_once('?').map_or(&*target, |(p, _)| p);
        if door.webhooks.openai_responses && webhook::is_receiver(&method, path) {
            let read = webhook::read_event(body);
            return match read {
                Ok(event) => {
                    out.set(|o| &o.dialect, dialect_index(RESPONSES));
                    out.set(|o| &o.principal_need, PRINCIPAL_REQUIRED);
                    out.local();
                    unit.local = true;
                    webhook::ack(&event, unit.ack.get_or_insert_with(Vec::new));
                    guard(&door.units).hold(input.unit(), unit);
                    Outcome::Ready
                }
                Err(message) => {
                    let declined = Declined {
                        why: arrive::Decline::WebhookBody,
                        status: 400,
                        envelope: RESPONSES,
                        kind: crate::codec::protocol::KIND_INVALID_REQUEST,
                        message: message.into(),
                        entry: None,
                    };
                    out.set(|o| &o.refusal, declined.why.code());
                    out.set(|o| &o.refusal_status, u32::from(declined.status));
                    unit.declined = Some(declined);
                    guard(&door.units).hold(input.unit(), unit);
                    out.fail(Refusal::bare())
                }
            };
        }
        if native::recognizes(&target) {
            let result = native::arrive(door, &mut unit, &method, &target, body, &mut out);
            let outcome = match result {
                Ok(()) => Outcome::Ready,
                Err(message) => {
                    let declined=Declined {why:arrive::Decline::BodyParse,status:400,envelope:"gemini",kind:crate::codec::protocol::KIND_INVALID_REQUEST,message:message.into(),entry:None};
                    out.set(|o|&o.refusal,declined.why.code());
                    out.set(|o|&o.refusal_status,400);
                    unit.declined=Some(declined);
                    out.fail(Refusal::bare())
                }
            };
            guard(&door.units).hold(input.unit(),unit);
            return outcome;
        }
        let caller = unit.caller_fields();
        let arrival = arrive::arrive(&method, &target, &caller, body, &*unit.shaping);
        drop(caller);
        match arrival {
            Ok(arrived) => {
                out.set(|o| &o.op_class, op_class_index(&arrived));
                out.set(|o| &o.dialect, dialect_index(arrived.dialect));
                out.set(|o| &o.principal_need, PRINCIPAL_REQUIRED);
                let (class, entry) = route_of(&unit.shaping, &arrived.model);
                out.route(class, entry);
                let handler = handler_of(&arrived);
                if handler.is_some_and(|h| stream_intent(h, arrived.parsed.as_ref()).wants_stream) {
                    out.stream();
                }
                if class == ROUTE_POOL {
                    let caller = unit.caller_fields();
                    if let Some(key) = affinity_key(
                        unit.shaping.affinity_header(entry),
                        &caller,
                        handler,
                        arrived.parsed.as_ref(),
                    ) {
                        out.affinity(key);
                    }
                }
                unit.arrived = Some(arrived);
                guard(&door.units).hold(input.unit(), unit);
                Outcome::Ready
            }
            Err(declined) => {
                out.set(|o| &o.refusal, declined.why.code());
                out.set(|o| &o.refusal_status, u32::from(declined.status));
                // An action the dialect has and the plane does not serve, stated as that outcome:
                // the caller's request as a dialect read it, never told apart by its status.
                if declined.why.unsupported_action() {
                    out.set(|o| &o.refusal_flags, REFUSED_UNSUPPORTED_ACTION);
                }
                // A refusal about an entry (abi/plane "A refused arrival", rule 6): it names the entry,
                // its op class and dialect, so the kernel holds it behind the caller's identity and
                // grant over that entry (the ad-hoc route's governance is judged before a misnamed
                // provider is answered).
                if let Some(entry) = &declined.entry {
                    out.set(|o| &o.op_class, op_class_of(busbar_contract::operation::OpVerb::CHAT));
                    out.set(|o| &o.dialect, dialect_index(declined.envelope));
                    out.set(|o| &o.principal_need, PRINCIPAL_REQUIRED);
                    out.route(ROUTE_DIRECT, entry);
                }
                unit.declined = Some(declined);
                guard(&door.units).hold(input.unit(), unit);
                out.fail(Refusal::bare())
            }
        }
    }
);

slot!(
    /// Read only original ownership after authentication and before normal route authorization.
    AuthenticatedRoute, busbar_contract::abi::plane::AuthenticatedRouteIn, busbar_contract::abi::plane::AuthenticatedRouteOut, |instance,input,mut out| {
        let Some(door)=instance.get() else {return Outcome::Failed;};
        let key=input.unit();
        let Some(mut unit)=guard(&door.units).take(key) else {return Outcome::Fault;};
        guard(&door.units).bind(input.head().ticket(),key);
        let result=native::authenticated(door,&mut unit,&input);
        guard(&door.units).hold(key,unit);
        match result {
            std::task::Poll::Pending=>Outcome::Pending,
            std::task::Poll::Ready(Err(_))=> {
                out.set(|o|&o.refusal,1);out.set(|o|&o.refusal_status,404);Outcome::Refused
            }
            std::task::Poll::Ready(Ok(entry))=> {
                let mut buffer=input.entry_buf();buffer.extend(entry.as_bytes());
                if !buffer.fits() {return Outcome::Fault;}
                let (written,_)=buffer.settle(false);
                out.set(|o|&o.entry_written,written as u32);out.set(|o|&o.route,ROUTE_DIRECT);
                Outcome::Ready
            }
        }
    }
);

slot!(
    /// `on_piece`: the plane's answer to the piece, computed once and delivered in host-sized
    /// chunks; a unit whose caller's reply is complete ends.
    OnPiece, OnPieceIn, OnPieceOut, |instance, input, mut out| {
        let Some(door) = instance.get() else {
            return Outcome::Failed;
        };
        let key = input.unit();
        // A piece whose flags the contract refuses (a cut or a final mark off the far end's own
        // piece) is a FAULT before anything of the unit moves.
        if check_piece_in(input.from(), input.flags()).is_err() {
            return Outcome::Fault;
        }
        // The unit leaves the map for the call (bound to the ticket its piece came on, under the
        // same lock), so its answer is computed with no lock held.
        let taken = {
            let mut book = guard(&door.units);
            let unit = book.take(key);
            if unit.is_some() {
                book.bind(input.head().ticket(), key);
            }
            unit
        };
        let Some(mut unit) = taken else {
            return Outcome::Fault;
        };
        let fresh = if unit.pending.is_some() {
            None
        } else if unit.native.is_some() {
            unit.units.clear();
            let answer = match native::piece(door, &mut unit, &input) {
                Ok(native::PieceResult::Pending(bytes)) => {
                    out.lease_secret(|o| &o.head.extensions, &door.leases, bytes, busbar_contract::abi::mechanism::call::BLOB_OCTETS);
                    guard(&door.units).hold(key, unit);
                    return Outcome::Pending;
                }
                Ok(native::PieceResult::Answer(answer)) => answer,
                Err(error) => native::failure(error),
            };
            fee_unit(&mut unit,&mut answer);
            unit.pending=Some(Pending {answer,sent:0,opened:false});
        }
        let fresh = if unit.pending.is_none() {
            if input.from() == FROM_FAR_END && input.flags() & PIECE_FINAL != 0 {
                unit.final_answer = true;
            }
            // The far end's trailers (`PIECE_FIELDS`): no far end this plane speaks reports its outcome
            // there, so the piece is ignored (the contract's "any other ignores the piece"): none of
            // its bytes reach the caller or the usage read, and no status on it re-opens the answer.
            // Only its place stands: a last one ends the answer.
            let trailers = input.from() == FROM_FAR_END && input.flags() & PIECE_FIELDS != 0;
            let status = (input.flags() & PIECE_HAS_STATUS != 0 && !trailers)
                .then_some(input.status_code());
            let piece = PieceIn {
                last: input.flags() & PIECE_LAST != 0,
                cut: input.from() == FROM_FAR_END && input.flags() & PIECE_CUT != 0,
                status,
                // Only the piece that carries the far end's status opens a reply on its head.
                fields: if status.is_some() {
                    input
                        .head_fields()
                        .iter()
                        .map(|f| (f.name().bytes(), f.value().bytes()))
                        .collect()
                } else {
                    Vec::new()
                },
                bytes: if trailers { &[] } else { input.bytes().bytes() },
                member: input.member().bytes(),
                pool: input.pool().bytes(),
                passthrough: input.passthrough() != 0,
            };
            let mut answer = answer(&door.host(), &mut unit, input.from(), &piece);
            fee_unit(&mut unit, &mut answer);
            Some(answer)
        } else {
            None
        };
        let (outcome, ended) = deliver(&mut unit, fresh, input, &mut out);
        if ended {
            guard(&door.units).ends(key);
        } else {
            guard(&door.units).hold(key, unit);
        }
        outcome
    }
);

slot!(
    /// `refusal`: a declined arrival in its own envelope, else the kernel's refusal in the unit's
    /// dialect (or, before `arrive`, the dialect the target names). The unit ends.
    RefusalSlot, RefusalIn, RefusalOut, |instance, input, mut out| {
        let Some(door) = instance.get() else {
            return Outcome::Failed;
        };
        let held = guard(&door.units).take(input.unit());
        let host = door.host();
        let rendered = match &held {
            Some(UnitState {
                declined: Some(d), ..
            }) if input.plane_code() != 0 => refuse::declined(&host, d),
            _ => {
                let arrived = held.as_ref().and_then(|u| u.arrived.as_ref());
                let envelope = match arrived {
                    Some(a) => a.dialect,
                    None => {
                        let target =
                            String::from_utf8_lossy(input.target().bytes()).into_owned();
                        let path = target.split_once('?').map_or(&*target, |(p, _)| p);
                        envelope_for(path)
                    }
                };
                // A model that resolved to no destination reads the not-found
                // sentence, which names the model the caller asked for; every other refusal reads
                // the kernel's own text.
                let text: Cow<'_, str> = match arrived {
                    Some(a) if input.reason() == crate::refusal::reason::NO_DESTINATION => {
                        let shaped = a
                            .path_model
                            .as_ref()
                            .and_then(|p| p.model_not_found_message(&a.model));
                        std::borrow::Cow::Owned(refuse::model_not_found(&a.model, shaped.as_deref()))
                    }
                    _ => String::from_utf8_lossy(input.text().bytes()),
                };
                let status = u16::try_from(input.status()).unwrap_or(500);
                if input.cause() == REFUSAL_GATE {
                    refuse::gate_refusal(&host, envelope, status, &text)
                } else {
                    refuse::kernel_refusal(
                        &host,
                        envelope,
                        input.reason(),
                        status,
                        &text,
                        input.retry_after_s(),
                    )
                }
            }
        };
        let (mut reply, mut fields, mut arena) =
            (input.reply_buf(), input.fields_buf(), input.arena_buf());
        out.set(|o| &o.status, u32::from(rendered.status));
        reply.extend(&rendered.body);
        for (name, value) in &rendered.fields {
            fields.push(OutField {
                name: arena.span(name.as_bytes()),
                value: arena.span(value),
            });
        }
        let short = !(reply.fits() && fields.fits() && arena.fits());
        let (rw, rnd) = reply.settle(short);
        let (fw, fnd) = fields.settle(short);
        let (aw, and) = arena.settle(short);
        out.set(|o| &o.reply_written, rw as u64);
        out.set(|o| &o.reply_needed, rnd as u64);
        out.set(|o| &o.fields_written, fw as u32);
        out.set(|o| &o.fields_needed, fnd as u32);
        out.set(|o| &o.arena_written, aw as u64);
        out.set(|o| &o.arena_needed, and as u64);
        if short {
            // The driver re-calls once with the buffers this named: the unit stays for it.
            if let Some(unit) = held {
                guard(&door.units).hold(input.unit(), unit);
            }
            Outcome::Failed
        } else {
            // The unit ends here: nothing of it stays, the ticket its attempt came on included.
            guard(&door.units).ends(input.unit());
            Outcome::Ready
        }
    }
);

slot!(
    /// `serve`: the plane publishes no admin route.
    Serve, ServeIn, ServeOut, |_, _, _| { Outcome::Refused }
);

slot!(
    /// `hydrate`: native records are read through authenticated request-driven lookup.
    Hydrate, GenIn, OutHead, |_, _, _| { Outcome::Ready }
);

slot!(
    /// `start`: the plane runs nothing of its own.
    Start, GenIn, OutHead, |_, _, _| { Outcome::Ready }
);

slot!(
    /// `project`: the hook view of the unit's request ([`crate::exchange::project`]), strings in the
    /// host's arena and turns in its turn buffer. With a request-stage hook's rewrite, the rewrite is
    /// applied first (kept as the unit's request, so every attempt is written from it) and the
    /// rewritten body projected. A body the operation's reader refuses is projected off its raw JSON,
    /// and the unit goes on.
    Project, ProjectIn, ProjectOut, |instance, input, mut out| {
        let Some(door) = instance.get() else {
            return Outcome::Failed;
        };
        // The unit leaves the map for the call, as on `on_piece`, so the rewrite and the projection
        // (a whole body's read) run with no lock held: no other unit waits on this one's parse.
        let key = input.unit();
        let Some(mut unit) = guard(&door.units).take(key) else {
            return Outcome::Refused;
        };
        // A unit that never arrived (or arrived declined, or as a probe) has nothing to project.
        let Some(arrived) = unit.arrived.as_mut() else {
            guard(&door.units).hold(key, unit);
            return Outcome::Refused;
        };
        let rewrite = input.rewrite().bytes();
        // Buffer sizing retries must start from the request before this hook. Tools are
        // append operations, so replaying a rewrite against its own result is not idempotent.
        let original_body = (!rewrite.is_empty()).then(|| arrived.body.clone());
        let (rewritten, original_parsed) = if rewrite.is_empty() {
            (None, None)
        } else {
            project::apply_rewrite_keeping(arrived, rewrite)
                .map_or((None, None), |(bytes, prior)| (Some(bytes), Some(prior)))
        };
        // A rewrite with nowhere to go in this operation's body says so, so the kernel tells it
        // from a chat whose rewrite failed to apply (which it refuses).
        let rewrite_flags = project::rewrite_flags(arrived, rewrite, rewritten.is_some());
        let view = project::project(arrived);
        let dialect = arrived.dialect;
        let pool = arrived.model.clone();
        let (signals, mut arena, mut turns) =
            (input.signals_buf(), input.arena_buf(), input.messages_buf());
        let pool = arena.span(pool.as_bytes());
        let dialect = arena.span(dialect.as_bytes());
        let system = view.system.as_deref().map(|s| arena.span(s.as_bytes()));
        let end_user = view.end_user.as_deref().map(|s| arena.span(s.as_bytes()));
        for (role, text) in &view.turns {
            let role = arena.span(role.as_bytes());
            let text = arena.span(text.as_bytes());
            turns.push_turn(&arena, role, text);
        }
        let body = rewritten.as_deref().map(|b| arena.span(b));
        let short = !(signals.fits() && arena.fits() && turns.fits());
        let (sw, snd) = signals.settle(short);
        let (aw, and) = arena.settle(short);
        let (tw, tnd) = turns.settle(short);
        out.set(|o| &o.signals_needed, snd as u32);
        out.set(|o| &o.arena_written, aw as u64);
        out.set(|o| &o.arena_needed, and as u64);
        out.set(|o| &o.messages_needed, tnd as u32);
        out.set(|o| &o.body, Span { offset: SPAN_ABSENT, ..Span::ZERO });
        if short {
            if let Some(body) = original_body {
                arrived.body = body;
            }
            if let Some(parsed) = original_parsed {
                arrived.parsed = parsed;
            }
            guard(&door.units).hold(key, unit);
            return Outcome::Failed;
        }
        // Commit only a delivered projection. A later hook may intentionally apply the
        // same rewrite again; successful calls therefore are not deduplicated.
        guard(&door.units).hold(key, unit);
        let mut flags = 0;
        if view.max_tokens.is_some() {
            flags |= REQUEST_HAS_MAX_TOKENS;
        }
        if view.has_tools {
            flags |= REQUEST_HAS_TOOLS;
        }
        if view.stream {
            flags |= REQUEST_STREAM;
        }
        if view.text_complete {
            flags |= busbar_contract::abi::hook::REQUEST_TEXT_COMPLETE;
        }
        flags |= rewrite_flags;
        out.host_str(|o| &o.view.pool, &arena, pool);
        out.host_str(|o| &o.view.ingress_dialect, &arena, dialect);
        out.set(|o| &o.view.message_count, view.turn_count as u64);
        out.set(|o| &o.view.total_chars, view.text_chars as u64);
        out.set(|o| &o.view.max_tokens, view.max_tokens.unwrap_or(0));
        out.set(|o| &o.view.flags, flags);
        out.host_rows(|o| &o.view.signals, &signals);
        out.set(|o| &o.view.signals_len, sw);
        if let Some(system) = system {
            out.host_str(|o| &o.prompt.system, &arena, system);
        }
        out.set(|o| &o.prompt.message_count, tw as u64);
        out.host_rows(|o| &o.prompt.messages, &turns);
        out.set(|o| &o.prompt.messages_len, tw);
        if let Some(end_user) = end_user {
            out.host_str(|o| &o.end_user, &arena, end_user);
        }
        out.set(
            |o| &o.rewritten,
            body.unwrap_or(Span { offset: SPAN_ABSENT, ..Span::ZERO }),
        );
        Outcome::Ready
    }
);

slot!(
    /// `catalog`: a list-models catalog route's listing of the names the kernel hands it, in the
    /// envelope of the dialect the request names (`exchange::catalog`). Pure, and no unit exists.
    CatalogSlot, CatalogIn, CatalogOut, |_instance, input, mut out| {
        let target = String::from_utf8_lossy(input.target().bytes()).into_owned();
        let path = target.split_once('?').map_or(&*target, |(p, _)| p);
        let head: zeroize::Zeroizing<Vec<(Vec<u8>, Vec<u8>)>> = zeroize::Zeroizing::new(input
            .fields()
            .iter()
            .map(|f| (f.name().bytes().to_vec(), f.value().bytes().to_vec()))
            .collect());
        let names: Vec<String> = input
            .names()
            .iter()
            .map(|n| String::from_utf8_lossy(n.bytes()).into_owned())
            .collect();
        let rendered = crate::exchange::catalog::render_listing(path, &head, &names);
        let (mut reply, mut fields, mut arena) =
            (input.reply_buf(), input.fields_buf(), input.arena_buf());
        reply.extend(&rendered.body);
        for (name, value) in &rendered.fields {
            fields.push(OutField {
                name: arena.span(name.as_bytes()),
                value: arena.span(value),
            });
        }
        let short = !(reply.fits() && fields.fits() && arena.fits());
        let (rw, rnd) = reply.settle(short);
        let (fw, fnd) = fields.settle(short);
        let (aw, and) = arena.settle(short);
        out.set(|o| &o.reply_written, rw as u64);
        out.set(|o| &o.reply_needed, rnd as u64);
        out.set(|o| &o.fields_written, fw as u32);
        out.set(|o| &o.fields_needed, fnd as u32);
        out.set(|o| &o.arena_written, aw as u64);
        out.set(|o| &o.arena_needed, and as u64);
        out.set(|o| &o.status, u32::from(rendered.status));
        if short {
            Outcome::Failed
        } else {
            Outcome::Ready
        }
    }
);

busbar_contract::plugin_door! {
    ops: busbar_contract::abi::plane::Ops,
    statement: STATEMENT,
    lifecycle: plane_life(LlmDoor),
    migrate: busbar_contract::abi::sdk::migrate::Migrator<crate::migrate::LlmMigration>,
    kind_ops: {
        arrive: Safe<Arrive>, on_piece: Safe<OnPiece>, refusal: Safe<RefusalSlot>,
        serve: Safe<Serve>, hydrate: Safe<Hydrate>, start: Safe<Start>, project: Safe<Project>,
        catalog: Safe<CatalogSlot>,
        authenticated_route: Safe<AuthenticatedRoute>,
    },
}

#[cfg(test)]
#[path = "../tests/support/caller_secrets.rs"]
mod caller_secrets;

#[cfg(test)]
// The ABI retry witness crosses raw door entry points only in test builds.
#[allow(unsafe_code)]
#[path = "../tests/support/project_retry.rs"]
mod project_retry_tests;

#[cfg(test)]
mod exact_count_ingress_tests {
    use super::*;

    #[test]
    fn exact_count_refusal_reaches_the_live_door_verdict_without_a_floor() {
        let raw = serde_json::from_str(r#"{"input":0.0000001,"output":27.1}"#).unwrap();
        let usage = crate::codec::usage_count::token_usage(
            "test",
            Some(&raw),
            &[("input", "input"), ("output", "output")],
        )
        .unwrap();
        let mut units = Vec::new();
        let answer = to_caller(
            Piece {
                units: Units::of(Some(&usage), Default::default()),
                verdict: Verdict::Ok,
                done: true,
                ..Default::default()
            },
            &mut units,
        );
        assert_eq!(answer.verdict, VERDICT_COUNT_REFUSED);
        assert!(String::from_utf8_lossy(&answer.fault_reason).contains("input"));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].class, 1);
        assert_eq!(
            units[0].count().unwrap(),
            busbar_contract::Count::parse("27.1").unwrap()
        );
        assert!(units.iter().all(|u| u.source != UNITS_FLOOR));
    }
}

#[cfg(test)]
#[path = "tests/settings_schema.rs"]
mod settings_schema_tests;

#[cfg(test)]
// This targeted fixture exercises raw ABI entry points only in test builds.
#[allow(unsafe_code)]
#[path = "../tests/support/native_interactions.rs"]
mod native_interactions_tests;

#[cfg(test)]
#[allow(unsafe_code)]
#[path = "../tests/support/execution_counts.rs"]
mod execution_counts;

#[cfg(test)]
#[path = "../tests/support/image_billing.rs"]
mod image_billing;

#[cfg(test)]
#[allow(unsafe_code)]
#[path = "../tests/support/responses_tool_counts.rs"]
mod responses_tool_counts;
