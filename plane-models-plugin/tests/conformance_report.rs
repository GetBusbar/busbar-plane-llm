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
        2,
        "the plane's suites.tsv has two gate rows (product suites run in conformance-suites, owner #14; llm-openai-sdk is an integration suite, owner Q2)"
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
read -r cp cf cs ct _n <<< "$(tp_pytest_count "$F/pytest-control.log")"
read -r np nf ns nt _n <<< "$(tp_pytest_count "$F/pytest-$NEG.log")"
read -r sp sf ss st _n <<< "$(tp_pytest_count "$F/pytest-subject.log")"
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
    // the judge's scripts/test stops at its first red session (set -e), so the subject leg printed one session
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
read -r p f s t _n <<< "$(tp_pytest_count "$F/pytest-subject.log")"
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

/// Stands beside a copy of the realtime launcher as its `third-party-lib.sh`: the real library, with the build, the
/// mockserver, the engine and the key mint stubbed. The staged tester replays the fixture of the leg it is called for;
/// for the leg `$MISSING` names it stops before its summary, as a tester that died would.
const REALTIME_STUBS: &str = r#"
. "$LIB/third-party-lib.sh"
docker() { :; }
tp_beranekio_mock() { :; }
tp_engine() { :; }
tp_mint() { echo stub-caller-key; }
tp_beranekio() {
  mkdir -p "$TP_HOME/beranekio"
  cat > "$TP_HOME/beranekio/tester" << 'TESTER'
#!/usr/bin/env bash
case "$*" in
  *"/not-served/"*) leg=negative log=tester-negative.log ;;
  *"--api-key fixture-only"*) leg=control log=tester-control.log ;;
  *) leg=subject log=tester-control.log ;;
esac
if [ "$leg" = "$MISSING" ]; then sed '/ suites passed$/,$d' "$FIX/$log"; exit 1; fi
cat "$FIX/$log"
[ "$leg" != negative ]
TESTER
  chmod +x "$TP_HOME/beranekio/tester"
}
"#;

