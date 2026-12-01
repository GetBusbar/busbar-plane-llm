#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Integration suite llm-openai-sdk (testing/integration/suites.tsv; owner Q2: not conformance, not on the site): the
# official OpenAI SDK's own test suite, run AS ITS AUTHORS PROVIDE IT against the plane this pipeline built, by the
# busbar-ci `integration` job (`busbar-conformance gate --unjudged`: the gate's host setup, no verdict is read, the job
# is red on a non-zero exit, so the script ends on tp_exit_by_verdict). Third-party suites are exempt from the
# no-Python rule only on that machine; this script is never run on a developer's Mac.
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
# must grade red), SUBJECT (the judge through the proxy to two instances of the same engine binary, whose native
# openai and responses providers are that Steady behind a provider-side path map, below). The proxy dispatches by
# operation path, preserving the request URI and body; the two dialects can use the same model name independently.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/../conformance/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-openai-sdk}"

SDK="$TP_HOME/src/openai-python"
SDK=$(tp_source openai-python "$SDK" https://github.com/openai/openai-python de5720ee96e6b8da24a4b6116e92bb24adda70fd)
tp_uv openai-python
# the judge pins its interpreter in .python-version; that exact version is installed and no other is fetched
( cd "$SDK" && uv python install "$(cat .python-version)" ) > "$CONFORMANCE_OUT/interpreter-install.log" 2>&1
export UV_PYTHON_DOWNLOADS=never
# Steady: in the CI job's bundle it is staged with the SDK (busbar-release ci/instruments/steady-stage.sh runs the SDK's own
# ./scripts/steady/install at the pins of its scripts/steady/manifest.json, outside the forge's git rules, which refuse the
# clone the install makes), and the SDK's ./scripts/run-steady verifies it (source sha256, Deno archive and binary) before
# every start; nothing is fetched at run time. A bundle without it is refused; the conformance machine's clone installs it.
case $SDK in
  "${TP_INSTRUMENTS:-/opt/busbar-conformance}/openai-python/src")
    [ -d "$SDK/scripts/steady/.cache" ] || tp_die "Steady is not staged in the openai-python bundle (busbar-release ci/instruments/steady-stage.sh)";;
  *) ( cd "$SDK" && ./scripts/steady/install ) > "$CONFORMANCE_OUT/steady-install.log" 2>&1 || tp_die "the SDK's Steady did not install (log $CONFORMANCE_OUT/steady-install.log)";;
esac
DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); PROXY=$((TP_PORT_BASE + 10)); PEER=$((TP_PORT_BASE + 11)); MOCK=$((TP_PORT_BASE + 12))
RESPONSES_DATA=$((TP_PORT_BASE + 2)); RESPONSES_ADMIN=$((TP_PORT_BASE + 3))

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
  read -r P F S T N <<< "$(tp_pytest_count "$CONFORMANCE_OUT/$1.log")"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

leg control "http://127.0.0.1:$MOCK"
tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER/v1"

# The models the selected tests send to the model plane (model= and "model": literals of the selected files but the
# realtime one, read from the pinned source; the placeholder "model" and "x" only appear in unselected or nested tool
# schemas). Each is a pool of one lane at Steady sending that same model id (tp_pools). The realtime client secret is
# the streaming plane's (plane-streaming docs/voice.md): its session model, the "model" literal of
# realtime/test_client_secrets.py, is the one member of `streams.models`, on a provider of that plane's own word
# (openai_realtime) at the same Steady, which the key holds under its `allowed_streams` grant.
MODELS=$(cd "$SDK" && grep -ohE 'model="[^"]+"|"model": "[^"]+"' $R/test_embeddings.py $R/test_moderations.py \
  $R/audio/test_transcriptions.py $R/audio/test_translations.py \
  $R/chat/test_completions.py $R/test_responses.py $R/test_images.py \
  | sed -E 's/^model="([^"]+)"$/\1/; s/^"model": "([^"]+)"$/\1/' | grep -vxE 'model|x' | sort -u)
