#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Shared steps of the third-party judge launchers (third-party-anthropic.sh, third-party-cohere.sh,
# third-party-open-responses.sh, third-party-realtime.sh) and of the integration suites
# (testing/integration/openai-sdk.sh, which ends on tp_exit_by_verdict; llm-comply.sh and the cohere row, which end on
# tp_exit_unless_failed): they run on the conformance build machine (the conformance-product job),
# where a third party's suite runs AS ITS AUTHORS PROVIDE IT. Nothing here edits a judge: a launcher
# stages the pinned source, boots the binary under test, and gives the judge an address and a key.
#
# Env (all launchers): CONFORMANCE_OUT  an empty directory for the evidence and verdict.json
#                      BUSBAR_BIN       the engine release binary under test (an absolute path)
#                      BUSBAR_CONFORMANCE_SUBJECT[_SHA256], BUSBAR_CONFORMANCE_SUBJECT_PLUGIN[_SHA256],
#                      BUSBAR_CONFORMANCE_PLUGINS_DIR (the gate) or BUSBAR_CONFORMANCE_SELF_PACK, BUSBAR_CONFORMANCE_PACK_*,
#                      BUSBAR_TEST_HARNESS_BIN (the product driver): the engine a launcher boots and its packs (tp_plugins)
#                      TP_HOME          staged judges (the harness sets it: the staged tools directory)
#                      TP_PORT_BASE     first of the loopback ports one launcher uses (default 18480)
#                      CONFORMANCE_SELECTION  the row's selection cell (`select=...`, `deselect=...`, `preset=...`; empty
#                                       or `-`: everything the judge runs), set by the product driver or stated on the
#                                       gate row; tp_selection passes it verbatim as the judge's own selection argument
# The binary needs a newer libc than the machine's: it runs in the ubuntu image, on the host network.
# Secrets (admin token, signing key, caller key) are made here, kept in mode-600 files, never printed.
set -euo pipefail

# The gate (busbar-conformance gate) runs a row with P and the staged instruments under /opt/busbar-conformance and
# sets no TP_HOME; the product driver sets TP_HOME and TP_INSTRUMENTS to that same staged directory.
TP_HOME="${TP_HOME:-${TP_INSTRUMENTS:-/opt/busbar-conformance}}"
TP_PORT_BASE="${TP_PORT_BASE:-18480}"
TP_ENGINE_IMAGE="${TP_ENGINE_IMAGE:-ubuntu:24.04@sha256:562111b88caa79c71391c0c4d3c2114a7d5c35915c20561fd893cb1e07929e6b}"
TP_NGINX_IMAGE="${TP_NGINX_IMAGE:-nginx:stable@sha256:755983e0e0e568e4c86297cc91485d7a6f9fb73e42d8a19cdba3eac9e8b8cfc9}"

tp_die() { echo "third-party: $*" >&2; exit 1; }

tp_setup() { # tp_setup <suite id>
  TP_SUITE=$1
  : "${CONFORMANCE_OUT:?the evidence directory}" "${BUSBAR_BIN:?the busbar binary under test}"
  [ -x "$BUSBAR_BIN" ] || tp_die "$BUSBAR_BIN is not an executable file"
  mkdir -p "$CONFORMANCE_OUT"; mkdir -p "$TP_HOME/src" 2> /dev/null || true  # absent off the conformance machine: tp_source then reads the staged bundle
  TP_W="$CONFORMANCE_OUT/work"; mkdir -p "$TP_W"
  TP_CONTAINERS=""; TP_PIDS=""
  trap tp_cleanup EXIT
}

tp_cleanup() {
  local c p
  for c in $TP_CONTAINERS; do docker rm -f "$c" > /dev/null 2>&1 || true; done
  for p in $TP_PIDS; do kill "$p" 2> /dev/null || true; done
  rm -f "$TP_W"/engine-*/signing.key "$TP_W"/engine-*/operator-token "$TP_W"/nginx-*.conf
}

