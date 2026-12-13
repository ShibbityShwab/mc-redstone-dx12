# build-and-run-pix-capture.ps1 - factory PIX GPU-capture sensor.
#
# PIX GPU captures are Present-delimited and pixtool has no daemon: a capture
# must be launched and taken in ONE pixtool invocation, and the target must be
# launched by pixtool (attach + take-capture is refused with PIXTOOL17 for a
# process not launched for GPU capture; measured 2026-12-12). The sensor
# therefore launches the committed Present-capable fixture
# native/tools/pix_present_test.cpp through pixtool and captures one frame.
#
#   powershell -File native/tests/build-and-run-pix-capture.ps1 -RepoRoot <repo>
#   ... -WorkDir factory\runs\RUN-x\pix
#
# Contract (factory classifier reads it):
#   `TEST pix-capture: PASS|FAIL exit=... wpix=<path> (<n>B) png=<path> (<n>B)`
#   then `CHECK RESULT: PASS|FAIL`, or `CHECK RESULT: SKIP (pixtool not installed)`.
# Classification is on the artifacts, not the exit code: even the control run
# exits non-zero when the optional save-event-list analysis is refused.
# save-event-list/counters additionally need Windows Developer Mode
# (E_PIX_FEATURE_REQUIRES_DEVELOPER_MODE); that is not gated here.
param(
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [string]$OutDir = '',
    [string]$WorkDir = '',
    [string]$Pixtool = '',
    [int]$TimeoutSec = 120
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path $RepoRoot).Path
if (-not $OutDir) { $OutDir = Join-Path $repo 'native\tests\out' }
if (-not $WorkDir) { $WorkDir = Join-Path $OutDir 'pix-capture' }
New-Item -ItemType Directory -Force -Path $OutDir, $WorkDir | Out-Null

if (-not $Pixtool) { $Pixtool = $env:DX12_PIXTOOL }
if (-not $Pixtool) {
    $hits = @(Get-ChildItem 'C:\Program Files\Microsoft PIX' -Directory -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending |
        ForEach-Object { Join-Path $_.FullName 'pixtool.exe' } |
        Where-Object { Test-Path -LiteralPath $_ })
    if ($hits.Count -gt 0) { $Pixtool = $hits[0] }
}
if (-not $Pixtool -or -not (Test-Path -LiteralPath $Pixtool)) {
    Write-Output 'CHECK RESULT: SKIP (pixtool not installed)'
    exit 0
}

$vcvars = if ($env:DX12_VCVARS) { $env:DX12_VCVARS }
    else { 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat' }
$exe = Join-Path $OutDir 'pix_present_test.exe'
$src = Join-Path $repo 'native\tools\pix_present_test.cpp'
$buildCmd = 'call "{0}" x64 >nul && cl /nologo /std:c++17 /EHsc /O2 /utf-8 /W3 /Fe:"{1}" "{2}" /link d3d12.lib dxgi.lib user32.lib gdi32.lib 2>&1' -f `
    $vcvars, $exe, $src
$build = cmd /c $buildCmd
$build | ForEach-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $exe)) {
    Write-Output "BUILD FAILED (exit $LASTEXITCODE)"
    exit 1
}

$wpix = Join-Path $WorkDir 'pix-sensor.wpix'
$png = Join-Path $WorkDir 'pix-sensor.png'
$outLog = Join-Path $WorkDir 'pixtool.stdout.log'
$errLog = Join-Path $WorkDir 'pixtool.stderr.log'
$traceLog = Join-Path $WorkDir 'pixtool.log'
foreach ($p in @($wpix, $png, $outLog, $errLog, $traceLog)) {
    Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
}

# One pixtool session: launch the Present fixture, capture one Present-delimited
# frame, save the WPIX and the capture screenshot. `--working-directory` keeps
# any dumps in the run work dir.
$pixArgs = @(
    ('--output=trace'),
    ('--log-file=' + $traceLog),
    'launch', $exe,
    ('--working-directory=' + $WorkDir),
    'set-gpu-capture-parameters', '--frames=1',
    'take-capture',
    'save-capture', $wpix,
    'save-screenshot', $png
)
$p = Start-Process -FilePath $Pixtool -ArgumentList $pixArgs -NoNewWindow -Wait -PassThru `
    -RedirectStandardOutput $outLog -RedirectStandardError $errLog
$pixRc = $p.ExitCode

$wpixSize = if (Test-Path -LiteralPath $wpix) { (Get-Item -LiteralPath $wpix).Length } else { 0 }
$pngSize = if (Test-Path -LiteralPath $png) { (Get-Item -LiteralPath $png).Length } else { 0 }
# A frame capture of this fixture is ~320 KB; require a real capture, not an
# empty/mis-parsed file. The screenshot is small but must exist.
$wpixOk = $wpixSize -gt 102400
$pngOk = $pngSize -gt 0
if ($wpixOk -and $pngOk) {
    Write-Output ("TEST pix-capture: PASS exit={0} wpix={1} ({2}B) png={3} ({4}B)" -f `
        $pixRc, $wpix, $wpixSize, $png, $pngSize)
    Write-Output ("note: save-event-list is not gated (requires Windows Developer Mode, E_PIX_FEATURE_REQUIRES_DEVELOPER_MODE)")
    Write-Output 'CHECK RESULT: PASS'
    exit 0
}
Write-Output ("TEST pix-capture: FAIL exit={0} wpixSize={1} pngSize={2} workDir={3}" -f `
    $pixRc, $wpixSize, $pngSize, $WorkDir)
if (Test-Path -LiteralPath $traceLog) {
    Get-Content -LiteralPath $traceLog -Tail 20 | ForEach-Object { Write-Output ("  " + $_) }
}
Write-Output 'CHECK RESULT: FAIL'
exit 1
