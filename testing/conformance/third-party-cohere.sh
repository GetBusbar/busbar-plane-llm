#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-cohere-sdk: the third-party judge for the Cohere dialect, run AS ITS AUTHORS PROVIDE IT on the conformance
# build machine (the conformance-product job). Third-party suites are exempt from the no-Python rule only there.
#
# Judge: cohere-ai/cohere-python 7.3.3 (9e042ec65c7b9620b6b0566e55d129649d165b8a, MIT; Fern), its own
#   CO_API_URL=<address> CO_API_KEY=<key> poetry run pytest -rP \
#     tests/test_client_v2.py::TestClientV2::test_chat tests/test_client_v2.py::TestClientV2::test_chat_stream
# (node ids, so the upstream-skipped tests are not counted as skips). A weak judge, stated as such: test_chat checks
# only that the response deserializes; test_chat_stream asserts the five v2 stream events. The pool is
# `command-a-03-2025`; its provider is the beranekio mockserver (OpenAI Chat) at the pin of judges.json.
# Legs: NEGATIVE CONTROL (a peer that answers 404 to every call, which must grade red) and SUBJECT. There is NO
# CONTROL leg: the SDK ships no mock and no known-good Cohere-dialect peer exists, so a clean subject is recorded as
# not-run (unarmed) with that reason, never as pass.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-cohere-sdk}"

SDK="$TP_HOME/src/cohere"
SDK=$(tp_source cohere-python "$SDK" https://github.com/cohere-ai/cohere-python 9e042ec65c7b9620b6b0566e55d129649d165b8a)
tp_beranekio
tp_uv cohere-python
export PATH="$TP_HOME/tools/bin:$PATH"
export UV_TOOL_DIR="$TP_HOME/tools/uv" UV_TOOL_BIN_DIR="$TP_HOME/tools/bin"
export POETRY_CACHE_DIR="$TP_HOME/tools/poetry-cache" POETRY_VIRTUALENVS_PATH="$TP_HOME/tools/poetry-venvs"
command -v poetry > /dev/null || uv tool install poetry > "$CONFORMANCE_OUT/poetry-install.log" 2>&1
( cd "$SDK" && poetry install --no-interaction > "$CONFORMANCE_OUT/poetry-deps.log" 2>&1 )

DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2)); PEER=$((TP_PORT_BASE + 3))
IDS=(tests/test_client_v2.py::TestClientV2::test_chat tests/test_client_v2.py::TestClientV2::test_chat_stream)

leg() { # leg <name> <base url> <key>: the judge's own command, one run
  ( cd "$SDK" && CO_API_URL="$2" CO_API_KEY="$3" poetry run pytest -rP "${IDS[@]}" ) > "$CONFORMANCE_OUT/$1.log" 2>&1 || true
  read -r P F S T <<< "$(tp_pytest_count "$CONFORMANCE_OUT/$1.log")"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER" fixture-only

tp_beranekio_mock "$UP"
tp_engine cohere "$DATA" "$ADMIN" \
  "openai:
  protocol: openai
  base_url: \"http://127.0.0.1:$UP\"
  error_map: {}" \
  "providers:
  openai:
    api_key: none
models:
  command-lane:
    provider: openai
    max_concurrent: 50
    upstream_model: gpt-4o-mini
pools:
  command-a-03-2025:
    members: [{ model: command-lane }]
llm:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }"
KEY=$(tp_mint "$ADMIN" '{"name":"conformance","group":"conformance"}')
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
leg subject "http://127.0.0.1:$DATA" "$KEY"
docker logs "tp-engine-cohere-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

if ! tp_negative_complete "${#IDS[@]}" "$negative_P" "$negative_F" "$negative_S" "$negative_T" || [ "$(tp_pytest_failed_count < "$CONFORMANCE_OUT/negative.log")" -ne "$negative_F" ]; then
  tp_verdict fail true "the negative control did not complete the selected ${#IDS[@]} cases with genuine failures: $negative_P passed $negative_F failed-or-errors $negative_S skipped of $negative_T"
elif [ "$subject_F" -ne 0 ] || [ "$subject_T" -eq 0 ]; then
  tp_verdict fail true "subject $subject_P of $subject_T passed ($subject_F failed)"
else
  tp_verdict not-run false "subject $subject_P of $subject_T passed but no known-good Cohere peer exists to serve as the control leg"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T log=$CONFORMANCE_OUT/subject.log"