MODELS=$(printf '%s\n%s\n' "$MODELS" "$(cd "$SDK" && sed -n '/def test_method_retrieve/,/)/p' $R/test_models.py | sed -nE 's/^ +"([^"]+)",$/\1/p')" | sort -u)
[ "$(printf '%s\n' "$MODELS" | wc -l)" -gt 3 ] || tp_die "the selected tests' models were not read"
RT=$(cd "$SDK" && sed -nE 's/^ {16}"model": "([^"]+)",?$/\1/p' $R/realtime/test_client_secrets.py | sort -u)
[ "$(printf '%s\n' "$RT" | wc -l)" -eq 1 ] && [ -n "$RT" ] || tp_die "the realtime test's one session model was not read (got: $RT)"
mapfile -t ms <<< "$MODELS"
tp_pools openai "${ms[@]}"
# The OpenAI API lets moderations, images generations and responses omit `model`; plane-models routes such a request only
# to an operator-named default (docs/configuration.md `default_models`, CF8-LLM-MODEL-OPTIONAL). Each default is the
# pool of the model the judge's own all_params case sends for that operation, so nothing is invented and the key already
# holds it. TP_DEFAULT_MODELS=0 leaves it out for a binary whose plane-models predates `default_models` (it refuses the key).
if [ "${TP_DEFAULT_MODELS:-1}" = 1 ]; then
  TP_POOLS="$TP_POOLS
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
tp_wait_http "http://127.0.0.1:$MAPPED/" 30 "$TP_NGINX_LAST" || tp_die "the provider-side path map did not come up"
tp_engine openai "$DATA" "$ADMIN" \
  "openai:
  protocol: openai
  base_url: \"http://127.0.0.1:$MAPPED\"
  error_map: {}
openai-realtime:
  protocol: openai_realtime
  base_url: \"http://127.0.0.1:$MAPPED\"
  auth: bearer" \
  "providers:
  openai:
    api_key: none
  openai-realtime:
    api_key: none
$TP_POOLS
streams:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }
  models:
    \"$RT\":
      provider: openai-realtime
  session:
    model: \"$RT\""
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$TP_GRANT],\"allowed_streams\":[\"$RT\"]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
# Chat and Responses share model ids in the SDK. A lane has one egress dialect, so keep a separate native
# Responses configuration instead of translating these requests to Chat (in particular, prewarm must not cross
# dialects). Both instances run BUSBAR_BIN and forward to the same pinned Steady; neither fabricates an answer.
RESPONSES_MODELS=$(cd "$SDK" && grep -ohE 'model="[^"]+"|"model": "[^"]+"' "$R/test_responses.py" \
  | sed -E 's/^model="([^"]+)"$/\1/; s/^"model": "([^"]+)"$/\1/' | grep -vxE 'model|x' | sort -u)
[ -n "$RESPONSES_MODELS" ] || tp_die "the selected Responses tests' models were not read"
mapfile -t responses_ms <<< "$RESPONSES_MODELS"
# The same 1.6 shape as the first engine (tp_pools): lanes under `pools.models`, one pool per model the Responses tests
# send, the plaintext loopback upstream accepted under `pools`. 1.6 has no root `models:` or `llm:` (BUSBAR-9007).
tp_pools responses "${responses_ms[@]}"
responses_grant=$TP_GRANT
if [ "${TP_DEFAULT_MODELS:-1}" = 1 ]; then
  TP_POOLS="$TP_POOLS
  default_models:
    responses: \"gpt-6-astra\""
fi
tp_engine responses "$RESPONSES_DATA" "$RESPONSES_ADMIN" \
  "responses:
  protocol: responses
  base_url: \"http://127.0.0.1:$MAPPED\"
  error_map: {}" \
  "providers:
  responses:
    api_key: none
$TP_POOLS"
RESPONSES_KEY=$(tp_mint "$RESPONSES_ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$responses_grant]}")
[ -n "$RESPONSES_KEY" ] || tp_die "the Responses admin API minted no caller key"
nconf="$TP_W/nginx-subject.conf"
( umask 077
  cat > "$nconf" << EOF
worker_processes 1;
pid /tmp/nginx-openai-sdk-$PROXY.pid;
events { worker_connections 256; }
http {
  access_log off;
  client_max_body_size 64m;
  map \$uri \$subject_backend {
    default 127.0.0.1:$DATA;
    ~^/v1/responses(?:/|$) 127.0.0.1:$RESPONSES_DATA;
  }
  map \$uri \$subject_key {
    default "$KEY";
    ~^/v1/responses(?:/|$) "$RESPONSES_KEY";
  }
  server {
    listen 127.0.0.1:$PROXY;
    location / {
      proxy_pass http://\$subject_backend;
      proxy_http_version 1.1;
      proxy_set_header Host \$http_host;
      proxy_set_header Authorization "Bearer \$subject_key";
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
leg subject "http://127.0.0.1:$PROXY/v1"
# the gate's report: pytest's own counts of the subject's run and the state of both controls
tp_report openai/openai-python v3.56.0 de5720ee96e6b8da24a4b6116e92bb24adda70fd \
  "$subject_P" "$subject_F" "$subject_S" "$subject_T" \
  "$(tp_control_state "$control_P" "$control_F" "$control_T")" "$(tp_negative_state "$negative_P" "$negative_F" "$negative_T")"
docker logs "tp-engine-openai-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
docker logs "tp-engine-responses-$RESPONSES_DATA" > "$CONFORMANCE_OUT/engine-responses.log" 2>&1 || true
if grep -rqF -e "$KEY" -e "$RESPONSES_KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "a caller key appears in a log"; fi

if [ "$control_F" -ne 0 ] || [ "$control_P" -eq 0 ]; then
  tp_verdict fail true "the control (the judge against its own mock) did not pass: $control_P passed $control_F failed"
elif [ "$negative_P" -ne 0 ]; then
  tp_verdict fail true "the negative control (a peer answering 404) was not red: $negative_P passed"
elif [ "$subject_F" -ne 0 ] || [ "$subject_S" -ne 0 ] || [ "$subject_T" -ne "$control_T" ]; then
  tp_verdict fail true "subject $subject_P of $subject_T passed ($subject_F failed, $subject_S skipped), control $control_P of $control_T"
else
  tp_verdict pass true "subject $subject_P of $subject_T passed"
fi
echo "JUDGE-DONE $TP_SUITE subject=$subject_P/$subject_T control=$control_P/$control_T log=$CONFORMANCE_OUT/subject.log"
tp_exit_by_verdict
