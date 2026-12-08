#!/usr/bin/env sh
# Same checks as .github/workflows/ci.yml, for running locally.
set -eu
cd "$(dirname "$0")/.."
export INSTA_UPDATE=no
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# The TypeScript worker; its end-to-end tests use target/debug/board.
cargo build -p magent-cli
cd workers/release-notes-agent
npm ci
npx tsc --noEmit
npx eslint .
npx vitest run
