//! The hand-framed text delta is byte-identical to the writer's chunk, its framing and its SSE
//! frame, for every identity the framing can hold and every text a delta can carry.

use super::*;
use crate::codec::ir::{IrBlockMeta, IrDelta};

struct Host;

impl crate::codec::cells::CodecHost for Host {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(3);
        true
    }
    fn wall_clock_now(&self) -> Option<u64> {
        Some(1_752_000_000)
    }
}

/// The general path: the writer's frames, each through `on_egress_chunk`, framed as SSE.
fn general(
    writer: &OpenAiWriter,
    framing: &mut OpenAiStreamFraming,
    ev: &IrStreamEvent,
) -> Vec<u8> {
    let mut out = Vec::new();
    let frames = writer
        .try_write_response_events(&Host, ev)
        .expect("a text delta encodes");
    for (event, mut data) in frames {
        let trailing = framing.on_egress_chunk(&mut data);
        crate::codec::dialect::write_sse_frame(&mut out, &event, &data);
        if let Some(trailing) = trailing {
            crate::codec::dialect::write_sse_frame(&mut out, &event, &trailing);
        }
    }
    out
}

#[test]
fn a_hand_framed_text_delta_matches_the_written_chunk() {
    let texts = [
        "",
        "tok",
        "quote \" backslash \\ slash / newline \n tab \t",
        "\u{0}\u{1f}\u{7f} control",
        "é 漢字 😀 \u{2028}\u{2029}",
    ];
    let identities = [
        None,
        Some(serde_json::json!({"id": "chatcmpl-1", "created": 17, "model": "m-1"})),
        Some(serde_json::json!({"id": "chatcmpl-2", "created": 1_752_000_000_u64})),
        Some(
            crate::codec::json::legacy::parse::<serde_json::Value>(
                concat!(
                    r#"{"id":"c\"3","created":18446744073709551617,"model":"m"#,
                    "\\u00e9",
                    r#""}"#
                )
                .as_bytes(),
            )
            .expect("an identity chunk"),
        ),
    ];
    for identity in &identities {
        for refusal in [false, true] {
            for include_usage in [false, true] {
                let writer = OpenAiWriter;
                let mut framing = OpenAiStreamFraming::default();
                framing.set_client_include_usage(include_usage);
                if let Some(id) = identity {
                    let mut opening = id.clone();
                    if let Some(obj) = opening.as_object_mut() {
                        obj.insert("object".into(), OBJ_CHUNK.into());
                    }
                    assert!(framing.on_egress_chunk(&mut opening).is_none());
                    assert!(framing.chunk_identity.is_some());
                }
                let _ = writer.try_write_response_events(
                    &Host,
                    &IrStreamEvent::BlockStart {
                        index: 2,
                        block: IrBlockMeta::Text,
                        refusal,
                    },
                );
                for text in texts {
                    let ev = IrStreamEvent::BlockDelta {
                        index: 2,
                        delta: IrDelta::TextDelta(text.to_string()),
                    };
                    let want = general(&writer, &mut framing, &ev);
                    let key = writer.stream_text_delta_key(2).expect("openai frames text");
                    assert_eq!(
                        key,
                        if refusal {
                            keys::REFUSAL
                        } else {
                            keys::CONTENT
                        }
                    );
                    let mut got = b"prefix".to_vec();
                    assert!(framing.write_text_chunk(key, text, &mut got));
                    assert_eq!(
                        String::from_utf8_lossy(&got[6..]),
                        String::from_utf8_lossy(&want),
                        "identity {identity:?} refusal {refusal} text {text:?}"
                    );
                }
            }
        }
    }
}

fn test_url_citation() -> crate::codec::ir::IrCitation {
    crate::codec::ir::IrCitation {
        url: Some("https://example.test/source".into()),
        start_index: Some(0),
        end_index: Some(3),
        ..Default::default()
    }
}

#[test]
fn late_stream_citations_match_buffered_character_offsets() {
    let writer = OpenAiWriter;
    for (index, text, refusal) in [
        (0, "é🙂漢ab", false),
        (1, "refused", true),
        (2, "xyz", false),
    ] {
        writer.write_response_event(
            &Host,
            &IrStreamEvent::BlockStart {
                index,
                block: IrBlockMeta::Text,
                refusal,
            },
        );
        writer.write_response_event(
            &Host,
            &IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::TextDelta(text.into()),
            },
        );
        writer.write_response_event(&Host, &IrStreamEvent::BlockStop { index });
    }
    // Metadata can arrive after the annotated block and another block have closed.
    writer.write_response_event(
        &Host,
        &IrStreamEvent::BlockDelta {
            index: 3,
            delta: IrDelta::TextDelta("tail".into()),
        },
    );
    let (_, chunk) = writer
        .write_response_event(
            &Host,
            &IrStreamEvent::BlockDelta {
                index: 2,
                delta: IrDelta::CitationsDelta(vec![test_url_citation()]),
            },
        )
        .unwrap();
    let annotation = &chunk["choices"][0]["delta"]["annotations"][0];
    assert_eq!(annotation["url_citation"]["start_index"], 5);
    assert_eq!(annotation["url_citation"]["end_index"], 8);
    let buffered = openai_writer().write_response(
        &Host,
        &crate::codec::ir::IrResponse {
            content: vec![
                crate::codec::ir::IrBlock::text("é🙂漢ab"),
                crate::codec::ir::IrBlock::Text {
                    text: "xyz".into(),
                    citations: vec![test_url_citation()],
                    cache_control: None,
                    refusal: false,
                },
                crate::codec::ir::IrBlock::text("tail"),
            ],
            ..Default::default()
        },
    );
    assert_eq!(
        annotation,
        &buffered["choices"][0]["message"]["annotations"][0]
    );
}

