// busbar:request-path
#![cfg_attr(
    not(test),
    deny(
        clippy::disallowed_macros,
        clippy::disallowed_methods,
        clippy::disallowed_types,
        clippy::redundant_clone,
        clippy::format_push_string,
        clippy::needless_collect,
        clippy::or_fun_call,
        clippy::needless_pass_by_value,
        clippy::allow_attributes,
        clippy::allow_attributes_without_reason
    )
)]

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
