// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Native refusal rendering through the admitted plane port.
//!
//! Historical `every_recorded_llm_refusal_wears_the_status_the_driver_chooses` compared 65
//! 1.5.5 recordings with DriverConfig, including DecodeFailed, BodyTooLarge and NoRate. This
//! suite does not claim that oracle equivalence: core now supplies generic refusal records,
//! and no native NoRate mapping exists. Its disposition belongs to the coverage inventory.
//! Historical `every_stated_row_differs_from_the_kernel_default` inspected the removed
//! refusal_statuses metadata table. The observable vendor overrides are exercised below;
//! render calls cannot prove properties of metadata that the native ABI no longer states.

use busbar_plugin_abi::fail::refused;
use busbar_plugin_abi::plane::{self as p, AUTH_PRINCIPAL};
use busbar_plugin_abi::records::Reply;
use busbar_plugin_loader::encode::plane::encode_refusal;
use busbar_plugin_loader::ports::plane::{PlaneIn, PlaneOut, PlanePort};

use super::native::{port, CANONICAL};

fn rendered(
    port: &dyn PlanePort,
    route: u32,
    path: &str,
    code: u32,
    status: u16,
) -> (u16, serde_json::Value) {
    let req = PlaneIn {
        route,
        flags: 0,
        auth: AUTH_PRINCIPAL,
        method: "POST",
        path,
        query: "",
        headers: &[],
        identity: &[],
        request_id: 1,
        carrier: 0,
        work: "",
        ticket_record: &[],
    };
    let mut refusal = Reply::new();
    encode_refusal(&mut refusal, status, code, "core refusal").expect("a refusal fits");
    let mut answer = None;
    let mut body = Vec::new();
    let mut ended = false;
    port.render(
        &req,
        p::RENDER_REFUSAL,
        refusal.as_bytes(),
        &mut |out| match out {
            PlaneOut::Respond { status } => answer = Some(status),
            PlaneOut::Body(bytes) => body.extend_from_slice(bytes),
            PlaneOut::End => ended = true,
            _ => {}
        },
    )
    .unwrap_or_else(|error| panic!("render {path}: {error:?}"));
    assert!(ended, "{path}: the refusal ends");
    (
        answer.expect("a response status"),
        serde_json::from_slice(&body).expect("a JSON refusal"),
    )
}

/// Core's native table supplies 401/402/429/503; the plane owns only vendor rendering.
/// This exercises all six historical dialect families without substituting a local policy map.
#[test]
fn native_core_refusals_keep_their_status_except_for_the_vendor_overrides() {
    let port = port(CANONICAL);
    for (dialect, route, path, auth_status, budget_status) in [
        ("anthropic", 1, "/v1/messages", 401, 402),
        ("openai", 2, "/v1/chat/completions", 401, 402),
        ("gemini", 5, "/v1beta/models/m:generateContent", 400, 402),
        ("bedrock", 7, "/model/m/converse", 403, 400),
        ("responses", 3, "/v1/responses", 401, 402),
        ("cohere", 4, "/v2/chat", 401, 402),
    ] {
        for (code, core_status, want) in [
            (refused::R_AUTH_REQUIRED, 401, auth_status),
            (refused::R_BAD_CREDENTIAL, 401, auth_status),
            (refused::R_EXPIRED, 401, auth_status),
            (refused::R_BUDGET, 402, budget_status),
            (refused::R_RATE_LIMITED, 429, 429),
            (refused::R_NO_ROUTE, 503, 503),
            (refused::R_INVALID, 400, 400),
            (refused::R_INVALID, 413, 413),
        ] {
            let (status, body) = rendered(port.as_ref(), route, path, code, core_status);
            assert_eq!(status, want, "{dialect}: code {code}, {body}");
            match dialect {
                "anthropic" => {
                    assert_eq!(body["type"], "error");
                    assert!(body["error"]["message"].is_string(), "{body}");
                }
                "bedrock" => {
                    assert!(body["__type"].is_string(), "{body}");
                    assert!(body["message"].is_string(), "{body}");
                }
                "cohere" => assert!(body["message"].is_string(), "{body}"),
                _ => assert!(body["error"]["message"].is_string(), "{body}"),
            }
        }
    }
}
