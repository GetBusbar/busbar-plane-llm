// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! WHAT THE PLANE DECLARES (IF §8.6 describe, MIN-3): its routes, the dialects it encodes and how each
//! dialect's upstream expects a credential, the billable classes it may report, the provider keys it
//! owns, and the error numbers its failures may carry. Every row is data in core's vocabulary: no
//! style word, no auth plugin, no settings key and no JSON the plane wrote reaches an auth instance
//! (§12.18), and the provider hosts are core's (no destination walk here).
//!
//! The tables are plain data so a test reads them without a host; [`describe`] writes them through the
//! SDK's `Describe`, the one writer.

use busbar_contract::plane::metric_labels;
use busbar_plugin_abi::plane::{self, tag, RouteCallerRec, RouteRec, UsageClassRec};
use busbar_plugin_abi::plugin::Describe;
use busbar_plugin_abi::records::{tag as rec, FormatsRec, Pod, Writer, FMT_NARRATES};

use crate::codec::ir::open_class::{OPEN_CLASSES, PRICE_OPTIONAL_CLASSES};
#[cfg(test)]
use crate::codec::ir::provider::Presentation;
#[cfg(test)]
use crate::codec::ir::provider::BEARER;
use crate::codec::ir::provider_settings::PROVIDER_KEYS_SCHEMA;
pub(crate) use crate::codec::ir::surface::id;
#[cfg(test)]
pub(crate) use crate::codec::ir::surface::POST;
#[cfg(test)]
pub(crate) use crate::codec::ir::surface::{Route, GET};
use crate::codec::registry::HEAD_SPANS;
use crate::codec::registry::PROTOCOL_AUTH;
pub(crate) use crate::codec::registry::ROUTES;
use crate::dialect::DIALECTS;
use crate::observations::profiles::CLASSES as TIER_CLASSES;
use crate::route_record;

/// The error numbers this plane's failures and log lines may carry (D_ERRORS): strictly ascending, the
/// live rows of `docs/diagnostics.json` (a test holds the two equal). Core renders
/// `BUSBAR-busbar-plane-models-NNNN`; the texts live in the docs file, never in the binary.
pub const ERRORS: &[u16] = &[
    3102, 3103, 3104, 3105, 3117, 5001, 5002, 5003, 5004, 5010, 5011, 5012, 5013, 5014, 5015, 5016,
    5017, 5018, 5025, 5027, 5028, 5030, 5031, 7078, 7079, 7080, 7081, 7082, 7083, 7084, 7085, 7086,
    7088, 7180, 9004, 9005, 9006,
];

/// The JSON Schema of this instance's own settings (core validates the bag against it before `open`).
pub(crate) const INSTANCE_SCHEMA: &str = crate::settings::SCHEMA;

/// The methods this plane implements beside the four every plane has (`request`, `upstream`, `piece`,
/// `end`): `rewrite` (a hook's REWRITE of the conversation), `render` (a refusal or the model catalog in
/// the caller's dialect) and `probe` (a health probe of one member).
pub(crate) const METHODS: u64 = plane::M_REQUEST
    | plane::M_UPSTREAM
    | plane::M_PIECE
    | plane::M_END
    | plane::M_REWRITE
    | plane::M_RENDER
    | plane::M_PROBE;

