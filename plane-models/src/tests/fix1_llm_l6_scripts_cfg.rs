// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 Busbar Inc and contributors

//! What this repository's manifests, pages and conformance launchers promise beside the plane's
//! code: the dependency bans and the fuzz build name what ships, the configuration page states a
//! rate card 1.6 accepts, the protocol page states the carriers the plane really reads, and a
//! launcher never records a judge that crashed, ran nothing or was not verified as a sound run.
//!
//! The launchers run in bash with every tool that would leave the machine (docker, curl, uv, npm)
//! replaced by a function, over the real `third-party-lib.sh`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::codec::ir::open_class::{
    CLASSIFICATIONS_CLASS, OPEN_CLASSES, TOKEN_CLASSES, TOOL_USE_PROMPT_TOKENS_CLASS,
};

const CARGO: &str = include_str!("../../../Cargo.toml");
const DENY: &str = include_str!("../../../deny.toml");
const CONFIGURATION: &str = include_str!("../../../docs/configuration.md");
const PROTOCOLS: &str = include_str!("../../../docs/protocols.md");

/// `text` from the marker `from` (included) up to the next marker `to` (left out).
fn between<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text
        .find(from)
        .unwrap_or_else(|| panic!("no marker `{from}`"));
    let body = start + from.len();
    let end = text[body..]
        .find(to)
        .unwrap_or_else(|| panic!("no marker `{to}` after `{from}`"));
    &text[start..body + end]
}

// ------------------------------------------------------------------------------------------------
// Manifests
// ------------------------------------------------------------------------------------------------

#[test]
fn the_dependency_bans_admit_the_versions_the_workspace_pins() {
    assert!(CARGO.contains("\ndimpl = { version = \"=0.9.0\""));
    assert!(CARGO.contains("\ned25519-dalek = { version = \"3\""));
    for row in ["\"dimpl:<0.9.0\"", "\"dimpl:>=0.10.0\""] {
        assert!(DENY.contains(row), "deny.toml has no ban {row}");
    }
    for stale in [
        "dimpl:<0.7.0",
        "dimpl:>=0.8.0",
        "resolves dimpl to 0.7.4",
        "ed25519-dalek 2",
    ] {
        assert!(!DENY.contains(stale), "deny.toml still says `{stale}`");
    }
}

// ------------------------------------------------------------------------------------------------
// The configuration page
// ------------------------------------------------------------------------------------------------

/// The two classes the example leaves out on purpose: 1.5.5 never billed them. A card may leave out
/// any class, which then bills nothing, so the example writes every other one.
const LEFT_OUT: [&str; 2] = [CLASSIFICATIONS_CLASS, TOOL_USE_PROMPT_TOKENS_CLASS];

/// Whether `text` writes `key:` as a whole key, not as the tail of a longer one.
fn writes_key(text: &str, key: &str) -> bool {
    text.match_indices(key).any(|(at, _)| {
        let longer = text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        !longer && text[at + key.len()..].starts_with(':')
    })
}

/// The two lanes of the page's rate card example.
fn example_lanes() -> [&'static str; 2] {
    let card = between(CONFIGURATION, "\n  rate_card:\n", "\n  fees:");
    let second = card
        .find("\n    sonnet-bedrock:")
        .expect("the example prices sonnet-bedrock");
    let (first, second) = card.split_at(second);
    assert!(writes_key(first, "sonnet-anthropic"));
    [first, second]
}

#[test]
fn the_rate_card_example_writes_every_class_but_two_on_both_lanes() {
    for lane in example_lanes() {
        let open = OPEN_CLASSES
            .iter()
            .map(|(class, _)| *class)
            .filter(|class| !LEFT_OUT.contains(class));
        let missing: Vec<&str> = TOKEN_CLASSES
            .into_iter()
            .chain(open)
            .filter(|class| !writes_key(lane, class))
            .collect();
        assert!(missing.is_empty(), "unpriced: {missing:?} in {lane}");
    }
}

#[test]
fn the_rate_card_example_uses_no_retired_field_and_no_bare_float() {
    assert!(
        !CONFIGURATION.contains("_utok:"),
        "1.6 refuses a *_utok key as an unknown field"
    );
    assert!(!CONFIGURATION.contains("(input_utok + output_utok) / 2"));
    for lane in example_lanes() {
        for line in lane.lines() {
            let code = line.split('#').next().unwrap_or_default();
            for entry in code.split([',', '{', '}']) {
                let Some((key, rate)) = entry.rsplit_once(':') else {
                    continue;
                };
                let bare_float = rate.contains('.') && rate.trim().parse::<f64>().is_ok();
                assert!(!bare_float, "{key}:{rate} is refused: quote a fraction");
            }
        }
    }
}

