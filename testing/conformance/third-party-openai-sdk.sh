#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-openai-sdk: the official OpenAI SDK's own test suite as a third-party judge, run AS ITS AUTHORS PROVIDE IT
# on the conformance build machine (the conformance-product job). Third-party suites are exempt from the
# no-Python rule only there; this launcher is never run on a developer's Mac.
#
# Judge: openai/openai-python v3.56.0 (de5720ee96e6b8da24a4b6116e92bb24adda70fd, Apache-2.0; Stainless), its own
#   ./scripts/test <the selected node ids> -rA
# with TEST_API_BASE_URL pointed at the address under test (tests/conftest.py; loose and strict response validation,
# sync and async). Its upstream is the SDK's own mock server: Steady at the revision scripts/steady/manifest.json pins
# (installed by the SDK's ./scripts/steady/install, which verifies it), serving the SDK's api_reference/
# openapi.transformed.yml after the hash check scripts/mock makes, so Steady also validates the request the engine
# sends upstream. The SDK sends a fixed `Authorization: Bearer My API Key` (tests/conftest.py), so the credential
# goes in through a harness proxy (the pinned nginx image) that rewrites Authorization to a caller key minted at run
# time, granted exactly the pools of the models the selected tests send.
# SELECTION (an argument, never an edit): only the operations plane-models declares. Selected: chat completions create
# (plain and stream), responses create (plain and stream), embeddings create, moderations create, images generate,
# audio transcriptions and translations create, models list and retrieve, realtime client_secrets create.
# Not selected, `route not declared` (published as unserved, never counted): chat completions retrieve, update, list,
# delete (stored completions) and chat/completions/test_messages.py; responses retrieve, cancel, delete, compact and
# input items; images edit and create_variation; models delete. Not selected, `no request` (they raise in the client
# before any call): every test_path_params_* of those files; audio/test_speech.py, whose cases answer from a local
# transport mock (respx2_mock: they pass against the 404 peer and skip on aiohttp), so no speech request reaches a server.
# Three legs: CONTROL (the judge against its own Steady), NEGATIVE CONTROL (a peer answering 404 to every call, which
# must grade red), SUBJECT (the judge through the proxy to the engine, whose openai provider is that Steady behind a
# provider-side path map, below).
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-openai-sdk}"

SDK="$TP_HOME/src/openai-python"
SDK=$(tp_source openai-python "$SDK" https://github.com/openai/openai-python de5720ee96e6b8da24a4b6116e92bb24adda70fd)
tp_uv openai-python
# the judge pins its interpreter in .python-version; that exact version is installed and no other is fetched
( cd "$SDK" && uv python install "$(cat .python-version)" ) > "$CONFORMANCE_OUT/interpreter-install.log" 2>&1
export UV_PYTHON_DOWNLOADS=never
( cd "$SDK" && ./scripts/steady/install ) > "$CONFORMANCE_OUT/steady-install.log" 2>&1 || tp_die "the SDK's Steady did not install (log $CONFORMANCE_OUT/steady-install.log)"
DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); PROXY=$((TP_PORT_BASE + 10)); PEER=$((TP_PORT_BASE + 11)); MOCK=$((TP_PORT_BASE + 12))

# scripts/mock's own steps on our port (it hard-codes 4010): the spec must match its generation metadata
SPEC="$SDK/api_reference/openapi.transformed.yml"
want=$(awk '$1 == "openapi_transformed_spec_hash:" { print $2; exit }' "$SDK/.castiron.stats.yml")
have=$(md5sum "$SPEC" | cut -d' ' -f1)
[ -n "$want" ] && [ "$want" = "$have" ] || tp_die "the SDK's spec does not match its generation metadata"
( cd "$SDK" && exec ./scripts/run-steady --host 127.0.0.1 -p "$MOCK" --validator-query-array-format=brackets \
  --validator-form-array-format=brackets --validator-query-object-format=brackets --validator-form-object-format=brackets \
  "$SPEC" ) > "$CONFORMANCE_OUT/steady.log" 2>&1 &
TP_PIDS="$TP_PIDS $!"
tp_wait_http "http://127.0.0.1:$MOCK/_x-steady/health" 120 || tp_die "the SDK's mock server did not come up (log $CONFORMANCE_OUT/steady.log)"

