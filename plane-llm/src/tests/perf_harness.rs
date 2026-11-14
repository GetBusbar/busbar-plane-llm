//! The plane's per-request cost, measured: allocations, bytes allocated and wall time per served
//! exchange on the hot paths (arrive, attempt build, whole answer, streamed relay and streamed
//! translation). Each scenario prints one line; `BUSBAR_PERF_ITERS` raises the iteration count for a
//! timing run (`cargo test --release --lib perf_harness -- --nocapture`) and `BUSBAR_PERF_ONLY`
//! keeps the scenarios whose name holds it (a profile of one path); `BUSBAR_PERF_TRACE` prints each
//! scenario's allocating call sites (a debug build names them best); the default keeps the
//! ordinary test run cheap. Every scenario also asserts the answer it measures is a success.

use super::{FORWARD_ALLOCATED_BYTES, FORWARD_ALLOCATIONS};
use crate::codec::cells::CodecHost;
use crate::exchange::attempt::{build, stream_intent};
use crate::exchange::reply::{At, Reply, ReplyCtx};
use crate::exchange::shaping::Shaping;
use crate::exchange::{arrive::arrive, handler_of};
use std::cell::Cell;
use std::time::Instant;

struct PerfHost;

impl CodecHost for PerfHost {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }
    fn wall_clock_now(&self) -> Option<u64> {
        None
    }
}

const HOST: &dyn CodecHost = &PerfHost;

const AT: At = At {
    now_s: 1_752_000_000,
    elapsed_ms: Some(1),
};

fn shaping() -> Shaping {
    Shaping::from_settings(&serde_json::json!({
        "providers": {
            "oai": { "protocol": "openai", "base_url": "https://openai.invalid" },
            "ant": { "protocol": "anthropic", "base_url": "https://anthropic.invalid" }
        },
        "models": {
            "gpt-4o": { "provider": "oai" },
            "claude": { "provider": "ant" }
        },
        "pools": { "p": { "members": ["gpt-4o"] }, "q": { "members": ["claude"] } }
    }))
    .expect("a well-formed generation reads")
}

fn iters() -> usize {
    std::env::var("BUSBAR_PERF_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
}

/// Run `f` `iters` times after a warm-up; print allocations, bytes and p50/p99 nanoseconds per run.
fn measure(name: &str, mut f: impl FnMut()) {
    if std::env::var("BUSBAR_PERF_ONLY").is_ok_and(|only| !name.contains(&only)) {
        return;
    }
    f();
    let n = iters();
    let mut times = Vec::with_capacity(n);
    let mut min_allocs = u64::MAX;
    let mut min_bytes = usize::MAX;
    for _ in 0..n {
        let a0 = FORWARD_ALLOCATIONS.with(Cell::get);
        let b0 = FORWARD_ALLOCATED_BYTES.with(Cell::get);
        let t0 = Instant::now();
        f();
        let dt = t0.elapsed().as_nanos();
        let a = FORWARD_ALLOCATIONS.with(|c| c.get() - a0);
        let b = FORWARD_ALLOCATED_BYTES.with(|c| c.get() - b0);
        times.push(dt);
        min_allocs = min_allocs.min(a);
        min_bytes = min_bytes.min(b);
    }
    if std::env::var("BUSBAR_PERF_TRACE").is_ok() {
        for (site, n) in super::allocation_sites(&mut f).iter().take(40) {
            println!("  {n:5} {site}");
        }
    }
    times.sort_unstable();
    let p = |q: f64| times[((times.len() as f64 - 1.0) * q) as usize];
    println!(
        "perf {name}: allocs={min_allocs} bytes={min_bytes} p50_ns={} p99_ns={} iters={n}",
        p(0.5),
        p(0.99)
    );
}

/// One served exchange: arrival, attempt, and the far end's answer fed in `pieces`.
fn exchange(
    shaping: &Shaping,
    pool: &str,
    member: &str,
    body: &[u8],
    far_head: &[(&[u8], &[u8])],
    pieces: &[&[u8]],
) -> (u16, usize) {
    exchange_at(
        "/v1/chat/completions",
        shaping,
        pool,
        member,
        body,
        far_head,
        pieces,
    )
}

/// [`exchange`] for a caller of the dialect `target` names.
fn exchange_at(
    target: &str,
    shaping: &Shaping,
    pool: &str,
    member: &str,
    body: &[u8],
    far_head: &[(&[u8], &[u8])],
    pieces: &[&[u8]],
) -> (u16, usize) {
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    let arrived =
        arrive("POST", target, caller, body, shaping).expect("the caller's request arrives");
    let far = build(HOST, &arrived, caller, shaping, pool, member).expect("the attempt is written");
    assert!(!far.body.is_empty());
    let lane = shaping.lane(member).expect("the member's lane");
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane,
        intent: handler_of(&arrived)
            .map(|h| stream_intent(h, arrived.parsed.as_ref()))
            .unwrap_or_default(),
        passthrough: false,
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
    };
    let mut reply = Reply::new(HOST, &ctx, 200, far_head);
    let mut status = 0;
    let mut out = 0;
    for (i, p) in pieces.iter().enumerate() {
        let last = i + 1 == pieces.len();
        let piece = reply.feed(HOST, &ctx, p, last, AT);
        if let Some(h) = &piece.head {
            status = h.status;
        }
        out += piece.bytes.len();
        if last {
            assert!(piece.done);
            assert!(piece.fault.is_none(), "{:?}", piece.fault);
        }
    }
    (status, out)
}

