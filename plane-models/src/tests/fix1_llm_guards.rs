// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Behavior the first fix round must keep: each test here holds before the fixes as well as after
//! them, so none of them proves a fix. The tests that do are in the `fix1_llm_l*` files beside this
//! one, whose helpers these share.

use std::fmt::Write as _;

use busbar_plugin_sdk::billing::Billing;
use busbar_plugin_sdk::upstream::StatusClass;
use serde_json::{json, Value};

use crate::codec::chat_handle::{inspect_response_usage, inspect_response_usage_validated};
use crate::codec::eventstream::{drain_frames_checked, encode_frame, DrainStatus};
use crate::codec::gemini::handler::read_speech_response;
use crate::codec::gemini::native::native_stream::{ProfileVerdict, ProofKind, StreamMode};
use crate::codec::ir::{IrBlock, IrCitation, IrHostedTool, IrRequest, IrRole, IrStopReason};
use crate::codec::multipart::{multipart_field, visit_transcription_fields};
use crate::codec::proto_codec::protocol_for;
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::registry::{PROTO_ANTHROPIC, PROTO_OPENAI, PROTO_RESPONSES};
use crate::codec::test_host::HOST;
use crate::codec::url_citation_wire::url_annotations;
use crate::codec::wire::{doc, respell, Json as _, Scratch};
use crate::codec_diagnostics::{warnings, with_default};
use crate::common::SevensHost;
use crate::exchange::attempt::{relay_request, try_inject_stream_include_usage, with_caller_query};
use crate::exchange::reply::{At, Reply, Verdict};
use crate::regression_fix1_llm_l1_gem_bed_coh::{
    audio_turn, operation_of, padded_references, projected, read, read_bytes, refused,
    speech_answer, text_of, verdict_without_steps, write_as, GENERATE,
};
use crate::regression_fix1_llm_l2_openai_ui::{
    chunk, class_of_code, count_type, data_frame, function_call, read_chat, read_input,
    read_request, read_terminal, search_allowing, stop_reasons, tool_calls, translate,
    ui_call_stream, whole_stop,
};
use crate::regression_fix1_llm_l3_ir_registry::{
    feed_all, finish, form_of, scanned_stop, CHAT_ANSWER as CHAT_FRAMES, FORM,
};
use crate::regression_fix1_llm_l4_exchange_plane_sdk::{
    arrived, head, lane, reply_ctx, secret, sent, shaping, CAP, CHAT_ANSWER, CHAT_WHOLE,
    CHAT_WHOLE_GPT, JSON_HEAD,
};
use crate::sdk::operation::OpVerb;

// ------------------------------------------------------------------------------------------------
// The Gemini, Bedrock and Cohere codecs
// ------------------------------------------------------------------------------------------------

// Finding 016.

#[test]
fn guard_bedrock_request_metadata_keeps_the_last_of_a_repeated_key() {
    let request = read_bytes(
        "bedrock",
        r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}],
            "requestMetadata":{"b":"1","a":"2","b":"3"}}"#,
    );
    let expected = [("a", "2"), ("b", "3")].map(|(k, v)| (k.to_string(), v.to_string()));
    assert_eq!(request.metadata.as_deref(), Some(expected.as_slice()));
}

// Finding 017.

#[test]
fn guard_bedrock_system_array_and_null_still_read() {
    for (system, blocks) in [(json!([{"text": "be brief"}]), 1), (Value::Null, 0)] {
        let body = json!({
            "system": system,
            "messages": [{"role": "user", "content": [{"text": "hi"}]}]
        });
        assert_eq!(read("bedrock", &body).system.len(), blocks, "{system}");
    }
}

// Finding 171.

#[test]
fn guard_bedrock_document_and_extra_fields_round_trip() {
    let document = json!({
        "format": "txt", "name": "memo", "source": {"text": "hello"},
        "context": "a memo", "citations": {"enabled": true}
    });
    let body = json!({
        "messages": [{"role": "user", "content": [
            {"document": document}, {"text": "summarize"}
        ]}],
        "additionalModelRequestFields": {"custom": 7}
    });
    let out = write_as("bedrock", &read_bytes("bedrock", &body.to_string()));
    assert_eq!(
        out.pointer("/messages/0/content/0/document"),
        Some(&document),
        "{out}"
    );
    assert_eq!(
        out.pointer("/additionalModelRequestFields/custom"),
        Some(&json!(7)),
        "{out}"
    );
}

