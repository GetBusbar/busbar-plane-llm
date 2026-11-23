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
use busbar_plugin_abi::plane::{self, tag, DaFamilyRec, RouteCallerRec, RouteRec, UsageClassRec};
use busbar_plugin_abi::plugin::Describe;
use busbar_plugin_abi::records::{tag as rec, Pod, Reply, Writer};

use crate::codec::ir::open_class::OPEN_CLASSES;
use crate::dialect::DIALECTS;
use crate::observations::profiles::CLASSES as TIER_CLASSES;
use crate::route_record::{self, Admission};

/// The error numbers this plane's failures and log lines may carry (D_ERRORS): strictly ascending, the
/// live rows of `docs/diagnostics.json` (a test holds the two equal). Core renders
/// `BUSBAR-busbar-plane-models-NNNN`; the texts live in the docs file, never in the binary.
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
/// class it admits (D_ROUTE_CALLER: a credential holder or a signed sender; which auth instances verify
/// it is core configuration), the older auth mask (0 on every route a class alone describes: the loader
/// gives such a route the mask its class stands for; only the webhook receiver still states one, until
/// core serves a signed sender through the route's bound instances), the path pattern and, when its
/// protocol presents the sender's credential in a header core's chain does not read by default, that
/// header (D_ROUTE_CRED_HEADER, until core binds the carrier by config).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Route {
    pub id: u32,
    pub methods: u32,
    pub flags: u32,
    pub caller: u32,
    pub auth: u32,
    pub path: &'static str,
    pub cred_header: Option<&'static str>,
    /// The entry span core opens around an arrival on this route (D_ROUTE_SPAN), when the plane states one.
    pub span: Option<&'static str>,
    /// The route's record: scope and money (`route_record`).
    pub admission: Admission,
    /// The money units the route may charge (D_ROUTE_CHARGES, DESIGN-REFINE MONEY-DECLARED-UNITS).
    /// `None` states no item: a route that opens a unit charges every class this plane declares (its
    /// tokens, its open and tier classes and the request fee), so no paid route charges less than it did.
    /// `Some(&[])` only where the far end bills nothing for the answer (a token count): a counted unit,
    /// which core admits by grant, limits and audit, never prices and never refuses for a budget.
    pub charges: Option<&'static [&'static str]>,
    /// The route asks core to render every refusal on it through `render(RENDER_REFUSAL)`
    /// (D_REFUSAL_ENVELOPE), those decided before the plane is called included: set where the route's
    /// dialect documents its own status for an unverified caller and core's verdict must wear it
    /// (Bedrock: 403 with `x-amzn-errortype`). Elsewhere core's neutral envelope answers.
    pub refusal_envelope: bool,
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
    /// Bedrock InvokeModel (`/model/{model}/invoke`).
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
    pub(super) const ADHOC: u32 = 16;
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
    /// The admin view of the plane's pools (ROUTE_ADMIN `GET /pools`).
    pub const ADMIN_POOLS: u32 = 25;
    /// The admin view of the plane's models (ROUTE_ADMIN `GET /models`).
    pub const ADMIN_MODELS: u32 = 26;
    /// Anthropic token count (`POST /v1/messages/count_tokens`).
    pub const COUNT_TOKENS: u32 = 27;
    /// Bedrock Converse (`/model/{model}/converse`).
    pub const BEDROCK_CONVERSE: u32 = 28;
    /// Bedrock ConverseStream (`/model/{model}/converse-stream`).
    pub const BEDROCK_CONVERSE_STREAM: u32 = 29;
    /// Bedrock InvokeModelWithResponseStream (`/model/{model}/invoke-with-response-stream`).
    pub(super) const BEDROCK_INVOKE_STREAM: u32 = 30;
    /// Bedrock CountTokens (`/model/{model}/count-tokens`).
    pub(super) const BEDROCK_COUNT_TOKENS: u32 = 31;
}

