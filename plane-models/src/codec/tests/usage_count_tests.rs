// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! Tests for `usage_count.rs`. Lifted out of the implementation file so its line count
//! measures implementation and nothing else; still a direct child module, so the `use
//! super::…` below reaches the private items it always did.

use super::{billed_count, read_count_u64, SPELLING_BUDGET};
use crate::common::tree::{self, json};

#[test]
fn a_float_spelled_integer_is_the_integer() {
    assert_eq!(read_count_u64(&tree::shared(&json!(27.0))), Some(27));
    assert_eq!(
        json!(27.0).as_u64(),
        None,
        "the bare read this module replaces"
    );
}

#[test]
fn a_plain_integer_still_reads_directly() {
    assert_eq!(read_count_u64(&tree::shared(&json!(27))), Some(27));
    assert_eq!(read_count_u64(&tree::shared(&json!(0))), Some(0));
}

#[test]
fn a_fractional_count_is_refused_not_rounded() {
    assert_eq!(read_count_u64(&tree::shared(&json!(27.5))), None);
    assert_eq!(read_count_u64(&tree::shared(&json!(0.5))), None);
}

#[test]
fn negatives_and_non_numbers_are_refused() {
    assert_eq!(read_count_u64(&tree::shared(&json!(-1))), None);
    assert_eq!(read_count_u64(&tree::shared(&json!(-1.0))), None);
    assert_eq!(read_count_u64(&tree::shared(&json!("27"))), None);
    assert_eq!(read_count_u64(&tree::shared(&json!(null))), None);
    assert_eq!(read_count_u64(&tree::shared(&json!({}))), None);
}

#[test]
fn exact_decimal_integer_parsing_has_no_binary_float_precision_ceiling() {
    let raw = tree::read_exact_str("9007199254740992.0");
    assert_eq!(
        read_count_u64(&tree::shared(&raw)),
        Some(9_007_199_254_740_992)
    );
    assert_eq!(read_count_u64(&tree::shared(&json!(1.0e30_f64))), None);

    assert_eq!(
        read_count_u64(&tree::shared(&json!(9_007_199_254_740_993_u64))),
        Some(9_007_199_254_740_993)
    );
}

#[test]
fn infinities_and_nan_are_refused() {
    let inf = serde_json::Number::from_f64(f64::INFINITY);
    assert!(
        inf.is_none(),
        "serde_json refuses non-finite numbers at construction"
    );
    assert_eq!(read_count_u64(&tree::shared(&json!(f64::MAX))), None);
}

/// THE DEFECT, STATED AS THE DIFFERENCE BETWEEN THE TWO SEAMS.
#[test]
fn an_unreadable_count_was_a_silent_zero_and_is_now_a_refusal() {
    let usage = json!({ "output_tokens": "27" });

    let old = usage
        .get("output_tokens")
        .and_then(|v| read_count_u64(&tree::shared(v)))
        .unwrap_or(0);
    assert_eq!(
        old, 0,
        "the defect: a count that would not read billed ZERO"
    );

    let new = billed_count(&tree::shared(&usage), "output_tokens");
    let err = new.expect_err("a count that will not read must refuse, never default");
    assert_eq!(err.field, "output_tokens");
    assert!(err.to_string().contains("output_tokens"), "{err}");
    assert!(
        err.to_string().contains("27"),
        "the refusal quotes what arrived: {err}"
    );
}

#[test]
fn an_absent_count_is_zero_and_stays_zero() {
    let usage = json!({ "prompt_tokens": 27 });
    assert_eq!(
        billed_count(&tree::shared(&usage), "completion_tokens"),
        Ok(0)
    );
    assert_eq!(
        billed_count(&tree::shared(&json!({})), "prompt_tokens"),
        Ok(0)
    );
}

#[test]
fn a_null_count_reads_as_absent_not_as_a_refusal() {
    let usage = json!({ "output_tokens": null });
    assert_eq!(billed_count(&tree::shared(&usage), "output_tokens"), Ok(0));
}

