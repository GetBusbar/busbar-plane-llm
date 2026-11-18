/// A fresh writer as a value, for one-shot `write_request` / `write_response` calls in tests.
#[cfg(test)]
pub(crate) fn anthropic_writer() -> AnthropicWriter {
    AnthropicWriter
}

/// A tree the converted writers built (the plane's), as the serde tree the test's literals are written in:
/// the same document, so every assertion keeps its expected value (a bridge, #13 F4 deletes it).
#[cfg(test)]
pub(super) fn ser(value: &Value) -> serde_json::Value {
    legacy::from_contract(value).expect("the tree bridges")
}
