// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Read native streamGenerateContent JSON-array elements alongside the bytes sent to the caller.
use super::root_usage::RootUsage;
use crate::codec::ir::IrUsage;
use crate::codec::registry::{observe_native_stream_usage, StreamFailure, StreamUsage};
use serde_json::Value;
use std::collections::BTreeMap;

enum Position {
    Open,
    First,
    Next,
    Element(Box<RootUsage>),
    Delimiter,
    Closed,
    Invalid,
}

pub(super) struct GeminiArray {
    cap: usize,
    position: Position,
    usage: StreamUsage,
    // Only the whole metadata object or one of Gemini's three modality lists can occur.
    refusals: BTreeMap<String, &'static str>,
    unresolved: Option<IrUsage>,
    /// Distinct refusal diagnostics seen in this callback, including a counter corrected
    /// by a later element in the same callback.
    observed_refusals: Vec<String>,
}

impl GeminiArray {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            cap,
            position: Position::Open,
            usage: StreamUsage::default(),
            refusals: BTreeMap::new(),
            unresolved: None,
            observed_refusals: Vec::new(),
        }
    }

    pub(super) fn feed(&mut self, mut bytes: &[u8]) {
        self.observed_refusals.clear();
        while let Some((&byte, rest)) = bytes.split_first() {
            if let Position::Element(scan) = &mut self.position {
                let consumed = scan.feed_element(bytes);
                bytes = &bytes[consumed..];
                if scan.stopped() {
                    self.position = Position::Invalid;
                    return;
                }
                if let Some(frame) = scan.take_element() {
                    // Use the same cumulative counters, corrections, refusals and terminal
                    // rules as a native Gemini SSE frame. Only first-candidate finishReason,
                    // prompt feedback, errors and billing members survive the projection.
                    let refused = scan.take_refusals();
                    self.observe(&frame, refused);
                    self.position = Position::Delimiter;
                }
                continue;
            }
            if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
                bytes = rest;
                continue;
            }
            self.position = match (&self.position, byte) {
                (Position::Open, b'[') => Position::First,
                (Position::First | Position::Next, b'{') => {
                    let mut frame = RootUsage::gemini_frame(self.cap);
                    frame.feed(b"{");
                    Position::Element(Box::new(frame))
                }
                (Position::First | Position::Delimiter, b']') => Position::Closed,
                (Position::Delimiter, b',') => Position::Next,
                _ => {
                    self.position = Position::Invalid;
                    return;
                }
            };
            bytes = rest;
        }
    }

    fn observe(&mut self, frame: &Value, refused: BTreeMap<String, &'static str>) {
        if refused.contains_key("usageMetadata") {
            self.refusals.clear();
        }
        for (field, reason) in refused {
            self.usage.discard_array_field(&field);
            self.refusals.insert(field, reason);
        }
        let _ = observe_native_stream_usage(frame, &mut self.usage);
        if let Some(report) = frame.get("usageMetadata").and_then(Value::as_object) {
            for field in report.keys().filter(|f| self.usage.retains_array_field(f)) {
                self.refusals.remove("usageMetadata");
                self.refusals.remove(field);
            }
        }
        self.unresolved = (!self.refusals.is_empty()).then(|| {
            let mut u = self.usage.latest().cloned().unwrap_or_default();
            u.detail.exact_counts.get_or_insert_with(BTreeMap::new);
            for (field, reason) in &self.refusals {
                u.detail.refused_counts.push(format!("{field}: {reason}"));
            }
            u
        });
        if let Some(current) = self.unresolved.as_ref().or_else(|| self.usage.latest()) {
            for reason in &current.detail.refused_counts {
                if self.observed_refusals.len() == 64 {
                    break;
                }
                if !self.observed_refusals.contains(reason) {
                    self.observed_refusals.push(reason.clone());
                }
            }
        }
    }

    pub(super) fn take_observed_refusals(&mut self) -> Vec<String> {
        std::mem::take(&mut self.observed_refusals)
    }

    pub(super) fn usage(&self) -> Option<&IrUsage> {
        self.unresolved.as_ref().or_else(|| self.usage.latest())
    }

    pub(super) fn failed_generation(&self) -> bool {
        self.usage.failure() == Some(StreamFailure::Generation)
    }

    pub(super) fn refunds(&self) -> bool {
        self.usage.failure() == Some(StreamFailure::Provider)
    }

    /// The far end's answer reached its own terminal (designer 1A, l6): Gemini's (a first-candidate
    /// `finishReason` or a prompt block, as on its SSE stream), or the array's closing `]`.
    pub(super) fn ended(&self) -> bool {
        self.usage.ended() || matches!(self.position, Position::Closed)
    }

    /// A cut or missing array close retains the last complete frame's work. A native
    /// terminal signal keeps its disposition even when the connection ends before ']'.
    pub(super) fn fault(&self, cut: bool) -> Option<&'static str> {
        if self.usage.failure().is_some() {
            Some("stream-terminal-error")
        } else if cut || !matches!(self.position, Position::Closed) {
            Some("mid-stream")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_content_does_not_hide_a_report_or_a_first_candidate_failure() {
        let body = format!(
            r#"[{{"candidates":[{{"content":{{"parts":[{{"text":"{}"}}]}},"finishReason":"MALFORMED_FUNCTION_CALL"}}],"usageMetadata":{{"promptTokenCount":10,"candidatesTokenCount":3}}}},{{"usageMetadata":{{"candidatesTokenCount":2}}}}]"#,
            "é ] , {".repeat(2000)
        );
        let mut array = GeminiArray::new(128);
        for byte in body.as_bytes().chunks(1) {
            array.feed(byte);
        }
        let usage = array.usage().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 2));
        assert!(array.failed_generation());
        assert_eq!(array.fault(false), Some("stream-terminal-error"));
    }

    #[test]
    fn only_complete_original_elements_and_the_first_candidate_supply_evidence() {
        let mut array = GeminiArray::new(1024);
        array.feed(br#"[{"nested":{"usageMetadata":{"promptTokenCount":999}},"candidates":[{},{"finishReason":"MALFORMED_FUNCTION_CALL"}]},{"usageMetadata":{"promptTokenCount":4}},{"usageMetadata":{"promptTokenCount":8}"#);
        assert_eq!(array.usage().unwrap().input_tokens, 4);
        assert!(!array.failed_generation());
        assert_eq!(array.fault(false), Some("mid-stream"));
        assert_eq!(array.fault(true), Some("mid-stream"));
        array.feed(b"}]");
        assert_eq!(array.usage().unwrap().input_tokens, 8);
        assert_eq!(array.fault(false), None);
    }

    #[test]
    fn malformed_array_cannot_mint_usage() {
        for bytes in [
            br#"[{},,{"usageMetadata":{"promptTokenCount":3}}]"#.as_slice(),
            br#"[{},]"#,
            br#"[{"payload":1e+},{"usageMetadata":{"promptTokenCount":3}}]"#,
        ] {
            let mut array = GeminiArray::new(1024);
            array.feed(bytes);
            assert!(array.usage().is_none());
            assert_eq!(array.fault(false), Some("mid-stream"));
        }
    }

    #[test]
    fn duplicate_count_or_report_withdraws_stale_work_until_corrected() {
        for duplicate in [
            br#",{"usageMetadata":{"promptTokenCount":1,"promptTokenCount":2}}"#.as_slice(),
            br#",{"usageMetadata":{},"usageMetadata":{"promptTokenCount":3}}"#,
        ] {
            let mut array = GeminiArray::new(24);
            array.feed(br#"[{"usageMetadata":{"promptTokenCount":11}}"#);
            array.feed(duplicate);
            let refused = array.usage().unwrap();
            assert!(!refused.has_exact_count("input"));
            assert!(refused
                .detail
                .refused_counts
                .iter()
                .any(|reason| reason.contains("duplicate")));
            array.feed(br#",{"usageMetadata":{"promptTokenCount":7}}]"#);
            let corrected = array.usage().unwrap();
            assert_eq!(corrected.input_tokens, 7);
            assert!(corrected.detail.refused_counts.is_empty());
            assert_eq!(array.fault(false), None);
        }
    }

    #[test]
    fn fully_escaped_gemini_counters_share_literal_identity_for_billing_and_refusal() {
        use std::fmt::Write as _;

        fn escaped(name: &str) -> String {
            let mut result = String::new();
            for unit in name.encode_utf16() {
                write!(&mut result, "\\u{unit:04x}").unwrap();
            }
            result
        }

        // The class a duplicate of the counter refuses, and the input and tool-use counts before and
        // after the correction: the cached slice is taken out of input; the tool-use term is its own
        // class and never moves input (UNITS-COUNT-DRIFT C1).
        for (field, class, (initial_input, initial_tool), (corrected_input, corrected_tool)) in [
            (
                "cachedContentTokenCount",
                "input",
                (16, None::<u64>),
                (17, None),
            ),
            (
                "toolUsePromptTokenCount",
                crate::codec::ir::open_class::TOOL_USE_PROMPT_TOKENS_CLASS,
                (20, Some(4)),
                (20, Some(3)),
            ),
        ] {
            let spelling = escaped(field);
            let initial = format!(
                r#"[{{"usageMetadata":{{"promptTokenCount":20,"{spelling}":4,"{}":2,"{}":[{{"modality":"AUDIO","tokenCount":1}}]}}}}"#,
                escaped("candidatesTokenCount"),
                escaped("candidatesTokensDetails")
            );
            let mut array = GeminiArray::new(64);
            for byte in initial.as_bytes().chunks(1) {
                array.feed(byte);
            }
            let usage = array.usage().unwrap();
            assert_eq!(
                (usage.input_tokens, usage.output_tokens),
                (initial_input, 2)
            );
            assert_eq!(usage.detail.tool_use_prompt_tokens, initial_tool);

            assert_eq!(usage.detail.output_audio_tokens, Some(1));

            let duplicate = format!(r#",{{"usageMetadata":{{"{field}":7,"{spelling}":1}}}}"#);
            array.feed(duplicate.as_bytes());
            let usage = array.usage().unwrap();
            assert!(!usage.has_exact_count(class), "{field}: {class} is refused");
            assert!(usage
                .detail
                .refused_counts
                .iter()
                .any(|reason| reason.contains(field) && reason.contains("duplicate")));

            let correction = format!(r#",{{"usageMetadata":{{"{spelling}":3}}}}]"#);
            array.feed(correction.as_bytes());
            let usage = array.usage().unwrap();
            assert_eq!(
                (usage.input_tokens, usage.output_tokens),
                (corrected_input, 2)
            );
            assert_eq!(usage.detail.tool_use_prompt_tokens, corrected_tool);
            assert!(usage.detail.refused_counts.is_empty());
            assert_eq!(array.fault(false), None);
        }
    }

    #[test]
    fn skipped_numbers_never_consume_the_metering_budget_and_oversized_counts_recover() {
        let mut array = GeminiArray::new(24);
        let huge = "9".repeat(500);
        let first = format!(
            r#"[{{"payload":-1.23e+{huge},"usageMetadata":{{"unknown":{huge},"promptTokenCount":9,"candidatesTokenCount":3}}}}"#
        );
        for byte in first.as_bytes().chunks(1) {
            array.feed(byte);
        }
        let initial = array.usage().unwrap();
        assert_eq!((initial.input_tokens, initial.output_tokens), (9, 3));

        let correction = format!(r#",{{"usageMetadata":{{"promptTokenCount":{huge}}}}}"#);
        array.feed(correction.as_bytes());
        let refused = array.usage().unwrap();
        assert!(!refused.has_exact_count("input"));
        assert!(refused
            .detail
            .refused_counts
            .iter()
            .any(|r| r.contains("promptTokenCount") && r.contains("limit")));
        assert_eq!(refused.output_tokens, 3);
        array.feed(br#",{"usageMetadata":{"promptTokenCount":4}}"#);
        let corrected = array.usage().unwrap();
        assert!(corrected.detail.refused_counts.is_empty());
        assert_eq!(corrected.input_tokens, 4);
        array.feed(br#",{"error":{"code":500}}]"#);
        assert!(array.refunds());
    }
    #[test]
    fn oversized_modality_list_withdraws_its_evidence_and_keeps_independent_tokens() {
        let mut array = GeminiArray::new(72);
        array.feed(br#"[{"usageMetadata":{"promptTokenCount":9,"promptTokensDetails":[{"modality":"AUDIO","tokenCount":3}]}}"#);
        assert_eq!(array.usage().unwrap().detail.input_audio_tokens, Some(3));
        let oversized = format!(
            r#",{{"usageMetadata":{{"promptTokensDetails":[{{"extension":"{}","modality":"AUDIO","tokenCount":5}}]}}}}"#,
            "x".repeat(100)
        );
        array.feed(oversized.as_bytes());
        let refused = array.usage().unwrap();
        assert_eq!(refused.input_tokens, 9);
        assert_eq!(refused.detail.input_audio_tokens, None);
        assert!(refused
            .detail
            .refused_counts
            .iter()
            .any(|r| r.contains("promptTokensDetails") && r.contains("limit")));
        array.feed(
            br#",{"usageMetadata":{"promptTokensDetails":[{"modality":"AUDIO","tokenCount":2}]}}]"#,
        );
        let corrected = array.usage().unwrap();
        assert_eq!(corrected.detail.input_audio_tokens, Some(2));
        assert!(corrected.detail.refused_counts.is_empty());
    }
}
