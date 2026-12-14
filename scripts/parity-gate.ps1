# parity-gate.ps1 - sequential C++/Rust parity gate for Redstone Render.
#
# Deploys and runs the frozen C++ oracle and the Rust renderer
# (renderer\out\dx12_mc.dll) through scripts\bench.ps1 in the factory
# PID-scoped lane, then compares the present-surface captures with
# renderer\tools\parity_compare.py and writes the evidence (JSONL rows, captures,
# parity JSON, manifest) under factory\evidence\parity\<runId>\.
#
# W7 deleted the frozen C++ tree from the working copy: there is no default oracle
# DLL path any more. Build `native\out\dx12_mc.dll` from tag
# `cpp-reference-2026-12-13` (its own worktree) and pass `-CppDll`; without it the
# prerequisite check below fails before anything is deployed.
#
# Cases (thresholds mirror renderer\docs\PARITY.md and the 2026-12-14 evidence):
#   core-static   parity-static.json, Redstone effects off        wall PSNR >= 50 dB, MAE <= 0.002
#   allon-static  parity-static.json, FSR4/RR/NRC/RT on           wall PSNR >= 50 dB, MAE <= 0.002
#   hdrfg-static  parity-static.json, all-on + HDR10 + FG         wall PSNR >= 49 dB, MAE <= 0.002
#   allon-dynamic parity-dynamic-long.json, all-on                informational (animated sky/water)
#
# Settle: every bench launch passes -StableSettle (opt-in; bench's own default
# stays legacy). A case is only reported PASS when BOTH builds record
# settle.mode=stable, settle.settled=true and settle.timedOut=false, and the
# manifest records settle.settled / settle.timedOut / scene.captureDelta per
# build. A settle timeout (or a missing settle proof) makes the run PARTIAL and
# no parity is claimed, even when the PSNR/MAE numbers happen to pass.
#
# Safety model (the reasons for every refusal are deliberate):
#   * a client lease is acquired through `python factory/cli.py lease acquire
#     --kind client` and held by a heartbeat (renew every -LeaseRenewSec s), so a
#     long run cannot silently lose the lease to another agent;
#   * a user hold, an unowned client/launcher, or a non-stale foreign client
#     lease refuses before anything is touched;
#   * only the dedicated factory instance is accepted (never the user's
#     DX12-26.4); launch/stop go through scripts\factory-client.ps1, which stops
#     only state-recorded PIDs after re-verifying their identity;
#   * the config and options files are snapshotted byte-for-byte before the first
#     launch and restored in a finally block, even when a case fails;
#   * the client is stopped before the config is restored and the lease released.
#
# This script never builds and never edits tracked files. It requires the two
# DLLs and the Java jar to be built already (deploy runs with -SkipBuild).
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1 -DryRun
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1 -Cases static,allon,hdrfg
#
# Exit codes follow the factory convention: 0 pass, 1 parity gate failure,
# 2 refused/invalid precondition, 4 partial (a bench run failed, a capture was
# invalid, or stable settle did not prove a quiescent scene; the gate could not
# be evaluated), 5 internal/cleanup failure.
param(
    [string]$RepoRoot = '',
    # Empty = the factory instance reported by `factory/cli.py client status`.
    # A non-empty value must equal that instance; the user's instance is refused.
    [string]$InstanceId = '',
    [string]$PrismInstances = '',
    [string]$CppDll = '',
    [string]$RustDll = '',
    # Comma/semicolon separated subset of: static, allon, hdrfg, dynamic.
    # -File binds a comma list as one string, so this parameter is parsed here.
    [string]$Cases = 'static,allon,hdrfg,dynamic',
    [double]$MinWallPsnrStatic = 50.0,
    [double]$MinWallPsnrAllOn = 50.0,
    [double]$MinWallPsnrHdrFg = 49.0,
    [double]$MaxWallMae = 0.002,
    # Empty = factory\evidence\parity\<runId>. Relative paths resolve from the repo.
    [string]$OutDir = '',
    # Python with numpy + Pillow for parity_compare.py; empty = auto-probe.
    [string]$Python = '',
    [int]$LeaseTtlSec = 7200,
    [ValidateRange(5, 25)]
    [int]$LeaseRenewSec = 15,
    [int]$TimeoutSec = 900,
    [int]$MaxFps = 120,
    [int]$WinWidth = 1280,
    [int]$WinHeight = 720,
    # Plan/validate only: no lease, no launch, no config writes. Bench is invoked
    # with -DryRun for every planned case so its parameter/override parsing is
    # proven without touching the client.
    [switch]$DryRun,
    [switch]$SkipBenchDryRun,
    [switch]$Force
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$script:EXIT_PASS = 0
$script:EXIT_GATE_FAIL = 1
$script:EXIT_REFUSED = 2
$script:EXIT_PARTIAL = 4
$script:EXIT_INTERNAL = 5
$script:RefusalPrefix = 'PARITY-REFUSED: '
$script:PartialPrefix = 'PARITY-PARTIAL: '

$script:Verdict = 'error'
$script:ExitCode = $script:EXIT_INTERNAL
$script:RefusalReason = ''
$script:InternalError = ''
$script:FailedMetrics = @()
$script:SettleInvalid = @()
$script:CaseResults = @()
$script:ConfigEntries = @()
$script:ConfigSnapshotTaken = $false
$script:ConfigRestore = @()
$script:ClientPhaseStarted = $false
$script:ClientStop = $null
$script:LeaseLost = $false
$script:LeaseId = ''
$script:LeaseOwner = ''
$script:LeaseRelease = $null
$script:HeartbeatJob = $null
$script:EvidenceDir = ''
$script:EvidenceReady = $false
$script:StartedAt = (Get-Date).ToUniversalTime()

# ---------------------------------------------------------------------------
# small helpers
# ---------------------------------------------------------------------------
function Write-ParityLog([string]$Message) {
    Write-Host $Message
}

function Format-Invariant([string]$Format, [object[]]$Values) {
    return [string]::Format([System.Globalization.CultureInfo]::InvariantCulture, $Format, $Values)
}

function Get-List($Value) {
    # PowerShell 5.1 renders an empty nested array as "" in some JSON paths, so
    # every "array" coming out of ConvertFrom-Json is normalised through here.
    $items = @()
    if ($null -eq $Value) { return $items }
    foreach ($v in @($Value)) {
        if ($null -eq $v) { continue }
        if ($v -is [string] -and [string]::IsNullOrWhiteSpace($v)) { continue }
        $items += $v
    }
    return $items
}

function Read-TextFile([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return '' }
    try {
        $text = Get-Content -LiteralPath $Path -Raw -ErrorAction Stop
        if ($null -eq $text) { return '' }
        return [string]$text
    } catch {
        return ''
    }
}

function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    [IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding($false)))
}

function Get-FileSha([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return $null }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-FileInfo([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return $null }
    $f = Get-Item -LiteralPath $Path
    return [pscustomobject]@{
        path = $f.FullName
        bytes = [long]$f.Length
        lastWriteUtc = $f.LastWriteTimeUtc.ToString('o')
        sha256 = (Get-FileSha $f.FullName)
    }
}

function Format-Arg([string]$Value) {
    if ($Value -match '^[A-Za-z0-9_./:\\+-]+$') { return $Value }
    return "'" + ($Value -replace "'", "''") + "'"
}

function Format-CommandLine([string]$FilePath, [string[]]$Arguments) {
    $parts = @((Format-Arg $FilePath))
    foreach ($a in $Arguments) { $parts += (Format-Arg $a) }
    return ($parts -join ' ')
}

# Runs a PowerShell script with -File and captures stdout/stderr in files.
# Native stderr with ErrorActionPreference=Stop is a known PS 5.1 terminating
# error; the child's exit code is the signal, not the stderr text.
function Invoke-PsFile([string]$ScriptPath, [string[]]$ScriptArgs, [string]$StdoutPath, [string]$StderrPath) {
    $outDir = Split-Path -Parent $StdoutPath
    if ($outDir -and -not (Test-Path -LiteralPath $outDir)) {
        New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    }
    $rc = -1
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $ScriptPath @ScriptArgs 1> $StdoutPath 2> $StderrPath
        if ($null -ne $LASTEXITCODE) { $rc = [int]$LASTEXITCODE }
    } finally {
        $ErrorActionPreference = $old
    }
    return [pscustomobject]@{
        Exit = $rc
        Stdout = (Read-TextFile $StdoutPath)
        Stderr = (Read-TextFile $StderrPath)
        StdoutPath = $StdoutPath
        StderrPath = $StderrPath
    }
}

# One `factory/cli.py ... --json` call. Never uses a shell; the CLI does the work.
function Invoke-FactoryJson([string]$Label, [string[]]$FactoryArgs) {
    $out = Join-Path $script:TmpDir ("factory-$Label.out.json")
    $err = Join-Path $script:TmpDir ("factory-$Label.err.log")
    $argv = @('--repo', $script:Repo) + $FactoryArgs + @('--json')
    $rc = -1
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $script:PyExe (Join-Path $script:Repo 'factory\cli.py') @argv 1> $out 2> $err
        if ($null -ne $LASTEXITCODE) { $rc = [int]$LASTEXITCODE }
    } finally {
        $ErrorActionPreference = $old
    }
    $text = Read-TextFile $out
    $obj = $null
    if (-not [string]::IsNullOrWhiteSpace($text)) {
        try { $obj = $text | ConvertFrom-Json -ErrorAction Stop } catch { $obj = $null }
    }
    return [pscustomobject]@{
        Exit = $rc
        Json = $obj
        Text = $text
        ErrorText = (Read-TextFile $err)
    }
}

function Get-FactoryError([object]$Result, [string]$Fallback) {
    if ($Result -and $Result.Json -and $Result.Json.error) { return [string]$Result.Json.error }
    if ($Result -and -not [string]::IsNullOrWhiteSpace($Result.ErrorText)) {
        return ($Result.ErrorText.Trim() -split "`r?`n" | Select-Object -First 1)
    }
    if ($Result -and -not [string]::IsNullOrWhiteSpace($Result.Text)) {
        return ($Result.Text.Trim() -split "`r?`n" | Select-Object -First 1)
    }
    return $Fallback
}