/// The label facts this plane declares (D_FACT_KEY, FK_LABEL) and states in each request answer: the
/// dialect the caller spoke and the operation it asked for. Core copies them, opaque, into the
/// attributes of its `forward` span.
pub(crate) const LABEL_FACTS: &[(u32, &str)] = &[(FACT_INGRESS, "ingress"), (FACT_OP, "op")];
/// The request field the client's output cap is stated under (PROJECT_FIELD, decimal text), the name a
/// hook reads it by.
pub(crate) const FIELD_MAX_TOKENS: &str = "max_tokens";
/// The request field the count of the client's declared tools is stated under (PROJECT_FIELD, decimal text).
pub(crate) const FIELD_TOOL_COUNT: &str = "tool_count";
/// The request field the client's wire turn count is stated under (PROJECT_FIELD, decimal text).
pub(crate) const FIELD_MESSAGE_COUNT: &str = "message_count";
/// The request field the chars of the protocol's own system field are stated under (PROJECT_FIELD,
/// decimal text).
pub(crate) const FIELD_SYSTEM_CHARS: &str = "system_chars";
/// The projection keys this plane declares (D_PROJECT_KEY) and may state on RQ_PROJECT as PROJECT_FIELD.
pub(crate) const PROJECT_KEYS: &[&str] = &[
    FIELD_MAX_TOKENS,
    FIELD_TOOL_COUNT,
    FIELD_MESSAGE_COUNT,
    FIELD_SYSTEM_CHARS,
];
/// The REWRITE key of the conversation's turns (`exchange::project::read_rewrite`).
pub(crate) const REWRITE_MESSAGES: &str = "messages";
/// The REWRITE key of the request's tool definitions (`exchange::project::read_rewrite`).
pub(crate) const REWRITE_TOOLS: &str = "tools";
/// The top-level keys of a hook's REWRITE this plane applies (D_REWRITE_KEY, PT2b F13G): exactly the keys
/// `exchange::project::read_rewrite` reads. Core hands the plane no REWRITE carrying any other key, so a key this
/// plane would ignore (`system`, which the projection shows but the rewrite does not apply, or a key a
/// later rename retires) refuses the rewrite (the hook's `on_error` decides) instead of half-applying it.
pub(crate) const REWRITE_KEYS: &[&str] = &[REWRITE_MESSAGES, REWRITE_TOOLS];
/// The client head fields this plane reads (D_HEAD_READ; a trailing `*` is a prefix). Core lends a plane no
/// client head field it did not state, and never a credential carrier. The plane reads `content-type` to
/// classify an arrival, and a same-protocol relay hands the far end the caller's own head (busbar is invisible
/// to upstreams): the vendor SDK families (`anthropic-version`, `anthropic-beta`, `openai-beta`,
/// `x-stainless-*`, `x-goog-api-client`, Cohere's `x-client-name`) and the caller's `user-agent`. A carrier
/// inside a prefix (`x-goog-api-key`) is withheld by core whatever is stated here.
pub const HEAD_READ: &[&str] = &[
    "content-type",
    "user-agent",
    "x-client-name",
    "anthropic-*",
    "openai-*",
    "x-stainless-*",
    "x-goog-*",
];

/// INTERFACE-MOVE row 15 (BYOK-MODEL rule 1, D_PROTOCOL_CALLER_CARRIER): the head fields a caller may present
/// ITS OWN upstream key on (`upstream_credentials: passthrough`), in preference order, stated for every
/// protocol word this plane serves. They are the carriers 1.5.5 read a passthrough caller's credential from, in
/// its fixed order and for every protocol alike: `Authorization: Bearer`, then `x-api-key`, then
/// `x-goog-api-key` (1.5.5 `auth::extract_client_token`); the protocol's own outbound binding then presents the
/// key upstream (D_PROTOCOL_AUTH: a bearer, a key header, a SigV4 `ACCESS:SECRET[:SESSION]`). Core fixes one
/// of them per passthrough member at assembly (the first the data chain does not read) and strips them all from
/// the head the plane and the upstream receive; the plane never sees the key. An operator-keyed member
/// (`upstream_credentials: own`, the default) reads none of them.
pub(crate) const CALLER_CARRIERS: &[(&str, Option<&str>)] = &[
    ("authorization", Some("Bearer")),
    ("x-api-key", None),
    ("x-goog-api-key", None),
];
const _: () = assert!(CALLER_CARRIERS.len() <= plane::CALLER_CARRIERS_PER_PROTOCOL);

/// The fact key of `ingress`.
pub(crate) const FACT_INGRESS: u32 = plane::FACT_KEY_FIRST;
/// The fact key of `op`.
pub(crate) const FACT_OP: u32 = plane::FACT_KEY_FIRST + 1;

/// The facts this plane's unit records carry (D_FACT_KEY, FK_CORE_SERVED / FK_CORE_NAMED), filled by core
/// from what it seals for every unit, never stated by the plane: `model`, the model that served the unit (the
/// subject of its served lane), and `pool`, the pool the request named (the member of the routes' walk kind
/// `pool`). The admin `/records` read serves them under a record's `attributes` and the plane's `/kinds`
/// row lists them in `record_attributes`: core names neither (RULES D.1, D.6).
pub(crate) const RECORD_FACTS: &[(u32, u32, &str)] = &[
    (FACT_MODEL, plane::FK_CORE_SERVED, "model"),
    (FACT_POOL, plane::FK_CORE_NAMED, "pool"),
];
/// The fact key of `model`.
pub(crate) const FACT_MODEL: u32 = plane::FACT_KEY_FIRST + 2;
/// The fact key of `pool`.
pub(crate) const FACT_POOL: u32 = plane::FACT_KEY_FIRST + 3;

