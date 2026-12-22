#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-comply: Oaklight/llm-comply as an INDEPENDENT check of the Gemini generateContent and Gemini Interactions
# dialects (and the three others it tests), run AS ITS AUTHORS PROVIDE IT in the conformance-product job (see third-party-lib.sh),
# third-party suites are exempt from the no-Python rule only there, never on a developer's Mac.
# It is NOT an established third-party suite (4 stars on 19 Nov 2026): the owner decides whether it may be shown as
# third-party conformance. Until then the Gemini rows keep `no established third-party suite exists` and this result is
# listed as an independent check (design flag 5: ASSESS, do not promote).
#
# Judge: PyPI llm-comply 0.5.0 (MIT), the wheel llm_comply-0.5.0-py3-none-any.whl, verified against its sha256 (pinned in
# judges.json) before it is installed into its own venv with the interpreter uv provides. Its own
#   llm-comply -u <address> -k <key> -m <model> --format <format> --json [--auth-header H --no-bearer -H name:value]
# One leg per format, run ONCE each: open-responses, openai-chat, anthropic, google-genai, google-interactions (the
# formats the 0.5.0 wheel ships; `--list` of each is kept as list-<format>.txt). Every format enters Busbar on its own
# route (/v1/responses, /v1/chat/completions, /v1/messages, /v1beta/models/{model}:generateContent, /v1beta/interactions)
# with the credential header of its dialect, and Busbar's provider speaks `protocol: openai` to the staged beranekio
# mockserver, so every leg is translated and the upstream answers are scripted.
# CONTROL: the tool ships no reference endpoint, so the verdict is UNARMED (armed=false) and says so. For the two formats
# the mockserver itself speaks (open-responses, openai-chat) the tool is also run against the mockserver directly: those
# counts are kept as mock-<format> legs to tell the mockserver's shortfall from Busbar's, they are not a control.
# NEGATIVE CONTROL: a peer answering 404 to every call, per format, which must grade red (zero passes).
# Each failing id is tagged in blame.tsv: `wire` (Busbar's answer violates the schema or the dialect's structure: a NEEDS
# row naming the id and the plane-models code) or `needs a real model` (the test asks for tool use, thinking or reasoning
# that a scripted upstream cannot give, and Busbar answered 200). Nothing is synthesized to satisfy a semantic test.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-comply}"

LC_VERSION=0.5.0
LC_SHA256=a9e2442915d233087b30abcb38bd4333d5878ae0e7c80b0d93e8b9f006843e9b
# its dependency closure is fenced at this day, so nothing published later runs here (a hashed lock needs a resolver run: open)
LC_FENCE=2026-11-30T00:00:00Z
LC_URL=https://files.pythonhosted.org/packages/98/81/195f3fc977d02f627e012ea19d8f9efa86ea6aecbf3c3b307c0678d3f0a3/llm_comply-$LC_VERSION-py3-none-any.whl
FORMATS=(open-responses openai-chat anthropic google-genai google-interactions)
MODEL=gpt-4o-mini

tp_uv llm-comply
L="$TP_HOME/llm-comply"; mkdir -p "$L"
w="$L/llm_comply-$LC_VERSION-py3-none-any.whl"
tp_fetch "$w" "$LC_SHA256" 120 "$LC_URL" || tp_die "the llm-comply wheel could not be fetched at its pinned digest"
if [ "$(cat "$L/revision" 2> /dev/null)" != "$LC_SHA256 $LC_FENCE" ]; then
  find "$L/venv" -mindepth 1 -delete 2> /dev/null || true
  uv python install 3.12 > "$CONFORMANCE_OUT/interpreter-install.log" 2>&1
  uv venv --python 3.12 "$L/venv" >> "$CONFORMANCE_OUT/interpreter-install.log" 2>&1
  # Its dependencies come through the Artifact Registry pypi pull-through repository (busbar-release
  # conformance/instruments/registry.sh in the policy checkout P), pypi.org last. The token goes to uv in a netrc outside the
  # evidence directory, never in a URL or a log, and is gone before the judge runs.
  tp_registry
  N=$(mktemp -d); t=$(ar_token); ok=0
  [ -z "$t" ] || ( umask 077; printf 'machine us-west1-python.pkg.dev login oauth2accesstoken password %s\n' "$t" > "$N/netrc" )
  [ -s "$N/netrc" ] && NETRC="$N/netrc" UV_INDEX_URL="https://us-west1-python.pkg.dev/$AR_PROJECT/pypi/simple/" \
    uv pip install --exclude-newer "$LC_FENCE" --python "$L/venv/bin/python" "$w" > "$CONFORMANCE_OUT/install.log" 2>&1 && ok=1 &&
    echo "registry: llm-comply's dependencies from us-west1-python.pkg.dev/$AR_PROJECT/pypi"
  rm -f "$N/netrc"; rmdir "$N"; t=
  [ "$ok" = 1 ] || { echo "registry: llm-comply's dependencies from pypi.org"
    uv pip install --exclude-newer "$LC_FENCE" --python "$L/venv/bin/python" "$w" >> "$CONFORMANCE_OUT/install.log" 2>&1; } || tp_die "llm-comply did not install (log $CONFORMANCE_OUT/install.log)"
  echo "$LC_SHA256 $LC_FENCE" > "$L/revision"
