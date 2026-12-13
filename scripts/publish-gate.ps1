# T6.2, the publish gate, for Windows PowerShell 5.1: the same scans as
# scripts/publish-gate.sh, to pass before the repository goes public.
#
#   powershell -ExecutionPolicy Bypass -File scripts\publish-gate.ps1 [-Terms C:\path\terms.txt]
#
# 1. gitleaks over every commit of the full history (.gitleaks.toml).
# 2. No local-state file was ever committed: .magent/, *.sqlite (but the
#    store's test fixtures), *.token, .env, board.data/, a scaler's state
#    folder (board.scale/, which holds instances' tokens), the intake's state.
# 3. No workflow runs on pull_request_target.
# 4. With -Terms (one term per line, kept outside the repository): no blob of
#    any commit, commit message or author holds one of the terms,
#    case-insensitively. Employer names and internal vocabulary go there.
#
# Needs gitleaks on PATH (winget install Gitleaks.Gitleaks) and a full clone.
# Exits 1 on a finding.
param([string]$Terms = '')

# Native tools write progress to stderr; 'Stop' would turn that into an error in 5.1.
$ErrorActionPreference = 'Continue'
Set-Location (Join-Path $PSScriptRoot '..')
$failed = $false

if ((git rev-parse --is-shallow-repository) -eq 'true') {
    Write-Host 'publish-gate: shallow clone; run git fetch --unshallow first'
    exit 2
}

Write-Host '== 1. gitleaks over the full history'
gitleaks git --no-banner --redact --config .gitleaks.toml .
if ($LASTEXITCODE) { $failed = $true }

Write-Host '== 2. local-state files in any commit'
$pattern = '(^|/)\.magent/|\.sqlite(-shm|-wal)?$|\.token$|(^|/)\.env$|\.env$|(^|/)board\.data/|\.scale/|\.github-intake-(state|deliveries)\.json$'
$fixture = '^crates/magent-store/tests/fixtures/[^/]+\.sqlite$'
$forbidden = @(git log --all --format= --name-only | Sort-Object -Unique |
    Where-Object { $_ -match $pattern -and $_ -notmatch $fixture })
if ($forbidden.Count) {
    $forbidden | ForEach-Object { Write-Host "  committed: $_" }
    $failed = $true
} else {
    Write-Host '  none'
}

Write-Host '== 3. workflows on pull_request_target'
$target = @(Select-String -Path .github\workflows\*.yml -Pattern 'pull_request_target' -SimpleMatch)
if ($target.Count) {
    $target | ForEach-Object { Write-Host "  $($_.Filename):$($_.LineNumber)" }
    $failed = $true
} else {
    Write-Host '  none'
}

if ($Terms) {
    Write-Host "== 4. terms from $Terms"
    $list = @(Get-Content -LiteralPath $Terms -Encoding UTF8 | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if (-not $list.Count) {
        Write-Host "  $Terms holds no term"
        exit 2
    }
    # git grep reads the list from a file: write it without a BOM, LF endings.
    $listFile = [System.IO.Path]::GetTempFileName()
    [System.IO.File]::WriteAllText($listFile, (($list -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding $false))
    try {
        $revs = @(git rev-list --all)
        $hits = @()
        # In batches, under Windows' command-line length limit.
        for ($i = 0; $i -lt $revs.Count; $i += 50) {
            $batch = $revs[$i..([Math]::Min($i + 49, $revs.Count - 1))]
            $hits += @(git grep -I -i -l -F -f $listFile $batch 2>$null)
        }
        $hits = @($hits | ForEach-Object { $_ -replace '^[0-9a-f]+:', '' } | Sort-Object -Unique)
        $meta = @(git log --all --format='%H %an <%ae> %cn <%ce>%n%B' |
            Where-Object { $line = $_; $list | Where-Object { $line.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 } })
    } finally {
        Remove-Item -LiteralPath $listFile -ErrorAction SilentlyContinue
    }
    if ($hits.Count -or $meta.Count) {
        $hits | ForEach-Object { Write-Host "  in file: $_" }
        $meta | ForEach-Object { Write-Host "  in commit: $_" }
        $failed = $true
    } else {
        Write-Host '  none'
    }
} else {
    Write-Host '== 4. terms: skipped (no -Terms given)'
}

if ($failed) {
    Write-Host 'publish-gate: FAILED'
    exit 1
}
Write-Host 'publish-gate: passed'
