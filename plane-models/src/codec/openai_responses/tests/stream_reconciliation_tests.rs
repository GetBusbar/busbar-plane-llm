use super::*;
use crate::codec::ir::{IrBlockMeta, IrDelta, IrThinkingKind, StreamDecodeState};

fn frame(state: &mut StreamDecodeState, kind: &str, data: serde_json::Value) -> Vec<IrStreamEvent> {
    ResponsesReader.read_response_events(crate::codec::test_host::HOST, kind, &data, state)
}
fn texts(events: &[IrStreamEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            IrStreamEvent::BlockDelta {
                delta: IrDelta::TextDelta(text),
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
#[test]
fn final_text_refusal_and_arguments_supply_only_unseen_suffix() {
    for (delta, done, field) in [
        (EVT_OUTPUT_TEXT_DELTA, EVT_OUTPUT_TEXT_DONE, "text"),
        (EVT_REFUSAL_DELTA, EVT_REFUSAL_DONE, "refusal"),
    ] {
        let mut state = StreamDecodeState::default();
        frame(
            &mut state,
            delta,
            serde_json::json!({"output_index":0,"content_index":0,"delta":"hel"}),
        );
        let mut data = serde_json::json!({"output_index":0,"content_index":0});
        data[field] = serde_json::json!("hello");
        assert_eq!(texts(&frame(&mut state, done, data.clone())), "lo");
        assert!(frame(&mut state, done, data).is_empty());
    }
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_OUTPUT_ITEM_ADDED,
        serde_json::json!({"output_index":0,"item":{"type":"function_call","name":"f","call_id":"c"}}),
    );
    frame(
        &mut state,
        EVT_FUNCTION_CALL_ARGS_DELTA,
        serde_json::json!({"output_index":0,"delta":"{\"x\":"}),
    );
    let done = frame(
        &mut state,
        EVT_FUNCTION_CALL_ARGS_DONE,
        serde_json::json!({"output_index":0,"arguments":"{\"x\":1}"}),
    );
    assert!(
        matches!(done.as_slice(), [IrStreamEvent::BlockDelta { delta: IrDelta::InputJsonDelta(text), .. }] if text == "1}")
    );
}
#[test]
fn finalized_metadata_is_carried_once() {
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_OUTPUT_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"hi"}),
    );
    let snapshot = serde_json::json!({"output_index":0,"content_index":0,"text":"hi","logprobs":[{"token":"hi","logprob":-0.1,"bytes":[104,105],"top_logprobs":[]}],"annotations":[{"type":"url_citation","url":"https://example.com","title":"source","start_index":0,"end_index":2}]});
    let done = frame(&mut state, EVT_OUTPUT_TEXT_DONE, snapshot.clone());
    assert!(done.iter().any(|e| matches!(e, IrStreamEvent::BlockDelta { delta: IrDelta::LogprobsDelta(v), .. } if v.len() == 1)));
    assert!(done.iter().any(|e| matches!(e, IrStreamEvent::BlockDelta { delta: IrDelta::CitationsDelta(v), .. } if v.len() == 1)));
    assert!(frame(&mut state, EVT_OUTPUT_TEXT_DONE, snapshot).is_empty());
}
#[test]
fn empty_parts_do_not_spend_identity_budget_and_finished_items_never_reopen() {
    let mut state = StreamDecodeState::default();
    for content in 0..128 {
        assert!(frame(
            &mut state,
            EVT_REFUSAL_DONE,
            serde_json::json!({"output_index":0,"content_index":content,"refusal":""})
        )
        .is_empty());
        frame(
            &mut state,
            EVT_CONTENT_PART_DONE,
            serde_json::json!({"output_index":0,"content_index":content}),
        );
    }
    assert!(state.responses_parts.is_empty());
    assert!(frame(
        &mut state,
        EVT_OUTPUT_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"late"})
    )
    .is_empty());
    frame(
        &mut state,
        EVT_OUTPUT_ITEM_DONE,
        serde_json::json!({"output_index":1}),
    );
    assert!(frame(
        &mut state,
        EVT_OUTPUT_TEXT_DELTA,
        serde_json::json!({"output_index":1,"content_index":99,"delta":"late"})
    )
    .is_empty());
    assert_eq!(
        texts(&frame(
            &mut state,
            EVT_OUTPUT_TEXT_DELTA,
            serde_json::json!({"output_index":2,"content_index":0,"delta":"ok"})
        )),
        "ok"
    );
}
#[test]
fn reasoning_start_uses_delta_kind_and_rejects_tool_arguments() {
    let mut state = StreamDecodeState::default();
    assert!(frame(
        &mut state,
        EVT_OUTPUT_ITEM_ADDED,
        serde_json::json!({"output_index":0,"item":{"type":"reasoning","summary":[]}})
    )
    .is_empty());
    let events = frame(
        &mut state,
        EVT_REASONING_SUMMARY_TEXT_DELTA,
        serde_json::json!({"output_index":0,"delta":"think"}),
    );
    assert!(matches!(
        events.first(),
        Some(IrStreamEvent::BlockStart {
            block: IrBlockMeta::Thinking {
                kind: Some(IrThinkingKind::Summary)
            },
            ..
        })
    ));
    let events = frame(
        &mut state,
        EVT_FUNCTION_CALL_ARGS_DELTA,
        serde_json::json!({"output_index":0,"delta":"{}"}),
    );
    assert!(matches!(events.as_slice(), [IrStreamEvent::Error(_)]));
}
#[test]
fn missing_required_part_coordinates_and_conflicting_snapshots_fail() {
    let mut state = StreamDecodeState::default();
    assert!(matches!(
        frame(
            &mut state,
            EVT_OUTPUT_TEXT_DELTA,
            serde_json::json!({"output_index":0,"delta":"bad"})
        )
        .as_slice(),
        [IrStreamEvent::Error(_)]
    ));
    frame(
        &mut state,
        EVT_OUTPUT_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"a"}),
    );
    assert!(matches!(
        frame(
            &mut state,
            EVT_OUTPUT_TEXT_DONE,
            serde_json::json!({"output_index":0,"content_index":0,"text":"b"})
        )
        .as_slice(),
        [IrStreamEvent::Error(_)]
    ));
}

