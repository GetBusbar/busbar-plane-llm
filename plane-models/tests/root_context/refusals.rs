// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The original 65 recorded cases, with the bounded adopted spend-cap and unknown-route deltas.
//! Declared routes use the sealed native renderer; the unknown route crosses the actual router.
//! This does not claim execution of the recorded upstream exchanges.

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
    // This status/render census never selects an upstream. Open the admitted plane
    // with its actual default settings, without requiring a provider/model catalogue.
    // The separate priced inbound cases retain their authoritative-card assertions.
    let (app, config, book, serving) = super::app(false).await;
    let token = super::actual_captured_key(&app).await;
    let published = super::actual_http_plane(
        app,
        &config,
        &book,
        serving.as_ref().expect("the original native serving owner"),
    )
    .await;
    let render = published
        .refuse_by_path
        .as_ref()
        .expect("the actual published LLM retains its sealed native refusal renderer");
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
    assert_eq!(cells.len(), 64, "retain every declared-route recording");
    let mut wrong = Vec::new();
    for (cell, path, reason) in &cells {
        let selected = match published.guests.matched("POST", path, &[]) {
            Matched::Line(line) => line,
            _ => panic!("{cell}: the actual native listener must mount {path}"),
        };
        let rendered = render(&busbar_kernel::plane_routes::KernelRefusal {
            reason: *reason,
            status: u16::try_from(busbar_kernel::plane_driver::refusal_status(*reason))
                .expect("the production HTTP status fits"),
            text: "the kernel refused the recorded condition",
            path,
            target: path,
            selected_line: Some(selected),
        })
        .unwrap_or_else(|| panic!("{cell}: the sealed actual claimant renders its refusal"));
        let rendered = busbar_kernel::inbound::Refusal::of(rendered);
        let historical = recorded(cell);
        // Owner-adopted HTTP disposition: only these two spend-cap statuses change.
        // The immutable recordings remain evidence; no broad golden rewrite is used.
        let want = match cell.as_str() {
            "llm__anthropic__anthropic__request__over_budget_total" => {
                assert_eq!(historical, 429, "the accepted baseline is explicit");
                let body: serde_json::Value = serde_json::from_slice(&rendered.body)
                    .expect("the actual Anthropic spend-cap refusal is JSON");
                assert_eq!(body["error"]["type"], "invalid_request_error");
                400
            }
            "llm__cohere__cohere__request__over_budget_total" => {
                assert_eq!(historical, 429, "the accepted baseline is explicit");
                402
            }
            _ => historical,
        };
        if rendered.status != want {
            wrong.push(format!(
                "{cell}: {reason:?} chose {}, adopted status {want} (1.5.5 {historical})",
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

    // Keep the 65th captured request, now on its actual unknown path. The adopted
    // route contract rejects an unconfigured prefix before plane selection.
    let (name, head, _) = super::crosscut("unknown-path")
        .into_iter()
        .find(|(name, _, _)| name == "http.crosscut__unknown-path__openai-suffix")
        .expect("the complete census contains the captured suffix request");
    assert_eq!(recorded(&name), 400, "the accepted baseline is explicit");
    assert!(matches!(
        published.guests.matched("POST", &head.target, &[]),
        Matched::NoRoute
    ));
    let response = super::captured_router_crossing(
        published.data.clone(),
        &head,
        &super::captured_request(&name),
        &token,
    )
    .await;
    assert_eq!(
        response.status, 404,
        "{name}: an unconfigured prefix is unknown"
    );

    // NoRate remains400 on a genuinely declared inference route. It no longer
    // licenses arbitrary suffix matching to choose that route's renderer.
    let path = "/v1/chat/completions";
    let selected = match published.guests.matched("POST", path, &[]) {
        Matched::Line(line) => line,
        _ => panic!("the actual OpenAI route is declared"),
    };
    let no_rate = render(&busbar_kernel::plane_routes::KernelRefusal {
        reason: ReasonCode::NoRate,
        status: u16::try_from(busbar_kernel::plane_driver::refusal_status(
            ReasonCode::NoRate,
        ))
        .expect("the production HTTP status fits"),
        text: "the selected model has no configured rate",
        path,
        target: path,
        selected_line: Some(selected),
    })
    .expect("the declared route renders the real NoRate mapping");
    assert_eq!(no_rate.status().as_u16(), 400);
    published.stop().await.expect("native workers settle");
}
