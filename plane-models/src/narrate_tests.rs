// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! D295: the plane narrates its block's boot lines byte for byte as 1.5.5 wrote them (the shadow-oracle
//! goldens `neutrality__boot-lines` and `boot.deprecated-env__*`), in the order core shows them.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{lines_of, Shown};
use crate::pools::Block;

const URL: &str = "http://127.0.0.1:9";

fn lines(block: Value, urls: &BTreeMap<&str, &str>) -> Vec<(Shown, String)> {
    let Value::Object(raw) = block else {
        panic!("the block is a map");
    };
    let (block, _) = Block::read(raw).unwrap_or_else(|_| panic!("the block reads"));
    let mut out = Vec::new();
    lines_of(&block, urls, &mut |shown, line| {
        out.push((shown, line.to_owned()));
        Ok(())
    })
    .expect("every line fits");
    out
}

#[test]
fn the_block_narrates_the_1_5_5_boot_lines_in_core_order() {
    let block = json!({
        "models": {
            "m-anthropic": { "provider": "anthropic" },
            "m-cohere": { "provider": "cohere" },
            "m-gemini": { "provider": "gemini" },
            "m-lane-c1": { "provider": "openai-chat", "max_concurrent": 1 },
            "m-openai-chat": { "provider": "openai-chat" },
            "m-queue-lane": { "provider": "openai-chat", "max_concurrent": 1 },
        },
        "oracle-fo": { "members": ["m-openai-chat", "m-anthropic"] },
        "oracle-fb": { "members": ["m-cohere"], "on_exhausted": { "fallback_pool": "oracle-fo" } },
        "oracle-lb": { "members": ["m-gemini"], "on_exhausted": "least_bad" },
        "oracle-lc1": { "members": ["m-lane-c1"] },
        "oracle-q": { "members": ["m-queue-lane"], "on_exhausted": { "queue": { "max_ms": 4000 } } },
    });
    let urls: BTreeMap<&str, &str> = [
        "m-anthropic",
        "m-cohere",
        "m-gemini",
        "m-lane-c1",
        "m-openai-chat",
        "m-queue-lane",
    ]
    .into_iter()
    .map(|model| (model, URL))
    .collect();
    let s = |line: &str| (Shown::Stderr, line.to_owned());
    let i = |line: &str| (Shown::Info, line.to_owned());
    assert_eq!(
        lines(block, &urls),
        vec![
            s("  model m-anthropic via anthropic (http://127.0.0.1:9) max unbounded"),
            s("  model m-cohere via cohere (http://127.0.0.1:9) max unbounded"),
            s("  model m-gemini via gemini (http://127.0.0.1:9) max unbounded"),
            s("  model m-lane-c1 via openai-chat (http://127.0.0.1:9) max 1"),
            s("  model m-openai-chat via openai-chat (http://127.0.0.1:9) max unbounded"),
            s("  model m-queue-lane via openai-chat (http://127.0.0.1:9) max 1"),
            i("pool exhaustion policy pool=oracle-fb on_exhausted=FallbackPool(\"oracle-fo\")"),
            i("pool exhaustion policy pool=oracle-lb on_exhausted=LeastBad"),
            i("pool exhaustion policy pool=oracle-q on_exhausted=Queue { max_ms: 4000 }"),
            s("busbar: 6 models, 5 pools"),
            s("  pool /oracle-fb = [m-cohere] aggregate 2305843009213693951"),
            s("  pool /oracle-fo = [m-openai-chat, m-anthropic] aggregate 4611686018427387902"),
            s("  pool /oracle-lb = [m-gemini] aggregate 2305843009213693951"),
            s("  pool /oracle-lc1 = [m-lane-c1] aggregate 1"),
            s("  pool /oracle-q = [m-queue-lane] aggregate 1"),
        ]
    );
}

#[test]
fn a_model_sent_upstream_under_another_id_says_so_and_reject_is_status503() {
    let block = json!({
        "models": {
            "m-cap": { "provider": "p", "upstream_model": "wire-cap", "max_concurrent": 4 },
            "m-same": { "provider": "p", "upstream_model": "m-same" },
        },
        "shed": { "members": ["m-cap"], "on_exhausted": "reject" },
    });
    let urls: BTreeMap<&str, &str> = [("m-cap", URL), ("m-same", URL)].into_iter().collect();
    assert_eq!(
        lines(block, &urls),
        vec![
            (
                Shown::Stderr,
                "  model m-cap via p (http://127.0.0.1:9) max 4 → upstream wire-cap".to_owned()
            ),
            (
                Shown::Stderr,
                "  model m-same via p (http://127.0.0.1:9) max unbounded".to_owned()
            ),
            (
                Shown::Info,
                "pool exhaustion policy pool=shed on_exhausted=Status503".to_owned()
            ),
            (Shown::Stderr, "busbar: 2 models, 1 pools".to_owned()),
            (
                Shown::Stderr,
                "  pool /shed = [m-cap] aggregate 4".to_owned()
            ),
        ]
    );
}

#[test]
fn a_model_without_a_lane_core_holds_is_not_narrated() {
    let block = json!({ "models": { "m-cap": { "provider": "p" } } });
    assert_eq!(
        lines(block, &BTreeMap::new()),
        vec![(Shown::Stderr, "busbar: 0 models, 0 pools".to_owned())]
    );
}
