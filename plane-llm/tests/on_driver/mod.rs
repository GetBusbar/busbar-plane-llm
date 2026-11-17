// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Source-owned native plane assertions. Kernel hook execution, custody, billing and listener
//! generation proofs are separate: directly driving this port does not establish those properties.

mod held;
mod native;
mod projection;
mod refusals;
