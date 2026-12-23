//! SR5: a same-dialect passthrough builds no JSON tree (DOM) of the caller's body. The arrival
//! validates the body with one span scan (the same refusal set as the DOM read), reads the model and
//! the stream intent where they lie, and the attempt relays the caller's bytes with byte-level
//! splices only. A chat crossing (openai caller, anthropic far end) builds none either: the attempt
//! and the reply's request echo read the raw bytes. The passthrough cases also pin the wire: the
//! bytes the far end is sent and the bytes the caller is answered with.

use crate::common::tree::{self, json};
use crate::exchange::arrive::dom_count;
use crate::exchange::attempt::{build, intent_of};
use crate::exchange::reply::{At, Reply, ReplyCtx};
use crate::exchange::shaping::Shaping;

/// Host inputs: deterministic entropy and no clock.
struct FixedHost;

impl crate::codec::cells::CodecHost for FixedHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }

    fn wall_clock_now(&self) -> Option<u64> {
        None
    }
}

const HOST: &dyn crate::codec::cells::CodecHost = &FixedHost;

const AT: At = At {
    now_s: 1_752_000_000,
    elapsed_ms: Some(1),
};

/// One openai and one anthropic far end, each under its own pool.
fn shaping() -> Shaping {
    Shaping::from_settings(&tree::shared(&json!({
        "providers": {
            "oai": { "protocol": "openai", "base_url": "https://openai.invalid" },
            "ant": { "protocol": "anthropic", "base_url": "https://anthropic.invalid" }
        },
        "models": {
            "gpt-4o": { "provider": "oai" },
            "claude": { "provider": "ant", "default_max_tokens": 64 }
        },
        "pools": { "p": { "members": ["gpt-4o"] }, "q": { "members": ["claude"] } }
    })))
    .expect("a well-formed generation reads")
}

/// What one served forward put on the wire.
struct Wire {
    /// The far end's request body.
    sent: Vec<u8>,
    /// The caller's answer body, every piece in order.
    answered: Vec<u8>,
    /// The caller's answer status.
    status: u16,
    /// The uncached input tokens the answer's last piece bills.
    tokens_in: u64,
    /// The output tokens the answer's last piece bills.
    tokens_out: u64,
    /// The usage tap's fault, on the last piece.
    tap_fault: Option<crate::codec::cells::UsageTapFault>,
    /// The unread mark, on the last piece.
    unread: Option<crate::exchange::reply::Unread>,
}

/// ONE served forward as the door runs it: arrive, write the attempt for `member` of `pool`, relay
/// the far end's `far` answer (content type `far_ct`) back, in pieces of `piece` bytes.
fn forward(
    path: &str,
    body: &[u8],
    pool: &str,
    member: &str,
    far_ct: &[u8],
    far: &[u8],
    piece: usize,
) -> Wire {
    let shaping = shaping();
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let arrived = crate::exchange::arrive::arrive("POST", path, caller, body, &shaping)
        .expect("the caller's request arrives");
    let attempt = build(HOST, &arrived, caller, &shaping, pool, member).expect("the attempt");
    let lane = shaping.lane(member).expect("the member's lane");
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane,
        intent: intent_of(&arrived),
        caller_owned: false,
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
    };
    let head: &[(&[u8], &[u8])] = &[(b"content-type", far_ct)];
    let mut reply = Reply::new(HOST, &ctx, 200, head);
    let mut answered = Vec::new();
    let mut status = 0;
    let (mut tokens_in, mut tokens_out, mut tap_fault, mut unread) = (0, 0, None, None);
    let pieces: Vec<&[u8]> = far.chunks(piece.max(1)).collect();
    for (i, bytes) in pieces.iter().enumerate() {
        let last = i + 1 == pieces.len();
        let p = reply.feed(HOST, &ctx, bytes, last, AT);
        if let Some(h) = p.head.as_ref() {
            status = h.status;
        }
        answered.extend_from_slice(&p.bytes);
        assert_eq!(p.done, last, "the answer ends on its last piece");
        if last {
            (tokens_in, tokens_out) = (p.units.tokens_in, p.units.tokens_out);
            (tap_fault, unread) = (p.tap_fault, p.unread);
        }
    }
    Wire {
        sent: attempt.body.to_vec(),
        answered,
        status,
        tokens_in,
        tokens_out,
        tap_fault,
        unread,
    }
}

const OPENAI_ANSWER: &[u8] = br#"{"id":"chatcmpl-sr5","object":"chat.completion","created":0,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#;

const OPENAI_STREAM: &[u8] = b"data: {\"id\":\"chatcmpl-sr5\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"chatcmpl-sr5\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: {\"id\":\"chatcmpl-sr5\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}\n\ndata: [DONE]\n\n";

const ANTHROPIC_ANSWER: &[u8] = br#"{"id":"msg_sr5","type":"message","role":"assistant","model":"claude","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}"#;

/// The same-dialect passthroughs SR5 covers, each with its wire: openai chat buffered, openai chat
/// streamed (the caller already opted into usage, so nothing is injected), anthropic messages
/// buffered. The far end is sent the caller's bytes with only the routed model spliced in place.
#[test]
fn a_same_dialect_passthrough_builds_no_request_dom() {
    let openai = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    let openai_sent =
        br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    let streamed = br#"{"model":"p","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#;
    let streamed_sent = br#"{"model":"gpt-4o","stream":true,"stream_options":{"include_usage":true},"messages":[{"role":"user","content":"hi"}]}"#;
    let anthropic = br#"{"model":"q","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    let anthropic_sent =
        br#"{"model":"claude","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
    // name, path, body, the bytes sent, pool, member, the far end's content type, its answer.
    type Case<'a> = (
        &'a str,
        &'a str,
        &'a [u8],
        &'a [u8],
        &'a str,
        &'a str,
        &'a [u8],
        &'a [u8],
    );
    let cases: [Case<'_>; 3] = [
        (
            "openai buffered",
            "/v1/chat/completions",
            openai,
            openai_sent,
            "p",
            "gpt-4o",
            b"application/json",
            OPENAI_ANSWER,
        ),
        (
            "openai streamed",
            "/v1/chat/completions",
            streamed,
            streamed_sent,
            "p",
            "gpt-4o",
            b"text/event-stream",
            OPENAI_STREAM,
        ),
        (
            "anthropic buffered",
            "/v1/messages",
            anthropic,
            anthropic_sent,
            "q",
            "claude",
            b"application/json",
            ANTHROPIC_ANSWER,
        ),
    ];
    for (name, path, body, sent, pool, member, far_ct, far) in cases {
        dom_count::reset();
        let wire = forward(path, body, pool, member, far_ct, far, 64);
        assert_eq!(
            dom_count::builds(),
            0,
            "{name}: a same-dialect passthrough built a DOM of the caller's body"
        );
        assert_eq!(wire.status, 200, "{name}: the answer status");
        assert_eq!(
            String::from_utf8_lossy(&wire.sent),
            String::from_utf8_lossy(sent),
            "{name}: the far end is sent the caller's bytes, the model spliced in place"
        );
        assert_eq!(
            String::from_utf8_lossy(&wire.answered),
            String::from_utf8_lossy(far),
            "{name}: the caller is answered with the far end's bytes"
        );
    }
}

/// A crossing attempt (openai caller, anthropic far end) reads both the caller's body and the
/// reply's request echo over the raw bytes, building no request tree for the whole forward.
#[test]
fn a_crossing_forward_builds_no_request_dom() {
    let body = br#"{"model":"q","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    dom_count::reset();
    let wire = forward(
        "/v1/chat/completions",
        body,
        "q",
        "claude",
        b"application/json",
        ANTHROPIC_ANSWER,
        4096,
    );
    assert_eq!(wire.status, 200, "the crossing answer status");
    assert_eq!(
        dom_count::builds(),
        0,
        "a crossing forward builds no request tree"
    );
}

const GEMINI_ANSWER: &[u8] = br#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1,"totalTokenCount":4},"modelVersion":"gemini-2.0-flash"}"#;

/// SR5 ASK-1: the usage read at the END of a buffered same-dialect chat answer builds no tree of the
/// answer and no copy of it: the dialect's reader reads the relayed bytes where they lie, once. The
/// answer still bills what it reported and relays byte for byte.
#[test]
fn a_buffered_same_dialect_answer_usage_read_builds_no_answer_dom() {
    use crate::codec::chat_handle::{answer_dom_count, inspect_response_usage};
    let openai = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    answer_dom_count::reset();
    let wire = forward(
        "/v1/chat/completions",
        openai,
        "p",
        "gpt-4o",
        b"application/json",
        OPENAI_ANSWER,
        64,
    );
    assert_eq!(
        answer_dom_count::builds(),
        0,
        "openai buffered: the END usage read built a DOM (and a copy) of the answer"
    );
    assert_eq!(wire.status, 200, "openai buffered: the answer status");
    assert_eq!(
        String::from_utf8_lossy(&wire.answered),
        String::from_utf8_lossy(OPENAI_ANSWER),
        "openai buffered: the caller is answered with the far end's bytes"
    );
    assert_eq!(
        (wire.tokens_in, wire.tokens_out, wire.tap_fault, wire.unread),
        (3, 1, None, None),
        "openai buffered: the answer bills what it reported, with no fault and no unread mark"
    );

    // The tap itself, on each dialect whose reader reads the answer in place.
    for (dialect, answer) in [
        (crate::codec::registry::PROTO_OPENAI, OPENAI_ANSWER),
        (crate::codec::registry::PROTO_GEMINI, GEMINI_ANSWER),
    ] {
        answer_dom_count::reset();
        let (failed, tapped, refused) = inspect_response_usage(HOST, dialect, answer, |_| {});
        assert_eq!(
            answer_dom_count::builds(),
            0,
            "{dialect}: the usage tap built a DOM of the answer"
        );
        assert!(!failed && !refused, "{dialect}: the answer reads");
        let usage = tapped
            .expect("the tap reads the answer")
            .expect("the answer reports usage");
        assert_eq!(
            (usage.input, usage.output),
            (3, 1),
            "{dialect}: the tap reads what the answer reported"
        );
    }
}

const RESPONSES_ANSWER: &[u8] = br#"{"id":"resp_sr5","object":"response","created_at":0,"status":"completed","model":"gpt-4o","output":[{"type":"message","id":"msg_sr5","status":"completed","role":"assistant","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":3,"output_tokens":1,"total_tokens":4}}"#;

const BEDROCK_ANSWER: &[u8] = br#"{"output":{"message":{"role":"assistant","content":[{"text":"ok"}]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1,"totalTokens":4},"metrics":{"latencyMs":1}}"#;

const COHERE_ANSWER: &[u8] = br#"{"id":"c_sr5","finish_reason":"COMPLETE","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]},"usage":{"billed_units":{"input_tokens":3,"output_tokens":1},"tokens":{"input_tokens":3,"output_tokens":1}}}"#;

