#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# The third-party OpenAI endpoint assessment: beranekio/openai-compatibility-tester (MIT), run as its
# author provides it against an actual busbar binary. The run itself is
# `busbar-conformance product suite llm-openai` (example-private/busbar-release,
# crates/busbar-release-conformance): control (the tester's own mockserver), negative control (a peer
# that answers 404 to every call), then the subject with a key minted by its own admin API and the
# tester's mockserver as the provider. The whole pinned roster runs; nothing is filtered.
set -euo pipefail
: "${CONFORMANCE_OUT:?the evidence directory}" "${BUSBAR_BIN:?the busbar binary under test}"
: "${BUSBAR_LABEL:?the engine commit or release tag of that binary}" "${P:?the busbar-release checkout}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tool="${BUSBAR_CONFORMANCE_BIN:-busbar-conformance}"
exec "$tool" product suite llm-openai --policy "$P" --bin "$BUSBAR_BIN" --label "$BUSBAR_LABEL" \
  --out "$CONFORMANCE_OUT" --plane "$here" --port-base "${CONFORMANCE_PORT_BASE:-18400}"
