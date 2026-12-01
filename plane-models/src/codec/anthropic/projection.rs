use crate::codec::ir::projection::{generic_block_text, BlockNode, BlockText};
use crate::codec::keys;
use serde_json::Value;
use std::borrow::Cow;

pub(super) fn block_text(node: BlockNode<'_>) -> BlockText<'_> {
    let b = node.tree();
    match b.get(keys::TYPE).and_then(Value::as_str) {
        Some(keys::THINKING) => match b.get(keys::THINKING).and_then(Value::as_str) {
            Some(t) => BlockText::Text(Cow::Borrowed(t)),
            None => BlockText::None,
        },
        Some("redacted_thinking") => BlockText::Redacted,
        _ => generic_block_text(node),
    }
}