/// Whether an arrival on `route` is read through the dialect ladder, so its head fields choose its
/// entry span: every dialect arrival but the two convenience surfaces, which are read ahead of the
/// ladder by their path (`arrive::arrive`), and none of the routes `Llm::request_in` answers itself.
pub(crate) fn read_by_ladder(route: u32) -> bool {
    !crate::codec::registry::CALLERS
        .iter()
        .any(|c| c.route.id == route)
        && !matches!(
            route,
            id::WEBHOOK
                | id::ADMIN_POOLS
                | id::ADMIN_MODELS
                | id::INTERACTIONS
                | id::INTERACTION
                | id::RECOVERY
                | id::CATALOG
                | id::CATALOG_BETA
                | id::MODEL
                | id::NAMED
                | id::ADHOC
        )
}

/// The OpenAPI path fragment of the admin views (D_ADMIN_OPENAPI), keyed by their patterns relative to
/// the instance's admin mount. It states no `security`: core adds its configured admin auth.
pub(crate) const ADMIN_OPENAPI: &str = include_str!("admin_openapi.json");

/// Where this plane's registration members sit in its `pools:` block (D_UPSTREAM_PATH): every model is one
/// member. Core consumes its own connection fields of each before the plane reads the block.
pub(crate) const MEMBER_PATH: &str = "/models/*";

/// Where this plane's member groups sit in its `pools:` block (D_GROUP_PATH): every pool is a top-level
/// entry. The block's reserved keys (`models`, `limits`, core's own words) carry no group setting.
pub(crate) const GROUP_PATH: &str = "/*";

/// The scope kinds this plane states for core to check a caller's grant under (D_CHECKED_KIND): `pool`, the
/// member set a request names. Every walking route's admission states it already; stating it here makes the
/// kind the plane's own declaration, so core keeps no literal for it.
pub(crate) const CHECKED_KINDS: &[&str] = &["pool"];

/// The capacity a request may need of a member (D_WANT_KEY): `context_max`, a model's context window in
/// tokens. A member's `context_max:` is read as that capacity, and a size refusal raises it (W_NEEDS
/// `context_max=<the refused window + 1>`), so core's walk skips every member whose window is not larger.
pub(crate) const CONTEXT_MAX: &str = "context_max";
/// Every want key this plane states (D_WANT_KEY).
pub(crate) const WANT_KEYS: &[&str] = &[CONTEXT_MAX];

/// The top-level config sections this plane requires a document to carry (D_REQUIRES_SECTION): core's
/// `providers` catalogue, which every model's `provider` names. A document that omits it is refused at
/// read with the 1.5.5 missing-field text. `models` is not required: a providers-only config serves.
pub(crate) const REQUIRED_SECTIONS: &[&str] = &["providers"];

/// The 1.5.5 names of this plane's billable classes (D_LEGACY_CLASS): the stored usage columns, the API
/// members and the rate-card fields, each with the class it now is. Core's migrate reads only this map.
pub(crate) const LEGACY_CLASSES: &[(&str, &str)] = &[
    ("tokens_input", "input"),
    ("tokens_output", "output"),
    ("tokens_cache_read", "cache_read"),
    ("tokens_cache_write", "cache_write"),
    ("tokens_cache_creation", "cache_write"),
    ("input_utok", "input"),
    ("output_utok", "output"),
    ("cache_read_utok", "cache_read"),
    ("cache_write_utok", "cache_write"),
    ("per_request_fee", FEE_CLASS),
];

