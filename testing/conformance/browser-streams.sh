#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# A browser's preflight and keyed POST through the assembled listener, auth chain, pool and
# provider. The provider returns a buffered completion to exercise IR-to-SSE synthesis.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$here/third-party-lib.sh"
tp_setup models-browser-streams
data=$TP_PORT_BASE
admin=$((data + 1))
provider=$((data + 11))
TP_BROWSER_ORIGIN=https://app.example
cat > "$TP_W/nginx-browser.conf" <<NGINX
events {}
http {
  access_log off;
  server {
    listen 127.0.0.1:$provider;
    location = /v1/chat/completions {
      default_type application/json;
      return 200 '{"id":"completion","model":"weather","choices":[{"index":0,"message":{"role":"assistant","content":"Sunny"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}';
    }
  }
}
NGINX
tp_nginx browser "$TP_W/nginx-browser.conf"
tp_wait_http "http://127.0.0.1:$provider/v1/chat/completions" 30 "$TP_NGINX_LAST" || tp_die "provider unavailable"
tp_pools mock weather
tp_engine browser "$data" "$admin" \
  "mock: { protocol: openai, base_url: http://127.0.0.1:$provider, error_map: {} }" \
  "providers: { mock: { api_key: none } }
$TP_POOLS"
key=$(tp_mint "$admin" '{"name":"browser","group":"conformance","allowed_pools":["weather"]}')
[[ -n $key ]] || tp_die "no fixture caller key"

for protocol in ag-ui ui-message-stream; do
  url="http://127.0.0.1:$data/v1/$protocol/weather"
  headers="$TP_W/$protocol.headers"
  status=$(curl -sS -o /dev/null -D "$headers" -w '%{http_code}' -X OPTIONS -H "Origin: $TP_BROWSER_ORIGIN" \
    -H 'Access-Control-Request-Method: POST' -H 'Access-Control-Request-Headers: authorization, content-type' "$url")
  [[ $status == 204 ]] || tp_die "preflight returned $status"
  tr -d '\r' < "$headers" | grep -Fix "access-control-allow-origin: $TP_BROWSER_ORIGIN" >/dev/null
  grep -iq '^access-control-allow-methods:.*POST' "$headers"
  for allowed in authorization content-type; do grep -iq "^access-control-allow-headers:.*$allowed" "$headers"; done

  if [[ $protocol == ag-ui ]]; then
    body='{"threadId":"t","runId":"r","messages":[{"id":"u","role":"user","content":"Weather?"}]}'
  else
    body='{"id":"chat","messages":[{"id":"u","role":"user","parts":[{"type":"text","text":"Weather?"}]}]}'
  fi
  response="$TP_W/$protocol.sse"
  status=$(curl -sS -o "$response" -D "$headers" -w '%{http_code}' -H "Origin: $TP_BROWSER_ORIGIN" \
    -H "Authorization: Bearer $key" -H 'Content-Type: application/json' --data-binary "$body" "$url")
  [[ $status == 200 ]] || tp_die "$protocol returned $status"
  tr -d '\r' < "$headers" | grep -Fix "access-control-allow-origin: $TP_BROWSER_ORIGIN" >/dev/null
  grep -iq '^content-type: text/event-stream' "$headers"
  if [[ $protocol == ag-ui ]]; then
    sed -n 's/^data: //p' "$response" | jq -es '
      first.type == "RUN_STARTED" and first.threadId == "t" and last.type == "RUN_FINISHED" and last.runId == "r" and
      any(.[]; .type == "TEXT_MESSAGE_CONTENT" and .delta == "Sunny")' >/dev/null
  else
    grep -iq '^x-vercel-ai-ui-message-stream: v1' "$headers"
    grep -Fxq 'data: [DONE]' "$response"
    sed -n '/^data: \[DONE\]/!s/^data: //p' "$response" | jq -es '
      first.type == "start" and last.type == "finish" and any(.[]; .type == "text-delta" and .delta == "Sunny")' >/dev/null
  fi
done
tp_result subject 2 0 2 "$TP_W"
tp_verdict pass true "Both preflights and authenticated model streams matched"
