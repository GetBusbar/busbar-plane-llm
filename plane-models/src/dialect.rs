//! The six dialects' egress facts: whether a dialect's request target takes added query parameters,
//! and the request and response head fields and query parameters busbar governs for each.

/// One dialect's egress facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dialect {
    /// The dialect's registry name, the same string the codec crate answers to.
    pub name: &'static str,
    /// The dialect's request target is exactly the target the plane writes: its far end reads no
    /// query parameter beyond the path (Bedrock's runtime API), so neither a caller's query nor a
    /// provider's query option is added to it.
    pub fixed_target: bool,
    /// The request headers busbar governs for this dialect (lower-case): its credential headers and
    /// tenant selectors (the forced options of `crate::options::catalogue`). A same-dialect route
    /// forwards every other client header unchanged; these never pass, as busbar's upstream credential
    /// and configuration replace them.
    pub governed_headers: &'static [&'static str],
    /// The request URL query parameters busbar GOVERNS for this dialect: its credential parameters.
    /// A same-dialect route forwards every other caller parameter unchanged; these never pass.
    pub governed_query: &'static [&'static str],
    /// The response headers busbar governs for this dialect (lower-case): what the far end derives
    /// from busbar's own credential and tenant (the operator's organization or project id). A
    /// same-dialect answer relays every other upstream header; these never reach the caller.
    pub governed_response_headers: &'static [&'static str],
}

/// The upstream answer head fields describing the operator's own account or connection, in every
/// dialect: the cookies a far end (or its CDN) sets for busbar's connection.
pub const ACCOUNT_RESPONSE_HEADERS: &[&str] = &["set-cookie", "set-cookie2"];

/// The upstream answer head field families reporting the operator's account-wide rate-limit state
/// (`x-ratelimit-remaining-tokens`, `anthropic-ratelimit-requests-limit`, ...), in every dialect: one
/// tenant must not read the operator's (or another's) quota.
pub(crate) const ACCOUNT_RESPONSE_PREFIXES: &[&str] = &["x-ratelimit-", "anthropic-ratelimit-"];

/// Whether the answer head field `name` (compared without case) is the operator's account state
/// ([`ACCOUNT_RESPONSE_HEADERS`], [`ACCOUNT_RESPONSE_PREFIXES`]), never relayed to a caller.
#[must_use]
pub fn account_scoped_response(name: &str) -> bool {
    ACCOUNT_RESPONSE_HEADERS
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h))
        || ACCOUNT_RESPONSE_PREFIXES.iter().any(|p| {
            name.len() >= p.len() && name.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
        })
}

/// What the two dialects of one vendor govern on an answer: the operator's tenant ids it echoes.
const OPENAI_GOVERNED_RESPONSE: &[&str] = &["openai-organization", "openai-project"];

/// What the two dialects of one vendor govern: its credential headers (a bearer, and the key header a
/// re-hosted deployment reads) and two tenant selectors, which only the provider's forced options
/// (`crate::options::OPENAI`) set.
const OPENAI_GOVERNED: &[&str] = &[
    "authorization",
    "api-key",
    "openai-organization",
    "openai-project",
];

/// The table, one row per dialect, in the order the codec crate declares them.
pub const DIALECTS: &[Dialect] = &[
    Dialect {
        name: "anthropic",
        fixed_target: false,
        governed_headers: &["authorization", "x-api-key"],
        governed_query: &[],
        governed_response_headers: &["anthropic-organization-id"],
    },
    Dialect {
        name: "openai",
        fixed_target: false,
        governed_headers: OPENAI_GOVERNED,
        governed_query: &[],
        governed_response_headers: OPENAI_GOVERNED_RESPONSE,
    },
    Dialect {
        name: "gemini",
        fixed_target: false,
        governed_headers: &["authorization", "x-goog-api-key", "x-goog-user-project"],
        governed_query: &["key"],
        governed_response_headers: &[],
    },
    Dialect {
        name: "bedrock",
        fixed_target: true,
        governed_headers: &[
            "authorization",
            "x-amz-date",
            "x-amz-content-sha256",
            "x-amz-security-token",
        ],
        governed_query: &[],
        governed_response_headers: &[],
    },
    Dialect {
        name: "responses",
        fixed_target: false,
        governed_headers: OPENAI_GOVERNED,
        governed_query: &[],
        governed_response_headers: OPENAI_GOVERNED_RESPONSE,
    },
    Dialect {
        name: "cohere",
        fixed_target: false,
        governed_headers: &["authorization"],
        governed_query: &[],
        governed_response_headers: &[],
    },
];

/// The row for one dialect, by name.
#[must_use]
pub fn dialect(name: &str) -> Option<&'static Dialect> {
    DIALECTS.iter().find(|d| d.name == name)
}

/// The request head fields no far end is handed, whatever the dialect: hop-by-hop fields (the connection's,
/// not the message's) and every credential carrier. Core strips them too; the plane never writes them.
pub(crate) const NEVER_FORWARDED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "authorization",
    "proxy-authorization",
    "proxy-authenticate",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
    "x-amz-security-token",
];