R=tests/api_resources
SELECT=("$R/test_embeddings.py" "$R/test_moderations.py" "$R/audio/test_transcriptions.py" "$R/audio/test_translations.py"
  "$R/realtime/test_client_secrets.py")
for c in TestCompletions TestAsyncCompletions; do
  for t in test_method_create_overload_1 test_method_create_overload_2 test_method_create_with_all_params_overload_1 \
    test_method_create_with_all_params_overload_2 test_raw_response_create_overload_1 test_raw_response_create_overload_2 \
    test_streaming_response_create_overload_1 test_streaming_response_create_overload_2; do SELECT+=("$R/chat/test_completions.py::$c::$t"); done
done
for c in TestResponses TestAsyncResponses; do
  for t in test_method_create_overload_1 test_method_create_overload_2 test_method_create_with_all_params_overload_1 \
    test_method_create_with_all_params_overload_2 test_raw_response_create_overload_1 test_raw_response_create_overload_2 \
    test_streaming_response_create_overload_1 test_streaming_response_create_overload_2; do SELECT+=("$R/test_responses.py::$c::$t"); done
done
for c in TestImages TestAsyncImages; do
  for t in test_method_generate_overload_1 test_method_generate_overload_2 test_method_generate_with_all_params_overload_1 \
    test_method_generate_with_all_params_overload_2 test_raw_response_generate_overload_1 test_raw_response_generate_overload_2 \
    test_streaming_response_generate_overload_1 test_streaming_response_generate_overload_2; do SELECT+=("$R/test_images.py::$c::$t"); done
done
for c in TestModels TestAsyncModels; do
  for t in test_method_list test_raw_response_list test_streaming_response_list test_method_retrieve test_raw_response_retrieve \
    test_streaming_response_retrieve; do SELECT+=("$R/test_models.py::$c::$t"); done
done

