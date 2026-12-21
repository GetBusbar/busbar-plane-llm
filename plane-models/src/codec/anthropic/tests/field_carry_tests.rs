//! FIELD-COVERAGE CARRY tests for the anthropic dialect (`dialects/anthropic.toml`).

use super::super::proto_codec::{ProtocolReader, ProtocolWriter};
use super::{anthropic_writer, AnthropicReader, AnthropicWriter};
use crate::codec_diagnostics::{diagnostic_texts, warnings};

/// `metadata`, `service_tier`, `container`, `betas`: Anthropic-specific request knobs with no
/// cross-protocol analog.
#[test]
fn anthropic_request_provider_specific_fields_carry() {
    let body = serde_json::json!({
        "model": "claude-3-5-sonnet",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}],
        "metadata": {"user_id": "u-42", "custom": "keep-me"},
        "service_tier": "priority",
        "container": "container-abc",
        (UNKNOWN_MEMBER): unknown_member_value(),
        "betas": ["token-counting-2024-11-01", "pdfs-2024-09-25"]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);

    assert_eq!(out["metadata"], body["metadata"], "metadata must survive");
    assert_eq!(out["metadata"]["custom"], "keep-me");
    assert_eq!(out["service_tier"], "priority", "service_tier must survive");
    assert_eq!(out["container"], "container-abc", "container must survive");
    assert_unknown_member_carried(&body, &out);
    assert_eq!(out["betas"], body["betas"], "betas must survive");
}

/// A top-level request member no dialect table, row or reader names (DIALECT-FIDELITY F4's synthetic
/// key).
const UNKNOWN_MEMBER: &str = "x_busbar_unknown_member";

/// The unknown member's value: nested, mixed-type, and key-ordered unusually, so a writer that
/// reserializes, sorts, coerces or flattens it is caught, not only one that drops it.
fn unknown_member_value() -> serde_json::Value {
    serde_json::json!({"z": [1, {"y": null, "a": "keep"}], "b": 2.5, "a": {"nested": true}})
}

/// The F4 assertion: the unknown member is present on the way out and byte-identical to what came in.
fn assert_unknown_member_carried(body: &serde_json::Value, out: &serde_json::Value) {
    let sent = serde_json::to_string(&body[UNKNOWN_MEMBER]).expect("serialises");
    let got = out
        .get(UNKNOWN_MEMBER)
        .map(|v| serde_json::to_string(v).expect("serialises"));
    assert_eq!(
        got.as_deref(),
        Some(sent.as_str()),
        "a member busbar has never heard of must survive the same-dialect hop byte-identical"
    );
}

#[test]
#[should_panic(expected = "must survive the same-dialect hop byte-identical")]
fn the_unknown_member_check_fails_on_a_drop() {
    let body = serde_json::json!({ (UNKNOWN_MEMBER): unknown_member_value() });
    let mut out = body.clone();
    out.as_object_mut().expect("object").remove(UNKNOWN_MEMBER);
    assert_unknown_member_carried(&body, &out);
}

#[test]
#[should_panic(expected = "must survive the same-dialect hop byte-identical")]
fn the_unknown_member_check_fails_on_a_reserialize() {
    let body = serde_json::json!({ (UNKNOWN_MEMBER): unknown_member_value() });
    let mut out = body.clone();
    out[UNKNOWN_MEMBER]["b"] = serde_json::json!(2);
    assert_unknown_member_carried(&body, &out);
}

/// `top_k` is a first-class sampling knob (cross-protocol): read into `ir.top_k` and re-emitted 1:1.
#[test]
fn anthropic_request_top_k_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}],
        "top_k": 40
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    assert_eq!(ir.top_k, Some(40), "top_k read first-class");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    assert_eq!(out["top_k"], 40, "top_k must re-emit");
}

