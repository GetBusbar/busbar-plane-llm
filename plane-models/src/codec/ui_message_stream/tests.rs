//! Vercel AI SDK UI Message Stream v1. The input is a useChat tool continuation.
//! The text fixture uses the SSE chunk shapes in the AI SDK stream protocol.
use super::*;
use crate::codec::{ir::*, test_host::HOST};
use serde_json::{json, Value};

#[test]
fn completed_tool_history_replays_with_its_id_and_signature() {
    let body: Value = serde_json::from_str(include_str!("chat.json")).unwrap();
    let (result, paths) = drops::scope(
        drops::Seam {
            direction: drops::Direction::Request,
            ingress: NAME,
            egress: "gemini",
        },
        || reader::read(&body),
    );
    let ir = result.unwrap();
    assert!(paths.iter().any(|p| p == "messages[].parts[].data-panel"));
    assert!(
        matches!(&ir.messages[1].content[0],IrBlock::ToolUse{id,name,thought_signature:Some(s),..} if id=="c" && name=="weather" && s=="signed")
    );
    assert!(
        matches!(&ir.messages[2].content[0],IrBlock::ToolResult{tool_use_id,is_error:false,..} if tool_use_id=="c")
    );
    let mut invalid = body;
    invalid["messages"][1]["parts"][0]["state"] = "approval-requested".into();
    assert!(reader::read(&invalid).is_err());
}

#[test]
fn step_boundaries_replay_tool_results_before_the_next_assistant_turn() {
    let body = json!({"messages":[{"id":"a","role":"assistant","parts":[
        {"type":"step-start"},
        {"type":"tool-first","toolCallId":"a","state":"output-available","input":{},"output":1},
        {"type":"step-start"},
        {"type":"dynamic-tool","toolName":"second","toolCallId":"b","state":"output-error",
         "input":{},"errorText":"failed"},
        {"type":"step-start"},
        {"type":"text","text":"done"}
    ]}]});
    let messages = reader::read(&body).unwrap().messages;
    assert_eq!(messages.len(), 5);
    for (step, id) in [(0, "a"), (2, "b")] {
        assert_eq!(messages[step].role, IrRole::Assistant);
        assert!(
            matches!(&messages[step].content[..], [IrBlock::ToolUse { id: call, .. }] if call == id)
        );
        assert_eq!(messages[step + 1].role, IrRole::Tool);
        assert!(
            matches!(&messages[step + 1].content[..], [IrBlock::ToolResult { tool_use_id, .. }] if tool_use_id == id)
        );
    }
    assert_eq!(messages[4].content, [IrBlock::text("done")]);
}

#[test]
fn fragmented_provider_stream_continues_last_message_and_audits_usage() {
    let body: Value = serde_json::from_str(include_str!("chat.json")).unwrap();
    let mut t = proto_stream::StreamTranslate::new(NAME, "openai").unwrap();
    t.set_request_echo(&body);
    let wire=concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n",
        "data: [DONE]\n\n");
    let mut bytes = Vec::new();
    for fragment in wire.as_bytes().chunks(7) {
        bytes.extend(t.feed(HOST, fragment));
    }
    bytes.extend(t.finish(HOST));
    let wire = std::str::from_utf8(&bytes).unwrap();
    assert!(wire.ends_with("data: [DONE]\n\n"));
    let events: Vec<Value> = wire
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|l| *l != "[DONE]")
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "start",
            "start-step",
            "text-start",
            "text-delta",
            "text-end",
            "finish-step",
            "finish"
        ]
    );
    assert_eq!(events[0]["messageId"], "a");
    assert_eq!(events[2]["id"], events[3]["id"]);
    assert_eq!(events[4]["id"], events[3]["id"]);
    assert_eq!(events[3]["delta"], "Hello");
    assert_eq!(events[6]["finishReason"], "stop");
    assert!(t.dropped().iter().any(|p| p == "usage"));
    assert_eq!(t.usage().unwrap().output_tokens, 1);
    assert_eq!(CALLER.headers, &[("x-vercel-ai-ui-message-stream", "v1")]);
}

#[test]
fn buffered_tool_call_yields_parsed_input_and_replay_metadata() {
    let response = IrResponse {
        content: vec![IrBlock::ToolUse {
            id: "c".into(),
            name: "weather".into(),
            input: crate::codec::ir::json::RawJson::empty_object(),
            thought_signature: Some("signature".into()),
            cache_control: None,
        }],
        stop_reason: Some(IrStopReason::ToolUse),
        ..Default::default()
    };
    let bytes =
        proto_stream::StreamTranslate::synthesize_from_response(HOST, NAME, &response, 8192)
            .unwrap();
    let chunk: Value = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|l| serde_json::from_str(l.strip_prefix("data: ")?).ok())
        .find(|v: &Value| v["type"] == "tool-input-available")
        .unwrap();
    assert_eq!(chunk["input"], json!({}));
    assert_eq!(
        chunk["providerMetadata"]["busbar"]["signature"],
        "signature"
    );
}

#[test]
fn truncated_provider_stream_ends_in_a_ui_error() {
    let mut stream = proto_stream::StreamTranslate::new(NAME, "openai").unwrap();
    let frame = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"unfinished\"},\"finish_reason\":null}]}\n\n";
    let mut bytes = stream.feed(HOST, frame);
    bytes.extend(stream.finish(HOST));
    let wire = std::str::from_utf8(&bytes).unwrap();
    assert!(stream.aborted());
    assert!(wire.contains("\"type\":\"error\""));
    assert!(!wire.contains("\"type\":\"finish\""));
    assert!(wire.ends_with("data: [DONE]\n\n"));
}

#[test]
fn over_limit_tool_arguments_emit_one_native_error() {
    let protocol = proto_codec::protocol_for(NAME).unwrap();
    let writer = protocol.writer();
    writer.set_translate_cap(2);
    let start = IrStreamEvent::BlockStart {
        index: 0,
        block: IrBlockMeta::ToolUse {
            id: "c".into(),
            name: "weather".into(),
        },
        refusal: false,
    };
    writer.try_write_response_events(HOST, &start).unwrap();
    let error = writer
        .try_write_response_events(
            HOST,
            &IrStreamEvent::BlockDelta {
                index: 0,
                delta: IrDelta::InputJsonDelta("123".into()),
            },
        )
        .unwrap_err();
    let (event, chunk) = writer.encoding_error_frame(HOST, &error).unwrap();
    assert!(event.is_empty());
    assert_eq!(chunk["type"], "error");
    assert!(chunk["errorText"]
        .as_str()
        .unwrap()
        .contains("translation limit"));
    assert!(writer
        .try_write_response_events(HOST, &IrStreamEvent::MessageStop)
        .unwrap()
        .is_empty());
}

#[test]
fn a_reopened_tool_part_releases_what_it_held_from_the_limit() {
    let protocol = proto_codec::protocol_for(NAME).unwrap();
    let writer = protocol.writer();
    writer.set_translate_cap(4);
    let start = IrStreamEvent::BlockStart {
        index: 0,
        block: IrBlockMeta::ToolUse {
            id: "c".into(),
            name: "weather".into(),
        },
        refusal: false,
    };
    let delta = IrStreamEvent::BlockDelta {
        index: 0,
        delta: IrDelta::InputJsonDelta("123".into()),
    };
    for _ in 0..3 {
        writer.try_write_response_events(HOST, &start).unwrap();
        writer
            .try_write_response_events(HOST, &delta)
            .expect("only the reopened part's input is held");
    }
}
