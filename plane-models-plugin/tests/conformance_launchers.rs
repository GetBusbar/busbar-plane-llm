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

fn launcher(name: &str) -> String {
    fs::read_to_string(conformance().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

fn launchers() -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = fs::read_dir(conformance())
        .expect("testing/conformance")
        .map(|e| {
            e.expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|n| n.starts_with("third-party-") && n.ends_with(".sh"))
        .map(|n| {
            let text = launcher(&n);
            (n, text)
        })
        .collect();
    all.sort();
    assert!(all.len() >= 6, "the plane's third-party launchers");
    all
}

#[test]
fn no_engine_a_launcher_boots_has_a_root_models_or_llm_section() {
    // 1.6 refuses `models:` and `llm:` at the root (BUSBAR-9007: "`models` is not a core section and no admitted
    // plane answers to it; plane sections are: agents, decisions, pools, streams, tools"), so the engine exits at boot
    // and the launcher dies before any leg: llm-openai-sdk's Responses engine (tp-engine-responses) in f6ba87c7.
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

/// `tp_selection` of third-party-lib.sh with CONFORMANCE_SELECTION set to `selection` (None: unset): the selected ids,
/// one per line, or the launcher's refusal.
fn selection(selection: Option<&str>) -> Result<Vec<String>, String> {
    let mut cmd = std::process::Command::new("bash");
    cmd.arg("-c")
        .arg(r#". "$1/third-party-lib.sh" && tp_selection && for id in ${TP_SELECTED[@]+"${TP_SELECTED[@]}"}; do printf '%s\n' "$id"; done"#)
        .arg("selection")
        .arg(conformance())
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
    // row's selection cell to the launcher verbatim as CONFORMANCE_SELECTION (`-` arrives empty), and the launcher runs
    // exactly that. Empty or unset: the launcher's own selection (today's --filter / --deselect) still applies.
    assert_eq!(selection(None), Ok(vec![]));
    assert_eq!(selection(Some("")), Ok(vec![]));
    assert_eq!(selection(Some("-")), Ok(vec![]));
    assert_eq!(
        selection(Some("select=basic-response,multi-turn")),
        Ok(vec!["basic-response".to_owned(), "multi-turn".to_owned()])
    );
    assert_eq!(
        selection(Some(
            "select=tests/api_resources/test_messages.py,tests/api_resources/test_models.py::TestModels::test_method_list"
        )),
        Ok(vec![
            "tests/api_resources/test_messages.py".to_owned(),
            "tests/api_resources/test_models.py::TestModels::test_method_list".to_owned()
        ])
    );
    for bad in ["deselect=a", "select=", "select=a,,b", "a,b"] {
        assert!(
            selection(Some(bad)).is_err(),
            "{bad:?} is not a selection a launcher can run"
        );
    }
    for name in ["third-party-open-responses.sh", "third-party-anthropic.sh"] {
        assert!(
            launcher(name).contains("tp_selection"),
            "{name} runs the row's selection (tp_selection) when the row has one"
        );
    }
}
