// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CITATION CARRIAGE, STREAM ≡ NON-STREAM, END TO END (upstream citations reach
//! clients; the IR maps a field wherever the target dialect can carry it). 1.5.5 dropped the
//! citations a STREAMED Cohere or Responses upstream sent; its buffered answers kept them.

use super::*;
use crate::common::tree::{self, json, JsonContainerTrait, JsonValueTrait, Value};

/// These URL sources have a native representation without an Anthropic encrypted search index.
const CITING_CLIENTS: [&str; 4] = ["bedrock", "gemini", "responses", "cohere"];

const TEXT: &str = "The sky is blue. It scatters.";
const URL_A: &str = "https://example.com/sky";
const URL_B: &str = "https://example.org/rayleigh";

fn sse(frames: &[(&str, Value)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (et, data) in frames {
        write_sse_frame(&mut out, et, &tree::shared(data));
    }
    out
}

fn responses_annotations() -> Value {
    json!([
        {"type": "url_citation", "url": URL_A, "title": "Why the sky is blue",
         "start_index": 0, "end_index": 15},
        {"type": "url_citation", "url": URL_B, "title": "Rayleigh scattering",
         "start_index": 17, "end_index": 29}
    ])
}

fn responses_buffered() -> Value {
    json!({
        "id": "resp_cit", "object": "response", "created_at": 1_720_000_000_u64,
        "model": "gpt-4o", "status": "completed",
        "output": [{
            "type": "message", "id": "msg_1", "status": "completed", "role": "assistant",
            "content": [{"type": "output_text", "text": TEXT, "annotations": responses_annotations()}]
        }],
        "usage": {"input_tokens": 5, "output_tokens": 7, "total_tokens": 12}
    })
}

fn responses_stream() -> Vec<u8> {
    let item = json!({"type": "message", "id": "msg_1", "role": "assistant", "content": []});
    let mut frames: Vec<(&str, Value)> = vec![
        (
            "response.created",
            json!({"type": "response.created",
            "response": {"id": "resp_cit", "created_at": 1_720_000_000_u64, "model": "gpt-4o"}}),
        ),
        (
            "response.output_item.added",
            json!({"type": "response.output_item.added",
            "output_index": 0, "item": item}),
        ),
        (
            "response.content_part.added",
            json!({"type": "response.content_part.added",
            "output_index": 0, "content_index": 0,
            "part": {"type": "output_text", "text": "", "annotations": []}}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta",
            "output_index": 0, "content_index": 0, "delta": "The sky is blue. "}),
        ),
        (
            "response.output_text.delta",
            json!({"type": "response.output_text.delta",
            "output_index": 0, "content_index": 0, "delta": "It scatters."}),
        ),
    ];
    for (i, a) in responses_annotations()
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        frames.push((
            "response.output_text.annotation.added",
            json!({
            "type": "response.output_text.annotation.added", "item_id": "msg_1",
            "output_index": 0, "content_index": 0, "annotation_index": i, "annotation": a}),
        ));
    }
    frames.push((
        "response.output_text.done",
        json!({"type": "response.output_text.done",
        "output_index": 0, "content_index": 0, "text": TEXT}),
    ));
    frames.push((
        "response.content_part.done",
        json!({"type": "response.content_part.done",
        "output_index": 0, "content_index": 0,
        "part": {"type": "output_text", "text": TEXT, "annotations": responses_annotations()}}),
    ));
    frames.push((
        "response.output_item.done",
        json!({"type": "response.output_item.done",
        "output_index": 0, "item": responses_buffered()["output"][0].clone()}),
    ));
    frames.push((
        "response.completed",
        json!({"type": "response.completed",
        "response": responses_buffered()}),
    ));
    sse(&frames)
}

fn cohere_citations() -> [Value; 2] {
    [
        json!({"start": 0, "end": 15, "text": "The sky is blue", "type": "TEXT_CONTENT",
            "sources": [{"type": "document", "id": "doc:0",
                         "document": {"title": "Why the sky is blue", "url": URL_A}}]}),
        json!({"start": 17, "end": 29, "text": "It scatters", "type": "TEXT_CONTENT",
            "sources": [{"type": "document", "id": "doc:1",
                         "document": {"title": "Rayleigh scattering", "url": URL_B}}]}),
    ]
}

fn cohere_buffered() -> Value {
    json!({
        "id": "c1", "finish_reason": "COMPLETE",
        "message": {"role": "assistant", "content": [{"type": "text", "text": TEXT}],
                    "citations": cohere_citations()},
        "usage": {"tokens": {"input_tokens": 5, "output_tokens": 7}}
    })
}