#[test]
fn a_readable_count_is_the_count_however_it_was_spelled() {
    assert_eq!(
        billed_count(&tree::shared(&json!({ "n": 27 })), "n"),
        Ok(27)
    );

    assert_eq!(
        billed_count(&tree::shared(&json!({ "n": 27.0 })), "n"),
        Ok(27)
    );
    assert_eq!(billed_count(&tree::shared(&json!({ "n": 0 })), "n"), Ok(0));
}

#[test]
fn everything_that_is_not_a_count_refuses_rather_than_defaulting() {
    for bad in [
        json!({ "n": "27" }),
        json!({ "n": 27.5 }),
        json!({ "n": -1 }),
        json!({ "n": {} }),
        json!({ "n": [] }),
        json!({ "n": true }),
        json!({ "n": 1.0e30 }),
    ] {
        assert!(
            billed_count(&tree::shared(&bad), "n").is_err(),
            "{bad} must refuse, not bill zero"
        );
    }
}

#[test]
fn a_hostile_spelling_cannot_write_an_essay_into_the_refusal() {
    let long = "x".repeat(10_000);
    let err = billed_count(&tree::shared(&json!({ "n": long })), "n")
        .expect_err("a string is not a count");
    assert!(
        err.spelling.chars().count() <= SPELLING_BUDGET + 1,
        "the quoted spelling is bounded, got {} chars",
        err.spelling.chars().count()
    );
}

/// Every bare `as_u64` read in `text` whose `None` is defaulted: full-line comments dropped, and
/// each run of whitespace read as one space.
fn bare_defaulted_reads(text: &str) -> Vec<&'static str> {
    let code: String = text
        .lines()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with("//") {
                ""
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
    [
        "as_u64() . unwrap_or(0)",
        "as_u64() . unwrap_or_default()",
        "as_u64() .unwrap_or(0)",
        "as_u64() .unwrap_or_default()",
        "as_u64().unwrap_or(0)",
        "as_u64().unwrap_or_default()",
    ]
    .into_iter()
    .filter(|bad| flat.contains(*bad))
    .collect()
}

/// The scan reads a defaulted count however rustfmt breaks the chain.
#[test]
fn the_bare_read_scan_sees_every_line_break() {
    for source in [
        "x.as_u64().unwrap_or(0)",
        "x.as_u64()\n    .unwrap_or(0)",
        "x.as_u64().unwrap_or_default()",
        "x.as_u64()\n    .unwrap_or_default()",
    ] {
        assert_eq!(
            bare_defaulted_reads(source).len(),
            1,
            "the scan must flag {source:?} exactly once"
        );
    }
}

