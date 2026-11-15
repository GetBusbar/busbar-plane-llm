#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
#
# The `llm-*` suites of testing/conformance/suites.tsv (llm-anthropic, llm-openai, llm-responses,
# llm-gemini, llm-bedrock, llm-cohere): busbar's LLM wire output judged against each vendor's PUBLISHED,
# machine-readable spec through this repo's OWN harness (testing/llm-conformance), in the three legs.
#
# ONE SHARED RUN, SIX VERDICTS. The first suite line of a check records the LLM wire cells of core's
# testing/shadow-oracle/cells.json (the `llm|*` ids, 196 cells) and validates the recording; the other five
# read the result beside the verdicts. Nothing builds core (owner, 2026-11-14/15: plugins run against core's
# published binary):
#
#   1. CONTROL           testing/llm-conformance/selftest.sh: known-good vendor/1.5.5 fixtures validate
#   2. NEGATIVE CONTROL  the same selftest plants bad responses, streams and gaps; each MUST be refused
#   3. SUBJECT           core's PUBLISHED binary (BUSBAR_BIN, fetched by plugin CI at .busbar-ref) with THIS
#                        checkout's plane cdylib (BUSBAR_GOVERNANCE_TEST_PLANE_PLUGIN) packed by core's published
#                        packer (BUSBAR_PLUGIN_PACK_BIN) and dropped into plugins.dir, recorded by the shared
#                        oracle (BUSBAR_ORACLE_BIN: busbar-release's `busbar-oracle`, pinned by plugin CI)
#                        with `record --plugin`; every owed row must PASS, none may SKIP
# A dialect is `pass` only when all three hold. A subject that cannot be packed, booted or recorded is `fail`
# (armed), never a skip.
#
# Env: CONFORMANCE_SUITE, CONFORMANCE_OUT (plugin CI sets both per line), BUSBAR_BIN, BUSBAR_PLUGIN_PACK_BIN,
# BUSBAR_GOVERNANCE_TEST_PLANE_PLUGIN, BUSBAR_ORACLE_BIN, BUSBAR_CHECKOUT (core at .busbar-ref: the cell
# universe and the shared verdict the harness reads).
# Needs: python3 (controller-installed or a hash-pinned venv) for the harness, curl.
set -uo pipefail
: "${CONFORMANCE_SUITE:?}" "${CONFORMANCE_OUT:?}"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
H="$repo/testing/llm-conformance"
TGT="${CARGO_TARGET_DIR:-$repo/target}"
say() { printf 'llm: %s\n' "$*" >&2; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1; else shasum -a 256 | cut -d' ' -f1; fi; }

dialect="${CONFORMANCE_SUITE#llm-}"
case "$dialect" in anthropic|openai|responses|gemini|bedrock|cohere) ;; *) say "unknown suite $CONFORMANCE_SUITE"; exit 2 ;; esac

# The shared run's evidence lives beside the verdicts (one check run makes it once); its scratch (the oracle's
# work dirs and the packed archive) lives under the target dir.
D="$(dirname "$CONFORMANCE_OUT")/llm-run"
S="$TGT/llm-conformance/published-host"
# shellcheck source=testing/conformance/python.sh
. "$repo/testing/conformance/python.sh"

# Even a completed shared run cannot hide a missing or changed isolated runtime.
runtime_fail=""
if [ -n "${CONFORMANCE_CAPABILITIES+x}" ]; then
  mkdir -p "$D"
  llm_python "$repo" "$TGT" >"$D/venv.log" 2>&1 || runtime_fail="the pinned installed Python environment is unavailable (see venv.log)"
  if [ -z "$runtime_fail" ]; then
    bash "$H/vendor.sh" --check >"$D/vendor.log" 2>&1 \
      || runtime_fail="the pinned offline spec cache is incomplete (see vendor.log)"
  fi
fi

