// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The per-message sentinel key the writer formats on the stack must equal the `Display` form the
//! reader keyed the sentinel maps with.

use super::decimal_key;

#[test]
fn decimal_key_matches_the_display_form() {
    for n in [0, 7, 10, 99, 1_000_003, usize::MAX] {
        let mut buf = [0u8; 20];
        assert_eq!(decimal_key(n, &mut buf), n.to_string());
    }
}
