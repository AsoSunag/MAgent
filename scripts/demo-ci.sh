#!/usr/bin/env bash
# The demo-sh CI job (T2.4), also runnable locally: serve a fresh board,
# tag the last two merged PRs of this checkout as a release range, run
# scripts/demo.sh on it unattended with fake models, and check that the
# run reached done and that `board metrics` shows every rung with only
# fake versions. Needs the board built (cargo build -p magent-cli) and the
# workers built (workers/release-notes-agent: npm ci && npm run build), and
# a checkout with history (fetch-depth: 0 in CI).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
work="$root/.magent/demo-ci"
rm -rf "$work"
mkdir -p "$work"
board=""
for candidate in target/release/board target/debug/board; do
  if [ -x "$root/$candidate" ]; then board="$root/$candidate"; break; fi
done
[ -n "$board" ] || { echo "demo-ci: no board binary" >&2; exit 1; }

# The range: from the third-newest PR merge on the first-parent line to the
# newest, so two PRs. Throwaway local tags, deleted at the end. (The
# policies take only v<digits> ranges, so they cannot carry a prefix.)
mapfile -t merges < <(git log --first-parent --merges --grep '^Merge pull request #' --format=%H -n 3 HEAD)
[ "${#merges[@]}" -eq 3 ] || { echo "demo-ci: fewer than 3 PR merges in this checkout" >&2; exit 1; }
# A real v0.0.1 or v0.0.2 is never moved or deleted: refuse instead.
for tag in v0.0.1 v0.0.2; do
  if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    echo "demo-ci: tag $tag already exists; this script tags and deletes it, so delete it first" >&2
    exit 1
  fi
done
# From here on, the tags are this run's own (any that existed were refused
# above), so the cleanup may delete them whatever fails next.
serve_pid=""
cleanup() {
  [ -n "$serve_pid" ] && kill "$serve_pid" 2>/dev/null
  git tag -d v0.0.1 v0.0.2 >/dev/null 2>&1 || true
}
trap cleanup EXIT
git tag v0.0.1 "${merges[2]}"
git tag v0.0.2 "${merges[0]}"

db="$work/board.sqlite"
"$board" serve --db "$db" --addr 127.0.0.1:7711 2>"$work/serve.log" &
serve_pid=$!
for _ in $(seq 100); do
  grep -q '^board: serving' "$work/serve.log" && break
  sleep 0.2
done
grep -q '^board: serving' "$work/serve.log" ||
  { "$board" redact <"$work/serve.log" >&2; exit 1; } # the log holds the admin token
BOARD_ADMIN_TOKEN="$(sed -n 's/^board: admin token .*: //p' "$work/serve.log")"
export BOARD_ADMIN_TOKEN MAGENT_FAKE_MODELS=1

timeout 600 "$root/scripts/demo.sh" --range v0.0.1..v0.0.2 --yes \
  --board-url http://127.0.0.1:7711 --db "$db"

metrics="$("$board" metrics --db "$db" --json)"
printf '%s' "$metrics" | node -e '
const m = JSON.parse(require("fs").readFileSync(0, "utf8"));
const rungs = { "release-notes.run": "L4", "summarise-pr": "L4", "release-notes.draft": "L2", translate: "L3", "sign-off": "L0" };
const types = new Set(m.by_type.map((r) => r.task_type));
const missing = Object.keys(rungs).filter((t) => !types.has(t));
if (missing.length) throw new Error(`no metrics for ${missing.join(", ")}`);
const agents = m.by_version.filter((r) => r.task_type !== "sign-off");
const real = agents.filter((r) => !(r.worker_version ?? "").endsWith("+fake"));
if (real.length) throw new Error(`results not versioned +fake: ${JSON.stringify(real)}`);
console.log(`demo-ci: every rung (L4, L3, L2, L0) has results; ${agents.length} agent versions, all +fake`);
'
