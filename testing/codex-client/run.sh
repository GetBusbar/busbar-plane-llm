#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
# Runs inside the existing LLM conformance job AFTER its published-host fixture is ready.
# No production downloads or additional CI job. A missing assembled fixture is a refusal.
set -euo pipefail
[ "${CI:-}" = true ] && [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] \
  || { echo 'Codex qualification requires Linux x86_64 CI' >&2; exit 2; }
: "${BUSBAR_CODEX_FIXTURE:?Path to the assembled gateway fixture JSON is required}"
: "${BUSBAR_CODEX_OUTPUT:?An explicit fresh evidence directory is required}"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
[ -f "$BUSBAR_CODEX_FIXTURE" ] || { echo 'Assembled gateway fixture is missing' >&2; exit 2; }
[ ! -e "$BUSBAR_CODEX_OUTPUT" ] || { echo 'Codex evidence directory must be fresh' >&2; exit 2; }
mkdir -p "$BUSBAR_CODEX_OUTPUT"
BUSBAR_CODEX_OUTPUT="$(cd "$BUSBAR_CODEX_OUTPUT" && pwd)"
while IFS=$'\t' read -r version digest url; do
  case "$version" in ''|'#'*) continue ;; esac
  case "$version" in 0.159.0|0.169.0) ;; *) echo 'Unreviewed client version' >&2; exit 2 ;; esac
  tool="$BUSBAR_CODEX_OUTPUT/tool-$version"
  mkdir "$tool"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    --connect-timeout 15 --max-time 180 "$url" --output "$tool/client.tar.gz"
  printf '%s  %s\n' "$digest" "$tool/client.tar.gz" | sha256sum --check --status
  # Extract only the single named executable to a chosen destination; archive paths are never written.
  tar -xOzf "$tool/client.tar.gz" codex-x86_64-unknown-linux-musl > "$tool/codex"
  chmod 700 "$tool/codex"
  timeout 30 "$tool/codex" --version > "$tool/version.txt"
  grep -Fx "codex-cli $version" "$tool/version.txt" >/dev/null
  sha256sum "$tool/codex" > "$tool/executable.sha256"
  cargo run --locked --manifest-path "$repo/Cargo.toml" -p busbar-plane-llm-plugin \
    --example codex_client -- "$tool/codex" "$BUSBAR_CODEX_FIXTURE" "$BUSBAR_CODEX_OUTPUT/client-$version"
  rm "$tool/client.tar.gz" "$tool/codex"
done < "$repo/testing/codex-client/clients.tsv"