/// MIGRATION DATA (RULING (c) EXACT PER PROTOCOL; engine pm/designs/UNITS-CACHE-WRITE.md): for each 1.5.5
/// rate-card field and each 1.5.5 protocol word, the class 1.5.5 billed that field's tokens in on that
/// protocol, as `D_LEGACY_CLASS` rows `<field>.<protocol>`. Core's migrate converts a lane's field by
/// the row for the lane's 1.5.5 protocol (its own class: the figure as written, 0 when omitted;
/// another class: the lane's figure for that class) and refuses a lane whose protocol has none. Read
/// from the v1.5.5 readers and this plane's usage tables:
/// - `anthropic`, `bedrock`: every tier its own count (v1.5.5 proto/anthropic/reader.rs
///   `cache_creation_input_tokens`; proto/bedrock/mod.rs `cacheWriteInputTokens`), as here.
/// - `openai`, `responses`: v1.5.5 read no write count (`input = prompt_tokens - cached_tokens`), so
///   cache writes were billed inside the input; this plane counts them apart and takes them out of
///   the input (codec/openai_chat `USAGE`, codec/openai_responses `USAGE`): `cache_write` -> `input`.
/// - `gemini`: every tier its own; no write count in either release (the class is never metered).
/// - `cohere`: v1.5.5 read no cached count (`input = tokens.input_tokens`), so cached reads were
///   billed inside the input; this plane counts `usage.cached_tokens` apart (codec/cohere `USAGE`):
///   `cache_read` -> `input`. No write count in either release.
/// Kept apart from the frozen [`LEGACY_CLASSES`] (the first rung's map).
pub(crate) const LEGACY_PROTOCOL_CLASSES: &[(&str, &str)] = &[
    ("input_utok.anthropic", "input"),
    ("output_utok.anthropic", "output"),
    ("cache_read_utok.anthropic", "cache_read"),
    ("cache_write_utok.anthropic", "cache_write"),
    ("input_utok.bedrock", "input"),
    ("output_utok.bedrock", "output"),
    ("cache_read_utok.bedrock", "cache_read"),
    ("cache_write_utok.bedrock", "cache_write"),
    ("input_utok.openai", "input"),
    ("output_utok.openai", "output"),
    ("cache_read_utok.openai", "cache_read"),
    ("cache_write_utok.openai", "input"),
    ("input_utok.responses", "input"),
    ("output_utok.responses", "output"),
    ("cache_read_utok.responses", "cache_read"),
    ("cache_write_utok.responses", "input"),
    ("input_utok.gemini", "input"),
    ("output_utok.gemini", "output"),
    ("cache_read_utok.gemini", "cache_read"),
    ("cache_write_utok.gemini", "cache_write"),
    ("input_utok.cohere", "input"),
    ("output_utok.cohere", "output"),
    ("cache_read_utok.cohere", "input"),
    ("cache_write_utok.cohere", "cache_write"),
];

/// The legacy (1.5.5) root keys core's migrate moves into this plane's block (D_ADOPTS_ROOT), as
/// `(from, into)` dotted paths. `limits.request_body_max_bytes` is not one: it stays core's inbound
/// body cap as well (the 1.5.5 value is copied into `pools.limits`, never moved).
pub(crate) const ADOPTED_ROOTS: &[(&str, &str)] = &[
    (crate::pools::MODELS, crate::pools::MODELS),
    ("limits.default_max_tokens", "limits.default_max_tokens"),
    (
        "limits.reasoning_effort_budgets",
        "limits.reasoning_effort_budgets",
    ),
    ("rate_card", "rate_card"),
    ("per_request_fee", "fees.per_request"),
];

/// The provider-entry `protocol` words this image serves (D_PROVIDER_PROTOCOL): the six codec dialects and
/// the InvokeModel envelope, which carries the anthropic dialect.
pub(crate) fn dialect_words() -> impl Iterator<Item = &'static str> {
    DIALECTS
        .iter()
        .map(|d| d.name)
        .chain(std::iter::once(crate::exchange::invoke::PROTOCOL))
}

/// The class of the flat per-request fee: reported as 1 exactly where the fee is billed.
pub(crate) const FEE_CLASS: &str = "per_request";

/// The four token classes every dialect reports, in the order the ledger knows them.
pub(crate) const TOKEN_CLASSES: [&str; 4] = crate::codec::ir::open_class::TOKEN_CLASSES;

/// The one unit sum this plane declares (D_UNIT_SUM): the count of its four token classes together, a
/// unit in the same list as the classes, priced, limited and budgeted under this name.
pub(crate) const TOKENS_SUM: &str = "tokens";

/// The body of the `D_UNIT_SUM` item: [`TOKENS_SUM`] over exactly [`TOKEN_CLASSES`].
pub(crate) fn tokens_sum_item() -> Vec<u8> {
    busbar_plugin_abi::unit_sum::body(TOKENS_SUM, &TOKEN_CLASSES)
        .expect("each text fits one length byte")
}

/// The unit a class is counted in, by the family the codec files it under: a duration in milliseconds,
/// everything else (tokens included) a count; the class text is the unit word core prices (ARCH D3).
fn unit_of(family: &str) -> u32 {
    match family {
        "duration" => plane::UNIT_MILLISECONDS,
        _ => plane::UNIT_COUNT,
    }
}