#[test]
fn signature_only_reasoning_keeps_header_origin_and_signature() {
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_OUTPUT_ITEM_ADDED,
        serde_json::json!({"output_index":0,"item":{"type":"reasoning"}}),
    );
    let events = frame(
        &mut state,
        EVT_OUTPUT_ITEM_DONE,
        serde_json::json!({"output_index":0,"item":{"type":"reasoning","encrypted_content":"sig"}}),
    );
    assert!(
        matches!(events.as_slice(), [IrStreamEvent::BlockStart { block: IrBlockMeta::Thinking { .. }, .. }, IrStreamEvent::BlockDelta { delta: IrDelta::SignatureDelta(sig), .. }, IrStreamEvent::BlockStop { .. }] if sig == "sig")
    );
    assert_eq!(
        state.block_origins[&0].source.unwrap().path,
        "response.output_item.added.item.type=reasoning"
    );
}

#[test]
fn mixed_reasoning_kinds_have_distinct_indices_and_signature_targets_full() {
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_OUTPUT_ITEM_ADDED,
        serde_json::json!({"output_index":0,"item":{"type":"reasoning"}}),
    );
    let summary = frame(
        &mut state,
        EVT_REASONING_SUMMARY_TEXT_DELTA,
        serde_json::json!({"output_index":0,"summary_index":0,"delta":"sum"}),
    );
    let full = frame(
        &mut state,
        EVT_REASONING_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"rea"}),
    );
    let index = |events: &[IrStreamEvent], expected| {
        events
            .iter()
            .find_map(|event| match event {
                IrStreamEvent::BlockStart {
                    index,
                    block: IrBlockMeta::Thinking { kind: Some(kind) },
                    ..
                } if *kind == expected => Some(*index),
                _ => None,
            })
            .expect("typed reasoning start")
    };
    let summary_index = index(&summary, IrThinkingKind::Summary);
    let full_index = index(&full, IrThinkingKind::Full);
    assert_ne!(summary_index, full_index);
    let done = frame(
        &mut state,
        EVT_OUTPUT_ITEM_DONE,
        serde_json::json!({"output_index":0,"item":{"type":"reasoning","content":[{"type":"reasoning_text","text":"reason"}],"summary":[{"type":"summary_text","text":"summary"}],"encrypted_content":"sig"}}),
    );
    assert!(done.iter().any(|e| matches!(e, IrStreamEvent::BlockDelta { index, delta: IrDelta::ThinkingDelta(text) } if *index == full_index && text == "son")));
    assert!(done.iter().any(|e| matches!(e, IrStreamEvent::BlockDelta { index, delta: IrDelta::ThinkingDelta(text) } if *index == summary_index && text == "mary")));
    assert!(done.iter().any(|e| matches!(e, IrStreamEvent::BlockDelta { index, delta: IrDelta::SignatureDelta(text) } if *index == full_index && text == "sig")));
    assert_eq!(
        done.iter()
            .filter(|e| matches!(e, IrStreamEvent::BlockStop { .. }))
            .count(),
        2
    );
    assert!(!done.iter().any(|e| matches!(e, IrStreamEvent::Error(_))));
}

