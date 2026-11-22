#[cfg(test)]
pub(super) fn read_block(
    block_val: &serde_json::Value,
) -> Result<crate::codec::ir::IrBlock, IrError> {
    let block_val = legacy::to_contract(block_val).ok_or_else(ir_parse_error)?;
    read_block_with_origin(&block_val, OriginSite::Message).map(|(block, _)| block)
}
