#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 Busbar Inc and contributors
# Prepare official clients for either the source-owned root fixture or standalone CI driver.
set -euo pipefail
[ "${CI:-}" = true ] && [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] \
  || { echo 'Codex qualification requires Linux x86_64 CI' >&2; exit 2; }
[ "$#" = 1 ] || { echo 'usage: prepare.sh <fresh-tool-directory>' >&2; exit 2; }
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
[ ! -e "$1" ] || { echo 'Codex tool directory must be fresh' >&2; exit 2; }
mkdir -p "$1"
client_tools="$(cd "$1" && pwd)"
printf '[]\n' > "$client_tools/clients.json"
while IFS=$'\t' read -r version digest url; do
  case "$version" in ''|'#'*) continue ;; esac
  case "$version" in 0.159.0|0.169.0) ;; *) echo 'Unreviewed client version' >&2; exit 2 ;; esac
  tool="$client_tools/$version"
  mkdir "$tool"
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 \
    --connect-timeout 15 --max-time 180 "$url" --output "$tool/client.tar.gz"
  printf '%s  %s\n' "$digest" "$tool/client.tar.gz" | sha256sum --check --status
  # Extract only one named member to a chosen file; archive paths are never written.
  tar -xOzf "$tool/client.tar.gz" codex-x86_64-unknown-linux-musl > "$tool/codex"
  chmod 500 "$tool/codex"
  timeout 30 "$tool/codex" --version > "$tool/version.txt"
  grep -Fx "codex-cli $version" "$tool/version.txt" >/dev/null
  executable_digest="$(sha256sum "$tool/codex" | cut -d' ' -f1)"
  jq --arg version "$version" --arg binary "$tool/codex" --arg archive_sha256 "$digest" \
    --arg executable_sha256 "$executable_digest" \
    '. + [{version:$version,binary:$binary,archive_sha256:$archive_sha256,executable_sha256:$executable_sha256}]' \
    "$client_tools/clients.json" > "$client_tools/clients.next.json"
  mv "$client_tools/clients.next.json" "$client_tools/clients.json"
  rm "$tool/client.tar.gz"
done < "$repo/testing/codex-client/clients.tsv"
jq -e 'map(.version) == ["0.159.0","0.169.0"]' "$client_tools/clients.json" >/dev/null
