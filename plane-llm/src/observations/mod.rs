//! Provider evidence adapters for host-owned observation settlement.
//!
//! Native Interactions serving uses these adapters behind explicit model opt-in and durable
//! host scope/record barriers. The hosted-tool reference adapter is nonshipping test code;
//! no ownership or paid-create recovery is reconstructed from process memory alone.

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

pub mod crossing;
// No production evidence acquisition uses this reference model.
#[cfg(test)]
pub mod hosted;
pub mod inline;
pub mod interactions;
mod json_view;
pub mod lifecycle;
pub mod lookup;
pub mod native_request;
pub mod native_stream;
pub mod profiles;
pub mod session;
