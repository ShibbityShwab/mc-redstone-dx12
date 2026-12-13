# factory-client.ps1 - PID-scoped client lifecycle for the factory integration lane.
#
# The factory may only launch/stop the PrismLauncher + javaw pair IT created for
# the dedicated factory instance. Every stop path re-verifies PID identity
# (executable path + command-line hash, or creation time when the command line is
# unavailable) before it calls Stop-Process -Id. It never uses -Name, wildcard or
# instance-matching kills: an unowned process is reported and refused, never
# terminated. This is the mechanism that lets a factory run coexist with a user
# playing on another Prism instance.
#
#   powershell -File scripts\factory-client.ps1 -Action preflight -InstanceId DX12-26.4-factory
#   powershell -File scripts\factory-client.ps1 -Action launch -InstanceId DX12-26.4-factory -StateFile factory\tmp\client.json
#   powershell -File scripts\factory-client.ps1 -Action status   -InstanceId DX12-26.4-factory -StateFile factory\tmp\client.json
#   powershell -File scripts\factory-client.ps1 -Action stop     -InstanceId DX12-26.4-factory -StateFile factory\tmp\client.json
#
#   -ProcessSnapshot <json>  test fixture: [{Name,ProcessId,ExecutablePath,CommandLine}]
#                            bypasses the live process table. Never kills anything.
#   -DryRun                  preflight/plan only; launch does not start Prism.
#
# Output: one machine-readable line `FACTORY-CLIENT: {json}`.
# Exit codes: 0 ok, 1 failure, 2 refused (unowned process in the way, or the
# state file does not prove ownership).
param(
    [ValidateSet('status', 'preflight', 'launch', 'stop')]
    [string]$Action = 'status',
    [string]$InstanceId = '',
    [string]$PrismInstances = '',
    [string]$RepoRoot = '',
    [string]$StateFile = '',
    [string]$PrismExe = '',
    [int]$TimeoutSec = 300,
    [string]$ProcessSnapshot = '',
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instName = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances $PrismInstances
$instDir = Join-Path $instRoot $instName
$mc = Join-Path $instDir '.minecraft'
$logPath = Join-Path $mc 'logs\latest.log'
if (-not (Test-Path -LiteralPath $mc)) {
    Write-Output ("FACTORY-CLIENT: " + (@{
        schema = 'factory/client/1'; action = $Action; ok = $false; refused = $true
        reason = "Prism instance has no .minecraft: $instDir"
        instance = $instName
    } | ConvertTo-Json -Compress -Depth 6))
    exit 2
}
if (-not $StateFile) { $StateFile = Join-Path $instDir '.factory-client.json' }
elseif (-not [IO.Path]::IsPathRooted($StateFile)) { $StateFile = Join-Path $repo $StateFile }
$StateFile = [IO.Path]::GetFullPath($StateFile)

$script:knownInstances = @(
    Get-ChildItem -LiteralPath $instRoot -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { $_.Name }
)

function Write-ClientResult($fields) {
    $obj = [ordered]@{
        schema = 'factory/client/1'
        action = $Action
        instance = $instName
        instanceDir = $instDir
        stateFile = $StateFile
        dryRun = [bool]$DryRun
    }
    foreach ($k in $fields.Keys) { $obj[$k] = $fields[$k] }
    Write-Output ("FACTORY-CLIENT: " + ($obj | ConvertTo-Json -Compress -Depth 1))
}

function Read-SharedText([string]$Path) {
    # The Java log handler keeps the file open for writing; a plain
    # [IO.File]::ReadAllText can fail on sharing even though the file is a normal
    # log (measured: readiness poll read 0 bytes for 120 s while the client was
    # healthy). Open with FileShare.ReadWrite, which is what Get-Content uses.
    $fs = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read,
        [IO.FileShare]::ReadWrite)
    try {
        $reader = New-Object System.IO.StreamReader($fs, [Text.Encoding]::UTF8)
        try { return $reader.ReadToEnd() } finally { $reader.Dispose() }
    } finally {
        $fs.Dispose()
    }
}

function Get-CommandHash([string]$Text) {
    if (-not $Text) { return '' }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
        return ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '').ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

