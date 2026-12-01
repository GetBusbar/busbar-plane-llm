// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! The conformance gate's report contract for the plane's third-party launchers (testing/conformance/suites.tsv).
//!
//! Every row of the table must leave `$CONFORMANCE_OUT/report.json` (schema `busbar.conformance.report/1`) whose
//! counts are read from the judge's OWN output: pytest's final line for the SDK suites, the tester's own
//! `[PASS]`/`[FAIL]` rows for beranekio/openai-compatibility-tester. The writer is one shared function in
//! `third-party-lib.sh`; these tests drive it over shaped captures of the judges' output (tests/fixtures/conformance,
//! cut from the committed judge log busbar-release conformance/fixtures/judges/llm-anthropic-sdk.legs.log and from the
//! tester's runner.go summary) and read the launchers' text for the setup breaks the gate hit (job 139130).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn conformance() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../testing/conformance")
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/conformance")
}

fn launcher(name: &str) -> String {
    fs::read_to_string(conformance().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The suites.tsv rows: (suite id, launcher file).
fn rows() -> Vec<(String, String)> {
    let table = launcher("suites.tsv");
    let rows: Vec<(String, String)> = table
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (id, cmd) = l.split_once('\t').expect("id TAB command");
            let file = cmd
                .rsplit('/')
                .next()
                .expect("a launcher path")
                .trim()
                .to_string();
            (id.to_string(), file)
        })
        .collect();
    assert_eq!(
        rows.len(),
        7,
        "the plane's suites.tsv has seven rows (llm-openai-sdk is an integration suite, owner Q2)"
    );
    rows
}

