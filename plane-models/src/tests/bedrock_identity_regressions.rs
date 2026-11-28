//! Bedrock wire identity and projection through the production error/whole reply seams.
use crate::codec_diagnostics;
use crate::exchange::reply::{
    failure::{judge, FarError},
    whole::{self, WholeCtx, WholeEnd},
};
use crate::sdk::codec::CodecHost;
use crate::sdk::operation::OpVerb;
use busbar_plugin_sdk::{
    billing::Billing,
    protocol::HeadFields,
    upstream::{Disposition, StatusClass},
};
use codec_diagnostics::{diagnostic_texts, warnings, DiagnosticEvents};

use crate::common::tree::{self, json, Value};
use foldhash::{HashMap, HashMapExt as _};
struct Host;
impl CodecHost for Host {
    fn fill_entropy(&self, out: &mut [u8]) -> bool {
        out.fill(7);
        true
    }
    fn wall_clock_now(&self) -> Option<u64> {
        Some(1)
    }
}
fn mapped(head: HeadFields<'_>, body: &[u8], want: StatusClass, signal: Option<&str>) {
    let map = HashMap::from_iter([
        ("ThrottlingException".into(), "rate_limit".into()),
        ("OtherFault".into(), "billing".into()),
        ("A#B".into(), "timeout".into()),
    ]);
    let result = judge(
        &Host,
        "bedrock",
        "bedrock",
        OpVerb::CHAT,
        &map,
        false,
        &FarError {
            status: 422,
            head,
            body,
        },
    );
    let actual = result.signal.unwrap();
    assert_eq!(actual.class, want, "head={head:?} body={body:?}");
    assert_eq!(actual.provider_signal.as_deref(), signal);
    assert_eq!(result.disposition, want.disposition());
    assert_eq!(result.answer.status, 422);
    assert_eq!(result.answer.body, body);
    let expected: Vec<_> = head
        .iter()
        .map(|(n, v)| {
            (
                String::from_utf8(n.to_ascii_lowercase()).unwrap(),
                v.to_vec(),
            )
        })
        .collect();
    assert_eq!(
        result.answer.fields, expected,
        "native headers retain order and values"
    );
}
#[test]
fn header_identity_reaches_real_operator_map_without_json() {
    for body in [b"".as_slice(), b"not JSON"] {
        for identity in [
            "ThrottlingException",
            "ns#ThrottlingException",
            "ThrottlingException:http://coral.invalid/",
            " ns#ThrottlingException:http://coral.invalid/ ",
        ] {
            mapped(
                &[(b"X-aMzN-ErRoRtYpE", identity.as_bytes())],
                body,
                StatusClass::RateLimit,
                Some("ThrottlingException"),
            );
        }
    }
}
#[test]
fn body_code_and_type_normalize_before_real_operator_mapping() {
    for key in ["code", "__type"] {
        for identity in [
            "OtherFault",
            "ns#OtherFault",
            "OtherFault:http://coral.invalid/",
            "ns#OtherFault:http://coral.invalid/",
            " OtherFault ",
        ] {
            mapped(
                &[],
                &tree::bytes(&json!({key:identity})),
                StatusClass::Billing,
                Some("OtherFault"),
            );
        }
    }
    mapped(
        &[],
        br#"{"__type":"ns#A#B:http://suffix/"}"#,
        StatusClass::Timeout,
        Some("A#B"),
    );
}
#[test]
fn carrier_precedence_skips_only_unusable_candidates() {
    let body = br#"{"code":"OtherFault","__type":"ThrottlingException"}"#;
    mapped(
        &[(b"x-amzn-errortype", b"ThrottlingException")],
        body,
        StatusClass::RateLimit,
        Some("ThrottlingException"),
    );
    mapped(
        &[(b"x-amzn-errortype", b"Unknown")],
        body,
        StatusClass::ClientError,
        None,
    );
    mapped(
        &[(b"x-amzn-errortype", b"throttlingexception")],
        body,
        StatusClass::ClientError,
        None,
    );
    mapped(&[], body, StatusClass::Billing, Some("OtherFault"));
    for invalid in [b"\xff".as_slice(), b" ", b"ns#:suffix", b":suffix"] {
        mapped(
            &[(b"x-amzn-errortype", invalid)],
            body,
            StatusClass::Billing,
            Some("OtherFault"),
        );
        mapped(
            &[
                (b"x-amzn-errortype", invalid),
                (b"X-Amzn-Errortype", b"ThrottlingException"),
                (b"x-amzn-errortype", b"OtherFault"),
            ],
            body,
            StatusClass::RateLimit,
            Some("ThrottlingException"),
        );
    }
    mapped(
        &[],
        br#"{"code":12,"__type":"OtherFault"}"#,
        StatusClass::Billing,
        Some("OtherFault"),
    );
    mapped(
        &[],
        br#"{"code":"ns#:suffix","__type":"OtherFault"}"#,
        StatusClass::Billing,
        Some("OtherFault"),
    );
    for body in [b"{}".as_slice(), b"bad", br#"{"code":[],"__type":false}"#] {
        mapped(&[], body, StatusClass::ClientError, None);
    }
}
#[test]
fn native_auth_context_and_supported_operation_controls() {
    let heads: HeadFields<'_> = &[
        (
            b"x-amzn-errortype",
            b"ns#ThrottlingException:http://coral.invalid/",
        ),
        (b"x-native", b"a\xffb"),
    ];
    let body = br#"{"message":"native detail"}"#;
    let map = HashMap::from_iter([
        ("ThrottlingException".into(), "rate_limit".into()),
        ("native detail".into(), "timeout".into()),
    ]);
    for status in [401, 403] {
        let result = judge(
            &Host,
            "bedrock",
            "bedrock",
            OpVerb::CHAT,
            &map,
            true,
            &FarError {
                status,
                head: heads,
                body,
            },
        );
        assert!(result.signal.is_none());
        assert_eq!(result.disposition, Disposition::ClientFault);
        assert_eq!(result.answer.status, status);
        assert_eq!(result.answer.body, body);
        assert_eq!(result.answer.fields[1].1, b"a\xffb");
    }

    let result = judge(
        &Host,
        "bedrock",
        "bedrock",
        OpVerb::CHAT,
        &map,
        false,
        &FarError {
            status: 422,
            head: heads,
            body,
        },
    );
    let signal = result.signal.unwrap();
    assert_eq!(signal.class, StatusClass::Timeout);
    assert_eq!(signal.provider_signal.as_deref(), Some("native detail"));
    for (dialect, op) in [("openai", OpVerb::CHAT), ("bedrock", OpVerb::SPEECH)] {
        let result = judge(
            &Host,
            dialect,
            dialect,
            op,
            &map,
            false,
            &FarError {
                status: 422,
                head: heads,
                body: b"{}",
            },
        );
        assert_eq!(result.signal.unwrap().class, StatusClass::ClientError);
    }
    for (status, want) in [
        (400, StatusClass::ContextLength),
        (500, StatusClass::ServerError),
    ] {
        let body=br#"{"message":"Input is longer than the maximum number of tokens allowed","__type":"ValidationException"}"#;
        let result = judge(
            &Host,
            "bedrock",
            "bedrock",
            OpVerb::CHAT,
            &HashMap::new(),
            false,
            &FarError {
                status,
                head: &[],
                body,
            },
        );
        assert_eq!(result.signal.unwrap().class, want);
        assert_eq!(result.answer.body, body);
    }
}
fn translate(
    ingress: &str,
    egress: &str,
    op: OpVerb,
    body: &[u8],
) -> (whole::Whole, DiagnosticEvents) {
    let ctx = WholeCtx {
        ingress,
        egress,
        operation: op,
        model: "model",
        wants_stream: false,
        json_array: false,
        request: None,
        now_s: 1,
        elapsed_ms: None,
        translate_cap: 65536,
        keeps_output: false,
    };
    let (cap, cap_subscriber) = warnings();
    let result = tracing::dispatcher::with_default(&cap_subscriber, || {
        whole::translate(&Host, &ctx, 200, body)
    });
    assert_eq!(result.end, WholeEnd::Delivered, "{:?}", result.refused);
    (result, cap)
}
#[test]
fn titan_embeddings_keep_the_model_specific_response_shape() {
    let body = br#"{"data":[{"index":0,"embedding":[1.0,0.5]}],"usage":{"prompt_tokens":7,"total_tokens":7}}"#;
    let (whole, _) = translate("bedrock", "openai", OpVerb::EMBEDDINGS, body);
    let value: Value = tree::read(&whole.answer.body);
    assert_eq!(
        value,
        json!({"embedding":[1.0,0.5],"inputTextTokenCount":7})
    );
}

