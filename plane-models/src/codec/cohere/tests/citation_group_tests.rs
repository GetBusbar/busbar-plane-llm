// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;
use crate::codec::drops::{scope, Direction, Seam};
use crate::codec::test_host::HOST;
use serde_json::{json, Value};

const URL_A: &str = "https://example.org/one";
const URL_B: &str = "https://example.org/two";
const PRIVATE_URL: &str = "https://example.org/private";

fn sources() -> Value {
    json!([
        {"type": "document", "id": "no-url", "document": {"title": "Title only"}},
        {"id": "cohere-only-id", "document": {"url": URL_A, "title": "One"}},
        {"type": "tool", "document": {"url": PRIVATE_URL}},
        {"type": "unknown", "document": {"url": PRIVATE_URL}},
        {"tool_output": {}, "document": {"url": PRIVATE_URL}},
        {"type": "document", "id": "cohere-only-id-2", "document": {"url": URL_B, "title": "Two"}}
    ])
}

fn visible_group() -> Value {
    json!({"type": "TEXT_CONTENT", "content_index": 2, "start": 0, "end": 6,
           "text": "answer", "sources": sources()})
}

fn private_group(kind: &str, content_index: usize) -> Value {
    json!({"type": kind, "content_index": content_index, "start": 0, "end": 6,
           "text": "secret", "uri": PRIVATE_URL,
           "sources": [{"type": "document", "document": {"url": PRIVATE_URL}}]})
}

#[test]
fn cohere_citation_groups_preserve_all_sources_and_keep_private_locators_out_of_visible_text() {
    let groups = json!([
        private_group("THINKING_CONTENT", 1),
        private_group("PLAN", 0),
        private_group("TEXT_CONTENT", 1),
        visible_group(),
        visible_group()
    ]);
    let message = json!({"role": "assistant", "content": [
        {"type": "text", "text": "Before "},
        {"type": "thinking", "thinking": "secret"},
        {"type": "text", "text": "answer"}
    ], "citations": groups});
    let body = json!({"id": "c1", "finish_reason": "COMPLETE", "message": message});
    let ir = CohereReader.read_response(HOST, &body).unwrap();
    let chat = protocol_for(PROTO_OPENAI)
        .unwrap()
        .writer()
        .write_response(HOST, &ir);
    let annotations = chat["choices"][0]["message"]["annotations"]
        .as_array()
        .unwrap();
    assert_eq!(annotations.len(), 4, "{chat}");
    for pair in annotations.as_chunks::<2>().0 {
        for (entry, (url, title)) in pair.iter().zip([(URL_A, "One"), (URL_B, "Two")]) {
            assert_eq!(
                entry["url_citation"],
                json!({
                    "url": url, "title": title, "start_index": 7, "end_index": 13
                })
            );
        }
    }
    let gemini = protocol_for(PROTO_GEMINI)
        .unwrap()
        .writer()
        .write_response(HOST, &ir);
    assert!(!gemini.to_string().contains(PRIVATE_URL), "{gemini}");
    let writer = CohereWriter;
    let native = writer.write_response(HOST, &ir);
    assert_eq!(native["message"]["citations"], groups);

    let request = json!({"model": "m", "messages": [message]});
    let (ir, dropped) = scope(
        Seam {
            direction: Direction::Request,
            ingress: PROTO_COHERE,
            egress: PROTO_RESPONSES,
        },
        || CohereReader.read_request(&request).unwrap(),
    );
    assert!(
        dropped.iter().any(|path| path == "messages[].citations"),
        "{dropped:?}"
    );
    let translated = protocol_for(PROTO_RESPONSES)
        .unwrap()
        .writer()
        .write_request(HOST, &ir);
    let wire = translated.to_string();
    assert!(wire.contains(URL_A) && wire.contains(URL_B), "{wire}");
    assert!(
        !wire.contains(PRIVATE_URL) && !wire.contains("cohere-only-id"),
        "{wire}"
    );
}

