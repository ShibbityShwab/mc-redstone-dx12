# s5-render-distance.ps1 - task-5 leg 3: fps at renderDistance 8/12/16/20 on the shipped DX12 profile.
#
# For each render distance this script:
#   1. restores the pristine options.txt snapshot, then sets renderDistance=<rd>
#      (the bench does not expose renderDistance, so it is an options.txt edit),
#   2. runs ONE `bench.ps1 -Mode matrix` launch with bench/scenarios/s5-rd.json
#      (fixed GPU-bound water pose, time 9000, shipped profile, 5 identical rows),
#   3. while the client runs, samples the WDDM counters for the javaw PID
#      (per-engine 3D utilisation + per-process GPU memory) and the process CPU time,
#   4. copies that leg's latest.log, matrix JSONL and dll-diag.log range into bench/,
#   5. restores options.txt from the snapshot (even on failure).
#
# No renderer/mod code is touched: the only writes are options.txt (restored) and
# artifacts under <repo>\bench. The user's "New World" save is never opened; the
# harness world is FrozenAB2.
#
# fps is measured by the bench from its own frame counter over 75 frames per row.
# maxFps stays at the shipped options value (120) on purpose: the shipped build is
# fps-limiter-bound at the committed pose, which is why the water pose is used.
#
# Usage (inside a granted client window):
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-render-distance.ps1
param(
    [string]$Rds = '8,12,16,20',
    [string]$TagPrefix = 's5rd',
    [string]$Scenarios = '',
    [string]$RepoRoot = '',
    [string]$InstanceId = '',
    [string]$Python = '',
    [int]$TimeoutSec = 300,
    [int]$SampleIntervalSec = 2
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances
$mc = Join-Path (Join-Path $instRoot $instance) '.minecraft'
$benchDir = Join-Path $repo 'bench'
$optionsPath = Join-Path $mc 'options.txt'
$optionsBackup = Join-Path $benchDir 's5-options-shipped.txt'
$diagLog = Join-Path $repo 'dll-diag.log'
$latestLog = Join-Path $mc 'logs\latest.log'
$newWorldLevel = Join-Path $mc 'saves\New World\level.dat'
if (-not $Scenarios) { $Scenarios = Join-Path $benchDir 'scenarios\s5-rd.json' }
if (-not $Python) { $Python = Resolve-Dx12Python '' }
if (-not (Test-Path $Scenarios)) { Write-Host "FATAL scenario file missing: $Scenarios"; exit 2 }
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null

$null = Get-S5OptionsSnapshot $optionsPath $optionsBackup
$optionsBackupHash = (Get-FileHash -LiteralPath $optionsBackup -Algorithm SHA256).Hash
$adapter = Get-S5DxgiAdapter
$newWorldHashBefore = if (Test-Path $newWorldLevel) { (Get-FileHash -LiteralPath $newWorldLevel -Algorithm SHA256).Hash } else { 'missing' }

Write-Host ("S5 render-distance leg: adapter={0} budget={1:N2} GiB" -f `
        $(if ($adapter) { $adapter.Name } else { 'unknown' }), $(if ($adapter) { $adapter.Budget / 1GB } else { 0 }))
Write-Host ("options snapshot : {0} (sha {1})" -f $optionsBackup, $optionsBackupHash.Substring(0, 16))
Write-Host ("renderDistance before: {0}  maxFps before: {1}" -f `
        (Get-S5OptionsKey $optionsPath 'renderDistance'), (Get-S5OptionsKey $optionsPath 'maxFps'))

$legs = @()
$rdList = @()
foreach ($part in ($Rds -split ',')) { if ($part.Trim() -ne '') { $rdList += [int]$part.Trim() } }

foreach ($rd in $rdList) {
    $tag = "$TagPrefix$rd"
    $legStart = Get-Date
    Write-Host ('')
    Write-Host ('=== renderDistance {0}  tag={1}  {2} ===' -f $rd, $tag, $legStart.ToString('s'))

    # Pristine snapshot first (undo anything a previous leg/run left), then this leg's value.
    Restore-S5Options $optionsPath $optionsBackup | Out-Null
    Set-S5KeyFile $optionsPath 'renderDistance' "$rd" ':' | Out-Null
    $rdNow = Get-S5OptionsKey $optionsPath 'renderDistance'
    $mfNow = Get-S5OptionsKey $optionsPath 'maxFps'
    Write-Host ('options: renderDistance={0} maxFps={1} enableVsync={2}' -f `
            $rdNow, $mfNow, (Get-S5OptionsKey $optionsPath 'enableVsync'))

    $jsonl = Join-Path $benchDir ("matrix-{0}.jsonl" -f $tag)
    $done = Join-Path $benchDir ("matrix-{0}.done" -f $tag)
    Remove-Item -LiteralPath $jsonl, $done -Force -ErrorAction SilentlyContinue

    $diagOffsetBefore = 0
    if (Test-Path -LiteralPath $diagLog) { $diagOffsetBefore = (Get-Item -LiteralPath $diagLog).Length }

    $benchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
        (Join-Path $repo 'scripts\bench.ps1'), '-Mode', 'matrix', '-Scenarios', $Scenarios,
        '-Tag', $tag, '-NoBuild', '-NoReport', '-TimeoutSec', "$TimeoutSec", '-Python', $Python)
    $legLog = Join-Path $benchDir ("s5-rd-{0}-bench.log" -f $rd)
    Write-Host ('launching bench (tag {0}) ...' -f $tag)
    $proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $benchArgs -WorkingDirectory $repo `
        -PassThru -RedirectStandardOutput $legLog -RedirectStandardError ($legLog + '.err')

    # ---- live sampling: only after the scenario session starts, so the title screen
    #      (vanilla 60 fps cap, panorama) does not dilute the steady-state numbers.
    #      The poll is deliberately cheap (one perf counter + cached PID): a timing
    #      leg must not be perturbed by its own monitor.
    $samples = @()
    $sessionSeen = $false
    $sessionWall0 = $null
    $cpu0 = $null
    $cpuLast = $null
    $cpuLastWall = $null
    $sessionSeenAtUtc = $null
    $knownPid = 0
    while (-not $proc.HasExited) {
        $proc.Refresh()
        $javaw = 0
        if ($knownPid -gt 0) {
            $pAlive = Get-Process -Id $knownPid -ErrorAction SilentlyContinue
            if ($pAlive) { $javaw = $knownPid }
        }
        if ($javaw -le 0) { $javaw = Get-S5JavawPid $instance; if ($javaw -gt 0) { $knownPid = $javaw } }
        if ($javaw -gt 0) {
            $logText = Get-S5FileText $latestLog
            if (-not $sessionSeen -and $logText -match 'bench(?:-v2)?\] session start:') {
                $sessionSeen = $true
                $sessionSeenAtUtc = (Get-Date).ToUniversalTime()
                $sessionWall0 = Get-Date
                $p = Get-Process -Id $javaw -ErrorAction SilentlyContinue
                if ($p) { $cpu0 = $p.CPU }
            }
            if ($sessionSeen) {
                $util = Get-S5GpuUtilFast $javaw
                $p = Get-Process -Id $javaw -ErrorAction SilentlyContinue
                if ($p) { $cpuLast = $p.CPU; $cpuLastWall = Get-Date }
                $samples += [pscustomobject]@{
                    t = (Get-Date); gpu3d = $util
                }
            }
        }
        Start-Sleep -Seconds $SampleIntervalSec
    }
    $proc.Refresh()
    $benchExit = $proc.ExitCode
    $legEnd = Get-Date
    # Let the .done/.jsonl flush land before reading.
    Start-Sleep -Seconds 2

    # CPU is measured while the client is still alive (the bench stops it at the end
    # of the leg, so sampling it after the child exits would always be null).
    $cpuDelta = $null; $wallMeas = $null
    if ($sessionSeen -and $null -ne $cpu0 -and $null -ne $cpuLast) {
        $cpuDelta = $cpuLast - $cpu0
        $wallMeas = ($cpuLastWall - $sessionWall0).TotalSeconds
    }

    # ---- per-leg artifacts
    $latestCopy = Join-Path $benchDir ("s5-rd-{0}-latest.log" -f $rd)
    if (Test-Path -LiteralPath $latestLog) { Copy-Item -LiteralPath $latestLog -Destination $latestCopy -Force }
    $diagOffsetAfter = 0
    if (Test-Path -LiteralPath $diagLog) { $diagOffsetAfter = (Get-Item -LiteralPath $diagLog).Length }
    $diagText = Get-S5FileTextFrom $diagLog ([long]$diagOffsetBefore)
    $diagSummary = Get-S5DiagSummary $diagText

    # ---- rows
    $rows = @()
    if (Test-Path -LiteralPath $jsonl) {
        foreach ($line in (Get-Content -LiteralPath $jsonl)) {
            if (-not $line.Trim()) { continue }
            try {
                $o = $line | ConvertFrom-Json
                $rp = if ($o.rt) { $o.rt } else { '' }
                $built = -1
                if ($rp -match 'built=(\d+)') { $built = [int]$Matches[1] }
                $sections = -1
                if ($rp -match 'sections=(\d+)') { $sections = [int]$Matches[1] }
                $rows += [pscustomobject]@{
                    id = [string]$o.id; fps = $o.fps; fpsValid = [bool]$o.fpsValid
                    wallSec = $o.wallSec; frames = $o.frames
                    built = $built; sections = $sections
                    sunDeg = $o.sunDeg; camPose = $o.camPose; worldTime = $o.worldTime
                }
            } catch { Write-Host ("WARN unparseable JSONL line: " + $_.Exception.Message) }
        }
    }
    $fpsValues = @($rows | Where-Object { $_.fpsValid -and $null -ne $_.fps } | ForEach-Object { [double]$_.fps })
    $fpsStats = $null
    if ($fpsValues.Count -gt 0) {
        $sorted = @($fpsValues | Sort-Object)
        $fpsStats = [pscustomobject]@{
            count = $fpsValues.Count
            mean = [Math]::Round(($fpsValues | Measure-Object -Average).Average, 2)
            min = [Math]::Round($sorted[0], 2)
            max = [Math]::Round($sorted[$sorted.Count - 1], 2)
            median = [Math]::Round($sorted[[int][Math]::Floor($sorted.Count / 2)], 2)
            values = $fpsValues
        }
    }
    $gpuStats = $null
    $gvals = @($samples | ForEach-Object { [double]$_.gpu3d } | Where-Object { $_ -ge 0 })
    if ($gvals.Count -gt 0) {
        $gpuStats = [pscustomobject]@{
            count = $gvals.Count
            mean = [Math]::Round(($gvals | Measure-Object -Average).Average, 2)
            max = [Math]::Round(($gvals | Measure-Object -Maximum).Maximum, 2)
            min = [Math]::Round(($gvals | Measure-Object -Minimum).Minimum, 2)
        }
    }
    $cpuOneCore = $null
    if ($null -ne $cpuDelta -and $null -ne $wallMeas -and $wallMeas -gt 0) {
        $cpuOneCore = [Math]::Round(100.0 * $cpuDelta / $wallMeas, 1)
    }
    $builtValues = @($rows | ForEach-Object { $_.built } | Where-Object { $_ -ge 0 })
    $doneOk = $false
    $doneObj = $null
    if (Test-Path -LiteralPath $done) {
        try { $doneObj = Get-Content -LiteralPath $done -Raw | ConvertFrom-Json; $doneOk = [bool]$doneObj.ok } catch { }
    }

    $leg = [pscustomobject]@{
        rd = $rd
        tag = $tag
        ok = $doneOk
        benchExit = $benchExit
        startUtc = $legStart.ToUniversalTime().ToString('o')
        endUtc = $legEnd.ToUniversalTime().ToString('o')
        optionsRenderDistance = $rdNow
        optionsMaxFps = $mfNow
        fps = $fpsStats
        gpu3dUtil = $gpuStats
        cpuOneCorePct = $cpuOneCore
        sceneSections = $diagSummary.scene_sections
        sceneBuilt = $diagSummary.scene_built
        sceneTris = $diagSummary.scene_tris
        sceneTlasFail = $diagSummary.scene_tlasfail
        shadowOkCount = $diagSummary.shadow_ok_count
        handOkCount = $diagSummary.hand_ok_count
        deviceRemoved = $diagSummary.device_removed
        deviceHung = $diagSummary.device_hung
        builtRows = $builtValues
        rows = $rows
        diagOffsetBefore = $diagOffsetBefore
        diagOffsetAfter = $diagOffsetAfter
        latestLogCopy = $latestCopy
        jsonl = $jsonl
        doneRows = if ($doneObj) { $doneObj.rows } else { 0 }
        doneScenarios = if ($doneObj) { $doneObj.scenarios } else { 0 }
        error = if ($doneObj) { $doneObj.error } else { '' }
    }
    $legs += $leg
    Write-Host ('rd {0}: rows={1}/{2} fps={3} built={4} sections={5} gpu3d={6}% cpu1core={7}% ok={8}' -f `
            $rd, $(if ($doneObj) { $doneObj.rows } else { 0 }), $(if ($doneObj) { $doneObj.scenarios } else { 0 }),
        $(if ($fpsStats) { $fpsStats.mean } else { 'n/a' }), $leg.sceneBuilt, $leg.sceneSections,
        $(if ($gpuStats) { $gpuStats.mean } else { 'n/a' }), $cpuOneCore, $doneOk)
    if ($leg.deviceRemoved -gt 0 -or $leg.deviceHung -gt 0) {
        Write-Host 'DEVICE-REMOVAL/HUNG DETECTED - stopping the leg set immediately'
        break
    }

    # restore options before the next launch (the bench itself restores the DX12 profile)
    Restore-S5Options $optionsPath $optionsBackup | Out-Null
}

# ---- restore + verify
Restore-S5Options $optionsPath $optionsBackup | Out-Null
$optionsRestoredHash = if (Test-Path $optionsPath) { (Get-FileHash -LiteralPath $optionsPath -Algorithm SHA256).Hash } else { 'missing' }
$newWorldHashAfter = if (Test-Path $newWorldLevel) { (Get-FileHash -LiteralPath $newWorldLevel -Algorithm SHA256).Hash } else { 'missing' }
$cfgPath = Join-Path $mc 'config\redstonerender.properties'
if (-not (Test-Path -LiteralPath $cfgPath)) { $cfgPath = Join-Path $mc 'config\gl4dx12.properties' }
$shippedKeys = [ordered]@{}
if (Test-Path -LiteralPath $cfgPath) {
    $cfgText = Get-S5FileText $cfgPath
    foreach ($k in @('render_scale', 'hud_native', 'rt_shadows', 'rt_samples', 'rt_sun_angle', 'rt_denoise',
            'rt_hand_denoise', 'amd_fg', 'rt_nrc', 'dx12_bench', 'bench_matrix')) {
        $m = [regex]::Match($cfgText, '(?m)^\s*' + [regex]::Escape($k) + '\s*=\s*(.*)$')
        $shippedKeys[$k] = if ($m.Success) { $m.Groups[1].Value.Trim() } else { 'absent' }
    }
}

$out = [ordered]@{
    schema = 's5-render-distance/1'
    instance = $instance
    scenarios = $Scenarios
    optionsBackup = $optionsBackup
    optionsBackupSha = $optionsBackupHash
    optionsRestoredSha = $optionsRestoredHash
    optionsRestored = ($optionsRestoredHash -eq $optionsBackupHash)
    userSaveLevelDatUnchanged = ($newWorldHashBefore -eq $newWorldHashAfter)
    userSaveLevelDat = $newWorldHashAfter
    restoredConfig = $shippedKeys
    adapter = $(if ($adapter) { $adapter.Name } else { 'unknown' })
    adapterBudgetGiB = $(if ($adapter) { [Math]::Round($adapter.Budget / 1GB, 2) } else { 0 })
    maxFpsShipped = (Get-S5OptionsKey $optionsPath 'maxFps')
    legs = $legs
}
$outPath = Join-Path $benchDir 's5-rd-results.json'
Save-S5Json $out $outPath
Write-Host ''
Write-Host ('wrote {0}' -f $outPath)
Write-Host ('options restored: {0}  user New World level.dat unchanged: {1}' -f $out.optionsRestored, $out.userSaveLevelDatUnchanged)
Write-Host ('restored DX12 config: ' + (($shippedKeys.Keys | ForEach-Object { "$_=$($shippedKeys[$_])" }) -join ' '))
if (-not $out.optionsRestored) { exit 4 }
if (-not $out.userSaveLevelDatUnchanged) { Write-Host 'WARN user save level.dat changed'; exit 5 }
$allOk = $true
foreach ($l in $legs) { if (-not $l.ok) { $allOk = $false } }
if (-not $allOk) { exit 1 }
Write-Host 'S5 RENDER-DISTANCE: PASS'
exit 0
