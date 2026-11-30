//! A health probe's far-end request, sans I/O: the smallest request a far end answers with its health
//! (a probe is a kernel-originated unit pinned to one member; the plane answers its ATTEMPT with
//! this, the kernel's breaker classifies the answer as organic traffic, and the probe bills nothing).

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

use crate::codec::protocol::{APPLICATION_JSON, EGRESS_UA_DEFAULT};
use crate::sdk::operation::OpVerb;

use super::attempt::{
    bedrock_wire_path, default_head_fields, wire_path, with_option_query, FarRequest,
};
use super::decl;
use super::shaping::Lane;

/// The probe body the far end's dialect answers for `wire_model` (empty when it has none).
#[must_use]
pub fn probe_body(
    host: &dyn crate::codec::cells::CodecHost,
    dialect: &str,
    wire_model: &str,
) -> Vec<u8> {
    decl(dialect)
        .and_then(|d| d.dialect())
        .map(|dc| dc.probe_body(host, wire_model))
        .unwrap_or_default()
}

/// The path a probe of `lane` is sent to, before encoding: the provider's fixed path, else the
/// dialect's single-answer path for the wire model.
#[cfg(test)]
#[must_use]
pub fn probe_path(lane: &Lane) -> String {
    let mut path = String::new();
    write_probe_path(lane, &mut path);
    path
}

/// [`probe_path`] appended to `path` (the probe request's own target).
fn write_probe_path(lane: &Lane, path: &mut String) {
    match &lane.path {
        Some(fixed) => path.push_str(fixed),
        None => {
            if let Some(dc) = decl(lane.dialect).and_then(|d| d.dialect()) {
                dc.write_upstream_path(lane.wire_model(), false, path);
            }
        }
    }
}

/// THE PROBE REQUEST for `lane`; `None` for a lane under a path base, which is not probed.
#[must_use]
pub fn request(host: &dyn crate::codec::cells::CodecHost, lane: &Lane) -> Option<FarRequest> {
    if lane.path_base.is_some() {
        return None;
    }

    let body = probe_body(host, lane.dialect, lane.wire_model());
    let body = if lane.invoke {
        super::invoke::body(&body, &[])?
    } else {
        body
    };
    let user_agent = decl(lane.dialect).map_or(EGRESS_UA_DEFAULT, |d| d.egress_user_agent);

    let (mut fields, forced) = default_head_fields(
        lane,
        [
            ("content-type", APPLICATION_JSON.as_bytes()),
            ("user-agent", user_agent.as_bytes()),
            ("accept", APPLICATION_JSON.as_bytes()),
        ],
    );
    fields.extend(forced);
    let mut request = FarRequest {
        verb: "POST",
        target: String::new(),
        fields,
        body: body.into(),
        pristine: false,
        dropped_controls: Vec::new(),
    };
    // The probe path is written straight into the request's own target.
    let target = match bedrock_wire_path(lane, OpVerb::CHAT, false) {
        Some(target) => target,
        None => {
            write_probe_path(lane, &mut request.target);
            wire_path(std::mem::take(&mut request.target))
        }
    };
    request.target = with_option_query(lane, target);
    Some(request)
}
