#!/usr/bin/env bash
# The tracing check (week 6, design decision 14), in the quickstart CI job
# and runnable locally: `docker compose --profile otel up`, one
# release-notes run with fake models on the last two merged PRs of this
# checkout (as quickstart-ci.sh does), then Jaeger must hold exactly one
# trace from the board, rooted in one span, that covers every task type of
# the run. The images must be there already. Ends with `docker compose
# down -v`, which deletes the board's data and Jaeger's traces.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
jaeger="${JAEGER_URL:-http://127.0.0.1:16686}"

mapfile -t merges < <(git log --first-parent --merges --grep '^Merge pull request #' --format=%H -n 3 HEAD)
[ "${#merges[@]}" -eq 3 ] || { echo "otel-ci: fewer than 3 PR merges in this checkout" >&2; exit 1; }
for tag in v0.0.1 v0.0.2; do
  if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    echo "otel-ci: tag $tag already exists; this script tags and deletes it, so delete it first" >&2
    exit 1
  fi
done
cleanup() {
  docker compose --profile demo --profile otel down -v >/dev/null 2>&1 || true
  git tag -d v0.0.1 v0.0.2 >/dev/null 2>&1 || true
}
trap cleanup EXIT
git tag v0.0.1 "${merges[2]}"
git tag v0.0.2 "${merges[0]}"

docker compose --profile demo --profile otel down -v >/dev/null 2>&1 || true
docker compose --profile otel up -d --wait || {
  echo "otel-ci: the board did not come up under --profile otel" >&2
  docker compose --profile otel ps -a >&2 || true
  docker compose --profile otel logs board >&2 || true
  exit 1
}
# Read the logs whole first: under pipefail, `logs | grep -q` fails with
# SIGPIPE when grep stops at the match while logs is still writing.
board_logs="$(docker compose logs board 2>&1)"
grep -q 'exporting traces over OTLP' <<<"$board_logs" || {
  echo "otel-ci: the board did not turn tracing on under --profile otel" >&2
  printf '%s\n' "$board_logs" >&2
  exit 1
}
docker compose run --rm -T -e MAGENT_FAKE_MODELS=1 demo --range v0.0.1..v0.0.2 --yes

# The board sends spans in batches, every few seconds.
start_min=$(date -u -d '-1 hour' +%Y-%m-%dT%H:%M:%SZ)
start_max=$(date -u -d '+1 hour' +%Y-%m-%dT%H:%M:%SZ)
query="$jaeger/api/v3/traces?query.service_name=magent-board&query.start_time_min=$start_min&query.start_time_max=$start_max&query.num_traces=20"
traces="$(mktemp)"
for _ in $(seq 1 30); do
  if curl -fsS "$query" -o "$traces" 2>/dev/null && grep -q '"sign-off"' "$traces"; then break; fi
  sleep 2
done
python3 -I - "$traces" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
spans = [s for rs in data["result"]["resourceSpans"] for ss in rs["scopeSpans"] for s in ss["spans"]]
traces = {s["traceId"] for s in spans}
types = {a["value"]["stringValue"] for s in spans for a in s.get("attributes", [])
         if a["key"] == "magent.task.type"}
ids = {s["spanId"] for s in spans}
roots = [s["name"] for s in spans if not s.get("parentSpanId")]
orphans = [s["name"] for s in spans if s.get("parentSpanId") and s["parentSpanId"] not in ids]
want = {"release-notes.run", "summarise-pr", "release-notes.draft", "translate", "sign-off"}
print(f"otel-ci: {len(traces)} trace(s), {len(spans)} spans, roots {roots}, types {sorted(types)}")
problems = []
if len(traces) != 1: problems.append("the run is not one trace")
if roots != ["task.create"] or orphans: problems.append("the trace is not one tree rooted at the run's create")
if not want <= types: problems.append(f"the trace misses {sorted(want - types)}")
if problems:
    sys.exit("otel-ci: " + "; ".join(problems))
print("otel-ci: the run is one trace in Jaeger")
PY
