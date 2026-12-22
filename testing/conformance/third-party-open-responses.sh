#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Suite llm-open-responses: the Open Responses project's own compliance runner as a third-party judge, run AS ITS
# AUTHORS PROVIDE IT on the conformance build machine (the conformance-product job); never on a developer's Mac.
#
# Judge: github.com/openresponses/openresponses (Apache-2.0) at commit dce9ddb91921427c2ba06901c7dfaf0cc7056799 (the
# repository has no release tag; commit and archive digest are pinned in judges.json), its own
#   OPENRESPONSES_API_KEY=<key> bun run test:compliance --base-url <address>/v1 [--filter <the row's ids>]
# on bun 1.4.2 (the repository's .tool-versions; the release zip for `uname -m`, x64 or aarch64, is verified against its
# published sha256, pinned in judges.json). Its dependencies install from its own bun.lock (`bun install --frozen-lockfile
# --ignore-scripts`: the lifecycle scripts are husky and site tooling, not the runner). Both bun steps run in the pinned ubuntu image on the
# host network. The runner holds POST /v1/responses (plain and streamed) and POST /v1/responses/compact to the Open
# Responses schema. It is the open specification derived from the Responses API, not OpenAI's own document: a pass is
# published as `Open Responses compliance`.
# SELECTION (an argument, never an edit): the pin row's selection (CONFORMANCE_SELECTION: busbar-release
# product-suites.tsv llm-open-responses, the claimed surface of owner ruling D1; the gate row states the same in
# suites.tsv), passed verbatim as the runner's own --filter. `-` runs every test the runner has. The launcher keeps no
# id list of its own; the runner's ids are written to ids.tsv from its own source.
# Legs, run once, each its own count: CONTROL (the runner against the independent Open Responses echo server), NEGATIVE CONTROL
# (a peer answering 404 to every call, which must grade red), SUBJECT SAME-DIALECT (Busbar whose provider speaks
# `protocol: responses`, the echo server upstream) and SUBJECT TRANSLATED (Busbar whose provider speaks `protocol:
# openai`, Chat Completions, the same mockserver upstream). If the mockserver is itself not green under the runner the
# suite has NO control: the verdict says unarmed (not-run), and a test red on both control and subject is the
# reference's or the judge's, listed as such in blame.tsv; a test red on the subject only is Busbar's.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$here/third-party-lib.sh"
tp_setup "${CONFORMANCE_SUITE:-llm-open-responses}"

OR_REF=dce9ddb91921427c2ba06901c7dfaf0cc7056799
OR_SHA256=4f0ac73a8ad4298d78194ed3c09e035bd4887082816683d2901b70345534c139
BUN_VERSION=1.4.2
# the official zip for this machine's architecture (`uname -m`), each pinned to its sha256 in bun-v1.4.2 SHASUMS256.txt
case $(uname -m) in
  x86_64) BUN_ARCH=x64; BUN_SHA256=36368faef7527875d5ffa52e53cd48021741f2a83eb6208a8dd64068d422a913;;
  aarch64) BUN_ARCH=aarch64; BUN_SHA256=54328bbc2d9c8e0c9f892c544d66c57a83b84139e34909e5ee81758f1ac8fda7;;
  *) tp_die "no bun pin for architecture $(uname -m) (x86_64 and aarch64 only)";;
esac
BUN_DIR=bun-linux-$BUN_ARCH

O="$TP_HOME/openresponses"; mkdir -p "$O"
a="$O/openresponses-$OR_REF.tar.gz"
tp_fetch "$a" "$OR_SHA256" 120 "https://codeload.github.com/openresponses/openresponses/tar.gz/$OR_REF" \
  || tp_die "the Open Responses archive could not be fetched at its pinned digest"
if [ "$(cat "$O/revision" 2> /dev/null)" != "$OR_REF" ]; then
  find "$O/src" -mindepth 1 -delete 2> /dev/null || true
  mkdir -p "$O/src"; tar -xzf "$a" -C "$O/src" --strip-components 1; echo "$OR_REF" > "$O/revision"
fi
SRC="$O/src"
[ "$(awk '$1=="bun"{print $2}' "$SRC/.tool-versions")" = "$BUN_VERSION" ] || tp_die "the runner's .tool-versions does not pin bun $BUN_VERSION"
z="$O/bun-$BUN_VERSION-linux-$BUN_ARCH.zip"
tp_fetch "$z" "$BUN_SHA256" 180 "https://github.com/oven-sh/bun/releases/download/bun-v$BUN_VERSION/$BUN_DIR.zip" \
  || tp_die "the bun zip could not be fetched at its pinned digest"
if [ ! -x "$O/bun/$BUN_DIR/bun" ] || [ "$(cat "$O/bun/revision" 2> /dev/null)" != "$BUN_SHA256" ]; then
  # the stamp is the zip's digest: a new pin replaces the unpacked binary, whose path names only the architecture
  find "$O/bun" -mindepth 1 -delete 2> /dev/null || true
  mkdir -p "$O/bun"
  if command -v unzip > /dev/null; then unzip -qo "$z" -d "$O/bun"
  elif command -v bsdtar > /dev/null; then bsdtar -xf "$z" -C "$O/bun"
  else tp_die "neither unzip nor bsdtar is installed to unpack the bun zip"; fi
  chmod +x "$O/bun/$BUN_DIR/bun"
  echo "$BUN_SHA256" > "$O/bun/revision"