# ── the shared run ───────────────────────────────────────────────────────────────────────────────
shared_run() {
  local fail="$runtime_fail" v
  # The subject's inputs: plugin CI exports the published binary and packer (.busbar-ref), this plane's
  # cdylib (this workspace's build), the pinned oracle and core's checkout. Any one missing is a FAILURE.
  for v in BUSBAR_BIN BUSBAR_PLUGIN_PACK_BIN BUSBAR_GOVERNANCE_TEST_PLANE_PLUGIN BUSBAR_ORACLE_BIN; do
    [ -n "$fail" ] || [ -f "${!v:-}" ] || fail="$v names no file (plugin CI exports it: core's published binary and packer at .busbar-ref, this plane's cdylib, the pinned busbar-oracle)"
  done
  [ -n "$fail" ] || [ -f "${BUSBAR_CHECKOUT:-}/testing/shadow-oracle/cells.json" ] \
    || fail="BUSBAR_CHECKOUT names no core checkout holding testing/shadow-oracle/cells.json (plugin CI exports core at .busbar-ref)"
  if [ -z "$fail" ] && [ -z "${CONFORMANCE_CAPABILITIES+x}" ]; then
    llm_python "$repo" "$TGT" >"$D/venv.log" 2>&1 || fail="the hash-pinned python environment could not be built (see venv.log)"
  fi

  # This plane's cdylib packed unsigned by core's own packer (dev only: the oracle admits it under
  # plugins.trust.allow_unsigned and pins the archive by its sha256, as an operator pins a dropped-in plane).
  local archive="$S/busbar-plane-llm.tar.gz"
  if [ -z "$fail" ]; then
    rm -rf "$S"; mkdir -p "$S"
    env -u BUSBAR_SIGN_KEY "$BUSBAR_PLUGIN_PACK_BIN" pack --lib "$BUSBAR_GOVERNANCE_TEST_PLANE_PLUGIN" \
      --name busbar-plane-llm --alias llm --kind plane \
      --version "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/plane-llm-plugin/Cargo.toml" | head -n 1)" \
      --publisher busbar --description "llm plane wire conformance subject" --license Apache-2.0 \
      --out "$archive" --allow-unsigned >"$D/pack.log" 2>&1 \
      || fail="the published packer could not pack this plane's cdylib: $(tail -n 3 "$D/pack.log" | tr '\n' ' ')"
  fi
  [ -n "$fail" ] || say "subject: core $(sha <"$BUSBAR_BIN" | cut -c1-16) + busbar-plane-llm.tar.gz $(sha <"$archive" | cut -c1-16)"

  # 1+2. CONTROL and NEGATIVE CONTROL: the harness's own selftest (BUSBAR_CHECKOUT supplies the shared verdict).
  local st_rc=0
  if [ -z "$fail" ]; then
    say "=== control and negative control: selftest.sh"
    bash "$H/selftest.sh" >"$D/selftest.log" 2>&1 || st_rc=$?
    grep -vE '^PASS' "$D/selftest.log" | head -60 >&2
  fi

  # 3. SUBJECT: the shared oracle records the published host, then the harness validates its wire.
  local rec_rc=0 run_rc=0 failed
  if [ -z "$fail" ]; then
    say "=== subject: record the llm wire cells on the published host"
    "$BUSBAR_ORACLE_BIN" record --busbar-repo "$BUSBAR_CHECKOUT" --candidate-bin "$BUSBAR_BIN" \
      --plugin "$archive" --family llm --filter '^llm\|' \
      --work-dir "$S/oracle" --out-dir "$D/recording" >"$D/record.log" 2>&1 || rec_rc=$?
    tail -n 3 "$D/record.log" >&2
    if [ "$rec_rc" -ne 0 ]; then
      fail="the oracle could not record the published host (exit $rec_rc): $(grep -m1 'RECORD FAILED' "$D/record.log" | cut -c1-400) (see record.log)"
    else
      failed="$(grep -c '^FAIL ' "$D/record.log")"
      [ "$failed" = 0 ] || fail="the oracle recorded no bytes for $failed llm cell(s) on the published host, e.g. $(grep -m1 '^FAIL ' "$D/record.log" | cut -c1-400) (see record.log)"
    fi
  fi
  if [ -z "$fail" ]; then
    say "=== subject: validate against the published specs"
    bash "$H/run.sh" --recording "$D/recording" --out "$D/out" >"$D/run.log" 2>&1 || run_rc=$?
    tail -12 "$D/run.log" >&2
  fi
  # shared.json: the reason is one line of plain text (JSON-escaping is not needed once quotes,
  # backslashes and control characters are gone).
  fail="$(printf '%s' "$fail" | tr -d '\000-\037' | tr '"\\' "' ")"
  printf '{"fail": "%s", "selftest_rc": %d, "run_rc": %d}\n' "$fail" "$st_rc" "$run_rc" >"$D/shared.json"
}

# This check run made the shared run already when its ledger is beside the verdicts (the other five lines).
if [ -z "$runtime_fail" ] && [ -s "$D/shared.json" ]; then
  say "shared run already made at $D"
else
  rm -rf "$D/recording" "$D/out" "$D/shared.json"; mkdir -p "$D"
  shared_run
fi

# ── this suite's verdict, from the shared ledger ─────────────────────────────────────────────────
# The evidence this suite's verdict rests on, kept with the check's outputs (conformance/<id>/).
for f in pack.log selftest.log record.log run.log venv.log vendor.log out/report.md out/ledger.tsv shared.json recording/published-host.tsv; do
  if [ -f "$D/$f" ]; then
    cat "$D/$f" > "$CONFORMANCE_OUT/$(basename "$f")" 2>/dev/null || true
  fi