function Get-ReadOnlyCases {
    return @('static', 'allon', 'hdrfg', 'dynamic')
}

# Git provenance is best-effort; a checkout without git still gets a report.
function Get-GitSummary([string]$Repo) {
    if (-not (Get-Command git.exe -ErrorAction SilentlyContinue)) { return 'git unavailable' }
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $branch = (git -C $Repo rev-parse --abbrev-ref HEAD 2> $null)
        $head = (git -C $Repo rev-parse --short HEAD 2> $null)
        $dirty = @(git -C $Repo status --porcelain 2> $null)
        return ((@($branch) -join '') + '@' + (@($head) -join '') + ' (dirty=' + $dirty.Count + ')')
    } finally {
        $ErrorActionPreference = $old
    }
}
function Get-GitProvenance([string]$Repo) {
    $prov = [ordered]@{ branch = $null; head = $null; dirty = $null }
    if (-not (Get-Command git.exe -ErrorAction SilentlyContinue)) { return $prov }
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $b = @(git -C $Repo rev-parse --abbrev-ref HEAD 2> $null)
        $h = @(git -C $Repo rev-parse --short HEAD 2> $null)
        $d = @(git -C $Repo status --porcelain 2> $null)
        if ($b.Count -gt 0) { $prov.branch = ([string]$b[-1]).Trim() }
        if ($h.Count -gt 0) { $prov.head = ([string]$h[-1]).Trim() }
        $prov.dirty = $d.Count
    } finally {
        $ErrorActionPreference = $old
    }
    return $prov
}

# ---------------------------------------------------------------------------
# Resolve the plan (paths, payload, python, cases). Refuses before any mutation.
# ---------------------------------------------------------------------------
$script:Repo = Get-Dx12RepoRoot $RepoRoot
$script:BenchDir = Join-Path $script:Repo 'bench'
$script:ScenarioDir = Join-Path $script:BenchDir 'scenarios'
$script:CompareScript = Join-Path (Join-Path $script:Repo 'renderer\tools') 'parity_compare.py'
$script:RunId = 'parity-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + ([guid]::NewGuid().ToString('N').Substring(0, 4))
$script:TmpDir = Join-Path $env:TEMP ('parity-gate-' + $script:RunId)
New-Item -ItemType Directory -Force -Path $script:TmpDir | Out-Null

# Best-effort default for a machine that still has a C++ oracle build beside the repo;
# after W7 the tree is only at tag cpp-reference-2026-12-13, so -CppDll is the normal path.
$script:CppDll = if ($CppDll) { $CppDll } else { Join-Path $script:Repo 'native\out\dx12_mc.dll' }
$script:RustDll = if ($RustDll) { $RustDll } else { Join-Path $script:Repo 'renderer\out\dx12_mc.dll' }
if (-not [IO.Path]::IsPathRooted($script:CppDll)) { $script:CppDll = Join-Path $script:Repo $script:CppDll }
if (-not [IO.Path]::IsPathRooted($script:RustDll)) { $script:RustDll = Join-Path $script:Repo $script:RustDll }

$script:InstRoot = Resolve-Dx12PrismInstances $PrismInstances

# Python for parity_compare.py must import numpy and Pillow. The system python on
# this host does not; the DSH bundled runtime does, and DX12_PYTHON / Resolve-Dx12Python
# remain the machine-level escape hatches. Probe instead of assuming.
function Resolve-ParityPython([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_PYTHON) { $candidates += $env:DX12_PYTHON }
    $candidates += (Join-Path $env:USERPROFILE '.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe')
    $candidates += (Resolve-Dx12Python '')
    $seen = @{}
    foreach ($c in $candidates) {
        if (-not $c) { continue }
        $key = $c.ToLowerInvariant()
        if ($seen.ContainsKey($key)) { continue }
        $seen[$key] = $true
        if (-not (Test-Path -LiteralPath $c)) { continue }
        $old = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            & $c -c 'import numpy, PIL' 1> $null 2> $null
            $rc = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $old
        }
        if ($rc -eq 0) { return (Resolve-Path -LiteralPath $c).Path }
    }
    return $null
}

$script:PyExe = Resolve-ParityPython $Python

# Case table. Overrides are the exact strings recorded in renderer\docs\PARITY.md
# for the 2026-12-14 evidence (render_scale=100 is FSR4 Native AA at 1:1).
$caseDefs = @()
$caseDefs += [pscustomobject]@{
    CaseId = 'core-static'
    Switch = 'static'
    ScenarioFile = 'parity-static.json'
    ScenarioPath = (Join-Path $script:ScenarioDir 'parity-static.json')
    ScenarioId = 'parity-wall-09000'
    Kind = 'static'
    Gate = $true
    MinWallPsnr = $MinWallPsnrStatic
    MaxWallMae = $MaxWallMae
    Description = 'wall pose, Redstone effects off (strict renderer gate)'
    Overrides = 'amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0'
    ExpectedConfig = [ordered]@{
        amd_fg = '0'; hdr = '0'; render_scale = '100'; hud_native = '0'
        rt_shadows = '0'; rt_denoise = '0'; rt_hand_denoise = '0'; rt_nrc = '0'
        rt_sun_cone_live = '0'; dx12_bench = '0'
    }
}
$caseDefs += [pscustomobject]@{
    CaseId = 'allon-static'
    Switch = 'allon'
    ScenarioFile = 'parity-static.json'
    ScenarioPath = (Join-Path $script:ScenarioDir 'parity-static.json')
    ScenarioId = 'parity-wall-09000'
    Kind = 'static'
    Gate = $true
    MinWallPsnr = $MinWallPsnrAllOn
    MaxWallMae = $MaxWallMae
    Description = 'wall pose, FSR4/RR/NRC/RT on (full Redstone stack)'
    Overrides = 'amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1'
    ExpectedConfig = [ordered]@{
        amd_fg = '0'; hdr = '0'; render_scale = '100'; hud_native = '0'
        rt_shadows = '1'; rt_denoise = '1'; rt_hand_denoise = '1'; rt_nrc = '1'
        rt_sun_cone_live = '0'; dx12_bench = '0'
    }
}
$caseDefs += [pscustomobject]@{
    CaseId = 'hdrfg-static'
    Switch = 'hdrfg'
    ScenarioFile = 'parity-static.json'
    ScenarioPath = (Join-Path $script:ScenarioDir 'parity-static.json')
    ScenarioId = 'parity-wall-09000'
    Kind = 'static'
    Gate = $true
    MinWallPsnr = $MinWallPsnrHdrFg
    MaxWallMae = $MaxWallMae
    Description = 'wall pose, all-on + HDR10 (hdr=2) + Frame Generation'
    Overrides = 'amd_fg=1;hdr=2;render_scale=100;hud_native=1;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1'
    ExpectedConfig = [ordered]@{
        amd_fg = '1'; hdr = '2'; render_scale = '100'; hud_native = '1'
        rt_shadows = '1'; rt_denoise = '1'; rt_hand_denoise = '1'; rt_nrc = '1'
        rt_sun_cone_live = '0'; dx12_bench = '0'
    }
}
$caseDefs += [pscustomobject]@{
    CaseId = 'allon-dynamic'
    Switch = 'dynamic'
    ScenarioFile = 'parity-dynamic-long.json'
    ScenarioPath = (Join-Path $script:ScenarioDir 'parity-dynamic-long.json')
    ScenarioId = 'parity-long-09000'
    Kind = 'dynamic'
    Gate = $false
    MinWallPsnr = 0.0
    MaxWallMae = 0.0
    Description = 'normal view, all-on, 2,400-frame warmup (informational)'
    Overrides = 'amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_denoise=1;rt_hand_denoise=1;rt_nrc=1'
    ExpectedConfig = [ordered]@{
        amd_fg = '0'; hdr = '0'; render_scale = '100'; hud_native = '0'
        rt_shadows = '1'; rt_denoise = '1'; rt_hand_denoise = '1'; rt_nrc = '1'
        rt_sun_cone_live = '0'; dx12_bench = '0'
    }
}

$selectedSwitches = @()
foreach ($tok in ($Cases -split '[,;+]')) {
    $t = $tok.Trim().ToLowerInvariant()
    if (-not $t) { continue }
    if ((Get-ReadOnlyCases) -notcontains $t) {
        Write-ParityLog ("REFUSED: unknown -Cases value '" + $tok + "' (allowed: " + ((Get-ReadOnlyCases) -join ', ') + ')')
        exit $script:EXIT_REFUSED
    }
    if ($selectedSwitches -notcontains $t) { $selectedSwitches += $t }
}
if ($selectedSwitches.Count -eq 0) {
    Write-ParityLog 'REFUSED: -Cases selected no cases'
    exit $script:EXIT_REFUSED
}
$script:SelectedCaseDefs = @($caseDefs | Where-Object { $selectedSwitches -contains $_.Switch })

if (-not $script:EvidenceDir) {
    if ($OutDir) {
        $script:EvidenceDir = if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $script:Repo $OutDir }
    } else {
        $script:EvidenceDir = Join-Path (Join-Path (Join-Path $script:Repo 'factory\evidence') 'parity') $script:RunId
    }
}
$script:EvidenceDir = [IO.Path]::GetFullPath($script:EvidenceDir)

