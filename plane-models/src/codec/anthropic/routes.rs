use crate::codec::ir::surface::*;

pub(crate) const MESSAGES: Route = data(id::MESSAGES, POST, "/v1/messages");

pub(crate) const NAMED: Route = Route {
    span: Some("named"),
    ..data(id::NAMED, POST, "/{name}/v1/messages")
};

pub(crate) const ADHOC: Route = Route {
    span: Some("adhoc"),
    ..data(id::ADHOC, POST, "/{name}/{model}/v1/messages")
};

pub(crate) const COUNT_TOKENS: Route = Route {
    // Beside Messages, for the same callers and with the same admission (owner ruling, 19 Nov): its
    // body's model is walked and judged under the key's pools exactly as chat's, and the unit it opens
    // counts it against the request limits and seals its audit record. Anthropic does not bill a
    // count: the route charges no money unit, so core never prices it nor refuses it for a budget.
    charges: Some(&[]),
    ..data(id::COUNT_TOKENS, POST, "/v1/messages/count_tokens")
};