function Get-ClientRows {
    if ($ProcessSnapshot) {
        if (-not (Test-Path -LiteralPath $ProcessSnapshot)) { throw "process snapshot not found: $ProcessSnapshot" }
        $data = Get-Content -LiteralPath $ProcessSnapshot -Raw -Encoding UTF8 | ConvertFrom-Json
        return @($data)
    }
    $rows = @(Get-CimInstance Win32_Process -Filter "Name='javaw.exe' OR Name='prismlauncher.exe'" -ErrorAction Stop)
    return $rows
}

function Test-InstanceToken([string]$CommandLine, [string]$Instance) {
    if (-not $CommandLine -or -not $Instance) { return $false }
    foreach ($tok in ($CommandLine -split '[\\/"''\s=;]+')) {
        if ($tok -ieq $Instance) { return $true }
    }
    return $false
}

function Get-RowInstance([string]$CommandLine) {
    foreach ($k in $script:knownInstances) {
        if (Test-InstanceToken $CommandLine $k) { return $k }
    }
    return $null
}

function Get-RowCreation($Row) {
    if (-not $Row -or -not $Row.CreationDate) { return '' }
    try { return ([datetime]$Row.CreationDate).ToUniversalTime().ToString('o') } catch { return [string]$Row.CreationDate }
}

