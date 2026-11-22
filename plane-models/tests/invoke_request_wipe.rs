// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE WIPE PROOFS ON THE SHIPPED ALLOCATOR (Q24, UNSAFE-MIN §4.4). This plane runs inside the busbar
//! binary, whose one global allocator is jemalloc; the freed-memory scan (`busbar_plugin_test::canary_scan`)
//! proves something only on that allocator, with freed pages left mapped (`_RJEM_MALLOC_CONF`, set in
//! `.cargo/config.toml`). The library's unit-test binary runs on the test host's `Watch` over the system
//! allocator, whose free lists overwrite the first bytes of a freed small block: a short (inline-sized)
//! canary, and the scan's own positive control, would be erased there and "absent" would prove nothing.
//! So the proofs are their own binary on jemalloc, compiling this plane's `sdk` sources (crate-local, as in
//! the library) beside them. Linux only (A23).
#![cfg(target_os = "linux")]
#![forbid(unsafe_code)]

#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[path = "../src/sdk/mod.rs"]
pub mod sdk;

#[path = "../src/sdk/tests/invoke_request_wipe.rs"]
mod invoke_request_wipe;