/// NO DIALECT MAY REINTRODUCE THE BARE READ.
#[test]
fn no_dialect_reads_a_count_with_the_bare_defaulting_idiom() {
    use std::path::Path;

    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p.file_name().is_some_and(|n| {
                    let n = n.to_string_lossy();
                    n.ends_with("_tests.rs") || n == "usage_count.rs"
                })
            {
                out.push(p);
            }
        }
    }

    let mut files = Vec::new();
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(),
        &mut files,
    );
    assert!(
        files.len() > 20,
        "the scan found only {} source files, so it is not actually looking at the dialects",
        files.len()
    );

    let mut offenders = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };

        for bad in bare_defaulted_reads(&text) {
            offenders.push(format!("{}: {bad}", f.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "a count must be read through read_count_u64, which accepts a float that exactly \
         denotes an integer. `.as_u64()` alone returns None for 27.0 and the default then \
         records zero tokens for work that really happened:\n  {}",
        offenders.join("\n  ")
    );
}

/// THE SAME RULE, FOR THE OTHER SPELLING — the one that let the defect come back.
#[test]
fn no_dialect_reads_a_billed_count_field_with_a_bare_as_u64() {
    use std::path::Path;

    /// Wire field names that carry a BILLED count, in every dialect's own spelling.
    const BILLED_COUNT_FIELDS: &[&str] = &[
        "prompt_tokens",
        "completion_tokens",
        "input_tokens",
        "output_tokens",
        "cached_tokens",
        "cache_write_tokens",
        "reasoning_tokens",
        "audio_tokens",
        "accepted_prediction_tokens",
        "rejected_prediction_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
        "ephemeral_5m_input_tokens",
        "ephemeral_1h_input_tokens",
        "web_search_requests",
        "thinking_tokens",
        "promptTokenCount",
        "candidatesTokenCount",
        "thoughtsTokenCount",
        "cachedContentTokenCount",
        "toolUsePromptTokenCount",
        "totalTokenCount",
        "inputTokens",
        "outputTokens",
        "totalTokens",
        "cacheReadInputTokens",
        "cacheWriteInputTokens",
        "inputTextTokenCount",
        "search_units",
        "classifications",
        "billed_units",
    ];

    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p.file_name().is_some_and(|n| {
                    let n = n.to_string_lossy();
                    n.ends_with("_tests.rs") || n == "usage_count.rs"
                })
            {
                out.push(p);
            }
        }
    }

    let mut files = Vec::new();
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(),
        &mut files,
    );
    assert!(
        files.len() > 20,
        "the scan found only {} source files, so it is not actually looking at the dialects",
        files.len()
    );

    let mut offenders = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };

        let code: String = text
            .lines()
            .map(|l| {
                let t = l.trim_start();
                if t.starts_with("//") {
                    ""
                } else {
                    l
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
        for field in BILLED_COUNT_FIELDS {
            let needle = format!("\"{field}\")");
            let mut from = 0;
            while let Some(hit) = flat[from..].find(&needle) {
                let at = from + hit;
                from = at + needle.len();

                let window = &flat[from..flat.len().min(from + 120)];
                let stop = window.find(".get(").unwrap_or(window.len());
                let window = &window[..stop];
                if window.contains("as_u64") || window.contains("as_i64") {
                    offenders.push(format!("{}: {field}", f.display()));
                }
            }
        }
    }
    offenders.sort();
    offenders.dedup();
    assert!(
        offenders.is_empty(),
        "these BILLED count fields are read with a bare `as_u64`/`as_i64` instead of \
         `read_count_u64`. A provider that spells the count as a float (Cohere types every one \
         of its counts as JSON `number`) then reads as `None`, and the `unwrap_or(0)` beside it \
         ledgers real, billed work as ZERO:\n  {}",
        offenders.join("\n  ")
    );
}

/// A MULTI-BYTE UNREADABLE SPELLING REFUSES; IT DOES NOT PANIC THE CUT.
#[test]
fn a_multi_byte_unreadable_spelling_refuses_rather_than_panicking() {
    let hostile = "é".repeat(40);
    let err = billed_count(&tree::shared(&json!({ "n": hostile })), "n")
        .expect_err("a string is not a count, however it is spelled");
    assert_eq!(err.field, "n");
    assert!(
        err.spelling.len() <= SPELLING_BUDGET + '…'.len_utf8(),
        "the quoted spelling stays bounded in bytes, got {} bytes",
        err.spelling.len()
    );
    assert!(
        err.spelling.ends_with('…'),
        "a cut spelling says it was cut: {}",
        err.spelling
    );
    assert!(err.spelling.starts_with("\"é"), "{}", err.spelling);
}

#[test]
fn billed_count_opt_is_none_when_absent_and_refuses_when_unreadable() {
    use super::billed_count_opt;
    assert_eq!(billed_count_opt(None, "n"), Ok(None));
    assert_eq!(
        billed_count_opt(Some(&tree::shared(&json!({}))), "n"),
        Ok(None)
    );
    assert_eq!(
        billed_count_opt(Some(&tree::shared(&json!({ "n": null }))), "n"),
        Ok(None)
    );
    assert_eq!(
        billed_count_opt(Some(&tree::shared(&json!({ "n": 0 }))), "n"),
        Ok(Some(0))
    );
    assert_eq!(
        billed_count_opt(Some(&tree::shared(&json!({ "n": 27.0 }))), "n"),
        Ok(Some(27))
    );
    let err = billed_count_opt(Some(&tree::shared(&json!({ "n": "27" }))), "n")
        .expect_err("a present, unreadable count is not absence");
    assert_eq!(err.field, "n");
}

/// Flatten one source file the way the scans in this file read it: full-line comments dropped,
/// trailing ` //` comments cut, and then EVERY whitespace character removed, so no rustfmt line
/// break or spacing choice can split an idiom the scan is looking for.
fn squash(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .map(|l| l.find(" //").map_or(l, |at| &l[..at]))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// Given `s` starting at an opening bracket, the index one past its matching close.
fn past_balanced(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(i + c.len_utf8());
            }
        }
    }
    None
}

