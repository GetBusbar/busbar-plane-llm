// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! WHAT THE PLANE DECLARES (IF §8.6 describe, MIN-3): its root config term and the legacy roots it adopts,
//! its routes and the caller class each admits, the billable classes it may report, the provider keys it
//! owns, and the error numbers its failures may carry. Every row is data in core's vocabulary. Which
//! auth instances judge a route, and how an upstream is presented a credential, are core configuration
//! (`<term>.routes.<id>.auth_instances`, the providers library's `auth`), never a plane row; the
//! provider hosts are core's (no destination walk here).
//!
//! The tables are plain data so a test reads them without a host; [`describe`] writes them through the
//! SDK's `Describe`, the one writer.

use busbar_plugin_abi::plane::{self, tag, RouteCallerRec, RouteRec, UsageClassRec};
use busbar_plugin_abi::plugin::Describe;
use busbar_plugin_abi::records::{Pod, Writer};

use crate::codec::ir::open_class::OPEN_CLASSES;
use crate::dialect::DIALECTS;
use crate::observations::profiles::CLASSES as TIER_CLASSES;
use crate::route_record::{self, Admission};

/// The error numbers this plane's failures and log lines may carry (D_ERRORS): strictly ascending, the
/// live rows of `docs/diagnostics.json` (a test holds the two equal). Core renders
/// `BUSBAR-busbar-plane-llm-NNNN`; the texts live in the docs file, never in the binary.
pub const ERRORS: &[u16] = &[
    3102, 3103, 3104, 3105, 3117, 5001, 5002, 5003, 5004, 5010, 5011, 5012, 5013, 5014, 5015, 5016,
    5017, 5018, 5025, 5027, 5028, 5030, 5031, 7078, 7079, 7080, 7081, 7082, 7083, 7084, 7085, 7086,
    7088, 9004, 9005, 9006,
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

/// `RouteRec.methods` bits (the transport method encoding, IF §8.6 / §12.26).
pub(crate) const GET: u32 = 1;
pub(crate) const POST: u32 = 4;
pub(crate) const DELETE: u32 = 32;

/// One route the plane serves: its id (`PlaneReq.route`), the methods, the `ROUTE_*` flags, the caller
/// class it admits (D_ROUTE_CALLER: a credential holder, anyone, or a signed sender; which auth
/// instances verify it is core configuration) and the path pattern.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Route {
    pub id: u32,
    pub methods: u32,
    pub flags: u32,
    pub caller: u32,
    pub path: &'static str,
    /// The route's record: scope, money and caller state (`route_record`).
    pub admission: Admission,
}

/// The route ids, one per surface (what `request` switches on).
pub(crate) mod id {
    /// Anthropic Messages.
    pub const MESSAGES: u32 = 1;
    /// OpenAI chat completions.
    pub const CHAT: u32 = 2;
    /// OpenAI Responses.
    pub const RESPONSES: u32 = 3;
    /// Cohere v2 chat.
    pub const COHERE: u32 = 4;
    /// Gemini beta models (`:generateContent`, `:streamGenerateContent`, `:embedContent`, ...).
    pub const GEMINI_BETA: u32 = 5;
    /// Gemini stable models (`/v1/models/<model>:<action>`).
    pub const GEMINI_STABLE: u32 = 6;
    /// Bedrock Converse and ConverseStream.
    pub const BEDROCK: u32 = 7;
    /// `GET /v1/models`.
    pub const CATALOG: u32 = 8;
    /// `GET /v1beta/models`.
    pub const CATALOG_BETA: u32 = 9;
    /// `GET /v1/models/<model>` (OpenAI model retrieval over the caller-visible names).
    pub const MODEL: u32 = 10;
    /// The OpenAI Responses background-turn webhook receiver.
    pub const WEBHOOK: u32 = 11;
    /// Native Gemini Interactions create.
    pub const INTERACTIONS: u32 = 12;
    /// Native Gemini Interactions get, delete, cancel and stream by stored interaction id.
    pub const INTERACTION: u32 = 13;
    /// Durable-work recovery polls of native Interactions (core delivers them, no client reaches it).
    pub const RECOVERY: u32 = 14;
    /// Anthropic Messages on a named pool or model (`/<pool>/v1/messages`).
    pub const NAMED: u32 = 15;
    /// Anthropic Messages on an ad-hoc provider and model (`/<provider>/<model>/v1/messages`).
    pub const ADHOC: u32 = 16;
    /// OpenAI embeddings.
    pub const EMBEDDINGS: u32 = 17;
    /// OpenAI moderations.
    pub const MODERATIONS: u32 = 18;
    /// OpenAI image generation.
    pub const IMAGES: u32 = 19;
    /// OpenAI audio transcription.
    pub const TRANSCRIPTIONS: u32 = 20;
    /// OpenAI audio translation (transcription into English).
    pub const TRANSLATIONS: u32 = 21;
    /// OpenAI speech synthesis.
    pub const SPEECH: u32 = 22;
    /// Cohere v2 embeddings.
    pub const COHERE_EMBED: u32 = 23;
    /// Cohere v2 rerank.
    pub const COHERE_RERANK: u32 = 24;
}

