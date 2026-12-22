// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE'S ROOT BLOCK (ARCH D1, D1b; ROOT-TERM-CUT G1): this plane owns the one root config term
//! `pools:`. Core hands the whole block to the plane, opaque, AS its settings bag (no wrapper member; every
//! pointer the plane declares is relative to it), and judges none of the plane's keys; the plane alone
//! reads and judges them here, on every load path (`check` and `open` both settle the bag,
//! [`crate::migrate`]).
//!
//! Inside the block:
//!
//! - `models`: the models this plane serves, keyed by the name a caller addresses (`provider:` names an
//!   entry of core's connection library; core resolves it).
//! - `limits`: the request-shaping defaults this plane applies (`default_max_tokens`,
//!   `reasoning_effort_budgets`, `request_body_max_bytes`).
//! - the plane's other own settings ([`SETTINGS`]): the bag's marker `format`, `webhooks`,
//!   `interactions`, `discovery` and `default_models` ([`crate::settings`] reads them).
//! - the words core reserves at the top of every plane section ([`CORE_RESERVED`]): core's, never read
//!   here.
//! - every other key is a pool: a member group whose `members` name models of this block. The member
//!   group's routing settings (`breaker`, `failover`, `on_exhausted`, `affinity`, `hooks`, weights, tiers,
//!   timeouts) are core's generic routing settings and are not read here.
//!
//! The checks are the LLM checks core ran over its own `models:` and `pools:` sections before the plane
//! owned them, with the same texts and the same diagnostic numbers (now in this plane's range,
//! `BUSBAR-busbar-plane-models-NNNN`).

use std::collections::BTreeMap;

use busbar_plugin_sdk::fail::{refused, Fail};
use busbar_plugin_sdk::plane_words::MEMBER_NAME_KEY;
use busbar_plugin_sdk::typed::plane::{Answer, Answers, Sink};
use busbar_plugin_sdk::typed::Full;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::settings::{Budgets, Limits, DEFAULT_REASONING_BUDGETS};

/// Core's answer for one pool (MEMBER_SET_HEALTH_ANS).
struct PoolHealth {
    check: u32,
    status: u32,
    usable: u32,
    inflight: u64,
    trip_count: u64,
}

/// The root config term this plane declares (D_ROOT_TERM).
pub const ROOT_TERM: &str = "pools";
/// The block's reserved key holding the models.
pub const MODELS: &str = "models";
/// The block's reserved key holding the request-shaping defaults.
pub const LIMITS: &str = "limits";
/// The block's key holding the bag's format marker.
pub const FORMAT_KEY: &str = "format";
/// The block's key holding the webhook receivers this instance serves.
pub const WEBHOOKS: &str = "webhooks";
/// The block's key holding the models this instance serves native Interactions for.
pub const INTERACTIONS: &str = "interactions";
/// The block's key holding the discovery profiles.
pub const DISCOVERY: &str = "discovery";
/// The block's key holding, per operation whose specification makes `model` optional, the model or
/// pool a request whose body names none is routed to ([`crate::settings::DefaultModels`]).
pub const DEFAULT_MODELS: &str = "default_models";
/// The plane's own settings that are keys of the block beside `models` and `limits` (the bag IS the
/// block): no pool is named one of these.
pub const SETTINGS: &[&str] = &[
    FORMAT_KEY,
    WEBHOOKS,
    INTERACTIONS,
    DISCOVERY,
    DEFAULT_MODELS,
];
/// The key that makes an entry of the block a pool: its member list (core's group rule).
pub const MEMBERS: &str = "members";
/// The 1.5.5 key an object member names its model by (`{model: x}`), read after core's
/// [`MEMBER_NAME_KEY`]. The plane's own key: core reads no member key of this plane.
const POOL_MEMBER_MODEL_KEY: &str = "model";

