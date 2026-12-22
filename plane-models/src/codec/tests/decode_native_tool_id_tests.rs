// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! `decode_native_tool_id`'s lowercase-hex guard. `native_for` only ever emits a lowercase-hex tail,
//! so a client-authored id of the busbar-marker shape carrying an UPPERCASE/mixed-case hex tail must
//! NOT be mis-detected as busbar-reshaped and mangled — it passes through verbatim.

use crate::codec::proto_codec::{decode_native_tool_id, ToolIdRemap, TOOL_ID_REMAP_MAX_MEMO};

#[test]
fn genuine_lowercase_busbar_id_still_decodes() {
    let mut remap = ToolIdRemap::default();
    let native = remap.native_for("anthropic", "call_abc123");

    assert!(native.starts_with("toolu_bb1"));
    assert_eq!(
        native.strip_prefix("toolu_bb1").unwrap(),
        native
            .strip_prefix("toolu_bb1")
            .unwrap()
            .to_ascii_lowercase()
    );
    assert_eq!(
        decode_native_tool_id("anthropic", &native).as_deref(),
        Some("call_abc123")
    );
}

#[test]
fn uppercase_hex_client_id_passes_through_verbatim() {
    assert_eq!(
        decode_native_tool_id("anthropic", "toolu_bb143616C6C"),
        None
    );

    assert_eq!(
        decode_native_tool_id("anthropic", "toolu_bb143616c6C"),
        None
    );
}

/// The memo is an OPTIMIZATION over a pure, deterministic encode, and it is fed from UNTRUSTED
/// upstream bytes: the Anthropic reader has no per-stream gate on how many distinct `tool_use`
/// blocks a response may open, so one long-lived stream can grow the map without bound.
#[test]
fn memo_is_capped_and_answers_identically_past_the_cap() {
    let mut remap = ToolIdRemap::default();
    for i in 0..(TOOL_ID_REMAP_MAX_MEMO + 500) {
        let _ = remap.native_for("anthropic", &format!("call_{i}"));
    }
    assert!(
        remap.memo_len() <= TOOL_ID_REMAP_MAX_MEMO,
        "memo must be capped at {TOOL_ID_REMAP_MAX_MEMO}, retained {}",
        remap.memo_len()
    );

    let past_cap = format!("call_{}", TOOL_ID_REMAP_MAX_MEMO + 400);
    let native = remap.native_for("anthropic", &past_cap);
    assert_eq!(
        native,
        ToolIdRemap::default().native_for("anthropic", &past_cap),
        "an uncached id past the cap must map to the same deterministic native id"
    );
    assert_eq!(
        remap.native_for("anthropic", &past_cap),
        native,
        "repeat lookups past the cap stay stable"
    );
    assert_eq!(
        decode_native_tool_id("anthropic", &native).as_deref(),
        Some(past_cap.as_str()),
        "an uncached native id still reverses to the original egress id"
    );
}

#[test]
fn bedrock_tool_ids_preserve_legacy_and_compact_boundaries() {
    let mut remap = ToolIdRemap::default();
    for len in [25, 26, 27, 28, 51, 52, 53] {
        let source = "a".repeat(len);
        let mut native = source.clone();
        if len > 52 {
            assert!(remap.remap_id("bedrock", &mut native).is_err());
            continue;
        }
        remap.remap_id("bedrock", &mut native).unwrap();
        if len <= 26 {
            assert_eq!(
                native,
                format!(
                    "tooluse_bb1{}",
                    busbar_plugin_sdk::codec::hex_lower(source.as_bytes())
                )
            );
        } else {
            assert_eq!(native, format!("tooluse_bb1.{source}"));
        }
        assert!(native.len() <= 64);
        assert_eq!(decode_native_tool_id("bedrock", &native), Some(source));
    }
    for len in [38, 39, 40] {
        let source = format!("{}é", "/".repeat(len - 2));
        let mut native = source.clone();
        if len == 40 {
            assert!(remap.remap_id("bedrock", &mut native).is_err());
            continue;
        }
        remap.remap_id("bedrock", &mut native).unwrap();
        assert!(native.starts_with("tooluse_bb1:"));
        assert!(native.len() <= 64);
        assert!(native
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':')));
        assert_eq!(decode_native_tool_id("bedrock", &native), Some(source));
    }

    let old = "call_01234567890123456789012";
    let historic = format!(
        "tooluse_bb1{}",
        busbar_plugin_sdk::codec::hex_lower(old.as_bytes())
    );
    assert!(historic.len() > 64);
    assert_eq!(
        decode_native_tool_id("bedrock", &historic).as_deref(),
        Some(old)
    );
    for authored in ["tooluse_.short", "tooluse_:c2hvcnQ", "tooluse_:not+base64="] {
        assert!(decode_native_tool_id("bedrock", authored).is_none());
    }
}

#[test]
fn bedrock_native_ids_use_identity_unless_the_next_request_would_decode_them() {
    let mut remap = ToolIdRemap::default();
    for head in ["tooluse_.", "tooluse_:", "tooluse_x", "tooluse_bb1_z"] {
        for len in [27, 56, 63, 64, 65] {
            let source = format!("{head}{}", "x".repeat(len - head.len()));
            let mut wire = source.clone();
            if len > 64 {
                assert!(remap.remap_id("bedrock", &mut wire).is_err());
            } else {
                remap.remap_id("bedrock", &mut wire).unwrap();
                assert_eq!(wire, source);
                assert!(decode_native_tool_id("bedrock", &wire).is_none());
            }
        }
    }

    // Each source here is itself the wire spelling of a different ID. Every escape
    // removes exactly one layer, including at the final byte of Bedrock's allowance.
    let historical = format!(
        "tooluse_bb1{}",
        busbar_plugin_sdk::codec::hex_lower(b"client-tool-call")
    );
    let compact = format!("tooluse_bb1.{}", "x".repeat(51));
    let binary = remap.native_for("bedrock", &"/".repeat(32));
    for source in [historical, compact, binary] {
        let mut source = source;
        while source.len() < 64 {
            let mut wire = source.clone();
            remap.remap_id("bedrock", &mut wire).unwrap();
            assert_eq!(wire.len(), source.len() + 1);
            assert_eq!(decode_native_tool_id("bedrock", &wire), Some(source));
            source = wire;
        }
        assert!(remap.remap_id("bedrock", &mut source).is_err());
    }
}

#[test]
fn bedrock_unrepresentable_live_id_remains_a_single_local_failure_on_cut() {
    use crate::codec::proto_stream::StreamTranslate;
    let host = crate::codec::test_host::HOST;
    let mut stream = StreamTranslate::new("bedrock", "anthropic").unwrap();
    stream.feed(host, b"event: message_start\ndata: {\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":9}}}\n\n");
    let start = serde_json::json!({"index":0,"content_block":{"type":"tool_use","id":"x".repeat(56),"name":"lookup","input":{}}});
    let frame = format!("event: content_block_start\ndata: {start}\n\n");
    let mut failure = stream.feed(host, frame.as_bytes());
    let events = crate::codec::eventstream::drain_frames_checked(&mut failure, None).0;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "internalServerException");
    assert!(stream.feed(host, frame.as_bytes()).is_empty());
    assert!(stream.local_encoding_failure());
    assert_eq!(
        stream.terminal_fault_for_cut(),
        Some(("stream-translate-abort", true))
    );
    assert_eq!(stream.usage().unwrap().input_tokens, 9);
    assert!(stream.finish(host).is_empty());
}
