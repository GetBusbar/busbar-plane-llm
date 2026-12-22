use crate::codec::ir::provider::*;

/// Cohere v2 Chat. Docs: <https://docs.cohere.com/reference/chat> (`X-Client-Name`). `authorization`
const OPTIONS: &[WireOption] = &[header("X-Client-Name", Check::Text)];

pub(super) const PROVIDER: Dialect = Dialect {
    name: super::VENDOR_NAME,
    options: OPTIONS,
    presentation: BEARER,
    budget_status: 402,
    auth_status: None,
    budget_kind: None,
    cache_lifetimes: false,
    image_array: None,
    fixed_target: false,
    governed_headers: &["authorization"],
    governed_query: &[],
    // The quota of the deployment's own key: no caller's business.
    governed_response_headers: &[
        "x-endpoint-monthly-call-limit",
        "x-trial-endpoint-call-limit",
        "x-trial-endpoint-call-remaining",
    ],
};