/// The label facts this plane declares (D_FACT_KEY, FK_LABEL) and states in each request answer: the
/// dialect the caller spoke and the operation it asked for. Core copies them, opaque, into the
/// attributes of its `forward` span.
pub(crate) const LABEL_FACTS: &[(u32, &str)] = &[(FACT_INGRESS, "ingress"), (FACT_OP, "op")];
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

/// One entry-span rule core reads before a route's own span (D_HEAD_SPAN): the head field, the first
/// bytes its value must start with, the span it opens (`None`: none) and the routes on which it keeps
/// the route's own span instead.
pub(crate) type HeadRule = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    &'static [u32],
);

/// The head rung of the dialect ladder (`arrive::detect`; 1.5.5 proto/detect.rs), in its order, as the
/// entry-span rules core reads first (docs/observability.md: the entry is chosen by head fields first,
/// then the path): a SigV4 `authorization` reads as Bedrock, which opens a span only on the two
/// Converse routes (their own); `anthropic-version`, `anthropic-beta` and `x-api-key` read as
/// Anthropic, which opens none; `x-goog-api-key` reads as Gemini, `gemini_ingress`.
pub(crate) const HEAD_SPANS: &[HeadRule] = &[
    (
        "authorization",
        Some("AWS4-HMAC-SHA256"),
        None,
        &[id::BEDROCK_CONVERSE, id::BEDROCK_CONVERSE_STREAM],
    ),
    ("anthropic-version", None, None, &[]),
    ("anthropic-beta", None, None, &[]),
    ("x-goog-api-key", None, Some("gemini_ingress"), &[]),
    ("x-api-key", None, None, &[]),
];

