// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Wave 2, slice A: the codec's hot paths build no document tree. A translated stream reads its
//! content frames where they lie (CRIT-01), a buffered answer is read over its own bytes (CRIT-03),
//! and removing the usage member a caller never asked for reads no chunk through serde (HIGH-02).

use std::borrow::Cow;

use crate::codec::proto_codec::{answer_tree_count, protocol_for, AnswerDoc, TreeCell};
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::registry::{PROTO_ANTHROPIC, PROTO_COHERE, PROTO_OPENAI, PROTO_RESPONSES};
use crate::common::TestHost;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

const ANTHROPIC_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_w2\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n";

/// Every Anthropic frame a turn's content is made of; none of them reports usage.
const ANTHROPIC_CONTENT: [&str; 9] = [
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: ping\ndata: {\"type\":\"ping\"}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"alpha\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"beta\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_w2\",\"name\":\"lookup\",\"input\":{}}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\"}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"1}\"}}\n\n",
    "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
];

const ANTHROPIC_END: &str = "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":20}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// CRIT-01: an OpenAI caller streaming from an Anthropic far end.
#[test]
fn anthropic_to_openai_content_frames_build_no_dom() {
    let mut stream = StreamTranslate::new(PROTO_OPENAI, PROTO_ANTHROPIC).expect("a crossing");
    let mut wire = stream.feed(HOST, ANTHROPIC_START.as_bytes());
    let opened = stream.decode_calls.get();
    for frame in ANTHROPIC_CONTENT {
        wire.extend(stream.feed(HOST, frame.as_bytes()));
        assert_eq!(
            stream.decode_calls.get(),
            opened,
            "a content frame built a tree: {frame}"
        );
    }
    wire.extend(stream.feed(HOST, ANTHROPIC_END.as_bytes()));
    wire.extend(stream.finish(HOST));

    let text = String::from_utf8(wire).expect("the caller's stream is UTF-8");
    for said in ["alpha", "beta", "lookup"] {
        assert!(text.contains(said), "{said} is translated: {text}");
    }
    let usage = stream.usage().expect("the stream reports usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (10, 20));
}

/// CRIT-01: an Anthropic caller streaming from an OpenAI far end, whose usage frames are read where
/// they lie as well.
#[test]
fn openai_to_anthropic_stream_frames_build_no_dom() {
    let content = [
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}],"usage":null}"#,
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"alpha"},"finish_reason":null}],"usage":null}"#,
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"content":"beta"},"finish_reason":null}]}"#,
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_w2","type":"function","function":{"name":"lookup","arguments":""}}]},"finish_reason":null}]}"#,
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"q\":1}"}}]},"finish_reason":null}]}"#,
    ];
    let end = [
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":null}"#,
        r#"{"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":20,"total_tokens":30}}"#,
    ];
    let mut stream = StreamTranslate::new(PROTO_ANTHROPIC, PROTO_OPENAI).expect("a crossing");
    let mut wire = Vec::new();
    for data in content.into_iter().chain(end) {
        wire.extend(stream.feed(HOST, format!("data: {data}\n\n").as_bytes()));
        assert_eq!(
            stream.decode_calls.get(),
            0,
            "a chat chunk built a tree: {data}"
        );
    }
    wire.extend(stream.feed(HOST, b"data: [DONE]\n\n"));
    wire.extend(stream.finish(HOST));

    let text = String::from_utf8(wire).expect("the caller's stream is UTF-8");
    for said in ["alpha", "beta", "lookup"] {
        assert!(text.contains(said), "{said} is translated: {text}");
    }
    let usage = stream.usage().expect("the stream reports usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (10, 20));
}

/// Each buffered answer CRIT-03 names; every one reports 3 in and 1 out.
const ANSWERS: [(&str, &str); 3] = [
    (
        PROTO_ANTHROPIC,
        r#"{"id":"msg_w2","type":"message","role":"assistant","model":"claude","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}"#,
    ),
    (
        PROTO_RESPONSES,
        r#"{"id":"resp_w2","object":"response","created_at":0,"status":"completed","model":"gpt-4o","output":[{"type":"message","id":"msg_w2","status":"completed","role":"assistant","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}"#,
    ),
    (
        PROTO_COHERE,
        r#"{"id":"c_w2","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]},"usage":{"billed_units":{"input_tokens":3,"output_tokens":1},"tokens":{"input_tokens":3,"output_tokens":1}}}"#,
    ),
];

/// CRIT-03: the crossing read of a buffered answer leaves its bridge tree unbuilt.
#[test]
fn buffered_answers_are_read_over_their_bytes() {
    for (dialect, body) in ANSWERS {
        let cell = TreeCell::new();
        answer_tree_count::reset();
        let answer = AnswerDoc::read(body.as_bytes(), &cell)
            .expect("one JSON document")
            .masked(dialect);
        let ir = protocol_for(dialect)
            .expect("a chat dialect")
            .reader()
            .read_response_doc(HOST, answer)
            .expect("the answer reads");
        assert!(cell.get().is_none(), "{dialect}: a tree was built");
        assert_eq!(answer_tree_count::builds(), 0, "{dialect}: a whole tree");
        assert_eq!(ir.content.len(), 1, "{dialect}: the answer's one block");
        assert_eq!(
            (ir.usage.input_tokens, ir.usage.output_tokens),
            (3, 1),
            "{dialect}: the answer bills what it reported"
        );
    }
}

/// A same-dialect chat stream whose caller did not ask for usage.
fn opted_out() -> StreamTranslate {
    let mut stream = StreamTranslate::new_same_proto(PROTO_OPENAI).expect("a dialect");
    stream.set_client_include_usage(false);
    stream
}

/// HIGH-02: no counter sees a serde validity read, so the stream's own source is held to having
/// none.
#[test]
fn the_stream_translator_reads_no_chunk_through_serde_for_validity() {
    let source = include_str!("../codec/ir/proto_stream.rs");
    assert!(!source.contains("IgnoredAny"));
}
