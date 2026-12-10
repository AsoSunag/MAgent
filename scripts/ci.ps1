# Same checks as .github/workflows/ci.yml, for running locally on Windows.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$env:INSTA_UPDATE = 'no'
cargo fmt --all --check; if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo clippy --workspace --all-targets -- -D warnings; if ($LASTEXITCODE) { exit $LASTEXITCODE }
cargo test --workspace; if ($LASTEXITCODE) { exit $LASTEXITCODE }

# The TypeScript packages; their end-to-end tests use target/debug/board.exe.
cargo build -p magent-cli; if ($LASTEXITCODE) { exit $LASTEXITCODE }
$root = Get-Location
foreach ($package in 'workers/release-notes-agent', 'connectors/github-intake', 'connectors/mcp') {
    Set-Location (Join-Path $root $package)
    npm ci; if ($LASTEXITCODE) { exit $LASTEXITCODE }
    npx tsc --noEmit; if ($LASTEXITCODE) { exit $LASTEXITCODE }
    npx eslint .; if ($LASTEXITCODE) { exit $LASTEXITCODE }
    npx vitest run; if ($LASTEXITCODE) { exit $LASTEXITCODE }
}
Set-Location $root
