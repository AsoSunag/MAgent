# Same three checks as .github/workflows/ci.yml, for running locally on Windows.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$env:INSTA_UPDATE = 'no'
cargo fmt --all --check; if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo clippy --workspace --all-targets -- -D warnings; if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo test --workspace; if ($LASTEXITCODE) { exit $LASTEXITCODE }
