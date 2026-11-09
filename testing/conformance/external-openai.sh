#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Supplemental external endpoint evaluation. Existing format suites are unchanged.
set -euo pipefail
: "${BUSBAR_CHECKOUT:?actual host checkout required}" "${BUSBAR_PIN:?immutable host revision required}"
: "${CARGO_TARGET_DIR:?task-owned target directory required}" "${CONFORMANCE_OUT:?fresh external evidence directory required}"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
CONFORMANCE_SUITE=llm-openai exec python3 -I "$repo/testing/external-compatibility/run.py" --out "$CONFORMANCE_OUT"
