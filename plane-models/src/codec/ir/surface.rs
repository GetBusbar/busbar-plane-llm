//! Route and admission declarations shared by the plane and its dialects.

use super::route_record::Admission;
use busbar_plugin_abi::plane;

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
    pub(crate) const ADHOC: u32 = 16;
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
    pub const BEDROCK_INVOKE_STREAM: u32 = 30;
    /// Bedrock CountTokens (`/model/{model}/count-tokens`).
    pub const BEDROCK_COUNT_TOKENS: u32 = 31;
}

/// One entry-span rule core reads before a route's own span (D_HEAD_SPAN): the head field, the first
/// bytes its value must start with, the span it opens (`None`: none) and the routes on which it keeps
/// the route's own span instead.
pub(crate) type HeadRule = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    &'static [u32],
);

/// The recovery poll route's path pattern: core delivers `request` here with RQ_RECOVERY and the work
/// reference in `PlaneReq.work` (§12.24).
pub(crate) const RECOVERY_PATH: &str = "/_busbar/llm/interactions/{*intent}";

/// The walk kind this plane declares (ARCH D5): a key's pools, walked by core; a key is granted them
/// under `allowed_pools`.
pub(crate) const KIND_POOL: &str = "pool";

/// An ordinary data route: a credential holder's (its class alone, no mask), no flags, no credential
/// header; the model it names is judged against the key's pools in core's walk, and it opens a unit.
pub(crate) const fn data(id: u32, methods: u32, path: &'static str) -> Route {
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
pub(crate) const fn admin(id: u32, path: &'static str) -> Route {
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

pub(crate) const CATALOG: Route = Route {
    flags: plane::ROUTE_CATALOG,
    // Core builds the list of what the key may see among its pools; no money moves.
    admission: Admission::listing(KIND_POOL),
    ..data(id::CATALOG, GET, "/v1/models")
};

pub(crate) const CATALOG_BETA: Route = Route {
    flags: plane::ROUTE_CATALOG,
    // Core builds the list of what the key may see among its pools; no money moves.
    admission: Admission::listing(KIND_POOL),
    ..data(id::CATALOG_BETA, GET, "/v1beta/models")
};

pub(crate) const MODEL: Route = Route {
    // A listing of one name: core answers it with render(RENDER_CATALOG) over the names it shows.
    flags: plane::ROUTE_CATALOG,
    // Core builds the list of what the key may see among its pools; no money moves.
    admission: Admission::listing(KIND_POOL),
    ..data(id::MODEL, GET, "/v1/models/{*rest}")
};

// The plane's admin views of its own block (ARCH D4): core routes them under the instance's admin
// mount and runs its admin chain (ROUTE_ADMIN); no money moves.
pub(crate) const ADMIN_POOLS: Route = admin(id::ADMIN_POOLS, "/pools");

pub(crate) const ADMIN_MODELS: Route = admin(id::ADMIN_MODELS, "/models");