$required = @(
    @{ Name = 'bench.ps1'; Path = (Join-Path $PSScriptRoot 'bench.ps1') },
    @{ Name = 'factory-client.ps1'; Path = (Join-Path $PSScriptRoot 'factory-client.ps1') },
    @{ Name = 'deploy-dx12-26.4.ps1'; Path = (Join-Path $PSScriptRoot 'deploy-dx12-26.4.ps1') },
    @{ Name = 'parity_compare.py'; Path = $script:CompareScript },
    @{ Name = 'factory/cli.py'; Path = (Join-Path $script:Repo 'factory\cli.py') }
)
foreach ($c in $script:SelectedCaseDefs) {
    $required += @{ Name = ('scenario ' + $c.ScenarioFile); Path = $c.ScenarioPath }
}
$missing = @()
foreach ($r in $required) {
    if (-not (Test-Path -LiteralPath $r.Path)) { $missing += ($r.Name + ' -> ' + $r.Path) }
}
foreach ($d in @(
        @{ Name = 'C++ dll'; Path = $script:CppDll
           Hint = 'W7 deleted native/: build the oracle at tag cpp-reference-2026-12-13 and pass -CppDll' },
        @{ Name = 'Rust dll'; Path = $script:RustDll
           Hint = 'run scripts\build-renderer.ps1' })) {
    if (-not (Test-Path -LiteralPath $d.Path)) {
        $entry = $d.Name + ' -> ' + $d.Path
        if ($d.Hint) { $entry += ' (' + $d.Hint + ')' }
        $missing += $entry
    }
}
if (-not $script:PyExe) {
    $missing += 'python with numpy + Pillow (pass -Python or set DX12_PYTHON)'
} else {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $script:PyExe $script:CompareScript --help 1> $null 2> $null
        $cmpRc = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $old
    }
    if ($cmpRc -ne 0) { $missing += ('parity_compare.py does not run under ' + $script:PyExe + ' (exit ' + $cmpRc + ')') }
}

$baseJars = @()
$libsDir = Join-Path (Join-Path $script:Repo 'java-mod') 'build\libs'
if (Test-Path -LiteralPath $libsDir) {
    $baseJars = @(Get-ChildItem -LiteralPath $libsDir -Filter 'redstonerender-*.jar' -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notlike '*-ourDLL*' } |
        Sort-Object LastWriteTime -Descending)
}
$javaJar = if ($baseJars.Count -gt 0) { $baseJars[0] } else { $null }
if (-not $javaJar) { $missing += ('built Java jar -> ' + (Join-Path $libsDir 'redstonerender-*.jar') + ' (run the gradlew build)') }

$offlineTemplate = if ($env:DX12_OFFLINE_TEMPLATE) { $env:DX12_OFFLINE_TEMPLATE } else { Join-Path (Join-Path $script:Repo 'factory') 'offline-launch.json' }
if (-not (Test-Path -LiteralPath $offlineTemplate)) {
    $missing += ('offline launch template -> ' + $offlineTemplate + ' (run factory/cli.py client template while a factory client runs)')
}

if (Test-Path -LiteralPath $script:EvidenceDir) {
    $existing = @(Get-ChildItem -LiteralPath $script:EvidenceDir -Force -ErrorAction SilentlyContinue)
    if ($existing.Count -gt 0 -and -not $Force) {
        $missing += ('evidence directory already exists and is not empty: ' + $script:EvidenceDir + ' (pass -Force to reuse it)')
    }
}

if ($missing.Count -gt 0) {
    Write-ParityLog 'REFUSED: the parity plan is not runnable:'
    foreach ($m in $missing) { Write-ParityLog ('  missing/precondition: ' + $m) }
    exit $script:EXIT_REFUSED
}

# ---------------------------------------------------------------------------
# Read-only factory state. This is also the dry-run's "would refuse" report.
# ---------------------------------------------------------------------------
$script:ClientStatus = Invoke-FactoryJson 'client-status' @('client', 'status')
if ($script:ClientStatus.Exit -ne 0 -or -not $script:ClientStatus.Json -or -not $script:ClientStatus.Json.ok) {
    $why = Get-FactoryError $script:ClientStatus ('client status exited ' + $script:ClientStatus.Exit)
    Write-ParityLog ('REFUSED: cannot read factory client status: ' + $why)
    exit $script:EXIT_REFUSED
}
$clientStatus = $script:ClientStatus.Json
$script:Instance = [string]$clientStatus.factoryInstance
$script:UserInstance = [string]$clientStatus.userInstance
$script:ClientStateFile = [string]$clientStatus.stateFile
$factoryProvisioned = [bool]$clientStatus.factoryInstanceProvisioned

if ($InstanceId -and $InstanceId -ne $script:Instance) {
    Write-ParityLog ('REFUSED: -InstanceId ' + $InstanceId + ' is not the factory instance ' + $script:Instance +
        '; this gate never targets the user instance ' + $script:UserInstance)
    exit $script:EXIT_REFUSED
}
# The factory CLI resolves the instance root itself (PRISM_INSTANCES / policy);
# an explicit -PrismInstances that disagrees would snapshot/stop a different
# directory than the one bench deploys to, so it is refused.
$expectedInstDir = Join-Path $script:InstRoot $script:Instance
if ($clientStatus.factoryInstanceDir -and
    ([IO.Path]::GetFullPath([string]$clientStatus.factoryInstanceDir) -ne [IO.Path]::GetFullPath($expectedInstDir))) {
    Write-ParityLog ('REFUSED: -PrismInstances resolves to ' + $script:InstRoot + ' but the factory CLI uses ' +
        $clientStatus.factoryInstanceDir + '; pass the same -PrismInstances/PRISM_INSTANCES value or neither')
    exit $script:EXIT_REFUSED
}
if (-not $factoryProvisioned) {
    Write-ParityLog ('REFUSED: factory instance ' + $script:Instance + ' is not provisioned at ' + $clientStatus.factoryInstanceDir +
        '; run `python factory/cli.py instance provision --json`')
    exit $script:EXIT_REFUSED
}
if (-not $script:ClientStateFile) {
    Write-ParityLog 'REFUSED: factory client status reported no ownership state file'
    exit $script:EXIT_REFUSED
}

$hold = $clientStatus.hold
$clientDetail = $clientStatus.client
$holdHeld = [bool]($hold -and $hold.held)
$blockers = @()
$warnings = @()
if ($holdHeld) {
    $holdReason = if ($hold.reason) { [string]$hold.reason } else { 'no reason recorded' }
    $blockers += ('user hold is set: ' + $holdReason + ' (release it with `python factory/cli.py client release --json`)')
}
$processes = $null
if ($clientDetail) { $processes = $clientDetail.processes }
$cat = { param($Name) if ($processes) { return (Get-List $processes.$Name) } return @() }
$ownedLeft = @(& $cat 'owned')
$targetUnowned = @(& $cat 'targetUnowned')
$otherInstance = @(& $cat 'otherInstance')
$unrelatedLauncher = @(& $cat 'unrelatedLauncher')
$clientRefused = [bool]($clientDetail -and $clientDetail.refused)
if ($clientRefused) {
    # The factory-client status JSON writes `processes` with ConvertTo-Json
    # -Depth 1, so the PID arrays arrive truncated to "". Its `reason` string is
    # built from the unsanitised plan and is the authoritative refusal detail.
    $refuseReason = if ($clientDetail.reason) { [string]$clientDetail.reason } else { 'factory-client refused without a reason' }
    $blockers += ('factory-client refused: ' + $refuseReason)
}
# Defensive: if a future factory-client serialises the process arrays at full
# depth, name the PIDs too (never double-report when the reason already has them).
if (-not $clientRefused -or $targetUnowned.Count -gt 0) {
    if ($targetUnowned.Count -gt 0) {
        $blockers += ('untracked client process(es) for ' + $script:Instance + ' (pids ' +
            (($targetUnowned | ForEach-Object { $_.pid }) -join ',') + '); the factory never kills an unowned client')
    }
    if ($otherInstance.Count -gt 0) {
        $blockers += ('client/launcher process(es) for other instances (pids ' +
            (($otherInstance | ForEach-Object { $_.pid + '=' + $_.instance }) -join ',') + ')')
    }
    if ($unrelatedLauncher.Count -gt 0) {
        $blockers += ('unrelated PrismLauncher/javaw process(es) (pids ' +
            (($unrelatedLauncher | ForEach-Object { $_.pid }) -join ',') + ')')
    }
}
if ($ownedLeft.Count -gt 0) {
    $warnings += ('PID-scoped leftover client from this factory state will be replaced by the next deploy (pids ' +
        (($ownedLeft | ForEach-Object { $_.pid }) -join ',') + ')')
}
if (Test-Path -LiteralPath $script:ClientStateFile) {
    $warnings += ('factory client state file present (' + $script:ClientStateFile +
        '); the PID-scoped deploy stops only state-recorded PIDs before launching')
}
$leaseView = $null
if ($clientStatus.leases) { $leaseView = $clientStatus.leases.client }
if ($leaseView -and $leaseView.held -and -not $leaseView.stale) {
    $blockers += ('client lease held by ' + $leaseView.owner + ' (pid ' + $leaseView.pid + ', lease ' + ([string]$leaseView.leaseId).Substring(0, [Math]::Min(8, ([string]$leaseView.leaseId).Length)) + ')')
}
if ($leaseView -and $leaseView.held -and $leaseView.stale) {
    $warnings += ('stale client lease from ' + $leaseView.owner + ' (pid ' + $leaseView.pid + '); lease acquire will replace it')
}
Write-ParityLog ('=== parity-gate ' + $script:RunId + ' ' + $(if ($DryRun) { '(dry run)' } else { '(live)' }) + ' ===')
Write-ParityLog ('repo      : ' + $script:Repo)
Write-ParityLog ('git       : ' + (Get-GitSummary $script:Repo))
Write-ParityLog ('instance  : ' + $script:Instance + '  (' + $clientStatus.factoryInstanceDir + ')')
Write-ParityLog ('state file: ' + $script:ClientStateFile)
Write-ParityLog ('python    : ' + $script:PyExe)
Write-ParityLog ('cpp dll   : ' + $script:CppDll + '  sha256=' + (Get-FileSha $script:CppDll))
Write-ParityLog ('rust dll  : ' + $script:RustDll + '  sha256=' + (Get-FileSha $script:RustDll))
Write-ParityLog ('java jar  : ' + $javaJar.FullName + '  sha256=' + (Get-FileSha $javaJar.FullName))
Write-ParityLog ('evidence  : ' + $script:EvidenceDir)
Write-ParityLog ''
Write-ParityLog 'cases:'
foreach ($c in $script:SelectedCaseDefs) {
    if ($c.Gate) {
        $gateText = Format-Invariant 'gate wall_roi.psnr >= {0:N2} dB and wall_roi.mae <= {1:N6}' @($c.MinWallPsnr, $c.MaxWallMae)
    } else {
        $gateText = 'informational (no pass/fail)'
    }
    Write-ParityLog ('  ' + $c.CaseId.PadRight(14) + ' ' + $c.ScenarioFile.PadRight(26) + ' ' + $gateText)
    Write-ParityLog ('                 overrides: ' + $c.Overrides)
}
Write-ParityLog 'settle    : stable for every launch (-StableSettle; bench default stays legacy);'
Write-ParityLog '            a timeout/unproven settle makes the run PARTIAL, never a parity pass'

