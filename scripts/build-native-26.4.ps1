# Builds dx12native (dx12_mc.dll) for the 26.4 client and copies it to dx12native\out.
# Usage: .\build-native-26.4.ps1
# Needs the MSVC x64 environment (vcvars64) because cl.exe is invoked by absolute path
# from the ninja file but still resolves the CRT/SDK headers from INCLUDE/LIB.
param([switch]$Clean)
$ErrorActionPreference = 'Stop'
$ws = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace'
$build = Join-Path $ws 'dx12native\build-native'
$cmake = Join-Path $ws 'tools\cmake\cmake-4.5.1-windows-x86_64\bin\cmake.exe'
$ninja = Join-Path $ws 'tools\ninja\ninja.exe'
$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'

if (-not (Test-Path $vcvars)) { throw "vcvars64.bat not found: $vcvars" }
if ($Clean) { & $cmake --build $build --target clean }

$cmd = 'call "{0}" >nul 2>&1 && "{1}" -C "{2}"' -f $vcvars, $cmake, $build
$out = & cmd.exe /c $cmd 2>&1
$rc = $LASTEXITCODE
$out | ForEach-Object { if ($_ -match 'error|FAILED') { "  $_" } }
Write-Output ("ninja exit: {0}" -f $rc)
if ($rc -ne 0) {
    $out | Select-Object -Last 25
    exit $rc
}

$dll = Join-Path $build 'bin\dx12_mc.dll'
if (-not (Test-Path $dll)) { throw "build produced no dx12_mc.dll" }
Copy-Item $dll (Join-Path $ws 'dx12native\out\dx12_mc.dll') -Force
$fi = Get-Item (Join-Path $ws 'dx12native\out\dx12_mc.dll')
Write-Output ("dx12_mc.dll: {0} bytes  {1}" -f $fi.Length, $fi.LastWriteTime)