#[test]
fn anthropic_cache_ttl_text_dom_and_direct_writers_agree() {
    use crate::codec::ir::{CacheControl, CacheKind, CacheTtl, IrBlock};

    let block = IrBlock::Text {
        text: "cached".into(),
        cache_control: Some(CacheControl {
            kind: CacheKind::Ephemeral,
            ttl: Some(CacheTtl::OneHour),
        }),
        citations: vec![],
        refusal: false,
    };
    let dom = super::write_block_in_context(&block, false);
    let mut bytes = Vec::new();
    super::put_block(&mut bytes, &block);
    assert_eq!(
        bytes.as_slice(),
        br#"{"cache_control":{"ttl":"1h","type":"ephemeral"},"text":"cached","type":"text"}"#
    );
    let direct: super::Value = crate::codec::json::parse(&bytes).expect("write valid JSON");
    assert_eq!(
        super::legacy::from_contract(&dom),
        super::legacy::from_contract(&direct)
    );
}

/// `tools`: a tool definition survives read→write (name / description / input_schema / cache_control).
#[test]
fn anthropic_request_tools_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "name": "get_weather",
            "description": "Look up weather",
            "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}},
            "cache_control": {"type": "ephemeral"}
        }]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    let tool = &out["tools"][0];
    assert_eq!(tool["name"], "get_weather", "tool name survives");
    assert_eq!(
        tool["description"], "Look up weather",
        "tool description survives"
    );
    assert_eq!(
        tool["input_schema"], body["tools"][0]["input_schema"],
        "tool input_schema survives"
    );
    assert_eq!(
        tool["cache_control"]["type"], "ephemeral",
        "tool cache_control survives"
    );
}

/// `tool_choice`: a forced/targeted directive (`{type:"tool",name}`) survives read→write.
#[test]
fn anthropic_request_tool_choice_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"name": "f", "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "tool", "name": "f"}
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        out["tool_choice"]["type"], "tool",
        "tool_choice type survives"
    );
    assert_eq!(out["tool_choice"]["name"], "f", "tool_choice name survives");
}

/// `thinking` (the request ASK): `{type:"enabled",budget_tokens}` promotes to the IR reasoning ask
/// and re-emits as Anthropic's `thinking` param.
#[test]
fn anthropic_request_thinking_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 16000,
        "messages": [{"role": "user", "content": "hi"}],
        "thinking": {"type": "enabled", "budget_tokens": 6000}
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    assert_eq!(
        ir.reasoning,
        Some(crate::codec::ir::IrReasoningAsk::Budget(6000)),
        "thinking read into the reasoning ask"
    );
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        out["thinking"]["type"], "enabled",
        "thinking param re-emitted"
    );
    assert_eq!(
        out["thinking"]["budget_tokens"], 6000,
        "thinking budget survives"
    );
}

/// text.cache_control / text.citations / image.source.url / image.cache_control /
/// tool_use.cache_control / tool_result.is_error / tool_result.cache_control — each with its OWN
/// assertion so a mutation dropping any single one fails.
#[test]
fn anthropic_content_block_field_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "grounded",
                 "cache_control": {"type": "ephemeral"},
                 "citations": [{"type": "char_location", "cited_text": "q",
                                "document_index": 0, "start_char_index": 1, "end_char_index": 2}]},
                {"type": "image",
                 "source": {"type": "url", "url": "https://img.example/p.png"},
                 "cache_control": {"type": "ephemeral"}}
            ]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu_1", "name": "f", "input": {"a": 1},
                 "cache_control": {"type": "ephemeral"}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu_1",
                 "content": [{"type": "text", "text": "boom"}],
                 "is_error": true, "cache_control": {"type": "ephemeral"}}
            ]}
        ]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    let user0 = out["messages"][0]["content"].as_array().unwrap();
    let text = &user0[0];
    assert_eq!(
        text["cache_control"]["type"], "ephemeral",
        "text.cache_control survives"
    );
    assert_eq!(
        text["citations"][0]["cited_text"], "q",
        "text.citations survive"
    );
    let image = &user0[1];
    assert_eq!(
        image["source"]["type"], "url",
        "image.source.url shape survives"
    );
    assert_eq!(
        image["source"]["url"], "https://img.example/p.png",
        "image.source.url survives"
    );
    assert_eq!(
        image["cache_control"]["type"], "ephemeral",
        "image.cache_control survives"
    );

    let tool_use = &out["messages"][1]["content"][0];
    assert_eq!(tool_use["type"], "tool_use");
    assert_eq!(
        tool_use["cache_control"]["type"], "ephemeral",
        "tool_use.cache_control survives"
    );

    let tool_result = &out["messages"][2]["content"][0];
    assert_eq!(
        tool_result["is_error"], true,
        "tool_result.is_error survives"
    );
    assert_eq!(
        tool_result["cache_control"]["type"], "ephemeral",
        "tool_result.cache_control survives"
    );
}

