// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::{escape_reads, key_name, RootUsage};

fn project(bytes: &[u8], cap: usize, chunk: usize) -> Option<serde_json::Value> {
    let mut scan = RootUsage::new(cap);
    for piece in bytes.chunks(chunk) {
        scan.feed(piece);
    }
    serde_json::from_slice(&scan.finish()?).ok()
}

#[test]
fn original_root_members_survive_large_values_and_every_chunk_boundary() {
    let body = format!(
        r#"{{"data":[{{"text":"{}é🦀\uD83E\uDD80","usage":{{"prompt_tokens":999}}}}],"us\u0061ge":{{"prompt_tokens":5}},"meta":{{"billed_units":{{"search_units":2}}}}}}"#,
        "x".repeat(2000)
    );
    for size in [1, 2, 3, 7, 64, body.len()] {
        let value = project(body.as_bytes(), 64, size).unwrap();
        assert_eq!(value["usage"]["prompt_tokens"], 5);
        assert_eq!(value["meta"]["billed_units"]["search_units"], 2);
        assert!(value.get("data").is_none());
    }
}

#[test]
fn malformed_original_prefix_and_headless_or_string_spoofs_cannot_bill() {
    for bytes in [
        br#""usage":{"prompt_tokens":99}}"#.as_slice(),
        br#"{"data":[1,,2],"usage":{"prompt_tokens":99}}"#,
        br#"{"data":{"x":1],"usage":{"prompt_tokens":99}}"#,
        br#"{"data":"bad\xescape","usage":{"prompt_tokens":99}}"#,
        br#"{"data":"\uD800","usage":{"prompt_tokens":99}}"#,
        br#"{"data":true false,"usage":{"prompt_tokens":99}}"#,
        br#"{"usage":{"prompt_tokens":99}} trailing"#,
        br#"{"usage":{"prompt_tokens":99}"#,
    ] {
        assert!(project(bytes, 64, 1).is_none(), "{bytes:?}");
    }
    let value = project(
        br#"{"data":"\"usage\":{\"prompt_tokens\":99}","nested":{"usage":{"prompt_tokens":99}}}"#,
        64,
        1,
    )
    .unwrap();
    assert!(value.get("usage").is_none());
}

#[test]
fn duplicate_oversized_members_invalidate_prior_counts_and_memory_stays_bounded() {
    let body = format!(
        r#"{{"usage":{{"prompt_tokens":5}},"usage":{{"padding":"{}"}},"data":[{}]}}"#,
        "x".repeat(10000),
        vec!["0"; 10000].join(",")
    );
    let mut scan = RootUsage::new(64);
    for chunk in body.as_bytes().chunks(1024) {
        scan.feed(chunk);
        assert!(scan.capture.len() <= 64);
        assert!(scan.key_bytes.len() <= 129);
        assert!(scan.scalar.len() <= 128);
        assert!(scan.character.len() <= 12);
        assert!(scan.stack.len() <= 128);
    }
    let value: serde_json::Value = serde_json::from_slice(&scan.finish().unwrap()).unwrap();
    assert!(value.get("usage").is_none());
    let deep = format!(
        r#"{{"data":{}0{},"usage":{{"prompt_tokens":5}}}}"#,
        "[".repeat(129),
        "]".repeat(129)
    );
    assert!(project(deep.as_bytes(), 64, 1).is_none());
}

/// 182: the OpenAI projection keeps a repeated `usage` as its last value, and nothing when that one
/// is `null` or past the cap; every other projection keeps neither.
#[test]
fn a_repeated_openai_usage_keeps_its_last_value() {
    let openai = |body: &str, chunk: usize| -> serde_json::Value {
        let mut scan = RootUsage::openai(64);
        for piece in body.as_bytes().chunks(chunk) {
            scan.feed(piece);
        }
        serde_json::from_slice(&scan.finish().unwrap()).unwrap()
    };
    let repeated = r#"{"usage":{"prompt_tokens":1,"completion_tokens":1},"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":9}}"#;
    let oversized = format!(
        r#"{{"usage":{{"prompt_tokens":1}},"usage":{{"padding":"{}"}}}}"#,
        "x".repeat(100)
    );
    let withdrawn = r#"{"usage":{"prompt_tokens":1},"usage":null}"#;
    for chunk in [1, 7, 4096] {
        assert_eq!(
            openai(repeated, chunk),
            serde_json::json!({"usage": {"prompt_tokens": 9, "completion_tokens": 9}})
        );
        for body in [oversized.as_str(), withdrawn] {
            assert_eq!(openai(body, chunk), serde_json::json!({}), "{body}");
        }
        let general = project(repeated.as_bytes(), 64, chunk).unwrap();
        assert!(general.get("usage").is_none());
    }
}

