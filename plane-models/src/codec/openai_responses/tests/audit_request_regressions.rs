// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;
use serde_json::json;

#[test]
fn invalid_function_results_are_rejected_at_ingress() {
    for output in [json!(null), json!({"answer":42}), json!(42), json!(true)] {
        assert!(
            ResponsesReader
                .read_request(&json!({"input":[
                    {"type":"function_call_output","call_id":"c1","output":output}
                ]}))
                .is_err(),
            "invalid output {output}"
        );
    }
    for call_id in [json!(null), json!(""), json!(42)] {
        assert!(
            ResponsesReader
                .read_request(&json!({"input":[
                    {"type":"function_call_output","call_id":call_id,"output":"ok"}
                ]}))
                .is_err(),
            "invalid call id {call_id}"
        );
    }
    for item in [
        json!({"type":"function_call_output","call_id":"c1"}),
        json!({"type":"function_call_output","output":"ok"}),
    ] {
        assert!(ResponsesReader
            .read_request(&json!({"input":[item]}))
            .is_err());
    }
    for output in [
        json!(""),
        json!([]),
        json!([{ "type":"input_text", "text":"ok" }]),
    ] {
        assert!(ResponsesReader
            .read_request(&json!({"input":[
                {"type":"function_call_output","call_id":"c1","output":output}
            ]}))
            .is_ok());
    }
}

#[test]
fn explicit_invalid_output_limits_do_not_become_defaults() {
    for limit in [
        json!(0),
        json!(-1),
        json!(4294967296_u64),
        json!(1.5),
        json!("8"),
        json!(true),
    ] {
        assert!(
            ResponsesReader
                .read_request(&json!({"input":"hi","max_output_tokens":limit}))
                .is_err(),
            "invalid limit {limit}"
        );
    }
    for limit in [1_u32, u32::MAX] {
        let ir = ResponsesReader
            .read_request(&json!({"input":"hi","max_output_tokens":limit}))
            .unwrap();
        assert_eq!(ir.max_tokens, Some(limit));
    }
    assert_eq!(
        ResponsesReader
            .read_request(&json!({"input":"hi","max_output_tokens":null}))
            .unwrap()
            .max_tokens,
        None
    );
}

#[test]
fn assistant_history_keeps_file_and_url_annotations() {
    let annotations = json!([
        {"type":"url_citation","url":"https://example.test/doc","title":"Doc","start_index":0,"end_index":5},
        {"type":"file_citation","file_id":"file_abc","filename":"reference.pdf","index":0},
        {"type":"container_file_citation","file_id":"file_container","filename":"result.txt","container_id":"container_1","start_index":0,"end_index":5},
        {"type":"file_path","file_id":"file_path","index":0}
    ]);
    let part = json!({"type":"output_text","text":"claim","annotations":annotations});
    for item in [
        part.clone(),
        json!({"type":"message","role":"assistant","content":[part]}),
    ] {
        let ir = ResponsesReader
            .read_request(&json!({"input":[item]}))
            .unwrap();
        let crate::codec::ir::IrBlock::Text { citations, .. } = &ir.messages[0].content[0] else {
            panic!("text block");
        };
        assert_eq!(citations.len(), 4);
        let file = citations
            .iter()
            .find_map(|c| {
                c.file
                    .as_ref()
                    .filter(|f| f.file_id.as_deref() == Some("file_abc"))
            })
            .unwrap();
        assert_eq!(file.filename.as_deref(), Some("reference.pdf"));
        assert_eq!(file.index, Some(0));
        let written = ResponsesWriter.write_request(crate::codec::test_host::HOST, &ir);
        let actual = written["input"][0]["content"][0]["annotations"]
            .as_array()
            .unwrap();
        for annotation in annotations.as_array().unwrap() {
            assert!(
                actual.contains(annotation),
                "missing {annotation}: {actual:?}"
            );
        }
    }
}

#[test]
fn unsupported_input_items_report_their_wire_path() {
    let (_, paths) = crate::codec::drops::scope(
        crate::codec::drops::Seam {
            direction: crate::codec::drops::Direction::Request,
            ingress: "responses",
            egress: "chat",
        },
        || {
            ResponsesReader
                .read_request(&json!({"input":[
                    {"type":"item_reference","id":"msg_previous"},
                    {"role":"user","content":"hi"}
                ]}))
                .unwrap()
        },
    );
    assert_eq!(paths, vec!["input[].type=item_reference"]);
}

#[test]
fn request_passthrough_and_schema_values_remain_exact() {
    let body = json!({"input":"hi", "model":"m", "text":{"verbosity":"low"},
        "custom_extension":{"large_integer":18446744073709551615_u64,"nested":[null,true,"value"]},
        "tools":[{"type":"function","name":"f","parameters":{"type":"object","properties":{"x":{"type":"integer"}}}}]});
    let ir = ResponsesReader.read_request(&body).unwrap();
    assert_eq!(
        ir.extra.get("custom_extension"),
        body.get("custom_extension")
    );
    assert_eq!(ir.extra.get("model"), body.get("model"));
    assert_eq!(ir.extra.get("text"), body.get("text"));
    assert_eq!(ir.tools[0].input_schema, body["tools"][0]["parameters"]);
}
