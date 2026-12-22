// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Wave 2, slice B: a same-dialect Gemini stream frame is observed where it lies, with no tree
//! (HIGH-01), and a report that repeats, corrects or advances the last one bills exactly the latest
//! statement of each count (PERF-05).

use crate::codec::proto_codec::{StreamFrame, TreeCell};
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::registry::{observe_stream_frame_usage, StreamFailure, StreamUsage};
use crate::common::TestHost;
use crate::exchange::reply::relay::{Fed, Relay, RelayCtx};
use crate::sdk::operation::OpVerb;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

/// Observe one frame's data: the provider signal it failed with, and whether a tree was built.
fn observe(usage: &mut StreamUsage, data: &str) -> (Option<String>, bool) {
    let tree = TreeCell::new();
    let frame = StreamFrame::sse("gemini", "", data, &tree).expect("a JSON frame");
    let error = observe_stream_frame_usage(frame, usage);
    (
        error.and_then(|error| error.provider_signal),
        tree.get().is_some(),
    )
}

/// Observe one frame that states only the usage report `report`.
fn report(usage: &mut StreamUsage, report: &str) {
    let (error, _) = observe(usage, &format!(r#"{{"usageMetadata":{report}}}"#));
    assert_eq!(error, None, "{report}");
}

fn sse(data: &str) -> String {
    format!("data: {data}\n\n")
}

#[test]
fn a_usage_frame_is_observed_exactly_without_a_tree() {
    let mut usage = StreamUsage::default();
    let (error, built) = observe(
        &mut usage,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":40,"candidatesTokenCount":10,"thoughtsTokenCount":5,"totalTokenCount":115}}"#,
    );
    assert_eq!(error, None);
    assert!(usage.ended(), "the finish reason is the stream's terminal");
    let read = usage.latest().expect("the frame reports usage");
    assert_eq!((read.input_tokens, read.output_tokens), (60, 15));
    assert_eq!(read.cache_read_input_tokens, Some(40));
    assert_eq!(read.detail.reasoning_tokens, Some(5));
    assert!(read.detail.usage_identity_note.is_none());
    assert!(!built, "the usage is read where the frame lies");
}

#[test]
fn failure_and_block_frames_are_observed_without_a_tree() {
    let mut refused = StreamUsage::default();
    let (error, built) = observe(
        &mut refused,
        r#"{"error":{"code":503,"message":"overloaded","status":"UNAVAILABLE"}}"#,
    );
    assert_eq!(error.as_deref(), Some("overloaded"));
    assert_eq!(refused.failure(), Some(StreamFailure::Provider));
    assert!(!built, "a provider error is read where the frame lies");

    let mut failed = StreamUsage::default();
    let (error, built) = observe(
        &mut failed,
        r#"{"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}"#,
    );
    assert_eq!(error.as_deref(), Some("MALFORMED_FUNCTION_CALL"));
    assert_eq!(failed.failure(), Some(StreamFailure::Generation));
    assert!(!built, "a failed generation is read where the frame lies");

    let mut blocked = StreamUsage::default();
    let (error, built) = observe(
        &mut blocked,
        r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#,
    );
    assert_eq!(error, None);
    assert!(blocked.ended(), "a prompt block ends the stream");
    assert!(!built, "a prompt block is read where the frame lies");
}

#[test]
fn a_native_stream_bills_its_usage_and_builds_no_tree() {
    let wire = [
        sse(
            r#"{"candidates":[{"content":{"parts":[{"text":"a"}]}}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":1}}"#,
        ),
        sse(
            r#"{"candidates":[{"content":{"parts":[{"text":"b"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"totalTokenCount":10}}"#,
        ),
    ]
    .concat();
    for step in [1, 13, wire.len()] {
        let mut stream = StreamTranslate::new_same_proto("gemini").expect("a dialect");
        let mut relayed = Vec::new();
        for piece in wire.as_bytes().chunks(step) {
            relayed.extend(stream.feed(HOST, piece));
        }
        assert_eq!(relayed, wire.as_bytes(), "step={step}: verbatim");
        let usage = stream.usage().expect("the stream reports usage");
        assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
        assert!(stream.source_ended(), "step={step}");
        assert_eq!(stream.decode_calls.get(), 0, "step={step}: trees built");
    }
}

/// Each report beside the uncached input, output, cached and thinking counts that stand after it.
/// Several state a raw count equal to a normalized one (the input or output total) that is not the
/// raw count the stream holds, so taking the one for the other would drop a correction.
type Step = (&'static str, u64, u64, Option<u64>, Option<u64>);

const STEPS: [Step; 13] = [
    (
        r#"{"promptTokenCount":20,"cachedContentTokenCount":4,"candidatesTokenCount":3}"#,
        16,
        3,
        Some(4),
        None,
    ),
    (
        r#"{"candidatesTokenCount":3,"thoughtsTokenCount":2}"#,
        16,
        5,
        Some(4),
        Some(2),
    ),
    (r#"{"candidatesTokenCount":5}"#, 16, 7, Some(4), Some(2)),
    (r#"{"promptTokenCount":16}"#, 12, 7, Some(4), Some(2)),
    (r#"{"promptTokenCount":4}"#, 0, 7, Some(4), Some(2)),
    (r#"{"promptTokenCount":2}"#, 0, 7, Some(4), Some(2)),
    (r#"{"cachedContentTokenCount":1}"#, 1, 7, Some(1), Some(2)),
    (r#"{"thoughtsTokenCount":1.5}"#, 1, 0, Some(1), None),
    (r#"{"candidatesTokenCount":6.5}"#, 1, 8, Some(1), None),
    (
        r#"{"candidatesTokenCount":4,"thoughtsTokenCount":2}"#,
        1,
        6,
        Some(1),
        Some(2),
    ),
    (
        r#"{"candidatesTokenCount":null,"unknown":9}"#,
        1,
        6,
        Some(1),
        Some(2),
    ),
    (r#"{"candidatesTokenCount":"bad"}"#, 1, 0, Some(1), Some(2)),
    (r#"{"candidatesTokenCount":4}"#, 1, 6, Some(1), Some(2)),
];

#[test]
fn every_correction_stands_and_repeating_it_changes_nothing() {
    let mut usage = StreamUsage::default();
    for (stated, input, output, cached, thoughts) in STEPS {
        report(&mut usage, stated);
        let read = usage.latest().cloned().expect("a report was read");
        assert_eq!(
            (
                read.input_tokens,
                read.output_tokens,
                read.cache_read_input_tokens,
                read.detail.reasoning_tokens,
            ),
            (input, output, cached, thoughts),
            "{stated}"
        );
        assert_eq!(
            !read.detail.refused_counts.is_empty(),
            stated.contains("bad"),
            "{stated}"
        );
        report(&mut usage, stated);
        assert_eq!(usage.latest(), Some(&read), "repeated: {stated}");
    }
}

#[test]
fn a_stated_zero_and_a_new_total_are_never_taken_for_repeats() {
    use crate::codec::ir::open_class::UNITEMIZED_TOKENS_CLASS;

    let mut usage = StreamUsage::default();
    report(&mut usage, r#"{"promptTokenCount":7}"#);
    let read = usage.latest().expect("a report was read");
    assert!(!read.has_exact_count("output"), "not stated yet");

    report(
        &mut usage,
        r#"{"candidatesTokenCount":0,"toolUsePromptTokenCount":0}"#,
    );
    let read = usage.latest().expect("a report was read");
    assert!(read.has_exact_count("output"), "a stated zero is a count");
    assert_eq!(read.detail.tool_use_prompt_tokens, Some(0));

    for (stated, gap) in [("10", Some(3_u64)), ("7", None), ("9", Some(2))] {
        report(&mut usage, &format!(r#"{{"totalTokenCount":{stated}}}"#));
        let billed = usage
            .latest()
            .expect("a report was read")
            .to_token_usage()
            .open_units;
        assert_eq!(billed.get(UNITEMIZED_TOKENS_CLASS).copied(), gap);
    }
}

#[test]
fn modality_lists_and_informational_words_follow_the_latest_frame() {
    let mut usage = StreamUsage::default();
    for (list, audio, text) in [
        (
            r#"[{"modality":"AUDIO","tokenCount":3},{"modality":"TEXT","tokenCount":9}]"#,
            Some(3),
            Some(9),
        ),
        (
            r#"[{"modality":"AUDIO","tokenCount":2},{"modality":"AUDIO","tokenCount":3},{"modality":"TEXT","tokenCount":9}]"#,
            Some(2),
            Some(9),
        ),
        (
            r#"[{"modality":"TEXT","tokenCount":8},{"modality":"TEXT","tokenCount":9}]"#,
            None,
            Some(9),
        ),
        ("[]", None, None),
    ] {
        let stated = format!(r#"{{"promptTokenCount":12,"promptTokensDetails":{list}}}"#);
        for pass in ["first", "repeated"] {
            report(&mut usage, &stated);
            let detail = &usage.latest().expect("a report was read").detail;
            assert_eq!(detail.input_audio_tokens, audio, "{pass}: {list}");
            let by = detail.by_modality.as_ref().expect("a list was stated");
            assert_eq!((by.input.audio, by.input.text), (audio, text), "{list}");
        }
    }

    for (stamp, lane, tier, word) in [
        ("2026-01-01T00:00:00Z", "ON_DEMAND", "flex", "flex"),
        ("2026-01-01T00:00:01Z", "ON_DEMAND", "flex", "flex"),
        ("2026-01-01T00:00:01Z", "PROVISIONED", "flex", "flex"),
        (
            "2026-01-01T00:00:01Z",
            "PROVISIONED",
            "unspecified",
            "standard",
        ),
    ] {
        let data = format!(
            r#"{{"createTime":"{stamp}","usageMetadata":{{"trafficType":"{lane}","serviceTier":"{tier}"}}}}"#
        );
        let _ = observe(&mut usage, &data);
        let detail = &usage.latest().expect("a report was read").detail;
        assert_eq!(detail.create_time.as_deref(), Some(stamp));
        assert_eq!(detail.traffic_type.as_deref(), Some(lane));
        assert_eq!(detail.service_tier.as_deref(), Some(word));
    }
}

#[test]
fn a_relay_reports_usage_only_when_it_moves_and_ends_on_the_exact_counts() {
    const TEXT: &str = r#"{"candidates":[{"content":{"parts":[{"text":"a"}]}}]}"#;
    const FIRST: &str = r#"{"candidates":[{"content":{"parts":[{"text":"b"}]}}],"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":40,"candidatesTokenCount":10,"thoughtsTokenCount":5,"totalTokenCount":115}}"#;
    // The same report, its members in another order.
    const AGAIN: &str = r#"{"usageMetadata":{"totalTokenCount":115,"thoughtsTokenCount":5,"candidatesTokenCount":10,"cachedContentTokenCount":40,"promptTokenCount":100},"candidates":[{"content":{"parts":[{"text":"c"}]}}]}"#;
    const LAST: &str = r#"{"candidates":[{"content":{"parts":[{"text":"d"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":40,"candidatesTokenCount":30,"thoughtsTokenCount":12,"totalTokenCount":142}}"#;

    let handler = crate::codec::DECLS
        .iter()
        .find(|decl| decl.name == "gemini")
        .and_then(|decl| decl.handler)
        .and_then(|handler| handler.operation_handler(OpVerb::CHAT))
        .expect("the gemini dialect serves chat");
    let mut relay = Relay::new_for_operation(
        RelayCtx {
            ingress: "gemini",
            egress: "gemini",
            far_is_stream: true,
            json_array: false,
            client_include_usage: true,
            request: None,
            handler,
            meter: true,
            translate_cap: 1 << 16,
            reported_model: "",
        },
        OpVerb::CHAT,
    );

    let mut reported = None;
    for (data, moved) in [
        (TEXT, None),
        (FIRST, Some((60, 15))),
        (AGAIN, None),
        (TEXT, None),
        (FIRST, None),
        (LAST, Some((60, 42))),
        (LAST, None),
    ] {
        let frame = sse(data);
        match relay.feed(HOST, frame.as_bytes()).0 {
            Fed::Bytes(bytes) => assert_eq!(&*bytes, frame.as_bytes(), "verbatim"),
            Fed::Nothing => panic!("a whole frame is relayed as it arrives"),
        }
        let update = relay.streamed_usage_update(HOST);
        let counts = update.as_ref().map(|usage| (usage.input, usage.output));
        assert_eq!(counts, moved, "{data}");
        reported = update.or(reported);
    }

    let end = relay.end(HOST);
    assert_eq!(end.usage, reported, "the end states the last report");
    assert_eq!(end.unread, None);
    let usage = end.usage.expect("the stream reported usage");
    assert_eq!((usage.input, usage.output), (60, 42));
    assert_eq!(usage.cache_read, Some(40));
    assert!(usage.open_units.is_empty(), "the stated total reconciles");
    let exact = usage.exact_counts.expect("exact counts");
    assert_eq!(exact.len(), 3);
    assert_eq!(exact["input"], 60_u64);
    assert_eq!(exact["output"], 42_u64);
    assert_eq!(exact["cache_read"], 40_u64);
}
