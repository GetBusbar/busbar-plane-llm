// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE-CODE DRIFT GUARD (PLUGIN-ERROR-CODES r4, WP-P): this repo's own `docs/diagnostics.json` is
//! the plane's catalog (hand-written, signed with the release), and every code the codec defines is its
//! row of the same number, field for field: number, slug, title, summary, action, since and the retired
//! flag. The declared list (`describe::ERRORS`) is the live numbers of that file, ascending.

use super::DIAGNOSTICS;

/// The repo's catalog, as written.
const CATALOG: &str = include_str!("../../../../docs/diagnostics.json");

fn catalog() -> Vec<serde_json::Value> {
    serde_json::from_str(CATALOG).expect("docs/diagnostics.json is a JSON array")
}

#[test]
fn every_plane_code_is_the_catalog_row_of_its_number() {
    let rows = catalog();
    for &d in DIAGNOSTICS {
        let row = rows
            .iter()
            .find(|e| e["number"] == u64::from(d.code))
            .unwrap_or_else(|| panic!("{} is not in docs/diagnostics.json", d.code));
        let ours = serde_json::json!({
            "code": format!("BUSBAR-busbar-plane-llm-{:04}", d.code),
            "number": d.code,
            "plugin": "busbar-plane-llm",
            "slug": d.slug,
            "title": d.title,
            "summary": d.summary,
            "action": d.action,
            "since": d.since,
            "retired": d.retired,
        });
        assert_eq!(
            &ours, row,
            "{} differs from its docs/diagnostics.json row",
            d.code
        );
    }
}

#[test]
fn no_plane_code_is_listed_twice() {
    let mut codes: Vec<u16> = DIAGNOSTICS.iter().map(|d| d.code).collect();
    codes.sort();
    codes.dedup();
    assert_eq!(
        codes.len(),
        DIAGNOSTICS.len(),
        "a plane code is listed twice"
    );
}

/// THE DECLARED NUMBERS ARE THE CATALOG'S LIVE ONES: `describe::ERRORS` (what `d.errors` states) is
/// strictly ascending and equals the non-retired numbers of `docs/diagnostics.json`, which are the
/// codec's [`DIAGNOSTICS`] exactly.
#[test]
fn the_declared_errors_are_the_catalog_live_numbers() {
    let live: Vec<u16> = catalog()
        .iter()
        .filter(|r| r["retired"] == false)
        .map(|r| u16::try_from(r["number"].as_u64().unwrap()).unwrap())
        .collect();
    assert_eq!(crate::describe::ERRORS, live.as_slice());
    assert!(crate::describe::ERRORS.windows(2).all(|w| w[0] < w[1]));
    let mut codec: Vec<u16> = DIAGNOSTICS.iter().map(|d| d.code).collect();
    codec.sort_unstable();
    assert_eq!(codec, live, "the codec's catalog is the declared list");
}

/// `declares.json` carries the needs only: the diagnostics moved to `docs/diagnostics.json`.
#[test]
fn the_declares_file_holds_no_diagnostics() {
    let declared: serde_json::Value =
        serde_json::from_str(crate::DECLARES).expect("declares.json is JSON");
    assert_eq!(declared, serde_json::json!({ "needs": ["http"] }));
}