#[test]
fn failure_discriminators_are_retained_or_fail_closed() {
    let value = project(
        br#"{"status":"failed","error":{"message":"no"},"usage":{"prompt_tokens":5}}"#,
        64,
        1,
    )
    .unwrap();
    assert_eq!(value["status"], "failed");
    let large = format!(
        r#"{{"error":"{}","usage":{{"prompt_tokens":5}}}}"#,
        "x".repeat(100)
    );
    assert!(project(large.as_bytes(), 64, 1).is_none());
}

#[test]
fn titan_root_count_is_retained_without_nested_or_string_spoofs() {
    let body = format!(
        r#"{{"embedding":[{}],"inputTextTokenCount":5}}"#,
        vec!["0.25"; 200].join(",")
    );
    for chunk in [1, 2, 7, 128, body.len()] {
        assert_eq!(
            project(body.as_bytes(), 128, chunk).unwrap(),
            serde_json::json!({"inputTextTokenCount": 5})
        );
    }
    for body in [
        br#"{"nested":{"inputTextTokenCount":999},"text":"\"inputTextTokenCount\":999"}"#
            .as_slice(),
        br#"{"inputTextTokenCount":5,"inputTextTokenCount":null}"#,
    ] {
        let value = project(body, 128, 1).unwrap();
        assert!(value
            .get("inputTextTokenCount")
            .is_none_or(serde_json::Value::is_null));
    }
    assert!(project(br#"{"embedding":[1,,2],"inputTextTokenCount":5}"#, 128, 1).is_none());
}

#[test]
fn responses_projection_drops_large_payloads_keeps_metadata_at_each_boundary() {
    let body = format!(
        r#"{{"output":[{{"id":"ig_1","type":"image_generation_call","status":"completed","result":"{}é🦀\uD83E\uDD80"}},{{"id":"sh_1","type":"shell_call","status":"completed","environment":{{"type":"container_reference","container_id":"cntr_1"}},"action":{{"commands":["{}"]}}}}],"tool_usage":{{"image_gen":{{"input_tokens":2}}}},"usage":{{"input_tokens":7}}}}"#,
        "x".repeat(5000),
        "x".repeat(5000)
    );
    for size in [1, 2, 3, 7, 64, body.len()] {
        let mut scan = RootUsage::new(512);
        for piece in body.as_bytes().chunks(size) {
            scan.feed(piece);
            assert!(scan.capture.len() <= 512);
            assert!(scan.output_bytes <= 512);
            if let Some(child) = &scan.output_item {
                assert!(child.capture.len() <= 512);
            }
        }
        let projected = scan.finish().unwrap();
        assert!(projected.len() < 512);
        let value: serde_json::Value = serde_json::from_slice(&projected).unwrap();
        assert_eq!(value["usage"]["input_tokens"], 7);
        assert_eq!(value["tool_usage"]["image_gen"]["input_tokens"], 2);
        assert_eq!(value["output"][0]["id"], "ig_1");
        assert_eq!(value["output"][1]["environment"]["container_id"], "cntr_1");
        assert!(value["output"][0].get("result").is_none());
        assert!(value["output"][1].get("action").is_none());
    }
}
#[test]
fn responses_projection_ambiguous_tool_metadata_preserves_parent_usage() {
    for body in [
        r#"{"usage":{"input_tokens":7},"tool_usage":{"image_gen":{"input_tokens":1,"input_tokens":2}}}"#,
        r#"{"usage":{"input_tokens":7},"tool_usage":{},"tool_usage":{}}"#,
        r#"{"usage":{"input_tokens":7},"output":[],"output":[]}"#,
        r#"{"usage":{"input_tokens":7},"output":[{"id":"a","id":"b","type":"image_generation_call","status":"completed"}]}"#,
    ] {
        let value = project(body.as_bytes(), 512, 1).unwrap();
        assert_eq!(value["usage"]["input_tokens"], 7);
        assert!(
            value.get("tool_usage") == Some(&serde_json::Value::Bool(false))
                || value.get("output") == Some(&serde_json::Value::Bool(false))
                || value["output"][0]["id"] == serde_json::Value::Bool(false)
        );
    }
}
#[test]
fn responses_projection_metadata_overflow_cannot_become_an_empty_call_list() {
    let body = format!(
        r#"{{"usage":{{"input_tokens":7}},"output":[{{"id":"{}","type":"image_generation_call","status":"completed"}}]}}"#,
        "x".repeat(4000)
    );
    let value = project(body.as_bytes(), 128, 7).unwrap();
    assert_eq!(value["usage"]["input_tokens"], 7);
    assert!(
        value["output"] == serde_json::Value::Bool(false)
            || value["output"][0]["id"] == serde_json::Value::Bool(false)
    );
}

/// The escape check answers exactly as serde_json reading the escape as a whole string does, for
/// every short escape, every four-digit unit and a leading surrogate with every kind of follower.
#[test]
fn escape_check_reads_as_serde_json_reads_the_quoted_escape() {
    let serde_reads = |escape: &[u8]| {
        let mut quoted = vec![b'"'];
        quoted.extend_from_slice(escape);
        quoted.push(b'"');
        serde_json::from_slice::<String>(&quoted).is_ok()
    };
    let mut escapes: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b'\\', b]).collect();
    for unit in 0..=0xFFFFu32 {
        escapes.push(format!("\\u{unit:04X}").into_bytes());
    }
    for unit in ["00g0", "+0AB", " 0AB", "-001", "zzzz", "12\"4"] {
        escapes.push(format!("\\u{unit}").into_bytes());
    }
    let edges = [
        0x0000, 0x0041, 0xD7FF, 0xD800, 0xD801, 0xDBFF, 0xDC00, 0xDC01, 0xDFFF, 0xE000, 0xFFFF,
    ];
    // The scanner gathers twelve bytes only after a leading surrogate (any other unit is checked
    // at six), so those are the twelve-byte escapes it asks about.
    for lead in edges.into_iter().filter(|u| (0xD800..=0xDBFF).contains(u)) {
        for trail in edges {
            escapes.push(format!("\\u{lead:04X}\\u{trail:04x}").into_bytes());
        }
        escapes.push(format!("\\u{lead:04X}\\n\\u0041").into_bytes());
        escapes.push(format!("\\u{lead:04X}\\uDC0g").into_bytes());
        escapes.push(format!("\\u{lead:04X}\"abcde").into_bytes());
    }
    for escape in &escapes {
        assert_eq!(
            escape_reads(escape),
            serde_reads(escape),
            "{}",
            String::from_utf8_lossy(escape)
        );
    }
}

