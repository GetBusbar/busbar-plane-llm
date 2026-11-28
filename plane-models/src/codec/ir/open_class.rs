// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The open classes: every count a far end reports beside its four token totals, by the meter class
//! it is ledgered under (every reported unit is a ledger line, priced by the ratecard; an unledgered
//! reported unit is a defect, not a residual).

use crate::codec::ir::rerank::SEARCH_UNITS_CLASS;

/// The input token class: the prompt tokens a far end counts outside any cache.
pub const INPUT_CLASS: &str = "input";
/// The output token class: the tokens a far end generated.
pub const OUTPUT_CLASS: &str = "output";
/// The cache-read token class: the prompt tokens a far end served from its cache.
pub const CACHE_READ_CLASS: &str = "cache_read";
/// The cache-write token class: the prompt tokens a far end wrote to its cache.
pub const CACHE_WRITE_CLASS: &str = "cache_write";

/// The four token classes every dialect reports, in the order the ledger knows them. Which classes
/// are tokens is this plane's own knowledge (core holds no token list); it states them to core as the
/// `tokens` unit sum.
pub const TOKEN_CLASSES: [&str; 4] = [
    INPUT_CLASS,
    OUTPUT_CLASS,
    CACHE_READ_CLASS,
    CACHE_WRITE_CLASS,
];

/// Cohere chat `usage.billed_units.classifications`: the classification units Cohere bills, a
/// count that is not a token. 1.5.5 never read it, so it is declared price-optional
/// ([`PRICE_OPTIONAL_CLASSES`], PM ruling C3-COHERE-CLASSIFICATIONS): counted and recorded, unpriced
/// (costs nothing) until an operator rates it.
pub const CLASSIFICATIONS_CLASS: &str = "classifications";

/// Anthropic `usage.server_tool_use.web_fetch_requests`: the server-side URL fetches a turn made.
pub const WEB_FETCH_REQUESTS_CLASS: &str = "web_fetch_requests";

/// Anthropic server-side execution requests, exactly as reported; not execution duration.
pub const CODE_EXECUTION_REQUESTS_CLASS: &str = "code_execution_requests";

/// Responses tool quantities, published under these class names by the plugin declaration.
pub const RESPONSES_TOOL_CLASSES: [&str; 15] = [
    "image_tool_uncached_text_input_tokens",
    "image_tool_cached_text_input_tokens",
    "image_tool_text_input_cache_unknown_tokens",
    "image_tool_uncached_image_input_tokens",
    "image_tool_cached_image_input_tokens",
    "image_tool_image_input_cache_unknown_tokens",
    "image_tool_uncached_input_tokens",
    "image_tool_cached_input_tokens",
    "image_tool_input_cache_unknown_tokens",
    "image_tool_text_output_tokens",
    "image_tool_image_output_tokens",
    "image_tool_output_tokens",
    "image_generation_completed_calls",
    "code_interpreter_completed_calls",
    "hosted_shell_completed_calls",
];

/// The tokens a provider's stated total counts above the itemized buckets this dialect reads (OpenAI
/// and Responses `total_tokens`, Gemini `totalTokenCount`, Bedrock `totalTokens`): `reported_total -
/// summed_total` when positive.
pub const UNITEMIZED_TOKENS_CLASS: &str = "unitemized_tokens";

/// The images a per-image provider returned (dall-e, Imagen, Titan, SDXL: one per `data` entry),
/// when the answer carries no token usage.
pub const IMAGES_CLASS: &str = "images";

/// The audio duration a transcription far end reported (whisper `usage.seconds`), in whole
/// milliseconds: the exact decimal (`busbar_plugin_sdk::count::Count`, microsecond scale) floored to the
/// millisecond, integer only.
pub const AUDIO_MS_CLASS: &str = "audio_ms";

/// The characters of a speech request's `input` (tts-1/-hd meter by input characters, not bytes; the
/// v1.5.5 `SpeechReq` meter, `Billing::Characters`), stated when the far end's answer counts nothing
/// itself.
pub const CHARACTERS_CLASS: &str = "characters";

/// Bedrock guardrail `invocationMetrics.usage.automatedReasoningPolicies`.
pub(crate) const GUARDRAIL_AUTOMATED_REASONING_POLICIES_CLASS: &str =
    "guardrail_automated_reasoning_policies";
