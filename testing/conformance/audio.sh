#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
#
# The one-shot audio suites of testing/conformance/suites.tsv: `audio.sh transcribe` (voice-transcribe,
# OpenAI `POST /v1/audio/transcriptions`) and `audio.sh tts` (voice-tts, OpenAI `POST /v1/audio/speech`).
# busbar serves both through this plane (the openai codec's TRANSCRIPTION and SPEECH operations); the
# streaming plane serves no one-shot route. Tier spec-conformant: no vendor kit exists, so the suite holds
# BOTH sides of busbar's wire to the OpenAI OpenAPI document this repo already pins
# (testing/llm-conformance/spec-digests.tsv), with the llm harness's own schema checker.
#
# THE THREE LEGS (testing/audio-conformance/judge.py):
#   control           known-good captures (the spec's shapes on both sides) PASS every assertion
#   negative control  each planted defect (a form without the file, a field the spec does not declare,
#                     truncated audio, an error body missing what ErrorResponse requires, a provider
#                     reached by an unauthenticated call, ...) MUST be refused by the assertion it targets
#   subject           core's PUBLISHED test-harness build (BUSBAR_TEST_HARNESS_BIN, fetched by plugin CI at
#                     .busbar-ref) with THIS checkout's plane cdylib, packed by ci/conformance.yml and signed with
#                     the job's throwaway key (BUSBAR_CONFORMANCE_SELF_PACK), dropped into plugins.dir and booted
#                     with BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY, so the plane is first-party and gets its provider
#                     egress (an unsigned plane is refused it; HARNESS-SIGN, busbar-release !521); nothing builds core.
#                     Booted with one openai provider (the recording mock, testing/audio-conformance/mock.py)
#                     and the keys auth chain, on busbar-store-memory, busbar-secret-file and busbar-secret-env
#                     dropped in beside it (testing/conformance/plugins); per op three cases: `ok`, `error` (the
#                     provider answers 400), `unauthenticated` (no busbar key)
# `pass` only when all three hold. A subject that cannot be packed or booted is `fail` (armed).
#
# The subject run is done ONCE per check into a cache beside the verdicts; each suite judges its op.
set -uo pipefail
op="${1:?usage: audio.sh transcribe|tts}"
case "$op" in transcribe|tts) ;; *) echo "audio.sh: unknown op $op" >&2; exit 2 ;; esac
: "${CONFORMANCE_SUITE:?}" "${CONFORMANCE_OUT:?}"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
A="$repo/testing/audio-conformance"
H="$repo/testing/llm-conformance"
TGT="${CARGO_TARGET_DIR:-$repo/target}"
run="$(dirname "$CONFORMANCE_OUT")/audio-run"
if [ -z "${CONFORMANCE_CAPABILITIES+x}" ]; then
  export BUSBAR_LLM_SPEC_CACHE="${BUSBAR_LLM_SPEC_CACHE:-$TGT/llm-conformance/spec-cache}"
