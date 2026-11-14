// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The same-proto `StreamTranslate` A-tap unit checks RELOCATED HERE from `busbar-core`'s
//! `test_support/tests/tests.rs::test_stream_inspection_tap_usage_parsing`.

use super::*;

/// Tests that the same-proto `StreamTranslate`:
#[test]
fn test_stream_inspection_tap_usage_parsing() {
    let mut t = StreamTranslate::new_same_proto("anthropic").expect("same-proto translator");
    let _ = t.feed(crate::codec::test_host::HOST, b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n");
    let _ = t.feed(crate::codec::test_host::HOST, b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n");
    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let _ = t.finish(crate::codec::test_host::HOST);
    let u = t.usage().expect("A-tap captured usage");
    assert_eq!(u.input_tokens, 10, "input_tokens should be 10");
    assert_eq!(u.output_tokens, 5, "output_tokens should be 5");

    assert!(
        t.terminal_error().is_none(),
        "a clean stream (no error frame) must leave terminal_error None"
    );

    let mut err_t = StreamTranslate::new_same_proto("anthropic").expect("translator");
    let _ = err_t.feed(crate::codec::test_host::HOST, b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"boom\"}}\n\n");
    assert!(
        err_t.terminal_error().is_some(),
        "an SSE error frame must populate terminal_error"
    );
}

/// A bare CR is one of the three line terminators the event-stream grammar names, and the frame
/// scanner already frames such a stream correctly.
#[test]
fn same_proto_anthropic_bare_cr_frames_still_tap_usage() {
    let mut t = StreamTranslate::new_same_proto("anthropic").expect("same-proto translator");
    let _ = t.feed(crate::codec::test_host::HOST, b"event: message_start\rdata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\r\r");
    let _ = t.feed(crate::codec::test_host::HOST, b"event: message_delta\rdata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\r\r");

    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"event: message_stop\rdata: {\"type\":\"message_stop\"}\r\n\r\n",
    );
    let _ = t.finish(crate::codec::test_host::HOST);
    let u = t
        .usage()
        .expect("a bare-CR framed Anthropic stream must still bill its usage, not zero");
    assert_eq!(u.input_tokens, 10);
    assert_eq!(u.output_tokens, 5);
}

/// The same-protocol A-tap must carry the usage DETAIL sub-buckets, not just the four totals. The
/// trailing `include_usage` chunk of an OpenAI stream carries the identical `usage` object the
/// buffered response does, and the reader decodes every sub-bucket off it; the A-tap that feeds
/// billing and the client-visible usage object must not drop them, or the same request reports its
/// attribution at `stream:false` and a hard absent at `stream:true`.
#[test]
fn same_proto_tap_carries_usage_detail_sub_buckets() {
    let mut t = StreamTranslate::new_same_proto("openai").expect("same-proto translator");
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}],\"usage\":null}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":40,\"total_tokens\":140,\"prompt_tokens_details\":{\"cached_tokens\":10,\"audio_tokens\":4},\"completion_tokens_details\":{\"reasoning_tokens\":25,\"audio_tokens\":6,\"accepted_prediction_tokens\":7,\"rejected_prediction_tokens\":3}}}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST, b"data: [DONE]\n\n");
    let _ = t.finish(crate::codec::test_host::HOST);
    let u = t.usage().expect("A-tap captured usage").clone();
    assert_eq!(u.input_tokens, 90, "uncached input total still carried");
    assert_eq!(u.output_tokens, 40, "output total still carried");
    assert_eq!(
        u.detail.reasoning_tokens,
        Some(25),
        "same-proto A-tap must carry reasoning_tokens"
    );
    assert_eq!(
        u.detail.input_audio_tokens,
        Some(4),
        "same-proto A-tap must carry input_audio_tokens"
    );
    assert_eq!(
        u.detail.output_audio_tokens,
        Some(6),
        "same-proto A-tap must carry output_audio_tokens"
    );
    assert_eq!(
        u.detail.accepted_prediction_tokens,
        Some(7),
        "same-proto A-tap must carry accepted_prediction_tokens"
    );
    assert_eq!(
        u.detail.rejected_prediction_tokens,
        Some(3),
        "same-proto A-tap must carry rejected_prediction_tokens"
    );
}

/// Cohere reports usage TWICE — a raw `tokens` bucket and a separately-metered `billed_units`
#[test]
fn same_proto_tap_carries_cohere_billed_units() {
    let mut t = StreamTranslate::new_same_proto("cohere").expect("same-proto translator");
    let _ = t.feed(
        crate::codec::test_host::HOST,
        b"data: {\"type\":\"message-start\",\"id\":\"m\"}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"hi\"}}}}\n\n",
    );
    let _ = t.feed(crate::codec::test_host::HOST,
        b"data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"tokens\":{\"input_tokens\":100,\"output_tokens\":40},\"billed_units\":{\"input_tokens\":120,\"output_tokens\":50,\"search_units\":2,\"classifications\":3}}}}\n\n",
    );
    let _ = t.finish(crate::codec::test_host::HOST);
    let u = t.usage().expect("A-tap captured usage").clone();
    assert_eq!(
        u.detail.billed_input_tokens,
        Some(120),
        "streamed Cohere must carry billed_units.input_tokens"
    );
    assert_eq!(
        u.detail.billed_output_tokens,
        Some(50),
        "streamed Cohere must carry billed_units.output_tokens"
    );
    assert_eq!(
        u.detail.search_units,
        Some(2),
        "streamed Cohere must carry billed_units.search_units"
    );
    assert_eq!(
        u.detail.billed_classifications,
        Some(3),
        "streamed Cohere must carry billed_units.classifications"
    );

    let ledgered = u.to_token_usage();
    assert_eq!(
        (ledgered.input, ledgered.output),
        (100, 40),
        "streamed Cohere must ledger the raw totals, not the billed attribution"
    );
}