/// Runs the realtime launcher over `REALTIME_STUBS` with no summary from the leg `missing`; returns whether it exited 0,
/// its verdict.json (null when it wrote none) and its output.
fn realtime_run(missing: &str) -> (bool, Value, String) {
    let dir = std::env::temp_dir().join(format!(
        "plane-llm-realtime-{missing}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let script = dir.join("third-party-realtime.sh");
    fs::write(&script, launcher("third-party-realtime.sh")).unwrap();
    fs::write(dir.join("third-party-lib.sh"), REALTIME_STUBS).unwrap();
    let run = Command::new("bash")
        .arg(&script)
        .env("LIB", conformance())
        .env("FIX", fixtures())
        .env("MISSING", missing)
        .env("TP_HOME", dir.join("home"))
        .env("CONFORMANCE_OUT", dir.join("out"))
        .env("CONFORMANCE_SELECTION", "preset=full")
        .env("BUSBAR_BIN", "/bin/sh")
        .output()
        .expect("bash runs");
    let verdict = fs::read(dir.join("out/verdict.json")).map_or(Value::Null, |bytes| {
        serde_json::from_slice(&bytes).expect("verdict.json is JSON")
    });
    let _ = fs::remove_dir_all(&dir);
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    (run.status.success(), verdict, output)
}

#[test]
fn a_realtime_control_leg_with_no_tester_summary_never_yields_a_pass() {
    // every leg judged: the armed pass the missing-summary runs must not reach
    let (ok, verdict, output) = realtime_run("none");
    assert!(ok, "{output}");
    assert_eq!(verdict["status"], "pass", "{output}");
    assert_eq!(verdict["armed"], true, "{output}");
    for missing in ["control", "negative"] {
        let (ok, verdict, output) = realtime_run(missing);
        assert!(!ok, "{missing}: exited 0 with {verdict}: {output}");
        assert_ne!(verdict["status"], "pass", "{missing}: {output}");
    }
}

#[test]
fn open_responses_reports_passing_subjects_with_empty_blame() {
    let text = launcher("third-party-open-responses.sh");
    let (_, last_subject) = text
        .rsplit_once("\nsubject xlate ")
        .expect("translated leg");
    let (_, reporting) = last_subject.split_once('\n').expect("post-leg reporting");
    let legs = r#"
TP_SUITE=llm-open-responses
OR_REF=fixture
CONFORMANCE_SELECTION=-
control_P=2 control_F=0 control_S=0 control_T=2
negative_P=1 negative_F=1 negative_S=0 negative_T=2
same_P=2 same_F=0 same_S=0 same_T=2
xlate_P=2 xlate_F=0 xlate_S=0 xlate_T=2
for leg in control same xlate; do
    printf 'pass\tresponse-output-phase-schema\tSchema\npass\tbasic-response\tBasic\n' > "$CONFORMANCE_OUT/$leg.tests.tsv"
done
printf 'pass\tresponse-output-phase-schema\tSchema\nfail\tbasic-response\tBasic\n' > "$CONFORMANCE_OUT/negative.tests.tsv"
"#;
    let report = report_of(
        "open-responses-pass",
        &format!(
            "{legs}\n{reporting}\ntest ! -s \"$CONFORMANCE_OUT/blame.tsv\"\ntp_exit_by_verdict"
        ),
    );
    assert_eq!(report["passed"], 4);
    assert_eq!(report["failed"], 0);
    assert_eq!(report["controls"]["control"], "pass");
    assert_eq!(report["controls"]["negative_control"], "graded-red");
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

// ------------------------------------------------------------------------------------------------
// Pristine runs (conformance-integrity audit P2, M6, M7): the judge runs as its authors define it, with the pin
// row's selection passed verbatim as its own selection argument, and every session its script prints is read.
// ------------------------------------------------------------------------------------------------

/// The launchers whose judge takes the row's selection (busbar-release product-suites.tsv `selection`, which the
/// product driver passes as CONFORMANCE_SELECTION; a gate row states it in suites.tsv).
const SELECTING: [&str; 5] = [
    "third-party-anthropic.sh",
    "third-party-cohere.sh",
    "third-party-open-responses.sh",
    "external-openai.sh",
    "third-party-realtime.sh",
];

/// A launcher's lines that are not comments.
fn code(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect()
}

#[test]
fn launchers_pass_the_rows_selection_verbatim_with_no_case_list_of_their_own() {
    for file in SELECTING {
        let text = launcher(file);
        let lines = code(&text);
        assert!(
            lines.iter().any(|l| l.contains("tp_selection ")),
            "{file}: the judge's selection must come from CONFORMANCE_SELECTION (tp_selection), not the launcher"
        );
        for own in [
            "--deselect",
            "UV_PYTHON=",
            "UV_PYTHON='",
            "ROSTER=",
            "SUITES=",
            "HTTP_IDS=",
            "WS_IDS=",
            "IDS=(",
            "WANT=",
            "--filter \"$FILTER\"",
        ] {
            if let Some(l) = lines.iter().find(|l| l.contains(own)) {
                panic!("{file}: a case list or run variant of the launcher's own (`{own}`): {l}");
            }
        }
    }
}

/// `tp_selection <kind>` with CONFORMANCE_SELECTION=`cell`: the judge's arguments, one per line, or None when refused.
fn selection_of(kind: &str, cell: &str) -> Option<String> {
    let run = Command::new("bash")
        .arg("-c")
        .arg(format!(
            "set -euo pipefail\nunset TP_HOME\n. \"$LIB/third-party-lib.sh\"\ntp_selection {kind}\nprintf '%s\\n' \"${{TP_SEL[@]+${{TP_SEL[@]}}}}\"\n"
        ))
        .env("LIB", conformance())
        .env("CONFORMANCE_SELECTION", cell)
        .output()
        .expect("bash runs");
    run.status
        .success()
        .then(|| String::from_utf8_lossy(&run.stdout).into_owned())
}

#[test]
fn the_rows_selection_cell_becomes_the_judges_own_selection_argument() {
    assert_eq!(
        selection_of("pytest", "select=tests/a.py,tests/b.py::T::t").as_deref(),
        Some("tests/a.py\ntests/b.py::T::t\n")
    );
    assert_eq!(
        selection_of("pytest", "deselect=tests/a.py::x").as_deref(),
        Some("--deselect\ntests/a.py::x\n")
    );
    assert_eq!(selection_of("pytest", "-").as_deref(), Some("\n"));
    assert_eq!(selection_of("pytest", "").as_deref(), Some("\n"));
    assert_eq!(
        selection_of("open-responses", "select=basic-response,multi-turn").as_deref(),
        Some("--filter\nbasic-response,multi-turn\n")
    );
    assert_eq!(selection_of("open-responses", "-").as_deref(), Some("\n"));
    assert_eq!(
        selection_of("tester", "preset=full").as_deref(),
        Some("--suites\nfull\n")
    );
    assert_eq!(
        selection_of("tester", "select=models,responses").as_deref(),
        Some("--suites\nmodels,responses\n")
    );
    // a cell the judge has no argument for is refused, never run as something else
    assert_eq!(selection_of("tester", "-"), None);
    assert_eq!(selection_of("pytest", "preset=full"), None);
    assert_eq!(selection_of("open-responses", "deselect=x"), None);
    assert_eq!(selection_of("pytest", "revision=2025-11-25"), None);
}

#[test]
fn every_gate_row_with_a_selecting_judge_states_its_selection() {
    let table = launcher("suites.tsv");
    for file in SELECTING {
        let Some(row) = table
            .lines()
            .find(|l| !l.starts_with('#') && l.ends_with(file))
        else {
            continue;
        };
        let cmd = row.split_once('\t').expect("id TAB command").1;
        assert!(
            cmd.starts_with("CONFORMANCE_SELECTION="),
            "{file}: the gate row runs the judge with no stated selection: {cmd}"
        );
    }
}

#[test]
fn every_session_the_judges_script_prints_is_counted() {
    // the control capture holds two sessions of the judge's scripts/test: 110 passed, then its MCP run, 39 passed
    let r = report_of(
        "sessions",
        r#"
read -r p f s t n <<< "$(tp_pytest_count "$F/pytest-control.log")"
[ "$n" = 2 ] || { echo "sessions read: $n" >&2; exit 1; }
tp_report x v c "$p" "$f" "$s" "$t" pass not-run
"#,
    );
    assert_eq!(r["passed"], 149);
    assert_eq!(r["failed"], 0);
    assert_eq!(r["total"], 149);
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
