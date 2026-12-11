#!/usr/bin/env bash
# The tracing check (week 6, design decision 14), in the quickstart CI job
# and runnable locally: `docker compose --profile otel up`, one
# release-notes run with fake models on the last two merged PRs of this
# checkout (as quickstart-ci.sh does), then Jaeger must hold exactly one
# trace from the board, rooted in one span, that covers every task type of
# the run, with the workers' invoke_agent spans in it (day 7). The images must be there already. Ends with `docker compose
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
  if curl -fsS "$query" -o "$traces" 2>/dev/null && grep -q '"sign-off"' "$traces" &&
    grep -q '"invoke_agent release-notes-agent/translator"' "$traces"; then break; fi
  sleep 2
done
python3 -I - "$traces" <<'PY'
import json, sys
data = json.load(open(sys.argv[1]))
def service(rs):
    for a in rs.get("resource", {}).get("attributes", []):
        if a["key"] == "service.name":
            return a["value"]["stringValue"]
spans = [dict(s, service=service(rs)) for rs in data["result"]["resourceSpans"]
         for ss in rs["scopeSpans"] for s in ss["spans"]]
traces = {s["traceId"] for s in spans}
types = {a["value"]["stringValue"] for s in spans for a in s.get("attributes", [])
         if a["key"] == "magent.task.type"}
ids = {s["spanId"] for s in spans}
roots = [s["name"] for s in spans if not s.get("parentSpanId")]
orphans = [s["name"] for s in spans if s.get("parentSpanId") and s["parentSpanId"] not in ids]
want = {"release-notes.run", "summarise-pr", "release-notes.draft", "translate", "sign-off"}
# The workers' spans: one invoke_agent per claim an agent worked, each the
# child of the board's claim span, and the parent of the board's submit.
agents = {a["value"]["stringValue"] for s in spans if s["name"].startswith("invoke_agent ")
          for a in s.get("attributes", []) if a["key"] == "magent.task.type"}
by_id = {s["spanId"]: s for s in spans}
submits = [s for s in spans if s["name"] == "submit" and s["service"] == "magent-board"]
agent_submits = [s for s in submits if by_id.get(s.get("parentSpanId"), {}).get("name", "").startswith("invoke_agent ")]
services = sorted({s["service"] for s in spans})
print(f"otel-ci: {len(traces)} trace(s), {len(spans)} spans from {services}, roots {roots}, types {sorted(types)}")
print(f"otel-ci: invoke_agent spans for {sorted(agents)}; {len(agent_submits)} of {len(submits)} submits below one")
problems = []
if len(traces) != 1: problems.append("the run is not one trace")
if roots != ["task.create"] or orphans: problems.append("the trace is not one tree rooted at the run's create")
if not want <= types: problems.append(f"the trace misses {sorted(want - types)}")
agent_types = want - {"sign-off"}   # a person signs off
if not agent_types <= agents: problems.append(f"no invoke_agent span for {sorted(agent_types - agents)}")
if any(by_id.get(s.get("parentSpanId"), {}).get("name") != "claim" for s in spans if s["name"].startswith("invoke_agent ")):
    problems.append("an invoke_agent span is not the child of a claim")
if not agent_submits: problems.append("no submit is the child of a worker's span")
if problems:
    sys.exit("otel-ci: " + "; ".join(problems))
print("otel-ci: the run is one trace in Jaeger, the workers' spans included")
PY

# Day 8: the web UI's task page links to <trace UI>/trace/<trace id>. The
# board, at its loopback port, must name that same trace for the run, and
# Jaeger must find it by that id. Jaeger's UI is a single-page app that
# answers 200 for any /trace/... path, so ask its API, which answers 404
# for an id it does not hold.
board="${BOARD_PORT_URL:-http://127.0.0.1:${MAGENT_BOARD_PORT:-7700}}"
admin="$(docker compose exec -T board cat /var/lib/magent/admin.token | tr -d '\r\n')"
run="$(curl -fsS -H "Authorization: Bearer $admin" "$board/tasks?type=release-notes.run" |
  python3 -I -c 'import json, sys; print(json.load(sys.stdin)[0]["id"])')"
trace_id="$(curl -fsS -H "Authorization: Bearer $admin" "$board/tasks/$run/trace" |
  python3 -I -c 'import json, sys; print(json.load(sys.stdin)["trace_id"] or "")')"
python3 -I - "$traces" "$trace_id" <<'PY'
import base64, json, sys
data = json.load(open(sys.argv[1]))
want = sys.argv[2]
def hexid(v):
    # Jaeger's v3 API writes OTLP JSON: hex ids, or base64 in some builds.
    if len(v) == 32: return v.lower()
    return base64.b64decode(v).hex()
ids = {hexid(s["traceId"]) for rs in data["result"]["resourceSpans"] for ss in rs["scopeSpans"] for s in ss["spans"]}
if not want or ids != {want}:
    sys.exit(f"otel-ci: the board names trace {want!r} for the run, Jaeger holds {sorted(ids)}")
print(f"otel-ci: the board names the run's trace {want}")
PY
curl -fsS -o /dev/null "$jaeger/api/v3/traces/$trace_id" || {
  echo "otel-ci: Jaeger has no trace $trace_id, which the task page links to at $jaeger/trace/$trace_id" >&2
  exit 1
}
echo "otel-ci: Jaeger holds trace $trace_id, the task page's link $jaeger/trace/$trace_id"
