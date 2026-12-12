# Builds the native renderer (dx12_mc.dll) from THIS repo's native\ tree.
#
#   .\scripts\build-native-26.4.ps1                     # configure if needed, then build
#   .\scripts\build-native-26.4.ps1 -Configure          # force a fresh CMake configure
#   .\scripts\build-native-26.4.ps1 -Clean              # ninja -t clean first
#   .\scripts\build-native-26.4.ps1 -JdkHome C:\jdk-25 -NgxRoot C:\sdk\DLSS
#
# Output: native\build-native\bin\dx12_mc.dll, also copied to native\out\dx12_mc.dll.
# Paths are resolved by scripts\common.ps1: parameter > env var > repo-relative >
# legacy layout beside the repo > clear error.
#
# Needs the MSVC x64 environment (vcvars64) because cl.exe is invoked by absolute
# path from the ninja file but still resolves the CRT/SDK headers from INCLUDE/LIB.
param(
    [string]$RepoRoot = '',
    [string]$BuildDir = '',
    [string]$JdkHome = '',
    [string]$NgxRoot = '',
    [string]$CmakeExe = '',
    [string]$NinjaExe = '',
    [string]$VcVars = '',
    [switch]$Configure,
    [switch]$Clean,
    [int]$Jobs = 0
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo     = Get-Dx12RepoRoot $RepoRoot
$native   = Join-Path $repo 'native'
$jdk      = Resolve-Dx12Jdk $JdkHome $repo
$ngx      = Resolve-Dx12Ngx $NgxRoot $repo
$cmake    = Resolve-Dx12Cmake $CmakeExe $repo
$ninja    = Resolve-Dx12Ninja $NinjaExe $repo
$vcvars   = Resolve-Dx12VcVars $VcVars
if (-not $BuildDir) { $BuildDir = Join-Path $native 'build-native' }
$BuildDir = [IO.Path]::GetFullPath($BuildDir)

Write-Dx12Step ("repo     : " + $repo)
Write-Dx12Step ("jdk      : " + $jdk)
Write-Dx12Step ("ngx      : " + $ngx)
Write-Dx12Step ("cmake    : " + $cmake)
Write-Dx12Step ("ninja    : " + $ninja)
Write-Dx12Step ("build dir: " + $BuildDir)

New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null
$needConfigure = $Configure -or -not (Test-Path (Join-Path $BuildDir 'build.ninja'))

function Quote-Cmd([string]$s) { return '"' + $s + '"' }

$jdkFwd = $jdk.Replace('\', '/')
$ngxFwd = $ngx.Replace('\', '/')
$steps = @()
if ($Clean) {
    $steps += ((Quote-Cmd $ninja) + ' -C ' + (Quote-Cmd $BuildDir) + ' -t clean')
}
if ($needConfigure) {
    $configureCmd = (Quote-Cmd $cmake) +
        ' -S ' + (Quote-Cmd $native) +
        ' -B ' + (Quote-Cmd $BuildDir) +
        ' -G Ninja' +
        ' -DCMAKE_BUILD_TYPE=Release' +
        ' -DCMAKE_EXPORT_COMPILE_COMMANDS=ON' +
        ' ' + (Quote-Cmd ("-DJAVA_HOME=" + $jdkFwd)) +
        ' ' + (Quote-Cmd ("-DNGX_ROOT=" + $ngxFwd)) +
        ' ' + (Quote-Cmd ("-DCMAKE_MAKE_PROGRAM=" + $ninja))
    $steps += $configureCmd
}
$buildCmd = (Quote-Cmd $ninja) + ' -C ' + (Quote-Cmd $BuildDir)
if ($Jobs -gt 0) { $buildCmd += (" -j " + $Jobs) }
$steps += $buildCmd

# The host %TEMP% can be ACL/AV-broken for the MSVC tools (seen 2026-12-12: cl D8050
# "failed to get command line into debug records" and link LNK1104 on lnk{GUID}.tmp,
# while the same commands work with a repo-local temp). Use one from the start so the
# build is reproducible; keep the LNK1104 retry below as a fallback.
$localTmp = Join-Path $native '.tmp'
New-Item -ItemType Directory -Force -Path $localTmp | Out-Null
$env:TMP = $localTmp
$env:TEMP = $localTmp

$cmdLine = 'call ' + (Quote-Cmd $vcvars) + ' >nul 2>&1 && ' + ($steps -join ' && ')
Write-Dx12Step ("configure: " + [string]$needConfigure)
$out = & cmd.exe /d /c $cmdLine 2>&1
$rc = $LASTEXITCODE

# Some machines cannot let the MSVC linker create its temp file under %TEMP%
# (seen here: "LINK : fatal error LNK1104: cannot open file
# C:\...\Temp\lnk{GUID}.tmp" - antivirus / ACL interference). One retry with a
# repo-local TMP/TEMP is enough and keeps the build reproducible.
if ($rc -ne 0 -and (($out | Out-String) -match 'LNK1104')) {
    $localTmp = Join-Path $native '.tmp'
    New-Item -ItemType Directory -Force -Path $localTmp | Out-Null
    Write-Dx12Step ("linker temp failed in `$env:TEMP; retrying with " + $localTmp)
    $env:TMP = $localTmp
    $env:TEMP = $localTmp
    $out = & cmd.exe /d /c $cmdLine 2>&1
    $rc = $LASTEXITCODE
    Write-Output ("ninja exit (repo-local TMP retry): {0}" -f $rc)
}

# Ninja prints the full compiler command line on every step; only surface the
# interesting lines unless the build failed.
$out | ForEach-Object {
    $line = [string]$_
    if ($line -match 'error|FAILED|warning') { Write-Host ("  " + $line) }
}
Write-Output ("ninja exit: {0}" -f $rc)
if ($rc -ne 0) {
    $out | Select-Object -Last 30
    exit $rc
}

$dll = Join-Path $BuildDir 'bin\dx12_mc.dll'
if (-not (Test-Path -LiteralPath $dll)) { throw "build produced no dx12_mc.dll at $dll" }
$outDir = Join-Path $native 'out'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
Copy-Item -LiteralPath $dll -Destination (Join-Path $outDir 'dx12_mc.dll') -Force
$fi = Get-Item -LiteralPath (Join-Path $outDir 'dx12_mc.dll')
Write-Output ("dx12_mc.dll: {0} bytes  {1}  sha256={2}" -f `
        $fi.Length, $fi.LastWriteTime, (Get-Dx12ShortHash $fi.FullName))
