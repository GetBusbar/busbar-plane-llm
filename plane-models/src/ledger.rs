// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The generic ledger record (SDK rc.2, owner final): each `LEDGER` row is this request's total so far for one
//! thing, in millionths (1 token = 1_000_000). Core keeps the latest row per (request, thing) and bills the
//! last one, so a correction or refund is a lower total and stating a total twice changes nothing. The words
//! are the engine's (`busbar_plugin_abi::records::{tag, ledger}`, `Writer::put_ledger`); this module adds
//! only the plane's whole-count scaling.

pub(crate) use busbar_plugin_abi::records::ledger::{
    LD_PRICE_OPTIONAL, LU_TRUNCATED, LU_UNREADABLE, MICROS,
};

/// `count` whole units as a ledger total, or `None` past what a total holds.
pub(crate) fn whole(count: u64) -> Option<u64> {
    count.checked_mul(MICROS)
}
