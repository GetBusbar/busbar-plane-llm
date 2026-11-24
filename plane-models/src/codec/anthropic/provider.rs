use crate::codec::ir::provider::*;

/// Anthropic Messages API, `anthropic-version: 2023-06-01`. Docs: <https://docs.anthropic.com/en/api/versioning>
/// (`anthropic-version`), <https://docs.anthropic.com/en/api/beta-headers> (`anthropic-beta`,
/// comma-separated), <https://docs.anthropic.com/en/api/messages>.
const OPTIONS: &[WireOption] = &[
    header(
        "anthropic-version",
        Check::OneOf(&["2023-06-01", "2023-01-01"]),
    ),
    header("anthropic-beta", Check::TokenList),
];

pub(super) const PROVIDER: Dialect = Dialect {
    name: super::VENDOR_NAME,
    options: OPTIONS,
    presentation: Presentation::Header {
        key_header: Some("x-api-key"),
        own_header: Some("x-api-key"),
        passthrough_header: None,
        families: &[("sk-ant-api", "x-api-key", true), ("sk-ant-oat", "", false)],
    },
    budget_status: 400,
    auth_status: None,
    budget_kind: Some(crate::codec::protocol::KIND_INVALID_REQUEST),
    cache_lifetimes: false,
    image_array: None,
    fixed_target: false,
    governed_headers: &["authorization", "x-api-key"],
    governed_query: &[],
    governed_response_headers: &["anthropic-organization-id"],
};
