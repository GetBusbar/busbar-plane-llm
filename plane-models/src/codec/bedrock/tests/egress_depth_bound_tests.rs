// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A request the writer builds deeper than the contract's nesting bound never crosses to core as a
//! body: it is refused as unrepresentable, never sent as `null` (the built tree is checked as it
//! crosses, `json::to_contract`).

use crate::codec::cells::{EgressWire, OperationHandler};
use crate::codec::chat_handle::ChatOperation;
use crate::codec::json::MAX_JSON_DEPTH;
use busbar_plugin_sdk::spans::exceeds_max_depth;

/// An Anthropic body whose tool schema reaches one container short of the bound: it reads, and
/// Converse writes that schema three containers deeper (`toolConfig.tools[].toolSpec.inputSchema.json`).
fn body_at_the_bound() -> Vec<u8> {
    // root object, `tools` array, the tool, `input_schema`: four containers before `d`.
    let arrays = MAX_JSON_DEPTH - 5;
    let mut s = String::from(
        r#"{"model":"m","max_tokens":4,"messages":[{"role":"user","content":"hi"}],"tools":[{"name":"t","input_schema":{"type":"object","d":"#,
    );
    s.push_str(&"[".repeat(arrays));
    s.push_str(&"]".repeat(arrays));
    s.push_str("}}]}");
    s.into_bytes()
}

#[test]
fn a_request_written_past_the_bound_is_refused_not_sent_as_null() {
    let body = body_at_the_bound();
    assert!(
        !exceeds_max_depth(&body, MAX_JSON_DEPTH),
        "the ingress body itself is within the bound"
    );
    let mut handle = ChatOperation("anthropic")
        .read_request(&body, "application/json")
        .expect("a body within the bound reads");
    match handle.write_egress_request(crate::codec::test_host::HOST, "bedrock", "m") {
        EgressWire::Unrepresentable { reason } => {
            assert_eq!(reason, "request encoding failed");
        }
        EgressWire::Json(v) => panic!("a body past the bound must not cross, got {v}"),
        EgressWire::Bytes(b) => panic!(
            "a body past the bound must not cross, got {} bytes",
            b.len()
        ),
        EgressWire::Body(b) => panic!(
            "a body past the bound must not cross, got {} bytes",
            b.len()
        ),
    }
}
