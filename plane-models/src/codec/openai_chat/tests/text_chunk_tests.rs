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
