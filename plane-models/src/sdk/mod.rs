// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The codec shapes this plane alone names, moved out of `busbar-contract` when the engine deleted
//! its old plugin SDK as unused (busbar 2947cc1e7b, 6a5b41305b). Each module keeps its contract
//! path (`busbar_contract::ir` is `sdk::ir`, and so on) and its tests; nothing here crosses the
//! host/plugin boundary.

pub mod codec;
pub mod ir;
pub mod operation;
pub mod protocol;
pub mod secret_json;
pub mod upstream;

#[cfg(test)]
#[path = "tests/secret_json_canonical.rs"]
mod secret_json_canonical;

// The wipe proofs (`tests/invoke_request_wipe.rs` here) run in their own test binary, the crate's
// `tests/invoke_request_wipe.rs`, on the allocator the busbar binary ships (jemalloc).
