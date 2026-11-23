// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! DEP-3: the whole-value validity checks (`IgnoredAny`) read through the JSON facade, not a JSON library of
//! this crate's own. The needle is built in two pieces so this file does not itself name the library.

use std::path::Path;

const FILES: [&str; 4] = [
    "src/codec/ir/usage_tail.rs",
    "src/codec/bedrock/invoke.rs",
    "src/exchange/reply/relay.rs",
    "src/exchange/reply/root_usage.rs",
];

#[test]
fn the_validity_checks_read_through_the_json_facade() {
    let needle = ["serde", "_json::from_slice::<serde::de::IgnoredAny>"].concat();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut bad = Vec::new();
    for file in FILES {
        let text = std::fs::read_to_string(root.join(file)).expect("the source file is read");
        if text.contains(&needle) {
            bad.push(file);
        }
    }
    assert!(
        bad.is_empty(),
        "still read through the old library: {bad:?}"
    );
}