#[test]
fn the_rate_card_rows_state_the_refusal_of_an_unlisted_model() {
    assert!(
        CONFIGURATION.contains("BUSBAR-3118"),
        "the refusal of a card that leaves out a configured model is not named"
    );
    for stale in [
        "missing an open-unit rate only warns",
        "A reserved class name (`input`",
    ] {
        assert!(!CONFIGURATION.contains(stale), "still says `{stale}`");
    }
}

#[test]
fn the_smallest_documented_rate_is_the_one_core_accepts() {
    for stale in [
        "non-zero rates run from 0.0005",
        "tier below half a nano-unit",
    ] {
        assert!(!CONFIGURATION.contains(stale), "still says `{stale}`");
    }
}

// ------------------------------------------------------------------------------------------------
// The protocol page
// ------------------------------------------------------------------------------------------------

#[test]
fn the_gemini_and_bedrock_routes_do_not_claim_every_key_header() {
    for stale in [
        "any of Busbar's carriers validate the same token",
        "Bearer-style carriers (`Authorization: Bearer`, `x-api-key`, `x-goog-api-key`)",
    ] {
        assert!(!PROTOCOLS.contains(stale), "still says `{stale}`");
    }
}

#[test]
fn the_google_generativeai_example_selects_the_rest_transport() {
    let call = between(PROTOCOLS, "\ngenai.configure(", "\n)\n");
    assert!(call.contains("transport=\"rest\""), "{call}");
}

#[test]
fn the_bedrock_route_claims_no_forwarded_signature_and_warns_about_open_mode() {
    for stale in ["SigV4 header is forwarded", "to forward creds"] {
        assert!(!PROTOCOLS.contains(stale), "still says `{stale}`");
    }
    let open = between(PROTOCOLS, "\n**Track A", "\n");
    assert!(
        open.contains("operator's AWS credential"),
        "open mode does not say whose credential the callers spend: {open}"
    );
}

// ------------------------------------------------------------------------------------------------
// The launchers
// ------------------------------------------------------------------------------------------------

fn conformance() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../testing/conformance")
}

fn fixtures() -> PathBuf {
    conformance().join("../../plane-models-plugin/tests/fixtures/conformance")
}