#[test]
fn translated_fast_text_tracks_contiguous_and_interleaved_citation_offsets() {
    for interleaved in [false, true] {
        let mut translator =
            crate::codec::proto_stream::StreamTranslate::new("openai", "responses").unwrap();
        let mut frames = vec![
            (
                "response.created",
                serde_json::json!({"response":{"id":"r","model":"m","created_at":17}}),
            ),
            (
                "response.output_text.delta",
                serde_json::json!({"output_index":0,"content_index":0,"delta":"é🙂漢ab"}),
            ),
            (
                "response.output_text.delta",
                serde_json::json!({"output_index":1,"content_index":0,"delta":"xyz"}),
            ),
        ];
        if interleaved {
            frames.push((
                "response.output_text.delta",
                serde_json::json!({"output_index":0,"content_index":0,"delta":"more"}),
            ));
        }
        for index in [0, 1] {
            frames.push(("response.output_text.annotation.added", serde_json::json!({
                "output_index":index,"content_index":0,"annotation_index":0,
                "annotation":{"type":"url_citation","url":"https://example.test/source","start_index":0,"end_index":3}
            })));
        }
        let mut bytes = Vec::new();
        for (event, data) in frames {
            bytes.extend(translator.feed(
                &Host,
                format!("event: {event}\ndata: {data}\n\n").as_bytes(),
            ));
        }
        bytes.extend(translator.finish(&Host));
        let wire = String::from_utf8(bytes).unwrap();
        let chunks: Vec<serde_json::Value> = wire
            .split("\n\n")
            .filter_map(|frame| {
                let (_, data) = crate::codec::dialect::parse_sse_frame(frame.as_bytes())?;
                serde_json::from_str(&data).ok()
            })
            .collect();
        let content: String = chunks
            .iter()
            .filter_map(|chunk| chunk["choices"][0]["delta"]["content"].as_str())
            .collect();
        assert_eq!(
            content,
            if interleaved {
                "é🙂漢abxyzmore"
            } else {
                "é🙂漢abxyz"
            }
        );
        let annotations: Vec<_> = chunks
            .iter()
            .filter_map(|chunk| chunk["choices"][0]["delta"]["annotations"].as_array())
            .flatten()
            .collect();
        assert_eq!(annotations.len(), 2, "{wire}");
        let first = &annotations[0]["url_citation"];
        if interleaved {
            assert!(first.get("start_index").is_none());
            assert!(first.get("end_index").is_none());
            assert!(!translator.dropped().is_empty());
        } else {
            assert_eq!(first["start_index"], 0);
            assert_eq!(first["end_index"], 3);
        }
        assert_eq!(first["url"], "https://example.test/source");
        assert_eq!(annotations[1]["url_citation"]["start_index"], 5);
        assert_eq!(annotations[1]["url_citation"]["end_index"], 8);
        assert!(translator.terminal_error().is_none(), "{wire}");
    }
}

#[test]
fn stream_citation_anchor_storage_is_bounded_and_single_block_is_inline() {
    use crate::codec::ir::MAX_STREAM_BLOCKS;
    let writer = OpenAiWriter;
    let send_text = |index| {
        writer.write_response_event(
            &Host,
            &IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::TextDelta("xyz".into()),
            },
        );
        writer.write_response_event(&Host, &IrStreamEvent::BlockStop { index });
    };
    send_text(0);
    assert!(writer.stream.lock().other_text.is_empty());
    for index in 1..=MAX_STREAM_BLOCKS {
        send_text(index);
    }
    assert_eq!(writer.stream.lock().other_text.len(), MAX_STREAM_BLOCKS - 1);
    // Both the 129th block and the final retained block remain anchorable after close,
    // even after a later block exceeded the lifetime budget.
    for index in [128, MAX_STREAM_BLOCKS - 1] {
        let (_, chunk) = writer
            .write_response_event(
                &Host,
                &IrStreamEvent::BlockDelta {
                    index,
                    delta: IrDelta::CitationsDelta(vec![test_url_citation()]),
                },
            )
            .unwrap();
        let citation = &chunk["choices"][0]["delta"]["annotations"][0]["url_citation"];
        assert_eq!(citation["start_index"], serde_json::json!(index * 3));
        assert_eq!(citation["end_index"], serde_json::json!(index * 3 + 3));
    }
    let (_, chunk) = writer
        .write_response_event(
            &Host,
            &IrStreamEvent::BlockDelta {
                index: MAX_STREAM_BLOCKS,
                delta: IrDelta::CitationsDelta(vec![test_url_citation()]),
            },
        )
        .unwrap();
    let citation = &chunk["choices"][0]["delta"]["annotations"][0]["url_citation"];
    assert_eq!(citation["url"], "https://example.test/source");
    assert!(citation.get("start_index").is_none());
    assert!(citation.get("end_index").is_none());
}