/// Every billable class this plane may report: the four token classes, the open classes a far end
/// counts beside them (each priced under `rate_card.<model>.units`), the native-Interactions tier
/// classes and the request fee, as `(class, unit)`.
pub(crate) fn usage_classes() -> impl Iterator<Item = (&'static str, u32)> {
    TOKEN_CLASSES
        .into_iter()
        .map(|c| (c, plane::UNIT_COUNT))
        .chain(OPEN_CLASSES.iter().map(|&(c, family)| (c, unit_of(family))))
        .chain(TIER_CLASSES.into_iter().map(|c| (c, plane::UNIT_COUNT)))
        .chain(std::iter::once((FEE_CLASS, plane::UNIT_COUNT)))
}

/// The units of `class` one request is expected to use when the request states no EXPECT for it
/// (`UsageClassRec.expected_units`; NaN = none, the class stays out of candidate cost recipes). The input
/// and output token classes weigh one half each: a candidate's cost term is the mean of its input and
/// output token rates, the 1.5.5 default routing score (its route cost weights, 0.5 each).
#[must_use]
pub(crate) fn expected_units(class: &str) -> f64 {
    if class == TOKEN_CLASSES[0] || class == TOKEN_CLASSES[1] {
        0.5
    } else {
        f64::NAN
    }
}

/// The JSON Schema of the provider keys this plane owns in a resolved `providers:` entry
/// (D_PROVIDER_SCHEMA, IF §8.6 provider keys): [`PROVIDER_KEYS_SCHEMA`] and every dialect's static
/// options ([`crate::options`]), which an operator writes in the provider's block under the provider's
/// own spelling (a head field matched without regard to case, a query parameter exactly). Core validates
/// each entry's projection against it at config load and hands the result as `Target.provider`; the
/// plane judges an option's value again for the member's dialect on each attempt.
#[must_use]
pub(crate) fn provider_schema() -> String {
    use crate::options::{Check, Place};
    use serde_json::{json, Map, Value};

    let mut schema: Value =
        serde_json::from_str(PROVIDER_KEYS_SCHEMA).unwrap_or_else(|_| json!({"type": "object"}));
    let mut patterns = Map::new();
    let token = "^[A-Za-z0-9._-]+$";
    for dialect in DIALECTS {
        for option in crate::options::catalogue(dialect.name) {
            let name: String = match option.place {
                Place::Header => option
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphabetic() {
                            format!("[{}{}]", c.to_ascii_uppercase(), c.to_ascii_lowercase())
                        } else {
                            c.to_string()
                        }
                    })
                    .collect(),
                Place::Query => option.name.to_owned(),
            };
            let value = match option.check {
                Check::Token => json!({"type": "string", "pattern": token}),
                Check::Text => json!({"type": "string", "minLength": 1}),
                Check::OneOf(words) => json!({"enum": words}),
                Check::Seconds => json!({"type": "integer", "minimum": 0}),
                Check::TokenList => json!({"anyOf": [
                    {"type": "string", "minLength": 1},
                    {"type": "array", "minItems": 1, "items": {"type": "string", "pattern": token}}
                ]}),
            };
            patterns.insert(format!("^{name}$"), value);
        }
    }
    if let Some(object) = schema.as_object_mut() {
        object.insert("patternProperties".into(), Value::Object(patterns));
    }
    schema.to_string()
}

/// The slot of the noun core says for one member set (`D_METRIC_LABEL`, GENERIC-MEMBERS 3.1), as
/// `busbar_contract::plane::metric_labels` names it.
pub(crate) const NOUN_MEMBER_SET: &str = metric_labels::NOUN_MEMBER_SET;
/// The slot of the noun core says for several member sets.
pub(crate) const NOUN_MEMBER_SETS: &str = metric_labels::NOUN_MEMBER_SETS;
/// The slot of the noun core says for one member; a set member may name its member under this word
/// (`{model: x}`) as under `name`.
pub(crate) const NOUN_MEMBER: &str = metric_labels::NOUN_MEMBER;
/// The slot of the noun core says for several members.
pub(crate) const NOUN_MEMBERS: &str = metric_labels::NOUN_MEMBERS;
/// The four noun slots, in the order they are stated.
#[cfg(test)]
pub(crate) const NOUN_SLOTS: [&str; 4] =
    [NOUN_MEMBER_SET, NOUN_MEMBER_SETS, NOUN_MEMBER, NOUN_MEMBERS];

