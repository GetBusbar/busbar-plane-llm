// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

use crate::codec::ir::provider::*;

/// Amazon Bedrock runtime: the `InvokeModel` / `InvokeModelWithResponseStream` request headers, which
/// reach a model served over the invoke envelope (Converse takes the same settings in its body:
/// `guardrailConfig`, `performanceConfig`, `serviceTier`).
const OPTIONS: &[WireOption] = &[
    invoke_header(
        "X-Amzn-Bedrock-Trace",
        Check::OneOf(&["ENABLED", "DISABLED", "ENABLED_FULL"]),
    ),
    invoke_header("X-Amzn-Bedrock-GuardrailIdentifier", Check::Text),
    invoke_header("X-Amzn-Bedrock-GuardrailVersion", Check::Token),
    invoke_header(
        "X-Amzn-Bedrock-PerformanceConfig-Latency",
        Check::OneOf(&["standard", "optimized"]),
    ),
    invoke_header(
        "X-Amzn-Bedrock-Service-Tier",
        Check::OneOf(&["priority", "default", "flex"]),
    ),
];
/// Bedrock's request signature: service `bedrock`, the region read from the label after the runtime
/// service label of the upstream host, else `us-east-1`.
const SIGN: Presentation = Presentation::Sign {
    service: "bedrock",
    region_after: &[
        "bedrock-runtime",
        "bedrock-runtime-fips",
        "bedrock",
        "bedrock-fips",
    ],
    region_default: "us-east-1",
};

pub(super) const PROVIDER: Dialect = Dialect {
    name: super::VENDOR_NAME,
    options: OPTIONS,
    presentation: SIGN,
    budget_status: 400,
    auth_status: Some(403),
    budget_kind: None,
    cache_lifetimes: false,
    image_array: Some(ImageArray::Images),
    fixed_target: true,
    governed_headers: &[
        "authorization",
        "x-amz-date",
        "x-amz-content-sha256",
        "x-amz-security-token",
    ],
    governed_query: &[],
    governed_response_headers: &[],
};
