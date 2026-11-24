#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Shared steps of the third-party judge launchers (third-party-anthropic.sh, third-party-cohere.sh,
# third-party-realtime.sh): they run on the conformance build machine (the conformance-product job),
# where a third party's suite runs AS ITS AUTHORS PROVIDE IT. Nothing here edits a judge: a launcher
# stages the pinned source, boots the binary under test, and gives the judge an address and a key.
#
# Env (all launchers): CONFORMANCE_OUT  an empty directory for the evidence and verdict.json
#                      BUSBAR_BIN       the engine release binary under test (an absolute path)
#                      TP_HOME          staged judges (the harness sets it: the staged tools directory)
#                      TP_PORT_BASE     first of the loopback ports one launcher uses (default 18480)
# The binary needs a newer libc than the machine's: it runs in the ubuntu image, on the host network.
# Secrets (admin token, signing key, caller key) are made here, kept in mode-600 files, never printed.
set -euo pipefail

TP_HOME="${TP_HOME:?TP_HOME: the staged judges directory (the conformance harness sets it)}"
TP_PORT_BASE="${TP_PORT_BASE:-18480}"
TP_ENGINE_IMAGE="${TP_ENGINE_IMAGE:-ubuntu:24.04}"
TP_NGINX_IMAGE="${TP_NGINX_IMAGE:-nginx:stable}"

tp_die() { echo "third-party: $*" >&2; exit 1; }