const JSON_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
const SSE_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"text/event-stream")];

const OPENAI_WHOLE: &[u8] = br#"{"id":"chatcmpl-gate","object":"chat.completion","created":0,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

const ANTHROPIC_WHOLE: &[u8] = br#"{"content":[{"text":"Hello there, this is a reply.","type":"text"}],"id":"msg_01GOLDENGOLDENGOLDENGOLD","model":"claude","role":"assistant","stop_reason":"end_turn","stop_sequence":null,"type":"message","usage":{"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"input_tokens":20,"output_tokens":10}}"#;

const TOOLS_REQUEST: &[u8] = br#"{"max_tokens":2048,"messages":[{"content":[{"text":"Weather in Paris?","type":"text"}],"role":"user"},{"content":[{"text":"Checking.","type":"text"}],"role":"assistant","tool_calls":[{"function":{"arguments":"{\"city\":\"Paris\"}","name":"get_weather"},"id":"toolu_01AAA","type":"function"}]},{"content":"18C sunny","role":"tool","tool_call_id":"toolu_01AAA"},{"content":"plain string result","role":"tool","tool_call_id":"toolu_01AAA"}],"model":"POOL","parallel_tool_calls":false,"stream":STREAM,"tool_choice":{"function":{"name":"get_weather"},"type":"function"},"tools":[{"function":{"description":"Get weather","name":"get_weather","parameters":{"properties":{"city":{"type":"string"}},"required":["city"],"type":"object"}},"type":"function"}]}"#;

fn tools_request(pool: &str, stream: bool) -> Vec<u8> {
    std::str::from_utf8(TOOLS_REQUEST)
        .expect("utf-8")
        .replace("POOL", pool)
        .replace("STREAM", if stream { "true" } else { "false" })
        .into_bytes()
}

