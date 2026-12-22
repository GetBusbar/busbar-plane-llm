// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! What a reply keeps and what it states: a buffered crossing answer builds no tree of the caller's
//! request, a committed answer lets go of the request body, a hot lane stays cached while a dropped
//! instance's lanes do not, and a generation the far end finished is never billed as a silent zero.

use std::sync::Arc;

use crate::common::TestHost;
use crate::exchange::arrive::{arrive, dom_count};
use crate::exchange::attempt::intent_of;
use crate::exchange::reply::{At, Reply, ReplyCtx, Verdict};
use crate::exchange::shaping::Lane;
use crate::plane::lane::{LaneCache, Params, TargetView};

const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

const JSON_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

/// A whole chat answer: 11 input and 7 output tokens.
const CHAT_ANSWER: &str = concat!(
    r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"m1","#,
    r#""choices":[{"index":0,"message":{"role":"assistant","content":"Hello"},"#,
    r#""finish_reason":"stop"}],"#,
    r#""usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}"#,
);

/// A whole messages answer: 17 input and 9 output tokens.
const MESSAGES_ANSWER: &str = concat!(
    r#"{"id":"msg_1","type":"message","role":"assistant","model":"m1","#,
    r#""content":[{"type":"text","text":"Hello"}],"stop_reason":"end_turn","#,
    r#""stop_sequence":null,"usage":{"input_tokens":17,"output_tokens":9}}"#,
);

const CHAT_WHOLE: &str = concat!(
    r#"{"model":"m1","#,
    r#""messages":[{"role":"user","content":"hi"}]}"#,
);

const MESSAGES_WHOLE: &str = concat!(
    r#"{"model":"m1","max_tokens":64,"#,
    r#""messages":[{"role":"user","content":"hi"}]}"#,
);

fn lane(dialect: &'static str) -> Lane {
    Lane {
        model: "m1".into(),
        provider: "p".into(),
        dialect,
        path: None,
        path_base: None,
        options: Vec::new(),
        upstream_model: None,
        default_max_tokens: None,
        context_max: None,
        reasoning: false,
        prompt_caching: false,
        caps: Default::default(),
        error_map: Default::default(),
        statics: &[],
        invoke: false,
    }
}

/// One buffered crossing answer, as the caller reads it.
struct Crossed {
    /// Trees of the caller's request built while the answer was written.
    builds: usize,
    /// Whether the arrival holds such a tree afterwards.
    holds_tree: bool,
    text: String,
}

/// `request` arrives at `target`; the member of `far` answers it whole with `answer`.
fn cross(target: &str, request: &str, far: &'static str, answer: &str) -> Crossed {
    let arrived = arrive("POST", target, JSON_HEAD, request.as_bytes(), &())
        .unwrap_or_else(|d| panic!("{target}: refused {d:?}"));
    let lane = lane(far);
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane: &lane,
        intent: intent_of(&arrived),
        caller_owned: false,
        translate_cap: crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT,
    };
    dom_count::reset();
    let mut reply = Reply::new(HOST, &ctx, 200, JSON_HEAD);
    let piece = reply.feed(HOST, &ctx, answer.as_bytes(), true, At::default());
    let text = String::from_utf8_lossy(&piece.bytes).into_owned();
    assert_eq!(piece.verdict, Verdict::Ok, "{target} from {far}: {text}");
    assert!(piece.done, "{target} from {far}");
    Crossed {
        builds: dom_count::builds(),
        holds_tree: arrived.has_dom_tree(),
        text,
    }
}

#[test]
fn a_buffered_chat_answer_from_anthropic_builds_no_request_tree() {
    let read = cross(
        "/v1/chat/completions",
        CHAT_WHOLE,
        "anthropic",
        MESSAGES_ANSWER,
    );
    assert!(read.text.contains("Hello"), "{}", read.text);
    assert_eq!(read.builds, 0, "the reply decoded the caller's request");
    assert!(!read.holds_tree, "the reply left a tree of the request");
}