tp_setup() { # tp_setup <suite id>
  TP_SUITE=$1
  # Offline parser/verdict regressions run through the existing conformance CI entry.
  bash "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/tests/verdict-fixtures.sh"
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
  git -C "$d" diff --quiet || tp_die "$d has edits to tracked files: a third-party suite is not ours to edit"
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

tp_wait_http() { # tp_wait_http <url> <seconds>: any HTTP status counts as up
  local i
  for i in $(seq 1 "$2"); do
    [ "$(curl -s -o /dev/null -w '%{http_code}' "$1" || true)" != 000 ] && return 0
    sleep 1
  done
  return 1
}

tp_engine() { # tp_engine <name> <data port> <admin port> <providers.yaml text> <settings blocks text> [-e VAR=value ...]
  local name=$1 data=$2 admin=$3 providers=$4 blocks=$5; shift 5
  local w="$TP_W/engine-$name" asha envs=() cn="tp-engine-$name-$data"
  mkdir -p "$w"
  while [ $# -gt 0 ]; do envs+=(-e "$2"); shift 2; done
  docker run --rm -u "$(id -u):$(id -g)" -v "$BUSBAR_BIN:/busbar:ro" "$TP_ENGINE_IMAGE" /busbar --generate-signing-key > "$w/signing.key" 2> /dev/null
  chmod 600 "$w/signing.key"
  [ -s "$w/signing.key" ] || tp_die "the binary generated no signing key"
  TP_ADMIN_TOKEN=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
  ( umask 077; printf '%s' "$TP_ADMIN_TOKEN" > "$w/operator-token" )
  asha=$(printf '%s' "$TP_ADMIN_TOKEN" | sha256sum | cut -c1-64)
  printf '%s\n' "$providers" > "$w/providers.yaml"
  cat > "$w/config.yaml" << EOF
config_version: 1
providers_file: "/work/providers.yaml"
listen: "127.0.0.1:$data"
listen_insecure_transport: { accept: [plaintext], reason: "loopback conformance run" }
admin_listen: "127.0.0.1:$admin"
admin_listen_insecure_transport: { accept: [plaintext], reason: "loopback conformance run" }
store: { module: memory }
public_url: "http://127.0.0.1:$data"
identity-providers:
  admin-tokens: { module: admin-tokens, settings: { sha256: "$asha" } }
auth:
  chain: [keys]
  signing_key: { file: "/work/signing.key" }
  admin_auth: [admin-tokens]
groups:
  conformance:
    limits: [{ requests: 100000, per: day }]
$blocks
EOF
  local run=(docker run -u "$(id -u):$(id -g)" --network host -v "$BUSBAR_BIN:/busbar:ro" -v "$w:/work" -w /work
    -e BUSBAR_CONFIG=/work/config.yaml "${envs[@]}")
  "${run[@]}" --rm "$TP_ENGINE_IMAGE" /busbar --version > "$w/version.txt" 2>&1 || true
  # no --validate: it does not open the secret instances a provider key needs; a refused config shows at boot
  "${run[@]}" -d --name "$cn" "$TP_ENGINE_IMAGE" /busbar > /dev/null
  TP_CONTAINERS="$TP_CONTAINERS $cn"
  tp_wait_http "http://127.0.0.1:$data/livez" 60 || { docker logs "$cn" 2>&1 | tail -30 >&2; tp_die "the binary did not come up"; }
}

tp_mint() { # tp_mint <admin port> <json body>: the caller key on stdout
  curl -s -X POST -H "Authorization: Bearer $TP_ADMIN_TOKEN" -H 'content-type: application/json' -d "$2" \
    "http://127.0.0.1:$1/api/v1/admin/keys" | sed -n 's/.*"token"[ ]*:[ ]*"\([^"]*\)".*/\1/p'
}

tp_nginx() { # tp_nginx <name> <conf file>: the harness proxy (the pinned image, host network)
  local cn="tp-nginx-$1-$TP_PORT_BASE"
  docker run -d --rm --name "$cn" --network host -v "$2:/etc/nginx/nginx.conf:ro" "$TP_NGINX_IMAGE" > /dev/null
  TP_CONTAINERS="$TP_CONTAINERS $cn"
}

tp_nginx_404() { # tp_nginx_404 <port>: the negative-control peer, which answers 404 to every call
  local f="$TP_W/nginx-404-$1.conf"
  printf 'worker_processes 1;\npid /tmp/nginx-404-%s.pid;\nevents { worker_connections 64; }\nhttp { access_log off; server { listen 127.0.0.1:%s; location / { return 404; } } }\n' "$1" "$1" > "$f"
  tp_nginx "404-$1" "$f"
  tp_wait_http "http://127.0.0.1:$1/" 30 || tp_die "the 404 peer did not come up"
}

tp_verdict() { # tp_verdict <pass|fail|not-run> <armed true|false> <reason, no quotes>
  printf '{"suite":"%s","status":"%s","armed":%s,"reason":"%s"}\n' "$TP_SUITE" "$1" "$2" "$3" > "$CONFORMANCE_OUT/verdict.json"
}

tp_result() { # tp_result <leg> <passed> <failed> <total> <log>: one line per leg, to stdout and result.tsv
  printf 'JUDGE\t%s\t%s\tpassed=%s\tfailed=%s\ttotal=%s\tlog=%s\n' "$TP_SUITE" "$1" "$2" "$3" "$4" "$5" | tee -a "$CONFORMANCE_OUT/result.tsv"
}

tp_pytest_count() { # tp_pytest_count <log>: "<passed> <failed+errors> <skipped> <total>" of the first pytest summary line (deselected ids did not run: not in the total)
  local line p f s e x
  line=$(sed 's/\x1b\[[0-9;]*m//g' "$1" | grep -E '^=+ .* in [0-9.]+s' | head -1 || true)
  p=$(printf '%s' "$line" | grep -oE '[0-9]+ passed' | grep -oE '[0-9]+' || true)
  f=$(printf '%s' "$line" | grep -oE '[0-9]+ failed' | grep -oE '[0-9]+' || true)
  e=$(printf '%s' "$line" | grep -oE '[0-9]+ errors?' | grep -oE '[0-9]+' || true)
  s=$(printf '%s' "$line" | grep -oE '[0-9]+ skipped' | grep -oE '[0-9]+' || true)
  x=$(printf '%s' "$line" | grep -oE '[0-9]+ (xfailed|xpassed)' | grep -oE '[0-9]+' | paste -sd+ - || true)
  p=${p:-0}; f=$(( ${f:-0} + ${e:-0} )); s=${s:-0}
  echo "$p $f $s $(( p + f + s + ${x:-0} ))"
}

# beranekio/openai-compatibility-tester at the pin of plane-models testing/external-compatibility/judges.json, built
# unmodified from its own source with its own go.mod (the pinned golang image on the host network is the toolchain).
TP_BERANEKIO_REF=65fbb9b836e8f3ce417d10bca1b06a8a789eb528
TP_BERANEKIO_SHA256=5a9c223879739cd9f1383ca9ba9e509d634ccbb661fef0de8c286f899357f09b
tp_beranekio() { # builds $TP_HOME/beranekio/{tester,mock}
  local d="$TP_HOME/beranekio" a
  if [ -x "$d/tester" ] && [ -x "$d/mock" ] && [ "$(cat "$d/revision" 2> /dev/null)" = "$TP_BERANEKIO_REF" ]; then return 0; fi
  mkdir -p "$d/src"
  a="$d/beranekio-$TP_BERANEKIO_REF.tar.gz"
  [ -f "$a" ] || curl -fsSL --max-time 120 -o "$a" "https://codeload.github.com/beranekio/openai-compatibility-tester/tar.gz/$TP_BERANEKIO_REF"
  echo "$TP_BERANEKIO_SHA256  $a" | sha256sum -c - > /dev/null || tp_die "the beranekio archive does not match its pinned digest"
  tar -xzf "$a" -C "$d/src" --strip-components 1
  docker run --rm -u "$(id -u):$(id -g)" -v "$d:/b" -w /b/src -e GOCACHE=/b/go-cache -e GOMODCACHE=/b/go-mod -e GOPATH=/b/go-path \
    -e GOFLAGS=-mod=readonly -e CGO_ENABLED=0 "${TP_GO_IMAGE:-golang:1.26}" \
    sh -c 'go build -modcacherw -o /b/tester ./cmd/openai-compatibility-tester && go build -modcacherw -o /b/mock ./cmd/mockserver' \
    || tp_die "the tester did not build"
  echo "$TP_BERANEKIO_REF" > "$d/revision"
}

tp_beranekio_mock() { # tp_beranekio_mock <port>: the tester's own mockserver, in the background
  "$TP_HOME/beranekio/mock" -addr "127.0.0.1:$1" > "$CONFORMANCE_OUT/mock-$1.log" 2>&1 &
  TP_PIDS="$TP_PIDS $!"
  tp_wait_http "http://127.0.0.1:$1/v1/models" 30 || tp_die "the tester's mockserver did not come up"
}

# A negative leg must execute the same nonempty selection, with at least one
# genuine failure. Existing launcher policy permits skips, but never passes.
tp_negative_complete() { # expected passed failed skipped total
  local expected=$1 p=$2 f=$3 s=$4 t=$5 n
  for n in "$expected" "$p" "$f" "$s" "$t"; do [[ "$n" =~ ^[0-9]+$ ]] || return 1; done
  [ "$expected" -gt 0 ] && [ "$t" -eq "$expected" ] && [ "$p" -eq 0 ] && [ "$f" -gt 0 ] && [ "$((p + f + s))" -eq "$t" ]
}

tp_roster_matches() { # newline-separated expected IDs, actual IDs; duplicate/missing IDs fail closed
  local expected actual
  [ -n "$1" ] && [ -n "$2" ] || return 1
  expected=$(printf '%s\n' "$1" | LC_ALL=C sort)
  actual=$(printf '%s\n' "$2" | LC_ALL=C sort)
  [ "$expected" = "$actual" ] &&
    [ "$expected" = "$(printf '%s\n' "$1" | LC_ALL=C sort -u)" ] &&
    ! printf '%s\n' "$expected" | awk 'length($0) == 0 { found = 1 } END { exit !found }'
}

tp_failed_rows() { # failure status [TSV file]; unlike grep, empty selection succeeds under pipefail
  awk -F '\t' -v status="$1" '$1 == status' "${2:--}"
}

tp_pytest_failed_count() { # stdin: only test failures, not collection/setup errors
  sed 's/\x1b\[[0-9;]*m//g' | awk '!done && /^=+ .* in [0-9.]+s/ {
    for (i = 2; i <= NF; i++) if ($i ~ /^failed,?$/) { print $(i-1); found = 1; break }
    if (!found) print 0; done = 1
  } END { if (!done) print 0 }'
}

tp_pytest_roster() { # first selected pytest run only; -rA summary IDs
  sed 's/\x1b\[[0-9;]*m//g' "$1" | awk '
    /^=+ .* in [0-9.]+s/ { done = 1 }
    !done && /^(PASSED|FAILED|ERROR|XFAIL|XPASS) tests\// { print $2 }'
}

tp_pytest_negative() { # control-log negative-log expected passed failed+errors skipped total
  local control=$1 negative=$2 expected=$3 p=$4 f=$5 s=$6 t=$7 real
  tp_negative_complete "$expected" "$p" "$f" "$s" "$t" || return 1
  real=$(tp_pytest_failed_count < "$negative")
  [ "$real" -gt 0 ] && [ "$real" -eq "$f" ] || return 1
  # Pytest's skipped summary reports a source location, not the parametrized
  # node ID. Preserve the existing skip policy using count equality in that case.
  if [ "$s" -eq 0 ]; then
    tp_roster_complete "$expected" "$(tp_pytest_roster "$control")" || return 1
    tp_roster_complete "$expected" "$(tp_pytest_roster "$negative")" || return 1
    tp_roster_matches "$(tp_pytest_roster "$control")" "$(tp_pytest_roster "$negative")"
  fi
}

tp_roster_complete() { # expected count, newline-separated IDs
  local count
  tp_roster_matches "$2" "$2" || return 1
  count=$(printf '%s\n' "$2" | awk 'END { print NR }')
  [ "$count" -eq "$1" ]
}

tp_status_counts() { # passed failed skipped TSV-file; rows must agree with the tool's summary
  awk -F '\t' -v p="$1" -v f="$2" -v s="$3" '
    $1 == "pass" || $1 == "passed" { pp++; next }
    $1 == "fail" || $1 == "failed" { ff++; next }
    $1 == "skip" || $1 == "skipped" { ss++; next }
    { invalid = 1 }
    END { exit (invalid || pp != p || ff != f || ss != s) }' "$4"
}