tp_stage_git() { # tp_stage_git <dir> <url> <commit>: the pinned revision, unmodified
  local d=$1 u=$2 s=$3
  [ -d "$d/.git" ] || git clone -q "$u" "$d"
  [ "$(git -C "$d" rev-parse HEAD)" = "$s" ] || { git -C "$d" fetch -q origin "$s" || true; git -C "$d" checkout -q "$s"; }
  [ "$(git -C "$d" rev-parse HEAD)" = "$s" ] || tp_die "$d is not at $s"
  # against HEAD, not the index: a staged edit is an edit too
  git -C "$d" diff --quiet HEAD -- || tp_die "$d has edits to tracked files: a third-party suite is not ours to edit"
}

tp_fetch() { # tp_fetch <file> <sha256> <seconds> <url>: the pinned file, fetched again when the cached copy is not at
  # its digest. A download reaches <file> only whole and verified, so an interrupted one never stays in the cache.
  local t="$1.part.$$"
  if [ -f "$1" ] && echo "$2  $1" | sha256sum -c - > /dev/null 2>&1; then return 0; fi
  if curl -fsSL --max-time "$3" -o "$t" "$4" && echo "$2  $t" | sha256sum -c - > /dev/null 2>&1 && mv -f "$t" "$1"; then return 0; fi
  rm -f "$t"
  return 1
}

tp_source() { # tp_source <bundle> <dir> <url> <commit>: the pinned source dir on stdout. The CI job's staged bundle
  # (busbar-release ci/instruments.tsv row of the suite: $TP_INSTRUMENTS/<bundle>/{src,revision}, fetched by commit
  # outside the forge's git rules) when it is at <commit>; else the conformance machine's clone (tp_stage_git).
  local s="${TP_INSTRUMENTS:-/opt/busbar-conformance}/$1"
  if [ -d "$s/src" ] && [ "$(cat "$s/revision" 2> /dev/null)" = "$4" ]; then printf '%s\n' "$s/src"; return 0; fi
  tp_stage_git "$2" "$3" "$4" >&2 && printf '%s\n' "$2"
}

tp_uv() { # tp_uv [<bundle>]: the pinned uv on PATH and its cache in the job's temporary directory (never the evidence directory, which is uploaded). The CI job's staged
  # bundle (busbar-release ci/instruments.tsv row of the suite: $TP_INSTRUMENTS/<bundle>/uv/bin, ci/instruments/uv-stage.sh)
  # is the one source; a uv already on PATH is used only when the suite names no bundle. Nothing is read from the machine.
  local u="${TP_INSTRUMENTS:-/opt/busbar-conformance}/${1:-}/uv/bin"
  if [ -n "${1:-}" ] && [ -x "$u/uv" ]; then PATH="$u:$PATH"
  elif [ -n "${1:-}" ] || ! command -v uv > /dev/null; then tp_die "uv is not staged (${1:-no bundle} $u): the instrument row of the suite stages it (busbar-release ci/instruments/uv-stage.sh)"; fi
  export PATH UV_CACHE_DIR="${UV_CACHE_DIR:-${TMPDIR:-/tmp}/busbar-third-party-uv-cache}"
}

tp_wait_http() { # tp_wait_http <url> <seconds> [<container>]: any HTTP status counts as up
  # With <container>, a container that is no longer running (it exited, or --rm removed it) fails at once: waiting out
  # the timeout for a listener that cannot come up only burns the job (plane-llm 38522: every suite waited 60 s on an
  # engine that had refused its config and exited).
  local deadline=$((SECONDS + $2)) remaining st
  while (( (remaining = deadline - SECONDS) > 0 )); do
    if [ -n "${3:-}" ]; then
      st=$(timeout "$remaining" docker inspect -f "{{.State.Running}}" "$3" 2> /dev/null || true)
      [ "$st" = true ] || { echo "third-party: container $3 is not running (${st:-gone}); not waiting for $1" >&2; return 1; }
    fi
    (( SECONDS < deadline )) || break
    if curl -s --connect-timeout 1 --max-time 1 -o /dev/null "$1"; then return 0; fi
    (( SECONDS < deadline )) || break
    sleep 1
  done
  return 1
}

