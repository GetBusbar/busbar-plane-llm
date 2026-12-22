// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Fix round 1, slice L3: the neutral IR, its wire readers and the dialect registry.
//!
//! Each test names the finding it covers. Findings 152, 156, 168, 172 and 183 change only the work a
//! read does, which no symbol here can count yet: the behavior the cheaper read must keep is pinned in
//! `fix1_llm_guards.rs`. Finding 046 corrects a comment and has no behavior to test.

use crate::codec::chat_handle::{chat_prepare_for_egress, inspect_response_usage};
use crate::codec::dialect::parse_sse_frame;
use crate::codec::egress_prep::{EgressPrep, LaneCaps};
use crate::codec::eventstream::{drain_frames_checked, encode_frame, DrainStatus};
use crate::codec::ir::projection::raw_view;
use crate::codec::ir::prompt_cache::validate_request_bytes;
use crate::codec::ir::{
    CacheControl, CacheKind, IrBlock, IrMessage, IrRequest, IrRole, IrStopReason,
};
use crate::codec::multipart::{
    multipart_field, multipart_model, rewrite_model, visit_transcription_fields,
};
use crate::codec::proto_codec::{dom_count, protocol_for, AnswerDoc, DocBuf, TreeCell};
use crate::codec::proto_stream::StreamTranslate;
use crate::codec::registry::inspect_response_usage_fast;
use crate::codec::test_host::raw_stop_reason;
use crate::codec::usage_count::{read_usage, stated_total_note, CountRead, CountSlot, UsageCount};
use crate::codec::wire::doc;
use crate::codec::wire::stage::{stage_capacity, with_stage, SCRATCH_KEEP_BYTES};
use crate::common::TestHost;
use crate::exchange::reply::relay::{Relay, RelayCtx};
use crate::sdk::codec::TranslatedResponse;
use crate::sdk::operation::OpVerb;

/// The handle every codec call here is handed.
const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

/// The multipart media type every form here is sent under.
pub(crate) const FORM: &str = "multipart/form-data; boundary=B";

/// The operation cell `dialect` serves `verb` with.
fn handler(dialect: &str, verb: OpVerb) -> &'static dyn crate::codec::cells::OperationHandler {
    crate::codec::DECLS
        .iter()
        .find(|decl| decl.name == dialect)
        .and_then(|decl| decl.handler)
        .and_then(|handler| handler.operation_handler(verb))
        .expect("the dialect serves the operation")
}

/// A same-dialect chat relay whose usage tap keeps at most `translate_cap` bytes.
fn chat_relay(dialect: &str, far_is_stream: bool, translate_cap: usize) -> Relay {
    Relay::new_for_operation(
        RelayCtx {
            ingress: dialect,
            egress: dialect,
            far_is_stream,
            json_array: false,
            client_include_usage: true,
            request: None,
            handler: handler(dialect, OpVerb::CHAT),
            meter: true,
            translate_cap,
            reported_model: "",
        },
        OpVerb::CHAT,
    )
}

/// What `stream` answers when fed `frames` one by one.
pub(crate) fn feed_all(stream: &mut StreamTranslate, frames: &[&str]) -> String {
    let mut out = Vec::new();
    for frame in frames {
        out.extend(stream.feed(HOST, frame.as_bytes()));
    }
    String::from_utf8(out).expect("the caller's stream is UTF-8")
}

/// What `stream` answers when its far end closes.
pub(crate) fn finish(stream: &mut StreamTranslate) -> String {
    String::from_utf8(stream.finish(HOST)).expect("the caller's stream is UTF-8")
}

// ------------------------------------------------------------------------------------------------
// 042: prompt-cache markers inside a tool result.
// ------------------------------------------------------------------------------------------------

/// A text block carrying a cache marker.
fn marked_text(text: &str) -> IrBlock {
    IrBlock::Text {
        text: text.to_owned(),
        cache_control: Some(CacheControl {
            kind: CacheKind::Ephemeral,
            ttl: None,
        }),
        citations: Vec::new(),
        refusal: false,
    }
}