/// Bedrock guardrail `invocationMetrics.usage.automatedReasoningPolicyUnits`.
pub(crate) const GUARDRAIL_AUTOMATED_REASONING_POLICY_UNITS_CLASS: &str =
    "guardrail_automated_reasoning_policy_units";
/// Bedrock guardrail `invocationMetrics.usage.contentPolicyImageUnits`.
pub(crate) const GUARDRAIL_CONTENT_POLICY_IMAGE_UNITS_CLASS: &str =
    "guardrail_content_policy_image_units";
/// Bedrock guardrail `invocationMetrics.usage.contentPolicyUnits`.
pub(crate) const GUARDRAIL_CONTENT_POLICY_UNITS_CLASS: &str = "guardrail_content_policy_units";
/// Bedrock guardrail `invocationMetrics.usage.contextualGroundingPolicyUnits`.
pub(crate) const GUARDRAIL_CONTEXTUAL_GROUNDING_POLICY_UNITS_CLASS: &str =
    "guardrail_contextual_grounding_policy_units";
/// Bedrock guardrail `invocationMetrics.usage.sensitiveInformationPolicyFreeUnits` (AWS prices
/// these at nothing; they are still reported units, so the operator's card says what they cost).
pub(crate) const GUARDRAIL_SENSITIVE_INFORMATION_POLICY_FREE_UNITS_CLASS: &str =
    "guardrail_sensitive_information_policy_free_units";
/// Bedrock guardrail `invocationMetrics.usage.sensitiveInformationPolicyUnits`.
pub(crate) const GUARDRAIL_SENSITIVE_INFORMATION_POLICY_UNITS_CLASS: &str =
    "guardrail_sensitive_information_policy_units";
/// Bedrock guardrail `invocationMetrics.usage.topicPolicyUnits`.
pub const GUARDRAIL_TOPIC_POLICY_UNITS_CLASS: &str = "guardrail_topic_policy_units";
/// Bedrock guardrail `invocationMetrics.usage.wordPolicyUnits`.
pub(crate) const GUARDRAIL_WORD_POLICY_UNITS_CLASS: &str = "guardrail_word_policy_units";

/// Gemini `usageMetadata.toolUsePromptTokenCount`: the server-side tool-use prompt tokens, an additive
/// term BESIDE `promptTokenCount` (never inside `input`, as 1.5.5 counted it). Its own class, outside
/// the `tokens` sum and declared price-optional ([`PRICE_OPTIONAL_CLASSES`]): metered and recorded,
/// unpriced by default, charged only at a rate the operator writes for it by name
/// (UNITS-COUNT-DRIFT C1).
pub const TOOL_USE_PROMPT_TOKENS_CLASS: &str = "tool_use_prompt_tokens";

/// The declared classes a present rate card may leave unpriced (LD_PRICE_OPTIONAL): each then costs
/// nothing. Every other class is price-required. Both are counts 1.5.5 never billed
/// (UNITS-COUNT-DRIFT C1 and C3).
pub const PRICE_OPTIONAL_CLASSES: [&str; 2] = [CLASSIFICATIONS_CLASS, TOOL_USE_PROMPT_TOKENS_CLASS];

/// Disjoint Responses cache writes, priced by their own operator-supplied rates.
pub const CACHE_WRITE_30M_CLASS: &str = "cache_write_30m";
/// Disjoint Responses twelve-hour cache writes.
pub const CACHE_WRITE_12H_CLASS: &str = "cache_write_12h";

/// The family a count-shaped open class rolls up into.
const COUNT: &str = "count";

/// The family a token-shaped open class rolls up into: a token partition this plane counts beside its
/// four token classes (the value core stated as `TOKEN_FAMILY` before 1.6).
const TOKEN_FAMILY: &str = "token";

