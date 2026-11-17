// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The statuses this plane's refusals wear where a dialect's vendor answers with another status than the
//! one core chose (IF §12.15: core picks the status, the plane renders it in the caller's dialect; a
//! dialect whose vendor answers an unauthenticated call with 403 or 400 keeps answering so).

use busbar_plugin_abi::fail::refused;

/// Whether `code` is an authentication refusal: no credential, a bad one, or an expired one. Those answer
/// in the dialect's own vendor terms.
#[must_use]
pub fn is_authentication(code: u32) -> bool {
    matches!(
        code,
        refused::R_AUTH_REQUIRED | refused::R_BAD_CREDENTIAL | refused::R_EXPIRED
    )
}

/// The status a refusal of `code` wears in the `envelope` dialect, given the one core chose: Bedrock
/// answers an unauthenticated call 403, Gemini 400. Operator-set spend caps follow each caller's
/// contract: Anthropic and Bedrock 400, OpenAI/Responses/Gemini 429, Cohere 402. Core's generic 402
/// is an application convention (HTTP reserves it), not a universal budget status.
#[must_use]
pub fn status_for(envelope: &str, code: u32, status: u16) -> u16 {
    match envelope {
        "bedrock" if is_authentication(code) => 403,
        "anthropic" | "bedrock" if code == refused::R_BUDGET => 400,
        "openai" | "responses" | "gemini" if code == refused::R_BUDGET => 429,
        "cohere" if code == refused::R_BUDGET => 402,
        "gemini" if is_authentication(code) => 400,
        _ => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_and_budget_follow_the_caller_contract() {
        for code in [
            refused::R_AUTH_REQUIRED,
            refused::R_BAD_CREDENTIAL,
            refused::R_EXPIRED,
        ] {
            assert_eq!(status_for("bedrock", code, 401), 403);
            assert_eq!(status_for("gemini", code, 401), 400);
            assert_eq!(status_for("anthropic", code, 401), 401);
            assert_eq!(status_for("openai", code, 401), 401);
        }
        assert_eq!(status_for("bedrock", refused::R_BUDGET, 402), 400);
        assert_eq!(status_for("openai", refused::R_BUDGET, 402), 429);
        assert_eq!(status_for("bedrock", refused::R_RATE_LIMITED, 429), 429);
    }
}