/// Whether an arrival on `route` is read through the dialect ladder, so its head fields choose its
/// entry span: every dialect arrival but the two convenience surfaces, which are read ahead of the
/// ladder by their path (`arrive::arrive`), and none of the routes `Llm::request_in` answers itself.
pub(crate) fn read_by_ladder(route: u32) -> bool {
    !matches!(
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
    Route {
        span: Some("gemini_ingress"),
        ..data(id::GEMINI_BETA, POST, "/v1beta/models/{*rest}")
    },
    Route {
        span: Some("gemini_ingress"),
        ..data(id::GEMINI_STABLE, POST, "/v1/models/{*rest}")
    },
    // Bedrock's runtime operations, each declared explicitly (core's router refuses a `/model/{*rest}`
    // catch-all beside any `/model/{model}/<op>` path). A Bedrock caller signs each request with SigV4 in
    // `authorization`: not a Standard Webhooks signature, so AUTH_PRINCIPAL with the credential header
    // stated (§12.11 route credential header). The two operations the documented spans name carry them.
    // Each states its refusal envelope: a caller core refuses unverified (no, bad or tampered signature)
    // hears Bedrock's documented 403 and `x-amzn-errortype` (`refusal::status_for`), not core's 401.
    Route {
        cred_header: Some("authorization"),
        refusal_envelope: true,
        ..data(id::BEDROCK, POST, "/model/{model}/invoke")
    },
    Route {
        cred_header: Some("authorization"),
        refusal_envelope: true,
        ..data(
            id::BEDROCK_INVOKE_STREAM,
            POST,
            "/model/{model}/invoke-with-response-stream",
        )
    },
    Route {
        // Bedrock does not bill a token count: the unit counts the request and seals its audit record,
        // and nothing is priced (as Anthropic's count).
        cred_header: Some("authorization"),
        charges: Some(&[]),
        refusal_envelope: true,
        ..data(
            id::BEDROCK_COUNT_TOKENS,
            POST,
            "/model/{model}/count-tokens",
        )
    },
    Route {
        cred_header: Some("authorization"),
        refusal_envelope: true,
        span: Some("bedrock_converse"),
        ..data(id::BEDROCK_CONVERSE, POST, "/model/{model}/converse")
    },
    Route {
        cred_header: Some("authorization"),
        refusal_envelope: true,
        span: Some("bedrock_converse_stream"),
        ..data(
            id::BEDROCK_CONVERSE_STREAM,
            POST,
            "/model/{model}/converse-stream",
        )
    },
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
        // The one route that still states a mask: in phase 1 the loader reads a bare CALLER_SIGNED as a
        // principal, and core verifies a signed sender itself only under this mask, so dropping it waits
        // for core to serve the signed class through the route's bound auth instances.
        auth: plane::AUTH_SIGNED_INGRESS,
        // The sender's signature admits it; no key is judged and no unit is opened here (the
        // turn it reports was billed when it was accepted).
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
    Route {
        span: Some("named"),
        ..data(id::NAMED, POST, "/{name}/v1/messages")
    },
    Route {
        span: Some("adhoc"),
        ..data(id::ADHOC, POST, "/{name}/{model}/v1/messages")
    },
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
    // The plane's admin views of its own block (ARCH D4): core routes them under the instance's admin
    // mount and runs its admin chain (ROUTE_ADMIN); no money moves.
    admin(id::ADMIN_POOLS, "/pools"),
    admin(id::ADMIN_MODELS, "/models"),
    Route {
        // Beside Messages, for the same callers and with the same admission (owner ruling, 19 Nov): its
        // body's model is walked and judged under the key's pools exactly as chat's, and the unit it opens
        // counts it against the request limits and seals its audit record. Anthropic does not bill a
        // count: the route charges no money unit, so core never prices it nor refuses it for a budget.
        charges: Some(&[]),
        ..data(id::COUNT_TOKENS, POST, "/v1/messages/count_tokens")
    },
];

/// The walk kind this plane declares (ARCH D5): a key's pools, walked by core; a key is granted them
/// under `allowed_pools`.
pub(crate) const KIND_POOL: &str = "pool";

/// An ordinary data route: a credential holder's (its class alone, no mask), no flags, no credential
/// header; the model it names is judged against the key's pools in core's walk, and it opens a unit.
const fn data(id: u32, methods: u32, path: &'static str) -> Route {
    Route {
        id,
        methods,
        flags: 0,
        caller: plane::CALLER_HOLDER,
        auth: 0,
        path,
        cred_header: None,
        span: None,
        admission: Admission::walk(KIND_POOL),
        charges: None,
        refusal_envelope: false,
    }
}

/// An admin view: a GET under the instance's admin mount, a credential holder's (its class alone, no
/// mask: core runs its admin chain because of ROUTE_ADMIN), judged against nothing and moving no money.
const fn admin(id: u32, path: &'static str) -> Route {
    Route {
        id,
        methods: GET,
        flags: plane::ROUTE_ADMIN,
        caller: plane::CALLER_HOLDER,
        auth: 0,
        path,
        cred_header: None,
        span: None,
        admission: Admission::free(),
        charges: None,
        refusal_envelope: false,
    }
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

/// How one dialect's upstream expects a credential, in core vocabulary only (IF §12.18).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presentation {
    /// `PRESENT_HEADER`: the operator's key in a header, with its families. All-empty = bearer.
    Header {
        /// DA_KEY_HEADER: the header the operator's key travels in (`None` = `Authorization: Bearer`).
        key_header: Option<&'static str>,
        /// DA_OWN_HEADER: the header for the operator's own key when it differs.
        own_header: Option<&'static str>,
        /// DA_PASSTHROUGH_HEADER: a passthrough caller's credential (`None` = bearer).
        passthrough_header: Option<&'static str>,
        /// DA_FAMILY: `(key prefix, header, trim_start)`; an empty header is a bearer.
        families: &'static [(&'static str, &'static str, bool)],
    },
    /// `PRESENT_SIGN` (`request-signature`): the signing service, the DNS labels of the upstream host
    /// after which the region label sits, and the region when none does.
    Sign {
        /// DA_SIGN_SERVICE.
        service: &'static str,
        /// DA_REGION_AFTER.
        region_after: &'static [&'static str],
        /// DA_REGION_DEFAULT.
        region_default: &'static str,
    },
}

