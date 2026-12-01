// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! THE CROSS-PLANE IR SHAPES (DECISIONS #83: contract = shapes) — what a plane reads and writes and

pub mod facts;
pub mod handle;
// The invocation and subscription IRs and their neutral handles: this plane builds them only in
// its tests (a neutral request the dialect writers must refuse).
#[cfg(test)]
pub mod invoke;
#[cfg(test)]
pub mod neutral_handles;
#[cfg(test)]
pub mod subscribe;

use busbar_plugin_sdk::json::Map;
use std::collections::BTreeMap;

/// Request/response extras NAMESPACED BY SOURCE PROTOCOL. Outer key = source protocol name, inner
pub type SourceScopedExtra = BTreeMap<String, Map>;

#[cfg(test)]
#[path = "tests/source_scoped_extra_tests.rs"]
mod source_scoped_extra_tests;