tp_plugins() { # tp_plugins <engine dir>: the packs the job hands over, staged in <engine dir>/plugins (the container's
  # /work/plugins). Sets TP_BUSBAR (the binary that admits them) and TP_PLUGINS (config.yaml's `plugins:` block, empty
  # when no pack is handed over). Core alone (BUSBAR_BIN) links no store, secret module or plane (testing/conformance/
  # plugins): with plugins enabled it opens a native bootstrap pack only when plugins.fetch pins its exact SHA-256, and a
  # pinned file already in plugins.dir is used with no network (busbar-release product/subject.rs plugins_block).
  # Under the gate (busbar-release gate.rs suite_env): the gate's named subject, the engine-green test-harness core, with
  # the candidate pack and every companion sealed with the job's throwaway first-party key; a subject or candidate that
  # does not hash to the SHA-256 the gate states boots nothing. Otherwise (the product driver): this repository's own
  # pack and its companions (BUSBAR_CONFORMANCE_SELF_PACK, BUSBAR_CONFORMANCE_PACK_<REPO>), admitted by the harness build
  # when one is handed over. Unsigned packs are never allowed: a pack the binary cannot verify is refused at boot.
  local d="$1/plugins" f v sum packs=()
  TP_BUSBAR=$BUSBAR_BIN; TP_PLUGINS=""
  if [ -n "${BUSBAR_CONFORMANCE_SUBJECT:-}" ]; then
    # sha256sum -c skips a line it cannot read and still exits 0 when another line verified: each digest must be one
    for sum in "${BUSBAR_CONFORMANCE_SUBJECT_SHA256:-}" "${BUSBAR_CONFORMANCE_SUBJECT_PLUGIN_SHA256:-}"; do
      [[ $sum =~ ^[0-9a-f]{64}$ ]] || tp_die "the gate states no SHA-256 for its subject or candidate pack (got '$sum')"
    done
    printf '%s  %s\n%s  %s\n' "${BUSBAR_CONFORMANCE_SUBJECT_SHA256:-}" "$BUSBAR_CONFORMANCE_SUBJECT" \
      "${BUSBAR_CONFORMANCE_SUBJECT_PLUGIN_SHA256:-}" "${BUSBAR_CONFORMANCE_SUBJECT_PLUGIN:-}" | sha256sum -c - > /dev/null 2>&1 \
      || tp_die "the gate's subject or candidate pack does not hash to the SHA-256 the gate states"
    TP_BUSBAR=$BUSBAR_CONFORMANCE_SUBJECT
    packs=("$BUSBAR_CONFORMANCE_SUBJECT_PLUGIN")
    for f in "${BUSBAR_CONFORMANCE_PLUGINS_DIR:?the gate names a subject but no companion packs}"/*.tar.gz; do
      if [ -f "$f" ]; then packs+=("$f"); fi
    done
  else
    for v in $(compgen -e); do
      case $v in BUSBAR_CONFORMANCE_SELF_PACK | BUSBAR_CONFORMANCE_PACK_*) if [ -n "${!v}" ]; then packs+=("${!v}"); fi ;; esac
    done
    if [ ${#packs[@]} -gt 0 ] && [ -n "${BUSBAR_TEST_HARNESS_BIN:-}" ]; then TP_BUSBAR=$BUSBAR_TEST_HARNESS_BIN; fi
  fi
  [ ${#packs[@]} -gt 0 ] || return 0
  mkdir -p "$d" && cp "${packs[@]}" "$d/" || tp_die "the packs could not be staged in $d"
  TP_PLUGINS="plugins:
  enabled: true
  dir: \"/work/plugins\"
  fetch:"
  for f in "$d"/*.tar.gz; do
    sum=$(sha256sum "$f" | cut -c1-64) && [ ${#sum} -eq 64 ] || tp_die "$f could not be hashed"
    TP_PLUGINS="$TP_PLUGINS
    - { url: \"https://conformance.forge.example/plugins/${f##*/}\", sha256: \"$sum\" }"
  done
  TP_PLUGINS="$TP_PLUGINS
