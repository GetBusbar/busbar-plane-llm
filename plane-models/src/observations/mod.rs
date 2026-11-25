//! Provider evidence adapters for core-owned run settlement (IF §12.4, RUN_USAGE).
//!
//! Native Interactions serving ([`crate::plane::native`]) uses these adapters behind explicit model
//! opt-in and core's durable work; no ownership or paid-create recovery is
//! reconstructed from process memory alone.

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

pub(crate) use crate::codec::ir::inline;
pub(crate) use crate::codec::registry::native_observations::{
    interactions, native_stream, profiles,
};
pub mod native_request;