/// Runs `script` in bash with the library sourced and `TP_HOME` unset (the gate does not set it); returns
/// `$CONFORMANCE_OUT/report.json` parsed.
fn report_of(tag: &str, script: &str) -> Value {
    let out = std::env::temp_dir().join(format!("plane-llm-report-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).unwrap();
    let full = format!(
        "set -euo pipefail\nunset TP_HOME\n. \"$LIB/third-party-lib.sh\"\nF=\"$FIX\"\n{script}\n"
    );
    let run = Command::new("bash")
        .arg("-c")
        .arg(&full)
        .env("LIB", conformance())
        .env("FIX", fixtures())
        .env("CONFORMANCE_OUT", &out)
        .output()
        .expect("bash runs");
    assert!(
        run.status.success(),
        "{tag}: {}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let bytes = fs::read(out.join("report.json")).expect("report.json is written");
    let _ = fs::remove_dir_all(&out);
    serde_json::from_slice(&bytes).expect("report.json is JSON")
}

const SDK_LEGS: &str = r#"
read -r cp cf cs ct <<< "$(tp_pytest_count "$F/pytest-control.log")"
read -r np nf ns nt <<< "$(tp_pytest_count "$F/pytest-$NEG.log")"
read -r sp sf ss st <<< "$(tp_pytest_count "$F/pytest-subject.log")"
tp_report anthropics/anthropic-sdk-python v2.11.0 bf5a883fbb7b31eedeed348c9056a61e8574ff90 \
  "$sp" "$sf" "$ss" "$st" "$(tp_control_state "$cp" "$cf" "$ct")" "$(tp_negative_state "$np" "$nf" "$nt")"
"#;

#[test]
fn an_sdk_report_carries_pytests_own_counts_and_both_controls() {
    let r = report_of("sdk", &format!("NEG=negative\n{SDK_LEGS}"));
    assert_eq!(r["schema"], "busbar.conformance.report/1");
    assert_eq!(r["suite"]["name"], "anthropics/anthropic-sdk-python");
    assert_eq!(r["suite"]["version"], "v2.11.0");
    assert_eq!(
        r["suite"]["commit"],
        "bf5a883fbb7b31eedeed348c9056a61e8574ff90"
    );
    // the first pytest run of the judge's script only: the trailing MCP run (39 passed) is not the count
    assert_eq!(r["passed"], 5);
    assert_eq!(r["failed"], 105);
    assert_eq!(r["skipped"], 0);
    assert_eq!(r["total"], 110);
    assert_eq!(r["controls"]["control"], "pass");
    assert_eq!(r["controls"]["negative_control"], "graded-red");
    assert!(r["controls"]["baseline"].is_null());
}

#[test]
fn a_negative_peer_that_passes_cases_is_not_red() {
    let r = report_of("not-red", &format!("NEG=negative-not-red\n{SDK_LEGS}"));
    assert_eq!(r["controls"]["negative_control"], "not-red");
    assert_eq!(r["controls"]["control"], "pass");
}

#[test]
fn a_control_that_fails_cases_does_not_hold() {
    // the subject's log stands in for a control that failed 105 of 110 cases
    let r = report_of(
        "control-fail",
        r#"
read -r p f s t <<< "$(tp_pytest_count "$F/pytest-subject.log")"
tp_report x v c "$p" "$f" "$s" "$t" "$(tp_control_state "$p" "$f" "$t")" not-run
"#,
    );
    assert_eq!(r["controls"]["control"], "fail");
    assert_eq!(r["controls"]["negative_control"], "not-run");
}

#[test]
fn the_testers_own_rows_are_counted_for_the_openai_compatibility_suite() {
    let r = report_of(
        "tester",
        r#"
read -r cp cf cs ct <<< "$(tp_tester_count "$F/tester-control.log")"
read -r np nf ns nt <<< "$(tp_tester_count "$F/tester-negative.log")"
read -r sp sf ss st <<< "$(tp_tester_count "$F/tester-subject.log")"
tp_report beranekio/openai-compatibility-tester 65fbb9b 65fbb9b836e8f3ce417d10bca1b06a8a789eb528 \
  "$sp" "$sf" "$ss" "$st" "$(tp_control_state "$cp" "$cf" "$ct")" "$(tp_negative_state "$np" "$nf" "$nt")"
"#,
    );
    assert_eq!(r["passed"], 1);
    assert_eq!(r["failed"], 1);
    assert_eq!(r["skipped"], 0);
    assert_eq!(r["total"], 2);
    assert_eq!(r["controls"]["control"], "pass");
    assert_eq!(r["controls"]["negative_control"], "graded-red");
}

#[test]
fn every_row_writes_its_report() {
    for (id, file) in rows() {
        let text = launcher(&file);
        assert!(
            text.contains("tp_report "),
            "{id}: {file} never calls tp_report, so the gate reads it as not-run"
        );
    }
}

#[test]
fn a_launcher_runs_under_the_gate_without_tp_home_and_the_old_ci_paths() {
    // the gate sets P and the instruments under /opt/busbar-conformance, never TP_HOME or a ci/ directory
    let lib = launcher("third-party-lib.sh");
    assert!(
        !lib.contains("TP_HOME=\"${TP_HOME:?"),
        "TP_HOME must default to the staged instruments directory"
    );
    for (id, file) in rows() {
        let text = launcher(&file);
        assert!(
            !text.contains("$P/ci/instruments"),
            "{id}: {file} sources a ci/ path that busbar-release no longer has (conformance/instruments/registry.sh)"
        );
    }
}

#[test]
fn the_openai_compatibility_row_does_not_exec_a_tool_by_bare_name() {
    let text = launcher("external-openai.sh");
    assert!(
        !text.contains("busbar-conformance"),
        "external-openai.sh runs the tester itself (control, negative control, subject): the gate row exec'd \
         busbar-conformance by bare name and got exit 127 (job 139130)"
    );
    assert!(
        !text.contains("BUSBAR_LABEL"),
        "the gate provides no BUSBAR_LABEL"
    );
}

/// P9: the launchers' docker images are named by digest, never by a moving tag, and the cohere judge's build tool is
/// installed at an exact version inside a time fence, not as whatever resolves today.
#[test]
fn launcher_images_are_pinned_by_digest_and_the_cohere_tool_by_version() {
    let lib = launcher("third-party-lib.sh");
    for needle in [
        "TP_ENGINE_IMAGE:-ubuntu:24.04@sha256:",
        "TP_NGINX_IMAGE:-nginx:stable@sha256:",
        "TP_GO_IMAGE:-golang:1.26@sha256:",
    ] {
        assert!(lib.contains(needle), "{needle} (a moving image tag)");
    }
    let cohere = launcher("third-party-cohere.sh");
    assert!(
        cohere.contains("poetry==") && cohere.contains("--exclude-newer"),
        "the cohere build tool must be installed at an exact version"
    );
}