fn launcher(name: &str) -> String {
    fs::read_to_string(conformance().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Before every script: nothing of the machine's own staging, then the real library.
const PRELUDE: &str = r#"
set -euo pipefail
unset ${!TP_@} ${!BUSBAR_@} ${!GIT_@} CONFORMANCE_SELECTION CONFORMANCE_SUITE
export TP_HOME="$CONFORMANCE_OUT/home" BUSBAR_BIN=/bin/sh
mkdir -p "$TP_HOME"
umask 022
. "$LIB/third-party-lib.sh"
"#;

/// What one script left behind: its exit, its evidence (null when not written) and its output.
struct Run {
    ok: bool,
    report: Value,
    verdict: Value,
    output: String,
}

fn evidence(path: &Path) -> Value {
    fs::read(path).map_or(Value::Null, |bytes| {
        serde_json::from_slice(&bytes).expect("the evidence is JSON")
    })
}

/// Runs the joined `parts` in bash after [`PRELUDE`], in an evidence directory named by `tag`.
fn run(tag: &str, parts: &[&str]) -> Run {
    let pid = std::process::id();
    let out = std::env::temp_dir().join(format!("plane-llm-l6-{tag}-{pid}"));
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).expect("the evidence directory");
    let done = Command::new("bash")
        .arg("-c")
        .arg([PRELUDE, &parts.join("\n")].concat())
        .env("LIB", conformance())
        .env("FIX", fixtures())
        .env("CONFORMANCE_OUT", &out)
        .output()
        .expect("bash runs");
    let report = evidence(&out.join("report.json"));
    let verdict = evidence(&out.join("verdict.json"));
    let _ = fs::remove_dir_all(&out);
    let stdout = String::from_utf8_lossy(&done.stdout);
    let stderr = String::from_utf8_lossy(&done.stderr);
    Run {
        ok: done.status.success(),
        report,
        verdict,
        output: format!("{stdout}{stderr}"),
    }
}

/// Runs a script that checks itself and exits non-zero when a check does not hold.
fn holds(tag: &str, parts: &[&str]) {
    let done = run(tag, parts);
    assert!(done.ok, "{tag}: {}", done.output);
}

/// Runs a whole launcher beside `stubs` as its library; `before` sets what the stubs read.
fn launch(tag: &str, file: &str, stubs: &str, before: &str) -> Run {
    let staged = format!(
        r#"
D="$CONFORMANCE_OUT/launch"
mkdir -p "$D"
cp "$LIB/{file}" "$D/{file}"
cat > "$D/third-party-lib.sh" << 'STUBS'
{stubs}
STUBS
bash "$D/{file}"
"#
    );
    run(tag, &[before, &staged])
}

/// The Anthropic launcher's tools and peers. The staged judge prints a clean session and then, on
/// the leg `$CRASHED` names, exits 2 as a second session that dies in collection does.
const ANTHROPIC_STUBS: &str = r#"
. "$LIB/third-party-lib.sh"
docker() { :; }
uv() { :; }
gunzip() { :; }
npm() {
  mkdir -p node_modules/.bin
  printf '#!/bin/sh\n' > node_modules/.bin/steady
  chmod +x node_modules/.bin/steady
}
ar_npmrc() { :; }
tp_registry() { :; }
tp_uv() { :; }
tp_wait_http() { :; }
tp_nginx_404() { :; }
tp_nginx() { TP_NGINX_LAST=stub; }
tp_engine() { :; }
tp_mint() { echo stub-caller-key; }
tp_source() {
  local s="$TP_HOME/sdk"
  mkdir -p "$s/scripts" "$s/src/anthropic/resources/messages"
  : > "$s/scripts/mock-lock.json"
  printf 'DEPRECATED_MODELS = {\n    "old-model": "a date",\n}\n' \
    > "$s/src/anthropic/resources/messages/messages.py"
  cat > "$s/scripts/test" << 'JUDGE'
#!/usr/bin/env bash
case "$TEST_API_BASE_URL" in
  *:18491) echo '=== 3 failed in 1.00s ==='; exit 1 ;;
  *:18492) leg=control ;;
  *) leg=subject ;;
esac
echo '=== 3 passed in 1.00s ==='
[ "$leg" != "$CRASHED" ] || exit 2
JUDGE
  chmod +x "$s/scripts/test"
  printf '%s\n' "$s"
}
"#;

#[test]
fn an_anthropic_leg_whose_judge_crashed_after_a_clean_session_is_not_a_pass() {
    let file = "third-party-anthropic.sh";
    let clean = launch("sdk-none", file, ANTHROPIC_STUBS, "export CRASHED=none");
    assert!(clean.ok, "{}", clean.output);
    assert_eq!(clean.verdict["status"], "pass", "{}", clean.output);

    let subject = launch(
        "sdk-subject",
        file,
        ANTHROPIC_STUBS,
        "export CRASHED=subject",
    );
    assert_ne!(subject.verdict["status"], "pass", "{}", subject.output);

    let control = launch(
        "sdk-control",
        file,
        ANTHROPIC_STUBS,
        "export CRASHED=control",
    );
    assert_ne!(control.verdict["status"], "pass", "{}", control.output);
    let state = &control.report["controls"]["control"];
    assert_ne!(state, "pass", "{}", control.output);
}

/// The OpenAI launcher's build, peers and engine. The staged tester replays each leg's captured
/// output; on the leg `$MISSING` names it stops before its summary, as a tester that died would.
const TESTER_STUBS: &str = r#"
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

#[test]
fn an_openai_leg_with_no_tester_summary_never_yields_a_pass() {
    for missing in ["none", "control", "negative"] {
        let done = launch(
            &format!("tester-{missing}"),
            "external-openai.sh",
            TESTER_STUBS,
            &format!("export CONFORMANCE_SELECTION=preset=full MISSING={missing}"),
        );
        let status = &done.verdict["status"];
        if missing == "none" {
            assert!(done.ok, "{}", done.output);
            assert_eq!(status, "pass", "{}", done.output);
        } else {
            assert!(!done.ok, "{missing}: exited 0: {}", done.output);
            assert_ne!(status, "pass", "{missing}: {}", done.output);
        }
    }
}

