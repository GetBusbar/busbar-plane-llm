#![no_main]
//! SR5 ASK-1 differential: the END usage read of a buffered same-dialect chat answer, read in place
//! (production) against the tree read it replaced. The invariant: **for every input the two
//! outcomes are equal**: the failure signal, the usage or tap fault, the refused flag and the OUTPUT
//! document.
//!
//! Input layout: byte 0 picks the dialect (modulo the dialect list); the rest is the answer body.

use busbar_plane_models::fuzzing::{usage_dialects, usage_dom, usage_scan};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let dialects = usage_dialects();
    let dialect = dialects[usize::from(first) % dialects.len()];
    assert_eq!(
        usage_scan(dialect, body),
        usage_dom(dialect, body),
        "scan and dom disagree on a {dialect} answer"
    );
});
