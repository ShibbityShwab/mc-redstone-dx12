# Records bench/baseline-matrix.jsonl as the per-row MEDIAN of N matrix runs.
#
# Safety (why this recorder has no process-name kills):
#   * It drives ONLY the dedicated factory instance 'DX12-26.4-factory' and refuses any
#     other -InstanceId, in particular the user's 'DX12-26.4'.
#   * It refuses to run unscoped (-PidScoped:$false): the inner bench.ps1 then deploys,
#     launches and stops through scripts\factory-client.ps1, which re-verifies the recorded
#     PID identity before it stops anything and refuses to touch an unowned
#     javaw/PrismLauncher.
#   * Before the first run it asks factory-client.ps1 -Action preflight; exit 2 (an unowned
#     client/launcher is in the way) aborts the recording instead of stopping it.
#   * Inter-run cleanup is factory-client.ps1 -Action stop with the same state file.
#     This file contains no Get-Process / Stop-Process call at all.
#
# Why: on this host individual bench rows intermittently measure 10-15% slow
# (background apps), so a single-run baseline freezes a transient and makes any
# later single-launch verification fail on a random row. The median per row is
# robust to one bad run. Only `fps` is medianised; mask/image fields are taken
# from the first run (they are stable).
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\baseline-median.ps1 `
#       [-Runs 3] [-InstanceId DX12-26.4-factory] `
#       [-ClientStateFile bench\baseline-median-client-state.json] [-PrismInstances <dir>] [-DryRun]
#
# -DryRun validates the safety contract and prints the exact commands without
# building, launching or writing anything.
param(
    [int]$Runs = 3,
    [string]$RepoRoot = '',
    [string]$InstanceId = 'DX12-26.4-factory',
    [switch]$PidScoped = $true,
    [string]$ClientStateFile = 'bench\baseline-median-client-state.json',
    [string]$PrismInstances = '',
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')
$repo = Get-Dx12RepoRoot $RepoRoot
$factoryInstance = 'DX12-26.4-factory'

# ---------------------------------------------------------------------------
# Safety contract: fail before any build/launch can happen.
# ---------------------------------------------------------------------------
if (-not $PidScoped) {
    throw ("REFUSED: baseline-median.ps1 requires the PID-scoped factory lifecycle (-PidScoped). " +
        "An unscoped run cannot prove which client it stops, so it is rejected.")
}
if (-not $InstanceId) { $InstanceId = $factoryInstance }
$InstanceId = ([string]$InstanceId).Trim()
if ($InstanceId -ne $factoryInstance) {
    throw (("REFUSED: baseline-median.ps1 records only the factory instance '{0}' (got '{1}'). " +
            "It never targets the user instance 'DX12-26.4' or an arbitrary instance.") -f `
        $factoryInstance, $InstanceId)
}
if (-not $ClientStateFile) { $ClientStateFile = 'bench\baseline-median-client-state.json' }
if (-not [IO.Path]::IsPathRooted($ClientStateFile)) { $ClientStateFile = Join-Path $repo $ClientStateFile }
if ($Runs -lt 1) { throw "-Runs must be >= 1 (got $Runs)" }

$bench = Join-Path $PSScriptRoot 'bench.ps1'
$clientScript = Join-Path $PSScriptRoot 'factory-client.ps1'
$scen = Join-Path $repo 'bench\scenarios\sun-times.json'
$out = Join-Path $repo 'bench\baseline-matrix.jsonl'
foreach ($p in @($bench, $clientScript, $scen)) {
    if (-not (Test-Path -LiteralPath $p)) { throw "missing required file: $p" }
}

$psCommon = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File')

# Run a child PowerShell script with its exit code as the signal. Windows PowerShell 5.1
# turns a native child's stderr into a terminating error when ErrorActionPreference is
# Stop (the harness python emits a harmless DeprecationWarning), so keep this
# non-terminating around the call.
function Invoke-Child([string]$script, [string[]]$arguments) {
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $child = & powershell.exe @psCommon $script @arguments 2>&1
        $rc = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $oldEap
    }
    $text = ($child | ForEach-Object { [string]$_ })
    $text | ForEach-Object { Write-Host ("  " + $_) }
    return [pscustomobject]@{ Exit = $rc; Output = ($text -join "`n") }
}

function Get-FactoryClientArgs([string]$action) {
    $a = @('-Action', $action, '-InstanceId', $InstanceId, '-RepoRoot', $repo, '-StateFile', $ClientStateFile)
    if ($PrismInstances) { $a += @('-PrismInstances', $PrismInstances) }
    return $a
}

function Get-BenchArgs([string]$tag) {
    $a = @('-Mode', 'matrix', '-Scenarios', $scen, '-Tag', $tag, '-NoReport',
        '-RepoRoot', $repo, '-InstanceId', $InstanceId, '-PidScoped',
        '-ClientStateFile', $ClientStateFile)
    if ($PrismInstances) { $a += @('-PrismInstances', $PrismInstances) }
    return $a
}

function Format-CommandLine([string]$script, [string[]]$arguments) {
    return ("powershell.exe " + ($psCommon -join ' ') + " " + $script + " " + ($arguments -join ' '))
}

# PID-scoped stop only: factory-client.ps1 re-verifies the recorded PID identity and
# refuses to kill anything it does not own. Never replaced by a name/wildcard kill.
function Stop-OwnedFactoryClient {
    if ($DryRun) { return 0 }
    Write-Host "stopping the factory client (PID-scoped stop; unowned processes are refused)"
    $r = Invoke-Child $clientScript (Get-FactoryClientArgs 'stop')
    if ($r.Exit -ne 0) {
        Write-Warning (("PID-scoped stop exited {0}; inspect 'factory-client.ps1 -Action status' " +
                "(nothing unowned was killed)") -f $r.Exit)
    }
    return $r.Exit
}

Write-Host ("=== baseline-median recorder: instance={0} pidScoped=True state={1} runs={2} ===" -f `
        $InstanceId, $ClientStateFile, $Runs)
if ($DryRun) { Write-Host "dry run: no build, no client, no baseline write" }

# Preflight once: refuse to start recording while an unowned client/launcher is live.
# The factory's own refusal contract decides what "in the way" means; we never stop it.
if (-not $DryRun) {
    Write-Host "preflight: factory-client.ps1 -Action preflight (refuses if an unowned client is live)"
    $pre = Invoke-Child $clientScript (Get-FactoryClientArgs 'preflight')
    if ($pre.Exit -eq 2) {
        throw ("REFUSED to record a baseline: an unowned PrismLauncher/javaw is running " +
            "(factory-client preflight refused). Close it or wait for the window; it was not killed.")
    }
    if ($pre.Exit -ne 0) {
        throw ("factory-client preflight failed (exit {0}); baseline not recorded" -f $pre.Exit)
    }
}

$jsonls = @()
for ($i = 1; $i -le $Runs; $i++) {
    $tag = 'baseline-med-' + $i
    Write-Host ("=== median baseline run {0}/{1} (tag {2}) ===" -f $i, $Runs, $tag)
    $benchArgs = Get-BenchArgs $tag
    if ($DryRun) {
        Write-Host ("  would run: " + (Format-CommandLine $bench $benchArgs))
        Write-Host ("  would then run: " + (Format-CommandLine $clientScript (Get-FactoryClientArgs 'stop')))
        continue
    }
    # A stale owned client from an earlier aborted run must not survive into this run.
    $null = Stop-OwnedFactoryClient
    $run = Invoke-Child $bench $benchArgs
    if ($run.Exit -ne 0) {
        # Best effort PID-scoped cleanup before giving up: only our recorded PIDs.
        $null = Stop-OwnedFactoryClient
        throw ("bench run {0}/{1} failed (exit {2}); baseline not written" -f $i, $Runs, $run.Exit)
    }
    if (Test-Path -LiteralPath $ClientStateFile) {
        Write-Warning (("factory client state file still exists after run {0}: {1} " +
                "(the PID-scoped stop did not complete; run 'factory-client.ps1 -Action status')") -f `
            $i, $ClientStateFile)
    }
    $p = Join-Path $repo ("bench\matrix-{0}.jsonl" -f $tag)
    if (-not (Test-Path -LiteralPath $p)) { throw "missing $p" }
    $jsonls += @(Get-Content -LiteralPath $p | Where-Object { $_ -match '^\s*\{' } |
            ForEach-Object { $_ | ConvertFrom-Json })
}

