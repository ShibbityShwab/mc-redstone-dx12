# s5-run-soak.ps1 - task-5 leg 1: >=10 min in-world soak with continuous sampling.
#
# One bench.ps1 launch runs bench/scenarios/s5-soak.json: ~170 cheap scenarios that keep
# the client in-world and teleport it between four poses ~300 blocks apart, so chunk
# geometry and the BLAS cache load/unload and the TLAS rebuilds repeatedly. While the
# client runs, this script samples every 15 s:
#
#   * per-process VRAM    - WDDM GPU Process Memory counters for the javaw PID
#                           (DXGI QueryVideoMemoryInfo is process-scoped; adapter
#                           budget is read through DXGI, per-process VRAM cannot be)
#   * working set         - Get-Process javaw
#   * GPU utilisation     - GPU Engine %Utilization for the javaw PID (3D engine)
#   * TLAS/BLAS census    - dll-diag.log `rt-shadow scene: sections= built= tris= tlasFail=`
#                           plus rt-shadow ok / rt-hand ok / TLAS-rebuild-failure counters
#   * draw counter        - latest.log `[dx12-diag] draws=`
#   * progress            - matrix JSONL row count
#   * crash/device-removal - dll-diag DEVICE_REMOVED/HUNG scan; on a hit the leg is
#                           stopped and reported immediately (lead's instruction)
#
# Nothing in the renderer or the save is touched: the writes are options.txt (restored)
# and artifacts under <repo>\bench. Usage (inside a granted client window):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-run-soak.ps1
param(
    [string]$Tag = 's5soak',
    [string]$Scenarios = '',
    [int]$Rows = 150,
    [string]$RepoRoot = '',
    [string]$InstanceId = '',
    [string]$Python = '',
    [int]$IntervalSec = 15,
    [int]$TimeoutSec = 1500,
    # Leave the client IN-WORLD on the shipped profile at the end (the program's
    # final required state). In this mode the leftover client is not stopped.
    [switch]$KeepClient
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances
$mc = Join-Path (Join-Path $instRoot $instance) '.minecraft'
$benchDir = Join-Path $repo 'bench'
$scenDefault = Join-Path $benchDir 'scenarios\s5-soak.json'
if (-not $Scenarios) { $Scenarios = $scenDefault }
if (-not $Python) { $Python = Resolve-Dx12Python '' }
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null
if (-not (Test-Path $Scenarios)) {
    Write-Host ('scenario file missing ({0}); generating {1} rows ...' -f $Scenarios, $Rows)
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 's5-gen-scenarios.ps1') -Rows $Rows -RepoRoot $repo
}
if (-not (Test-Path $Scenarios)) { Write-Host 'FATAL could not create the soak scenario file'; exit 2 }

$optionsPath = Join-Path $mc 'options.txt'
$optionsBackup = Join-Path $benchDir 's5-options-shipped.txt'
$null = Get-S5OptionsSnapshot $optionsPath $optionsBackup
# Vanilla 26.4 throttles to 30 fps after a few minutes without input
# (FramerateLimitTracker LONG_AFK = min(config, 30); options.txt key
# inactivityFpsLimit:"afk"). A soak longer than ~4 min would otherwise measure the
# throttle, not the renderer, so the limiter is disabled for the leg and the
# snapshot restore puts the user's value back at the end. This is the ONLY
# options.txt field the soak changes.
$null = Set-S5KeyFile $optionsPath 'inactivityFpsLimit' '"minimized"' ':'
Write-Host ('inactivityFpsLimit for the leg: {0}' -f (Get-S5OptionsKey $optionsPath 'inactivityFpsLimit'))
$diagLog = Join-Path $repo 'dll-diag.log'
$latestLog = Join-Path $mc 'logs\latest.log'
$jsonl = Join-Path $benchDir ("matrix-{0}.jsonl" -f $Tag)
$done = Join-Path $benchDir ("matrix-{0}.done" -f $Tag)
$csvPath = Join-Path $benchDir ("s5-soak-samples-{0}.csv" -f $Tag)
$markerPath = Join-Path $benchDir 's5-soak-DEVICE-REMOVED.txt'
$benchLog = Join-Path $benchDir ("s5-soak-{0}-bench.log" -f $Tag)
Remove-Item -LiteralPath $markerPath, $csvPath -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $jsonl, $done -Force -ErrorAction SilentlyContinue

$adapter = Get-S5DxgiAdapter
$diagOffsetBefore = 0
if (Test-Path -LiteralPath $diagLog) { $diagOffsetBefore = (Get-Item -LiteralPath $diagLog).Length }
$newWorldLevel = Join-Path $mc 'saves\New World\level.dat'
$newWorldHashBefore = if (Test-Path $newWorldLevel) { (Get-FileHash -LiteralPath $newWorldLevel -Algorithm SHA256).Hash } else { 'missing' }

