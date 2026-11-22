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

/// The one element a request writer (`put_block`, `put_message`, `put_tool`) wrote into an array,
/// as the serde tree the test's literals are written in. Panics unless exactly one was written.
#[cfg(test)]
pub(super) fn wrote(put: impl FnOnce(&mut crate::codec::wire::Arr<'_>)) -> serde_json::Value {
    let mut out = Vec::new();
    let mut list = crate::codec::wire::Arr::open(&mut out);
    put(&mut list);
    list.close();
    match legacy::parse::<serde_json::Value>(&out).expect("the writer wrote one JSON document") {
        serde_json::Value::Array(mut elems) if elems.len() == 1 => elems.remove(0),
        other => panic!("the writer wrote {other}, not exactly one element"),
    }
}
