# MAgent

A human-in-the-loop multi-agent backbone.

The current architecture and README plan live in this design doc: [Human-in-the-loop multi-agent backbone: architecture and README plan](https://claude.ai/artifact/FyTqF4MW9bt9i5gffurdjr).

## Development

The core is a Rust workspace (`crates/`), MIT licensed. With stable Rust installed:

```sh
cargo build --workspace
cargo test --workspace
```

`scripts/ci.sh` (or `scripts/ci.ps1` on Windows) runs the same checks as `.github/workflows/ci.yml`: `cargo fmt --check`, `cargo clippy -D warnings` and `cargo test`. Event JSON is frozen in insta snapshots under `crates/magent-core/tests/snapshots`; after an intended format change, rerun the tests with `INSTA_UPDATE=always` and review the snapshot diff.