/// A stream that ends before its terminal `message_delta` (the far end cut it, or the caller left)
/// still bills what the far end REPORTED so far (#62).
#[test]
fn anthropic_stream_start_usage_bills_before_the_terminal_delta() {
    let start = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":7,\"output_tokens\":1}}}\n\n";
    let block = b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
    let delta = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hel\"}}\n\n";

    let mut same = StreamTranslate::new_same_proto("anthropic").expect("same-proto translator");
    let _ = same.feed(crate::codec::test_host::HOST, start);
    let _ = same.feed(crate::codec::test_host::HOST, block);
    let _ = same.feed(crate::codec::test_host::HOST, delta);
    let u = same
        .usage()
        .expect("same-protocol: the message_start usage the far end reported must bill");
    assert_eq!(u.input_tokens, 100000);
    assert_eq!(u.output_tokens, 1);
    assert_eq!(u.cache_read_input_tokens, Some(7));

    let mut cross = StreamTranslate::new("openai", "anthropic").expect("cross-proto translator");
    let _ = cross.feed(crate::codec::test_host::HOST, start);
    let _ = cross.feed(crate::codec::test_host::HOST, block);
    let _ = cross.feed(crate::codec::test_host::HOST, delta);
    let u = cross
        .usage()
        .expect("cross-protocol: the message_start usage the far end reported must bill");
    assert_eq!(u.input_tokens, 100000);
    assert_eq!(u.output_tokens, 1);
    assert_eq!(u.cache_read_input_tokens, Some(7));

    let _ = cross.feed(crate::codec::test_host::HOST, b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42}}\n\n");
    let u = cross.usage().expect("usage after the terminal delta");
    assert_eq!(u.input_tokens, 100000);
    assert_eq!(u.output_tokens, 42);
}

#[test]
fn exact_fractional_stream_usage_survives_every_raw_chunk_boundary() {
    let stream = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":27.5,\"output_tokens\":27.1}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":0}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    for at in 0..=stream.len() {
        let mut tap = StreamTranslate::new_same_proto("anthropic").unwrap();
        let _ = tap.feed(crate::codec::test_host::HOST, &stream[..at]);
        let _ = tap.feed(crate::codec::test_host::HOST, &stream[at..]);
        let _ = tap.finish(crate::codec::test_host::HOST);
        let usage = tap.usage().unwrap().to_token_usage();
        let units = crate::exchange::reply::Units::of(Some(&usage), Default::default());
        let reported = crate::plane_door::counts(&units);
        assert_eq!(
            reported
                .iter()
                .find(|u| u.class == 0)
                .unwrap()
                .count()
                .unwrap(),
            busbar_contract::Count::parse("27.5").unwrap(),
            "split {at}"
        );
        assert_eq!(
            reported
                .iter()
                .find(|u| u.class == 1)
                .unwrap()
                .count()
                .unwrap(),
            busbar_contract::Count::ZERO,
            "split {at}"
        );
    }
}

fn assert_exact_numeric_stream(raw: &str, refused: bool) {
    let stream = format!("event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m\",\"role\":\"assistant\",\"usage\":{{\"input_tokens\":{raw},\"output_tokens\":0}}}}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n");
    for same in [true, false] {
        for at in 0..=stream.len() {
            let mut tap = if same {
                StreamTranslate::new_same_proto("anthropic")
            } else {
                StreamTranslate::new("openai", "anthropic")
            }
            .unwrap();
            let mut emitted = tap.feed(crate::codec::test_host::HOST, &stream.as_bytes()[..at]);
            emitted.extend(tap.feed(crate::codec::test_host::HOST, &stream.as_bytes()[at..]));
            emitted.extend(tap.finish(crate::codec::test_host::HOST));
            if same {
                assert_eq!(
                    emitted,
                    stream.as_bytes(),
                    "same-protocol raw bytes at split {at}"
                );
            }
            let usage = tap.usage().expect("reported usage").to_token_usage();
            let units = crate::exchange::reply::Units::of(Some(&usage), Default::default());
            assert_eq!(
                !units.refused_counts.is_empty(),
                refused,
                "{raw}, same={same}, split={at}"
            );
            assert!(!units.floor);
            let reported = crate::plane_door::counts(&units);
            let input = reported.iter().find(|u| u.class == 0);
            if refused {
                assert!(input.is_none());
            } else {
                assert_eq!(
                    input.unwrap().count().unwrap(),
                    busbar_contract::Count::parse(raw).unwrap()
                );
            }
            assert_eq!(
                reported
                    .iter()
                    .find(|u| u.class == 1)
                    .unwrap()
                    .count()
                    .unwrap(),
                busbar_contract::Count::ZERO
            );
        }
    }
}

#[test]
fn exact_numeric_ingress_stream_preserves_microcounts() {
    for raw in ["8589934591.999999", "27.000001"] {
        assert_exact_numeric_stream(raw, false);
    }
}

#[test]
fn exact_numeric_ingress_stream_refuses_unrepresentable_decimals() {
    for raw in [
        "27.0000000000000001",
        "9223372036854.775808",
        "9007199254740.000001",
        "9223372036854.775807",
    ] {
        assert_exact_numeric_stream(raw, true);
    }
}