#[test]
fn lost_url_images_warn_once_audit_and_preserve_paid_work() {
    let secret = "https://private.invalid/SECRET-IMAGE?token=DO-NOT-LOG";
    for (data, want, count, drop) in [
        (json!([{"url":secret}]), json!({"images":[]}), 1, true),
        (
            json!([{"url":secret},{"url":secret}]),
            json!({"images":[]}),
            2,
            true,
        ),
        (
            json!([{"b64_json":"QQ=="},{"url":secret},{"b64_json":"Qg=="}]),
            json!({"images":["QQ==","Qg=="]}),
            3,
            true,
        ),
        (
            json!([{"b64_json":"QQ==","url":secret}]),
            json!({"images":["QQ=="]}),
            1,
            false,
        ),
        (
            json!([{"b64_json":"QQ=="},{"b64_json":"Qg=="}]),
            json!({"images":["QQ==","Qg=="]}),
            2,
            false,
        ),
        (json!([]), json!({"images":[]}), 0, false),
    ] {
        let body = tree::bytes(&json!({"data":data}));
        let (whole, cap) = translate("bedrock", "openai", OpVerb::IMAGE, &body);
        assert_eq!(whole.answer.body, tree::bytes(&want));
        assert!(matches!(whole.usage,Some(Billing::Images {count:n,..}) if n==count));
        assert_eq!(
            whole.dropped,
            if drop {
                vec!["ir.images[].url", "data"]
            } else {
                vec!["data"]
            }
        );
        assert_eq!(
            diagnostic_texts(&cap)
                .iter()
                .filter(|event| event.contains("path=ir.images[].url"))
                .count(),
            usize::from(drop)
        );
        assert!(!diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains(secret)));
        assert!(!diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("SECRET-IMAGE")));
    }
}
fn bedrock_citation() -> Value {
    json!({"title":"Policy","source":"opaque:source#7","sourceContent":[{"text":"Quoted passage"}],"location":{"searchResultLocation":{"searchResultIndex":7,"start":3,"end":9}}})
}
fn anthropic_citation() -> Value {
    json!({"type":"search_result_location","title":"Policy","source":"opaque:source#7","cited_text":"Quoted passage","search_result_index":7,"start_block_index":3,"end_block_index":9})
}
fn bedrock_response(citation: Value) -> Value {
    json!({"output":{"message":{"role":"assistant","content":[{"citationsContent":{"content":[{"text":"Answer beside citation"}],"citations":[citation]}}]}},"stopReason":"end_turn","usage":{"inputTokens":11,"outputTokens":13,"totalTokens":24}})
}
fn anthropic_response(citation: Value) -> Value {
    json!({"id":"msg-source","type":"message","role":"assistant","model":"model","content":[{"type":"text","text":"Answer beside citation","citations":[citation]}],"stop_reason":"end_turn","usage":{"input_tokens":11,"output_tokens":13}})
}
#[test]
fn bedrock_search_source_crosses_to_anthropic_with_span_text_and_usage() {
    let body = tree::bytes(&bedrock_response(bedrock_citation()));
    let (whole, cap) = translate("anthropic", "bedrock", OpVerb::CHAT, &body);
    let out: Value = tree::read(&whole.answer.body);
    assert_eq!(
        out["content"][0],
        json!({"type":"text","text":"Answer beside citation","citations":[anthropic_citation()]})
    );
    assert_eq!(out["usage"]["input_tokens"], 11);
    assert_eq!(out["usage"]["output_tokens"], 13);
    assert!(whole.dropped.is_empty(), "{:?}", whole.dropped);
    assert!(!diagnostic_texts(&cap)
        .iter()
        .any(|event| event.contains("union")));
}
#[test]
fn anthropic_search_source_crosses_to_bedrock_without_union_conflict() {
    let body = tree::bytes(&anthropic_response(anthropic_citation()));
    let (whole, cap) = translate("bedrock", "anthropic", OpVerb::CHAT, &body);
    let out: Value = tree::read(&whole.answer.body);
    assert_eq!(
        out["output"]["message"]["content"][0],
        json!({"citationsContent":{"content":[{"text":"Answer beside citation"}],"citations":[bedrock_citation()]}})
    );
    assert_eq!(out["usage"]["inputTokens"], 11);
    assert_eq!(out["usage"]["outputTokens"], 13);
    assert!(whole.dropped.is_empty(), "{:?}", whole.dropped);
    assert!(!diagnostic_texts(&cap)
        .iter()
        .any(|event| event.contains("union")));
    assert!(!diagnostic_texts(&cap)
        .iter()
        .any(|event| event.contains("opaque:source#7")));
}

