# The demo-ps51 CI job (T2.4), also runnable locally in Windows PowerShell
# 5.1: serve a fresh board, tag the last two merged PRs of this checkout as
# a release range, run scripts\demo.ps1 on it unattended with fake models,
# and check that the run reached done and that `board metrics` shows every
# rung with only fake versions. Needs the board built (cargo build -p
# magent-cli) and the workers built (workers\release-notes-agent: npm.cmd ci;
# npm.cmd run build), and a checkout with history (fetch-depth: 0 in CI).
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\demo-ci.ps1
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$work = Join-Path $root '.magent\demo-ci'
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
New-Item -ItemType Directory -Force -Path $work | Out-Null

function Fail([string]$text) { Write-Host "demo-ci: $text" -ForegroundColor Red; exit 1 }

$board = @('target\release\board.exe', 'target\debug\board.exe') |
    ForEach-Object { Join-Path $root $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $board) { Fail 'no board.exe' }

# The range: from the third-newest PR merge on the first-parent line to the
# newest, so two PRs. Throwaway local tags, deleted at the end. (The
# policies take only v<digits> ranges, so they cannot carry a prefix.)
$merges = @(git log --first-parent --merges --grep '^Merge pull request #' --format=%H -n 3 HEAD)
if ($merges.Count -ne 3) { Fail 'fewer than 3 PR merges in this checkout' }
# A real v0.0.1 or v0.0.2 is never moved or deleted: refuse instead.
foreach ($tag in 'v0.0.1', 'v0.0.2') {
    git rev-parse --quiet --verify "refs/tags/$tag" | Out-Null
    if (-not $LASTEXITCODE) { Fail "tag $tag already exists; this script tags and deletes it, so delete it first" }
}

$db = Join-Path $work 'board.sqlite'
$serveLog = Join-Path $work 'serve.log'
$serve = $null
try {
    git tag v0.0.1 $merges[2]
    git tag v0.0.2 $merges[0]
    $serve = Start-Process -FilePath $board -ArgumentList @('serve', '--db', "`"$db`"", '--addr', '127.0.0.1:7711') `
        -NoNewWindow -PassThru -RedirectStandardError $serveLog -RedirectStandardOutput (Join-Path $work 'serve.out')
    $started = $false
    for ($i = 0; $i -lt 100 -and -not $started; $i++) {
        Start-Sleep -Milliseconds 200
        $started = [bool](Select-String -Path $serveLog -Pattern '^board: serving' -Quiet)
    }
    if (-not $started) {
        # The log holds the admin token: drop that line.
        Get-Content $serveLog | Where-Object { $_ -notmatch 'admin token' } | Write-Host
        Fail 'board serve did not start'
    }
    $line = Select-String -Path $serveLog -Pattern '^board: admin token .*: (\S+)$' | Select-Object -First 1
    $env:BOARD_ADMIN_TOKEN = $line.Matches[0].Groups[1].Value
    $env:MAGENT_FAKE_MODELS = '1'

    $global:LASTEXITCODE = 0
    & (Join-Path $root 'scripts\demo.ps1') -Range v0.0.1..v0.0.2 -Yes -BoardUrl http://127.0.0.1:7711 -Database $db
    if ($LASTEXITCODE) { Fail "demo.ps1 exited with $LASTEXITCODE" }

    $json = (& $board metrics --db $db --json | Out-String).Trim()
    if ($LASTEXITCODE) { Fail 'board metrics failed' }
    $metrics = $json | ConvertFrom-Json
    $types = @($metrics.by_type | ForEach-Object { $_.task_type })
    $missing = @('release-notes.run', 'summarise-pr', 'release-notes.draft', 'translate', 'sign-off') |
        Where-Object { $types -notcontains $_ }
    if ($missing) { Fail "no metrics for $($missing -join ', ')" }
    $agents = @($metrics.by_version | Where-Object { $_.task_type -ne 'sign-off' })
    $real = @($agents | Where-Object { -not ("$($_.worker_version)".EndsWith('+fake')) })
    if ($real.Count) { Fail "results not versioned +fake: $($real | ConvertTo-Json -Compress)" }
    Write-Host "demo-ci: every rung (L4, L3, L2, L0) has results; $($agents.Count) agent versions, all +fake"

    # The logs are appended to, never overwritten: a start line per start.
    $log = Get-Content (Join-Path $root '.magent\demo\release-notes-agent.log') -Encoding UTF8
    if (-not ($log | Where-Object { $_ -match '^--- (re)?start \d{4}-\d{2}-\d{2} ' })) { Fail 'no start line in the drafter log' }
} finally {
    if ($serve -and -not $serve.HasExited) { Stop-Process -Id $serve.Id -Force }
    # Only tags this run made: the check above refused any that existed.
    git tag -d v0.0.1 v0.0.2 | Out-Null
}
