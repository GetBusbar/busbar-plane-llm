// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE PLANE-CODE DRIFT GUARD (PLUGIN-ERROR-CODES r4, WP-P): this repo's own `docs/diagnostics.json` is
//! the plane's catalog (hand-written, signed with the release): every row is spelled
//! `BUSBAR-busbar-plane-models-NNNN` for this plugin, and the numbers the codec defines and the plane
//! declares (`describe::ERRORS`) are exactly its live rows, ascending. No text of a row is in the binary.

use super::DIAGNOSTICS;
use crate::common::tree::{self, json, JsonContainerTrait, JsonValueTrait, Value};

/// The repo's catalog, as written.
const CATALOG: &str = include_str!("../../../../docs/diagnostics.json");

fn catalog() -> Vec<Value> {
    tree::read_str(CATALOG)
        .as_array()
        .expect("the catalog is an array")
        .iter()
        .cloned()
        .collect()
}

#[test]
fn every_catalog_row_is_this_plugins_code_of_its_number() {
    for row in catalog() {
        let number = row["number"].as_u64().expect("a row states its number");
        assert_eq!(
            row["code"],
            json!(format!("BUSBAR-busbar-plane-models-{number:04}")),
            "row {number} is spelled for this plugin"
        );
        assert_eq!(row["plugin"], "busbar-plane-models");
        for key in ["slug", "title", "summary", "action", "since"] {
            assert!(
                row[key].as_str().is_some_and(|text| !text.is_empty()),
                "row {number} states its {key}"
            );
        }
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
    let codec: Vec<u16> = DIAGNOSTICS.iter().map(|d| d.code).collect();
    assert_eq!(codec, live, "the codec's catalog is the declared list");
}

/// A coded warn carries its bare number in `diag`, never a `BUSBAR-` spelling: core renders the code.
#[test]
fn a_coded_warn_carries_the_bare_number() {
    let (cap, dispatch) = crate::codec_diagnostics::warnings();
    tracing::dispatcher::with_default(&dispatch, || {
        super::diag_warn!(super::IR_DROP_UNMODELED_KEYS, path = "x", "dropped");
    });
    let seen = cap.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].diag.as_deref(), Some("7085"));
}