/// The recovery poll route's path pattern: core delivers `request` here with RQ_RECOVERY and the work
/// reference in `PlaneReq.work` (§12.24).
pub(crate) const RECOVERY_PATH: &str = "/_busbar/llm/interactions/{*intent}";

/// The routes, in id order. Models that are not configured answer a dialect refusal from `request`;
/// the surface itself is always declared (core mounts what describe states, not what config enables).
pub(crate) const ROUTES: &[Route] = &[
    data(id::MESSAGES, POST, "/v1/messages"),
    data(id::CHAT, POST, "/v1/chat/completions"),
    data(id::RESPONSES, POST, "/v1/responses"),
    data(id::COHERE, POST, "/v2/chat"),
    data(id::GEMINI_BETA, POST, "/v1beta/models/{*rest}"),
    data(id::GEMINI_STABLE, POST, "/v1/models/{*rest}"),
    data(id::BEDROCK, POST, "/model/{*rest}"),
    Route {
        flags: plane::ROUTE_CATALOG,
        // Core builds the list of what the key may see among its pools; no money moves.
        admission: Admission::listing(KIND_POOL),
        ..data(id::CATALOG, GET, "/v1/models")
    },
    Route {
        flags: plane::ROUTE_CATALOG,
        // Core builds the list of what the key may see among its pools; no money moves.
        admission: Admission::listing(KIND_POOL),
        ..data(id::CATALOG_BETA, GET, "/v1beta/models")
    },
    Route {
        // A listing of one name: core answers it with render(RENDER_CATALOG) over the names it shows.
        flags: plane::ROUTE_CATALOG,
        // Core builds the list of what the key may see among its pools; no money moves.
        admission: Admission::listing(KIND_POOL),
        ..data(id::MODEL, GET, "/v1/models/{*rest}")
    },
    Route {
        caller: plane::CALLER_SIGNED,
        // A signed sender: served once core config binds the route to the auth instances that verify
        // it; no key is judged and no unit is opened here (the turn it reports was billed when it was
        // accepted).
        admission: Admission::free(),
        ..data(id::WEBHOOK, POST, "/v1/llm/webhooks/openai")
    },
    data(id::INTERACTIONS, POST, "/v1beta/interactions"),
    data(
        id::INTERACTION,
        GET | POST | DELETE,
        "/v1beta/interactions/{*rest}",
    ),
    Route {
        flags: plane::ROUTE_RECOVERY,
        ..data(id::RECOVERY, GET, RECOVERY_PATH)
    },
    data(id::NAMED, POST, "/{pool}/v1/messages"),
    data(id::ADHOC, POST, "/{provider}/{model}/v1/messages"),
    // The one-shot operations of the OpenAI and Cohere dialects. Each names a model in its body
    // (or its multipart form), walks core's pools and opens a unit, exactly as chat does.
    data(id::EMBEDDINGS, POST, "/v1/embeddings"),
    data(id::MODERATIONS, POST, "/v1/moderations"),
    data(id::IMAGES, POST, "/v1/images/generations"),
    data(id::TRANSCRIPTIONS, POST, "/v1/audio/transcriptions"),
    data(id::TRANSLATIONS, POST, "/v1/audio/translations"),
    data(id::SPEECH, POST, "/v1/audio/speech"),
    data(id::COHERE_EMBED, POST, "/v2/embed"),
    data(id::COHERE_RERANK, POST, "/v2/rerank"),
];

/// The scope kind core owns: a key's pools, walked by core.
pub(crate) const KIND_POOL: &str = "pool";

/// An ordinary data route: a credential holder's, no flags; the model it names is judged against the
/// key's pools in core's walk, and it opens a unit.
const fn data(id: u32, methods: u32, path: &'static str) -> Route {
    Route {
        id,
        methods,
        flags: 0,
        caller: plane::CALLER_HOLDER,
        path,
        admission: Admission::walk(KIND_POOL),
    }
}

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