/// One D_DIALECT_AUTH row: the dialect word and how its upstream expects a credential.
pub(crate) const DIALECT_AUTH: &[(&str, Presentation)] = &[
    (
        "anthropic",
        Presentation::Header {
            key_header: Some("x-api-key"),
            own_header: Some("x-api-key"),
            passthrough_header: None,
            families: &[("sk-ant-api", "x-api-key", true), ("sk-ant-oat", "", false)],
        },
    ),
    ("openai", BEARER),
    (
        "gemini",
        Presentation::Header {
            key_header: Some("x-goog-api-key"),
            own_header: Some("x-goog-api-key"),
            passthrough_header: Some("x-goog-api-key"),
            families: &[],
        },
    ),
    ("bedrock", BEDROCK_SIGN),
    ("responses", BEARER),
    ("cohere", BEARER),
    // A model served over Bedrock's InvokeModel envelope (`models.<m>.protocol: bedrock-invoke`) is signed
    // exactly as Converse is.
    (crate::exchange::invoke::PROTOCOL, BEDROCK_SIGN),
];

/// Bedrock's request signature: service `bedrock`, the region read from the label after the runtime
/// service label of the upstream host, else `us-east-1`.
const BEDROCK_SIGN: Presentation = Presentation::Sign {
    service: "bedrock",
    region_after: &[
        "bedrock-runtime",
        "bedrock-runtime-fips",
        "bedrock",
        "bedrock-fips",
    ],
    region_default: "us-east-1",
};

/// The dialect words this image encodes (D_DIALECT): the six codec dialects and the InvokeModel envelope,
/// which carries the anthropic dialect.
pub(crate) fn dialect_words() -> impl Iterator<Item = &'static str> {
    DIALECTS
        .iter()
        .map(|d| d.name)
        .chain(std::iter::once(crate::exchange::invoke::PROTOCOL))
}

/// The bearer presentation: a header row naming nothing.
const BEARER: Presentation = Presentation::Header {
    key_header: None,
    own_header: None,
    passthrough_header: None,
    families: &[],
};

/// The class of the flat per-request fee: reported as 1 exactly where the fee is billed.
pub(crate) const FEE_CLASS: &str = "per_request";

/// The four token classes every dialect reports, in the order the ledger knows them.
pub(crate) const TOKEN_CLASSES: [&str; 4] = ["input", "output", "cache_read", "cache_write"];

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

/// The provider keys this plane owns in a resolved `providers:` entry, as a JSON Schema (1.5.5's
/// `PROVIDER_KEYS` minus `protocol`, which is core's, plus `path` and `path_base`, which 1.5.5 judged in
/// core: how a dialect composes its request path is this plane's, and core composes none (DESIGN-REFINE
/// PROVIDERS flag 8). Each begins with `/`, 1.5.5's rule: it is appended to the destination verbatim, so
/// one that does not would fuse into the host. `path` is the full static request path (the model and the
/// stream intent do not change it); `path_base` replaces the dialect's version prefix and keeps the model
/// in the path. No key is required: `error_map` is optional and an
/// entry without one maps no provider code (docs/providers.md and docs/configuration.md: "no", default
/// `{}`; 1.5.5's catalog read defaulted it the same way). A `model_capabilities` row denies unknown keys.
/// [`provider_schema`] adds the dialects' static options to it.
pub(crate) const PROVIDER_KEYS_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "path": {"type": "string", "pattern": "^/"},
    "path_base": {"type": "string", "pattern": "^/"},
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

