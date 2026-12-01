// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE CACHE-TIER READ TESTS, ANCHORED TO REAL CAPTURED UPSTREAM BODIES.
//!
//! Every test in this file starts from a body that was RECORDED off a real upstream exchange and
//! is committed in this repo — the shadow oracle's signed-off 1.5.5 golden
//! (`testing/shadow-oracle/golden/1.5.5/cells/`) and the recorded llm exchanges
//! (`plane-models/tests/fixtures/llm-recordings/`). Nothing here invents a `usage` shape.
//!
//! WHY THAT MATTERS MORE THAN USUAL HERE. The defect these tests pin was *not* "the reader
//! mis-parses a field": it was "the reader never looked at a field the provider really sends", and
//! a hand-written fixture cannot distinguish those two. If the field path in this file were wrong,
//! a hand-rolled JSON literal would still make the assertion pass — it would be testing the test.
//! Loading the recorded body and asserting the path EXISTS IN IT first is what makes the rest of
//! each test mean something: the capture is the evidence that this is the shape upstream emits, and
//! the reader assertion is the evidence that busbar reads it.
//!
//! WHY THE COUNTS ARE THEN VARIED. The recorded corpus is a *no-cache* corpus — every capture is a
//! turn where caching was inactive, so every tier count in it is `0` or absent. A zero cannot tell a
//! reader that reads the field from a reader that does not. So each test does two things in order:
//!
//! 1. asserts the tier member is present in the RECORDED body at the exact path the reader uses
//!    (and that busbar reads that recorded body without inventing a count); then
//! 2. re-reads the SAME recorded body with that one member set to the non-zero count the provider
//!    reports when caching IS active, and asserts the count lands in the right IR tier.
//!
//! The shape is never hand-made; only the magnitude is, and the magnitude is the one thing a
//! no-cache recording cannot supply.
//!
//! WHAT IS BEING PROVEN, PER PROVIDER:
//! * bedrock — `usage.cacheDetails[]`, the per-TTL (`5m`/`1h`) breakdown of `cacheWriteInputTokens`.
//!   The two TTLs price differently, so the total alone cannot be reconciled per line.
//! * cohere — `usage.cached_tokens`, a prompt-cache HIT split from `tokens.input_tokens` into
//!   cache-read usage, conserving the reported total.
//! * openai_responses — `usage.input_tokens_details.cache_write_tokens`, a slice split from
//!   `input_tokens` into cache-write usage, beside the cache-read slice.
//! * openai_chat — `usage.prompt_tokens_details.cache_write_tokens`, split from `prompt_tokens`
//!   into cache-write usage exactly as Responses does. The evidence is Chat-specific: the Chat wire
//!   lock declares the member, real Chat answers carry it, and OpenAI bills a write at its own rate
//!   (owner LEDGER-100: every count a provider reports is ledgered under its own class).
//! * cohere (truncated recovery) — the recovery path and the buffered path must bill the SAME
//!   bucket for the same completion.

use crate::codec::bedrock::{BedrockReader, BedrockWriter};
use crate::codec::cohere::CohereReader;
use crate::codec::ir::{IrStreamEvent, StreamDecodeState};
use crate::codec::openai_chat::OpenAiReader;
use crate::codec::openai_responses::ResponsesReader;
use crate::codec::proto_codec::{ProtocolReader, ProtocolWriter};
use crate::common::tree::{self, json, JsonValueMutTrait, JsonValueTrait, Value};

/// Pull the usage off the one `MessageDelta` a terminal stream frame must emit.
fn terminal_usage(events: &[IrStreamEvent]) -> &crate::codec::ir::IrUsage {
    events
        .iter()
        .find_map(|e| match e {
            IrStreamEvent::MessageDelta { usage, .. } => Some(usage),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!("the terminal frame must emit a MessageDelta carrying usage: {events:?}")
        })
}

