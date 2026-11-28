// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The v1.5.5 one-shot routes the 1.6.0 plane serves again (card D1b, COMPLIANCE L1/L8): OpenAI audio
//! transcriptions, translations and speech, and Cohere v2 embed and rerank, driven through the SDK's
//! safe test host exactly as `tests/flows.rs` drives chat (request, `upstream` for the member core
//! chose, FROM_UPSTREAM pieces, P_EXHAUSTED, `end`). No `unsafe`.
//!
//! What each holds the plane to, as v1.5.5 served it: the arrival is forwarded with the model it names
//! (from the multipart form for audio, from the JSON body otherwise); the member's attempt goes to the
//! member's own path with its wire model (a same-dialect relay keeps the caller's path, so a translation
//! stays a translation); the far end's answer reaches the caller unchanged (binary audio included); and
//! it bills in the unit its far end meters: audio seconds (`audio_ms`), speech characters, embedding
//! tokens, rerank search units, each beside the request fee. A refused arrival or a member that cannot
//! carry the operation bills nothing.

use std::sync::Arc;

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::{self as p, CALLER_HOLDER};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_abi::types::{Bytes, Pair, Str};
use busbar_plugin_test::fake_needs::FakeNeeds;
use busbar_plugin_test::suites::harness::Harness;
use busbar_ports::codec::plane::{encode_refusal, encode_upstream_head};
use busbar_ports::plane::{PlaneIn, PlaneOut, PlanePort, PlaneSession, TargetIn};
use busbar_ports::{FactRef, PortError};
use serde_json::Value;

/// One whole unit (a token, a request) in a LEDGER row's millionths.
const MICROS: u64 = busbar_plugin_abi::records::ledger::MICROS;

/// `describe::id`: the routes `PlaneReq.route` carries.
mod route {
    pub const GEMINI_BETA: u32 = 5;
    pub const TRANSCRIPTIONS: u32 = 20;
    pub const TRANSLATIONS: u32 = 21;
    pub const SPEECH: u32 = 22;
    pub const COHERE_EMBED: u32 = 23;
    pub const COHERE_RERANK: u32 = 24;
}

const CANONICAL: &[u8] = br#"{"format": 3}"#;

const JSON: &[(&str, &str)] = &[("content-type", "application/json")];
/// The audio form's head: the boundary the bodies below are cut with.
const FORM: &[(&str, &str)] = &[("content-type", "multipart/form-data; boundary=v155b")];