/// thinking.thinking / thinking.signature — an assistant `thinking` block (with the mandatory
/// signature so the request writer does not drop it) round-trips both fields.
#[test]
fn anthropic_thinking_content_block_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "assistant", "content": [
            {"type": "thinking", "thinking": "let me reason", "signature": "sig-xyz"}
        ]}]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    let block = &out["messages"][0]["content"][0];
    assert_eq!(block["type"], "thinking");
    assert_eq!(
        block["thinking"], "let me reason",
        "thinking.thinking survives"
    );
    assert_eq!(block["signature"], "sig-xyz", "thinking.signature survives");
}

/// document.source.url / document.context / document.citations / document.cache_control.
#[test]
fn anthropic_document_block_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": [
            {"type": "document",
             "source": {"type": "url", "url": "https://docs.example/f.pdf"},
             "title": "Doc",
             "context": "quarterly report",
             "citations": {"enabled": true},
             "cache_control": {"type": "ephemeral"}}
        ]}]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");

    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    let doc = &out["messages"][0]["content"][0];
    assert_eq!(doc["type"], "document");
    assert_eq!(
        doc["source"]["url"], "https://docs.example/f.pdf",
        "document.source.url survives same-protocol"
    );
    assert_eq!(
        doc["context"], "quarterly report",
        "document.context survives same-protocol"
    );
    assert_eq!(
        doc["citations"],
        serde_json::json!({"enabled": true}),
        "document.citations survive"
    );
    assert_eq!(
        doc["cache_control"]["type"], "ephemeral",
        "document.cache_control survives same-protocol"
    );

    let mut crossed = ir.clone();
    crossed.extra.clear();
    let cout = anthropic_writer().write_request(crate::codec::test_host::HOST, &crossed);
    let cdoc = &cout["messages"][0]["content"][0];
    assert_eq!(cdoc["type"], "document");
    assert_eq!(
        cdoc["source"]["url"], "https://docs.example/f.pdf",
        "document.source.url survives cross-protocol via Media"
    );
    assert_eq!(cdoc["cache_control"]["type"], "ephemeral");
    assert_eq!(
        cdoc["context"], "quarterly report",
        "document.context carried via Media (IR-12): {cdoc}"
    );
    assert_eq!(
        cdoc["citations"],
        serde_json::json!({"enabled": true}),
        "document.citations carried via Media (IR-12): {cdoc}"
    );
}

/// search_result.source / search_result.title / search_result.content — a `search_result` block is
/// stashed and spliced back byte-exact on the same-protocol hop, so all three survive.
#[test]
fn anthropic_search_result_block_carry() {
    let body = serde_json::json!({
        "model": "m", "max_tokens": 64,
        "messages": [{"role": "user", "content": [
            {"type": "search_result",
             "source": "https://kb.example/a",
             "title": "Article A",
             "content": [{"type": "text", "text": "retrieved passage"}],
             "citations": {"enabled": true}}
        ]}]
    });
    let ir = AnthropicReader.read_request(&body).expect("parses");
    let out = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
    let sr = &out["messages"][0]["content"][0];
    assert_eq!(sr["type"], "search_result");
    assert_eq!(
        sr["source"], "https://kb.example/a",
        "search_result.source survives"
    );
    assert_eq!(sr["title"], "Article A", "search_result.title survives");
    assert_eq!(sr, &body["messages"][0]["content"][0]);
    assert_eq!(
        sr["content"][0]["text"], "retrieved passage",
        "search_result.content survives"
    );
}