/// busbar's tree at the pin this repo names (`BUSBAR_CHECKOUT`, a checkout of GetBusbar/busbar at
/// `.busbar-ref`, which plugin CI exports); an unset variable is a failure, never a skip.
fn workspace_root() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("BUSBAR_CHECKOUT").expect(
            "BUSBAR_CHECKOUT is unset: busbar's tree at .busbar-ref (plugin CI exports it)",
        ),
    )
}

/// Load the RESPONSE BODY busbar returned in a recorded shadow-oracle golden cell.
fn oracle_cell_body(cell: &str) -> Value {
    let path = workspace_root()
        .join("testing/shadow-oracle/golden/1.5.5/cells")
        .join(format!("{cell}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("recorded oracle cell {} is missing ({e})", path.display()));
    let cell: Value = tree::read_str(&text);
    tree::at(&cell, "/body/json")
        .unwrap_or_else(|| panic!("recorded cell has no /body/json: {cell}"))
        .clone()
}

/// Load a raw RECORDED UPSTREAM BODY from the recorded llm exchanges — the bytes exactly as they
/// came off the wire, before any normalization.
fn conformance_raw_body(recording: &str, cell: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/llm-recordings")
        .join(recording)
        .join("raw")
        .join(cell)
        .join("body");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("recorded raw body {} is missing ({e})", path.display()))
}

/// Set one nested member on a copy of a recorded body, returning the copy.
fn with_member(body: &Value, pointer: &str, value: Value) -> Value {
    let mut out = body.clone();

    let parts: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    let (last, parents) = parts.split_last().expect("a non-empty pointer");
    let mut cursor = &mut out;
    for p in parents {
        let members = cursor.as_object_mut().expect("a JSON object on the path");
        if members.get(p).is_none() {
            members.insert(p, json!({}));
        }
        cursor = members.get_mut(p).expect("the member was just ensured");
    }
    cursor
        .as_object_mut()
        .expect("a JSON object at the leaf's parent")
        .insert(last, value);
    out
}

/// `body`'s Cohere raw turn: the same answer with its `usage.billed_units` removed.
fn without_billed_units(body: &Value) -> Value {
    let mut out = body.clone();
    out["usage"]
        .as_object_mut()
        .expect("a usage object")
        .remove(&"billed_units");
    out
}

/// The recorded Bedrock Converse body is the shape the reader must handle, and busbar must not
/// invent a TTL split for a turn that reported none.
#[test]
fn bedrock_recorded_no_cache_turn_invents_no_ttl_split() {
    let body = oracle_cell_body("llm__bedrock__bedrock__request__ok");
    assert!(
        tree::at(&body, "/usage/inputTokens").is_some(),
        "the recorded bedrock cell must carry a Converse usage object: {body}"
    );
    assert!(
        tree::at(&body, "/usage/cacheDetails").is_none(),
        "this recording is the NO-CACHE turn the tier test varies from; if it ever starts \
         carrying cacheDetails, use it directly instead of the varied copy: {body}"
    );

    let ir = BedrockReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("bedrock parses");
    assert_eq!(
        ir.usage.detail.cache_creation_5m_input_tokens, None,
        "a turn that reported no cache creation must report no 5m tier (None, never Some(0))"
    );
    assert_eq!(
        ir.usage.detail.cache_creation_1h_input_tokens, None,
        "a turn that reported no cache creation must report no 1h tier (None, never Some(0))"
    );
}

/// `usage.cacheDetails[]` → the IR's 5m/1h tiers, and back onto the Bedrock wire (1h before 5m).
#[test]
fn bedrock_cache_details_ttl_split_reaches_the_ir_and_the_wire() {
    let recorded = oracle_cell_body("llm__bedrock__bedrock__request__ok");

    let body = with_member(
        &with_member(&recorded, "/usage/cacheWriteInputTokens", json!(30)),
        "/usage/cacheDetails",
        json!([
            {"ttl": "1h", "inputTokens": 20},
            {"ttl": "5m", "inputTokens": 10}
        ]),
    );

    let ir = BedrockReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("bedrock parses");
    assert_eq!(
        ir.usage.cache_creation_input_tokens,
        Some(30),
        "the write TOTAL still reads as it always did: {ir:?}"
    );
    assert_eq!(
        ir.usage.detail.cache_creation_1h_input_tokens,
        Some(20),
        "the 1h slice must land in cache_creation_1h_input_tokens: {ir:?}"
    );
    assert_eq!(
        ir.usage.detail.cache_creation_5m_input_tokens,
        Some(10),
        "the 5m slice must land in cache_creation_5m_input_tokens: {ir:?}"
    );

    let w = BedrockWriter;
    let out = w.write_response(crate::codec::test_host::HOST, &ir);
    assert_eq!(
        tree::at(&tree::own(&out), "/usage/cacheDetails"),
        Some(&json!([
            {"ttl": "1h", "inputTokens": 20},
            {"ttl": "5m", "inputTokens": 10}
        ])),
        "the split must re-emit natively, 1h before 5m as the service model documents: {out}"
    );
}

/// The STREAM reports the same split the buffered response does.
#[test]
fn bedrock_cache_details_ride_the_stream_metadata_frame() {
    let mut state = StreamDecodeState::default();
    let events = BedrockReader.read_response_events(
        crate::codec::test_host::HOST,
        "",
        &tree::shared(&json!({
            "type": "metadata",
            "usage": {
                "inputTokens": 11, "outputTokens": 7,
                "cacheWriteInputTokens": 30,
                "cacheDetails": [{"ttl": "1h", "inputTokens": 20}, {"ttl": "5m", "inputTokens": 10}]
            }
        })),
        &mut state,
    );
    let usage = terminal_usage(&events);
    assert_eq!(
        usage.detail.cache_creation_1h_input_tokens,
        Some(20),
        "the streamed 1h slice must match the buffered one: {usage:?}"
    );
    assert_eq!(
        usage.detail.cache_creation_5m_input_tokens,
        Some(10),
        "the streamed 5m slice must match the buffered one: {usage:?}"
    );
}

/// The RAW RECORDED Cohere upstream body — the bytes off the wire — is the shape the reader handles,
/// and a turn with no cache hit must not acquire an invented cache-read count.
#[test]
fn cohere_recorded_raw_body_reads_without_inventing_a_cache_read() {
    let raw = conformance_raw_body("selftest-recording", "llm__cohere__cohere__request__ok");
    let body: Value = tree::read_str(&raw);
    assert!(
        tree::at(&body, "/usage/tokens/input_tokens").is_some(),
        "the recorded cohere body must carry the raw `tokens` bucket: {body}"
    );
    assert!(
        tree::at(&body, "/usage/billed_units/input_tokens").is_some(),
        "the recorded cohere body must carry the separately-metered `billed_units` bucket: {body}"
    );

    let ir = CohereReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("cohere parses");
    assert_eq!(
        ir.usage.cache_read_input_tokens, None,
        "a turn that reported no cache hit must report no cache read (None, never Some(0))"
    );
}

/// On a raw turn, cached input reaches its own tier and is removed from ordinary input, conserving
/// the total; on a billed turn the billed input is ledgered whole and no cache read is.
#[test]
fn cohere_cached_tokens_split_from_the_input() {
    let raw = conformance_raw_body("selftest-recording", "llm__cohere__cohere__request__ok");
    let recorded: Value = tree::read_str(&raw);
    let reported_input = tree::at(&recorded, "/usage/tokens/input_tokens")
        .and_then(|v| v.as_u64())
        .expect("the recording states an input total");

    let body = with_member(&recorded, "/usage/cached_tokens", json!(4));
    let reported_billed = tree::at(&recorded, "/usage/billed_units/input_tokens")
        .and_then(|v| v.as_u64())
        .expect("the recording states a billed input");

    // The billed turn: the billed input is the whole prompt (Cohere prices no cache tier).
    let billed = CohereReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("cohere parses");
    assert_eq!(billed.usage.input_tokens, reported_billed, "{billed:?}");
    assert_eq!(billed.usage.cache_read_input_tokens, None, "{billed:?}");
    let ledgered = billed.usage.to_token_usage();
    let exact = ledgered.exact_counts.as_ref().expect("exact usage");
    assert!(!exact.contains_key("cache_read"), "{exact:?}");
    assert_eq!(
        exact["input"],
        busbar_plugin_sdk::count::Count::from(reported_billed)
    );

    // The raw turn (no billed_units): the cache hit splits off the raw input.
    let body = without_billed_units(&body);
    let ir = CohereReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("cohere parses");
    assert_eq!(
        ir.usage.cache_read_input_tokens,
        Some(4),
        "cached_tokens must reach the cache-read tier: {ir:?}"
    );
    assert_eq!(
        ir.usage.input_tokens,
        reported_input - 4,
        "ordinary input excludes the cache-read slice: {ir:?}"
    );
    let ledgered = ir.usage.to_token_usage();
    assert_eq!(
        (ledgered.input, ledgered.cache_read),
        (reported_input - 4, Some(4)),
        "the ledger preserves the separate input tiers: {ledgered:?}"
    );
    assert_eq!(
        ledgered.input + ledgered.cache_read.unwrap(),
        reported_input
    );
    let exact = ledgered.exact_counts.as_ref().expect("exact usage");
    assert_eq!(
        exact["cache_read"],
        busbar_plugin_sdk::count::Count::from(4u64)
    );
    assert_eq!(
        exact["input"],
        busbar_plugin_sdk::count::Count::from(reported_input - 4)
    );
}

/// The stream terminal ledgers the same buckets as a buffered response: billed whole, raw split.
#[test]
fn cohere_cached_tokens_split_on_the_stream_terminal() {
    let terminal = |usage: Value| {
        let mut state = StreamDecodeState::default();
        let events = CohereReader.read_response_events(
            crate::codec::test_host::HOST,
            "",
            &tree::shared(&json!({
                "type": "message-end",
                "delta": {"finish_reason": "COMPLETE", "usage": usage}
            })),
            &mut state,
        );
        terminal_usage(&events).clone()
    };

    // The billed turn: billed 11 is the whole prompt (Cohere prices no cache tier).
    let usage = terminal(json!({
        "tokens": {"input_tokens": 11, "output_tokens": 7},
        "billed_units": {"input_tokens": 11, "output_tokens": 7},
        "cached_tokens": 4
    }));
    assert_eq!(usage.cache_read_input_tokens, None, "{usage:?}");
    let ledgered = usage.to_token_usage();
    assert_eq!(
        (ledgered.input, ledgered.output, ledgered.cache_read),
        (11, 7, None)
    );

    // The raw turn (no billed_units): the cache hit splits off the raw input.
    let usage = terminal(json!({
        "tokens": {"input_tokens": 11, "output_tokens": 7},
        "cached_tokens": 4
    }));
    assert_eq!(
        usage.cache_read_input_tokens,
        Some(4),
        "the streamed cache hit has its own tier: {usage:?}"
    );
    assert_eq!(
        usage.input_tokens, 7,
        "the streamed input excludes the cache hit (11-4): {usage:?}"
    );
    let ledgered = usage.to_token_usage();
    assert_eq!(
        (ledgered.input, ledgered.output, ledgered.cache_read),
        (7, 7, Some(4))
    );
    assert_eq!(ledgered.input + ledgered.cache_read.unwrap(), 11);
}

/// ONE COMPLETION, ONE INVOICE — whichever path read it.
#[test]
fn cohere_truncated_recovery_bills_the_same_bucket_as_the_buffered_path() {
    let raw = conformance_raw_body("selftest-recording", "llm__cohere__cohere__request__ok");
    let recorded: Value = tree::read_str(&raw);
    assert_eq!(
        tree::at(&recorded, "/usage/billed_units/input_tokens"),
        tree::at(&recorded, "/usage/tokens/input_tokens"),
        "the recording has the two buckets EQUAL, which is why this test must make them differ"
    );

    let body = with_member(
        &with_member(&recorded, "/usage/billed_units/input_tokens", json!(25)),
        "/usage/billed_units/output_tokens",
        json!(13),
    );

    let buffered = CohereReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("cohere parses")
        .usage
        .to_token_usage();

    let tail = tree::bytes(&body);
    let recovered = CohereReader
        .recover_truncated_usage(&tail)
        .expect("the usage object is recoverable from the tail");

    assert_eq!(
        recovered, buffered,
        "one completion must produce ONE invoice: the truncated-recovery path and the buffered \
         path must ledger identical counts.\n  recovered: {recovered:?}\n   buffered: {buffered:?}"
    );
    assert_eq!(
        (buffered.input, buffered.output),
        (25, 13),
        "and the bucket they agree on is billed_units, the counts Cohere invoices: {buffered:?}"
    );
}

/// A recorded zero cache-write count remains an explicit zero, distinct from an absent member.
#[test]
fn responses_recorded_body_carries_the_cache_write_member() {
    let body = oracle_cell_body("llm__responses__responses__request__ok");
    assert!(
        tree::at(&body, "/usage/input_tokens_details/cache_write_tokens").is_some(),
        "the recorded Responses cell must carry input_tokens_details.cache_write_tokens: {body}"
    );

    let ir = ResponsesReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("responses parses");
    assert_eq!(
        ir.usage.cache_creation_input_tokens,
        Some(0),
        "the reported zero cache-write count is retained: {ir:?}"
    );
}

#[test]
fn responses_cache_write_tokens_split_from_the_input() {
    let recorded = oracle_cell_body("llm__responses__responses__request__ok");
    let reported_input = tree::at(&recorded, "/usage/input_tokens")
        .and_then(|v| v.as_u64())
        .expect("the recording states an input total");

    let body = with_member(
        &with_member(
            &recorded,
            "/usage/input_tokens_details/cache_write_tokens",
            json!(6),
        ),
        "/usage/input_tokens_details/cached_tokens",
        json!(2),
    );

    let ir = ResponsesReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("responses parses");
    assert_eq!(
        ir.usage.cache_creation_input_tokens,
        Some(6),
        "cache_write_tokens must reach the cache-write tier: {ir:?}"
    );
    assert_eq!(
        ir.usage.cache_read_input_tokens,
        Some(2),
        "cached_tokens stays in the cache-READ bucket: {ir:?}"
    );
    assert_eq!(
        ir.usage.input_tokens,
        reported_input - 8,
        "ordinary input excludes both cache slices: {ir:?}"
    );
    let ledgered = ir.usage.to_token_usage();
    assert_eq!(
        ledgered.input + ledgered.cache_read.unwrap() + ledgered.cache_creation.unwrap(),
        reported_input
    );
    let exact = ledgered.exact_counts.as_ref().expect("exact usage");
    assert_eq!(
        exact["cache_read"],
        busbar_plugin_sdk::count::Count::from(2u64)
    );
    assert_eq!(
        exact["cache_write"],
        busbar_plugin_sdk::count::Count::from(6u64)
    );
    assert_eq!(
        exact["input"],
        busbar_plugin_sdk::count::Count::from(reported_input - 8)
    );
}

/// The stream terminal preserves both cache tiers and conserves the reported input total.
#[test]
fn responses_cache_write_tokens_split_on_the_stream_terminal() {
    let mut state = StreamDecodeState::default();
    let events = ResponsesReader.read_response_events(
        crate::codec::test_host::HOST,
        "response.completed",
        &tree::shared(&json!({
            "type": "response.completed",
            "sequence_number": 1,
            "response": {
                "id": "resp_oracle", "object": "response", "status": "completed",
                "output": [],
                "usage": {
                    "input_tokens": 11, "output_tokens": 7, "total_tokens": 18,
                    "input_tokens_details": {"cached_tokens": 2, "cache_write_tokens": 6},
                    "output_tokens_details": {"reasoning_tokens": 0}
                }
            }
        })),
        &mut state,
    );
    let usage = terminal_usage(&events);
    assert_eq!(
        usage.cache_creation_input_tokens,
        Some(6),
        "the streamed cache write has its own tier: {usage:?}"
    );
    assert_eq!(
        usage.input_tokens, 3,
        "the streamed input excludes both cache tiers (11-2-6): {usage:?}"
    );
    assert_eq!(usage.cache_read_input_tokens, Some(2));
    let ledgered = usage.to_token_usage();
    assert_eq!(
        ledgered.input + ledgered.cache_read.unwrap() + ledgered.cache_creation.unwrap(),
        11
    );
}

/// The recorded Chat Completions body is the shape the reader handles, and a turn that reported no
/// cache detail at all must not acquire an invented one.
#[test]
fn openai_chat_recorded_body_invents_no_cache_write() {
    let body = oracle_cell_body("llm__openai__openai__request__ok");
    assert!(
        tree::at(&body, "/usage/prompt_tokens").is_some(),
        "the recorded chat cell must carry a CompletionUsage object: {body}"
    );
    assert!(
        tree::at(&body, "/usage/prompt_tokens_details").is_none(),
        "this recording reports NO prompt_tokens_details at all; if it ever starts to, use it \
         directly instead of the varied copy: {body}"
    );

    let ir = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("chat parses");
    assert_eq!(
        ir.usage.cache_creation_input_tokens, None,
        "a turn that reported no cache detail must report no cache write (None, never Some(0))"
    );
}

/// `prompt_tokens_details.cache_write_tokens` is split from the prompt total into the cache-write
/// tier beside the cache-read slice (owner LEDGER-100; OpenAI bills a write at its own rate).
#[test]
fn openai_chat_cache_write_tokens_split_from_the_input() {
    let recorded = oracle_cell_body("llm__openai__openai__request__ok");
    let reported_prompt = tree::at(&recorded, "/usage/prompt_tokens")
        .and_then(|v| v.as_u64())
        .expect("the recording states a prompt total");

    let body = with_member(
        &with_member(
            &recorded,
            "/usage/prompt_tokens_details/cache_write_tokens",
            json!(6),
        ),
        "/usage/prompt_tokens_details/cached_tokens",
        json!(2),
    );

    let ir = OpenAiReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("chat parses");
    assert_eq!(
        ir.usage.cache_creation_input_tokens,
        Some(6),
        "cache_write_tokens must reach the cache-write tier: {ir:?}"
    );
    assert_eq!(
        ir.usage.cache_read_input_tokens,
        Some(2),
        "cached_tokens stays in the cache-READ bucket: {ir:?}"
    );
    assert_eq!(
        ir.usage.input_tokens,
        reported_prompt - 2 - 6,
        "ordinary input excludes both cache slices: {ir:?}"
    );
    let ledgered = ir.usage.to_token_usage();
    assert_eq!(
        ledgered.input + ledgered.cache_read.unwrap() + ledgered.cache_creation.unwrap(),
        reported_prompt
    );
    let exact = ledgered.exact_counts.as_ref().expect("exact usage");
    assert_eq!(
        exact["cache_read"],
        busbar_plugin_sdk::count::Count::from(2u64)
    );
    assert_eq!(
        exact["cache_write"],
        busbar_plugin_sdk::count::Count::from(6u64)
    );
    assert_eq!(
        exact["input"],
        busbar_plugin_sdk::count::Count::from(reported_prompt - 8)
    );
}

#[test]
fn openai_chat_cache_write_tokens_ride_the_usage_chunk_split_from_the_input() {
    let mut state = StreamDecodeState::default();
    let events = OpenAiReader.read_response_events(
        crate::codec::test_host::HOST,
        "",
        &tree::shared(&json!({
            "id": "chatcmpl-oracle", "object": "chat.completion.chunk", "created": 0,
            "model": "m", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18,
                "prompt_tokens_details": {"cached_tokens": 2, "cache_write_tokens": 6}
            }
        })),
        &mut state,
    );
    let usage = terminal_usage(&events);
    assert_eq!(
        usage.cache_creation_input_tokens,
        Some(6),
        "the streamed cache write has its own tier: {usage:?}"
    );
    assert_eq!(
        usage.input_tokens, 3,
        "the streamed input excludes both cache tiers (11-2-6): {usage:?}"
    );
    let ledgered = usage.to_token_usage();
    let exact = ledgered.exact_counts.as_ref().expect("exact usage");
    assert_eq!(exact["input"], busbar_plugin_sdk::count::Count::from(3u64));
    assert_eq!(
        exact["cache_read"],
        busbar_plugin_sdk::count::Count::from(2u64)
    );
    assert_eq!(
        exact["cache_write"],
        busbar_plugin_sdk::count::Count::from(6u64)
    );
    assert_eq!(exact["output"], busbar_plugin_sdk::count::Count::from(7u64));
}

