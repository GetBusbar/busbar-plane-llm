// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Image answers bill at the door: a gpt-image-1 answer's stated tokens, an Imagen answer's image
//! count, and a present unreadable gpt-image-1 count refused before its bytes are served.
//!
//! Each case feeds a same-dialect non-stream 200 answer through the production reply
//! (`Reply::new` / `Reply::feed`, the relay `on_piece` drives) and reads the caller's answer
//! through `to_caller`, the projection `far_answer` hands the kernel (verdict, fault reason).
use super::*;
use crate::codec_diagnostics::{diagnostic_texts, warnings, DiagnosticEvents};
use crate::exchange::reply::Piece;
use busbar_contract::operation::OpVerb;

const HOST: &dyn crate::codec::cells::CodecHost = crate::codec::test_host::HOST;

/// The note an Imagen answer's ignored `usageMetadata` is logged with.
const IMAGEN_NOTE: &str = "usageMetadata on an Imagen :predict answer is not a billing basis";

fn arrived(dialect: &'static str) -> Arrived {
    Arrived {
        dialect,
        operation: OpVerb::IMAGE,
        model: "model".into(),
        content_type: "application/json".into(),
        body: br#"{"prompt":"a cat"}"#.to_vec().into(),
        parsed: Some(serde_json::json!({"prompt":"a cat"})),
        path: if dialect == "gemini" {
            "/v1beta/models/imagen:predict".into()
        } else {
            "/v1/images/generations".into()
        },
        query: None,
        path_model: None,
    }
}

fn lane(dialect: &'static str) -> crate::exchange::shaping::Lane {
    crate::exchange::shaping::Lane {
        model: "model".into(),
        provider: "p".into(),
        dialect,
        path: None,
        path_base: None,
        options: vec![],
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

/// Feed `pieces` (the last one flagged last) as one same-dialect 200 `application/json` image
/// answer; every piece the caller would read, in order, with the WARN events logged meanwhile.
fn answer(dialect: &'static str, pieces: &[&[u8]]) -> (Vec<Piece<'static>>, DiagnosticEvents) {
    let arrived = arrived(dialect);
    let lane = lane(dialect);
    let ctx = ReplyCtx {
        arrived: &arrived,
        lane: &lane,
        intent: StreamIntent {
            wants_stream: false,
            client_include_usage: false,
        },
        passthrough: false,
        translate_cap: 65536,
    };
    let (cap, cap_subscriber) = warnings();
    let out = tracing::dispatcher::with_default(&cap_subscriber, || {
        let mut reply = Reply::new(HOST, &ctx, 200, &[(b"content-type", b"application/json")]);
        pieces
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                let piece = reply.feed(
                    HOST,
                    &ctx,
                    bytes,
                    i + 1 == pieces.len(),
                    At {
                        now_s: 1,
                        elapsed_ms: None,
                    },
                );
                Piece {
                    bytes: std::borrow::Cow::Owned(piece.bytes.into_owned()),
                    head: piece.head,
                    units: piece.units,
                    verdict: piece.verdict,
                    fault: piece.fault,
                    done: piece.done,
                    dropped: piece.dropped,
                    synthesized: piece.synthesized,
                    tap_fault: piece.tap_fault,
                }
            })
            .collect::<Vec<_>>()
    });
    (out, cap)
}

/// The caller's answer for one piece: `(verdict, fault reason)`.
fn verdict(piece: &Piece<'static>) -> (u32, String) {
    let answer = to_caller(piece.clone(), &mut Vec::new());
    (
        answer.verdict,
        String::from_utf8_lossy(&answer.fault_reason).into_owned(),
    )
}

fn notes(cap: &DiagnosticEvents) -> usize {
    diagnostic_texts(cap)
        .iter()
        .filter(|event| event.contains(IMAGEN_NOTE))
        .count()
}

/// RED at cae831d: `openai_chat/handler.rs:1136-1145` reads `usage` through `recorded_count` into
/// `ImageTokens`, and `ImageResp::billing` (`ir/image.rs:181-195`) puts them on `residual_units`,
/// so the relay's tap (`relay.rs:489`, default `extract_usage`, `cells.rs:65-66`) settles
/// `tokens_in == 0`, `tokens_out == 0`.
#[test]
fn gpt_image_answer_bills_its_stated_tokens_at_the_door() {
    let body: &[u8] =
        br#"{"data":[{"b64_json":"x"}],"usage":{"input_tokens":5,"output_tokens":272}}"#;
    let (pieces, _) = answer("openai", &[body]);
    let last = pieces.last().unwrap();
    assert_eq!(verdict(last).0, VERDICT_OK);
    assert_eq!((last.units.tokens_in, last.units.tokens_out), (5, 272));
    assert!(
        !last.units.open.contains_key("images"),
        "no per-image charge on top"
    );
    assert_eq!(last.bytes.as_ref(), body, "the answer is served");
}