/// SR5 ASK-1, every chat dialect: the END usage read of a buffered same-dialect answer builds no
/// whole-answer tree of the shared kind and no copy of the answer, on each of the six chat
/// dialects, and bills what the answer reported with no fault.
#[test]
fn every_chat_dialect_reads_its_buffered_answer_with_no_answer_dom() {
    use crate::codec::chat_handle::{answer_dom_count, inspect_response_usage};
    use crate::codec::registry::{
        PROTO_ANTHROPIC, PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES,
    };
    for (dialect, answer) in [
        (PROTO_ANTHROPIC, ANTHROPIC_ANSWER),
        (PROTO_RESPONSES, RESPONSES_ANSWER),
        (PROTO_BEDROCK, BEDROCK_ANSWER),
        (PROTO_COHERE, COHERE_ANSWER),
        (PROTO_OPENAI, OPENAI_ANSWER),
        (PROTO_GEMINI, GEMINI_ANSWER),
    ] {
        answer_dom_count::reset();
        let (failed, tapped, refused) = inspect_response_usage(HOST, dialect, answer, |_| {});
        assert_eq!(
            answer_dom_count::builds(),
            0,
            "{dialect}: the END usage read built a DOM (and a copy) of the answer"
        );
        assert!(!failed && !refused, "{dialect}: the answer reads");
        let usage = tapped
            .expect("the tap reads the answer")
            .expect("the answer reports usage");
        assert_eq!(
            (usage.input, usage.output),
            (3, 1),
            "{dialect}: the tap reads what the answer reported"
        );
    }
}

/// Edge documents for the validator: each is accepted by the span scan exactly when the tree read
/// accepts it (the fuzz partner's corpus seeds; the differential fuzz covers the rest).
const EDGES: &[&[u8]] = &[
    b"",
    b" ",
    b"{}",
    b" {} ",
    b"[]",
    b"[ ]",
    b"{ }",
    b"null",
    b"true",
    b"false",
    b"nul",
    b"truex",
    b"0",
    b"-0",
    b"01",
    b"-",
    b"1.",
    b".5",
    b"1e",
    b"1e+",
    b"1E-7",
    b"1.5e+400",
    b"123456789012345678901234567890",
    b"+1",
    b"NaN",
    b"[1,]",
    b"{\"a\":1,}",
    b"{\"a\" 1}",
    b"{a:1}",
    b"{\"a\":1}{",
    b"{\"a\":1} x",
    b"\"\\u0041\"",
    b"\"\\uD83D\\uDE00\"",
    b"\"\\uD83D\"",
    b"\"\\uDE00\"",
    b"\"\\uD83Dx\"",
    b"\"\\uD83D\\n\"",
    b"\"\\uD83D\\uD83D\"",
    b"\"\\u00zz\"",
    b"\"\\x\"",
    b"\"\\/\"",
    b"\"tab\there\"",
    b"\"\x7f\"",
    b"\"\xc3\xa9\"",
    b"\"\xc3\"",
    b"\"\xed\xa0\x80\"",
    b"\xef\xbb\xbf{}",
    b"{\"model\":\"p\",\"model\":\"q\"}",
    b"{\"mod\\u0065l\":\"p\"}",
    b"[[[[[[[[[[]]]]]]]]]]",
    b"\x0c{}",
    b"{}\x00",
];

/// `n` nested arrays.
fn nested(n: usize) -> Vec<u8> {
    let mut out = vec![b'['; n];
    out.extend(std::iter::repeat_n(b']', n));
    out
}

#[test]
fn the_scan_accepts_exactly_what_the_tree_read_accepts() {
    let deep: Vec<Vec<u8>> = [1, 127, 128, 129, 400].into_iter().map(nested).collect();
    for doc in EDGES.iter().copied().chain(deep.iter().map(Vec::as_slice)) {
        assert_eq!(
            crate::exchange::arrive::scan::valid(doc),
            crate::codec::json::legacy::parse::<serde_json::Value>(doc).is_ok(),
            "the scan and the tree read disagree on {:?}",
            String::from_utf8_lossy(doc)
        );
    }
}

/// The door's refusal or acceptance is the same on both reads, byte for byte, for every edge body
/// on a chat route.
#[test]
fn the_scan_door_refuses_what_the_dom_door_refuses() {
    use crate::exchange::arrive::arrive_with;
    let fields: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let bodies: Vec<&[u8]> = EDGES
        .iter()
        .copied()
        .chain([
            br#"{"model":1}"#.as_slice(),
            br#"{"model":""}"#,
            br#"{"messages":[]}"#,
            br#"{"model":"p","stream":true,"stream":false}"#,
            br#"{"model":"p","stream_options":{"include_usage":true},"stream":true}"#,
            br#"{"model":"p\u0021","str\u0065am":true}"#,
        ])
        .collect();
    for path in ["/v1/chat/completions", "/v1/messages", "/v1/responses"] {
        for body in &bodies {
            let scan = arrive_with(false, "POST", path, fields, body, &());
            let dom = arrive_with(true, "POST", path, fields, body, &());
            let shown = String::from_utf8_lossy(body);
            match (scan, dom) {
                (Err(s), Err(d)) => assert_eq!(s, d, "{path} {shown}: the refusals differ"),
                (Ok(s), Ok(d)) => {
                    assert_eq!(
                        (s.dialect, s.operation, &s.model, s.is_json(), &s.body),
                        (d.dialect, d.operation, &d.model, d.is_json(), &d.body),
                        "{path} {shown}: the arrivals differ"
                    );
                    assert_eq!(
                        intent_of(&s),
                        intent_of(&d),
                        "{path} {shown}: the stream intents differ"
                    );
                }
                (s, d) => panic!("{path} {shown}: scan {s:?} but dom {d:?}"),
            }
        }
    }
}

/// A fixed-seed xorshift: the same mutations on every run.
struct Xorshift(u64);

impl Xorshift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// One byte-level mutation of `doc`: flip, replace with a JSON-significant byte, insert, delete,
/// truncate or duplicate a span.
fn mutate(rng: &mut Xorshift, doc: &[u8]) -> Vec<u8> {
    const SIGNIFICANT: &[u8] = b"{}[]\",:\\ue+-.0123456789 \t\n\x00\xc3\xed\xff";
    let mut out = doc.to_vec();
    let at = if out.is_empty() {
        0
    } else {
        rng.below(out.len())
    };
    match rng.below(6) {
        0 if !out.is_empty() => out[at] ^= 1 << rng.below(8),
        1 if !out.is_empty() => out[at] = SIGNIFICANT[rng.below(SIGNIFICANT.len())],
        2 => out.insert(at, SIGNIFICANT[rng.below(SIGNIFICANT.len())]),
        3 if !out.is_empty() => {
            out.remove(at);
        }
        4 => out.truncate(at),
        _ if !out.is_empty() => {
            let end = (at + 1 + rng.below(8)).min(out.len());
            let span = out[at..end].to_vec();
            out.splice(at..at, span);
        }
        _ => {}
    }
    out
}

/// The deterministic floor under the differential fuzz targets (`fuzz/`): a bounded, seeded
/// byte-mutation walk over the edge documents, one to three mutations deep, checking that the scan
/// and the tree read agree on validity and, on every route, on the whole arrival.
#[test]
fn mutated_edges_keep_the_scan_and_the_tree_read_equal() {
    use crate::exchange::arrive::arrive_with;
    let fields: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let paths = [
        "/v1/chat/completions",
        "/v1/messages",
        "/v1/responses",
        "/v1/embeddings",
    ];
    let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15);
    for edge in EDGES {
        for _ in 0..48 {
            let mut doc = mutate(&mut rng, edge);
            for _ in 0..rng.below(3) {
                doc = mutate(&mut rng, &doc);
            }
            let shown = String::from_utf8_lossy(&doc);
            assert_eq!(
                crate::exchange::arrive::scan::valid(&doc),
                crate::codec::json::legacy::parse::<serde_json::Value>(&doc).is_ok(),
                "the scan and the tree read disagree on {shown:?}"
            );
            for path in paths {
                let scan = arrive_with(false, "POST", path, fields, &doc, &());
                let dom = arrive_with(true, "POST", path, fields, &doc, &());
                match (scan, dom) {
                    (Err(s), Err(d)) => assert_eq!(s, d, "{path} {shown:?}: the refusals differ"),
                    (Ok(s), Ok(d)) => {
                        assert_eq!(
                            (s.dialect, s.operation, &s.model, s.is_json(), &s.body),
                            (d.dialect, d.operation, &d.model, d.is_json(), &d.body),
                            "{path} {shown:?}: the arrivals differ"
                        );
                        assert_eq!(
                            intent_of(&s),
                            intent_of(&d),
                            "{path} {shown:?}: the stream intents differ"
                        );
                    }
                    (s, d) => panic!("{path} {shown:?}: scan {s:?} but dom {d:?}"),
                }
            }
        }
    }
}