secrets:
  file: { module: file }
  env: { module: env }"
}

tp_engine() { # tp_engine <name> <data port> <admin port> <providers.yaml text> <settings blocks text> [-e VAR=value ...]
  local name=$1 data=$2 admin=$3 providers=$4 blocks=$5; shift 5
  local w="$TP_W/engine-$name" asha envs=() cn="tp-engine-$name-$data"
  mkdir -p "$w"; tp_plugins "$w"
  while [ $# -gt 0 ]; do envs+=(-e "$2"); shift 2; done
  # The harness core reads the job's throwaway first-party key from its environment (busbar root/boot.rs); docker passes
  # the value through by name, never on a command line.
  if [ -n "${BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY:-}" ]; then envs+=(-e BUSBAR_TEST_HARNESS_FIRST_PARTY_KEY); fi
  # a new file under a tight umask: the key is never readable by others, not even before the chmod
  rm -f "$w/signing.key"
  ( umask 077
    docker run --rm -u "$(id -u):$(id -g)" -v "$TP_BUSBAR:/busbar:ro" "$TP_ENGINE_IMAGE" /busbar --generate-signing-key > "$w/signing.key" 2> /dev/null )
  chmod 600 "$w/signing.key"
  [ -s "$w/signing.key" ] || tp_die "the binary generated no signing key"
  TP_ADMIN_TOKEN=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
  ( umask 077; printf '%s' "$TP_ADMIN_TOKEN" > "$w/operator-token" )
  asha=$(printf '%s' "$TP_ADMIN_TOKEN" | sha256sum | cut -c1-64)
  printf '%s\n' "$providers" > "$w/providers.yaml"
  local cors="" chain="[keys]"
  if [[ -n ${TP_BROWSER_ORIGIN:-} ]]; then
    cors="  cors: { module: cors, settings: { allowed_origins: ['$TP_BROWSER_ORIGIN'], allow_methods: [POST], allow_headers: [authorization, content-type], expose_headers: [x-vercel-ai-ui-message-stream] } }"
    chain="[cors, keys]"
  fi
  cat > "$w/config.yaml" << EOF
config_version: 1
providers_file: "/work/providers.yaml"
listen: "127.0.0.1:$data"
listen_insecure_transport: { accept: [plaintext], reason: "loopback conformance run" }
admin_listen: "127.0.0.1:$admin"
admin_listen_insecure_transport: { accept: [plaintext], reason: "loopback conformance run" }
$TP_PLUGINS
store: { module: memory }
public_url: "http://127.0.0.1:$data"
identity-providers:
$cors
  admin-tokens: { module: admin-tokens, settings: { sha256: "$asha" } }
auth:
  chain: $chain
  signing_key: { file: "/work/signing.key" }
  admin_auth: [admin-tokens]
groups:
  conformance:
    limits: [{ requests: 100000, per: day }]
$blocks
EOF
  local run=(docker run -u "$(id -u):$(id -g)" --network host -v "$TP_BUSBAR:/busbar:ro" -v "$w:/work" -w /work
    -e BUSBAR_CONFIG=/work/config.yaml "${envs[@]}")
  "${run[@]}" --rm "$TP_ENGINE_IMAGE" /busbar --version > "$w/version.txt" 2>&1 || true
  # no --validate: it does not open the secret instances a provider key needs; a refused config shows at boot
  "${run[@]}" -d --name "$cn" "$TP_ENGINE_IMAGE" /busbar > /dev/null
  TP_CONTAINERS="$TP_CONTAINERS $cn"
  tp_wait_http "http://127.0.0.1:$data/livez" 60 "$cn" || { docker logs "$cn" 2>&1 | tail -30 >&2; tp_die "the binary did not come up"; }
}

tp_pools() { # tp_pools <provider> <pool>[=<upstream model>] ...: the 1.6 model plane section in TP_POOLS, its grant in TP_GRANT
  # The one shape every launcher writes (plane-llm docs/configuration.md; busbar-release drive.rs beranekio_blocks, the
  # passing llm-openai subject): everything under the root `pools:` (1.6 has no root `models:` or `llm:`), the plane's
  # acceptance of the plaintext loopback upstream, the lanes under `pools.models`, and one pool row per model the judge
  # sends, whose one member is the lane `<pool>-lane` at <provider> sending <upstream model> (default: the pool name) on
  # the wire. TP_GRANT is those pool names as JSON strings, comma-separated, for the caller key's `allowed_pools`. A
  # launcher appends further keys of the section (`default_models:`) at two spaces of indent.
  local provider=$1 a pool up lanes="" rows=""; shift
  TP_GRANT=""
  for a in "$@"; do
    pool=${a%%=*}; up=${a#*=}
    lanes="$lanes
    $pool-lane:
      provider: $provider
      max_concurrent: 50
      upstream_model: \"$up\""
    rows="$rows
  \"$pool\":
    members: [{ model: $pool-lane }]"
    TP_GRANT="$TP_GRANT${TP_GRANT:+,}\"$pool\""
  done
  TP_POOLS="pools:
  insecure_transport: { accept: plaintext, reason: \"loopback conformance upstream\" }
  models:$lanes$rows"
}

tp_mint() { # tp_mint <admin port> <json body>: the caller key on stdout
  curl -s -X POST -H "Authorization: Bearer $TP_ADMIN_TOKEN" -H 'content-type: application/json' -d "$2" \
    "http://127.0.0.1:$1/api/v1/admin/keys" | sed -n 's/.*"token"[ ]*:[ ]*"\([^"]*\)".*/\1/p'
}

tp_nginx() { # tp_nginx <name> <conf file>: the harness proxy (the pinned image, host network); its container in TP_NGINX_LAST
  local cn="tp-nginx-$1-$TP_PORT_BASE"
  docker run -d --rm --name "$cn" --network host -v "$2:/etc/nginx/nginx.conf:ro" "$TP_NGINX_IMAGE" > /dev/null
  TP_CONTAINERS="$TP_CONTAINERS $cn"; TP_NGINX_LAST=$cn
}

tp_nginx_404() { # tp_nginx_404 <port>: the negative-control peer, which answers 404 to every call
  local f="$TP_W/nginx-404-$1.conf"
  printf 'worker_processes 1;\npid /tmp/nginx-404-%s.pid;\nevents { worker_connections 64; }\nhttp { access_log off; server { listen 127.0.0.1:%s; location / { return 404; } } }\n' "$1" "$1" > "$f"
  tp_nginx "404-$1" "$f"
  tp_wait_http "http://127.0.0.1:$1/" 30 "$TP_NGINX_LAST" || tp_die "the 404 peer did not come up"
}

tp_verdict() { # tp_verdict <pass|fail|not-run> <armed true|false> <reason, no quotes>
  printf '{"suite":"%s","status":"%s","armed":%s,"reason":"%s"}\n' "$TP_SUITE" "$1" "$2" "$3" > "$CONFORMANCE_OUT/verdict.json"
}

tp_exit_by_verdict() { # an integration suite's last step: exit 0 only when its verdict.json status is pass (the unjudged
  # run, busbar-conformance gate --unjudged, reads no verdict, only the exit status)
  local s
  s=$(sed -n 's/^{"suite":"[^"]*","status":"\([^"]*\)".*/\1/p' "$CONFORMANCE_OUT/verdict.json" 2> /dev/null || true)
  [ "$s" = pass ] || { echo "third-party: ${TP_SUITE:-the suite}: verdict ${s:-missing}" >&2; exit 1; }
}

tp_exit_unless_failed() { # the last step of an unjudged check that no control leg can ever arm (llm-cohere-sdk, llm-comply):
  # red on a fail verdict or none; `not-run` there means the subject passed and nothing exists to arm it, which is not red
  local s
  s=$(sed -n 's/^{"suite":"[^"]*","status":"\([^"]*\)".*/\1/p' "$CONFORMANCE_OUT/verdict.json" 2> /dev/null || true)
  case "$s" in pass | not-run) ;; *) echo "third-party: ${TP_SUITE:-the suite}: verdict ${s:-missing}" >&2; exit 1 ;; esac
}

tp_result() { # tp_result <leg> <passed> <failed> <total> <log>: one line per leg, to stdout and result.tsv
  printf 'JUDGE\t%s\t%s\tpassed=%s\tfailed=%s\ttotal=%s\tlog=%s\n' "$TP_SUITE" "$1" "$2" "$3" "$4" "$5" | tee -a "$CONFORMANCE_OUT/result.tsv"
}

tp_registry() { # sources the Artifact Registry helpers (ar_token, ar_npmrc, ...) of the policy checkout P
  [ -f "${P:-}/conformance/instruments/registry.sh" ] || tp_die "no \$P/conformance/instruments/registry.sh (P=${P:-unset}): the policy checkout"
  . "$P/conformance/instruments/registry.sh"
}

tp_tester_count() { # tp_tester_count <log>: "<passed> <failed> 0 <total>" from the beranekio tester's own `  [PASS] name` / `  [FAIL] name: why` rows
  local p f summary
  p=$(grep -cE '^  \[PASS\] ' "$1" || true)
  f=$(grep -cE '^  \[FAIL\] ' "$1" || true)
  summary=$(sed -nE 's/^([0-9]+) of ([0-9]+) suites passed$/\1 \2/p' "$1")
  [ "$summary" = "$p $(( p + f ))" ] && [ "$(( p + f ))" -gt 0 ] \
    || tp_die "the tester's summary is missing, repeated or disagrees with its case rows"
  echo "$p $f 0 $(( p + f ))"
}

tp_control_state() { # tp_control_state <passed> <failed> <total> of the control leg: pass | fail (the judge against its own reference passes every case)
  if [ "$1" -gt 0 ] && [ "$2" -eq 0 ] && [ "$3" -gt 0 ]; then echo pass; else echo fail; fi
}

tp_negative_state() { # tp_negative_state <passed> <failed> <total> [<pytest sessions>]
  if [ "$1" -eq 0 ] && [ "$2" -gt 0 ] && [ "$3" -gt 0 ] && [ "${4-1}" -gt 0 ]; then
    echo graded-red
  else
    echo not-red
  fi
}

tp_report() { # tp_report <suite name> <version> <commit> <passed> <failed> <skipped> <total> <control pass|fail|not-run> <negative graded-red|not-red|not-run>
  # $CONFORMANCE_OUT/report.json (busbar.conformance.report/1) for `busbar-conformance gate`: the subject's counts as
  # the judge itself printed them (never a tally of this script's), and the state of each control leg. A leg that was
  # not run is `not-run`, never a pass. No baseline: no row here pins an exact failing set for its control.
  local n kind=ours origin=ours
  # These run the upstream conformance judge as its authors define it. SDK selections,
  # browser checks and integration checks are ours even when they use upstream inputs.
  case "$1" in
    beranekio/openai-compatibility-tester | openresponses/openresponses) kind=conformance; origin=third-party ;;
  esac
  for n in "$4" "$5" "$6" "$7"; do [[ $n =~ ^[0-9]+$ ]] || tp_die "tp_report: not a count: $n"; done
  case "$1$2$3" in *[\"\\]*) tp_die "tp_report: a quote or backslash in the suite identity" ;; esac
  case "$8" in pass | fail | not-run) ;; *) tp_die "tp_report: control state $8" ;; esac
  case "$9" in graded-red | not-red | not-run) ;; *) tp_die "tp_report: negative control state $9" ;; esac
  printf '{"schema":"busbar.conformance.report/1","kind":"%s","origin":"%s","suite":{"name":"%s","version":"%s","commit":"%s"},"passed":%s,"total":%s,"failed":%s,"skipped":%s,"controls":{"control":"%s","negative_control":"%s","baseline":null}}\n' \
    "$kind" "$origin" "$1" "$2" "$3" "$4" "$7" "$5" "$6" "$8" "$9" > "$CONFORMANCE_OUT/report.json"
}