fi
say() { printf 'audio: %s\n' "$*" >&2; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum | cut -d' ' -f1; else shasum -a 256 | cut -d' ' -f1; fi; }
port() { python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'; }
# shellcheck source=testing/conformance/python.sh
. "$repo/testing/conformance/python.sh"

runtime_fail=""
if [ -n "${CONFORMANCE_CAPABILITIES+x}" ]; then
  llm_python "$repo" "$TGT" >"$CONFORMANCE_OUT/python.log" 2>&1 || runtime_fail="the pinned installed Python environment is unavailable (see python.log)"
  if [ -z "$runtime_fail" ]; then
    bash "$H/vendor.sh" --check >"$CONFORMANCE_OUT/vendor.log" 2>&1 \
      || runtime_fail="the pinned offline spec cache is incomplete (see vendor.log)"
  fi
fi

subject_run() {
  local fail="$runtime_fail"
  if [ -z "$fail" ] && [ -z "${CONFORMANCE_CAPABILITIES+x}" ]; then
    llm_python "$repo" "$TGT" >"$run/venv.log" 2>&1 || fail="the pinned python environment is unavailable (see venv.log)"
  fi
  printf '%s\n' "${LLM_CONFORMANCE_RUNTIME_PYTHON:-/usr/bin/python3}" >"$run/python"
  [ -n "$fail" ] || bash "$H/vendor.sh" >"$run/vendor.log" 2>&1 || fail="the pinned specs could not be vendored (see vendor.log)"

  # the subject: core's published test-harness build with this checkout's harness-signed plane dropped in.
  # Plugin CI exports the build at .busbar-ref, the job's first-party key and the self pack (this
  # workspace's build); any one missing is a FAILURE, never a skip. Without the harness build the plane is
  # refused its provider egress, so that is said first.
  local bin="${BUSBAR_TEST_HARNESS_BIN:-}" self="${BUSBAR_CONFORMANCE_SELF_PACK:-}" v
  local fpk="${BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY:-}"
  local W="$run/boot" pin=""
  [ -n "$fail" ] || [ -f "$bin" ] \
    || fail="BUSBAR_TEST_HARNESS_BIN names no file: core at .busbar-ref has no harness build (busbar-testharness-x86_64, published by core's dev pipeline since busbar-release HARNESS-SIGN !521), so this plane cannot be first-party and gets no provider egress"
  [ -n "$fail" ] || [ -n "$fpk" ] \
    || fail="BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY is empty (ci/conformance.yml exports the job key's public half beside BUSBAR_TEST_HARNESS_BIN)"
  [ -n "$fail" ] || [ -f "$self" ] \
    || fail="BUSBAR_CONFORMANCE_SELF_PACK names no file (ci/conformance.yml packs and signs this plane's cdylib; its log says why it did not)"
  # Core alone links no store and no secret module: the boot config's `store: { module: memory }` and
  # `{ file: ... }` signing key and `{ env: ... }` provider key need busbar-store-memory, busbar-secret-file and
  # busbar-secret-env, packed by ci/conformance.yml from their newest green dev packages
  # (testing/conformance/plugins) and dropped in beside this plane.
  local mem="${BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY:-}" sfile="${BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE:-}"
  local senv="${BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV:-}" mem_pin="" sfile_pin="" senv_pin=""
  local transport="${BUSBAR_CONFORMANCE_PACK_BUSBAR_TRANSPORT_HTTP:-}" transport_pin=""
  for v in BUSBAR_CONFORMANCE_PACK_BUSBAR_STORE_MEMORY BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_FILE BUSBAR_CONFORMANCE_PACK_BUSBAR_SECRET_ENV BUSBAR_CONFORMANCE_PACK_BUSBAR_TRANSPORT_HTTP; do
    [ -n "$fail" ] || [ -f "${!v:-}" ] || fail="$v names no file (ci/conformance.yml provides it for testing/conformance/plugins; see ci-reports/conformance-plugins.json)"
  done
  # Every pack is signed with the job's key (first-party to the harness build, so no allow_unsigned: a bad
  # signature is a refusal) and pinned by the archive's sha256, as an operator pins a dropped-in plane
  # (docs/plugins.md, bootstrap pins).
  if [ -z "$fail" ]; then
    mkdir -p "$W/plugins"
    cp "$self" "$W/plugins/busbar-plane-llm.tar.gz" \
      || fail="this plane's self pack could not be dropped into $W/plugins"
  fi
  if [ -z "$fail" ]; then
    cp "$mem" "$W/plugins/busbar-store-memory.tar.gz" && cp "$sfile" "$W/plugins/busbar-secret-file.tar.gz" \
      && cp "$senv" "$W/plugins/busbar-secret-env.tar.gz" \
      && cp "$transport" "$W/plugins/busbar-transport-http.tar.gz" \
      || fail="the store and secret packs could not be dropped into $W/plugins"
  fi
  [ -n "$fail" ] || pin="$(sha <"$W/plugins/busbar-plane-llm.tar.gz")"
  [ -n "$fail" ] || { mem_pin="$(sha <"$W/plugins/busbar-store-memory.tar.gz")"; sfile_pin="$(sha <"$W/plugins/busbar-secret-file.tar.gz")"
    senv_pin="$(sha <"$W/plugins/busbar-secret-env.tar.gz")"
    transport_pin="$(sha <"$W/plugins/busbar-transport-http.tar.gz")"; }

  # the boot: one openai provider (the recording mock), one model, the keys auth chain, the memory store, the
  # file secret module and core's open admin chain on loopback (no admin-auth plugin: a plugin is tested alone), written in
  # the 1.5.5 grammar every operator's config starts from and brought to this build's grammar by the
  # build's own `--migrate-config` when it refuses it (as an upgrading operator does)
  local L Ad M mpid="" bpid=""
  local benv=(BUSBAR_CONFIG="$W/config.yaml" AUDIO_UPSTREAM_KEY=unused BUSBAR_STATE_FILE= BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY="$fpk")
  if [ -z "$fail" ]; then
    mkdir -p "$W"; L="$(port)"; Ad="$(port)"; M="$(port)"
    echo ok >"$run/mode"; : >"$run/upstream.jsonl"
    "$(cat "$run/python")" -I "$A/mock.py" "$M" "$run/upstream.jsonl" "$run/mode" >"$run/mock.log" 2>&1 & mpid=$!
    "$bin" --generate-signing-key >"$W/signing.key" 2>"$run/config.log" && [ -s "$W/signing.key" ] || fail="busbar could not generate a signing key (see config.log)"
    printf 'openai:\n  protocol: openai\n  base_url: "http://127.0.0.1:%s"\n' "$M" >"$W/providers.yaml"
    cat >"$W/config.yaml" <<YAML
listen: "127.0.0.1:$L"
admin_listen: "127.0.0.1:$Ad"
admin_require_mtls: false
store: { module: memory }
advanced:
  allow_destinations: ["127.0.0.1"]   # the provider is the loopback mock (the destination guard's documented exception)
plugins:
  enabled: true
  dir: "$W/plugins"
  fetch:
    - url: "https://plugins.example/busbar-plane-llm.tar.gz"
      sha256: "$pin"
    - url: "https://plugins.example/busbar-store-memory.tar.gz"
      sha256: "$mem_pin"
    - url: "https://plugins.example/busbar-secret-file.tar.gz"
      sha256: "$sfile_pin"
    - url: "https://plugins.example/busbar-secret-env.tar.gz"
      sha256: "$senv_pin"
    - url: "https://plugins.example/busbar-transport-http.tar.gz"
      sha256: "$transport_pin"
auth:
  chain:
    - keys
  signing_key: { file: "$W/signing.key" }
  admin_auth: []
groups:
  conformance:
    limits:
      - { requests: 100000, per: day }
providers:
  openai:
    api_key: { env: AUDIO_UPSTREAM_KEY }
models:
  m-openai-chat:
    provider: openai
pools:
  audio:
    members:
      - model: m-openai-chat
YAML
  fi
  if [ -z "$fail" ] && ! (cd "$W" && env "${benv[@]}" "$bin" --validate) >"$run/validate.log" 2>&1; then
    "$bin" --migrate-config "$W/config.yaml" >"$W/config.migrated" 2>>"$run/validate.log" && [ -s "$W/config.migrated" ] \
      && cp "$W/config.yaml" "$W/config.1.5.5.yaml" && mv "$W/config.migrated" "$W/config.yaml"
    (cd "$W" && env "${benv[@]}" "$bin" --validate) >>"$run/validate.log" 2>&1 \
      || fail="busbar refuses the boot config, migrated or not: $(grep -v '^\s*$' "$run/validate.log" | tail -n 6 | tr '\n' ' ' | cut -c1-600)"
  fi
  if [ -z "$fail" ]; then
    (cd "$W" && exec env "${benv[@]}" RUST_LOG=warn "$bin" </dev/null >"$run/busbar.log" 2>&1) & bpid=$!
    local i=0
    while [ $i -lt 400 ]; do
      curl -fsS -m 1 -o /dev/null "http://127.0.0.1:$L/healthz" 2>/dev/null && break
      kill -0 "$bpid" 2>/dev/null || break
      sleep 0.05; i=$((i + 1))
    done
    curl -fsS -m 1 -o /dev/null "http://127.0.0.1:$L/healthz" 2>/dev/null \
      || fail="busbar did not come up: $(tail -n 4 "$run/busbar.log" | tr '\n' ' ' | cut -c1-400)"
  fi
  local ORACLE_TOKEN_OK=""
  if [ -z "$fail" ]; then
    curl -sS -m 10 -X POST "http://127.0.0.1:$Ad/api/v1/admin/keys" \
      -H 'Content-Type: application/json' -d '{"name":"audio-conformance","group":"conformance"}' >"$run/mint.json" 2>>"$run/config.log"
    ORACLE_TOKEN_OK="$(python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get("token") or "")' "$run/mint.json" 2>/dev/null)"
    [ -n "$ORACLE_TOKEN_OK" ] || fail="the admin API minted no key: $(head -c 300 "$run/mint.json")"
  fi
  if [ -z "$fail" ]; then
    local py; py="$(cat "$run/python")"
    capture() { # capture <op> <case> <mode> <auth: yes|no>
      local d="$run/$1/$2" url auth=()
      mkdir -p "$d"; echo "$3" >"$run/mode"; : >"$run/upstream.jsonl"
      [ "$4" = yes ] && auth=(-H "Authorization: Bearer $ORACLE_TOKEN_OK")
      "$py" -I -c 'import sys; sys.path.insert(0, sys.argv[1]); import judge, json
op, out = sys.argv[2], sys.argv[3]
if op == "transcribe":
    open(out + "/sent", "wb").write(judge.WAV); a = json.dumps({"text": judge.TEXT}).encode()
else:
    open(out + "/sent", "w").write(json.dumps({"model": "m-openai-chat", "input": judge.TEXT, "voice": "alloy"})); a = judge.AUDIO
open(out + "/upstream-answer", "wb").write(json.dumps(judge.ERROR).encode() if sys.argv[4] == "error" else a)' "$A" "$1" "$d" "$3"
      if [ "$1" = transcribe ]; then
        curl -sS -m 30 -o "$d/body" -D "$d/headers" -w '%{http_code}' ${auth[@]+"${auth[@]}"} \
          -F "file=@$d/sent;filename=audio.wav;type=audio/wav" -F "model=m-openai-chat" \
          "http://127.0.0.1:$L/v1/audio/transcriptions" >"$d/status" 2>"$d/curl.err"
      else
        curl -sS -m 30 -o "$d/body" -D "$d/headers" -w '%{http_code}' ${auth[@]+"${auth[@]}"} \
          -H 'Content-Type: application/json' --data-binary "@$d/sent" \
          "http://127.0.0.1:$L/v1/audio/speech" >"$d/status" 2>"$d/curl.err"
      fi
      sleep 0.1; cp "$run/upstream.jsonl" "$d/upstream.jsonl"
    }
    local o
    for o in transcribe tts; do
      capture "$o" ok ok yes; capture "$o" error error yes; capture "$o" unauthenticated ok no
    done
  fi
  [ -n "$bpid" ] && { kill "$bpid" 2>/dev/null; wait "$bpid" 2>/dev/null; }
  [ -n "$mpid" ] && { kill "$mpid" 2>/dev/null; wait "$mpid" 2>/dev/null; }
  [ -z "$fail" ] || echo "$fail" >"$run/subject-failed"
}

if [ -n "$runtime_fail" ] || [ ! -f "$run/done" ]; then
  rm -rf "$run"; mkdir -p "$run"
  subject_run
  touch "$run/done"
fi
cp "$run"/*.log "$CONFORMANCE_OUT/" 2>/dev/null || true
PY="$(cat "$run/python" 2>/dev/null)"; [ -x "$PY" ] || PY=python3

"$PY" -I "$A/judge.py" controls --op "$op" >"$CONFORMANCE_OUT/controls.txt" 2>&1; crc=$?
src=1
if [ ! -f "$run/subject-failed" ]; then
  "$PY" -I "$A/judge.py" subject --op "$op" --capture "$run/$op" >"$CONFORMANCE_OUT/subject.txt" 2>&1; src=$?
fi
grep -v ' PASS ' "$CONFORMANCE_OUT/controls.txt" "$CONFORMANCE_OUT/subject.txt" 2>/dev/null | head -n 20 >&2
python3 -I - "$op" "$run" "$CONFORMANCE_OUT" "$CONFORMANCE_SUITE" "$crc" "$src" "$H/spec-digests.tsv" <<'PY'
import json, os, sys
op, run, out, suite, crc, src, digests = sys.argv[1:8]
standard = {"transcribe": "OpenAI Audio API: POST /v1/audio/transcriptions, the openai-openapi document",
            "tts": "OpenAI Audio API: POST /v1/audio/speech, the openai-openapi document"}[op]
spec_version = "openai"
for ln in open(digests):
    p = ln.rstrip("\n").split("\t")
    if len(p) >= 4 and p[0] == "openai" and not ln.startswith("#"):
        spec_version = f"openai@sha256:{p[2]}"
def rows(name):
    p = os.path.join(out, name)
    r = [ln.split(" ", 3) for ln in open(p).read().splitlines() if ln.startswith("RESULT ")] if os.path.exists(p) else []
    return [x + [""] * (4 - len(x)) for x in r]
def verdict(status, reason):
    v = {"suite": suite, "status": status, "armed": True, "standard": standard, "spec_version": spec_version,
         "plan": "busbar's request to the provider and its answer to the caller, ok / provider-error / "
                 "unauthenticated, held to the published spec; control: known-good captures pass; "
                 "negative control: planted defects are refused"}
    v["reason"] = reason
    with open(os.path.join(out, "verdict.json"), "w") as f:
        json.dump(v, f, indent=2, sort_keys=True); f.write("\n")
    print(status, reason); sys.exit(0 if status == "pass" else 1)
ctl = rows("controls.txt")
neg = [r for r in ctl if r[1].startswith("negative.")]
if int(crc) != 0 or not ctl or len(neg) < 10:
    bad = [f"{r[1]}: {r[3][:120]}" for r in ctl if r[2] != "PASS"][:4]
    verdict("fail", f"the control / negative control did not hold ({len(ctl)} rows, {len(neg)} planted): " + "; ".join(bad))
sf = os.path.join(run, "subject-failed")
if os.path.exists(sf):
    verdict("fail", "the subject could not be run: " + open(sf).read().strip())
sub = rows("subject.txt")
if len(sub) < 4:
    verdict("fail", f"the subject wrote {len(sub)} rows, not 4 (see subject.txt)")
bad = [r for r in sub if r[2] != "PASS"]
if bad or int(src) != 0:
    verdict("fail", f"{len(bad)} of {len(sub)} assertions failed: " + "; ".join(f"{r[1]}: {r[3][:200]}" for r in bad[:4]))
verdict("pass", f"{len(sub)} assertions held on busbar's wire (request to the provider, answer to the caller, "
                f"provider error, unauthenticated); control held; all {len(neg)} planted defects refused")
PY