#[test]
fn anthropic_search_result_dom_and_direct_writers_preserve_parts() {
    let block = crate::codec::ir::IrBlock::search_result(
        "https://kb.example/a",
        "Article A",
        ["", "first line\nsecond line", "Été 🧾"],
        Some(serde_json::json!({"enabled": true}).into()),
        None,
    );
    let dom = super::write_block_in_context(&block, false);
    let mut bytes = Vec::new();
    super::put_block(&mut bytes, &block);
    let direct: super::Value = crate::codec::json::parse(&bytes).expect("write valid JSON");
    let expected = serde_json::json!({
        "type": "search_result",
        "source": "https://kb.example/a",
        "title": "Article A",
        "content": [
            {"type": "text", "text": ""},
            {"type": "text", "text": "first line\nsecond line"},
            {"type": "text", "text": "Été 🧾"}
        ],
        "citations": {"enabled": true}
    });
    assert_eq!(super::legacy::from_contract(&dom).unwrap(), expected);
    assert_eq!(super::legacy::from_contract(&direct).unwrap(), expected);
}

#[test]
fn anthropic_search_results_with_empty_headers_keep_their_content_arrays() {
    use serde_json::{json, Value};

    // A genuine citation carrier is still filtered where an empty text part is rejected.
    let citation_carrier = json!({
        "type": "text", "text": "", "citations": [{
            "type": "web_search_result_location",
            "title": "Source", "url": "https://kb.example/a",
            "cited_text": "Snippet", "encrypted_index": "opaque"
        }]
    });
    for parts in [json!([]), json!([{"type": "text", "text": ""}])] {
        let search_result = json!({
            "type": "search_result",
            "source": "",
            "title": "",
            "content": parts,
            "citations": {"enabled": true}
        });
        let body = json!({
            "model": "m", "max_tokens": 64,
            "messages": [
                {"role": "user", "content": [search_result.clone(), citation_carrier.clone()]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "kb", "input": {}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1",
                     "content": [search_result.clone(), citation_carrier.clone()]}
                ]}
            ]
        });
        let mut ir = AnthropicReader.read_request(&body).expect("read request");
        ir.extra.clear();

        let dom = |block| -> Value {
            super::legacy::from_contract(&super::write_block_in_context(block, false))
                .expect("write DOM")
        };
        let expected_content = json!([search_result.clone()]);
        assert_eq!(dom(&ir.messages[0].content[0]), search_result);
        assert_eq!(dom(&ir.messages[2].content[0])["content"], expected_content);

        let direct = anthropic_writer().write_request(crate::codec::test_host::HOST, &ir);
        assert_eq!(direct["messages"][0]["content"], expected_content);
        assert_eq!(
            direct["messages"][2]["content"][0]["content"],
            expected_content
        );
    }
}

/// usage.server_tool_use.web_search_requests / usage.service_tier — Anthropic usage attribution now
/// modelled on `IrUsageDetail`, so both survive a buffered response round-trip.
#[test]
fn anthropic_response_usage_extras_carry() {
    let body = serde_json::json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-3-5-sonnet",
        "content": [{"type": "text", "text": "hi"}],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 5, "output_tokens": 3,
            "server_tool_use": {"web_search_requests": 2},
            "service_tier": "priority"
        }
    });
    let ir = AnthropicReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("parses");
    assert_eq!(
        ir.usage.detail.web_search_requests,
        Some(2),
        "web_search_requests read into IR"
    );
    assert_eq!(
        ir.usage.detail.service_tier.as_deref(),
        Some("priority"),
        "service_tier read into IR"
    );
    let out = anthropic_writer().write_response(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        out["usage"]["server_tool_use"]["web_search_requests"], 2,
        "usage.server_tool_use.web_search_requests survives"
    );
    assert_eq!(
        out["usage"]["service_tier"], "priority",
        "usage.service_tier survives"
    );
}

