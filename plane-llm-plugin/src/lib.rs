// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The `llm` plane as a droppable busbar plugin: the `cdylib` a signed tarball carries
//! (`kind: plane`).

#![forbid(unsafe_code)]

pub use busbar_plane_llm::{door, DECLARES, MACRO_DOOR};

busbar_contract::export_door!(busbar_plane_llm::door);