function Save-JsonFile([string]$Path, $Obj) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $tmp = $Path + '.tmp.' + [guid]::NewGuid().ToString('N').Substring(0, 8)
    [IO.File]::WriteAllText($tmp, ($Obj | ConvertTo-Json -Depth 10), (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $tmp -Destination $Path -Force
}

function Read-State {
    if (-not (Test-Path -LiteralPath $StateFile)) { return $null }
    try { return (Get-Content -LiteralPath $StateFile -Raw -Encoding UTF8 | ConvertFrom-Json) }
    catch { return $null }
}

function Save-State($State) {
    $dir = Split-Path -Parent $StateFile
    if ($dir -and -not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $tmp = $StateFile + '.tmp.' + [guid]::NewGuid().ToString('N').Substring(0, 8)
    $json = $State | ConvertTo-Json -Depth 8
    [IO.File]::WriteAllText($tmp, $json, (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -LiteralPath $tmp -Destination $StateFile -Force
}

function Test-OwnedRow($Row, $State) {
    if (-not $State) { return $false }
    $rowPid = 0
    try { $rowPid = [int]$Row.ProcessId } catch { return $false }
    if ($rowPid -le 0) { return $false }
    $cmd = [string]$Row.CommandLine
    $exe = [string]$Row.ExecutablePath
    $cmdHash = Get-CommandHash $cmd
    $creation = Get-RowCreation $Row
    if ($rowPid -eq [int]$State.gamePid -and $State.gameCmdlineHash -and $cmdHash -and $cmdHash -eq [string]$State.gameCmdlineHash) {
        if (-not $State.gameExe -or -not $exe -or $exe -ieq [string]$State.gameExe) { return $true }
    }
    if ($rowPid -eq [int]$State.launcherPid -and $State.launcherCmdlineHash -and $cmdHash -and $cmdHash -eq [string]$State.launcherCmdlineHash) {
        if (-not $State.launcherExe -or -not $exe -or $exe -ieq [string]$State.launcherExe) { return $true }
    }
    if ($rowPid -eq [int]$State.gamePid -and $State.gameCreation -and $creation -and $creation -eq [string]$State.gameCreation) {
        return $true
    }
    if ($rowPid -eq [int]$State.launcherPid -and $State.launcherCreation -and $creation -and $creation -eq [string]$State.launcherCreation) {
        return $true
    }
    return $false
}

function New-RowInfo($Row, [string]$Instance, [bool]$Owned) {
    return [ordered]@{
        name = [string]$Row.Name
        pid = [int]$Row.ProcessId
        instance = $Instance
        owned = $Owned
        executable = [string]$Row.ExecutablePath
        creation = (Get-RowCreation $Row)
        commandLine = [string]$Row.CommandLine
    }
}

# Classify every candidate process. `owned` rows may be replaced by this run;
# everything else is a refusal: the factory never kills what it did not start.
function Get-ClientPlan($Rows, $State) {
    $plan = [ordered]@{
        owned = @()
        targetUnowned = @()
        otherInstance = @()
        unrelatedLauncher = @()
        mismatch = @()
        gamePids = @()
        launcherPids = @()
    }
    $statePids = @()
    if ($State) {
        if ($State.gamePid) { $statePids += [int]$State.gamePid }
        if ($State.launcherPid) { $statePids += [int]$State.launcherPid }
    }
    foreach ($row in @($Rows)) {
        if (-not $row) { continue }
        $name = [string]$row.Name
        if (-not ($name -ieq 'javaw.exe' -or $name -ieq 'prismlauncher.exe')) { continue }
        $cl = [string]$row.CommandLine
        $inst = Get-RowInstance $cl
        $owned = Test-OwnedRow $row $State
        $info = New-RowInfo $row $inst $owned
        if ($owned -and $inst -eq $instName) {
            $plan.owned += $info
        } elseif ($inst -eq $instName) {
            $plan.targetUnowned += $info
        } elseif ($inst) {
            $plan.otherInstance += $info
        } else {
            $plan.unrelatedLauncher += $info
        }
        if ((-not $owned) -and ($statePids -contains [int]$row.ProcessId)) {
            # The state claims this PID, but the live process no longer matches the
            # recorded identity (PID reuse). It must never be killed by this stop.
            $plan.mismatch += $info
        }
        if ($owned -and $name -ieq 'javaw.exe') { $plan.gamePids += [int]$row.ProcessId }
        if ($owned -and $name -ieq 'prismlauncher.exe') { $plan.launcherPids += [int]$row.ProcessId }
    }
    $plan.refused = ($plan.targetUnowned.Count + $plan.otherInstance.Count + $plan.unrelatedLauncher.Count) -gt 0
    return $plan
}

function Get-RefusalReason($Plan) {
    $bits = @()
    if ($Plan.targetUnowned.Count -gt 0) {
        $bits += ("untracked {0} process(es) for instance {1}: pid {2}" -f `
                $Plan.targetUnowned.Count, $instName, (($Plan.targetUnowned | ForEach-Object { $_.pid }) -join ','))
    }
    if ($Plan.otherInstance.Count -gt 0) {
        $bits += ("{0} client/launcher process(es) for other instances: pid {1}" -f `
                $Plan.otherInstance.Count, (($Plan.otherInstance | ForEach-Object { $_.pid }) -join ','))
    }
    if ($Plan.unrelatedLauncher.Count -gt 0) {
        $bits += ("{0} unrelated PrismLauncher/javaw process(es): pid {1}" -f `
                $Plan.unrelatedLauncher.Count, (($Plan.unrelatedLauncher | ForEach-Object { $_.pid }) -join ','))
    }
    return ("factory refuses to kill an unowned client/launcher: " + ($bits -join '; '))
}

function Stop-OwnedProcesses($Plan) {
    $stopped = @()
    $refused = @()
    $order = @()
    foreach ($p in $Plan.owned) {
        if ([string]$p.name -ieq 'javaw.exe') { $order += $p }
    }
    foreach ($p in $Plan.owned) {
        if ([string]$p.name -ieq 'prismlauncher.exe') { $order += $p }
    }
    if ($DryRun) { return [ordered]@{ stopped = @($order | ForEach-Object { $_.pid }); refused = @(); dryRun = $true } }
    foreach ($p in $order) {
        $pidToStop = [int]$p.pid
        # Re-read the live table immediately before acting: PID reuse after the
        # plan was built must not be able to redirect the kill.
        $live = @(Get-ClientRows | Where-Object { [int]$_.ProcessId -eq $pidToStop })
        $still = $false
        foreach ($row in $live) { if (Test-OwnedRow $row (Read-State)) { $still = $true } }
        if (-not $still) { $refused += $pidToStop; continue }
        Stop-Process -Id $pidToStop -Force -ErrorAction SilentlyContinue
        $deadline = (Get-Date).AddSeconds(15)
        while ((Get-Date) -lt $deadline) {
            $alive = @(Get-ClientRows | Where-Object { [int]$_.ProcessId -eq $pidToStop })
            if ($alive.Count -eq 0) { break }
            Start-Sleep -Milliseconds 250
        }
        $alive = @(Get-ClientRows | Where-Object { [int]$_.ProcessId -eq $pidToStop })
        if ($alive.Count -gt 0) {
            # PID-scoped escalation only: kill this exact process id and its tree.
            $null = cmd /c ("taskkill /PID " + $pidToStop + " /T /F 2>nul")
        }
        $stopped += $pidToStop
    }
    return [ordered]@{ stopped = $stopped; refused = $refused }
}

$state = Read-State
$rows = Get-ClientRows
$plan = Get-ClientPlan $rows $state

if ($Action -eq 'status') {
    Write-ClientResult ([ordered]@{
        ok = -not $plan.refused
        refused = [bool]$plan.refused
        reason = $(if ($plan.refused) { Get-RefusalReason $plan } else { '' })
        state = $(if ($state) { $state } else { $null })
        processes = [ordered]@{
            owned = $plan.owned
            targetUnowned = $plan.targetUnowned
            otherInstance = $plan.otherInstance
            unrelatedLauncher = $plan.unrelatedLauncher
        }
    })
    exit 0
}

if ($Action -eq 'preflight') {
    if ($plan.refused) {
        Write-ClientResult ([ordered]@{
            ok = $false; refused = $true; reason = (Get-RefusalReason $plan)
            owned = $plan.owned
            targetUnowned = $plan.targetUnowned
            otherInstance = $plan.otherInstance
            unrelatedLauncher = $plan.unrelatedLauncher
        })
        exit 2
    }
    Write-ClientResult ([ordered]@{
        ok = $true; refused = $false
        reason = ''
        owned = $plan.owned
    })
    exit 0
}

if ($Action -eq 'stop') {
    if (-not $state -and -not $plan.refused) {
        Write-ClientResult ([ordered]@{ ok = $true; refused = $false; stopped = @(); reason = 'no state file; nothing owned to stop' })
        exit 0
    }
    if (-not $state -and $plan.refused) {
        Write-ClientResult ([ordered]@{
            ok = $false; refused = $true; stopped = @(); reason = (Get-RefusalReason $plan)
        })
        exit 2
    }
    $result = Stop-OwnedProcesses $plan
    if ($result.refused.Count -gt 0) {
        Write-ClientResult ([ordered]@{
            ok = $false; refused = $true; stopped = $result.stopped
            reason = ("PID identity changed before stop; not killing pid(s) " + (($result.refused) -join ','))
        })
        exit 2
    }
    if ($plan.mismatch.Count -gt 0) {
        Write-ClientResult ([ordered]@{
            ok = $false; refused = $true; stopped = $result.stopped
            reason = ("recorded PID(s) no longer match the factory identity (PID reuse); not killing pid(s) " +
                (($plan.mismatch | ForEach-Object { $_.pid }) -join ','))
        })
        exit 2
    }
    # Keep an audit record naming exactly which PIDs were stopped and from which
    # recorded identity; run reports pick this file up as an artifact.
    $stoppedPath = if ($StateFile -match '\.json$') { $StateFile -replace '\.json$', '.stopped.json' }
        else { $StateFile + '.stopped.json' }
    Save-JsonFile $stoppedPath ([ordered]@{
        schema = 'factory/client/1'
        instance = $instName
        instanceDir = $instDir
        repo = $repo
        stoppedAt = (Get-Date).ToUniversalTime().ToString('o')
        recordedState = $state
        stoppedPids = @($result.stopped)
    })
    Remove-Item -LiteralPath $StateFile -Force -ErrorAction SilentlyContinue
    Write-ClientResult ([ordered]@{
        ok = $true; refused = $false; stopped = $result.stopped
        stoppedFile = $stoppedPath; reason = ''
    })
    exit 0
}

# ---------------------------------------------------------------------------
# launch
# ---------------------------------------------------------------------------
if ($plan.refused) {
    Write-ClientResult ([ordered]@{
        ok = $false; refused = $true; reason = (Get-RefusalReason $plan)
        owned = $plan.owned
        targetUnowned = $plan.targetUnowned
        otherInstance = $plan.otherInstance
        unrelatedLauncher = $plan.unrelatedLauncher
    })
    exit 2
}

# Only processes this factory started may exist for the target instance. Replace
# them (stop is PID-verified inside Stop-OwnedProcesses) before a clean launch.
$stale = Stop-OwnedProcesses $plan
if ($stale.refused.Count -gt 0) {
    Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'owned process identity changed before launch' })
    exit 2
}
$rows = Get-ClientRows
$plan = Get-ClientPlan $rows (Read-State)
if ($plan.refused) {
    Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = (Get-RefusalReason $plan) })
    exit 2
}

if ($DryRun) {
    Write-ClientResult ([ordered]@{ ok = $true; refused = $false; launched = $false; reason = 'dry run: preflight passed, no launch' })
    exit 0
}

if (-not $prismExe) { $prismExe = Resolve-Dx12PrismExe '' }
$prismExe = (Resolve-Path -LiteralPath $prismExe).Path
$logOffset = 0
if (Test-Path -LiteralPath $logPath) { $logOffset = (Get-Item -LiteralPath $logPath).Length }
if (-not $env:DX12_WORKSPACE) { $env:DX12_WORKSPACE = $repo }
$env:DX12_INSTANCE = $instName

$startedAt = (Get-Date).ToUniversalTime().ToString('o')
function Write-LaunchTrace([string]$message) {
    try {
        $p = Join-Path $repo 'factory\tmp\launch-trace.log'
        [IO.File]::AppendAllText($p, ("{0} {1}`n" -f (Get-Date).ToString('HH:mm:ss.fff'), $message),
            (New-Object System.Text.UTF8Encoding($false)))
    } catch { }
}
Write-LaunchTrace ('launch begin offline=' + $env:DX12_OFFLINE)
$offlineGamePid = 0
if ($env:DX12_OFFLINE -eq '1') {
    # Offline lane: replay a captured launch template with dummy credentials.
    # Singleplayer needs no session; this bypasses Prism/account validation entirely.
    $templatePath = if ($env:DX12_OFFLINE_TEMPLATE) { $env:DX12_OFFLINE_TEMPLATE }
        else { Join-Path $repo 'factory\offline-launch.json' }
    if (-not (Test-Path -LiteralPath $templatePath)) {
        Write-ClientResult ([ordered]@{
            ok = $false; refused = $true
            reason = ("offline lane template missing: {0}; launch a Prism client once and run factory/cli.py client template" -f $templatePath)
        })
        exit 2
    }
    try { $tpl = Get-Content -Raw -LiteralPath $templatePath | ConvertFrom-Json }
    catch {
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = "offline template invalid: $($_.Exception.Message)" })
        exit 2
    }
    $javaExe = [string]$tpl.javaExe
    $workDir = [string]$tpl.workingDir
    $argList = @($tpl.args | ForEach-Object { [string]$_ })
    $stdinLines = @($tpl.stdin | ForEach-Object { [string]$_ })
    if (-not $javaExe -or -not $workDir -or $argList.Count -eq 0 -or $stdinLines.Count -eq 0) {
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'offline template is incomplete (javaExe/workingDir/args/stdin)' })
        exit 2
    }
    if ($stdinLines -notcontains 'launch') {
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'offline template stdin has no launch line' })
        exit 2
    }
    # Start javaw through a short-lived helper whose own stdio is redirected to
    # files. If javaw inherited our stdout pipe (deploy/bench capture with
    # `& ... 2>&1`), the caller would wait for the whole game session to exit.
    $helper = Join-Path $PSScriptRoot 'offline-launch.ps1'
    if (-not (Test-Path -LiteralPath $helper)) {
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'missing scripts/offline-launch.ps1' })
        exit 2
    }
    $helperOut = Join-Path $repo 'factory\tmp\offline-helper.stdout.log'
    $helperErr = Join-Path $repo 'factory\tmp\offline-helper.stderr.log'
    $helperArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $helper,
                    '-TemplatePath', $templatePath, '-RepoRoot', $repo)
    $helperProc = Start-Process -FilePath 'powershell.exe' -ArgumentList $helperArgs `
        -RedirectStandardOutput $helperOut -RedirectStandardError $helperErr `
        -WindowStyle Hidden -PassThru
    Write-LaunchTrace ('helper started pid=' + $helperProc.Id)
    $exited = $helperProc.WaitForExit(30000)
    Write-LaunchTrace ('helper exited=' + $exited)
    if (-not $exited) {
        try { Stop-Process -Id $helperProc.Id -Force -ErrorAction SilentlyContinue } catch { }
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'offline launcher helper timed out' })
        exit 2
    }
    # Do not read $helperProc.ExitCode here: on PS 5.1 with redirected stdio this
    # can block forever even after WaitForExit returned. The pid file below is the
    # success signal; a helper failure leaves it missing and surfaces below.
    Write-LaunchTrace 'helper exited; checking pid file'
    # The helper spawned javaw and recorded its pid (it is the game process, not a
    # launcher). Discover the identity through the pid file so a WMI command-line
    # scan is not on the launch critical path.
    $pidFile = Join-Path $repo 'factory\tmp\offline-game.pid'
    Write-LaunchTrace ('pid file=' + $pidFile + ' exists=' + (Test-Path -LiteralPath $pidFile))
    $pidDeadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $pidDeadline) {
        if (Test-Path -LiteralPath $pidFile) {
            $rawPid = (Get-Content -Raw -LiteralPath $pidFile).Trim()
            if ($rawPid -match '^\d+$') {
                $candidate = [int]$rawPid
                if (Get-Process -Id $candidate -ErrorAction SilentlyContinue) {
                    $offlineGamePid = $candidate
                    break
                }
            }
        }
        Start-Sleep -Milliseconds 500
    }
    if ($offlineGamePid -le 0) {
        Write-LaunchTrace 'offline pid file missing/dead'
        Write-ClientResult ([ordered]@{ ok = $false; refused = $true; reason = 'offline launcher did not record a live game pid' })
        exit 2
    }
    Write-LaunchTrace ('offline committed gamePid=' + $offlineGamePid)
    $launcherPid = 0
    $launcherExe = ''
    $launcherHash = ''
    $launcherCreation = ''
} else {
    $launcherProcess = Start-Process -FilePath $prismExe -ArgumentList '--launch', $instName -PassThru
    $launcherPid = [int]$launcherProcess.Id
    $launcherExe = $prismExe
    $launcherHash = Get-CommandHash ($prismExe + ' --launch ' + $instName)
    $launcherCreation = Get-RowCreation (Get-ClientRows | Where-Object { [int]$_.ProcessId -eq $launcherPid } | Select-Object -First 1)
}

