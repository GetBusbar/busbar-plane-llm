// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! ABSENT SEMANTICS for the hook projection, on the plane that projects it (ported from the
//! predev-only `busbar-llm` test `hook_non_chat_projection_tests::
//! absent_semantics_hold_for_opless_and_bodyless`, whose `read_hook_facts` is the plane's `project`
//! on the driver): an arrival the plane has no operation reader for, or one with no body, projects
//! the EMPTY view (no turn, no system text, no size signal).

use crate::common::tree::{self, json, Value};
use crate::exchange::arrive::Arrived;
use crate::exchange::project::{project, HookView};

fn arrived(dialect: &'static str, body: &[u8], parsed: Option<Value>) -> Arrived {
    Arrived {
        dialect,
        operation: crate::sdk::operation::OpVerb::EMBEDDINGS,
        model: "m0".to_string(),
        content_type: "application/json".to_string(),
        body: body.to_vec().into(),
        dom: parsed.as_ref().map_or_else(Default::default, |parsed| {
            crate::exchange::arrive::LazyDom::held(tree::shared(parsed))
        }),
        path: "/v1/embeddings".to_string(),
        query: None,
        adhoc_provider: None,
        path_model: None,
    }
}

#[test]
fn absent_semantics_hold_for_opless_and_bodyless() {
    let v = json!({"input": "x"});
    let view = project(&arrived("not-a-protocol", &tree::bytes(&v), Some(v)));
    assert_eq!(view, HookView::default());

    let view = project(&arrived("openai", b"", None));
    assert_eq!(view.turns, Vec::<(String, String)>::new());
    assert_eq!(
        (view.system, view.text_chars, view.turn_count),
        (None, 0, 0)
    );
}

fn chat_view(dialect: &'static str, value: Value) -> HookView {
    let mut request = arrived(dialect, &tree::bytes(&value), Some(value.clone()));
    request.operation = crate::sdk::operation::OpVerb::CHAT;
    project(&request)
}

#[test]
fn complete_projection_requires_all_normalized_prompt_content_to_be_text() {
    use crate::common::tree::json;
    let plain = json!({"model":"m0","messages":[{"role":"system","content":"system"},{"role":"user","content":"hello"}]});
    assert!(chat_view("openai", plain.clone()).text_complete);
    let mut capped = plain.clone();
    capped["max_completion_tokens"] = json!(32);
    let capped = chat_view("openai", capped);
    assert!(capped.text_complete);
    assert_eq!(capped.max_tokens, Some(32));
    for supply_cap in [false, true] {
        let mut opaque = plain.clone();
        opaque["__busbar_max_completion_tokens"] = json!("unmodeled caller data");
        if supply_cap {
            opaque["max_completion_tokens"] = json!(32);
        }
        assert!(!chat_view("openai", opaque).text_complete);
    }
    for content in [
        json!([{"type":"text","text":"hello"},{"type":"image_url","image_url":{"url":"https://example.test/image.png"}}]),
        json!([{"type":"text","text":"hello"},{"type":"input_audio","input_audio":{"data":"AA==","format":"wav"}}]),
        json!([{"type":"text","text":"hello"},{"type":"future_unmodelled_content","payload":"opaque"}]),
    ] {
        let mut value = plain.clone();
        value["messages"][1]["content"] = content;
        assert!(!chat_view("openai", value).text_complete);
    }
    let mut tools = plain.clone();
    tools["tools"] =
        json!([{"type":"function","function":{"name":"f","parameters":{"type":"object"}}}]);
    assert!(!chat_view("openai", tools).text_complete);
    let mut history = plain;
    history["messages"][1] = json!({"role":"tool","tool_call_id":"a","content":"result"});
    assert!(!chat_view("openai", history).text_complete);
}

#[test]
fn responses_projection_is_incomplete_when_normalization_omits_reasoning() {
    let view = chat_view(
        "responses",
        json!({"model":"gpt-4o","input":[
            {"role":"user","content":"hello"},
            {"type":"reasoning","id":"rs_1","summary":[]}
        ]}),
    );
    assert_eq!(view.turns, vec![("user".to_owned(), "hello".to_owned())]);
    assert!(!view.text_complete);
}

#[test]
fn complete_projection_never_uses_raw_fallback_or_remote_history() {
    use crate::common::tree::json;
    assert!(!chat_view("openai", json!({"messages":"malformed"})).text_complete);
    assert!(
        !chat_view(
            "responses",
            json!({"model":"m0","input":"continue","previous_response_id":"stored-response"})
        )
        .text_complete
    );
}

#[test]
fn bedrock_tool_counts_follow_converse_declarations_in_typed_and_raw_views() {
    for role in ["user", "unrecognized"] {
        let request = json!({"messages":[{"role":role,"content":[{"text":"hello"}]}],
        "toolConfig":{"tools":[
            {"toolSpec":{"name":"first","inputSchema":{"json":{"type":"object"}}}},
            {"cachePoint":{"type":"default"}},
            {"toolSpec":{"name":"second","inputSchema":{"json":{"type":"object"}}}},
            {"systemTool":{"name":"tool_search"}}
        ]}});
        let view = chat_view("bedrock", request);
        assert_eq!(view.tool_count, 3);
        assert!(!view.text_complete);
    }
}

/// L17-05: Plain-text OpenAI Responses requests with `model` present report `text_complete = true`,
/// while unmodeled `input[]` item types (`item_reference`, `custom_tool_call_output`,
/// `shell_call_output`, `computer_call_output`, `mcp_approval_response`) force `text_complete = false`.
#[test]
fn responses_projection_marks_plain_text_complete_and_unmodeled_input_items_incomplete() {
    assert!(
        chat_view("responses", json!({"model": "gpt-4o", "input": "hello"})).text_complete,
        "plain string input with model must be text_complete"
    );
    assert!(
        chat_view(
            "responses",
            json!({"model": "gpt-4o", "input": [{"role": "user", "content": "hello"}]})
        )
        .text_complete,
        "plain role message with model must be text_complete"
    );

    for unmodeled_item in [
        json!({"type": "item_reference", "id": "msg_123"}),
        json!({"type": "custom_tool_call_output", "call_id": "c1", "output": "secret"}),
        json!({"type": "local_shell_call_output", "call_id": "c1", "output": "secret"}),
        json!({"type": "shell_call_output", "call_id": "c1", "output": "secret"}),
        json!({"type": "computer_call_output", "call_id": "c1", "output": "secret"}),
        json!({"type": "mcp_approval_response", "approval_request_id": "a1", "approve": true}),
    ] {
        assert!(
            !chat_view(
                "responses",
                json!({"model": "gpt-4o", "input": [unmodeled_item]})
            )
            .text_complete,
            "unmodeled Responses input item must mark text_complete = false"
        );
    }
}
