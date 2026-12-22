// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Warn when an image detail hint cannot be represented across protocols.

use crate::codec::chat_handle::ChatReqHandle;
use crate::codec::ir::{IrBlock, IrImageDetail, IrImageSource, IrMessage, IrRequest, IrRole};
use crate::codec_diagnostics::{diagnostic_texts, warnings};
use crate::sdk::ir::handle::IrHandle;

const LINE: &str =
    "dropping image_url.detail because the selected target cannot express this image fidelity hint";

fn image(detail: Option<IrImageDetail>) -> IrBlock {
    IrBlock::Image {
        source: IrImageSource::Url("https://example.test/cat.png".to_string()),
        cache_control: None,
        detail,
    }
}

/// The warn lines one egress write of a request carrying `blocks` logs on `egress`.
fn warns(egress: &str, blocks: Vec<IrBlock>) -> Vec<String> {
    let ir = IrRequest {
        messages: vec![IrMessage {
            role: IrRole::User,
            content: blocks,
        }],
        max_tokens: Some(16),
        ..Default::default()
    };
    let mut handle = ChatReqHandle(ir, Default::default());
    let (cap, cap_subscriber) = warnings();
    crate::codec_diagnostics::with_default(&cap_subscriber, || {
        let _ = handle.write_egress_request(crate::codec::test_host::HOST, egress, "m");
    });
    diagnostic_texts(&cap)
        .into_iter()
        .filter(|m| m.contains("image_url.detail"))
        .collect()
}

#[test]
fn a_dialect_without_the_slot_warns_once_per_request() {
    for egress in ["anthropic", "gemini", "bedrock"] {
        for (detail, word) in [(IrImageDetail::High, "high"), (IrImageDetail::Low, "low")] {
            assert_eq!(
                warns(egress, vec![image(Some(detail))]),
                vec![format!("{LINE} detail={word}")],
                "{egress}: one warn, the 1.5.5 line, naming the word"
            );
        }
        assert_eq!(
            warns(
                egress,
                vec![
                    image(Some(IrImageDetail::High)),
                    image(Some(IrImageDetail::Low))
                ]
            )
            .len(),
            1,
            "{egress}: one per request, not one per image"
        );
    }
}

#[test]
fn many_images_log_one_line_naming_the_first_dropped_detail() {
    let mut blocks = vec![image(None), image(Some(IrImageDetail::Auto))];
    blocks.push(IrBlock::ToolResult {
        tool_use_id: "t1".to_string(),
        content: vec![image(Some(IrImageDetail::Low))],
        is_error: false,
        cache_control: None,
    });
    blocks.extend((0..500).map(|_| image(Some(IrImageDetail::High))));
    for egress in ["anthropic", "gemini", "bedrock"] {
        assert_eq!(
            warns(egress, blocks.clone()),
            vec![format!("{LINE} detail=low")],
            "{egress}"
        );
    }
}

#[test]
fn auto_or_no_ask_logs_nothing() {
    for egress in ["anthropic", "gemini", "bedrock"] {
        assert!(
            warns(egress, vec![image(Some(IrImageDetail::Auto))]).is_empty(),
            "{egress}"
        );
        assert!(warns(egress, vec![image(None)]).is_empty(), "{egress}");
    }
}

#[test]
fn a_dialect_that_carries_the_ask_logs_nothing() {
    for egress in ["openai", "responses", "cohere"] {
        assert!(
            warns(egress, vec![image(Some(IrImageDetail::High))]).is_empty(),
            "{egress}"
        );
    }
}

#[test]
fn an_image_inside_a_tool_result_is_walked_too() {
    let result = IrBlock::ToolResult {
        tool_use_id: "t1".to_string(),
        content: vec![image(Some(IrImageDetail::High))],
        is_error: false,
        cache_control: None,
    };
    assert_eq!(warns("anthropic", vec![result]).len(), 1);
}
