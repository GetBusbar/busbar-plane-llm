#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
# Existing LLM conformance job only, AFTER its published-host fixture is ready.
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
bash "$repo/testing/codex-client/prepare.sh" "$BUSBAR_CODEX_OUTPUT/tools"
while IFS= read -r entry; do
  version="$(jq -r '.version' <<< "$entry")"
  binary="$(jq -r '.binary' <<< "$entry")"
  digest="$(jq -r '.executable_sha256' <<< "$entry")"
  printf '%s  %s\n' "$digest" "$binary" | sha256sum --check --status
  cargo run --locked --manifest-path "$repo/Cargo.toml" -p busbar-plane-models-plugin \
    --example codex_client -- "$binary" "$BUSBAR_CODEX_FIXTURE" "$BUSBAR_CODEX_OUTPUT/client-$version"
  rm "$binary"
done < <(jq -c '.[]' "$BUSBAR_CODEX_OUTPUT/tools/clients.json")
