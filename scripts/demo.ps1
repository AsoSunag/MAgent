# The week 3 demo (T6.2), for Windows PowerShell 5.1 and later: register the
# release-notes workers on a running board, start them (and the GitHub intake
# if asked), then follow one release-notes run to its sign-off, asking you at
# each step a person owns, and print `board metrics` at the end.
#
#   .\scripts\demo.ps1                          # wait for a labelled issue or a run created by hand
#   .\scripts\demo.ps1 -Range v0.2..v0.3        # create the run from the CLI
#   .\scripts\demo.ps1 -IntakeEnv $HOME\.magent\github-intake.env   # also start the GitHub intake
#
#   $env:MAGENT_FAKE_MODELS = '1'               # fake models: no API key, nothing billed
#   .\scripts\demo.ps1 -Range v0.2..v0.3 -Yes   # approve every review and ship, unattended
#
# Start `board serve` first, in another window, from the repository root. The
# admin token it printed is read from $env:BOARD_ADMIN_TOKEN, or asked for
# (hidden). Each run rotates the demo workers' tokens; they are kept in
# .magent\demo\, which git ignores, with one log per worker that each start
# appends to. The workers need Claude credentials: ANTHROPIC_API_KEY, or a
# signed-in Claude Code; with MAGENT_FAKE_MODELS=1 they need none and their
# results are versioned <version>+fake. -Yes is refused without fake models,
# so a run with real models always stops for a person. Ctrl-C stops everything.
#
# Every result shown is piped through `board redact` first. The script runs
# `board` and `node` through .NET's Process, not PowerShell's native pipe, so
# Windows PowerShell 5.1 neither mangles UTF-8 (its console code page) nor
# splits quoted arguments, and needs no `npm` (blocked by the execution policy).
[CmdletBinding()]
param(
    [string]$Range,
    [string]$IntakeEnv,
    [string]$Person = 'gautier',
    [string]$BoardUrl = $(if ($env:BOARD_URL) { $env:BOARD_URL } else { 'http://127.0.0.1:7700' }),
    [string]$Database = 'board.sqlite',
    [int]$PollSeconds = 30,
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
$demoDir = Join-Path $root '.magent\demo'
New-Item -ItemType Directory -Force -Path $demoDir | Out-Null
$utf8 = New-Object System.Text.UTF8Encoding $false

function Say([string]$text) { Write-Host "demo: $text" }
function Fail([string]$text) { Write-Host "demo: $text" -ForegroundColor Red; exit 1 }

$fake = @('1', 'true') -contains "$env:MAGENT_FAKE_MODELS".Trim().ToLowerInvariant()
if ($Yes -and -not $fake) {
    Fail "-Yes approves every review and ships, so it runs only with fake models: `$env:MAGENT_FAKE_MODELS = '1'"
}
if ($Yes -and -not $env:BOARD_ADMIN_TOKEN) { Fail '-Yes needs the admin token in $env:BOARD_ADMIN_TOKEN' }

# One argument string as Windows programs split it (CommandLineToArgvW):
# quotes and the backslashes before them escaped, so a feedback text with
# quotes or a path with spaces reaches the program whole.
# -Quote quotes every argument, for a line cmd.exe reads, where & | < > ^
# are literal only inside quotes.
function Join-Arguments([string[]]$list, [switch]$Quote) {
    ($list | ForEach-Object {
        $a = [string]$_
        if (-not $Quote -and $a.Length -gt 0 -and $a -notmatch '[\s"]') { $a }
        else { '"' + (($a -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"' }
    }) -join ' '
}

# Run a program to its end; returns its exit code, stdout and stderr, read
# as UTF-8 whatever the console's code page. $stdin is sent as UTF-8.
function Invoke-Native([string]$file, [string[]]$arguments, [hashtable]$vars = @{}, [string]$stdin) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $file
    $psi.Arguments = Join-Arguments $arguments
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = $utf8
    $psi.StandardErrorEncoding = $utf8
    foreach ($k in $vars.Keys) { $psi.EnvironmentVariables[$k] = $vars[$k] }
    $p = [Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync()
    $err = $p.StandardError.ReadToEndAsync()
    if ($stdin) {
        $bytes = $utf8.GetBytes($stdin)
        $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    }
    $p.StandardInput.Close()
    $p.WaitForExit()
    New-Object PSObject -Property @{ Code = $p.ExitCode; Out = $out.Result; Err = $err.Result }
}

$board = @('target\release\board.exe', 'target\debug\board.exe') |
    ForEach-Object { Join-Path $root $_ } | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $board) { Fail 'no board.exe: run `cargo build --release -p magent-cli` first' }
$workerDir = Join-Path $root 'workers\release-notes-agent'
$intakeDir = Join-Path $root 'connectors\github-intake'
if (-not (Test-Path (Join-Path $workerDir 'dist\main.js'))) {
    Fail 'the workers are not built: cd workers\release-notes-agent; npm.cmd ci; npm.cmd run build'
}
if ($IntakeEnv -and -not (Test-Path (Join-Path $intakeDir 'dist\main.js'))) {
    Fail 'the intake is not built: cd connectors\github-intake; npm.cmd ci; npm.cmd run build'
}
# A build older than its sources runs yesterday's code: a board with no
# `redact`, workers that ignore MAGENT_FAKE_MODELS and call real models.
# Only files under a src folder count: a test edited since needs no rebuild.
function Assert-Built([string]$built, [string]$sources, [string[]]$include, [string]$hint) {
    $newest = Get-ChildItem -Path $sources -Recurse -File -Include $include -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -like '*\src\*' } | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
    if ($newest -and $newest.LastWriteTimeUtc -gt (Get-Item $built).LastWriteTimeUtc) {
        Fail "$built is older than $($newest.FullName); rebuild it: $hint"
    }
}
$cargoHint = if ($board -like '*\release\*') { 'cargo build --release -p magent-cli' } else { 'cargo build -p magent-cli' }
Assert-Built $board (Join-Path $root 'crates') @('*.rs') $cargoHint
Assert-Built (Join-Path $workerDir 'dist\main.js') (Join-Path $workerDir 'src') @('*.ts') `
    'cd workers\release-notes-agent; npm.cmd ci; npm.cmd run build'
if ($IntakeEnv) {
    Assert-Built (Join-Path $intakeDir 'dist\main.js') (Join-Path $intakeDir 'src') @('*.ts') `
        'cd connectors\github-intake; npm.cmd ci; npm.cmd run build'
}
# The intake's settings: a GitHub App (GITHUB_APP_ID and its key) or a
# fine-grained token (GITHUB_TOKEN), one of the two. A relative key file is
# found next to the env file.
$intakeVars = @{}
# The write-back's log line for a finished tree.
$finalWrite = ': wrote .*\((done|cancelled)\)$'
if ($IntakeEnv) {
    if (-not (Test-Path $IntakeEnv)) { Fail "no file $IntakeEnv" }
    $intakeEnvDir = Split-Path -Parent (Resolve-Path $IntakeEnv).Path
    foreach ($line in Get-Content $IntakeEnv) {
        if ($line -match '^\s*(#|$)') { continue }
        if ($line -notmatch '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$') { continue }
        $intakeVars[$Matches[1]] = $Matches[2].Trim('"').Trim("'")
    }
    if ($intakeVars['GITHUB_TOKEN'] -and $intakeVars['GITHUB_APP_ID']) {
        Fail "$IntakeEnv sets both GITHUB_TOKEN and GITHUB_APP_ID: comment one out"
    }
    if ($intakeVars['GITHUB_APP_ID']) {
        $keyFile = $intakeVars['GITHUB_APP_PRIVATE_KEY_FILE']
        if ($keyFile) {
            if (-not [IO.Path]::IsPathRooted($keyFile)) { $keyFile = Join-Path $intakeEnvDir $keyFile }
            if (-not (Test-Path $keyFile)) { Fail "no App key file $keyFile (GITHUB_APP_PRIVATE_KEY_FILE)" }
            $intakeVars['GITHUB_APP_PRIVATE_KEY_FILE'] = $keyFile
        } elseif (-not $intakeVars['GITHUB_APP_PRIVATE_KEY']) {
            Fail "$IntakeEnv sets GITHUB_APP_ID but no GITHUB_APP_PRIVATE_KEY_FILE"
        }
        $intakeSignIn = "the GitHub App $($intakeVars['GITHUB_APP_ID'])"
    } elseif ($intakeVars['GITHUB_TOKEN']) {
        $intakeSignIn = 'a token'
    } else {
        Fail "$IntakeEnv sets neither GITHUB_APP_ID nor GITHUB_TOKEN"
    }
}
if ($Range) {
    if ($Range -notmatch '^(v[0-9.]+)\.\.(v[0-9.]+)$') { Fail "-Range must look like v0.2..v0.3, got $Range" }
    foreach ($tag in $Matches[1], $Matches[2]) {
        git rev-parse --quiet --verify "refs/tags/$tag" | Out-Null
        if ($LASTEXITCODE) { Fail "no tag $tag in this clone: git tag $tag <commit>" }
    }
}

$admin = $env:BOARD_ADMIN_TOKEN
if (-not $admin) {
    $secure = Read-Host 'Admin token (the one board serve printed; hidden)' -AsSecureString
    $admin = [Runtime.InteropServices.Marshal]::PtrToStringAuto(
        [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure))
}
if (-not $admin) { Fail 'no admin token' }

# One `board` call; returns its JSON answer parsed, or $null with -Quiet on failure.
# The token goes in BOARD_TOKEN, not --token, so it never shows in a process list.
function Board([string]$token, [string[]]$arguments, [switch]$Quiet) {
    $r = Invoke-Native $board ($arguments + @('--url', $BoardUrl, '--json')) @{ BOARD_TOKEN = $token }
    if ($r.Code) {
        if ($Quiet) { return $null }
        Fail ("board $($arguments -join ' ') failed: " + (Redact $r.Err).Trim())
    }
    $text = $r.Out.Trim()
    # PowerShell 5.1's ConvertFrom-Json writes a JSON array as one object;
    # enumerate it so a list comes back as its items, as in PowerShell 7.
    if ($text) { foreach ($item in ($text | ConvertFrom-Json)) { $item } }
}

# Text as it may be shown: masked by `board redact`, the same rules as a
# transcript (T2.1), with this run's admin token hunted by value too.
# Fails closed: text that cannot be redacted is not shown.
function Redact([string]$text) {
    if (-not $text) { return $text }
    $r = Invoke-Native $board @('redact') @{ BOARD_ADMIN_TOKEN = $admin } $text
    if ($r.Code) { Fail ('board redact failed, so nothing is shown: ' + $r.Err.Trim()) }
    $r.Out
}

Say "board $BoardUrl"
Board $admin @('worker', 'list') | Out-Null

# Register each worker, or give it a new token if it exists.
$workers = @(
    @{ id = 'release-notes-planner'; kind = 'agent'; can = 'release-notes.run'; role = 'planner' },
    @{ id = 'pr-summariser'; kind = 'agent'; can = 'summarise-pr'; role = 'summariser' },
    @{ id = 'release-notes-agent'; kind = 'agent'; can = 'release-notes.draft'; role = 'drafter' },
    @{ id = 'release-notes-translator'; kind = 'agent'; can = 'translate'; role = 'translator' },
    @{ id = $Person; kind = 'human'; can = 'sign-off' },
    @{ id = 'github'; kind = 'connector' }
)
$tokens = @{}
foreach ($w in $workers) {
    if (Board $admin @('worker', 'show', $w.id) -Quiet) {
        $reply = Board $admin @('worker', 'rotate-token', $w.id)
        $verb = 'new token for'
    } else {
        $register = @('worker', 'register', '--id', $w.id, '--kind', $w.kind, '--owner', $Person)
        if ($w.can) { $register += @('--can', $w.can) }
        $reply = Board $admin $register
        $verb = 'registered'
    }
    $tokens[$w.id] = $reply.token
    [IO.File]::WriteAllText((Join-Path $demoDir "$($w.id).token"), $reply.token, $utf8)
    Say "$verb $($w.id) ($($w.kind))"
}

# Start `node` with extra environment variables, its stdout and stderr
# appended to .magent\demo\<name>.log after a dated start or restart line,
# so a restarted script keeps the first attempt's log readable. cmd.exe does
# the appending (Start-Process can only overwrite); the node process shares
# this console, so Ctrl-C reaches it and it releases the task in hand.
$processes = @()
function Start-Node([string]$name, [string]$dir, [string[]]$arguments, [hashtable]$vars) {
    $log = Join-Path $demoDir "$name.log"
    # cmd.exe expands %NAME% even inside quotes, so such a path cannot go through it.
    if ((@($arguments) + $log) -match '%') { Fail "cannot start $name from a path containing %: $root" }
    $mark = if (Test-Path $log) { 'restart' } else { 'start' }
    [IO.File]::AppendAllText($log, "--- $mark $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') ---`r`n", $utf8)
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    $psi.Arguments = '/d /s /c "node ' + (Join-Arguments $arguments -Quote) + ' >> "' + $log + '" 2>&1"'
    $psi.WorkingDirectory = $dir
    $psi.UseShellExecute = $false
    foreach ($k in $vars.Keys) { $psi.EnvironmentVariables[$k] = $vars[$k] }
    $p = [Diagnostics.Process]::Start($psi)
    Say "started $name (pid $($p.Id)), log .magent\demo\$name.log"
    $script:processes += $p
}

try {
    foreach ($w in $workers | Where-Object { $_.role }) {
        Start-Node $w.id $workerDir @('dist/main.js', '--role', $w.role, '--repo', $root) `
            @{ BOARD_URL = $BoardUrl; BOARD_TOKEN = $tokens[$w.id] }
    }
    if ($IntakeEnv) {
        # The file alone decides how the intake signs in: a GITHUB_TOKEN set in
        # this window (for gh, say) must not clash with the file's App.
        $vars = @{}
        foreach ($k in 'GITHUB_TOKEN', 'GITHUB_APP_ID', 'GITHUB_APP_PRIVATE_KEY', 'GITHUB_APP_PRIVATE_KEY_FILE',
            'GITHUB_INSTALLATION_ID', 'GITHUB_BOT_LOGIN') { $vars[$k] = '' }
        foreach ($k in $intakeVars.Keys) { $vars[$k] = $intakeVars[$k] }
        # The connector token is this run's; the file's BOARD_TOKEN, if any, is ignored.
        $vars['BOARD_URL'] = $BoardUrl
        $vars['BOARD_TOKEN'] = $tokens['github']
        $vars['INTAKE_STATE'] = Join-Path $demoDir 'intake-state.json'
        $vars['WEBHOOK_DELIVERIES'] = Join-Path $demoDir 'intake-deliveries.json'
        Say "GitHub intake for $($vars['GITHUB_REPO']) as $intakeSignIn, settings from $IntakeEnv"
        $intakeLog = Join-Path $demoDir 'github-intake.log'
        $finalWrites = @(Select-String -Path $intakeLog -Pattern $finalWrite -ErrorAction SilentlyContinue).Count
        Start-Node 'github-intake' $intakeDir @('dist/main.js', '--poll-seconds', "$PollSeconds") $vars
    }

    $seen = @{}
    # A run still open from an earlier start of this script is picked up again.
    foreach ($t in @(Board $admin @('task', 'list', '--type', 'release-notes.run'))) {
        if ($t -and ($t.state -eq 'done' -or $t.state -eq 'cancelled')) {
            $open = @(Board $admin @('task', 'tree', $t.id)) | Where-Object { $_.state -ne 'done' -and $_.state -ne 'cancelled' }
            if (-not $open) { $seen[$t.id] = $true }
        }
    }
    if ($Range) {
        $run = Board $tokens[$Person] @('task', 'create', '--type', 'release-notes.run',
            '--title', "Release notes for $Range", '--input', "range=$Range")
        $runId = $run.task.id
        Say "created run $runId for $Range"
    } else {
        Say 'waiting for a run: label an issue task:release-notes (with range: v0.2..v0.3 in a yaml block),'
        Say "or: board task create --type release-notes.run --title ... --input range=v0.2..v0.3"
        $runId = $null
        while (-not $runId) {
            Start-Sleep -Seconds 5
            foreach ($t in @(Board $admin @('task', 'list', '--type', 'release-notes.run'))) {
                if ($t -and -not $seen[$t.id]) { $runId = $t.id; Say "run $runId : $($t.title)" }
            }
        }
    }

    $asked = @{}
    $last = ''
    while ($true) {
        $tree = @(Board $admin @('task', 'tree', $runId))
        $view = ($tree | ForEach-Object { "{0,-18} {1,-20} {2}" -f $_.state, $_.task_type, $_.title }) -join "`n"
        if ($view -ne $last) { Write-Host "`n$(Redact $view)"; $last = $view }
        $open = $tree | Where-Object { $_.state -ne 'done' -and $_.state -ne 'cancelled' }
        if ($tree.Count -gt 1 -and -not $open) { break }
        if ($tree[0].state -eq 'cancelled') { Say 'the run was cancelled'; break }

        # When to ask about a result (again): never once answered, a minute on after a skip.
        foreach ($t in $tree | Where-Object { $_.state -eq 'awaiting_approval' -and -not ($asked["$($_.id)/$($_.version)"] -gt (Get-Date)) }) {
            $asked["$($t.id)/$($t.version)"] = [DateTime]::MaxValue
            $events = @(Board $admin @('task', 'events', $t.id))
            $result = ($events | Where-Object { $_.kind.type -eq 'result_submitted' } | Select-Object -Last 1).kind.result
            $text = if ($result.markdown) { $result.markdown } elseif ($result.text) { $result.text } else { $result | ConvertTo-Json -Depth 8 }
            Write-Host (Redact "`n--- $($t.task_type): $($t.title) ---`n$text`n---")
            $answer = if ($Yes) { 'y' } else { Read-Host 'Approve this result? [Y]es, [n]o (reject with feedback), [s]kip for now' }
            if ($answer -match '^[nN]') {
                $feedback = Read-Host 'Feedback for the next attempt'
                Board $admin @('reject', $t.id, '--feedback', $feedback) | Out-Null
                Say "rejected $($t.id)"
            } elseif ($answer -match '^[sS]') {
                $asked["$($t.id)/$($t.version)"] = (Get-Date).AddMinutes(1)
                Say "skipped $($t.id); asking again in a minute"
            } else {
                Board $admin @('approve', $t.id) | Out-Null
                Say "approved $($t.id)"
            }
        }
        foreach ($t in $tree | Where-Object { $_.task_type -eq 'sign-off' -and $_.state -eq 'queued' -and -not ($asked["$($_.id)/$($_.version)"] -gt (Get-Date)) }) {
            $asked["$($t.id)/$($t.version)"] = [DateTime]::MaxValue
            $answer = if ($Yes) { 's' } else { Read-Host "`n$(Redact $t.title): [S]hip or [h]old?" }
            $decision = if ($answer -match '^[hH]') { 'hold' } else { 'ship' }
            $lease = Board $tokens[$Person] @('claim', $t.id)
            $file = Join-Path $demoDir 'sign-off.json'
            [IO.File]::WriteAllText($file, "{`"decision`":`"$decision`"}", $utf8)
            Board $tokens[$Person] @('submit', $lease.lease.id, '--result-file', $file) | Out-Null
            Say "$Person signed off: $decision (the admin token approves it next)"
        }
        Start-Sleep -Seconds 5
    }

    Write-Host ''
    Say "the run's tree is finished. Metrics from $Database :"
    # An absolute -Database is used as given; Join-Path would prefix the root to it.
    $dbPath = if ([IO.Path]::IsPathRooted($Database)) { $Database } else { Join-Path $root $Database }
    $metrics = Invoke-Native $board @('metrics', '--db', $dbPath)
    Write-Host (Redact $metrics.Out)
    if ($metrics.Code) { Fail ('board metrics failed: ' + $metrics.Err.Trim()) }
    # Unattended, the exit code says whether the run reached done.
    $unfinished = @($tree | Where-Object { $_.state -ne 'done' })
    if ($Yes -and $unfinished.Count) { Fail "$($unfinished.Count) task(s) of the run did not reach done" }
    if ($IntakeEnv -and -not $Yes) {
        Say "the intake writes the final status comment within 30 s; press Enter once it shows on the issue"
        Read-Host | Out-Null
    } elseif ($IntakeEnv) {
        # Unattended: wait for the write-back's last pass (every 30 s) before
        # stopping the intake, so the issue gets its done label and close.
        Say 'waiting for the intake to write the final status to the issue'
        $deadline = (Get-Date).AddSeconds(90)
        while ((Get-Date) -lt $deadline -and
            @(Select-String -Path $intakeLog -Pattern $finalWrite -ErrorAction SilentlyContinue).Count -le $finalWrites) {
            Start-Sleep -Seconds 3
        }
        if ((Get-Date) -ge $deadline) { Say 'the intake wrote no final status within 90 s; see .magent\demo\github-intake.log' }
        else { Say 'the intake wrote the final status' }
    }
} finally {
    # cmd.exe and the node under it go together.
    foreach ($p in $processes) {
        if (-not $p.HasExited) { Invoke-Native "$env:SystemRoot\System32\taskkill.exe" @('/T', '/F', '/PID', "$($p.Id)") | Out-Null }
    }
    Say 'stopped the workers'
}
