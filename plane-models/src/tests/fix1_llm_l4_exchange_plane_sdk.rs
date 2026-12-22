// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The exchange, the settings migration, the log sink and the native session: what an attempt sends,
//! what a cut or exhausted walk answers, and what a run owes when it ends.

use std::sync::{Arc, Mutex};

use crate::common::tree::{self, JsonValueTrait};
use crate::common::TestHost;
use crate::exchange::arrive::{arrive, Arrived};
use crate::exchange::attempt::{build, intent_of, relay_request, FarRequest};
use crate::exchange::project::project;
use crate::exchange::reply::{At, Fault, Reply, ReplyCtx, Unread};
use crate::exchange::shaping::{Lane, Shaping};
use crate::options::Precedence;
use crate::plane::lane::{of_target, shaping_of, Params, TargetView};
use crate::sdk::log::{with_test_hook, CapturedEvent, TestHook, LEVEL_WARN};
use crate::sdk::secret_json::SecretJson;
use crate::settings::Settings;

const HOST: &dyn crate::codec::cells::CodecHost = &TestHost;

pub(crate) const CAP: usize = crate::codec::cells::TRANSLATE_BODY_MAX_BYTES_DEFAULT;

type Fields<'a> = Vec<(&'a [u8], &'a [u8])>;

pub(crate) const JSON_HEAD: &[(&[u8], &[u8])] = &[(b"content-type", b"application/json")];

pub(crate) const CHAT_WHOLE: &str = r#"{"model":"m1","messages":[{"role":"user","content":"hi"}]}"#;

/// A whole chat answer.
pub(crate) const CHAT_ANSWER: &str = concat!(
    r#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"m1","#,
    r#""choices":[{"index":0,"message":{"role":"assistant","content":"Hello"},"#,
    r#""finish_reason":"stop"}],"#,
    r#""usage":{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}"#,
);

pub(crate) fn shaping() -> Shaping {
    Shaping::from_settings(&serde_json::json!({
        "providers": {
            "oai": { "protocol": "openai", "base_url": "https://api.example" }
        },
        "models": {
            "gpt": { "provider": "oai" },
            "gpt-alias": { "provider": "oai", "upstream_model": "gpt-4o" }
        },
        "pools": { "p": { "members": ["gpt"] } }
    }))
    .expect("reads")
}

pub(crate) fn lane(dialect: &'static str) -> Lane {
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

pub(crate) fn head<'a>(pairs: &[(&'a str, &'a str)]) -> Fields<'a> {
    pairs
        .iter()
        .map(|(name, value)| (name.as_bytes(), value.as_bytes()))
        .collect()
}

pub(crate) fn arrived(target: &str, fields: &[(&[u8], &[u8])], body: &str) -> Arrived {
    arrive("POST", target, fields, body.as_bytes(), &())
        .unwrap_or_else(|declined| panic!("{target}: refused {declined:?}"))
}

/// The far request of a chat body sent with `fields` to `member`.
pub(crate) fn sent(fields: &[(&[u8], &[u8])], body: &str, member: &str) -> FarRequest {
    let arrived = arrived("/v1/chat/completions", fields, body);
    build(HOST, &arrived, fields, &shaping(), "p", member)
        .unwrap_or_else(|refusal| panic!("{body}: refused {refusal:?}"))
}

fn values<'a>(request: &'a FarRequest, name: &str) -> Vec<&'a [u8]> {
    request
        .fields
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_slice())
        .collect()
}

pub(crate) fn reply_ctx<'a>(
    arrived: &'a Arrived,
    lane: &'a Lane,
    translate_cap: usize,
) -> ReplyCtx<'a> {
    ReplyCtx {
        arrived,
        lane,
        intent: intent_of(arrived),
        caller_owned: false,
        translate_cap,
    }
}

/// Every WARN event `f` writes on this thread.
fn warned(f: impl FnOnce()) -> Vec<CapturedEvent> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let hook: TestHook = Arc::new(move |event: &CapturedEvent| {
        sink.lock().expect("the event list").push(event.clone());
    });
    with_test_hook(LEVEL_WARN, hook, f);
    let mut events = seen.lock().expect("the event list");
    std::mem::take(&mut *events)
}

// ---- The attempt's target ----

