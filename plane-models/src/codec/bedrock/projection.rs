use crate::codec::ir::projection::{generic_block_text, BlockText};
use serde_json::Value;
use std::borrow::Cow;

pub(super) fn block_text(b: &Value) -> BlockText<'_> {
    if let Some(t) = b
        .pointer("/reasoningContent/reasoningText/text")
        .and_then(Value::as_str)
    {
        BlockText::Text(Cow::Borrowed(t))
    } else if b.pointer("/reasoningContent/redactedContent").is_some() {
        BlockText::Redacted
    } else {
        generic_block_text(b)
    }
}
