use super::*;

#[test]
fn buffered_rejects_malformed_and_unfinished_statuses() {
    for status in [
        serde_json::json!(7),
        serde_json::json!("unknown"),
        serde_json::json!("cancelled"),
        serde_json::json!("queued"),
        serde_json::json!("in_progress"),
    ] {
        assert!(ResponsesReader
            .read_response(
                crate::codec::test_host::HOST,
                &serde_json::json!({"status":status,"output":[]})
            )
            .is_err());
    }
}

#[test]
fn buffered_explicit_error_does_not_need_failed_status() {
    let err = ResponsesReader
        .read_response(
            crate::codec::test_host::HOST,
            &serde_json::json!({"output":[],"error":{"code":"insufficient_quota"}}),
        )
        .expect_err("explicit provider failure");
    assert_eq!(err.provider_signal.as_deref(), Some("insufficient_quota"));
}

#[test]
fn buffered_rejects_malformed_modeled_content() {
    for content in [
        serde_json::json!({}),
        serde_json::json!(null),
        serde_json::json!([{"type":"output_text","text":"prefix"},{"type":"output_text","text":7}]),
        serde_json::json!([{"type":"refusal","refusal":false}]),
    ] {
        assert!(ResponsesReader.read_response(crate::codec::test_host::HOST, &serde_json::json!({"status":"completed","output":[{"type":"message","content":content}]})).is_err());
    }
}

#[test]
fn truncated_usage_keeps_complete_hosted_tool_counts() {
    let body = serde_json::json!({"usage":{"input_tokens":10,"output_tokens":4},"tool_usage":{"image_gen":{"output_tokens":8}}});
    let expected = ResponsesReader
        .recover_response_usage(&body)
        .expect("whole usage");
    let tail = br#"{"tool_usage":{"image_gen":{"output_tokens":8}},"usage":{"input_tokens":10,"output_tokens":4},"incomplete":"#;
    let recovered = ResponsesReader
        .recover_truncated_usage(tail)
        .expect("prefix usage");
    assert_eq!(recovered, expected);
}

#[test]
fn buffered_tool_arguments_keep_embedded_json_and_invalid_text() {
    for arguments in ["{\"nested\":{\"x\":[1,2]}}", "not json"] {
        let response = ResponsesReader.read_response(crate::codec::test_host::HOST, &serde_json::json!({"status":"completed","output":[{"type":"function_call","name":"tool","arguments":arguments}]})).expect("arguments retained");
        let crate::codec::ir::IrBlock::ToolUse { input, .. } = &response.content[0] else {
            panic!("tool call")
        };
        let expected = crate::codec::json::parse::<crate::codec::json::Value>(arguments.as_bytes())
            .unwrap_or_else(|_| crate::codec::json::Value::from(arguments));
        assert_eq!(input.to_tree(), expected);
    }
}
