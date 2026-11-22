// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A number inside a pass-through member the IR still holds as a serde tree reaches the wire as the plain
//! number it is, never as serde's arbitrary-precision marker (the bridge between the two trees, #13 B).

use crate::codec::cells::{EgressWire, OperationHandler};
use crate::codec::chat_handle::ChatOperation;

#[test]
fn a_tool_input_and_a_tool_result_json_with_numbers_are_written_as_the_numbers() {
    let body = br#"{"messages":[{"role":"user","content":[{"text":"q"}]},{"role":"assistant","content":[{"toolUse":{"toolUseId":"t1","name":"t","input":{"n":72}}}]},{"role":"user","content":[{"toolResult":{"toolUseId":"t1","content":[{"json":{"temp":21}}]}}]}]}"#;
    let mut handle = ChatOperation("bedrock")
        .read_request(body, "application/json")
        .expect("reads");
    let EgressWire::Json(wire) =
        handle.write_egress_request(crate::codec::test_host::HOST, "bedrock", "m")
    else {
        panic!("json");
    };
    let written = crate::codec::json::to_string(&wire).unwrap();
    assert!(written.contains(r#""input":{"n":72}"#), "{written}");
    assert!(written.contains(r#""json":{"temp":21}"#), "{written}");
    assert!(!written.contains("serde_json"), "{written}");
}
