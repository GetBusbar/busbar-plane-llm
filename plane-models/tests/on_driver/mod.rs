// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Source-owned native plane assertions. Kernel hook execution, custody, billing and listener
//! generation proofs are separate: directly driving this port does not establish those properties.
//!
//! THE HOST SEAT. These files are compiled by more than one includer (this repo's plugin tests, and the
//! composition root's `hook_parity_driver` rig through the `driver=` links metadata of `build.rs`), and the
//! host crates' module paths differ by core revision. So the includer's crate root defines
//! `mod host_seat` re-exporting, from whichever host crates it links: `FactRef`, `PortError`, `PlaneIn`,
//! `PlaneOut`, `PlanePort`, `PlaneSession`, `TargetIn` (the plane port), `encode_refusal` (the plane refusal
//! encoder), `FakeNeeds` and `Harness` (the safe test host). `busbar_plugin_sdk` and `serde_json` are named
//! directly. The proofs name no other host path.

mod held;
mod native;
mod projection;
mod refusals;
