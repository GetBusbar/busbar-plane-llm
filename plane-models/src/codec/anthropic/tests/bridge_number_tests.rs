// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A number inside a pass-through member the IR still holds as a serde tree reaches the wire as the plain
//! number it is, never as serde's arbitrary-precision marker (the bridge between the two trees, #13 AC).

use crate::codec::cells::{EgressWire, OperationHandler};
use crate::codec::chat_handle::ChatOperation;

#[test]
fn a_vendor_image_source_with_a_number_is_written_as_the_number() {
    let body = br#"{"model":"m","max_tokens":4,"messages":[{"role":"user","content":[{"type":"image","source":{"type":"file","file_id":"f","n":72}}]}]}"#;
    let mut handle = ChatOperation("anthropic")
        .read_request(body, "application/json")
        .expect("reads");
    let EgressWire::Json(wire) =
        handle.write_egress_request(crate::codec::test_host::HOST, "anthropic", "m")
    else {
        panic!("json");
    };
    let written = crate::codec::json::to_string(&wire).unwrap();
    assert!(written.contains(r#""n":72"#), "{written}");
    assert!(!written.contains("serde_json"), "{written}");
}