/// The target of a chat request with `caller_query` on a member whose static path is `/fixed` and whose
/// provider entry sets `api-version`.
fn fixed_target(caller_query: &str, forced: bool) -> String {
    let view = TargetView {
        protocol: "openai",
        member: "wire-model",
        base_path: "",
        upstream: "member-a",
        provider: r#"{"api-version":"provider"}"#,
        params: Params::read([("path", &b"/fixed"[..])]),
    };
    let mut lane = of_target(&view, "openai", "alias").expect("a servable member");
    if forced {
        lane.options[0].precedence = Precedence::Forced;
    }
    let arrived = arrived(
        &format!("/v1/chat/completions{caller_query}"),
        JSON_HEAD,
        r#"{"model":"alias","messages":[{"role":"user","content":"hi"}]}"#,
    );
    build(
        HOST,
        &arrived,
        JSON_HEAD,
        &shaping_of(lane, &Settings::default()),
        "pool",
        "member-a",
    )
    .expect("a prepared attempt")
    .target
}

#[test]
fn a_callers_query_key_in_another_case_replaces_the_providers_default() {
    assert_eq!(
        fixed_target("?API-VERSION=caller", false),
        "/fixed?API-VERSION=caller"
    );
}

#[test]
fn a_forced_query_option_replaces_every_spelling_of_its_name() {
    assert_eq!(
        fixed_target("?%24api-version=a&API-VERSION=b&extra=1", true),
        "/fixed?extra=1&api-version=provider"
    );
}

// ---- The attempt's body ----

#[test]
fn a_multipart_body_whose_model_cannot_be_rewritten_is_refused() {
    let shaping = shaping();
    let lane = shaping.lane("gpt-alias").expect("the renamed lane");
    let duplicate = concat!(
        "--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nx\r\n",
        "--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ny\r\n--B--\r\n",
    );
    let refusal = relay_request(
        lane.shape(),
        "multipart/form-data; boundary=B",
        duplicate.as_bytes(),
    )
    .expect_err("the far end would read a model the route did not choose");
    assert_eq!(refusal.status, 400);
}

