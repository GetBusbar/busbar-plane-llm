//! AG-UI 1.0 run-input and lifecycle fixtures. The SDK's producer verifier checks ordering
//! and identity across events, independently of the plane's implementation.
use super::*;
use crate::codec::{ir::*, test_host::HOST};
use agui_sdk::pipeline::verify::ProducerVerifier;
use serde_json::{json, Value};

#[test]
fn run_input_is_chat_ir_and_reaches_every_provider_reader_writer_pair() {
    let body: Value = serde_json::from_str(include_str!("run.json")).unwrap();
    let ir = reader::read(&body).unwrap();
    assert_eq!(ir.system, [IrBlock::text("Be brief.")]);
    assert_eq!(
        ir.messages[0].content,
        [
            IrBlock::text("City: Seattle"),
            IrBlock::text(r#"{"units":"metric"}"#)
        ]
    );
    assert_eq!(ir.messages[1].content, [IrBlock::text("Weather?")]);
    assert_eq!(ir.tools[0].name, "weather");
    for provider in crate::codec::DECLS {
        let target = proto_codec::protocol_for(provider.name).unwrap();
        let written = target
            .writer()
            .try_write_request_for_lane(HOST, &ir, "model", &Default::default())
            .unwrap();
        assert!(
            written.to_string().contains("Weather?"),
            "{}",
            provider.name
        );
    }
}

#[test]
fn tool_finish_is_valid_agui_and_includes_normalized_usage() {
    let body: Value = serde_json::from_str(include_str!("run.json")).unwrap();
    let mut verifier = ProducerVerifier::for_input(&serde_json::from_value(body.clone()).unwrap());
    let response = IrResponse {
        request_echo: Some(body),
        content: vec![
            IrBlock::text("Looking."),
            IrBlock::ToolUse {
                id: "call".into(),
                name: "weather".into(),
                input: crate::codec::ir::json::RawJson::empty_object(),
                thought_signature: Some("signed".into()),
                cache_control: None,
            },
        ],
        stop_reason: Some(IrStopReason::ToolUse),
        usage: IrUsage {
            input_tokens: 2,
            cache_read_input_tokens: Some(3),
            output_tokens: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let bytes =
        proto_stream::StreamTranslate::synthesize_from_response(HOST, NAME, &response, 8192)
            .unwrap();
    let events: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for e in &events {
        verifier
            .check(&serde_json::from_value(e.clone()).unwrap())
            .unwrap();
    }
    assert_eq!(events[0]["parentRunId"], "run-1");
    assert!(events
        .iter()
        .any(|e| e["type"] == "REASONING_ENCRYPTED_VALUE"
            && e["entityId"] == "call"
            && e["encryptedValue"] == "signed"));
    let last = events.last().unwrap();
    assert_eq!(last["type"], "RUN_FINISHED");
    assert_eq!(last["runId"], "run-2");
    assert_eq!(last["outcome"]["pendingToolCallIds"], json!(["call"]));
    assert_eq!(last["usage"][0]["totalTokens"], 9);
}

#[test]
fn gemini_tool_prompt_tokens_are_included_in_ag_ui_input_and_total() {
    let body: Value = serde_json::from_str(include_str!(
        "../tests/proto/golden/vendor/resp_g2g_vertex_grounding.json"
    ))
    .unwrap();
    let mut response = proto_codec::protocol_for("gemini")
        .unwrap()
        .reader()
        .read_response(HOST, &body)
        .unwrap();
    response.request_echo = Some(serde_json::from_str(include_str!("run.json")).unwrap());
    let bytes =
        proto_stream::StreamTranslate::synthesize_from_response(HOST, NAME, &response, 65536)
            .unwrap();
    let finish: Value = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str::<Value>(data).unwrap())
        .find(|event| event["type"] == "RUN_FINISHED")
        .unwrap();
    assert_eq!(finish["usage"][0]["inputTokens"], 50);
    assert_eq!(finish["usage"][0]["outputTokens"], 172);
    assert_eq!(finish["usage"][0]["totalTokens"], 222);
}

#[test]
fn malformed_known_fields_refuse_and_unknown_material_is_audited() {
    let mut body = json!({"threadId":"t","runId":"r","messages":[],"extraMinorField":1});
    let (result, paths) = drops::scope(
        drops::Seam {
            direction: drops::Direction::Request,
            ingress: NAME,
            egress: "openai",
        },
        || reader::read(&body),
    );
    assert!(result.is_ok());
    assert!(paths.iter().any(|p| p.contains("extraMinorField")));
    body["protocolVersion"] = "2.0".into();
    assert!(reader::read(&body).is_err());
    body["protocolVersion"] = "1.0".into();
    body["messages"] = json!([{"id":"u","role":"user","content":false}]);
    assert!(reader::read(&body).is_err());
}

#[test]
fn resume_and_activity_are_dropped_while_reasoning_and_tool_history_survive() {
    let body = json!({"protocolVersion":"1.1","threadId":"t","runId":"r",
    "resume":[{"interruptId":"i","status":"resolved","payload":"ok"}],
    "messages":[
        {"id":"activity","role":"activity","activityType":"status","content":{}},
        {"id":"thought","role":"reasoning","content":"Checking","encryptedValue":"signed"},
        {"id":"a","role":"assistant","toolCalls":[{"id":"c","type":"function","function":{"name":"read","arguments":"{}"},"encryptedValue":"tool-sig"}]},
        {"id":"tool","role":"tool","toolCallId":"c","content":"unavailable","error":"failed"}
    ]});
    let (result, paths) = drops::scope(
        drops::Seam {
            direction: drops::Direction::Request,
            ingress: NAME,
            egress: "gemini",
        },
        || reader::read(&body),
    );
    let ir = result.unwrap();
    assert!(paths.iter().any(|p| p == "resume"));
    assert!(paths.iter().any(|p| p == "messages[].activity"));
    assert!(
        matches!(&ir.messages[0].content[0], IrBlock::Thinking{signature:Some(s),..} if s=="signed")
    );
    assert!(
        matches!(&ir.messages[1].content[0], IrBlock::ToolUse{thought_signature:Some(s),..} if s=="tool-sig")
    );
    assert!(
        matches!(&ir.messages[2].content[0], IrBlock::ToolResult{tool_use_id,is_error:true,..} if tool_use_id=="c")
    );
}

#[test]
fn live_tool_signature_and_identity_survive_provider_translation() {
    let mut stream = proto_stream::StreamTranslate::new(NAME, "gemini").unwrap();
    stream.set_request_echo(&json!({"threadId":"t","runId":"r","messages":[]}));
    let frame = b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{}},\"thoughtSignature\":\"opaque\"}]},\"finishReason\":\"STOP\"}]}\n\n";
    let mut bytes = stream.feed(HOST, frame);
    bytes.extend(stream.finish(HOST));
    let events: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let call = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_START")
        .unwrap();
    let sig = events
        .iter()
        .find(|e| e["type"] == "REASONING_ENCRYPTED_VALUE")
        .unwrap();
    assert_eq!(sig["entityId"], call["toolCallId"]);
    assert_eq!(sig["subtype"], "tool-call");
    assert_eq!(sig["encryptedValue"], "opaque");
    assert_eq!(
        events.last().unwrap()["outcome"]["pendingToolCallIds"][0],
        call["toolCallId"]
    );
}

#[test]
fn tool_starts_past_the_stream_block_limit_refuse() {
    let protocol = proto_codec::protocol_for(NAME).unwrap();
    let writer = protocol.writer();
    let start = IrStreamEvent::BlockStart {
        index: 0,
        block: IrBlockMeta::ToolUse {
            id: "c".into(),
            name: "weather".into(),
        },
        refusal: false,
    };
    for _ in 0..MAX_STREAM_BLOCKS {
        writer
            .try_write_response_events(HOST, &start)
            .expect("within the limit");
    }
    let error = writer
        .try_write_response_events(HOST, &start)
        .expect_err("one tool start past the limit");
    assert_eq!(
        error.provider_signal.as_deref(),
        Some("tool calls exceeded the stream block limit")
    );
}

/// Text around a tool call is two text blocks, so two AG-UI messages: each TEXT_MESSAGE_START names
/// its own messageId, each content and end event names its own block's, and the tool call's parent
/// is the text message before it (a shared id made a client applier push a duplicate message).
#[test]
fn each_text_block_is_its_own_message() {
    let response = IrResponse {
        request_echo: Some(json!({"threadId":"t","runId":"r","messages":[]})),
        content: vec![
            IrBlock::text("Looking."),
            IrBlock::ToolUse {
                id: "call".into(),
                name: "weather".into(),
                input: crate::codec::ir::json::RawJson::empty_object(),
                thought_signature: None,
                cache_control: None,
            },
            IrBlock::text("Done."),
        ],
        stop_reason: Some(IrStopReason::EndTurn),
        ..Default::default()
    };
    let bytes =
        proto_stream::StreamTranslate::synthesize_from_response(HOST, NAME, &response, 8192)
            .unwrap();
    let events: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let ids = |kind: &str| -> Vec<Value> {
        events
            .iter()
            .filter(|e| e["type"] == kind)
            .map(|e| e["messageId"].clone())
            .collect()
    };
    let starts = ids("TEXT_MESSAGE_START");
    assert_eq!(starts.len(), 2, "{events:?}");
    assert_ne!(starts[0], starts[1], "each text message has its own id");
    assert_eq!(ids("TEXT_MESSAGE_END"), starts);
    let content = ids("TEXT_MESSAGE_CONTENT");
    assert!(!content.is_empty() && content.iter().all(|id| starts.contains(id)));
    let text_of = |id: &Value| -> String {
        events
            .iter()
            .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT" && e["messageId"] == *id)
            .filter_map(|e| e["delta"].as_str())
            .collect()
    };
    assert_eq!(text_of(&starts[0]), "Looking.");
    assert_eq!(text_of(&starts[1]), "Done.");
    let call = events
        .iter()
        .find(|e| e["type"] == "TOOL_CALL_START")
        .unwrap();
    assert_eq!(call["parentMessageId"], starts[0]);
}