/// Answer bodies for the END usage read's differential (the `usage_scan_vs_dom` fuzz seeds): well
/// formed, repeated and escaped names, unusual number spellings, tool calls, refused shapes, a
/// failure in a 2xx, bodies that are not JSON, a lone surrogate, cut short.
const ANSWERS: &[&[u8]] = &[
    OPENAI_ANSWER,
    GEMINI_ANSWER,
    br#"{"choices":[{"message":{"role":"assistant","content":"a"},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":9},"usage":{"prompt_tokens":2,"completion_tokens":5}}"#,
    br#"{"choices":[{"message":{"content":"a"},"finish_reason":"stop"}],"\u0075sage":{"prompt_tokens":2,"completion_tokens":1}}"#,
    br#"{"usage":{"prompt_tokens":2,"completion_tokens":1}}"#,
    br#"{"choices":[],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#,
    br#"{"choices":[{"message":"x"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#,
    br#"{"choices":[{"message":{"content":"\ud800"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#,
    br#"{"choices":[{"message":{"content":"a"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1e2,"completion_tokens":-0,"total_tokens":1.0}}"#,
    br#"{"choices":[{"message":{"content":"a"},"finish_reason":"stop"}],"usage":{"prompt_tokens":123456789012345678901234567890,"completion_tokens":1}}"#,
    br#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"f","arguments":"{\"b\": 1, \"a\": [1e2, \"\\u00e9\"], \"b\": 2}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":4,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":1}}}"#,
    b"  {\n \"choices\" : [ { \"message\" : { \"content\" : \"ok\\/\\u00e9\" } , \"finish_reason\" : \"length\" } ] ,\n \"usage\" : { \"prompt_tokens\" : 1 , \"completion_tokens\" : 1 } }\n",
    br#"{"id":"chatcmpl-sr5","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"comple"#,
    br#"{"error":{"message":"boom","type":"server_error","code":"x"}}"#,
    br#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"f","args":{"b":1,"a":[1e2,"\u00e9"],"b":2}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2,"thoughtsTokenCount":1,"cachedContentTokenCount":1}}"#,
    br#"{"promptFeedback":{"blockReason":"SAFETY"},"usageMetadata":{"promptTokenCount":3,"totalTokenCount":3}}"#,
    br#"{"candidates":[{"content":{"parts":[{"text":"a"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":9},"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1}}"#,
    br#"{"candidates":[{"content":{"parts":[{"text":"a","thought":true},{"text":"b"}]},"finishReason":"SAFETY"}],"usageMetadata":{"promptTokenCount":2,"candidatesTokenCount":1}}"#,
    b"",
    b"null",
    b"{}",
    b"[]",
    b"\xef\xbb\xbf{}",
    b"{\"choices\":[{\"message\":{\"content\":\"\xc3\"}}]}",
    ANTHROPIC_ANSWER,
    RESPONSES_ANSWER,
    BEDROCK_ANSWER,
    COHERE_ANSWER,
    br#"{"id":"msg_t","type":"message","role":"assistant","model":"claude","content":[{"type":"thinking","thinking":"t","signature":"s"},{"type":"tool_use","id":"tu","name":"f","input":{"b":1,"a":[1e2,"\u00e9"]}}],"stop_reason":"tool_use","usage":{"input_tokens":4,"output_tokens":2,"cache_read_input_tokens":1,"cache_creation_input_tokens":-0}}"#,
    br#"{"type":"message","role":"assistant","content":[{"type":"text","text":"a"}],"usage":{"input_tokens":2,"output_tokens":1},"usage":{"input_tokens":9,"output_tokens":9}}"#,
    br#"{"role":"user","content":[],"usage":{"input_tokens":2,"output_tokens":1}}"#,
    br#"{"id":"resp_t","object":"response","status":"completed","model":"m","output":[{"type":"function_call","id":"fc","call_id":"c1","name":"f","arguments":"{\"b\": 1, \"a\": [1e2], \"b\": 2}","status":"completed"},{"type":"message","role":"assistant","content":[{"type":"output_text","text":"\u00e9"}]}],"usage":{"input_tokens":4,"output_tokens":2,"input_tokens_details":{"cached_tokens":1},"output_tokens_details":{"reasoning_tokens":1}},"tool_usage":{"web_search":{"num_requests":1}}}"#,
    br#"{"id":"resp_t","status":"completed","output":[],"usage":{"input_tokens":2,"output_tokens":1},"usage":{"input_tokens":5,"output_tokens":5},"output":[]}"#,
    br#"{"id":"resp_f","status":"failed","output":[],"error":{"code":"server_error","message":"boom"},"usage":{"input_tokens":5,"output_tokens":2}}"#,
    br#"{"output":{"message":{"role":"assistant","content":[{"toolUse":{"toolUseId":"t1","name":"f","input":{"b":1,"a":[1e2,-0,"\u00e9"],"b":2}}},{"reasoningContent":{"reasoningText":{"text":"r","signature":"s"}}},{"image":{"format":"png","source":{"s3Location":{"uri":"s3://b/k","uri":"s3://b/j","bucketOwner":"1"}}}}]}},"stopReason":"tool_use","usage":{"inputTokens":4,"outputTokens":2,"totalTokens":6,"cacheReadInputTokens":1},"serviceTier":{"type":"priority"}}"#,
    br#"{"output":{"message":{"content":[{"text":"a"}]}},"stopReason":"guardrail_intervened","usage":{"inputTokens":{"b":1,"a":2},"outputTokens":1e2},"trace":{"guardrail":{"inputAssessment":{"z":{"contentPolicy":{"filters":[{"type":"HATE","detected":true,"action":"BLOCKED"}]},"invocationMetrics":{"usage":{"contentPolicyUnits":2}}},"a":{"invocationMetrics":{"usage":{"contentPolicyUnits":1}}},"z":{"invocationMetrics":{"usage":{"contentPolicyUnits":3}}}},"outputAssessments":{"y":[{"contentPolicy":{"filters":[{"type":"VIOLENCE","action":"NONE","detected":true}]}}]}}}}"#,
    br#"{"output":{"message":{"content":[{"citationsContent":{"content":[{"text":"c"}],"citations":[{"location":{"documentChar":{"documentIndex":0,"start":1,"end":-0}},"sourceContent":[{"text":"q"}]}]}}]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1},"additionalModelResponseFields":{"stop_sequence":"\u0024"}}"#,
    br#"{"output":{"message":"x"},"usage":{"inputTokens":3,"outputTokens":1}}"#,
    br#"{"id":"c_t","finish_reason":"TOOL_CALL","message":{"role":"assistant","tool_plan":"p","tool_calls":[{"id":"t1","type":"function","function":{"name":"f","arguments":"{\"b\":1,\"a\":[1e2]}"}}],"citations":[{"start":0,"end":1,"text":"a","sources":[{"type":"document","id":"d"}]}]},"usage":{"billed_units":{"input_tokens":4,"output_tokens":2},"tokens":{"input_tokens":5,"output_tokens":2}}}"#,
    br#"{"finish_reason":"COMPLETE","message":{"content":[{"type":"text","text":"a"}]},"usage":{"tokens":{"input_tokens":2,"output_tokens":1}},"usage":{"billed_units":{"input_tokens":3,"output_tokens":"x"}}}"#,
];
/// The lexeme fix (!304) the value comparison would not see: where the in-place read's OUTPUT
/// document is not the tree read's byte for byte, it differs only by keeping the caller's number
/// spelling (`1e2`), never the tree's (`1e+2`).
fn assert_in_place_keeps_the_lexeme(
    dialect: &str,
    body: &[u8],
    in_place: Option<Vec<u8>>,
    tree: Option<Vec<u8>>,
) {
    let has = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    let (Some(in_place), Some(tree)) = (in_place, tree) else {
        return;
    };
    if in_place != tree {
        assert!(
            has(body, b"1e2") && has(&in_place, b"1e2") && !has(&in_place, b"1e+2"),
            "{dialect} {:?}: the in-place read must keep the caller's `1e2`, got {:?} (tree {:?})",
            String::from_utf8_lossy(body),
            String::from_utf8_lossy(&in_place),
            String::from_utf8_lossy(&tree)
        );
    }
}

/// The END usage read's OUTPUT document as written, in place (`dom` false) or over the tree.
fn usage_output(dom: bool, dialect: &str, body: &[u8]) -> Option<Vec<u8>> {
    let mut output = None;
    let _ =
        crate::codec::chat_handle::inspect_response_usage_with(dom, HOST, dialect, body, |ir| {
            output = crate::exchange::reply::output::document(ir)
        });
    output
}

/// The whole-answer read's OUTPUT document as written, in place (`dom` false) or over the tree.
fn whole_output(dom: bool, dialect: &str, body: &[u8]) -> Option<Vec<u8>> {
    let p = crate::codec::proto_codec::protocol_for(dialect).expect("a chat dialect");
    let ir = if dom {
        let mut tree = serde_json::from_slice::<serde_json::Value>(body).ok()?;
        crate::codec::registry::mask_ambiguous_usage(dialect, body, &mut tree);
        p.reader().read_response(HOST, &tree).ok()?
    } else {
        p.reader().read_response_body(HOST, body).ok()?
    };
    crate::exchange::reply::output::document(&ir)
}

/// An OUTPUT document with every non-integer number read as its value: the in-place read keeps the
/// caller's number spelling (`1e2`, the lexeme fix), the tree read writes the tree's (`1e+2`),
/// and the two documents are compared as the same values.
fn same_values(document: Option<Vec<u8>>) -> Option<serde_json::Value> {
    fn canon(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Number(n) if n.as_u64().is_none() && n.as_i64().is_none() => n
                .as_f64()
                .and_then(serde_json::Number::from_f64)
                .map_or(serde_json::Value::Number(n), serde_json::Value::Number),
            serde_json::Value::Array(items) => {
                serde_json::Value::Array(items.into_iter().map(canon).collect())
            }
            serde_json::Value::Object(members) => {
                serde_json::Value::Object(members.into_iter().map(|(k, v)| (k, canon(v))).collect())
            }
            other => other,
        }
    }
    document.map(|bytes| canon(serde_json::from_slice(&bytes).unwrap_or_default()))
}

/// The END usage read's outcome, on the in-place read (`dom` false) or the tree read: the failure
/// signal, the usage or fault, the refused flag and the OUTPUT document of the IR it read.
fn usage_read(dom: bool, dialect: &str, body: &[u8]) -> impl PartialEq + std::fmt::Debug {
    let mut output = None;
    let (failed, tapped, refused) =
        crate::codec::chat_handle::inspect_response_usage_with(dom, HOST, dialect, body, |ir| {
            output = same_values(crate::exchange::reply::output::document(ir))
        });
    (failed, tapped, refused, output)
}

/// The deterministic floor under the `usage_scan_vs_dom` fuzz target: every answer on every chat
/// dialect, then a bounded, seeded byte-mutation walk over the answers on every chat dialect, one
/// to three mutations deep. The in-place read and the tree read agree on every one.
#[test]
fn mutated_answers_keep_the_in_place_usage_read_and_the_tree_read_equal() {
    use crate::codec::registry::{
        PROTO_ANTHROPIC, PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES,
    };
    let deep = deep_bodies();
    let all = [
        PROTO_OPENAI,
        PROTO_GEMINI,
        PROTO_ANTHROPIC,
        PROTO_RESPONSES,
        PROTO_BEDROCK,
        PROTO_COHERE,
    ];
    for body in ANSWERS
        .iter()
        .copied()
        .chain(deep.iter().map(Vec::as_slice))
    {
        for dialect in all {
            assert_eq!(
                usage_read(false, dialect, body),
                usage_read(true, dialect, body),
                "{dialect} {:?}: the in-place and tree usage reads differ",
                String::from_utf8_lossy(body)
            );
            assert_in_place_keeps_the_lexeme(
                dialect,
                body,
                usage_output(false, dialect, body),
                usage_output(true, dialect, body),
            );
        }
    }
    let mut rng = Xorshift(0x2545_f491_4f6c_dd1d);
    for answer in ANSWERS {
        for _ in 0..48 {
            let mut doc = mutate(&mut rng, answer);
            for _ in 0..rng.below(3) {
                doc = mutate(&mut rng, &doc);
            }
            for dialect in all {
                assert_eq!(
                    usage_read(false, dialect, &doc),
                    usage_read(true, dialect, &doc),
                    "{dialect} {:?}: the in-place and tree usage reads differ",
                    String::from_utf8_lossy(&doc)
                );
            }
        }
    }
}

