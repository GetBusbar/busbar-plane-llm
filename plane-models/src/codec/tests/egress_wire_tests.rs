// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Tests for the write-default's terminal: the contract's `IrHandle::write_egress_request` default
//! refuses rather than invents a body, and this plane's translate seam turns that refusal into the
//! 4xx reject. (Moved with the translate seam from `busbar-substrate-values`, SD-8.)

use crate::codec::cells::{CodecError, EgressWire, IngressReject, OperationHandler};
use crate::codec::egress_prep::EgressPrep;
use crate::codec::translate::{TranslateCodec, TranslateReqInput, TranslateReqReject};
use crate::sdk::ir::handle::IrHandle;
use crate::sdk::ir::invoke::InvokeReq;
use crate::sdk::ir::neutral_handles::InvokeReqHandle;

fn prep() -> EgressPrep {
    EgressPrep {
        ingress_audio_translation: false,
        ingress_protocol: "a-dialect",
        egress_requires_max_tokens: false,
        lane_default_max_tokens: None,
        global_default_max_tokens: 0,
        reasoning_allowed: true,
        reasoning_budgets: [0; 4],
        prompt_caching_allowed: true,
        cache_control_cap: None,
        egress_shape: Default::default(),
        lane_caps: Default::default(),
        thought_signature_fill: false,
    }
}

fn a_request() -> InvokeReqHandle {
    InvokeReqHandle(std::sync::Arc::new(InvokeReq {
        tool: "search".to_string(),
        arguments: crate::sdk::secret_json::SecretJson::from_secure(
            busbar_plugin_sdk::secure::SecureVec::from(
                r#"{"q":"the caller's own words"}"#.as_bytes(),
            ),
        )
        .expect("the arguments are one document"),
        extra: Default::default(),
    }))
}

/// A handle that does not override the JSON egress write cannot write itself onto ANY dialect, and
/// says so.
#[test]
fn the_write_default_is_unrepresentable_and_names_the_dialect() {
    let mut handle = a_request();
    match handle.write_egress_request(
        crate::codec::test_host::HOST,
        "some-other-dialect",
        "a-model",
    ) {
        EgressWire::Unrepresentable { reason } => assert!(
            reason.contains("some-other-dialect"),
            "the refusal must name the dialect it could not be written onto, got: {reason}"
        ),
        EgressWire::Json(v) => panic!("the write default must not invent a body, got {v}"),
        EgressWire::Bytes(b) => panic!(
            "the write default must not answer with a body, got {} bytes",
            b.len()
        ),
        EgressWire::Body(b) => panic!(
            "the write default must not answer with a body, got {} bytes",
            b.len()
        ),
    }
}

/// A codec whose read yields a handle that keeps the write default — the shape the translate seam
/// must refuse rather than forward.
struct DefaultWriteCodec;

impl OperationHandler for DefaultWriteCodec {
    fn read_request_value(
        &self,
        _v: &serde_json::Value,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        Ok(Box::new(a_request()))
    }
    fn read_request(
        &self,
        _body: &[u8],
        _content_type: &str,
    ) -> Result<Box<dyn IrHandle>, IngressReject> {
        Ok(Box::new(a_request()))
    }
    fn read_response(
        &self,
        _host: &dyn crate::codec::cells::CodecHost,
        _wire: &[u8],
    ) -> Result<Box<dyn IrHandle>, CodecError> {
        Err(CodecError::Malformed("not a response codec".to_string()))
    }
}

/// The seam turns the unrepresentable write into the SAME refusal the pre-write representability
/// guard raises — a 4xx carrying the reason — instead of handing the router an empty body to send.
#[test]
fn the_translate_seam_refuses_an_unrepresentable_write() {
    let body = serde_json::json!({"tool": "search"});
    let reject = DefaultWriteCodec
        .translate_request(
            crate::codec::test_host::HOST,
            TranslateReqInput::Json(
                crate::codec::proto_codec::DocBuf::of_tree(&body)
                    .doc()
                    .expect("a JSON document"),
            ),
            Some("some-other-dialect"),
            &prep(),
            "a-model",
        )
        .err()
        .expect("a handle that cannot write itself must not yield an egress wire");
    match reject {
        TranslateReqReject::Unrepresentable(reason) => assert!(
            reason.contains("some-other-dialect"),
            "the reject carries the writer's own reason, got: {reason}"
        ),
        TranslateReqReject::Ingress(_) => panic!("the body parsed; this is not an ingress reject"),
        TranslateReqReject::EgressUnsupported => {
            panic!("the egress dialect was supplied; this is not the 404 terminal")
        }
    }
}

