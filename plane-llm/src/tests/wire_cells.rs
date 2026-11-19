// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE 196 `llm.wire` CELLS the shadow oracle replayed (`tests/fixtures/wire-cells/cells.json`, provenance in
//! the README beside it), checked against this plane's own codec. One cell is (ingress dialect, egress
//! dialect, outcome); the fixtures are the oracle's `ping` request and its mock's `oracle-marker` answer
//! (11 input, 7 output tokens), as the published 1.5.5 recorded them.
//!
//! What each outcome asserts:
//! - the `ok*` outcomes: the ingress dialect's `ping` request, read and written as the egress dialect's request,
//!   still carries `ping`; the egress dialect's answer, read and written as the ingress dialect's answer, still
//!   carries `oracle-marker` and the 11 / 7 billed tokens;
//! - `malformed`: bytes that are not one JSON document are refused by the plane's JSON seam, and the ingress
//!   dialect renders the native 400;
//! - `unauthenticated`, `out_of_scope`, `over_budget`, `over_budget_total`: the ingress dialect renders its
//!   native 401, 403, 429 envelope carrying the refusal's words;
//! - `upstream_down`: the egress dialect's 503 is read as a 503 and the ingress dialect renders its native
//!   envelope for it;
//! - `stream_upstream_error`, `stream_upstream_cut`: the ingress dialect renders its native error envelope (the
//!   body a cut stream is closed with).
//!
//! The streamed outcomes (`ok_stream*`) are checked on the whole-answer path only: the stream event
//! translation is not driven here.

use crate::codec::proto_codec::protocol_for;
use crate::codec::protocol::{
    KIND_API_ERROR, KIND_AUTHENTICATION, KIND_INVALID_REQUEST, KIND_OVERLOADED, KIND_PERMISSION,
    KIND_RATE_LIMIT,
};
use crate::codec::test_host::HOST;
use crate::common::tree::{self, json, JsonContainerTrait, JsonValueTrait};
use busbar_contract::http::StatusCode;

const CELLS: &str = include_str!("../../tests/fixtures/wire-cells/cells.json");

/// The `ping` request a client of `dialect` sends.
fn ping_request(dialect: &str) -> serde_json::Value {
    tree::shared(&match dialect {
        "anthropic" => {
            json!({"max_tokens": 64, "messages": [{"content": "ping", "role": "user"}], "model": "m"})
        }
        "openai" => json!({"messages": [{"content": "ping", "role": "user"}], "model": "m"}),
        "responses" => json!({"input": "ping", "model": "m"}),
        "gemini" => json!({"contents": [{"parts": [{"text": "ping"}], "role": "user"}]}),
        "bedrock" => json!({"messages": [{"content": [{"text": "ping"}], "role": "user"}]}),
        "cohere" => json!({"messages": [{"content": "ping", "role": "user"}], "model": "m"}),
        other => panic!("no ping request for dialect {other}"),
    })
}

