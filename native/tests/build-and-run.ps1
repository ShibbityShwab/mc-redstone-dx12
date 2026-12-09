# Builds and runs the off-box motion-metric harness against the REAL
# rt_motion_policy.cpp (no copy, no stubs).
#
#   powershell -ExecutionPolicy Bypass -File dx12native\native\tests\build-and-run.ps1
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$src  = Split-Path -Parent $here
$out  = Join-Path $here 'out'
New-Item -ItemType Directory -Force -Path $out | Out-Null

$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
$exe = Join-Path $out 'rt_motion_harness.exe'

$cmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" "{3}" 2>&1' -f `
    $vcvars, $exe, (Join-Path $here 'rt_motion_harness.cpp'), (Join-Path $src 'src\rt_motion_policy.cpp')
$build = cmd /c $cmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}
Write-Output "--- harness output ---"
& $exe
exit $LASTEXITCODE
