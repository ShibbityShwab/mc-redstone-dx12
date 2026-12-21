# nrc-deadband-ab.ps1 - serial exclusive driver for the NRC closed-gate deadband A/B.
#
# This script is DRY-RUN BY DEFAULT: without -Execute it prints the arm order, the
# environment, the exact bench.ps1 invocation and the artifact paths, then exits 0.
# It launches nothing, stops nothing, writes no instance file and creates no directory.
#
# With -Execute it does, in this fixed order A, B, C[, D]:
#   1. saves the instance config and the NRC experiment environment variables;
#   2. writes bench_phase_timeout_sec=300 into the instance redstonerender.properties
#      (a 4000-frame warm-up exceeds the default 45 s phase timeout; valid 5..300);
#   3. for each arm, clears all NRC arm env vars, sets only that arm's env, and runs
#      scripts/bench.ps1 -Mode matrix ... -NoBuild -PidScoped -GpuTiming -StableSettle;
#   4. slices the new dll-diag.log bytes and copies latest.log per arm, then writes a
#      results manifest and runs the offline analyzer;
#   5. restores the config and environment in a finally block.
#
# It does not build, deploy a custom DLL, kill unrelated clients or run in parallel.
# Requirement: own the client/GPU window (factory client lease) before -Execute.
# Use -IncludeD for the optional diagnostic ceiling; it is not a shippable candidate.
#
# Example dry run:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\nrc-deadband-ab.ps1 -DryRun
# Example real run (only inside an owned GPU window):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts\nrc-deadband-ab.ps1 -Execute -RunId ab1
param(
    [string]$RunId = 'ab',
    [switch]$Execute,
    [switch]$DryRun,
    [switch]$IncludeD,
    [string]$InstanceId = 'DX12-26.4-factory',
    [string]$PrismInstances = '',
    [string]$DllPath = '',
    [int]$TimeoutSec = 1800,
    [string]$OutDir = '',
    [string]$FlickerCsv = '',
    [string]$Python = '',
    [string]$RepoRoot = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')
$repo = Get-Dx12RepoRoot $RepoRoot
$py = Resolve-Dx12Python $Python
$analyzer = Join-Path $repo 'eval\nrc_deadband.py'
$benchPs1 = Join-Path $repo 'scripts\bench.ps1'

if (-not (Test-Path -LiteralPath $analyzer)) { throw "analyzer not found: $analyzer" }
if (-not (Test-Path -LiteralPath $benchPs1)) { throw "bench script not found: $benchPs1" }

$planArgs = @($analyzer, 'plan', '--json', '--run-id', $RunId, '--instance-id', $InstanceId,
    '--repo-root', $repo, '--timeout-sec', "$TimeoutSec")
if ($IncludeD) { $planArgs += '--include-d' }
if ($DllPath) { $planArgs += @('--dll-path', $DllPath) }
$planRaw = & $py @planArgs
if ($LASTEXITCODE -ne 0) { throw "planner failed (exit $LASTEXITCODE)" }
$plan = $planRaw | ConvertFrom-Json
$scenarioId = [string]$plan.scenario.id
$outDirFull = if ($OutDir) { if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $repo $OutDir } }
              else { Join-Path $repo ('bench\nrc-deadband\' + $RunId) }

# Resolve the instance path for display only in dry-run; -Execute refuses a missing config.
$instDir = $null
$cfgPath = $null
try {
    $instRoot = Resolve-Dx12PrismInstances $PrismInstances
    $instDir = Join-Path $instRoot $InstanceId
    $mcDir = Join-Path $instDir '.minecraft'
    $cfgPath = Join-Path $mcDir 'config\redstonerender.properties'
    $latestLog = Join-Path $mcDir 'logs\latest.log'
} catch {
    $instErr = $_.Exception.Message
}

$doExecute = [bool]$Execute -and -not [bool]$DryRun
if (-not $doExecute) {
    Write-Host ("NRC deadband A/B DRY RUN (no client/GPU launch, no file writes): runId={0}" -f $RunId)
    Write-Host ("repo          : {0}" -f $repo)
    Write-Host ("scenario      : {0} (id={1}, warmup={2} frames)" -f $plan.scenario.path, $scenarioId, $plan.warmup.recommendedFrames)
    Write-Host ("artifacts     : {0}" -f $outDirFull)
    if ($instDir) {
        Write-Host ("instance      : {0}" -f $instDir)
        Write-Host ("config edit   : set bench_phase_timeout_sec=300 in {0} for the run, restore afterwards" -f $cfgPath)
    } else {
        Write-Host ("instance      : unresolved in dry-run ({0})" -f $instErr)
    }
    Write-Host ("execution     : add -Execute (and own the GPU/client window) to run; default is this dry run")
    foreach ($arm in $plan.arms) {
        Write-Host ""
        Write-Host ("=== Arm {0} - {1} ===" -f $arm.id, $arm.title)
        Write-Host ("purpose      : {0}" -f $arm.purpose)
        foreach ($k in $arm.env.PSObject.Properties.Name) { Write-Host ("env          : {0}={1}" -f $k, $arm.env.$k) }
        foreach ($k in $arm.unset) { Write-Host ("env unset    : {0}" -f $k) }
        Write-Host ("env fixed    : DX12_NRC_PATH_BRIDGE=1; DX12_WORKSPACE={0}" -f $repo)
        $quoted = @()
        foreach ($a in $arm.benchArgList) {
            if ($a -match '[\s'']') { $quoted += ("'" + ($a -replace "'", "''") + "'") } else { $quoted += [string]$a }
        }
        Write-Host ("command      : powershell.exe -NoProfile -ExecutionPolicy Bypass -File '{0}' {1}" -f $benchPs1, ($quoted -join ' '))
        Write-Host ("jsonl        : {0}" -f $arm.artifacts.jsonl)
        Write-Host ("diag slice   : {0}" -f $arm.artifacts.diagSlice)
        Write-Host ("latest.log   : {0}" -f $arm.artifacts.latestLog)
        Write-Host ("capture      : {0}" -f $arm.artifacts.capture)
    }
    Write-Host ""
    Write-Host "No client or GPU was launched; defaults remain unset/0."
    exit 0
}

if (-not $instDir) { throw "Prism instances directory not found: $instErr" }
if (-not (Test-Path -LiteralPath $cfgPath)) { throw "instance config not found: $cfgPath" }
if (-not (Test-Path -LiteralPath $outDirFull)) { New-Item -ItemType Directory -Force -Path $outDirFull | Out-Null }

$armEnvNames = @('DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE', 'DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE',
    'DX12_NRC_FIXED_GATE', 'DX12_NRC_PATH_BRIDGE', 'DX12_WORKSPACE')
$savedEnv = @{}
foreach ($name in $armEnvNames) {
    $item = Get-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
    if ($null -ne $item) { $savedEnv[$name] = [string]$item.Value } else { $savedEnv[$name] = $null }
}
$cfgOriginalText = [IO.File]::ReadAllText($cfgPath)
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$diagPath = Join-Path $repo 'dll-diag.log'
$manifest = [ordered]@{
    schema = 'redstone.nrc-deadband.results/1'
    scenarioId = $scenarioId
    runId = $RunId
    requiredArms = @()
    arms = [ordered]@{}
    captures = [ordered]@{}
    flicker = @()
}
foreach ($arm in $plan.arms) { $manifest.requiredArms += [string]$arm.id }
$flickerFrames = @()
if ($FlickerCsv) {
    if ($FlickerCsv -notmatch '^\s*([A-D])\s*=\s*(.+)$') { throw "-FlickerCsv must be ARM=path1;path2 (e.g. C=C:\tmp\c1.png;C:\tmp\c2.png)" }
    $flickerArm = $Matches[1].ToUpperInvariant()
    $flickerFrames = @($Matches[2] -split ';' | Where-Object { $_.Trim() } | ForEach-Object { $_.Trim() })
    if ($flickerFrames.Count -lt 3) { throw "-FlickerCsv needs at least 3 frames for the temporal flicker check" }
}

try {
    # bench_phase_timeout_sec is not one of bench.ps1's -Overrides profile keys; seed it in the
    # instance properties for this run. The original file bytes are restored in finally.
    $cfgLines = [IO.File]::ReadAllLines($cfgPath)
    $found = $false
    for ($i = 0; $i -lt $cfgLines.Count; $i++) {
        if ($cfgLines[$i] -match '^\s*bench_phase_timeout_sec\s*=') {
            $cfgLines[$i] = 'bench_phase_timeout_sec=300'
            $found = $true
        }
    }
    if (-not $found) { $cfgLines += 'bench_phase_timeout_sec=300' }
    [IO.File]::WriteAllLines($cfgPath, $cfgLines, $utf8NoBom)

    $analyzerBench = @()
    $analyzerLog = @()
    $analyzerCapture = @()
    $exitCode = 0
    foreach ($arm in $plan.arms) {
        $armId = [string]$arm.id
        $armDir = Join-Path $outDirFull ('arm-' + $armId)
        if (-not (Test-Path -LiteralPath $armDir)) { New-Item -ItemType Directory -Force -Path $armDir | Out-Null }
        foreach ($name in $armEnvNames) { Remove-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue }
        $env:DX12_WORKSPACE = $repo
        $env:DX12_NRC_PATH_BRIDGE = '1'
        foreach ($k in $arm.env.PSObject.Properties.Name) {
            Set-Item -LiteralPath ("Env:" + $k) -Value ([string]$arm.env.$k)
        }
        $offset = 0L
        if (Test-Path -LiteralPath $diagPath) { $offset = (Get-Item -LiteralPath $diagPath).Length }
        Write-Host ("=== run arm {0} ({1}) offset={2} ===" -f $armId, $arm.tag, $offset)
        $benchArgs = @($benchPs1, '-RepoRoot', $repo) + @($arm.benchArgList | ForEach-Object { [string]$_ })
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File @benchArgs
        $benchCode = $LASTEXITCODE
        $slicePath = Join-Path $armDir 'dll-diag.log'
        if (Test-Path -LiteralPath $diagPath) {
            $in = [IO.File]::Open($diagPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
            try {
                if ($offset -lt $in.Length) {
                    [void]$in.Seek($offset, [IO.SeekOrigin]::Begin)
                    $out = [IO.File]::Create($slicePath)
                    try { $in.CopyTo($out) } finally { $out.Dispose() }
                } else {
                    [IO.File]::WriteAllText($slicePath, '', $utf8NoBom)
                }
            } finally { $in.Dispose() }
        }
        $latestDst = Join-Path $armDir 'latest.log'
        if (Test-Path -LiteralPath $latestLog) { Copy-Item -LiteralPath $latestLog -Destination $latestDst -Force }
        else { [IO.File]::WriteAllText($latestDst, '', $utf8NoBom) }
        $benchJsonl = [string]$arm.artifacts.jsonl
        $capturePng = [string]$arm.artifacts.capture
        if (-not (Test-Path -LiteralPath $benchJsonl)) {
            Write-Host ("REFUSED: arm {0} produced no bench JSONL at {1} (bench exit {2})" -f $armId, $benchJsonl, $benchCode)
            $exitCode = 1
            break
        }
        $manifest.arms[$armId] = [ordered]@{ bench = $benchJsonl; logs = @($slicePath, $latestDst) }
        $manifest.captures[$armId] = $capturePng
        $analyzerBench += ("{0}={1}" -f $armId, $benchJsonl)
        $analyzerLog += ("{0}={1}" -f $armId, $slicePath)
        $analyzerLog += ("{0}={1}" -f $armId, $latestDst)
        $analyzerCapture += ("{0}={1}" -f $armId, $capturePng)
        if ($benchCode -ne 0) {
            Write-Host ("arm {0}: bench exit {1}; stopped the serial sequence" -f $armId, $benchCode)
            $exitCode = 1
            break
        }
    }
    if ($exitCode -ne 0) { throw "bench arm failed; analyzer not run" }
    if ($flickerFrames.Count -gt 0) {
        $manifest.flicker = @([ordered]@{ arm = $flickerArm; frames = $flickerFrames })
    }
    $manifestPath = Join-Path $outDirFull 'results-manifest.json'
    $manifestJson = ($manifest | ConvertTo-Json -Depth 10)
    [IO.File]::WriteAllText($manifestPath, $manifestJson + "`n", $utf8NoBom)
    $reportPath = Join-Path $outDirFull 'report.json'
    $reportText = Join-Path $outDirFull 'report.txt'
    $anArgs = @($analyzer, 'analyze', '--manifest', $manifestPath, '--output', $reportPath)
    $anOutput = & $py @anArgs 2>&1
    $anCode = $LASTEXITCODE
    $anOutput | Tee-Object -FilePath $reportText
    Write-Host ("analysis exit={0}; report={1}; manifest={2}" -f $anCode, $reportPath, $manifestPath)
    $exitCode = $anCode
}
finally {
    if ($null -ne $cfgOriginalText -and (Test-Path -LiteralPath $cfgPath)) {
        try { [IO.File]::WriteAllText($cfgPath, $cfgOriginalText, $utf8NoBom) } catch { Write-Host ("WARN: could not restore instance config: " + $_.Exception.Message) }
    }
    foreach ($name in $armEnvNames) {
        Remove-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
        if ($null -ne $savedEnv[$name]) { Set-Item -LiteralPath ("Env:" + $name) -Value ([string]$savedEnv[$name]) }
    }
}
exit $exitCode