/// THE METRIC WORDS THIS PLANE OWNS ON CORE'S SERIES (D287, one `D_METRIC_LABEL` item each): the label
/// key core publishes a member set under (`pool`) and one member under (`model`), the name of this plane's
/// producer drive in core's timing series, and the help text of every family whose help spells those
/// words. Each `(slot, word)` is a slot `busbar_contract::plane::metric_labels` names and the word the
/// 1.5.5 exposition carries there, byte for byte (core's catalogue spelled them until this plane did).
pub(crate) const METRIC_LABELS: &[(&str, &str)] = &[
    (metric_labels::MEMBER_SET_LABEL, "pool"),
    (metric_labels::MEMBER_LABEL, "model"),
    (metric_labels::PRODUCER_DRIVE, "LlmProducerDrive"),
    // The nouns core's config texts, admin views and diagnostics say for a member set and a member
    // (GENERIC-MEMBERS 3.1): text slots, so core keeps only the kind words `member set` and `member`.
    (NOUN_MEMBER_SET, "pool"),
    (NOUN_MEMBER_SETS, "pools"),
    (NOUN_MEMBER, "model"),
    (NOUN_MEMBERS, "models"),
    (
        "help.busbar_requests_total",
        "Total ingress requests, by ingress protocol, pool, and outcome",
    ),
    (
        "help.busbar_plane_requests_total",
        "Total mounted-plane requests, by plane, ingress protocol, pool, and outcome",
    ),
    (
        "help.busbar_lane_request_duration_seconds",
        "Request duration in seconds by lane, labelled pool, target, model and instance",
    ),
    (
        "help.busbar_upstream_attempts_total",
        "Upstream call attempts, by pool and lane",
    ),
    (
        "help.busbar_upstream_failures_total",
        "Upstream failures, by pool, lane, and breaker disposition",
    ),
    (
        "help.busbar_breaker_trips_total",
        "Circuit-breaker trips, by pool and lane",
    ),
    (
        "help.busbar_failovers_total",
        "Failover events, by pool and reason",
    ),
    (
        "help.busbar_route_policy_selections_total",
        "Requests whose routing policy produced a ranked order, by policy name and pool",
    ),
    (
        "help.busbar_route_policy_rejections_total",
        "Requests deliberately rejected by the routing policy's reject verb, by policy name, pool, and status",
    ),
    (
        "help.busbar_request_phase_duration_seconds",
        "Request phase duration observations, by plane, phase, pool, ingress protocol and outcome; exported as the request phase count, sum, error and bin counters",
    ),
    (
        "help.busbar_bucket_tokens",
        "Per-(bucket, model, tier) tokens in the bucket's current budget window (key buckets add the key's mint labels, budget-group buckets add group and window; derived from the token ledger at scrape time)",
    ),
    (
        "help.busbar_lane_state",
        "Per-(pool,lane) circuit-breaker health: 0=healthy, 1=half-open, 2=tripped (scrape-time)",
    ),
    (
        "help.busbar_lane_available",
        "Per-(pool,lane) availability from the shared classify taxonomy: 1 = would admit, 0 = unavailable for any reason (breaker/capacity/dead/budget) (scrape-time)",
    ),
    (
        "help.busbar_lane_recovery_hint_ms",
        "Per-(pool,lane) honest lower bound (ms) on when an unavailable lane could next serve; 0 when available or no self-recovery basis (scrape-time)",
    ),
    (
        "help.busbar_lane_inflight",
        "Per-(pool,lane) in-flight requests (held concurrency permits) (scrape-time)",
    ),
    (
        "help.busbar_lane_available_permits",
        "Per-(pool,lane) available concurrency permits for a BOUNDED lane (scrape-time; unbounded lanes emit no sample)",
    ),
    (
        "help.busbar_pool_queued",
        "Per-pool requests currently parked in the on_exhausted queue bounded wait (scrape-time)",
    ),
];

/// One describe item body: the fixed record, then its tail (text or nested records).
fn body_of<T: Pod>(rec: &T, tail: &[u8]) -> Vec<u8> {
    let mut body = rec.as_bytes().to_vec();
    body.extend_from_slice(tail);
    body
}

