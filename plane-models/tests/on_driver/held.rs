// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Source-owned prompt projection and rewrite proofs through the admitted native plane.
//! Kernel hook grants and access amendments require kernel integration coverage; these tests
//! exercise only the plane's RQ_PROJECT facts, CONVERSATION, and rewrite/upstream contract.

use busbar_plugin_sdk::plane::RQ_PROJECT;
use serde_json::{json, Value};

use super::native::{port, Flight, CANONICAL};

fn arrival(path: &str, content_type: &str, body: &[u8]) -> Flight {
    let route = match path {
        "/v1/chat/completions" => 2,
        "/v1/responses" => 3,
        "/v2/chat" => 4,
        p if p.starts_with("/v1beta/models/") => 5,
        p if p.starts_with("/model/") => 7,
        _ => 1,
    };
    let flight = Flight::open_flags(
        &port(CANONICAL),
        route,
        "POST",
        path,
        &[("content-type", content_type)],
        body,
        RQ_PROJECT,
    );
    assert!(
        flight.told.forward,
        "the request is forwarded: {}",
        flight.told.text()
    );
    flight
}

fn seen(flight: &Flight) -> Seen {
    let conversation = flight
        .told
        .conversation
        .as_ref()
        .expect("projected conversation");
    Seen {
        system: conversation["system"].as_str().map(str::to_owned),
        messages: conversation["messages"]
            .as_array()
            .expect("projected messages")
            .iter()
            .map(|m| {
                (
                    m["role"].as_str().expect("role").to_owned(),
                    m["content"].as_str().expect("content").to_owned(),
                )
            })
            .collect(),
        message_count: flight.told.message_count,
        total_chars: flight.told.total_chars,
    }
}

fn gate_view(path: &str, content_type: &str, body: &[u8]) -> (String, usize) {
    let flight = arrival(path, content_type, body);
    let captured = seen(&flight);
    let mut out: Vec<String> = captured.system.into_iter().collect();
    out.extend(captured.messages.into_iter().map(|(_, text)| text));
    let _ = flight.end();
    (out.join("\n"), captured.total_chars)
}

fn json_view(path: &str, v: Value) -> (String, usize) {
    gate_view(
        path,
        "application/json",
        &serde_json::to_vec(&v).expect("body serializes"),
    )
}

#[test]
fn embeddings_body_is_no_longer_gate_blind() {
    let (view, chars) = json_view(
        "/v1/embeddings",
        json!({"model": "m0", "input": "SCREEN-THIS-INPUT"}),
    );
    assert!(chars > 0, "embeddings request must not project empty");
    assert!(view.contains("SCREEN-THIS-INPUT"));
}

#[test]
fn image_body_is_no_longer_gate_blind() {
    let (view, _) = json_view(
        "/v1/images/generations",
        json!({"model": "m0", "prompt": "SCREEN-THIS-PROMPT"}),
    );
    assert!(view.contains("SCREEN-THIS-PROMPT"));
}

#[test]
fn speech_body_projects_input_and_instructions() {
    let v: Value = serde_json::from_str(include_str!("speech_request.json"))
        .expect("the speech request fixture is JSON");
    let (view, _) = json_view("/v1/audio/speech", v);
    assert!(view.contains("SPEAK-THIS"));
    assert!(
        view.contains("STYLE-INSTRUCTIONS"),
        "instructions must be screened"
    );
}

#[test]
fn moderation_body_projects_text_and_marks_image_url_opaque() {
    let (view, _) = json_view(
        "/v1/moderations",
        json!({
            "model": "m0",
            "input": [
                {"type": "text", "text": "SCREEN-THIS-TEXT"},
                {"type": "image_url", "image_url": {"url": "https://x.test/y.png"}}
            ]
        }),
    );
    assert!(view.contains("SCREEN-THIS-TEXT"));

    assert!(view.contains("[busbar:redacted_reasoning]"));
    assert!(!view.contains("x.test"));
}

#[test]
fn rerank_body_projects_query_and_documents() {
    let (view, _) = json_view(
        "/v2/rerank",
        json!({"model": "m0", "query": "THE-QUERY", "documents": ["DOC-ONE", "DOC-TWO"]}),
    );
    assert!(view.contains("THE-QUERY") && view.contains("DOC-ONE") && view.contains("DOC-TWO"));
}

