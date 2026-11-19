// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! CROSS-PROTOCOL extra-key round-trip tests, RELOCATED here from `busbar-core`'s `proxy/tests/`

use super::*;
use crate::common::tree::{self, json, JsonContainerTrait, JsonValueTrait};

/// Structural class fix: on a CROSS-protocol request hop the source-protocol-only passthrough
/// keys swept into `IrRequest.extra` (e.g. OpenAI `logit_bias`) must NOT reach the foreign
/// egress backend body. The seam in `forward_with_pool` clears `ir.extra` before the egress
/// `write_request`; this mirrors that exact sequence (reader → clear → writer).
#[test]
fn cross_protocol_strips_source_only_extra_keys() {
    let body = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}],
        "max_tokens": 16,
        "logprobs": true,
        "top_logprobs": 5,
        "logit_bias": {"50256": -100}
    });
    let openai = Protocol::openai();
    let mut ir = openai
        .reader()
        .read_request(&tree::shared(&body))
        .expect("read");

    assert!(ir.extra.contains_key("logit_bias"));
    assert!(!ir.extra.contains_key("logprobs"));
    assert!(!ir.extra.contains_key("top_logprobs"));
    assert_eq!(ir.logprobs, Some(true));
    assert_eq!(ir.top_logprobs, Some(5));

    ir.extra.clear();

    let anthropic = Protocol::anthropic();
    let out = anthropic
        .writer()
        .write_request(crate::codec::test_host::HOST, &ir);
    let obj = out.as_object().expect("object body");
    assert!(
        !obj.contains_key("logprobs"),
        "logprobs must not leak onto an Anthropic backend body"
    );
    assert!(!obj.contains_key("top_logprobs"));
    assert!(!obj.contains_key("logit_bias"));
    assert!(obj.contains_key("messages"));

    let gemini = Protocol::gemini();
    let gout = gemini
        .writer()
        .write_request(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        tree::any(&gout["generationConfig"]["responseLogprobs"]),
        tree::any(&json!(true)),
        "the logprobs ask must carry to Gemini as responseLogprobs"
    );
    assert_eq!(
        tree::any(&gout["generationConfig"]["logprobs"]),
        tree::any(&json!(5))
    );
}

/// SAME-protocol openai→openai must still carry `logprobs` (now via the first-class IR field
/// rather than `extra`) and the genuinely-unmapped `logit_bias` (still via `extra`).
#[test]
fn same_protocol_passthrough_preserves_extra_keys() {
    let body = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}],
        "logprobs": true,
        "logit_bias": {"50256": -100},
        "n": 3
    });
    let openai = Protocol::openai();
    let ir = openai
        .reader()
        .read_request(&tree::shared(&body))
        .expect("read");

    let out = openai
        .writer()
        .write_request(crate::codec::test_host::HOST, &ir);
    let obj = out.as_object().expect("object body");
    assert_eq!(
        obj.get("logprobs").map(tree::own).as_ref(),
        Some(&json!(true)),
        "same-protocol openai→openai must preserve logprobs"
    );
    assert_eq!(
        obj.get("logit_bias").map(tree::own).as_ref(),
        Some(&json!({"50256": -100}))
    );
    assert_eq!(obj.get("n").map(tree::own).as_ref(), Some(&json!(3)));
}
