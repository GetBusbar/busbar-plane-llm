#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite voice-openai-realtime-secrets: the third-party judge for OpenAI Realtime ticket minting, run AS ITS AUTHORS
# PROVIDE IT on the conformance build machine (the conformance-product job).
#
# Judge: beranekio/openai-compatibility-tester @65fbb9b836e8f3ce417d10bca1b06a8a789eb528 (MIT; the pin and archive
# digest of plane-models testing/external-compatibility/judges.json), built unmodified from its own source:
#   openai-compatibility-tester --base-url <address>/v1 --api-key <key> \
#     --suites realtime_client_secrets,realtime_transcription_client_secrets
# The realtime model defaults to `gpt-realtime`. It covers only POST /v1/realtime/client_secrets; its own text says
# "WebSocket session behavior is not exercised". Legs: CONTROL (the tester against its own mockserver), NEGATIVE
# CONTROL (the same server under a path it does not serve: every call 404, which must grade red), SUBJECT (the tester
# against the engine, whose `streams.session.model` member is on an openai_realtime provider at that mockserver).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-voice-openai-realtime-secrets}"
tp_beranekio
DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2))
SUITES=realtime_client_secrets,realtime_transcription_client_secrets

leg() { # leg <name> <base url> <key>: the tester, one run; its rows are `  [PASS] name` and `  [FAIL] name: why`
  "$TP_HOME/beranekio/tester" --base-url "$2" --api-key "$3" --suites "$SUITES" > "$CONFORMANCE_OUT/$1.log" 2>&1 || true
  local p f
  p=$(grep -cE '^  \[PASS\] ' "$CONFORMANCE_OUT/$1.log" || true)
  f=$(grep -cE '^  \[FAIL\] ' "$CONFORMANCE_OUT/$1.log" || true)
  tp_result "$1" "$p" "$f" "$(( p + f ))" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$p $1_F=$f $1_T=$(( p + f ))"
}

tp_beranekio_mock "$UP"
leg control "http://127.0.0.1:$UP/v1" fixture-only
leg negative "http://127.0.0.1:$UP/not-served/v1" fixture-only

tp_engine realtime "$DATA" "$ADMIN" \
  "openai-realtime:
  protocol: openai_realtime
  base_url: \"http://127.0.0.1:$UP\"
  auth: bearer" \
  "providers:
  openai-realtime:
    api_key: none
streams:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }
  models:
    gpt-realtime:
      provider: openai-realtime
  session:
    model: gpt-realtime"
KEY=$(tp_mint "$ADMIN" '{"name":"conformance","group":"conformance","allowed_streams":["gpt-realtime"]}')
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
leg subject "http://127.0.0.1:$DATA/v1" "$KEY"
# the gate's report: the tester's own rows of the subject's run and the state of both controls
tp_report beranekio/openai-compatibility-tester 65fbb9b836e8f3ce417d10bca1b06a8a789eb528 65fbb9b836e8f3ce417d10bca1b06a8a789eb528 \
  "$subject_P" "$subject_F" 0 "$subject_T" \
  "$(tp_control_state "$control_P" "$control_F" "$control_T")" "$(tp_negative_state "$negative_P" "$negative_F" "$negative_T")"
docker logs "tp-engine-realtime-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

if [ "$control_F" -ne 0 ] || [ "$control_P" -eq 0 ]; then
  tp_verdict fail true "the control (the tester against its own mockserver) did not pass: $control_P passed $control_F failed"
elif [ "$negative_P" -ne 0 ]; then
  tp_verdict fail true "the negative control (a peer answering 404) was not red: $negative_P passed"
elif [ "$subject_F" -ne 0 ] || [ "$subject_T" -ne "$control_T" ]; then
  tp_verdict fail true "subject $subject_P of $subject_T suites passed ($subject_F failed), control $control_P of $control_T"
else
  tp_verdict pass true "subject $subject_P of $subject_T suites passed"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T control=$control_P/$control_T log=$CONFORMANCE_OUT/subject.log"
