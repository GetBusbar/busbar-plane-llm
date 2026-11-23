// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CLI entry for the same source-owned real-client driver used by the actual-root fixture.

#[path = "../../testing/codex-client/driver.rs"]
mod driver;

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: codex_client <verified-codex-binary> <fixture.json> <output-dir>");
        std::process::exit(2);
    }
    if let Err(error) = driver::run_client(
        std::path::Path::new(&args[0]),
        std::path::Path::new(&args[1]),
        std::path::Path::new(&args[2]),
    ) {
        eprintln!("Codex client qualification failed: {error}");
        std::process::exit(1);
    }
}