tp_pytest_count() { # tp_pytest_count <log>: "<passed> <failed+errors> <skipped> <total> <sessions>", summed over EVERY pytest
  # session the judge's script printed (a vendor scripts/test runs several: Pydantic v2 and v1, one per Python, its own
  # extra MCP run); each session's final `=== ... in 9.1s ===` line is read. Deselected ids did not run: not in the total.
  local line p=0 f=0 s=0 x=0 n=0 c
  while IFS= read -r line; do
    n=$((n + 1))
    for c in $(printf '%s' "$line" | grep -oE '[0-9]+ passed' | grep -oE '[0-9]+' || true); do p=$((p + c)); done
    for c in $(printf '%s' "$line" | grep -oE '[0-9]+ (failed|errors?)' | grep -oE '[0-9]+' || true); do f=$((f + c)); done
    for c in $(printf '%s' "$line" | grep -oE '[0-9]+ skipped' | grep -oE '[0-9]+' || true); do s=$((s + c)); done
    for c in $(printf '%s' "$line" | grep -oE '[0-9]+ (xfailed|xpassed)' | grep -oE '[0-9]+' || true); do x=$((x + c)); done
  done < <(sed 's/\x1b\[[0-9;]*m//g' "$1" | grep -E '^=+ .* in [0-9.]+s' || true)
  echo "$p $f $s $(( p + f + s + x )) $n"
}

