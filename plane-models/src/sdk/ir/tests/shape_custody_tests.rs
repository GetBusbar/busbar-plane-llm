// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::{ContentItem, DataRef, Shape};
use busbar_plugin_sdk::json::json;
use std::borrow::Cow;
use std::cell::Cell;

thread_local! {
    static WATCH: Cell<bool> = const { Cell::new(false) };
    static EXPOSED: Cell<bool> = const { Cell::new(false) };
}

#[allow(clippy::ptr_arg)]
pub(super) fn retiring_count_text(text: &Cow<'_, str>) {
    if WATCH.with(Cell::get) {
        if let Cow::Owned(owned) = text {
            if owned.as_bytes().iter().any(|byte| *byte != 0) {
                EXPOSED.with(|exposed| exposed.set(true));
            }
        }
    }
}

struct Watch;
impl Drop for Watch {
    fn drop(&mut self) {
        WATCH.with(|watch| watch.set(false));
    }
}

/// An invocation's arguments are text in custody, and counting them over the invocation's own content
/// projection makes no copy.
#[test]
fn shape_counting_does_not_retire_cleartext_copies_of_secret_text_arguments() {
    use crate::sdk::ir::facts::IrFacts as _;
    let secret = json!({"credential": "shape-private-credential", "nested": ["私密🔑", "\n\""]});
    let request = crate::sdk::ir::invoke::InvokeReq {
        tool: "lookup".to_owned(),
        arguments: crate::sdk::secret_json::SecretJson::from_secure(
            busbar_plugin_sdk::secure::SecureVec::from(secret.to_string().as_bytes()),
        )
        .expect("a valid fixture document"),
        extra: Default::default(),
    };
    let items = request.content();
    assert!(matches!(
        items[0],
        ContentItem::Data {
            value: DataRef::Text(_),
            ..
        }
    ));
    let expected = secret.to_string().chars().count();
    EXPOSED.with(|exposed| exposed.set(false));
    WATCH.with(|watch| watch.set(true));
    let watch = Watch;
    assert_eq!(Shape::counts_over(&items), (expected, 0));
    drop(watch);
    assert!(
        !EXPOSED.with(Cell::get),
        "counting retired an unwiped argument copy"
    );
    assert_eq!(request.arguments.as_json(), secret.to_string());
}
