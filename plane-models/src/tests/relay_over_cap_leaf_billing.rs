// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use crate::common;

use crate::exchange::reply::relay::{End, Relay, RelayCtx};
use crate::sdk::operation::OpVerb;

fn native_relay(protocol: &str, operation: OpVerb, cap: usize) -> Relay {
    let handler = crate::codec::DECLS
        .iter()
        .find(|d| d.name == protocol)
        .unwrap()
        .handler
        .unwrap()
        .operation_handler(operation)
        .unwrap();
    Relay::new_for_operation(
        RelayCtx {
            ingress: protocol,
            egress: protocol,
            far_is_stream: false,
            json_array: false,
            client_include_usage: false,
            request: None,
            handler,
            meter: true,
            translate_cap: cap,
            reported_model: "",
        },
        operation,
    )
}

fn delivered(protocol: &str, operation: OpVerb, body: &[u8], cap: usize, chunk: usize) -> End {
    let mut relay = native_relay(protocol, operation, cap);
    for piece in body.chunks(chunk) {
        let _ = relay.feed(&common::TestHost, piece);
    }
    relay.end(&common::TestHost)
}

#[test]
fn capped_transcription_recovers_reported_audio_duration_and_tokens() {
    for (usage, audio_ms, input) in [
        (r#"{"type":"duration","seconds":1.25}"#, Some(1250), None),
        (
            r#"{"type":"tokens","input_tokens":5,"output_tokens":2}"#,
            None,
            Some(5),
        ),
    ] {
        let body = format!(r#"{{"text":"{}","usage":{usage}}}"#, "x".repeat(2000));
        for chunk in [1, 7, 128, body.len()] {
            let end = delivered("openai", OpVerb::TRANSCRIPTION, body.as_bytes(), 128, chunk);
            assert_eq!(end.open_units.get("audio_ms").copied(), audio_ms);
            assert_eq!(end.usage.map(|u| u.input), input);
        }
    }
}

#[test]
fn a_cut_after_a_complete_native_leaf_keeps_measured_duration_and_image_classes() {
    let duration = format!(
        r#"{{"text":"{}","usage":{{"type":"duration","seconds":1.25}}}}"#,
        "x".repeat(2000)
    );
    let image = format!(
        r#"{{"predictions":[{{"bytesBase64Encoded":"{}"}},{{"bytesBase64Encoded":"BBBB"}}],"usageMetadata":{{"promptTokenCount":7}}}}"#,
        "A".repeat(2000)
    );
    for (protocol, op, body, class, amount) in [
        ("openai", OpVerb::TRANSCRIPTION, &duration, "audio_ms", 1250),
        ("gemini", OpVerb::IMAGE, &image, "images", 2),
    ] {
        for cap in [128, body.len() + 1] {
            let mut relay = native_relay(protocol, op, cap);
            for piece in body.as_bytes().chunks(17) {
                let _ = relay.feed(&common::TestHost, piece);
            }
            let cut = relay.cut(&common::TestHost, true);
            assert_eq!(cut.open_units.get(class), Some(&amount));
            assert!(cut.usage.is_none());
        }
    }
}

#[test]
fn a_native_gemini_chat_never_charges_conflicting_usage_metadata() {
    let padding = "x".repeat(2000);
    for prefix in [
        String::new(),
        format!(r#""unrelated":0.{}, "#, "1".repeat(140)),
    ] {
        for metadata in [
            r#""usageMetadata":{"promptTokenCount":5,"promptTokenCount":50}"#,
            r#""usageMetadata":{"promptTokenCount":5},"usageMetadata":{"promptTokenCount":50}"#,
        ] {
            let body = format!(
                r#"{{{prefix}"candidates":[{{"content":{{"role":"model","parts":[{{"text":"{padding}"}}]}},"finishReason":"STOP"}}],{metadata}}}"#
            );
            for cap in [128, body.len() + 1] {
                for cut in [false, true] {
                    let mut relay = native_relay("gemini", OpVerb::CHAT, cap);
                    for piece in body.as_bytes().chunks(19) {
                        let _ = relay.feed(&common::TestHost, piece);
                    }
                    let tokens = if cut {
                        relay.cut(&common::TestHost, true).usage
                    } else {
                        relay.end(&common::TestHost).usage
                    };
                    assert!(tokens.is_none(), "{metadata}");
                }
            }
        }
    }
}

#[test]
fn capped_image_counts_match_uncapped_without_retaining_payloads() {
    let payload = "x".repeat(2000);
    for (protocol, body) in [
        (
            "openai",
            format!(
                r#"{{"data":[{{"b64_json":"{payload}"}},{{"url":"https://example.test/image"}}]}}"#
            ),
        ),
        (
            "gemini",
            format!(
                r#"{{"predictions":[{{"bytesBase64Encoded":"{payload}"}},{{"bytesBase64Encoded":"{payload}"}}]}}"#
            ),
        ),
        (
            "bedrock",
            format!(r#"{{"images":["{payload}","{payload}"]}}"#),
        ),
    ] {
        let baseline = delivered(protocol, OpVerb::IMAGE, body.as_bytes(), body.len() + 1, 7);
        assert_eq!(baseline.open_units.get("images"), Some(&2));
        for chunk in [1, 7, 128, body.len()] {
            let end = delivered(protocol, OpVerb::IMAGE, body.as_bytes(), 128, chunk);
            assert_eq!(
                end.open_units, baseline.open_units,
                "{protocol}, chunk={chunk}"
            );
            assert_eq!(end.usage, baseline.usage);
        }
    }
}

#[test]
fn image_usage_takes_priority_over_array_counts_even_when_oversized() {
    for (protocol, array, usage_key, usage) in [
        (
            "openai",
            "data",
            "usage",
            r#"{"input_tokens":5,"output_tokens":2}"#,
        ),
        (
            "gemini",
            "predictions",
            "usageMetadata",
            r#"{"promptTokenCount":5,"candidatesTokenCount":2}"#,
        ),
    ] {
        for usage in [
            usage.to_string(),
            format!(r#"{{"padding":"{}"}}"#, "x".repeat(1000)),
            "null".into(),
        ] {
            let body = format!(
                r#"{{"{array}":[{{"padding":"{}"}}],"{usage_key}":{usage}}}"#,
                "x".repeat(2000)
            );
            for chunk in [1, 17, body.len()] {
                let end = delivered(protocol, OpVerb::IMAGE, body.as_bytes(), 128, chunk);
                // Owner call ACCEPT (image-billing). No arm bills `images` because its lone
                // `{"padding"}` entry is not a valid image (not because usage suppresses it: a
                // `null` OpenAI `usage` no longer does, see
                // `openai_null_usage_does_not_suppress_capped_image_count`). For Gemini, an
                // invalid Imagen prediction bills nothing even beside `usageMetadata`, which is
                // never a billing basis (see
                // `imagen_usage_metadata_does_not_suppress_capped_image_count`).
                assert!(!end.open_units.contains_key("images"));
                if usage.contains("input_tokens") {
                    let tokens = end.usage.clone().expect("reported gpt-image-1 tokens bill");
                    assert_eq!((tokens.input, tokens.output), (5, 2));
                    assert!(tokens.residual_units.is_empty(), "{tokens:?}");
                }
                if protocol == "gemini" {
                    assert_eq!(end.usage, None, "{usage}");
                }
            }
        }
    }
}

#[test]
fn image_count_ignores_spoofs_and_obeys_last_root_member() {
    let padding = "x".repeat(1000);
    for (body, expected) in [
        (
            format!(r#"{{"images":["{padding}"],"images":["a","b"]}}"#),
            Some(2),
        ),
        (format!(r#"{{"images":["{padding}"],"images":null}}"#), None),
        (format!(r#"{{"images":["{padding}",42]}}"#), None),
        (format!(r#"{{"nested":{{"images":["{padding}"]}}}}"#), None),
        (format!(r#"{{"images":["{padding}"],"bad":[1,,2]}}"#), None),
    ] {
        for chunk in [1, 17, body.len()] {
            let end = delivered("bedrock", OpVerb::IMAGE, body.as_bytes(), 128, chunk);
            assert_eq!(end.open_units.get("images").copied(), expected);
        }
    }
}

#[test]
fn image_readers_refuse_missing_payload_and_bill_only_their_own_basis() {
    // Owner call ACCEPT (image-billing): OpenAI recovers its stated tokens as billed input /
    // output (they were residuals); Imagen recovers nothing from `usageMetadata` (it was residual
    // tokens), which is noted once per answer instead.
    for (protocol, array, usage) in [
        (
            "openai",
            "data",
            r#""usage":{"input_tokens":5,"output_tokens":2}"#,
        ),
        (
            "gemini",
            "predictions",
            r#""usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}"#,
        ),
    ] {
        let handler = crate::codec::DECLS
            .iter()
            .find(|d| d.name == protocol)
            .unwrap()
            .handler
            .unwrap()
            .operation_handler(OpVerb::IMAGE)
            .unwrap();
        for shape in [
            None,
            Some("null"),
            Some("[null]"),
            Some("[{}]"),
            Some("[42]"),
        ] {
            let member = shape
                .map(|shape| format!(r#""{array}":{shape},"#))
                .unwrap_or_default();
            let body = format!(r#"{{{member}{usage},"padding":"{}"}}"#, "x".repeat(1000));
            assert!(handler
                .read_response(&common::TestHost, body.as_bytes())
                .is_err());
            let recovered = handler.recover_response_billing(&common::TestHost, body.as_bytes());
            let expected = if protocol == "openai" {
                let Some(busbar_plugin_sdk::billing::Billing::Tokens(tokens)) = recovered else {
                    panic!("independent gpt-image-1 usage must survive malformed payload");
                };
                assert_eq!((tokens.input, tokens.output), (5, 2));
                assert!(tokens.residual_units.is_empty(), "{tokens:?}");
                Some(tokens)
            } else {
                assert_eq!(recovered, None, "usageMetadata is never an Imagen charge");
                None
            };
            for cap in [128, body.len() + 1] {
                let (end, events) =
                    delivered_noted(protocol, OpVerb::IMAGE, body.as_bytes(), cap, 7);
                assert_eq!(end.usage, expected, "{protocol} {shape:?} cap={cap}");
                assert!(end.open_units.is_empty());
                assert_eq!(
                    imagen_notes(&events),
                    usize::from(protocol == "gemini"),
                    "{protocol} {shape:?} cap={cap}"
                );
            }
        }
        let empty = format!(r#"{{"{array}":[]}}"#);
        assert!(handler
            .read_response(&common::TestHost, empty.as_bytes())
            .is_ok());
    }
}

#[test]
fn imagen_storage_and_filtered_predictions_preserve_only_delivered_image_count() {
    let body = format!(
        r#"{{"predictions":[{{"gcsUri":"gs://bucket/image"}},{{"raiFilteredReason":"filtered","padding":"{}"}}]}}"#,
        "x".repeat(1000)
    );
    for cap in [128, body.len() + 1] {
        for chunk in [1, 17, body.len()] {
            let end = delivered("gemini", OpVerb::IMAGE, body.as_bytes(), cap, chunk);
            assert_eq!(end.open_units.get("images"), Some(&1));
        }
    }
}

#[test]
fn capped_image_item_payload_requires_direct_last_member_string() {
    let padding = "x".repeat(1000);
    for (protocol, array, items, expected) in [
        (
            "openai",
            "data",
            r#"{"b64_json":"yes","b64_json":null}"#,
            None,
        ),
        (
            "openai",
            "data",
            r#"{"b64_json":null,"url":"https://example.test/image"}"#,
            Some(1),
        ),
        (
            "openai",
            "data",
            r#"{"nested":{"url":"https://example.test/image"}}"#,
            None,
        ),
        (
            "gemini",
            "predictions",
            r#"{"bytesBase64Encoded":"yes","bytesBase64Encoded":null}"#,
            None,
        ),
        (
            "gemini",
            "predictions",
            r#"{"raiFilteredReason":"filtered","raiFilteredReason":null}"#,
            None,
        ),
        (
            "gemini",
            "predictions",
            r#"{"gcsUri":"gs://bucket/image"},{"raiFilteredReason":"filtered"}"#,
            Some(1),
        ),
    ] {
        let body = format!(r#"{{"{array}":[{items}],"padding":"{padding}"}}"#);
        for chunk in [1, 17, body.len()] {
            let end = delivered(protocol, OpVerb::IMAGE, body.as_bytes(), 128, chunk);
            assert_eq!(
                end.open_units.get("images").copied(),
                expected,
                "{protocol}: {items}"
            );
        }
    }
}

/// The note an Imagen answer's ignored `usageMetadata` is logged with.
const IMAGEN_NOTE: &str = "usageMetadata on an Imagen :predict answer is not a billing basis";

fn imagen_notes(cap: &crate::codec_diagnostics::DiagnosticEvents) -> usize {
    crate::codec_diagnostics::diagnostic_texts(cap)
        .iter()
        .filter(|event| event.contains(IMAGEN_NOTE))
        .count()
}

/// [`delivered`] under the WARN capture subscriber.
fn delivered_noted(
    protocol: &str,
    operation: OpVerb,
    body: &[u8],
    cap: usize,
    chunk: usize,
) -> (End, crate::codec_diagnostics::DiagnosticEvents) {
    let (events, subscriber) = crate::codec_diagnostics::warnings();
    let end = crate::codec_diagnostics::with_default(&subscriber, || {
        delivered(protocol, operation, body, cap, chunk)
    });
    (end, events)
}

/// A same-dialect IMAGE relay at a cap above `body`, fed it whole, then cut by the far end's
/// transport after the first byte.
fn cut_after_body(
    protocol: &str,
    body: &[u8],
) -> (
    crate::exchange::reply::relay::Cut,
    crate::codec_diagnostics::DiagnosticEvents,
) {
    let handler = crate::codec::DECLS
        .iter()
        .find(|d| d.name == protocol)
        .unwrap()
        .handler
        .unwrap()
        .operation_handler(OpVerb::IMAGE)
        .unwrap();
    let mut relay = Relay::new_for_operation(
        RelayCtx {
            ingress: protocol,
            egress: protocol,
            far_is_stream: false,
            json_array: false,
            client_include_usage: false,
            request: None,
            handler,
            meter: true,
            translate_cap: body.len() + 1,
            reported_model: "",
        },
        OpVerb::IMAGE,
    );
    let (events, subscriber) = crate::codec_diagnostics::warnings();
    let cut = crate::codec_diagnostics::with_default(&subscriber, || {
        let _ = relay.feed(&common::TestHost, body);
        relay.cut(&common::TestHost, true)
    });
    (cut, events)
}

/// RED at cae831d: `Relay::cut` (`relay.rs:544-576`) bills `incurred_usage` (`:624-636`), which
/// runs `wire::reported_usage("gemini", ..)`, the Gemini CHAT reader's `recover_truncated_usage`
/// (`gemini/reader.rs:82-93`): `usageMetadata` bills as input 7 / output 9 (and an `"abc"` count is
/// refused). An Imagen answer is billed per image: its `usageMetadata` never bills.
#[test]
fn cut_imagen_answer_does_not_bill_usage_metadata() {
    for counts in [
        r#""promptTokenCount":7,"candidatesTokenCount":9"#,
        r#""promptTokenCount":7,"candidatesTokenCount":"abc""#,
    ] {
        let body = format!(
            r#"{{"predictions":[{{"bytesBase64Encoded":"AAAA"}},{{"bytesBase64Encoded":"BBBB"}}],"usageMetadata":{{{counts}}}}}"#
        );
        let (cut, events) = cut_after_body("gemini", body.as_bytes());
        assert_eq!(
            cut.reason, "mid-body-transport",
            "the caller had bytes: {counts}"
        );
        assert_eq!(cut.usage, None, "{counts}");
        assert_eq!(imagen_notes(&events), 1, "{counts}");
    }

    // A cut gpt-image-1 answer is read by its own image reader: the unreadable count is refused.
    let body = br#"{"data":[{"b64_json":"x"}],"usage":{"input_tokens":5,"output_tokens":"abc"}}"#;
    let (cut, _) = cut_after_body("openai", body);
    let usage = cut.usage.expect("the cut answer's own usage is read");
    assert_eq!(usage.refused_counts.len(), 1, "{usage:?}");
    assert!(
        usage.refused_counts[0].contains("output_tokens"),
        "{usage:?}"
    );
}

/// RED at cae831d: `RootUsage::image_count` (`root_usage.rs:490-496`) suppresses the Imagen count
/// whenever a root `usageMetadata` was seen (`"gemini" if !self.image_usage_present[1]`), so the
/// over-cap image arm (`relay.rs:452-463`) bills no `images`; the valid counts instead come back
/// as residual tokens through `GeminiImage::recover_response_billing` (`gemini/handler.rs:305-313`).
#[test]
fn imagen_usage_metadata_does_not_suppress_capped_image_count() {
    let payload = "x".repeat(2000);
    for usage in [
        r#"{"promptTokenCount":5,"candidatesTokenCount":2}"#.to_string(),
        format!(r#"{{"padding":"{}"}}"#, "x".repeat(1000)),
        "null".into(),
    ] {
        let body = format!(
            r#"{{"predictions":[{{"bytesBase64Encoded":"{payload}"}},{{"bytesBase64Encoded":"{payload}"}}],"usageMetadata":{usage}}}"#
        );
        for chunk in [1, 7, 128, body.len()] {
            let (end, events) =
                delivered_noted("gemini", OpVerb::IMAGE, body.as_bytes(), 128, chunk);
            assert_eq!(
                end.open_units.get("images"),
                Some(&2),
                "{usage}, chunk={chunk}"
            );
            assert_eq!(end.usage, None, "{usage}, chunk={chunk}");
            assert_eq!(imagen_notes(&events), 1, "{usage}, chunk={chunk}");
        }
    }
}

/// RED at cae831d: any root `usage` member suppresses the OpenAI count
/// (`"openai" if !self.image_usage_present[0]`, `root_usage.rs:495`), and
/// `OpenAiImage::recover_response_billing` (`openai_chat/handler.rs:514-521`) reads a `null` or
/// `{}` `usage` as a zero token line: nothing is billed.
#[test]
fn openai_null_usage_does_not_suppress_capped_image_count() {
    let payload = "x".repeat(2000);
    for usage in ["null", "{}"] {
        let body = format!(
            r#"{{"data":[{{"b64_json":"{payload}"}},{{"b64_json":"{payload}"}}],"usage":{usage}}}"#
        );
        for chunk in [1, 7, 128, body.len()] {
            let end = delivered("openai", OpVerb::IMAGE, body.as_bytes(), 128, chunk);
            assert_eq!(
                end.open_units.get("images"),
                Some(&2),
                "{usage}, chunk={chunk}"
            );
            assert_eq!(end.usage, None, "{usage}, chunk={chunk}");
        }
    }
}

/// RED at cae831d: cap 4096 is above the body, so `end()` takes the in-cap branch
/// (`relay.rs:468`); `far_reported_failure` (`:642-655`) is false (the Gemini chat reader refuses
/// it with `ir_parse`, `gemini/reader.rs:1031`); the default `extract_usage` (`cells.rs:65-67`)
/// fails its read, so `:490` stores `Decode`; `read_response` fails at
/// `gemini/handler.rs:752-757` (no `predictions`), and the `Err(_) if self.image_usage` arm
/// (`relay.rs:500-502`) bills what `GeminiImage::recover_response_billing` returns: residual tokens
/// (`image.input_tokens: 7`, `ir/image.rs:181-195`). `usageMetadata` is not an Imagen charge.
#[test]
fn in_cap_imagen_answer_without_predictions_does_not_bill_usage_metadata() {
    let body = br#"{"usageMetadata":{"promptTokenCount":7}}"#;
    for chunk in [7, body.len()] {
        let end = delivered("gemini", OpVerb::IMAGE, body, 4096, chunk);
        assert_eq!(end.usage, None, "chunk={chunk}");
        assert_eq!(
            end.tap_fault,
            Some(crate::codec::cells::UsageTapFault::Decode),
            "chunk={chunk}"
        );
        assert!(!end.open_units.contains_key("images"), "chunk={chunk}");
    }
}

/// Regression guard (GREEN at cae831d and after): a malformed in-cap Imagen answer keeps the usage
/// tap's decode fault. The prediction has no `bytesBase64Encoded`, `gcsUri` or
/// `raiFilteredReason`, so `read_image_response` fails (`gemini/handler.rs:772-774`) and the relay
/// stores `Decode`, whichever reader saw the failure first.
#[test]
fn malformed_in_cap_imagen_answer_keeps_its_decode_tap_fault() {
    let body = br#"{"predictions":[{"padding":"x"}]}"#;
    for chunk in [7, body.len()] {
        let end = delivered("gemini", OpVerb::IMAGE, body, 4096, chunk);
        assert_eq!(
            end.tap_fault,
            Some(crate::codec::cells::UsageTapFault::Decode),
            "chunk={chunk}"
        );
        assert_eq!(end.usage, None, "chunk={chunk}");
        assert!(!end.open_units.contains_key("images"), "chunk={chunk}");
    }
}

/// A SAME-DIALECT GEMINI TRANSCRIPTION IS BILLED (it was not: the op did not tap usage, so the
/// relay ended with no usage at all). Every `usageMetadata` count lands under its own class through
/// the one dialect table, uncapped and over the translate cap alike. Cap 256: the fixture's
/// `usageMetadata` value is ~150 bytes, so the over-cap `RootUsage` projection keeps it, while the
/// padded body is far past the cap.
#[test]
fn same_dialect_gemini_transcription_bills_thoughts_cached_and_tool_use() {
    let body = format!(
        r#"{{"candidates":[{{"content":{{"parts":[{{"text":"{}"}}],"role":"model"}},"finishReason":"STOP"}}],"usageMetadata":{{"promptTokenCount":20,"candidatesTokenCount":5,"thoughtsTokenCount":40,"cachedContentTokenCount":8,"toolUsePromptTokenCount":3,"totalTokenCount":68}}}}"#,
        "x".repeat(1024)
    );
    for cap in [body.len() + 1, 256] {
        for chunk in [1, 7, 128, body.len()] {
            let end = delivered("gemini", OpVerb::TRANSCRIPTION, body.as_bytes(), cap, chunk);
            let usage = end
                .usage
                .unwrap_or_else(|| panic!("billed (cap {cap}, chunk {chunk})"));
            // UNITS-COUNT-DRIFT C1 (A-33a): input is the 1.5.5 count (prompt 20 - cached 8); the
            // tool-use term 3 is its own class beside it, never inside input.
            assert_eq!(
                (usage.input, usage.output, usage.cache_read),
                (12, 45, Some(8)),
                "cap {cap}, chunk {chunk}"
            );
            assert_eq!(
                usage
                    .exact_counts
                    .as_ref()
                    .and_then(|exact| exact.get("tool_use_prompt_tokens")),
                Some(&busbar_plugin_sdk::count::Count::from(3_u64)),
                "cap {cap}, chunk {chunk}: tool-use is its own class"
            );
        }
    }
}

/// An operation whose usage tap reads nothing (as Imagen's does) while its reader hands back
/// `Billing::Tokens`: the OpenAI embeddings reader behind a tap that answers `Ok(None)`.
struct ReaderTokensOp;

impl ReaderTokensOp {
    fn embeddings() -> &'static dyn crate::codec::cells::OperationHandler {
        crate::codec::DECLS
            .iter()
            .find(|d| d.name == "openai")
            .unwrap()
            .handler
            .unwrap()
            .operation_handler(OpVerb::EMBEDDINGS)
            .unwrap()
    }
}

impl crate::codec::cells::OperationHandler for ReaderTokensOp {
    fn taps_usage(&self) -> bool {
        true
    }
    fn extract_usage(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _ingress: &str,
        _body: &[u8],
    ) -> Result<Option<busbar_plugin_sdk::billing::TokenUsage>, crate::codec::cells::UsageTapFault>
    {
        Ok(None)
    }
    fn read_request(
        &self,
        body: &[u8],
        content_type: &str,
    ) -> Result<Box<dyn crate::sdk::ir::handle::IrHandle>, crate::codec::cells::IngressReject> {
        Self::embeddings().read_request(body, content_type)
    }
    fn read_response(
        &self,
        host: &dyn crate::codec::cells::CodecHost,
        wire: &[u8],
    ) -> Result<Box<dyn crate::sdk::ir::handle::IrHandle>, crate::codec::cells::CodecError> {
        Self::embeddings().read_response(host, wire)
    }
}

static READER_TOKENS_OP: ReaderTokensOp = ReaderTokensOp;

/// A same-dialect non-chat answer relayed whole through [`ReaderTokensOp`], fed in `chunk`-byte pieces.
fn reader_tokens_end(body: &[u8], chunk: usize) -> End {
    let mut relay = Relay::new(RelayCtx {
        ingress: "openai",
        egress: "openai",
        far_is_stream: false,
        json_array: false,
        client_include_usage: false,
        request: None,
        handler: &READER_TOKENS_OP,
        meter: true,
        translate_cap: body.len() + 1,
        reported_model: "",
    });
    for piece in body.chunks(chunk) {
        let _ = relay.feed(&common::TestHost, piece);
    }
    relay.end(&common::TestHost)
}

/// MONEY, INTERFACE-MOVE row 11 (designer 1A, l9): "an operation reader's Tokens billing becomes the unit's
/// usage under the same rule, never dropped silently (wire.rs:290 open_units_of)." A non-chat answer whose
/// tap read nothing but whose operation reader hands back `Billing::Tokens` with a non-zero amount states
/// those tokens as the unit's usage (rows read stand) and no LEDGER_UNREAD; one whose reader's tokens read
/// nothing (a block naming only its zero total) follows l8: no usage class, ONE mark, LU_UNREADABLE (the
/// body is complete, not cut short). Nothing is estimated.
#[test]
fn an_operation_readers_tokens_become_the_units_usage_never_dropped_silently() {
    let read = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.5]}],"model":"gpt-wire","usage":{"prompt_tokens":5,"total_tokens":5}}"#;
    for chunk in [1, 7, read.len()] {
        let end = reader_tokens_end(read, chunk);
        let ctx = format!("reader tokens in {chunk}-byte pieces");
        assert!(!end.failed, "{ctx}: delivered");
        assert_eq!(
            end.usage.as_ref().map(|u| u.input),
            Some(5),
            "{ctx}: the reader's tokens are the unit's usage, never dropped: {:?}",
            end.usage
        );
        assert_eq!(end.unread, None, "{ctx}: tokens read are never marked");
        assert!(end.open_units.is_empty(), "{ctx}: {:?}", end.open_units);
    }

    let zero = br#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.5]}],"model":"gpt-wire","usage":{"total_tokens":0}}"#;
    for chunk in [1, 7, zero.len()] {
        let end = reader_tokens_end(zero, chunk);
        let ctx = format!("reader zero-total tokens in {chunk}-byte pieces");
        assert!(!end.failed, "{ctx}: delivered");
        assert_eq!(
            end.unread.map(crate::exchange::reply::Unread::wire_reason),
            Some(crate::ledger::LU_UNREADABLE),
            "{ctx}: one LEDGER_UNREAD, never a silent zero"
        );
        assert!(
            end.usage
                .as_ref()
                .is_none_or(|u| u.input == 0 && u.output == 0),
            "{ctx}: nothing estimated: {:?}",
            end.usage
        );
        assert!(end.open_units.is_empty(), "{ctx}: {:?}", end.open_units);
    }
}