/// `answer` with one more top-level member, `"x"`, holding `n` nested arrays: the answer then nests
/// `n + 1` deep and still reads (no reader models `x`).
fn deep_answer(answer: &[u8], n: usize) -> Vec<u8> {
    let mut out = answer[..answer.len() - 1].to_vec();
    out.extend_from_slice(br#","x":"#);
    out.extend(nested(n));
    out.push(b'}');
    out
}

/// What a whole-answer read gave: the answer's usage and OUTPUT document, or the kind of refusal
/// and the parser's words for a body the parser refused.
fn whole_read(
    read: Result<crate::codec::ir::IrResponse, crate::codec::proto_codec::BodyRefused>,
) -> Result<
    (
        busbar_plugin_sdk::billing::TokenUsage,
        Option<serde_json::Value>,
    ),
    String,
> {
    use crate::codec::proto_codec::BodyRefused;
    match read {
        Ok(ir) => Ok((
            ir.usage.to_token_usage(),
            same_values(crate::exchange::reply::output::document(&ir)),
        )),
        Err(BodyRefused::Tree(e)) => Err(format!("tree: {e}")),
        Err(BodyRefused::Document(e)) => Err(format!("document: {e:?}")),
        Err(BodyRefused::Ir(e)) => Err(format!("ir: {:?}", e.provider_signal)),
    }
}

/// A whole answer read from its bytes (`read_response_body`: the crossing read, the Gemini array
/// answer) refuses a body nested as deep as serde_json's default recursion limit refuses (the 128th
/// nested container) exactly as the default tree read does, on every chat dialect; one container
/// shallower it reads. The END usage tap keeps its own bound (the shared tree's, 128).
#[test]
fn a_whole_answer_at_the_serde_default_depth_is_refused_as_the_tree_read_refuses_it() {
    use crate::codec::proto_codec::{protocol_for, read_response_tree};
    use crate::codec::registry::{
        PROTO_ANTHROPIC, PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES,
    };
    for (dialect, answer) in [
        (PROTO_OPENAI, OPENAI_ANSWER),
        (PROTO_GEMINI, GEMINI_ANSWER),
        (PROTO_ANTHROPIC, ANTHROPIC_ANSWER),
        (PROTO_RESPONSES, RESPONSES_ANSWER),
        (PROTO_BEDROCK, BEDROCK_ANSWER),
        (PROTO_COHERE, COHERE_ANSWER),
    ] {
        let p = protocol_for(dialect).expect("a chat dialect");
        let at_limit = deep_answer(answer, 127);
        let in_place = whole_read(p.reader().read_response_body(HOST, &at_limit));
        let tree = whole_read(read_response_tree(p.reader(), HOST, &at_limit));
        assert!(
            in_place.is_err(),
            "{dialect}: a body at serde's default depth limit was read in place"
        );
        assert_eq!(
            in_place, tree,
            "{dialect}: a body at the limit is refused as the tree read refuses it"
        );
        let within = deep_answer(answer, 126);
        assert_eq!(
            whole_read(p.reader().read_response_body(HOST, &within)),
            whole_read(read_response_tree(p.reader(), HOST, &within)),
            "{dialect}: a body one container shallower reads as the tree read reads it"
        );
    }
}

/// SR5 ASK-1 (rc.2, no DOMs): anthropic, responses and cohere read a buffered answer over spans as
/// openai and gemini do, building no tree of the whole answer (`proto_codec::whole_answer_tree`, the
/// whole-answer tree they read before), at the END usage tap and in the whole-answer read; each
/// still bills what the answer reported.
#[test]
fn anthropic_responses_and_cohere_read_the_answer_over_spans() {
    use crate::codec::chat_handle::inspect_response_usage;
    use crate::codec::proto_codec::{answer_tree_count, protocol_for};
    use crate::codec::registry::{PROTO_ANTHROPIC, PROTO_COHERE, PROTO_RESPONSES};
    for (dialect, answer) in [
        (PROTO_ANTHROPIC, ANTHROPIC_ANSWER),
        (PROTO_RESPONSES, RESPONSES_ANSWER),
        (PROTO_COHERE, COHERE_ANSWER),
    ] {
        answer_tree_count::reset();
        let (failed, tapped, refused) = inspect_response_usage(HOST, dialect, answer, |_| {});
        assert_eq!(
            answer_tree_count::builds(),
            0,
            "{dialect}: the END usage read built a tree of the whole answer"
        );
        assert!(!failed && !refused, "{dialect}: the answer reads");
        let usage = tapped
            .expect("the tap reads the answer")
            .expect("the answer reports usage");
        assert_eq!(
            (usage.input, usage.output),
            (3, 1),
            "{dialect}: the tap bills"
        );
        let p = protocol_for(dialect).expect("a chat dialect");
        p.reader()
            .read_response_body(HOST, answer)
            .expect("the whole answer reads");
        assert_eq!(
            answer_tree_count::builds(),
            0,
            "{dialect}: the whole-answer read built a tree of the whole answer"
        );
    }
}

/// Deep bodies for the differentials: bare nesting 127, 128 and 129 deep, and each dialect's plain
/// answer with one member nesting it 127, 128 and 129 deep (serde's default limit refuses the
/// 128th container; the plane's own bound, the 129th).
fn deep_bodies() -> Vec<Vec<u8>> {
    let mut deep: Vec<Vec<u8>> = [127, 128, 129].into_iter().map(nested).collect();
    for answer in [
        OPENAI_ANSWER,
        GEMINI_ANSWER,
        ANTHROPIC_ANSWER,
        RESPONSES_ANSWER,
        BEDROCK_ANSWER,
        COHERE_ANSWER,
    ] {
        deep.extend([126, 127, 128].into_iter().map(|n| deep_answer(answer, n)));
    }
    deep
}

/// The whole-answer read's outcome (`read_response_body`, the crossing read), or (`dom`) the tree
/// read it replaced (`serde_json::from_slice`, the dialect's accounting mask, `read_response`): the
/// usage, stop reason and OUTPUT document, or the refusal text a crossing read answers with.
fn whole_answer_read(dom: bool, dialect: &str, body: &[u8]) -> impl PartialEq + std::fmt::Debug {
    use crate::codec::proto_codec::{protocol_for, BodyRefused};
    let p = protocol_for(dialect).expect("a chat dialect");
    let read = if dom {
        serde_json::from_slice::<serde_json::Value>(body)
            .map_err(BodyRefused::Tree)
            .and_then(|mut tree| {
                crate::codec::registry::mask_ambiguous_usage(dialect, body, &mut tree);
                p.reader()
                    .read_response(HOST, &tree)
                    .map_err(BodyRefused::Ir)
            })
    } else {
        p.reader().read_response_body(HOST, body)
    };
    match read {
        Ok(ir) => Ok((
            ir.usage.to_token_usage(),
            format!("{:?}", ir.stop_reason),
            same_values(crate::exchange::reply::output::document(&ir)),
        )),
        Err(refused) => Err(crate::codec::chat_handle::refused_text(body, &refused)),
    }
}

/// The deterministic floor under the `whole_scan_vs_dom` fuzz target: every answer and every deep
/// body on every chat dialect, then a bounded, seeded byte-mutation walk over the answers. The
/// whole-answer read and the tree read it replaced agree on every one, at serde's default depth
/// limit included.
#[test]
fn mutated_answers_keep_the_whole_answer_read_and_the_tree_read_equal() {
    use crate::codec::registry::{
        PROTO_ANTHROPIC, PROTO_BEDROCK, PROTO_COHERE, PROTO_GEMINI, PROTO_OPENAI, PROTO_RESPONSES,
    };
    let all = [
        PROTO_OPENAI,
        PROTO_GEMINI,
        PROTO_ANTHROPIC,
        PROTO_RESPONSES,
        PROTO_BEDROCK,
        PROTO_COHERE,
    ];
    let deep = deep_bodies();
    for body in ANSWERS
        .iter()
        .copied()
        .chain(deep.iter().map(Vec::as_slice))
    {
        for dialect in all {
            assert_eq!(
                whole_answer_read(false, dialect, body),
                whole_answer_read(true, dialect, body),
                "{dialect} {:?}: the whole-answer read and its tree read differ",
                String::from_utf8_lossy(body)
            );
            assert_in_place_keeps_the_lexeme(
                dialect,
                body,
                whole_output(false, dialect, body),
                whole_output(true, dialect, body),
            );
        }
    }
    let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15);
    for answer in ANSWERS {
        for _ in 0..24 {
            let mut doc = mutate(&mut rng, answer);
            for _ in 0..rng.below(3) {
                doc = mutate(&mut rng, &doc);
            }
            for dialect in all {
                assert_eq!(
                    whole_answer_read(false, dialect, &doc),
                    whole_answer_read(true, dialect, &doc),
                    "{dialect} {:?}: the whole-answer read and its tree read differ",
                    String::from_utf8_lossy(&doc)
                );
            }
        }
    }
}

