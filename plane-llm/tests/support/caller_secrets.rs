// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

use super::*;

#[test]
fn retained_caller_values_have_zeroizing_ownership_and_borrow_without_copying() {
    fn requires_wipe_on_drop(_: &impl zeroize::ZeroizeOnDrop) {}

    let shaping = Shaping::from_settings(&serde_json::json!({})).unwrap();
    let mut unit = UnitState::new(Arc::new(shaping));
    unit.keep_caller_field(b"authorization", b"Bearer private");
    requires_wipe_on_drop(&unit.caller);
    let fields = unit.caller_fields();
    assert_eq!(fields[0].1, b"Bearer private");
    assert_eq!(
        fields[0].1.as_ptr(),
        unit.caller[b"authorization".len()..].as_ptr()
    );
}
