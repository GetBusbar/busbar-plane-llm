use crate::codec::ir::provider::*;

pub(super) const PROVIDER: Dialect = Dialect {
    name: super::VENDOR_NAME,
    options: TENANT_OPTIONS,
    presentation: BEARER,
    budget_status: 429,
    auth_status: None,
    budget_kind: None,
    cache_lifetimes: true,
    image_array: None,
    fixed_target: false,
    governed_headers: TENANT_GOVERNED,
    governed_query: &[],
    governed_response_headers: TENANT_GOVERNED_RESPONSE,
};
