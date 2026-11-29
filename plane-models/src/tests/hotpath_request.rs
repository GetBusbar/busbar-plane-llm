// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The same-dialect request relay's per-lane constants (the wire model's JSON spelling, a path
//! base's reshaped members) are not rebuilt for every request: allocation guards, and goldens that
//! pin the bytes the far end is sent.

use crate::exchange::attempt::relay_request;
use crate::exchange::shaping::FarShape;
use crate::exchange::work::{self, MODEL_ENCODES, RESHAPE_BUILDS};

fn shape<'a>(
    dialect: &'static str,
    wire_model: &'a str,
    path_base: Option<&'a str>,
) -> FarShape<'a> {
    FarShape {
        dialect,
        wire_model,
        default_max_tokens: None,
        prompt_caching: false,
        caps: Default::default(),
        path_base,
    }
}

const ALIAS_BODY: &[u8] = br#"{"model":"alias","messages":[{"role":"user","content":"hi"}]}"#;

/// An alias lane's request build writes the one output buffer and nothing else.
#[test]
fn an_alias_lane_request_does_not_encode_its_model() {
    let lane = shape("openai", "gpt-4o-2024-08-06", None);
    let _ = relay_request(lane, "application/json", ALIAS_BODY).expect("warm-up");
    let before = work::read(&MODEL_ENCODES);
    let out = relay_request(lane, "application/json", ALIAS_BODY).expect("relayed");
    let n = work::read(&MODEL_ENCODES) - before;
    println!("GUARD alias-lane relay_request: {n} model encodes per request");
    assert_eq!(
        out.bytes.as_ref(),
        br#"{"model":"gpt-4o-2024-08-06","messages":[{"role":"user","content":"hi"}]}"#.as_slice()
    );
    assert_eq!(n, 0, "the wire model is encoded per request");
}

/// A `path_base` lane (Claude on Vertex) reshapes its body from members the far end's dialect fixes.
#[test]
fn a_path_base_lane_request_does_not_rebuild_its_reshape() {
    let lane = shape("anthropic", "claude-sonnet", Some("/v1/projects/p/models"));
    let body: &[u8] =
        br#"{"model":"alias","max_tokens":5,"messages":[{"role":"user","content":"hi"}]}"#;
    let first = relay_request(lane, "application/json", body).expect("warm-up");
    let (builds, encodes) = (work::read(&RESHAPE_BUILDS), work::read(&MODEL_ENCODES));
    let out = relay_request(lane, "application/json", body).expect("relayed");
    let (builds, encodes) = (
        work::read(&RESHAPE_BUILDS) - builds,
        work::read(&MODEL_ENCODES) - encodes,
    );
    println!("GUARD path_base-lane relay_request: {builds} reshape builds, {encodes} model encodes per request");
    assert_eq!(out.bytes, first.bytes);
    let v: serde_json::Value = serde_json::from_slice(&out.bytes).expect("JSON");
    assert!(v.get("model").is_none(), "the model rides the path");
    assert!(
        v.get("anthropic_version").is_some(),
        "the reshape sets its version"
    );
    assert!(v.get("messages").is_some());
    assert_eq!(
        (builds, encodes),
        (0, 0),
        "per-lane constants rebuilt per request"
    );
}

/// The wire model reaches the body as serde_json spells a string, whatever it holds.
#[test]
fn the_wire_model_is_written_as_serde_json_spells_it() {
    let long = "m".repeat(300);
    for wire in [
        "plain",
        "",
        "with space/and:punct",
        "q\"uote",
        "back\\slash",
        "tab\tnl\nctl\u{1}",
        "del\u{7f}",
        "é🦀日本",
        "a\u{2028}b",
        long.as_str(),
    ] {
        let spelled = serde_json::to_string(wire).expect("a string");
        let expected = format!(r#"{{"model":{spelled},"messages":[]}}"#);
        for (dialect, base) in [
            ("openai", None),
            ("openai", Some("/base")),
            ("cohere", None),
        ] {
            let lane = shape(dialect, wire, base);
            let out = relay_request(
                lane,
                "application/json",
                br#"{"model":"alias","messages":[]}"#,
            )
            .expect("relayed");
            assert_eq!(
                String::from_utf8_lossy(&out.bytes),
                expected,
                "{dialect} base={base:?} wire={wire:?}"
            );
        }
    }
}
