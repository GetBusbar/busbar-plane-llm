// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The synthesized tool-call ids keep 1.5.5's bytes (PLANE-LLM-SYNTH-ID, drop-in). 1.5.5
//! (`crates/busbar/src/proto/gemini/mod.rs` at tag v1.5.5, `synth_tool_call_id`) hashed
//! `call_index`, `function_name` and `turn_salt` with std's `DefaultHasher::new()`: SipHash-1-3 under
//! a zero key, which std does not promise to keep. The ids below are that function's output for these
//! inputs (SipHash-1-3, key 0, over the `Hash` byte stream: the index as 8 little-endian bytes, each
//! string's bytes then 0xFF), so a hasher change can never move a client-visible id.

use crate::codec::tool_call_id;

#[test]
fn a_gemini_function_call_id_is_the_1_5_5_id() {
    assert_eq!(
        tool_call_id::gemini(0, "get_weather", ""),
        "call_12c8fb01df2b04bc"
    );
    assert_eq!(
        tool_call_id::gemini(1, "get_weather", "resp_abc"),
        "call_e3cccfc61cf15d64"
    );
}

#[test]
fn a_blank_response_tool_call_id_is_synthesized_the_same_way() {
    assert_eq!(
        tool_call_id::response(0, "get_weather"),
        "call_cb9fb94b6f7087ab"
    );
}
