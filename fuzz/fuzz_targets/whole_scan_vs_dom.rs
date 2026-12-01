#![no_main]
//! SR5 ASK-1 differential: the whole-answer read of a chat answer from its bytes
//! (`read_response_body`: the crossing read, the Gemini array answer; production) against the tree
//! read it replaced (`serde_json::from_slice`, the dialect's accounting mask, `read_response`). The
//! invariant: **for every input the two outcomes are equal**: the usage, stop reason and OUTPUT
//! document, or the refusal text, serde's default depth limit included.
//!
//! Input layout: byte 0 picks the dialect (modulo the dialect list); the rest is the answer body.

use busbar_plane_models::fuzzing::{usage_dialects, whole_dom, whole_scan};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let dialects = usage_dialects();
    let dialect = dialects[usize::from(first) % dialects.len()];
    assert_eq!(
        whole_scan(dialect, body),
        whole_dom(dialect, body),
        "the whole-answer read and its tree read disagree on a {dialect} answer"
    );
});