#[test]
fn transcription_prompt_is_seen_through_the_byte_seam() {
    let boundary = "----busbartestBOUNDARY";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm0\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nSCREEN-THIS-PROMPT\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\
         Content-Type: audio/mpeg\r\n\r\nRAWAUDIOBYTES\r\n\
         --{b}--\r\n",
        b = boundary
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    let (view, _) = gate_view("/v1/audio/transcriptions", &ct, body.as_bytes());
    assert!(
        view.contains("SCREEN-THIS-PROMPT"),
        "the multipart transcription prompt must be screenable through the byte reader"
    );
}

/// What a hook was shown.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    system: Option<String>,
    messages: Vec<(String, String)>,
    message_count: usize,
    total_chars: usize,
}

// The compressor preserves system and final turns and replaces intervening text.
fn rewrite(path: &str, provider: &'static str, v: Value) -> (Seen, Value) {
    let flight = arrival(
        path,
        "application/json",
        &serde_json::to_vec(&v).expect("body serializes"),
    );
    let captured = seen(&flight);
    let last = captured.messages.len().saturating_sub(1);
    let messages = captured
        .messages
        .iter()
        .enumerate()
        .map(|(i, (role, text))| {
            let content = if i == last || role == "system" {
                text.as_str()
            } else {
                "COMPRESSED"
            };
            json!({"role": role, "content": content})
        })
        .collect();
    let sent = send_rewritten(flight, provider, messages);
    (captured, sent)
}

fn send_rewritten(mut flight: Flight, provider: &str, messages: Vec<Value>) -> Value {
    flight.rewrite(
        &serde_json::to_vec(&json!({"messages": messages, "tools": []}))
            .expect("rewrite serializes"),
    );
    let dialect = match provider {
        "oai" => "openai",
        "coh" => "cohere",
        "brk" => "bedrock",
        "goo" => "gemini",
        _ => panic!("unknown test provider {provider}"),
    };
    let sent = flight.upstream(0, dialect, "m0", "m0", "{}");
    let body = serde_json::from_slice(
        sent.up_body
            .as_deref()
            .expect("rewritten request dispatched"),
    )
    .expect("upstream JSON");
    let _ = flight.end();
    body
}

fn rewritten(path: &str, provider: &'static str, v: Value, messages: Vec<Value>) -> Value {
    send_rewritten(
        arrival(
            path,
            "application/json",
            &serde_json::to_vec(&v).expect("body serializes"),
        ),
        provider,
        messages,
    )
}

fn turns(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(r, t)| (r.to_string(), t.to_string()))
        .collect()
}

#[test]
fn a_rewrite_keeps_the_in_band_system_turn_upstream() {
    let (seen, sent) = rewrite(
        "/v1/chat/completions",
        "oai",
        json!({
            "model": "m0",
            "messages": [
                {"role": "system", "content": "OPERATOR SYSTEM PROMPT"},
                {"role": "user", "content": "a long earlier turn"},
                {"role": "assistant", "content": "an earlier answer"},
                {"role": "user", "content": "the ask"}
            ]
        }),
    );
    assert_eq!(
        seen,
        Seen {
            system: None,
            messages: turns(&[
                ("system", "OPERATOR SYSTEM PROMPT"),
                ("user", "a long earlier turn"),
                ("assistant", "an earlier answer"),
                ("user", "the ask"),
            ]),
            message_count: 4,
            total_chars: 22 + 19 + 17 + 7,
        },
        "the hook must be shown the 1.5.5 view"
    );
    assert_eq!(
        sent["messages"],
        json!([
            {"content": "OPERATOR SYSTEM PROMPT", "role": "system"},
            {"content": "COMPRESSED", "role": "user"},
            {"content": "COMPRESSED", "role": "assistant"},
            {"content": "the ask", "role": "user"},
        ]),
        "the operator's system prompt must reach the provider, exactly as 1.5.5 sent it"
    );
}

#[test]
fn a_mid_conversation_developer_turn_keeps_its_place_and_role() {
    let (seen, sent) = rewrite(
        "/v1/chat/completions",
        "oai",
        json!({
            "model": "m0",
            "messages": [
                {"role": "user", "content": "u1"},
                {"role": "developer", "content": "DEV"},
                {"role": "user", "content": "u2"}
            ]
        }),
    );
    assert_eq!(seen.system, None);
    assert_eq!(
        seen.messages,
        turns(&[("user", "u1"), ("developer", "DEV"), ("user", "u2")])
    );
    assert_eq!((seen.message_count, seen.total_chars), (3, 7));
    assert_eq!(
        sent["messages"],
        json!([
            {"role": "user", "content": "COMPRESSED"},
            {"role": "developer", "content": "COMPRESSED"},
            {"role": "user", "content": "u2"}
        ]),
        "1.5.5 shipped whatever the hook answered for the developer turn"
    );
}