#[test]
fn chat_preparation_rejects_foreign_context_before_changing_the_request() {
    use crate::codec::chat_handle::ChatReqHandle;
    use crate::codec::egress_prep::LaneCaps;
    use crate::codec::proto_codec::ProtocolReader;

    let body = serde_json::json!({
        "model": "m", "messages": [{"role": "user", "content": "hello"}],
        "reasoning_effort": "high", "max_tokens": 32000
    });
    let request = crate::codec::openai_chat::OpenAiReader
        .read_request(&body)
        .expect("valid chat request");
    let mut handle = ChatReqHandle(request, LaneCaps::NONE);
    let before = handle.write_egress_request(crate::codec::test_host::HOST, "openai", "m");
    let error = handle
        .prepare_for_egress(&42_u32)
        .expect_err("an unrelated Rust context must fail closed");
    let CodecError::Malformed(reason) = error;
    assert!(reason.contains("EgressPrep"));
    assert_eq!(handle.1, LaneCaps::NONE);
    let after = handle.write_egress_request(crate::codec::test_host::HOST, "openai", "m");
    match (before, after) {
        (EgressWire::Json(before), EgressWire::Json(after)) => assert_eq!(before, after),
        _ => panic!("the real chat writer must produce JSON"),
    }
}

fn prepared_chat_wire(
    ingress: &'static str,
    egress: &str,
    body: &serde_json::Value,
    caps: crate::codec::egress_prep::LaneCaps,
) -> serde_json::Value {
    let mut context = prep();
    context.ingress_protocol = ingress;
    context.lane_caps = caps;
    context.reasoning_budgets = crate::codec::ir::REASONING_BUDGET_DEFAULTS;
    let translated = crate::codec::chat_handle::ChatOperation(ingress)
        .translate_request(
            crate::codec::test_host::HOST,
            TranslateReqInput::Json(
                crate::codec::proto_codec::DocBuf::of_tree(body)
                    .doc()
                    .expect("a JSON document"),
            ),
            Some(egress),
            &context,
            "m",
        )
        .unwrap_or_else(|_| panic!("registered chat dialects must translate"));
    match translated.wire.json_tree() {
        Some(value) => {
            crate::codec::json::legacy::from_contract(&value).expect("the written request reads")
        }
        _ => panic!("the real chat writer must produce JSON"),
    }
}

#[test]
fn opaque_preparation_preserves_anthropic_adaptive_and_budget_wire_forms() {
    use crate::codec::egress_prep::LaneCaps;
    let body = serde_json::json!({
        "model": "m", "messages": [{"role": "user", "content": "hello"}],
        "reasoning_effort": "high", "max_tokens": 32000
    });
    let adaptive = prepared_chat_wire(
        "openai",
        "anthropic",
        &body,
        LaneCaps {
            anthropic_adaptive_thinking: true,
            ..LaneCaps::NONE
        },
    );
    assert_eq!(
        adaptive["thinking"],
        serde_json::json!({"type": "adaptive"})
    );
    assert_eq!(adaptive["output_config"]["effort"], "high");
    let budget = prepared_chat_wire("openai", "anthropic", &body, LaneCaps::NONE);
    assert_eq!(
        budget["thinking"],
        serde_json::json!({
            "type": "enabled",
            "budget_tokens": crate::codec::ir::REASONING_BUDGET_DEFAULTS[3]
        })
    );
    assert!(budget.get("output_config").is_none());
}

#[test]
fn opaque_preparation_preserves_openai_output_token_key_wire_forms() {
    use crate::codec::egress_prep::{LaneCaps, MaxOutputKey};
    let body = serde_json::json!({
        "model": "m", "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 100
    });
    let completion = prepared_chat_wire(
        "anthropic",
        "openai",
        &body,
        LaneCaps {
            max_output_key: MaxOutputKey::MaxCompletionTokens,
            ..LaneCaps::NONE
        },
    );
    assert_eq!(completion["max_completion_tokens"], 100);
    assert!(completion.get("max_tokens").is_none());
    let legacy = prepared_chat_wire("anthropic", "openai", &body, LaneCaps::NONE);
    assert_eq!(legacy["max_tokens"], 100);
    assert!(legacy.get("max_completion_tokens").is_none());
}

fn gemini_validated_request() -> serde_json::Value {
    serde_json::json!({
        "contents": [{"role": "user", "parts": [{"text": "hello"}]}],
        "generationConfig": {"maxOutputTokens": 100},
        "tools": [{"functionDeclarations": [
            {"name": "allowed", "parameters": {"type": "object", "properties": {}}},
            {"name": "excluded", "parameters": {"type": "object", "properties": {}}}
        ]}],
        "toolConfig": {"functionCallingConfig": {
            "mode": "VALIDATED", "allowedFunctionNames": ["allowed"]
        }}
    })
}

fn translate_gemini_validated(
    body: &serde_json::Value,
    egress: &str,
) -> Result<crate::codec::translate::TranslatedRequest, TranslateReqReject> {
    let mut context = prep();
    context.ingress_protocol = "gemini";
    crate::codec::chat_handle::ChatOperation("gemini").translate_request(
        crate::codec::test_host::HOST,
        TranslateReqInput::Json(
            crate::codec::proto_codec::DocBuf::of_tree(body)
                .doc()
                .expect("a JSON document"),
        ),
        Some(egress),
        &context,
        "m",
    )
}