/// An OpenAI chat stream of `n` text deltas, its stop, its usage chunk and its terminator.
fn openai_stream(n: usize) -> Vec<u8> {
    let chunk = |delta: &str, finish: &str| {
        format!(
            "data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",\"choices\":[{{\"index\":0,\"delta\":{delta},\"finish_reason\":{finish}}}]}}\n\n"
        )
    };
    let mut s = chunk(r#"{"role":"assistant","content":""}"#, "null");
    for i in 0..n {
        s += &chunk(&format!(r#"{{"content":"tok{i} "}}"#), "null");
    }
    s += &chunk("{}", r#""stop""#);
    s += "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n";
    s += "data: [DONE]\n\n";
    s.into_bytes()
}

/// An Anthropic messages stream of `n` text deltas.
fn anthropic_stream(n: usize) -> Vec<u8> {
    let mut s = String::from(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":11,\"output_tokens\":1}}}\n\n\
         event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    );
    for i in 0..n {
        s += &format!(
            "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"tok{i} \"}}}}\n\n"
        );
    }
    s += "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
          event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":7}}\n\n\
          event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    s.into_bytes()
}

/// Split a stream into its SSE frames, one far-end piece per frame (a transport read per event).
fn frames(stream: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i + 1 < stream.len() {
        if stream[i] == b'\n' && stream[i + 1] == b'\n' {
            out.push(&stream[start..i + 2]);
            start = i + 2;
            i += 2;
        } else {
            i += 1;
        }
    }
    if start < stream.len() {
        out.push(&stream[start..]);
    }
    out
}

const STREAM_DELTAS: usize = 200;

#[test]
fn perf_hot_paths() {
    let shaping = shaping();
    let plain = br#"{"model":"p","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;
    let plain_q = br#"{"model":"q","messages":[{"role":"user","content":"hi"}],"max_tokens":16}"#;

    measure("whole openai>openai plain", || {
        let r = exchange(&shaping, "p", "gpt-4o", plain, JSON_HEAD, &[OPENAI_WHOLE]);
        assert_eq!(r.0, 200);
    });
    let tools_p = tools_request("p", false);
    measure("whole openai>openai tools", || {
        let r = exchange(
            &shaping,
            "p",
            "gpt-4o",
            &tools_p,
            JSON_HEAD,
            &[OPENAI_WHOLE],
        );
        assert_eq!(r.0, 200);
    });
    measure("whole openai>anthropic plain", || {
        let r = exchange(
            &shaping,
            "q",
            "claude",
            plain_q,
            JSON_HEAD,
            &[ANTHROPIC_WHOLE],
        );
        assert_eq!(r.0, 200);
    });
    let tools_q = tools_request("q", false);
    measure("whole openai>anthropic tools", || {
        let r = exchange(
            &shaping,
            "q",
            "claude",
            &tools_q,
            JSON_HEAD,
            &[ANTHROPIC_WHOLE],
        );
        assert_eq!(r.0, 200);
    });

    let oai = openai_stream(STREAM_DELTAS);
    let oai_frames = frames(&oai);
    let stream_p = tools_request("p", true);
    measure("stream openai>openai 200 deltas", || {
        let r = exchange(&shaping, "p", "gpt-4o", &stream_p, SSE_HEAD, &oai_frames);
        assert_eq!(r.0, 200);
        assert!(r.1 > 0);
    });
    let ant = anthropic_stream(STREAM_DELTAS);
    let ant_frames = frames(&ant);
    let stream_q = tools_request("q", true);
    measure("stream openai>anthropic 200 deltas", || {
        let r = exchange(&shaping, "q", "claude", &stream_q, SSE_HEAD, &ant_frames);
        assert_eq!(r.0, 200);
        assert!(r.1 > 0);
    });

    let anthropic_caller =
        br#"{"model":"p","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    measure("stream anthropic>openai 200 deltas", || {
        let r = exchange_at(
            "/v1/messages",
            &shaping,
            "p",
            "gpt-4o",
            anthropic_caller,
            SSE_HEAD,
            &oai_frames,
        );
        assert_eq!(r.0, 200);
        assert!(r.1 > 0);
    });

    // The request side alone: arrive and build, for the request/attempt split of the costs above.
    let caller: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];
    measure("arrive openai tools", || {
        let a =
            arrive("POST", "/v1/chat/completions", caller, &tools_q, &shaping).expect("arrives");
        std::hint::black_box(a);
    });
    let arrived_p =
        arrive("POST", "/v1/chat/completions", caller, &tools_p, &shaping).expect("arrives");
    measure("build openai>openai tools", || {
        let f = build(HOST, &arrived_p, caller, &shaping, "p", "gpt-4o").expect("built");
        std::hint::black_box(f);
    });
    let arrived_q =
        arrive("POST", "/v1/chat/completions", caller, &tools_q, &shaping).expect("arrives");
    measure("build openai>anthropic tools", || {
        let f = build(HOST, &arrived_q, caller, &shaping, "q", "claude").expect("built");
        std::hint::black_box(f);
    });
}
