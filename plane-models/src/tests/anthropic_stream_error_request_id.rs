// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! An Anthropic in-stream `error` event is Anthropic's ErrorResponse, and the published schema
//! (`plane-models-plugin/tests/vendor_spec/anthropic-e50cf35b.schemas.json`, `components.schemas.ErrorResponse`)
//! REQUIRES three members: `type`, `error` and `request_id` (nullable). busbar writes this event
//! itself when a translated stream fails part way. v1.5.5 wrote it without `request_id`
//! (`crates/busbar/src/proto/anthropic/writer.rs:626-666` at the v1.5.5 tag), so the llm
//! spec-conformance rig would fail every such row on `required`: named conformance gaps are zero.

use crate::common;

use crate::codec::anthropic;
use crate::codec::ir::IrStreamEvent;
use crate::sdk::upstream::CanonicalSignal;
use busbar_plugin_sdk::upstream::StatusClass;
use common::SevensHost;

#[test]
fn an_anthropic_in_stream_error_event_carries_every_member_error_response_requires() {
    let writer = anthropic::protocol();
    for (class, signal) in [
        (StatusClass::Overloaded, Some("overloaded_error")),
        (StatusClass::RateLimit, None),
        (StatusClass::ServerError, Some("a sentence, not a token")),
    ] {
        let err = CanonicalSignal {
            class,
            provider_signal: signal.map(str::to_string),
            retry_after: None,
        };
        let (event, data) = writer
            .writer()
            .write_response_event(&SevensHost, &IrStreamEvent::Error(err))
            .expect("an error event is written");
        assert_eq!(event, "error");
        let obj = data.as_object().expect("the event body is an object");
        for member in ["type", "error", "request_id"] {
            assert!(
                obj.contains_key(member),
                "{class:?}: ErrorResponse requires `{member}`; got {data}"
            );
        }
        let rid = obj["request_id"].as_str().expect("a minted request id");
        assert!(rid.starts_with("req_") && rid.len() > "req_".len(), "{rid}");
    }
}