/// Differential parity proof for the single-pass zero-DOM OpenAI usage extractor (`needs_ir = false`)
/// against the reference DOM parser across escaped keys/strings, nested spoof objects, whitespace,
/// unicode/surrogates, duplicate keys, cache writes/TTL, total mismatches, fractional/unreadable
/// counts, malformed JSON/shapes, and `keeps_output` screening.
#[test]
fn openai_single_pass_usage_matches_dom_across_edge_cases() {
    use crate::codec::cells::UsageTapFault;
    use crate::codec::chat_handle::{
        answer_dom_count, inspect_response_usage_validated, inspect_response_usage_with,
    };
    use crate::codec::registry::PROTO_OPENAI;
    use crate::exchange::reply::{Unread, Verdict};
    use std::borrow::Cow;

    let cases: &[(&str, &[u8])] = &[
        (
            "plain_completion",
            br#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":5,"total_tokens":17}}"#,
        ),
        (
            "cached_and_reasoning",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":40,"total_tokens":140,"prompt_tokens_details":{"cached_tokens":25,"audio_tokens":2},"completion_tokens_details":{"reasoning_tokens":10,"audio_tokens":1}}}"#,
        ),
        (
            "escaped_keys_and_spoofed_content",
            br#"{"cho\u0069ces":[{"index":0,"message":{"role":"assistant","content":"\"usage\":{\"prompt_tokens\":999,\"completion_tokens\":999}"},"finish_reason":"stop"}],"us\u0061ge":{"prompt_tokens":8,"completion_tokens":3,"total_tokens":11}}"#,
        ),
        (
            "nested_objects_and_tool_calls",
            br#"{"meta":{"usage":{"prompt_tokens":999,"completion_tokens":999}},"choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"f","arguments":"{\"usage\":{\"prompt_tokens\":777}}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":15,"completion_tokens":6,"total_tokens":21}}"#,
        ),
        (
            "whitespace_and_unicode_surrogates",
            b" \t\r\n { \n \"choices\" : [ { \"message\" : { \"role\" : \"assistant\" , \"content\" : \"caf\xc3\xa9 \xf0\x9f\xa6\x80 \\uD83E\\uDD80 \xe6\x97\xa5\xe6\x9c\xac\" } , \"finish_reason\" : \"stop\" } ] , \"usage\" : { \"prompt_tokens\" : 9 , \"completion_tokens\" : 4 , \"total_tokens\" : 13 } } \r\n ",
        ),
        (
            "duplicate_top_level_usage_and_choices_last_wins",
            br#"{"choices":"bad","choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1},"usage":{"prompt_tokens":7,"completion_tokens":2,"total_tokens":9}}"#,
        ),
        (
            "zero_counts_explicit",
            br#"{"choices":[{"message":{"role":"assistant","content":""}}],"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}"#,
        ),
        (
            "absent_usage",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
        ),
        (
            "null_and_empty_usage",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":null}"#,
        ),
        (
            "empty_usage_object",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{}}"#,
        ),
        (
            "sparse_cached_without_prompt",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens_details":{"cached_tokens":5}}}"#,
        ),
        (
            "cache_write_and_ttl_partition",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110,"prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30,"cache_write_tokens_details":{"ttl_30m_tokens":10,"ttl_12h_tokens":20}}}}"#,
        ),
        (
            "cache_write_invalid_partition",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":100,"completion_tokens":10,"prompt_tokens_details":{"cached_tokens":20,"cache_write_tokens":30,"cache_write_tokens_details":null}}}"#,
        ),
        (
            "cached_exceeds_prompt",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":25}}}"#,
        ),
        (
            "stated_total_unitemized_gap",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":22}}"#,
        ),
        (
            "fractional_counts",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":12.5,"completion_tokens":3.25,"total_tokens":15.75}}"#,
        ),
        (
            "fractional_sums_to_whole_total",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":0.5,"completion_tokens":0.5,"total_tokens":1}}"#,
        ),
        (
            "fractional_cached_sums_to_whole_total",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":1.5,"completion_tokens":0.5,"total_tokens":2,"prompt_tokens_details":{"cached_tokens":0.5}}}"#,
        ),
        (
            "unreadable_and_negative_counts",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":"oops","completion_tokens":-3,"total_tokens":"bad"}}"#,
        ),
        (
            "negative_exponent_count_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":-1e2}}"#,
        ),
        (
            "unmodeled_tool_call_allowed",
            br#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"c1","type":"custom"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
        ),
        (
            "function_tool_call_missing_function_refused",
            br#"{"choices":[{"message":{"role":"assistant","tool_calls":[{"id":"c1","type":"function"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "empty_choices_refused",
            br#"{"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "missing_message_refused",
            br#"{"choices":[{"index":0}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "array_content_valid",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"text","text":"hello"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
        ),
        (
            "array_content_malformed_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"image_url"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "array_content_input_audio_valid",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"input_audio","input_audio":{"data":"AA==","format":"wav"}}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
        ),
        (
            "array_content_input_audio_missing_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"input_audio"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "array_content_file_valid",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"file","file":{"file_id":"f1"}}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
        ),
        (
            "array_content_file_missing_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"file"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "array_content_non_object_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":[123]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        (
            "array_content_unknown_type_dropped",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"future_part","payload":1},{}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}}"#,
        ),
        (
            "array_content_escaped_type_refused",
            br#"{"choices":[{"message":{"role":"assistant","content":[{"type":"im\u0061ge_url"}]}}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#,
        ),
        ("malformed_json_truncated", br#"{"choices":[{"message":{"role":"assistant","content":"hi"}}],"usage":{"prompt_tokens":4"#),
        ("malformed_json_bad_escape", br#"{"choices":[{"message":{"role":"assistant","content":"bad\x"}}],"usage":{"prompt_tokens":4}}"#),
        ("malformed_json_lone_surrogate", br#"{"choices":[{"message":{"role":"assistant","content":"\uD800"}}],"usage":{"prompt_tokens":4}}"#),
        ("malformed_json_trailing", br#"{"choices":[{"message":{"role":"assistant","content":"hi"}}],"usage":{"prompt_tokens":4}} trailing"#),
        ("non_object_root", br#"[1,2,3]"#),
    ];

    for &(name, body) in cases {
        let dom = inspect_response_usage_with(true, HOST, PROTO_OPENAI, body, |_| {});
        let serde_ref = crate::codec::openai_chat::inspect_response_usage_dom_ref(body);
        assert_eq!(
            dom, serde_ref,
            "{name}: reader DOM path disagrees with independent serde_json::Value reference"
        );
        answer_dom_count::reset();
        let fast = inspect_response_usage_validated(HOST, PROTO_OPENAI, body, None, false, |_| {});
        assert_eq!(
            answer_dom_count::builds(),
            0,
            "{name}: single-pass OpenAI usage path built an answer DOM"
        );
        assert_eq!(
            fast, serde_ref,
            "{name}: single-pass OpenAI usage disagrees with independent serde_json::Value reference"
        );
        let span = crate::codec::wire::scan::valid_span(body);
        if span.is_some() {
            let fast_pre =
                inspect_response_usage_validated(HOST, PROTO_OPENAI, body, span, false, |_| {});
            assert_eq!(
                fast_pre, serde_ref,
                "{name}: pre-validated OpenAI usage disagrees with independent serde_json::Value reference"
            );
        }
    }

    // Explicit regression check for fractional itemized counts summing to a whole `total_tokens`:
    // 0.5 + 0.5 is the stated 1, so nothing is left over to ledger as `unitemized_tokens`.
    let fractional_whole_body = br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":0.5,"completion_tokens":0.5,"total_tokens":1}}"#;
    let (_, fast_frac_usage, _) = inspect_response_usage_validated(
        HOST,
        PROTO_OPENAI,
        fractional_whole_body,
        None,
        false,
        |_| {},
    );
    let fast_frac_usage = fast_frac_usage
        .expect("fractional whole-sum usage parses")
        .expect("usage present");
    assert_eq!(
        fast_frac_usage.open_units.get("unitemized_tokens"),
        None,
        "fractional counts that add up to the stated total_tokens leave no unitemized_tokens"
    );

    // Explicit regression check for refused scientific-notation counts: both fast and DOM paths
    // must normalize `-1e2` to `-1e+2` in `refused_counts`, matching `serde_json::Value` / `origin/dev`.
    let neg_exp_body = br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":-1e2}}"#;
    let (_, fast_neg_exp, _) =
        inspect_response_usage_validated(HOST, PROTO_OPENAI, neg_exp_body, None, false, |_| {});
    let fast_neg_exp = fast_neg_exp
        .expect("negative-exponent usage parses with refusal")
        .expect("usage present");
    assert!(
        fast_neg_exp
            .refused_counts
            .iter()
            .any(|r| r.contains("-1e+2")),
        "refused scientific-notation count must normalize `-1e2` to `-1e+2`: {:?}",
        fast_neg_exp.refused_counts
    );

    // Single-chunk same-dialect relay borrows the response bytes directly, builds no DOM,
    // preserves `keeps_output` screening when requested, and marks malformed JSON as BadJson.
    let shaping = shaping();
    let req_body = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let arrived =
        crate::exchange::arrive::arrive("POST", "/v1/chat/completions", caller, req_body, &shaping)
            .expect("request arrives");
    let lane = shaping.lane("gpt-4o").expect("gpt-4o lane");
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane,
        intent: intent_of(&arrived),
        caller_owned: false,
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
    };
    let head: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

    // 1. Single-chunk zero-copy fast path (`keeps_output = false`).
    answer_dom_count::reset();
    let mut reply = Reply::new(HOST, &ctx, 200, head);
    let piece = reply.feed(HOST, &ctx, OPENAI_ANSWER, true, AT);
    assert_eq!(answer_dom_count::builds(), 0);
    assert!(piece.done);
    assert_eq!((piece.units.tokens_in, piece.units.tokens_out), (3, 1));
    assert_eq!((piece.tap_fault, piece.unread), (None, None));
    match &piece.bytes {
        Cow::Borrowed(out) => {
            assert!(
                std::ptr::eq(out.as_ptr(), OPENAI_ANSWER.as_ptr()),
                "single-chunk deferred relay must borrow response bytes without copying"
            );
            assert_eq!(*out, OPENAI_ANSWER);
        }
        Cow::Owned(_) => panic!("single-chunk deferred relay copied the response body"),
    }
    assert!(reply.take_output().is_none());

    // 2. Output screening (`keeps_output = true`) still builds the exact same OUTPUT document as DOM.
    let expected_output = usage_output(true, PROTO_OPENAI, OPENAI_ANSWER);
    assert!(expected_output.is_some());
    let mut screened = Reply::new(HOST, &ctx, 200, head);
    screened.keep_output();
    let screened_piece = screened.feed(HOST, &ctx, OPENAI_ANSWER, true, AT);
    assert_eq!(
        (
            screened_piece.units.tokens_in,
            screened_piece.units.tokens_out
        ),
        (3, 1)
    );
    assert_eq!(
        same_values(screened.take_output()),
        same_values(expected_output),
        "keeps_output must produce the exact OUTPUT document"
    );

    // 3. Malformed JSON on same-dialect relay matches multi-chunk `feed` + `end` verbatim relay
    //    contract (`Verdict::Ok`, verbatim body, `BadJson` tap_fault + unread).
    let malformed = br#"{"choices":[{"message":{"role":"assistant","content":"hi"}}],"usage":bad}"#;
    let mut bad_reply = Reply::new(HOST, &ctx, 200, head);
    let bad_piece = bad_reply.feed(HOST, &ctx, malformed, true, AT);
    let mut bad_multi = Reply::new(HOST, &ctx, 200, head);
    let mid = malformed.len() / 2;
    let first_piece = bad_multi.feed(HOST, &ctx, &malformed[..mid], false, AT);
    assert!(first_piece.bytes.is_empty());
    let multi_piece = bad_multi.feed(HOST, &ctx, &malformed[mid..], true, AT);
    assert_eq!(bad_piece.verdict, Verdict::Ok);
    assert_eq!(bad_piece.verdict, multi_piece.verdict);
    assert_eq!(bad_piece.bytes.as_ref(), malformed.as_slice());
    assert_eq!(bad_piece.bytes.as_ref(), multi_piece.bytes.as_ref());
    assert_eq!(bad_piece.tap_fault, Some(UsageTapFault::BadJson));
    assert_eq!(bad_piece.tap_fault, multi_piece.tap_fault);
    assert_eq!(bad_piece.unread, Some(Unread::BadJson));
    assert_eq!(bad_piece.unread, multi_piece.unread);
    assert_eq!(
        (bad_piece.units.tokens_in, bad_piece.units.tokens_out),
        (0, 0)
    );

    // 4. Cut transfer on whole-body synthesis returns 502 without forwarding malformed bytes.
    let mut stream_ctx = ctx;
    stream_ctx.intent.wants_stream = true;
    let mut cut_reply = Reply::new(HOST, &stream_ctx, 200, head);
    let _ = cut_reply.feed(HOST, &stream_ctx, br#"{"choices":["#, false, AT);
    let cut_piece = cut_reply.cut(HOST, &stream_ctx, true);
    assert_eq!(cut_piece.head.as_ref().map(|h| h.status), Some(502));
}

#[test]
fn thread_local_stage_wipes_and_caps_at_64kib_including_on_panic() {
    use crate::codec::wire::stage::{stage_capacity, with_stage, SCRATCH_KEEP_BYTES};

    // The wipe every guard below calls zeroes each byte it is given. Whether a guard calls it on
    // unwind is not observable here: a released allocation cannot be read back.
    let mut secret = [b'S'; 64];
    crate::codec::wire::stage::wipe_bytes(&mut secret);
    assert_eq!(secret, [0; 64], "wipe_bytes must zero the whole slice");

    // Within 64 KiB: capacity is retained, cleared, and wiped before reuse.
    with_stage(|out| out.extend_from_slice(&[b'A'; 1024]));
    let small_cap = stage_capacity();
    assert!((1024..=SCRATCH_KEEP_BYTES).contains(&small_cap));
    with_stage(|out| assert!(out.is_empty()));

    // Over 64 KiB: allocation is wiped and dropped rather than retained by the thread.
    with_stage(|out| out.resize(SCRATCH_KEEP_BYTES + 4096, b'B'));
    assert_eq!(stage_capacity(), 0);

    // Unwind/panic: RAII guard still wipes, drops oversized capacity, and restores TLS cleanly.
    let panicked = std::panic::catch_unwind(|| {
        with_stage(|out| {
            out.resize(SCRATCH_KEEP_BYTES + 4096, b'C');
            panic!("simulated writer panic");
        });
    });
    assert!(panicked.is_err());
    assert_eq!(stage_capacity(), 0);
    with_stage(|out| {
        assert!(out.is_empty());
        out.extend_from_slice(b"ok");
    });
    assert!(stage_capacity() <= SCRATCH_KEEP_BYTES);
}

#[test]
fn thread_local_bridge_wipes_and_caps_at_64kib() {
    use crate::codec::proto_codec::{bridge_capacity, read_bridge_answer, AnswerDoc, TreeCell};
    use crate::codec::wire::stage::SCRATCH_KEEP_BYTES;

    let big_payload = "x".repeat(SCRATCH_KEEP_BYTES + 8192);
    let body = format!(r#"{{"text":"{big_payload}"}}"#);
    let cell = TreeCell::new();
    let answer = AnswerDoc::read(body.as_bytes(), &cell).expect("valid answer doc");
    let seen = read_bridge_answer(answer, |bytes| bytes.len()).expect("bridge read");
    assert!(seen > SCRATCH_KEEP_BYTES);
    assert_eq!(
        bridge_capacity(),
        0,
        "oversized BRIDGE scratch must be dropped after wiping"
    );

    let small_cell = TreeCell::new();
    let small = AnswerDoc::read(br#"{"text":"hi"}"#, &small_cell).expect("valid small doc");
    let small_len = read_bridge_answer(small, |bytes| bytes.len()).expect("small bridge read");
    assert!(small_len > 0);
    assert!(bridge_capacity() <= SCRATCH_KEEP_BYTES);
}

#[test]
fn thread_local_openai_chat_request_stage_wipes_and_caps_at_64kib() {
    use crate::codec::egress_prep::LaneCaps;
    use crate::codec::ir::{IrBlock, IrMessage, IrRequest, IrRole};
    use crate::codec::openai_chat::writer::request_stage_capacities;
    use crate::codec::proto_codec::EgressLane;
    use crate::codec::wire::stage::SCRATCH_KEEP_BYTES;

    let req = IrRequest {
        messages: vec![IrMessage {
            role: IrRole::User,
            content: vec![IrBlock::text("z".repeat(SCRATCH_KEEP_BYTES + 8192))],
        }],
        ..IrRequest::default()
    };
    let caps = LaneCaps::default();
    let lane = EgressLane {
        egress: "openai",
        model: "gpt-4o",
        caps: &caps,
        shape: crate::sdk::codec::EgressShape {
            names_model: true,
            path_base: false,
        },
    };
    let mut out = Vec::new();
    crate::codec::openai_chat::protocol()
        .writer()
        .write_request_into(HOST, &req, &lane, &mut out)
        .expect("openai chat request writes");
    assert!(out.len() > SCRATCH_KEEP_BYTES);

    let caps = request_stage_capacities();
    for (idx, cap) in caps.into_iter().enumerate() {
        assert!(
            cap <= SCRATCH_KEEP_BYTES,
            "REQUEST_STAGE buffer {idx} kept {cap} bytes (> {SCRATCH_KEEP_BYTES})"
        );
    }
    assert_eq!(
        caps[0], 0,
        "oversized messages buffer must be dropped after wiping"
    );
}

#[test]
fn thread_local_gemini_citation_work_wipes_and_caps_at_64kib() {
    use crate::codec::gemini::citations::citation_work_capacities;
    use crate::codec::proto_codec::{AnswerDoc, TreeCell};
    use crate::codec::wire::stage::SCRATCH_KEEP_BYTES;

    let big_text = "g".repeat(SCRATCH_KEEP_BYTES + 8192);
    let body = format!(
        r#"{{"candidates":[{{"content":{{"role":"model","parts":[{{"text":"{big_text}"}}]}},"finishReason":"STOP","groundingMetadata":{{"groundingChunks":[{{"web":{{"uri":"https://example.invalid/a","title":"A"}}}}],"groundingSupports":[{{"segment":{{"startIndex":0,"endIndex":10,"text":"gggggggggg"}},"groundingChunkIndices":[0]}}]}}}}]}}"#
    );
    let cell = TreeCell::new();
    let answer = AnswerDoc::read(body.as_bytes(), &cell).expect("valid gemini answer");
    let ir = crate::codec::gemini::protocol()
        .reader()
        .read_response_doc(HOST, answer)
        .expect("gemini response parses");
    assert!(!ir.content.is_empty());

    let (text_cap, citations_cap, kept_cap, starts_cap, cited_by_cap) = citation_work_capacities();
    assert_eq!(
        text_cap, 0,
        "oversized ANSWER_WORK.text must be dropped after wiping"
    );
    assert!(citations_cap <= SCRATCH_KEEP_BYTES);
    assert!(kept_cap <= SCRATCH_KEEP_BYTES);
    assert!(starts_cap <= SCRATCH_KEEP_BYTES);
    assert!(cited_by_cap <= SCRATCH_KEEP_BYTES);
}

#[test]
fn crossing_stream_releases_arrived_dom_tree_after_translation_and_supports_failover() {
    use crate::exchange::attempt::build_for_lane;

    let shaping = shaping();
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let body = br#"{"model":"gpt-4o","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"secret prompt payload"}]}"#;
    let mut arrived =
        crate::exchange::arrive::arrive("POST", "/v1/messages", caller, body, &shaping)
            .expect("anthropic request arrives");
    let lane = shaping.lane("gpt-4o").expect("openai lane");
    let intent = intent_of(&arrived);

    // Cross-dialect Anthropic -> OpenAI builds the bridge DOM inside `translate_request_indexed`
    // and must immediately drop and wipe `Arrived.dom.tree` before upstream I/O or streaming.
    let built = build_for_lane(
        HOST,
        &mut arrived,
        intent,
        lane,
        lane.reasoning,
        shaping.default_max_tokens,
        shaping.reasoning_budgets,
        shaping.translate_cap(),
    )
    .expect("first crossing attempt succeeds");
    assert!(!built.body.is_empty());
    drop(built);
    assert!(
        !arrived.has_dom_tree(),
        "Arrived.dom.tree must be dropped immediately after request translation"
    );

    // Failover: a second attempt lazily rebuilds the DOM from `arrived.body` and drops it again.
    let retry = build_for_lane(
        HOST,
        &mut arrived,
        intent,
        lane,
        lane.reasoning,
        shaping.default_max_tokens,
        shaping.reasoning_budgets,
        shaping.translate_cap(),
    )
    .expect("failover crossing attempt succeeds");
    assert!(!retry.body.is_empty());
    drop(retry);
    assert!(
        !arrived.has_dom_tree(),
        "Arrived.dom.tree must be dropped after failover translation as well"
    );

    // Streaming reply open (`Reply::new`) for Anthropic ingress does not re-materialize `dom.tree`.
    let head: &[(&[u8], &[u8])] = &[(b"content-type", b"text/event-stream")];
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane,
        intent,
        caller_owned: false,
        translate_cap: shaping.translate_cap(),
    };
    let _reply = Reply::new(HOST, &ctx, 200, head);
    assert!(
        !arrived.has_dom_tree(),
        "Anthropic streaming Reply::new must not retain Arrived.dom.tree during streaming"
    );
}

#[test]
fn top_member_and_unique_json_match_full_scan_and_reset_on_replace_body() {
    let shaping = shaping();
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

    let dup_body =
        br#"{"model":"gpt-4o","stream":false,"\u0073tream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let mut arrived =
        crate::exchange::arrive::arrive("POST", "/v1/chat/completions", caller, dup_body, &shaping)
            .expect("valid JSON arrives");
    assert_eq!(
        arrived.top_member("stream").and_then(|r| r.as_bool()),
        Some(true),
        "last-wins top_member must match escaped duplicate key"
    );
    assert!(arrived.top_member("missing").is_none());
    assert!(!arrived.unique_json(), "duplicate stream key is not unique");
    assert!(!arrived.unique_json(), "cached false result is stable");

    let unique_body =
        bytes::Bytes::from_static(br#"{"model":"gpt-4o","stream":false,"messages":[]}"#);
    let _ = arrived.replace_body(unique_body);
    assert!(
        arrived.unique_json(),
        "replace_body must reset cached unique_json state"
    );
    assert_eq!(
        arrived.top_member("stream").and_then(|r| r.as_bool()),
        Some(false)
    );
}

#[test]
fn indexed_stream_include_usage_matches_unindexed_byte_for_byte() {
    use crate::exchange::attempt::try_inject_stream_include_usage;

    let shaping = shaping();
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

    for raw in [
        r#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
        r#"{"model":"gpt-4o","stream":true,"stream_options":null,"messages":[]}"#,
        r#"{"model":"gpt-4o","stream":true,"stream_options":{"foo":1,"include_usage":false},"messages":[]}"#,
        r#"{"model":"gpt-4o","stream":true,"stream_options":{"include_usage":true},"messages":[]}"#,
    ] {
        let arrived = crate::exchange::arrive::arrive(
            "POST",
            "/v1/chat/completions",
            caller,
            raw.as_bytes(),
            &shaping,
        )
        .expect("arrives");
        let built = build(HOST, &arrived, caller, &shaping, "p", "gpt-4o").expect("built");
        let expected = try_inject_stream_include_usage(raw.as_bytes().to_vec()).expect("injected");
        assert_eq!(built.body.as_ref(), expected.as_slice(), "body={raw}");
    }

    let bad = r#"{"model":"gpt-4o","stream":true,"stream_options":"invalid","messages":[]}"#;
    let arrived = crate::exchange::arrive::arrive(
        "POST",
        "/v1/chat/completions",
        caller,
        bad.as_bytes(),
        &shaping,
    )
    .expect("arrives");
    let err = build(HOST, &arrived, caller, &shaping, "p", "gpt-4o").expect_err("must refuse");
    assert_eq!(err.status, 400);
}

#[test]
fn tls_log_bridge_routes_inside_enter_and_restores_ambient_subscriber() {
    use std::sync::{Arc, Mutex};

    let make_hook = |log: Arc<Mutex<Vec<String>>>| -> crate::sdk::log::TestHook {
        Arc::new(move |event| {
            log.lock().expect("lock").push(event.message.clone());
        })
    };

    let ambient_log = Arc::new(Mutex::new(Vec::new()));
    let outer_log = Arc::new(Mutex::new(Vec::new()));
    let inner_log = Arc::new(Mutex::new(Vec::new()));
    let ambient = make_hook(Arc::clone(&ambient_log));
    let outer = make_hook(Arc::clone(&outer_log));
    let inner = make_hook(Arc::clone(&inner_log));

    crate::sdk::log::with_test_hook(crate::sdk::log::LEVEL_DEBUG, ambient, || {
        crate::plane_warn!("before");
        {
            let _a = crate::sdk::log::enter_test_hook(crate::sdk::log::LEVEL_DEBUG, outer);
            crate::plane_warn!("in-a-1");
            {
                let _b = crate::sdk::log::enter_test_hook(crate::sdk::log::LEVEL_DEBUG, inner);
                crate::plane_warn!("in-b");
            }
            crate::plane_warn!("in-a-2");
        }
        crate::plane_warn!("after");
    });

    assert_eq!(
        ambient_log.lock().expect("lock").as_slice(),
        ["before", "after"]
    );
    assert_eq!(
        outer_log.lock().expect("lock").as_slice(),
        ["in-a-1", "in-a-2"]
    );
    assert_eq!(inner_log.lock().expect("lock").as_slice(), ["in-b"]);
}

#[test]
fn openai_leaf_op_usage_taps_extract_without_full_dom_and_preserve_edge_cases() {
    use crate::codec::cells::UsageTapFault;
    use crate::sdk::operation::OpVerb;
    use busbar_plugin_sdk::billing::Billing;

    let openai = crate::codec::decl_of("openai")
        .and_then(|d| d.handler)
        .expect("openai handler");

    // 1. Embeddings: large float vector + usage, duplicate usage (last wins), and malformed JSON.
    let emb = openai
        .operation_handler(OpVerb::EMBEDDINGS)
        .expect("embeddings handler");
    let emb_body = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.1,0.2,0.3,0.4]}],"model":"text-embedding-3-small","usage":{"prompt_tokens":11,"total_tokens":11}}"#;
    let u = emb
        .extract_usage(HOST, "openai", emb_body)
        .expect("ok")
        .expect("usage");
    assert_eq!(u.input, 11);
    let emb_dup = br#"{"data":[],"usage":{"prompt_tokens":1,"total_tokens":1},"usage":{"prompt_tokens":9,"total_tokens":9}}"#;
    let u = emb
        .extract_usage(HOST, "openai", emb_dup)
        .expect("ok")
        .expect("last usage wins");
    assert_eq!(u.input, 9);
    assert_eq!(
        emb.extract_usage(HOST, "openai", b"{bad"),
        Err(UsageTapFault::Decode)
    );
    assert!(matches!(
        emb.recover_response_billing(HOST, emb_body),
        Some(Billing::Tokens(t)) if t.input == 11
    ));

    // 2. Image: gpt-image-1 token usage, DALL-E without usage, and malformed data recovery.
    let img = openai
        .operation_handler(OpVerb::IMAGE)
        .expect("image handler");
    let gpt_img = br#"{"created":1,"data":[{"b64_json":"AAAA"}],"usage":{"input_tokens":15,"output_tokens":40,"total_tokens":55}}"#;
    let u = img
        .extract_usage(HOST, "openai", gpt_img)
        .expect("ok")
        .expect("gpt-image-1 usage");
    assert_eq!((u.input, u.output), (15, 40));

    let dalle_img = br#"{"created":1,"data":[{"url":"https://example.invalid/a.png"}]}"#;
    assert_eq!(img.extract_usage(HOST, "openai", dalle_img), Ok(None));

    let bad_data_with_usage =
        br#"{"created":1,"data":"oops","usage":{"input_tokens":7,"output_tokens":3}}"#;
    assert_eq!(
        img.extract_usage(HOST, "openai", bad_data_with_usage),
        Err(UsageTapFault::Decode)
    );
    assert!(matches!(
        img.recover_response_billing(HOST, bad_data_with_usage),
        Some(Billing::Tokens(t)) if t.input == 7 && t.output == 3
    ));

    // 3. Transcription: token usage, duration usage, and plain-text response.
    let tr = openai
        .operation_handler(OpVerb::TRANSCRIPTION)
        .expect("transcription handler");
    let tr_tokens = br#"{"text":"hello","segments":[{"id":0,"start":0.0,"end":1.0,"text":"hello"}],"usage":{"type":"tokens","input_tokens":12,"output_tokens":4,"total_tokens":16}}"#;
    let u = tr
        .extract_usage(HOST, "openai", tr_tokens)
        .expect("ok")
        .expect("token usage");
    assert_eq!((u.input, u.output), (12, 4));

    let tr_duration = br#"{"text":"hello","usage":{"type":"duration","seconds":42}}"#;
    assert_eq!(tr.extract_usage(HOST, "openai", tr_duration), Ok(None));
    assert!(matches!(
        tr.recover_response_billing(HOST, tr_duration),
        Some(Billing::Duration { .. })
    ));
    assert_eq!(tr.extract_usage(HOST, "openai", b"plain text"), Ok(None));
}

#[test]
fn inspect_response_usage_spoofed_escaped_and_numeric_edge_parity() {
    use crate::codec::openai_chat::{inspect_response_usage_dom_ref, inspect_response_usage_only};

    let cases: &[(&str, &[u8])] = &[
        (
            "spoofed usage inside message content string",
            br#"{"id":"1","choices":[{"index":0,"message":{"role":"assistant","content":"\"usage\":{\"prompt_tokens\":999,\"completion_tokens\":999}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#,
        ),
        (
            "spoofed usage inside nested tool_calls object",
            br#"{"id":"1","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"f","arguments":"{\"usage\":{\"prompt_tokens\":999}}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":4,"total_tokens":14}}"#,
        ),
        (
            "duplicate top-level usage last key wins",
            br#"{"usage":{"prompt_tokens":999,"completion_tokens":999,"total_tokens":1998},"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":6,"completion_tokens":3,"total_tokens":9}}"#,
        ),
        (
            "escaped usage and token keys",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"us\u0061ge":{"prompt_\u0074okens":7,"completion_tokens":5,"total_tokens":12}}"#,
        ),
        (
            "fractional usage falls back to Count::parse",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":1.5,"completion_tokens":2.5,"total_tokens":4}}"#,
        ),
        (
            "negative usage falls back cleanly",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":-1,"completion_tokens":2,"total_tokens":1}}"#,
        ),
        (
            "scientific notation usage falls back cleanly",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":1e2,"completion_tokens":2e1,"total_tokens":120}}"#,
        ),
        (
            "overflowing integer usage falls back cleanly",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"ok"}}],"usage":{"prompt_tokens":99999999999999999999999,"completion_tokens":1}}"#,
        ),
        (
            "invalid image_url part without image_url field rejected",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":[{"type":"image_url"}]}}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#,
        ),
        (
            "invalid function tool_call without function field rejected",
            br#"{"choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function"}]}}],"usage":{"prompt_tokens":3,"completion_tokens":2,"total_tokens":5}}"#,
        ),
    ];

    for (name, body) in cases {
        let dom = inspect_response_usage_dom_ref(body);
        let fast = inspect_response_usage_only(body, None);
        assert_eq!(fast, dom, "parity mismatch for case: {name}");
    }
}