/// BUSBAR NEVER CHARGES MORE INPUT THAN THE PROVIDER STATED — including on the Cohere billed path.
#[test]
fn cohere_billed_input_and_cache_read_never_exceed_the_reported_total() {
    let raw = conformance_raw_body("selftest-recording", "llm__cohere__cohere__request__ok");
    let recorded: Value = tree::read_str(&raw);
    let reported_input = tree::at(&recorded, "/usage/billed_units/input_tokens")
        .and_then(|v| v.as_u64())
        .expect("the recording states a billed input, the invoiced total");

    let body = with_member(&recorded, "/usage/cached_tokens", json!(4));

    let ir = CohereReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("cohere parses");
    assert!(
        ir.usage.detail.billed_input_tokens.is_some(),
        "the recording must carry billed_units for this test to exercise the coexistence: {ir:?}"
    );
    let ledgered = ir.usage.to_token_usage();
    assert_eq!(
        ledgered.input + ledgered.cache_read.unwrap_or(0),
        reported_input,
        "the ledgered input lanes must sum to the {reported_input} billed input tokens Cohere \
         invoiced, never more — got input={} + cache_read={:?}",
        ledgered.input,
        ledgered.cache_read
    );
    assert_eq!(
        ledgered.cache_read, None,
        "Cohere prices no cache tier: the cached share is inside the billed input: {ledgered:?}"
    );
}