# ---------------------------------------------------------------------------
# Dry run: validate the plan and bench's argument/override parsing, mutate nothing.
# ---------------------------------------------------------------------------
if ($DryRun) {
    Write-ParityLog ''
    if ($blockers.Count -gt 0) {
        Write-ParityLog 'DRY RUN: the live run would refuse at preflight:'
        foreach ($b in $blockers) { Write-ParityLog ('  would refuse: ' + $b) }
    } else {
        Write-ParityLog 'DRY RUN: preflight would pass (no hold, no unowned client, client lease free).'
    }
    foreach ($w in $warnings) { Write-ParityLog ('  note: ' + $w) }

    Write-ParityLog ''
    Write-ParityLog 'planned commands:'
    $planOk = $true
    foreach ($c in $script:SelectedCaseDefs) {
        foreach ($build in @('cpp', 'rust')) {
            $dll = if ($build -eq 'cpp') { $script:CppDll } else { $script:RustDll }
            $tag = 'pg-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + $c.Switch + '-' + $build
            $benchArgs = @(
                '-Mode', 'matrix', '-Scenarios', $c.ScenarioPath, '-Tag', $tag,
                '-PidScoped', '-InstanceId', $script:Instance, '-ClientStateFile', $script:ClientStateFile,
                '-NoBuild', '-DllPath', $dll, '-Overrides', $c.Overrides, '-NoReport',
                '-RepoRoot', $script:Repo, '-BenchDir', $script:BenchDir,
                '-TimeoutSec', "$TimeoutSec", '-MaxFps', "$MaxFps",
                '-WinWidth', "$WinWidth", '-WinHeight', "$WinHeight", '-Python', $script:PyExe,
                '-StableSettle',
                '-DryRun'
            )
            Write-ParityLog ('  ' + (Format-CommandLine (Join-Path $PSScriptRoot 'bench.ps1') $benchArgs))
            if (-not $SkipBenchDryRun) {
                $out = Join-Path $script:TmpDir ('plan-' + $c.Switch + '-' + $build + '.out.log')
                $err = Join-Path $script:TmpDir ('plan-' + $c.Switch + '-' + $build + '.err.log')
                $r = Invoke-PsFile (Join-Path $PSScriptRoot 'bench.ps1') $benchArgs $out $err
                if ($r.Exit -ne 0) {
                    $planOk = $false
                    Write-ParityLog ('    bench plan exit=' + $r.Exit)
                    foreach ($line in @(($r.Stdout + "`n" + $r.Stderr) -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -Last 8)) {
                        Write-ParityLog ('      ' + $line.Trim())
                    }
                } else {
                    Write-ParityLog '    bench plan exit=0 (parameters/overrides accepted; no launch)'
                }
            }
        }
        $compareArgs = @($script:CompareScript, '--cpp', '<cpp capture>', '--rust', '<rust capture>', '--mode', $c.Kind, '--json')
        if ($c.Gate) {
            $compareArgs += @('--min-wall-psnr', (Format-Invariant '{0}' @($c.MinWallPsnr)), '--max-wall-mae', (Format-Invariant '{0}' @($c.MaxWallMae)))
        }
        Write-ParityLog ('  ' + (Format-CommandLine $script:PyExe $compareArgs))
    }
    Write-ParityLog ''
    Write-ParityLog ('lease acquisition: python factory\cli.py --repo . lease acquire --kind client --owner parity-gate:' + $script:RunId + ' --ttl ' + $LeaseTtlSec + ' --json')
    Write-ParityLog ('client stop      : powershell -File scripts\factory-client.ps1 -Action stop -InstanceId ' + $script:Instance + ' -StateFile ' + $script:ClientStateFile)
    Write-ParityLog ('config restore   : redstonerender.properties, gl4dx12.properties and options.txt are restored byte-for-byte')
    if (-not $planOk) {
        Write-ParityLog ''
        Write-ParityLog 'DRY RUN: FAILED (at least one planned bench invocation was rejected)'
        Remove-Item -LiteralPath $script:TmpDir -Recurse -Force -ErrorAction SilentlyContinue
        exit $script:EXIT_REFUSED
    }
    Write-ParityLog ''
    Write-ParityLog 'DRY RUN: OK (nothing was acquired, launched, stopped or written)'
    Remove-Item -LiteralPath $script:TmpDir -Recurse -Force -ErrorAction SilentlyContinue
    exit $script:EXIT_PASS
}

if ($blockers.Count -gt 0) {
    Write-ParityLog 'REFUSED: client preconditions are not met:'
    foreach ($b in $blockers) { Write-ParityLog ('  ' + $b) }
    exit $script:EXIT_REFUSED
}
foreach ($w in $warnings) { Write-ParityLog ('note: ' + $w) }

# ---------------------------------------------------------------------------
# Main run: lease -> snapshot -> cases -> compare. Cleanup always runs.
# ---------------------------------------------------------------------------
function Assert-ParityLease {
    $st = Invoke-FactoryJson 'lease-status' @('lease', 'status', '--kind', 'client')
    if ($st.Exit -ne 0 -or -not $st.Json -or -not $st.Json.ok) {
        throw ($script:RefusalPrefix + 'cannot verify the client lease: ' + (Get-FactoryError $st ('exit ' + $st.Exit)))
    }
    $cur = $st.Json.leases.client
    if (-not $cur -or -not $cur.held -or [string]$cur.leaseId -ne $script:LeaseId) {
        $ownerText = if ($cur -and $cur.owner) { [string]$cur.owner } else { 'nobody' }
        $script:LeaseLost = $true
        throw ($script:RefusalPrefix + 'client lease is no longer held by this run (now: ' + $ownerText + '); aborting before touching the client')
    }
}

function Invoke-ParityBenchRun {
    param($CaseDef, [string]$Build, [string]$DllPath, [string]$Tag)
    $stdout = Join-Path (Join-Path $script:EvidenceDir 'logs') ($CaseDef.CaseId + '-' + $Build + '.bench.log')
    $stderr = Join-Path (Join-Path $script:EvidenceDir 'logs') ($CaseDef.CaseId + '-' + $Build + '.bench.err.log')
    $argv = @(
        '-Mode', 'matrix', '-Scenarios', $CaseDef.ScenarioPath, '-Tag', $Tag,
        '-PidScoped', '-InstanceId', $script:Instance, '-ClientStateFile', $script:ClientStateFile,
        '-NoBuild', '-DllPath', $DllPath, '-Overrides', $CaseDef.Overrides, '-NoReport',
        '-RepoRoot', $script:Repo, '-BenchDir', $script:BenchDir,
        '-TimeoutSec', "$TimeoutSec", '-MaxFps', "$MaxFps",
        '-WinWidth', "$WinWidth", '-WinHeight', "$WinHeight", '-Python', $script:PyExe,
        '-StableSettle'
    )
    $started = Get-Date
    $r = Invoke-PsFile (Join-Path $PSScriptRoot 'bench.ps1') $argv $stdout $stderr
    $duration = ((Get-Date) - $started).TotalSeconds
    $tailLines = @(($r.Stdout + "`n" + $r.Stderr) -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -Last 12)
    if ($r.Exit -ne 0) {
        if ($r.Exit -eq 2) {
            throw ($script:RefusalPrefix + 'bench refused ' + $CaseDef.CaseId + '/' + $Build + ' (exit 2); see ' + $stdout)
        }
        throw ($script:PartialPrefix + 'bench failed for ' + $CaseDef.CaseId + '/' + $Build + ' (exit ' + $r.Exit + '); see ' + $stdout)
    }
    if ($r.Stdout -notmatch 'BENCH RESULT: PASS') {
        throw ($script:PartialPrefix + 'bench did not report BENCH RESULT: PASS for ' + $CaseDef.CaseId + '/' + $Build + '; see ' + $stdout)
    }

    $donePath = Join-Path $script:BenchDir ('matrix-' + $Tag + '.done')
    $jsonlPath = Join-Path $script:BenchDir ('matrix-' + $Tag + '.jsonl')
    if (-not (Test-Path -LiteralPath $donePath)) {
        throw ($script:PartialPrefix + 'missing done file ' + $donePath)
    }
    if (-not (Test-Path -LiteralPath $jsonlPath)) {
        throw ($script:PartialPrefix + 'missing JSONL ' + $jsonlPath)
    }
    $done = $null
    try { $done = (Read-TextFile $donePath) | ConvertFrom-Json -ErrorAction Stop } catch { $done = $null }
    if (-not $done -or -not $done.ok) {
        throw ($script:PartialPrefix + 'bench done file is not ok: ' + $donePath)
    }
    $rows = @()
    foreach ($line in (Get-Content -LiteralPath $jsonlPath -ErrorAction Stop)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $rows += ($line | ConvertFrom-Json)
    }
    if ($rows.Count -lt 1) {
        throw ($script:PartialPrefix + 'no bench rows in ' + $jsonlPath)
    }
    if ($rows.Count -ne 1) {
        throw ($script:PartialPrefix + 'expected exactly one bench row per parity scenario, got ' + $rows.Count + ' in ' + $jsonlPath)
    }
    $row = $rows[0]
    if ([string]$row.id -ne $CaseDef.ScenarioId) {
        throw ($script:PartialPrefix + 'unexpected scenario id ' + [string]$row.id + ' (wanted ' + $CaseDef.ScenarioId + ') in ' + $jsonlPath)
    }
    $capture = $row.capture
    if (-not $capture -or -not ([bool]$capture.ok)) {
        throw ($script:PartialPrefix + 'capture failed for ' + $CaseDef.CaseId + '/' + $Build + ' (capture.ok=' + [string]$capture.ok + ')')
    }
    $png = [string]$capture.png
    if (-not [IO.Path]::IsPathRooted($png)) { $png = Join-Path $script:BenchDir $png }
    if (-not (Test-Path -LiteralPath $png)) {
        throw ($script:PartialPrefix + 'capture PNG missing: ' + $png)
    }
    $inputSha = Get-FileSha $DllPath
    $deployedSha = [string]$row.build.dllSha256
    if (-not $deployedSha) {
        throw ($script:PartialPrefix + 'bench row has no build.dllSha256 for ' + $CaseDef.CaseId + '/' + $Build)
    }
    if ($inputSha -and $deployedSha.ToLowerInvariant() -ne $inputSha) {
        throw ($script:PartialPrefix + 'deployed DLL hash does not match the input for ' + $CaseDef.CaseId + '/' + $Build +
            ' (deployed ' + $deployedSha.Substring(0, [Math]::Min(16, $deployedSha.Length)) + ', input ' + $inputSha.Substring(0, 16) + ')')
    }
    foreach ($key in $CaseDef.ExpectedConfig.Keys) {
        $want = [string]$CaseDef.ExpectedConfig[$key]
        $got = [string]$row.effectiveConfig.$key
        if ($got -ne $want) {
            throw ($script:PartialPrefix + 'effective config mismatch for ' + $CaseDef.CaseId + '/' + $Build +
                ': ' + $key + '=' + $got + ' (wanted ' + $want + ')')
        }
    }
    $settleAssessment = Get-SettleAssessment ([pscustomobject]@{ row = $row })

    # Keep the evidence self-contained, then remove only this tag's bench files.
    $runDir = Join-Path (Join-Path $script:EvidenceDir 'runs') ($CaseDef.CaseId + '-' + $Build)
    New-Item -ItemType Directory -Force -Path $runDir | Out-Null
    Copy-Item -LiteralPath $jsonlPath -Destination (Join-Path $runDir 'row.jsonl') -Force
    Copy-Item -LiteralPath $donePath -Destination (Join-Path $runDir 'done.json') -Force
    $jsonEvidence = Join-Path $runDir 'row.jsonl'
    $doneEvidence = Join-Path $runDir 'done.json'
    $captureCopy = Join-Path (Join-Path $script:EvidenceDir 'captures') ($CaseDef.CaseId + '-' + $Build + '.png')
    Copy-Item -LiteralPath $png -Destination $captureCopy -Force
    Get-ChildItem -LiteralPath $script:BenchDir -Filter ('matrix-' + $Tag + '*') -File -ErrorAction SilentlyContinue |
        Remove-Item -Force -ErrorAction SilentlyContinue

    return [pscustomobject]@{
        caseId = $CaseDef.CaseId
        build = $Build
        tag = $Tag
        benchExit = $r.Exit
        durationSec = [Math]::Round($duration, 2)
        stdoutPath = $stdout
        stderrPath = $stderr
        jsonlPath = $jsonEvidence
        donePath = $doneEvidence
        benchJsonlPath = $jsonlPath
        done = $done
        row = $row
        capturePng = $png
        captureEvidence = $captureCopy
        settle = $settleAssessment
        tail = $tailLines
    }
}