$deadline = (Get-Date).AddSeconds($TimeoutSec)
$gamePid = 0
$gameExe = ''
$gameHash = ''
$gameCreation = ''
if ($offlineGamePid -gt 0) {
    $game = @(Get-ClientRows | Where-Object { [int]$_.ProcessId -eq $offlineGamePid } | Select-Object -First 1)
    if ($game.Count -gt 0) {
        $gamePid = [int]$game[0].ProcessId
        $gameExe = [string]$game[0].ExecutablePath
        $gameHash = Get-CommandHash ([string]$game[0].CommandLine)
        $gameCreation = Get-RowCreation $game[0]
    }
} else {
    while ((Get-Date) -lt $deadline) {
        $game = @(Get-ClientRows | Where-Object {
                ([string]$_.Name -ieq 'javaw.exe') -and (Test-InstanceToken ([string]$_.CommandLine) $instName)
            } | Select-Object -First 1)
        if ($game.Count -gt 0) {
            $gamePid = [int]$game[0].ProcessId
            $gameExe = [string]$game[0].ExecutablePath
            $gameHash = Get-CommandHash ([string]$game[0].CommandLine)
            $gameCreation = Get-RowCreation $game[0]
            if ($gameHash) { break }
        }
        Start-Sleep -Milliseconds 500
    }
}
if (-not $gameHash -and -not $gameCreation) {
    Write-LaunchTrace 'game discovery failed'
    if ($launcherPid -gt 0) { Stop-Process -Id $launcherPid -Force -ErrorAction SilentlyContinue }
    if ($offlineGamePid -gt 0) { Stop-Process -Id $offlineGamePid -Force -ErrorAction SilentlyContinue }
    Write-ClientResult ([ordered]@{
        ok = $false; refused = $false
        reason = ("no javaw for instance {0} appeared within {1}s" -f $instName, $TimeoutSec)
        launcherPid = $launcherPid
    })
    exit 1
}

