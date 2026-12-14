# Runs the Rust renderer's CPU test suite: `cargo test --workspace`.
#
#   .\scripts\test-renderer.ps1
#   .\scripts\test-renderer.ps1 -NoFailFast
#   .\scripts\test-renderer.ps1 -Package redstone-shaders
#
# The GPU probes in `renderer/crates/*/tests/*_gpu.rs` are `#[ignore]`d in the
# source, so this script never creates a D3D12 device, never takes a GPU lease
# and never launches a client. The MSVC environment is resolved through
# scripts\common.ps1 because Rust still links with link.exe on Windows.
param(
    [string]$RepoRoot = '',
    [string]$VcVars = '',
    [string]$Package = '',
    [switch]$NoFailFast
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$renderer = Join-Path $repo 'renderer'
$manifest = Join-Path $renderer 'Cargo.toml'
$vcvars = Resolve-Dx12VcVars $VcVars
$cargo = (Get-Command cargo.exe -ErrorAction Stop).Source

$localTmp = Join-Path $renderer '.tmp'
New-Item -ItemType Directory -Force -Path $localTmp | Out-Null
$env:TMP = $localTmp
$env:TEMP = $localTmp

Write-Dx12Step ("repo     : " + $repo)
Write-Dx12Step ("renderer : " + $renderer)
Write-Dx12Step ("vcvars   : " + $vcvars)
Write-Dx12Step ("cargo    : " + $cargo)

$locked = if (Test-Path (Join-Path $renderer 'Cargo.lock')) { ' --locked' } else { '' }
$failFast = if ($NoFailFast) { '' } else { ' --no-fail-fast' }
# `--workspace` and `-p` are both package selectors; passing both runs the whole
# workspace, so a single package must replace `--workspace` rather than add to it.
$scope = if ($Package) { ' -p ' + $Package } else { ' --workspace' }
$testLog = Join-Path $renderer 'test-out.log'
$cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $renderer + '" && "' + $cargo +
    '" test' + $scope + $locked + $failFast + ' > "' + $testLog + '" 2>&1'
& cmd.exe /d /c $cmdLine
$rc = $LASTEXITCODE
$out = Get-Content -LiteralPath $testLog -ErrorAction SilentlyContinue

$out | Where-Object { $_ -match '^\s*(test result:|running \d+ tests|error(\[|:)|FAILED|failures:)' } |
    ForEach-Object { Write-Host ("  " + $_) }
Write-Output ("cargo test exit: {0}" -f $rc)
if ($rc -ne 0) {
    $out | Select-Object -Last 80
    exit $rc
}