if ($DryRun) {
    Write-Host "dry run complete: safety contract passed, nothing was built, launched, stopped or written."
    exit 0
}

# Group by row index (scenario order is identical across runs).
$n = ($jsonls.Count / $Runs)
if ($n * $Runs -ne $jsonls.Count) { throw 'row count mismatch across runs' }
$rows = New-Object System.Collections.Generic.List[object]
for ($r = 0; $r -lt $n; $r++) {
    $sample = $jsonls[$r]                      # first run: non-fps fields
    $fps = @()
    for ($k = 0; $k -lt $Runs; $k++) { $fps += [double]$jsonls[$k * $n + $r].fps }
    $sorted = $fps | Sort-Object
    $median = if ($Runs % 2 -eq 1) { $sorted[[int]($Runs / 2)] } else { ($sorted[$Runs / 2 - 1] + $sorted[$Runs / 2]) / 2.0 }
    $sample.fps = [math]::Round($median, 6)
    $rows.Add($sample)
}

# Refuse to freeze a baseline with empty mask series. A baseline recorded while the Rust
# mask readback was returning null cannot gate mask regressions afterwards (gate G8): the
# committed 2026-12-14 baseline had to be discarded for exactly that reason. Every row
# whose effective config enables rt_shadows must carry parseable mask series for the
# stages that config enables. The series tokens are "frame=mean" pairs.
$missingMasks = New-Object System.Collections.Generic.List[string]
foreach ($row in $rows) {
    $cfg = $row.effectiveConfig
    $rt = if ($null -ne $cfg) { [string]$cfg.rt_shadows } else { '' }
    if ($rt -ne '1') { continue }
    foreach ($field in @('maskRaw', 'maskHand', 'maskResolved')) {
        if ($field -eq 'maskHand' -and $null -ne $cfg -and [string]$cfg.rt_hand_denoise -eq '0') { continue }
        if ($field -eq 'maskResolved' -and $null -ne $cfg -and [string]$cfg.rt_denoise -eq '0') { continue }
        $series = [string]$row.$field
        if ($series -notmatch '(?:^|\s)\d+=[-+0-9.eE]+(?:\s|$)') {
            $missingMasks.Add(([string]$row.id + ':' + $field)) | Out-Null
        }
    }
}
if ($missingMasks.Count -gt 0) {
    $detail = ($missingMasks | Select-Object -First 8) -join ', '
    throw ("REFUSED: baseline rows at rt_shadows=1 have no parseable mask series ($detail; " +
        "$($missingMasks.Count) missing). A baseline recorded without mask data cannot gate " +
        "mask regressions - fix dx12RtMaskStats first (renderer/docs/JNI-BRIDGE.md row 41).")
}

$lines = $rows | ForEach-Object { $_ | ConvertTo-Json -Compress -Depth 20 }
[IO.File]::WriteAllLines($out, $lines, (New-Object System.Text.UTF8Encoding($false)))
Write-Host ("baseline updated (median of {0} runs): {1}" -f $Runs, $out)
Write-Host ("rows={0} fps: {1}" -f $rows.Count, (($rows | ForEach-Object { '{0:N1}' -f $_.fps }) -join ' '))
Write-Host ("safety: instance={0} pidScoped=True clientState={1} (PID-identity-verified stop only)" -f `
        $InstanceId, $ClientStateFile)