/// A member name reads as serde_json reads it, borrowed when it holds no escape.
#[test]
fn key_names_read_as_serde_json_reads_them() {
    for quoted in [
        &br#""usage""#[..],
        br#""us\u0061ge""#,
        br#""""#,
        br#""unterminated"#,
        br#""\ud800""#,
        b"\"\xff\"",
    ] {
        let ours = key_name(quoted);
        assert_eq!(
            ours.as_deref(),
            serde_json::from_slice::<String>(quoted).ok().as_deref()
        );
        if !quoted.contains(&b'\\') {
            assert!(!matches!(ours, Some(std::borrow::Cow::Owned(_))));
        }
    }
}

/// An oversized `error` or `status` member remains sticky in `error_oversized` even when a
/// subsequent top-level member (e.g. `usage`) resets per-member `oversized`.
#[test]
fn oversized_error_or_status_before_usage_stays_refused() {
    let pad = "x".repeat(128);
    for body in [
        format!(r#"{{"error":{{"message":"{pad}"}},"usage":{{"input_tokens":7}}}}"#),
        format!(r#"{{"status":"{pad}","usage":{{"input_tokens":7}}}}"#),
    ] {
        let mut reader = RootUsage::new(32);
        reader.feed(body.as_bytes());
        assert!(reader.error_oversized);
        assert!(reader.finish().is_none());
        // Even if a subsequent member cleared per-member `oversized` and completion succeeded,
        // `error_oversized` alone must still refuse `finish()`.
        reader.bad = false;
        reader.done = true;
        reader.oversized = false;
        reader.name = Some("usage".into());
        assert!(reader.finish().is_none());
    }
}
