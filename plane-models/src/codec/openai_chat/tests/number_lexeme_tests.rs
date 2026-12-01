// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The number defect (busbar-plane-llm#13) on the OpenAI Chat request path: a number a caller sends in a
//! tool schema or in a tool call's arguments reaches core with the spelling the caller wrote (`1e2` stays
//! `1e2`, `-0` stays `-0`, `1E5` stays `1E5`): bytes in through the chat operation, the dialect's reader and
//! writer, the document core receives, written back out.

use crate::codec::cells::{EgressWire, OperationHandler};
use crate::codec::chat_handle::ChatOperation;

const LEXEMES: [&str; 3] = ["1e2", "-0", "1E5"];

#[test]
fn a_request_number_reaches_core_as_the_caller_wrote_it() {
    for lexeme in LEXEMES {
        let body = format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":"q"}},{{"role":"assistant","tool_calls":[{{"id":"t1","type":"function","function":{{"name":"t","arguments":"{{\"n\":{lexeme}}}"}}}}]}},{{"role":"tool","tool_call_id":"t1","content":"ok"}}],"tools":[{{"type":"function","function":{{"name":"t","description":"d","parameters":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{lexeme}}}}}}}}}}}]}}"#
        );
        let mut handle = ChatOperation("openai")
            .read_request(body.as_bytes(), "application/json")
            .unwrap_or_else(|_| panic!("the request reads: {lexeme}"));
        let EgressWire::Json(wire) =
            handle.write_egress_request(crate::codec::test_host::HOST, "openai", "m")
        else {
            panic!("the OpenAI Chat writer produces JSON: {lexeme}");
        };
        let written = crate::codec::json::to_string(&wire).expect("the request writes");
        let maximum = format!(r#""maximum":{lexeme}"#);
        assert!(
            written.contains(&maximum),
            "{lexeme}: {maximum} in {written}"
        );
        let arguments = format!(r#"\"n\":{lexeme}"#);
        assert!(
            written.contains(&arguments),
            "{lexeme}: {arguments} in {written}"
        );
    }
}
