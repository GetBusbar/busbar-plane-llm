// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Gemini, Bedrock and Cohere codec regressions: work a small request must not buy, wire spellings
//! that must read alike, history that must keep its order and shape, and usage that must be billed.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use busbar_plugin_sdk::billing::Billing;
use serde_json::{json, Value};

use crate::codec::cells::RequestHandler;
use crate::codec::gemini::handler::{
    read_embeddings_request, read_speech_response, read_transcription_request, GeminiRequestHandler,
};
use crate::codec::gemini::native::native_stream::{
    NativeStream, ProfileVerdict, StreamIssue, StreamMode,
};
use crate::codec::ir::embeddings::EmbeddingsOrigin;
use crate::codec::ir::{IrBlock, IrCitation, IrDelta, IrRequest, IrStreamEvent, StreamDecodeState};
use crate::codec::proto_codec::protocol_for;
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::test_host::HOST;
use crate::codec_diagnostics::{diagnostic_texts, warnings, with_default};
use crate::exchange::attempt::with_caller_query;
use crate::exchange::reply::failure::{relay_verbatim, FarError};
use crate::sdk::operation::OpVerb;

/// The path of a Gemini `generateContent` call.
pub(crate) const GENERATE: &str = "/v1beta/models/m:generateContent";

/// Read `body` as a request of `dialect`; it must be readable.
pub(crate) fn read(dialect: &str, body: &Value) -> IrRequest {
    protocol_for(dialect)
        .expect("the dialect is registered")
        .reader()
        .read_request(body)
        .expect("the request is readable")
}

/// Read the bytes of `body` as a request of `dialect`; they must be readable.
pub(crate) fn read_bytes(dialect: &str, body: &str) -> IrRequest {
    protocol_for(dialect)
        .expect("the dialect is registered")
        .reader()
        .read_request_body(body.as_bytes())
        .expect("the request is readable")
}

/// `request` as `dialect` sends it.
pub(crate) fn write_as(dialect: &str, request: &IrRequest) -> Value {
    protocol_for(dialect)
        .expect("the dialect is registered")
        .writer()
        .write_request(HOST, request)
}

/// The events one Gemini stream frame holding `candidates` reads as.
fn gemini_frame(state: &mut StreamDecodeState, candidates: &Value) -> Vec<IrStreamEvent> {
    let frame = json!({ "candidates": candidates });
    protocol_for("gemini")
        .expect("the dialect is registered")
        .reader()
        .read_response_events(HOST, "", &frame, state)
}

/// The text of a text block.
pub(crate) fn text_of(block: &IrBlock) -> Option<&str> {
    match block {
        IrBlock::Text { text, .. } => Some(text),
        _ => None,
    }
}

/// The content of every tool result in `request`, in order.
fn tool_results(request: &IrRequest) -> Vec<&[IrBlock]> {
    request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            IrBlock::ToolResult { content, .. } => Some(content.as_slice()),
            _ => None,
        })
        .collect()
}

// Finding 016.

#[test]
fn bedrock_request_metadata_of_many_descending_keys_reads_in_bounded_time() {
    const ENTRIES: usize = 100_000;
    let mut body = String::from(
        r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}],"requestMetadata":{"#,
    );
    for at in (0..ENTRIES).rev() {
        write!(body, r#""k{at:06}":"v","#).expect("written");
    }
    body.push_str(r#""k":"v"}}"#);

    let start = Instant::now();
    let request = read_bytes("bedrock", &body);
    let took = start.elapsed();

    let metadata = request.metadata.as_deref().unwrap_or_default();
    assert_eq!(metadata.len(), ENTRIES + 1);
    assert!(
        metadata.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "the entries are read in key order"
    );
    assert!(
        took < Duration::from_secs(3),
        "{ENTRIES} metadata keys took {took:?}"
    );
}

// Finding 017.

#[test]
fn bedrock_system_that_is_not_an_array_is_refused() {
    for system in [json!("be brief"), json!({}), json!(7)] {
        let body = json!({
            "system": system,
            "messages": [{"role": "user", "content": [{"text": "hi"}]}]
        });
        let refused = protocol_for("bedrock")
            .expect("the dialect is registered")
            .reader()
            .read_request(&body)
            .is_err();
        assert!(refused, "system {system} was dropped without a word");
    }
}

// Finding 018.

#[test]
fn bedrock_caller_cannot_forge_an_internal_sentinel() {
    for sentinel in [
        "__busbar_bedrock_cache_points",
        "__busbar_bedrock_guard_content",
        "__busbar_bedrock_doc_video",
        "__busbar_top_k_camel",
    ] {
        let mut body = json!({"messages": [{"role": "user", "content": [{"text": "hi"}]}]});
        body[sentinel] = json!({"messages": []});
        assert!(
            !read("bedrock", &body).extra.contains_key(sentinel),
            "the caller's own {sentinel} was taken for the reader's record"
        );
    }
}

// Finding 023.

#[test]
fn cohere_null_tool_content_reads_as_empty_text() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}
        ]},
        {"role": "tool", "tool_call_id": "c1", "content": null}
    ]});
    let request = read("cohere", &body);
    let results = tool_results(&request);
    assert_eq!(results.len(), 1);
    let texts: Vec<_> = results[0].iter().map(text_of).collect();
    assert_eq!(texts, [Some("")], "a null result is not the word null");
}