/// The `oracle-marker` answer a far end of `dialect` returns.
fn marker_answer(dialect: &str) -> serde_json::Value {
    tree::shared(&match dialect {
        "anthropic" => json!({"content": [{"text": "oracle-marker", "type": "text"}],
            "id": "msg_oracle", "model": "m", "role": "assistant", "stop_reason": "end_turn",
            "type": "message", "usage": {"input_tokens": 11, "output_tokens": 7}}),
        "openai" => json!({"choices": [{"finish_reason": "stop", "index": 0,
            "message": {"content": "oracle-marker", "role": "assistant"}}],
            "created": 0, "id": "chatcmpl-oracle", "model": "m", "object": "chat.completion",
            "usage": {"completion_tokens": 7, "prompt_tokens": 11, "total_tokens": 18}}),
        "responses" => {
            json!({"created_at": 0, "id": "resp_oracle", "model": "m", "object": "response",
            "output": [{"content": [{"annotations": [], "text": "oracle-marker", "type": "output_text"}],
                "id": "msg_oracle", "role": "assistant", "status": "completed", "type": "message"}],
            "status": "completed",
            "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}})
        }
        "gemini" => {
            json!({"candidates": [{"content": {"parts": [{"text": "oracle-marker"}], "role": "model"},
            "finishReason": "STOP", "index": 0}], "modelVersion": "m",
            "usageMetadata": {"candidatesTokenCount": 7, "promptTokenCount": 11, "totalTokenCount": 18}})
        }
        "bedrock" => {
            json!({"metrics": {}, "output": {"message": {"content": [{"text": "oracle-marker"}],
            "role": "assistant"}}, "stopReason": "end_turn",
            "usage": {"inputTokens": 11, "outputTokens": 7, "totalTokens": 18}})
        }
        "cohere" => json!({"finish_reason": "COMPLETE", "id": "cohere-oracle",
            "message": {"content": [{"text": "oracle-marker", "type": "text"}], "role": "assistant"},
            "usage": {"billed_units": {"input_tokens": 11, "output_tokens": 7},
                "tokens": {"input_tokens": 11, "output_tokens": 7}}}),
        other => panic!("no answer for dialect {other}"),
    })
}

/// The dialect's native 503 body, as the oracle's mock sent it.
fn overloaded_body(dialect: &str) -> Vec<u8> {
    let text = "The service is temporarily overloaded. Please retry shortly.";
    let body = match dialect {
        "anthropic" => {
            json!({"error": {"message": text, "type": "overloaded_error"}, "type": "error"})
        }
        "openai" | "responses" => {
            json!({"error": {"code": null, "message": text, "param": null, "type": "server_error"}})
        }
        "gemini" => json!({"error": {"code": 503, "message": text, "status": "UNAVAILABLE"}}),
        "bedrock" => json!({"__type": "ServiceUnavailableException", "message": text}),
        "cohere" => json!({"message": text}),
        other => panic!("no 503 body for dialect {other}"),
    };
    tree::shared(&body).to_string().into_bytes()
}

/// The request seam a cross-protocol hop runs: ingress reader, egress preparation, egress writer.
fn request_hop(ingress: &str, egress: &str, body: &serde_json::Value) -> Result<String, String> {
    let mut req = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .reader()
        .read_request(body)
        .map_err(|e| format!("{ingress} request refused: {e:?}"))?;
    crate::codec::chat_handle::chat_prepare_for_egress(
        &mut req,
        &crate::codec::egress_prep::EgressPrep {
            thought_signature_fill: false,
            ingress_protocol: "x",
            egress_requires_max_tokens: false,
            lane_default_max_tokens: None,
            global_default_max_tokens: 4096,
            reasoning_allowed: true,
            reasoning_budgets: crate::codec::ir::REASONING_BUDGET_DEFAULTS,
            prompt_caching_allowed: true,
            cache_control_cap: None,
            lane_caps: Default::default(),
        },
    );
    Ok(protocol_for(egress)
        .ok_or("egress dialect not registered")?
        .writer()
        .write_request(HOST, &req)
        .to_string())
}

/// The answer seam: egress reader, ingress writer; the written answer and the IR usage read on the way.
fn answer_hop(
    ingress: &str,
    egress: &str,
    answer: &serde_json::Value,
) -> Result<(String, u64, u64), String> {
    let ir = protocol_for(egress)
        .ok_or("egress dialect not registered")?
        .reader()
        .read_response(HOST, answer)
        .map_err(|e| format!("{egress} answer refused: {e:?}"))?;
    let written = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .writer()
        .try_write_response(HOST, &ir)
        .map_err(|e| format!("{ingress} answer not writable: {e:?}"))?;
    Ok((
        written.to_string(),
        ir.usage.input_tokens,
        ir.usage.output_tokens,
    ))
}

fn expect(what: &str, text: &str, needle: &str) -> Result<(), String> {
    if text.contains(needle) {
        Ok(())
    } else {
        Err(format!("{what} lacks `{needle}`: {text}"))
    }
}

/// The ingress dialect's native error envelope for `status`/`kind`, which must carry `message`.
fn envelope(ingress: &str, status: u16, kind: &str, message: &str) -> Result<(), String> {
    let out = protocol_for(ingress)
        .ok_or("ingress dialect not registered")?
        .writer()
        .write_error(HOST, status, kind, message)
        .to_string();
    expect(&format!("{ingress} {status} envelope"), &out, message)
}

fn ok_cell(ingress: &str, egress: &str) -> Result<(), String> {
    let request = request_hop(ingress, egress, &ping_request(ingress))?;
    expect(&format!("{ingress}->{egress} request"), &request, "ping")?;
    let (answer, input, output) = answer_hop(ingress, egress, &marker_answer(egress))?;
    expect(
        &format!("{egress}->{ingress} answer"),
        &answer,
        "oracle-marker",
    )?;
    if (input, output) != (11, 7) {
        return Err(format!(
            "{egress}->{ingress} billed {input}/{output}, not 11/7"
        ));
    }
    Ok(())
}

/// The cells with their own fixture: what the cell's `why` says its ordinary `ping` cannot reach.
fn special_cell(outcome: &str, ingress: &str, egress: &str) -> Result<(), String> {
    match outcome {
        // A `cachePoint` ahead of a native `document`: the position index spaces must not disagree.
        "ok_cachepoint_document" => {
            let body = tree::shared(&json!({"messages": [{"role": "user", "content": [
                {"cachePoint": {"type": "default"}},
                {"document": {"format": "txt", "name": "d", "source": {"bytes": "cGluZw=="}}},
                {"text": "ping"}]}]}));
            let out = request_hop(ingress, egress, &body)?;
            expect("bedrock request", &out, "document")?;
            expect("bedrock request", &out, "ping")
        }
        // The Vertex tool-use prompt term beside `promptTokenCount` is part of the billed input.
        "ok_tool_use_tokens" => {
            let answer = tree::shared(
                &json!({"candidates": [{"content": {"parts": [{"text": "oracle-marker"}],
                "role": "model"}, "finishReason": "STOP", "index": 0}],
                "usageMetadata": {"candidatesTokenCount": 7, "promptTokenCount": 18,
                    "toolUsePromptTokenCount": 32, "totalTokenCount": 57}}),
            );
            let (out, input, _) = answer_hop(ingress, egress, &answer)?;
            expect("gemini answer", &out, "oracle-marker")?;
            if input != 50 {
                return Err(format!("billed input {input}, not 18 + 32"));
            }
            Ok(())
        }
        // A URL citation on the answer's text survives the answer seam.
        "ok_citation" => {
            let answer = tree::shared(
                &json!({"id": "resp_oracle", "model": "m", "object": "response",
                "output": [{"content": [{"annotations": [{"type": "url_citation",
                    "url": "https://example.com/a", "title": "t", "start_index": 0, "end_index": 6}],
                    "text": "oracle-marker", "type": "output_text"}],
                    "id": "msg_oracle", "role": "assistant", "status": "completed", "type": "message"}],
                "status": "completed",
                "usage": {"input_tokens": 11, "output_tokens": 7, "total_tokens": 18}}),
            );
            let (out, _, _) = answer_hop(ingress, egress, &answer)?;
            expect("responses answer", &out, "https://example.com/a")
        }
        other => Err(format!("outcome {other} has no fixture")),
    }
}

fn check(cell: &tree::Value) -> Result<(), String> {
    let text = |k: &str| cell.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let ingress = text("ingress_dialect").ok_or("no ingress_dialect")?;
    let egress = text("egress_dialect").ok_or("no egress_dialect")?;
    let outcome = text("outcome").ok_or("no outcome")?;
    if text("op").as_deref() != Some("chat") {
        return Err("op is not chat".to_owned());
    }
    match outcome.as_str() {
        "ok"
        | "ok_stream"
        | "ok_stream_whole_answer"
        | "ok_stream_array"
        | "ok_stream_array_whole_answer" => ok_cell(&ingress, &egress),
        "ok_cachepoint_document" | "ok_tool_use_tokens" | "ok_citation" => {
            special_cell(&outcome, &ingress, &egress)
        }
        "malformed" => {
            if crate::codec::json::parse::<tree::Value>(b"{\"model\": ").is_ok() {
                return Err("truncated JSON was read as a document".to_owned());
            }
            envelope(
                &ingress,
                400,
                KIND_INVALID_REQUEST,
                "We could not parse the JSON body of your request.",
            )
        }
        "unauthenticated" => envelope(&ingress, 401, KIND_AUTHENTICATION, "invalid credential"),
        "out_of_scope" => envelope(&ingress, 403, KIND_PERMISSION, "credential lacks the scope"),
        "over_budget" | "over_budget_total" => envelope(
            &ingress,
            429,
            KIND_RATE_LIMIT,
            "budget exhausted for bucket group:oracle@day",
        ),
        "upstream_down" => {
            let raw = protocol_for(&egress)
                .ok_or("egress dialect not registered")?
                .reader()
                .extract_error(StatusCode::SERVICE_UNAVAILABLE, &overloaded_body(&egress));
            if raw.http_status != 503 {
                return Err(format!("{egress} 503 read as {}", raw.http_status));
            }
            envelope(
                &ingress,
                503,
                KIND_OVERLOADED,
                "The service is temporarily overloaded.",
            )
        }
        "stream_upstream_error" | "stream_upstream_cut" => envelope(
            &ingress,
            502,
            KIND_API_ERROR,
            "the upstream failed part way through the stream",
        ),
        other => Err(format!("outcome {other} is not known to this test")),
    }
}

#[test]
fn wire_cells_the_196_llm_wire_cells_hold_against_the_codec() {
    let doc = tree::read_str(CELLS);
    let cells = doc
        .get("cells")
        .and_then(|c| c.as_array())
        .expect("cells array");
    let mut checked = 0usize;
    let mut failed = Vec::new();
    for cell in cells {
        assert_eq!(
            cell.get("family").and_then(|v| v.as_str()),
            Some("llm.wire")
        );
        let id = cell
            .get("id")
            .and_then(|v| v.as_str())
            .expect("cell id")
            .to_owned();
        checked += 1;
        if let Err(why) = check(cell) {
            failed.push(format!("{id}: {why}"));
        }
    }
    println!(
        "wire_cells: {checked} cells checked, {} failed",
        failed.len()
    );
    for f in &failed {
        println!("wire_cells FAIL {f}");
    }
    assert_eq!(checked, 196, "the cells counted");
    assert!(
        failed.is_empty(),
        "{} of {checked} cells fail:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
