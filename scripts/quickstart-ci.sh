#!/usr/bin/env bash
# The quickstart CI job (week 4, T4.4), also runnable locally: the
# Quickstart from docs/quickstart.md, unattended and timed. It tags the last
# two merged PRs of this checkout as a throwaway range (as demo-ci.sh does),
# starts the board with `docker compose up -d --wait`, runs the demo service
# with fake models and --yes, and fails if the run does not reach done or
# the whole takes longer than QUICKSTART_SECONDS (default 300). The images
# must be there already: pulled from GHCR, or built with
# `docker compose --profile demo build` (CI builds them before the clock).
# Ends with `docker compose down -v`, which deletes the board's data.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
limit="${QUICKSTART_SECONDS:-300}"

mapfile -t merges < <(git log --first-parent --merges --grep '^Merge pull request #' --format=%H -n 3 HEAD)
[ "${#merges[@]}" -eq 3 ] || { echo "quickstart-ci: fewer than 3 PR merges in this checkout" >&2; exit 1; }
for tag in v0.0.1 v0.0.2; do
  if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    echo "quickstart-ci: tag $tag already exists; this script tags and deletes it, so delete it first" >&2
    exit 1
  fi
done
cleanup() {
  docker compose --profile demo down -v >/dev/null 2>&1 || true
  git tag -d v0.0.1 v0.0.2 >/dev/null 2>&1 || true
}
trap cleanup EXIT
git tag v0.0.1 "${merges[2]}"
git tag v0.0.2 "${merges[0]}"

# A fresh board: no database or token left from an earlier run.
docker compose --profile demo down -v >/dev/null 2>&1 || true

start=$(date +%s)
# The demo service reads ANTHROPIC_API_KEY from .env only; CI has none, and
# MAGENT_FAKE_MODELS=1 makes sure a local .env cannot start a paid run.
timeout "$limit" bash -c '
  docker compose up -d --wait --pull never
  docker compose run --rm -T -e MAGENT_FAKE_MODELS=1 demo --range v0.0.1..v0.0.2 --yes
' || {
  status=$?
  [ "$status" = 124 ] && echo "quickstart-ci: the Quickstart took longer than ${limit} s" >&2
  docker compose logs board 2>&1 | tail -n 50 >&2 || true
  exit "$status"
}
elapsed=$(( $(date +%s) - start ))
echo "quickstart-ci: the Quickstart reached done in ${elapsed} s (limit ${limit} s)"
