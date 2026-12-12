#!/usr/bin/env bash
# The scaler service's entrypoint (compose.yaml, `--profile scale` and
# `--profile mcp`; week 7, day 5): `board scale` with the docker provider,
# through the socket proxy.
#
# It reads the admin token the board wrote to the shared volume, registers
# the `scaler` worker the first time (kind scaler: its capabilities are the
# pools it may scale) or gives it a new token on every later start, and
# runs the scaler with that token, kept in a private temp dir. On SIGTERM
# (`docker compose stop` or `down`) the scaler stops every instance it
# started and disables their slots.
set -euo pipefail

say() { echo "scaler: $*" >&2; }

board=/magent/target/release/board
board_url="${BOARD_URL:-http://board:7700}"
id="${MAGENT_SCALER_ID:-scaler}"
owner="${MAGENT_AGENTS_OWNER:-magent}"
# The pools this scaler may scale, as docker/pools/ seeds them.
pools="${MAGENT_SCALER_POOLS:-planners classifiers}"

token_file=/var/lib/magent/admin.token
for _ in $(seq 60); do
  [ -s "$token_file" ] && break
  sleep 0.5
done
if [ ! -s "$token_file" ]; then
  say "no admin token in $token_file. The board's volume holds a database whose"
  say "token was issued elsewhere; 'docker compose down -v' deletes it and starts afresh."
  exit 1
fi
admin="$(cat "$token_file")"

call() {
  BOARD_TOKEN="$admin" "$board" "$@" --url "$board_url" --json
}
token_of() {
  node -e "process.stdout.write(JSON.parse(require('fs').readFileSync(0, 'utf8')).token)"
}

tokens="$(mktemp -d)"
chmod 700 "$tokens"
if call worker show "$id" >/dev/null 2>&1; then
  reply="$(call worker rotate-token "$id")"
  say "new token for $id"
else
  can=()
  for pool in $pools; do can+=(--can "$pool"); done
  reply="$(call worker register --id "$id" --kind scaler --owner "$owner" "${can[@]}")"
  say "registered $id (scales: $pools)"
fi
(umask 077; printf '%s' "$reply" | token_of >"$tokens/token")
unset admin

say "the docker provider reaches ${DOCKER_HOST:-the default socket}; instances run ${MAGENT_DOCKER_IMAGE:-?} on ${MAGENT_DOCKER_NETWORK:-the default bridge}"
exec env -u BOARD_TOKEN BOARD_TOKEN_FILE="$tokens/token" \
  "$board" scale --url "$board_url" --instance-url "$board_url" \
  --state-dir "$tokens/state" --stop-on-exit