/// stream:message_start / content_block_start / content_block_stop / message_delta / message_stop —
/// each event type read into an `IrStreamEvent` and re-emitted, with a per-event assertion.
#[test]
fn anthropic_stream_event_roundtrip_carry() {
    let writer = AnthropicWriter;
    let rw = |et: &str, data: serde_json::Value| -> (String, serde_json::Value) {
        let ev = AnthropicReader
            .read_response_event(crate::codec::test_host::HOST, et, &data)
            .unwrap_or_else(|| panic!("read event {et}"));
        writer
            .write_response_event(crate::codec::test_host::HOST, &ev)
            .unwrap_or_else(|| panic!("write event {et}"))
    };

    let (et, out) = rw(
        "message_start",
        serde_json::json!({
            "type": "message_start",
            "message": {"id": "msg_1", "role": "assistant", "model": "claude-x",
                        "usage": {"input_tokens": 11, "output_tokens": 1}}
        }),
    );
    assert_eq!(et, "message_start");
    assert_eq!(out["message"]["id"], "msg_1", "message_start id survives");
    assert_eq!(out["message"]["role"], "assistant");
    assert_eq!(out["message"]["model"], "claude-x");
    assert_eq!(out["message"]["usage"]["input_tokens"], 11);

    let (et, out) = rw(
        "content_block_start",
        serde_json::json!({
            "type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}
        }),
    );
    assert_eq!(et, "content_block_start");
    assert_eq!(out["index"], 0);
    assert_eq!(
        out["content_block"]["type"], "text",
        "content_block_start block type survives"
    );

    let (et, out) = rw(
        "content_block_stop",
        serde_json::json!({"type": "content_block_stop", "index": 0}),
    );
    assert_eq!(et, "content_block_stop");
    assert_eq!(out["index"], 0, "content_block_stop index survives");

    let (et, out) = rw(
        "message_delta",
        serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": 7}
        }),
    );
    assert_eq!(et, "message_delta");
    assert_eq!(
        out["delta"]["stop_reason"], "end_turn",
        "message_delta stop_reason survives"
    );
    assert_eq!(
        out["usage"]["output_tokens"], 7,
        "message_delta usage survives"
    );

    let (et, out) = rw("message_stop", serde_json::json!({"type": "message_stop"}));
    assert_eq!(et, "message_stop", "message_stop survives");
    assert_eq!(out["type"], "message_stop");
}

/// stream:content_block_delta.{text_delta,input_json_delta,thinking_delta,signature_delta,
/// citations_delta} — each delta kind read and re-emitted, with a per-kind assertion.
#[test]
fn anthropic_stream_delta_roundtrip_carry() {
    let rw = |delta: serde_json::Value| -> serde_json::Value {
        let data = serde_json::json!({"type": "content_block_delta", "index": 0, "delta": delta});
        let ev = AnthropicReader
            .read_response_event(crate::codec::test_host::HOST, "content_block_delta", &data)
            .expect("read delta");
        anthropic_writer()
            .write_response_event(crate::codec::test_host::HOST, &ev)
            .expect("write delta")
            .1
    };

    let out = rw(serde_json::json!({"type": "text_delta", "text": "hi"}));
    assert_eq!(out["delta"]["type"], "text_delta");
    assert_eq!(out["delta"]["text"], "hi", "text_delta survives");

    let out = rw(serde_json::json!({"type": "input_json_delta", "partial_json": "{\"a\":1}"}));
    assert_eq!(out["delta"]["type"], "input_json_delta");
    assert_eq!(
        out["delta"]["partial_json"], "{\"a\":1}",
        "input_json_delta survives"
    );

    let out = rw(serde_json::json!({"type": "thinking_delta", "thinking": "reason"}));
    assert_eq!(out["delta"]["type"], "thinking_delta");
    assert_eq!(
        out["delta"]["thinking"], "reason",
        "thinking_delta survives"
    );

    let out = rw(serde_json::json!({"type": "signature_delta", "signature": "sig"}));
    assert_eq!(out["delta"]["type"], "signature_delta");
    assert_eq!(out["delta"]["signature"], "sig", "signature_delta survives");

    let out = rw(serde_json::json!({
        "type": "citations_delta",
        "citation": {"type": "char_location", "cited_text": "c",
                     "document_index": 0, "start_char_index": 1, "end_char_index": 2}
    }));
    assert_eq!(out["delta"]["type"], "citations_delta");
    assert_eq!(
        out["delta"]["citation"]["cited_text"], "c",
        "citations_delta survives"
    );
}