#[test]
fn a_stream_member_that_is_no_boolean_is_refused() {
    for stream in ["1", r#""true""#] {
        let body = format!(r#"{{"model":"gpt","stream":{stream},"messages":[]}}"#);
        let arrived = arrived("/v1/chat/completions", JSON_HEAD, &body);
        let refusal = build(HOST, &arrived, JSON_HEAD, &shaping(), "p", "gpt")
            .expect_err("a far end that streams it would report no usage");
        assert_eq!(refusal.status, 400, "{stream}");
    }
}

#[test]
fn a_request_asked_for_its_usage_is_not_the_callers_own_bytes() {
    let body = r#"{"model":"gpt","stream":true,"messages":[]}"#;
    let request = sent(JSON_HEAD, body, "gpt");
    assert_ne!(&request.body[..], body.as_bytes(), "the opt-in was written");
    assert!(!request.pristine, "an edited body is stated as untouched");
}

// ---- The attempt's head ----

#[test]
fn a_repeated_content_type_goes_out_once() {
    let repeated = [
        ("content-type", "application/json"),
        ("content-type", "text/plain"),
    ];
    let request = sent(&head(&repeated), CHAT_WHOLE_GPT, "gpt");
    assert_eq!(
        values(&request, "content-type"),
        [b"application/json".as_slice()]
    );

    // Enough fields that the head is laid out through its map.
    let names: Vec<String> = (0..40).map(|n| format!("x-filler-{n:02}")).collect();
    let mut many = head(&repeated);
    many.extend(names.iter().map(|n| (n.as_bytes(), b"v".as_slice())));
    let request = sent(&many, CHAT_WHOLE_GPT, "gpt");
    assert_eq!(
        values(&request, "content-type"),
        [b"application/json".as_slice()],
        "a large head"
    );
    assert_eq!(values(&request, "x-filler-39"), [b"v".as_slice()]);
}

pub(crate) const CHAT_WHOLE_GPT: &str =
    r#"{"model":"gpt","messages":[{"role":"user","content":"hi"}]}"#;

// ---- The reply ----

/// The far end's 200 is not the answer of a body that never came whole: nothing was sent yet, so the
/// caller reads the failure, and the attempt states the fault it states today.
#[test]
fn a_whole_answer_cut_before_its_head_left_is_a_502() {
    let arrived = arrived("/v1/chat/completions", JSON_HEAD, CHAT_WHOLE);
    let lane = lane("openai");
    let ctx = reply_ctx(&arrived, &lane, CAP);
    let half = &CHAT_ANSWER.as_bytes()[..CHAT_ANSWER.len() / 2];
    for (fed, reason) in [
        (None, "pre-first-byte-transport"),
        (Some(half), "mid-body-transport"),
    ] {
        let mut reply = Reply::new(HOST, &ctx, 200, JSON_HEAD);
        if let Some(part) = fed {
            let held = reply.feed(HOST, &ctx, part, false, At::default());
            assert!(held.head.is_none(), "{reason}: the head is held");
            assert!(held.bytes.is_empty(), "{reason}: the body is held");
        }
        let cut = reply.cut(HOST, &ctx, true);
        assert_eq!(cut.fault, Some(Fault::Transient(reason)));
        assert_eq!(cut.unread, Some(Unread::Truncated), "{reason}");
        assert!(cut.done, "{reason}");
        let status = cut.head.as_ref().map(|h| h.status);
        assert_eq!(status, Some(502), "{reason}");
        let text = String::from_utf8_lossy(&cut.bytes).into_owned();
        assert!(!text.contains("chatcmpl-1"), "{reason}: {text}");
        let error = tree::read_str(&text);
        assert!(error["error"]["message"].is_str(), "{reason}: {text}");
    }
}

// ---- The hook projection ----

/// One arrival is projected as one attempt: a drop is said once, not once per item.
#[test]
fn projecting_many_reasoning_items_warns_once() {
    let mut input: Vec<String> = (0..50)
        .map(|n| {
            format!(
                r#"{{"type":"reasoning","id":"rs_{n}","summary":[{{"type":"summary_text","text":"t"}}]}}"#
            )
        })
        .collect();
    input.push(r#"{"type":"message","role":"user","content":"hi"}"#.to_owned());
    let body = format!(r#"{{"model":"m1","input":[{}]}}"#, input.join(","));
    let arrived = arrived("/v1/responses", JSON_HEAD, &body);
    let events = warned(|| {
        let view = project(&arrived);
        assert!(view.text_chars > 0, "the prompt was read");
    });
    let drops = events
        .iter()
        .filter(|e| e.message.contains("reasoning input item `id`"))
        .count();
    assert!(drops <= 1, "{drops} warnings for one request");
}

// ---- The log sink ----

/// Text of a caller or a far end in a log event stays on its line.
#[test]
fn a_logged_value_cannot_start_a_line_of_its_own() {
    for hostile in [
        "a\nWARN forged",
        "a\r\nWARN forged",
        "a\u{1b}[2KWARN forged",
        "a\u{2028}WARN forged",
        "a\u{2029}WARN forged",
    ] {
        let events = warned(|| {
            crate::plane_warn!(name = %hostile, "x");
            crate::plane_warn!("the far end said {}", hostile);
        });
        assert_eq!(events.len(), 2, "{hostile:?}");
        for event in &events {
            for text in event
                .fields
                .iter()
                .map(|(_, value)| value)
                .chain([&event.message])
            {
                assert!(
                    !text.contains(['\n', '\r', '\u{1b}', '\u{2028}', '\u{2029}']),
                    "{hostile:?} was written as {text:?}"
                );
            }
        }
        assert_eq!(events[0].fields.len(), 1);
        assert!(events[0].fields[0].1.contains("WARN forged"));
        assert!(events[1].message.contains("WARN forged"));
    }
}

// ---- Secret JSON ----

pub(crate) fn secret(text: &str) -> SecretJson {
    SecretJson::from_secure(busbar_plugin_sdk::secure::SecureVec::from(text.as_bytes()))
        .expect("one JSON document")
}

#[test]
fn secret_documents_of_one_canonical_text_are_equal() {
    let overridden = secret(r#"{"a":[[1]],"a":1}"#);
    let plain = secret(r#"{"a":1}"#);
    assert_eq!(overridden.as_json(), plain.as_json());
    assert_eq!(overridden, plain);
    assert_ne!(plain, secret(r#"{"a":2}"#));
}

// ---- The settings migration ----

fn rewritten(bag: &serde_json::Value) -> serde_json::Value {
    let bag = serde_json::to_vec(bag).expect("a bag");
    let settled = crate::migrate::settle(&bag).expect("settles");
    let written = settled.write_back.expect("an older bag is written back");
    serde_json::from_slice(&written).expect("a JSON bag")
}

/// A pool renamed by the conversion is still the pool another one falls back to.
#[test]
fn a_renamed_pool_is_renamed_where_a_pool_falls_back_to_it() {
    let block = serde_json::json!({
        "models": {"haiku": {"provider": "anthropic"}},
        "fast": {"members": ["haiku"], "on_exhausted": {"fallback_pool": "webhooks"}},
        "webhooks": {"members": ["haiku"]}
    });
    let format_4 = serde_json::json!({
        "format": 4,
        "pools": {
            "models": {"haiku": {"provider": "anthropic"}},
            "fast": {"members": ["haiku"], "on_exhausted": {"fallback_pool": "webhooks"}},
            "webhooks": {"members": ["haiku"]}
        }
    });
    for bag in [block, format_4] {
        let written = rewritten(&bag);
        assert_eq!(
            written["webhooks_pool"]["members"],
            serde_json::json!(["haiku"]),
            "{written}"
        );
        assert_eq!(
            written["fast"]["on_exhausted"]["fallback_pool"], "webhooks_pool",
            "{written}"
        );
    }
}

#[test]
fn a_renamed_pool_that_names_itself_names_its_new_self() {
    let written = rewritten(&serde_json::json!({
        "models": {"haiku": {"provider": "anthropic"}},
        "webhooks": {"members": ["haiku"], "on_exhausted": {"fallback_pool": "webhooks"}}
    }));
    assert_eq!(
        written["webhooks_pool"]["on_exhausted"]["fallback_pool"], "webhooks_pool",
        "{written}"
    );
}

/// The sessions through the linked plugin image, as core drives them. Core's calling side is the sdk's
/// `host` feature, which this crate enables as `golden`.
#[cfg(feature = "golden")]
pub(crate) mod door {
    use std::sync::Arc;

    use busbar_plugin_sdk::fail::{fact::FACT_UNSENT, unsent::UN_NO_ATTEMPT};
    use busbar_plugin_sdk::ffi::host::{Instance, OpenAnswer, OutLease, Session};
    use busbar_plugin_sdk::ffi::image::Admitted;
    use busbar_plugin_sdk::host::{Ctx, Host, HostFns};
    use busbar_plugin_sdk::host_side::entry;
    use busbar_plugin_sdk::host_side::host_vt::{host, CryptoOut, HostCrypto, Req, StreamDigest};
    use busbar_plugin_sdk::plane::{
        pack, slot, tag as ptag, CommitRec, CommittedRec, LookupHit, Marker, PlaneReq, RefusalRec,
        Respond, StoreRec, Target, WorkAns, CALLER_HOLDER, FROM_CORE, FROM_UPSTREAM, P_BODY,
        P_COMMITTED, P_END, P_ERROR, P_EXHAUSTED, P_HEAD, P_LOOKUP, P_WORK, RQ_RECOVERY, WORK_LIVE,
    };
    use busbar_plugin_sdk::records::{commit, tag, Rec, RecPutRec, Records, Reply, U32Rec, Writer};
    use busbar_plugin_sdk::types::{Bytes, Pair, Slice, Status, Str};

    use crate::describe::id;

    const WALL_NS: u64 = 1_767_225_600_000_000_000;
    const MONO_NS: u64 = 1_000_000_000;
    const MAX_OUT: usize = 1 << 20;

    const DEFAULTS: &str = "{}";
    const INTERACTIONS: &str = concat!(
        r#"{"format":5,"models":{"gem":{"provider":"p2"}},"interactions":{"models":{"#,
        r#""gem":{"account_namespace":"acct","pricing_modes":["standard"]}}}}"#,
    );
    /// The key of the public row of the one interaction the tests name.
    const PUBLIC_KEY: &str = "ix/interaction-1";
    /// The commit an index publication is answered under.
    const CHECK_INDEX: u32 = 3;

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

    extern "C" fn fixed_now(_: Ctx<'_>) -> u64 {
        WALL_NS
    }

    extern "C" fn fixed_mono(_: Ctx<'_>) -> u64 {
        MONO_NS
    }

    const BASE: Host = host::<FixedCrypto>();
    static HOST: Host = Host::new(
        0,
        HostFns {
            now: Some(fixed_now),
            mono: Some(fixed_mono),
            ..*BASE.fns()
        },
    );

    fn open_instance(settings: &str) -> Arc<Instance<Marker>> {
        let image = Admitted::linked(&crate::PLUGIN).expect("linked image");
        let mut lease = OutLease::new(vec![0; MAX_OUT], MAX_OUT).expect("out lease");
        match image.open::<Marker>(&HOST, settings.as_bytes().to_vec(), 0, &mut lease) {
            OpenAnswer::Done(Status::OK, Some(inst)) => Arc::new(inst),
            _ => panic!("expected clean open"),
        }
    }

    /// One crossing inside an entry, as core makes it (the host serves randomness and digests only
    /// there): it must answer OK; what it answered.
    fn call_out(f: impl FnOnce(&mut OutLease) -> Status) -> Vec<u8> {
        let mut block = vec![0; MAX_OUT];
        entry::guard_fixed(0, 1, &mut block, |lease| {
            let status = f(lease);
            assert_eq!(status, Status::OK);
            lease.with_answer(<[u8]>::to_vec)
        })
        .expect("an entry")
    }

    // ---- What core and the far end say ----

    fn head_bytes(status: u32) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod(
            tag::H_STATUS,
            &U32Rec {
                value: status,
                _r: 0,
            },
        )
        .expect("status");
        r.put_pair(tag::PAIR, "content-type", b"application/json")
            .expect("pair");
        r.as_bytes().to_vec()
    }

    /// Core's refusal, with the reason no attempt of the walk sent its request when `unsent`.
    fn refusal_bytes(status: u32, text: &str, unsent: bool) -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod_tail(
            ptag::REFUSAL,
            &RefusalRec { status, code: 0 },
            text.as_bytes(),
        )
        .expect("refusal");
        if unsent {
            r.put_fact(FACT_UNSENT, u64::from(UN_NO_ATTEMPT))
                .expect("fact");
        }
        r.as_bytes().to_vec()
    }

    /// Core's answer to one WORK: the live run `run-1`.
    fn work_bytes(target: Option<&str>) -> Vec<u8> {
        let mut nested = Reply::new();
        nested.put_text(ptag::WK_REF, "run-1").expect("reference");
        if let Some(target) = target {
            nested.put_text(ptag::WK_TARGET, target).expect("target");
        }
        let mut r = Reply::new();
        r.put_pod_tail(
            ptag::WORK_ANS,
            &WorkAns {
                check: 1,
                status: 0,
                state: WORK_LIVE,
                _r: 0,
            },
            nested.as_bytes(),
        )
        .expect("work answer");
        r.as_bytes().to_vec()
    }

    /// Core's hits for the lookups of one answer, in their order.
    fn hit_bytes(rows: &[(String, String)]) -> Vec<u8> {
        let mut r = Reply::new();
        for (lookup, (key, value)) in rows.iter().enumerate() {
            r.put_pod_tail(
                ptag::LOOKUP_HIT,
                &LookupHit {
                    lookup: u32::try_from(lookup).expect("few lookups"),
                    key_len: u32::try_from(key.len()).expect("a short key"),
                },
                &[key.as_bytes(), value.as_bytes()].concat(),
            )
            .expect("hit");
        }
        r.as_bytes().to_vec()
    }

    fn applied_bytes() -> Vec<u8> {
        let mut r = Reply::new();
        r.put_pod(
            ptag::COMMITTED,
            &CommittedRec {
                check: CHECK_INDEX,
                outcome: commit::APPLIED,
                failed: 0,
                status: 0,
            },
        )
        .expect("committed");
        r.as_bytes().to_vec()
    }

    // ---- What the plane answers ----

    fn records(answer: &[u8], wanted: u16) -> impl Iterator<Item = Rec<'_>> + '_ {
        Records::new(answer)
            .map(|r| r.expect("framed record"))
            .filter(move |r| r.tag == wanted)
    }

    pub(crate) fn count(answer: &[u8], wanted: u16) -> usize {
        records(answer, wanted).count()
    }

    /// The statuses `answer` responds to the caller with.
    pub(crate) fn statuses(answer: &[u8]) -> Vec<u32> {
        records(answer, ptag::RESPOND)
            .map(|r| r.pod_tail::<Respond>().expect("respond").0.status)
            .collect()
    }

    /// `tail` as a key of `len` bytes and the value after it.
    fn keyed(tail: &[u8], len: u32) -> (String, String) {
        let (key, value) = tail.split_at(usize::try_from(len).expect("a key length"));
        (
            String::from_utf8(key.to_vec()).expect("a text key"),
            String::from_utf8(value.to_vec()).expect("a text value"),
        )
    }

    /// The rows the COMMIT of `answer` writes.
    fn written(answer: &[u8]) -> Vec<(String, String)> {
        records(answer, ptag::COMMIT)
            .flat_map(|r| {
                let (_, ops) = r.pod_tail::<CommitRec>().expect("commit");
                records(ops, tag::REC_PUT)
            })
            .map(|r| {
                let (put, tail) = r.pod_tail::<RecPutRec>().expect("a written row");
                keyed(tail, put.key_len)
            })
            .collect()
    }

    fn says(answer: &[u8], text: &str) -> bool {
        answer.windows(text.len()).any(|w| w == text.as_bytes())
    }

    // ---- One exchange ----

    /// The member core walks to.
    #[derive(Clone, Copy)]
    struct Far {
        protocol: &'static str,
        member: &'static str,
        upstream: &'static str,
        provider: &'static str,
    }

    const OPENAI: Far = Far {
        protocol: "openai",
        member: "m1",
        upstream: "o",
        provider: "{}",
    };
    const ANTHROPIC: Far = Far {
        protocol: "anthropic",
        ..OPENAI
    };
    const GEM: Far = Far {
        protocol: "gemini",
        member: "gem",
        upstream: "g",
        provider: "{}",
    };
    /// A member whose provider entry does not read: the plane declines it.
    const UNREADABLE_GEM: Far = Far {
        provider: "[1]",
        ..GEM
    };

    /// What the caller, or core's recovery, asks.
    struct Asked<'a> {
        method: &'a str,
        route: u32,
        path: &'a str,
        flags: u32,
        work: &'a str,
        body: &'a str,
    }

    pub(crate) struct Exchange {
        session: Session<Marker>,
        attempts: u32,
        /// Every answer but the attempts' own requests, in order: the request's first.
        answers: Vec<Vec<u8>>,
    }

    impl Exchange {
        fn open(settings: &str, asked: &Asked<'_>) -> Self {
            let inst = open_instance(settings);
            let headers = [Pair {
                name: Str::new("content-type"),
                value: Bytes::new(b"application/json"),
            }];
            let req = PlaneReq {
                route: asked.route,
                flags: asked.flags,
                auth: CALLER_HOLDER,
                _r: 0,
                method: Str::new(asked.method),
                path: Str::new(asked.path),
                query: Str::new(""),
                headers: Slice::new(&headers),
                identity: Bytes::new(&[]),
                request_id: 7,
                carrier: 0,
                work: Str::new(asked.work),
                ticket_record: Bytes::new(&[]),
            };
            let mut session = None;
            let first = call_out(|lease| {
                pack::request(MONO_NS, &req, Bytes::new(asked.body.as_bytes()), |call| {
                    let (status, opened) = inst.open_session(slot::request, call, lease);
                    session = opened;
                    status
                })
            });
            Exchange {
                session: session.expect("session opened"),
                attempts: 0,
                answers: vec![first],
            }
        }

        /// A create whose run core opened: the next step is its first member.
        fn create() -> Self {
            let mut exchange = Self::open(
                INTERACTIONS,
                &Asked {
                    method: "POST",
                    route: id::INTERACTIONS,
                    path: "/v1beta/interactions",
                    flags: 0,
                    work: "",
                    body: r#"{"model":"gem","input":"Hello, world"}"#,
                },
            );
            assert_eq!(exchange.stated(ptag::WORK), 1, "the run is asked for");
            assert_eq!(exchange.stated(ptag::FORWARD), 1, "the walk is stated");
            exchange.piece(FROM_CORE, P_WORK, &work_bytes(None));
            assert_eq!(exchange.stated(ptag::STORE), 1, "the intent is recorded");
            exchange
        }

        /// Core walks to `far`; what the plane sends it.
        fn dial(&mut self, far: &Far) -> Vec<u8> {
            self.attempts += 1;
            let target = Target {
                attempt: self.attempts,
                flags: 0,
                protocol: Str::new(far.protocol),
                member: Str::new(far.member),
                base_path: Str::new(""),
                upstream: Str::new(far.upstream),
                provider: Str::new(far.provider),
                params: Slice::new(&[]),
                admission: Bytes::new(&[]),
            };
            call_out(|lease| {
                pack::upstream(MONO_NS, &target, |call| {
                    self.session.call(slot::upstream, call, lease)
                })
            })
        }

        /// [`Self::dial`] of a member the request is written for.
        fn send(&mut self, far: &Far) {
            let sent = self.dial(far);
            assert_eq!(count(&sent, ptag::ATTEMPT), 0, "{}: declined", far.protocol);
        }

        /// [`Self::dial`] of a member the plane will not send to.
        fn decline(&mut self, far: &Far) {
            let declined = self.dial(far);
            assert_eq!(count(&declined, ptag::ATTEMPT), 1, "{}: sent", far.protocol);
            assert_eq!(count(&declined, ptag::UP_BODY), 0, "{}", far.protocol);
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

        /// The far end's whole answer; what its last piece got.
        pub(crate) fn answer(&mut self, status: u32, body: &str) -> Vec<u8> {
            self.piece(FROM_UPSTREAM, P_HEAD, &head_bytes(status));
            self.piece(FROM_UPSTREAM, P_BODY | P_END, body.as_bytes())
        }

        fn exhausted(&mut self, status: u32, unsent: bool) -> Vec<u8> {
            let refusal = refusal_bytes(status, "every member failed", unsent);
            self.piece(FROM_CORE, P_EXHAUSTED, &refusal)
        }

        /// How many records of `wanted` the exchange answered in all.
        fn stated(&self, wanted: u16) -> usize {
            self.answers.iter().map(|a| count(a, wanted)).sum()
        }

        /// The keys stored with an expiry.
        fn expiring(&self) -> Vec<String> {
            self.answers
                .iter()
                .flat_map(|answer| records(answer, ptag::STORE))
                .filter_map(|r| {
                    let (store, tail) = r.pod_tail::<StoreRec>().expect("store");
                    (store.ttl_s != 0).then(|| keyed(tail, store.key_len).0)
                })
                .collect()
        }
    }

    /// The private key of the run a create opened: the host's randomness, in hex.
    fn created_key() -> String {
        format!("in/{}", "33".repeat(32))
    }

    /// The intent of the stored run.
    fn intent() -> String {
        "ab".repeat(32)
    }

    /// The stored run's row, naming its intent or, as an old public row does, leaving it out.
    fn row(names_intent: bool) -> String {
        let intent = if names_intent {
            format!(r#""intent":"{}","#, intent())
        } else {
            String::new()
        };
        format!(
            r#"{{"v":2,"model":"gem","upstream":"g","wire_model":"gem","account_namespace":"acct","pricing_mode":"standard","work":"run-1","id":"interaction-1",{intent}"content":"bound","state":"live"}}"#
        )
    }

    /// The stored run's public and private rows.
    fn rows(public_names_intent: bool) -> [(String, String); 2] {
        [
            (PUBLIC_KEY.to_owned(), row(public_names_intent)),
            (format!("in/{}", intent()), row(true)),
        ]
    }

    /// The refusal of a member the walk went past says nothing of the one that was dialled and failed.
    #[test]
    fn a_failed_dial_is_not_answered_with_an_earlier_members_refusal() {
        let mut exchange = Exchange::open(
            DEFAULTS,
            &Asked {
                method: "POST",
                route: id::MESSAGES,
                path: "/v1/messages",
                flags: 0,
                work: "",
                body: r#"{"model":"m1","max_tokens":0,"messages":[{"role":"user","content":"hi"}]}"#,
            },
        );
        exchange.decline(&OPENAI);
        exchange.send(&ANTHROPIC);
        let failed = refusal_bytes(502, "connect failed", false);
        exchange.piece(FROM_UPSTREAM, P_ERROR, &failed);
        let last = exchange.exhausted(503, false);
        assert_eq!(count(&last, ptag::RESPOND), 1, "the caller is answered");
        assert!(
            !says(&last, "egress.unrepresentable"),
            "the request was dialled, not refused unspent"
        );
    }

    /// A run core opened for a create is settled when the walk ends without an answer: nothing names it
    /// again. Whether a member was sent the request decides if its usage is unknown or none.
    #[test]
    fn an_exhausted_create_settles_its_run() {
        for (unsent, unread) in [(false, 1), (true, 0)] {
            let mut exchange = Exchange::create();
            exchange.send(&GEM);
            let last = exchange.exhausted(503, unsent);
            assert_eq!(statuses(&last), [503], "unsent={unsent}");
            assert_eq!(exchange.stated(ptag::RUN_USAGE), 1, "unsent={unsent}");
            assert_eq!(
                exchange.stated(tag::LEDGER_UNREAD),
                unread,
                "unsent={unsent}"
            );
        }
    }

    #[test]
    fn an_exhausted_create_answers_for_the_member_it_was_sent_to() {
        let mut exchange = Exchange::create();
        exchange.decline(&UNREADABLE_GEM);
        exchange.send(&GEM);
        let last = exchange.exhausted(502, false);
        assert_eq!(
            statuses(&last),
            [502],
            "the first member's refusal is stale"
        );
    }

    /// The private row of a create that started no run expires; it was stored without an expiry.
    #[test]
    fn a_failed_create_leaves_no_row_that_never_expires() {
        let mut refused = Exchange::create();
        refused.send(&GEM);
        let last = refused.answer(400, r#"{"error":{"code":400,"message":"no"}}"#);
        assert_eq!(statuses(&last), [400]);
        assert_eq!(refused.expiring(), [created_key()], "a refused create");

        let mut exhausted = Exchange::create();
        exhausted.send(&GEM);
        exhausted.exhausted(502, false);
        assert_eq!(exhausted.expiring(), [created_key()], "an exhausted create");
    }

    /// A DELETE the provider is about to be sent: both rows hold its reservation.
    pub(crate) fn reserved_delete() -> (Exchange, Vec<(String, String)>) {
        let mut exchange = Exchange::open(
            INTERACTIONS,
            &Asked {
                method: "DELETE",
                route: id::INTERACTION,
                path: "/v1beta/interactions/interaction-1",
                flags: 0,
                work: "",
                body: "",
            },
        );
        assert_eq!(exchange.stated(ptag::LOOKUP), 1, "the public row is read");
        let rows = rows(true);
        let read = exchange.piece(FROM_CORE, P_LOOKUP, &hit_bytes(&rows[..1]));
        assert_eq!(count(&read, ptag::LOOKUP), 2, "both rows are read");
        let armed = exchange.piece(FROM_CORE, P_LOOKUP, &hit_bytes(&rows));
        let reserved = written(&armed);
        assert_eq!(reserved.len(), 2, "both rows are reserved");
        assert!(reserved.iter().all(|(_, v)| v.contains("delete_intent")));
        exchange.piece(FROM_CORE, P_COMMITTED, &applied_bytes());
        exchange.send(&GEM);
        (exchange, reserved)
    }

    /// A provider that says no deleted nothing: the next DELETE, read or poll must find the run free.
    #[test]
    fn a_refused_delete_releases_its_reservation() {
        let (mut exchange, reserved) = reserved_delete();
        let refused = exchange.answer(429, r#"{"error":{"code":429,"message":"slow down"}}"#);
        assert_eq!(
            count(&refused, ptag::LOOKUP),
            2,
            "both reserved rows are read before the caller is answered"
        );
        assert!(statuses(&refused).is_empty(), "the answer is held");
        let released = exchange.piece(FROM_CORE, P_LOOKUP, &hit_bytes(&reserved));
        let released = written(&released);
        assert_eq!(released.len(), 2, "both rows are released");
        for (key, value) in &released {
            assert!(!value.contains("delete_intent"), "{key}: {value}");
        }
        let last = exchange.piece(FROM_CORE, P_COMMITTED, &applied_bytes());
        assert_eq!(statuses(&last), [429]);
    }

    /// An old public row leaves out the intent its private row holds: it is the same run, and its final
    /// settlement reaches both.
    #[test]
    fn a_final_settlement_reaches_a_public_row_without_an_intent() {
        let poll = format!("/_busbar/llm/interactions/{}", intent());
        for public_names_intent in [true, false] {
            let mut exchange = Exchange::open(
                INTERACTIONS,
                &Asked {
                    method: "GET",
                    route: id::RECOVERY,
                    path: &poll,
                    flags: RQ_RECOVERY,
                    work: "run-1",
                    body: "",
                },
            );
            let rows = rows(public_names_intent);
            exchange.piece(FROM_CORE, P_WORK, &work_bytes(Some(&poll)));
            exchange.piece(FROM_CORE, P_LOOKUP, &hit_bytes(&rows[1..]));
            exchange.send(&GEM);
            let read = exchange.answer(
                200,
                concat!(
                    r#"{"id":"interaction-1","model":"gem","status":"completed","steps":["#,
                    r#"{"type":"model_output","content":[{"type":"text","text":"Hello"}]}],"#,
                    r#""usage":{"total_input_tokens":12,"total_cached_tokens":0,"#,
                    r#""total_output_tokens":4,"total_thought_tokens":0,"#,
                    r#""total_tool_use_tokens":0,"total_tokens":16}}"#,
                ),
            );
            assert_eq!(count(&read, ptag::LOOKUP), 2, "the run is read as final");
            let settled = written(&exchange.piece(FROM_CORE, P_LOOKUP, &hit_bytes(&rows)));
            for (key, _) in &rows {
                assert!(
                    settled
                        .iter()
                        .any(|(k, v)| k == key && v.contains(r#""state":"final""#)),
                    "{key} stays live (public intent: {public_names_intent}): {settled:?}"
                );
            }
        }
    }
}