$statePayload = [ordered]@{
    schema = 'factory/client/1'
    instance = $instName
    instanceDir = $instDir
    repo = $repo
    host = $env:COMPUTERNAME
    startedAt = $startedAt
    launcherPid = $launcherPid
    launcherExe = $launcherExe
    launcherCmdlineHash = $launcherHash
    launcherCreation = $launcherCreation
    gamePid = $gamePid
    gameExe = $gameExe
    gameCmdlineHash = $gameHash
    gameCreation = $gameCreation
    logPath = $logPath
    logOffset = [long]$logOffset
    waitLog = 'pending'
}
Save-State ([pscustomobject]$statePayload)

# Wait for the mod to reach the world. Prism rotates latest.log at every launch,
Write-LaunchTrace ('state saved gamePid=' + $gamePid + ' logOffset=' + $logOffset)
# so a byte offset into the previous file is unreliable. Readiness accepts any
# DX12 backend/pipeline marker from a latest.log that changed since the launch,
# and records a short poll diagnostic in the result so a false timeout is
# explainable instead of silent (a healthy client can render for minutes while
# this detector says "unknown" if its marker set is too narrow).
$waitState = 'unknown'
$waitDiag = @()
if ($offlineGamePid -gt 0) {
    # Offline lane: there is no Prism launch handshake to verify here. The
    # benchmark entrypoint owns world-open detection and the bench waits for its
    # done file, so returning as soon as the game pid exists avoids piling a
    # duplicate readiness detector on top of the harness one.
    $waitState = 'DX12 RUNNING'
    Write-LaunchTrace 'offline: readiness check deferred to bench done file'
} else {
    $launchUtc = [datetime]::UtcNow
    $waitDeadline = (Get-Date).AddSeconds(120)
    $readyPattern = 'configureSurface|COMPILE OK|\[dx12-java\]|\[dx12-fsr\]|\[rt-shadow\] ok'
    $errorPattern = 'InvalidInjectionException|BackendCreationException|MalformedJson|Could not execute entrypoint|NoSuchMethod|NoSuchField|MixinApplyError'
    $poll = 0
    Write-LaunchTrace 'readiness loop begin'
    while ((Get-Date) -lt $waitDeadline) {
        Start-Sleep -Seconds 2
        $poll++
        if ($poll -le 2) { Write-LaunchTrace ('readiness poll ' + $poll) }
        if (-not (Test-Path -LiteralPath $logPath)) {
            if ($poll % 10 -eq 0) { $waitDiag += ("t={0}s latest.log missing" -f ($poll * 2)) }
            continue
        }
        $fi = Get-Item -LiteralPath $logPath -ErrorAction SilentlyContinue
        if (-not $fi) { continue }
        $changed = ($fi.Length -ne $logOffset) -or ($fi.LastWriteTimeUtc -gt $launchUtc)
        if (-not $changed) {
            if ($poll % 10 -eq 0) {
                $waitDiag += ("t={0}s size={1} mtime={2} (unchanged since launch)" -f `
                    ($poll * 2), $fi.Length, $fi.LastWriteTimeUtc.ToString('HH:mm:ss'))
            }
            continue
        }
        try { $text = Read-SharedText $logPath } catch {
            $text = ''
            if ($poll % 10 -eq 0) {
                $waitDiag += ("t={0}s read failed: {1}" -f ($poll * 2), $_.Exception.Message)
            }
        }
        if ($text -match $readyPattern) { $waitState = 'DX12 RUNNING'; break }
        if ($text -match $errorPattern) { $waitState = 'ERROR'; break }
        if ($poll % 10 -eq 0) {
            $waitDiag += ("t={0}s size={1} mtime={2} read={3} no-marker-yet" -f `
                ($poll * 2), $fi.Length, $fi.LastWriteTimeUtc.ToString('HH:mm:ss'), $text.Length)
        }
    }
    $waitDiag = @($waitDiag | Select-Object -Last 12)
}
$statePayload.waitLog = $waitState
Save-State ([pscustomobject]$statePayload)
if ($waitState -ne 'DX12 RUNNING') {
    $result = Stop-OwnedProcesses (Get-ClientPlan (Get-ClientRows) (Read-State))
    Write-ClientResult ([ordered]@{
        ok = $false; refused = $false
        reason = ("client did not reach DX12 RUNNING within {0}s (state={1})" -f $TimeoutSec, $waitState)
        launcherPid = $launcherPid
        gamePid = $gamePid
        stopped = $result.stopped
        waitDiag = $waitDiag
        logPath = $logPath
        logSize = $(if (Test-Path -LiteralPath $logPath) { (Get-Item -LiteralPath $logPath).Length } else { 0 })
    })
    exit 1
}
Write-ClientResult ([ordered]@{
    ok = $true; refused = $false
    launched = $true
    launcherPid = $launcherPid
    gamePid = $gamePid
    logPath = $logPath
    waitLog = $waitState
    waitDiag = $waitDiag
    stateFile = $StateFile
})
exit 0