fn cohere_stream() -> Vec<u8> {
    let [a, b] = cohere_citations();
    let frames = [
        json!({"type": "message-start", "id": "c1",
                           "delta": {"message": {"role": "assistant"}}}),
        json!({"type": "content-start", "index": 0,
                           "delta": {"message": {"content": {"type": "text", "text": ""}}}}),
        json!({"type": "content-delta", "index": 0,
                           "delta": {"message": {"content": {"text": "The sky is blue. "}}}}),
        json!({"type": "content-delta", "index": 0,
                           "delta": {"message": {"content": {"text": "It scatters."}}}}),
        json!({"type": "citation-start", "index": 0,
                           "delta": {"message": {"citations": a}}}),
        json!({"type": "citation-end", "index": 0}),
        json!({"type": "citation-start", "index": 1,
                           "delta": {"message": {"citations": b}}}),
        json!({"type": "citation-end", "index": 1}),
        json!({"type": "content-end", "index": 0}),
        json!({"type": "message-end",
                           "delta": {"finish_reason": "COMPLETE",
                                     "usage": {"tokens": {"input_tokens": 5, "output_tokens": 7}}}}),
    ];
    let named: Vec<(&str, Value)> = frames
        .iter()
        .map(|f| (f["type"].as_str().unwrap(), f.clone()))
        .collect();
    sse(&named)
}

/// Every citation-identifying string the upstream answer carries: both sources' URL and title.
const MARKS: [&str; 4] = [URL_A, "Why the sky is blue", URL_B, "Rayleigh scattering"];

/// Which of `MARKS` a client's wire bytes carry. Read off the WIRE, not re-read through busbar's own
/// reader, because the client is a native SDK: a Responses client finds the annotations on
/// `content_part.done`/`output_item.done`/`response.completed`, a Gemini client reads every
/// chunk's `citationMetadata`, a Bedrock client reads the event-stream payload JSON.
fn carried(wire: &[u8]) -> Vec<&'static str> {
    let text = String::from_utf8_lossy(wire);
    MARKS.iter().copied().filter(|m| text.contains(m)).collect()
}

/// The client's streamed wire: the upstream's native stream through `StreamTranslate`, the
/// production seam; a same-dialect hop is a verbatim passthrough.
fn streamed_wire(upstream: &str, client: &str, upstream_bytes: &[u8]) -> Vec<u8> {
    match StreamTranslate::new(client, upstream) {
        Some(mut st) => {
            let mut out = st.feed(crate::codec::test_host::HOST, upstream_bytes);
            out.extend_from_slice(&st.finish(crate::codec::test_host::HOST));
            out
        }
        None => upstream_bytes.to_vec(),
    }
}

/// The client's buffered body: upstream reader → IR → client writer; a same-dialect hop is a
/// verbatim passthrough, exactly as on the stream.
fn buffered_wire(upstream: &str, client: &str, upstream_body: &Value) -> Vec<u8> {
    if upstream == client {
        return upstream_body.to_string().into_bytes();
    }
    let ir = protocol_for(upstream)
        .expect("upstream dialect")
        .reader()
        .read_response(crate::codec::test_host::HOST, &tree::shared(upstream_body))
        .unwrap_or_else(|e| panic!("{upstream}: buffered read: {e:?}"));
    protocol_for(client)
        .expect("client dialect")
        .writer()
        .write_response(crate::codec::test_host::HOST, &ir)
        .to_string()
        .into_bytes()
}

fn assert_carriage(upstream: &str, stream: &[u8], body: &Value) {
    for client in CITING_CLIENTS {
        let buffered = carried(&buffered_wire(upstream, client, body));
        let streamed = carried(&streamed_wire(upstream, client, stream));
        assert!(
            !buffered.is_empty(),
            "{upstream} upstream → {client} client: the BUFFERED answer carries the citations"
        );
        assert_eq!(
            streamed, buffered,
            "{upstream} upstream → {client} client: the STREAMED answer carries what the BUFFERED \
             answer carries (1.5.5 dropped a streamed {upstream} upstream's citations)"
        );
    }

    let ir = protocol_for(upstream)
        .unwrap()
        .reader()
        .read_response(crate::codec::test_host::HOST, &tree::shared(body))
        .unwrap();
    let (buffered, dropped) = crate::codec::drops::scope(
        crate::codec::drops::Seam {
            direction: crate::codec::drops::Direction::Response,
            ingress: "anthropic",
            egress: upstream,
        },
        || {
            protocol_for("anthropic")
                .unwrap()
                .writer()
                .write_response(crate::codec::test_host::HOST, &ir)
        },
    );
    assert_eq!(buffered["content"][0]["text"], TEXT, "{buffered}");
    assert_eq!(buffered["usage"]["input_tokens"], 5, "{buffered}");
    assert_eq!(buffered["usage"]["output_tokens"], 7, "{buffered}");
    assert!(
        carried(buffered.to_string().as_bytes()).is_empty(),
        "{buffered}"
    );
    assert!(
        !buffered.to_string().contains("encrypted_index"),
        "{buffered}"
    );
    assert!(
        !dropped.is_empty(),
        "{upstream}: buffered citation loss is audited"
    );
    let mut translated = StreamTranslate::new("anthropic", upstream).unwrap();
    let mut wire = translated.feed(crate::codec::test_host::HOST, stream);
    wire.extend(translated.finish(crate::codec::test_host::HOST));
    assert!(
        carried(&wire).is_empty(),
        "{}",
        String::from_utf8_lossy(&wire)
    );
    let text = String::from_utf8(wire).unwrap();
    let answer: String = text
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| tree::try_read(data))
        .filter_map(|frame| frame["delta"]["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(answer, TEXT, "{text}");
    assert!(
        !text.contains("citations_delta") && !text.contains("encrypted_index"),
        "{text}"
    );
    let usage = translated.usage().unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (5, 7));
    assert!(
        !translated.dropped().is_empty(),
        "{upstream}: streamed citation loss is audited"
    );
}

