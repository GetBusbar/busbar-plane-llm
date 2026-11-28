use crate::codec::ir::route_record::Admission;
use crate::codec::ir::surface::*;
use busbar_plugin_sdk::plane;

pub(crate) const RESPONSES: Route = data(id::RESPONSES, POST, "/v1/responses");

pub(crate) const WEBHOOK: Route = Route {
    // A signed sender: core verifies the delivery through the auth instances the operator binds to
    // this route (`pools.routes.11.auth_instances`) before the plane sees a byte, and serves nothing
    // here until one is bound.
    caller: plane::CALLER_SIGNED,
    // The sender's signature admits it; no key is judged and no unit is opened here (the
    // turn it reports was billed when it was accepted).
    admission: Admission::free(),
    ..data(id::WEBHOOK, POST, "/v1/llm/webhooks/openai")
};
