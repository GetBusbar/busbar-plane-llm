//! The six dialects' egress facts: whether a dialect's request target takes added query parameters,
//! and the request and response head fields and query parameters busbar governs for each.

/// The upstream answer head fields describing the operator's own account or connection, in every
/// dialect: the cookies a far end (or its CDN) sets for busbar's connection.
const ACCOUNT_RESPONSE_HEADERS: &[&str] = &["set-cookie", "set-cookie2"];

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

use crate::codec::ir::provider::Dialect;
pub(crate) use crate::codec::registry::PROVIDERS as DIALECTS;

/// The row for one dialect, by name.
#[must_use]
pub fn dialect(name: &str) -> Option<&'static Dialect> {
    crate::codec::decl_of(name).map(|d| d.provider)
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
