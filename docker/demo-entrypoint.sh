#!/usr/bin/env bash
# The demo service's entrypoint (compose.yaml): read the admin token the
# board wrote to the shared volume, pick fake or real models, and run
# scripts/demo.sh against the board service on the mounted clone. Every
# argument goes on to demo.sh after the defaults, so a later one wins:
#
#   docker compose run --rm demo                          # v0.2..v0.3, asks at each review
#   docker compose run --rm demo --range v0.3..v1.0.0     # another range of the clone
#   docker compose run --rm demo --yes                    # fake models only: approve all, ship
set -euo pipefail

say() { echo "demo: $*" >&2; }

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
BOARD_ADMIN_TOKEN="$(cat "$token_file")"
export BOARD_ADMIN_TOKEN

# Fake models unless .env holds an API key; MAGENT_FAKE_MODELS, if set,
# decides on its own.
if [ -z "${MAGENT_FAKE_MODELS:-}" ]; then
  if [ -n "${ANTHROPIC_API_KEY:-}" ]; then
    export MAGENT_FAKE_MODELS=0
  else
    export MAGENT_FAKE_MODELS=1
  fi
fi
case "$(printf '%s' "$MAGENT_FAKE_MODELS" | tr '[:upper:]' '[:lower:]')" in
  1|true) say "fake models: no API key needed, nothing billed" ;;
  *) say "real models with the ANTHROPIC_API_KEY from .env: this run costs money" ;;
esac

# Tracing, as on the board (docker/board-entrypoint.sh): under Compose's
# --profile otel, MAGENT_OTEL_COLLECTOR names Jaeger, and the workers' spans
# join each run's trace there. Without the profile the name does not
# resolve, and tracing stays off.
if [ -z "${OTEL_EXPORTER_OTLP_ENDPOINT:-}" ] && [ -n "${MAGENT_OTEL_COLLECTOR:-}" ] &&
  getent hosts "$MAGENT_OTEL_COLLECTOR" >/dev/null 2>&1; then
  export OTEL_EXPORTER_OTLP_ENDPOINT="http://$MAGENT_OTEL_COLLECTOR:4318"
  say "tracing to $OTEL_EXPORTER_OTLP_ENDPOINT"
fi

exec /magent/scripts/demo.sh \
  --board-url "${BOARD_URL:-http://board:7700}" \
  --db /var/lib/magent/board.sqlite \
  --repo /repo \
  --range v0.2..v0.3 \
  "$@"
