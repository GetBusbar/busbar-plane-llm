use crate::codec::ir::surface::*;
use busbar_plugin_abi::plane;

pub(crate) const GEMINI_BETA: Route = Route {
    span: Some("gemini_ingress"),
    ..data(id::GEMINI_BETA, POST, "/v1beta/models/{*rest}")
};

pub(crate) const GEMINI_STABLE: Route = Route {
    span: Some("gemini_ingress"),
    ..data(id::GEMINI_STABLE, POST, "/v1/models/{*rest}")
};

pub(crate) const INTERACTIONS: Route = data(id::INTERACTIONS, POST, "/v1beta/interactions");

pub(crate) const INTERACTION: Route = data(
    id::INTERACTION,
    GET | POST | DELETE,
    "/v1beta/interactions/{*rest}",
);

pub(crate) const RECOVERY: Route = Route {
    flags: plane::ROUTE_RECOVERY,
    ..data(id::RECOVERY, GET, RECOVERY_PATH)
};
