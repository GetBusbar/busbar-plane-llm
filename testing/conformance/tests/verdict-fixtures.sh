#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Offline regression entry: bash testing/conformance/tests/verdict-fixtures.sh.
# No provider, container, compiler, or network access is used.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export TP_HOME="${TP_HOME:-unused-fixture-home}"
. "$here/third-party-lib.sh"
fail() { printf 'fixture failed: %s\n' "$*" >&2; exit 1; }
reject() { if "$@"; then fail "unexpected acceptance: $*"; fi; }

tp_negative_complete 3 0 3 0 3 || fail 'complete red roster'
# The launchers require zero passes, but historically allow individually skipped cases.
tp_negative_complete 3 0 2 1 3 || fail 'complete roster with genuine failures and skip'
reject tp_negative_complete 3 0 0 0 0
reject tp_negative_complete 3 0 1 0 1
reject tp_negative_complete 3 0 0 3 3
reject tp_negative_complete 3 1 2 0 3
reject tp_negative_complete 3 0 2 0 3
reject tp_negative_complete 0 0 0 0 0

expected=$'a\nb\nc'
tp_roster_matches "$expected" $'c\na\nb' || fail 'roster order should not matter'
reject tp_roster_matches "$expected" $'a\nb'
reject tp_roster_matches "$expected" $'a\nb\nb'
reject tp_roster_matches "$expected" $'a\nb\nd'
reject tp_roster_matches '' ''

# A green or empty subject must reach its verdict/DONE after filtering blame.
for status in fail failed; do
  output=$(printf 'pass\ta\tgreen\n' | tp_failed_rows "$status" | while IFS=$'\t' read -r row; do printf '%s\n' "$row"; done)
  [ -z "$output" ] || fail 'green blame is not empty'
  printf '' | tp_failed_rows "$status" | while IFS= read -r row; do fail 'empty input emitted blame'; done
  output=$(printf '%s\ta\tred\npass\tb\tgreen\n' "$status" | tp_failed_rows "$status")
  [ "$output" = "$status"$'\ta\tred' ] || fail 'failed row lost'
done

# Setup/collection errors are not evidence that a running test rejected the peer.
[ "$(printf '= 2 failed, 1 skipped in 0.10s =\n' | tp_pytest_failed_count)" = 2 ] || fail 'genuine pytest failures'
[ "$(printf '= 3 errors in 0.10s =\n' | tp_pytest_failed_count)" = 0 ] || fail 'errors counted as failures'
tp_roster_complete 3 "$expected" || fail 'complete roster count'
reject tp_roster_complete 4 "$expected"
tp_status_counts 0 2 1 <(printf 'failed\ta\nfailed\tb\nskipped\tc\n') || fail 'actual status counts'
reject tp_status_counts 0 3 0 <(printf 'failed\ta\nfailed\tb\n')
reject tp_status_counts 0 3 0 <(printf 'error\ta\nerror\tb\nerror\tc\n')
# The parser reads each log for its summary and roster, so use seekable files.
fixture_dir=$(mktemp -d "${TMPDIR:-/tmp}/conformance-verdicts.XXXXXXXX")
trap 'rm -f "$fixture_dir/control.log" "$fixture_dir/negative.log"; rmdir "$fixture_dir"' EXIT
control=$'PASSED tests/t.py::a\nPASSED tests/t.py::b\n= 2 passed in 0.10s ='
printf '%s\n' "$control" > "$fixture_dir/control.log"
pytest_negative() {
  local log=$1
  shift
  printf '%s\n' "$log" > "$fixture_dir/negative.log"
  tp_pytest_negative "$fixture_dir/control.log" "$fixture_dir/negative.log" "$@"
}
pytest_negative $'FAILED tests/t.py::a - rejected\nFAILED tests/t.py::b - rejected\n= 2 failed in 0.10s =' 2 0 2 0 2 || fail 'complete pytest negative IDs'
reject pytest_negative $'FAILED tests/t.py::a\n= 1 failed in 0.10s =' 2 0 1 0 1
reject pytest_negative $'ERROR tests/t.py::a\nERROR tests/t.py::b\n= 2 errors in 0.10s =' 2 0 2 0 2
reject pytest_negative $'FAILED tests/t.py::a\nERROR tests/t.py::b\n= 1 failed, 1 error in 0.10s =' 2 0 2 0 2
echo 'CONFORMANCE-FIXTURES-DONE'