function Invoke-ParityCompare {
    param($CaseDef, [string]$CppPng, [string]$RustPng)
    $jsonPath = Join-Path (Join-Path $script:EvidenceDir 'parity') ($CaseDef.CaseId + '.json')
    $errPath = Join-Path (Join-Path $script:EvidenceDir 'logs') ($CaseDef.CaseId + '.compare.err.log')
    $argv = @($script:CompareScript, '--cpp', $CppPng, '--rust', $RustPng, '--mode', $CaseDef.Kind)
    if ($CaseDef.Gate) {
        $argv += @('--min-wall-psnr', (Format-Invariant '{0}' @($CaseDef.MinWallPsnr)), '--max-wall-mae', (Format-Invariant '{0}' @($CaseDef.MaxWallMae)))
    }
    $argv += '--json'
    $rc = -1
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $script:PyExe @argv 1> $jsonPath 2> $errPath
        if ($null -ne $LASTEXITCODE) { $rc = [int]$LASTEXITCODE }
    } finally {
        $ErrorActionPreference = $old
    }
    $text = Read-TextFile $jsonPath
    $obj = $null
    if (-not [string]::IsNullOrWhiteSpace($text)) {
        try { $obj = $text | ConvertFrom-Json -ErrorAction Stop } catch { $obj = $null }
    }
    return [pscustomobject]@{
        exit = $rc
        json = $obj
        jsonPath = $jsonPath
        errPath = $errPath
        errorText = (Read-TextFile $errPath)
    }
}

function Get-ParityGateFailure {
    param($CaseDef, $ParityJson)
    $fails = @()
    if (-not $ParityJson -or -not $ParityJson.wall_roi) {
        return @('parity_compare produced no wall_roi metrics')
    }
    $psnr = [double]$ParityJson.wall_roi.psnr
    $mae = [double]$ParityJson.wall_roi.mae
    if ($psnr -lt [double]$CaseDef.MinWallPsnr) {
        $fails += (Format-Invariant 'wall_roi.psnr={0:N2} dB < {1:N2} dB' @($psnr, [double]$CaseDef.MinWallPsnr))
    }
    if ($mae -gt [double]$CaseDef.MaxWallMae) {
        $fails += (Format-Invariant 'wall_roi.mae={0:N6} > {1:N6}' @($mae, [double]$CaseDef.MaxWallMae))
    }
    return $fails
}

function Test-CounterDeltaZero($Delta) {
    # scene.captureDelta uses SceneCounters.deltaJson: every numeric field is a
    # signed difference and tlasChanged is the only boolean. Missing values are
    # not proof of zero movement.
    if ($null -eq $Delta) { return $false }
    $props = @($Delta.PSObject.Properties)
    if ($props.Count -eq 0) { return $false }
    foreach ($p in $props) {
        if ($null -eq $p.Value) { return $false }
        if ($p.Name -eq 'tlasChanged') {
            if ([bool]$p.Value) { return $false }
            continue
        }
        if ([double]$p.Value -ne 0.0) { return $false }
    }
    return $true
}

function Get-SettleAssessment {
    # The bench row is authoritative for scene quiescence: `settle` is emitted
    # only by the stable-settle harness. A parity capture is evidence only when
    # stable settle was requested, it converged, and it did not time out.
    param($Run)
    $row = $Run.row
    $s = $row.settle
    $scene = $row.scene
    $issues = @()
    if (-not $s) {
        $issues += 'settle block missing from the bench row (stable settle was not recorded)'
    } else {
        $mode = [string]$s.mode
        if ($mode -ne 'stable') {
            $issues += ('settle.mode=' + $mode + ' (wanted stable; -StableSettle did not take effect)')
        }
        if ([bool]$s.timedOut) {
            $issues += (Format-Invariant 'settle.timedOut=true after {0} frames ({1:0} ms); the RT scene never quiesced, so this capture is NOT parity evidence' @(
                    [long]$s.frames, [double]$s.elapsedMs))
        }
        if (-not [bool]$s.settled -and -not [bool]$s.timedOut) {
            $issues += 'settle.settled=false and settle.timedOut=false (unexpected settle state)'
        }
    }
    $captureDelta = $null
    if ($scene) { $captureDelta = $scene.captureDelta }
    if ($null -eq $captureDelta) {
        $issues += 'scene.captureDelta missing from the bench row'
    }
    return [pscustomobject]@{
        valid = ($issues.Count -eq 0)
        issues = @($issues)
        captureDelta = $captureDelta
        captureDeltaClean = (Test-CounterDeltaZero $captureDelta)
    }
}

