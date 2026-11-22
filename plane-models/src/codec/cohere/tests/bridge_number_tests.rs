// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A number inside a pass-through member the IR still holds as a serde tree reaches the wire as the plain
//! number it is, never as serde's arbitrary-precision marker (the bridge between the two trees, #13 AC).

use crate::codec::cells::{EgressWire, OperationHandler};
use crate::codec::chat_handle::ChatOperation;

fn written(body: &[u8]) -> String {
    let mut handle = ChatOperation("cohere")
        .read_request(body, "application/json")
        .expect("reads");
    let EgressWire::Json(wire) =
        handle.write_egress_request(crate::codec::test_host::HOST, "cohere", "m")
    else {
        panic!("json");
    };
    crate::codec::json::to_string(&wire).unwrap()
}

#[test]
fn a_json_schema_with_a_number_is_written_as_the_number() {
    let out = written(
        br#"{"model":"m","messages":[{"role":"user","content":"q"}],"response_format":{"type":"json_object","json_schema":{"type":"object","maximum":72}}}"#,
    );
    assert!(out.contains(r#""maximum":72"#), "{out}");
    assert!(!out.contains("serde_json"), "{out}");
}

#[test]
fn a_vendor_tool_result_document_with_a_number_is_written_as_the_number() {
    let out = written(
        br#"{"model":"m","messages":[{"role":"user","content":"q"},{"role":"assistant","tool_calls":[{"id":"t1","type":"function","function":{"name":"f","arguments":"{}"}}]},{"role":"tool","tool_call_id":"t1","content":[{"type":"document","document":{"id":"d","n":72}}]}]}"#,
    );
    assert!(out.contains(r#""n":72"#), "{out}");
    assert!(!out.contains("serde_json"), "{out}");
}