tp_selection() { # tp_selection <pytest|open-responses|tester>: the pin row's selection cell (CONFORMANCE_SELECTION: the
  # product driver passes busbar-release product-suites.tsv `selection` verbatim; a gate row states it in suites.tsv) as
  # the judge's OWN selection arguments, in the array TP_SEL. `-` or empty: everything the judge runs. A cell the judge
  # has no argument for is refused: the launcher never substitutes a list of its own.
  local cell="${CONFORMANCE_SELECTION:-}" ids
  TP_SEL=()
  case "$1:$cell" in
    pytest:select=?* | pytest:deselect=?* | open-responses:select=?* | tester:select=?* | tester:preset=?*) ids=${cell#*=} ;;
    pytest: | pytest:- | open-responses: | open-responses:-) return 0 ;;
    *) tp_die "selection \`$cell\` is not one the $1 judge takes" ;;
  esac
  case ",$ids," in *,,*) tp_die "selection \`$cell\` names an empty id" ;; esac
  case "$1:$cell" in
    pytest:select=*) IFS=, read -r -a TP_SEL <<< "$ids" ;;
    pytest:deselect=*) local i; IFS=, read -r -a i <<< "$ids"; for ids in "${i[@]}"; do TP_SEL+=(--deselect "$ids"); done ;;
    open-responses:*) TP_SEL=(--filter "$ids") ;;
    tester:*) TP_SEL=(--suites "$ids") ;;
  esac
}

