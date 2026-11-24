// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;
use crate::codec::ir::{IrCitation, IrDelta, IrRole};

fn start(writer: &CohereWriter) {
    writer.write_response_event(
        crate::codec::test_host::HOST,
        &IrStreamEvent::MessageStart {
            role: IrRole::Assistant,
            id: Some("fixed".into()),
            usage: None,
            created: None,
            model: None,
        },
    );
}

fn citations(
    writer: &CohereWriter,
    index: usize,
    count: usize,
) -> Vec<(String, serde_json::Value)> {
    writer.write_response_events(
        crate::codec::test_host::HOST,
        &IrStreamEvent::BlockDelta {
            index,
            delta: IrDelta::CitationsDelta(
                (0..count)
                    .map(|n| IrCitation {
                        url: Some(format!("https://example.org/{n}")),
                        ..Default::default()
                    })
                    .collect(),
            ),
        },
    )
}

fn assert_pairs(frames: &[(String, serde_json::Value)], first: usize, count: usize) {
    assert_eq!(frames.len(), count * 2);
    for (n, pair) in frames.as_chunks::<2>().0.iter().enumerate() {
        assert_eq!(pair[0].1["type"], "citation-start");
        assert_eq!(pair[1].1["type"], "citation-end");
        assert_eq!(pair[0].1["index"], first + n);
        assert_eq!(pair[1].1["index"], first + n);
    }
}

#[test]
fn citation_ordinals_span_deltas_and_blocks_and_restart_after_message_stop() {
    let writer = CohereWriter;
    start(&writer);
    assert_pairs(&citations(&writer, 42, 2), 0, 2);
    start(&writer); // A repeated start belongs to the same message.
    assert_pairs(&citations(&writer, 42, 1), 2, 1);
    assert_pairs(&citations(&writer, 87, 2), 3, 2);
    assert!(citations(&writer, 87, 0).is_empty());
    writer.write_response_event(crate::codec::test_host::HOST, &IrStreamEvent::MessageStop);
    start(&writer);
    assert_pairs(&citations(&writer, 42, 1), 0, 1);
}

#[test]
fn exhausted_citation_ordinal_emits_error_without_orphan_end_and_resets() {
    let writer = CohereWriter;
    start(&writer);
    writer.stream.lock().next_citation_index = usize::MAX;
    let frames = citations(&writer, 0, 2);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].1["type"], "message-end");
    assert_eq!(frames[0].1["delta"]["finish_reason"], "ERROR");
    start(&writer);
    assert_pairs(&citations(&writer, 0, 1), 0, 1);
}

fn reader_frame(
    state: &mut crate::codec::ir::StreamDecodeState,
    frame: serde_json::Value,
) -> Vec<IrStreamEvent> {
    CohereReader.read_response_events(crate::codec::test_host::HOST, "", &frame, state)
}

