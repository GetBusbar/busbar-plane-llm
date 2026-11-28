// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Large same-dialect delivered answers retain reported billing with bounded root custody.

use crate::common;

use crate::exchange::reply::relay::{Relay, RelayCtx};
use crate::sdk::operation::OpVerb;
use common::TestHost;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

/// The usage tap's cap these relays carry.
const CAP: usize = 64;

fn embeddings_handler() -> &'static dyn crate::codec::cells::OperationHandler {
    crate::codec::DECLS
        .iter()
        .find(|d| d.name == "openai")
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(OpVerb::EMBEDDINGS))
        .expect("the openai dialect serves embeddings")
}

fn relay() -> Relay {
    Relay::new(RelayCtx {
        ingress: "openai",
        egress: "openai",
        far_is_stream: false,
        json_array: false,
        client_include_usage: false,
        request: None,
        handler: embeddings_handler(),
        meter: true,
        translate_cap: CAP,
        reported_model: "",
    })
}

/// An embeddings answer of `pad` floats before its usage (5 tokens).
fn body(pad: usize) -> Vec<u8> {
    let floats = vec!["0.25"; pad].join(",");
    format!(
        "{{\"object\":\"list\",\"data\":[{{\"object\":\"embedding\",\"index\":0,\"embedding\":[{floats}]}}],\"model\":\"m\",\"usage\":{{\"prompt_tokens\":5,\"total_tokens\":5}}}}"
    )
    .into_bytes()
}

/// The large embedding payload must not hide its independently reported usage.
#[test]
fn a_body_past_the_usage_taps_cap_and_one_under_it_bill_reported_usage() {
    let over = body(200);
    assert!(over.len() > CAP);
    let mut r = relay();
    for piece in over.chunks(16) {
        let _ = r.feed(HOST, piece);
    }
    assert!(
        r.incurred_usage(HOST).is_none(),
        "nothing incurred past the cap"
    );
    let end = r.end(HOST);
    assert_eq!(end.usage.expect("reported usage above cap").input, 5);

    let under: &[u8] = br#"{"data":[],"usage":{"prompt_tokens":5,"total_tokens":5}}"#;
    assert!(under.len() <= CAP);
    let mut r = relay();
    let _ = r.feed(HOST, under);
    let end = r.end(HOST);
    assert!(end.usage.is_some(), "a body under the cap bills its usage");
}

#[test]
fn a_transport_cut_after_a_complete_over_cap_root_keeps_its_reported_tokens() {
    let large = body(200);
    for step in [1, 19, large.len()] {
        let mut r = relay();
        for piece in large.chunks(step) {
            let _ = r.feed(HOST, piece);
        }
        assert_eq!(
            r.cut(HOST, true)
                .usage
                .expect("reported usage at cut")
                .input,
            5
        );
    }
    for invalid in [
        large[..large.len() - 1].to_vec(),
        [large.as_slice(), b"x"].concat(),
    ] {
        let mut r = relay();
        let _ = r.feed(HOST, &invalid);
        assert!(r.cut(HOST, true).usage.is_none());
    }
}

#[test]
fn a_completed_chat_usage_projection_has_equal_counts_at_transport_cut_and_eof() {
    let handler = crate::codec::DECLS
        .iter()
        .find(|decl| decl.name == "openai")
        .and_then(|decl| decl.handler)
        .and_then(|handler| handler.operation_handler(OpVerb::CHAT))
        .unwrap();
    let body = format!(
        r#"{{"id":"c","model":"m","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":11,"completion_tokens":3,"total_tokens":14}}}}"#,
        "x".repeat(512)
    );
    for step in [1, body.len()] {
        for cut in [false, true] {
            let mut r = Relay::new_for_operation(
                RelayCtx {
                    ingress: "openai",
                    egress: "openai",
                    far_is_stream: false,
                    json_array: false,
                    client_include_usage: false,
                    request: None,
                    handler,
                    meter: true,
                    translate_cap: 128,
                    reported_model: "",
                },
                OpVerb::CHAT,
            );
            for piece in body.as_bytes().chunks(step) {
                let _ = r.feed(HOST, piece);
            }
            let usage = if cut {
                r.cut(HOST, true).usage
            } else {
                r.end(HOST).usage
            }
            .unwrap();
            assert_eq!((usage.input, usage.output), (11, 3));
        }
    }
}

