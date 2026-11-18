// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The number defect (busbar-plane-llm#13) on the Responses path: a number a caller sends, in a tool call's
//! `arguments` or in a tool schema, reaches core with the spelling the caller wrote (`1e2` stays `1e2`, `-0`
//! stays `-0`, `1E5` stays `1E5`). These are the Responses dialect's per-path pins (rule 5 of the lane plan):
//! bytes in through the chat operation, the dialect's reader and writer, the document core receives, written
//! back out. Marked `llm13-red` (run with `--run-ignored only` for the red proof). Red while any step of the
//! path (the bytes read in `chat_handle`, the dialect's reader and writer, the IR's pass-through members, the
//! shared `arguments` codec) holds the document in serde_json, whose scanner rewrites `1e2` as `1e+2` and `-0`
//! as `0`; green when the path is the engine's facade end to end.

use crate::codec::cells::{EgressWire, OperationHandler, TranslatedResponse};
use crate::codec::chat_handle::ChatOperation;

const LEXEMES: [&str; 3] = ["1e2", "-0", "1E5"];

#[test]
#[ignore = "llm13-red: responses keeps a caller's number lexeme; green at F4"]
fn a_request_number_reaches_core_as_the_caller_wrote_it() {
    for lexeme in LEXEMES {
        let body = format!(
            r#"{{"model":"m","input":[{{"role":"user","content":"q"}},{{"type":"function_call","call_id":"c1","name":"t","arguments":"{{\"n\":{lexeme}}}"}},{{"type":"function_call_output","call_id":"c1","output":"ok"}}],"tools":[{{"type":"function","name":"t","description":"d","parameters":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{lexeme}}}}}}}}}]}}"#
        );
        let mut handle = ChatOperation("responses")
            .read_request(body.as_bytes(), "application/json")
            .unwrap_or_else(|_| panic!("the request reads: {lexeme}"));
        let EgressWire::Json(wire) =
            handle.write_egress_request(crate::codec::test_host::HOST, "responses", "m")
        else {
            panic!("the Responses writer produces JSON: {lexeme}");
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

#[test]
#[ignore = "llm13-red: responses keeps a caller's number lexeme; green at F4"]
fn a_response_number_reaches_core_as_the_caller_wrote_it() {
    for lexeme in LEXEMES {
        let body = format!(
            r#"{{"id":"resp_1","object":"response","status":"completed","model":"m","output":[{{"type":"function_call","id":"fc_1","call_id":"c1","name":"t","arguments":"{{\"n\":{lexeme}}}"}}],"usage":{{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}}"#
        );
        let handle = ChatOperation("responses")
            .read_response(crate::codec::test_host::HOST, body.as_bytes())
            .unwrap_or_else(|_| panic!("the response reads: {lexeme}"));
        let TranslatedResponse::Json(wire) =
            handle.write_ingress_response(crate::codec::test_host::HOST, "responses", true)
        else {
            panic!("the Responses writer produces JSON: {lexeme}");
        };
        let written = crate::codec::json::to_string(&wire).expect("the response writes");
        let arguments = format!(r#"\"n\":{lexeme}"#);
        assert!(
            written.contains(&arguments),
            "{lexeme}: {arguments} in {written}"
        );
    }
}
