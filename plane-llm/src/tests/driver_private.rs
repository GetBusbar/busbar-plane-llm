// SPDX-License-Identifier: Apache-2.0
//! Private assertions split out of the assembled driver fixtures.

use serde_json::{json, Value};

/// The chat-completions caller's own spelling of busbar's overloaded 503 kind, read off the plane's
/// own refusal renderer, so the test pins "the same kind as every other busbar 503" and no literal.
fn overloaded_kind_on_chat_completions() -> String {
    struct NoHost;
    impl crate::codec::cells::CodecHost for NoHost {
        fn fill_entropy(&self, _out: &mut [u8]) -> bool {
            false
        }
        fn wall_clock_now(&self) -> Option<u64> {
            None
        }
    }
    let rendered = crate::exchange::refuse::render(
        &NoHost,
        "openai",
        503,
        crate::codec::protocol::KIND_OVERLOADED,
        "x",
        0,
    );
    let v: Value = serde_json::from_slice(&rendered.body).expect("a refusal is JSON");
    v["error"]["type"].as_str().unwrap_or_default().to_string()
}

#[test]
fn chat_overload_wire_kind_is_server_error() {
    assert_eq!(overloaded_kind_on_chat_completions(), "server_error");
}

#[test]
fn empty_and_non_chat_rewrites_leave_arrivals_unchanged() {
    use crate::exchange::arrive::arrive;
    use crate::exchange::project::apply_rewrite;
    let head: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let rewrite = br#"{"messages":[{"role":"user","content":"compressed"}],"tools":[]}"#;
    let non_chat = br#"{"model":"m0","contents":[{"parts":[]}]}"#;
    if let Ok(mut arrived) = arrive("POST", "/v1/chat/completions", head, non_chat, &()) {
        let before = arrived.body.clone();
        assert_eq!(
            apply_rewrite(&mut arrived, rewrite),
            None,
            "non-chat body left untouched (fail-safe)"
        );
        assert_eq!(arrived.body, before);
    }
    let chat = br#"{"model":"m0","messages":[{"role":"user","content":"x"}]}"#;
    let mut arrived = arrive("POST", "/v1/chat/completions", head, chat, &()).expect("arrives");
    let before = arrived.body.clone();
    assert_eq!(
        apply_rewrite(&mut arrived, br#"{"messages":[],"tools":[]}"#),
        None,
        "an empty rewrite changes nothing"
    );
    assert_eq!(arrived.body, before);
}
/// The plane's own rewrite step over `body` arriving at `target`: the rewritten body, `None` when
/// the rewrite leaves the arrival untouched (and then the arrival's body is unchanged).
fn applied(target: &str, body: &[u8], rewrite: &Value) -> Option<Value> {
    use crate::exchange::arrive::arrive;
    use crate::exchange::project::apply_rewrite;
    let head: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let mut arrived = arrive("POST", target, head, body, &()).expect("the body arrives");
    let before = arrived.body.clone();
    let rewrite = serde_json::to_vec(rewrite).expect("serializes");
    match apply_rewrite(&mut arrived, &rewrite) {
        Some(bytes) => Some(serde_json::from_slice(&bytes).expect("the rewritten body is JSON")),
        None => {
            assert_eq!(
                arrived.body, before,
                "an unapplied rewrite leaves the body untouched"
            );
            None
        }
    }
}

#[test]
fn responses_and_bedrock_rewrite_preserve_value_semantics() {
    let rewrite = vec![
        json!({"role":"user","content":"compressed"}),
        json!({"role":"assistant","content":"prior"}),
    ];
    let r = applied(
        "/v1/responses",
        br#"{"model":"m0","input":"orig"}"#,
        &json!({"messages": rewrite, "tools": []}),
    )
    .expect("the responses rewrite applies");
    assert_eq!(r["input"][0]["content"], "compressed");

    let blocky =
        json!({"messages": [{"role": "user", "content": [{"type": "text"}]}], "tools": []});
    assert_eq!(
        applied(
            "/model/m0/converse",
            br#"{"messages":[{"role":"user","content":[{"text":"orig"}]}]}"#,
            &blocky,
        ),
        None,
        "a non-text rewrite leaves bedrock untouched"
    );
}

/// Replaces the 1.5.5 driver's reason-collapse check (`p_item_refusal_reason_collapse_...`, which read
/// the deleted kernel driver's status table): a core refusal below 500 never reads as an internal error
/// in any dialect, whatever its generic code, and a failure status always does (503: overloaded).
#[test]
fn no_core_refusal_below_500_reads_as_an_internal_error() {
    use crate::codec::protocol::{KIND_API_ERROR, KIND_OVERLOADED};
    use crate::exchange::refuse::kind_of;
    let mut wrong = Vec::new();
    for code in 0..=busbar_plugin_abi::fail::refused::R_VERSION + 1 {
        for status in [400, 401, 402, 403, 404, 405, 408, 409, 413, 422, 429] {
            if kind_of(code, status) == KIND_API_ERROR {
                wrong.push(format!(
                    "code {code} at {status} reads as an internal error"
                ));
            }
        }
        for status in [500, 502, 504] {
            if kind_of(code, status) != KIND_API_ERROR {
                wrong.push(format!("code {code} at {status} is not an internal error"));
            }
        }
        if kind_of(code, 503) != KIND_OVERLOADED {
            wrong.push(format!("code {code} at 503 is not overloaded"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
