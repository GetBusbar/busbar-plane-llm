// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The original 65 recorded statuses, through the actual root listener's sealed native renderer.
//! This witnesses status selection and rendering, not execution of the recorded upstream exchanges.

use busbar_contract::caps::ReasonCode;
use busbar_kernel::guest::Matched;

const SIX: [(&str, &str); 6] = [
    ("anthropic", "/v1/messages"),
    ("openai", "/v1/chat/completions"),
    ("gemini", "/v1beta/models/m:generateContent"),
    ("bedrock", "/model/m/converse"),
    ("responses", "/v1/responses"),
    ("cohere", "/v2/chat"),
];

fn recorded(cell: &str) -> u32 {
    let path = std::path::Path::new(env!("BUSBAR_CORE_DIR"))
        .join("../../testing/shadow-oracle/golden/1.5.5/cells")
        .join(format!("{cell}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("the recording {} reads: {error}", path.display()));
    let value: serde_json::Value = serde_json::from_str(&text).expect("a recording is JSON");
    u32::try_from(
        value["status"]
            .as_u64()
            .expect("a recorded response status"),
    )
    .expect("the status fits")
}

/// LEGACY `crates/busbar-llm/tests/llm_refusal_statuses.rs::every_recorded_llm_refusal_wears_the_status_the_driver_chooses`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_recorded_llm_refusal_wears_the_status_the_driver_chooses() {
    let (app, config, book, serving) = super::app(true).await;
    let listener = super::actual_listener(app, &config, &book, true, serving.as_ref()).await;
    let render = listener
        .scope
        .as_ref()
        .and_then(|scope| scope.refuse.as_ref())
        .expect("the actual admitted LLM retains its sealed native refusal renderer");
    let mut cells = Vec::new();
    for (condition, reason) in [
        ("unauthenticated", ReasonCode::Unauthenticated),
        ("over_budget_total", ReasonCode::OverBudget),
        ("over_budget", ReasonCode::RateLimited),
        ("malformed", ReasonCode::DecodeFailed),
    ] {
        for (dialect, path) in SIX {
            cells.push((
                format!("llm__{dialect}__{dialect}__request__{condition}"),
                path,
                reason,
            ));
        }
    }
    for (ingress, path) in SIX {
        for (far, _) in SIX {
            cells.push((
                format!("llm__{ingress}__{far}__request__upstream_down"),
                path,
                ReasonCode::DestinationUnreachable,
            ));
        }
    }
    cells.push((
        "route.failover__fo__all-down".into(),
        "/v1/chat/completions",
        ReasonCode::DestinationUnreachable,
    ));
    for (cell, path) in [
        ("http.crosscut__413__anthropic", "/v1/messages"),
        ("http.crosscut__413__openai", "/v1/chat/completions"),
        (
            "http.crosscut__413__gemini-path",
            "/v1beta/models/m:generateContent",
        ),
    ] {
        cells.push((cell.into(), path, ReasonCode::BodyTooLarge));
    }
    // The historical assertion selected the OpenAI dialect and NoRate. It did not
    // execute unknown-path routing; that separate inbound assertion remains separate.
    cells.push((
        "http.crosscut__unknown-path__openai-suffix".into(),
        "/v1/chat/completions",
        ReasonCode::NoRate,
    ));
    assert_eq!(cells.len(), 65, "retain the entire historical census");
    let mut wrong = Vec::new();
    for (cell, path, reason) in &cells {
        let selected = match listener.guests.matched("POST", path, &[]) {
            Matched::Line(line) => line,
            _ => panic!("{cell}: the actual native listener must mount {path}"),
        };
        let rendered = render(&busbar_kernel::plane_routes::KernelRefusal {
            reason: *reason,
            status: busbar_kernel::plane_driver::refusal_status(*reason),
            text: "the kernel refused the recorded condition",
            path,
            target: path,
            selected_line: Some(selected),
        })
        .unwrap_or_else(|| panic!("{cell}: the sealed actual claimant renders its refusal"));
        let want = recorded(cell);
        if rendered.status != want {
            wrong.push(format!(
                "{cell}: {reason:?} chose {}, 1.5.5 recorded {want}",
                rendered.status,
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        cells.len(),
        wrong.join("\n"),
    );
}