# beranekio/openai-compatibility-tester at the pin of plane-models testing/external-compatibility/judges.json, built
# unmodified from its own source with its own go.mod (the pinned golang image on the host network is the toolchain).
TP_BERANEKIO_REF=65fbb9b836e8f3ce417d10bca1b06a8a789eb528
TP_BERANEKIO_SHA256=5a9c223879739cd9f1383ca9ba9e509d634ccbb661fef0de8c286f899357f09b
tp_beranekio() { # builds $TP_HOME/beranekio/{tester,mock} once, one builder at a time: the CI conformance job runs a
  # repository's suites in parallel (busbar-release ci/conformance.yml) and four of them share this build directory.
  # the gate stages the bundle (beranekio-stage.sh) into the instruments directory: nothing to build or lock
  local d="$TP_HOME/beranekio" manifest="$TP_HOME/beranekio-inputs.json" name digest
  mkdir -p "$TP_HOME"
  if command -v flock > /dev/null; then (flock 8 && tp_beranekio_build) 8> "$TP_HOME/beranekio.lock" || exit 1
  else tp_beranekio_build; fi
  jq -e --arg uri "https://codeload.github.com/beranekio/openai-compatibility-tester/tar.gz/$TP_BERANEKIO_REF" \
    --arg digest "$TP_BERANEKIO_SHA256" \
    '.schema == "busbar.native-conformance-inputs/1" and
     any(.bundles.beranekio.provenance[]; .uri == $uri and .sha256 == $digest)' "$manifest" > /dev/null \
    || tp_die "the staged beranekio manifest does not match the pinned source archive"
  for name in tester mock; do
    digest=$(sha256sum "$d/$name")
    digest=${digest%% *}
    jq -e --arg name "$name" --arg digest "$digest" \
      '.bundles.beranekio.files[$name].sha256 == $digest' "$manifest" > /dev/null \
      || tp_die "the staged beranekio $name differs from its manifest"
  done
}
tp_beranekio_build() { # every step dies by itself: the caller's `|| exit 1` turns errexit off in here
  local d="$TP_HOME/beranekio" a
  if [ -x "$d/tester" ] && [ -x "$d/mock" ] && [ "$(cat "$d/revision" 2> /dev/null)" = "$TP_BERANEKIO_REF" ]; then return 0; fi
  mkdir -p "$d/src"
  a="$d/beranekio-$TP_BERANEKIO_REF.tar.gz"
  tp_fetch "$a" "$TP_BERANEKIO_SHA256" 120 "https://codeload.github.com/beranekio/openai-compatibility-tester/tar.gz/$TP_BERANEKIO_REF" \
    || tp_die "the beranekio archive could not be fetched at its pinned digest"
  tar -xzf "$a" -C "$d/src" --strip-components 1 || tp_die "the beranekio archive did not unpack"
  docker run --rm -u "$(id -u):$(id -g)" -v "$d:/b" -w /b/src -e GOCACHE=/b/go-cache -e GOMODCACHE=/b/go-mod -e GOPATH=/b/go-path \
    -e GOFLAGS=-mod=readonly -e CGO_ENABLED=0 "${TP_GO_IMAGE:-golang:1.26@sha256:dd1390438221f8eeb6ac8d2c298a22a55a7212a09d2e66bee100f6103e036d62}" \
    sh -c 'go build -modcacherw -o /b/tester ./cmd/openai-compatibility-tester && go build -modcacherw -o /b/mock ./cmd/mockserver' \
    || tp_die "the tester did not build"
  OUT="$d" SCRATCH="$d" sh "${P:?the policy checkout}/conformance/instruments/manifest.sh" beranekio \
    "https://codeload.github.com/beranekio/openai-compatibility-tester/tar.gz/$TP_BERANEKIO_REF" "$TP_BERANEKIO_SHA256" \
    || tp_die "the beranekio manifest was not written"
  echo "$TP_BERANEKIO_REF" > "$d/revision"
}

tp_beranekio_mock() { # tp_beranekio_mock <port>: the tester's own mockserver, in the background
  "$TP_HOME/beranekio/mock" -addr "127.0.0.1:$1" > "$CONFORMANCE_OUT/mock-$1.log" 2>&1 &
  TP_PIDS="$TP_PIDS $!"
  tp_wait_http "http://127.0.0.1:$1/v1/models" 30 || tp_die "the tester's mockserver did not come up"
}
