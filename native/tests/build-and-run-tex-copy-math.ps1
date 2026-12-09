# Builds and runs the offline texture-copy footprint harness (audit S4/S5).
#
# The harness compiles the REAL helpers extracted verbatim from
# src/dx12_device.cpp (buildBlockSizeFor/rowBytesFor/rowCountFor/alignUp64/
# packedCopyIsLegal/repackCompactRows) — no re-typed copy, no stubs.
#
#   powershell -ExecutionPolicy Bypass -File dx12native\native\tests\build-and-run-tex-copy-math.ps1
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$out  = Join-Path $here 'out'
New-Item -ItemType Directory -Force -Path $out | Out-Null

Write-Output "--- extracting helpers from dx12_device.cpp ---"
python (Join-Path $here 'extract-tex-copy-math.py')
if ($LASTEXITCODE -ne 0) { Write-Output "EXTRACT FAILED (exit $LASTEXITCODE)"; exit 1 }

$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
$exe = Join-Path $out 'tex_copy_math_test.exe'
$cmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" 2>&1' -f `
    $vcvars, $exe, (Join-Path $here 'tex_copy_math_test.cpp')
$build = cmd /c $cmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}
Write-Output "--- harness output ---"
& $exe
exit $LASTEXITCODE
