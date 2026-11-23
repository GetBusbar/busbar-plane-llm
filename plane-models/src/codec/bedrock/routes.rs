use crate::codec::ir::surface::*;

// Bedrock's runtime operations, each declared explicitly (core's router refuses a `/model/{*rest}`
// catch-all beside any `/model/{model}/<op>` path). A Bedrock caller signs each request with SigV4 in
// `authorization`: not a Standard Webhooks signature, so a credential holder (CALLER_HOLDER) with the header
// stated (§12.11 route credential header). The two operations the documented spans name carry them.
// Each states its refusal envelope: a caller core refuses unverified (no, bad or tampered signature)
// hears Bedrock's documented 403 and `x-amzn-errortype` (`refusal::status_for`), not core's 401.
pub(crate) const BEDROCK: Route = Route {
    cred_header: Some("authorization"),
    refusal_envelope: true,
    ..data(id::BEDROCK, POST, "/model/{model}/invoke")
};

pub(crate) const BEDROCK_INVOKE_STREAM: Route = Route {
    cred_header: Some("authorization"),
    refusal_envelope: true,
    ..data(
        id::BEDROCK_INVOKE_STREAM,
        POST,
        "/model/{model}/invoke-with-response-stream",
    )
};

pub(crate) const BEDROCK_COUNT_TOKENS: Route = Route {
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
};

pub(crate) const BEDROCK_CONVERSE: Route = Route {
    cred_header: Some("authorization"),
    refusal_envelope: true,
    span: Some("bedrock_converse"),
    ..data(id::BEDROCK_CONVERSE, POST, "/model/{model}/converse")
};

pub(crate) const BEDROCK_CONVERSE_STREAM: Route = Route {
    cred_header: Some("authorization"),
    refusal_envelope: true,
    span: Some("bedrock_converse_stream"),
    ..data(
        id::BEDROCK_CONVERSE_STREAM,
        POST,
        "/model/{model}/converse-stream",
    )
};
