// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The neutral `IrHandle`s for the two protocol-surface operations, `Invoke` and `Subscribe`. Their `InvokeReq`/`SubscribeReq` types live beside them (`ir::invoke`/`ir::subscribe`);

use crate::sdk::ir::facts::IrFacts;
use crate::sdk::ir::handle::sealed::Sealed;
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::ir::invoke::InvokeReq;
use crate::sdk::ir::subscribe::SubscribeReq;
use std::sync::Arc;

/// The request payload is held behind an `Arc` because `facts()` must hand back an OWNED
pub struct InvokeReqHandle(pub Arc<InvokeReq>);
/// Shared for the same reason as [`InvokeReqHandle`].
pub struct SubscribeReqHandle(pub Arc<SubscribeReq>);

impl Sealed for InvokeReqHandle {}
impl Sealed for SubscribeReqHandle {}

impl IrHandle for InvokeReqHandle {
    fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
        Box::new(Arc::clone(&self.0))
    }
}

impl IrHandle for SubscribeReqHandle {
    fn facts(&self) -> Box<dyn IrFacts + Send + Sync> {
        Box::new(Arc::clone(&self.0))
    }
}

#[cfg(test)]
#[path = "tests/neutral_handles.rs"]
mod tests;