// Finding 027.

#[test]
fn guard_gemini_plain_audio_is_still_a_transcription() {
    let body = json!({"contents": [audio_turn()]});
    assert_eq!(operation_of(&body), Some(OpVerb::TRANSCRIPTION));
}

// Finding 028.

#[test]
fn guard_gemini_speech_without_usage_stays_flat() {
    let wire = speech_answer().to_string();
    let speech = read_speech_response(wire.as_bytes()).expect("readable speech");
    assert!(matches!(speech.usage, Some(Billing::Flat)));
}

// Finding 030.

#[test]
fn guard_gemini_failed_interaction_with_empty_steps_is_a_full_snapshot() {
    assert_eq!(
        verdict_without_steps(StreamMode::Replay, "failed"),
        ProfileVerdict::Supported(ProofKind::FullSnapshot)
    );
}

// Findings 032 and 184.

#[test]
fn guard_gemini_ordinary_query_parameters_are_forwarded() {
    let expected = format!("{GENERATE}?trace=1");
    assert_eq!(
        with_caller_query("gemini", GENERATE, "trace=1"),
        Some(expected)
    );
}

// Findings 035, 037 and 157.

#[test]
fn guard_gemini_reference_lookups_in_a_small_schema_resolve() {
    let sent = projected(&padded_references(1024)).expect("the schema is sent");
    let string = json!({"type": "STRING"});
    for name in ["p0", "p199"] {
        assert_eq!(sent["properties"][name], string, "{name}");
    }
}

#[test]
fn guard_gemini_reference_diamond_is_refused() {
    const LEVELS: usize = 40;
    let mut schema = String::from(r#"{"$defs":{"#);
    for at in 0..LEVELS {
        let next = format!(r##"{{"$ref":"#/$defs/D{}"}}"##, at + 1);
        write!(
            schema,
            r#""D{at}":{{"type":"object","properties":{{"a":{next},"b":{next}}}}},"#
        )
        .expect("written");
    }
    write!(
        schema,
        r##""D{LEVELS}":{{"type":"string"}}}},"$ref":"#/$defs/D0"}}"##
    )
    .expect("written");
    assert!(
        refused(projected(&schema).as_ref()),
        "a doubling chain of references must be refused, not weakened"
    );
}

// Finding 154.

#[test]
fn guard_every_subset_writer_offers_exactly_the_allowed_tools() {
    let tools: Vec<Value> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            json!({"type": "function", "function": {
                "name": name, "parameters": {"type": "object"}
            }})
        })
        .collect();
    let body = json!({
        "model": "m",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": tools
    });
    let mut request = read("openai", &body);
    request.extra.clear();
    // An allowed name listed twice, and one that no tool has.
    request.allowed_tools = Some(["b", "b", "missing"].map(String::from).to_vec());
    for (dialect, list, name) in [
        ("anthropic", "/tools", "/name"),
        ("bedrock", "/toolConfig/tools", "/toolSpec/name"),
        ("cohere", "/tools", "/function/name"),
        ("gemini", "/tools/0/functionDeclarations", "/name"),
    ] {
        let out = write_as(dialect, &request);
        let offered: Vec<_> = out
            .pointer(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|tool| tool.pointer(name).and_then(Value::as_str))
            .collect();
        assert_eq!(offered, ["b"], "{dialect}: {out}");
    }
}

// Finding 038.

#[test]
fn guard_gemini_total_that_closes_or_falls_short_bills_nothing_open() {
    for total in [Some(15), None, Some(12)] {
        let mut usage = json!({"promptTokenCount": 10, "candidatesTokenCount": 5});
        if let Some(total) = total {
            usage["totalTokenCount"] = json!(total);
        }
        let body = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "a"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": usage
        });
        let billed = protocol_for("gemini")
            .expect("the dialect is registered")
            .reader()
            .read_response(HOST, &body)
            .expect("the answer is readable")
            .usage
            .to_token_usage();
        let open = &billed.open_units;
        assert!(open.is_empty(), "total {total:?} billed {open:?}");
    }
}

// Finding 170.

