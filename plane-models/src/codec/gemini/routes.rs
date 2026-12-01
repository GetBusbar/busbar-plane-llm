use crate::codec::ir::route_record::Admission;
use crate::codec::ir::surface::*;
use busbar_plugin_sdk::plane;

pub(crate) const GEMINI_BETA: Route = Route {
    span: Some("gemini_ingress"),
    ..data(id::GEMINI_BETA, POST, "/v1beta/models/{*rest}")
};

pub(crate) const GEMINI_STABLE: Route = Route {
    span: Some("gemini_ingress"),
    ..data(id::GEMINI_STABLE, POST, "/v1/models/{*rest}")
};

// The caller's own state (CALLERS_DISTINCT): a create opens the run's durable work and usage custody
// (WORK_OPEN, OBS_CREATE) before any paid send, and a stored operation reattaches or settles it.
pub(crate) const INTERACTIONS: Route = Route {
    admission: Admission::walk(KIND_POOL).per_caller(),
    ..data(id::INTERACTIONS, POST, "/v1beta/interactions")
};

pub(crate) const INTERACTION: Route = Route {
    admission: Admission::walk(KIND_POOL).per_caller(),
    ..data(
        id::INTERACTION,
        GET | POST | DELETE,
        "/v1beta/interactions/{*rest}",
    )
};

pub(crate) const RECOVERY: Route = Route {
    flags: plane::ROUTE_RECOVERY,
    ..data(id::RECOVERY, GET, RECOVERY_PATH)
};