try {
    # ----- lease -----------------------------------------------------------
    $script:LeaseOwner = 'parity-gate:' + $script:RunId
    $acq = Invoke-FactoryJson 'lease-acquire' @('lease', 'acquire', '--kind', 'client', '--owner', $script:LeaseOwner,
        '--ttl', "$LeaseTtlSec", '--note', ('W6 C++/Rust parity gate ' + $script:RunId))
    if ($acq.Exit -ne 0 -or -not $acq.Json -or -not $acq.Json.ok -or -not $acq.Json.lease) {
        throw ($script:RefusalPrefix + 'could not acquire the client lease: ' + (Get-FactoryError $acq ('exit ' + $acq.Exit)))
    }
    $script:LeaseId = [string]$acq.Json.lease.leaseId
    if (-not $script:LeaseId) {
        throw ($script:RefusalPrefix + 'lease acquire returned no lease id')
    }
    Write-ParityLog ('lease     : client ' + $script:LeaseId.Substring(0, 8) + ' acquired by ' + $script:LeaseOwner)

    # A CLI acquire records the short-lived CLI PID; the factory marks a lease
    # stale 30 s after its heartbeat stops. Renew every -LeaseRenewSec seconds
    # until this process exits so the lease cannot be stolen mid-run.
    $hbArgs = @($script:PyExe, $script:Repo, $script:LeaseId, $PID, $LeaseRenewSec)
    $script:HeartbeatJob = Start-Job -Name ('parity-gate-lease-' + $script:LeaseId.Substring(0, 8)) -ArgumentList $hbArgs -ScriptBlock {
        param($PyExe, $RepoPath, $LeaseId, $ParentPid, $EverySec)
        while ($true) {
            Start-Sleep -Seconds $EverySec
            if (-not (Get-Process -Id $ParentPid -ErrorAction SilentlyContinue)) { break }
            try {
                & $PyExe (Join-Path $RepoPath 'factory\cli.py') '--repo' $RepoPath 'lease' 'renew' '--kind' 'client' '--id' $LeaseId '--json' *> $null
            } catch { }
        }
    }

    # ----- evidence layout + config snapshot --------------------------------
    New-Item -ItemType Directory -Force -Path $script:EvidenceDir | Out-Null
    $script:EvidenceReady = $true
    foreach ($sub in @('logs', 'runs', 'captures', 'parity', 'config-snapshot')) {
        New-Item -ItemType Directory -Force -Path (Join-Path $script:EvidenceDir $sub) | Out-Null
    }

    $mcDir = Join-Path (Join-Path $script:InstRoot $script:Instance) '.minecraft'
    $configCandidates = @(
        [pscustomobject]@{ Name = 'redstonerender.properties'; Path = (Join-Path $mcDir 'config\redstonerender.properties'); Role = 'config' },
        [pscustomobject]@{ Name = 'gl4dx12.properties'; Path = (Join-Path $mcDir 'config\gl4dx12.properties'); Role = 'legacy-config' },
        [pscustomobject]@{ Name = 'options.txt'; Path = (Join-Path $mcDir 'options.txt'); Role = 'options' }
    )
    $legacyExisted = $false
    foreach ($e in $configCandidates) {
        $e | Add-Member -NotePropertyName Existed -NotePropertyValue $false -Force
        $e | Add-Member -NotePropertyName SnapshotPath -NotePropertyValue '' -Force
        $e | Add-Member -NotePropertyName Sha256Before -NotePropertyValue '' -Force
        if (Test-Path -LiteralPath $e.Path) {
            $e.Existed = $true
            $dest = Join-Path (Join-Path $script:EvidenceDir 'config-snapshot') $e.Name
            [IO.File]::WriteAllBytes($dest, [IO.File]::ReadAllBytes($e.Path))
            $e.SnapshotPath = $dest
            $e.Sha256Before = Get-FileSha $e.Path
            if ($e.Role -eq 'legacy-config') { $legacyExisted = $true }
        }
    }
    $script:ConfigEntries = $configCandidates
    $script:ConfigSnapshotTaken = $true
    Write-ParityLog ('config    : snapshot taken (' + (($configCandidates | Where-Object { $_.Existed } | ForEach-Object { $_.Name }) -join ', ') + ')')

    # ----- sequential runs --------------------------------------------------
    $script:ClientPhaseStarted = $true
    foreach ($caseDef in $script:SelectedCaseDefs) {
        Assert-ParityLease
        Write-ParityLog ''
        Write-ParityLog ('== ' + $caseDef.CaseId + ': ' + $caseDef.Description + ' ==')
        $caseResult = [ordered]@{
            id = $caseDef.CaseId
            scenario = $caseDef.ScenarioFile
            scenarioId = $caseDef.ScenarioId
            kind = $caseDef.Kind
            gate = [bool]$caseDef.Gate
            description = $caseDef.Description
            overrides = $caseDef.Overrides
            expectedConfig = $caseDef.ExpectedConfig
            thresholds = [ordered]@{
                minWallPsnr = $(if ($caseDef.Gate) { [double]$caseDef.MinWallPsnr } else { $null })
                maxWallMae = $(if ($caseDef.Gate) { [double]$caseDef.MaxWallMae } else { $null })
            }
            runs = [ordered]@{}
            pass = $true
            failedMetrics = @()
            parity = $null
        }
        $tagBase = 'pg-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + $caseDef.Switch

        $caseResult.runs.cpp = Invoke-ParityBenchRun $caseDef 'cpp' $script:CppDll ($tagBase + '-cpp')
        Write-ParityLog ('  cpp : ' + (Format-Invariant '{0:N2} fps' @([double]$caseResult.runs.cpp.row.fps)) + '  capture=' + $caseResult.runs.cpp.captureEvidence)
        $caseResult.runs.rust = Invoke-ParityBenchRun $caseDef 'rust' $script:RustDll ($tagBase + '-rust')
        Write-ParityLog ('  rust: ' + (Format-Invariant '{0:N2} fps' @([double]$caseResult.runs.rust.row.fps)) + '  capture=' + $caseResult.runs.rust.captureEvidence)

        # Same pose/time is a precondition for comparing two captures.
        $cppRow = $caseResult.runs.cpp.row
        $rustRow = $caseResult.runs.rust.row
        if ([string]$cppRow.poseRequested -ne [string]$rustRow.poseRequested -or [string]$cppRow.id -ne [string]$rustRow.id) {
            throw ($script:PartialPrefix + 'cpp/rust rows disagree on pose/id for ' + $caseDef.CaseId)
        }
        if ([string]$cppRow.camPose -ne [string]$rustRow.camPose) {
            throw ($script:PartialPrefix + 'cpp/rust rows disagree on camera pose for ' + $caseDef.CaseId +
                ' (' + [string]$cppRow.camPose + ' vs ' + [string]$rustRow.camPose + ')')
        }
        if ([Math]::Abs([double]$cppRow.worldTime - [double]$rustRow.worldTime) -gt 1.0) {
            throw ($script:PartialPrefix + 'cpp/rust rows disagree on world time for ' + $caseDef.CaseId)
        }
        if ([Math]::Abs([double]$cppRow.sunDeg - [double]$rustRow.sunDeg) -gt 0.01) {
            throw ($script:PartialPrefix + 'cpp/rust rows disagree on sun angle for ' + $caseDef.CaseId)
        }

        # Stable-settle evidence: a capture only counts when the bench proved the
        # RT scene was quiescent (settled, not timed out) on BOTH builds.
        $settleIssues = @()
        $settleSummary = [ordered]@{}
        foreach ($b in @('cpp', 'rust')) {
            $run = $caseResult.runs[$b]
            foreach ($issue in @($run.settle.issues)) { $settleIssues += ($b + ': ' + $issue) }
            $s = $run.row.settle
            $settleSummary[$b] = [ordered]@{
                mode = $(if ($s) { [string]$s.mode } else { $null })
                k = $(if ($s) { $s.k } else { $null })
                checkFrames = $(if ($s) { $s.checkFrames } else { $null })
                settled = $(if ($s) { [bool]$s.settled } else { $false })
                timedOut = $(if ($s) { [bool]$s.timedOut } else { $false })
                frames = $(if ($s) { $s.frames } else { $null })
                checks = $(if ($s) { $s.checks } else { $null })
                elapsedMs = $(if ($s) { $s.elapsedMs } else { $null })
                epsilon = $(if ($s) { $s.epsilon } else { $null })
                timeoutFrames = $(if ($s) { $s.timeoutFrames } else { $null })
                wallSec = $(if ($s) { $s.wallSec } else { $null })
                stableWindowFrames = $(if ($s) { $s.stableWindowFrames } else { $null })
                windowDelta = $(if ($s) { $s.windowDelta } else { $null })
                captureDelta = $run.settle.captureDelta
                captureDeltaClean = [bool]$run.settle.captureDeltaClean
                sampleDelta = $(if ($run.row.scene) { $run.row.scene.sampleDelta } else { $null })
                valid = [bool]$run.settle.valid
                issues = @($run.settle.issues)
            }
        }
        $caseResult.settle = [ordered]@{
            cpp = $settleSummary.cpp
            rust = $settleSummary.rust
            valid = ($settleIssues.Count -eq 0)
            issues = @($settleIssues)
        }
        $caseResult.measurementValid = ($settleIssues.Count -eq 0)
        if ($settleIssues.Count -gt 0) {
            foreach ($issue in $settleIssues) { $script:SettleInvalid += ($caseDef.CaseId + ': ' + $issue) }
            Write-ParityLog ('  SETTLE INVALID: ' + ($settleIssues -join '; '))
        } else {
            $settleBits = @()
            foreach ($b in @('cpp', 'rust')) {
                $settleBits += ($b + ' settled=' + [string]$settleSummary[$b].settled +
                    ' timedOut=' + [string]$settleSummary[$b].timedOut +
                    ' sampleDelta=' + $(if (Test-CounterDeltaZero $settleSummary[$b].sampleDelta) { 'clean' } else { 'moved' }) +
                    ' captureDelta=' + $(if ($settleSummary[$b].captureDeltaClean) { 'clean' } else { 'moved' }))
            }
            Write-ParityLog ('  settle: stable; ' + ($settleBits -join '; '))
        }

        $cmp = Invoke-ParityCompare $caseDef $caseResult.runs.cpp.captureEvidence $caseResult.runs.rust.captureEvidence
        $caseResult.parity = [ordered]@{
            exit = $cmp.exit
            jsonPath = $cmp.jsonPath
            errorLog = $cmp.errPath
        }
        if (-not $cmp.json -or -not $cmp.json.wall_roi) {
            $reason = if ($cmp.errorText) { $cmp.errorText.Trim() } else { 'no JSON metrics (exit ' + $cmp.exit + ')' }
            throw ($script:PartialPrefix + 'parity_compare failed for ' + $caseDef.CaseId + ': ' + $reason)
        }
        $m = $cmp.json
        $caseResult.parity.metrics = [ordered]@{
            whole = $m.whole
            wallRoi = $m.wall_roi
            skyWaterRoi = $m.sky_water_roi
        }
        $caseResult.parity.gate = $m.gate
        if ($caseDef.Gate) {
            $fails = @(Get-ParityGateFailure $caseDef $m)
            $metricsPass = ([bool]$m.gate.pass) -and ($fails.Count -eq 0) -and ($cmp.exit -eq 0)
            $gatePass = $metricsPass -and $caseResult.measurementValid
            $caseResult.pass = $gatePass
            if (-not $metricsPass) {
                if ($fails.Count -eq 0) {
                    $fails = @('parity_compare gate.pass=' + [string]$m.gate.pass + ' exit=' + $cmp.exit)
                }
                foreach ($f in $fails) { $script:FailedMetrics += ($caseDef.CaseId + ': ' + $f) }
                Write-ParityLog ('  GATE FAIL: ' + ($fails -join '; '))
            }
            $caseResult.failedMetrics = @($fails) + @($settleIssues | ForEach-Object { 'settle: ' + $_ })
            if ($gatePass) {
                Write-ParityLog ('  GATE PASS: ' + (Format-Invariant 'wall_roi.psnr={0:N2} dB, wall_roi.mae={1:N6}' @([double]$m.wall_roi.psnr, [double]$m.wall_roi.mae)))
            } elseif ($metricsPass -and -not $caseResult.measurementValid) {
                Write-ParityLog '  GATE NOT CLAIMED: metrics pass but the stable-settle proof is missing'
            }
        } else {
            $caseResult.pass = $caseResult.measurementValid
            if ($settleIssues.Count -gt 0) {
                $caseResult.failedMetrics = @($settleIssues | ForEach-Object { 'settle: ' + $_ })
            }
            Write-ParityLog ('  INFO: ' + (Format-Invariant 'whole.psnr={0:N2} dB, wall_roi.psnr={1:N2} dB, sky_water.psnr={2:N2} dB' @(
                            [double]$m.whole.psnr, [double]$m.wall_roi.psnr, [double]$m.sky_water_roi.psnr)))
        }
        Write-ParityLog ('  whole: ' + (Format-Invariant 'PSNR {0:N2} dB, MAE {1:N5}, >0.05 {2:N2}%' @(
                        [double]$m.whole.psnr, [double]$m.whole.mae, [double]$m.whole.pct_gt_005)))
        $script:CaseResults += [pscustomobject]$caseResult
    }

    if ($script:SettleInvalid.Count -gt 0) {
        $script:Verdict = 'partial'
        $script:ExitCode = $script:EXIT_PARTIAL
    } elseif ($script:FailedMetrics.Count -gt 0) {
        $script:Verdict = 'gate-fail'
        $script:ExitCode = $script:EXIT_GATE_FAIL
    } else {
        $script:Verdict = 'pass'
        $script:ExitCode = $script:EXIT_PASS
    }
} catch {
    $msg = $_.Exception.Message
    if ($msg -like ($script:RefusalPrefix + '*')) {
        $script:Verdict = 'refused'
        $script:ExitCode = $script:EXIT_REFUSED
        $script:RefusalReason = $msg.Substring($script:RefusalPrefix.Length)
        Write-ParityLog ('REFUSED: ' + $script:RefusalReason)
    } elseif ($msg -like ($script:PartialPrefix + '*')) {
        $script:Verdict = 'partial'
        $script:ExitCode = $script:EXIT_PARTIAL
        $script:RefusalReason = $msg.Substring($script:PartialPrefix.Length)
        Write-ParityLog ('PARTIAL: ' + $script:RefusalReason)
    } else {
        $script:Verdict = 'error'
        $script:ExitCode = $script:EXIT_INTERNAL
        $script:InternalError = $msg
        Write-ParityLog ('ERROR: ' + $msg)
        Write-ParityLog ($_.ScriptStackTrace)
    }
} finally {
    # ----- cleanup (always) ------------------------------------------------
    if ($script:ClientPhaseStarted -and $script:LeaseLost) {
        # The lease moved to another owner: the shared state file may now record
        # THEIR client. Never stop a client this run cannot prove it owns; the
        # bench harness already stopped the client it launched after every run.
        $script:ClientStop = [ordered]@{
            skipped = $true
            reason = 'client lease was lost mid-run; refusing to stop a state file that may belong to another owner'
        }
        Write-ParityLog 'client stop: SKIPPED (client lease was lost mid-run; another owner may now hold the state file)'
    } elseif ($script:ClientPhaseStarted) {
        try {
            $stopOut = Join-Path $script:TmpDir 'client-stop.log'
            $stopErr = Join-Path $script:TmpDir 'client-stop.err.log'
            $stopArgs = @('-Action', 'stop', '-InstanceId', $script:Instance, '-StateFile', $script:ClientStateFile,
                '-PrismInstances', $script:InstRoot, '-RepoRoot', $script:Repo)
            $stopRes = Invoke-PsFile (Join-Path $PSScriptRoot 'factory-client.ps1') $stopArgs $stopOut $stopErr
            Write-ParityLog ''
            Write-ParityLog ('client stop: exit ' + $stopRes.Exit + '  ' + (($stopRes.Stdout.Trim() -split "`r?`n" | Select-Object -Last 1)))
            $verify = Invoke-FactoryJson 'client-status-post-stop' @('client', 'status')
            $postPids = @()
            $postTargetUnowned = @()
            $postOwned = @()
            $verifyOk = ($verify.Exit -eq 0 -and $verify.Json -and $verify.Json.ok)
            if ($verifyOk) {
                $postPids = @(Get-List $verify.Json.pids)
                if ($verify.Json.client -and $verify.Json.client.processes) {
                    $postOwned = @(Get-List $verify.Json.client.processes.owned)
                    $postTargetUnowned = @(Get-List $verify.Json.client.processes.targetUnowned)
                }
            }
            $script:ClientStop = [ordered]@{
                exit = $stopRes.Exit
                output = $stopRes.Stdout.Trim()
                verifyExit = $verify.Exit
                verified = ($verifyOk -and $postPids.Count -eq 0)
                ownedRemaining = @($postOwned | ForEach-Object { $_.pid })
                targetUnownedRemaining = @($postTargetUnowned | ForEach-Object { $_.pid })
            }
            if ($stopRes.Exit -ne 0) {
                Write-ParityLog ('WARN: PID-scoped stop exited ' + $stopRes.Exit + '; see ' + $stopOut)
            }
            if (-not $verifyOk) {
                Write-ParityLog ('WARN: could not verify the client shutdown with `client status` (exit ' + $verify.Exit + '); treating cleanup as unverified')
                if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
                if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
            }
            if ($postOwned.Count -gt 0 -or $postTargetUnowned.Count -gt 0) {
                Write-ParityLog ('WARN: client process(es) still present after stop: owned=' +
                    (($postOwned | ForEach-Object { $_.pid }) -join ',') + ' targetUnowned=' +
                    (($postTargetUnowned | ForEach-Object { $_.pid }) -join ',') +
                    '. The factory never kills an unowned process; run `python factory/cli.py client status --json`.')
                if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
                if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
            }
        } catch {
            Write-ParityLog ('WARN: client stop/verify failed: ' + $_.Exception.Message)
            $script:ClientStop = [ordered]@{ exit = -1; error = $_.Exception.Message; verified = $false }
            if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
            if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
        }
    }

    if ($script:ConfigSnapshotTaken) {
        try {
            $actions = @()
            foreach ($e in $script:ConfigEntries) {
                if ($e.Existed) {
                    $current = Get-FileSha $e.Path
                    if ($current -ne $e.Sha256Before) {
                        [IO.File]::WriteAllBytes($e.Path, [IO.File]::ReadAllBytes($e.SnapshotPath))
                        $actions += [ordered]@{ file = $e.Name; action = 'restored'; before = $e.Sha256Before; now = (Get-FileSha $e.Path) }
                    } else {
                        $actions += [ordered]@{ file = $e.Name; action = 'unchanged'; sha256 = $current }
                    }
                } elseif (Test-Path -LiteralPath $e.Path) {
                    if ($e.Name -eq 'redstonerender.properties' -and $legacyExisted) {
                        Remove-Item -LiteralPath $e.Path -Force
                        $actions += [ordered]@{ file = $e.Name; action = 'removed (created by legacy migration during the run)' }
                    } else {
                        $actions += [ordered]@{ file = $e.Name; action = 'left in place (did not exist before the run)' }
                    }
                } else {
                    $actions += [ordered]@{ file = $e.Name; action = 'absent (absent before and after)' }
                }
            }
            $script:ConfigRestore = $actions
            $restored = @($actions | Where-Object { $_.action -eq 'restored' })
            Write-ParityLog ('config restore: ' + $(if ($restored.Count -gt 0) { ($restored | ForEach-Object { $_.file }) -join ', ' } else { 'no content change needed' }))
        } catch {
            Write-ParityLog ('WARN: config restore failed: ' + $_.Exception.Message)
            $script:ConfigRestore = @([ordered]@{ action = 'error'; error = $_.Exception.Message })
            if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
            if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
        }
    }

    if ($script:HeartbeatJob) {
        try {
            Stop-Job -Job $script:HeartbeatJob -ErrorAction SilentlyContinue
            Remove-Job -Job $script:HeartbeatJob -Force -ErrorAction SilentlyContinue
        } catch { }
        $script:HeartbeatJob = $null
    }

    if ($script:LeaseId) {
        try {
            $st = Invoke-FactoryJson 'lease-status-release' @('lease', 'status', '--kind', 'client')
            $cur = $null
            if ($st.Json -and $st.Json.leases) { $cur = $st.Json.leases.client }
            if ($cur -and $cur.held -and [string]$cur.leaseId -eq $script:LeaseId) {
                $rel = Invoke-FactoryJson 'lease-release' @('lease', 'release', '--kind', 'client', '--id', $script:LeaseId)
                if ($rel.Exit -ne 0 -or -not $rel.Json -or -not $rel.Json.released) {
                    $relError = Get-FactoryError $rel ('exit ' + $rel.Exit)
                    $script:LeaseRelease = [ordered]@{ released = $false; error = $relError }
                    if ($relError -like '*mismatch*' -or $relError -like '*not owner*') {
                        # Lost a release race: the lease now belongs to another
                        # owner, which is a consistent factory state, not a
                        # release failure of this run.
                        Write-ParityLog ('lease     : replaced by another owner before release (' + $relError + ')')
                    } else {
                        Write-ParityLog ('WARN: client lease release failed: ' + $relError)
                        if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
                        if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
                    }
                } else {
                    $script:LeaseRelease = [ordered]@{ released = $true; leaseId = $script:LeaseId }
                    Write-ParityLog ('lease     : client ' + $script:LeaseId.Substring(0, 8) + ' released')
                }
            } else {
                $script:LeaseRelease = [ordered]@{ released = $false; reason = 'lease no longer held by this run (released or replaced)' }
                Write-ParityLog ('lease     : client lease no longer held by this run; nothing to release')
            }
        } catch {
            Write-ParityLog ('WARN: lease release failed: ' + $_.Exception.Message)
            $script:LeaseRelease = [ordered]@{ released = $false; error = $_.Exception.Message }
            if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
            if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
        }
    }
}