#[test]
fn responses_upstream_streamed_citations_reach_every_citing_client_as_buffered() {
    assert_carriage("responses", &responses_stream(), &responses_buffered());
}

#[test]
fn cohere_upstream_streamed_citations_reach_every_citing_client_as_buffered() {
    assert_carriage("cohere", &cohere_stream(), &cohere_buffered());
}

fn native_frames(client: &str, bytes: &[u8]) -> Vec<serde_json::Value> {
    if client == "bedrock" {
        let mut bytes = bytes.to_vec();
        let (frames, _, _) = crate::codec::eventstream::drain_frames_checked(&mut bytes, None);
        assert!(bytes.is_empty(), "complete native event-stream frames");
        frames
            .into_iter()
            .map(|(kind, body)| {
                let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                value["event"] = serde_json::json!(kind);
                value
            })
            .collect()
    } else {
        std::str::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter(|data| *data != "[DONE]")
            .map(|data| serde_json::from_str(data).expect("native JSON event"))
            .collect()
    }
}

#[test]
fn late_cohere_citations_precede_each_native_close_including_more_than_128_parts() {
    let host = crate::codec::test_host::HOST;
    for count in [2, 129] {
        for client in ["responses", "bedrock"] {
            let mut translate = StreamTranslate::new(client, "cohere").unwrap();
            let mut native = Vec::new();
            let mut output = Vec::new();
            let start = sse(&[(
                "message-start",
                json!({"type":"message-start", "id":"c1", "delta":{"message":{"role":"assistant"}}}),
            )]);
            native.extend_from_slice(&start);
            output.extend(translate.feed(host, &start));
            for index in 0..count {
                let part = sse(&[
                    (
                        "content-start",
                        json!({"type":"content-start", "index":index, "delta":{"message":{"content":{"type":"text","text":""}}}}),
                    ),
                    (
                        "content-delta",
                        json!({"type":"content-delta", "index":index, "delta":{"message":{"content":{"text":"x"}}}}),
                    ),
                    ("content-end", json!({"type":"content-end", "index":index})),
                ]);
                native.extend_from_slice(&part);
                let early = translate.feed(host, &part);
                let frames = native_frames(client, &early);
                assert!(
                    frames.iter().any(|frame| {
                        if client == "responses" {
                            frame["type"] == "response.output_text.delta" && frame["delta"] == "x"
                        } else {
                            frame["event"] == "contentBlockDelta" && frame["delta"]["text"] == "x"
                        }
                    }),
                    "{client}: part {index} must stream before any late citation"
                );
                assert!(!frames
                    .iter()
                    .any(|frame| frame["type"] == "response.output_item.done"
                        || frame["event"] == "contentBlockStop"));
                output.extend(early);
            }
            for index in 0..count {
                let citation = sse(&[(
                    "citation-start",
                    json!({"type":"citation-start", "index":index,
                    "delta":{"message":{"citations":{"start":index,"end":index+1,"text":"x","type":"TEXT_CONTENT",
                    "sources":[{"type":"document","document":{"title":format!("source-{index}"),"url":format!("https://example.com/{index}")}}]}}}}),
                )]);
                native.extend_from_slice(&citation);
                for chunk in citation.chunks(7) {
                    output.extend(translate.feed(host, chunk));
                }
            }
            let end = sse(&[(
                "message-end",
                json!({"type":"message-end", "delta":{"finish_reason":"COMPLETE", "usage":{"tokens":{"input_tokens":5,"output_tokens":7}}}}),
            )]);
            native.extend_from_slice(&end);
            output.extend(translate.feed(host, &end));
            output.extend(translate.finish(host));
            assert!(!translate.aborted(), "{client}, {count}");
            let usage = translate.usage().unwrap();
            assert_eq!((usage.input_tokens, usage.output_tokens), (5, 7));
            let frames = native_frames(client, &output);
            if client == "responses" {
                let completed = frames
                    .iter()
                    .find(|f| f["type"] == "response.completed")
                    .unwrap();
                assert_eq!(
                    completed["response"]["output"].as_array().unwrap().len(),
                    count
                );
                for index in 0..count {
                    let positions = [
                        "response.output_item.added",
                        "response.content_part.added",
                        "response.output_text.delta",
                        "response.content_part.done",
                        "response.output_item.done",
                    ]
                    .map(|kind| {
                        frames
                            .iter()
                            .position(|f| f["type"] == kind && f["output_index"] == index)
                            .unwrap()
                    });
                    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
                    let done = &frames[positions[3]];
                    let annotations = &done["part"]["annotations"];
                    assert_eq!(annotations.as_array().unwrap().len(), 1);
                    assert_eq!(
                        annotations[0]["url"],
                        format!("https://example.com/{index}")
                    );
                    assert_eq!(annotations[0]["start_index"], 0);
                    assert_eq!(annotations[0]["end_index"], 1);
                    assert_eq!(
                        completed["response"]["output"][index]["content"][0]["annotations"],
                        *annotations
                    );
                }
            } else {
                let mut closed = std::collections::BTreeSet::new();
                let mut cited = std::collections::BTreeSet::new();
                for frame in &frames {
                    if let Some(index) = frame["contentBlockIndex"].as_u64() {
                        assert!(
                            !closed.contains(&index),
                            "no delta or second stop after close: {frame}"
                        );
                        if frame["delta"].get("citation").is_some() {
                            assert!(frame
                                .to_string()
                                .contains(&format!("https://example.com/{index}")));
                            cited.insert(index);
                        }
                        if frame["event"] == "contentBlockStop" {
                            assert!(cited.contains(&index));
                            closed.insert(index);
                        }
                    }
                }
                assert_eq!(closed.len(), count);
                assert_eq!(cited.len(), count);
            }
            let mut passthrough = StreamTranslate::new_same_proto("cohere").unwrap();
            let mut relayed = passthrough.feed(host, &native);
            relayed.extend(passthrough.finish(host));
            assert_eq!(relayed, native, "same-dialect bytes are untouched");
        }
    }
}

