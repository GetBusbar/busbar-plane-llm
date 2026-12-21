// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

/// Convert a valid four-digit Gregorian date to signed days since 1970-01-01.
pub(crate) fn epoch_days(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(0..=9999).contains(&year) {
        return None;
    }
    let month = u32::try_from(month).ok()?;
    let day = u32::try_from(day).ok()?;
    let last_day = busbar_plugin_sdk::date::days_in_month(year, month)?;
    (1..=last_day)
        .contains(&day)
        .then(|| busbar_plugin_sdk::date::days_from_civil(year, month, day))
}
