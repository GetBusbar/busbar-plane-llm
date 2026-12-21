// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Cross-dialect matrix tests for exact number lexeme preservation (`1e2`, `-0`, `1E5`) and
//! serde-bridge pass-through numbers (never emitted as `$serde_json::private::Number`).

use crate::codec::cells::{EgressWire, OperationHandler, TranslatedResponse};
use crate::codec::chat_handle::ChatOperation;

const LEXEMES: [&str; 3] = ["1e2", "-0", "1E5"];

fn tree_lexeme(lexeme: &str) -> &str {
    match lexeme {
        "1e2" => "1e+2",
        "1E5" => "1e+5",
        other => other,
    }
}

fn roundtrip_request(dialect: &'static str, body: &[u8]) -> String {
    let mut handle = ChatOperation(dialect)
        .read_request(body, "application/json")
        .unwrap_or_else(|_| panic!("{dialect}: request reads"));
    let EgressWire::Json(wire) =
        handle.write_egress_request(crate::codec::test_host::HOST, dialect, "m")
    else {
        panic!("{dialect}: writer produces JSON");
    };
    crate::codec::json::to_string(&wire).expect("request writes")
}

#[test]
fn bridged_passthrough_numbers_are_written_as_plain_numbers() {
    let cases: &[(&'static str, &[u8], &[&str])] = &[
        (
            "anthropic",
            br#"{"model":"m","max_tokens":4,"messages":[{"role":"user","content":[{"type":"image","source":{"type":"file","file_id":"f","n":72}}]}]}"#,
            &[r#""n":72"#],
        ),
        (
            "bedrock",
            br#"{"messages":[{"role":"user","content":[{"text":"q"}]},{"role":"assistant","content":[{"toolUse":{"toolUseId":"t1","name":"t","input":{"n":72}}}]},{"role":"user","content":[{"toolResult":{"toolUseId":"t1","content":[{"json":{"temp":21}}]}}]}]}"#,
            &[r#""input":{"n":72}"#, r#""json":{"temp":21}"#],
        ),
        (
            "cohere",
            br#"{"model":"m","messages":[{"role":"user","content":"q"}],"response_format":{"type":"json_object","json_schema":{"type":"object","maximum":72}}}"#,
            &[r#""maximum":72"#],
        ),
        (
            "cohere",
            br#"{"model":"m","messages":[{"role":"user","content":"q"},{"role":"assistant","tool_calls":[{"id":"t1","type":"function","function":{"name":"f","arguments":"{}"}}]},{"role":"tool","tool_call_id":"t1","content":[{"type":"document","document":{"id":"d","n":72}}]}]}"#,
            &[r#""n":72"#],
        ),
    ];

    for &(dialect, body, needles) in cases {
        let written = roundtrip_request(dialect, body);
        for needle in needles {
            assert!(written.contains(needle), "{dialect}: {needle} in {written}");
        }
        assert!(!written.contains("serde_json"), "{dialect}: {written}");
    }
}

#[test]
fn request_numbers_reach_core_as_the_caller_wrote_them() {
    type DialectCase = (&'static str, fn(&str) -> String, bool);
    let dialects: &[DialectCase] = &[
        (
            "anthropic",
            |l| {
                format!(
                    r#"{{"model":"m","max_tokens":16,"messages":[{{"role":"user","content":"q"}},{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_1","name":"t","input":{{"n":{l}}}}}]}},{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}}]}}],"tools":[{{"name":"t","description":"d","input_schema":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{l}}}}}}}}}]}}"#
                )
            },
            false,
        ),
        (
            "bedrock",
            |l| {
                format!(
                    r#"{{"messages":[{{"role":"user","content":[{{"text":"q"}}]}},{{"role":"assistant","content":[{{"toolUse":{{"toolUseId":"t1","name":"t","input":{{"n":{l}}}}}}}]}},{{"role":"user","content":[{{"toolResult":{{"toolUseId":"t1","content":[{{"text":"ok"}}]}}}}]}}],"toolConfig":{{"tools":[{{"toolSpec":{{"name":"t","inputSchema":{{"json":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{l}}}}}}}}}}}}}]}}}}"#
                )
            },
            false,
        ),
        (
            "cohere",
            |l| {
                format!(
                    r#"{{"model":"m","messages":[{{"role":"user","content":"q"}},{{"role":"assistant","tool_calls":[{{"id":"t1","type":"function","function":{{"name":"t","arguments":"{{\"n\":{l}}}"}}}}]}},{{"role":"tool","tool_call_id":"t1","content":"ok"}}],"tools":[{{"type":"function","function":{{"name":"t","description":"d","parameters":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{l}}}}}}}}}}}]}}"#
                )
            },
            true,
        ),
        (
            "openai",
            |l| {
                format!(
                    r#"{{"model":"m","messages":[{{"role":"user","content":"q"}},{{"role":"assistant","tool_calls":[{{"id":"t1","type":"function","function":{{"name":"t","arguments":"{{\"n\":{l}}}"}}}}]}},{{"role":"tool","tool_call_id":"t1","content":"ok"}}],"tools":[{{"type":"function","function":{{"name":"t","description":"d","parameters":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{l}}}}}}}}}}}]}}"#
                )
            },
            true,
        ),
        (
            "responses",
            |l| {
                format!(
                    r#"{{"model":"m","input":[{{"role":"user","content":"q"}},{{"type":"function_call","call_id":"c1","name":"t","arguments":"{{\"n\":{l}}}"}},{{"type":"function_call_output","call_id":"c1","output":"ok"}}],"tools":[{{"type":"function","name":"t","description":"d","parameters":{{"type":"object","properties":{{"n":{{"type":"number","maximum":{l}}}}}}}}}]}}"#
                )
            },
            true,
        ),
    ];

    for &(dialect, build_body, stringified_args) in dialects {
        for lexeme in LEXEMES {
            let written = roundtrip_request(dialect, build_body(lexeme).as_bytes());
            let tree = tree_lexeme(lexeme);
            let maximum = format!(r#""maximum":{tree}"#);
            let args = if stringified_args {
                format!(r#"\"n\":{lexeme}"#)
            } else {
                format!(r#""input":{{"n":{tree}}}"#)
            };
            for needle in [maximum, args] {
                assert!(
                    written.contains(&needle),
                    "{dialect} ({lexeme}): {needle} in {written}"
                );
            }
        }
    }
}

#[test]
fn response_numbers_reach_core_as_the_caller_wrote_them() {
    type DialectCase = (&'static str, fn(&str) -> String, bool);
    let dialects: &[DialectCase] = &[
        (
            "anthropic",
            |l| {
                format!(
                    r#"{{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{{"type":"tool_use","id":"toolu_1","name":"t","input":{{"n":{l}}}}}],"stop_reason":"tool_use","usage":{{"input_tokens":1,"output_tokens":1}}}}"#
                )
            },
            false,
        ),
        (
            "bedrock",
            |l| {
                format!(
                    r#"{{"output":{{"message":{{"role":"assistant","content":[{{"toolUse":{{"toolUseId":"t1","name":"t","input":{{"n":{l}}}}}}}]}}}},"stopReason":"tool_use","usage":{{"inputTokens":1,"outputTokens":1,"totalTokens":2}}}}"#
                )
            },
            false,
        ),
        (
            "cohere",
            |l| {
                format!(
                    r#"{{"id":"r1","finish_reason":"TOOL_CALL","message":{{"role":"assistant","tool_calls":[{{"id":"t1","type":"function","function":{{"name":"t","arguments":"{{\"n\":{l}}}"}}}}]}},"usage":{{"billed_units":{{"input_tokens":1,"output_tokens":1}},"tokens":{{"input_tokens":1,"output_tokens":1}}}}}}"#
                )
            },
            true,
        ),
        (
            "responses",
            |l| {
                format!(
                    r#"{{"id":"resp_1","object":"response","status":"completed","model":"m","output":[{{"type":"function_call","id":"fc_1","call_id":"c1","name":"t","arguments":"{{\"n\":{l}}}"}}],"usage":{{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}}"#
                )
            },
            true,
        ),
    ];

    for &(dialect, build_body, stringified_args) in dialects {
        for lexeme in LEXEMES {
            let body = build_body(lexeme);
            let handle = ChatOperation(dialect)
                .read_response(crate::codec::test_host::HOST, body.as_bytes())
                .unwrap_or_else(|_| panic!("{dialect}: response reads ({lexeme})"));
            let TranslatedResponse::Json(wire) =
                handle.write_ingress_response(crate::codec::test_host::HOST, dialect, true)
            else {
                panic!("{dialect}: writer produces JSON ({lexeme})");
            };
            let written = crate::codec::json::to_string(&wire).expect("response writes");
            let tree = tree_lexeme(lexeme);
            let needle = if stringified_args {
                format!(r#"\"n\":{lexeme}"#)
            } else {
                format!(r#""input":{{"n":{tree}}}"#)
            };
            assert!(
                written.contains(&needle),
                "{dialect} ({lexeme}): {needle} in {written}"
            );
        }
    }
}