/// A request with one marker on its system prompt and one inside a tool result.
fn nested_marker_request() -> IrRequest {
    IrRequest {
        system: vec![marked_text("system")],
        messages: vec![IrMessage {
            role: IrRole::User,
            content: vec![IrBlock::ToolResult {
                tool_use_id: String::from("toolu_1"),
                content: vec![marked_text("nested")],
                is_error: false,
                cache_control: None,
            }],
        }],
        ..Default::default()
    }
}

/// The preparation of an attempt from an Anthropic caller.
fn cache_prep(prompt_caching_allowed: bool, cache_control_cap: Option<usize>) -> EgressPrep {
    EgressPrep {
        ingress_protocol: "anthropic",
        ingress_audio_translation: false,
        egress_requires_max_tokens: false,
        lane_default_max_tokens: None,
        global_default_max_tokens: 4096,
        reasoning_allowed: false,
        reasoning_budgets: crate::codec::ir::REASONING_BUDGET_DEFAULTS,
        prompt_caching_allowed,
        cache_control_cap,
        thought_signature_fill: false,
        lane_caps: LaneCaps::NONE,
        egress_shape: Default::default(),
    }
}

/// How many text blocks of `blocks` carry a marker, tool results included.
fn markers(blocks: &[IrBlock]) -> usize {
    blocks
        .iter()
        .map(|block| match block {
            IrBlock::Text { cache_control, .. } => usize::from(cache_control.is_some()),
            IrBlock::ToolResult { content, .. } => markers(content),
            _ => 0,
        })
        .sum()
}

/// Every marker `ir` still carries.
fn request_markers(ir: &IrRequest) -> usize {
    markers(&ir.system)
        + ir.messages
            .iter()
            .map(|message| markers(&message.content))
            .sum::<usize>()
}

/// 042: a lane that takes no cache marker is sent none, not even one inside a tool result.
#[test]
fn a_lane_without_prompt_caching_gets_no_nested_marker() {
    let mut ir = nested_marker_request();
    assert_eq!(request_markers(&ir), 2, "the request starts with both");
    chat_prepare_for_egress(&mut ir, &cache_prep(false, None));
    assert_eq!(request_markers(&ir), 0);
}

/// 042: a marker inside a tool result counts against the vendor's cap.
#[test]
fn a_nested_marker_counts_against_the_breakpoint_cap() {
    let mut ir = nested_marker_request();
    chat_prepare_for_egress(&mut ir, &cache_prep(true, Some(1)));
    assert_eq!(markers(&ir.system), 1, "the first marker is kept");
    assert_eq!(request_markers(&ir), 1, "the one past the cap is not");
}

// ------------------------------------------------------------------------------------------------
// 043: an SSE `data` line with no colon.
// ------------------------------------------------------------------------------------------------

/// 043: a field line with no colon is that field with an empty value.
#[test]
fn a_data_line_without_a_colon_is_an_empty_data_line() {
    let (event, data) = parse_sse_frame(b"data: a\ndata\ndata: b\n\n").expect("a data frame");
    assert_eq!((event, &*data), ("", "a\n\nb"));

    let (event, data) = parse_sse_frame(b"data\n\n").expect("an empty data frame");
    assert_eq!((event, &*data), ("", ""));
}

// ------------------------------------------------------------------------------------------------
// 048, 049: multipart forms.
// ------------------------------------------------------------------------------------------------

/// A complete form of `count` one-byte fields named `f0`, `f1` and on.
pub(crate) fn form_of(count: usize) -> Vec<u8> {
    let mut body = (0..count)
        .map(|n| format!("--B\r\nContent-Disposition: form-data; name=\"f{n}\"\r\n\r\nv\r\n"))
        .collect::<Vec<_>>()
        .concat();
    body.push_str("--B--\r\n");
    body.into_bytes()
}

/// 048: a form with more fields than the reader visits is refused, never read in part.
#[test]
fn a_form_past_the_field_bound_is_refused() {
    let body = form_of(65);
    assert!(!visit_transcription_fields(FORM, &body, |_, _, _| {}));
    assert_eq!(multipart_field(FORM, &body, "f0"), None);
}

