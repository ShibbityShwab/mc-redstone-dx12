# Builds and runs the HDR10 presentation harness against the SHIPPED blit HLSL
# (dx12_blit_shaders.h, the same text dx12_device.cpp compiles) on real hardware.
#
#   powershell -ExecutionPolicy Bypass -File native/tests/build-and-run-hdr-swapchain.ps1
#   powershell -ExecutionPolicy Bypass -File native/tests/build-and-run-hdr-swapchain.ps1 -PaperWhite 203
#   powershell -ExecutionPolicy Bypass -File native/tests/build-and-run-hdr-swapchain.ps1 -NoSwapchain
param(
    [string]$PaperWhite = '203',
    [switch]$NoSwapchain
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$src  = Join-Path (Split-Path -Parent $here) 'src'
$out  = Join-Path $here 'out'
New-Item -ItemType Directory -Force -Path $out | Out-Null

$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
if (-not (Test-Path -LiteralPath $vcvars)) {
    $vcvars = 'C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
}
if (-not (Test-Path -LiteralPath $vcvars)) {
    Write-Output "BUILD FAILED: vcvarsall.bat not found (MSVC 2022 Build Tools)"
    exit 1
}

$exe      = Join-Path $out 'hdr_swapchain_harness.exe'
$harness  = Join-Path $here 'hdr_swapchain_harness.cpp'
$hdr      = Join-Path $src  'dx12_hdr.cpp'
$diag     = Join-Path $src  'dx12_diag_log.cpp'

$cmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /I"{1}" ' +
       '/Fe:"{2}" "{3}" "{4}" "{5}" /link d3d12.lib dxgi.lib d3dcompiler.lib user32.lib 2>&1'
$cmd = $cmd -f $vcvars, $src, $exe, $harness, $hdr, $diag

$build = cmd /c $cmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}

Write-Output "--- harness output ---"
if ($NoSwapchain) {
    & $exe $PaperWhite '--no-swapchain'
} else {
    & $exe $PaperWhite
}
exit $LASTEXITCODE