/// The words core reserves at the top of every plane section (core `docs/configuration.md`, "Reserved at
/// the top of every plane section" and the section-wide `rate_card`/`fees`): core's, skipped here.
const CORE_RESERVED: &[&str] = &[
    "hooks",
    "upstream_credentials",
    "usage_observations",
    "routes",
    "rate_card",
    "fees",
];

/// Diagnostic numbers (D_ERRORS), the numbers core gave these refusals before the plane owned them.
mod error {
    /// A model entry does not read or holds a value out of range.
    pub(super) const MODEL_INVALID: u16 = 3102;
    /// A model or pool name collides with a route prefix core serves.
    pub(super) const NAME_RESERVED_ROUTE: u16 = 3103;
    /// A pool and a model share one name.
    pub(super) const NAME_CONFLICT: u16 = 3104;
    /// A pool's members do not name models of the block.
    pub(super) const POOL_MEMBERS_INVALID: u16 = 3105;
    /// A `limits` value is out of range.
    pub(super) const SETTING_OUT_OF_RANGE: u16 = 3117;
}

/// The largest `max_concurrent` core's lane limiter holds: tokio's `Semaphore::MAX_PERMITS`
/// (`usize::MAX >> 3`), the bound core applied to this key.
pub(crate) const MAX_CONCURRENT: u64 = (usize::MAX >> 3) as u64;
/// The longest duration core's clock arithmetic holds (30 years, the async runtime's own "never"
/// horizon), in milliseconds: the bound core applied to `attempt_timeout_ms`.
const MAX_DURATION_MS: u64 = 30 * 365 * 86_400 * 1_000;
/// The first path segments core serves itself: its admin mount (`/api`) and the legacy `/admin` prefix. A
/// model or pool of that name would be reachable by no caller through `/<name>/v1/messages`.
const RESERVED_ROUTE_SEGMENTS: &[&str] = &["admin", "api"];
/// The longest pool name a MEMBER_SET_HEALTH carries: the plane ABI's `MemberSetRec` tail bound (1..=128 bytes of
/// UTF-8, the bound of the IF's other key texts). A longer name is not asked; its view has no health.
const POOL_HEALTH_NAME_MAX: usize = 128;

/// One model of the block: the 1.5.5 `models.<name>` entry, unchanged, which names its connection-library
/// entry (`provider:`), or a model that writes its connection inline (an unnamed entry, DESIGN-REFINE
/// PROVIDERS question 1).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct Model {
    /// Opaque configured selected-rate identity.
    #[serde(default)]
    pub resource: Option<String>,
    /// Lifetime request cap; `-1` (the default) is unlimited.
    #[serde(default = "unlimited")]
    pub max_requests: i64,
    /// The connection-library entry this model is served through; `None` = the model writes its
    /// connection inline.
    #[serde(default)]
    pub provider: Option<String>,
    /// The dialect of an inline model's connection (the unnamed entry's `protocol`). A model naming
    /// `provider:` states none: the dialect is the entry's ([`judge_model`]; [`crate::migrate`] drops a
    /// restated one).
    #[serde(default, alias = "dialect")]
    pub protocol: Option<String>,
    /// In-flight cap; absent = unbounded.
    #[serde(default)]
    pub max_concurrent: Option<u64>,
    /// The output-token default a request to this model that names none is written with.
    #[serde(default)]
    pub default_max_tokens: Option<u32>,
    /// The model id sent upstream when it differs from the name.
    #[serde(default)]
    pub upstream_model: Option<String>,
    /// Per-attempt time-to-headers cap in milliseconds.
    #[serde(default)]
    pub attempt_timeout_ms: Option<u64>,
    /// The operator states the model takes reasoning parameters.
    #[serde(default)]
    pub reasoning: Option<bool>,
    /// The operator states the model takes model-gated prompt-cache markers.
    #[serde(default)]
    pub prompt_caching: Option<bool>,
    /// Every other key. An inline model's connection keys are core's (destination, credential and its
    /// style's settings, TLS, consent) and its plane keys are the unnamed entry's, judged by core against
    /// [`crate::describe::provider_schema`]; neither is read here. A model naming `provider:` takes none
    /// (the 1.5.5 entry denied unknown fields).
    #[serde(flatten)]
    pub connection: Map<String, Value>,
}