#[test]
fn cohere_in_band_system_turn_is_a_turn() {
    let (seen, sent) = rewrite(
        "/v2/chat",
        "coh",
        json!({
            "model": "m0",
            "messages": [
                {"role": "system", "content": "OPERATOR SYSTEM PROMPT"},
                {"role": "user", "content": "earlier"},
                {"role": "user", "content": "hi"}
            ]
        }),
    );
    assert_eq!(seen.system, None);
    assert_eq!(
        seen.messages,
        turns(&[
            ("system", "OPERATOR SYSTEM PROMPT"),
            ("user", "earlier"),
            ("user", "hi")
        ])
    );
    assert_eq!(seen.message_count, 3);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][0]["content"], "OPERATOR SYSTEM PROMPT");
}

#[test]
fn responses_instructions_are_system_and_a_system_item_is_a_turn() {
    let flight = arrival(
        "/v1/responses",
        "application/json",
        &serde_json::to_vec(&json!({
            "model": "m0", "instructions": "INSTR", "input": [
                {"role": "system", "content": "S"}, {"role": "user", "content": "hi"}
            ]
        }))
        .unwrap(),
    );
    let c = seen(&flight);
    assert_eq!(c.system.as_deref(), Some("INSTR"));
    assert_eq!(c.messages, turns(&[("system", "S"), ("user", "hi")]));
    assert_eq!(c.message_count, 2);
    let _ = flight.end();
}

/// LEGACY `crates/busbar-llm/src/engine/tests/usage_tap_tests.rs::apply_rewrite_renders_per_dialect`
#[test]
fn apply_rewrite_renders_per_dialect() {
    let rewrite = vec![
        json!({"role": "user", "content": "compressed"}),
        json!({"role": "assistant", "content": "prior"}),
    ];
    let b = rewritten(
        "/model/m0/converse",
        "brk",
        json!({"messages": [{"role": "user", "content": [{"text": "orig"}]}]}),
        rewrite.clone(),
    );
    assert_eq!(b["messages"][0]["content"][0]["text"], "compressed");
    assert_eq!(b["messages"][1]["content"][0]["text"], "prior");

    let g = rewritten(
        "/v1beta/models/m0:generateContent",
        "goo",
        json!({"contents": [{"role": "user", "parts": [{"text": "orig"}]}]}),
        rewrite.clone(),
    );
    assert_eq!(g["contents"][0]["parts"][0]["text"], "compressed");
    assert_eq!(g["contents"][1]["role"], "model");
}

/// LEGACY `crates/busbar-llm/src/engine/tests/usage_tap_tests.rs::gemini_rewrite_role_round_trips_model_and_assistant`
#[test]
fn gemini_rewrite_role_round_trips_model_and_assistant() {
    let flight = arrival(
        "/v1beta/models/m0:generateContent",
        "application/json",
        &serde_json::to_vec(&json!({
            "contents": [
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]}
            ]
        }))
        .unwrap(),
    );
    let messages = seen(&flight).messages;
    let _ = flight.end();
    assert_eq!(
        messages[1].0, "assistant",
        "a gemini `model` turn must project as canonical `assistant`, not leak `model`"
    );

    let echoed = rewritten(
        "/v1beta/models/m0:generateContent",
        "goo",
        json!({"contents": [{"role": "user", "parts": [{"text": "orig"}]}]}),
        vec![
            json!({"role": "user", "content": "u"}),
            json!({"role": "model", "content": "m"}),
        ],
    );
    assert_eq!(
        echoed["contents"][1]["role"], "model",
        "a hook echoing `model` must round-trip to `model`, not corrupt to `user`"
    );
    let canonical = rewritten(
        "/v1beta/models/m0:generateContent",
        "goo",
        json!({"contents": [{"role": "user", "parts": [{"text": "orig"}]}]}),
        vec![json!({"role": "assistant", "content": "a"})],
    );
    assert_eq!(canonical["contents"][0]["role"], "model");
}
