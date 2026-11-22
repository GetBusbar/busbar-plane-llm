#[cfg(test)]
fn responses_block(block_val: &serde_json::Value) -> Result<crate::codec::ir::IrBlock, IrError> {
    let block_val = legacy::to_contract(block_val).ok_or_else(ir_parse_error)?;
    responses_block_with_origin(&block_val, origin::PartSite::Message).map(|(block, _)| block)
}

/// A tree the converted writers built (the plane's), as the serde tree the tests' literals are written in:
/// the same document, so every assertion keeps its expected value (a bridge, #13 F4 deletes it).
#[cfg(test)]
fn ser(value: &Value) -> serde_json::Value {
    legacy::from_contract(value).expect("the tree bridges")
}