# ---------------------------------------------------------------------------
# Evidence + verdict
# ---------------------------------------------------------------------------
if ($script:EvidenceReady) {
    try {
        $resultRows = @()
        foreach ($cr in $script:CaseResults) {
            $cppRun = $cr.runs.cpp
            $rustRun = $cr.runs.rust
            $resultRows += [ordered]@{
                id = $cr.id
                scenario = $cr.scenario
                scenarioId = $cr.scenarioId
                kind = $cr.kind
                gate = $cr.gate
                overrides = $cr.overrides
                thresholds = $cr.thresholds
                expectedConfig = $cr.expectedConfig
                pass = $cr.pass
                measurementValid = [bool]$cr.measurementValid
                failedMetrics = @($cr.failedMetrics)
                parity = $cr.parity
                settle = $cr.settle
                runs = [ordered]@{
                    cpp = [ordered]@{
                        tag = $cppRun.tag
                        benchExit = $cppRun.benchExit
                        durationSec = $cppRun.durationSec
                        jsonl = $cppRun.jsonlPath
                        benchLog = $cppRun.stdoutPath
                        fps = $cppRun.row.fps
                        fpsValid = $cppRun.row.fpsValid
                        camPose = $cppRun.row.camPose
                        poseRequested = $cppRun.row.poseRequested
                        worldTime = $cppRun.row.worldTime
                        sunDeg = $cppRun.row.sunDeg
                        rt = $cppRun.row.rt
                        dllSha256 = $cppRun.row.build.dllSha256
                        jarSha256 = $cppRun.row.build.jarSha256
                        capturePng = $cppRun.captureEvidence
                        capturePngSource = $cppRun.capturePng
                        effectiveConfig = $cppRun.row.effectiveConfig
                        settle = $cr.settle.cpp
                        scene = $cppRun.row.scene
                        warnings = @(Get-List $cppRun.row.warnings)
                    }
                    rust = [ordered]@{
                        tag = $rustRun.tag
                        benchExit = $rustRun.benchExit
                        durationSec = $rustRun.durationSec
                        jsonl = $rustRun.jsonlPath
                        benchLog = $rustRun.stdoutPath
                        fps = $rustRun.row.fps
                        fpsValid = $rustRun.row.fpsValid
                        camPose = $rustRun.row.camPose
                        poseRequested = $rustRun.row.poseRequested
                        worldTime = $rustRun.row.worldTime
                        sunDeg = $rustRun.row.sunDeg
                        rt = $rustRun.row.rt
                        dllSha256 = $rustRun.row.build.dllSha256
                        jarSha256 = $rustRun.row.build.jarSha256
                        capturePng = $rustRun.captureEvidence
                        capturePngSource = $rustRun.capturePng
                        effectiveConfig = $rustRun.row.effectiveConfig
                        settle = $cr.settle.rust
                        scene = $rustRun.row.scene
                        warnings = @(Get-List $rustRun.row.warnings)
                    }
                }
            }
        }
        $manifest = [ordered]@{
            schema = 'parity-gate/1'
            runId = $script:RunId
            dryRun = $false
            startedAt = $script:StartedAt.ToString('o')
            finishedAt = (Get-Date).ToUniversalTime().ToString('o')
            repo = $script:Repo
            git = (Get-GitProvenance $script:Repo)
            instance = $script:Instance
            userInstance = $script:UserInstance
            stateFile = $script:ClientStateFile
            python = $script:PyExe
            lease = [ordered]@{
                kind = 'client'
                leaseId = $script:LeaseId
                owner = $script:LeaseOwner
                ttlSec = $LeaseTtlSec
                released = $(if ($script:LeaseRelease) { $script:LeaseRelease.released } else { $false })
                detail = $script:LeaseRelease
            }
            inputs = [ordered]@{
                cpp = (Get-FileInfo $script:CppDll)
                rust = (Get-FileInfo $script:RustDll)
                javaJar = (Get-FileInfo $javaJar.FullName)
                offlineTemplate = $offlineTemplate
                settleMode = 'stable'
                benchScript = (Get-FileInfo (Join-Path $PSScriptRoot 'bench.ps1'))
                factoryClient = (Get-FileInfo (Join-Path $PSScriptRoot 'factory-client.ps1'))
                parityCompare = (Get-FileInfo $script:CompareScript)
                scenarios = @($script:SelectedCaseDefs | ForEach-Object { [ordered]@{ id = $_.CaseId; path = $_.ScenarioPath; sha256 = (Get-FileSha $_.ScenarioPath) } })
            }
            cases = $resultRows
            cleanup = [ordered]@{
                clientStop = $script:ClientStop
                configRestore = @($script:ConfigRestore)
                leaseRelease = $script:LeaseRelease
            }
            verdict = $script:Verdict
            failedMetrics = @($script:FailedMetrics)
            settleInvalid = @($script:SettleInvalid)
            refusalReason = $script:RefusalReason
            internalError = $script:InternalError
        }
        $manifestPath = Join-Path $script:EvidenceDir 'manifest.json'
        Write-Utf8NoBom $manifestPath (($manifest | ConvertTo-Json -Depth 20) + "`n")

        $summary = New-Object System.Collections.Generic.List[string]
        $summary.Add('parity-gate ' + $script:RunId)
        $summary.Add('started : ' + $script:StartedAt.ToString('o'))
        $summary.Add('repo    : ' + $script:Repo + '  ' + (Get-GitSummary $script:Repo))
        $summary.Add('instance: ' + $script:Instance)
        $summary.Add('verdict : ' + $script:Verdict.ToUpperInvariant())
        $summary.Add('')
        foreach ($cr in $script:CaseResults) {
            $label = 'INFO'
            if (-not $cr.measurementValid) { $label = 'INVALID' }
            elseif ($cr.gate -and $cr.pass) { $label = 'PASS' }
            elseif ($cr.gate) { $label = 'FAIL' }
            $line = '[' + $label + '] ' + $cr.id
            if ($cr.parity -and $cr.parity.metrics) {
                $wr = $cr.parity.metrics.wallRoi
                $wh = $cr.parity.metrics.whole
                $line += (Format-Invariant '  wall PSNR {0:N2} dB MAE {1:N6} | whole {2:N2} dB | sky {3:N2} dB' @(
                            [double]$wr.psnr, [double]$wr.mae, [double]$wh.psnr,
                            [double]$cr.parity.metrics.skyWaterRoi.psnr))
                if ($cr.gate) {
                    $line += (Format-Invariant '  (gate >= {0:N2} dB, MAE <= {1:N6})' @([double]$cr.thresholds.minWallPsnr, [double]$cr.thresholds.maxWallMae))
                } else {
                    $line += '  (informational)'
                }
            }
            $summary.Add($line)
            foreach ($fm in @($cr.failedMetrics)) { $summary.Add('       ' + $fm) }
            if ($cr.settle) {
                $settleBits = @()
                foreach ($b in @('cpp', 'rust')) {
                    $sb = $cr.settle[$b]
                    $settleBits += ($b + ' settled=' + [string]$sb.settled + ' timedOut=' + [string]$sb.timedOut +
                        ' checks=' + [string]$sb.checks +
                        ' sampleDelta=' + $(if (Test-CounterDeltaZero $sb.sampleDelta) { 'clean' } else { 'moved' }) +
                        ' captureDelta=' + $(if ($sb.captureDeltaClean) { 'clean' } else { 'moved' }))
                }
                $summary.Add('       settle: ' + ($settleBits -join '; '))
            }
        }
        if ($script:FailedMetrics.Count -gt 0) {
            $summary.Add('')
            $summary.Add('failed metrics:')
            foreach ($fm in $script:FailedMetrics) { $summary.Add('  - ' + $fm) }
        }
        if ($script:RefusalReason) { $summary.Add(''); $summary.Add('reason: ' + $script:RefusalReason) }
        if ($script:InternalError) { $summary.Add(''); $summary.Add('error: ' + $script:InternalError) }
        $summary.Add('')
        $summary.Add('artifacts: ' + $script:EvidenceDir)
        Write-Utf8NoBom (Join-Path $script:EvidenceDir 'summary.txt') (($summary -join "`r`n") + "`r`n")
        Write-ParityLog ''
        Write-ParityLog ('evidence  : ' + $script:EvidenceDir)
    } catch {
        Write-ParityLog ('WARN: could not write evidence manifest: ' + $_.Exception.Message)
        if ($script:ExitCode -eq $script:EXIT_PASS) { $script:ExitCode = $script:EXIT_INTERNAL }
        if ($script:Verdict -eq 'pass') { $script:Verdict = 'error' }
    }
}