/// The session ceiling this plane states, in whole seconds (D_SESSION_CEILING_S): the owner's decision
/// "llm 300 s" (PLAN-MECHANICS.md; merge/ENGINE-OPEN-3-PM.md). The engine enforces exactly this value and
/// borrows no number of its own.
const SESSION_CEILING_S: u64 = 300;

/// The body of the `D_SESSION_CEILING_S` item: a U64Rec of whole seconds.
pub(crate) fn session_ceiling_item() -> Vec<u8> {
    let rec = busbar_plugin_abi::records::U64Rec {
        value: SESSION_CEILING_S,
    };
    body_of(&rec, &[])
}

/// D_FORMATS: the bag format this plane writes (`settings::FORMAT`), the oldest it converts (0, the 1.5.5
/// block), no data of its own, `FMT_CHECK_SETTLES` (MG-5: `check` emits its settlement records) and
/// `FMT_NARRATES` (D295: it answers the `narrate` call with its boot lines). One item: core refuses a second.
const FORMATS: FormatsRec = FormatsRec {
    settings: crate::settings::FORMAT as u32,
    settings_oldest: 0,
    data: 0,
    data_oldest: 0,
    flags: busbar_plugin_abi::records::FMT_CHECK_SETTLES | FMT_NARRATES,
    _r: 0,
};

