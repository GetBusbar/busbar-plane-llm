// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Wave 1, slice C: content nested past the plane's JSON bound never makes a delivered
//! same-dialect answer unbilled (CRIT-06), and what the codec stages is wiped when it is released
//! (HIGH-08, MED-03).

use crate::codec::proto_stream::StreamTranslate;
use crate::codec::usage_tail::isolate_tail_usage_object;
use crate::common::TestHost;
use crate::exchange::reply::relay::{End, Fed, Relay, RelayCtx};
use crate::sdk::operation::OpVerb;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

/// Past the plane's bound of 128 nested containers.
const DEEP: usize = 150;

fn nested(depth: usize, inside: &str) -> String {
    format!("{}{inside}{}", "[".repeat(depth), "]".repeat(depth))
}

/// Relay a same-dialect whole chat answer in `step`-byte pieces: the bytes the caller got, and how
/// it ended.
fn relay_whole(protocol: &str, body: &str, step: usize, cap: usize) -> (Vec<u8>, End) {
    let handler = crate::codec::DECLS
        .iter()
        .find(|decl| decl.name == protocol)
        .and_then(|decl| decl.handler)
        .and_then(|handler| handler.operation_handler(OpVerb::CHAT))
        .expect("every dialect here serves chat");
    let mut relay = Relay::new_for_operation(
        RelayCtx {
            ingress: protocol,
            egress: protocol,
            far_is_stream: false,
            json_array: false,
            client_include_usage: false,
            request: None,
            handler,
            meter: true,
            translate_cap: cap,
            reported_model: "",
        },
        OpVerb::CHAT,
    );
    let mut relayed = Vec::new();
    for piece in body.as_bytes().chunks(step) {
        if let (Fed::Bytes(bytes), _) = relay.feed(HOST, piece) {
            relayed.extend_from_slice(&bytes);
        }
    }
    let end = relay.end(HOST);
    relayed.extend_from_slice(&end.bytes);
    (relayed, end)
}

/// Each dialect's content member, and its usage member reporting 123 in and 456 out.
const WHOLE: [(&str, &str, &str); 3] = [
    (
        "openai",
        "choices",
        r#""usage":{"prompt_tokens":123,"completion_tokens":456}"#,
    ),
    (
        "anthropic",
        "content",
        r#""usage":{"input_tokens":123,"output_tokens":456}"#,
    ),
    (
        "gemini",
        "candidates",
        r#""usageMetadata":{"promptTokenCount":123,"candidatesTokenCount":456}"#,
    ),
];