fi
uv pip freeze --python "$L/venv/bin/python" > "$CONFORMANCE_OUT/installed.txt" 2>&1 || true
LC="$L/venv/bin/llm-comply"
"$LC" --version > "$CONFORMANCE_OUT/version.txt" 2>&1 || tp_die "llm-comply does not run"
for f in "${FORMATS[@]}"; do "$LC" --list --format "$f" > "$CONFORMANCE_OUT/list-$f.txt" 2>&1 || tp_die "llm-comply --list --format $f failed"; done

DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2)); PEER=$((TP_PORT_BASE + 3))

base() { # base <format> <host:port>: the address the tool is given (it adds /v1beta itself for the google formats)
  case "$1" in google-*) echo "http://$2" ;; *) echo "http://$2/v1" ;; esac
}
dialect_args() { # dialect_args <format>: the credential header of the dialect
  case "$1" in
    anthropic) echo "--auth-header x-api-key --no-bearer -H anthropic-version:2023-06-01" ;;
    google-*) echo "--auth-header x-goog-api-key --no-bearer" ;;
    *) echo "" ;;
  esac
}
leg() { # leg <leg name> <format> <address> <key>: one run of the tool, counts and per-id lines
  local n=$1 f=$2 P F S T
  # shellcheck disable=SC2046
  "$LC" -u "$3" -k "$4" -m "$MODEL" --format "$f" --json $(dialect_args "$f") > "$CONFORMANCE_OUT/$n.raw" 2>&1 || true
  sed -n '/^{/,$p' "$CONFORMANCE_OUT/$n.raw" > "$CONFORMANCE_OUT/$n.json"; mv "$CONFORMANCE_OUT/$n.raw" "$CONFORMANCE_OUT/$n.log"
  P=$(sed -nE 's/^    "passed": ([0-9]+),?$/\1/p' "$CONFORMANCE_OUT/$n.json" | head -1); F=$(sed -nE 's/^    "failed": ([0-9]+),?$/\1/p' "$CONFORMANCE_OUT/$n.json" | head -1)
  S=$(sed -nE 's/^    "skipped": ([0-9]+),?$/\1/p' "$CONFORMANCE_OUT/$n.json" | head -1); T=$(sed -nE 's/^    "total": ([0-9]+),?$/\1/p' "$CONFORMANCE_OUT/$n.json" | head -1)
  P=${P:-0}; F=${F:-0}; S=${S:-0}; T=${T:-0}
  # status <TAB> id <TAB> first error (none for a pass), from the tool's own JSON
  awk '/^      "id": / { id = $0; gsub(/.*"id": "|",?$/, "", id) }
    /^      "status": / { st = $0; gsub(/.*"status": "|",?$/, "", st) }
    /^      "errors": \[/ { want = 1; next }
    want && /^        "/ { e = $0; gsub(/^ +"|",?$/, "", e); err = e; want = 0 }
    /^    \}/ { if (id != "") print st "\t" id "\t" err; id = ""; st = ""; err = ""; want = 0 }' "$CONFORMANCE_OUT/$n.json" > "$CONFORMANCE_OUT/$n.tests.tsv"
  tp_result "$n" "$P" "$F" "$T" "$CONFORMANCE_OUT/$n.log"
  eval "${n//-/_}_P=$P ${n//-/_}_F=$F ${n//-/_}_S=$S ${n//-/_}_T=$T"
}

