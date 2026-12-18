// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! A MODEL THAT NAMES `provider:` STATES NO PROTOCOL (DESIGN-REFINE PROVIDERS question 1, flags 1 and 8;
//! PV-4): the dialect is the entry's, one fact in one place. A model that writes its connection inline is
//! an unnamed entry and states `protocol` there. `path` and `path_base` are this plane's provider keys (how
//! a dialect composes its request path): the plane reads them off the entry's projection and composes the
//! request path itself; core composes none.
//!
//! 1.5.5 had no `models.<m>.protocol`, so nothing from 1.5.5 changes. A 1.6-dev block that states one
//! beside `provider:` in one of this plane's words is migrated: the key is dropped with one report line
//! (core has judged it against the entry already: a different word is core's refusal, naming both words
//! and the fix). A word this plane does not speak can never be the entry's, and the plane refuses it.

use serde_json::{json, Value};

use crate::exchange::attempt::{upstream_path, wire_path};
use crate::migrate::settle;
use crate::plane::lane::{of_target, Params, TargetView};
use crate::sdk::operation::OpVerb;

fn bag(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value writes")
}

fn written(write_back: Option<&[u8]>) -> Value {
    serde_json::from_slice(write_back.expect("the block is written back")).expect("JSON")
}

/// A 1.6-dev block whose model restates its entry's protocol beside `provider:`, in both the current
/// format and the marker-less block core hands: the key is dropped, once, with one report line naming the
/// model, and every other key of the model is kept as written.
#[test]
fn a_reference_restating_its_protocol_is_migrated_and_the_key_dropped() {
    let dev = |format: Option<u64>| {
        let mut block = json!({
            "models": {
                "gpt": {"provider": "openai", "protocol": "openai", "upstream_model": "gpt-4o"},
                "claude": {"provider": "anthropic"}
            },
            "smart": {"members": ["gpt", "claude"]}
        });
        if let Some(format) = format {
            block["format"] = json!(format);
        }
        block
    };
    for format in [None, Some(crate::settings::FORMAT)] {
        let settled = settle(&bag(&dev(format))).expect("the restated protocol migrates");
        let back = written(settled.write_back.as_deref());
        assert_eq!(
            back["models"]["gpt"],
            json!({"provider": "openai", "upstream_model": "gpt-4o"}),
            "format {format:?}: the key is dropped, the rest kept"
        );
        assert_eq!(back["models"]["claude"], json!({"provider": "anthropic"}));
        let lines: Vec<&String> = settled
            .report
            .iter()
            .filter(|line| line.contains("protocol"))
            .collect();
        assert_eq!(lines.len(), 1, "format {format:?}: one line: {lines:?}");
        assert!(
            lines[0].contains("pools.models.gpt.protocol") && lines[0].contains("providers.openai"),
            "the line names the model and its entry: {}",
            lines[0]
        );
        // The migrated block is current: settling it again writes nothing.
        let again = settle(&serde_json::to_vec(&back).expect("JSON")).expect("reads");
        assert_eq!(
            again.write_back, None,
            "a migrated block is not migrated twice"
        );
    }
}

/// A reference stating a word this plane does not speak names a dialect its entry cannot have (only an
/// entry this plane owns is referenced from `pools:`): refused, naming the model, the word, the entry and
/// the fix, and nothing is written back.
#[test]
fn a_reference_stating_another_protocol_is_refused_with_the_fix() {
    let block = json!({
        "format": crate::settings::FORMAT,
        "models": {"m": {"provider": "openai", "protocol": "jev"}}
    });
    let refused = settle(&bag(&block)).expect_err("a word the plane does not speak is refused");
    let text = refused.text().to_owned();
    for needle in [
        "model 'm'",
        "`jev`",
        "providers.openai",
        "states no `protocol`",
        "second `providers:` entry",
    ] {
        assert!(text.contains(needle), "{needle:?} in {text}");
    }
}

/// A model that writes its connection inline (no `provider:`) is an unnamed entry: it states `protocol`,
/// one of this plane's words, and its connection keys are core's (judged by core, never read here). Without
/// a protocol, or with a word this plane does not speak, it is refused, listing the plane's words.
#[test]
fn an_inline_model_states_its_protocol_and_loads() {
    let inline = |model: Value| {
        json!({
            "format": crate::settings::FORMAT,
            "models": {"local": model},
            "fast": {"members": ["local"]}
        })
    };
    let settled = settle(&bag(&inline(json!({
        "protocol": "openai",
        "base_url": "https://llm.internal.example/v1",
        "api_key": {"env": "LOCAL_LLM_KEY"},
        "path": "/chat/completions",
        "upstream_model": "qwen3",
        "max_concurrent": 4
    }))))
    .expect("an inline model with its protocol loads");
    assert_eq!(settled.write_back, None, "a current block is not rewritten");
    assert!(settled.settings.pools.models.contains_key("local"));

    let none = settle(&bag(&inline(
        json!({"base_url": "https://llm.internal.example/v1"}),
    )))
    .expect_err("an inline model without a protocol is refused");
    let text = none.text().to_owned();
    assert!(
        text.contains("model 'local'") && text.contains("`protocol`") && text.contains("`openai`"),
        "{text}"
    );

    let foreign = settle(&bag(&inline(json!({
        "protocol": "mcp",
        "url": "https://tools.internal.example/mcp"
    }))))
    .expect_err("an inline model speaking another plane's word is refused");
    let text = foreign.text().to_owned();
    assert!(
        text.contains("model 'local'") && text.contains("`mcp`"),
        "{text}"
    );
}

