// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Execute the plane owner's native projection, rewrite and refusal assertions in ordinary plugin CI.
#![forbid(unsafe_code)]

/// The host seat the source proofs name (see `plane-llm/tests/on_driver/mod.rs`), at this repo's pin.
mod host_seat {
    pub use busbar_plugin_loader::encode::plane::encode_refusal;
    pub use busbar_plugin_loader::ports::plane::{
        PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn,
    };
    pub use busbar_plugin_loader::ports::{FactRef, PortError};
    pub use busbar_plugin_test::fake_needs::FakeNeeds;
    pub use busbar_plugin_test::suites::harness::Harness;
}

#[path = "../../plane-llm/tests/on_driver/mod.rs"]
mod source_proofs;