/// An OpenAI audio form: `model`, a `file` part of raw (non-UTF-8) audio bytes, then `extra` text
/// parts.
fn audio_form(model: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--v155b\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(
        b"--v155b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\
          Content-Type: audio/mpeg\r\n\r\n",
    );
    body.extend_from_slice(AUDIO);
    body.extend_from_slice(b"\r\n");
    for (name, value) in extra {
        body.extend_from_slice(
            format!(
                "--v155b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(b"--v155b--\r\n");
    body
}

/// Non-UTF-8 audio with a backslash and cache-like bytes. It must bypass JSON prompt validation.
const AUDIO: &[u8] = b"ID3\x04\x00\xff\xfe\x80audio\\prompt_cache_options";

// ---- what the plane told core ----

#[derive(Default)]
struct Told {
    status: Option<u16>,
    headers: Vec<(String, Vec<u8>)>,
    body: Vec<u8>,
    ended: bool,
    forward: bool,
    model: Option<String>,
    stream: bool,
    up_method: Option<String>,
    up_path: Option<String>,
    up_body: Option<Vec<u8>>,
    attempts: Vec<(u32, u32, u64, String)>,
    usage: Vec<(String, u64)>,
}

impl Told {
    fn take(&mut self, out: PlaneOut<'_>) {
        match out {
            PlaneOut::Respond { status } => self.status = Some(status),
            PlaneOut::Header(name, value) => self.headers.push((name.to_owned(), value.to_vec())),
            PlaneOut::Body(bytes) => self.body.extend_from_slice(bytes),
            PlaneOut::End => self.ended = true,
            PlaneOut::Forward { .. } => self.forward = true,
            PlaneOut::Want(code, FactRef::Text(model)) if code == p::W_MEMBER => {
                self.model = Some(model.to_owned());
            }
            PlaneOut::Want(code, FactRef::U(n)) if code == p::W_STREAM => self.stream = n == 1,
            PlaneOut::UpMethod(method) => self.up_method = Some(method.to_owned()),
            PlaneOut::UpPath(path) => self.up_path = Some(path.to_owned()),
            PlaneOut::UpBody(bytes) => self
                .up_body
                .get_or_insert_with(Vec::new)
                .extend_from_slice(bytes),
            PlaneOut::Attempt {
                verdict,
                class,
                retry_after_s,
                reason,
            } => self
                .attempts
                .push((verdict, class, retry_after_s, reason.to_owned())),
            PlaneOut::Ledger {
                thing,
                total_micros,
            } => self.usage.push((thing.to_owned(), total_micros)),
            _ => {}
        }
    }

    /// Fold a later step's report into this one.
    fn and(mut self, later: Told) -> Told {
        self.status = self.status.or(later.status);
        self.headers.extend(later.headers);
        self.body.extend(later.body);
        self.ended |= later.ended;
        self.attempts.extend(later.attempts);
        self.usage.extend(later.usage);
        self
    }

    /// The last USAGE stated for `class` (each states the running total and replaces the last).
    fn usage_of(&self, class: &str) -> Option<u64> {
        self.usage
            .iter()
            .rev()
            .find(|(c, _)| c == class)
            .map(|(_, micros)| micros / MICROS)
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .rev()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn why(error: &PortError) -> String {
    match error {
        PortError::Refused { code, text, .. } => format!("REFUSED {code}: {text}"),
        PortError::Failed { code, text, .. } => format!("FAILED {code}: {text}"),
        PortError::Call(error) => format!("call error: {error:?}"),
    }
}

// ---- the core this file plays ----

fn port() -> Arc<dyn PlanePort> {
    let harness = Harness::admit(&busbar_plane_models::PLUGIN, FakeNeeds::new())
        .unwrap_or_else(|refusal| panic!("v155_routes_b: the image was refused: {refusal:?}"));
    harness
        .open_plane("models", CANONICAL)
        .unwrap_or_else(|error| panic!("v155_routes_b: open: {error:?}"))
}

fn pairs(head: &[(&'static str, &'static str)]) -> Vec<Pair<'static>> {
    head.iter()
        .map(|(n, v)| Pair {
            name: Str::new(n),
            value: Bytes::new(v.as_bytes()),
        })
        .collect()
}

/// One request in flight.
struct Flight {
    port: Arc<dyn PlanePort>,
    session: Option<PlaneSession>,
    told: Told,
}

impl Flight {
    fn open(
        port: &Arc<dyn PlanePort>,
        route: u32,
        method: &str,
        path: &str,
        head: &[(&'static str, &'static str)],
        body: &[u8],
    ) -> Flight {
        let heads = pairs(head);
        let req = PlaneIn {
            route,
            flags: 0,
            auth: CALLER_HOLDER,
            method,
            path,
            query: "",
            headers: &heads,
            identity: &[],
            request_id: 1,
            carrier: 0,
            work: "",
            ticket_record: &[],
        };
        let mut told = Told::default();
        let session = port
            .request(&req, body, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_b: request {path}: {}", why(&error)));
        Flight {
            port: Arc::clone(port),
            session: Some(session),
            told,
        }
    }

    fn session(&mut self) -> &mut PlaneSession {
        self.session.as_mut().expect("the session is open")
    }

    /// Core's walk reached `upstream`: a member speaking `dialect`, sent `model`.
    fn upstream(&mut self, dialect: &str, model: &str, upstream: &str) -> Told {
        self.upstream_with_provider(dialect, model, upstream, "{}")
    }

    fn upstream_with_provider(
        &mut self,
        dialect: &str,
        model: &str,
        upstream: &str,
        provider: &str,
    ) -> Told {
        let target = TargetIn {
            attempt: 0,
            flags: 0,
            protocol: dialect,
            member: model,
            base_path: "",
            upstream,
            provider,
            params: &[],
            admission: &[],
        };
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.upstream(self.session(), &target, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_b: upstream: {}", why(&error)));
        told
    }

    /// The far end's answer: a head with `status` and `head`, `body`, then its end.
    fn feed(&mut self, status: u16, head: &[(&'static str, &'static str)], body: &[u8]) -> Told {
        let mut bytes = Reply::new();
        encode_upstream_head(&mut bytes, status, &pairs(head), None, None).expect("a head fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        for (flags, piece) in [
            (p::P_HEAD, bytes.as_bytes()),
            (p::P_BODY, body),
            (p::P_END, &[][..]),
        ] {
            port.piece(
                self.session(),
                p::FROM_UPSTREAM,
                0,
                flags,
                piece,
                &mut |out| told.take(out),
            )
            .unwrap_or_else(|error| panic!("v155_routes_b: piece(FROM_UPSTREAM): {}", why(&error)));
        }
        told
    }

    /// Core's walk ended without a member that served.
    fn exhausted(&mut self) -> Told {
        let mut refusal = Reply::new();
        encode_refusal(&mut refusal, 503, refused::R_NO_ROUTE, "no member served")
            .expect("a refusal fits");
        let port = Arc::clone(&self.port);
        let mut told = Told::default();
        port.piece(
            self.session(),
            p::FROM_CORE,
            0,
            p::P_EXHAUSTED,
            refusal.as_bytes(),
            &mut |out| told.take(out),
        )
        .unwrap_or_else(|error| panic!("v155_routes_b: piece(P_EXHAUSTED): {}", why(&error)));
        told
    }

    fn end(mut self) -> Told {
        let session = self.session.take().expect("the session is open");
        let mut told = Told::default();
        self.port
            .end(session, &mut |out| told.take(out))
            .unwrap_or_else(|error| panic!("v155_routes_b: end: {}", why(&error)));
        told
    }
}

/// Whether `hay` holds `needle`.
fn holds(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The arrival is forwarded naming `model`, nothing answered yet, no stream asked.
fn assert_forwarded(flight: &Flight, model: &str) {
    assert!(
        flight.told.forward,
        "the arrival is forwarded, not refused at the door ({:?} {})",
        flight.told.status,
        flight.told.text()
    );
    assert_eq!(flight.told.model.as_deref(), Some(model));
    assert!(!flight.told.stream, "a one-shot operation never streams");
    assert!(flight.told.status.is_none(), "nothing answered yet");
}

/// The attempt went to the member as a POST on a path ending `path`, with a body.
fn sent_to(attempt: &Told, path: &str) -> Vec<u8> {
    assert!(attempt.attempts.is_empty(), "{:?}", attempt.attempts);
    assert_eq!(attempt.up_method.as_deref(), Some("POST"));
    assert!(
        attempt
            .up_path
            .as_deref()
            .is_some_and(|sent| sent.ends_with(path)),
        "{:?} does not end {path}",
        attempt.up_path
    );
    attempt.up_body.clone().expect("a body for the far end")
}

// ---- OpenAI audio: transcriptions and translations (multipart in, JSON out, billed in seconds) ----

/// v1.5.5 `/v1/audio/transcriptions`: the model is read from the multipart form, the form reaches the
/// member with its wire model and the audio bytes untouched, the transcript is answered, and whisper's
/// `usage.seconds` is billed as audio duration (3.25 s = 3250 `audio_ms`) beside the request fee.
#[test]
fn v155_routes_b_transcription_reads_the_form_relays_the_audio_and_bills_its_seconds() {
    let port = port();
    let form = audio_form("whisper-1", &[("language", "en")]);
    let mut flight = Flight::open(
        &port,
        route::TRANSCRIPTIONS,
        "POST",
        "/v1/audio/transcriptions",
        FORM,
        &form,
    );
    assert_forwarded(&flight, "whisper-1");

    let attempt = flight.upstream("openai", "whisper-wire", "oa");
    let sent = sent_to(&attempt, "/v1/audio/transcriptions");
    assert!(
        holds(&sent, AUDIO),
        "the audio bytes reach the member untouched"
    );
    assert!(
        holds(&sent, b"name=\"model\"\r\n\r\nwhisper-wire\r\n"),
        "the member's wire model: {}",
        String::from_utf8_lossy(&sent)
    );
    assert!(!holds(&sent, b"whisper-1"), "the routed name is not sent");
    assert!(holds(&sent, b"name=\"language\"\r\n\r\nen\r\n"));

    let answer = flight.feed(
        200,
        JSON,
        br#"{"text":"hello there","usage":{"type":"duration","seconds":3.25}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    assert_eq!(answer.json()["text"], "hello there", "{}", answer.text());
    let all = answer.and(flight.end());
    assert_eq!(all.usage_of("audio_ms"), Some(3250), "{:?}", all.usage);
    assert_eq!(all.usage_of("per_request"), Some(1), "the request fee");
}

/// A gpt-4o-transcribe answer meters tokens, not seconds: billed as input and output tokens.
#[test]
fn v155_routes_b_transcription_metered_in_tokens_bills_its_tokens() {
    let port = port();
    let form = audio_form("gpt-4o-transcribe", &[]);
    let mut flight = Flight::open(
        &port,
        route::TRANSCRIPTIONS,
        "POST",
        "/v1/audio/transcriptions",
        FORM,
        &form,
    );
    assert_forwarded(&flight, "gpt-4o-transcribe");
    let _ = sent_to(
        &flight.upstream("openai", "gpt-4o-transcribe", "oa"),
        "/v1/audio/transcriptions",
    );
    let answer = flight.feed(
        200,
        JSON,
        br#"{"text":"hi","usage":{"type":"tokens","input_tokens":14,"output_tokens":3,"total_tokens":17}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    let all = answer.and(flight.end());
    assert_eq!(all.usage_of("input"), Some(14), "{:?}", all.usage);
    assert_eq!(all.usage_of("output"), Some(3), "{:?}", all.usage);
    assert_eq!(all.usage_of("audio_ms"), None);
    assert_eq!(all.usage_of("per_request"), Some(1));
}

/// v1.5.5 `/v1/audio/translations`: the same form, and a same-dialect relay keeps the caller's path,
/// so the member translates (v1.5.5: "Same-protocol OpenAI→OpenAI is unaffected (the path is preserved
/// to the upstream)"); billed in seconds like a transcription.
#[test]
fn v155_routes_b_translation_keeps_its_path_and_bills_its_seconds() {
    let port = port();
    let form = audio_form("whisper-1", &[("response_format", "json")]);
    let mut flight = Flight::open(
        &port,
        route::TRANSLATIONS,
        "POST",
        "/v1/audio/translations",
        FORM,
        &form,
    );
    assert_forwarded(&flight, "whisper-1");
    let attempt = flight.upstream("openai", "whisper-wire", "oa");
    let sent = sent_to(&attempt, "/v1/audio/translations");
    assert!(holds(&sent, AUDIO));
    assert!(holds(&sent, b"name=\"model\"\r\n\r\nwhisper-wire\r\n"));

    let answer = flight.feed(
        200,
        JSON,
        br#"{"text":"good morning","usage":{"type":"duration","seconds":2}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert_eq!(answer.json()["text"], "good morning");
    let all = answer.and(flight.end());
    assert_eq!(all.usage_of("audio_ms"), Some(2000), "{:?}", all.usage);
    assert_eq!(all.usage_of("per_request"), Some(1));
}

const ENGLISH_TRANSLATION: &str = "Translate the following audio into English text.";
const VERBATIM_TRANSCRIPTION: &str = "Transcribe the following audio verbatim.";
const LEGACY_TRANSLATION: &str = "Translate the following audio to text.";

#[test]
fn openai_audio_routes_send_distinct_directives_to_gemini() {
    let port = port();
    for (route, path, directive) in [
        (
            route::TRANSLATIONS,
            "/v1/audio/translations",
            ENGLISH_TRANSLATION,
        ),
        (
            route::TRANSCRIPTIONS,
            "/v1/audio/transcriptions",
            VERBATIM_TRANSCRIPTION,
        ),
    ] {
        let body = audio_form(
            "whisper-alias",
            &[
                ("response_format", "text"),
                ("language", "es"),
                ("prompt", LEGACY_TRANSLATION),
            ],
        );
        let mut flight = Flight::open(&port, route, "POST", path, FORM, &body);
        assert_forwarded(&flight, "whisper-alias");
        let attempt = flight.upstream("gemini", "gemini-audio", "google");
        assert_eq!(
            attempt.header("content-type").as_deref(),
            Some("application/json")
        );
        let sent: Value = serde_json::from_slice(&sent_to(
            &attempt,
            // The plane writes every reserved byte of a far end's path as `%XX`, `:` included, as
            // 1.5.5 did (exchange_attempt pins it; vendor_spec reads the document's path decoded).
            "/v1beta/models/gemini-audio%3AgenerateContent",
        ))
        .expect("JSON");
        let parts = &sent["contents"][0]["parts"];
        assert_eq!(parts[0]["text"], directive);
        assert_eq!(parts[1]["text"], LEGACY_TRANSLATION);
        assert_eq!(parts[2]["inlineData"]["mimeType"], "audio/mpeg");
        assert_eq!(
            parts[2]["inlineData"]["data"],
            "SUQzBAD//oBhdWRpb1xwcm9tcHRfY2FjaGVfb3B0aW9ucw=="
        );

        let answer = flight.feed(
            200,
            JSON,
            br#"{"candidates":[{"content":{"parts":[{"text":"good morning"}]}}],
                "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":2}}"#,
        );
        assert_eq!(answer.status, Some(200), "{}", answer.text());
        assert_eq!(answer.header("content-type").as_deref(), Some("text/plain"));
        assert_eq!(answer.body, b"good morning");
        let all = answer.and(flight.end());
        assert_eq!(all.usage_of("input"), Some(7));
        assert_eq!(all.usage_of("output"), Some(2));
        assert_eq!(all.usage_of("per_request"), Some(1));
    }
}

#[test]
fn gemini_audio_uses_openai_translations_for_recognized_leading_directives() {
    let port = port();
    let audio = serde_json::json!({"inlineData":{"mimeType":"audio/mpeg","data":"SUQzBAD//oBhdWRpb1xwcm9tcHRfY2FjaGVfb3B0aW9ucw=="}});
    for (parts, provider, path, prompt) in [
        (
            serde_json::json!([{"text":ENGLISH_TRANSLATION},{"text":"proper names"},audio]),
            "{}",
            "/v1/audio/translations",
            "proper names",
        ),
        (
            serde_json::json!([{"text":LEGACY_TRANSLATION},{"text":"proper names"},audio]),
            "{}",
            "/v1/audio/translations",
            "proper names",
        ),
        (
            serde_json::json!([{"text":ENGLISH_TRANSLATION},{"text":"proper names"},audio]),
            r#"{"path":"/custom/audio"}"#,
            "/custom/audio",
            "proper names",
        ),
        (
            serde_json::json!([{"text":"Please translate this into English."},audio]),
            "{}",
            "/v1/audio/transcriptions",
            "Please translate this into English.",
        ),
        (
            serde_json::json!([{"text":VERBATIM_TRANSCRIPTION},{"text":ENGLISH_TRANSLATION},audio]),
            "{}",
            "/v1/audio/transcriptions",
            ENGLISH_TRANSLATION,
        ),
        (
            serde_json::json!([audio,{"text":LEGACY_TRANSLATION}]),
            "{}",
            "/v1/audio/transcriptions",
            LEGACY_TRANSLATION,
        ),
    ] {
        let wire = serde_json::json!({"contents":[{"role":"user","parts":parts}]}).to_string();
        let mut flight = Flight::open(
            &port,
            route::GEMINI_BETA,
            "POST",
            "/v1beta/models/audio-alias:generateContent",
            JSON,
            wire.as_bytes(),
        );
        assert_forwarded(&flight, "audio-alias");
        let attempt = flight.upstream_with_provider("openai", "whisper-1", "oa", provider);
        let sent = sent_to(&attempt, path);
        let content_type = attempt
            .header("content-type")
            .expect("upstream request content type");
        let boundary = content_type
            .strip_prefix("multipart/form-data; boundary=")
            .expect("multipart framing");
        assert!(sent.starts_with(format!("--{boundary}\r\n").as_bytes()));
        assert!(holds(&sent, b"name=\"model\"\r\n\r\nwhisper-1\r\n"));
        assert!(holds(
            &sent,
            format!("name=\"prompt\"\r\n\r\n{prompt}\r\n").as_bytes()
        ));
        assert!(holds(&sent, AUDIO));
        let _ = flight.end();
    }
}

/// An audio form that names no model is refused at the door, 400 in OpenAI's envelope with v1.5.5's
/// sentence, and nothing is forwarded or billed.
#[test]
fn v155_routes_b_audio_form_without_a_model_is_refused_unbilled() {
    let port = port();
    let mut body = Vec::new();
    body.extend_from_slice(
        b"--v155b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\
          Content-Type: audio/mpeg\r\n\r\n",
    );
    body.extend_from_slice(AUDIO);
    body.extend_from_slice(b"\r\n--v155b--\r\n");
    for (route, path) in [
        (route::TRANSCRIPTIONS, "/v1/audio/transcriptions"),
        (route::TRANSLATIONS, "/v1/audio/translations"),
    ] {
        let flight = Flight::open(&port, route, "POST", path, FORM, &body);
        assert!(!flight.told.forward, "{path}: not forwarded");
        assert_eq!(flight.told.status, Some(400), "{path}");
        assert_eq!(
            flight.told.json()["error"]["message"],
            "Missing required parameter: 'model'.",
            "{path}: {}",
            flight.told.text()
        );
        let all = Told::default().and(flight.end());
        assert!(
            all.usage.is_empty(),
            "{path}: nothing billed: {:?}",
            all.usage
        );
    }
}

/// A far end that refuses the audio (400) is the caller's answer when core's walk ends on it, and no
/// fee is billed for it.
#[test]
fn v155_routes_b_a_refused_transcription_bills_nothing() {
    let port = port();
    let form = audio_form("whisper-1", &[]);
    let mut flight = Flight::open(
        &port,
        route::TRANSCRIPTIONS,
        "POST",
        "/v1/audio/transcriptions",
        FORM,
        &form,
    );
    let _ = flight.upstream("openai", "whisper-1", "oa");
    let failed = flight.feed(
        400,
        JSON,
        br#"{"error":{"message":"Invalid file format.","type":"invalid_request_error","param":null,"code":null}}"#,
    );
    let last = if failed.status.is_some() {
        failed
    } else {
        failed.and(flight.exhausted())
    };
    assert_eq!(last.status, Some(400), "{}", last.text());
    let all = last.and(flight.end());
    assert_eq!(
        all.usage_of("per_request"),
        None,
        "no fee for a failed request"
    );
    assert_eq!(all.usage_of("audio_ms"), None);
}

// ---- OpenAI speech (JSON in, binary audio out, billed in characters) ----

/// v1.5.5 `/v1/audio/speech`: the JSON body's model routes, the member gets its wire model, the far
/// end's binary audio reaches the caller byte for byte under its own content type, and tts-1 (whose
/// answer carries no usage) is billed by the characters of `input` (v1.5.5 `SpeechReq` meter,
/// `Billing::Characters`) beside the request fee.
#[test]
fn v155_routes_b_speech_relays_binary_audio_and_bills_its_characters() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        route::SPEECH,
        "POST",
        "/v1/audio/speech",
        JSON,
        "{\"model\":\"tts-1\",\"input\":\"Hello w\u{f6}rld\",\"voice\":\"alloy\"}".as_bytes(),
    );
    assert_forwarded(&flight, "tts-1");
    let attempt = flight.upstream("openai", "tts-wire", "oa");
    let sent: Value = serde_json::from_slice(&sent_to(&attempt, "/v1/audio/speech")).expect("JSON");
    assert_eq!(sent["model"], "tts-wire");
    assert_eq!(sent["input"], "Hello w\u{f6}rld");
    assert_eq!(sent["voice"], "alloy");

    let answer = flight.feed(200, &[("content-type", "audio/mpeg")], AUDIO);
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert!(answer.ended);
    assert_eq!(
        answer.body, AUDIO,
        "the audio reaches the caller byte for byte"
    );
    assert_eq!(answer.header("content-type").as_deref(), Some("audio/mpeg"));
    let all = answer.and(flight.end());
    assert_eq!(
        all.usage_of("characters"),
        Some(11),
        "characters, not bytes: {:?}",
        all.usage
    );
    assert_eq!(all.usage_of("per_request"), Some(1), "the request fee");
}

/// A speech request the far end refuses bills neither characters nor the fee.
#[test]
fn v155_routes_b_a_refused_speech_bills_nothing() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        route::SPEECH,
        "POST",
        "/v1/audio/speech",
        JSON,
        br#"{"model":"tts-1","input":"Hello","voice":"nobody"}"#,
    );
    let _ = flight.upstream("openai", "tts-1", "oa");
    let failed = flight.feed(
        400,
        JSON,
        br#"{"error":{"message":"Invalid voice.","type":"invalid_request_error","param":"voice","code":null}}"#,
    );
    let last = if failed.status.is_some() {
        failed
    } else {
        failed.and(flight.exhausted())
    };
    assert_eq!(last.status, Some(400), "{}", last.text());
    let all = last.and(flight.end());
    assert_eq!(all.usage_of("characters"), None, "{:?}", all.usage);
    assert_eq!(all.usage_of("per_request"), None);
}

// ---- Cohere v2 embed (billed in tokens) and rerank (billed in search units) ----

/// v1.5.5 `/v2/embed`: the body's model routes, the member gets its wire model, the vectors are
/// answered, and Cohere's `meta.billed_units.input_tokens` is billed as input tokens.
#[test]
fn v155_routes_b_cohere_embed_relays_and_bills_its_input_tokens() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        route::COHERE_EMBED,
        "POST",
        "/v2/embed",
        JSON,
        br#"{"model":"embed-english-v3.0","texts":["hello","world"],"input_type":"search_document","embedding_types":["float"]}"#,
    );
    assert_forwarded(&flight, "embed-english-v3.0");
    let attempt = flight.upstream("cohere", "embed-wire", "co");
    let sent: Value = serde_json::from_slice(&sent_to(&attempt, "/v2/embed")).expect("JSON");
    assert_eq!(sent["model"], "embed-wire");
    assert_eq!(sent["texts"][1], "world");
    assert_eq!(sent["input_type"], "search_document");

    let answer = flight.feed(
        200,
        JSON,
        br#"{"id":"e1","response_type":"embeddings_by_type","embeddings":{"float":[[0.1,0.2],[0.3,0.4]]},
            "texts":["hello","world"],"meta":{"api_version":{"version":"2"},"billed_units":{"input_tokens":4}}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert_eq!(
        answer.json()["embeddings"]["float"][1][0],
        0.3,
        "{}",
        answer.text()
    );
    let all = answer.and(flight.end());
    assert_eq!(all.usage_of("input"), Some(4), "{:?}", all.usage);
    assert_eq!(all.usage_of("per_request"), Some(1));
}

/// v1.5.5 `/v2/rerank`: relayed to the member's `/v2/rerank`, the ranking answered, and Cohere's
/// `meta.billed_units.search_units` billed as search units.
#[test]
fn v155_routes_b_cohere_rerank_relays_and_bills_its_search_units() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        route::COHERE_RERANK,
        "POST",
        "/v2/rerank",
        JSON,
        br#"{"model":"rerank-v3.5","query":"capital of France","documents":["Paris is the capital.","Berlin is a city."],"top_n":1}"#,
    );
    assert_forwarded(&flight, "rerank-v3.5");
    let attempt = flight.upstream("cohere", "rerank-wire", "co");
    let sent: Value = serde_json::from_slice(&sent_to(&attempt, "/v2/rerank")).expect("JSON");
    assert_eq!(sent["model"], "rerank-wire");
    assert_eq!(sent["query"], "capital of France");
    assert_eq!(sent["top_n"], 1);

    let answer = flight.feed(
        200,
        JSON,
        br#"{"id":"r1","results":[{"index":0,"relevance_score":0.98}],"meta":{"api_version":{"version":"2"},"billed_units":{"search_units":1}}}"#,
    );
    assert_eq!(answer.status, Some(200), "{}", answer.text());
    assert_eq!(answer.json()["results"][0]["index"], 0, "{}", answer.text());
    let all = answer.and(flight.end());
    assert_eq!(all.usage_of("search_units"), Some(1), "{:?}", all.usage);
    assert_eq!(all.usage_of("per_request"), Some(1));
}

/// A Cohere route that names no model is refused at the door, 400 in Cohere's envelope, unbilled.
#[test]
fn v155_routes_b_cohere_without_a_model_is_refused_unbilled() {
    let port = port();
    for (route, path, body) in [
        (
            route::COHERE_EMBED,
            "/v2/embed",
            &br#"{"texts":["a"],"input_type":"search_query"}"#[..],
        ),
        (
            route::COHERE_RERANK,
            "/v2/rerank",
            &br#"{"query":"q","documents":["d"]}"#[..],
        ),
    ] {
        let flight = Flight::open(&port, route, "POST", path, JSON, body);
        assert!(!flight.told.forward, "{path}: not forwarded");
        assert_eq!(
            flight.told.status,
            Some(400),
            "{path}: {}",
            flight.told.text()
        );
        let all = Told::default().and(flight.end());
        assert!(
            all.usage.is_empty(),
            "{path}: nothing billed: {:?}",
            all.usage
        );
    }
}

/// v1.5.5: OpenAI ships no rerank surface (its row of the support matrix has none), so a rerank routed
/// to an OpenAI member is never sent there: the member is declined for core's walk, and when no member
/// can carry it the caller is refused and nothing is billed.
#[test]
fn v155_routes_b_rerank_on_a_member_without_rerank_is_declined_unbilled() {
    let port = port();
    let mut flight = Flight::open(
        &port,
        route::COHERE_RERANK,
        "POST",
        "/v2/rerank",
        JSON,
        br#"{"model":"rerank-v3.5","query":"q","documents":["d"]}"#,
    );
    assert_forwarded(&flight, "rerank-v3.5");
    let attempt = flight.upstream("openai", "gpt-4o", "oa");
    assert!(
        attempt.up_body.is_none() && attempt.up_method.is_none(),
        "nothing reaches a member that has no rerank"
    );
    assert_eq!(attempt.attempts.len(), 1, "{:?}", attempt.attempts);
    assert_eq!(attempt.attempts[0].0, p::ATT_DECLINE);
    let last = flight.exhausted();
    assert!(
        last.status.is_some_and(|s| (400..500).contains(&s)),
        "{:?} {}",
        last.status,
        last.text()
    );
    let all = last.and(flight.end());
    assert!(all.usage.is_empty(), "nothing billed: {:?}", all.usage);
}

/// Every route answers a non-POST with v1.5.5's 405, unbilled.
#[test]
fn v155_routes_b_a_get_is_not_allowed() {
    let port = port();
    for (route, path) in [
        (route::TRANSCRIPTIONS, "/v1/audio/transcriptions"),
        (route::TRANSLATIONS, "/v1/audio/translations"),
        (route::SPEECH, "/v1/audio/speech"),
        (route::COHERE_EMBED, "/v2/embed"),
        (route::COHERE_RERANK, "/v2/rerank"),
    ] {
        let flight = Flight::open(&port, route, "GET", path, JSON, b"");
        assert!(!flight.told.forward, "{path}");
        assert_eq!(
            flight.told.status,
            Some(405),
            "{path}: {}",
            flight.told.text()
        );
        let all = Told::default().and(flight.end());
        assert!(all.usage.is_empty(), "{path}: {:?}", all.usage);
    }
}
