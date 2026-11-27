#![no_main]
//! SR5 differential: the span scan's JSON validity against the tree read's, on raw bytes. Equal for
//! every input.

use busbar_plane_models::fuzzing::{json_valid_dom, json_valid_scan};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    assert_eq!(
        json_valid_scan(data),
        json_valid_dom(data),
        "scan and dom disagree on validity"
    );
});