#[test]
fn the_cohere_leg_replaces_a_poetry_that_is_not_the_pinned_one() {
    let text = launcher("third-party-cohere.sh");
    let install = between(
        &text,
        "\nexport PATH=\"$TP_HOME/tools/bin",
        "\n( cd \"$SDK\" && poetry install",
    );
    let stale = r#"
B="$TP_HOME/tools/bin"
mkdir -p "$B"
printf '#!/bin/sh\necho "Poetry (version 1.8.0)"\n' > "$B/poetry"
cat > "$B/uv" << 'UV'
#!/bin/sh
case "$*" in *poetry==2.5.2*) ;; *) exit 1 ;; esac
printf '#!/bin/sh\necho "Poetry (version 2.5.2)"\n' > "$TP_HOME/tools/bin/poetry"
UV
chmod +x "$B/poetry" "$B/uv"
"#;
    let check = r#"
[ "$(poetry --version)" = "Poetry (version 2.5.2)" ] || { poetry --version >&2; exit 1; }
"#;
    holds("poetry", &[stale, install, check]);
}

// ------------------------------------------------------------------------------------------------
// The launchers' shared library
// ------------------------------------------------------------------------------------------------

#[test]
fn a_cached_checkout_with_a_staged_edit_is_refused() {
    let script = r#"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
d="$CONFORMANCE_OUT/checkout"
git init -q "$d"
echo pinned > "$d/case"
git -C "$d" add case
git -C "$d" -c user.name=fixture -c user.email=fixture@example.invalid commit -q -m pinned
s=$(git -C "$d" rev-parse HEAD)
( tp_stage_git "$d" unused "$s" )
echo edited > "$d/case"
if ( tp_stage_git "$d" unused "$s" ); then echo "an unstaged edit passed" >&2; exit 1; fi
git -C "$d" add case
if ( tp_stage_git "$d" unused "$s" ); then echo "a staged edit passed" >&2; exit 1; fi
"#;
    holds("staged-edit", &[script]);
}

#[test]
fn a_pack_or_subject_with_no_readable_digest_is_refused() {
    let script = r#"
w="$CONFORMANCE_OUT/w"
mkdir -p "$w" "$CONFORMANCE_OUT/companions"
echo subject > "$CONFORMANCE_OUT/subject"
echo pack > "$CONFORMANCE_OUT/pack.tar.gz"
subject=$(sha256sum "$CONFORMANCE_OUT/subject" | cut -c1-64)
pack=$(sha256sum "$CONFORMANCE_OUT/pack.tar.gz" | cut -c1-64)
BUSBAR_CONFORMANCE_SUBJECT="$CONFORMANCE_OUT/subject"
BUSBAR_CONFORMANCE_SUBJECT_PLUGIN="$CONFORMANCE_OUT/pack.tar.gz"
BUSBAR_CONFORMANCE_PLUGINS_DIR="$CONFORMANCE_OUT/companions"
staged() { # staged <subject digest> <pack digest>
  BUSBAR_CONFORMANCE_SUBJECT_SHA256=$1
  BUSBAR_CONFORMANCE_SUBJECT_PLUGIN_SHA256=$2
  ( tp_plugins "$w" )
}
staged "$subject" "$pack"
for bad in "" not-a-digest; do
  if staged "$subject" "$bad"; then echo "pack digest '$bad' passed" >&2; exit 1; fi
  if staged "$bad" "$pack"; then echo "subject digest '$bad' passed" >&2; exit 1; fi
done
"#;
    holds("digests", &[script]);
}