/// 049: a model written into an empty field keeps the line break its delimiter needs.
#[test]
fn a_model_written_into_an_empty_field_still_parses() {
    let body = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n--B--\r\n";
    assert_eq!(
        multipart_model(FORM, body).as_deref().unwrap_or_default(),
        "",
        "the field arrives empty"
    );
    let mut rewritten = Vec::new();
    rewrite_model(FORM, body, "m", &mut rewritten).expect("the form admits the rewrite");
    assert_eq!(
        multipart_model(FORM, &rewritten).as_deref(),
        Some("m"),
        "{}",
        String::from_utf8_lossy(&rewritten)
    );
}

// ------------------------------------------------------------------------------------------------
// 050, 051: request projections and prompt-cache controls.
// ------------------------------------------------------------------------------------------------

/// 050: a Responses input item whose `content` is null still shows a hook its own text.
#[test]
fn a_null_content_does_not_hide_an_input_items_text() {
    let body = serde_json::json!({
        "input": [{"type": "output_text", "text": "HIDDEN", "content": null}]
    });
    let view = raw_view(&body, "responses");
    assert_eq!(view.text_chars, 6);
    assert_eq!(
        view.turns,
        [(String::from("assistant"), String::from("HIDDEN"))]
    );
}

/// 051: a null `prompt_cache_retention` is the member left out.
#[test]
fn a_null_cache_retention_is_accepted() {
    let null = r#"{"prompt_cache_retention":null}"#;
    let unknown = r#"{"prompt_cache_retention":"forever"}"#;
    for dialect in ["openai", "responses"] {
        let check = |body: &str| {
            validate_request_bytes(
                dialect,
                dialect,
                LaneCaps::NONE,
                Some(doc(body)),
                body.as_bytes(),
            )
        };
        assert!(check(unknown).is_err(), "{dialect}: an unknown retention");
        assert_eq!(check(null), Ok(()), "{dialect}");
    }
}

// ------------------------------------------------------------------------------------------------
// 054: a relayed stream cut inside a frame.
// ------------------------------------------------------------------------------------------------

/// 054: the caller already holds part of a frame, so the error event starts on a fresh frame.
#[test]
fn a_cut_inside_an_sse_frame_ends_that_frame_first() {
    let mut relay = chat_relay("anthropic", true, 1 << 20);
    let _ = relay.feed(
        HOST,
        b"event: content_block_delta\ndata: {\"type\":\"content_bl",
    );
    let bytes = relay
        .cut(HOST, true)
        .bytes
        .expect("an SSE caller is told in band");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.starts_with("\n\nevent: error\n"), "{text:?}");
}

