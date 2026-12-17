// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The relay's hot paths: a same-dialect answer is relayed as the far end's own borrowed bytes, and a
//! deferred whole answer that outgrows its cap is released without a second copy of what it held.

use super::{Fed, Relay, RelayCtx};
use crate::common::TestHost;
use crate::exchange::work::{self, RELEASE_COPIES};
use crate::sdk::operation::OpVerb;
use std::borrow::Cow;

const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

fn handler(op: OpVerb) -> &'static dyn crate::codec::cells::OperationHandler {
    crate::codec::DECLS
        .iter()
        .find(|d| d.name == "openai")
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(op))
        .expect("the openai dialect serves the operation")
}

fn relay(op: OpVerb, far_is_stream: bool, cap: usize) -> Relay {
    Relay::new_for_operation(
        RelayCtx {
            ingress: "openai",
            egress: "openai",
            far_is_stream,
            json_array: false,
            client_include_usage: true,
            request: None,
            handler: handler(op),
            meter: true,
            translate_cap: cap,
            reported_model: "",
        },
        op,
    )
}

/// An embeddings answer of `pad` floats before its usage (5 tokens).
fn embeddings(pad: usize) -> Vec<u8> {
    let floats = vec!["0.25"; pad].join(",");
    format!(
        "{{\"object\":\"list\",\"data\":[{{\"object\":\"embedding\",\"index\":0,\"embedding\":[{floats}]}}],\"model\":\"m\",\"usage\":{{\"prompt_tokens\":5,\"total_tokens\":5}}}}"
    )
    .into_bytes()
}

/// L5: openai to openai, a whole answer takes the borrowed passthrough, never the translator, and each
/// piece goes out as the far end's own bytes (the same memory, not a copy).
#[test]
fn a_same_dialect_whole_answer_relays_borrowed_and_never_translates() {
    for op in [OpVerb::EMBEDDINGS, OpVerb::CHAT] {
        let body = embeddings(8);
        let mut r = relay(op, false, 1 << 16);
        assert!(
            r.translate.is_none(),
            "{op:?}: no translator on a whole answer"
        );
        for piece in body.chunks(16) {
            match r.feed(HOST, piece).0 {
                Fed::Bytes(Cow::Borrowed(out)) => {
                    assert!(
                        std::ptr::eq(out.as_ptr(), piece.as_ptr()),
                        "{op:?}: the far end's memory"
                    );
                    assert_eq!(out, piece);
                }
                other => panic!("{op:?}: not a borrowed passthrough: {other:?}"),
            }
        }
    }
}

/// L5: openai to openai, a stream's frames go out borrowed too (the same-protocol translator hands the
/// piece back untouched when its framing edits nothing).
#[test]
fn a_same_dialect_stream_frame_relays_borrowed() {
    let frame: &[u8] = b"data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n";
    let mut r = relay(OpVerb::CHAT, true, 1 << 16);
    match r.feed(HOST, frame).0 {
        Fed::Bytes(Cow::Borrowed(out)) => assert_eq!(out, frame),
        other => panic!("not a borrowed frame: {other:?}"),
    }
}

/// L4: a deferred whole answer that outgrows its cap is released with what it held plus the piece
/// that crossed the cap: one buffer of that size, not a copy of what it held and then a grown copy.
/// The bytes out, and what the end reads, are what they were.
#[test]
fn a_deferred_answer_past_its_cap_is_released_without_a_second_copy() {
    const CAP: usize = 1 << 16;
    const PIECE: usize = 8192;
    let body = embeddings(20_000);
    assert!(body.len() > CAP + 2 * PIECE);

    let mut r = relay(OpVerb::EMBEDDINGS, false, CAP);
    r.defer_nonstream();
    let mut sent = Vec::new();
    let mut release_copies = None;
    for piece in body.chunks(PIECE) {
        let copies = work::read(&RELEASE_COPIES);
        let fed = r.feed(HOST, piece);
        let copies = work::read(&RELEASE_COPIES) - copies;
        match fed.0 {
            Fed::Nothing => assert!(sent.is_empty(), "nothing before the release"),
            Fed::Bytes(out) => {
                if sent.is_empty() {
                    release_copies = Some(copies);
                    assert!(
                        matches!(out, Cow::Owned(_)),
                        "the release is one owned buffer"
                    );
                }
                sent.extend_from_slice(&out);
            }
        }
    }
    assert_eq!(sent, body, "every byte reaches the caller once, in order");
    let copies = release_copies.expect("the answer outgrew its cap");
    println!("GUARD deferred release: {copies} copies of the held buffer");
    assert_eq!(copies, 0, "the held buffer is copied to release it");

    let end = r.end(HOST);
    assert_eq!(end.usage.as_ref().expect("the reported usage").input, 5);
    assert!(end.bytes.is_empty(), "the answer was released whole");

    // The same answer, relayed without the deferral, is billed and marked the same.
    let mut plain = relay(OpVerb::EMBEDDINGS, false, CAP);
    for piece in body.chunks(PIECE) {
        let _ = plain.feed(HOST, piece);
    }
    let plain = plain.end(HOST);
    assert_eq!(end.usage, plain.usage);
    assert_eq!(end.unread, plain.unread);
    assert_eq!(end.tap_fault, plain.tap_fault);
    assert_eq!(end.failed, plain.failed);
    assert_eq!(end.open_units, plain.open_units);
}

#[test]
fn a_whole_body_is_complete_only_once_its_root_closes() {
    let mut depth = super::RootDepth::default();
    for piece in [&b" {\"a\":{\"s\":\"}]\\\"{\"}"[..], b",\"b\":[1,{}]", b"}"] {
        assert!(
            !depth.may_be_complete(),
            "{}",
            String::from_utf8_lossy(piece)
        );
        depth.feed(piece);
    }
    assert!(depth.may_be_complete());
    depth.feed(b" \r\n");
    assert!(
        depth.may_be_complete(),
        "trailing whitespace keeps one document"
    );
    depth.feed(b"{}");
    assert!(
        !depth.may_be_complete(),
        "a second value is never one document"
    );

    for broken in [&b"}{}"[..], b"1", b"\"s\"", b"{}x"] {
        let mut depth = super::RootDepth::default();
        depth.feed(broken);
        assert!(
            !depth.may_be_complete(),
            "{}",
            String::from_utf8_lossy(broken)
        );
    }
}
