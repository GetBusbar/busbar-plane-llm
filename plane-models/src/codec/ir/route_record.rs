// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The record every route states (plane kind, route record): what the key is judged against and
//! whether money moves. Every field is stated for every route; nothing is a default. Core refuses
//! a plane whose route leaves one out, so a route cannot be declared without its admission. Who
//! may call a route is core configuration, never this record.
//!
//! The wire layout is shared by every plane; this plane states only the forms its routes use.

/// `D_ROUTE_ADMISSION`: four little-endian words (route, scope, money, callers), then the walk
/// kind as text (empty when the scope has no walk).
#[cfg(test)]
pub(crate) const D_ROUTE_ADMISSION: u16 = 0x019A;

const SCOPE_NONE: u32 = 1;
const SCOPE_WALK: u32 = 2;
const MONEY_NONE: u32 = 1;
const MONEY_UNIT: u32 = 2;
const CALLERS_SHARED: u32 = 1;
const CALLERS_DISTINCT: u32 = 2;

/// Whether the route keeps state per caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Callers {
    /// No state of its own per caller.
    Shared,
    /// The caller's own state: core drives a run's durable work and usage custody (WORK,
    /// OBS_SCOPE, OBSERVE) on the route's DATA unit, for a verified caller only.
    Distinct,
}

/// What the key is judged against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Nothing, said outright.
    None,
    /// The name the plane hands core's walk is judged under this kind.
    Walk(&'static str),
}

/// Whether money moves on the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Money {
    None,
    /// A unit: limits and money run, and a 2xx before money was admitted is this plane's fault.
    Unit,
}

/// One route's admission, as its plane states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Admission {
    pub scope: Scope,
    pub money: Money,
    pub callers: Callers,
}

impl Admission {
    /// A principal's request that core's walk judges under `kind` and that opens a unit.
    pub(crate) const fn walk(kind: &'static str) -> Self {
        Self {
            scope: Scope::Walk(kind),
            money: Money::Unit,
            callers: Callers::Shared,
        }
    }

    /// A listing core builds from what the key may see under `kind`; no money.
    pub(crate) const fn listing(kind: &'static str) -> Self {
        Self {
            scope: Scope::Walk(kind),
            money: Money::None,
            callers: Callers::Shared,
        }
    }

    /// Scope none and money none: a route that judges no scope and moves no money.
    pub(crate) const fn free() -> Self {
        Self {
            scope: Scope::None,
            money: Money::None,
            callers: Callers::Shared,
        }
    }

    /// This admission on a route that keeps state per caller.
    pub(crate) const fn per_caller(self) -> Self {
        Self {
            callers: Callers::Distinct,
            ..self
        }
    }

    /// The record's words: scope, money, callers and the walk kind (empty unless the scope walks).
    pub(crate) fn words(&self) -> (u32, u32, u32, &'static str) {
        let (scope, kind) = match self.scope {
            Scope::None => (SCOPE_NONE, ""),
            Scope::Walk(kind) => (SCOPE_WALK, kind),
        };
        let money = match self.money {
            Money::None => MONEY_NONE,
            Money::Unit => MONEY_UNIT,
        };
        let callers = match self.callers {
            Callers::Shared => CALLERS_SHARED,
            Callers::Distinct => CALLERS_DISTINCT,
        };
        (scope, money, callers, kind)
    }

    /// The body of this route's `D_ROUTE_ADMISSION` item (the SDK writes it from `words`).
    #[cfg(test)]
    pub(crate) fn item(&self, route: u32) -> Vec<u8> {
        let (scope, money, callers, kind) = self.words();
        let mut body = Vec::with_capacity(16 + kind.len());
        for word in [route, scope, money, callers] {
            body.extend_from_slice(&word.to_le_bytes());
        }
        body.extend_from_slice(kind.as_bytes());
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_admission_item_is_four_words_and_the_walk_kind() {
        let body = Admission::walk("pool").item(7);
        assert_eq!(&body[..4], &7u32.to_le_bytes());
        assert_eq!(&body[4..8], &SCOPE_WALK.to_le_bytes());
        assert_eq!(&body[8..12], &MONEY_UNIT.to_le_bytes());
        assert_eq!(&body[12..16], &CALLERS_SHARED.to_le_bytes());
        assert_eq!(&body[16..], b"pool");
        let free = Admission::free().item(1);
        assert_eq!(free.len(), 16);
        assert_eq!(&free[4..8], &SCOPE_NONE.to_le_bytes());
        assert_eq!(&free[8..12], &MONEY_NONE.to_le_bytes());
    }
}
