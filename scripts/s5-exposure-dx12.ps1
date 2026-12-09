# s5-exposure-dx12.ps1 - task-5 leg 2, phase B: run the DX12 harness capture leg
# and LEAVE THE CLIENT IN-WORLD so the presented frame can be desktop-captured.
#
# This is one bench-v2 launch with two rows at the save's original pose, time=9000:
# the harness writes bench/matrix-<tag>-s5exp-capture.png (857x482: the render target
# BEFORE the FSR upscale) and then -KeepClient keeps the client alive. After the
# entrypoint finishes it has restored the player to the original pose and saved with
# time frozen, which is exactly the state the OpenGL leg will open from.
#
# The capture of the presented window (1280x720, after FSR + HUD composite) is done by
# a separate call to s5-window-capture.ps1, so a failed foreground/capture can be
# retried without re-running the leg. Teardown: s5-stop-client.ps1.
#
# Usage (inside a granted client window):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-exposure-dx12.ps1
param(
    [string]$Tag = 's5exp',
    [string]$Scenarios = '',
    [string]$RepoRoot = '',
    [string]$InstanceId = '',
    [string]$Python = '',
    [int]$TimeoutSec = 300,
    [int]$SaveFlushSec = 8
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances
$mc = Join-Path (Join-Path $instRoot $instance) '.minecraft'
$benchDir = Join-Path $repo 'bench'
if (-not $Scenarios) { $Scenarios = Join-Path $benchDir 'scenarios\s5-exposure-generated.json' }
if (-not (Test-Path $Scenarios)) { Write-Host ("FATAL missing scenario file: {0} (run s5-exposure-prepare.ps1 first)" -f $Scenarios); exit 2 }
if (-not $Python) { $Python = Resolve-Dx12Python '' }
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null

$jsonl = Join-Path $benchDir ("matrix-{0}.jsonl" -f $Tag)
$done = Join-Path $benchDir ("matrix-{0}.done" -f $Tag)
Remove-Item -LiteralPath $jsonl, $done -Force -ErrorAction SilentlyContinue
$benchLog = Join-Path $benchDir ("s5-exposure-{0}-bench.log" -f $Tag)

$benchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
    (Join-Path $repo 'scripts\bench-v2.ps1'), '-Mode', 'matrix', '-Scenarios', $Scenarios,
    '-Tag', $Tag, '-NoBuild', '-NoReport', '-KeepClient', '-TimeoutSec', "$TimeoutSec", '-Python', $Python)
Write-Host ('launching bench-v2 (tag {0}, KeepClient) ...' -f $Tag)
$proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $benchArgs -WorkingDirectory $repo `
    -PassThru -RedirectStandardOutput $benchLog -RedirectStandardError ($benchLog + '.err')
$proc.WaitForExit()
$exit = $proc.ExitCode
Write-Host ('bench-v2 exit: {0}' -f $exit)

$doneObj = $null
if (Test-Path -LiteralPath $done) {
    try { $doneObj = Get-Content -LiteralPath $done -Raw | ConvertFrom-Json } catch { }
}
$capturePng = Join-Path $benchDir ("matrix-{0}-s5exp-capture.png" -f $Tag)
$rows = @()
if (Test-Path -LiteralPath $jsonl) {
    foreach ($line in (Get-Content -LiteralPath $jsonl)) {
        if (-not $line.Trim()) { continue }
        try { $rows += ($line | ConvertFrom-Json) } catch { }
    }
}
if (-not $doneObj -or -not $doneObj.ok) {
    Write-Host 'FATAL: DX12 exposure matrix did not finish cleanly; see the bench log below'
    if (Test-Path $benchLog) { Get-Content $benchLog -Tail 25 }
    exit 1
}
if (-not (Test-Path $capturePng)) {
    Write-Host ('FATAL: harness capture missing: {0}' -f $capturePng)
    exit 1
}
Write-Host ('harness capture: {0} ({1} bytes)' -f $capturePng, (Get-Item $capturePng).Length)
foreach ($r in $rows) {
    Write-Host ('row {0}: fps={1} sunDeg={2} camPose={3} worldTime={4} capture={5}' -f `
            $r.id, $r.fps, $r.sunDeg, $r.camPose, $r.worldTime, $r.capture.png)
}

# The entrypoint's finishAll does restore-pose -> save-all -> done. Keep the client
# alive a few seconds so the save is flushed before the OGL copy reads it.
Write-Host ('waiting {0}s for the save to flush (client stays in-world) ...' -f $SaveFlushSec)
Start-Sleep -Seconds $SaveFlushSec
$pidDx = Get-S5JavawPid $instance
$title = ''
if ($pidDx -gt 0) {
    $p = Get-Process -Id $pidDx -ErrorAction SilentlyContinue
    if ($p) { $title = $p.MainWindowTitle }
}
$state = [ordered]@{
    schema = 's5-exposure-dx12/1'
    tag = $Tag
    scenarios = $Scenarios
    benchExit = $exit
    rows = @($rows | ForEach-Object {
            [ordered]@{
                id = $_.id; fps = $_.fps; sunDeg = $_.sunDeg; worldTime = $_.worldTime
                camPose = $_.camPose; poseRequested = $_.poseRequested
                capturePng = $_.capture.png; captureOk = $_.capture.ok
                raw = $_.maskRaw; hand = $_.maskHand
            }
        })
    harnessCapture = $capturePng
    clientPid = $pidDx
    clientTitle = $title
    clientInWorld = ($pidDx -gt 0)
    keepClientUtc = (Get-Date).ToUniversalTime().ToString('o')
}
$outPath = Join-Path $benchDir 's5-exposure-dx12.json'
Save-S5Json $state $outPath
Write-Host ('wrote {0}' -f $outPath)
if ($pidDx -le 0) {
    Write-Host 'FATAL: client is not running; cannot capture the presented DX12 frame'
    exit 1
}
Write-Host ('READY_FOR_CAPTURE pid={0} title="{1}"' -f $pidDx, $title)
Write-Host 'NEXT: scripts\s5-window-capture.ps1 -ProcessId <pid> -Out bench\s5-dx12-desktop.png'
exit 0
