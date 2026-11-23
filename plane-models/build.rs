// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE DRIVER PROOFS' ADDRESS (this crate's `links` row): the composition root compiles this plane's
//! own driver proofs from the path printed here, reading it as
//! `DEP_BUSBAR_DOOR_CELLS_BUSBAR_PLANE_MODELS_DRIVER` (the same for a path dependency and a pinned one).
//! The proofs are native-plane assertions: the includer supplies the `host_seat` module they name
//! (see `tests/on_driver/mod.rs`).

use std::error::Error;
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=tests/on_driver");

    println!(
        "cargo::metadata=driver={}",
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?)
            .join("tests/on_driver")
            .display()
    );
    Ok(())
}
