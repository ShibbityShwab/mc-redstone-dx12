# Builds and runs the Frame Generation probe host against the freshly built
# dx12_mc.dll, with strategy 6 = HDR10 (R10G10B10A2 + PQ + FFX HDR context flag
# + PQ dispatch + PQ HUD composite). No JVM / no Minecraft.
#
#   powershell -ExecutionPolicy Bypass -File native/tests/build-and-run-fg-hdr-probe.ps1
#   powershell -ExecutionPolicy Bypass -File native/tests/build-and-run-fg-hdr-probe.ps1 -Strategy 5
param(
    [string]$Strategy = '6'
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$nativeRoot = Split-Path -Parent $here
$repo = Split-Path -Parent $nativeRoot
$out = Join-Path $here 'out/fg_hdr_probe'
New-Item -ItemType Directory -Force -Path $out | Out-Null

$dll = Join-Path $nativeRoot 'build-native/bin/dx12_mc.dll'
if (-not (Test-Path -LiteralPath $dll)) {
    Write-Output "BUILD FAILED: $dll not found (run scripts/build-native-26.4.ps1 first)"
    exit 1
}

$vcvars = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
if (-not (Test-Path -LiteralPath $vcvars)) {
    $vcvars = 'C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat'
}
if (-not (Test-Path -LiteralPath $vcvars)) {
    Write-Output "BUILD FAILED: vcvarsall.bat not found (MSVC 2022 Build Tools)"
    exit 1
}

$exe = Join-Path $out 'fg_probe_host.exe'
$src = Join-Path $here 'fg_probe_host/main.cpp'
$cmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" ' +
       '/link user32.lib 2>&1'
$cmd = $cmd -f $vcvars, $exe, $src
$build = cmd /c $cmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}

# Stage the DLLs the probe needs next to the host.
Copy-Item -LiteralPath $dll -Destination (Join-Path $out 'dx12_mc.dll') -Force
$fgDllNames = @(
    'amd_fidelityfx_framegeneration_dx12.dll',
    'amd_fidelityfx_loader_dx12.dll'
)
$fgDllDirs = @(
    (Join-Path $env:USERPROFILE 'Documents/deepseek-harness/default-workspace/dx12native/build-native/fg_host'),
    'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\dx12native\build-native\fg_host',
    'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\tools\fsr-sdk-2.4'
)
if ($env:DX12_FG_DLL_DIR) { $fgDllDirs = @($env:DX12_FG_DLL_DIR) + $fgDllDirs }
foreach ($name in $fgDllNames) {
    if (Test-Path -LiteralPath (Join-Path $out $name)) { continue }
    foreach ($dir in $fgDllDirs) {
        $candidate = Join-Path $dir $name
        if (Test-Path -LiteralPath $candidate) {
            Copy-Item -LiteralPath $candidate -Destination (Join-Path $out $name) -Force
            break
        }
    }
}

$env:DX12_FG_DLL_DIR = $out
$env:DX12_WORKSPACE = $out
Write-Output "--- probe output (strategy $Strategy) ---"
& $exe $Strategy
$rc = $LASTEXITCODE
Write-Output "--- dll-diag.log tail ---"
$log = Join-Path $out 'dll-diag.log'
if (Test-Path -LiteralPath $log) {
    Get-Content -LiteralPath $log -Tail 40
}
exit $rc
