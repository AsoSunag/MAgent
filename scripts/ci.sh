#!/usr/bin/env sh
# Same checks as .github/workflows/ci.yml, for running locally.
set -eu
cd "$(dirname "$0")/.."
export INSTA_UPDATE=no

# The web UI first: the board binary embeds its build (crates/magent-server/build.rs).
(
  cd web
  npm ci
  npx tsc --noEmit
  npx eslint .
  npx vitest run
  npm run build
)

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# The TypeScript packages; their end-to-end tests use target/debug/board.
cargo build -p magent-cli
for package in workers/release-notes-agent connectors/github-intake connectors/mcp; do
  (
    cd "$package"
    npm ci
    npx tsc --noEmit
    npx eslint .
    npx vitest run
  )
done

# The web UI's browser tests, against the board just built. Needs Chromium:
# `npx playwright install chromium` once, or PLAYWRIGHT_CHANNEL=chrome.
(cd web && npx playwright test)
