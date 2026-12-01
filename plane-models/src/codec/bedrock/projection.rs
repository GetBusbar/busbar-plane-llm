use crate::codec::ir::projection::{generic_block_text, BlockNode, BlockText};
use crate::codec::wire::Json;

pub(super) fn block_text(b: BlockNode<'_>) -> BlockText<'_> {
    let reasoning = b.member("reasoningContent");
    if let Some(t) = reasoning
        .and_then(|r| r.member("reasoningText"))
        .and_then(|r| r.member("text"))
        .and_then(Json::text)
    {
        BlockText::Text(t)
    } else if reasoning
        .and_then(|r| r.member("redactedContent"))
        .is_some()
    {
        BlockText::Redacted
    } else {
        generic_block_text(b)
    }
}
