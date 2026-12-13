# The laptop quickstart (docs\laptop.md, week 7 day 8), unattended, as the
# demo-ps51 CI job runs it in Windows PowerShell 5.1: `board up` with
# examples\laptop\pools, three classify-task steps queued with the
# documented quoting, the pool grows from 0 to 2 with the process provider,
# the workers submit, a person approves one, and the pool goes back to 0
# once they are idle. Needs the board built (cargo build -p magent-cli) and
# the reference worker built (workers\release-notes-agent: npm.cmd ci;
# npm.cmd run build).
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\laptop-ci.ps1
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$work = Join-Path $root '.magent\laptop-ci'
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
New-Item -ItemType Directory -Force -Path $work | Out-Null

function Fail([string]$text) { Write-Host "laptop-ci: $text" -ForegroundColor Red; exit 1 }

$board = @('target\release\board.exe', 'target\debug\board.exe') |
    ForEach-Object { Join-Path $root $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $board) { Fail 'no board.exe: cargo build -p magent-cli' }
if (-not (Test-Path 'workers\release-notes-agent\dist\main.js')) { Fail 'the reference worker is not built' }

$env:BOARD_URL = 'http://127.0.0.1:7712'
Remove-Item Env:BOARD_TOKEN, Env:BOARD_TOKEN_FILE -ErrorAction SilentlyContinue
$db = Join-Path $work 'board.sqlite'
$log = Join-Path $work 'up.log'
$up = $null

# Wait for a line in the board's log, for up to $seconds.
function WaitFor([string]$pattern, [int]$seconds) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while (-not (Select-String -Path $log -Pattern $pattern -SimpleMatch -Quiet)) {
        if ($up.HasExited) { ShowLog; Fail "board up exited" }
        if ((Get-Date) -gt $deadline) { ShowLog; Fail "no '$pattern' in the board's log after $seconds s" }
        Start-Sleep -Milliseconds 500
    }
}
# The log holds the admin token: drop that line.
function ShowLog { Get-Content $log | Where-Object { $_ -notmatch 'admin token' } | Write-Host }

try {
    $up = Start-Process -FilePath $board -NoNewWindow -PassThru `
        -ArgumentList @('up', '--db', "`"$db`"", '--pools', 'examples\laptop\pools', '--addr', '127.0.0.1:7712') `
        -RedirectStandardError $log -RedirectStandardOutput (Join-Path $work 'up.out')
    WaitFor 'board: serving' 60
    $line = Select-String -Path $log -Pattern '^board: admin token .*: (\S+)$' | Select-Object -First 1
    $admin = $line.Matches[0].Groups[1].Value

    $registered = (& $board worker register --token $admin --id me --kind human --owner me | Out-String)
    if ($LASTEXITCODE) { Fail 'board worker register failed' }
    $env:BOARD_TOKEN = [regex]::Match($registered, 'mgt_[0-9a-f]+').Value
    # The quoting docs\laptop.md gives for Windows PowerShell 5.1.
    foreach ($step in "Fix the flaky login test", "Write the v1.3.0 release notes", "Rename the scaler flag") {
        & $board task create --type classify-task --input "title=$step" --input-json 'candidates=[{\"type\":\"chore\"},{\"type\":\"release-notes.draft\"}]' | Out-Null
        if ($LASTEXITCODE) { Fail "board task create failed for '$step'" }
    }
    & $board demand

    WaitFor 'scale: classifiers: 0 -> 2' 60
    $deadline = (Get-Date).AddSeconds(120)
    do {
        Start-Sleep -Seconds 1
        $waiting = @(& $board inbox | Select-String -Pattern 'awaiting_approval')
        if ((Get-Date) -gt $deadline) {
            Get-ChildItem (Join-Path $work 'board.scale\process') -Recurse -Filter log -ErrorAction SilentlyContinue |
                ForEach-Object { "=== $($_.FullName)"; Get-Content $_.FullName }
            Fail "the workers submitted $($waiting.Count) of 3"
        }
    } while ($waiting.Count -lt 3)
    $task = ("$($waiting[0])".Trim() -split '\s+')[0]
    & $board approve $task
    if ($LASTEXITCODE) { Fail 'board approve failed' }

    # idle_seconds is 30 in the example pool.
    WaitFor 'scale: classifiers: 2 -> 0' 120
    $history = (& $board pool show classifiers | Out-String)
    if ($history -notmatch 'pool_scaled\s+2 -> 0') { Fail "no pool_scaled 2 -> 0 in the pool's history" }
    $left = @(Get-ChildItem (Join-Path $work 'board.scale\process') -ErrorAction SilentlyContinue)
    if ($left.Count) { Fail "an instance's folder is left: $($left.Name -join ', ')" }
} finally {
    if ($up -and -not $up.HasExited) { Stop-Process -Id $up.Id -Force }
}
& $board replay --check --db $db
if ($LASTEXITCODE) { Fail 'board replay --check failed' }
Write-Host 'laptop-ci: passed'