/// The shipped entries that state `path` compose the same request URL 1.5.5 did (`base_url` + `path`,
/// verbatim), byte for byte, read off the entry's projection (`Target.provider`) with core composing no
/// path; streaming or not, whatever the model. `path_base` replaces the dialect's version prefix and
/// keeps the model in the path, as in 1.5.5. A projection path that does not begin with `/` is never
/// dialled.
#[test]
fn a_shipped_entry_with_path_composes_the_1_5_5_url() {
    // providers.yaml (1.5.5 and 1.6.0): the base_url and path of each entry, as shipped.
    for (entry, base_url, model, url) in [
        (
            "zai-api",
            "https://api.z.ai/api/paas/v4",
            "glm-4.6",
            "https://api.z.ai/api/paas/v4/chat/completions",
        ),
        (
            "deepinfra",
            "https://api.deepinfra.com/v1/openai",
            "meta-llama/Llama-3.3-70B-Instruct",
            "https://api.deepinfra.com/v1/openai/chat/completions",
        ),
    ] {
        let view = TargetView {
            protocol: "openai",
            member: model,
            base_path: "",
            upstream: entry,
            provider: r#"{"path":"/chat/completions","error_map":{"rate_limit_exceeded":"rate_limit"}}"#,
            params: Params::default(),
        };
        let lane = of_target(&view, "anthropic", model).expect("the entry is served");
        for stream in [false, true] {
            let path = upstream_path(&lane, OpVerb::CHAT, stream).expect("a chat path");
            assert_eq!(format!("{base_url}{path}"), url, "{entry} stream={stream}");
        }
    }

    // path_base: the Vertex AI layout of docs/configuration.md, the model kept in the path.
    let vertex = TargetView {
        protocol: "gemini",
        member: "gemini-2.5-pro",
        base_path: "",
        upstream: "vertex",
        provider: r#"{"path_base":"/v1/projects/p/locations/l/publishers/google/models"}"#,
        params: Params::default(),
    };
    let lane = of_target(&vertex, "gemini", "gemini-2.5-pro").expect("served");
    assert_eq!(
        upstream_path(&lane, OpVerb::CHAT, false).expect("a path"),
        "/v1/projects/p/locations/l/publishers/google/models/gemini-2.5-pro:generateContent"
    );

    for bad in [
        r#"{"path":"chat/completions"}"#,
        r#"{"path_base":"v1/models"}"#,
    ] {
        let view = TargetView {
            protocol: "openai",
            member: "m",
            base_path: "",
            upstream: "bad",
            provider: bad,
            params: Params::default(),
        };
        assert!(
            of_target(&view, "openai", "m").is_err(),
            "{bad}: a path not beginning with / is never dialled"
        );
    }
}

/// A member that names no model sends the caller's own, percent-decoded on arrival. Spliced into a
/// path that names the model (Gemini `models/{model}:verb`, Vertex `{path_base}/{model}:rawPredict`),
/// it stays the model: `?` cannot start a caller-written query and a `..` segment cannot climb out of
/// the base to another resource on the operator's credential. A nested resource's `/` is kept.
#[test]
fn a_callers_model_cannot_leave_its_place_in_the_upstream_path() {
    let vertex_gemini = "/v1/projects/p/locations/l/publishers/google/models";
    let vertex_anthropic = "/v1/projects/p/locations/l/publishers/anthropic/models";
    let provider_gemini = format!(r#"{{"path_base":"{vertex_gemini}"}}"#);
    let provider_anthropic = format!(r#"{{"path_base":"{vertex_anthropic}"}}"#);
    for (protocol, provider, base, verb) in [
        ("gemini", "", "/v1beta/models", ":generateContent"),
        (
            "gemini",
            provider_gemini.as_str(),
            vertex_gemini,
            ":generateContent",
        ),
        (
            "anthropic",
            provider_anthropic.as_str(),
            vertex_anthropic,
            ":rawPredict",
        ),
    ] {
        let view = TargetView {
            protocol,
            member: "",
            base_path: "",
            upstream: "u",
            provider,
            params: Params::default(),
        };
        let lane = of_target(&view, protocol, "../cachedContents?").expect("served");
        let path = upstream_path(&lane, OpVerb::CHAT, false).expect("a path");
        assert_eq!(
            path,
            format!("{base}/%2E%2E/cachedContents%3F{verb}"),
            "{protocol} {base}"
        );
        let wire = wire_path(path);
        assert!(!wire.contains('?'), "{wire}: no query is written");
        assert!(
            !wire.split('/').any(|s| s == "." || s == ".."),
            "{wire}: no dot-segment"
        );
        assert!(
            wire.starts_with(base) && wire.ends_with(&verb[1..]),
            "{wire}"
        );

        let nested = "group:predict/models/topic:preview";
        let lane = of_target(&view, protocol, nested).expect("served");
        assert_eq!(
            upstream_path(&lane, OpVerb::CHAT, false).expect("a path"),
            format!("{base}/{nested}{verb}"),
            "{protocol}: a nested resource keeps its segments"
        );
    }
}