/// RED at cae831d: `recorded_count` (`usage_count.rs:262-277`) reads `"abc"` as unknown and the
/// answer is served (`VERDICT_OK`, empty fault reason). Framed as a non-last piece, the early check
/// (`relay.rs:609-618`, from `exchange/reply/mod.rs:470`) reads the projection with the OpenAI
/// CHAT usage table, which has no `output_tokens` refusal.
#[test]
fn unreadable_gpt_image_count_is_refused_not_served() {
    let body: &[u8] =
        br#"{"data":[{"b64_json":"x"}],"usage":{"input_tokens":5,"output_tokens":"abc"}}"#;
    let refusal = "usage field `output_tokens` is present but is not a count";
    let (pieces, _) = answer("openai", &[body]);
    let (v, reason) = verdict(pieces.last().unwrap());
    assert_eq!(v, VERDICT_COUNT_REFUSED, "{reason}");
    assert!(reason.contains(refusal), "{reason}");

    let (pieces, _) = answer("openai", &[body, &b""[..]]);
    let (v, reason) = verdict(&pieces[0]);
    assert_eq!(
        v, VERDICT_COUNT_REFUSED,
        "refused on the first piece: {reason}"
    );
    assert!(reason.contains(refusal), "{reason}");
    assert!(
        pieces[0].bytes.is_empty(),
        "no byte is released before the refusal"
    );
}

/// RED at cae831d: a present `usage` of `null`, `{}` or `{"total_tokens":9}` reads as
/// `ImageTokens { Some(0), Some(0) }` (`recorded_count` reads absent as 0), so `cost_basis` is
/// `None` (`openai_chat/handler.rs:1179-1186`) and the answer bills 0 tokens and 0 images.
#[test]
fn gpt_image_answer_without_counts_bills_its_image_count() {
    for usage in ["null", "{}", r#"{"total_tokens":9}"#] {
        let body = format!(r#"{{"data":[{{"b64_json":"x"}},{{"b64_json":"y"}}],"usage":{usage}}}"#);
        let (pieces, _) = answer("openai", &[body.as_bytes()]);
        let last = pieces.last().unwrap();
        assert_eq!(verdict(last).0, VERDICT_OK, "{usage}");
        assert_eq!(last.units.open.get("images"), Some(&2), "{usage}");
        assert_eq!(
            (last.units.tokens_in, last.units.tokens_out),
            (0, 0),
            "{usage}"
        );
    }
}

/// RED at cae831d: `recorded_count` on a string `usage` reads every field absent (`"x".get(..)` is
/// `None`, read as 0): the answer is served, billed nothing.
#[test]
fn non_object_gpt_image_usage_is_refused() {
    let body: &[u8] = br#"{"data":[{"b64_json":"x"}],"usage":"x"}"#;
    let (pieces, _) = answer("openai", &[body]);
    let (v, reason) = verdict(pieces.last().unwrap());
    assert_eq!(v, VERDICT_COUNT_REFUSED, "{reason}");
    assert!(
        reason.contains("usage field `usage` is present but is not a count"),
        "{reason}"
    );
}

/// RED at cae831d: `gemini/handler.rs:733-746` reads `usageMetadata` into `ImageTokens`, so
/// `cost_basis` is `None` (`:790-797`) and the default tap (`cells.rs:65-66`) settles residual
/// tokens with no `images`. With `"candidatesTokenCount":"abc"` framed as a non-last piece, the
/// early check (`relay.rs:609-618`) reads the projection with the Gemini CHAT usage table and
/// refuses it (`VERDICT_COUNT_REFUSED`).
#[test]
fn imagen_answer_with_usage_metadata_bills_per_image_at_the_door() {
    for counts in [
        r#""promptTokenCount":7,"candidatesTokenCount":9"#,
        r#""promptTokenCount":7,"candidatesTokenCount":"abc""#,
    ] {
        let body = format!(
            r#"{{"predictions":[{{"bytesBase64Encoded":"AAAA"}},{{"bytesBase64Encoded":"BBBB"}}],"usageMetadata":{{{counts}}}}}"#
        );
        let mut framings: Vec<Vec<&[u8]>> = vec![vec![body.as_bytes()]];
        if counts.contains("abc") {
            framings.push(vec![body.as_bytes(), &b""[..]]);
        }
        for framing in framings {
            let (pieces, cap) = answer("gemini", &framing);
            for piece in &pieces {
                let (v, reason) = verdict(piece);
                assert_ne!(v, VERDICT_COUNT_REFUSED, "{counts}: {reason}");
            }
            let last = pieces.last().unwrap();
            assert_eq!(verdict(last).0, VERDICT_OK, "{counts}");
            assert_eq!(last.units.open.get("images"), Some(&2), "{counts}");
            assert_eq!(
                (last.units.tokens_in, last.units.tokens_out),
                (0, 0),
                "{counts}"
            );
            assert!(last.units.refused_counts.is_empty(), "{counts}");
            assert_eq!(notes(&cap), 1, "{counts}: {:?}", diagnostic_texts(&cap));
        }
    }
}