/// Every open class this plane declares, `(class, family)`, in the tail's order after the four token
/// classes.
pub const OPEN_CLASSES: &[(&str, &str)] = &[
    (SEARCH_UNITS_CLASS, "units"),
    (CLASSIFICATIONS_CLASS, COUNT),
    (WEB_FETCH_REQUESTS_CLASS, COUNT),
    (UNITEMIZED_TOKENS_CLASS, COUNT),
    (IMAGES_CLASS, COUNT),
    (AUDIO_MS_CLASS, "duration"),
    (GUARDRAIL_AUTOMATED_REASONING_POLICIES_CLASS, COUNT),
    (GUARDRAIL_AUTOMATED_REASONING_POLICY_UNITS_CLASS, COUNT),
    (GUARDRAIL_CONTENT_POLICY_IMAGE_UNITS_CLASS, COUNT),
    (GUARDRAIL_CONTENT_POLICY_UNITS_CLASS, COUNT),
    (GUARDRAIL_CONTEXTUAL_GROUNDING_POLICY_UNITS_CLASS, COUNT),
    (
        GUARDRAIL_SENSITIVE_INFORMATION_POLICY_FREE_UNITS_CLASS,
        COUNT,
    ),
    (GUARDRAIL_SENSITIVE_INFORMATION_POLICY_UNITS_CLASS, COUNT),
    (GUARDRAIL_TOPIC_POLICY_UNITS_CLASS, COUNT),
    (GUARDRAIL_WORD_POLICY_UNITS_CLASS, COUNT),
    (CACHE_WRITE_30M_CLASS, TOKEN_FAMILY),
    (CACHE_WRITE_12H_CLASS, TOKEN_FAMILY),
    (CODE_EXECUTION_REQUESTS_CLASS, COUNT),
    (RESPONSES_TOOL_CLASSES[0], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[1], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[2], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[3], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[4], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[5], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[6], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[7], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[8], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[9], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[10], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[11], TOKEN_FAMILY),
    (RESPONSES_TOOL_CLASSES[12], COUNT),
    (RESPONSES_TOOL_CLASSES[13], COUNT),
    (RESPONSES_TOOL_CLASSES[14], COUNT),
    (CHARACTERS_CLASS, COUNT),
    (TOOL_USE_PROMPT_TOKENS_CLASS, COUNT),
];

/// The number of [`OPEN_CLASSES`], for the const tables that state them one by one.
pub const OPEN_CLASS_COUNT: usize = 35;
const _: () = assert!(OPEN_CLASSES.len() == OPEN_CLASS_COUNT);

/// Bedrock's guardrail usage counts (`GuardrailUsage`), each with the open class it is ledgered
/// under.
pub const GUARDRAIL_COUNT_CLASSES: &[(&str, &str)] = &[
    (
        "automatedReasoningPolicies",
        GUARDRAIL_AUTOMATED_REASONING_POLICIES_CLASS,
    ),
    (
        "automatedReasoningPolicyUnits",
        GUARDRAIL_AUTOMATED_REASONING_POLICY_UNITS_CLASS,
    ),
    (
        "contentPolicyImageUnits",
        GUARDRAIL_CONTENT_POLICY_IMAGE_UNITS_CLASS,
    ),
    ("contentPolicyUnits", GUARDRAIL_CONTENT_POLICY_UNITS_CLASS),
    (
        "contextualGroundingPolicyUnits",
        GUARDRAIL_CONTEXTUAL_GROUNDING_POLICY_UNITS_CLASS,
    ),
    (
        "sensitiveInformationPolicyFreeUnits",
        GUARDRAIL_SENSITIVE_INFORMATION_POLICY_FREE_UNITS_CLASS,
    ),
    (
        "sensitiveInformationPolicyUnits",
        GUARDRAIL_SENSITIVE_INFORMATION_POLICY_UNITS_CLASS,
    ),
    ("topicPolicyUnits", GUARDRAIL_TOPIC_POLICY_UNITS_CLASS),
    ("wordPolicyUnits", GUARDRAIL_WORD_POLICY_UNITS_CLASS),
];

/// Add `n` of `class` to a class map, skipping a zero (a zero count is no hit on the class).
pub fn add(map: &mut std::collections::BTreeMap<String, u64>, class: &str, n: u64) {
    if n != 0 {
        let slot = map.entry(class.to_string()).or_insert(0);
        *slot = slot.saturating_add(n);
    }
}

#[cfg(test)]
#[path = "tests/open_class_tests.rs"]
mod tests;
