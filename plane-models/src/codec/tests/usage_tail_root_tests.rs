use super::isolate_tail_usage_object;
use crate::common::tree::{self, json};

#[test]
fn only_a_complete_response_root_member_can_supply_usage() {
    for bytes in [
        br#"{"tool":{"usage":{"prompt_tokens":999}}}"#.as_slice(),
        br#"{"tool":{"usage":{"prompt_tokens":999}}"#.as_slice(),
        br#""usage":{"prompt_tokens":999}"#.as_slice(),
        br#"[{"usage":{"prompt_tokens":999}}]"#.as_slice(),
        br#"{"tool":garbage,"usage":{"prompt_tokens":999}}"#.as_slice(),
        br#"{"text":"\"usage\":{\"prompt_tokens\":999}"}"#.as_slice(),
    ] {
        assert!(
            isolate_tail_usage_object(bytes, b"\"usage\"").is_none(),
            "{bytes:?}"
        );
    }
    for bytes in [
        br#"{"tool":{"usage":{"prompt_tokens":999}},"usage":{"prompt_tokens":7},"after":"#
            .as_slice(),
        br#"{"usage":{"prompt_tokens":7},"tool":{"usage":{"prompt_tokens":999}},"after":"#
            .as_slice(),
        br#"{"u\u0073age":{"prompt_tokens":7},"after":"#.as_slice(),
    ] {
        assert_eq!(
            isolate_tail_usage_object(bytes, b"\"usage\"").map(crate::codec::json::legacy::tree),
            Some(tree::shared(&json!({"prompt_tokens":7})))
        );
    }
}

#[test]
fn duplicate_root_usage_cannot_select_an_ambiguous_report() {
    assert_eq!(
        isolate_tail_usage_object(
            br#"{"usage":{"prompt_tokens":7},"usage":{"prompt_tokens":8},"after":"#,
            b"\"usage\""
        )
        .map(crate::codec::json::legacy::tree),
        None
    );
    for bytes in [
        br#"{"usage":{"prompt_tokens":7},"usage":null}"#.as_slice(),
        br#"{"usage":{"prompt_tokens":7},"usage":{"prompt_tokens":"#.as_slice(),
    ] {
        assert!(isolate_tail_usage_object(bytes, b"\"usage\"").is_none());
    }
}
