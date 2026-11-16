#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
#
# The `llm-*` suites of testing/conformance/suites.tsv (llm-anthropic, llm-openai, llm-responses,
# llm-gemini, llm-bedrock, llm-cohere): busbar's LLM wire output judged against each vendor's PUBLISHED,
# machine-readable spec through this repo's OWN harness (testing/llm-conformance), in the three legs.
#
# ONE SHARED RUN, SIX VERDICTS. The first suite line of a check records the LLM wire cells of core's
# testing/shadow-oracle/cells.json (the `llm|*` ids this plane owns, below) and validates the recording; the
# other five read the result beside the verdicts. Nothing builds core (owner, 2026-11-14/15: plugins run
# against core's published binary):
#
#   1. CONTROL           testing/llm-conformance/selftest.sh: known-good vendor/1.5.5 fixtures validate
#   2. NEGATIVE CONTROL  the same selftest plants bad responses, streams and gaps; each MUST be refused
#   3. SUBJECT           core's PUBLISHED test-harness build (BUSBAR_TEST_HARNESS_BIN, fetched by plugin CI at
#                        .busbar-ref) with THIS checkout's plane cdylib, packed by ci/conformance.yml and signed
#                        with the job's throwaway key (BUSBAR_CONFORMANCE_SELF_PACK), dropped into plugins.dir and
#                        recorded by the shared oracle (BUSBAR_ORACLE_BIN: busbar-release's `busbar-oracle`,
#                        pinned by plugin CI) with `record --plugin`; every owed row must PASS, none may SKIP.
#                        The harness build trusts that key as first-party (BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY,
#                        handed to every boot by the oracle), so the plane gets the provider egress core grants
#                        first-party plugins only; an unsigned plane is refused it (HARNESS-SIGN, busbar-release
#                        !521). Core alone links no store and no secret module, so the oracle's config
#                        (`store: {module: memory}`, `{file: ...}` and `{env: ...}` secrets) also gets
#                        busbar-store-memory, busbar-secret-file and busbar-secret-env, dropped in the same way
#                        (testing/conformance/plugins; ci/conformance.yml provides each, signed with the same
#                        key, as BUSBAR_CONFORMANCE_PACK_<REPO>)
# A dialect is `pass` only when all three hold. A subject that cannot be packed, booted or recorded is `fail`
# (armed), never a skip.
#
# CORE-OWNED CELLS ARE QA's (owner Q2, 2026-11-15: no duplicate checks between dev and qa). The cells whose
# outcome is decided by core, not by this plane's wire, are neither recorded nor owed here: QA_OUTCOMES below
# (budget kernel: over_budget, over_budget_total; key scope: out_of_scope; auth chain: unauthenticated;
# routing and cooldown: upstream_down). They run in busbar-release ci/qa.yml (the oracle, on the drop set).
# Every other llm cell (the ok*, malformed and stream_upstream_* wire shapes) is owed.
#
# Env: CONFORMANCE_SUITE, CONFORMANCE_OUT (plugin CI sets both per line), BUSBAR_TEST_HARNESS_BIN,
# BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY, BUSBAR_CONFORMANCE_SELF_PACK, BUSBAR_ORACLE_BIN, BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY,
# BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE, BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV, BUSBAR_CHECKOUT (core at
# .busbar-ref: the cell universe and the shared verdict the harness reads).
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
# The outcomes core decides (see the header): recorded and judged by qa.yml, not here.
QA_OUTCOMES="over_budget over_budget_total out_of_scope unauthenticated upstream_down"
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
  # The subject's inputs: plugin CI exports core's published test-harness build (.busbar-ref) and the job's
  # first-party key, this plane's harness-signed pack (this workspace's build), the pinned oracle and core's
  # checkout. Any one missing is a FAILURE. Without the harness build no cell can pass (core refuses an
  # unsigned plane its provider egress), so that is said first, not left to surface as an egress refusal.
  [ -n "$fail" ] || [ -f "${BUSBAR_TEST_HARNESS_BIN:-}" ] \
    || fail="BUSBAR_TEST_HARNESS_BIN names no file: core at .busbar-ref has no harness build (busbar-testharness-x86_64, published by core's dev pipeline since busbar-release HARNESS-SIGN !521), so this plane cannot be first-party and gets no provider egress"
  [ -n "$fail" ] || [ -n "${BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY:-}" ] \
    || fail="BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY is empty (ci/conformance.yml exports the job key's public half beside BUSBAR_TEST_HARNESS_BIN)"
  for v in BUSBAR_CONFORMANCE_SELF_PACK BUSBAR_ORACLE_BIN; do
    [ -n "$fail" ] || [ -f "${!v:-}" ] || fail="$v names no file (plugin CI exports it: this plane's harness-signed pack, the pinned busbar-oracle; the conformance job log says why a self pack was not made)"
  done
  # The store and secret module the oracle's config names, packed by ci/conformance.yml from their newest
  # green dev packages (testing/conformance/plugins).
  for v in BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV BUSBAR_CONFORMANCE_PACK_BUSBAR_TRANSPORT_HTTP; do
    [ -n "$fail" ] || [ -f "${!v:-}" ] || fail="$v names no file (ci/conformance.yml provides it for testing/conformance/plugins; see ci-reports/conformance-plugins.json)"
  done
  [ -n "$fail" ] || [ -f "${BUSBAR_CHECKOUT:-}/testing/shadow-oracle/cells.json" ] \
    || fail="BUSBAR_CHECKOUT names no core checkout holding testing/shadow-oracle/cells.json (plugin CI exports core at .busbar-ref)"

  # The cells this plane owns: core's cell universe without the QA_OUTCOMES llm cells. The recorder's id
  # filter and the harness's owed set (run.sh --cells) are both derived from this one file.
  local cells="$S/cells-dev.json" kept=""
  if [ -z "$fail" ]; then
    rm -rf "$S"; mkdir -p "$S"
    jq --arg qa "$QA_OUTCOMES" '($qa | split(" ")) as $q
        | .cells |= map(select(.family != "llm.wire" or ((.outcome // "") as $o | $q | index($o) | not)))' \
      "$BUSBAR_CHECKOUT/testing/shadow-oracle/cells.json" >"$cells" 2>"$D/cells.log" \
      && kept="$(jq -r '[.cells[] | select(.family == "llm.wire") | .outcome] | unique | join("|")' "$cells" 2>>"$D/cells.log")" \
      || fail="the plane's cell set could not be cut from core's cells.json (see cells.log)"
    [ -n "$fail" ] || [ -n "$kept" ] || fail="core's cells.json at .busbar-ref has no llm cell outside QA_OUTCOMES"
    [ -n "$fail" ] || say "cells: $(jq '[.cells[] | select(.family == "llm.wire")] | length' "$cells") llm cells owned here; core-owned outcomes left to qa.yml: $QA_OUTCOMES"
  fi
  if [ -z "$fail" ] && [ -z "${CONFORMANCE_CAPABILITIES+x}" ]; then
    llm_python "$repo" "$TGT" >"$D/venv.log" 2>&1 || fail="the hash-pinned python environment could not be built (see venv.log)"
  fi

  # This plane's cdylib as ci/conformance.yml packed and harness-signed it (kind, alias and declares from
  # core's pin vector). The oracle leaves a signed archive signed and pins it by its sha256, as an operator
  # pins a dropped-in plane.
  local archive="${BUSBAR_CONFORMANCE_SELF_PACK:-}"
  [ -n "$fail" ] || say "subject: core harness build $(sha <"$BUSBAR_TEST_HARNESS_BIN" | cut -c1-16) + $(basename "$archive") $(sha <"$archive" | cut -c1-16) + busbar-store-memory $(sha <"$BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY" | cut -c1-16) + busbar-secret-file $(sha <"$BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE" | cut -c1-16) + busbar-secret-env $(sha <"$BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV" | cut -c1-16)"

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
    "$BUSBAR_ORACLE_BIN" record --busbar-repo "$BUSBAR_CHECKOUT" --candidate-bin "$BUSBAR_TEST_HARNESS_BIN" \
      --plugin "$archive" --plugin "$BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY" \
      --plugin "$BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE" --plugin "$BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV" \
      --plugin "$BUSBAR_CONFORMANCE_PACK_BUSBAR_TRANSPORT_HTTP" \
      --family llm --filter "^llm\\|.*\\|($kept)(@[^|]*)?\$" \
      --work-dir "$S/oracle" --out-dir "$D/recording" >"$D/record.log" 2>&1 || rec_rc=$?
    tail -n 3 "$D/record.log" >&2
    # The host's own words: each boot's busbar.log and the config it was brought to (the scratch dir under
    # the target dir is not kept as evidence).
    find "$S/oracle" \( -name busbar.log -o -name config.yaml \) -type f 2>/dev/null | head -n 8 | while IFS= read -r f; do
      printf '== %s\n' "${f#"$S/oracle/"}"; tail -n 40 "$f"
    done >"$D/oracle-boot.log"
    if [ "$rec_rc" -ne 0 ]; then
      fail="the oracle could not record the published host (exit $rec_rc): $(grep -m1 'RECORD FAILED' "$D/record.log" | cut -c1-400) (see record.log)"
    else
      failed="$(grep -c '^FAIL ' "$D/record.log")"
      [ "$failed" = 0 ] || fail="the oracle recorded no bytes for $failed llm cell(s) on the published host, e.g. $(grep -m1 '^FAIL ' "$D/record.log" | cut -c1-400) (see record.log)"
    fi
  fi
  if [ -z "$fail" ]; then
    say "=== subject: validate against the published specs"
    bash "$H/run.sh" --recording "$D/recording" --out "$D/out" --cells "$cells" >"$D/run.log" 2>&1 || run_rc=$?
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
for f in cells.log pack.log selftest.log record.log oracle-boot.log run.log venv.log vendor.log out/report.md out/ledger.tsv shared.json recording/published-host.tsv; do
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