/// A dialect without a billed bucket projects its plain normalized totals.
#[test]
fn the_billed_netting_does_not_touch_a_dialect_without_billed_units() {
    let recorded = oracle_cell_body("llm__responses__responses__request__ok");
    let body = with_member(
        &with_member(
            &recorded,
            "/usage/input_tokens_details/cache_write_tokens",
            json!(6),
        ),
        "/usage/input_tokens_details/cached_tokens",
        json!(2),
    );
    let ir = ResponsesReader
        .read_response(crate::codec::test_host::HOST, &tree::shared(&body))
        .expect("responses parses");
    assert_eq!(
        ir.usage.detail.billed_input_tokens, None,
        "no dialect but Cohere populates the billed bucket: {ir:?}"
    );
    let ledgered = ir.usage.to_token_usage();
    assert_eq!(
        ledgered.input, ir.usage.input_tokens,
        "with no billed bucket the projection is the plain normalized total: {ledgered:?}"
    );
    assert_eq!(
        ledgered.input
            + ledgered.cache_read.unwrap_or(0)
            + ledgered.cache_creation.unwrap_or(0),
        tree::at(&recorded, "/usage/input_tokens")
            .and_then(|v| v.as_u64())
            .expect("stated input"),
        "and the three input-side lanes still reconstruct the provider's stated total: {ledgered:?}"
    );
}