#[test]
fn swar_string_special_has_zero_false_negatives() {
    for lane in 0..8 {
        for byte in 0u8..=255 {
            let mut bytes = [b'a'; 8];
            bytes[lane] = byte;
            let w = u64::from_ne_bytes(bytes);
            let special = byte < 0x20 || byte == b'"' || byte == b'\\' || byte >= 0x80;
            if special {
                assert!(
                    crate::codec::wire::scan::swar_has_string_special(w),
                    "missed special byte {byte:#04x} in lane {lane}"
                );
            }
            assert_eq!(
                crate::codec::wire::scan::swar_first_string_special(bytes),
                special.then_some(lane),
                "first matching lane mismatch for byte {byte:#04x} in lane {lane}"
            );
        }
    }
    // Verify jump-to-matching-byte across every offset 0..=24 for quotes, escapes, controls, and UTF-8.
    for offset in 0..=24 {
        let prefix = "a".repeat(offset);
        let good_escape = format!("{{\"s\":\"{prefix}\\n{prefix}\"}}");
        assert!(crate::codec::wire::scan::valid(good_escape.as_bytes()));
        let good_utf8 = format!("{{\"s\":\"{prefix}\u{00e9}{prefix}\"}}");
        assert!(crate::codec::wire::scan::valid(good_utf8.as_bytes()));
        let mut bad_ctrl = format!("{{\"s\":\"{prefix}").into_bytes();
        bad_ctrl.push(0x07);
        bad_ctrl.extend_from_slice(format!("{prefix}\"}}").as_bytes());
        assert!(!crate::codec::wire::scan::valid(&bad_ctrl));
    }
}