/// stream:ping — a keepalive that carries NO data. Its carry has two halves:
///   * SAME-protocol: it rides the byte-verbatim SSE short-circuit unchanged (that path is generic —
///     it copies every frame and never calls this reader — and is pinned by
///     `proto::tests::same_proto_fidelity_tests::anthropic_sse_round_trip_byte_exact`; a ping is just
///     another frame it copies, so it is preserved byte-exact same-protocol).
///   * CROSS-protocol: a keepalive has no semantic payload to reconstruct, so the reader deliberately
///     produces NO `IrStreamEvent` — it is a documented no-op drop. This is the anthropic-side
///     behaviour a mutation could break (e.g. mapping `ping` to a spurious block event that would
///     inject junk into a translated stream), so it is asserted directly here.
///
/// (This file is dual-compiled into busbar-core for its test build, where `StreamTranslate` lives at
/// a different path, so the same-protocol half is intentionally left to the crate-local
/// `same_proto_fidelity_tests` rather than reached from here.)
#[test]
fn anthropic_stream_ping_same_proto_carry() {
    assert!(
        AnthropicReader
            .read_response_event(
                crate::codec::test_host::HOST,
                "ping",
                &serde_json::json!({"type": "ping"})
            )
            .is_none(),
        "a ping keepalive must produce no cross-protocol event (no payload to reconstruct)"
    );

    let mut state = crate::codec::ir::StreamDecodeState::default();
    let events = AnthropicReader.read_response_events(
        crate::codec::test_host::HOST,
        "ping",
        &serde_json::json!({"type": "ping"}),
        &mut state,
    );
    assert!(
        events.is_empty(),
        "a ping must expand to zero IR stream events, got {events:?}"
    );
}

#[test]
fn anthropic_drops_penalties_seed_n_observably() {
    let ir = crate::codec::ir::IrRequest {
        frequency_penalty: Some(0.5),
        presence_penalty: Some(0.25),
        seed: Some(42),
        n: Some(3),
        ..Default::default()
    };

    let (cap, cap_subscriber) = warnings();
    let sub = cap_subscriber.clone();
    let out = crate::codec_diagnostics::with_default(&sub, || {
        anthropic_writer().write_request(crate::codec::test_host::HOST, &ir)
    });

    for field in ["frequency_penalty", "presence_penalty", "seed", "n"] {
        assert!(
            out.get(field).is_none(),
            "{field} must not be emitted on the Anthropic wire: {out}"
        );
        assert!(
            diagnostic_texts(&cap).iter().any(|message| message
                .split_whitespace()
                .any(|member| member == format!("parameter={field}"))),
            "dropping {field} on Anthropic egress must warn: {:?}",
            diagnostic_texts(&cap)
        );
    }

    let dropped = anthropic_writer().dropped_egress_controls(&ir);
    for field in ["frequency_penalty", "presence_penalty", "seed", "n"] {
        assert!(
            dropped.contains(&field),
            "{field} must be reported by dropped_egress_controls: {dropped:?}"
        );
    }
}

#[test]
fn streamed_redacted_reasoning_preserves_bytes_on_anthropic_egress() {
    let w = AnthropicWriter;

    let start = w.write_response_event(
        crate::codec::test_host::HOST,
        &crate::codec::ir::IrStreamEvent::BlockStart {
            index: 0,
            block: crate::codec::ir::IrBlockMeta::RedactedThinking,
            refusal: false,
        },
    );
    assert!(
        start.is_none(),
        "a RedactedThinking BlockStart must emit no plaintext thinking seed: {start:?}"
    );

    let (evt, body) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &crate::codec::ir::IrStreamEvent::BlockDelta {
                index: 0,
                delta: crate::codec::ir::IrDelta::RedactedReasoningDelta(
                    "ENCRYPTED_BLOB".to_string(),
                ),
            },
        )
        .expect("the redacted delta must emit the native redacted_thinking start");
    assert_eq!(
        evt, "content_block_start",
        "redacted bytes re-emit as a content_block_start, not a delta"
    );
    assert_eq!(
        body.pointer("/content_block/type").and_then(|v| v.as_str()),
        Some("redacted_thinking"),
        "the block must be typed redacted_thinking, never plaintext thinking: {body}"
    );
    assert_eq!(
        body.pointer("/content_block/data").and_then(|v| v.as_str()),
        Some("ENCRYPTED_BLOB"),
        "the opaque encrypted bytes must ride under `data` intact: {body}"
    );

    assert!(
        !body.to_string().contains("\"thinking\""),
        "a redacted block must never emit a plaintext `thinking` field: {body}"
    );

    let (stop_evt, _) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &crate::codec::ir::IrStreamEvent::BlockStop { index: 0 },
        )
        .expect("the redacted block must close");
    assert_eq!(stop_evt, "content_block_stop");
}

