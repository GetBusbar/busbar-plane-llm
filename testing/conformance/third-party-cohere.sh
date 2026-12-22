#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-cohere-sdk: the third-party judge for the Cohere dialect, run AS ITS AUTHORS PROVIDE IT on the conformance
# build machine (the conformance-product job). Third-party suites are exempt from the no-Python rule only there.
#
# Judge: cohere-ai/cohere-python 7.3.3 (9e042ec65c7b9620b6b0566e55d129649d165b8a, MIT; Fern), its own
#   CO_API_URL=<address> CO_API_KEY=<key> poetry run pytest -rA <the row's node ids>
# (busbar-release product-suites.tsv llm-cohere: tests/test_client_v2.py::TestClientV2::test_chat and test_chat_stream;
# node ids, so the upstream-skipped tests are not counted as skips). A weak judge, stated as such: test_chat checks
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
# poetry at an exact version, its dependency closure fenced at the day the pin was made (a hashed lock needs a resolver run: open).
# A poetry of any other version, on PATH or in the cached tools directory, is replaced and never used.
poetry_found() { poetry --version 2> /dev/null || true; }
if [ "$(poetry_found)" != "Poetry (version 2.5.2)" ]; then
  uv tool install --force poetry==2.5.2 --exclude-newer 2026-11-30T00:00:00Z > "$CONFORMANCE_OUT/poetry-install.log" 2>&1 \
    || tp_die "poetry 2.5.2 did not install (log $CONFORMANCE_OUT/poetry-install.log)"
  hash -r
  [ "$(poetry_found)" = "Poetry (version 2.5.2)" ] || tp_die "the poetry on PATH is not 2.5.2: $(poetry_found)"
fi
( cd "$SDK" && poetry install --no-interaction > "$CONFORMANCE_OUT/poetry-deps.log" 2>&1 )

DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2)); PEER=$((TP_PORT_BASE + 3))
# the node ids are the pin row's selection (CONFORMANCE_SELECTION; the gate row states it in suites.tsv), passed verbatim
tp_selection pytest

leg() { # leg <name> <base url> <key>: the judge's own command, one run
  ( cd "$SDK" && CO_API_URL="$2" CO_API_KEY="$3" poetry run pytest -rA "${TP_SEL[@]+${TP_SEL[@]}}" ) > "$CONFORMANCE_OUT/$1.log" 2>&1 || true
  read -r P F S T N <<< "$(tp_pytest_count "$CONFORMANCE_OUT/$1.log")"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER" fixture-only

tp_beranekio_mock "$UP"
tp_pools openai command-a-03-2025=gpt-4o-mini
tp_engine cohere "$DATA" "$ADMIN" \
  "openai:
  protocol: openai
  base_url: \"http://127.0.0.1:$UP\"
  error_map: {}" \
  "providers:
  openai:
    api_key: none
$TP_POOLS"
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$TP_GRANT]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
leg subject "http://127.0.0.1:$DATA" "$KEY"
# the gate's report: pytest's own counts of the subject's run; the suite has no control leg (header), so it is not-run
tp_report cohere-ai/cohere-python 7.3.3 9e042ec65c7b9620b6b0566e55d129649d165b8a \
  "$subject_P" "$subject_F" "$subject_S" "$subject_T" not-run "$(tp_negative_state "$negative_P" "$negative_F" "$negative_T")"
docker logs "tp-engine-cohere-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

if [ "$negative_P" -ne 0 ]; then
  tp_verdict fail true "the negative control (a peer answering 404) was not red: $negative_P passed"
elif [ "$subject_F" -ne 0 ] || [ "$subject_T" -eq 0 ]; then
  tp_verdict fail true "subject $subject_P of $subject_T passed ($subject_F failed)"
else
  tp_verdict not-run false "subject $subject_P of $subject_T passed but no known-good Cohere peer exists to serve as the control leg"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T log=$CONFORMANCE_OUT/subject.log"