leg() { # leg <name> <base url>: the judge's own command, one run
  ( cd "$SDK" && TEST_API_BASE_URL="$2" ./scripts/test "${SELECT[@]}" -rA ) > "$CONFORMANCE_OUT/$1.log" 2>&1 || true
  read -r P F S T <<< "$(tp_pytest_count "$CONFORMANCE_OUT/$1.log")"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

leg control "http://127.0.0.1:$MOCK"
tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER/v1"

# The models the selected tests send (model= and "model": literals of the selected files, read from the pinned
# source; the placeholder "model" and "x" only appear in unselected or nested tool schemas). Each is a pool of one
# lane at Steady sending that same model id; the realtime session model (`session.model` of the streaming plane's
# section, named `streaming:` by the engine; plane-streaming docs/voice.md calls it `streams:`) is the gpt-realtime
# lane, which the key holds under its `allowed_streams` grant (plane-streaming docs/voice.md).
MODELS=$(cd "$SDK" && grep -ohE 'model="[^"]+"|"model": "[^"]+"' $R/test_embeddings.py $R/test_moderations.py \
  $R/audio/test_transcriptions.py $R/audio/test_translations.py $R/realtime/test_client_secrets.py \
  $R/chat/test_completions.py $R/test_responses.py $R/test_images.py \
  | sed -E 's/^model="([^"]+)"$/\1/; s/^"model": "([^"]+)"$/\1/' | grep -vxE 'model|x' | sort -u)
MODELS=$(printf '%s\n%s\n' "$MODELS" "$(cd "$SDK" && sed -n '/def test_method_retrieve/,/)/p' $R/test_models.py | sed -nE 's/^ +"([^"]+)",$/\1/p')" | sort -u)
[ "$(printf '%s\n' "$MODELS" | wc -l)" -gt 3 ] || tp_die "the selected tests' models were not read"
lanes=""; pools=""; grant=""
for m in $MODELS; do
  lanes="$lanes
  $m-lane:
    provider: openai
    max_concurrent: 50
    upstream_model: \"$m\""
  pools="$pools
  \"$m\":
    members: [{ model: $m-lane }]"
  grant="$grant${grant:+,}\"$m\""
done
# The OpenAI API lets moderations, images generations and responses omit `model`; plane-models routes such a request only
# to an operator-named default (docs/configuration.md `default_models`, CF8-LLM-MODEL-OPTIONAL). Each default is the
# pool of the model the judge's own all_params case sends for that operation, so nothing is invented and the key already
# holds it. TP_DEFAULT_MODELS=0 leaves it out for a binary whose plane-models predates `default_models` (it refuses the key).
if [ "${TP_DEFAULT_MODELS:-1}" = 1 ]; then
  pools="$pools
  default_models:
    moderations: \"omni-moderation-2024-09-26\"
    images_generations: \"gpt-image-2.5-flare\"
    responses: \"gpt-6-astra\""
fi
# PROVIDER-SIDE PATH MAP (PM ruling, 20 Nov; card CF8-LLM-BASEURL-V1): the plane sends /v1/<operation> under any
# base_url while the SDK's Steady serves its spec at the root, so the pinned nginx maps /v1/<path> to /<path> between
# the engine and Steady. Bodies, headers and answers pass unchanged; the client-facing subject is untouched. Disclosed
# with every result: "provider-side path map /v1->/ for the SDK mock; see CF8-LLM-BASEURL-V1".
MAPPED=$((TP_PORT_BASE + 13))
mconf="$TP_W/nginx-pathmap.conf"
cat > "$mconf" << EOF
worker_processes 1;
pid /tmp/nginx-openai-sdk-map-$MAPPED.pid;
events { worker_connections 256; }
http {
  access_log off;
  client_max_body_size 64m;
  server {
    listen 127.0.0.1:$MAPPED;
    location /v1/ {
      proxy_pass http://127.0.0.1:$MOCK/;
      proxy_http_version 1.1;
      proxy_set_header Connection "";
      proxy_buffering off;
      proxy_request_buffering off;
      proxy_read_timeout 120s;
    }
    location / { return 404; }
  }
}
EOF
tp_nginx pathmap "$mconf"
tp_wait_http "http://127.0.0.1:$MAPPED/" 30 || tp_die "the provider-side path map did not come up"
tp_engine openai "$DATA" "$ADMIN" \
  "openai:
  protocol: openai
  base_url: \"http://127.0.0.1:$MAPPED\"
  error_map: {}" \
  "providers:
  openai:
    api_key: none
models:$lanes
pools:$pools
streaming:
  session:
    model: gpt-realtime-lane
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }
llm:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }"
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$grant],\"allowed_streams\":[\"gpt-realtime-lane\"]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
nconf="$TP_W/nginx-subject.conf"
( umask 077
  cat > "$nconf" << EOF
worker_processes 1;
pid /tmp/nginx-openai-sdk-$PROXY.pid;
events { worker_connections 256; }
http {
  access_log off;
  client_max_body_size 64m;
  server {
    listen 127.0.0.1:$PROXY;
    location / {
      proxy_pass http://127.0.0.1:$DATA;
      proxy_http_version 1.1;
      proxy_set_header Host \$http_host;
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
tp_wait_http "http://127.0.0.1:$PROXY/" 30 || tp_die "the harness proxy did not come up"
leg subject "http://127.0.0.1:$PROXY/v1"
docker logs "tp-engine-openai-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

if [ "$control_F" -ne 0 ] || [ "$control_P" -eq 0 ]; then
  tp_verdict fail true "the control (the judge against its own mock) did not pass: $control_P passed $control_F failed"
elif ! tp_pytest_negative "$CONFORMANCE_OUT/control.log" "$CONFORMANCE_OUT/negative.log" "$control_T" "$negative_P" "$negative_F" "$negative_S" "$negative_T"; then
  tp_verdict fail true "the negative control did not complete the control selection with genuine failures: $negative_P passed $negative_F failed-or-errors $negative_S skipped of $negative_T; expected $control_T"
elif [ "$subject_F" -ne 0 ] || [ "$subject_S" -ne 0 ] || [ "$subject_T" -ne "$control_T" ]; then
  tp_verdict fail true "subject $subject_P of $subject_T passed ($subject_F failed, $subject_S skipped), control $control_P of $control_T"
else
  tp_verdict pass true "subject $subject_P of $subject_T passed"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T control=$control_P/$control_T log=$CONFORMANCE_OUT/subject.log"
