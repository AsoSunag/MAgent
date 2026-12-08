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

Task types are defined by policy files in `policies/`, one YAML file per type, named after it (`policies/release-notes.draft.yaml` holds `type: release-notes.draft`). Each says who may create and claim the type, its lease length, its autonomy level and the JSON Schemas for its inputs and results. They are checked at startup: an unknown key, a bad value or a schema that does not compile stops the server with the file name and the reason. Until the worker registry lands, `fixtures/workers.dev.yaml` seeds the dev workers; a claim needs the worker listed in the type's `claim.workers` and the type listed in the worker's `capabilities`.