#[test]
fn cohere_source_only_groups_reach_targets_that_accept_unanchored_metadata() {
    let group = json!({"type": "TEXT_CONTENT", "sources": sources()});
    let body = json!({"id": "c1", "finish_reason": "COMPLETE", "message": {
        "role": "assistant", "content": [{"type": "text", "text": "answer"}],
        "citations": [group]
    }});
    let (ir, dropped) = scope(
        Seam {
            direction: Direction::Response,
            ingress: PROTO_OPENAI,
            egress: PROTO_COHERE,
        },
        || CohereReader.read_response(HOST, &body).unwrap(),
    );
    assert_eq!(dropped, ["message.citations"]);

    let writer = CohereWriter;
    let native = writer.write_response(HOST, &ir);
    assert_eq!(native["message"]["citations"], json!([group]));
    let gemini = protocol_for(PROTO_GEMINI)
        .unwrap()
        .writer()
        .write_response(HOST, &ir);
    assert_eq!(
        gemini["candidates"][0]["citationMetadata"]["citationSources"],
        json!([
            {"title": "Title only"}, {"uri": URL_A, "title": "One"}, {"uri": URL_B, "title": "Two"}
        ])
    );
    for target in [PROTO_OPENAI, PROTO_RESPONSES] {
        let out = protocol_for(target)
            .unwrap()
            .writer()
            .write_response(HOST, &ir);
        assert!(!out.to_string().contains(URL_A), "{out}");
    }
}

#[test]
fn cohere_citation_stream_binds_only_to_the_matching_visible_part() {
    let citation_frame = |index: usize, citation: Value| {
        json!({"type": "citation-start", "index": index,
               "delta": {"message": {"citations": citation}}})
    };
    let frames = [
        json!({"type": "message-start", "id": "c1"}),
        json!({"type": "content-start", "index": 0,
               "delta": {"message": {"content": {"type": "text", "text": "Before "}}}}),
        json!({"type": "content-end", "index": 0}),
        json!({"type": "content-start", "index": 1,
               "delta": {"message": {"content": {"type": "thinking", "thinking": "secret"}}}}),
        json!({"type": "content-end", "index": 1}),
        json!({"type": "content-start", "index": 2,
               "delta": {"message": {"content": {"type": "text", "text": "answer"}}}}),
        citation_frame(0, private_group("PLAN", 2)),
        citation_frame(1, private_group("TEXT_CONTENT", 1)),
        citation_frame(2, visible_group()),
        json!({"type": "content-end", "index": 2}),
        citation_frame(3, visible_group()),
        json!({"type": "message-end", "delta": {"finish_reason": "COMPLETE"}}),
    ];
    let stream: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    let mut translator =
        crate::codec::proto_stream::StreamTranslate::new(PROTO_OPENAI, PROTO_COHERE).unwrap();
    let mut out = translator.feed(HOST, stream.as_bytes());
    out.extend(translator.finish(HOST));
    assert!(translator
        .dropped()
        .iter()
        .any(|path| path == SOURCE_STREAM_CITATIONS));
    let wire = String::from_utf8(out).unwrap();
    assert!(!wire.contains(PRIVATE_URL), "{wire}");
    let annotations = wire
        .lines()
        .filter_map(|line| {
            let frame: Value = serde_json::from_str(line.strip_prefix("data: ")?).ok()?;
            frame["choices"][0]["delta"]["annotations"]
                .as_array()
                .cloned()
        })
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(annotations.len(), 2, "{wire}");
    for (entry, url) in annotations.iter().zip([URL_A, URL_B]) {
        assert_eq!(entry["url_citation"]["url"], url);
        assert_eq!(entry["url_citation"]["start_index"], 7);
        assert_eq!(entry["url_citation"]["end_index"], 13);
    }

    let mut state = crate::codec::ir::StreamDecodeState::default();
    let writer = CohereWriter;
    let starts: Vec<_> = frames
        .iter()
        .flat_map(|frame| CohereReader.read_response_events(HOST, "", frame, &mut state))
        .flat_map(|event| writer.write_response_events(HOST, &event))
        .filter(|(_, frame)| frame["type"] == "citation-start")
        .collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(
        starts[0].1["delta"]["message"]["citations"],
        visible_group()
    );
}

