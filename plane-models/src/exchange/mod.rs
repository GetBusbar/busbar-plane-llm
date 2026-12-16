//! THE PLANE'S EXCHANGE WITH THE KERNEL, sans I/O: what `arrive` reads off an arrival, what an
//! attempt sends to the far end and what the far end's answer becomes for the caller.

pub mod arrive;
pub mod attempt;
pub mod catalog;
pub(crate) use crate::codec::multipart;
pub(crate) use crate::codec::registry::invoke;
pub mod probe;
pub mod project;
pub mod refuse;
pub mod reply;
// A test fixture: 1.5.5-shaped settings read into one-generation tables, as the exchange tests build them.
#[cfg(test)]
#[cfg(test)]
pub mod settings;
pub mod shaping;
#[cfg(test)]
pub mod work;
pub(crate) use crate::codec::registry::webhook;

use crate::codec::cells::OperationHandler;

/// The declaration of the dialect named `name`: the plane's one lookup ([`crate::codec::decl_of`]).
pub(crate) use crate::codec::decl_of as decl;

/// The operation handler that serves `arrived`: its dialect's handler for its operation.
#[must_use]
pub fn handler_of(arrived: &arrive::Arrived) -> Option<&'static dyn OperationHandler> {
    decl(arrived.dialect)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(arrived.operation))
}

/// Responses cache controls and lane-pinned accounting requirements.
pub mod cache;
