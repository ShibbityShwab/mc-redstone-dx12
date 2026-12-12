# Builds the no-JVM dx12host loader and runs the standalone GPU self-tests
# against the REAL dx12_mc.dll. No JVM, no Minecraft client, own D3D12 device.
#
#   powershell -File native\tests\build-and-run-dx12host.ps1 -RepoRoot <repo>
#   powershell -File native\tests\build-and-run-dx12host.ps1 -RepoRoot <repo> `
#       -WorkDir factory\runs\RUN-x\dx12host -FsrDllDir <instance>\.minecraft\dx12mod
#
# Contract (factory classifier reads it):
#   one line `TEST <id>: PASS|FAIL export=... exit=... ms=... workDir=...`
#   for dxr / fsr4 / rtdenoise / nrcgi, then `CHECK RESULT: PASS|FAIL`.
#
# Measured facts (2026-12-12) that this script depends on:
#  * Process teardown after a successful export can crash (dxr exits 2170, the
#    rtDenoise and nrcGi exports fail-fast 0xC0000409) even though the export
#    printed PASS. Classify on the PASS line, NOT on the process exit code.
#  * FSR-dependent exports need the signed AMD DLLs discoverable. DX12_FSR4_DLL_DIR
#    pins FSR4 + RayRegen and DX12_NRC_DLL_DIR pins NRC; without them a system32
#    amd_fidelityfx_dx12.dll can be loaded silently and fsr4 reports
#    provider='(unknown)' instead of '4.1.2'.
#  * Cold first runs can spend ~20 s compiling NRC/FFX pipelines on a worker
#    thread; -TimeoutSec default covers that.
#  * A separate WorkDir per run keeps dll-diag.log and the PGM/PPM dumps from
#    mixing between runs.
param(
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [string]$OutDir = '',
    [string]$WorkDir = '',
    [string]$FsrDllDir = '',
    [string]$DllPath = '',
    [int]$TimeoutSec = 300
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path $RepoRoot).Path
if (-not $OutDir) { $OutDir = Join-Path $repo 'native\tests\out' }
if (-not $WorkDir) { $WorkDir = Join-Path $OutDir 'dx12host-work' }
if (-not $FsrDllDir) {
    if ($env:DX12_FSR_DLL_DIR) {
        $FsrDllDir = $env:DX12_FSR_DLL_DIR
    } else {
        $FsrDllDir = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4-factory\.minecraft\dx12mod'
    }
}
if (-not $DllPath) { $DllPath = Join-Path $repo 'native\build-native\bin\dx12_mc.dll' }
New-Item -ItemType Directory -Force -Path $OutDir, $WorkDir | Out-Null

$vcvars = if ($env:DX12_VCVARS) { $env:DX12_VCVARS }
    else { 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat' }
$exe = Join-Path $OutDir 'dx12host.exe'
$src = Join-Path $repo 'native\tools\dx12host.cpp'
$buildCmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" 2>&1' -f `
    $vcvars, $exe, $src
$build = cmd /c $buildCmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}
if (-not (Test-Path -LiteralPath $DllPath)) {
    # Self-sufficient from a clean candidate checkout (verifier lanes): build the
    # DLL once with the repo's normal script. Toolchain paths come from the
    # factory env (DX12_JDK_HOME / DX12_NGX_ROOT / DX12_CMAKE / DX12_NINJA).
    Write-Output ("note: dx12_mc.dll missing at {0}; building native first" -f $DllPath)
    $nativeScript = Join-Path $repo 'scripts\build-native-26.4.ps1'
    $buildOut = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $nativeScript -RepoRoot $repo 2>&1
    $buildRc = $LASTEXITCODE
    $buildOut | Select-Object -Last 12 | ForEach-Object { Write-Output ("  " + [string]$_) }
    if ($buildRc -ne 0 -or -not (Test-Path -LiteralPath $DllPath)) {
        Write-Output "CHECK RESULT: FAIL (missing $DllPath; run scripts\build-native-26.4.ps1)"
        exit 1
    }
}
if (-not (Test-Path -LiteralPath $FsrDllDir)) {
    Write-Output ("note: FSR DLL dir missing ({0}); FSR4/RayRegen/NRC tests will report FAIL" -f $FsrDllDir)
}

$env:DX12_WORKSPACE = $WorkDir
$env:DX12_FSR4_DLL_DIR = $FsrDllDir
$env:DX12_NRC_DLL_DIR = $FsrDllDir

# id -> regex that must appear on the export's own summary line.
$tests = [ordered]@{
    dxr       = @{ export = 'dxrSmokeTestStandalone';       pattern = '\[dxr-standalone\] DXR smoke: PASS' }
    fsr4      = @{ export = 'fsr4SmokeTestStandalone';      pattern = '\[fsr4-standalone\] FSR4 smoke: PASS.*provider=''4\.1\.2''' }
    rtdenoise = @{ export = 'rtDenoiseSmokeTestStandalone'; pattern = '\[rt-denoise-standalone\] RayRegen smoke: PASS' }
    nrcgi     = @{ export = 'nrcGiSelfTestStandalone';      pattern = '\[nrc-gi-standalone\] PASS:' }
}
$rows = @()
$allPass = $true
$deadline = (Get-Date).AddSeconds($TimeoutSec)
foreach ($id in $tests.Keys) {
    $t = $tests[$id]
    $outFile = Join-Path $WorkDir ("{0}.log" -f $id)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    # Run through cmd.exe so native stderr is not turned into a PowerShell
    # NativeCommandError (the DLL logs to stderr; $ErrorActionPreference=Stop).
    $child = '"{0}" "{1}" {2} 2>&1' -f $exe, $DllPath, $t.export
    $out = @(cmd /c $child | ForEach-Object { $_.ToString() })
    $code = $LASTEXITCODE
    $sw.Stop()
    $out | Set-Content -Path $outFile -Encoding UTF8
    $match = @($out | Where-Object { $_ -match $t.pattern }) | Select-Object -First 1
    $ok = [bool]$match
    if (-not $ok) { $allPass = $false }
    $status = if ($ok) { 'PASS' } else { 'FAIL' }
    Write-Output ("TEST {0}: {1} export={2} exit={3} ms={4} workDir={5}" -f `
        $id, $status, $t.export, $code, $sw.ElapsedMilliseconds, $WorkDir)
    if ($match) { Write-Output ("  evidence: " + $match.Trim()) }
    $rows += [pscustomobject]@{ id = $id; export = $t.export; status = $status;
        exitCode = $code; durationMs = $sw.ElapsedMilliseconds; log = $outFile }
    if ((Get-Date) -gt $deadline) {
        Write-Output ("CHECK RESULT: FAIL (exceeded {0}s before {1})" -f $TimeoutSec, $id)
        exit 1
    }
}
$sensorJson = $rows | ConvertTo-Json -Depth 3
[IO.File]::WriteAllText((Join-Path $WorkDir 'dx12host-sensor.json'), $sensorJson,
    (New-Object System.Text.UTF8Encoding($false)))
if ($allPass) { Write-Output 'CHECK RESULT: PASS' } else { Write-Output 'CHECK RESULT: FAIL' }
exit ([int](-not $allPass))