#[test]
fn guard_gemini_last_of_a_repeated_member_stands() {
    let request = read_bytes(
        "gemini",
        r#"{"contents":[],"contents":[{"role":"user","parts":[{"text":"a","text":"b"}]}]}"#,
    );
    assert_eq!(request.messages.len(), 1);
    let texts: Vec<_> = request.messages[0].content.iter().map(text_of).collect();
    assert_eq!(texts, [Some("b")]);
}

// ------------------------------------------------------------------------------------------------
// The OpenAI Chat, OpenAI Responses and UI message stream codecs
// ------------------------------------------------------------------------------------------------

/// 069: an inline error is not followed by a clean end.
#[test]
fn an_inline_error_chunk_is_not_followed_by_a_clean_message_stop() {
    let frames = [
        data_frame(&chunk(0, &json!({"content": "hel"}), &Value::Null)),
        data_frame(&json!({"error": {"message": "exploded", "type": "server_error"}})),
    ];
    let (stream, wire) = translate(PROTO_ANTHROPIC, PROTO_OPENAI, &frames);
    let wire = String::from_utf8(wire).expect("the caller's stream is UTF-8");
    assert!(stream.terminal_error().is_some(), "{wire}");
    assert!(wire.contains("event: error"), "{wire}");
    assert!(!wire.contains("message_stop"), "{wire}");
}

/// 072: the far end's own failures keep counting against it.
#[test]
fn a_far_end_failure_code_stays_a_server_error() {
    for code in [
        "server_error",
        "vector_store_timeout",
        "data_residency_mismatch",
    ] {
        assert_eq!(class_of_code(code), StatusClass::ServerError, "{code}");
    }
}

/// 073: a status the far end stated wins over the event's name.
#[test]
fn a_stated_status_wins_over_the_event_name() {
    let events = read_terminal("response.incomplete", &json!({"status": "completed"}));
    assert_eq!(stop_reasons(&events), [IrStopReason::EndTurn], "{events:?}");
}

/// 076: a well formed allowlist is carried, and a null one restricts nothing.
#[test]
fn a_well_formed_domain_allowlist_is_still_modeled() {
    for (domains, expected) in [
        (json!(["example.com"]), vec![String::from("example.com")]),
        (Value::Null, Vec::new()),
    ] {
        let request = search_allowing(&domains);
        match request.hosted_tools.as_slice() {
            [IrHostedTool::WebSearch(search)] => {
                assert_eq!(search.allowed_domains, expected, "{domains}");
            }
            other => panic!("{domains} was read as {other:?}"),
        }
    }
}

/// 077: each dropped control is named by its own warning.
#[test]
fn each_control_responses_cannot_carry_is_named_by_a_warning() {
    let request = IrRequest {
        frequency_penalty: Some(0.5),
        presence_penalty: Some(0.25),
        seed: Some(42),
        n: Some(3),
        ..Default::default()
    };
    let (events, handle) = warnings();
    with_default(&handle, || {
        protocol_for(PROTO_RESPONSES)
            .expect("the dialect is registered")
            .writer()
            .write_request(HOST, &request)
    });
    let seen = events.lock().expect("codec diagnostics");
    for control in ["frequency_penalty", "presence_penalty", "seed", "n"] {
        assert!(
            seen.iter().any(|event| {
                event
                    .fields
                    .iter()
                    .any(|(name, value)| name == "parameter" && value == control)
            }),
            "no warning names {control}: {seen:?}"
        );
    }
}

/// 088: arguments that are present and malformed are still an input error.
#[test]
fn a_tool_call_with_malformed_arguments_is_still_an_input_error() {
    let sent = ui_call_stream("{\"city\":");
    assert_eq!(count_type(&sent, "tool-input-error"), 1, "{sent:?}");
    assert_eq!(count_type(&sent, "tool-input-available"), 0, "{sent:?}");
}

/// 144: a system item between two calls keeps the turns on either side of it apart.
#[test]
fn a_system_item_between_two_calls_keeps_them_apart() {
    let request = read_input(&json!([
        {"type": "message", "role": "user", "content": "hi"},
        function_call("c1"),
        {"type": "message", "role": "system", "content": "be brief"},
        function_call("c2")
    ]));
    let roles: Vec<IrRole> = request.messages.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [IrRole::User, IrRole::Assistant, IrRole::Assistant],
        "{:?}",
        request.messages
    );
}

