//! SR5: a same-dialect passthrough builds no JSON tree (DOM) of the caller's body. The arrival
//! validates the body with one span scan (the same refusal set as the DOM read), reads the model and
//! the stream intent where they lie, and the attempt relays the caller's bytes with byte-level
//! splices only. A crossing attempt still reads the tree, once. Each case also pins the wire: the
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
    let pieces: Vec<&[u8]> = far.chunks(piece.max(1)).collect();
    for (i, bytes) in pieces.iter().enumerate() {
        let last = i + 1 == pieces.len();
        let p = reply.feed(HOST, &ctx, bytes, last, AT);
        if let Some(h) = p.head.as_ref() {
            status = h.status;
        }
        answered.extend_from_slice(&p.bytes);
        assert_eq!(p.done, last, "the answer ends on its last piece");
    }
    Wire {
        sent: attempt.body.to_vec(),
        answered,
        status,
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
    let cases: [(&str, &str, &[u8], &[u8], &str, &str, &[u8], &[u8]); 3] = [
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

/// A crossing attempt (openai caller, anthropic far end) still reads the caller's body as a tree,
/// exactly once for the whole forward (the arrival's tree is shared by the attempt and the reply).
#[test]
fn a_crossing_forward_builds_the_request_dom_once() {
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
        1,
        "a crossing forward reads the caller's body as a tree once"
    );
}
