#!/usr/bin/env bash
# The week 3 demo (T6.2): register the release-notes workers on a running
# board, start them (and the GitHub intake if asked), then follow one
# release-notes run to its sign-off, asking you at each step a person owns,
# and print `board metrics` at the end. scripts/demo.ps1 is the same for
# Windows PowerShell.
#
#   scripts/demo.sh                              # wait for a labelled issue or a run created by hand
#   scripts/demo.sh --range v0.2..v0.3           # create the run from the CLI
#   scripts/demo.sh --intake-env ~/.magent/github-intake.env   # also start the GitHub intake
#   MAGENT_FAKE_MODELS=1 scripts/demo.sh --range v0.2..v0.3 --yes   # fake models, unattended
#
# Other options: --person ID (default gautier), --db FILE (default
# board.sqlite, for the metrics), --poll-seconds N (the intake's, default 30),
# --repo DIR (the git repository the notes are about, default this checkout;
# the Compose demo mounts the clone there), --yes (approve every review and
# ship; only with MAGENT_FAKE_MODELS=1).
#
# Start `board serve` first, in another terminal, from the repository root.
# The admin token it printed is read from BOARD_ADMIN_TOKEN, or asked for
# (hidden). Each run rotates the demo workers' tokens; they are kept in
# .magent/demo/, which git ignores, with one log per worker that each start
# appends to. The workers need Claude credentials: ANTHROPIC_API_KEY, or a
# signed-in Claude Code; with MAGENT_FAKE_MODELS=1 they need none and their
# results are versioned <version>+fake. Every result shown is piped through
# `board redact` first. Ctrl-C stops everything.
set -euo pipefail

range="" intake_env="" person="gautier" db="board.sqlite" poll_seconds=30 yes=0 repo=""
board_url="${BOARD_URL:-http://127.0.0.1:7700}"
while [ $# -gt 0 ]; do
  case "$1" in
    --range) range="$2"; shift 2 ;;
    --intake-env) intake_env="$2"; shift 2 ;;
    --person) person="$2"; shift 2 ;;
    --db) db="$2"; shift 2 ;;
    --poll-seconds) poll_seconds="$2"; shift 2 ;;
    --board-url) board_url="$2"; shift 2 ;;
    --repo) repo="$2"; shift 2 ;;
    --yes) yes=1; shift ;;
    -h|--help) sed -n '2,27p' "$0"; exit 0 ;;
    *) echo "demo: unknown option $1" >&2; exit 2 ;;
  esac
done

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
repo="${repo:-$root}"
demo_dir="$root/.magent/demo"
mkdir -p "$demo_dir"
chmod 700 "$demo_dir"

say() { echo "demo: $*" >&2; }
fail() { say "$*"; exit 1; }

case "$(printf '%s' "${MAGENT_FAKE_MODELS:-}" | tr '[:upper:]' '[:lower:]')" in
  1|true) fake=1 ;;
  *) fake=0 ;;
esac
if [ "$yes" = 1 ]; then
  [ "$fake" = 1 ] ||
    fail "--yes approves every review and ships, so it runs only with fake models: MAGENT_FAKE_MODELS=1"
  [ -n "${BOARD_ADMIN_TOKEN:-}" ] || fail "--yes needs the admin token in BOARD_ADMIN_TOKEN"
fi

board=""
for candidate in target/release/board target/debug/board; do
  if [ -x "$root/$candidate" ]; then board="$root/$candidate"; break; fi
done
[ -n "$board" ] || fail 'no board binary: run `cargo build --release -p magent-cli` first'
worker_dir="$root/workers/release-notes-agent"
intake_dir="$root/connectors/github-intake"
[ -f "$worker_dir/dist/main.js" ] ||
  fail "the workers are not built: (cd workers/release-notes-agent && npm ci && npm run build)"
