# Builds and runs the sun-cone RT shadow harness against the REAL authored HLSL
# (compiled by dxc at run time, same arguments as the in-game path) and the OLD
# embedded DXIL blob, on hardware DXR.
#
#   powershell -ExecutionPolicy Bypass -File dx12native\native\tests\build-and-run-sun-cone.ps1
#   powershell -ExecutionPolicy Bypass -File dx12native\native\tests\build-and-run-sun-cone.ps1 4 0
param(
    [string]$Samples = '2',
    [string]$AngleDeg = '1.5'
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$out  = Join-Path $here 'out'
New-Item -ItemType Directory -Force -Path $out | Out-Null

$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
$exe = Join-Path $out 'rt_sun_cone_harness.exe'

$cmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" /link d3d12.lib dxgi.lib 2>&1' -f `
    $vcvars, $exe, (Join-Path $here 'rt_sun_cone_harness.cpp')
$build = cmd /c $cmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}
Write-Output "--- harness output ---"
& $exe $Samples $AngleDeg
exit $LASTEXITCODE