/// THE METRIC WORDS THIS PLANE OWNS ON CORE'S SERIES (D287, one `D_METRIC_LABEL` item each): the label
/// key core publishes a member set under (`pool`) and one member under (`model`), the name of this plane's
/// producer drive in core's timing series, and the help text of every family whose help spells those
/// words. Each `(slot, word)` is a slot `busbar_contract::plane::metric_labels` names and the word the
/// 1.5.5 exposition carries there, byte for byte (core's catalogue spelled them until this plane did).
pub(crate) const METRIC_LABELS: &[(&str, &str)] = &[
    (metric_labels::MEMBER_SET_LABEL, "pool"),
    (metric_labels::MEMBER_LABEL, "model"),
    (metric_labels::PRODUCER_DRIVE, "LlmProducerDrive"),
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

/// Write everything the plane declares. A row that does not fit makes the whole answer FAILED F_LIMIT
/// (the SDK's rule), never a short one.
pub(crate) fn describe(d: &mut Describe<'_>) {
    d.formats(busbar_plugin_abi::records::FormatsRec {
        settings: 5,
        settings_oldest: 0,
        data: 0,
        data_oldest: 0,
        flags: busbar_plugin_abi::records::FMT_CHECK_SETTLES,
        _r: 0,
    });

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
    d.upstream_path(MEMBER_PATH);
    d.item_text(tag::D_GROUP_PATH, GROUP_PATH);
    for &section in REQUIRED_SECTIONS {
        d.item_text(tag::D_REQUIRES_SECTION, section);
    }
    for &(from, class) in LEGACY_CLASSES {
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
    for route in ROUTES {
        let rec = RouteRec {
            route: route.id,
            methods: route.methods,
            flags: route.flags,
            auth: route.auth,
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
        if let Some(header) = route.cred_header {
            let rec = plane::RouteHeaderRec {
                route: route.id,
                _r: 0,
            };
            d.item(tag::D_ROUTE_CRED_HEADER, &body_of(&rec, header.as_bytes()));
        }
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
        d.item_text(tag::D_DIALECT, dialect);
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
    d.item_text(tag::D_ADMIN_OPENAPI, ADMIN_OPENAPI);
    for &(dialect, presentation) in DIALECT_AUTH {
        // A row that does not fit sets the Describe's own full flag; nothing to do here.
        d.item_nested(tag::D_DIALECT_AUTH, |w| {
            w.put_text(rec::TEXT, dialect)?;
            match presentation {
                Presentation::Header {
                    key_header,
                    own_header,
                    passthrough_header,
                    families,
                } => {
                    w.put_text(rec::TEXT, "header")?;
                    if let Some(h) = key_header {
                        w.put_text(tag::DA_KEY_HEADER, h)?;
                    }
                    if let Some(h) = own_header {
                        w.put_text(tag::DA_OWN_HEADER, h)?;
                    }
                    if let Some(h) = passthrough_header {
                        w.put_text(tag::DA_PASSTHROUGH_HEADER, h)?;
                    }
                    for &(prefix, header, trim) in families {
                        let head = DaFamilyRec {
                            trim_start: u32::from(trim),
                            _r: 0,
                        };
                        // DaFamilyRec, then the nested TEXT prefix and TEXT header (empty = bearer).
                        let mut tail = Reply::new();
                        tail.put_text(rec::TEXT, prefix)?;
                        tail.put_text(rec::TEXT, header)?;
                        w.put_pod_tail(tag::DA_FAMILY, &head, tail.as_bytes())?;
                    }
                    Ok(())
                }
                Presentation::Sign {
                    service,
                    region_after,
                    region_default,
                } => {
                    w.put_text(rec::TEXT, "request-signature")?;
                    w.put_text(tag::DA_SIGN_SERVICE, service)?;
                    for label in region_after {
                        w.put_text(tag::DA_REGION_AFTER, label)?;
                    }
                    w.put_text(tag::DA_REGION_DEFAULT, region_default)
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "tests/describe_tests.rs"]
mod tests;
