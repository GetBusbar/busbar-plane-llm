// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The statuses this plane's refusals wear where a dialect's vendor answers otherwise than core chose.

use crate::common::tree::{self, JsonContainerTrait, JsonValueTrait, Value};
use busbar_plugin_sdk::fail::refused;

/// THE BEDROCK QUOTA REFUSAL WEARS THE STATUS THE PLANE DECLARES (`codec/bedrock/refusals.json`,
/// OWNER 2026-10-27): core's budget refusal renders in bedrock's envelope with the declared table's
/// status, so the 400 `ServiceQuotaExceededException` 1.5.5 answered is a 400 again, not the 402 or 429
/// core chose.
#[test]
fn the_bedrock_over_budget_status_is_the_declared_refusals() {
    let doc: Value = tree::read_str(crate::codec::bedrock::REFUSALS_JSON);
    let declared = doc["refusals"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| {
            r["outcomes"]
                .as_array()
                .is_some_and(|o| o.iter().any(|o| o == "over_budget_total"))
        })
        .expect("the over-budget refusal is declared");
    let want = u16::try_from(declared["status"].as_u64().expect("a status")).expect("fits");
    for chosen in [402, 429] {
        assert_eq!(
            crate::refusal::status_for("bedrock", refused::R_BUDGET, chosen),
            want
        );
    }
}
