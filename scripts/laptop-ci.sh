#!/usr/bin/env bash
# The laptop quickstart (docs/laptop.md, week 7 day 8), unattended, as the
# demo-sh CI job runs it: `board up` with examples/laptop/pools, three
# classify-task steps queued, the pool grows from 0 to 2 with the process
# provider, the workers submit, a person approves one, and the pool goes
# back to 0 once they are idle. Needs the board built (cargo build -p
# magent-cli) and the reference worker built (workers/release-notes-agent:
# npm ci && npm run build).
#
#   scripts/laptop-ci.sh
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
work="$root/.magent/laptop-ci"
rm -rf "$work"
mkdir -p "$work"

fail() { echo "laptop-ci: $*" >&2; exit 1; }
board=""
for candidate in target/release/board target/debug/board; do
  [ -x "$candidate" ] && { board="$root/$candidate"; break; }
done
[ -n "$board" ] || fail "no board binary: cargo build -p magent-cli"
[ -f workers/release-notes-agent/dist/main.js ] || fail "the reference worker is not built"

export BOARD_URL=http://127.0.0.1:7712
unset BOARD_TOKEN BOARD_TOKEN_FILE
log="$work/up.log"
"$board" up --db "$work/board.sqlite" --pools examples/laptop/pools --addr 127.0.0.1:7712 >"$log" 2>&1 &
up=$!
trap 'kill "$up" 2>/dev/null || true' EXIT

# Wait for a line in the board's log, for up to $2 seconds.
wait_for() {
  local deadline=$((SECONDS + $2))
  until grep -q -- "$1" "$log"; do
    kill -0 "$up" 2>/dev/null || fail "board up exited; see $log"
    [ "$SECONDS" -lt "$deadline" ] || fail "no '$1' in the board's log after $2 s"
    sleep 1
  done
}

wait_for "board: serving" 30
admin="$(grep -o 'mgt_[0-9a-f]*' "$log" | head -n 1)"
[ -n "$admin" ] || fail "no admin token"
"$board" worker register --token "$admin" --id me --kind human --owner me >"$work/me.txt"
export BOARD_TOKEN="$(grep -o 'mgt_[0-9a-f]*' "$work/me.txt")"
for step in "Fix the flaky login test" "Write the v1.3.0 release notes" "Rename the scaler flag"; do
  "$board" task create --type classify-task --input "title=$step" \
    --input-json 'candidates=[{"type":"chore"},{"type":"release-notes.draft"}]' >/dev/null
done
"$board" demand

wait_for "scale: classifiers: 0 -> 2" 30
deadline=$((SECONDS + 90))
until [ "$("$board" inbox | grep -c 'awaiting_approval')" -eq 3 ]; do
  [ "$SECONDS" -lt "$deadline" ] || { "$board" inbox; fail "the workers did not submit all three"; }
  sleep 1
done
task="$("$board" inbox | grep 'awaiting_approval' | head -n 1 | awk '{print $1}')"
"$board" approve "$task"

# idle_seconds is 30 in the example pool.
wait_for "scale: classifiers: 2 -> 0" 90
[ -z "$(ls -A "$work/board.scale/process" 2>/dev/null)" ] || fail "an instance's folder is left: $(ls "$work/board.scale/process")"
"$board" pool show classifiers | grep -q "pool_scaled  2 -> 0" || fail "no pool_scaled 2 -> 0 in the pool's history"

kill -INT "$up"
wait_for "board: stopped" 30
trap - EXIT
"$board" replay --check --db "$work/board.sqlite"
echo "laptop-ci: passed"