/// Buffered `Message`: `stop_details`, `container` (null), `content[].citations` (null on a text
/// block with none), `content[].caller` on tool_use, and the full `usage` object with every
/// required member (`cache_creation` zero tiers, zero cache counters, `inference_geo` null,
/// `output_tokens_details` null, `server_tool_use` null, and unknown `service_tier` null).
#[test]
fn anthropic_response_carries_every_spec_required_member_with_default_shapes() {
    let resp = crate::codec::ir::IrResponse {
        role: crate::codec::ir::IrRole::Assistant,
        content: vec![
            crate::codec::ir::IrBlock::Text {
                text: "hi".into(),
                cache_control: None,
                citations: vec![],
                refusal: false,
            },
            crate::codec::ir::IrBlock::ToolUse {
                id: "toolu_1".into(),
                name: "f".into(),
                input: serde_json::json!({}).into(),
                cache_control: None,
                thought_signature: None,
            },
            crate::codec::ir::IrBlock::Thinking {
                text: "t".into(),
                signature: None,
                redacted: false,
                cache_control: None,
                kind: None,
                signature_origin: None,
            },
        ],
        stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
        usage: crate::codec::ir::IrUsage {
            input_tokens: 3,
            output_tokens: 4,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: None,
            detail: crate::codec::ir::IrUsageDetail::default(),
        },
        model: Some("m".into()),
        id: Some("msg_1".into()),
        logprobs: Vec::new(),
        created: None,
        system_fingerprint: None,
        stop_sequence: None,

        request_echo: None,
        stop_detail: None,
        ..Default::default()
    };
    let out = anthropic_writer().write_response(crate::codec::test_host::HOST, &resp);
    assert_eq!(out.get("stop_details"), Some(&serde_json::Value::Null));
    assert_eq!(out.get("container"), Some(&serde_json::Value::Null));
    assert_eq!(
        out["content"][0].get("citations"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        out["content"][1]["caller"],
        serde_json::json!({"type": "direct"})
    );
    assert_eq!(out["content"][2]["signature"], "");
    assert_eq!(
        out["usage"],
        serde_json::json!({
            "input_tokens": 3,
            "output_tokens": 4,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
            "inference_geo": null,
            "output_tokens_details": null,
            "server_tool_use": null,
            "service_tier": null
        })
    );
}

/// The same members, where the source DID report values, pass through unchanged: reported tiers,
/// counters, `service_tier`, `server_tool_use` (with the spec-required `web_fetch_requests`
/// sibling) and `output_tokens_details.thinking_tokens`; a citation-bearing text block keeps its
/// citations rather than being nulled.
#[test]
fn anthropic_response_spec_required_members_pass_reported_values_through() {
    let body = serde_json::json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [{"type": "text", "text": "x", "citations": [
            {"type": "char_location", "cited_text": "x", "document_index": 0,
             "document_title": "d", "start_char_index": 0, "end_char_index": 1}
        ]}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {
            "input_tokens": 10, "output_tokens": 5,
            "cache_creation_input_tokens": 7, "cache_read_input_tokens": 3,
            "cache_creation": {"ephemeral_5m_input_tokens": 4, "ephemeral_1h_input_tokens": 3},
            "server_tool_use": {"web_search_requests": 2},
            "service_tier": "priority",
            "output_tokens_details": {"thinking_tokens": 2}
        }
    });
    let ir = AnthropicReader
        .read_response(crate::codec::test_host::HOST, &body)
        .expect("reads");
    assert_eq!(ir.usage.detail.reasoning_tokens, Some(2));
    let out = anthropic_writer().write_response(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        out["content"][0]["citations"],
        body["content"][0]["citations"]
    );
    assert_eq!(out["usage"]["cache_creation_input_tokens"], 7);
    assert_eq!(out["usage"]["cache_read_input_tokens"], 3);
    assert_eq!(
        out["usage"]["cache_creation"],
        body["usage"]["cache_creation"]
    );
    assert_eq!(out["usage"]["service_tier"], "priority");
    assert_eq!(
        out["usage"]["server_tool_use"],
        serde_json::json!({"web_search_requests": 2, "web_fetch_requests": 0})
    );
    assert_eq!(
        out["usage"]["output_tokens_details"],
        serde_json::json!({"thinking_tokens": 2})
    );
}

