#!/usr/bin/env bash
# The agents service's entrypoint (compose.yaml, `--profile mcp`): the two
# workers the MCP server's create_plan needs, always on beside the board.
#
#   plan-agent       --role plan        works `plan`: a confirmed plan becomes
#                                       its `plan.step` tasks (code, no model)
#   task-classifier  --role classifier  works `classify-task`: a type for each
#                                       plan step, with Claude
#
# It reads the admin token the board wrote to the shared volume, registers
# each worker the first time (or gives it a new token on every later start,
# as demo.sh does), and runs both. If either stops, the other is stopped and
# the container exits, so Compose's restart policy starts both again.
set -euo pipefail

say() { echo "agents: $*" >&2; }

board=/magent/target/release/board
board_url="${BOARD_URL:-http://board:7700}"
owner="${MAGENT_AGENTS_OWNER:-magent}"
worker_dir=/magent/workers/release-notes-agent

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

# Fake models unless .env holds an API key, as in the demo; MAGENT_FAKE_MODELS,
# if set, decides on its own.
if [ -z "${MAGENT_FAKE_MODELS:-}" ]; then
  if [ -n "${ANTHROPIC_API_KEY:-}" ]; then
    export MAGENT_FAKE_MODELS=0
  else
    export MAGENT_FAKE_MODELS=1
  fi
fi
case "$(printf '%s' "$MAGENT_FAKE_MODELS" | tr '[:upper:]' '[:lower:]')" in
  1|true) say "fake models: the classifier's suggestions are keyword fakes, nothing billed" ;;
  *) say "real models with the ANTHROPIC_API_KEY from .env: each suggestion costs money" ;;
esac

# Tracing, as on the board and in the demo: on only under --profile otel.
if [ -z "${OTEL_EXPORTER_OTLP_ENDPOINT:-}" ] && [ -n "${MAGENT_OTEL_COLLECTOR:-}" ] &&
  getent hosts "$MAGENT_OTEL_COLLECTOR" >/dev/null 2>&1; then
  export OTEL_EXPORTER_OTLP_ENDPOINT="http://$MAGENT_OTEL_COLLECTOR:4318"
  say "tracing to $OTEL_EXPORTER_OTLP_ENDPOINT"
fi

# A board command with the admin token; its JSON answer on stdout.
call() {
  BOARD_TOKEN="$admin" "$board" "$@" --url "$board_url" --json
}
# The worker's token, from a register or rotate-token answer on stdin.
token_of() {
  node -e "process.stdout.write(JSON.parse(require('fs').readFileSync(0, 'utf8')).token)"
}

# The tokens live only in this container's memory and a private temp dir:
# a new one is issued at every start.
tokens="$(mktemp -d)"
chmod 700 "$tokens"

# id role can
workers="plan-agent plan plan
task-classifier classifier classify-task"

while read -r id role can; do
  if call worker show "$id" >/dev/null 2>&1; then
    reply="$(call worker rotate-token "$id")"
    verb="new token for"
  else
    reply="$(call worker register --id "$id" --kind agent --owner "$owner" --can "$can")"
    verb="registered"
  fi
  (umask 077; printf '%s' "$reply" | token_of >"$tokens/$id")
  say "$verb $id ($role, claims $can)"
done <<<"$workers"

pids=()
stop() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  rm -rf "$tokens"
}
trap stop EXIT
trap 'exit 0' INT TERM

while read -r id role can; do
  (cd "$worker_dir" && BOARD_URL="$board_url" BOARD_TOKEN_FILE="$tokens/$id" \
    exec node dist/main.js --role "$role") &
  pids+=("$!")
  say "started $id (pid $!)"
done <<<"$workers"

# Either worker stopping ends the container; the trap stops the other.
set +e
wait -n
status=$?
say "a worker stopped (exit $status); stopping the other"
exit "$status"
