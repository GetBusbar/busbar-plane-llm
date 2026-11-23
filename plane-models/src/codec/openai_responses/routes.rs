use crate::codec::ir::route_record::Admission;
use crate::codec::ir::surface::*;
use busbar_plugin_abi::plane;

pub(crate) const RESPONSES: Route = data(id::RESPONSES, POST, "/v1/responses");

pub(crate) const WEBHOOK: Route = Route {
    caller: plane::CALLER_SIGNED,
    // The one route that still states a mask: in phase 1 the loader reads a bare CALLER_SIGNED as a
    // principal, and core verifies a signed sender itself only under this mask, so dropping it waits
    // for core to serve the signed class through the route's bound auth instances.
    auth: plane::AUTH_SIGNED_INGRESS,
    // The sender's signature admits it; no key is judged and no unit is opened here (the
    // turn it reports was billed when it was accepted).
    admission: Admission::free(),
    ..data(id::WEBHOOK, POST, "/v1/llm/webhooks/openai")
};
