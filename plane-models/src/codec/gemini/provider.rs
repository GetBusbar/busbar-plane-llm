use crate::codec::ir::provider::*;

/// Gemini API (`generativelanguage.googleapis.com` v1beta) and Vertex AI, through Google's API system
/// parameters.
const OPTIONS: &[WireOption] = &[
    forced_header("X-Goog-User-Project", Check::Token),
    forced_header("X-Goog-Quota-User", Check::Text),
    header("X-Goog-Request-Reason", Check::Text),
    header("X-Server-Timeout", Check::Seconds),
];

pub(super) const PROVIDER: Dialect = Dialect {
    name: super::COUNT_LABEL,
    options: OPTIONS,
    presentation: Presentation::Header {
        key_header: Some("x-goog-api-key"),
        own_header: Some("x-goog-api-key"),
        passthrough_header: Some("x-goog-api-key"),
        families: &[],
    },
    budget_status: 429,
    auth_status: Some(400),
    budget_kind: None,
    cache_lifetimes: false,
    image_array: Some(ImageArray::Predictions),
    fixed_target: false,
    governed_headers: &[
        "authorization",
        "x-goog-api-key",
        "x-goog-user-project",
        "x-goog-fieldmask",
        "x-goog-request-params",
        "x-goog-api-format-version",
        "x-goog-quota-user",
    ],
    governed_query: &[
        "key",
        "api_key",
        "access_token",
        "oauth_token",
        "fields",
        "alt",
        "callback",
        "prettyprint",
        "quotauser",
        "userproject",
        "uploadtype",
        "upload_protocol",
    ],
    governed_response_headers: &[],
};