try {
    Remove-Item -LiteralPath $script:TmpDir -Recurse -Force -ErrorAction SilentlyContinue
} catch { }

Write-ParityLog ''
if ($script:Verdict -eq 'gate-fail') {
    Write-ParityLog ('PARITY RESULT: FAIL (' + $script:FailedMetrics.Count + ' failed metric(s))')
    foreach ($fm in $script:FailedMetrics) { Write-ParityLog ('  - ' + $fm) }
} elseif ($script:Verdict -eq 'pass') {
    Write-ParityLog ('PARITY RESULT: PASS (' + $script:CaseResults.Count + ' case(s))')
} elseif ($script:Verdict -eq 'refused') {
    Write-ParityLog ('PARITY RESULT: REFUSED - ' + $script:RefusalReason)
} elseif ($script:Verdict -eq 'partial') {
    if ($script:SettleInvalid.Count -gt 0) {
        Write-ParityLog ('PARITY RESULT: PARTIAL - parity NOT claimed (' + $script:SettleInvalid.Count + ' stable-settle issue(s))')
        foreach ($fm in $script:SettleInvalid) { Write-ParityLog ('  - ' + $fm) }
    }
    if ($script:RefusalReason) { Write-ParityLog ('PARITY RESULT: PARTIAL - ' + $script:RefusalReason) }
    if ($script:SettleInvalid.Count -eq 0 -and -not $script:RefusalReason) { Write-ParityLog 'PARITY RESULT: PARTIAL' }
} else {
    Write-ParityLog ('PARITY RESULT: ERROR - ' + $script:InternalError)
}
exit $script:ExitCode
