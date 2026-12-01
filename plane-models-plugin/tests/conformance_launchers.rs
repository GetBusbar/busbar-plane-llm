// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! What the product stage's third-party launchers hand the engine and the judge (engine conformance record
//! f6ba87c7, conformance-proof/latest): every engine a launcher boots takes the 1.6 config shape, and no caller key
//! is ever put on a judge's command line, where the judge's own runner prints it into the evidence.

use std::fs;
use std::path::{Path, PathBuf};

fn conformance() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../testing/conformance")
}

/// The plane's integration suites (testing/integration): run unjudged, not conformance (owner Q2).
fn integration() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../testing/integration")
}

fn launcher(name: &str) -> String {
    fs::read_to_string(conformance().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn read_launchers(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(&keep))
        .map(|p| {
            let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            (p.display().to_string(), text)
        })
        .collect()
}

/// Every launcher that boots an engine: the third-party conformance launchers and the integration suites.
fn launchers() -> Vec<(String, String)> {
    let mut all = read_launchers(&conformance(), |n| {
        n.starts_with("third-party-") && n.ends_with(".sh")
    });
    all.extend(read_launchers(&integration(), |n| n.ends_with(".sh")));
    all.sort();
    assert!(
        all.len() >= 6,
        "the plane's third-party launchers and integration suites"
    );
    all
}

#[test]
fn no_engine_a_launcher_boots_has_a_root_models_or_llm_section() {
    // 1.6 refuses `models:` and `llm:` at the root (BUSBAR-9007: "`models` is not a core section and no admitted
    // plane answers to it; plane sections are: agents, decisions, pools, streams, tools"), so the engine exits at boot
    // and the launcher dies before any leg: the openai-sdk suite's Responses engine (tp-engine-responses, now
    // testing/integration/openai-sdk.sh) in f6ba87c7.
    for (name, text) in launchers() {
        for (n, line) in text.lines().enumerate() {
            let root = line.trim_start_matches('"');
            assert!(
                !(root.starts_with("models:") || root.starts_with("llm:")),
                "{name}:{}: `{line}` writes a root section 1.6 refuses; lanes go under `pools.models` (tp_pools)",
                n + 1
            );
        }
    }
}

#[test]
fn the_open_responses_caller_key_is_never_a_command_line_argument() {
    // `bun run test:compliance` echoes the script line with its arguments into the leg's log, so a key passed as
    // `--api-key` lands in same.log and the launcher stops ("the caller key appears in a log", f6ba87c7). The runner
    // reads the key from OPENRESPONSES_API_KEY (bin/compliance-test.ts), which no runner output prints.
    let text = launcher("third-party-open-responses.sh");
    assert!(
        !text.contains("--api-key"),
        "third-party-open-responses.sh passes a key with --api-key"
    );
    assert!(
        text.contains("-e OPENRESPONSES_API_KEY "),
        "the runner's container must get the key by name from the environment (docker run -e OPENRESPONSES_API_KEY)"
    );
    assert!(
        text.contains("OPENRESPONSES_API_KEY=\"$3\" bun run test:compliance"),
        "each leg hands its key to the runner through OPENRESPONSES_API_KEY"
    );
}

/// `tp_selection <kind>` of third-party-lib.sh with CONFORMANCE_SELECTION set to `selection` (None: unset): the
/// judge's own selection arguments, one per line, or the launcher's refusal.
fn selection(kind: &str, selection: Option<&str>) -> Result<Vec<String>, String> {
    let mut cmd = std::process::Command::new("bash");
    cmd.arg("-c")
        .arg(r#". "$1/third-party-lib.sh" && tp_selection "$2" && for a in ${TP_SEL[@]+"${TP_SEL[@]}"}; do printf '%s\n' "$a"; done"#)
        .arg("selection")
        .arg(conformance())
        .arg(kind)
        .env_remove("CONFORMANCE_SELECTION");
    if let Some(s) = selection {
        cmd.env("CONFORMANCE_SELECTION", s);
    }
    let out = cmd.output().expect("bash");
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

#[test]
fn a_launcher_runs_the_rows_selection_and_nothing_of_its_own() {
    // OWNER RULING D1: a third-party row may select the claimed ids (`select=a,b,...`); the product driver hands the
    // row's selection cell to the launcher verbatim as CONFORMANCE_SELECTION (`-` arrives empty), and the launcher
    // passes exactly that as the judge's own selection argument. Empty or unset: everything the judge runs; the
    // launcher has no selection of its own (conformance-integrity P2).
    assert_eq!(selection("pytest", None), Ok(vec![]));
    assert_eq!(selection("pytest", Some("")), Ok(vec![]));
    assert_eq!(selection("open-responses", Some("-")), Ok(vec![]));
    assert_eq!(
        selection("open-responses", Some("select=basic-response,multi-turn")),
        Ok(vec![
            "--filter".to_owned(),
            "basic-response,multi-turn".to_owned()
        ])
    );
    assert_eq!(
        selection(
            "pytest",
            Some(
                "select=tests/api_resources/test_messages.py,tests/api_resources/test_models.py::TestModels::test_method_list"
            )
        ),
        Ok(vec![
            "tests/api_resources/test_messages.py".to_owned(),
            "tests/api_resources/test_models.py::TestModels::test_method_list".to_owned()
        ])
    );
    for (kind, bad) in [
        ("open-responses", "deselect=a"),
        ("pytest", "select="),
        ("pytest", "select=a,,b"),
        ("pytest", "a,b"),
        ("tester", "-"),
    ] {
        assert!(
            selection(kind, Some(bad)).is_err(),
            "{bad:?} is not a selection the {kind} judge can run"
        );
    }
    for name in ["third-party-open-responses.sh", "third-party-anthropic.sh"] {
        assert!(
            launcher(name).contains("tp_selection"),
            "{name} runs the row's selection (tp_selection) when the row has one"
        );
    }
}

#[test]
fn the_openai_sdk_suite_is_an_integration_suite_not_a_conformance_row() {
    // OWNER Q2 (relayed by the PM): llm-openai-sdk is dropped from conformance and kept as the plane's own integration
    // test: the same openai-python suite against the plane this pipeline built (busbar-ci `integration`, which runs
    // `busbar-conformance gate --unjudged` over testing/integration/suites.tsv). No conformance row, no judge entry.
    let list = fs::read_to_string(integration().join("suites.tsv"))
        .expect("testing/integration/suites.tsv");
    let rows: Vec<&str> = list
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(
        rows,
        ["llm-openai-sdk\tbash testing/integration/openai-sdk.sh"],
        "the row id stays llm-openai-sdk: the gate stages the pinned SDK by it (busbar-release instruments.tsv)"
    );
    let script = fs::read_to_string(integration().join("openai-sdk.sh"))
        .expect("testing/integration/openai-sdk.sh");
    assert!(
        script.contains(". \"$here/../conformance/third-party-lib.sh\""),
        "the integration suite shares the launchers' library"
    );
    assert!(
        !launcher("suites.tsv")
            .lines()
            .any(|l| l.starts_with("llm-openai-sdk\t")),
        "llm-openai-sdk is not a conformance row"
    );
    assert!(!conformance().join("third-party-openai-sdk.sh").exists());
    let judges = fs::read_to_string(conformance().join("../external-compatibility/judges.json"))
        .expect("judges.json");
    assert!(
        !judges.contains("openai-sdk.sh") && !judges.contains("\"openai_python\""),
        "judges.json lists the published third-party judges; the openai-sdk suite is not one"
    );
}

/// `tp_exit_by_verdict` of third-party-lib.sh over a verdict.json holding `verdict` (None: no file): its exit status.
fn exit_by_verdict(tag: &str, verdict: Option<&str>) -> i32 {
    let out = std::env::temp_dir().join(format!("plane-llm-exit-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).expect("out");
    if let Some(v) = verdict {
        fs::write(out.join("verdict.json"), v).expect("verdict");
    }
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg(r#". "$1/third-party-lib.sh" && tp_exit_by_verdict"#)
        .arg("exit-by-verdict")
        .arg(conformance())
        .env("CONFORMANCE_OUT", &out)
        .status()
        .expect("bash");
    let _ = fs::remove_dir_all(&out);
    status.code().unwrap_or(-1)
}

#[test]
fn the_integration_suite_exits_non_zero_unless_its_verdict_is_pass() {
    // The unjudged run reads only the exit status, never verdict.json, so a suite that writes a fail verdict and exits 0
    // would be green there.
    assert_eq!(
        exit_by_verdict(
            "pass",
            Some(
                r#"{"suite":"llm-openai-sdk","status":"pass","armed":true,"reason":"subject 40 of 40 passed"}"#
            )
        ),
        0
    );
    assert_eq!(
        exit_by_verdict(
            "fail",
            Some(
                r#"{"suite":"llm-openai-sdk","status":"fail","armed":true,"reason":"subject 39 of 40 passed"}"#
            )
        ),
        1
    );
    assert_eq!(
        exit_by_verdict(
            "not-run",
            Some(
                r#"{"suite":"llm-openai-sdk","status":"not-run","armed":false,"reason":"the reason says \"status\":\"pass\""}"#
            )
        ),
        1
    );
    assert_eq!(exit_by_verdict("none", None), 1);
    let script = fs::read_to_string(integration().join("openai-sdk.sh"))
        .expect("testing/integration/openai-sdk.sh");
    assert_eq!(
        script.lines().rev().find(|l| !l.trim().is_empty()),
        Some("tp_exit_by_verdict"),
        "openai-sdk.sh ends on its verdict's exit status"
    );
}
