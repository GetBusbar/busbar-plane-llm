// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The number defect (busbar-plane-llm#13) on the Anthropic path: a number a caller sends, in a tool
//! schema or in a tool call's input, reaches core with the spelling the caller wrote (`1e2` stays
//! `1e2`, `-0` stays `-0`, `1E5` stays `1E5`). These are the Anthropic dialect's per-path pins (rule 5 of
//! the lane plan): bytes in through the chat operation, the dialect's reader and writer, the document core
//! receives, written back out. Marked `llm13-red` (the designer's rule 8: run with `--run-ignored only` for the red proof). Red while any step of the path (the bytes read in `chat_handle`, the
//! dialect's reader and writer, the IR's pass-through members) holds the document in serde_json, whose
//! scanner rewrites `1e2` as `1e+2` and `-0` as `0`; green when the path is the engine's facade end to end.

use crate::codec::cells::{EgressWire, OperationHandler, TranslatedResponse};
use crate::codec::chat_handle::ChatOperation;

const LEXEMES: [&str; 3] = ["1e2", "-0", "1E5"];

#[test]
#[ignore = "llm13-red: anthropic keeps a caller's number lexeme; green at F4"]
fn a_request_number_reaches_core_as_the_caller_wrote_it() {
    for lexeme in LEXEMES {
        let body = format!(
            r#"{{"model":"m","max_tokens":16,"messages":[{{"role":"user","content":"q"}},{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_1","name":"t","input":{{"n":{lexeme}}}}}]}},{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}}]}}],"tools":[{{"name":"t","description":"d","input_schema":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{lexeme}}}}}}}}}]}}"#
        );
        let mut handle = ChatOperation("anthropic")
            .read_request(body.as_bytes(), "application/json")
            .unwrap_or_else(|_| panic!("the request reads: {lexeme}"));
        let EgressWire::Json(wire) =
            handle.write_egress_request(crate::codec::test_host::HOST, "anthropic", "m")
        else {
            panic!("the Anthropic writer produces JSON: {lexeme}");
        };
        let written = crate::codec::json::to_string(&wire).expect("the request writes");
        for member in [
            format!(r#""maximum":{lexeme}"#),
            format!(r#""input":{{"n":{lexeme}}}"#),
        ] {
            assert!(written.contains(&member), "{lexeme}: {member} in {written}");
        }
    }
}

#[test]
#[ignore = "llm13-red: anthropic keeps a caller's number lexeme; green at F4"]
fn a_response_number_reaches_core_as_the_caller_wrote_it() {
    for lexeme in LEXEMES {
        let body = format!(
            r#"{{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{{"type":"tool_use","id":"toolu_1","name":"t","input":{{"n":{lexeme}}}}}],"stop_reason":"tool_use","usage":{{"input_tokens":1,"output_tokens":1}}}}"#
        );
        let handle = ChatOperation("anthropic")
            .read_response(crate::codec::test_host::HOST, body.as_bytes())
            .unwrap_or_else(|_| panic!("the response reads: {lexeme}"));
        let TranslatedResponse::Json(wire) =
            handle.write_ingress_response(crate::codec::test_host::HOST, "anthropic", true)
        else {
            panic!("the Anthropic writer produces JSON: {lexeme}");
        };
        let written = crate::codec::json::to_string(&wire).expect("the response writes");
        let member = format!(r#""input":{{"n":{lexeme}}}"#);
        assert!(written.contains(&member), "{lexeme}: {member} in {written}");
    }
}