/// Write everything the plane declares. A row that does not fit makes the whole answer FAILED F_LIMIT
/// (the SDK's rule), never a short one.
pub(crate) fn describe(d: &mut Describe<'_>) {
    d.schema(INSTANCE_SCHEMA)
        .methods(METHODS)
        .facts(plane::FB_PROBES)
        .errors(ERRORS)
        .formats(FORMATS);
    d.item_text(tag::D_ROOT_TERM, crate::pools::ROOT_TERM);
    for &(from, into) in ADOPTED_ROOTS {
        // A row that does not fit sets the Describe's own full flag; nothing to do here.
        d.item_nested(tag::D_ADOPTS_ROOT, |w| {
            w.put_text(tag::AR_FROM, from)?;
            w.put_text(tag::AR_INTO, into)
        });
    }
    d.upstream_path(MEMBER_PATH);
    d.item_text(tag::D_GROUP_PATH, GROUP_PATH);
    for &kind in CHECKED_KINDS {
        d.item_text(tag::D_CHECKED_KIND, kind);
    }
    for &key in WANT_KEYS {
        d.item_text(tag::D_WANT_KEY, key);
    }
    for &section in REQUIRED_SECTIONS {
        d.item_text(tag::D_REQUIRES_SECTION, section);
    }
    for &(from, class) in LEGACY_CLASSES.iter().chain(LEGACY_PROTOCOL_CLASSES) {
        d.item_nested(tag::D_LEGACY_CLASS, |w| {
            w.put_text(tag::LG_FROM, from)?;
            w.put_text(tag::LG_CLASS, class)
        });
    }
    d.item(tag::D_SESSION_CEILING_S, &session_ceiling_item());
    for &(slot, word) in METRIC_LABELS {
        // A row that does not fit sets the Describe's own full flag; nothing to do here.
        d.item_nested(tag::D_METRIC_LABEL, |w| {
            w.put_text(tag::ML_SLOT, slot)?;
            w.put_text(tag::ML_WORD, word)
        });
    }
    for &(key, name) in LABEL_FACTS {
        let rec = plane::KeyDeclRec {
            key,
            flags: plane::FK_TEXT | plane::FK_LABEL,
        };
        d.item(tag::D_FACT_KEY, &body_of(&rec, name.as_bytes()));
    }
    for &(key, source, name) in RECORD_FACTS {
        let rec = plane::KeyDeclRec {
            key,
            flags: plane::FK_TEXT | source,
        };
        d.item(tag::D_FACT_KEY, &body_of(&rec, name.as_bytes()));
    }
    for key in PROJECT_KEYS {
        d.item_text(tag::D_PROJECT_KEY, key);
    }
    for name in HEAD_READ {
        plane::head_read(d, name);
    }
    for key in REWRITE_KEYS {
        plane::rewrite_key(d, key);
    }
    for route in ROUTES {
        let rec = RouteRec {
            route: route.id,
            methods: route.methods,
            flags: route.flags,
            // No mask: the route's callers are its D_ROUTE_CALLER class alone.
            auth: 0,
        };
        d.item(tag::D_ROUTE, &body_of(&rec, route.path.as_bytes()));
        let caller = RouteCallerRec {
            route: route.id,
            class: route.caller,
        };
        d.item(tag::D_ROUTE_CALLER, &body_of(&caller, &[]));
        // The route's record: every route states it, so none can be mounted unadmitted.
        d.item(
            route_record::D_ROUTE_ADMISSION,
            &route.admission.item(route.id),
        );
        if let Some(span) = route.span {
            let rec = plane::RouteHeaderRec {
                route: route.id,
                _r: 0,
            };
            d.item(tag::D_ROUTE_SPAN, &body_of(&rec, span.as_bytes()));
        }
        // The money units the route may charge, where it states them (a counted unit states none).
        // A body that cannot be written states no item: the route then charges every class.
        if let Some(body) = route
            .charges
            .and_then(|names| busbar_plugin_abi::vocab::route1::charges_body(route.id, names))
        {
            d.item(tag::D_ROUTE_CHARGES, &body);
        }
        if route.refusal_envelope {
            let rec = plane::RouteHeaderRec {
                route: route.id,
                _r: 0,
            };
            d.item(tag::D_REFUSAL_ENVELOPE, &body_of(&rec, &[]));
        }
    }
    for &(field, prefix, span, own) in HEAD_SPANS {
        d.item_nested(tag::D_HEAD_SPAN, |w| {
            w.put_text(tag::HS_FIELD, field)?;
            if let Some(prefix) = prefix {
                w.put_text(tag::HS_PREFIX, prefix)?;
            }
            if let Some(span) = span {
                w.put_text(tag::HS_SPAN, span)?;
            }
            for route in ROUTES.iter().filter(|r| read_by_ladder(r.id)) {
                let at = plane::HeadRouteRec {
                    route: route.id,
                    own: u32::from(own.contains(&route.id)),
                };
                w.put_pod(tag::HS_ROUTE, &at)?;
            }
            Ok(())
        });
    }
    for dialect in dialect_words() {
        d.item_text(tag::D_PROVIDER_PROTOCOL, dialect);
    }
    for (class, unit) in usage_classes() {
        let rec = UsageClassRec {
            unit,
            // INTERFACE-MOVE row 10: a class is PRICE-REQUIRED (no UC_* flag, fail closed) unless this
            // plane declares it price-optional (UNITS-COUNT-DRIFT C1: the Gemini tool-use prompt count).
            flags: if PRICE_OPTIONAL_CLASSES.contains(&class) {
                plane::UC_PRICE_OPTIONAL
            } else {
                0
            },
            expected_units: expected_units(class),
        };
        d.item(tag::D_USAGE_CLASS, &body_of(&rec, class.as_bytes()));
    }
    d.item(tag::D_UNIT_SUM, &tokens_sum_item());
    d.item_text(tag::D_PROVIDER_SCHEMA, &provider_schema());
    d.item_text(tag::D_ADMIN_OPENAPI, ADMIN_OPENAPI);
    // OUTPUT-GATE: the plane states what a unit answered (assistant text, refusal text, tool calls) from its
    // IR as OUTPUT under RQ_OUTPUT, so an output gate may screen the scopes it serves.
    d.item_text(
        tag::D_OUTPUT_CONTENT_TYPE,
        crate::exchange::reply::output::CONTENT_TYPE,
    );
    // The default outbound binding of a keyed provider entry per protocol word (D_PROTOCOL_AUTH): the
    // auth-kind style word and its settings, which core binds opaquely when an entry states a key and no
    // `auth:`; the plane never sees the key. A row that does not fit sets the Describe's own full flag.
    for &(word, presentation) in PROTOCOL_AUTH {
        let (style, settings) = presentation.binding(word);
        d.item_nested(tag::D_PROTOCOL_AUTH, |w| {
            w.put_text(rec::TEXT, word)?;
            w.put_text(rec::TEXT, style)?;
            w.put_text(rec::TEXT, &settings)
        });
    }
    // INTERFACE-MOVE row 15: per protocol word, the carriers a passthrough caller presents its own upstream key
    // on (D_PROTOCOL_CALLER_CARRIER, [`CALLER_CARRIERS`]), beside the word's default outbound binding above.
    for word in dialect_words() {
        for &(field, scheme) in CALLER_CARRIERS {
            plane::protocol_caller_carrier(d, word, field, scheme);
        }
    }
}

#[cfg(test)]
#[path = "tests/describe_tests.rs"]
mod tests;
