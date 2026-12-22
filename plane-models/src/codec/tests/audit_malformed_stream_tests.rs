// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::StreamTranslate;
use crate::codec::test_host::HOST;

#[test]
fn malformed_sse_aborts_before_later_content_and_success() {
    // Exercise both borrowed input and a malformed frame split across feeds.
    for split in [false, true] {
        let mut stream = StreamTranslate::new("anthropic", "openai").unwrap();
        let opening = stream.feed(HOST, br#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"visible prefix"},"finish_reason":null}]}

"#);
        assert!(String::from_utf8(opening)
            .unwrap()
            .contains("visible prefix"));
        if split {
            assert!(stream.feed(HOST, b"data: {broken").is_empty());
        }
        let mut input = if split {
            b"\n\n".to_vec()
        } else {
            b"data: {broken\n\n".to_vec()
        };
        input.extend_from_slice(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"must not appear\"},\"finish_reason\":\"stop\"}]}\n\n");
        // A malformed OpenAI Chat frame is the caller's terminal failure at once; the far end
        // stays open only for its usage (0de204de, fail_chat_stream).
        let failed = String::from_utf8(stream.feed(HOST, &input)).unwrap();
        assert_eq!(failed.matches("event: error\n").count(), 1, "{failed}");
        assert!(!failed.contains("message_stop"), "{failed}");
        assert!(!failed.contains("must not appear"), "{failed}");
        assert!(stream.local_encoding_failure());
        assert!(stream.buf.is_empty());
        assert!(stream.feed(HOST, b"data: {}\n\n").is_empty());
        let tail = String::from_utf8(stream.finish(HOST)).unwrap();
        assert!(!tail.contains("event: error"), "one terminal only: {tail}");
        assert!(!tail.contains("message_stop"), "{tail}");
        assert!(!tail.contains("must not appear"), "{tail}");
    }
}

#[test]
fn malformed_eventstream_json_aborts_before_later_success() {
    let mut stream = StreamTranslate::new("anthropic", "bedrock").unwrap();
    let mut bytes = crate::codec::eventstream::encode_frame("contentBlockDelta", b"{broken");
    bytes.extend_from_slice(&crate::codec::eventstream::encode_frame(
        "messageStop",
        br#"{"stopReason":"end_turn"}"#,
    ));
    assert!(stream.feed(HOST, &bytes).is_empty());
    assert!(stream.aborted());
    let tail = String::from_utf8(stream.finish(HOST)).unwrap();
    assert!(tail.contains("error"), "{tail}");
    assert!(!tail.contains("message_stop"), "{tail}");
}

#[test]
fn comments_and_empty_sse_data_are_not_malformed_json() {
    let mut stream = StreamTranslate::new("anthropic", "openai").unwrap();
    assert!(stream
        .feed(HOST, b": keepalive\n\ndata: \n\ndata: [DONE]\n\n")
        .is_empty());
    assert!(!stream.aborted());
}

#[test]
fn invalid_utf8_sse_aborts_translated_non_chat_streams() {
    for (ingress, egress) in [
        ("openai", "anthropic"),
        ("anthropic", "gemini"),
        ("openai", "responses"),
        ("openai", "cohere"),
    ] {
        let mut stream = StreamTranslate::new(ingress, egress).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"event: content_block_delta\ndata: \xff\xfe\n\n");
        bytes.extend_from_slice(
            b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        );
        bytes.extend_from_slice(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
        let _ = stream.feed(HOST, &bytes);
        assert!(
            stream.aborted(),
            "invalid UTF-8 must abort {egress}->{ingress}"
        );
        let tail = String::from_utf8(stream.finish(HOST)).unwrap();
        assert!(
            tail.contains("error"),
            "{egress}->{ingress} must finish with error: {tail}"
        );
    }
}

#[test]
fn post_terminal_anthropic_frames_cannot_overwrite_settled_usage() {
    let settled = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let post_terminal = concat!(
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
    );
    for (ingress, egress) in [("anthropic", "anthropic"), ("openai", "anthropic")] {
        // Both same-chunk and follow-up-chunk post-terminal frames must leave settled usage intact.
        for same_chunk in [true, false] {
            let mut stream = if ingress == egress {
                StreamTranslate::new_same_proto(egress).unwrap()
            } else {
                StreamTranslate::new(ingress, egress).unwrap()
            };
            if same_chunk {
                let mut both = Vec::from(settled.as_bytes());
                both.extend_from_slice(post_terminal.as_bytes());
                let _ = stream.feed(HOST, &both);
            } else {
                let _ = stream.feed(HOST, settled.as_bytes());
                let _ = stream.feed(HOST, post_terminal.as_bytes());
            }
            let _ = stream.finish(HOST);
            let usage = stream.usage().expect("settled usage");
            assert_eq!(
                (usage.input_tokens, usage.output_tokens),
                (12, 42),
                "{egress}->{ingress} same_chunk={same_chunk}: post-terminal delta overwrote usage"
            );
        }
    }
}

#[test]
fn post_terminal_bedrock_and_cohere_frames_cannot_overwrite_settled_usage() {
    // Cohere message-end seals usage on both same-protocol and translated paths.
    let cohere_end = concat!(
        "event: message-end\n",
        "data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"tokens\":{\"input_tokens\":15,\"output_tokens\":30}}}}\n\n",
    );
    let cohere_late = concat!(
        "event: message-end\n",
        "data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"tokens\":{\"input_tokens\":1,\"output_tokens\":2}}}}\n\n",
    );
    for ingress in ["cohere", "openai"] {
        let mut stream = if ingress == "cohere" {
            StreamTranslate::new_same_proto("cohere").unwrap()
        } else {
            StreamTranslate::new(ingress, "cohere").unwrap()
        };
        let _ = stream.feed(HOST, cohere_end.as_bytes());
        let _ = stream.feed(HOST, cohere_late.as_bytes());
        let _ = stream.finish(HOST);
        let usage = stream.usage().expect("cohere usage");
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (15, 30),
            "cohere->{ingress}"
        );
    }

    // Bedrock metadata seals usage on both same-protocol and translated paths.
    let mut bedrock =
        crate::codec::eventstream::encode_frame("messageStop", br#"{"stopReason":"end_turn"}"#);
    bedrock.extend_from_slice(&crate::codec::eventstream::encode_frame(
        "metadata",
        br#"{"usage":{"inputTokens":20,"outputTokens":40,"totalTokens":60}}"#,
    ));
    let bedrock_late = crate::codec::eventstream::encode_frame(
        "metadata",
        br#"{"usage":{"inputTokens":1,"outputTokens":2,"totalTokens":3}}"#,
    );
    for ingress in ["bedrock", "openai"] {
        let mut stream = if ingress == "bedrock" {
            StreamTranslate::new_same_proto("bedrock").unwrap()
        } else {
            StreamTranslate::new(ingress, "bedrock").unwrap()
        };
        let _ = stream.feed(HOST, &bedrock);
        let _ = stream.feed(HOST, &bedrock_late);
        let _ = stream.finish(HOST);
        let usage = stream.usage().expect("bedrock usage");
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (20, 40),
            "bedrock->{ingress}"
        );
    }
}