/// 147: a cut or filtered answer, and a refusal, keep their own reasons beside a tool call.
#[test]
fn a_tool_call_does_not_hide_why_an_answer_was_cut() {
    assert_eq!(whole_stop("length"), Some(IrStopReason::MaxTokens));
    assert_eq!(whole_stop("content_filter"), Some(IrStopReason::Safety));

    let refused = json!({"refusal": "no", "tool_calls": tool_calls()});
    let events = read_chat(&[
        chunk(0, &refused, &Value::Null),
        chunk(0, &json!({}), &json!("stop")),
    ]);
    assert_eq!(stop_reasons(&events), [IrStopReason::Refusal], "{events:?}");
}

/// 155: two results of one name still answer that name's calls latest first.
#[test]
fn legacy_results_of_one_name_pair_with_the_latest_open_call() {
    let call = json!({
        "role": "assistant",
        "content": null,
        "function_call": {"name": "f", "arguments": "{}"}
    });
    let result = json!({"role": "function", "name": "f", "content": "r"});
    let request = read_request(
        PROTO_OPENAI,
        &json!({
            "model": "m",
            "messages": [{"role": "user", "content": "hi"}, call, call, result, result]
        }),
    );
    let mut calls = Vec::new();
    let mut answered = Vec::new();
    for block in request.messages.iter().flat_map(|m| &m.content) {
        match block {
            IrBlock::ToolUse { id, .. } => calls.push(id.as_str()),
            IrBlock::ToolResult { tool_use_id, .. } => answered.push(tool_use_id.as_str()),
            _ => {}
        }
    }
    assert_eq!(calls.len(), 2, "{:?}", request.messages);
    assert_ne!(calls[0], calls[1]);
    calls.reverse();
    assert_eq!(answered, calls);
}

// ------------------------------------------------------------------------------------------------
// The neutral IR, its wire readers and the dialect registry
// ------------------------------------------------------------------------------------------------

/// 048: a form of exactly the field bound is read whole.
#[test]
fn a_form_at_the_field_bound_is_read_whole() {
    let body = form_of(64);
    let mut visited = 0;
    assert!(visit_transcription_fields(FORM, &body, |_, _, _| {
        visited += 1
    }));
    assert_eq!(visited, 64);
    assert_eq!(multipart_field(FORM, &body, "f63"), Some(b"v".as_slice()));
}

/// 150: an OpenAI far end that stated its finish reason and left out `[DONE]` completed.
#[test]
fn a_finished_chat_stream_without_its_sentinel_completes() {
    let mut stream = StreamTranslate::new("anthropic", "openai").expect("a crossing");
    let _ = feed_all(
        &mut stream,
        &[
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        ],
    );
    let tail = finish(&mut stream);
    assert!(!stream.aborted(), "{tail}");
    assert_eq!(stream.terminal_error(), None);
}