/// A `curl` that delivers the file `good` to its `-o` argument, and that file's digest in `$GOOD`.
const FETCH: &str = r#"
printf good > "$CONFORMANCE_OUT/good"
GOOD=$(sha256sum "$CONFORMANCE_OUT/good" | cut -c1-64)
curl() {
  local out=""
  while [ $# -gt 0 ]; do
    if [ "$1" = -o ]; then out=$2; fi
    shift
  done
  cp "$CONFORMANCE_OUT/good" "$out"
}
"#;

#[test]
fn a_tester_build_with_a_failed_step_is_never_marked_complete() {
    // `if ( ... )` turns errexit off inside, as the launchers' own `|| exit 1` does.
    let script = r#"
TP_BERANEKIO_SHA256=$GOOD
P="$CONFORMANCE_OUT/policy"
mkdir -p "$P/conformance/instruments"
docker() { :; }
tar() { [ "$FAILS" != tar ]; }
for FAILS in nothing tar manifest; do
  TP_HOME="$CONFORMANCE_OUT/home-$FAILS"
  printf '[ %s != manifest ]\n' "$FAILS" > "$P/conformance/instruments/manifest.sh"
  if ( tp_beranekio_build ); then built=yes; else built=no; fi
  if [ -e "$TP_HOME/beranekio/revision" ]; then marked=yes; else marked=no; fi
  want=no
  if [ "$FAILS" = nothing ]; then want=yes; fi
  [ "$built$marked" = "$want$want" ] \
    || { echo "failing $FAILS: built=$built marked=$marked" >&2; exit 1; }
done
"#;
    holds("build-steps", &[FETCH, script]);
}

#[test]
fn a_truncated_tester_archive_does_not_outlive_the_next_run() {
    // Fetching again at once and dropping the bad file for the run after are both sound.
    let script = r#"
TP_BERANEKIO_SHA256=$GOOD
P="$CONFORMANCE_OUT/policy"
mkdir -p "$P/conformance/instruments" "$TP_HOME/beranekio"
: > "$P/conformance/instruments/manifest.sh"
docker() { :; }
tar() { :; }
a="$TP_HOME/beranekio/beranekio-$TP_BERANEKIO_REF.tar.gz"
printf go > "$a"
( tp_beranekio_build ) || ( tp_beranekio_build )
cmp "$a" "$CONFORMANCE_OUT/good"
"#;
    holds("archive-cache", &[FETCH, script]);
}

// ------------------------------------------------------------------------------------------------
// The Open Responses launcher's staging
// ------------------------------------------------------------------------------------------------

#[test]
fn a_truncated_open_responses_archive_is_fetched_again() {
    let text = launcher("third-party-open-responses.sh");
    let fetch = between(&text, "\na=\"$O/", "\nif [ \"$(cat \"$O/revision\"");
    let cached = r#"
O="$CONFORMANCE_OUT/or" OR_REF=fixture OR_SHA256=$GOOD
mkdir -p "$O"
printf go > "$O/openresponses-$OR_REF.tar.gz"
"#;
    let check = r#"cmp "$a" "$CONFORMANCE_OUT/good""#;
    holds("or-archive", &[FETCH, cached, fetch, check]);
}

#[test]
fn a_truncated_bun_zip_is_fetched_again() {
    let text = launcher("third-party-open-responses.sh");
    let fetch = between(&text, "\nz=\"$O/", "\nif [ ! -x \"$O/bun");
    let cached = r#"
O="$CONFORMANCE_OUT/or" BUN_VERSION=1.4.2 BUN_ARCH=x64 BUN_DIR=bun-linux-x64 BUN_SHA256=$GOOD
mkdir -p "$O"
printf go > "$O/bun-$BUN_VERSION-linux-$BUN_ARCH.zip"
"#;
    let check = r#"cmp "$z" "$CONFORMANCE_OUT/good""#;
    holds("bun-zip", &[FETCH, cached, fetch, check]);
}

#[test]
fn a_new_bun_pin_replaces_the_unpacked_binary() {
    let text = launcher("third-party-open-responses.sh");
    let unpack = between(&text, "\nif [ ! -x \"$O/bun", "\nmkdir -p \"$O/home\"");
    let old = r#"
O="$CONFORMANCE_OUT/or" BUN_DIR=bun-linux-x64 BUN_SHA256=new z=unused
mkdir -p "$O/bun/$BUN_DIR"
printf old > "$O/bun/$BUN_DIR/bun"
chmod +x "$O/bun/$BUN_DIR/bun"
unzip() { mkdir -p "$O/bun/$BUN_DIR"; printf new > "$O/bun/$BUN_DIR/bun"; }
"#;
    let check = r#"
[ "$(cat "$O/bun/$BUN_DIR/bun")" = new ] || { echo "the old bun still runs" >&2; exit 1; }
"#;
    holds("bun-pin", &[old, unpack, check]);
}

// ------------------------------------------------------------------------------------------------
// The llm-comply launcher
// ------------------------------------------------------------------------------------------------

/// The state after the launcher's last leg: every negative leg red, and every subject leg with one
/// failed test that only a real model could pass.
const COMPLY_LEGS: &str = r#"
TP_SUITE=llm-comply LC_VERSION=0.5.0 LC_SHA256=fixture
FORMATS=(open-responses openai-chat anthropic google-genai google-interactions)
for f in "${FORMATS[@]}"; do
  v=${f//-/_}
  eval "subject_${v}_P=0 subject_${v}_F=1 subject_${v}_S=0 subject_${v}_T=1"
  eval "negative_${v}_P=0 negative_${v}_F=1 negative_${v}_S=0 negative_${v}_T=1"
  printf 'failed\ttool-calling\tno function call\n' > "$CONFORMANCE_OUT/subject-$f.tests.tsv"
done
"#;

/// The launcher's own reporting part over [`COMPLY_LEGS`] as `changed`.
fn comply(tag: &str, changed: &str) -> Run {
    let text = launcher("third-party-llm-comply.sh");
    let reporting = text.find("\n# blame: ").expect("the reporting part");
    run(tag, &[COMPLY_LEGS, changed, &text[reporting..]])
}

#[test]
fn llm_comply_reports_formats_with_no_failing_test() {
    let passing = r#"
for f in "${FORMATS[@]}"; do
  v=${f//-/_}
  eval "subject_${v}_P=1 subject_${v}_F=0"
  printf 'passed\tbasic\t\n' > "$CONFORMANCE_OUT/subject-$f.tests.tsv"
done
"#;
    let done = comply("comply-passing", passing);
    assert!(done.ok, "no evidence was written: {}", done.output);
    assert_eq!(done.report["passed"], 5);
    assert_eq!(done.report["failed"], 0);
    assert_eq!(done.verdict["status"], "not-run", "{}", done.output);
}

#[test]
fn llm_comply_names_a_negative_leg_that_ran_nothing() {
    let crashed = "negative_anthropic_F=0 negative_anthropic_T=0";
    let done = comply("comply-negative", crashed);
    let state = &done.report["controls"]["negative_control"];
    assert_eq!(state, "not-red", "{}", done.output);
    assert_eq!(done.verdict["status"], "fail", "{}", done.output);
}

#[test]
fn llm_comply_fails_a_subject_leg_that_ran_nothing() {
    let crashed = r#"
subject_anthropic_F=0 subject_anthropic_T=0
: > "$CONFORMANCE_OUT/subject-anthropic.tests.tsv"
"#;
    let done = comply("comply-empty", crashed);
    assert_eq!(done.verdict["status"], "fail", "{}", done.output);
}

#[test]
fn llm_comply_fails_on_a_wire_failure_and_only_on_that() {
    let wire = r#"
printf 'failed\tbasic-text\tHTTP 500\n' > "$CONFORMANCE_OUT/subject-anthropic.tests.tsv"
"#;
    let done = comply("comply-wire", wire);
    assert_eq!(done.report["failed"], 5, "{}", done.output);
    assert_eq!(done.verdict["status"], "fail", "{}", done.output);

    // A scripted upstream cannot satisfy these, so they are not the plane's failures.
    let model = comply("comply-model", "");
    assert_eq!(model.report["failed"], 5, "{}", model.output);
    assert_eq!(model.verdict["status"], "not-run", "{}", model.output);
}

#[test]
fn a_truncated_llm_comply_wheel_is_fetched_again() {
    let text = launcher("third-party-llm-comply.sh");
    let fetch = between(&text, "\nw=\"$L/", "\nif [ \"$(cat \"$L/revision\"");
    let cached = r#"
L="$CONFORMANCE_OUT/lc" LC_VERSION=0.5.0 LC_URL=stub LC_SHA256=$GOOD
mkdir -p "$L"
printf go > "$L/llm_comply-$LC_VERSION-py3-none-any.whl"
"#;
    let check = r#"cmp "$w" "$CONFORMANCE_OUT/good""#;
    holds("wheel", &[FETCH, cached, fetch, check]);
}

#[test]
fn every_llm_comply_install_is_fenced_in_time() {
    let text = launcher("third-party-llm-comply.sh").replace("\\\n", " ");
    let installs: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter(|line| line.contains("uv pip install"))
        .collect();
    assert!(!installs.is_empty(), "the launcher installs its judge");
    for line in installs {
        assert!(line.contains("--exclude-newer"), "unfenced: {line}");
    }
}
