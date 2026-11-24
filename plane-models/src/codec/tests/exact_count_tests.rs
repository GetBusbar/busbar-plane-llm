use super::*;
use crate::common::tree::{self, JsonValueTrait};
use crate::exchange::reply::Units;
use crate::plane::usage_rows as counts;

const TABLE: &[UsageCount] = &[
    (CountSlot::Input, CountRead::Zero(&["input"])),
    (CountSlot::Output, CountRead::Zero(&["output"])),
    (CountSlot::CacheRead, CountRead::Opt(&["cache"])),
    (CountSlot::Input, CountRead::Less(&["cache"])),
];

#[test]
fn exact_raw_decimal_reaches_the_live_abi_without_an_integer_projection() {
    for raw in [
        "27.5",
        "27.1",
        "27.0",
        "1e3",
        "0",
        "0.000001",
        "9223372036854.775807",
    ] {
        let body = format!(r#"{{"input":{raw},"output":0}}"#);
        let parsed = tree::read_exact_str(&body);
        let ir = read_usage("test", Some(&tree::shared(&parsed)), TABLE).unwrap();
        let usage = ir.to_token_usage();
        assert!(usage.refused_counts.is_empty());
        let emitted = counts(&Units::of(Some(&usage), Default::default()));
        let input = emitted.iter().find(|unit| unit.class == "input").unwrap();
        assert_eq!(input.count().unwrap(), Count::parse(raw).unwrap(), "{raw}");
        assert_eq!(
            ir.wire_count("input", ir.input_tokens).to_string(),
            Count::parse(raw).unwrap().to_decimal_string()
        );
    }
}

#[test]
fn invalid_scale_and_store_overflow_are_explicit_refusals_without_a_floor() {
    for raw in ["0.0000001", "9223372036854.775808", "9223372036855", "-1"] {
        let parsed = tree::read_exact_str(&format!(r#"{{"input":{raw},"output":27.1}}"#));
        let usage = read_usage("test", Some(&tree::shared(&parsed)), TABLE)
            .unwrap()
            .to_token_usage();
        assert!(!usage.refused_counts.is_empty(), "{raw}");
        assert!(!usage.exact_counts.as_ref().unwrap().contains_key("input"));
        let units = Units::of(Some(&usage), Default::default());
        assert!(!units.refused_counts.is_empty());
        assert!(!units.floor);
        let emitted = counts(&units);
        assert!(emitted.iter().all(|unit| unit.class != "input"));
        assert_eq!(
            emitted
                .iter()
                .find(|unit| unit.class == "output")
                .unwrap()
                .count()
                .unwrap(),
            Count::parse("27.1").unwrap()
        );
    }
}

#[test]
fn fractional_cache_normalization_and_total_reconciliation_stay_exact() {
    let parsed = tree::read_exact_str(r#"{"input":27.5,"output":27.1,"cache":0.5,"total":55.1}"#);
    let mut ir = read_usage("test", Some(&tree::shared(&parsed)), TABLE).unwrap();
    assert!(stated_total_note(
        "test",
        "test.usage",
        parsed.get("total").map(tree::shared).as_ref(),
        &mut ir
    )
    .is_none());
    let exact = ir.to_token_usage().exact_counts.unwrap();
    assert_eq!(exact["input"], Count::parse("27").unwrap());
    assert_eq!(exact["cache_read"], Count::parse("0.5").unwrap());
    assert_eq!(exact["unitemized_tokens"], Count::parse("0.5").unwrap());
    assert_eq!(
        ir.wire_total(&["input", "output", "cache_read"], 0)
            .to_string(),
        "54.6"
    );
}

#[test]
fn responses_reports_the_measured_remainder_while_itemized_dialects_preserve_their_totals() {
    let raw = tree::read_exact_str(r#"{"input":27.5,"output":27.1,"cache":0.5,"total":55.1}"#);
    let mut usage = read_usage("test", Some(&tree::shared(&raw)), TABLE).unwrap();
    usage.detail.usage_identity_note = stated_total_note(
        "test",
        "test.usage",
        raw.get("total").map(tree::shared).as_ref(),
        &mut usage,
    );
    let ir = crate::codec::ir::IrResponse {
        id: Some("count-test".into()),
        model: Some("count-model".into()),
        usage,
        ..Default::default()
    };
    for (protocol, total, expected) in [
        ("openai", "/usage/total_tokens", "54.6"),
        ("responses", "/usage/total_tokens", "55.1"),
        ("gemini", "/usageMetadata/totalTokenCount", "54.6"),
        ("bedrock", "/usage/totalTokens", "54.6"),
    ] {
        let codec = crate::codec::proto_codec::protocol_for(protocol).unwrap();
        let wire = codec
            .writer()
            .write_response(crate::codec::test_host::HOST, &ir);
        let bytes = tree::shared_bytes(&wire);
        assert_eq!(
            Count::read_at(&bytes, total).unwrap(),
            Some(Count::parse(expected).unwrap()),
            "{protocol}: {wire}"
        );
    }
}

#[test]
fn an_unreadable_hosted_tool_counter_keeps_independent_chat_prompt_and_total() {
    let source = crate::codec::proto_codec::protocol_for("anthropic").unwrap();
    let raw = tree::read_exact_str(
        r#"{"type":"message","id":"a","model":"m","role":"assistant","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":3,"server_tool_use":{"code_execution_requests":"unknown"}}}"#,
    );
    let ir = source
        .reader()
        .read_response(crate::codec::test_host::HOST, &tree::shared(&raw))
        .unwrap();
    assert!(!ir.usage.detail.refused_counts.is_empty());
    let chat = crate::codec::proto_codec::protocol_for("openai").unwrap();
    let wire = chat
        .writer()
        .write_response(crate::codec::test_host::HOST, &ir);
    let bytes = tree::shared_bytes(&wire);
    assert_eq!(
        Count::read_at(&bytes, "/usage/prompt_tokens").unwrap(),
        Some(Count::from_integer(8).unwrap())
    );
    assert_eq!(
        Count::read_at(&bytes, "/usage/total_tokens").unwrap(),
        Some(Count::from_integer(10).unwrap())
    );
}

#[test]
fn every_chat_writer_emits_exact_decimal_totals() {
    let raw = tree::read_exact_str(r#"{"input":27.5,"output":27.1}"#);
    let ir = crate::codec::ir::IrResponse {
        id: Some("count-test".to_owned()),
        model: Some("count-model".to_owned()),
        usage: read_usage("test", Some(&tree::shared(&raw)), TABLE).unwrap(),
        ..Default::default()
    };
    for (protocol, input, output) in [
        ("anthropic", "/usage/input_tokens", "/usage/output_tokens"),
        ("openai", "/usage/prompt_tokens", "/usage/completion_tokens"),
        ("responses", "/usage/input_tokens", "/usage/output_tokens"),
        (
            "gemini",
            "/usageMetadata/promptTokenCount",
            "/usageMetadata/candidatesTokenCount",
        ),
        (
            "cohere",
            "/usage/tokens/input_tokens",
            "/usage/tokens/output_tokens",
        ),
        ("bedrock", "/usage/inputTokens", "/usage/outputTokens"),
    ] {
        let codec = crate::codec::proto_codec::protocol_for(protocol).unwrap();
        let wire = codec
            .writer()
            .write_response(crate::codec::test_host::HOST, &ir);
        let bytes = tree::shared_bytes(&wire);
        assert_eq!(
            Count::read_at(&bytes, input).unwrap(),
            Some(Count::parse("27.5").unwrap()),
            "{protocol}: {wire}"
        );
        assert_eq!(
            Count::read_at(&bytes, output).unwrap(),
            Some(Count::parse("27.1").unwrap()),
            "{protocol}: {wire}"
        );
    }
}

#[test]
fn leaf_counts_preserve_fractions_and_refusals_through_live_units() {
    for class in ["input", "search_units"] {
        for raw in ["27.5", "27.1", "27.0", "1e3", "0"] {
            let body = tree::read_exact_str(&format!(r#"{{"count":{raw}}}"#));
            let usage =
                token_usage("test", Some(&tree::shared(&body)), &[("count", class)]).unwrap();
            let units = counts(&Units::of(Some(&usage), Default::default()));
            assert_eq!(units.len(), 1);
            assert_eq!(units[0].count().unwrap(), Count::parse(raw).unwrap());
        }
        let body = tree::read_exact_str(r#"{"count":0.0000001}"#);
        let usage = token_usage("test", Some(&tree::shared(&body)), &[("count", class)]).unwrap();
        assert!(!usage.refused_counts.is_empty());
        assert!(counts(&Units::of(Some(&usage), Default::default())).is_empty());
    }
}