/// 151: a failed or refused answer is judged the same whether or not it is decoded.
#[test]
fn a_failed_answer_is_judged_alike_without_decoding_it() {
    let failed = [
        (
            "anthropic",
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        ),
        ("openai", r#"{"error":{"message":"busy"}}"#),
        (
            "gemini",
            r#"{"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}],"usageMetadata":{"promptTokenCount":3,"totalTokenCount":3}}"#,
        ),
        ("bedrock", r#"{"message":"busy"}"#),
        (
            "responses",
            r#"{"id":"resp_1","object":"response","status":"failed","error":{"code":"server_error","message":"busy"},"model":"m","output":[],"usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}"#,
        ),
        (
            "cohere",
            r#"{"id":"c_1","finish_reason":"ERROR","message":{"role":"assistant","content":[{"type":"text","text":"x"}]},"usage":{"tokens":{"input_tokens":3,"output_tokens":1}}}"#,
        ),
    ];
    for (dialect, body) in failed {
        let body = body.as_bytes();
        assert_eq!(
            inspect_response_usage_validated(HOST, dialect, body, None, false, |_| {}),
            inspect_response_usage(HOST, dialect, body, |_| {}),
            "{dialect}"
        );
    }
}

/// 152: a frame that repeats a member name at any depth, however spelled, ends the stream; one name
/// in two objects does not.
#[test]
fn a_frame_repeating_a_member_name_ends_the_stream() {
    for (data, repeats) in [
        (r#"{"type":"ping","type":"ping"}"#, true),
        (r#"{"type":"ping","x":[{"a":1,"a":2}]}"#, true),
        (r#"{"type":"ping","\u0074ype":"ping"}"#, true),
        (
            r#"{"type":"ping","x":[{"a":1},{"a":2}],"y":{"a":3}}"#,
            false,
        ),
    ] {
        let frame = format!("event: ping\ndata: {data}\n\n");
        let mut crossing = StreamTranslate::new("openai", "anthropic").expect("a crossing");
        let _ = crossing.feed(HOST, frame.as_bytes());
        assert_eq!(crossing.aborted(), repeats, "crossing: {data}");
        let mut relayed = StreamTranslate::new_same_proto("anthropic").expect("a dialect");
        let _ = relayed.feed(HOST, frame.as_bytes());
        assert_eq!(relayed.aborted(), repeats, "relayed: {data}");
    }
}

/// 156: a quote is placed by character where it occurs once, and nowhere when it repeats, an
/// overlapping repeat included.
#[test]
fn a_quote_is_placed_only_where_it_is_unique() {
    let span = |text: &str, quote: &str| {
        let citation = IrCitation {
            cited_text: Some(quote.to_owned()),
            url: Some(String::from("https://example.com/a")),
            ..Default::default()
        };
        url_annotations(text, 10, &[citation])
            .first()
            .map(|entry| (entry["start_index"].as_i64(), entry["end_index"].as_i64()))
    };
    let text = "h\u{e9}llo w\u{f6}rld h\u{e9}llo";
    assert_eq!(span(text, "w\u{f6}rld"), Some((Some(16), Some(21))));
    assert_eq!(span(text, "h\u{e9}llo"), None, "a repeat");
    assert_eq!(span("aaa", "aa"), None, "an overlapping repeat");
    assert_eq!(span(text, "absent"), None);
}

/// 165: a far end that closes inside any frame but its sentinel did not finish it.
#[test]
fn a_truncated_usage_frame_is_still_a_failure() {
    let mut stream = StreamTranslate::new("anthropic", "openai").expect("a crossing");
    let _ = feed_all(&mut stream, &CHAT_FRAMES[..2]);
    let _ = feed_all(
        &mut stream,
        &["data: {\"choices\":[],\"usage\":{\"prompt_tok"],
    );
    let tail = finish(&mut stream);
    assert!(
        stream.aborted() || stream.terminal_error().is_some(),
        "{tail}"
    );
}

/// 168: every whole frame of a piece is drained in order and a partial one is kept.
#[test]
fn whole_frames_drain_in_order_and_a_partial_one_is_kept() {
    let expected = (0..20)
        .map(|n| {
            (
                String::from("contentBlockDelta"),
                format!("{{\"n\":{n}}}").into_bytes(),
            )
        })
        .collect::<Vec<_>>();
    let whole = expected
        .iter()
        .flat_map(|(event, payload)| encode_frame(event, payload))
        .collect::<Vec<u8>>();
    let last = encode_frame("messageStop", b"{}");
    let (head, tail) = last.split_at(last.len() / 2);

    let mut buf = [whole.as_slice(), head].concat();
    let mut relayed = Vec::new();
    let (frames, status, consumed) = drain_frames_checked(&mut buf, Some(&mut relayed));
    assert_eq!(frames, expected);
    assert_eq!((status, consumed), (DrainStatus::Ok, whole.len()));
    assert_eq!(relayed, whole);
    assert_eq!(buf, head);

    buf.extend_from_slice(tail);
    let (frames, status, _) = drain_frames_checked(&mut buf, None);
    assert_eq!(frames, [(String::from("messageStop"), b"{}".to_vec())]);
    assert_eq!(status, DrainStatus::Ok);
    assert!(buf.is_empty());
}

/// The members a tree would hold of `text`, each value as it is spelled.
fn tree_members_of(text: &str) -> Vec<(String, String)> {
    let mut members = Vec::new();
    let walked = doc(text).tree_members(|name, value| {
        members.push((
            name.into_owned(),
            String::from_utf8_lossy(value.bytes()).into_owned(),
        ));
    });
    assert!(walked, "{text}");
    members
}

/// 172: an object's members are visited by decoded name, the last of a repeat winning, whatever the
/// object's width.
#[test]
fn members_are_visited_in_name_order_with_the_last_repeat() {
    let member = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(
        tree_members_of(r#"{"b":1,"a":2,"b":3,"\u0061z":4}"#),
        [member("a", "2"), member("az", "4"), member("b", "3")]
    );
    assert!(tree_members_of("{}").is_empty());

    let wide = (0..300)
        .rev()
        .map(|n| format!(r#""k{n:03}":{n}"#))
        .collect::<Vec<_>>()
        .join(",");
    let in_order = (0..300)
        .map(|n| (format!("k{n:03}"), n.to_string()))
        .collect::<Vec<_>>();
    assert_eq!(tree_members_of(&format!("{{{wide}}}")), in_order);
}

/// 183: a deeply nested object is respelled in name order, the last of a repeat winning, at every
/// level.
#[test]
fn a_deeply_nested_object_is_respelled_at_every_level() {
    let mut nested = String::from("1");
    let mut want = String::from("1");
    for _ in 0..120 {
        nested = format!(r#"{{ "b":0, "b":2, "a":{nested} }}"#);
        want = format!(r#"{{"a":{want},"b":2}}"#);
    }
    let mut out = b"kept".to_vec();
    assert!(respell(doc(&nested), &mut out, &mut Scratch::default()));
    assert_eq!(String::from_utf8_lossy(&out), format!("kept{want}"));
}

/// 191: another candidate's stop reason is not a repeat of the first one's.
#[test]
fn a_second_candidates_stop_reason_does_not_replace_the_first() {
    let first = scanned_stop("gemini", r#"{"candidates":[{"finishReason":"STOP"}]}"#);
    assert!(first.is_some());
    assert_eq!(
        scanned_stop(
            "gemini",
            r#"{"candidates":[{"finishReason":"STOP"},{"finishReason":"MALFORMED_FUNCTION_CALL"}]}"#,
        ),
        first
    );
}

// ------------------------------------------------------------------------------------------------
// The exchange, the native session and secret JSON
// ------------------------------------------------------------------------------------------------

/// Constant entropy and no clock: two answers written from the same bytes compare equal.
const SEVENS: &dyn crate::codec::cells::CodecHost = &SevensHost;

/// A whole messages answer.
const MESSAGES_ANSWER: &str = concat!(
    r#"{"id":"msg_1","type":"message","role":"assistant","model":"m1","#,
    r#""content":[{"type":"text","text":"Hello"}],"stop_reason":"end_turn","#,
    r#""stop_sequence":null,"usage":{"input_tokens":17,"output_tokens":9}}"#,
);

#[test]
fn a_stream_member_that_is_null_or_false_asks_for_no_stream() {
    for stream in ["null", "false"] {
        let body = format!(r#"{{"model":"gpt","stream":{stream},"messages":[]}}"#);
        let request = sent(JSON_HEAD, &body, "gpt");
        assert_eq!(&request.body[..], body.as_bytes(), "{stream}");
        assert!(request.pristine, "{stream}");
    }
}

/// The rename and the usage opt-in written together are the bytes the two steps write one after the other.
#[test]
fn a_renamed_streamed_request_is_the_two_edits_in_turn() {
    let shaping = shaping();
    let lane = shaping.lane("gpt-alias").expect("the renamed lane");
    for options in [
        "",
        r#""stream_options":null,"#,
        r#""stream_options":{},"#,
        r#""stream_options":{"include_usage":false,"x":1},"#,
        r#""stream_options": { "include_obfuscation" : false } ,"#,
        r#""stream_options":{"include_usage":true},"#,
    ] {
        for body in [
            format!(r#"{{"model":"gpt-alias","stream":true,{options}"messages":[]}}"#),
            format!(
                r#"{{ "z":1.50, {options}"stream":true, "model" : "gpt-alias","messages":[]}}"#
            ),
        ] {
            let renamed = relay_request(lane.shape(), "application/json", body.as_bytes())
                .expect("relayed")
                .bytes
                .into_owned();
            let expected = try_inject_stream_include_usage(renamed).expect("asked for its usage");
            let request = sent(JSON_HEAD, &body, "gpt-alias");
            assert_eq!(
                String::from_utf8_lossy(&request.body),
                String::from_utf8_lossy(&expected),
                "{body}"
            );
        }
    }
}

/// Twenty caller fields: the names lower-cased, repeats together at the first one's place, the governed
/// ones and the caller's `accept` left out.
#[test]
fn twenty_caller_fields_keep_their_names_values_and_order() {
    let caller = [
        ("Content-Type", "application/json"),
        ("User-Agent", "sdk/1.0"),
        ("Accept", "*/*"),
        ("Authorization", "Bearer caller"),
        ("X-Trace", "one"),
        ("x-h-01", "1"),
        ("x-h-02", "2"),
        ("x-h-03", "3"),
        ("x-h-04", "4"),
        ("x-h-05", "5"),
        ("x-h-06", "6"),
        ("x-trace", "two"),
        ("x-h-07", "7"),
        ("x-h-08", "8"),
        ("x-h-09", "9"),
        ("x-h-10", "10"),
        ("x-h-11", "11"),
        ("Cookie", "session=caller"),
        ("X-TRACE", "three"),
        ("x-h-12", "12"),
    ];
    let request = sent(&head(&caller), CHAT_WHOLE_GPT, "gpt");
    let written: Vec<(&str, &str)> = request
        .fields
        .iter()
        .map(|(name, value)| {
            let value = std::str::from_utf8(value).expect("a text value");
            (name.as_str(), value)
        })
        .collect();
    assert_eq!(
        written,
        [
            ("content-type", "application/json"),
            ("user-agent", "sdk/1.0"),
            ("accept", "application/json"),
            ("x-trace", "one"),
            ("x-trace", "two"),
            ("x-trace", "three"),
            ("x-h-01", "1"),
            ("x-h-02", "2"),
            ("x-h-03", "3"),
            ("x-h-04", "4"),
            ("x-h-05", "5"),
            ("x-h-06", "6"),
            ("x-h-07", "7"),
            ("x-h-08", "8"),
            ("x-h-09", "9"),
            ("x-h-10", "10"),
            ("x-h-11", "11"),
            ("x-h-12", "12"),
        ]
    );
}

/// A crossing answer reads the same whether the far end sent it in one piece or in two.
#[test]
fn a_crossing_answer_in_one_piece_is_the_answer_in_two() {
    let arrived = arrived("/v1/chat/completions", JSON_HEAD, CHAT_WHOLE);
    let lane = lane("anthropic");
    let ctx = reply_ctx(&arrived, &lane, CAP);
    let far = MESSAGES_ANSWER.as_bytes();

    let mut reply = Reply::new(SEVENS, &ctx, 200, JSON_HEAD);
    let one = reply.feed(SEVENS, &ctx, far, true, At::default());
    assert_eq!(one.verdict, Verdict::Ok, "{one:?}");
    assert!(String::from_utf8_lossy(&one.bytes).contains("Hello"));

    for at in [1, far.len() / 2, far.len()] {
        let mut reply = Reply::new(SEVENS, &ctx, 200, JSON_HEAD);
        let held = reply.feed(SEVENS, &ctx, &far[..at], false, At::default());
        assert!(held.head.is_none() && held.bytes.is_empty(), "cut at {at}");
        let two = reply.feed(SEVENS, &ctx, &far[at..], true, At::default());
        assert_eq!(one, two, "cut at {at}");
    }
}

#[test]
fn a_crossing_answer_over_the_cap_in_one_piece_is_refused() {
    let arrived = arrived("/v1/chat/completions", JSON_HEAD, CHAT_WHOLE);
    let lane = lane("anthropic");
    let ctx = reply_ctx(&arrived, &lane, MESSAGES_ANSWER.len() - 1);
    let mut reply = Reply::new(SEVENS, &ctx, 200, JSON_HEAD);
    let piece = reply.feed(
        SEVENS,
        &ctx,
        MESSAGES_ANSWER.as_bytes(),
        true,
        At::default(),
    );
    assert!(piece.done);
    let status = piece.head.as_ref().map(|h| h.status);
    assert!(status.is_some_and(|s| s >= 500), "{status:?}");
    assert!(!String::from_utf8_lossy(&piece.bytes).contains("Hello"));
}

/// The status and fields the caller reads when the far end answers `far_head` and `chunks`.
fn answered_head(
    request: &str,
    far_head: &[(&str, &str)],
    chunks: &[&str],
) -> (u16, Vec<(String, String)>) {
    let arrived = arrived("/v1/chat/completions", JSON_HEAD, request);
    let lane = lane("openai");
    let ctx = reply_ctx(&arrived, &lane, CAP);
    let mut reply = Reply::new(SEVENS, &ctx, 200, &head(far_head));
    for (n, chunk) in chunks.iter().enumerate() {
        let last = n + 1 == chunks.len();
        let (stated, _) = reply.feed_for_plane(SEVENS, &ctx, chunk.as_bytes(), last, At::default());
        if let Some(stated) = stated {
            let mut fields = Vec::new();
            stated
                .for_each_pair::<std::convert::Infallible>(|name, value| {
                    let value = String::from_utf8_lossy(value).into_owned();
                    fields.push((name.to_owned(), value));
                    Ok(())
                })
                .expect("every field is taken");
            return (stated.status(), fields);
        }
    }
    panic!("the answer stated no head");
}

fn owned(fields: &[(&str, &str)]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn a_same_dialect_stream_relays_the_far_head_in_order() {
    let far_head = [
        ("Content-Type", "text/event-stream"),
        ("Content-Length", "999"),
        ("X-Trace", "one"),
        ("x-ratelimit-remaining-requests", "5"),
        ("Set-Cookie", "a=b"),
        ("openai-organization", "org"),
        ("x-trace", "two"),
        ("not a name", "x"),
        ("X-Request-Id", "req_1"),
    ];
    let expected = owned(&[
        ("content-type", "text/event-stream"),
        ("x-trace", "one"),
        ("x-trace", "two"),
        ("x-request-id", "req_1"),
    ]);
    let delta = concat!(
        r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"m1","#,
        r#""choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"#,
        r#""finish_reason":"stop"}]}"#,
        "\n\n",
    );
    let request = r#"{"model":"m1","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let whole = format!("{delta}data: [DONE]\n\n");
    for chunks in [&[whole.as_str()][..], &[delta, "data: [DONE]\n\n"][..]] {
        assert_eq!(
            answered_head(request, &far_head, chunks),
            (200, expected.clone()),
            "{} pieces",
            chunks.len()
        );
    }
}

#[test]
fn a_same_dialect_whole_answer_states_one_head_however_it_arrives() {
    let far_head = [
        ("Content-Type", "application/json"),
        ("X-Trace", "one"),
        ("x-ratelimit-remaining-requests", "5"),
        ("Set-Cookie", "a=b"),
        ("openai-project", "proj"),
        ("x-trace", "two"),
        ("X-Request-Id", "req_1"),
    ];
    let expected = owned(&[
        ("content-type", "application/json"),
        ("x-trace", "one"),
        ("x-trace", "two"),
        ("x-request-id", "req_1"),
    ]);
    let (first, rest) = CHAT_ANSWER.split_at(CHAT_ANSWER.len() / 2);
    for chunks in [&[CHAT_ANSWER][..], &[first, rest][..]] {
        assert_eq!(
            answered_head(CHAT_WHOLE, &far_head, chunks),
            (200, expected.clone()),
            "{} pieces",
            chunks.len()
        );
    }
}

#[test]
fn escaped_text_is_held_as_the_characters_it_names() {
    let held = secret(r#""\u00e9\ud83d\ude00""#);
    assert_eq!(held.as_json(), "\"\u{e9}\u{1f600}\"");
}

/// A failure that may have come after the deletion proves nothing: the reservation stands.
#[cfg(feature = "golden")]
#[test]
fn an_ambiguous_delete_keeps_its_reservation() {
    use crate::regression_fix1_llm_l4_exchange_plane_sdk::door;
    use busbar_plugin_sdk::plane::tag;

    let (mut exchange, _) = door::reserved_delete();
    let last = exchange.answer(500, r#"{"error":{"code":500,"message":"unknown"}}"#);
    assert_eq!(door::statuses(&last), [500]);
    assert_eq!(door::count(&last, tag::LOOKUP), 0);
    assert_eq!(door::count(&last, tag::COMMIT), 0);
}
