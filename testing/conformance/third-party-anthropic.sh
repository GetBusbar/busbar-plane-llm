#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-anthropic-sdk: the third-party judge for the Anthropic dialect, run AS ITS AUTHORS PROVIDE IT on the
# conformance build machine (the conformance-product job). Third-party suites are exempt from the no-Python
# rule only there; this launcher is never run on a developer's Mac.
#
# Judge: anthropics/anthropic-sdk-python v2.11.0 (bf5a883fbb7b31eedeed348c9056a61e8574ff90, MIT; Stainless), its own
#   PYTEST_ADDOPTS=-rA ./scripts/test <the row's selection>
# exactly as upstream defines it, with TEST_API_BASE_URL pointed at the address under test (loose and strict response
# validation, sync and async). UV_PYTHON is NOT set, so the script runs every session it defines: for Python >=3.10.0
# Pydantic v2 and Pydantic v1, for Python >=3.14.0 Pydantic v2 and its mcp v2 run. Every session it prints is counted.
# The selection is the pin row's (CONFORMANCE_SELECTION, busbar-release product-suites.tsv; the gate row states the
# same in suites.tsv), passed verbatim as pytest node ids: the launcher keeps no case list and deselects nothing.
# Its upstream is the SDK's own mock server (Steady @stdy/cli 0.22.2 from scripts/mock-lock.json, serving
# scripts/mock-spec.json.gz, started with the arguments of scripts/mock), so Steady also validates the engine's egress
# request against the spec. The SDK sends a fixed `x-api-key` (tests/conftest.py) and clears ANTHROPIC_* from the
# environment, so the credential goes in through a harness proxy (the pinned nginx image) that rewrites x-api-key to a
# caller key minted at run time, granted exactly the pools of the models the tests send (claude-opus-5-5,
# model_id from test_models.py, and the SDK's DEPRECATED_MODELS, which test_deprecated_model_warning sends).
# Three legs, as every suite: CONTROL (the judge against its own mock), NEGATIVE CONTROL (a peer that answers 404 to
# every call, which must grade red), SUBJECT (the judge through the proxy to the engine). Counts are every pytest
# session the judge's script prints, summed (its mcp v2 run too); the script stops at its first red session (set -e).
# The mock is started here with the script's own steps, not by scripts/mock, because that script ends with a recursive
# forced delete of its temporary directory.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-anthropic-sdk}"

SDK="$TP_HOME/src/anthropic-sdk"
SDK=$(tp_source anthropic-sdk "$SDK" https://github.com/anthropics/anthropic-sdk-python bf5a883fbb7b31eedeed348c9056a61e8574ff90)
tp_uv anthropic-sdk
# the judge's script asks uv for Python >=3.10.0 and >=3.14.0 (PY_VERSION_MIN and PY_VERSION_MAX); both are installed in this
# uv home and nothing else is fetched. 3.15 has no wheels for the pinned dependencies, so it is removed if present.
uv python install 3.10 3.14 > "$CONFORMANCE_OUT/interpreter-install.log" 2>&1
uv python uninstall 3.15 >> "$CONFORMANCE_OUT/interpreter-install.log" 2>&1 || true
export UV_PYTHON_DOWNLOADS=never
MOCK=$((TP_PORT_BASE + 12)); PROXY=$((TP_PORT_BASE + 10)); DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); PEER=$((TP_PORT_BASE + 11))

sd="$TP_W/steady"; mkdir -p "$sd"
cp "$SDK/scripts/mock-lock.json" "$sd/package-lock.json"
echo '{"dependencies":{"@stdy/cli":"0.22.2"}}' > "$sd/package.json"
# Steady's packages come through the Artifact Registry npmjs pull-through repository (busbar-release
# conformance/instruments/registry.sh in the policy checkout P), registry.npmjs.org last; npm checks the lockfile integrity
# whatever served them. The token's .npmrc lives outside the evidence directory and is gone before the judge runs.
tp_registry
NR=$(mktemp -d); ar_npmrc "$NR"; rc=0
( cd "$sd" && npm ci --ignore-scripts --no-audit --no-fund --loglevel=error ) || rc=$?
rm -f "$NR/.npmrc"; rmdir "$NR"
if [ "$rc" != 0 ] && [ -n "${NPM_CONFIG_USERCONFIG:-}" ]; then
  echo "registry: npm ci through Artifact Registry failed (exit $rc); falling back to registry.npmjs.org"; unset NPM_CONFIG_USERCONFIG
  ( cd "$sd" && npm ci --ignore-scripts --no-audit --no-fund --loglevel=error )
elif [ "$rc" != 0 ]; then exit "$rc"; fi
unset NPM_CONFIG_USERCONFIG
gunzip -c "$SDK/scripts/mock-spec.json.gz" > "$sd/spec.json"
"$sd/node_modules/.bin/steady" --host 127.0.0.1 -p "$MOCK" --validator-query-array-format=brackets --validator-form-array-format=brackets \
  --validator-query-object-format=brackets --validator-form-object-format=brackets "$sd/spec.json" > "$CONFORMANCE_OUT/steady.log" 2>&1 &