#[test]
fn capped_usage_is_chunk_independent_and_never_nested_or_fabricated() {
    let reported = body(200);
    for size in [1, 2, 7, 64, reported.len()] {
        let mut r = relay();
        for chunk in reported.chunks(size) {
            let _ = r.feed(HOST, chunk);
        }
        assert_eq!(r.end(HOST).usage.unwrap().input, 5);
    }
    for body in [
        format!(
            r#"{{"data":[{{"usage":{{"prompt_tokens":999}}}}],"padding":"{}"}}"#,
            "x".repeat(200)
        ),
        format!(
            r#"{{"data":"{}","usage":{{"prompt_tokens":5,"padding":"{}"}}}}"#,
            "x".repeat(200),
            "x".repeat(200)
        ),
        format!(
            r#"{{"data":[1,,2],"padding":"{}","usage":{{"prompt_tokens":5}}}}"#,
            "x".repeat(200)
        ),
    ] {
        let mut r = relay();
        for chunk in body.as_bytes().chunks(3) {
            let _ = r.feed(HOST, chunk);
        }
        assert!(r.end(HOST).usage.is_none(), "{body}");
    }

    // A duplicate usage member is ambiguous, even when its later value is null.
    let body = format!(
        r#"{{"data":"{}","usage":{{"prompt_tokens":5}},"usage":null}}"#,
        "x".repeat(200)
    );
    let mut r = relay();
    for chunk in body.as_bytes().chunks(3) {
        let _ = r.feed(HOST, chunk);
    }
    let end = r.end(HOST);
    assert!(end.usage.is_none());
    assert!(end.open_units.is_empty());
}

#[test]
fn stream_media_types_match_the_complete_case_insensitive_token() {
    use crate::exchange::reply::wire::is_stream_content_type;
    for ct in [
        "Text/Event-Stream",
        " text/event-stream ; charset=utf-8",
        "APPLICATION/VND.AMAZON.EVENTSTREAM",
    ] {
        assert!(is_stream_content_type(ct), "{ct}");
    }
    for ct in [
        "text/event-streamgarbage",
        "application/vnd.amazon.eventstream-extra",
        "application/json",
    ] {
        assert!(!is_stream_content_type(ct), "{ct}");
    }
}

fn operation_relay(protocol: &str, verb: OpVerb) -> Relay {
    let handler = crate::codec::DECLS
        .iter()
        .find(|d| d.name == protocol)
        .and_then(|d| d.handler)
        .and_then(|rh| rh.operation_handler(verb))
        .expect("operation handler");
    Relay::new_for_operation(
        RelayCtx {
            ingress: protocol,
            egress: protocol,
            far_is_stream: false,
            json_array: false,
            client_include_usage: false,
            request: None,
            handler,
            meter: true,
            translate_cap: CAP,
            reported_model: "",
        },
        verb,
    )
}

#[test]
fn qualified_openai_embeddings_relay_keeps_bytes_and_itemizes_only_the_prompt() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use crate::exchange::reply::relay::Fed;
    use busbar_plugin_sdk::count::Count;

    for (usage, expected, refused) in [
        (
            r#"{"total_tokens":12}"#,
            vec![(UNITEMIZED_TOKENS_CLASS, "12")],
            false,
        ),
        (
            r#"{"prompt_tokens":2,"total_tokens":3.25}"#,
            vec![("input", "2"), (UNITEMIZED_TOKENS_CLASS, "1.25")],
            false,
        ),
        (
            r#"{"prompt_tokens":2,"total_tokens":"bad","completion_tokens":8}"#,
            vec![("input", "2")],
            true,
        ),
    ] {
        let wire = format!(
            r#"{{"data":[{{"index":0,"embedding":[{}]}}],"usage":{usage}}}"#,
            ["0.25"; 24].join(",")
        );
        assert!(wire.len() > CAP);
        let expected = expected
            .into_iter()
            .map(|(class, n)| (class.to_owned(), Count::parse(n).unwrap()))
            .collect();
        for step in [1, wire.len()] {
            for cut in [false, true] {
                let mut relay = operation_relay("openai", OpVerb::EMBEDDINGS);
                let mut forwarded = Vec::new();
                for piece in wire.as_bytes().chunks(step) {
                    if let (Fed::Bytes(bytes), _) = relay.feed(HOST, piece) {
                        forwarded.extend_from_slice(&bytes);
                    }
                }
                let update = relay.streamed_usage_update(HOST);
                assert_eq!(update.is_some(), refused);
                if let Some(update) = update {
                    assert_eq!(update.exact_counts.as_ref(), Some(&expected));
                }
                let usage = if cut {
                    relay.cut(HOST, true).usage
                } else {
                    let end = relay.end(HOST);
                    forwarded.extend_from_slice(&end.bytes);
                    end.usage
                }
                .expect("completed root retains the embedding report");
                assert_eq!(forwarded, wire.as_bytes());
                assert_eq!(usage.exact_counts.as_ref(), Some(&expected));
                assert_eq!(!usage.refused_counts.is_empty(), refused);
            }
        }
    }
}

