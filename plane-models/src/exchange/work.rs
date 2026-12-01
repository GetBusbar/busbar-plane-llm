// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Test-only counters of per-request work the hot paths must not repeat (a JSON encode of a lane
//! constant, a rebuilt reshape, a copy of a held buffer). Per thread, so parallel tests never mix.

use std::cell::Cell;
use std::thread::LocalKey;

thread_local! {
    /// `serde_json::to_vec` encodes of the wire model.
    pub static MODEL_ENCODES: Cell<usize> = const { Cell::new(0) };
    /// Builds of a `path_base` reshape's members.
    pub static RESHAPE_BUILDS: Cell<usize> = const { Cell::new(0) };
    /// Copies of the held whole-answer buffer made to release it.
    pub static RELEASE_COPIES: Cell<usize> = const { Cell::new(0) };
}

/// Count one unit of work.
pub fn bump(counter: &'static LocalKey<Cell<usize>>) {
    counter.with(|n| n.set(n.get() + 1));
}

/// The count so far.
pub fn read(counter: &'static LocalKey<Cell<usize>>) -> usize {
    counter.with(Cell::get)
}