/// The key a model names its connection-library entry by.
pub(crate) const PROVIDER: &str = "provider";
/// The key naming the dialect of an inline model's connection, and its alias.
pub(crate) const PROTOCOL: &[&str] = &["protocol", "dialect"];

/// The dialect words this plane speaks, for a refusal: "`a`, `b`, ...".
fn plane_words() -> String {
    crate::describe::dialect_words()
        .map(|word| format!("`{word}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether `word` is one of this plane's dialect words (D_PROVIDER_PROTOCOL).
pub(crate) fn speaks(word: &str) -> bool {
    crate::describe::dialect_words().any(|own| own == word)
}

fn unlimited() -> i64 {
    -1
}

/// The block, read and judged.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Block {
    /// The block as it was handed (an object), every key kept but `limits` (read into [`Limits`]).
    pub raw: Map<String, Value>,
    /// The models, by name.
    pub models: BTreeMap<String, Model>,
}

/// The refusals of one block, in the order found.
#[derive(Default)]
struct Refusals(Vec<(u16, String)>);

impl Refusals {
    fn push(&mut self, number: u16, text: String) {
        self.0.push((number, text));
    }

    /// One R_CONFIG refusal carrying the first refusal's number and every text.
    fn into_result(self) -> Result<(), Fail> {
        let Some(&(number, _)) = self.0.first() else {
            return Ok(());
        };
        let texts: Vec<String> = self.0.into_iter().map(|(_, text)| text).collect();
        Err(Fail::refused_because(
            refused::R_CONFIG,
            format!("the llm plane's `{ROOT_TERM}:` block: {}", texts.join("; ")),
        )
        .with_error(number))
    }
}

fn reserved_route_prefix(name: &str) -> Option<&str> {
    name.split('/')
        .next()
        .filter(|first| RESERVED_ROUTE_SEGMENTS.contains(first))
}

/// The refusal of a block that is no map.
pub(crate) fn not_a_map() -> Fail {
    Fail::refused_because(
        refused::R_CONFIG,
        format!("the llm plane's `{ROOT_TERM}:` block must be a map"),
    )
    .with_error(error::POOL_MEMBERS_INVALID)
}

/// Whether `entry` of the block is written as a pool: a map whose `members` is a list.
pub(crate) fn is_pool(entry: &Value) -> bool {
    entry.get(MEMBERS).is_some_and(Value::is_array)
}

impl Block {
    /// Read and judge `raw`, the plane's `pools:` block less the plane's own settings ([`SETTINGS`],
    /// read by [`crate::settings`]): the block and its `limits`.
    pub(crate) fn read(mut raw: Map<String, Value>) -> Result<(Block, Limits), Fail> {
        let mut refusals = Refusals::default();
        let models = read_models(raw.get(MODELS), &mut refusals);
        let limits = read_limits(raw.remove(LIMITS).as_ref(), &mut refusals);
        judge_pools(&raw, &models, &mut refusals);
        refusals.into_result()?;
        Ok((Block { raw, models }, limits))
    }

    /// The block as written back: as handed, with `limits` (resolved) written whole (the plane's own
    /// settings are written beside it by [`crate::settings`]).
    pub(crate) fn canonical(&self, limits: Value) -> Map<String, Value> {
        let mut raw = self.raw.clone();
        raw.insert(LIMITS.into(), limits);
        raw
    }

    /// The pools of the block, in view order.
    fn pools(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.raw.iter().filter(|(name, _)| is_pool_key(name))
    }

    /// Whether `name` is a configured pool in this block.
    pub(crate) fn has_pool(&self, name: &str) -> bool {
        is_pool_key(name) && self.raw.contains_key(name)
    }

    /// One MEMBER_SET_HEALTH per pool of the block (ROUTE_ADMIN `GET /pools`), `check` = the pool's position in
    /// view order, so core's MEMBER_SET_HEALTH_ANS (P_SET, in intent order) reads back in step with the view. A
    /// name the record cannot carry is not asked. Returns how many were stated.
    pub(crate) fn state_pool_health(&self, out: &mut impl Sink) -> Result<usize, Full> {
        let mut stated = 0;
        for (at, (name, _)) in self.pools().enumerate() {
            let Ok(check) = u32::try_from(at) else {
                break;
            };
            if name.is_empty() || name.len() > POOL_HEALTH_NAME_MAX {
                continue;
            }
            out.member_set_health(check, name)?;
            stated += 1;
        }
        Ok(stated)
    }

    /// The `pools` admin view (ROUTE_ADMIN `GET /pools`): every pool and the models its members name, in
    /// member order. Core's group settings of a pool are core's and are read through core's own views.
    pub(crate) fn pools_view(&self) -> Value {
        self.pools_view_answered(&[])
    }

    /// The `pools` admin view with core's answers to [`Block::state_pool_health`] (`answers`: the P_SET
    /// piece's MEMBER_SET_HEALTH_ANS records, in intent order). A pool core answered (status 0) also shows
    /// `usable` (any member can take a call now), `inflight` (calls running on its members) and
    /// `trip_count` (its members' breaker trips); a pool core refused or was not asked about shows none.
    pub(crate) fn pools_view_answered(&self, answers: &[u8]) -> Value {
        let mut answers = Answers::new(answers)
            .map_while(Result::ok)
            .filter_map(|answer| match answer {
                Answer::MemberSetHealth {
                    check,
                    status,
                    usable,
                    inflight,
                    trip_count,
                } => Some(PoolHealth {
                    check,
                    status,
                    usable,
                    inflight,
                    trip_count,
                }),
                _ => None,
            })
            .peekable();
        let mut pools = Map::new();
        for (at, (name, entry)) in self.pools().enumerate() {
            let at = u32::try_from(at).ok();
            while answers.next_if(|answer| Some(answer.check) < at).is_some() {}
            let answer = answers.next_if(|answer| Some(answer.check) == at);
            let members: Vec<Value> = entry
                .get("members")
                .and_then(Value::as_array)
                .map(|members| {
                    members
                        .iter()
                        .filter_map(member_model)
                        .map(|model| Value::String(model.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            let mut view = Map::new();
            view.insert("members".into(), Value::Array(members));
            if let Some(answer) = answer.filter(|answer| answer.status == 0) {
                view.insert("usable".into(), Value::Bool(answer.usable != 0));
                view.insert("inflight".into(), Value::from(answer.inflight));
                view.insert("trip_count".into(), Value::from(answer.trip_count));
            }
            pools.insert(name.clone(), Value::Object(view));
        }
        let mut view = Map::new();
        view.insert(ROOT_TERM.into(), Value::Object(pools));
        Value::Object(view)
    }

    /// The `models` admin view (ROUTE_ADMIN `GET /models`): every model as configured (its provider
    /// entry's name, never the entry: the connection library and its credentials are core's).
    pub(crate) fn models_view(&self) -> Value {
        // Project the public model fields from the configured object, preserving explicit nulls
        // and omissions. All other inline properties belong to the connection library.
        const VIEW_FIELDS: &[&str] = &[
            PROVIDER,
            "protocol",
            "upstream_model",
            "default_max_tokens",
            "max_concurrent",
            "max_requests",
            "attempt_timeout_ms",
            "reasoning",
            "prompt_caching",
            "resource",
        ];
        let mut models = Map::new();
        if let Some(configured) = self.raw.get(MODELS).and_then(Value::as_object) {
            for (name, model) in configured {
                let mut fields = Map::new();
                for &key in VIEW_FIELDS {
                    if let Some(value) = model.get(key) {
                        fields.insert(key.into(), value.clone());
                    }
                }
                if let Some(protocol) = model.get("dialect") {
                    fields.insert("protocol".into(), protocol.clone());
                }
                models.insert(name.clone(), Value::Object(fields));
            }
        }
        let mut view = Map::new();
        view.insert(MODELS.into(), Value::Object(models));
        Value::Object(view)
    }
}

pub(crate) fn is_pool_key(name: &str) -> bool {
    name != MODELS && name != LIMITS && !SETTINGS.contains(&name) && !CORE_RESERVED.contains(&name)
}

fn read_models(value: Option<&Value>, refusals: &mut Refusals) -> BTreeMap<String, Model> {
    let mut models = BTreeMap::new();
    let entries = match value {
        None | Some(Value::Null) => return models,
        Some(Value::Object(entries)) => entries,
        Some(_) => {
            refusals.push(
                error::MODEL_INVALID,
                format!("`{MODELS}` must be a map of model name to model"),
            );
            return models;
        }
    };
    for (name, entry) in entries {
        match Model::deserialize(entry) {
            Ok(model) => {
                judge_model(name, &model, refusals);
                models.insert(name.clone(), model);
            }
            Err(why) => refusals.push(
                error::MODEL_INVALID,
                format!("model '{name}' does not read: {why}"),
            ),
        }
    }
    models
}

fn judge_model(name: &str, model: &Model, refusals: &mut Refusals) {
    let invalid = |refusals: &mut Refusals, text: String| refusals.push(error::MODEL_INVALID, text);
    match (model.provider.as_deref(), model.protocol.as_deref()) {
        (Some(provider), _) if provider.trim().is_empty() => invalid(
            refusals,
            format!(
                "model '{name}' names no provider; set `provider:` to a connection-library entry"
            ),
        ),
        // A restated word of this plane was dropped by the migration (core judged it against the entry);
        // any other word can never be the entry's: only an entry this plane owns is referenced here.
        (Some(provider), Some(word)) => invalid(
            refusals,
            format!(
                "model '{name}' names `providers.{provider}` and states protocol `{word}`, which this \
                 plane does not speak: a model naming `provider:` states no `protocol`, the dialect is \
                 the entry's. To serve it in another dialect, add a second `providers:` entry with that \
                 `protocol` (the same destination and credential) and name it here"
            ),
        ),
        (Some(_), None) => {
            if let Some(key) = model.connection.keys().next() {
                invalid(
                    refusals,
                    format!(
                        "model '{name}' does not read: unknown field `{key}`; a model naming \
                         `provider:` takes its connection from that entry"
                    ),
                );
            }
        }
        (None, None) => invalid(
            refusals,
            format!(
                "model '{name}' names no provider and states no `protocol`; set `provider:` to a \
                 connection-library entry, or write the connection inline with `protocol:` one of {}",
                plane_words()
            ),
        ),
        (None, Some(word)) if !speaks(word) => invalid(
            refusals,
            format!(
                "model '{name}' writes its connection inline with protocol `{word}`, which this plane \
                 does not speak; state one of {}",
                plane_words()
            ),
        ),
        (None, Some(_)) => {}
    }
    if model.default_max_tokens == Some(0) {
        invalid(
            refusals,
            format!(
                "model '{name}' has default_max_tokens: 0; must be > 0 (or omit it to use the {} fallback)",
                crate::settings::DEFAULT_MAX_TOKENS
            ),
        );
    }
    if model.max_concurrent == Some(0) {
        invalid(
            refusals,
            format!(
                "model '{name}' has max_concurrent: 0; must be >= 1, or omit it (default = unbounded)"
            ),
        );
    }
    if let Some(cap) = model.max_concurrent.filter(|cap| *cap > MAX_CONCURRENT) {
        invalid(
            refusals,
            format!(
                "model '{name}' has max_concurrent: {cap}; must be <= {MAX_CONCURRENT} (the lane \
                 limiter's hard permit ceiling), or omit the field to mean unbounded"
            ),
        );
    }
    if model.max_requests == 0 {
        invalid(
            refusals,
            format!(
                "model '{name}' has max_requests: 0; a lane with a zero lifetime budget never admits a \
                 request — use a positive cap, or omit it (default -1 = unlimited)"
            ),
        );
    }
    if model.attempt_timeout_ms == Some(0) {
        invalid(
            refusals,
            format!(
                "model '{name}' has attempt_timeout_ms: 0; a zero cap fails every attempt instantly — \
                 use a positive millisecond value, or omit it to disable the per-attempt cap"
            ),
        );
    }
    if let Some(ms) = model.attempt_timeout_ms.filter(|ms| *ms > MAX_DURATION_MS) {
        invalid(
            refusals,
            format!(
                "model '{name}' has attempt_timeout_ms: {ms}, above the maximum of {MAX_DURATION_MS} ms \
                 (30 years); a larger duration overflows the clock arithmetic it feeds — omit it to \
                 disable the cap"
            ),
        );
    }
    if model
        .upstream_model
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        invalid(
            refusals,
            format!(
                "model '{name}' has an empty upstream_model; set a non-empty provider model id, or omit \
                 it to use the config key"
            ),
        );
    }
    if let Some(prefix) = reserved_route_prefix(name) {
        refusals.push(
            error::NAME_RESERVED_ROUTE,
            format!(
                "model name '{name}' is reserved: '{prefix}' is a built-in management prefix (the auth \
                 middleware routes /{prefix} and /{prefix}/* to the operator admin surface), so a model \
                 reachable via /{name}/v1/messages is unreachable to clients and bypasses per-model \
                 governance; rename it"
            ),
        );
    }
}

fn read_limits(value: Option<&Value>, refusals: &mut Refusals) -> Limits {
    let limits = match value {
        None | Some(Value::Null) => return Limits::default(),
        Some(value) => match Limits::deserialize(value) {
            Ok(limits) => limits,
            Err(why) => {
                refusals.push(
                    error::SETTING_OUT_OF_RANGE,
                    format!("`{LIMITS}` does not read: {why}"),
                );
                return Limits::default();
            }
        },
    };
    let out_of_range =
        |refusals: &mut Refusals, text: String| refusals.push(error::SETTING_OUT_OF_RANGE, text);
    if limits.default_max_tokens == Some(0) {
        out_of_range(
            refusals,
            "limits.default_max_tokens must be >= 1 (0 would be injected verbatim and rejected upstream)"
                .into(),
        );
    }
    let b = resolve_budgets(limits.reasoning_effort_budgets.unwrap_or_default());
    if b.contains(&0) {
        out_of_range(
            refusals,
            format!(
                "limits.reasoning_effort_budgets entries must be > 0 (got {}/{}/{}/{})",
                b[0], b[1], b[2], b[3]
            ),
        );
    }
    if !(b[0] <= b[1] && b[1] <= b[2] && b[2] <= b[3]) {
        out_of_range(
            refusals,
            format!(
                "limits.reasoning_effort_budgets must be ascending (minimal <= low <= medium <= high); \
                 got {}/{}/{}/{}",
                b[0], b[1], b[2], b[3]
            ),
        );
    }
    limits
}

/// The effort → thinking-budget table with the defaults filled in (minimal, low, medium, high).
pub(crate) fn resolve_budgets(budgets: Budgets) -> [u32; 4] {
    let [minimal, low, medium, high] = DEFAULT_REASONING_BUDGETS;
    [
        budgets.minimal.unwrap_or(minimal),
        budgets.low.unwrap_or(low),
        budgets.medium.unwrap_or(medium),
        budgets.high.unwrap_or(high),
    ]
}

/// The model a member names: a bare name, or an object's `name` (the one member shape core's upgrade
/// writes, [`MEMBER_NAME_KEY`]) and else its 1.5.5 `model` ([`POOL_MEMBER_MODEL_KEY`]), read in
/// the order core's own group readers read them.
pub(crate) fn member_model(member: &Value) -> Option<&str> {
    match member {
        Value::String(name) => Some(name),
        Value::Object(fields) => fields
            .get(MEMBER_NAME_KEY)
            .or_else(|| fields.get(POOL_MEMBER_MODEL_KEY))
            .and_then(Value::as_str),
        _ => None,
    }
}

fn judge_pools(
    raw: &Map<String, Value>,
    models: &BTreeMap<String, Model>,
    refusals: &mut Refusals,
) {
    // A model maps to one lane, so it states one context window across every pool it is a member of.
    let mut context: BTreeMap<&str, u64> = BTreeMap::new();
    for (pool, entry) in raw.iter().filter(|(name, _)| is_pool_key(name)) {
        if models.contains_key(pool.as_str()) {
            refusals.push(
                error::NAME_CONFLICT,
                format!(
                    "pool name '{pool}' conflicts with model name '{pool}'; pools and models must have \
                     distinct names"
                ),
            );
        }
        if let Some(prefix) = reserved_route_prefix(pool) {
            refusals.push(
                error::NAME_RESERVED_ROUTE,
                format!(
                    "pool name '{pool}' is reserved: '{prefix}' is a built-in management prefix (the auth \
                     middleware routes /{prefix} and /{prefix}/* to the operator admin surface), so a pool \
                     reachable via that path is unreachable to clients and bypasses per-pool governance; \
                     rename it"
                ),
            );
        }
        if !entry.is_object() {
            refusals.push(
                error::POOL_MEMBERS_INVALID,
                format!("pool '{pool}' must be a map with `members`"),
            );
            continue;
        }
        let members = match entry.get("members") {
            Some(Value::Array(members)) => members.as_slice(),
            None | Some(Value::Null) => &[],
            Some(_) => {
                refusals.push(
                    error::POOL_MEMBERS_INVALID,
                    format!("pool '{pool}' `members` must be a list of models"),
                );
                continue;
            }
        };
        if members.is_empty() {
            refusals.push(
                error::POOL_MEMBERS_INVALID,
                format!(
                    "pool '{pool}' has no members; a pool with an empty member list is un-routable. Add \
                     at least one member, or remove the pool"
                ),
            );
        }
        for (at, member) in members.iter().enumerate() {
            let Some(model) = member_model(member) else {
                refusals.push(
                    error::POOL_MEMBERS_INVALID,
                    format!("pool '{pool}' member {at} names no model"),
                );
                continue;
            };
            if !models.contains_key(model) {
                refusals.push(
                    error::POOL_MEMBERS_INVALID,
                    format!("pool '{pool}' references unknown model '{model}'"),
                );
            }
            if member
                .get("reasoning")
                .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(_)))
            {
                refusals.push(
                    error::POOL_MEMBERS_INVALID,
                    format!("pool '{pool}' member '{model}' reasoning must be a boolean"),
                );
            }
            match member.get("context_max") {
                None | Some(Value::Null) => {}
                Some(value) => match value.as_u64() {
                    Some(window) => match context.get(model) {
                        Some(&stated) if stated != window => refusals.push(
                            error::MODEL_INVALID,
                            format!(
                                "model '{model}' has conflicting context_max across pools ({stated} vs \
                                 {window}); a model maps to one lane and must declare a single \
                                 context_max"
                            ),
                        ),
                        _ => {
                            context.insert(model, window);
                        }
                    },
                    None => refusals.push(
                        error::POOL_MEMBERS_INVALID,
                        format!(
                            "pool '{pool}' member '{model}' context_max must be a whole number of tokens"
                        ),
                    ),
                },
            }
        }
    }
}