// Finding 024.

#[test]
fn cohere_documents_do_not_move_a_folded_system_message() {
    let body = json!({
        "model": "m",
        "messages": [
            {"role": "assistant", "content": "a"},
            {"role": "system", "content": "s"},
            {"role": "assistant", "content": "b"}
        ],
        "documents": [{"id": "d1", "data": {"text": "x"}}]
    });
    let request = read("cohere", &body);
    assert_eq!(request.messages.len(), 3, "the documents add one message");
    assert_eq!(request.system_folds.len(), 1);
    assert_eq!(
        request.system_folds[0].before, 2,
        "the system message sat between the two assistant turns"
    );
}

// Finding 181.

#[test]
fn cohere_quota_headers_of_the_deployment_are_not_relayed() {
    let head: [(&[u8], &[u8]); 3] = [
        (b"x-endpoint-monthly-call-limit", b"1000"),
        (b"x-trial-endpoint-call-limit", b"40"),
        (b"x-trial-endpoint-call-remaining", b"39"),
    ];
    let answer = relay_verbatim(
        "cohere",
        &FarError {
            status: 429,
            head: &head,
            body: b"{}",
        },
    );
    let relayed: Vec<_> = answer
        .fields
        .iter()
        .map(|(name, _)| name.to_ascii_lowercase())
        .filter(|name| name.contains("endpoint"))
        .collect();
    assert!(relayed.is_empty(), "relayed {relayed:?}");
}

// Findings 026 and 027.

/// A user turn holding one inline audio clip.
pub(crate) fn audio_turn() -> Value {
    json!({"role": "user", "parts": [
        {"inlineData": {"mimeType": "audio/wav", "data": "AAAA"}}
    ]})
}

pub(crate) fn operation_of(body: &Value) -> Option<OpVerb> {
    GeminiRequestHandler.resolve_operation(GENERATE, body.to_string().as_bytes())
}

#[test]
fn gemini_audio_inside_a_conversation_is_chat() {
    let instructed = json!({
        "systemInstruction": {"parts": [{"text": "answer the caller"}]},
        "contents": [audio_turn()]
    });
    let tooled = json!({
        "tools": [{"functionDeclarations": [{"name": "f"}]}],
        "contents": [audio_turn()]
    });
    let continued = json!({"contents": [
        {"role": "user", "parts": [{"text": "hi"}]},
        {"role": "model", "parts": [{"text": "hello"}]},
        audio_turn()
    ]});
    for (what, body) in [
        ("a system instruction", instructed),
        ("tools", tooled),
        ("an earlier model turn", continued),
    ] {
        assert_eq!(operation_of(&body), Some(OpVerb::CHAT), "audio with {what}");
    }
}

#[test]
fn gemini_transcription_reads_a_snake_case_temperature() {
    for config in ["generationConfig", "generation_config"] {
        let mut body = json!({"contents": [audio_turn()]});
        body[config] = json!({"temperature": 0.5});
        let request = read_transcription_request(body.to_string().as_bytes(), "application/json")
            .expect("the request is readable");
        assert_eq!(request.temperature, Some(0.5), "{config}");
    }
}

// Finding 028.

pub(crate) fn speech_answer() -> Value {
    json!({"candidates": [{"content": {"role": "model", "parts": [
        {"inlineData": {"mimeType": "audio/L16;codec=pcm;rate=24000", "data": "AAAA"}}
    ]}, "finishReason": "STOP"}]})
}

#[test]
fn gemini_speech_bills_the_tokens_its_answer_reports() {
    let mut answer = speech_answer();
    answer["usageMetadata"] = json!({
        "promptTokenCount": 10, "candidatesTokenCount": 50, "totalTokenCount": 60
    });
    let speech = read_speech_response(answer.to_string().as_bytes()).expect("readable speech");
    match &speech.usage {
        Some(Billing::Tokens(usage)) => {
            assert_eq!(usage.input, 10);
            assert_eq!(usage.output, 50);
        }
        other => panic!("speech with reported tokens billed as {other:?}"),
    }
}

