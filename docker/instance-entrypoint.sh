#!/usr/bin/env bash
# The entrypoint of a worker the docker provider starts (week 7, day 5,
# design decision 19): one container per slot of a pool, on the demo image.
#
# The provider gives the container the slot's one-time join code in
# BOARD_JOIN_CODE, with BOARD_URL. This trades the code for the slot's
# token (`board worker join`), keeps the token in a private folder in this
# container only, forgets the code, and runs the pool's command with
# BOARD_TOKEN_FILE naming the token. Neither the scaler nor the provider
# ever holds the token.
#
#   entrypoint: [/magent/scripts/instance-entrypoint.sh]
#   command: [node, dist/main.js, --role, plan]
set -euo pipefail

say() { echo "instance ${MAGENT_WORKER:-?}: $*" >&2; }

board=/magent/target/release/board
if [ -z "${BOARD_JOIN_CODE:-}" ]; then
  say "no BOARD_JOIN_CODE: this entrypoint is for workers the docker provider starts"
  exit 64
fi
if [ "$#" -eq 0 ]; then
  say "no command to run once joined"
  exit 64
fi

# Fake models unless an API key was passed, as in the demo; MAGENT_FAKE_MODELS,
# if set, decides on its own.
if [ -z "${MAGENT_FAKE_MODELS:-}" ]; then
  if [ -n "${ANTHROPIC_API_KEY:-}" ]; then
    export MAGENT_FAKE_MODELS=0
  else
    export MAGENT_FAKE_MODELS=1
  fi
fi

# Tracing, as on the board: on only when the collector resolves (Compose's
# --profile otel).
if [ -z "${OTEL_EXPORTER_OTLP_ENDPOINT:-}" ] && [ -n "${MAGENT_OTEL_COLLECTOR:-}" ] &&
  getent hosts "$MAGENT_OTEL_COLLECTOR" >/dev/null 2>&1; then
  export OTEL_EXPORTER_OTLP_ENDPOINT="http://$MAGENT_OTEL_COLLECTOR:4318"
fi

tokens="$(mktemp -d)"
chmod 700 "$tokens"
export BOARD_TOKEN_FILE="$tokens/token"
# The board may still be starting when the scaler is quick: a refused
# connection is retried, a refused code is not (it may be spent).
for attempt in $(seq 10); do
  if out="$("$board" worker join 2>&1)"; then
    break
  fi
  case "$out" in
    *"could not reach the board"*) [ "$attempt" -lt 10 ] && { sleep 1; continue; } ;;
  esac
  say "the join failed: $out"
  exit 1
done
unset BOARD_JOIN_CODE
say "joined; running $*"
exec "$@"
