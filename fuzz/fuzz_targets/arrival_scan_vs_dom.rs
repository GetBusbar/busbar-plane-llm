#![no_main]
//! SR5 differential: the production arrival (span scan, no request DOM) against the tree read it
//! replaced. The invariant: **for every input the two outcomes are equal**, refusals byte for byte
//! (reason, status, envelope, kind, text) and acceptances fact for fact.
//!
//! Input layout: byte 0 = bit 7 content type (json / octet-stream), bit 6 default model present,
//! bits 0..=5 path index (modulo the path list); the rest is the body.

use busbar_plane_models::fuzzing::{arrival_dom, arrival_paths, arrival_scan};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, body)) = data.split_first() else {
        return;
    };
    let paths = arrival_paths();
    let path = paths[usize::from(first & 0x3f) % paths.len()];
    let content_type = if first & 0x80 != 0 {
        "application/json"
    } else {
        "application/octet-stream"
    };
    let default_model = (first & 0x40 != 0).then_some("default-model");
    let scan = arrival_scan(path, content_type, body, default_model);
    let dom = arrival_dom(path, content_type, body, default_model);
    assert_eq!(scan, dom, "scan and dom disagree on {path} {content_type}");
});