#[test]
fn gemini_speech_taps_usage_on_a_same_dialect_relay() {
    let taps = GeminiRequestHandler
        .operation_handler(OpVerb::SPEECH)
        .expect("Gemini serves speech")
        .taps_usage();
    assert!(taps, "a relayed speech answer is never read for its usage");
}

// Finding 029.

#[test]
fn gemini_embeddings_read_a_snake_case_task_type() {
    let content = json!({"parts": [{"text": "x"}]});
    let configured = json!({
        "content": content,
        "embed_content_config": {"task_type": "RETRIEVAL_QUERY"}
    });
    let top_level = json!({"content": content, "task_type": "RETRIEVAL_QUERY"});
    for body in [configured, top_level] {
        let request = read_embeddings_request(body.to_string().as_bytes(), "application/json")
            .expect("the request is readable");
        assert_eq!(
            request.task_type.as_deref(),
            Some("RETRIEVAL_QUERY"),
            "{body}"
        );
    }
}

#[test]
fn gemini_embeddings_batch_of_two_snake_case_task_types_is_mixed() {
    let body = json!({"requests": [
        {"content": {"parts": [{"text": "x"}]}, "task_type": "RETRIEVAL_QUERY"},
        {"content": {"parts": [{"text": "y"}]}, "task_type": "CLUSTERING"}
    ]});
    let request = read_embeddings_request(body.to_string().as_bytes(), "application/json")
        .expect("the request is readable");
    assert_eq!(
        request.origin,
        EmbeddingsOrigin::Gemini {
            mixed_task_types: true,
            mixed_dimensions: false,
        }
    );
}

// Finding 030.

/// The verdict on a stream whose one event is a terminal resource with an empty `steps` list.
pub(crate) fn verdict_without_steps(mode: StreamMode, status: &str) -> ProfileVerdict {
    let event = json!({
        "event_type": "interaction.completed",
        "event_id": "e-completed",
        "interaction": {
            "id": "run-1", "model": "gemini-pinned", "status": status, "steps": [],
            "usage": {
                "total_input_tokens": 20, "total_cached_tokens": 2, "total_output_tokens": 5,
                "total_thought_tokens": 0, "total_tool_use_tokens": 0
            }
        }
    });
    let wire = format!("event: interaction.completed\ndata: {event}\n\n");
    let expected_id = (mode == StreamMode::Replay).then_some("run-1");
    let mut stream = NativeStream::new(mode, expected_id).expect("a valid stream");
    let frames = stream.push(wire.as_bytes()).expect("one whole frame");
    assert_eq!(frames.len(), 1);
    stream.finish().profile
}

#[test]
fn gemini_completed_interaction_with_empty_steps_proves_nothing() {
    assert_eq!(
        verdict_without_steps(StreamMode::Replay, "completed"),
        ProfileVerdict::Unresolved(StreamIssue::ReplayHistoryMissing)
    );
    assert_eq!(
        verdict_without_steps(StreamMode::Fresh, "completed"),
        ProfileVerdict::Unresolved(StreamIssue::IncompleteHistory)
    );
}

// Findings 032 and 184.

#[test]
fn gemini_credential_and_billing_query_parameters_are_not_forwarded() {
    for query in [
        "oauth_token=secret",
        "$oauth_token=secret",
        "userProject=evil",
        "$userProject=evil",
    ] {
        let target = with_caller_query("gemini", GENERATE, query);
        assert_eq!(target, None, "{query}");
    }
}

// Finding 033.

