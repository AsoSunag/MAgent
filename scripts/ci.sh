#!/usr/bin/env sh
# Same three checks as .github/workflows/ci.yml, for running locally.
set -eu
cd "$(dirname "$0")/.."
export INSTA_UPDATE=no
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