#[test]
fn inline_utf8_scan_matches_dom_validity() {
    use crate::codec::wire::scan;

    let cases: &[(&str, &[u8])] = &[
        (
            "pure ascii 16b+",
            br#"{"text":"0123456789abcdef0123456789abcdef"}"#,
        ),
        (
            "2-byte utf8",
            "{\"text\":\"caf\u{00e9} 0123456789abcdef\"}".as_bytes(),
        ),
        (
            "3-byte utf8",
            "{\"text\":\"\u{20ac}\u{4e2d}\u{6587} 0123456789abcdef\"}".as_bytes(),
        ),
        (
            "4-byte utf8",
            "{\"text\":\"\u{1f600}\u{10ffff} 0123456789abcdef\"}".as_bytes(),
        ),
        ("overlong 2-byte c0", b"{\"a\":\"\xC0\xAF\"}"),
        ("overlong 2-byte c1", b"{\"a\":\"\xC1\x80\"}"),
        ("overlong 3-byte e0", b"{\"a\":\"\xE0\x80\xAF\"}"),
        ("raw utf16 surrogate ed a0 80", b"{\"a\":\"\xED\xA0\x80\"}"),
        ("raw utf16 surrogate ed bf bf", b"{\"a\":\"\xED\xBF\xBF\"}"),
        ("overlong 4-byte f0", b"{\"a\":\"\xF0\x80\x80\xAF\"}"),
        ("above u+10ffff f4 90", b"{\"a\":\"\xF4\x90\x80\x80\"}"),
        ("invalid lead f5", b"{\"a\":\"\xF5\x80\x80\x80\"}"),
        ("stray continuation", b"{\"a\":\"\x80\"}"),
        ("truncated 2-byte", b"{\"a\":\"\xC2\"}"),
        ("truncated 3-byte", b"{\"a\":\"\xE2\x82\"}"),
        ("truncated 4-byte", b"{\"a\":\"\xF0\x9F\x98\"}"),
        ("non-ascii outside string", b"{\"a\":1}\xC3\xA9"),
    ];

    for (name, bytes) in cases {
        let dom_ok = crate::codec::json::legacy::parse::<serde_json::Value>(bytes).is_ok();
        assert_eq!(scan::valid(bytes), dom_ok, "valid mismatch: {name}");
        assert_eq!(
            scan::validate_and_index(bytes).is_some(),
            dom_ok,
            "validate_and_index mismatch: {name}"
        );
        assert_eq!(
            scan::validate_openai_response(bytes).is_some(),
            dom_ok,
            "validate_openai_response mismatch: {name}"
        );
    }
}

