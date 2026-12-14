# Runs the Rust `#[ignore]` GPU probes one cargo-test process at a time.
#
#   .\scripts\gpu-probes.ps1 -Action build
#   .\scripts\gpu-probes.ps1 -Action probe -Package redstone-gpu -TestName command_smoke_probe_requires_a_lease
#   .\scripts\gpu-probes.ps1 -Action probe -Package redstone-rt -TestTarget dxr_smoke_gpu -TestName dxr_smoke_probe_requires_a_lease
#   .\scripts\gpu-probes.ps1 -Action list
#
# The factory GPU tier (`python factory/cli.py run start --tier gpu`) owns the
# lease acquire/release, per-probe timeout and evidence collection. This script
# only prepares the MSVC environment, refuses an unleased invocation by default,
# and invokes cargo with an argument list. One probe per process is required:
# the D3D12 bridge/session state is process-global (`renderer/docs/SURFACE.md`).
#
# Every probe leaves its diagnostic files in the DX12_WORKSPACE the caller sets
# (the factory sets one directory per probe); the validation sink and DRED lines
# are what the factory classifies.
#
# Output contract for the factory classifier:
#   GPU-PROBES BUILD: PASS / GPU-PROBES PROBE: PASS / GPU-PROBES LIST: PASS
# The factory also sets DX12_DEBUG_LAYER=1, DX12_DRED=1 and a per-probe
# DX12_WORKSPACE; this wrapper does not change those switches.
param(
    [ValidateSet('build', 'probe', 'list', 'env')]
    [string]$Action = 'probe',
    [string]$RepoRoot = '',
    [string]$Package = '',
    [string]$TestTarget = '',
    [string]$TestName = '',
    [switch]$Release
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$renderer = Join-Path $repo 'renderer'
$manifest = Join-Path $renderer 'Cargo.toml'
if (-not (Test-Path -LiteralPath $manifest)) {
    throw "renderer/Cargo.toml not found at $manifest; this worktree has no Rust tree"
}

$cargoCmd = Get-Command cargo.exe -ErrorAction SilentlyContinue
if (-not $cargoCmd) {
    throw "cargo.exe not found on PATH; install Rust 1.100.0 (renderer/rust-toolchain.toml)"
}
$cargo = $cargoCmd.Source
$vcvars = Resolve-Dx12VcVars ''

# The test binaries run from renderer/target; the DSH Windows sandbox denies
# writes to the OS temp directory from there (docs/FACTORY-VERIFY-2026-12-14).
# Keep cargo's and the test harness's temp files inside the repo.
$localTmp = Join-Path $renderer '.tmp'
New-Item -ItemType Directory -Force -Path $localTmp | Out-Null
$env:TMP = $localTmp
$env:TEMP = $localTmp
$env:CARGO_TERM_COLOR = 'never'
$env:RUST_BACKTRACE = '1'

function Find-GpuProbeDxc([string]$Repo) {
    $candidates = @()
    if ($env:DX12_DXC_EXE) { $candidates += $env:DX12_DXC_EXE }
    if ($env:DX12_DXC_DIR) { $candidates += (Join-Path $env:DX12_DXC_DIR 'dxc.exe') }
    $candidates += (Join-Path $Repo 'tools\dxc\bin\x64\dxc.exe')
    $candidates += (Join-Path (Split-Path -Parent $Repo) 'tools\dxc\bin\x64\dxc.exe')
    # A swarm worktree is two levels below the legacy workspace; keep this
    # fallback so the probe lane works from .agents/worktrees and swarm trees.
    $candidates += (Join-Path (Split-Path -Parent (Split-Path -Parent $Repo)) 'tools\dxc\bin\x64\dxc.exe')
    foreach ($root in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
        if (-not $root) { continue }
        $bin = Join-Path $root 'Windows Kits\10\bin'
        if (-not (Test-Path -LiteralPath $bin)) { continue }
        $versions = @(Get-ChildItem -LiteralPath $bin -Directory -ErrorAction SilentlyContinue |
                Sort-Object Name -Descending)
        foreach ($v in $versions) {
            $candidates += (Join-Path $v.FullName 'x64\dxc.exe')
        }
    }
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    $cmd = Get-Command dxc.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return $null
}

function Find-GpuProbeFfxDir([string]$Repo) {
    $required = @(
        'amd_fidelityfx_dx12.dll',
        'amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll',
        'amd_fidelityfx_denoiser_dx12.dll',
        'amd_fidelityfx_radiancecache_dx12.dll'
    )
    $candidates = @()
    if ($env:DX12_FSR4_DLL_DIR) { $candidates += $env:DX12_FSR4_DLL_DIR }
    $candidates += (Join-Path $Repo 'renderer\out')
    if ($env:APPDATA) {
        $candidates += (Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod')
    }
    foreach ($dir in $candidates) {
        if (-not $dir -or -not (Test-Path -LiteralPath $dir)) { continue }
        $missing = @($required | Where-Object { -not (Test-Path -LiteralPath (Join-Path $dir $_)) })
        if ($missing.Count -eq 0) { return (Resolve-Path -LiteralPath $dir).Path }
    }
    return $null
}

$dxc = Find-GpuProbeDxc $repo
if ($dxc -and -not $env:DX12_DXC_EXE) { $env:DX12_DXC_EXE = $dxc }
if ($dxc -and -not $env:DX12_DXC_DIR) { $env:DX12_DXC_DIR = Split-Path -Parent $dxc }
$ffx = Find-GpuProbeFfxDir $repo
if ($ffx -and -not $env:DX12_FSR4_DLL_DIR) { $env:DX12_FSR4_DLL_DIR = $ffx }

function Assert-GpuLease([string]$Repo) {
    $gitCommon = (& git -C $Repo rev-parse --git-common-dir 2>$null)
    if ($LASTEXITCODE -ne 0 -or -not $gitCommon) {
        throw "cannot resolve the shared git directory for $Repo"
    }
    $gitCommon = ([string]$gitCommon).Trim()
    if (-not [IO.Path]::IsPathRooted($gitCommon)) {
        $gitCommon = Join-Path $Repo $gitCommon
    }
    $leasePath = Join-Path (Resolve-Path -LiteralPath $gitCommon).Path 'factory-lease-gpu.json'
    if (-not (Test-Path -LiteralPath $leasePath)) {
        throw ("GPU lease is not held. Run the factory tier that owns the lease: " +
            "python factory/cli.py run start --tier gpu --json")
    }
    $lease = Get-Content -LiteralPath $leasePath -Raw | ConvertFrom-Json
    if ($lease.kind -ne 'gpu') { throw "lease file $leasePath is not a GPU lease" }
    if (-not $lease.pid) { throw "GPU lease has no owner pid: $leasePath" }
    $proc = Get-Process -Id ([int]$lease.pid) -ErrorAction SilentlyContinue
    if (-not $proc) {
        throw ("GPU lease owner pid $($lease.pid) is not running; the lease is stale. " +
            "Acquire a new one through the factory run.")
    }
    Write-Dx12Step ("gpu lease: id=" + ([string]$lease.leaseId) + " owner=" + ([string]$lease.owner) +
        " pid=" + ([string]$lease.pid))
}

if ($Action -eq 'probe') {
    Assert-GpuLease $repo
}

if ($Action -eq 'env') {
    Write-Output ("GPU-PROBES-ENV repo={0}" -f $repo)
    Write-Output ("GPU-PROBES-ENV cargo={0}" -f $cargo)
    Write-Output ("GPU-PROBES-ENV vcvars={0}" -f $vcvars)
    Write-Output ("GPU-PROBES-ENV dxc={0}" -f ($(if ($dxc) { $dxc } else { '(missing)' })))
    Write-Output ("GPU-PROBES-ENV ffx={0}" -f ($(if ($ffx) { $ffx } else { '(missing)' })))
    exit 0
}

$cargoArgs = @('test', '--manifest-path', $manifest)
if (Test-Path -LiteralPath (Join-Path $renderer 'Cargo.lock')) {
    $cargoArgs += '--locked'
}
if ($Release) { $cargoArgs += '--release' }

switch ($Action) {
    'build' {
        $cargoArgs += @('--workspace', '--no-run')
        $label = 'GPU-PROBES BUILD'
    }
    'list' {
        $cargoArgs += @('--workspace', '--', '--ignored', '--list')
        $label = 'GPU-PROBES LIST'
    }
    'probe' {
        if (-not $Package -or -not $TestName) {
            throw "-Action probe requires -Package and -TestName"
        }
        $cargoArgs += @('-p', $Package)
        if ($TestTarget) {
            $cargoArgs += @('--test', $TestTarget)
        }
        else {
            $cargoArgs += '--lib'
        }
        $cargoArgs += @('--', '--ignored', '--exact', $TestName, '--nocapture', '--test-threads=1')
        $label = 'GPU-PROBES PROBE'
    }
    default { throw "unknown -Action $Action" }
}

Write-Dx12Step ("{0}: cargo {1}" -f $label, ($cargoArgs -join ' '))
$quoted = @($cargoArgs | ForEach-Object { '"' + [string]$_ + '"' })
$cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && "' + $cargo + '" ' + ($quoted -join ' ')
& cmd.exe /d /c $cmdLine
$rc = $LASTEXITCODE
if ($rc -eq 0) {
    Write-Output ("{0}: PASS" -f $label)
}
else {
    Write-Output ("{0}: FAIL exit={1}" -f $label, $rc)
}
exit $rc
