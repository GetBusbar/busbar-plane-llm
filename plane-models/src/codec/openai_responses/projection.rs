use super::{read_reasoning_encrypted_content, read_reasoning_text, ITEM_TYPE_REASONING};
use crate::codec::ir::projection::{generic_block_text, BlockText};
use crate::codec::keys;
use serde_json::Value;

pub(super) fn block_text(b: &Value) -> BlockText<'_> {
    match b.get(keys::TYPE).and_then(Value::as_str) {
        Some(ITEM_TYPE_REASONING) => {
            let text = read_reasoning_text(b);
            if !text.is_empty() {
                BlockText::Text(text)
            } else if read_reasoning_encrypted_content(b).is_some() {
                BlockText::Redacted
            } else {
                BlockText::None
            }
        }
        _ => generic_block_text(b),
    }
}