# A build older than its sources runs yesterday's code: a board with no
# `redact`, workers that ignore MAGENT_FAKE_MODELS and call real models.
# Only files under a src folder count: a test edited since needs no rebuild.
# A tree with no sources (the Compose demo image ships no crates/) is skipped.
assert_built() { # built, sources dir, hint, name patterns...
  local built="$1" dir="$2" hint="$3" newer
  shift 3
  [ -d "$dir" ] || return 0
  local match=() pattern
  for pattern in "$@"; do match+=(-o -name "$pattern"); done
  newer="$(find "$dir" -type f -path '*/src/*' \( "${match[@]:1}" \) -newer "$built" -print -quit)"
  [ -z "$newer" ] || fail "$built is older than $newer; rebuild it: $hint"
}
case "$board" in
  */release/*) cargo_hint="cargo build --release -p magent-cli" ;;
  *) cargo_hint="cargo build -p magent-cli" ;;
esac
assert_built "$board" "$root/crates" "$cargo_hint" '*.rs'
assert_built "$worker_dir/dist/main.js" "$worker_dir/src" \
  "(cd workers/release-notes-agent && npm ci && npm run build)" '*.ts'
github_sign_in_vars="GITHUB_TOKEN GITHUB_APP_ID GITHUB_APP_PRIVATE_KEY GITHUB_APP_PRIVATE_KEY_FILE GITHUB_INSTALLATION_ID GITHUB_BOT_LOGIN"
if [ -n "$intake_env" ]; then
  [ -f "$intake_dir/dist/main.js" ] ||
    fail "the intake is not built: (cd connectors/github-intake && npm ci && npm run build)"
  [ -f "$intake_env" ] || fail "no file $intake_env"
  assert_built "$intake_dir/dist/main.js" "$intake_dir/src" \
    "(cd connectors/github-intake && npm ci && npm run build)" '*.ts'
  # A GitHub App (GITHUB_APP_ID and its key) or a fine-grained token
  # (GITHUB_TOKEN), one of the two. A relative key file is found next to
  # the env file. The file alone decides: a GITHUB_TOKEN exported in this
  # shell (for gh, say) must not clash with the file's App.
  intake_sign_in="$(
    # shellcheck disable=SC2086
    unset $github_sign_in_vars
    set -a
    # shellcheck disable=SC1090
    . "$intake_env"
    if [ -n "${GITHUB_TOKEN:-}" ] && [ -n "${GITHUB_APP_ID:-}" ]; then
      echo "both"
    elif [ -n "${GITHUB_APP_ID:-}" ]; then
      echo "app ${GITHUB_APP_ID} ${GITHUB_APP_PRIVATE_KEY_FILE:-}"
    elif [ -n "${GITHUB_TOKEN:-}" ]; then
      echo "token"
    fi
  )"
  case "$intake_sign_in" in
    both) fail "$intake_env sets both GITHUB_TOKEN and GITHUB_APP_ID: comment one out" ;;
    "") fail "$intake_env sets neither GITHUB_APP_ID nor GITHUB_TOKEN" ;;
    app\ *)
      read -r _ app_id key_file <<<"$intake_sign_in"
      if [ -n "$key_file" ]; then
        case "$key_file" in /*) ;; *) key_file="$(cd "$(dirname "$intake_env")" && pwd)/$key_file" ;; esac
        [ -f "$key_file" ] || fail "no App key file $key_file (GITHUB_APP_PRIVATE_KEY_FILE)"
      fi
      intake_sign_in="the GitHub App $app_id" ;;
    token) intake_sign_in="a token" ;;
  esac
fi
if [ -n "$range" ]; then
  [[ "$range" =~ ^(v[0-9.]+)\.\.(v[0-9.]+)$ ]] || fail "--range must look like v0.2..v0.3, got $range"
  for tag in "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"; do
    git -C "$repo" rev-parse --quiet --verify "refs/tags/$tag" >/dev/null ||
      fail "no tag $tag in $repo: git tag $tag <commit>"
  done
fi

admin="${BOARD_ADMIN_TOKEN:-}"
if [ -z "$admin" ]; then
  read -r -s -p "Admin token (the one board serve printed; hidden): " admin
  echo >&2
fi
[ -n "$admin" ] || fail "no admin token"

# One `board` call as TOKEN; prints its JSON answer. Fails the script unless
# the first argument is --quiet, which turns a failure into status 1. The
# token goes in BOARD_TOKEN, not --token, so it never shows in `ps`.
call() {
  local quiet=0
  if [ "$1" = "--quiet" ]; then quiet=1; shift; fi
  local token="$1"; shift
  local out err="$demo_dir/board.err"
  if ! out="$(BOARD_TOKEN="$token" "$board" "$@" --url "$board_url" --json 2>"$err")"; then
    [ "$quiet" = 1 ] && return 1
    fail "board $* failed: $(redact <"$err")"
  fi
  printf '%s' "$out"
}
# Text as it may be shown: stdin masked by `board redact`, the same rules as
# a transcript (T2.1), with this run's admin token hunted by value too.
# Fails closed: text that cannot be redacted is not shown. It runs in
# pipelines and command substitutions, where `fail` ends only the subshell:
# `set -e` and `pipefail` are what stop the script, so never add `|| true`
# to a line that calls it.
redact() {
  BOARD_ADMIN_TOKEN="$admin" "$board" redact || fail "board redact failed, so nothing is shown"
}
# Read a JSON value from stdin with a JavaScript expression on `v`.
js() { node -e "const v = JSON.parse(require('fs').readFileSync(0, 'utf8')); const r = ($1); if (r !== undefined && r !== null) process.stdout.write(typeof r === 'string' ? r : JSON.stringify(r));"; }

say "board $board_url"
call "$admin" worker list >/dev/null

# id kind can role
workers="release-notes-planner agent release-notes.run planner
pr-summariser agent summarise-pr summariser
release-notes-agent agent release-notes.draft drafter
release-notes-translator agent translate translator
$person human sign-off -
github connector - -"
token_of() { cat "$demo_dir/$1.token"; }

while read -r id kind can role; do
  if call --quiet "$admin" worker show "$id" >/dev/null; then
    reply="$(call "$admin" worker rotate-token "$id")"
    verb="new token for"
  else
    args=(worker register --id "$id" --kind "$kind" --owner "$person")
    [ "$can" != "-" ] && args+=(--can "$can")
    reply="$(call "$admin" "${args[@]}")"
    verb="registered"
  fi
  (umask 077; printf '%s' "$reply" | js 'v.token' >"$demo_dir/$id.token")
  say "$verb $id ($kind)"
done <<<"$workers"

# Each start appends to the log after a dated line, so a restarted script
# keeps the first attempt's log readable.
log_start() {
  local log="$demo_dir/$1.log" mark=start
  [ -e "$log" ] && mark=restart
  printf -- '--- %s %s ---\n' "$mark" "$(date '+%Y-%m-%d %H:%M:%S')" >>"$log"
}

pids=()
stop() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait 2>/dev/null || true
  say "stopped the workers"
}
trap stop EXIT
trap 'exit 130' INT TERM

while read -r id kind can role; do
  [ "$role" = "-" ] && continue
  log_start "$id"
  (cd "$worker_dir" && BOARD_URL="$board_url" BOARD_TOKEN="$(token_of "$id")" \
    exec node dist/main.js --role "$role" --repo "$repo") >>"$demo_dir/$id.log" 2>&1 &
  pids+=("$!")
  say "started $id (pid $!), log .magent/demo/$id.log"
done <<<"$workers"

# The write-back's log line for a finished tree.
final_write=': wrote .*\((done|cancelled)\)$'
final_writes() { { grep -E "$final_write" "$demo_dir/github-intake.log" 2>/dev/null || true; } | wc -l; }
if [ -n "$intake_env" ]; then
  final_writes_before="$(final_writes)"
  log_start github-intake
  (
    cd "$intake_dir"
    # shellcheck disable=SC2086
    unset $github_sign_in_vars
    set -a
    # shellcheck disable=SC1090
    . "$intake_env"
    set +a
    # The connector token is this run's; the file's BOARD_TOKEN, if any, is ignored.
    export BOARD_URL="$board_url" BOARD_TOKEN="$(token_of github)"
    export INTAKE_STATE="$demo_dir/intake-state.json" WEBHOOK_DELIVERIES="$demo_dir/intake-deliveries.json"
    [ -z "${key_file:-}" ] || export GITHUB_APP_PRIVATE_KEY_FILE="$key_file"
    exec node dist/main.js --poll-seconds "$poll_seconds"
  ) >>"$demo_dir/github-intake.log" 2>&1 &
  pids+=("$!")
  say "started github-intake (pid $!) as $intake_sign_in, settings from $intake_env, log .magent/demo/github-intake.log"
fi

runs() { call "$admin" task list --type release-notes.run | js 'v.map((t) => t.id).join("\n")'; }
# The runs whose whole tree is finished; any other is picked up, so a run
# still open from an earlier start of this script is followed again.
finished_runs() {
  for id in $(runs); do
    call "$admin" task tree "$id" |
      js "v.every((t) => t.state === 'done' || t.state === 'cancelled') ? '$id' : undefined"
    echo
  done
}
if [ -n "$range" ]; then
  run="$(call "$(token_of "$person")" task create --type release-notes.run \
    --title "Release notes for $range" --input "range=$range" | js 'v.task.id')"
  say "created run $run for $range"
else
  before="$(finished_runs)"
  say "waiting for a run: label an issue task:release-notes (with range: v0.2..v0.3 in a yaml block),"
  say "or: board task create --type release-notes.run --title ... --input range=v0.2..v0.3"
  run=""
  while [ -z "$run" ]; do
    sleep 5
    run="$(comm -13 <(printf '%s\n' "$before" | sort) <(runs | sort) | head -n 1)"
  done
  say "run $run"
fi

declare -A asked=()
last=""
while true; do
  tree="$(call "$admin" task tree "$run")"
  view="$(printf '%s' "$tree" | js 'v.map((t) => `${t.state.padEnd(18)} ${t.task_type.padEnd(20)} ${t.title}`).join("\n")')"
  if [ "$view" != "$last" ]; then printf '\n%s\n' "$view" | redact; last="$view"; fi
  status="$(printf '%s' "$tree" | js 'v[0].state === "cancelled" ? "cancelled" : v.length > 1 && v.every((t) => t.state === "done" || t.state === "cancelled") ? "finished" : "open"')"
  [ "$status" = "cancelled" ] && { say "the run was cancelled"; break; }
  [ "$status" = "finished" ] && break

  for key in $(printf '%s' "$tree" | js 'v.filter((t) => t.state === "awaiting_approval").map((t) => `${t.id}/${t.version}`).join(" ")'); do
    # The time to ask about it (again): never once answered, a minute on after a skip.
    [ "${asked[$key]:-0}" -gt "$(date +%s)" ] && continue
    asked[$key]=9999999999
    id="${key%/*}"
    title="$(printf '%s' "$tree" | js "v.find((t) => t.id === '$id').task_type + ': ' + v.find((t) => t.id === '$id').title")"
    text="$(call "$admin" task events "$id" | js 'v.filter((e) => e.kind.type === "result_submitted").pop().kind.result' |
      js 'v.markdown ?? v.text ?? JSON.stringify(v, null, 2)')"
    printf '\n--- %s ---\n%s\n---\n' "$title" "$text" | redact
    if [ "$yes" = 1 ]; then
      answer=y
    else
      read -r -p "Approve this result? [Y]es, [n]o (reject with feedback), [s]kip for now " answer
    fi
    case "$answer" in
      [nN]*)
        read -r -p "Feedback for the next attempt: " feedback
        call "$admin" reject "$id" --feedback "$feedback" >/dev/null
        say "rejected $id" ;;
      [sS]*)
        asked[$key]=$(( $(date +%s) + 60 ))
        say "skipped $id; asking again in a minute" ;;
      *)
        call "$admin" approve "$id" >/dev/null
        say "approved $id" ;;
    esac
  done
  for key in $(printf '%s' "$tree" | js 'v.filter((t) => t.task_type === "sign-off" && t.state === "queued").map((t) => `${t.id}/${t.version}`).join(" ")'); do
    [ "${asked[$key]:-0}" -gt "$(date +%s)" ] && continue
    asked[$key]=9999999999
    id="${key%/*}"
    if [ "$yes" = 1 ]; then
      answer=s
    else
      read -r -p "Sign off the release notes: [S]hip or [h]old? " answer
    fi
    decision=ship
    case "$answer" in [hH]*) decision=hold ;; esac
    lease="$(call "$(token_of "$person")" claim "$id" | js 'v.lease.id')"
    call "$(token_of "$person")" submit "$lease" --result "{\"decision\":\"$decision\"}" >/dev/null
    say "$person signed off: $decision (the admin token approves it next)"
  done
  sleep 5
done

echo
say "the run's tree is finished. Metrics from $db:"
"$board" metrics --db "$db" | redact
# Unattended, the exit code says whether the run reached done.
if [ "$yes" = 1 ]; then
  unfinished="$(call "$admin" task tree "$run" | js 'v.filter((t) => t.state !== "done").length')"
  [ "$unfinished" = 0 ] || fail "$unfinished task(s) of the run did not reach done"
fi
if [ -n "$intake_env" ] && [ "$yes" = 0 ]; then
  read -r -p "The intake writes the final status comment within 30 s; press Enter once it shows on the issue. "
elif [ -n "$intake_env" ]; then
  # Unattended: wait for the write-back's last pass (every 30 s) before
  # stopping the intake, so the issue gets its done label and close.
  say "waiting for the intake to write the final status to the issue"
  waited=0
  while [ "$(final_writes)" -le "$final_writes_before" ] && [ "$waited" -lt 90 ]; do
    sleep 3
    waited=$((waited + 3))
  done
  if [ "$waited" -ge 90 ]; then
    say "the intake wrote no final status within 90 s; see .magent/demo/github-intake.log"
  else
    say "the intake wrote the final status"
  fi
fi
