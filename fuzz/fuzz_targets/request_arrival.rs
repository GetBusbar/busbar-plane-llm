#![no_main]
//! Fuzz the arrival of an untrusted request body.
//!
//! Runs the plane's own arrival path (`arrive`, then the dialect's request reader through the
//! projection the plane takes on every arrival) over every dialect and leaf operation, through the
//! feature-gated `busbar_plane_models::fuzzing::read_arrival` door. The invariant: **arbitrary bytes
//! must never panic.** A malformed body is a refusal, never a crash.

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    busbar_plane_models::fuzzing::read_arrival(data);
});