TP_PIDS="$TP_PIDS $!"
tp_wait_http "http://127.0.0.1:$MOCK/_x-steady/health" 60 || tp_die "the SDK's mock server did not come up (log $CONFORMANCE_OUT/steady.log)"


# `-rA` asks pytest to name every case in its summary. Use the environment because the upstream
# script's fixed MCP session does not forward the command-line arguments.
tp_selection pytest

leg() { # leg <name> <base url>: the judge's own command, one run
  # The judge's exit status is kept beside its counts: a session that crashed or died in collection prints no failed
  # case, so the counts alone would read as clean. The negative leg is expected to exit non-zero, so its status is not read.
  local passed failed skipped total sessions rc=0
  ( cd "$SDK" && TEST_API_BASE_URL="$2" PYTEST_ADDOPTS=-rA ./scripts/test "${TP_SEL[@]+${TP_SEL[@]}}" ) \
    > "$CONFORMANCE_OUT/$1.log" 2>&1 || rc=$?
  read -r passed failed skipped total sessions <<< "$(tp_pytest_count "$CONFORMANCE_OUT/$1.log")"
  tp_result "$1" "$passed" "$failed" "$total" "$CONFORMANCE_OUT/$1.log"
  case "$1" in
    control)
      control_P=$passed control_F=$failed control_T=$total control_rc=$rc
      control_state=$(tp_control_state "$passed" "$failed" "$total")
      [ "$rc" -eq 0 ] || control_state=fail
      ;;
    negative)
      negative_state=$(tp_negative_state "$passed" "$failed" "$total" "$sessions")
      negative_summary="$passed passed, $failed failed in $sessions sessions"
      ;;
    subject) subject_P=$passed subject_F=$failed subject_S=$skipped subject_T=$total subject_rc=$rc ;;
  esac
}

leg control "http://127.0.0.1:$MOCK"
tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER"

# The models the pinned tests send: claude-opus-5-5, the literal model_id alias in test_models.py's
# retrieve calls, and every name of the SDK's DEPRECATED_MODELS table (test_deprecated_model_warning
# sends each one). Each is a pool of one lane at the mock that sends that same model id upstream, and the
# caller key is granted exactly these pools. Retrieval still refuses every unconfigured model.
MODELS=$( { echo claude-opus-5-5; echo model_id; sed -n '/^DEPRECATED_MODELS = {/,/^}/p' "$SDK/src/anthropic/resources/messages/messages.py" \
  | sed -nE 's/^ +"([^"]+)": .*/\1/p'; } | sort -u)
[ "$(printf '%s\n' "$MODELS" | wc -l)" -gt 2 ] || tp_die "the SDK's DEPRECATED_MODELS table was not read"
ms=(); while IFS= read -r _m; do [ -n "$_m" ] && ms+=("$_m"); done <<< "$MODELS"
tp_pools anthropic "${ms[@]}"
tp_engine anthropic "$DATA" "$ADMIN" \
  "anthropic:
  protocol: anthropic
  base_url: \"http://127.0.0.1:$MOCK\"
  error_map: {}" \
  "providers:
  anthropic:
    api_key: none
$TP_POOLS"
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$TP_GRANT]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
nconf="$TP_W/nginx-subject.conf"
( umask 077
  cat > "$nconf" << EOF
worker_processes 1;
pid /tmp/nginx-anthropic-$PROXY.pid;
events { worker_connections 256; }
http {
  access_log off;
  server {
    listen 127.0.0.1:$PROXY;
    location / {
      proxy_pass http://127.0.0.1:$DATA;
      proxy_http_version 1.1;
      proxy_set_header Host \$http_host;
      proxy_set_header x-api-key "$KEY";
      proxy_set_header Authorization "Bearer $KEY";
      proxy_set_header Connection "";
      proxy_buffering off;
      proxy_request_buffering off;
      proxy_read_timeout 120s;
    }
  }
}
EOF
)
tp_nginx subject "$nconf"
tp_wait_http "http://127.0.0.1:$PROXY/" 30 "$TP_NGINX_LAST" || tp_die "the harness proxy did not come up"
leg subject "http://127.0.0.1:$PROXY"
# the gate's report: pytest's own counts of the subject's run and the state of both controls
tp_report anthropics/anthropic-sdk-python v2.11.0 bf5a883fbb7b31eedeed348c9056a61e8574ff90 \
  "$subject_P" "$subject_F" "$subject_S" "$subject_T" \
  "$control_state" "$negative_state"
docker logs "tp-engine-anthropic-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

if [ "$control_state" != pass ]; then
  tp_verdict fail true "the control (the judge against its own mock) did not pass: $control_P passed $control_F failed, exit $control_rc"
elif [ "$negative_state" != graded-red ]; then
  tp_verdict fail true "the negative control was not red: $negative_summary"
elif [ "$subject_rc" -ne 0 ] || [ "$subject_F" -ne 0 ] || [ "$subject_S" -ne 0 ] || [ "$subject_T" -ne "$control_T" ]; then
  tp_verdict fail true "subject $subject_P of $subject_T passed ($subject_F failed, $subject_S skipped, exit $subject_rc), control $control_P of $control_T"
else
  tp_verdict pass true "subject $subject_P of $subject_T passed"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T control=$control_P/$control_T log=$CONFORMANCE_OUT/subject.log"