#[test]
fn usage_behind_a_deep_sibling_is_isolated_from_the_tail() {
    let usage = r#"{"input_tokens":123,"output_tokens":456}"#;
    for depth in [DEEP, 10_000] {
        let body = format!(
            r#"{{"content":{},"usage":{usage}}}"#,
            nested(depth, r#""]}\"[{""#)
        );
        let found = isolate_tail_usage_object(body.as_bytes(), b"\"usage\"");
        assert_eq!(
            found.map(|member| member.bytes()),
            Some(usage.as_bytes()),
            "{depth}"
        );
    }
}

#[test]
fn a_deep_sibling_neither_impersonates_usage_nor_hides_a_malformed_body() {
    let decoy = nested(DEEP, r#"{"usage":{"input_tokens":9}}"#);
    for body in [
        format!(r#"{{"content":{decoy}}}"#),
        format!(r#"{{"content":{decoy},"usage":null}}"#),
        format!(
            r#"{{"content":{},"usage":{{"input_tokens":9}}}}"#,
            nested(DEEP, "{]")
        ),
        format!(
            r#"{{"usage":{{"input_tokens":9,"x":{}}}}}"#,
            nested(DEEP, "")
        ),
    ] {
        let found = isolate_tail_usage_object(body.as_bytes(), b"\"usage\"");
        assert!(found.is_none(), "{body}");
    }
}

#[test]
fn a_whole_answer_with_deep_content_bills_its_exact_usage_on_either_side_of_the_cap() {
    for (protocol, content, usage) in WHOLE {
        let body = format!(r#"{{"{content}":{},{usage}}}"#, nested(DEEP, ""));
        for cap in [256, 1 << 20] {
            for step in [1, 7, 64, body.len()] {
                let (relayed, end) = relay_whole(protocol, &body, step, cap);
                assert_eq!(relayed, body.as_bytes(), "{protocol}: verbatim");
                let read = end.usage.map(|usage| (usage.input, usage.output));
                assert_eq!(read, Some((123, 456)), "{protocol} cap={cap} step={step}");
            }
        }
    }
}

#[test]
fn usage_inside_deep_content_is_never_billed() {
    for (protocol, content, usage) in WHOLE {
        let decoy = nested(DEEP, &format!("{{{usage}}}"));
        let body = format!(r#"{{"{content}":{decoy},"id":"x"}}"#);
        for cap in [256, 1 << 20] {
            let (relayed, end) = relay_whole(protocol, &body, 7, cap);
            assert_eq!(relayed, body.as_bytes(), "{protocol}: verbatim");
            let billed = end
                .usage
                .map_or((0, 0), |usage| (usage.input, usage.output));
            assert_eq!(billed, (0, 0), "{protocol} cap={cap}");
        }
    }
}

/// One SSE frame named `event` (unnamed when empty).
fn sse(event: &str, data: &str) -> String {
    if event.is_empty() {
        format!("data: {data}\n\n")
    } else {
        format!("event: {event}\ndata: {data}\n\n")
    }
}

#[test]
fn a_relayed_stream_frame_with_deep_content_still_reports_its_usage() {
    let deep = nested(DEEP, r#""]}\"[{""#);
    let anthropic = [
        sse(
            "message_start",
            &format!(
                r#"{{"type":"message_start","message":{{"id":"msg_1","type":"message","role":"assistant","model":"m","content":{deep},"usage":{{"input_tokens":10,"output_tokens":1}}}}}}"#
            ),
        ),
        sse(
            "message_delta",
            &format!(
                r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn","x":{deep}}},"usage":{{"output_tokens":20}}}}"#
            ),
        ),
    ]
    .concat();
    let bedrock = crate::codec::eventstream::encode_frame(
        "metadata",
        format!(r#"{{"x":{deep},"usage":{{"inputTokens":10,"outputTokens":20}}}}"#).as_bytes(),
    );
    for (protocol, wire) in [
        (
            "openai",
            sse(
                "",
                &format!(
                    r#"{{"choices":[{{"index":0,"delta":{{"content":{deep}}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":10,"completion_tokens":20}}}}"#
                ),
            )
            .into_bytes(),
        ),
        ("anthropic", anthropic.into_bytes()),
        (
            "gemini",
            sse(
                "",
                &format!(
                    r#"{{"candidates":[{{"content":{deep},"finishReason":"STOP"}}],"usageMetadata":{{"promptTokenCount":10,"candidatesTokenCount":20}}}}"#
                ),
            )
            .into_bytes(),
        ),
        (
            "responses",
            sse(
                "response.completed",
                &format!(
                    r#"{{"type":"response.completed","sequence_number":1,"response":{{"id":"resp_1","object":"response","created_at":1,"status":"completed","model":"m","output":[],"metadata":{{"x":{deep}}},"usage":{{"input_tokens":10,"output_tokens":20,"total_tokens":30}}}}}}"#
                ),
            )
            .into_bytes(),
        ),
        (
            "cohere",
            sse(
                "message-end",
                &format!(
                    r#"{{"type":"message-end","delta":{{"finish_reason":"COMPLETE","x":{deep},"usage":{{"tokens":{{"input_tokens":10,"output_tokens":20}}}}}}}}"#
                ),
            )
            .into_bytes(),
        ),
        ("bedrock", bedrock),
    ] {
        for step in [7, wire.len()] {
            let mut stream = StreamTranslate::new_same_proto(protocol).expect("a dialect");
            stream.set_client_include_usage(true);
            let mut relayed = Vec::new();
            for piece in wire.chunks(step) {
                relayed.extend(stream.feed(HOST, piece));
            }
            assert_eq!(relayed, wire, "{protocol}: verbatim");
            let usage = stream.usage().expect(protocol);
            assert_eq!(
                (usage.input_tokens, usage.output_tokens),
                (10, 20),
                "{protocol} step={step}"
            );
        }
    }
}

#[test]
fn released_scratch_is_empty_and_never_held_past_the_cap() {
    use crate::codec::wire::stage::{
        release_scratch_string, release_scratch_vec, wipe_string, SCRATCH_KEEP_BYTES,
    };

    let mut small = b"a prompt".to_vec();
    let kept = small.capacity();
    release_scratch_vec(&mut small);
    assert_eq!((small.len(), small.capacity()), (0, kept));

    let mut large = vec![1u8; SCRATCH_KEEP_BYTES + 1];
    release_scratch_vec(&mut large);
    assert_eq!((large.len(), large.capacity()), (0, 0));

    let mut text = String::from("an answer");
    let kept = text.capacity();
    release_scratch_string(&mut text);
    assert_eq!((text.len(), text.capacity()), (0, kept));

    wipe_string(&mut text);
    assert_eq!(text.capacity(), 0);
}

#[test]
fn a_staged_request_body_is_held_by_an_owner_that_wipes_it() {
    let body = crate::codec::wire::stage::request_bytes(|out| out.extend_from_slice(b"a prompt"));
    assert_eq!(&body[..], b"a prompt");
    // A plain copy of the stage is a unique, reclaimable buffer; one held by an owner never is.
    assert!(!body.is_unique(), "held by its wiping owner");
}

#[test]
fn kept_json_is_whole_until_it_is_wiped_or_moved_out() {
    use crate::codec::json::RawJson;

    let mut kept = RawJson::string("tool arguments");
    let copy = kept.clone();
    kept.wipe();
    assert_eq!(copy.into_text(), r#""tool arguments""#);
    assert_eq!(kept.into_text(), "");
    assert_eq!(RawJson::null().into_text(), "null");
}