#[test]
fn gemini_validated_crosses_as_an_optional_tool_subset_and_audits_the_decoding_loss() {
    use serde_json::json;

    let body = gemini_validated_request();
    for (dialect, path, expected) in [
        (
            "openai",
            "/tools/0/function/strict",
            json!({"type":"allowed_tools","allowed_tools":{"mode":"auto","tools":[
                {"type":"function","function":{"name":"allowed"}}
            ]}}),
        ),
        (
            "responses",
            "/tools/0/strict",
            json!({"type":"allowed_tools","mode":"auto","tools":[
                {"type":"function","name":"allowed"}
            ]}),
        ),
    ] {
        let translated = translate_gemini_validated(&body, dialect)
            .unwrap_or_else(|_| panic!("{dialect} should accept the optional subset"));
        assert!(translated
            .dropped_controls
            .iter()
            .any(|path| path == "toolConfig.functionCallingConfig.mode"));
        let Some(wire) = translated.wire.json_tree() else {
            panic!("{dialect}: expected JSON");
        };
        let wire = crate::codec::json::legacy::from_contract(&wire).expect("JSON");
        assert_eq!(wire["tool_choice"], expected, "{dialect}: {wire}");
        assert_eq!(wire["tools"].as_array().map(Vec::len), Some(2));
        assert_ne!(wire.pointer(path), Some(&json!(true)), "{dialect}: {wire}");
    }

    for (dialect, tools_path, name_path, choice_path, expected) in [
        (
            "anthropic",
            "/tools",
            "/0/name",
            "/tool_choice",
            Some(json!({"type":"auto"})),
        ),
        (
            "bedrock",
            "/toolConfig/tools",
            "/0/toolSpec/name",
            "/toolConfig/toolChoice",
            Some(json!({"auto":{}})),
        ),
        ("cohere", "/tools", "/0/function/name", "/tool_choice", None),
    ] {
        let wire = prepared_chat_wire("gemini", dialect, &body, Default::default());
        let tools = wire.pointer(tools_path).expect("tool declarations");
        assert_eq!(tools.as_array().map(Vec::len), Some(1), "{dialect}: {wire}");
        assert_eq!(
            tools.pointer(name_path),
            Some(&json!("allowed")),
            "{dialect}: {wire}"
        );
        assert_eq!(
            wire.pointer(choice_path),
            expected.as_ref(),
            "{dialect}: {wire}"
        );
    }
}

#[test]
fn gemini_validated_omitted_and_empty_subsets_offer_all_declarations() {
    for names in [None, Some(serde_json::json!([]))] {
        let mut body = gemini_validated_request();
        let config = body["toolConfig"]["functionCallingConfig"]
            .as_object_mut()
            .unwrap();
        config.remove("allowedFunctionNames");
        if let Some(names) = names {
            config.insert("allowedFunctionNames".to_string(), names);
        }
        let wire = prepared_chat_wire("gemini", "openai", &body, Default::default());
        assert_eq!(wire["tool_choice"], "auto");
        assert_eq!(wire["tools"].as_array().map(Vec::len), Some(2));
    }
}

#[test]
fn gemini_validated_rejects_an_invalid_subset_on_translation() {
    for names in [
        serde_json::json!(["allowed", "undeclared"]),
        serde_json::json!(["allowed", 42]),
        serde_json::json!("allowed"),
        serde_json::Value::Null,
    ] {
        let mut body = gemini_validated_request();
        body["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"] = names;
        assert!(
            matches!(
                translate_gemini_validated(&body, "openai"),
                Err(TranslateReqReject::Unrepresentable(reason))
                    if reason.contains("toolConfig.functionCallingConfig.allowedFunctionNames")
            ),
            "{body}"
        );
    }
}

#[test]
fn gemini_validated_native_write_keeps_the_raw_selector_and_honors_a_typed_override() {
    use crate::codec::ir::IrToolChoice;
    use serde_json::json;

    let body = gemini_validated_request();
    let protocol = crate::codec::proto_codec::protocol_for("gemini").unwrap();
    let mut req = protocol.reader().read_request(&body).expect("read request");
    let native = protocol
        .writer()
        .write_request(crate::codec::test_host::HOST, &req);
    assert_eq!(native["toolConfig"], body["toolConfig"]);
    assert_eq!(
        native["tools"][0]["functionDeclarations"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );

    req.tool_choice = Some(IrToolChoice::Tool {
        name: "excluded".to_string(),
    });
    let native_override = protocol
        .writer()
        .write_request(crate::codec::test_host::HOST, &req);
    assert_eq!(
        native_override["toolConfig"]["functionCallingConfig"],
        json!({"mode":"ANY","allowedFunctionNames":["excluded"]})
    );

    let mut ctx = prep();
    ctx.ingress_protocol = "gemini";
    let mut handle = crate::codec::chat_handle::ChatReqHandle(req, Default::default());
    handle
        .prepare_for_egress(&ctx)
        .expect("typed selector supersedes the raw selector");
    assert_eq!(
        handle.0.tool_choice,
        Some(IrToolChoice::Tool {
            name: "excluded".to_string()
        })
    );
    assert_eq!(handle.0.allowed_tools, None);
}
