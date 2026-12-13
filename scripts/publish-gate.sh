#!/usr/bin/env sh
# T6.2, the publish gate: the scans to pass before the repository goes public.
#
#   scripts/publish-gate.sh [TERMS_FILE]
#
# 1. gitleaks over every commit of the full history (.gitleaks.toml).
# 2. No local-state file was ever committed: .magent/, *.sqlite (but the
#    store's test fixtures), *.token, .env, board.data/, a scaler's state
#    folder (board.scale/, which holds instances' tokens), the intake's state.
# 3. No workflow runs on pull_request_target, which hands a fork's pull
#    request the repository's secrets.
# 4. With TERMS_FILE (one term per line, kept outside the repository): no
#    blob of any commit, commit message or author holds one of the terms,
#    case-insensitively. Employer names and internal vocabulary go there.
#
# Needs gitleaks on PATH and a full clone (not --depth). Exits 1 on a finding.
set -eu
cd "$(dirname "$0")/.."
terms=${1:-}
failed=0

if [ "$(git rev-parse --is-shallow-repository)" = true ]; then
  echo "publish-gate: shallow clone; run git fetch --unshallow first" >&2
  exit 2
fi

echo "== 1. gitleaks over the full history"
if ! gitleaks git --no-banner --redact --config .gitleaks.toml .; then
  failed=1
fi

echo "== 2. local-state files in any commit"
forbidden=$(git log --all --format= --name-only | sort -u | grep -E \
  '(^|/)\.magent/|\.sqlite(-shm|-wal)?$|\.token$|(^|/)\.env$|\.env$|(^|/)board\.data/|\.scale/|\.github-intake-(state|deliveries)\.json$' \
  | grep -v -E '^crates/magent-store/tests/fixtures/[^/]+\.sqlite$' || true)
if [ -n "$forbidden" ]; then
  echo "$forbidden" | sed 's/^/  committed: /'
  failed=1
else
  echo "  none"
fi

echo "== 3. workflows on pull_request_target"
if grep -n 'pull_request_target' .github/workflows/*.yml; then
  failed=1
else
  echo "  none"
fi

if [ -n "$terms" ]; then
  echo "== 4. terms from $terms"
  # Drop blank lines and Windows line endings from the list.
  list=$(mktemp)
  trap 'rm -f "$list"' EXIT
  tr -d '\r' <"$terms" | grep -v '^[[:space:]]*$' >"$list" || true
  if [ ! -s "$list" ]; then
    echo "  $terms holds no term" >&2
    exit 2
  fi
  # Every blob of every commit, reported once per path.
  hits=$(git rev-list --all | xargs git grep -I -i -l -F -f "$list" 2>/dev/null \
    | sed 's/^[0-9a-f]*://' | sort -u || true)
  meta=$(git log --all --format='%H %an <%ae> %cn <%ce>%n%B' | grep -i -F -f "$list" || true)
  if [ -n "$hits" ] || [ -n "$meta" ]; then
    [ -n "$hits" ] && echo "$hits" | sed 's/^/  in file: /'
    [ -n "$meta" ] && echo "$meta" | sed 's/^/  in commit: /'
    failed=1
  else
    echo "  none"
  fi
else
  echo "== 4. terms: skipped (no TERMS_FILE given)"
fi

if [ "$failed" -ne 0 ]; then
  echo "publish-gate: FAILED" >&2
  exit 1
fi
echo "publish-gate: passed"
