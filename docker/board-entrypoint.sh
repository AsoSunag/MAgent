#!/bin/sh
# The board image's entrypoint: runs `board` with its arguments.
#
# Tracing is off unless OTEL_EXPORTER_OTLP_ENDPOINT is set (design
# decision 14). Compose's `--profile otel` runs Jaeger beside the board, and
# the board's service names it in MAGENT_OTEL_COLLECTOR: when no endpoint
# is set and that host is on the network, the board exports to its OTLP
# HTTP port. Without the profile the name does not resolve, and tracing
# stays off.
if [ -z "${OTEL_EXPORTER_OTLP_ENDPOINT:-}" ] && [ -n "${MAGENT_OTEL_COLLECTOR:-}" ] &&
  getent hosts "$MAGENT_OTEL_COLLECTOR" >/dev/null 2>&1; then
  OTEL_EXPORTER_OTLP_ENDPOINT="http://$MAGENT_OTEL_COLLECTOR:4318"
  export OTEL_EXPORTER_OTLP_ENDPOINT
fi
exec board "$@"