/// Every lenient count read in `flat` (a [`squash`]ed file) whose `None` is then DEFAULTED.
fn lenient_defaults(flat: &str) -> Vec<String> {
    let wrappers = lenient_wrappers(flat);
    const DEFAULTS: &[&str] = &[
        ".unwrap_or(",
        ".unwrap_or_default(",
        ".unwrap_or_else(",
        ".map_or(",
        ".map_or_else(",
    ];
    let mut hits = Vec::new();
    for w in &wrappers {
        let mut from = 0;
        while let Some(hit) = flat[from..].find(w.as_str()) {
            let at = from + hit;
            from = at + w.len();

            if !whole_ident(flat, at, w.len()) {
                continue;
            }
            let mut tail = &flat[from..];
            if tail.starts_with('(') {
                let Some(end) = past_balanced(tail, '(', ')') else {
                    continue;
                };
                tail = &tail[end..];
            } else if let Some(t) = tail.strip_prefix(')') {
                tail = t;
            } else {
                continue;
            }

            // Only `.map(` keeps the `None`; `.map_or(` and `.map_or_else(` default it.
            while tail.starts_with(".map(") {
                let t = &tail[".map".len()..];
                let Some(end) = past_balanced(t, '(', ')') else {
                    break;
                };
                tail = &t[end..];
            }
            if let Some(d) = DEFAULTS.iter().find(|d| tail.starts_with(**d)) {
                let site: String = flat[at.saturating_sub(40)..at].to_string();
                hits.push(format!("…{site}{w}…{d}"));
            }
        }
    }
    hits
}

/// Whether `flat[at..at + len]` is a whole identifier (not a slice of a longer name).
fn whole_ident(flat: &str, at: usize, len: usize) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    flat[..at].chars().next_back().is_none_or(|c| !is_ident(c))
        && flat[at + len..].chars().next().is_none_or(|c| !is_ident(c))
}

