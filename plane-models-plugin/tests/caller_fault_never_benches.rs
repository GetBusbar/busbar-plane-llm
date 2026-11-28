// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A CALLER'S FAULT NEVER BENCHES A HEALTHY MEMBER (site C66: pages/vs/litellm.astro): a malformed caller
//! request never ejects a healthy backend, and a provider's `Retry-After` floors the member's recovery.
//! Driven through the SDK's safe test host exactly as the kernel's session task drives the plane.
//!
//! The plane's half of that promise is the verdict it states for core's walk (ATTEMPT): core's breaker
//! counts a member's failure only on ATT_RETRY or ATT_HARD; ATT_RELAY is the caller's own answer and is
//! never counted against the member. So:
//! - a member answering 400 or 422 (the caller's request is malformed) is ATT_RELAY, class FC_CLIENT, no
//!   retry advice, and the caller reads the member's own answer; 100 of them in a row, and the next good
//!   request on the SAME member is served;
//! - the same check is shown able to fail: a member answering 500 is ATT_RETRY (it benches);
//! - a member answering 429 or 503 with `Retry-After: N` (delta-seconds, and the HTTP-date form RFC 9110
//!   section 10.2.3 allows, read against the plane's clock) states N as its retry advice, so core neither
//!   sends to nor probes it before N seconds have passed.
//!
//! Core's breaker cell and its admin health view are core's (the engine's real-binary suite holds them);
//! the caller-owned 401 case is R24's and R25's.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use busbar_plugin_sdk::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_sdk::records::Reply;
use busbar_plugin_sdk::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::encode_upstream_head;
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::PortError;

/// `describe::id` of `POST /v1/chat/completions`.
const CHAT: u32 = 2;
const CANONICAL: &[u8] = br#"{"format": 2}"#;
const JSON: &[(&str, &str)] = &[("content-type", "application/json")];
const MEMBER: &str = "oa-m";
const GOOD: &[u8] = br#"{"model":"oa-m","messages":[{"role":"user","content":"hi"}]}"#;
const ANSWER: &[u8] = br#"{"id":"chatcmpl-1","object":"chat.completion","created":1,"model":"oa-m","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4}}"#;

#[derive(Default)]
struct Told {
    status: Option<u16>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    up_body: bool,
    attempts: Vec<(u32, u32, u64)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::UpBody(_) => self.up_body = true,
            PlaneOut::Attempt {
                verdict,
                class,
                retry_after_s,
                ..
            } => self.attempts.push((verdict, class, retry_after_s)),
            _ => {}
        }
    }

    fn absorb(&mut self, other: Told) {
        self.status = self.status.or(other.status);
        self.body.extend_from_slice(&other.body);
        self.ended |= other.ended;
        self.attempts.extend(other.attempts);
    }
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

fn port() -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("caller_fault: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", CANONICAL)
        .unwrap_or_else(|error| panic!("caller_fault: open: {error:?}"))
}

