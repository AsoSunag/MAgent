#!/usr/bin/env bash
# The scale profile's check (week 7, day 5, design decision 19), in the
# quickstart CI job and runnable locally: `docker compose --profile scale
# up`, then the scaler must start one container for each of Compose's pools
# (planners and classifiers, min: 1) through the socket proxy; each must
# join with its own code and work a task; and stopping the scaler must stop
# both containers and disable their slots. The images must be there
# already. Ends with `docker compose down -v`, which deletes the board's
# data.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
compose=(docker compose --profile scale)

fail() {
  echo "scale-ci: $*" >&2
  "${compose[@]}" ps -a >&2 || true
  "${compose[@]}" logs scaler socket-proxy 2>&1 | tail -n 60 >&2 || true
  for c in $(docker ps -aq --filter label=org.magent.scope=magent); do
    echo "--- $(docker inspect -f '{{.Name}}' "$c")" >&2
    docker logs "$c" 2>&1 | tail -n 20 >&2 || true
  done
  exit 1
}
cleanup() { "${compose[@]}" down -v >/dev/null 2>&1 || true; }
trap cleanup EXIT

# The instances of this scope that run, by pool.
running() {
  docker ps --filter label=org.magent.scope=magent --filter "label=org.magent.pool=$1" -q | wc -l
}

"${compose[@]}" down -v >/dev/null 2>&1 || true
# The MAgent images are built already and never pulled; the proxy's is.
"${compose[@]}" pull --quiet socket-proxy || fail "could not pull the socket proxy's image"
"${compose[@]}" up -d --wait --pull never || fail "the board, the proxy or the scaler did not come up"

# The admin token, and a board command run with it in the board container.
admin="$(docker compose exec -T board cat /var/lib/magent/admin.token | tr -d '\r\n')"
board() { docker compose exec -T -e BOARD_TOKEN="$admin" board board "$@" --json; }

for _ in $(seq 60); do
  [ "$(running planners)" -eq 1 ] && [ "$(running classifiers)" -eq 1 ] && break
  sleep 2
done
[ "$(running planners)" -eq 1 ] || fail "no planners instance after 120 s"
[ "$(running classifiers)" -eq 1 ] || fail "no classifiers instance after 120 s"
echo "scale-ci: the scaler started planners-1 and classifiers-1 in containers"

# Each instance runs locked down, on the workers network, and its own
# entrypoint joined with the code.
for pool in planners classifiers; do
  c="$(docker ps -q --filter label=org.magent.scope=magent --filter "label=org.magent.pool=$pool")"
  caps="$(docker inspect -f '{{.HostConfig.CapDrop}} {{.HostConfig.AutoRemove}} {{.HostConfig.NetworkMode}} {{len .Mounts}}' "$c")"
  [ "$caps" = "[ALL] true magent-workers 0" ] || fail "$pool's container is not locked down: $caps"
  # Read the logs whole first: under pipefail, `logs | grep -q` fails with
  # SIGPIPE when grep stops at the match while logs is still writing.
  joined=""
  for _ in $(seq 30); do
    logs="$(docker logs "$c" 2>&1)"
    grep -q 'joined; running' <<<"$logs" && { joined=1; break; }
    sleep 1
  done
  [ -n "$joined" ] || fail "$pool-1 did not join"
done
# An instance cannot reach Docker: the proxy is on a network it is not on.
c="$(docker ps -q --filter label=org.magent.scope=magent --filter label=org.magent.pool=planners)"
if docker exec "$c" node -e "require('net').connect(2375, 'socket-proxy').on('connect', () => process.exit(0)).on('error', () => process.exit(1))" 2>/dev/null; then
  fail "an instance reached the socket proxy"
fi
echo "scale-ci: both joined with their own codes, locked down, with no way to Docker"

# The classifier instance works a task, with fake models.
task="$(board task create --type classify-task --input title='Write the release notes' \
  --input-json candidates='[{"type":"release-notes.draft"},{"type":"chore"}]' |
  python3 -I -c 'import json, sys; t = json.load(sys.stdin); print((t.get("task") or t)["id"])')"
state=""
for _ in $(seq 60); do
  state="$(board task show "$task" | python3 -I -c 'import json, sys; t = json.load(sys.stdin); print((t.get("task") or t)["state"])')"
  case "$state" in queued|claimed) sleep 1 ;; *) break ;; esac
done
case "$state" in queued|claimed) fail "classifiers-1 did not work task $task (still $state)" ;; esac
echo "scale-ci: classifiers-1 worked a classify-task ($state)"

# Stopping the scaler stops its instances and disables their slots.
"${compose[@]}" stop scaler >/dev/null
for _ in $(seq 20); do
  [ "$(docker ps -aq --filter label=org.magent.scope=magent | wc -l)" -eq 0 ] && break
  sleep 1
done
[ "$(docker ps -aq --filter label=org.magent.scope=magent | wc -l)" -eq 0 ] ||
  fail "instances are left after the scaler stopped"
for worker in planners-1 classifiers-1; do
  status="$(board worker show "$worker" | python3 -I -c 'import json, sys; w = json.load(sys.stdin); print((w.get("worker") or w)["status"])')"
  [ "$status" = disabled ] || fail "$worker is $status after the scaler stopped, not disabled"
done
echo "scale-ci: stopping the scaler stopped both containers and disabled their slots"