/// `read_count_u64` plus every local closure or `-> Option<u64>` fn in `flat` that wraps one (found
/// by what they CALL, never by what they are named, to a fixpoint so a wrapper of a wrapper is one).
fn lenient_wrappers(flat: &str) -> Vec<String> {
    let mut wrappers: Vec<String> = vec!["read_count_u64".to_string()];
    loop {
        let mut grew = false;

        let mut from = 0;
        while let Some(hit) = flat[from..].find("let") {
            let at = from + hit;
            from = at + 3;
            let rest = &flat[from..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let after = &rest[name.len()..];
            if name.is_empty() || !after.starts_with("=|") {
                continue;
            }
            let body_end = after.find(';').unwrap_or(after.len());
            let body = &after[..body_end];
            if !wrappers.contains(&name) && wrappers.iter().any(|w| body.contains(w.as_str())) {
                wrappers.push(name);
                grew = true;
            }
        }

        let mut from = 0;
        while let Some(hit) = flat[from..].find("fn") {
            let at = from + hit;
            from = at + 2;
            let rest = &flat[from..];
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let after = &rest[name.len()..];
            if name.is_empty() || !after.starts_with('(') {
                continue;
            }
            let Some(sig_end) = past_balanced(after, '(', ')') else {
                continue;
            };
            let Some(ret) = after[sig_end..].strip_prefix("->Option<u64>") else {
                continue;
            };
            let Some(body_end) = past_balanced(ret, '{', '}') else {
                continue;
            };
            let body = &ret[..body_end];
            if !wrappers.contains(&name) && wrappers.iter().any(|w| body.contains(w.as_str())) {
                wrappers.push(name);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    wrappers
}

/// The IR fields whose value IS a billed quantity or selects the tier one prices at, where `None`
const BILLED_OPTION_FIELDS: &[&str] = &[
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
    "cache_creation_5m_input_tokens",
    "cache_creation_1h_input_tokens",
    "search_units",
    "web_search_requests",
    "tool_use_prompt_tokens",
    "billed_input_tokens",
    "billed_output_tokens",
    "billed_classifications",
];

/// Every `FIELD: <expr>` initializer in `flat` (a [`squash`]ed file) where FIELD is a
/// [`BILLED_OPTION_FIELDS`] member and `<expr>` routes through a lenient read — the `None`-flavoured
/// twin of [`lenient_defaults`]: nothing is defaulted, the unreadable count simply becomes the
/// field's "not reported" `None` and the unit leaves the ledger (item 133 remainder).
fn lenient_billed_fields(flat: &str) -> Vec<String> {
    let wrappers = lenient_wrappers(flat);
    let mut hits = Vec::new();
    for field in BILLED_OPTION_FIELDS {
        let mut from = 0;
        while let Some(hit) = flat[from..].find(field) {
            let at = from + hit;
            from = at + field.len();
            if !whole_ident(flat, at, field.len()) {
                continue;
            }

            let Some(rest) = flat[from..].strip_prefix(':') else {
                continue;
            };
            if rest.starts_with(':') {
                continue;
            }

            let mut depth = 0i32;
            let mut end = rest.len();
            for (i, c) in rest.char_indices() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => {
                        if depth == 0 {
                            end = i;
                            break;
                        }
                        depth -= 1;
                    }
                    ',' | ';' if depth == 0 => {
                        end = i;
                        break;
                    }
                    _ => {}
                }
            }
            let expr = &rest[..end];
            let lenient = wrappers.iter().find(|w| {
                let mut f = 0;
                while let Some(h) = expr[f..].find(w.as_str()) {
                    if whole_ident(expr, f + h, w.len()) {
                        return true;
                    }
                    f += h + w.len();
                }
                false
            });
            if let Some(w) = lenient {
                hits.push(format!("{field}:{expr} (via {w})"));
            }
        }
    }
    hits
}

/// A lenient read whose `None` flows, undefaulted, through `.map(..)` into a STRUCT LITERAL — the
/// third shape item 133 remainder missed.
fn lenient_struct_maps(flat: &str) -> Vec<String> {
    let wrappers = lenient_wrappers(flat);
    let mut hits = Vec::new();
    for w in &wrappers {
        let mut from = 0;
        while let Some(hit) = flat[from..].find(w.as_str()) {
            let at = from + hit;
            from = at + w.len();
            if !whole_ident(flat, at, w.len()) {
                continue;
            }
            let mut tail = &flat[from..];
            if tail.starts_with('(') {
                let Some(end) = past_balanced(tail, '(', ')') else {
                    continue;
                };
                tail = &tail[end..];
            } else if let Some(t) = tail.strip_prefix(')') {
                tail = t;
            } else {
                continue;
            }

            if !tail.starts_with(".map(") {
                continue;
            }
            let t = &tail[".map".len()..];
            let Some(end) = past_balanced(t, '(', ')') else {
                continue;
            };
            let body = &t[..end];

            if !body.contains('{') {
                continue;
            }
            let after = &t[end..];

            const DEFAULTS: &[&str] = &[
                ".unwrap_or(",
                ".unwrap_or_default(",
                ".unwrap_or_else(",
                ".map_or(",
                ".map_or_else(",
            ];
            if DEFAULTS.iter().any(|d| after.starts_with(d)) {
                continue;
            }
            let site: String = flat[at.saturating_sub(40)..at].to_string();
            hits.push(format!("…{site}{w}…map{{…}}"));
        }
    }
    hits
}

/// `map_or` and `map_or_else` default a `None` themselves: the scan flags them, and never steps over
/// one as if it were a plain `.map(..)`.
#[test]
fn the_lenient_default_scan_flags_the_map_or_forms() {
    for source in [
        "x: read_count_u64(&n).map_or(0, |v| v),",
        "x: read_count_u64(&n).map_or_else(|| 0, |v| v),",
    ] {
        let hits = lenient_defaults(&squash(source));
        assert_eq!(hits.len(), 1, "{source:?} defaults an unreadable count");
    }
}

#[test]
fn no_dialect_defaults_a_lenient_count_read() {
    use std::path::Path;

    let was_live = squash(
        "let u64_field = |k: &str| v.get(k).and_then(crate::codec::usage_count::read_count_u64);\n\
         input_tokens: u64_field(\"input_tokens\").unwrap_or(0),\n\
         x: u.get(\"output_tokens\").and_then(crate::codec::usage_count::read_count_u64).unwrap_or(0),\n\
         y: read_count_u64(&n).unwrap_or_default(),\n\
         fn count_of(v: &Value) -> Option<u64> { v.get(\"n\").and_then(|v| read_count_u64(&tree::shared(v))) }\n\
         z: count_of(&v).map(|n| n * 2).unwrap_or(0),\n",
    );
    assert_eq!(
        lenient_defaults(&was_live).len(),
        4,
        "the detector must flag the closure, path, call and fn-wrapper forms: {:?}",
        lenient_defaults(&was_live)
    );

    let is_fine = squash(
        "let billed_u64 = |k: &str| b.get(k).and_then(crate::codec::usage_count::read_count_u64);\n\
         search_units: billed_u64(\"search_units\"),\n\
         input_tokens: billed(tokens, \"input_tokens\").ok()?,\n\
         cached: billed_opt(Some(&v), \"cached_tokens\").ok()?.unwrap_or(0),\n",
    );
    assert!(
        lenient_defaults(&is_fine).is_empty(),
        "{:?}",
        lenient_defaults(&is_fine)
    );

    let was_live_none = squash(
        "let billed_u64 = |k: &str| { billed_units.and_then(|b| b.get(k)).and_then(crate::codec::usage_count::read_count_u64) };\n\
         search_units: billed_u64(\"search_units\"),\n\
         billed_classifications: billed_u64(\"classifications\"),\n\
         search_units: u.get(\"billed_units\").and_then(|b| b.get(\"search_units\")).and_then(crate::codec::usage_count::read_count_u64),\n\
         billed_classifications: usage_val.and_then(|u| u.get(\"billed_units\")).and_then(|b| b.get(\"classifications\")).and_then(crate::codec::usage_count::read_count_u64),\n\
         search_units: v.get(\"meta\").and_then(|m| m.get(\"billed_units\")).and_then(|b| b.get(\"search_units\")).and_then(crate::codec::usage_count::read_count_u64),\n",
    );
    assert_eq!(
        lenient_billed_fields(&was_live_none).len(),
        5,
        "the detector must flag every lenient read into a billed field: {:?}",
        lenient_billed_fields(&was_live_none)
    );

    assert_eq!(
        lenient_billed_fields(&is_fine).len(),
        1,
        "{:?}",
        lenient_billed_fields(&is_fine)
    );

    let is_fine_none = squash(
        "search_units: billed_opt(u.get(\"billed_units\"), \"search_units\")?,\n\
         cache_read_input_tokens: cached,\n\
         pub search_units: Option<u64>,\n\
         let IrUsageDetail { search_units, billed_classifications, .. } = d;\n\
         reasoning_tokens: u.get(\"reasoning_tokens\").and_then(|v| read_count_u64(&tree::shared(v))),\n",
    );
    assert!(
        lenient_billed_fields(&is_fine_none).is_empty(),
        "{:?}",
        lenient_billed_fields(&is_fine_none)
    );

    let was_live_map = squash(
        "let usage = v.get(\"usageMetadata\").and_then(|u| u.get(\"promptTokenCount\")).and_then(crate::codec::usage_count::read_count_u64).map(|n| busbar_plugin_sdk::billing::TokenUsage { input: n, ..Default::default() });\n\
         let usage = v.get(\"inputTextTokenCount\").and_then(crate::codec::usage_count::read_count_u64).map(|n| busbar_plugin_sdk::billing::TokenUsage { input: n, ..Default::default() });\n",
    );
    assert_eq!(
        lenient_struct_maps(&was_live_map).len(),
        2,
        "the detector must flag both the Gemini and Bedrock embeddings shapes: {:?}",
        lenient_struct_maps(&was_live_map)
    );

    let is_fine_map = squash(
        "let usage = crate::codec::usage_count::billed_count_opt(v.get(\"usageMetadata\"), \"promptTokenCount\").map_err(|e| CodecError::Malformed(e.to_string()))?.map(|n| busbar_plugin_sdk::billing::TokenUsage { input: n, ..Default::default() });\n\
         z: count_of(&v).map(|n| n * 2).unwrap_or(0),\n\
         search_units: billed_u64(\"search_units\"),\n",
    );
    assert!(
        lenient_struct_maps(&is_fine_map).is_empty(),
        "{:?}",
        lenient_struct_maps(&is_fine_map)
    );

    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs")
                && !p.file_name().is_some_and(|n| {
                    let n = n.to_string_lossy();
                    n.ends_with("_tests.rs") || n == "usage_count.rs"
                })
            {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(),
        &mut files,
    );
    assert!(
        files.len() > 20,
        "the scan found only {} source files, so it is not actually looking at the dialects",
        files.len()
    );

    let mut offenders = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        let flat = squash(&text);
        for hit in lenient_defaults(&flat)
            .into_iter()
            .chain(lenient_billed_fields(&flat))
            .chain(lenient_struct_maps(&flat))
        {
            offenders.push(format!("{}: {hit}", f.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "a lenient count read (`read_count_u64` or a wrapper of it) has its `None` DEFAULTED, \
         lands as-is in a billed `Option` field, or is `.map`ped undefaulted into a struct \
         literal, so a present-but-unreadable billed count is ledgered as a number the provider \
         never sent or dropped as \"not reported\"/\"no usage at all\". Read it through \
         `usage_count::billed_count`/`billed_count_opt` and refuse:\n  {}",
        offenders.join("\n  ")
    );
}

#[test]
fn unreadable_prefix_matches_json_escaping_and_utf8_boundaries() {
    for text in [
        "x".repeat(63),
        "x".repeat(64),
        "é".repeat(1_000_000),
        "🦀".repeat(1_000_000),
        "\n\t\"\\\u{0000}".repeat(100_000),
    ] {
        for value in [
            json!(text.clone()),
            json!({"value": text}),
            json!([text]),
            json!({text: false}),
        ] {
            let mut expected = value.to_string();
            if expected.len() > SPELLING_BUDGET {
                let mut end = SPELLING_BUDGET;
                while !expected.is_char_boundary(end) {
                    end -= 1;
                }
                expected.truncate(end);
                expected.push('…');
            }
            assert_eq!(super::bounded_spelling(&tree::shared(&value)), expected);
        }
    }
}

#[test]
fn diagnostic_string_scan_is_bounded_before_serialization() {
    let text = "🦀".repeat(1_000_000);
    let prefix = super::spelling_string_prefix(&text);
    assert_eq!(prefix.len(), (SPELLING_BUDGET + 1) * 4);
    assert_eq!(prefix.as_ptr(), text.as_ptr());
}

/// A COUNT IS READ FROM ITS LEXEME IN EVERY READING OF THE BODY.
///
/// The span reader, the plane's own tree (read keeping lexemes, or built) and the legacy tree read
/// one count the same. The plane's tree reading no count where the others read one would bill
/// nothing, silently, for every caller that moves onto it.
#[test]
fn a_count_reads_the_same_in_the_span_reader_and_both_trees() {
    for (spelled, whole) in [
        ("0", Some(0)),
        ("27", Some(27)),
        ("27.0", Some(27)),
        ("9007199254740993", Some(9_007_199_254_740_993)),
        ("9007199254740992.0", Some(9_007_199_254_740_992)),
        ("27.5", None),
        ("-1", None),
        ("1e30", None),
        ("\"27\"", None),
        ("null", None),
        ("{}", None),
        ("[]", None),
    ] {
        let raw = crate::codec::wire::document(spelled.as_bytes()).expect("one document");
        let own = tree::read_exact_str(spelled);
        let legacy = tree::shared(&own);
        assert_eq!(read_count_u64(raw), whole, "span reader, {spelled}");
        assert_eq!(read_count_u64(&own), whole, "plane tree, {spelled}");
        assert_eq!(read_count_u64(&legacy), whole, "legacy tree, {spelled}");
    }
    assert_eq!(read_count_u64(&json!(27)), Some(27), "a built plane tree");
    assert_eq!(read_count_u64(&json!(27.0)), Some(27), "a built plane tree");
    let half = busbar_plugin_sdk::count::Count::parse("0.5").ok();
    assert!(half.is_some());
    assert_eq!(
        super::read_count(&tree::read_exact_str("0.5")),
        half,
        "an exact fractional count off the plane tree"
    );
}