#[test]
fn deferred_cohere_citation_blocks_close_on_eof_and_provider_error() {
    let host = crate::codec::test_host::HOST;
    let text = sse(&[
        (
            "message-start",
            json!({"type":"message-start","delta":{"message":{"role":"assistant"}}}),
        ),
        (
            "content-start",
            json!({"type":"content-start","index":0,"delta":{"message":{"content":{"type":"text","text":"x"}}}}),
        ),
        ("content-end", json!({"type":"content-end","index":0})),
        (
            "citation-start",
            json!({"type":"citation-start","delta":{"message":{"citations":{"start":0,"end":1,"text":"x","sources":[{"type":"document","document":{"url":URL_A,"title":"source"}}]}}}}),
        ),
    ]);
    for client in ["responses", "bedrock"] {
        for failed in [false, true] {
            let mut translate = StreamTranslate::new(client, "cohere").unwrap();
            let mut output = translate.feed(host, &text);
            if failed {
                output.extend(translate.feed(host, &sse(&[("message-end", json!({"type":"message-end","delta":{"finish_reason":"ERROR","usage":{"tokens":{"input_tokens":5,"output_tokens":7}}}}))])));
            }
            output.extend(translate.finish(host));
            let frames = native_frames(client, &output);
            let stops: Vec<_> = frames
                .iter()
                .enumerate()
                .filter(|(_, frame)| {
                    frame["type"] == "response.output_item.done"
                        || frame["event"] == "contentBlockStop"
                })
                .collect();
            assert_eq!(stops.len(), 1, "{client}, failed={failed}");
            let cited = frames
                .iter()
                .position(|frame| {
                    if client == "responses" {
                        frame["type"] == "response.content_part.done"
                            && frame.to_string().contains(URL_A)
                    } else {
                        frame["delta"].get("citation").is_some()
                            && frame.to_string().contains(URL_A)
                    }
                })
                .expect("native citation before close");
            assert!(cited < stops[0].0);
            if failed {
                assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
                let usage = translate.usage().unwrap();
                assert_eq!((usage.input_tokens, usage.output_tokens), (5, 7));
            }
        }
    }
}