#[test]
fn cohere_group_expansion_is_charged_before_cloning_sources() {
    use crate::codec::ir::IrBlock;

    let mut blocks = vec![IrBlock::text("answer")];
    let group = json!({"start": 0, "end": 6, "sources": sources()});
    let mut budget = CohereCitationBudget::default();
    budget.charge(0, 65534).unwrap();
    let raw = crate::codec::json::legacy::to_contract(&group).unwrap();
    assert!(attach_cohere_citations(
        &mut blocks,
        vec![read_cohere_citation(&raw).unwrap()],
        &mut budget,
        &[],
        SOURCE_RESPONSE_CITATIONS.path
    )
    .is_err());
    assert_eq!(blocks, [IrBlock::text("answer")]);
}

#[test]
fn cohere_empty_indexed_citation_keeps_source_metadata_without_an_answer_span() {
    let group = json!({"type": "TEXT_CONTENT", "content_index": 1, "start": 0, "end": 0,
        "text": "answer", "sources": [{"type":"document", "document":{"url": URL_A, "title":"One"}}]});
    let source_only = json!([{"uri": URL_A, "title": "One"}]);
    let body = json!({"id": "c1", "finish_reason": "COMPLETE", "message": {
        "role": "assistant",
        "content": [{"type":"text","text":"Before "}, {"type":"text","text":""},
                    {"type":"text","text":"answer"}],
        "citations": [group]
    }});
    let frames = [
        json!({"type": "message-start", "id": "c1"}),
        json!({"type": "content-start", "index": 0,
               "delta": {"message": {"content": {"type": "text", "text": "Before "}}}}),
        json!({"type": "content-end", "index": 0}),
        json!({"type": "content-start", "index": 1,
               "delta": {"message": {"content": {"type": "text", "text": ""}}}}),
        json!({"type": "citation-start", "index": 0,
               "delta": {"message": {"citations": group}}}),
        json!({"type": "citation-end", "index": 0}),
        json!({"type": "content-end", "index": 1}),
        json!({"type": "content-start", "index": 2,
               "delta": {"message": {"content": {"type": "text", "text": "answer"}}}}),
        json!({"type": "content-end", "index": 2}),
        json!({"type": "message-end", "delta": {"finish_reason": "COMPLETE"}}),
    ];
    let stream: String = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect();
    let translate_stream = |target| {
        let mut translator =
            crate::codec::proto_stream::StreamTranslate::new(target, PROTO_COHERE).unwrap();
        let mut out = translator.feed(HOST, stream.as_bytes());
        out.extend(translator.finish(HOST));
        String::from_utf8(out).unwrap()
    };

    let ir = CohereReader.read_response(HOST, &body).unwrap();
    for target in [PROTO_OPENAI, PROTO_RESPONSES] {
        let buffered = protocol_for(target)
            .unwrap()
            .writer()
            .write_response(HOST, &ir);
        let streamed = translate_stream(target);
        assert!(!buffered.to_string().contains(URL_A), "{buffered}");
        assert!(!streamed.contains(URL_A), "{streamed}");
    }

    let writer = CohereWriter;
    let native = writer.write_response(HOST, &ir);
    assert_eq!(native["message"]["citations"], json!([group]));
    let mut state = crate::codec::ir::StreamDecodeState::default();
    let writer = CohereWriter;
    let native_stream: Vec<_> = frames
        .iter()
        .flat_map(|frame| CohereReader.read_response_events(HOST, "", frame, &mut state))
        .flat_map(|event| writer.write_response_events(HOST, &event))
        .filter(|(_, frame)| frame["type"] == "citation-start")
        .map(|(_, frame)| frame["delta"]["message"]["citations"].clone())
        .collect();
    assert_eq!(native_stream, [group]);

    let buffered = protocol_for(PROTO_GEMINI)
        .unwrap()
        .writer()
        .write_response(HOST, &ir);
    assert_eq!(
        buffered["candidates"][0]["citationMetadata"]["citationSources"],
        source_only
    );
    let streamed = translate_stream(PROTO_GEMINI);
    let raw_sources: Vec<_> = streamed
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data: ")?).ok())
        .filter_map(|frame| {
            frame["candidates"][0]["citationMetadata"]["citationSources"]
                .as_array()
                .cloned()
        })
        .flatten()
        .collect();
    assert_eq!(json!(raw_sources), source_only, "{streamed}");
}