#[test]
fn streamed_citations_use_unicode_block_ranges_including_seed_and_late_frames() {
    let mut state = crate::codec::ir::StreamDecodeState::default();
    let mut indices = Vec::new();
    for (part, seed, delta) in [(0, "é", "a"), (1, "🙂", "β")] {
        let events = reader_frame(
            &mut state,
            serde_json::json!({"type":"content-start","index":part,"delta":{"message":{"content":{"type":"text","text":seed}}}}),
        );
        indices.push(
            events
                .iter()
                .find_map(|event| match event {
                    IrStreamEvent::BlockStart { index, .. } => Some(*index),
                    _ => None,
                })
                .unwrap(),
        );
        reader_frame(
            &mut state,
            serde_json::json!({"type":"content-delta","index":part,"delta":{"message":{"content":{"text":delta}}}}),
        );
        reader_frame(
            &mut state,
            serde_json::json!({"type":"content-end","index":part}),
        );
    }
    assert_ne!(indices[0], indices[1]);
    let citations = serde_json::json!([
        {"start":1,"end":3,"text":"a🙂","sources":[{"document":{"url":"https://example.com/cross"}}]},
        {"start":0,"end":1,"text":"é","sources":[]},
        {"start":2,"end":4,"text":"🙂β","sources":[]}
    ]);
    let events = reader_frame(
        &mut state,
        serde_json::json!({"type":"citation-start","delta":{"message":{"citations":citations.clone()}}}),
    );
    let got: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::CitationsDelta(citations),
            } => Some((
                *index,
                citations[0].start_index,
                citations[0].end_index,
                citations[0].cited_text.as_deref(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (indices[0], Some(1), Some(2), Some("a")),
            (indices[1], Some(0), Some(1), Some("🙂")),
            (indices[0], Some(0), Some(1), Some("é")),
            (indices[1], Some(0), Some(2), Some("🙂β"))
        ]
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        IrStreamEvent::BlockStart { .. } | IrStreamEvent::BlockStop { .. }
    )));
    let buffered = CohereReader.read_response(crate::codec::test_host::HOST, &serde_json::json!({"finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"éa"},{"type":"text","text":"🙂β"}],"citations":citations}})).unwrap();
    for (position, block) in buffered.content.iter().enumerate() {
        let crate::codec::ir::IrBlock::Text { citations, .. } = block else {
            panic!("text block")
        };
        let streamed: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::CitationsDelta(citations),
                } if *index == indices[position] => Some(citations.as_slice()),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(streamed, citations.iter().collect::<Vec<_>>());
    }
}

#[test]
fn crossing_citation_without_a_matching_quote_keeps_only_local_coordinates() {
    let mut state = crate::codec::ir::StreamDecodeState::default();
    for part in 0..2 {
        reader_frame(
            &mut state,
            serde_json::json!({"type":"content-start","index":part,"delta":{"message":{"content":{"type":"text","text":"é"}}}}),
        );
        reader_frame(
            &mut state,
            serde_json::json!({"type":"content-end","index":part}),
        );
    }
    let events = reader_frame(
        &mut state,
        serde_json::json!({"type":"citation-start","delta":{"message":{"citations":{"start":0,"end":2,"text":"unrelated long quote"}}}}),
    );
    assert_eq!(events.len(), 2);
    for event in events {
        let IrStreamEvent::BlockDelta {
            delta: IrDelta::CitationsDelta(citations),
            ..
        } = event
        else {
            panic!("citation delta")
        };
        assert_eq!(
            (citations[0].start_index, citations[0].end_index),
            (Some(0), Some(1))
        );
        assert!(citations[0].cited_text.is_none());
    }
}

#[test]
fn streaming_citation_anchors_and_split_output_are_bounded() {
    use crate::codec::ir::IrBlockMeta;
    let mut state = CohereStreamCitations::default();
    for index in 0..crate::codec::ir::MAX_STREAM_BLOCKS {
        state
            .record(&[IrStreamEvent::BlockStart {
                index,
                block: IrBlockMeta::Text,
                refusal: false,
            }])
            .unwrap();
    }
    assert_eq!(state.ranges.len(), crate::codec::ir::MAX_STREAM_BLOCKS);
    assert!(state
        .record(&[IrStreamEvent::BlockStart {
            index: crate::codec::ir::MAX_STREAM_BLOCKS,
            block: IrBlockMeta::Text,
            refusal: false
        }])
        .is_err());
    let mut state = CohereStreamCitations::default();
    state.ranges = vec![(0, 1), (1, 2)];
    state.budget.items = MAX_COHERE_CITATIONS - 1;
    let mut events = Vec::new();
    assert!(state
        .attach(
            vec![IrCitation {
                start_index: Some(0),
                end_index: Some(2),
                cited_text: Some("é🙂".into()),
                ..Default::default()
            }],
            &mut events
        )
        .is_err());
    assert!(
        events.is_empty(),
        "split budget is checked before cloning output"
    );
}

#[test]
fn reopened_text_slots_use_fresh_ir_indices_and_compact_anchors() {
    let mut state = crate::codec::ir::StreamDecodeState::default();
    for part in 0..8 {
        let start = reader_frame(
            &mut state,
            serde_json::json!({"type":"content-start","index":part,"delta":{"message":{"content":{"type":"text","text":"é"}}}}),
        );
        let index = start
            .iter()
            .find_map(|event| match event {
                IrStreamEvent::BlockStart { index, .. } => Some(*index),
                _ => None,
            })
            .unwrap();
        assert_eq!(state.cohere_citations.ranges.len(), part + 1);
        assert_eq!(
            state.cohere_citations.ranges.last(),
            Some(&(index, (part + 1) as i64))
        );
        if part > 0 {
            assert!(index > state.cohere_citations.ranges[part - 1].0);
        }
        reader_frame(
            &mut state,
            serde_json::json!({"type":"content-end","index":part}),
        );
    }
}

#[test]
fn split_citation_byte_budget_covers_quote_and_metadata_before_cloning() {
    let citation = IrCitation {
        start_index: Some(0),
        end_index: Some(2),
        cited_text: Some("é🙂".into()),
        ..Default::default()
    };
    let cost = cohere_citation_cost(&citation).unwrap();
    let mut state = CohereStreamCitations::default();
    state.ranges = vec![(0, 1), (1, 2)];
    state.budget.bytes = crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT - cost * 2 + 1;
    let mut events = Vec::new();
    assert!(state.attach(vec![citation], &mut events).is_err());
    assert!(events.is_empty());
}