#[test]
fn reasoning_done_and_final_snapshots_reconcile_per_part_without_duplicates() {
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_REASONING_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"first"}),
    );
    let done = frame(
        &mut state,
        EVT_REASONING_TEXT_DONE,
        serde_json::json!({"output_index":0,"content_index":0,"text":"first part"}),
    );
    assert!(
        matches!(done.as_slice(), [IrStreamEvent::BlockDelta { delta: IrDelta::ThinkingDelta(text), .. }] if text == " part")
    );
    let second = frame(
        &mut state,
        EVT_REASONING_TEXT_DONE,
        serde_json::json!({"output_index":0,"content_index":1,"text":"second"}),
    );
    assert!(
        matches!(second.as_slice(), [IrStreamEvent::BlockDelta { delta: IrDelta::ThinkingDelta(text), .. }] if text == "second")
    );
    let summary = frame(
        &mut state,
        EVT_REASONING_SUMMARY_TEXT_DONE,
        serde_json::json!({"output_index":0,"summary_index":0,"text":"summary"}),
    );
    assert!(matches!(
        summary.first(),
        Some(IrStreamEvent::BlockStart {
            block: IrBlockMeta::Thinking {
                kind: Some(IrThinkingKind::Summary)
            },
            ..
        })
    ));
    let terminal = frame(
        &mut state,
        EVT_RESPONSE_COMPLETED,
        serde_json::json!({"response":{"status":"completed","output":[{"type":"reasoning","content":[{"type":"reasoning_text","text":"first part"},{"type":"reasoning_text","text":"second"}],"summary":[{"type":"summary_text","text":"summary"}]}]}}),
    );
    assert!(!terminal.iter().any(|e| matches!(
        e,
        IrStreamEvent::BlockDelta {
            delta: IrDelta::ThinkingDelta(_),
            ..
        } | IrStreamEvent::Error(_)
    )));
    assert_eq!(
        terminal
            .iter()
            .filter(|e| matches!(e, IrStreamEvent::BlockStop { .. }))
            .count(),
        2
    );
}

#[test]
fn snapshot_only_reasoning_carries_both_arrays() {
    let mut state = StreamDecodeState::default();
    let events = frame(
        &mut state,
        EVT_OUTPUT_ITEM_DONE,
        serde_json::json!({"output_index":1,"item":{"type":"reasoning","content":[{"type":"reasoning_text","text":"full"}],"summary":[{"type":"summary_text","text":"brief"}]}}),
    );
    let thoughts: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            IrStreamEvent::BlockDelta {
                delta: IrDelta::ThinkingDelta(text),
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thoughts, ["full", "brief"]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, IrStreamEvent::BlockStop { .. }))
            .count(),
        2
    );
}

#[test]
fn earlier_reasoning_part_cannot_append_after_later_part() {
    let mut state = StreamDecodeState::default();
    frame(
        &mut state,
        EVT_REASONING_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":0,"delta":"first"}),
    );
    frame(
        &mut state,
        EVT_REASONING_TEXT_DELTA,
        serde_json::json!({"output_index":0,"content_index":1,"delta":"second"}),
    );
    let events = frame(
        &mut state,
        EVT_REASONING_TEXT_DONE,
        serde_json::json!({"output_index":0,"content_index":0,"text":"first suffix"}),
    );
    assert!(matches!(events.as_slice(), [IrStreamEvent::Error(_)]));
}