#[test]
fn native_images_and_citation_responses_retain_literal_bytes() {
    use crate::exchange::{
        arrive::Arrived,
        attempt::StreamIntent,
        reply::{At, Reply, ReplyCtx},
        shaping::Lane,
    };
    for (operation, body) in [
        (OpVerb::IMAGE, b"{ \"images\" : [\"QQ==\"] }".to_vec()),
        (
            OpVerb::CHAT,
            tree::bytes_pretty(&bedrock_response(bedrock_citation())),
        ),
    ] {
        let arrived = Arrived {
            dialect: "bedrock",
            operation,
            model: "model".into(),
            content_type: "application/json".into(),
            body: b"{}".to_vec().into(),
            parsed: Some(tree::shared(&json!({}))),
            dom: Default::default(),
            path: "/model/model/converse".into(),
            query: None,
            adhoc_provider: None,
            path_model: None,
        };
        let lane = Lane {
            model: "model".into(),
            provider: "p".into(),
            dialect: "bedrock",
            path: None,
            path_base: None,
            options: vec![],
            upstream_model: None,
            default_max_tokens: None,
            context_max: None,
            reasoning: false,
            prompt_caching: false,
            caps: Default::default(),
            error_map: Default::default(),
            statics: &[],
            invoke: false,
        };
        let ctx = ReplyCtx {
            arrived: &arrived,
            lane: &lane,
            intent: StreamIntent {
                wants_stream: false,
                client_include_usage: false,
            },
            caller_owned: false,
            translate_cap: 65536,
        };
        let (cap, cap_subscriber) = warnings();
        let piece = tracing::dispatcher::with_default(&cap_subscriber, || {
            Reply::new(&Host, &ctx, 200, &[(b"content-type", b"application/json")]).feed(
                &Host,
                &ctx,
                &body,
                true,
                At {
                    now_s: 1,
                    elapsed_ms: None,
                },
            )
        });
        assert_eq!(piece.bytes.as_ref(), body);
        assert!(piece.dropped.is_empty());
        assert!(!diagnostic_texts(&cap)
            .iter()
            .any(|event| event.contains("ir.images[].url")));
    }
}

#[test]
fn dropped_image_urls_keep_recorded_token_usage_and_no_image_charge() {
    let body = tree::bytes(
        &json!({"data":[{"url":"https://private.invalid/SECRET"}],"usage":{"input_tokens":17,"output_tokens":19}}),
    );
    let (whole, cap) = translate("bedrock", "openai", OpVerb::IMAGE, &body);
    assert_eq!(whole.answer.body, br#"{"images":[]}"#);
    let Some(Billing::Tokens(usage)) = whole.usage else {
        panic!("reported gpt-image-1 tokens must bill")
    };
    // Owner call ACCEPT (image-billing): the stated tokens bill as input / output on the
    // cross-protocol seam too (they were residuals that billed nothing).
    assert_eq!((usage.input, usage.output), (17, 19));
    assert!(usage.residual_units.is_empty(), "{usage:?}");
    assert_eq!(
        whole.dropped,
        [
            "ir.images[].url",
            "data",
            "usage.input_tokens",
            "usage.output_tokens"
        ]
    );
    assert!(!diagnostic_texts(&cap)
        .iter()
        .any(|event| event.contains("SECRET")));
}
