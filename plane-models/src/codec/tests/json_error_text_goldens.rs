// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! ERROR-TEXT GOLDENS (REVIEW-B B3, DES-PLANE-JSON r3 §4.1): the parser's own words that reach a
//! client's 400 (`IngressReject::BadRequest`), an operation's `CodecError::Malformed`, or an
//! operator's settings refusal, at every site that renders the parser error into that text.
//! Written against the library in use today and asserted as literals, so the flip to the facade
//! has to keep each text or declare its change.
//!
//! Every site reads a dynamic `Value`, so only the document's form can be refused here (syntax,
//! end of input, trailing bytes, invalid UTF-8, nesting); a missing member or a wrong type is
//! refused later, in the plane's own words, which these goldens do not cover.

use crate::codec::cells::{IngressReject, OperationHandler};
use crate::codec::{bedrock, cohere, gemini, openai_chat};
use busbar_contract::codec::CodecError;

fn nested(depth: usize) -> String {
    format!("{}{}", "[".repeat(depth), "]".repeat(depth))
}

/// Each refused body and the text the parser gives it today.
fn refused() -> Vec<(Vec<u8>, &'static str)> {
    vec![
        (br#"{"a":}"#.to_vec(), "expected value at line 1 column 6"),
        (
            br#"{"a":"#.to_vec(),
            "EOF while parsing a value at line 1 column 5",
        ),
        (b"{} x".to_vec(), "trailing characters at line 1 column 4"),
        (
            b"{\"a\":\"\xff\"}".to_vec(),
            "invalid unicode code point at line 1 column 8",
        ),
        (
            nested(128).into_bytes(),
            "recursion limit exceeded at line 1 column 128",
        ),
    ]
}

type RequestSite = fn(&[u8]) -> Option<IngressReject>;
type ResponseSite = fn(&[u8]) -> Option<CodecError>;

const JSON: &str = crate::codec::protocol::APPLICATION_JSON;

/// Every request reader that renders the parser's error into its 400 text.
fn request_sites() -> [(&'static str, RequestSite); 14] {
    [
        ("cohere embeddings", |b: &[u8]| {
            cohere::handler::read_embeddings_request(b, JSON).err()
        }),
        ("cohere rerank", |b: &[u8]| {
            cohere::handler::read_rerank_request(b, JSON).err()
        }),
        ("gemini transcription", |b: &[u8]| {
            gemini::handler::read_transcription_request(b, JSON).err()
        }),
        ("gemini speech", |b: &[u8]| {
            gemini::handler::read_speech_request(b, JSON).err()
        }),
        ("gemini image", |b: &[u8]| {
            gemini::handler::read_image_request(b, JSON).err()
        }),
        ("gemini embeddings", |b: &[u8]| {
            gemini::handler::read_embeddings_request(b, JSON).err()
        }),
        ("bedrock image", |b: &[u8]| {
            bedrock::handler::read_image_request(b, JSON).err()
        }),
        ("bedrock embeddings", |b: &[u8]| {
            bedrock::handler::read_embeddings_request(b, JSON).err()
        }),
        ("bedrock rerank", |b: &[u8]| {
            bedrock::handler::read_rerank_request(b, JSON).err()
        }),
        ("openai speech", |b: &[u8]| {
            openai_chat::handler::read_speech_request(b, JSON).err()
        }),
        ("openai embeddings", |b: &[u8]| {
            openai_chat::handler::read_embeddings_request(b, JSON).err()
        }),
        ("openai image", |b: &[u8]| {
            openai_chat::handler::read_image_request(b, JSON).err()
        }),
        ("openai moderation", |b: &[u8]| {
            openai_chat::handler::read_moderation_request(b, JSON).err()
        }),
        ("chat request", |b: &[u8]| {
            crate::codec::chat_handle::ChatOperation("openai")
                .read_request(b, JSON)
                .err()
        }),
    ]
}

/// Every response reader that renders the parser's error into its `Malformed` text.
fn response_sites() -> [(&'static str, ResponseSite); 13] {
    [
        ("cohere embeddings", |b: &[u8]| {
            cohere::handler::read_embeddings_response(b).err()
        }),
        ("cohere rerank", |b: &[u8]| {
            cohere::handler::read_rerank_response(b).err()
        }),
        ("gemini transcription", |b: &[u8]| {
            gemini::handler::read_transcription_response(b).err()
        }),
        ("gemini speech", |b: &[u8]| {
            gemini::handler::read_speech_response(b).err()
        }),
        ("gemini image", |b: &[u8]| {
            gemini::handler::read_image_response(b).err()
        }),
        ("gemini embeddings", |b: &[u8]| {
            gemini::handler::read_embeddings_response(b).err()
        }),
        ("bedrock image", |b: &[u8]| {
            bedrock::handler::read_image_response(b).err()
        }),
        ("bedrock embeddings", |b: &[u8]| {
            bedrock::handler::read_embeddings_response(b).err()
        }),
        ("bedrock rerank", |b: &[u8]| {
            bedrock::handler::read_rerank_response(b).err()
        }),
        ("openai embeddings", |b: &[u8]| {
            openai_chat::handler::read_embeddings_response(b).err()
        }),
        ("openai image", |b: &[u8]| {
            openai_chat::handler::read_image_response(b).err()
        }),
        ("openai moderation", |b: &[u8]| {
            openai_chat::handler::read_moderation_response(b).err()
        }),
        ("chat response", |b: &[u8]| {
            crate::codec::chat_handle::ChatOperation("openai")
                .read_response(crate::codec::test_host::HOST, b)
                .err()
        }),
    ]
}

#[test]
fn a_request_readers_400_carries_the_parsers_text() {
    for (site, read) in request_sites() {
        for (body, text) in refused() {
            assert_eq!(
                read(&body),
                Some(IngressReject::BadRequest(text.to_owned())),
                "{site}: {}",
                String::from_utf8_lossy(&body)
            );
        }
    }
}

#[test]
fn a_response_readers_malformed_text_is_the_parsers_text() {
    for (site, read) in response_sites() {
        for (body, text) in refused() {
            assert_eq!(
                read(&body),
                Some(CodecError::Malformed(text.to_owned())),
                "{site}: {}",
                String::from_utf8_lossy(&body)
            );
        }
    }
}

#[test]
fn a_settings_refusal_carries_the_parsers_text() {
    for (body, text) in refused() {
        assert_eq!(
            crate::exchange::settings::read(&body).err().as_deref(),
            Some(text),
            "{}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(
            crate::exchange::settings::webhooks(&body).err(),
            Some(format!("`webhooks`: {text}")),
            "{}",
            String::from_utf8_lossy(&body)
        );
    }
}