fi
mkdir -p "$O/home"
bun() { # bun <args>: the staged bun in the pinned ubuntu image, in the runner's checkout, on the host network
  # OPENRESPONSES_API_KEY goes in by name only (its value never on a command line): the runner reads its key from it
  docker run --rm --network host -u "$(id -u):$(id -g)" -v "$O:/or" -w /or/src -e HOME=/or/home -e BUN_INSTALL_CACHE_DIR=/or/cache -e OPENRESPONSES_API_KEY \
    "$TP_ENGINE_IMAGE" "/or/bun/$BUN_DIR/bun" "$@"
}
bun install --frozen-lockfile --ignore-scripts > "$CONFORMANCE_OUT/bun-install.log" 2>&1 || tp_die "the runner's dependencies did not install (log $CONFORMANCE_OUT/bun-install.log)"

# id <TAB> name, from the runner's own templates
awk '/^    id: "/ { gsub(/.*id: "|",?$/, ""); id = $0 } /^    name: "/ { n = $0; gsub(/.*name: "|",?$/, "", n); print id "\t" n }' \
  "$SRC/src/lib/compliance-tests.ts" > "$CONFORMANCE_OUT/ids.tsv"
tp_selection open-responses

DATA=$TP_PORT_BASE; ADMIN=$((TP_PORT_BASE + 1)); UP=$((TP_PORT_BASE + 2)); PEER=$((TP_PORT_BASE + 3))
DATA2=$((TP_PORT_BASE + 4)); ADMIN2=$((TP_PORT_BASE + 5)); REFERENCE=$((TP_PORT_BASE + 6))

leg() { # leg <name> <base url> <key>: the runner's own command, one run
  # the key through the runner's own OPENRESPONSES_API_KEY, never as a command-line flag: `bun run` echoes the script line and its
  # arguments into the log, which put the caller key into same.log (record f6ba87c7: "the caller key appears in a log")
  OPENRESPONSES_API_KEY="$3" bun run test:compliance --base-url "$2" "${TP_SEL[@]+${TP_SEL[@]}}" > "$CONFORMANCE_OUT/$1.raw" 2>&1 || true
  sed 's/\x1b\[[0-9;]*m//g' "$CONFORMANCE_OUT/$1.raw" > "$CONFORMANCE_OUT/$1.log"; rm -f "$CONFORMANCE_OUT/$1.raw"
  local line P F S T
  line=$(grep -E '^Results: ' "$CONFORMANCE_OUT/$1.log" | tail -1 || true)
  P=$(printf '%s' "$line" | sed -nE 's/^Results: ([0-9]+) passed.*/\1/p'); F=$(printf '%s' "$line" | sed -nE 's/.* ([0-9]+) failed.*/\1/p')
  S=$(printf '%s' "$line" | sed -nE 's/.* ([0-9]+) skipped.*/\1/p'); T=$(printf '%s' "$line" | sed -nE 's/.* ([0-9]+) total$/\1/p')
  P=${P:-0}; F=${F:-0}; S=${S:-0}; T=${T:-0}
  # per test: status <TAB> id <TAB> name (final lines only: the runner also prints running/pending rows)
  grep -E '^(✓|✗) ' "$CONFORMANCE_OUT/$1.log" | sed -E 's/ \([0-9]+ms\)( \[[0-9]+ events\])?$//; s/ \[[0-9]+ events\]$//' | while IFS= read -r l; do
    st=pass; [ "${l:0:1}" = "✗" ] && st=fail; nm=${l:2}
    printf '%s\t%s\t%s\n' "$st" "$(awk -F'\t' -v n="$nm" '$2 == n { print $1; exit }' "$CONFORMANCE_OUT/ids.tsv")" "$nm"
  done > "$CONFORMANCE_OUT/$1.tests.tsv"
  tp_result "$1" "$P" "$F" "$T" "$CONFORMANCE_OUT/$1.log"
  eval "$1_P=$P $1_F=$F $1_S=$S $1_T=$T"
}

tp_beranekio
tp_beranekio_mock "$UP"
[ -x "$O/reference" ] || tp_die "the Open Responses reference server is not staged"
"$O/reference" -addr "127.0.0.1:$REFERENCE" > "$CONFORMANCE_OUT/reference.log" 2>&1 &
TP_PIDS="$TP_PIDS $!"
tp_wait_http "http://127.0.0.1:$REFERENCE/v1/responses" 30 || tp_die "the Open Responses reference server did not come up"
leg control "http://127.0.0.1:$REFERENCE/v1" fixture-only
tp_nginx_404 "$PEER"
leg negative "http://127.0.0.1:$PEER/v1" fixture-only