#[test]
fn a_buffered_messages_answer_from_openai_builds_no_request_tree() {
    let read = cross("/v1/messages", MESSAGES_WHOLE, "openai", CHAT_ANSWER);
    assert!(read.text.contains("Hello"), "{}", read.text);
    assert_eq!(read.builds, 0, "the reply decoded the caller's request");
    assert!(!read.holds_tree, "the reply left a tree of the request");
}

/// A stream synthesized from a whole answer needs one fact of the request: the usage opt-in.
#[test]
fn a_synthesized_chat_stream_reads_its_usage_opt_in_without_a_request_tree() {
    for (options, opted_in) in [
        (r#""stream_options":{"include_usage":true},"#, true),
        (r#""stream_options":{"include_usage":false},"#, false),
        ("", false),
    ] {
        let request = format!(
            r#"{{"model":"m1","stream":true,{options}"messages":[{{"role":"user","content":"hi"}}]}}"#
        );
        let read = cross(
            "/v1/chat/completions",
            &request,
            "anthropic",
            MESSAGES_ANSWER,
        );
        assert!(read.text.contains("data: "), "{}", read.text);
        assert_eq!(
            read.text.contains(r#""prompt_tokens":17"#),
            opted_in,
            "{options}: {}",
            read.text
        );
        assert_eq!(read.builds, 0, "{options}: the request was decoded");
        assert!(!read.holds_tree, "{options}: a tree of the request is left");
    }
}

/// A Responses answer mirrors the settings of the request it answers, never its prompt.
#[test]
fn a_buffered_responses_answer_still_echoes_the_settings_it_was_asked_with() {
    let read = cross(
        "/v1/responses",
        r#"{"model":"m1","instructions":"be brief","input":"the whole prompt"}"#,
        "anthropic",
        MESSAGES_ANSWER,
    );
    assert!(
        read.text.contains(r#""instructions":"be brief""#),
        "{}",
        read.text
    );
    assert!(!read.text.contains("the whole prompt"), "{}", read.text);
}

fn cached(cache: &LaneCache, member: &str) -> Arc<Lane> {
    let view = TargetView {
        protocol: "openai",
        member,
        base_path: "",
        upstream: "o",
        provider: "{}",
        params: Params::default(),
    };
    cache
        .get_or_build(&view, "openai", "m1")
        .expect("a servable member")
}

/// The hot route is asked for between every cold one, past what the instance's own cache holds: it is
/// parsed once and its lane is never copied.
#[test]
fn a_hot_lane_is_never_evicted_by_colder_ones() {
    let cache = LaneCache::default();
    let hot = cached(&cache, "hot");
    for n in 0..300 {
        let _ = cached(&cache, &format!("cold-{n}"));
        assert!(
            Arc::ptr_eq(&hot, &cached(&cache, "hot")),
            "the hot lane was replaced after {} colder ones",
            n + 1
        );
    }
}

/// A rotation wider than sixteen routes reads the same lanes on every turn.
#[test]
fn a_wide_rotation_of_routes_shares_one_lane_each() {
    let cache = LaneCache::default();
    let members: Vec<String> = (0..48).map(|n| format!("m-{n}")).collect();
    let first: Vec<Arc<Lane>> = members.iter().map(|m| cached(&cache, m)).collect();
    for _ in 0..3 {
        for (member, lane) in members.iter().zip(&first) {
            assert!(
                Arc::ptr_eq(lane, &cached(&cache, member)),
                "{member}: parsed or copied again"
            );
        }
    }
}

/// A reload drops the old instance and its cache: this thread's next fill lets its lanes go too.
#[test]
fn a_dropped_cache_leaves_no_lane_on_the_thread() {
    let old = LaneCache::default();
    let stale: Vec<_> = (0..8)
        .map(|n| Arc::downgrade(&cached(&old, &format!("m-{n}"))))
        .collect();
    drop(old);
    let reloaded = LaneCache::default();
    let _fresh = cached(&reloaded, "m-0");
    for (n, lane) in stale.iter().enumerate() {
        assert!(
            lane.upgrade().is_none(),
            "m-{n}: a lane of the dropped instance is still held"
        );
    }
}

/// The same contract through the linked plugin image, as core drives it. Core's calling side is the
/// sdk's `host` feature, which this crate enables as `golden`.
#[cfg(feature = "golden")]
mod door {
    use std::sync::Arc;

    use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
    use busbar_plugin_sdk::ffi::image::Admitted;
    use busbar_plugin_sdk::host::Host;
    use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
    use busbar_plugin_sdk::host_side::lend::{Lendable, Offer, Owner};
    use busbar_plugin_sdk::plane::{
        pack, slot, tag as ptag, Marker, PlaneReq, RefusalRec, Target, CALLER_HOLDER, FROM_CORE,
        FROM_UPSTREAM, P_BODY, P_CLIENT_GONE, P_END, P_EXHAUSTED, P_HEAD, RQ_BODY_HELD,
    };
    use busbar_plugin_sdk::records::{tag, Records, Reply, U32Rec, Writer};
    use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

    use super::{CHAT_ANSWER, CHAT_WHOLE, MESSAGES_ANSWER, MESSAGES_WHOLE};
    use crate::describe::id;
    use crate::ledger::{LU_TRUNCATED, LU_UNREADABLE};

    const MONO_NS: u64 = 1_000_000_000;
    const MAX_OUT: usize = 1 << 20;

    const JSON: &str = "application/json";
    const SSE: &str = "text/event-stream";

    const DEFAULTS: &str = "{}";
    /// A translation cap of 1 KiB.
    const SMALL_CAP: &str = r#"{"limits":{"request_body_max_bytes":1024}}"#;

    struct FixedCrypto;

    struct FixedStream;

    impl StreamDigest for FixedStream {
        fn update(&mut self, _data: &[u8]) {}
        fn finish(self: Box<Self>) -> CryptoOut {
            CryptoOut::written(32, |dst| {
                dst.fill(0x5a);
                Ok(())
            })
        }
    }

    impl HostCrypto for FixedCrypto {
        fn crypto(_r: &Req<'_>) -> CryptoOut {
            CryptoOut::written(32, |dst| {
                dst.fill(0x5a);
                Ok(())
            })
        }
        fn random(out: &mut [u8]) -> Result<(), u32> {
            out.fill(0x33);
            Ok(())
        }
        fn hmac_sha256_parts(_key: &[u8], _parts: &[&[u8]]) -> Result<[u8; 32], u32> {
            Ok([0x5a; 32])
        }
        fn digest_stream(_alg: u32) -> Result<Box<dyn StreamDigest>, u32> {
            Ok(Box::new(FixedStream))
        }
    }

    static HOST: Host = host::<FixedCrypto>();

    fn open_instance(settings: &str) -> Arc<Instance<Marker>> {
        let image = Admitted::linked(&crate::PLUGIN).expect("linked image");
        let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
        match image.open::<Marker>(&HOST, settings.as_bytes().to_vec(), 0, &mut lease) {
            OpenAnswer::Done(Status::OK, Some(inst)) => Arc::new(inst),
            _ => panic!("expected clean open"),
        }
    }

    fn head_bytes(status: u32, content_type: &str) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod(
            tag::H_STATUS,
            &U32Rec {
                value: status,
                _r: 0,
            },
        )
        .expect("status");
        r.put_pair(tag::PAIR, "content-type", content_type.as_bytes())
            .expect("pair");
        r.as_bytes().to_vec()
    }

    fn refusal_bytes(status: u32, text: &str) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod_tail(
            ptag::REFUSAL,
            &RefusalRec { status, code: 0 },
            text.as_bytes(),
        )
        .expect("refusal");
        r.as_bytes().to_vec()
    }

    /// One crossing: it must answer OK; what it answered.
    fn call_out(f: impl FnOnce(&mut OutLease) -> Status) -> Vec<u8> {
        let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
        let status = f(&mut lease);
        assert_eq!(status, Status::OK);
        lease.with_answer(<[u8]>::to_vec)
    }

    /// Memory core lends past the `request` call.
    struct Lent(Vec<u8>);

    impl Lendable for Lent {
        fn lent(&self) -> &[u8] {
            &self.0
        }
    }

    /// One request and every member core walks it to.
    struct Exchange {
        session: Session<Marker>,
        attempts: u32,
        /// Every answer the far ends' pieces and core's notices got, in order.
        answers: Vec<Vec<u8>>,
    }

    impl Exchange {
        fn open(settings: &str, route: u32, path: &str, body: &[u8], flags: u32) -> Self {
            let inst = open_instance(settings);
            let headers = [Pair {
                name: Str::new("content-type"),
                value: Bytes::new(b"application/json"),
            }];
            let req = PlaneReq {
                route,
                flags,
                auth: CALLER_HOLDER,
                _r: 0,
                method: Str::new("POST"),
                path: Str::new(path),
                query: Str::new(""),
                headers: Slice::new(&headers),
                identity: Bytes::new(&[]),
                request_id: 7,
                carrier: 0,
                work: Str::new(""),
                ticket_record: Bytes::new(&[]),
            };
            let mut session = None;
            call_out(|lease| {
                pack::request(MONO_NS, &req, Bytes::new(body), |call| {
                    let (status, opened) = inst.open_session(slot::request, call, lease);
                    session = opened;
                    status
                })
            });
            Exchange {
                session: session.expect("session opened"),
                attempts: 0,
                answers: Vec::new(),
            }
        }

        fn chat(settings: &str) -> Self {
            Self::open(
                settings,
                id::CHAT,
                "/v1/chat/completions",
                CHAT_WHOLE.as_bytes(),
                0,
            )
        }

        fn messages() -> Self {
            Self::open(
                DEFAULTS,
                id::MESSAGES,
                "/v1/messages",
                MESSAGES_WHOLE.as_bytes(),
                0,
            )
        }

        /// Core walks to a member that speaks `far`: it is dialled with a body, written out or named as the
        /// caller's own (`UP_BODY_UNCHANGED`).
        fn dial(&mut self, far: &str) {
            self.attempts += 1;
            let target = Target {
                attempt: self.attempts,
                flags: 0,
                protocol: Str::new(far),
                member: Str::new("m1"),
                base_path: Str::new(""),
                upstream: Str::new("o"),
                provider: Str::new("{}"),
                params: Slice::new(&[]),
                admission: Bytes::new(&[]),
            };
            let written = call_out(|lease| {
                pack::upstream(MONO_NS, &target, |call| {
                    self.session.call(slot::upstream, call, lease)
                })
            });
            assert_eq!(count(&written, ptag::ATTEMPT), 0, "{far}: declined");
            let bodies = count(&written, ptag::UP_BODY) + count(&written, ptag::UP_BODY_UNCHANGED);
            assert_eq!(bodies, 1, "{far}: no body sent");
        }

        fn piece(&mut self, from: u32, flags: u32, bytes: &[u8]) -> Vec<u8> {
            let answer = call_out(|lease| {
                pack::piece(MONO_NS, from, 0, flags, Bytes::new(bytes), |call| {
                    self.session.call(slot::piece, call, lease)
                })
            });
            self.answers.push(answer.clone());
            answer
        }

        fn head(&mut self, status: u32, content_type: &str) -> Vec<u8> {
            let head = head_bytes(status, content_type);
            self.piece(FROM_UPSTREAM, P_HEAD, &head)
        }

        /// A whole far-end answer: its head, its body in small pieces, its end with the last one.
        fn answer(&mut self, status: u32, body: &str) {
            self.head(status, JSON);
            let mut rest = body.as_bytes();
            while rest.len() > 700 {
                let (part, later) = rest.split_at(700);
                self.piece(FROM_UPSTREAM, P_BODY, part);
                rest = later;
            }
            self.piece(FROM_UPSTREAM, P_BODY | P_END, rest);
        }

        /// How many records of `wanted` the exchange answered in all.
        fn stated(&self, wanted: u16) -> usize {
            self.answers.iter().map(|a| count(a, wanted)).sum()
        }

        /// What core bills for `class`: the last total stated for it on the whole request.
        fn billed(&self, class: &str) -> Option<u64> {
            self.answers
                .iter()
                .flat_map(|answer| rows(answer))
                .filter(|(name, _)| name == class)
                .map(|(_, total)| total)
                .next_back()
        }

        /// The input and output tokens core bills.
        fn tokens(&self) -> (Option<u64>, Option<u64>) {
            (self.billed("input"), self.billed("output"))
        }

        /// Every LEDGER_UNREAD reason stated.
        fn marks(&self) -> Vec<u8> {
            self.answers.iter().flat_map(|a| marks(a)).collect()
        }
    }

    fn count(answer: &[u8], wanted: u16) -> usize {
        Records::new(answer)
            .map(|r| r.expect("framed record"))
            .filter(|r| r.tag == wanted)
            .count()
    }

    /// The LEDGER rows of `answer`, in order.
    fn rows(answer: &[u8]) -> Vec<(String, u64)> {
        Records::new(answer)
            .map(|r| r.expect("framed record"))
            .filter(|r| r.tag == tag::LEDGER)
            .map(|r| {
                let (total, class) = r.body.split_at(8);
                (
                    String::from_utf8(class.to_vec()).expect("class name"),
                    u64::from_le_bytes(total.try_into().expect("total")),
                )
            })
            .collect()
    }

    fn marks(answer: &[u8]) -> Vec<u8> {
        Records::new(answer)
            .map(|r| r.expect("framed record"))
            .filter(|r| r.tag == tag::LEDGER_UNREAD)
            .map(|r| r.body[0])
            .collect()
    }

    const fn whole(tokens: u64) -> Option<u64> {
        Some(tokens * 1_000_000)
    }

    const CHAT_STREAM: &str = concat!(
        r#"{"model":"m1","stream":true,"#,
        r#""messages":[{"role":"user","content":"hi"}]}"#,
    );

    /// One content chunk of a chat stream.
    const CHAT_DELTA: &str = concat!(
        r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"m1","#,
        r#""choices":[{"index":0,"delta":{"role":"assistant","content":"Hello"},"#,
        r#""finish_reason":null}]}"#,
        "\n\n",
    );

    const CHAT_TAIL: &str = concat!(
        r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"m1","#,
        r#""choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        "\n\n",
        r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"m1","#,
        r#""choices":[],"usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}"#,
        "\n\ndata: [DONE]\n\n",
    );

    const MESSAGE_START: &str = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","#,
        r#""role":"assistant","model":"m1","content":[],"stop_reason":null,"stop_sequence":null,"#,
        r#""usage":{"input_tokens":11,"output_tokens":1}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"#,
        r#""content_block":{"type":"text","text":""}}"#,
        "\n\n",
    );

    const MESSAGE_TAIL: &str = concat!(
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"#,
        r#""delta":{"type":"text_delta","text":"Hello"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn","#,
        r#""stop_sequence":null},"usage":{"output_tokens":7}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );

    /// A generation the far end reports as failed, 10 input and 5 output tokens in.
    const COHERE_ERROR: &str = concat!(
        r#"{"id":"c-1","finish_reason":"ERROR","#,
        r#""message":{"role":"assistant","content":[{"type":"text","text":"x"}]},"#,
        r#""usage":{"tokens":{"input_tokens":10,"output_tokens":5}}}"#,
    );

    /// A finished chat answer no other dialect can be written from: 7 input and 3 output tokens.
    const NO_CHOICES: &str = concat!(
        r#"{"id":"chatcmpl-2","object":"chat.completion","created":1,"model":"m1","#,
        r#""choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
    );

    const NO_CHOICES_NO_USAGE: &str = concat!(
        r#"{"id":"chatcmpl-2","object":"chat.completion","created":1,"model":"m1","#,
        r#""choices":[]}"#,
    );

    /// A messages answer several times [`SMALL_CAP`], its members after the text in `tail`.
    fn large_message(tail: &str) -> String {
        let text = "x".repeat(4096);
        format!(
            r#"{{"id":"msg_1","type":"message","role":"assistant","model":"m1","content":[{{"type":"text","text":"{text}"}}],"stop_reason":"end_turn","stop_sequence":null{tail}}}"#
        )
    }

    /// The body core lent past the call is given back with the first byte of the caller's answer, not
    /// with the stream's end.
    #[test]
    fn a_committed_stream_releases_the_lent_request_body() {
        for (far, opening, tail) in [
            ("openai", CHAT_DELTA, CHAT_TAIL),
            ("anthropic", MESSAGE_START, MESSAGE_TAIL),
        ] {
            let owner = Arc::new(Lent(CHAT_STREAM.as_bytes().to_vec()));
            let offer = Offer::set(Arc::clone(&owner) as Owner);
            let mut exchange = Exchange::open(
                DEFAULTS,
                id::CHAT,
                "/v1/chat/completions",
                owner.lent(),
                RQ_BODY_HELD,
            );
            drop(offer);
            exchange.dial(far);
            exchange.head(200, SSE);
            assert_eq!(
                Arc::strong_count(&owner),
                2,
                "{far}: another member may still be written from the body"
            );

            let opened = exchange.piece(FROM_UPSTREAM, P_BODY, opening.as_bytes());
            assert_eq!(count(&opened, ptag::RESPOND), 1, "{far}: the answer began");
            assert_eq!(count(&opened, ptag::END), 0, "{far}: the answer goes on");
            assert_eq!(
                Arc::strong_count(&owner),
                1,
                "{far}: the request body is pinned beside the open stream"
            );

            exchange.piece(FROM_UPSTREAM, P_BODY | P_END, tail.as_bytes());
            assert_eq!(exchange.stated(ptag::END), 1, "{far}: the stream ends");
            assert_eq!(exchange.tokens(), (whole(11), whole(7)), "{far}");
        }
    }

    /// Until the caller's answer begins core may walk on, and the next member is written from the body.
    #[test]
    fn a_retryable_failure_keeps_the_request_body_for_the_next_attempt() {
        let owner = Arc::new(Lent(CHAT_WHOLE.as_bytes().to_vec()));
        let offer = Offer::set(Arc::clone(&owner) as Owner);
        let mut exchange = Exchange::open(
            DEFAULTS,
            id::CHAT,
            "/v1/chat/completions",
            owner.lent(),
            RQ_BODY_HELD,
        );
        drop(offer);
        exchange.dial("anthropic");
        exchange.answer(
            503,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert_eq!(exchange.stated(ptag::ATTEMPT), 1, "the walk goes on");
        assert_eq!(exchange.stated(ptag::RESPOND), 0, "nothing was answered");
        assert_eq!(Arc::strong_count(&owner), 2, "the body is still needed");

        exchange.dial("openai");
        exchange.answer(200, CHAT_ANSWER);
        assert_eq!(exchange.stated(ptag::END), 1);
        assert_eq!(exchange.tokens(), (whole(11), whole(7)));
        assert_eq!(
            Arc::strong_count(&owner),
            1,
            "an ended answer still pins the request body"
        );
    }

    /// An answer past the translation cap is refused, and the tokens it reports at its end are billed.
    #[test]
    fn an_over_cap_answer_states_the_usage_it_reported() {
        let mut exchange = Exchange::chat(SMALL_CAP);
        exchange.dial("anthropic");
        exchange.answer(
            200,
            &large_message(r#","usage":{"input_tokens":17,"output_tokens":9}"#),
        );
        assert_eq!(exchange.stated(ptag::RESPOND), 1, "the caller is refused");
        assert_eq!(exchange.stated(ptag::END), 1);
        assert_eq!(exchange.tokens(), (whole(17), whole(9)));
        assert!(exchange.marks().is_empty(), "the usage was read");
    }

    #[test]
    fn an_over_cap_answer_without_usage_is_marked_truncated_once() {
        let mut exchange = Exchange::chat(SMALL_CAP);
        exchange.dial("anthropic");
        exchange.answer(200, &large_message(""));
        assert_eq!(exchange.stated(ptag::RESPOND), 1, "the caller is refused");
        assert_eq!(exchange.marks(), [LU_TRUNCATED], "never a silent zero");
    }

    #[test]
    fn an_untranslatable_answer_states_the_usage_it_reported() {
        let mut exchange = Exchange::messages();
        exchange.dial("openai");
        exchange.answer(200, NO_CHOICES);
        assert_eq!(exchange.stated(ptag::ATTEMPT), 1, "the walk goes on");
        assert_eq!(exchange.stated(ptag::RESPOND), 0, "nothing was answered");
        assert_eq!(exchange.tokens(), (whole(7), whole(3)));
        assert!(exchange.marks().is_empty(), "the usage was read");
    }

    #[test]
    fn an_untranslatable_answer_without_usage_is_marked_unreadable_once() {
        let mut exchange = Exchange::messages();
        exchange.dial("openai");
        exchange.answer(200, NO_CHOICES_NO_USAGE);
        exchange.dial("openai");
        exchange.answer(200, NO_CHOICES_NO_USAGE);
        assert_eq!(exchange.stated(ptag::ATTEMPT), 2);
        assert_eq!(exchange.marks(), [LU_UNREADABLE], "one mark for the unit");
    }

    /// Core keeps the last total stated for a class over the whole request, so the attempt that serves it
    /// must not take the place of the ones that failed before it.
    #[test]
    fn a_failover_keeps_the_usage_of_the_attempt_that_failed() {
        let mut exchange = Exchange::chat(DEFAULTS);
        exchange.dial("cohere");
        exchange.answer(200, COHERE_ERROR);
        assert_eq!(exchange.stated(ptag::ATTEMPT), 1, "the walk goes on");
        assert_eq!(exchange.tokens(), (whole(10), whole(5)));

        exchange.dial("openai");
        exchange.answer(200, CHAT_ANSWER);
        assert_eq!(exchange.stated(ptag::END), 1);
        assert_eq!(exchange.tokens(), (whole(10 + 11), whole(5 + 7)));
        assert!(exchange.marks().is_empty(), "every usage was read");
    }

    #[test]
    fn a_long_walk_sums_the_usage_of_every_attempt() {
        let mut exchange = Exchange::messages();
        exchange.dial("cohere");
        exchange.answer(200, COHERE_ERROR);
        exchange.dial("openai");
        exchange.answer(200, NO_CHOICES);
        exchange.dial("anthropic");
        exchange.answer(200, MESSAGES_ANSWER);
        assert_eq!(exchange.stated(ptag::ATTEMPT), 2);
        assert_eq!(exchange.stated(ptag::END), 1);
        assert_eq!(exchange.tokens(), (whole(10 + 7 + 17), whole(5 + 3 + 9)));
    }

    #[test]
    fn a_walk_that_ends_on_a_failure_keeps_the_usage_of_every_attempt() {
        let mut exchange = Exchange::messages();
        exchange.dial("cohere");
        exchange.answer(200, COHERE_ERROR);
        exchange.dial("openai");
        exchange.answer(200, NO_CHOICES);
        let refusal = refusal_bytes(502, "every member failed");
        let last = exchange.piece(FROM_CORE, P_EXHAUSTED, &refusal);
        assert_eq!(count(&last, ptag::RESPOND), 1, "the last failure is read");
        assert_eq!(exchange.tokens(), (whole(10 + 7), whole(5 + 3)));
    }

    #[test]
    fn a_caller_gone_between_attempts_still_owes_the_failed_one() {
        let mut exchange = Exchange::chat(DEFAULTS);
        exchange.dial("cohere");
        exchange.answer(200, COHERE_ERROR);
        let gone = exchange.piece(FROM_CORE, P_CLIENT_GONE, &[]);
        assert_eq!(count(&gone, ptag::RESPOND), 0);
        assert_eq!(exchange.tokens(), (whole(10), whole(5)));
        assert!(exchange.marks().is_empty(), "its usage was read");
    }
}