#[test]
fn cut_embeddings_prefix_uses_the_embeddings_counts() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use busbar_plugin_sdk::count::Count;

    let wire = br#"{"usage":{"total_tokens":3,"completion_tokens":2},"data":["#;
    assert!(wire.len() <= CAP);
    let mut relay = operation_relay("openai", OpVerb::EMBEDDINGS);
    let _ = relay.feed(HOST, wire);
    let usage = relay.cut(HOST, true).usage.expect("complete root usage");
    assert_eq!(
        usage.exact_counts,
        Some([(UNITEMIZED_TOKENS_CLASS.to_owned(), Count::from(3_u64))].into())
    );
}

#[test]
fn malformed_embedding_vectors_keep_root_usage_on_eof_and_cut() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;
    use busbar_plugin_sdk::count::Count;

    for (wire, refused) in [
        (
            br#"{"usage":{"total_tokens":3,"completion_tokens":2},"data":[,]}"#.as_slice(),
            false,
        ),
        (
            br#"{"usage":{"total_tokens":"3","completion_tokens":2},"data":[,]}"#.as_slice(),
            true,
        ),
    ] {
        assert!(wire.len() <= CAP);
        for cut in [false, true] {
            let mut relay = operation_relay("openai", OpVerb::EMBEDDINGS);
            let _ = relay.feed(HOST, wire);
            let usage = if cut {
                relay.cut(HOST, true).usage
            } else {
                let end = relay.end(HOST);
                assert!(end.tap_fault.is_some());
                end.usage
            }
            .expect("usage was present before the invalid vector");
            let expected = if refused {
                Default::default()
            } else {
                [(UNITEMIZED_TOKENS_CLASS.to_owned(), Count::from(3_u64))].into()
            };
            assert_eq!(usage.exact_counts.as_ref(), Some(&expected));
            assert_eq!(usage.output, 0);
            assert_eq!(!usage.refused_counts.is_empty(), refused);
        }
    }
    let missing = br#"{"data":[,]}"#;
    let mut ended = operation_relay("openai", OpVerb::EMBEDDINGS);
    let _ = ended.feed(HOST, missing);
    // INTERFACE-MOVE row 20: an embeddings body with no readable usage bills no estimate (it used to bill
    // body bytes / 4); it is marked unread, stated to core as LEDGER_UNREAD LU_UNREADABLE.
    let end = ended.end(HOST);
    assert_eq!(end.usage, None);
    assert_eq!(
        end.unread.map(crate::exchange::reply::Unread::wire_reason),
        Some(crate::ledger::LU_UNREADABLE)
    );
    let mut cut = operation_relay("openai", OpVerb::EMBEDDINGS);
    let _ = cut.feed(HOST, missing);
    assert!(cut.cut(HOST, true).usage.is_none());
}

#[test]
fn capped_rerank_keeps_reported_open_billing() {
    let body = format!(
        r#"{{"results":[],"padding":"{}","meta":{{"billed_units":{{"search_units":2}}}}}}"#,
        "x".repeat(200)
    );
    let mut relay = operation_relay("cohere", OpVerb::RERANK);
    for chunk in body.as_bytes().chunks(1) {
        let _ = relay.feed(HOST, chunk);
    }
    let usage = relay.end(HOST).usage.expect("reported rerank billing");
    assert_eq!(usage.open_units.get("search_units"), Some(&2));
    assert_eq!((usage.input, usage.output), (0, 0));
}

#[test]
fn capped_provider_failure_does_not_bill_projected_usage() {
    let body = format!(
        r#"{{"status":"failed","error":{{"code":"server_error"}},"output":[],"padding":"{}","usage":{{"input_tokens":5,"output_tokens":2}}}}"#,
        "x".repeat(200)
    );
    let mut relay = operation_relay("responses", OpVerb::CHAT);
    for chunk in body.as_bytes().chunks(2) {
        let _ = relay.feed(HOST, chunk);
    }
    assert!(relay.end(HOST).usage.is_none());
}