done
python3 -I - "$dialect" "$D" "$H/spec-digests.tsv" "$CONFORMANCE_OUT/verdict.json" <<'PY'
import json, os, sys
dialect, D, digests, out = sys.argv[1:5]
SPEC = {"openai": "openai", "responses": "openai", "anthropic": "anthropic", "gemini": "gemini",
        "bedrock": "bedrock", "cohere": "cohere"}[dialect]
STANDARD = {
    "anthropic": "Anthropic Messages API (/v1/messages), the OpenAPI document Anthropic publishes",
    "openai": "OpenAI Chat Completions API (/chat/completions), the openai-openapi document",
    "responses": "OpenAI Responses API (/responses), the openai-openapi document",
    "gemini": "Google Gemini generateContent API, the generativelanguage v1beta discovery document",
    "bedrock": "AWS Bedrock Runtime Converse/ConverseStream, botocore service-2.json",
    "cohere": "Cohere Chat API v2 (/v2/chat), the cohere-openapi document",
}[dialect]
spec_version = SPEC
for ln in open(digests):
    p = ln.rstrip("\n").split("\t")
    if len(p) >= 4 and p[0] == SPEC and not ln.startswith("#"):
        spec_version = f"{SPEC}@sha256:{p[2]}"
v = {"suite": "llm-" + dialect, "armed": True, "standard": STANDARD,
     "plan": "Validate busbar's recorded wire for this ingress dialect (requests, JSON and SSE/event-stream "
             "responses, error bodies) against the vendor's published spec; controls: harness selftest "
             "(known-good fixtures validate, planted bad responses are refused)",
     "spec_version": spec_version}

def finish(status, reason):
    v["status"] = status
    v["reason"] = reason
    json.dump(v, open(out, "w"), indent=2); open(out, "a").write("\n")
    print(json.dumps(v)); sys.exit(0 if status == "pass" else 1)

sh = json.load(open(os.path.join(D, "shared.json")))
if sh["fail"]:
    finish("fail", sh["fail"])
if sh["selftest_rc"] != 0:
    finish("fail", f"the control / negative control (testing/llm-conformance/selftest.sh) failed (exit {sh['selftest_rc']}); no subject verdict counts (see selftest.log)")

OUT = os.path.join(D, "out")
try:
    rows = [ln.rstrip("\n").split("\t") for ln in open(os.path.join(OUT, "ledger.tsv")) if ln.strip()]
    owed_all = [ln.strip() for ln in open(os.path.join(OUT, "owed-all.txt")) if ln.strip()]
except OSError as e:
    finish("fail", f"the validation wrote no ledger ({e}); run.sh exit {sh['run_rc']} (see run.log)")
if not rows:
    finish("fail", "zero rows: nothing was judged (see run.log)")

pre = f"llm|{dialect}|"
owed = [i for i in owed_all if i.startswith(pre)]
mine = {}
for r in rows:
    if r[0].startswith(pre):
        mine.setdefault(r[0], r)
problems = []
if not owed:
    problems.append(f"no row is owed for {dialect} (the cell universe lists none)")
missing = [i for i in owed if i not in mine]
if missing:
    problems.append(f"{len(missing)} owed id(s) with no row, e.g. {missing[0]}")
fails = [r for r in mine.values() if r[1] == "FAIL"]
skips = [r for r in mine.values() if r[1] == "SKIP"]
other = [r for r in mine.values() if r[1] not in ("PASS", "FAIL", "SKIP")]
def brief(r):
    return f"{r[0]}: {(r[3] if len(r) > 3 and r[3] else r[2])[:240]}"
if fails:
    problems.append(f"{len(fails)} row(s) violate the spec, e.g. " + " || ".join(brief(r) for r in fails[:3]))
if skips:
    problems.append(f"{len(skips)} named gap(s) (SKIP, never a pass; owner rule 22 allows none), e.g. " + " || ".join(brief(r) for r in skips[:3]))
if other:
    problems.append(f"{len(other)} row(s) with an unknown status")
gate = [r for r in rows if r[0] == "gate|llm-conformance|named-gaps"]
if not gate or gate[0][1] != "PASS":
    problems.append("the named-gaps reconciliation did not pass: " + (gate[0][3] if gate and len(gate[0]) > 3 else "no row"))
if os.path.exists(os.path.join(OUT, "stale-gaps.txt")) and os.path.getsize(os.path.join(OUT, "stale-gaps.txt")):
    problems.append("named-gaps.json has stale entries")
if problems:
    finish("fail", "; ".join(problems))
finish("pass", f"{len(mine)} rows PASS (every owed request and response row for {dialect}), 0 named gaps; "
               f"control and negative control held")
PY