/// 054: nothing written inside a binary frame can be read as a frame, so nothing is written.
#[test]
fn a_cut_inside_a_binary_frame_writes_no_exception_frame() {
    let frame = encode_frame("contentBlockDelta", br#"{"delta":{"text":"partial"}}"#);
    let mut relay = chat_relay("bedrock", true, 1 << 20);
    let _ = relay.feed(HOST, &frame[..frame.len() - 8]);
    assert_eq!(relay.cut(HOST, true).bytes, None);
}

// ------------------------------------------------------------------------------------------------
// 056, 057: usage tables.
// ------------------------------------------------------------------------------------------------

/// 056: a list of unreadable counts is one refusal, not one per entry.
#[test]
fn a_list_of_unreadable_counts_is_refused_once() {
    const TABLE: &[UsageCount] = &[(
        CountSlot::CacheWrite5m,
        CountRead::ListSum {
            list: &["details"],
            key: "ttl",
            value: "5m",
            count: "n",
        },
    )];
    let entries = [r#"{"ttl":"5m","n":"bad"}"#; 100].join(",");
    let body = format!(r#"{{"details":[{entries}]}}"#);
    let usage = read_usage("test", Some(doc(&body)), TABLE).expect("a refused count is recorded");
    assert_eq!(usage.detail.refused_counts.len(), 1);
    assert_eq!(usage.detail.cache_creation_5m_input_tokens, None);
}

/// 057: fractional counts that add up to the stated total leave nothing to note.
#[test]
fn fractional_counts_that_add_up_reconcile() {
    const TABLE: &[UsageCount] = &[
        (CountSlot::Input, CountRead::Zero(&["in"])),
        (CountSlot::Output, CountRead::Zero(&["out"])),
    ];
    let mut usage = read_usage("test", Some(doc(r#"{"in":27.5,"out":0.5}"#)), TABLE)
        .expect("both counts are readable");
    let note = stated_total_note("test", "test_total", Some(doc("28")), &mut usage);
    assert!(note.is_none(), "27.5 + 0.5 is the stated 28");
}

// ------------------------------------------------------------------------------------------------
// 060: the thread's staging buffer.
// ------------------------------------------------------------------------------------------------

/// 060: a thread's first body is written with no regrowth, so no unwiped copy is left behind.
#[test]
fn a_fresh_threads_stage_does_not_move_as_it_fills() {
    std::thread::spawn(|| {
        with_stage(|out| {
            assert!(out.capacity() >= SCRATCH_KEEP_BYTES, "{}", out.capacity());
            out.resize(1024, b'x');
            let first = out.as_ptr();
            out.resize(40 * 1024, b'x');
            assert_eq!(out.as_ptr(), first, "the stage moved");
        });
        assert!(stage_capacity() <= SCRATCH_KEEP_BYTES);
    })
    .join()
    .expect("the stage is reserved up front");
}

// ------------------------------------------------------------------------------------------------
// 140: leaf operations read their documents where they lie.
// ------------------------------------------------------------------------------------------------

/// 140: an embeddings answer is read with no bridge tree and written as a final body.
#[test]
fn an_embeddings_answer_crosses_without_a_tree() {
    let body = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.25]}],"model":"m","usage":{"prompt_tokens":5,"total_tokens":5}}"#;
    let cell = TreeCell::new();
    let answer = AnswerDoc::read(body, &cell).expect("one JSON document");
    let read = handler("openai", OpVerb::EMBEDDINGS)
        .read_response_doc(HOST, answer)
        .expect("the answer reads");
    assert!(cell.get().is_none(), "the read built a tree");
    let written = read.write_ingress_response(HOST, "openai", true);
    assert!(
        matches!(written, TranslatedResponse::Body(_)),
        "{written:?}"
    );
}

/// 140: an embeddings request is read with no bridge tree.
#[test]
fn an_embeddings_request_is_read_without_a_tree() {
    let buf = DocBuf::new(br#"{"model":"m","input":"hi"}"#.to_vec());
    let request = buf.doc().expect("one JSON document");
    dom_count::reset();
    let read = handler("openai", OpVerb::EMBEDDINGS).read_request_doc(request);
    assert!(read.is_ok());
    assert_eq!(dom_count::builds(), 0);
}

// ------------------------------------------------------------------------------------------------
// 142: a tool call with empty arguments.
// ------------------------------------------------------------------------------------------------

/// The `input` an Anthropic far end is sent for a `dialect` caller's call with `arguments`.
fn tool_input(dialect: &str, arguments: &str) -> serde_json::Value {
    let body = serde_json::json!({
        "model": "m",
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "calling", "tool_calls": [{
                "id": "call_1", "type": "function",
                "function": {"name": "lookup", "arguments": arguments}
            }]},
            {"role": "tool", "tool_call_id": "call_1", "content": "done"}
        ]
    });
    let caller = protocol_for(dialect).expect("a chat dialect");
    let ir = caller
        .reader()
        .read_request_body(body.to_string().as_bytes())
        .expect("the request reads");
    let far = protocol_for("anthropic").expect("a chat dialect");
    let written = far.writer().write_request(HOST, &ir);
    written["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_use")
        .map(|block| block["input"].clone())
        .expect("the call is written")
}

/// 142: a call that takes no arguments is the empty object, however its caller spells it.
#[test]
fn empty_tool_arguments_are_an_empty_object() {
    for dialect in ["openai", "cohere"] {
        for arguments in ["{}", ""] {
            assert_eq!(
                tool_input(dialect, arguments),
                serde_json::json!({}),
                "{dialect} {arguments:?}"
            );
        }
    }
}

/// 142: a streamed call that names no arguments hands an Anthropic caller the empty object.
#[test]
fn a_streamed_call_without_arguments_streams_an_empty_object() {
    let mut stream = StreamTranslate::new("anthropic", "openai").expect("a crossing");
    let mut out = feed_all(
        &mut stream,
        &[
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"\"}}]}}]}\n\n",
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        ],
    );
    out.push_str(&finish(&mut stream));
    let input = out.find(r#""partial_json":"{}""#);
    let stop = out.find("event: content_block_stop");
    assert!(input.is_some(), "{out}");
    assert!(input < stop, "the input precedes the block's end: {out}");
}

// ------------------------------------------------------------------------------------------------
// 150: a stream that ends before its far end finished it.
// ------------------------------------------------------------------------------------------------

/// 150: a Gemini or Cohere stream that stops short is an error to an OpenAI caller, never a
/// completed answer.
#[test]
fn a_stream_cut_before_its_terminal_is_not_completed() {
    let gemini = [
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"partial\"}]}}]}\n\n",
    ];
    let cohere = [
        "data: {\"type\":\"message-start\",\"id\":\"run-1\"}\n\n",
        "data: {\"type\":\"content-start\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
        "data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"partial\"}}}}\n\n",
    ];
    for (egress, frames) in [("gemini", gemini.as_slice()), ("cohere", cohere.as_slice())] {
        let mut stream = StreamTranslate::new("openai", egress).expect("a crossing");
        let said = feed_all(&mut stream, frames);
        assert!(said.contains("partial"), "{egress}: {said}");
        let tail = finish(&mut stream);
        assert!(stream.aborted(), "{egress}: {tail}");
        let error = tail.find("\"error\"");
        assert!(error.is_some(), "{egress}: {tail}");
        assert!(
            tail.find("[DONE]").is_none_or(|done| error < Some(done)),
            "{egress}: {tail}"
        );
    }
}

// ------------------------------------------------------------------------------------------------
// 151: the usage tap that decodes no answer.
// ------------------------------------------------------------------------------------------------

/// One completed answer per chat dialect.
const ANSWERS: [(&str, &str); 6] = [
    (
        "anthropic",
        r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}"#,
    ),
    (
        "openai",
        r#"{"id":"c","object":"chat.completion","created":1,"model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#,
    ),
    (
        "gemini",
        r#"{"candidates":[{"content":{"parts":[{"text":"ok"}],"role":"model"},"finishReason":"STOP"}],"modelVersion":"m","usageMetadata":{"candidatesTokenCount":1,"promptTokenCount":3,"totalTokenCount":4}}"#,
    ),
    (
        "bedrock",
        r#"{"metrics":{"latencyMs":1},"output":{"message":{"content":[{"text":"ok"}],"role":"assistant"}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4}}"#,
    ),
    (
        "responses",
        r#"{"id":"resp_1","object":"response","created_at":0,"status":"completed","model":"m","output":[{"type":"message","id":"msg_1","status":"completed","role":"assistant","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}"#,
    ),
    (
        "cohere",
        r#"{"id":"c_1","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]},"usage":{"billed_units":{"input_tokens":3,"output_tokens":1},"tokens":{"input_tokens":3,"output_tokens":1}}}"#,
    ),
];

/// 151: every chat dialect's usage is tapped without decoding its answer, to the same reading.
#[test]
fn every_dialects_usage_is_tapped_without_decoding_the_answer() {
    for (dialect, body) in ANSWERS {
        let decoded = inspect_response_usage(HOST, dialect, body.as_bytes(), |_| {});
        let billed = decoded.1.as_ref().ok().and_then(Option::as_ref);
        assert_eq!(
            billed.map(|usage| (usage.input, usage.output)),
            Some((3, 1)),
            "{dialect}"
        );
        assert_eq!(
            inspect_response_usage_fast(dialect, body.as_bytes(), None),
            Some(decoded),
            "{dialect}"
        );
    }
}

// ------------------------------------------------------------------------------------------------
// 165: a sentinel whose blank line never came.
// ------------------------------------------------------------------------------------------------

/// The content, finish and usage of one OpenAI answer.
pub(crate) const CHAT_ANSWER: [&str; 3] = [
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n",
];

/// 165: a far end that closes right after its `[DONE]` line finished its answer.
#[test]
fn a_sentinel_without_its_blank_line_ends_the_stream() {
    let mut stream = StreamTranslate::new("anthropic", "openai").expect("a crossing");
    let mut out = feed_all(&mut stream, &CHAT_ANSWER);
    out.push_str(&feed_all(&mut stream, &["data: [DONE]\n"]));
    out.push_str(&finish(&mut stream));
    assert_eq!(stream.terminal_error(), None, "{out}");
    assert!(out.contains("event: message_stop"), "{out}");
    assert!(!out.contains("event: error"), "{out}");
}

// ------------------------------------------------------------------------------------------------
// 167: AWS event-stream frames.
// ------------------------------------------------------------------------------------------------

/// 167: a frame whose prelude or message checksum does not match is never delivered.
#[test]
fn a_corrupt_event_stream_frame_is_refused() {
    let sound = encode_frame("messageStop", b"{}");
    let payload_end = sound.len() - 5;
    for (part, at) in [("prelude checksum", 8), ("payload", payload_end)] {
        let mut wire = sound.clone();
        wire[at] ^= 1;
        let (frames, status, _) = drain_frames_checked(&mut wire, None);
        assert!(frames.is_empty(), "{part}: {frames:?}");
        assert_ne!(status, DrainStatus::Ok, "{part}");
    }
}

// ------------------------------------------------------------------------------------------------
// 182, 191: a repeated member is read as its last value.
// ------------------------------------------------------------------------------------------------

/// 182: an answer naming its usage twice bills the last report, past the tap's cap as under it.
#[test]
fn a_repeated_usage_bills_its_last_report_past_the_cap() {
    let body = format!(
        r#"{{"id":"c","model":"m","usage":{{"prompt_tokens":1,"completion_tokens":1}},"choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":9,"completion_tokens":9}}}}"#,
        "x".repeat(512)
    );
    for cap in [1 << 20, 128] {
        for step in [7, body.len()] {
            let mut relay = chat_relay("openai", false, cap);
            for piece in body.as_bytes().chunks(step) {
                let _ = relay.feed(HOST, piece);
            }
            let usage = relay.end(HOST).usage;
            assert_eq!(
                usage.map(|usage| (usage.input, usage.output)),
                Some((9, 9)),
                "cap {cap}, pieces of {step}"
            );
        }
    }
}

/// The stop reason the relay's scanner reads from `body` for `dialect`.
pub(crate) fn scanned_stop(dialect: &str, body: &str) -> Option<IrStopReason> {
    let protocol = protocol_for(dialect).expect("a chat dialect");
    raw_stop_reason(protocol.reader(), body.as_bytes())
}

/// 191: a repeated stop reason is read as its last value, as the whole-answer reader reads it.
#[test]
fn a_repeated_stop_reason_is_its_last_value() {
    for (dialect, repeated, single) in [
        (
            "gemini",
            r#"{"candidates":[{"finishReason":"STOP","finishReason":"MALFORMED_FUNCTION_CALL"}]}"#,
            r#"{"candidates":[{"finishReason":"MALFORMED_FUNCTION_CALL"}]}"#,
        ),
        (
            "cohere",
            r#"{"finish_reason":"COMPLETE","finish_reason":"ERROR"}"#,
            r#"{"finish_reason":"ERROR"}"#,
        ),
    ] {
        let last = scanned_stop(dialect, single);
        assert!(last.is_some(), "{dialect}");
        assert_eq!(scanned_stop(dialect, repeated), last, "{dialect}");
    }
}

// ------------------------------------------------------------------------------------------------
// 190: a stream that opens with a byte order mark.
// ------------------------------------------------------------------------------------------------

/// 190: the first frame of a translated stream is read past its byte order mark.
#[test]
fn a_leading_byte_order_mark_does_not_hide_the_first_frame() {
    let mut stream = StreamTranslate::new("anthropic", "openai").expect("a crossing");
    let out = feed_all(
        &mut stream,
        &["\u{feff}data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n"],
    );
    assert!(out.contains("text_delta") && out.contains("hi"), "{out}");
}

/// 190: a relayed stream's first frame is billed past its byte order mark, its bytes unchanged.
#[test]
fn a_relayed_byte_order_mark_is_kept_and_its_frame_billed() {
    let frame = "\u{feff}data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n";
    let mut stream = StreamTranslate::new_same_proto("openai").expect("a dialect");
    stream.set_client_include_usage(true);
    assert_eq!(feed_all(&mut stream, &[frame]), frame);
    let usage = stream.usage().expect("the first frame reports usage");
    assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
}
