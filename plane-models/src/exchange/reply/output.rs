//! OUTPUT-GATE: the models plane's OUTPUT document, what an attempt ANSWERED as an output gate reads it.
//!
//! Built from the answer's IR ([`IrResponse`]), never from dialect bytes, on a same-dialect relay too
//! (the owner's IR rule): the assistant text, the refusal text and every tool call (name, arguments).
//! Only a unit whose request carried RQ_OUTPUT keeps it; every other unit builds nothing.

use crate::codec::ir::{IrBlock, IrResponse};

/// The name of the output document this plane states as OUTPUT (describe D_OUTPUT_CONTENT_TYPE).
pub const CONTENT_TYPE: &str = "llm.output+json";

/// The OUTPUT document of one answer:
/// `{"refusal": .., "text": .., "tool_calls": [{"arguments": .., "name": ..}]}`.
/// `None` when it cannot be serialized: the plane then states no OUTPUT, and core's output gate refuses
/// the answer (fail closed).
#[must_use]
pub fn document(ir: &IrResponse) -> Option<Vec<u8>> {
    let mut refusal = String::new();
    let mut text = String::new();
    for block in &ir.content {
        match block {
            IrBlock::Text {
                text: answered,
                refusal: true,
                ..
            } => refusal.push_str(answered),
            IrBlock::Text { text: answered, .. } => text.push_str(answered),
            _ => {}
        }
    }
    // Members in key order; each tool call's arguments are its IR pass-through text, written as read.
    let mut out = Vec::new();
    let mut doc = crate::codec::wire::Obj::open(&mut out);
    doc.str("refusal", &refusal);
    doc.str("text", &text);
    if let Some(mut calls) = doc.arr("tool_calls") {
        for block in &ir.content {
            if let IrBlock::ToolUse { name, input, .. } = block {
                let mut call = calls.obj();
                call.canon("arguments", input.canon());
                call.str("name", name);
                call.close();
            }
        }
        calls.close();
    }
    doc.close();
    (!out.is_empty()).then_some(out)
}
