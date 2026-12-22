#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-openai-compat: the third-party OpenAI endpoint assessment, beranekio/openai-compatibility-tester (MIT) at
# 65fbb9b836e8f3ce417d10bca1b06a8a789eb528, built unmodified and staged by the gate's instrument row `llm-openai`
# (busbar-release conformance/instruments/beranekio-stage.sh: $TP_HOME/beranekio/{tester,mock}), run AS ITS AUTHORS
# PROVIDE IT against an actual busbar binary. The launcher runs the tester itself (it used to exec the release tool
# `product suite` by bare name, which the gate's row cannot find: job 139130, exit 127):
#   CONTROL (the tester against its own mockserver), NEGATIVE CONTROL (the same server under a path it does not serve:
#   every call 404, which must grade red), SUBJECT (the tester against the engine, whose openai provider and realtime
#   stream member are that mockserver, with a caller key minted by the engine's own admin API).
# SELECTION: the pin row's (CONFORMANCE_SELECTION), passed verbatim as the tester's own --suites: the gate row states
# `preset=full`, the tester's own full preset, as busbar-release product-suites.tsv llm-openai does. The launcher keeps
# no roster of its own; the roster is what the tester prints. Every model flag the tester's suites need names the pool
# the engine serves (the mockserver answers any model id); the realtime suites send the stream member the session names.
# A suite the plane does not serve fails. The tester has no JSON output: its own report is the summary it prints,
# `  [PASS] <suite>` / `  [FAIL] <suite>: <why>` per suite, which tp_tester_count reads.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-openai-compat}"
tp_selection tester
tp_beranekio
DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2))
MODEL=gpt-4o-mini
RT_MODEL=gpt-realtime
MODEL_FLAGS=()
for f in --model --responses-model --completion-model --embedding-model --vision-model --reasoning-model --image-model \
  --video-model --tts-model --whisper-model --transcription-model; do MODEL_FLAGS+=("$f" "$MODEL"); done

leg() { # leg <name> <base url> <key>: the tester, one run of the row's selection
  "$TP_HOME/beranekio/tester" --base-url "$2" --api-key "$3" "${MODEL_FLAGS[@]}" --realtime-model "$RT_MODEL" \
    "${TP_SEL[@]}" > "$CONFORMANCE_OUT/$1.log" 2>&1 || true
  local counts
  counts=$(tp_tester_count "$CONFORMANCE_OUT/$1.log") || tp_die "invalid tester summary for $1"
  read -r P F S T <<< "$counts"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

tp_beranekio_mock "$UP"
leg control "http://127.0.0.1:$UP/v1" fixture-only
leg negative "http://127.0.0.1:$UP/not-served/v1" fixture-only

tp_pools openai "$MODEL"
tp_engine openai-compat "$DATA" "$ADMIN" \
  "openai:
  protocol: openai
  base_url: \"http://127.0.0.1:$UP\"
  error_map: {}
  auth: bearer
openai-realtime:
  protocol: openai_realtime
  base_url: \"http://127.0.0.1:$UP\"
  auth: bearer" \
  "providers:
  openai:
    api_key: { env: CONFORMANCE_FIXTURE_KEY }
  openai-realtime:
    api_key: none
$TP_POOLS
streams:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }
  models:
    $RT_MODEL:
      provider: openai-realtime
  session:
    model: $RT_MODEL" \
  -e CONFORMANCE_FIXTURE_KEY=fixture-only
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[\"*\"],\"allowed_streams\":[\"$RT_MODEL\"]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
leg subject "http://127.0.0.1:$DATA/v1" "$KEY"
tp_report beranekio/openai-compatibility-tester 65fbb9b8 "$TP_BERANEKIO_REF" \
  "$subject_P" "$subject_F" "$subject_S" "$subject_T" \
  "$(tp_control_state "$control_P" "$control_F" "$control_T")" "$(tp_negative_state "$negative_P" "$negative_F" "$negative_T")"
docker logs "tp-engine-openai-compat-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

# the roster is the tester's own: the control must pass every suite it printed, the 404 peer none, and the subject must
# have been judged on the same roster
if [ "$control_F" -ne 0 ] || [ "$control_P" -eq 0 ]; then
  tp_verdict fail true "the control (the tester against its own mockserver) did not pass: $control_P of $control_T passed"
elif [ "$negative_P" -ne 0 ] || [ "$negative_T" -ne "$control_T" ]; then
  tp_verdict fail true "the negative control (a peer answering 404) was not red: $negative_P of $negative_T passed"
elif [ "$subject_F" -ne 0 ] || [ "$subject_T" -ne "$control_T" ]; then
  tp_verdict fail true "subject $subject_P of $subject_T suites passed ($subject_F failed), control $control_P of $control_T"
else
  tp_verdict pass true "subject $subject_P of $subject_T suites passed"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T control=$control_P/$control_T log=$CONFORMANCE_OUT/subject.log"