#[test]
fn gemini_text_block_opened_by_logprobs_starts_where_the_answer_stands() {
    let mut state = StreamDecodeState::default();
    gemini_frame(
        &mut state,
        &json!([{"content": {"role": "model", "parts": [{"text": "Hello"}]}}]),
    );
    gemini_frame(
        &mut state,
        &json!([{
            "content": {"role": "model", "parts": [{"functionCall": {"name": "f", "args": {}}}]},
            "logprobsResult": {"chosenCandidates": [{"token": "W", "logProbability": -0.1}]}
        }]),
    );
    assert_eq!(state.text_block_start, 5, "Hello was already streamed");

    let events = gemini_frame(
        &mut state,
        &json!([{
            "content": {"role": "model", "parts": [{"text": "World"}]},
            "groundingMetadata": {
                "groundingChunks": [{"web": {"uri": "https://source", "title": "Source"}}],
                "groundingSupports": [{
                    "segment": {"startIndex": 5, "endIndex": 10, "text": "World"},
                    "groundingChunkIndices": [0]
                }]
            }
        }]),
    );
    let cited: Vec<&IrCitation> = events
        .iter()
        .filter_map(|event| match event {
            IrStreamEvent::BlockDelta {
                delta: IrDelta::CitationsDelta(citations),
                ..
            } => Some(citations),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(cited.len(), 1, "{events:?}");
    assert_eq!(
        (cited[0].start_index, cited[0].end_index),
        (Some(0), Some(5)),
        "offsets count from the start of the cited block"
    );
}

// Findings 035, 037 and 157.

/// The parameters Gemini is sent for one OpenAI Chat tool with this schema.
pub(crate) fn projected(schema: &str) -> Option<Value> {
    let body = format!(
        r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}}],"tools":[{{"type":"function","function":{{"name":"t","parameters":{schema}}}}}]}}"#
    );
    let mut request = read_bytes("openai", &body);
    request.extra.clear();
    write_as("gemini", &request)
        .pointer("/tools/0/functionDeclarations/0/parameters")
        .cloned()
}

/// Whether `sent` is the unsatisfiable schema a refused projection is sent as. A `bool`, so a
/// failure does not print the schema.
pub(crate) fn refused(sent: Option<&Value>) -> bool {
    sent == Some(&json!({"allOf": [false]}))
}

