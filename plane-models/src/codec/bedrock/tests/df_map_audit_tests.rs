//! Bedrock response field and service tier mapping.

use super::super::proto_codec::protocol_for;
use serde_json::json;

fn answer() -> serde_json::Value {
    json!({"output": {"message": {"role": "assistant", "content": [{"text": "hi"}]}},
           "stopReason": "end_turn",
           "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2},
           "metrics": {"latencyMs": 1}})
}

fn read(body: &serde_json::Value) -> crate::codec::ir::IrResponse {
    protocol_for("bedrock")
        .unwrap()
        .reader()
        .read_response(crate::codec::test_host::HOST, body)
        .expect("reads")
}

#[test]
fn the_serving_tier_is_read() {
    let mut body = answer();
    body["serviceTier"] = json!({"type": "flex"});
    assert_eq!(
        read(&body).usage.detail.service_tier.as_deref(),
        Some("flex")
    );
}

#[test]
fn guardrail_content_filters_read_as_safety_verdicts() {
    let mut body = answer();
    body["trace"] = json!({"guardrail": {
        "inputAssessment": {"g1": {"contentPolicy": {"filters": [
            {"type": "VIOLENCE", "confidence": "HIGH", "action": "BLOCKED", "detected": true},
            {"type": "HATE", "confidence": "NONE", "action": "NONE", "detected": false}]}}}}});
    let safety = read(&body).safety;
    assert_eq!(safety.len(), 1, "{safety:?}");
    assert_eq!(safety[0].category, "VIOLENCE");
    assert!(safety[0].blocked && safety[0].flagged);
}

#[test]
fn responses_default_tier_reaches_a_bedrock_answer() {
    let source = json!({
      "id": "resp_xd",
      "object": "response",
      "created_at": 1700000000,
      "status": "completed",
      "error": null,
      "incomplete_details": null,
      "instructions": null,
      "model": "xd-responses",
      "tools": [],
      "tool_choice": "auto",
      "parallel_tool_calls": true,
      "metadata": {},
      "temperature": 1,
      "top_p": 1,
      "output": [
        {
          "type": "message",
          "id": "msg_xd",
          "status": "completed",
          "role": "assistant",
          "content": [
            {
              "type": "output_text",
              "text": "Teal.",
              "annotations": [],
              "logprobs": []
            }
          ]
        }
      ],
      "usage": {
        "input_tokens": 11,
        "input_tokens_details": {
          "cache_write_tokens": 0,
          "cached_tokens": 0
        },
        "output_tokens": 7,
        "output_tokens_details": {
          "reasoning_tokens": 0
        },
        "total_tokens": 18
      },
      "service_tier": "default"
    });
    let ir = protocol_for("responses")
        .unwrap()
        .reader()
        .read_response(crate::codec::test_host::HOST, &source)
        .expect("Responses answer");
    assert_eq!(ir.usage.detail.service_tier.as_deref(), Some("standard"));
    let out = protocol_for("bedrock")
        .unwrap()
        .writer()
        .write_response(crate::codec::test_host::HOST, &ir);
    assert_eq!(out["serviceTier"]["type"], "default");
}

#[test]
fn gemini_safety_ratings_preserve_bedrock_verdicts_in_the_target_enum() {
    let mut source = answer();
    source["trace"] = json!({"guardrail":{"inputAssessment":{"g":{"contentPolicy":{"filters":[
        {"type":"HATE","confidence":"HIGH","detected":true,"action":"BLOCKED"},
        {"type":"MISCONDUCT","confidence":"LOW","detected":true,"action":"NONE"},
        {"type":"VIOLENCE","confidence":"HIGH","detected":true,"action":"BLOCKED"}
    ]}}}}});
    let out = protocol_for("gemini")
        .unwrap()
        .writer()
        .write_response(crate::codec::test_host::HOST, &read(&source));
    assert_eq!(
        out["candidates"][0]["safetyRatings"],
        json!([
            {"category":"HARM_CATEGORY_HATE_SPEECH","blocked":true,"probability":"HARM_PROBABILITY_UNSPECIFIED"},
            {"category":"HARM_CATEGORY_UNSPECIFIED","blocked":true,"probability":"HARM_PROBABILITY_UNSPECIFIED"}
        ])
    );
}
