# Builds the Rust native renderer (renderer/ -> renderer\out\dx12_mc.dll).
#
#   .\scripts\build-renderer.ps1
#   .\scripts\build-renderer.ps1 -Clean
#   .\scripts\build-renderer.ps1 -RepoRoot C:\repo -VcVars <vcvars64.bat>
#
# The MSVC environment is resolved through scripts\common.ps1 (the same vcvars resolution the
# other scripts use), because the Windows linker needs the MSVC/Windows SDK LIB/INCLUDE
# variables even when cargo drives the link.
param(
    [string]$RepoRoot = '',
    [string]$VcVars = '',
    [switch]$Clean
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

if ($Clean) {
    & $cargo clean --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$locked = if (Test-Path (Join-Path $renderer 'Cargo.lock')) { ' --locked' } else { '' }
$buildLog = Join-Path $renderer 'build-out.log'
$cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $renderer + '" && "' + $cargo +
    '" build --release' + $locked + ' --manifest-path "' + $manifest + '" > "' + $buildLog + '" 2>&1'
& cmd.exe /d /c $cmdLine
$rc = $LASTEXITCODE
$out = Get-Content -LiteralPath $buildLog -ErrorAction SilentlyContinue

$out | ForEach-Object {
    $line = [string]$_
    if ($line -match 'error|warning|Compiling redstone|Finished') { Write-Host ("  " + $line) }
}
Write-Output ("cargo exit: {0}" -f $rc)
if ($rc -ne 0) {
    $out | Select-Object -Last 40
    exit $rc
}

$built = Join-Path $renderer 'target\release\redstone_native.dll'
if (-not (Test-Path -LiteralPath $built)) {
    throw "cargo produced no redstone_native.dll at $built"
}
$outDir = Join-Path $renderer 'out'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$dll = Join-Path $outDir 'dx12_mc.dll'
Copy-Item -LiteralPath $built -Destination $dll -Force
$pdb = Join-Path $renderer 'target\release\redstone_native.pdb'
if (Test-Path -LiteralPath $pdb) {
    Copy-Item -LiteralPath $pdb -Destination (Join-Path $outDir 'dx12_mc.pdb') -Force
}
$fi = Get-Item -LiteralPath $dll
Write-Output ("dx12_mc.dll: {0} bytes  {1}  sha256={2}" -f `
        $fi.Length, $fi.LastWriteTime, (Get-Dx12ShortHash $fi.FullName))