fn pairs<'a>(head: &'a [(&'a str, &'a str)]) -> Vec<Pair<'a>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// One chat request to [`MEMBER`], answered `status` with `head` and `body`: everything the plane told core
/// from the arrival to the member's last piece.
fn call(port: &Arc<dyn PlanePort>, status: u16, head: &[(&str, &str)], body: &[u8]) -> Told {
    let heads = pairs(JSON);
    let req = PlaneIn {
        route: CHAT,
        flags: 0,
        auth: CALLER_HOLDER,
        method: "POST",
        path: "/v1/chat/completions",
        query: "",
        headers: &heads,
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut arrival = Told::default();
    let mut session: PlaneSession = port
        .request(&req, GOOD, &mut |out| arrival.take(out))
        .unwrap_or_else(|error| panic!("request: {}", why(&error)));
    assert!(arrival.forward, "the arrival is forwarded");
    let target = TargetIn {
        attempt: 0,
        flags: 0,
        protocol: "",
        member: MEMBER,
        base_path: "",
        upstream: MEMBER,
        provider: "{}",
        params: &[],
        admission: &[],
    };
    let mut told = Told::default();
    port.upstream(&mut session, &target, &mut |out| told.take(out))
        .unwrap_or_else(|error| panic!("upstream: {}", why(&error)));
    assert!(
        told.up_body && told.attempts.is_empty(),
        "the member is written to: {:?}",
        told.attempts
    );
    let mut bytes = Reply::new();
    encode_upstream_head(&mut bytes, status, &pairs(head), None, None).expect("a head fits");
    let mut answer = Told::default();
    for (flags, piece) in [
        (p::P_HEAD, bytes.as_bytes()),
        (p::P_BODY, body),
        (p::P_END, &[][..]),
    ] {
        let mut piece_told = Told::default();
        port.piece(
            &mut session,
            p::FROM_UPSTREAM,
            0,
            flags,
            piece,
            &mut |out| piece_told.take(out),
        )
        .unwrap_or_else(|error| panic!("piece: {}", why(&error)));
        answer.absorb(piece_told);
    }
    port.end(session, &mut |_| {})
        .unwrap_or_else(|error| panic!("end: {}", why(&error)));
    answer
}

/// Whether core's breaker counts this verdict against the member.
fn benches(verdict: u32) -> bool {
    verdict == p::ATT_RETRY || verdict == p::ATT_HARD
}

/// `count` malformed-request answers of `status` from [`MEMBER`]: the verdicts the plane stated, each
/// asserted the caller's own (never benching), then one good request on the same member served.
fn caller_faults_leave_the_member_serving(status: u16, count: usize) {
    let port = port();
    let error = format!(
        r#"{{"error":{{"message":"Invalid value for 'messages' ({status}).","type":"invalid_request_error","param":"messages","code":null}}}}"#
    );
    for i in 0..count {
        let answer = call(&port, status, JSON, error.as_bytes());
        assert_eq!(
            answer.attempts.len(),
            1,
            "{status} #{i}: one verdict: {:?}",
            answer.attempts
        );
        let (verdict, class, retry_after) = answer.attempts[0];
        assert!(
            !benches(verdict),
            "{status} #{i}: a malformed caller request benched the member (verdict {verdict}, class {class})"
        );
        assert_eq!(
            (verdict, class, retry_after),
            (p::ATT_RELAY, p::FC_CLIENT, 0),
            "{status} #{i}: the caller's own answer"
        );
        assert_eq!(answer.status, Some(status), "{status} #{i}");
        assert!(answer.ended, "{status} #{i}: the caller read it whole");
        assert_eq!(
            answer.body,
            error.as_bytes(),
            "{status} #{i}: the member's own answer, byte for byte"
        );
    }
    let good = call(&port, 200, JSON, ANSWER);
    assert!(good.attempts.is_empty(), "{:?}", good.attempts);
    assert_eq!(
        good.status,
        Some(200),
        "the same member serves the next good request"
    );
    assert_eq!(good.body, ANSWER);
}

/// 100 requests the member answers 400 or 422 (malformed by the caller), then one good request: served by
/// the same member, and no verdict ever benched it.
#[test]
fn a_hundred_malformed_requests_never_bench_the_member() {
    caller_faults_leave_the_member_serving(400, 50);
    caller_faults_leave_the_member_serving(422, 50);
}

/// The check above can fail: a member answering 500 is the member's fault, and benches it.
#[test]
fn a_server_fault_does_bench_the_member() {
    let port = port();
    let answer = call(
        &port,
        500,
        JSON,
        br#"{"error":{"message":"The server had an error.","type":"server_error","param":null,"code":null}}"#,
    );
    assert_eq!(answer.attempts.len(), 1, "{:?}", answer.attempts);
    let (verdict, class, _) = answer.attempts[0];
    assert!(
        benches(verdict),
        "a 500 benches the member: verdict {verdict}"
    );
    assert_eq!((verdict, class), (p::ATT_RETRY, p::FC_SERVER));
    assert_eq!(
        answer.status, None,
        "the caller reads nothing while core walks on"
    );
}

/// Delta-seconds: a 429 or 503 with `Retry-After: N` states N as its retry advice.
#[test]
fn a_retry_after_in_seconds_floors_the_members_recovery() {
    let port = port();
    for (status, class) in [(429, p::FC_RATE_LIMIT), (503, p::FC_SERVER)] {
        for seconds in ["1", "7", "120"] {
            let answer = call(
                &port,
                status,
                &[("content-type", "application/json"), ("retry-after", seconds)],
                br#"{"error":{"message":"slow down","type":"rate_limit_error","param":null,"code":null}}"#,
            );
            assert_eq!(answer.attempts.len(), 1, "{status}: {:?}", answer.attempts);
            let (verdict, stated_class, retry_after) = answer.attempts[0];
            assert_eq!(verdict, p::ATT_RETRY, "{status} {seconds}");
            assert_eq!(stated_class, class, "{status} {seconds}");
            assert_eq!(
                retry_after.to_string(),
                seconds,
                "{status}: Retry-After {seconds} is the member's floor"
            );
        }
    }
}

/// The days-from-civil inverse (Howard Hinnant's algorithm): the proleptic Gregorian date of a day count
/// since 1970-01-01.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).expect("a day");
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).expect("a month");
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// RFC 9110 IMF-fixdate of `unix` seconds: `Sun, 06 Nov 1994 08:49:37 GMT`.
fn imf_fixdate(unix: u64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = i64::try_from(unix / 86_400).expect("a day count");
    let secs = unix % 86_400;
    let (year, month, day) = civil(days);
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        DAYS[usize::try_from(days.rem_euclid(7)).expect("a weekday")],
        MONTHS[usize::try_from(month - 1).expect("a month")],
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

#[test]
fn the_imf_fixdate_writer_matches_rfc_9110s_example() {
    assert_eq!(imf_fixdate(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
}

/// The HTTP-date form uses the host's wall clock to report how many seconds remain until the date.
#[test]
fn a_retry_after_http_date_floors_the_members_recovery() {
    let port = port();
    const N: u64 = 120;
    let unix_seconds = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_secs()
    };
    for status in [429, 503] {
        let before = unix_seconds();
        let retry_at = before + N;
        let date = imf_fixdate(retry_at);
        let answer = call(
            &port,
            status,
            &[("content-type", "application/json"), ("retry-after", date.as_str())],
            br#"{"error":{"message":"slow down","type":"rate_limit_error","param":null,"code":null}}"#,
        );
        // The plane read the clock during the call, which may span several wall-clock seconds.
        let minimum = retry_at.saturating_sub(unix_seconds());
        assert_eq!(answer.attempts.len(), 1, "{status}: {:?}", answer.attempts);
        let (verdict, _, retry_after) = answer.attempts[0];
        assert_eq!(verdict, p::ATT_RETRY, "{status}");
        assert!(
            (minimum..=N).contains(&retry_after),
            "{status}: Retry-After {date} should state {minimum}..={N}s, stated {retry_after}s"
        );
    }
}