Write-Host ('S5 SOAK: tag={0} scenarios={1} rows_in_plan={2}' -f $Tag, (Split-Path $Scenarios -Leaf), $Rows)
Write-Host ('adapter: {0}  budget={1:N2} GiB  interval={2}s  timeout={3}s' -f `
    $(if ($adapter) { $adapter.Name } else { 'unknown' }), $(if ($adapter) { $adapter.Budget / 1GB } else { 0 }), $IntervalSec, $TimeoutSec)
Write-Host ('diag offset at start: {0} bytes' -f $diagOffsetBefore)

$benchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
    (Join-Path $repo 'scripts\bench.ps1'), '-Mode', 'matrix', '-Scenarios', $Scenarios,
    '-Tag', $Tag, '-NoBuild', '-NoReport', '-TimeoutSec', "$TimeoutSec", '-Python', $Python)
if ($KeepClient) { $benchArgs += '-KeepClient' }
$proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $benchArgs -WorkingDirectory $repo `
    -PassThru -RedirectStandardOutput $benchLog -RedirectStandardError ($benchLog + '.err')
$startUtc = (Get-Date).ToUniversalTime()
$startLocal = Get-Date
Write-Host ('bench child started, pid {0}' -f $proc.Id)

$header = 'ts_iso,elapsed_s,phase,client_pid,ws_mb,priv_mb,cpu_s,threads,gpu_ded_mb,gpu_local_mb,gpu_shared_mb,gpu3d_util_pct,adapter_ded_mb,adapter_ded_sum_mb,dxgi_budget_mb,dxgi_avail_mb,dxgi_caller_usage_mb,scene_sections,scene_built,scene_tris,scene_tlasfail,shadows_ok,hand_ok,tlas_rebuild_failed,device_removed,device_hung,draws,jsonl_rows,note'
[IO.File]::WriteAllText($csvPath, $header + "`r`n", (New-Object Text.UTF8Encoding($false)))

function Add-SoakSample([string]$Phase, [string]$Note) {
    $now = Get-Date
    $elapsed = [Math]::Round(($now - $startLocal).TotalSeconds, 1)
    $pidGame = Get-S5JavawPid $instance $startUtc
    $snap = $null
    $ws = 0.0; $priv = 0.0; $cpu = 0.0; $threads = 0
    if ($pidGame -gt 0) {
        $p = Get-Process -Id $pidGame -ErrorAction SilentlyContinue
        if ($p) {
            $ws = [Math]::Round($p.WorkingSet64 / 1MB, 1)
            $priv = [Math]::Round($p.PrivateMemorySize64 / 1MB, 1)
            $cpu = [Math]::Round($p.CPU, 1)
            $threads = $p.Threads.Count
        }
        $snap = Get-S5GpuSnapshot $pidGame $adapter
    }
    $diagText = Get-S5FileTextFrom $diagLog ([long]$diagOffsetBefore)
    $ds = Get-S5DiagSummary $diagText
    $dc = Get-S5DrawCounter (Get-S5FileText $latestLog)
    $rowCount = 0
    if (Test-Path -LiteralPath $jsonl) {
        try { $rowCount = @(Get-Content -LiteralPath $jsonl -ErrorAction SilentlyContinue).Count } catch { }
    }
    $dxgiBudget = 0.0; $dxgiAvail = 0.0; $dxgiUsage = 0.0
    if ($adapter) {
        $dxgiBudget = [Math]::Round($adapter.Budget / 1MB, 1)
        $dxgiAvail = [Math]::Round([Math]::Max([double]0.0, [double]($adapter.Budget - $adapter.Usage)) / 1MB, 1)
        $dxgiUsage = [Math]::Round($adapter.Usage / 1MB, 1)
    }
    $vals = @(
        $now.ToUniversalTime().ToString('o'), $elapsed, $Phase, $pidGame,
        $ws, $priv, $cpu, $threads,
        $(if ($snap) { [Math]::Round($snap.gpu_ded_mb, 1) } else { 0 }),
        $(if ($snap) { [Math]::Round($snap.gpu_local_mb, 1) } else { 0 }),
        $(if ($snap) { [Math]::Round($snap.gpu_shared_mb, 1) } else { 0 }),
        $(if ($snap) { [Math]::Round($snap.gpu3d_util_pct, 1) } else { 0 }),
        $(if ($snap) { [Math]::Round($snap.adapter_ded_mb, 1) } else { 0 }),
        $(if ($snap) { [Math]::Round($snap.adapter_ded_sum_mb, 1) } else { 0 }),
        $dxgiBudget, $dxgiAvail, $dxgiUsage,
        $ds.scene_sections, $ds.scene_built, $ds.scene_tris, $ds.scene_tlasfail,
        $ds.shadow_ok_count, $ds.hand_ok_count, $ds.tlas_rebuild_failed,
        $ds.device_removed, $ds.device_hung, $dc.draws, $rowCount, $Note
    )
    $line = ($vals | ForEach-Object { [string]$_ }) -join ','
    [IO.File]::AppendAllText($csvPath, $line + "`r`n", (New-Object Text.UTF8Encoding($false)))
    return [pscustomobject]@{
        elapsed = $elapsed; phase = $Phase; pid = $pidGame; ws = $ws; gpu_ded = $(if ($snap) { $snap.gpu_ded_mb } else { 0 })
        scene_built = $ds.scene_built; scene_sections = $ds.scene_sections; shadows_ok = $ds.shadow_ok_count
        hand_ok = $ds.hand_ok_count; device_removed = $ds.device_removed; device_hung = $ds.device_hung
        jsonl_rows = $rowCount; draws = $dc.draws; phase2 = $Phase
    }
}

$samples = @()
$stopReason = 'completed'
$sessionSeen = $false
$inWorldStartElapsed = 0.0
while ($true) {
    $proc.Refresh()
    $latestText = Get-S5FileText $latestLog
    # The stale previous session's latest.log still contains a "session start" line
    # until the new client truncates it, so only trust it once the file is fresh.
    $logFresh = $false
    if (Test-Path -LiteralPath $latestLog) {
        $logFresh = ((Get-Item -LiteralPath $latestLog).LastWriteTimeUtc -ge $startUtc)
    }
    if (-not $sessionSeen -and $logFresh -and $latestText -match 'bench(?:-v2)?\] session start:') {
        $sessionSeen = $true
        $inWorldStartElapsed = ((Get-Date) - $startLocal).TotalSeconds
    }
    $phase = if (-not $sessionSeen) { 'pre-world' } else { 'in-world' }
    $s = Add-SoakSample $phase ''
    $samples += $s
    Write-Host ('  [t+{0,6:N1}s] {1,-9} pid={2} ws={3:N0}MB vram={4:N0}MB built={5} rows={6} draws={7}' -f `
            $s.elapsed, $phase, $s.pid, $s.ws, $s.gpu_ded, $s.scene_built, $s.jsonl_rows, $s.draws)
    if ($s.device_removed -gt 0 -or $s.device_hung -gt 0) {
        $stopReason = 'DEVICE_REMOVED_OR_HUNG'
        $msg = ('DEVICE REMOVAL/HUNG detected at t+{0}s: device_removed={1} device_hung={2}' -f $s.elapsed, $s.device_removed, $s.device_hung)
        Write-Host ('STOP: ' + $msg)
        [IO.File]::WriteAllText($markerPath, $msg + "`r`n" + ((Get-Date).ToUniversalTime().ToString('o')) + "`r`n", (New-Object Text.UTF8Encoding($false)))
        $pidGame = Get-S5JavawPid $instance
        if ($pidGame -gt 0) { Stop-Process -Id $pidGame -Force -ErrorAction SilentlyContinue }
        try { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue } catch { }
        break
    }
    if ($proc.HasExited) { break }
    Start-Sleep -Seconds $IntervalSec
}

if (-not $proc.HasExited) {
    Write-Host 'waiting for bench child to exit ...'
    try { $proc.WaitForExit() } catch { }
}
$proc.Refresh()
$benchExit = $proc.ExitCode
$endUtc = (Get-Date).ToUniversalTime()
$totalSec = ((Get-Date) - $startLocal).TotalSeconds
$null = Add-SoakSample 'final' 'leg finished'

# Stop anything the bench did not (only our instance's javaw) unless explicitly told
# to leave the client in-world for the program's final state.
$pidGame = Get-S5JavawPid $instance
if ($KeepClient -and $stopReason -eq 'completed') {
    Write-Host ('KEEPING client in-world (pid {0}) on the shipped profile' -f $pidGame)
} else {
    if ($pidGame -gt 0) {
        Write-Host ('stopping leftover javaw pid {0}' -f $pidGame)
        Stop-Process -Id $pidGame -Force -ErrorAction SilentlyContinue
    }
    $prism = Get-Process prismlauncher -ErrorAction SilentlyContinue
    if ($prism) { $prism | Stop-Process -Force -ErrorAction SilentlyContinue }
}

# ---- artifacts + restore
$diagOffsetAfter = 0
if (Test-Path -LiteralPath $diagLog) { $diagOffsetAfter = (Get-Item -LiteralPath $diagLog).Length }
$latestCopy = Join-Path $benchDir ("s5-soak-{0}-latest.log" -f $Tag)
if (Test-Path -LiteralPath $latestLog) { Copy-Item -LiteralPath $latestLog -Destination $latestCopy -Force }
$jsonlCopy = Join-Path $benchDir ("s5-soak-{0}-matrix.jsonl" -f $Tag)
if (Test-Path -LiteralPath $jsonl) { Copy-Item -LiteralPath $jsonl -Destination $jsonlCopy -Force }
Restore-S5Options $optionsPath $optionsBackup | Out-Null
$optionsRestoredHash = if (Test-Path $optionsPath) { (Get-FileHash -LiteralPath $optionsPath -Algorithm SHA256).Hash } else { 'missing' }
$optionsBackupHash = if (Test-Path $optionsBackup) { (Get-FileHash -LiteralPath $optionsBackup -Algorithm SHA256).Hash } else { 'missing' }
$newWorldHashAfter = if (Test-Path $newWorldLevel) { (Get-FileHash -LiteralPath $newWorldLevel -Algorithm SHA256).Hash } else { 'missing' }
$cfgPath = Join-Path $mc 'config\redstonerender.properties'
if (-not (Test-Path -LiteralPath $cfgPath)) { $cfgPath = Join-Path $mc 'config\gl4dx12.properties' }
$shipped = [ordered]@{}
if (Test-Path -LiteralPath $cfgPath) {
    $cfgText = Get-S5FileText $cfgPath
    foreach ($k in @('render_scale', 'hud_native', 'rt_shadows', 'rt_samples', 'rt_sun_angle', 'rt_denoise',
            'rt_hand_denoise', 'amd_fg', 'rt_nrc', 'dx12_bench', 'bench_matrix')) {
        $m = [regex]::Match($cfgText, '(?m)^\s*' + [regex]::Escape($k) + '\s*=\s*(.*)$')
        $shipped[$k] = if ($m.Success) { $m.Groups[1].Value.Trim() } else { 'absent' }
    }
}
$doneObj = $null
if (Test-Path -LiteralPath $done) {
    try { $doneObj = Get-Content -LiteralPath $done -Raw | ConvertFrom-Json } catch { }
}

$meta = [ordered]@{
    schema = 's5-soak-run/1'
    tag = $Tag
    instance = $instance
    scenarios = $Scenarios
    rowsInPlan = $Rows
    startUtc = $startUtc.ToString('o')
    endUtc = $endUtc.ToString('o')
    totalSec = [Math]::Round($totalSec, 1)
    inWorldSec = if ($sessionSeen) { [Math]::Round($totalSec - $inWorldStartElapsed, 1) } else { 0 }
    stopReason = $stopReason
    benchExit = $benchExit
    benchDone = $doneObj
    sampleCount = $samples.Count
    csv = $csvPath
    jsonl = $jsonlCopy
    latestLogCopy = $latestCopy
    diagOffsetBefore = $diagOffsetBefore
    diagOffsetAfter = $diagOffsetAfter
    adapter = $(if ($adapter) { $adapter.Name } else { 'unknown' })
    optionsBackup = $optionsBackup
    optionsRestored = ($optionsRestoredHash -eq $optionsBackupHash)
    userSaveLevelDatUnchanged = ($newWorldHashBefore -eq $newWorldHashAfter)
    userSaveLevelDatSha = $newWorldHashAfter
    restoredConfig = $shipped
}
$metaPath = Join-Path $benchDir 's5-soak-meta.json'
Save-S5Json $meta $metaPath
Write-Host ('wrote {0}' -f $metaPath)

# ---- analysis
$analyzer = Join-Path $PSScriptRoot 's5-analyze-soak.py'
$summaryPath = Join-Path $benchDir 's5-soak-summary.json'
if (Test-Path $analyzer) {
    Write-Host 'analysing soak samples ...'
    & $Python $analyzer --csv $csvPath --meta $metaPath --diag $diagLog --diag-offset $diagOffsetBefore `
        --jsonl $jsonlCopy --latest-log $latestCopy --out $summaryPath 2>&1 | ForEach-Object { Write-Host $_ }
}

Write-Host ''
Write-Host ('SOAK total={0:N1}s in-world={1} stop={2} benchExit={3} rows={4}' -f `
        $totalSec, $sessionSeen, $stopReason, $benchExit, $(if ($doneObj) { "$($doneObj.rows)/$($doneObj.scenarios)" } else { 'no-done' }))
Write-Host ('options restored: {0}  user New World level.dat unchanged: {1}' -f `
        ($optionsRestoredHash -eq $optionsBackupHash), ($newWorldHashBefore -eq $newWorldHashAfter))
Write-Host ('restored DX12 profile: ' + (($shipped.Keys | ForEach-Object { "$_=$($shipped[$_])" }) -join ' '))
if ($stopReason -ne 'completed') { exit 6 }
if ($null -eq $doneObj -or -not $doneObj.ok) { exit 1 }
exit 0
