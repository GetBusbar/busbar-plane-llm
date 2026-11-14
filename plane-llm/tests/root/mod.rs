// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE LLM PLANE DOOR'S ROOT CELLS, as the composition root's door-cells row reads them: this file
//! is the one this crate states under its `links` name (`build.rs`, `cargo::metadata=cells=`),
//! compiled as a child of the composition root's serve module in its test builds (`super::` is
//! `root::serve`).

/// Actual plane composition cases that scan source refusals at the caller boundary.
#[cfg(linked_driver_proofs)]
mod secret_source;

pub(crate) fn secret_source_driven() -> Vec<String> {
    #[cfg(linked_driver_proofs)]
    {
        vec![super::secret_source_tests::statement_name(
            hook_seat_tests::pools_door(),
        )]
    }
    #[cfg(not(linked_driver_proofs))]
    {
        Vec::new()
    }
}

use super::*;
#[cfg(linked_driver_proofs)]
#[path = "serve_hook_seats.rs"]
pub(crate) mod hook_seat_tests;
#[cfg(linked_driver_proofs)]
mod serve_tests;

/// The owner's minimal valid section for composition-root coverage fixtures.
pub(crate) fn minimal_valid_config() -> (&'static str, serde_json::Value) {
    ("pools", serde_json::json!({}))
}

mod misc_operation;
