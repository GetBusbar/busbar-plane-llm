//! The hand-framed text delta is byte-identical to the writer's `content_block_delta` frame.

use super::*;
use crate::codec::ir::{IrBlockMeta, IrDelta, IrStreamEvent};

struct Host;

impl crate::codec::cells::CodecHost for Host {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(5);
        true
    }
    fn wall_clock_now(&self) -> Option<u64> {
        Some(1_752_000_000)
    }
}

#[test]
fn a_hand_framed_text_delta_matches_the_written_frame() {
    let writer = AnthropicWriter;
    let _ = writer.try_write_response_events(
        &Host,
        &IrStreamEvent::BlockStart {
            index: 3,
            block: IrBlockMeta::Text,
            refusal: false,
        },
    );
    for index in [3usize, 7, 0, 1 << 40] {
        for text in [
            "",
            "tok",
            "q\"b\\s/\n\t",
            "\u{0}\u{1f}",
            "é 漢字 😀 \u{2028}",
        ] {
            let ev = IrStreamEvent::BlockDelta {
                index,
                delta: IrDelta::TextDelta(text.to_string()),
            };
            let mut want = Vec::new();
            for (event, data) in writer
                .try_write_response_events(&Host, &ev)
                .expect("a text delta encodes")
            {
                crate::codec::dialect::write_sse_frame(&mut want, &event, &data);
            }
            let mut got = b"prefix".to_vec();
            assert!(writer.write_text_delta_sse(index, text, &mut got));
            assert_eq!(
                String::from_utf8_lossy(&got[6..]),
                String::from_utf8_lossy(&want),
                "index {index} text {text:?}"
            );
        }
    }
}