#[test]
fn fused_openai_response_scan_matches_dom_edge_cases() {
    use crate::codec::chat_handle::{FastExactTokens, FastUsage};
    use crate::codec::openai_chat::{
        inspect_response_usage_dom_ref, inspect_response_usage_only,
        inspect_response_usage_only_fast,
    };

    let cases: &[(&str, &[u8])] = &[
        (
            "duplicate choices last empty rejected",
            br#"{"choices":[{"message":{"content":"ok"}}],"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        ),
        (
            "duplicate choices last valid accepted",
            br#"{"choices":[],"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        ),
        (
            "duplicate message last non-object rejected",
            br#"{"choices":[{"message":{"content":"ok"},"message":null}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        ),
        (
            "duplicate message last overrides bad content array",
            br#"{"choices":[{"message":{"content":[{"type":"image_url"}]},"message":{"content":"ok"}}],"usage":{"prompt_tokens":4,"completion_tokens":5,"total_tokens":9}}"#,
        ),
        (
            "duplicate content string overrides bad array",
            br#"{"choices":[{"message":{"content":[{"type":"image_url"}],"content":"ok"}}],"usage":{"prompt_tokens":4,"completion_tokens":5,"total_tokens":9}}"#,
        ),
        (
            "empty message object and empty arrays accepted",
            br#"{"choices":[{"message":{"content":[],"tool_calls":[]}}],"usage":{}}"#,
        ),
        (
            "choices[0] empty object choices[1] valid rejected",
            br#"{"choices":[{},{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ),
        (
            "choices[0] nested array rejected",
            br#"{"choices":[[{"message":{"content":"ok"}}]],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
        ),
        (
            "choices[0] valid choices[1] malformed accepted",
            br#"{"choices":[{"message":{"content":"ok"}},{"message":123}],"usage":{"prompt_tokens":8,"completion_tokens":2,"total_tokens":10}}"#,
        ),
        (
            "nested decoy content inside message ignored",
            br#"{"choices":[{"message":{"extra":{"content":[{"type":"image_url"}]},"content":"ok"}}],"usage":{"prompt_tokens":8,"completion_tokens":2,"total_tokens":10}}"#,
        ),
        (
            "escaped choices and message keys",
            br#"{"\u0063hoices":[{"\u006dessage":{"content":"ok"}}],"usage":{"prompt_tokens":6,"completion_tokens":4,"total_tokens":10}}"#,
        ),
        (
            "duplicate prompt_tokens_details null clears earlier cached",
            br#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15,"prompt_tokens_details":{"cached_tokens":4},"prompt_tokens_details":null}}"#,
        ),
        (
            "nested decoy cached_tokens inside prompt_tokens_details ignored",
            br#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15,"prompt_tokens_details":{"other":{"cached_tokens":999},"cached_tokens":3}}}"#,
        ),
        (
            "cache_write_tokens_details null forces fallback",
            br#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15,"prompt_tokens_details":{"cache_write_tokens_details":null}}}"#,
        ),
        (
            "trailing garbage returns BadJson",
            br#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}}"#,
        ),
    ];

    for (name, body) in cases {
        let dom = inspect_response_usage_dom_ref(body);
        let fast = inspect_response_usage_only(body, None);
        assert_eq!(fast, dom, "parity mismatch for case: {name}");
    }

    let plain = br#"{"choices":[{"index":0,"message":{"role":"assistant","content":"hi"}}],"usage":{"prompt_tokens":12,"completion_tokens":4,"total_tokens":16,"prompt_tokens_details":{"cached_tokens":5}}}"#;
    let (failed, tapped, refused) = inspect_response_usage_only_fast(plain, None);
    assert!(!failed && !refused);
    assert_eq!(
        tapped,
        Ok(Some(FastUsage::Fast(FastExactTokens {
            input: Some(7),
            output: Some(4),
            cache_read: Some(5),
        })))
    );
}

#[test]
fn compact_model_and_top_members_overflow_preserve_values() {
    use crate::codec::wire::scan;
    use crate::exchange::arrive::CompactModel;

    let short = CompactModel::from_str_inline("gpt-4o-mini");
    assert_eq!(short, "gpt-4o-mini");
    assert_eq!(short.as_str(), "gpt-4o-mini");

    let long_name = "m".repeat(96);
    let long = CompactModel::from_str_inline(&long_name);
    assert_eq!(long, long_name);
    assert_eq!(long.as_str(), long_name.as_str());

    let mut fields = Vec::new();
    for i in 0..24 {
        fields.push(format!("\"k{i}\":{i}"));
    }
    fields.push("\"model\":\"overflow-model\"".to_owned());
    let body = format!("{{{}}}", fields.join(","));
    let index = scan::validate_and_index(body.as_bytes()).expect("valid wide object");
    assert_eq!(index.members.len(), 25);
    assert_eq!(
        scan::model_span_from_index(body.as_bytes(), &index),
        Some(Some(br#""overflow-model""#.as_slice()))
    );
}

#[test]
fn validate_openai_request_fast_matches_validate_and_index() {
    use crate::codec::wire::scan::{validate_and_index, validate_openai_request_fast};

    type FastCase<'a> = (&'a str, &'a [u8], Option<&'a str>, bool, bool);
    let cases: &[FastCase<'_>] = &[
        (
            "canonical plain chat",
            br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "explicit stream false",
            br#"{"model":"gpt-4o","stream":false,"messages":[]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "explicit stream null",
            br#"{"model":"gpt-4o","stream":null,"messages":[]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "explicit stream true",
            br#"{"model":"gpt-4o","stream":true,"messages":[]}"#,
            Some("gpt-4o"),
            false,
            false,
        ),
        (
            "non-bool stream forces fallback",
            br#"{"model":"gpt-4o","stream":"yes","messages":[]}"#,
            Some("gpt-4o"),
            false,
            false,
        ),
        (
            "escaped model forces fallback",
            br#"{"model":"gpt-\u0034o","messages":[]}"#,
            None,
            true,
            false,
        ),
        (
            "empty model forces fallback",
            br#"{"model":"","messages":[]}"#,
            None,
            true,
            false,
        ),
        (
            "missing model",
            br#"{"messages":[{"role":"user","content":"hi"}]}"#,
            None,
            true,
            false,
        ),
        (
            "non-string model",
            br#"{"model":42,"messages":[]}"#,
            None,
            true,
            false,
        ),
        (
            "router shim key",
            br#"{"model":"gpt-4o","__busbar_gemini_json_array":true,"messages":[]}"#,
            Some("gpt-4o"),
            true,
            true,
        ),
        (
            "escaped top key flags router shim",
            br#"{"mod\u0065l":"gpt-4o","messages":[]}"#,
            None,
            true,
            true,
        ),
        (
            "duplicate top-level key",
            br#"{"model":"gpt-4o","model":"gpt-4o-mini","messages":[]}"#,
            Some("gpt-4o-mini"),
            true,
            false,
        ),
        (
            "duplicate nested key",
            br#"{"model":"gpt-4o","messages":[{"role":"user","role":"assistant","content":"hi"}]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "nested cache_control",
            br#"{"model":"gpt-4o","messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "top-level prompt_cache_key",
            br#"{"model":"gpt-4o","prompt_cache_key":"k1","messages":[]}"#,
            Some("gpt-4o"),
            true,
            false,
        ),
        (
            "non-object root array",
            br#"[{"model":"gpt-4o"}]"#,
            None,
            true,
            false,
        ),
    ];

    for &(name, doc, want_model, want_non_stream, want_shim) in cases {
        let idx = validate_and_index(doc).expect("valid JSON in case");
        let fast = validate_openai_request_fast(doc).expect("fast scan accepts valid JSON");
        assert_eq!(fast.span, idx.span, "{name}: span mismatch");
        assert_eq!(fast.object, idx.object, "{name}: object mismatch");
        assert_eq!(
            fast.unique_keys, idx.unique_keys,
            "{name}: unique_keys mismatch"
        );
        assert_eq!(
            fast.may_carry_cache_controls, idx.may_carry_cache_controls,
            "{name}: may_carry_cache_controls mismatch"
        );
        let got_model = fast
            .plain_model
            .map(|(s, e)| std::str::from_utf8(&doc[s..e]).expect("utf8 model"));
        assert_eq!(got_model, want_model, "{name}: plain_model mismatch");
        assert_eq!(
            fast.non_streaming, want_non_stream,
            "{name}: non_streaming mismatch"
        );
        assert_eq!(
            fast.may_have_router_shim, want_shim,
            "{name}: may_have_router_shim mismatch"
        );
    }

    for invalid in EDGES.iter().copied().chain([b"{\"a\":1".as_slice()]) {
        assert_eq!(
            validate_openai_request_fast(invalid).is_some(),
            validate_and_index(invalid).is_some(),
            "edge parity mismatch on {:?}",
            String::from_utf8_lossy(invalid)
        );
    }
}

#[test]
fn governed_length_switch_matches_dialect_table() {
    use crate::dialect::{DIALECTS, NEVER_FORWARDED};
    use crate::exchange::attempt::{governed, governed_table_ref};

    for &name in DIALECTS
        .iter()
        .flat_map(|d| d.governed_headers.iter())
        .chain(NEVER_FORWARDED.iter())
    {
        assert!(governed(name), "missing governed header: {name}");
        assert_eq!(governed(name), governed_table_ref(name));
        let upper = name.to_ascii_uppercase();
        assert_eq!(governed(&upper), governed_table_ref(&upper));
    }
    for len in 0..=30 {
        let probe = "x".repeat(len);
        assert_eq!(
            governed(&probe),
            governed_table_ref(&probe),
            "length {len} non-governed probe mismatch"
        );
    }
    for extra in [
        "content-type",
        "user-agent",
        "accept",
        "x-request-id",
        "x-trace-id",
        "x-custom-header-value",
        "x-goog-unknown",
        "x-amz-unknown-header",
        "openai-beta",
    ] {
        assert_eq!(
            governed(extra),
            governed_table_ref(extra),
            "non-governed header mismatch: {extra}"
        );
    }
}

#[test]
fn emit_fast_openai_headers_matches_head_plan_emit() {
    use crate::codec::egress_prep::LaneCaps;
    use crate::codec::registry::PROTO_OPENAI;
    use crate::exchange::arrive::arrive;
    use crate::exchange::attempt::{build_for_lane, emit_fast_openai_headers, StreamIntent};
    use crate::exchange::shaping::Lane;

    let lane = Lane {
        model: "gpt-4o".to_owned(),
        provider: "openai".to_owned(),
        dialect: PROTO_OPENAI,
        path: None,
        path_base: None,
        options: Vec::new(),
        upstream_model: None,
        default_max_tokens: None,
        context_max: None,
        reasoning: false,
        prompt_caching: false,
        caps: LaneCaps::default(),
        error_map: foldhash::HashMap::default(),
        statics: &[],
        invoke: false,
    };

    let mut wide: Vec<(String, Vec<u8>)> = (0..36)
        .map(|i| (format!("X-Wide-{i}"), format!("v{i}").into_bytes()))
        .collect();
    wide.push((
        "Content-Type".to_owned(),
        b"application/json; charset=utf-8".to_vec(),
    ));
    wide.push(("Content-Type".to_owned(), b"text/plain".to_vec()));
    wide.push(("Authorization".to_owned(), b"Bearer secret".to_vec()));
    wide.push(("Accept".to_owned(), b"*/*".to_vec()));
    let wide_refs: Vec<(&str, &[u8])> = wide
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();

    let header_sets: &[&[(&str, &[u8])]] = &[
        &[],
        &[("content-type", b"application/json")],
        &[
            ("Content-Type", b"application/json; charset=utf-8"),
            ("Content-Type", b"application/json"),
            ("User-Agent", b"my-sdk/2.0"),
            ("Accept", b"*/*"),
            ("Authorization", b"Bearer sk-secret"),
            ("OpenAI-Organization", b"org-123"),
            ("X-Trace-Id", b"abc"),
            ("x-trace-id", b"def"),
        ],
        wide_refs.as_slice(),
    ];

    let body = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#;
    for &headers in header_sets {
        let raw_fields: Vec<(&[u8], &[u8])> =
            headers.iter().map(|&(k, v)| (k.as_bytes(), v)).collect();
        let mut arrived =
            arrive("POST", "/v1/chat/completions", &raw_fields, body, &()).expect("arrives");
        let built = build_for_lane(
            HOST,
            &mut arrived,
            StreamIntent::default(),
            &lane,
            false,
            4096,
            [0; 4],
            4 * 1024 * 1024,
        )
        .expect("builds");

        let mut expected = Vec::new();
        built
            .emit_fields(&lane, &raw_fields, |k, v| {
                expected.push((k.to_owned(), v.to_vec()));
                Ok::<(), std::convert::Infallible>(())
            })
            .expect("infallible");

        let mut actual = Vec::new();
        emit_fast_openai_headers(headers.iter().copied(), |k, v| {
            actual.push((k.to_owned(), v.to_vec()));
            Ok::<(), std::convert::Infallible>(())
        })
        .expect("infallible");

        assert_eq!(actual, expected, "header emission mismatch for {headers:?}");
    }
}

#[path = "fix1_llm_guards.rs"]
mod fix1_llm_guards;