subject() { # subject <leg name> <engine name> <data> <admin> <provider protocol> <upstream port>
  tp_pools upstream gpt-4o-mini
  tp_engine "$2" "$3" "$4" \
    "upstream:
  protocol: $5
  base_url: \"http://127.0.0.1:$6\"
  error_map: {}" \
    "providers:
  upstream:
    api_key: none
$TP_POOLS"
  KEY=$(tp_mint "$4" "{\"name\":\"conformance\",\"group\":\"conformance\",\"allowed_pools\":[$TP_GRANT]}")
  [ -n "$KEY" ] || tp_die "the admin API minted no caller key"
  leg "$1" "http://127.0.0.1:$3/v1" "$KEY"
  docker logs "tp-engine-$2-$3" > "$CONFORMANCE_OUT/engine-$2.log" 2>&1 || true
  if grep -rqF "$KEY" "$CONFORMANCE_OUT"/*.log 2> /dev/null; then tp_die "the caller key appears in a log"; fi
}
subject same same "$DATA" "$ADMIN" responses "$REFERENCE"
subject xlate xlate "$DATA2" "$ADMIN2" openai "$UP"

# blame: a test red on a subject is Busbar's unless it is red on the control too (the mockserver's or the judge's)
: > "$CONFORMANCE_OUT/blame.tsv"
for s in same xlate; do
  while IFS=$'\t' read -r result id nm; do
    [ "$result" = fail ] || continue
    if grep -qP "^pass\t$id\t" "$CONFORMANCE_OUT/control.tests.tsv"; then who=busbar-plane-models
    else who="not busbar: also red on the control (the reference or the judge)"; fi
    printf '%s\t%s\t%s\t%s\n' "$s" "$id" "$nm" "$who"
  done < "$CONFORMANCE_OUT/$s.tests.tsv" >> "$CONFORMANCE_OUT/blame.tsv"
done
busbar_red=$(grep -c 'busbar-plane-models$' "$CONFORMANCE_OUT/blame.tsv" || true)
red_ids=$(cut -f1,2 "$CONFORMANCE_OUT/blame.tsv" | tr '\t' ':' | paste -sd, - | tr -d '"')
selected=${CONFORMANCE_SELECTION:--}

# the gate's report: the runner's own counts of both subjects (same-dialect and translated) and both controls
if [ "$control_F" -eq 0 ] && [ "$control_S" -eq 0 ]; then control_state=$(tp_control_state "$control_P" "$control_F" "$control_T"); else control_state=fail; fi
# The runner's in-process schema fixture must pass if selected. Every server-dependent row of the
# negative peer must fail. Both kinds of row stay in the judge's run and in its recorded counts.
local_case=response-output-phase-schema
local_passes=$(awk -F '\t' -v id="$local_case" '$1 == "pass" && $2 == id { n++ } END { print n + 0 }' "$CONFORMANCE_OUT/negative.tests.tsv")
local_expected=0
if [ "$selected" = - ] || [[ ",${selected#select=}," == *",$local_case,"* ]]; then local_expected=1; fi
negative_state=not-red
if [ "$local_passes" -eq "$local_expected" ] && [ "$negative_S" -eq 0 ]; then
  negative_state=$(tp_negative_state "$((negative_P - local_passes))" "$negative_F" "$((negative_T - local_passes))")
fi
tp_report openresponses/openresponses "$OR_REF" "$OR_REF" \
  "$((same_P + xlate_P))" "$((same_F + xlate_F))" "$((same_S + xlate_S))" "$((same_T + xlate_T))" \
  "$control_state" "$negative_state"

armed=true; { [ "$control_F" -ne 0 ] || [ "$control_P" -eq 0 ] || [ "$control_S" -ne 0 ]; } && armed=false
if [ "$negative_state" != graded-red ]; then
  tp_verdict fail true "the negative control (a peer answering 404) did not fail every server-dependent case"
elif [ "$same_F" -ne 0 ] || [ "$xlate_F" -ne 0 ] || [ "$same_T" -eq 0 ] || [ "$xlate_T" -eq 0 ] || [ "$same_S" -ne 0 ] || [ "$xlate_S" -ne 0 ]; then
  tp_verdict fail "$armed" "Open Responses compliance, selection $selected: same-dialect $same_P of $same_T passed, translated $xlate_P of $xlate_T passed, control $control_P of $control_T; red (leg:id): $red_ids; see blame.tsv"
elif [ "$armed" = false ]; then
  tp_verdict not-run false "subjects pass ($same_P of $same_T same-dialect, $xlate_P of $xlate_T translated) but the reference is not green under the runner ($control_P of $control_T), so there is no control leg"
else
  tp_verdict pass true "Open Responses compliance, selection $selected: same-dialect $same_P of $same_T, translated $xlate_P of $xlate_T, control $control_P of $control_T"
fi
echo "JUDGE-DONE $TP_SUITE same=$same_P/$same_T translated=$xlate_P/$xlate_T control=$control_P/$control_T busbar_red=$busbar_red log=$CONFORMANCE_OUT/same.log"