/// 200 properties, each a reference to a definition of its own (so a memo of resolved references
/// saves no lookup), beside an unused definition whose description is `pad` bytes long.
pub(crate) fn padded_references(pad: usize) -> String {
    const REFERENCES: usize = 200;
    let text = "d".repeat(pad);
    let mut schema = format!(r#"{{"$defs":{{"pad":{{"description":"{text}"}}"#);
    for at in 0..REFERENCES {
        write!(schema, r#","t{at}":{{"type":"string"}}"#).expect("written");
    }
    schema.push_str(r#"},"properties":{"#);
    for at in 0..REFERENCES {
        if at > 0 {
            schema.push(',');
        }
        write!(schema, r##""p{at}":{{"$ref":"#/$defs/t{at}"}}"##).expect("written");
    }
    schema.push_str("}}");
    schema
}

#[test]
fn gemini_reference_lookups_in_a_large_schema_are_charged() {
    let sent = projected(&padded_references(1024 * 1024));
    assert!(
        refused(sent.as_ref()),
        "200 lookups each scanned a 1 MiB schema for free"
    );
}

// Finding 036.

#[test]
fn gemini_validated_subset_lists_a_repeated_name_once() {
    let body = json!({
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "tools": [{"functionDeclarations": [{"name": "f"}, {"name": "g"}]}],
        "toolConfig": {"functionCallingConfig": {
            "mode": "VALIDATED", "allowedFunctionNames": ["f", "f"]
        }}
    });
    let mut request = read("gemini", &body);
    crate::codec::gemini::prepare_validated_tool_choice(&mut request)
        .expect("every listed name is declared");
    let expected = ["f".to_string()];
    assert_eq!(request.allowed_tools.as_deref(), Some(expected.as_slice()));
}

// Finding 143.

#[test]
fn gemini_parallel_tool_results_share_one_turn() {
    let call = |id: &str, name: &str| json!({"id": id, "type": "function", "function": {"name": name, "arguments": "{}"}});
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": null, "tool_calls": [call("c1", "f"), call("c2", "g")]},
        {"role": "tool", "tool_call_id": "c1", "content": "one"},
        {"role": "tool", "tool_call_id": "c2", "content": "two"}
    ]});
    let mut request = read("openai", &body);
    request.extra.clear();
    let out = write_as("gemini", &request);
    let turns = out["contents"].as_array().expect("contents");
    assert_eq!(turns.len(), 3, "{out}");
    let answered: Vec<_> = turns[2]["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .filter_map(|part| part.pointer("/functionResponse/name"))
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(answered, ["f", "g"], "{out}");
}

// Finding 146.

#[test]
fn gemini_stream_frame_of_a_second_candidate_does_not_join_the_first() {
    let mut state = StreamDecodeState::default();
    gemini_frame(
        &mut state,
        &json!([{"index": 0, "content": {"role": "model", "parts": [{"text": "A"}]}}]),
    );
    let events = gemini_frame(
        &mut state,
        &json!([{
            "index": 1,
            "content": {"role": "model", "parts": [{"text": "B"}]},
            "finishReason": "STOP"
        }]),
    );
    for event in &events {
        let foreign_text = matches!(
            event,
            IrStreamEvent::BlockDelta { delta: IrDelta::TextDelta(text), .. } if text.contains('B')
        );
        assert!(!foreign_text, "candidate 1's text joined candidate 0");
        assert!(
            !matches!(event, IrStreamEvent::MessageStop),
            "candidate 1's finish ended candidate 0"
        );
    }
}

// Finding 149.

#[test]
fn gemini_snake_case_request_reads_as_its_camel_case_twin() {
    let body = json!({
        "system_instruction": {"parts": [{"text": "be brief"}]},
        "contents": [
            {"role": "user", "parts": [
                {"inline_data": {"mime_type": "image/png", "data": "iVBORw0KGgo="}}
            ]},
            {"role": "model", "parts": [
                {"function_call": {"name": "f", "args": {"max_output_tokens": 1}}}
            ]}
        ],
        "tools": [{"function_declarations": [{"name": "f"}]}],
        "generation_config": {"max_output_tokens": 64, "top_p": 0.5}
    });
    let request = read("gemini", &body);
    assert_eq!(request.system.len(), 1, "system_instruction");
    assert_eq!(request.tools.len(), 1, "function_declarations");
    assert_eq!(request.max_tokens, Some(64), "max_output_tokens");
    assert_eq!(request.top_p, Some(0.5), "top_p");
    assert!(
        matches!(
            request.messages[0].content.as_slice(),
            [IrBlock::Image { .. }]
        ),
        "inline_data"
    );
    match request.messages[1].content.as_slice() {
        [IrBlock::ToolUse { name, input, .. }] => {
            assert_eq!(name, "f");
            assert_eq!(
                input.canon().bytes(),
                br#"{"max_output_tokens":1}"#,
                "a call's own arguments are never respelled"
            );
        }
        other => panic!("function_call read as {other:?}"),
    }
}

// Finding 160.

/// The warnings reading `body` as a Gemini request emits.
fn warnings_reading(body: &Value) -> Vec<String> {
    let (events, capture) = warnings();
    with_default(&capture, || read("gemini", body));
    diagnostic_texts(&events)
}

#[test]
fn gemini_orphan_tool_results_warn_once_per_request() {
    let parts: Vec<Value> = (0..50)
        .map(|at| json!({"functionResponse": {"name": format!("f{at}"), "response": {}}}))
        .collect();
    let body = json!({"contents": [{"role": "user", "parts": parts}]});
    let warned = warnings_reading(&body);
    assert_eq!(warned.len(), 1, "one request wrote {} lines", warned.len());
}

#[test]
fn gemini_unmodelled_hosted_tools_warn_once_per_request() {
    let tools: Vec<Value> = (0..50).map(|_| json!({"fileSearch": {}})).collect();
    let body = json!({
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "tools": tools
    });
    let warned = warnings_reading(&body);
    assert_eq!(warned.len(), 1, "one request wrote {} lines", warned.len());
}

// Finding 178.

#[test]
fn gemini_function_and_tool_roles_carry_tool_results() {
    for role in ["function", "tool"] {
        let body = json!({"contents": [
            {"role": "user", "parts": [{"text": "go"}]},
            {"role": "model", "parts": [{"functionCall": {"name": "f", "args": {}}}]},
            {"role": role, "parts": [
                {"functionResponse": {"name": "f", "response": {"output": "done"}}}
            ]}
        ]});
        let read = protocol_for("gemini")
            .expect("the dialect is registered")
            .reader()
            .read_request(&body);
        match read {
            Ok(request) => assert_eq!(tool_results(&request).len(), 1, "{role}"),
            Err(error) => panic!("role {role} was refused: {error:?}"),
        }
    }
}

// Finding 189.

#[test]
fn gemini_thought_after_text_is_streamed_or_named_as_dropped() {
    let mut stream =
        StreamTranslate::new("anthropic", "gemini").expect("both dialects are registered");
    let mut wire = Vec::new();
    for candidate in [
        json!({"content": {"role": "model", "parts": [{"text": "answer"}]}}),
        json!({"content": {"role": "model", "parts": [{"text": "why", "thought": true}]}}),
        json!({"content": {"role": "model", "parts": [{"text": "."}]}, "finishReason": "STOP"}),
    ] {
        let frame = json!({ "candidates": [candidate] });
        wire.extend(stream.feed(HOST, format!("data: {frame}\n\n").as_bytes()));
    }
    wire.extend(stream.finish(HOST));
    let sent = String::from_utf8_lossy(&wire);
    let streamed = sent
        .lines()
        .any(|line| line.contains("thinking_delta") && line.contains("why"));
    let named = stream.dropped().iter().any(|path| path.contains("parts"));
    assert!(
        streamed || named,
        "the thought vanished without a trace: {sent}"
    );
}
