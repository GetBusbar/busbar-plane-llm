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

#[test]
fn empty_middle_text_block_neither_owns_nor_spends_a_citation_copy() {
    use crate::codec::ir::IrBlock;
    for (left, right) in [("a", "b"), ("é", "🙂")] {
        let quote = format!("{left}{right}");
        let citation = serde_json::json!({"start":0,"end":2,"text":quote,"sources":[{"document":{"url":"https://example.com/source"}}]});
        let body = serde_json::json!({"id":"c","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":left},{"type":"text","text":""},{"type":"text","text":right}],"citations":[citation.clone()]}});
        let response = CohereReader
            .read_response(crate::codec::test_host::HOST, &body)
            .unwrap();
        for (position, block) in response.content.iter().enumerate() {
            let IrBlock::Text { citations, .. } = block else {
                panic!("text")
            };
            assert_eq!(citations.len(), usize::from(position != 1));
            if let Some(citation) = citations.first() {
                assert_eq!(
                    (citation.start_index, citation.end_index),
                    (Some(0), Some(1))
                );
                assert_eq!(
                    citation.cited_text.as_deref(),
                    Some(if position == 0 { left } else { right })
                );
            }
        }
        let mut blocks = vec![
            IrBlock::text(left),
            IrBlock::text(String::new()),
            IrBlock::text(right),
        ];
        let mut budget = CohereCitationBudget {
            items: MAX_COHERE_CITATIONS - 2,
            ..Default::default()
        };
        attach_cohere_citations(
            &mut blocks,
            vec![IrCitation {
                start_index: Some(0),
                end_index: Some(2),
                cited_text: Some(quote.clone()),
                ..Default::default()
            }],
            &mut budget,
        )
        .unwrap();
        assert_eq!(budget.items, MAX_COHERE_CITATIONS);

        let mut frames = vec![
            serde_json::json!({"type":"message-start","id":"c","delta":{"message":{"role":"assistant"}}}),
        ];
        for (index, text) in [left, "", right].into_iter().enumerate() {
            frames.push(serde_json::json!({"type":"content-start","index":index,"delta":{"message":{"content":{"type":"text","text":text}}}}));
            frames.push(serde_json::json!({"type":"content-end","index":index}));
        }
        let mut state = crate::codec::ir::StreamDecodeState::default();
        for frame in &frames {
            reader_frame(&mut state, frame.clone());
        }
        state.cohere_citations.budget.items = MAX_COHERE_CITATIONS - 2;
        let citation_frame =
            serde_json::json!({"type":"citation-start","delta":{"message":{"citations":citation}}});
        let events = reader_frame(&mut state, citation_frame.clone());
        assert_eq!(events.len(), 2);
        let owners: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::CitationsDelta(citations),
                } => {
                    assert_eq!(citations.len(), 1);
                    Some(*index)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            owners,
            vec![
                state.cohere_citations.ranges[0].0,
                state.cohere_citations.ranges[2].0
            ]
        );
        assert_eq!(state.cohere_citations.budget.items, MAX_COHERE_CITATIONS);
        frames.push(citation_frame);
        frames.push(serde_json::json!({"type":"message-end","delta":{"finish_reason":"COMPLETE"}}));
        let raw: String = frames
            .iter()
            .map(|frame| {
                format!(
                    "event: {}\ndata: {frame}\n\n",
                    frame["type"].as_str().unwrap()
                )
            })
            .collect();
        let mut translator =
            crate::codec::proto_stream::StreamTranslate::new("openai", "cohere").unwrap();
        let mut wire = translator.feed(crate::codec::test_host::HOST, raw.as_bytes());
        wire.extend(translator.finish(crate::codec::test_host::HOST));
        let annotations: Vec<serde_json::Value> = String::from_utf8(wire)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .flat_map(|frame| {
                frame["choices"][0]["delta"]["annotations"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(
            annotations.len(),
            2,
            "empty text must not become a Chat annotation"
        );
        for (position, annotation) in annotations.iter().enumerate() {
            assert_eq!(annotation["url_citation"]["start_index"], position);
            assert_eq!(annotation["url_citation"]["end_index"], position + 1);
        }
    }
}

#[test]
fn citation_without_any_covered_character_keeps_the_first_text_fallback() {
    use crate::codec::ir::IrBlock;
    let citation = IrCitation {
        start_index: Some(7),
        end_index: Some(8),
        cited_text: Some("x".into()),
        ..Default::default()
    };
    let mut blocks = vec![IrBlock::text(String::new()), IrBlock::text(String::new())];
    let mut budget = CohereCitationBudget::default();
    attach_cohere_citations(&mut blocks, vec![citation.clone()], &mut budget).unwrap();
    assert_eq!(budget.items, 1);
    let IrBlock::Text { citations, .. } = &blocks[0] else {
        panic!("text")
    };
    assert_eq!(citations, &vec![citation.clone()]);
    let mut state = CohereStreamCitations::default();
    state.ranges = vec![(0, 0), (1, 0)];
    let mut events = Vec::new();
    state.attach(vec![citation.clone()], &mut events).unwrap();
    assert!(
        matches!(events.as_slice(),[IrStreamEvent::BlockDelta{index:0,delta:IrDelta::CitationsDelta(citations)}] if citations==&vec![citation])
    );
    assert_eq!(state.budget.items, 1);
}