/// A cache write whose tier split is unknown (a foreign backend that reports only the total) must
/// not be given an invented split that does not sum to the total: `cache_creation` is the spec's
/// nullable form in that one case.
#[test]
fn anthropic_response_cache_creation_is_null_when_total_known_but_tiers_are_not() {
    let resp = crate::codec::ir::IrResponse {
        role: crate::codec::ir::IrRole::Assistant,
        content: vec![],
        stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
        usage: crate::codec::ir::IrUsage {
            input_tokens: 1,
            output_tokens: 1,
            cache_creation_input_tokens: Some(9),
            cache_read_input_tokens: None,
            detail: crate::codec::ir::IrUsageDetail::default(),
        },
        model: None,
        id: None,
        logprobs: Vec::new(),
        created: None,
        system_fingerprint: None,
        stop_sequence: None,

        request_echo: None,
        stop_detail: None,
        ..Default::default()
    };
    let out = anthropic_writer().write_response(crate::codec::test_host::HOST, &resp);
    assert_eq!(out["usage"]["cache_creation_input_tokens"], 9);
    assert_eq!(
        out["usage"].get("cache_creation"),
        Some(&serde_json::Value::Null)
    );
}

/// Streaming: `message_start.message` is the same full `Message` shape (`stop_details`,
/// `container`, full `usage`); `content_block_start` seeds carry `citations: null` (text) and
/// `caller` (tool_use); `message_delta.delta` carries `container`/`stop_details` and its `usage`
/// every `MessageDeltaUsage` member.
#[test]
fn anthropic_stream_events_carry_every_spec_required_member() {
    use crate::codec::ir::{IrBlockMeta, IrStreamEvent};
    let w = AnthropicWriter;
    let (_, start) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::MessageStart {
                role: crate::codec::ir::IrRole::Assistant,
                usage: None,
                id: None,
                created: None,
                model: None,
            },
        )
        .expect("message_start");
    let m = &start["message"];
    assert_eq!(m.get("stop_details"), Some(&serde_json::Value::Null));
    assert_eq!(m.get("container"), Some(&serde_json::Value::Null));
    assert_eq!(m.get("stop_sequence"), Some(&serde_json::Value::Null));
    for k in [
        "cache_creation",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "inference_geo",
        "input_tokens",
        "output_tokens",
        "output_tokens_details",
        "server_tool_use",
        "service_tier",
    ] {
        assert!(
            m["usage"].get(k).is_some(),
            "message_start usage.{k} present"
        );
    }

    let (_, text_start) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::BlockStart {
                index: 0,
                block: IrBlockMeta::Text,
                refusal: false,
            },
        )
        .expect("text start");
    assert_eq!(
        text_start["content_block"].get("citations"),
        Some(&serde_json::Value::Null)
    );
    let (_, tool_start) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::BlockStart {
                index: 1,
                block: IrBlockMeta::ToolUse {
                    id: "toolu_1".into(),
                    name: "f".into(),
                },
                refusal: false,
            },
        )
        .expect("tool start");
    assert_eq!(
        tool_start["content_block"]["caller"],
        serde_json::json!({"type": "direct"})
    );

    let (_, delta) = w
        .write_response_event(
            crate::codec::test_host::HOST,
            &IrStreamEvent::MessageDelta {
                stop_reason: Some(crate::codec::ir::IrStopReason::EndTurn),
                stop_sequence: None,
                usage: crate::codec::ir::IrUsage {
                    input_tokens: 1,
                    output_tokens: 2,
                    cache_creation_input_tokens: None,
                    cache_read_input_tokens: None,
                    detail: crate::codec::ir::IrUsageDetail::default(),
                },
                stop_detail: None,
            },
        )
        .expect("message_delta");
    assert_eq!(
        delta["delta"].get("container"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        delta["delta"].get("stop_details"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        delta["usage"],
        serde_json::json!({
            "input_tokens": 1,
            "output_tokens": 2,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens_details": null,
            "server_tool_use": null
        })
    );
}
