// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE DIALECT-HELPER DRIFT GUARD (#83a SD-3): the plane's own copies of the shared wire helpers
//! answer exactly what the shared fixture `plane-models/tests/fixtures/plane-copies/dialect-helpers.json` records — the
//! same constants, error codes, SSE frame probes, parses and writes, and `usage` strips.

use super::*;
use crate::common::tree::{self, json, Value};

fn fixture() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/plane-copies/dialect-helpers.json");
    tree::read_str(&std::fs::read_to_string(path).expect("fixture readable"))
}

fn rows(doc: &Value, key: &str) -> Vec<Value> {
    doc[key].as_array().expect(key).to_vec()
}

fn bytes(v: &Value) -> Vec<u8> {
    busbar_plugin_sdk::codec::hex_decode(v.as_str().expect("hex string").as_bytes())
        .expect("hex")
        .into_vec()
}

#[test]
fn the_constants_are_the_fixture_constants() {
    let c = &fixture()["constants"];
    assert_eq!(c["CODE_INVALID_API_KEY"], CODE_INVALID_API_KEY);
    assert_eq!(
        c["PROVIDER_SIGNAL_CONTEXT_LENGTH"],
        PROVIDER_SIGNAL_CONTEXT_LENGTH
    );
    assert_eq!(c["MESSAGE_NAMES_SENTINEL"], MESSAGE_NAMES_SENTINEL);
    assert_eq!(c["SSE_DONE_SENTINEL"], SSE_DONE_SENTINEL);
    assert_eq!(
        c["SSE_DONE_FRAME"].as_str().map(str::as_bytes),
        Some(SSE_DONE_FRAME)
    );
    assert_eq!(
        c["BASE62_ALPHABET"].as_str().map(str::as_bytes),
        Some(&BASE62_ALPHABET[..])
    );
    assert_eq!(c["BASE62_REJECT_THRESHOLD"], BASE62_REJECT_THRESHOLD);
}

#[test]
fn error_codes_and_prose_scans_agree() {
    let doc = fixture();
    for r in rows(&doc, "bearer_error_code") {
        let t = r["type"].as_str().expect("type");
        assert_eq!(tree::own(&bearer_error_code(t)), r["code"], "{t}");
    }
    for r in rows(&doc, "context_length_prose_scan") {
        let t = r["text"].as_str().expect("text");
        assert_eq!(context_length_prose_scan(t), r["context_length"], "{t}");
    }
}

#[test]
fn sse_probes_parses_and_writes_agree() {
    let doc = fixture();
    for r in rows(&doc, "sse_frames") {
        let frame = bytes(&r["frame_hex"]);
        assert_eq!(sse_event_type(&frame), r["event_type"], "{frame:?}");
        assert_eq!(json!(parse_sse_frame(&frame)), r["parsed"], "{frame:?}");
    }
    for r in rows(&doc, "write_sse_frame") {
        let mut out = Vec::new();
        write_sse_frame(
            &mut out,
            r["event_type"].as_str().expect("event"),
            &tree::shared(&r["data"]),
        );
        assert_eq!(out, bytes(&r["frame_hex"]), "{}", r["event_type"]);
    }
}

#[test]
fn value_projections_and_the_usage_strip_agree() {
    let doc = fixture();
    for r in rows(&doc, "tool_arguments_to_string") {
        assert_eq!(
            tool_arguments_to_string(&tree::shared(&r["input"]).into()),
            r["arguments"]
        );
    }
    for r in rows(&doc, "rewrite_text_pairs") {
        let messages = tree::shared(&r["messages"]);
        let messages = messages.as_array().expect("messages");
        assert_eq!(json!(rewrite_text_pairs(messages)), r["pairs"]);
    }
    for r in rows(&doc, "strip_top_level_usage_member") {
        let json = r["json"].as_str().expect("json");
        assert_eq!(
            json!(strip_top_level_usage_member(json)),
            r["stripped"],
            "{json}"
        );
    }
}