tp_beranekio
tp_beranekio_mock "$UP"
for f in open-responses openai-chat; do leg "mock-$f" "$f" "$(base "$f" "127.0.0.1:$UP")" fixture-only; done
tp_nginx_404 "$PEER"
for f in "${FORMATS[@]}"; do leg "negative-$f" "$f" "$(base "$f" "127.0.0.1:$PEER")" fixture-only; done

tp_pools upstream "$MODEL"
tp_engine same "$DATA" "$ADMIN" \
  "upstream:
  protocol: openai
  base_url: \"http://127.0.0.1:$UP\"
  error_map: {}" \
  "providers:
  upstream:
    api_key: none
$TP_POOLS"
KEY=$(tp_mint "$ADMIN" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$TP_GRANT]}")
[ -n "$KEY" ] || tp_die "the admin API minted no caller key"
for f in "${FORMATS[@]}"; do leg "subject-$f" "$f" "$(base "$f" "127.0.0.1:$DATA")" "$KEY"; done
docker logs "tp-engine-same-$DATA" > "$CONFORMANCE_OUT/engine.log" 2>&1 || true
if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi

# blame: `wire` unless the id asks for model behaviour (tool use, thinking, reasoning) and Busbar answered 200 with a
# well-formed body whose only shortfall is that behaviour: then `needs a real model`. The first error names which.
: > "$CONFORMANCE_OUT/blame.tsv"
for f in "${FORMATS[@]}"; do
  while IFS=$'\t' read -r result id err; do
    [ "$result" = failed ] || continue
    tag=wire
    case "$id" in
      *tool-calling | *thinking* | *reasoning-summary) case "$err" in HTTP* | exception*) ;; *) tag="needs a real model" ;; esac ;;
    esac
    printf '%s\t%s\t%s\t%s\n' "$f" "$id" "$tag" "$err"
  done < "$CONFORMANCE_OUT/subject-$f.tests.tsv" >> "$CONFORMANCE_OUT/blame.tsv"
done
wire=$(grep -c $'\twire\t' "$CONFORMANCE_OUT/blame.tsv" || true)
model=$(grep -c $'\tneeds a real model\t' "$CONFORMANCE_OUT/blame.tsv" || true)
summary=""
for f in "${FORMATS[@]}"; do
  v=${f//-/_}; p=subject_${v}_P; t=subject_${v}_T; summary="$summary $f ${!p} of ${!t};"
done
# each format is judged by itself: in a sum, the other formats' counts would hide the leg of one that ran nothing
neg_bad=""; empty=""
for f in "${FORMATS[@]}"; do
  v=${f//-/_}; p=negative_${v}_P; n=negative_${v}_F; t=negative_${v}_T
  [ "$(tp_negative_state "${!p}" "${!n}" "${!t}")" = graded-red ] || neg_bad="$neg_bad $f"
  t=subject_${v}_T
  [ "${!t}" -gt 0 ] || empty="$empty $f"
done
negative_state=graded-red; [ -z "$neg_bad" ] || negative_state=not-red
# the gate's report: the tool's own counts summed over the five formats; no control leg exists (header), so it is not-run
sp=0; sf=0; ss=0; st=0
for f in "${FORMATS[@]}"; do
  v=${f//-/_}
  for k in P F S T; do s=subject_${v}_$k; case $k in P) sp=$((sp + ${!s}));; F) sf=$((sf + ${!s}));; S) ss=$((ss + ${!s}));; T) st=$((st + ${!s}));; esac; done
done
tp_report Oaklight/llm-comply "$LC_VERSION" "$LC_SHA256" "$sp" "$sf" "$ss" "$st" not-run "$negative_state"
if [ -n "$neg_bad" ]; then
  tp_verdict fail true "the negative control (a peer answering 404) was not red for:$neg_bad"
elif [ -n "$empty" ]; then
  tp_verdict fail false "the tool reported no subject tests for:$empty"
elif [ "$wire" -ne 0 ] || [ "$sf" -ne "$((wire + model))" ]; then
  # the second test catches a failure the tool counted and the row reader did not attribute
  tp_verdict fail false "llm-comply $LC_VERSION (unarmed, independent check): subject passes:$summary $sf failed, $wire failing ids wire, $model needs a real model; see blame.tsv"
else
  tp_verdict not-run false "llm-comply $LC_VERSION is unarmed (the tool ships no reference endpoint) and an independent check only; subject passes:$summary $wire failing ids wire, $model needs a real model; see blame.tsv"
fi
echo "JUDGE-DONE $TP_SUITE wire=$wire needs_a_real_model=$model log=$CONFORMANCE_OUT/blame.tsv"