/// Where this plane's member groups sit in its block (D_GROUP_PATH): every pool is a top-level entry of
/// `pools:`. The block's reserved keys (`models`, `limits`, core's own words) carry no group setting.
pub(crate) const GROUP_PATH: &str = "/*";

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

/// The class of the flat per-request fee: reported as 1 exactly where the fee is billed.
pub(crate) const FEE_CLASS: &str = "per_request";

/// The four token classes every dialect reports, in the order the ledger knows them.
pub(crate) const TOKEN_CLASSES: [&str; 4] = ["input", "output", "cache_read", "cache_write"];

/// The unit a class is counted in, by the family the codec files it under: a duration in milliseconds,
/// everything else (tokens included) a count; the class text is the unit word core prices (D3).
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

/// The provider keys this plane owns in a resolved `providers:` entry, as a JSON Schema (1.5.5's
/// `PROVIDER_KEYS` minus `protocol`, which is core's). `error_map` is required on the resolved entry (the
/// shipped catalog supplies it); a `model_capabilities` row denies unknown keys. [`provider_schema`] adds
/// the dialects' static options to it.
pub(crate) const PROVIDER_KEYS_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["error_map"],
  "properties": {
    "error_map": {"type": "object", "additionalProperties": {"type": "string"}},
    "max_output_key": {"enum": ["max_tokens", "max_completion_tokens"]},
    "anthropic_adaptive_thinking": {"type": "boolean"},
    "native_structured_output": {"type": "boolean"},
    "model_capabilities": {"type": "array", "items": {
      "type": "object",
      "additionalProperties": false,
      "required": ["models"],
      "properties": {
        "models": {"type": "array", "items": {"type": "string"}},
        "max_output_key": {"enum": ["max_tokens", "max_completion_tokens"]},
        "anthropic_adaptive_thinking": {"type": "boolean"},
        "native_structured_output": {"type": "boolean"},
        "reasoning_none": {"type": "boolean"},
        "thinking_always_on": {"type": "boolean"},
        "responses_cache_ttl": {"type": "boolean"}
      }
    }}
  }
}"#;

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

/// Write everything the plane declares. A row that does not fit makes the whole answer FAILED F_LIMIT
/// (the SDK's rule), never a short one.
pub(crate) fn describe(d: &mut Describe<'_>) {
    d.schema(INSTANCE_SCHEMA)
        .methods(METHODS)
        .facts(plane::FB_PROBES)
        .errors(ERRORS);
    d.item_text(tag::D_ROOT_TERM, crate::pools::ROOT_TERM);
    for &(from, into) in ADOPTED_ROOTS {
        // A row that does not fit sets the Describe's own full flag; nothing to do here.
        d.item_nested(tag::D_ADOPTS_ROOT, |w| {
            w.put_text(tag::AR_FROM, from)?;
            w.put_text(tag::AR_INTO, into)
        });
    }
    d.item_text(tag::D_GROUP_PATH, GROUP_PATH);
    for &(from, class) in LEGACY_CLASSES {
        d.item_nested(tag::D_LEGACY_CLASS, |w| {
            w.put_text(tag::LG_FROM, from)?;
            w.put_text(tag::LG_CLASS, class)
        });
    }
    d.item(tag::D_SESSION_CEILING_S, &session_ceiling_item());
    for route in ROUTES {
        // The caller class is D_ROUTE_CALLER; the route record's mask is left 0.
        let rec = RouteRec {
            route: route.id,
            methods: route.methods,
            flags: route.flags,
            auth: 0,
        };
        d.item(tag::D_ROUTE, &body_of(&rec, route.path.as_bytes()));
        let caller = RouteCallerRec {
            route: route.id,
            class: route.caller,
        };
        d.item(tag::D_ROUTE_CALLER, caller.as_bytes());
        // The route's record: every route states it, so none can be mounted unadmitted.
        d.item(
            route_record::D_ROUTE_ADMISSION,
            &route.admission.item(route.id),
        );
    }
    for (class, unit) in usage_classes() {
        let rec = UsageClassRec {
            unit,
            _r: 0,
            expected_units: expected_units(class),
        };
        d.item(tag::D_USAGE_CLASS, &body_of(&rec, class.as_bytes()));
    }
    d.item_text(tag::D_PROVIDER_SCHEMA, &provider_schema());
}

#[cfg(test)]
#[path = "tests/describe_tests.rs"]
mod tests;
