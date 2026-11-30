// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The plugin's wire, byte for byte: the golden transcript (`wire_golden.txt`) of every crossing core makes into this
//! image (describe, check, open; request, upstream, every piece and end of a translated, a same-dialect, a streamed
//! and a failed exchange; a refused request; a rewrite; a probe; a rendered refusal and catalog) was recorded from
//! the image before its port to the typed interface, and the image must answer exactly it. A changed byte fails
//! here with the transcript.

mod golden;

use busbar_plugin_sdk::plane::{
    self as wire, tag as ptag, RefusalRec, FROM_CORE, FROM_UPSTREAM, P_BODY, P_END, P_EXHAUSTED,
    P_HEAD,
};
use busbar_plugin_sdk::records::{tag, Reply, U32Rec, Writer};
use golden::{Member, Op, Request};

const JSON: &[(&str, &[u8])] = &[("content-type", b"application/json")];

fn head(status: u32, content_type: &str) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod(
        tag::H_STATUS,
        &U32Rec {
            value: status,
            _r: 0,
        },
    )
    .expect("status");
    r.put_pair(tag::PAIR, "content-type", content_type.as_bytes())
        .expect("pair");
    r.as_bytes().to_vec()
}

fn refusal(status: u32, code: u32, text: &str) -> Vec<u8> {
    let mut r = Reply::new();
    r.put_pod_tail(ptag::REFUSAL, &RefusalRec { status, code }, text.as_bytes())
        .expect("refusal");
    r.as_bytes().to_vec()
}

fn members(names: &[&str]) -> Vec<u8> {
    let mut r = Reply::new();
    for name in names {
        r.put_text(ptag::CAT_MEMBER, name).expect("member");
    }
    r.as_bytes().to_vec()
}

const CHAT: Request<'static> = Request {
    route: 2,
    flags: 0,
    auth: wire::CALLER_HOLDER,
    method: "POST",
    path: "/v1/chat/completions",
    query: "",
    headers: JSON,
    body: br#"{"model":"m1","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#,
};

const MESSAGES: Request<'static> = Request {
    route: 1,
    path: "/v1/messages",
    body: br#"{"model":"m1","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
    ..CHAT
};

const ANTHROPIC: Member<'static> = Member {
    attempt: 1,
    flags: 0,
    protocol: "anthropic",
    member: "m1",
    upstream: "a",
    provider: "{}",
};

const OPENAI: Member<'static> = Member {
    protocol: "openai",
    upstream: "o",
    ..ANTHROPIC
};

const ANTHROPIC_REPLY: &[u8] = br#"{"id":"msg_1","type":"message","role":"assistant","model":"m1","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":2}}"#;

const OPENAI_REPLY: &[u8] = br#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"m1","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}"#;

const ANTHROPIC_SSE: &[u8] = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m1\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hel\"}}\n\n";

const ANTHROPIC_SSE_TAIL: &[u8] = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[test]
fn the_wire_is_the_recorded_golden() {
    let stream = Request {
        body: br#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#,
        ..CHAT
    };
    let scenarios = vec![
        (
            "chat_to_anthropic",
            vec![
                Op::Request(CHAT),
                Op::Upstream(ANTHROPIC),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, "application/json")),
                Op::Piece(FROM_UPSTREAM, 0, P_BODY | P_END, ANTHROPIC_REPLY.to_vec()),
                Op::End,
            ],
        ),
        (
            "chat_to_openai",
            vec![
                Op::Request(CHAT),
                Op::Upstream(OPENAI),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, "application/json")),
                Op::Piece(FROM_UPSTREAM, 0, P_BODY | P_END, OPENAI_REPLY.to_vec()),
                Op::End,
            ],
        ),
        (
            "chat_stream_from_anthropic",
            vec![
                Op::Request(stream),
                Op::Upstream(ANTHROPIC),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, "text/event-stream")),
                Op::Piece(FROM_UPSTREAM, 0, P_BODY, ANTHROPIC_SSE.to_vec()),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    ANTHROPIC_SSE_TAIL.to_vec(),
                ),
                Op::End,
            ],
        ),
        (
            "messages_to_openai_429_then_exhausted",
            vec![
                Op::Request(MESSAGES),
                Op::Upstream(OPENAI),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(429, "application/json")),
                Op::Piece(
                    FROM_UPSTREAM,
                    0,
                    P_BODY | P_END,
                    br#"{"error":{"message":"slow down","type":"rate_limit_error"}}"#.to_vec(),
                ),
                Op::Piece(
                    FROM_CORE,
                    0,
                    P_EXHAUSTED,
                    refusal(429, 0, "every member is busy"),
                ),
                Op::End,
            ],
        ),
        (
            "chat_rewrite",
            vec![
                Op::Request(CHAT),
                Op::Rewrite(br#"{"messages":[{"role":"user","content":"hello there"}]}"#),
                Op::Upstream(OPENAI),
                Op::End,
            ],
        ),
        (
            "chat_not_json",
            vec![
                Op::Request(Request {
                    body: b"{not json",
                    ..CHAT
                }),
                Op::End,
            ],
        ),
        (
            "probe_openai",
            vec![
                Op::Probe(OPENAI),
                Op::Piece(FROM_UPSTREAM, 0, P_HEAD, head(200, "application/json")),
                Op::End,
            ],
        ),
        (
            "render",
            vec![
                Op::Render(CHAT, wire::RENDER_REFUSAL, refusal(403, 0, "not for you")),
                Op::Render(MESSAGES, wire::RENDER_REFUSAL, refusal(402, 0, "budget")),
                Op::Render(
                    Request {
                        route: 8,
                        method: "GET",
                        path: "/v1/models",
                        body: b"",
                        ..CHAT
                    },
                    wire::RENDER_CATALOG,
                    members(&["m1", "m2"]),
                ),
            ],
        ),
    ];
    let plugin = &busbar_plane_models_plugin::PLUGIN;
    let mut log = golden::plane(plugin, b"", &scenarios);
    log += &golden::plane(plugin, b"{}", &[]);
    assert!(
        log == std::hint::black_box(include_str!("wire_golden.txt")),
        "the wire moved; this image answers:\n<<<GOLDEN\n{log}GOLDEN>>>"
    );
}
