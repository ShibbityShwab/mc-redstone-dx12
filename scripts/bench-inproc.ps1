# bench-inproc.ps1 - fully in-process benchmark pass for DX12-26.4.
#
# Unlike bench-26.4.ps1 this does NOT use computer use at all: no mouse clicks,
# no chat commands, no PrintWindow. The mod itself (dx12_bench=1) applies the
# fixed scenario through the server command dispatcher, arms the steady-state
# mask series, measures fps from its own frame counter, grabs the frame with
# vanilla's Screenshot API and writes bench/inproc-<tag>.json. This wrapper only
# writes the config, launches (fresh Prism quickplay), waits for the JSON and
# compares it with bench/baseline-inproc.json.
#
#   .\bench-inproc.ps1 -Tag p2-fix                 # compare against baseline
#   .\bench-inproc.ps1 -Tag p2-fix -UpdateBaseline # record a new baseline
param(
    [string]$Tag = 'inproc',
    [ValidateSet('shipped', 'rawmask', 'noshadow', 'gbuffer1')]
    [string]$Profile = 'shipped',
    [string]$World = 'FrozenAB2',
    [int]$Frames = 300,
    [int]$Warmup = 250,
    [switch]$NoRelaunch,
    [switch]$KeepClient,
    [switch]$UpdateBaseline,
    [int]$TimeoutSec = 480
)
$ErrorActionPreference = 'Stop'
$ws = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace'
$mc = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4\.minecraft'
$log = Join-Path $mc 'logs\latest.log'
$diag = Join-Path $ws 'dll-diag.log'
$cfg = Join-Path $mc 'config\gl4dx12.properties'
$benchDir = Join-Path $ws 'bench'
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null
$outJson = Join-Path $benchDir ("inproc-$Tag.json")
$outPng = Join-Path $benchDir ("inproc-$Tag.png")
$baseJson = Join-Path $benchDir 'baseline-inproc.json'

function Log([string]$s) { Write-Host $s }
function Set-ConfigKey([string]$key, [string]$value) {
    if (-not (Test-Path $cfg)) { throw "config not found: $cfg" }
    $lines = [IO.File]::ReadAllLines($cfg)
    $found = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match ('^\s*' + [regex]::Escape($key) + '\s*[=:]')) {
            $lines[$i] = "$key=$value"; $found = $true
        }
    }
    if (-not $found) { $lines = @($lines) + @("$key=$value") }
    [IO.File]::WriteAllText($cfg, (($lines -join "`r`n") + "`r`n"),
        (New-Object Text.UTF8Encoding($false)))
}

$profileKeys = [ordered]@{
    'render_scale'       = '67'
    'hud_native'         = '1'
    'rt_shadows'         = '1'
    'rt_samples'         = '4'
    'rt_sun_angle'       = '0.267'
    'rt_denoise'         = '1'
    'rt_hand_denoise'    = '1'
    'amd_fg'             = '0'
    'rt_nrc'             = '0'
    'rt_shadow_strength' = '55'
    'gbuffer'            = '0'
    'rt_sun_cone_live'   = '1'
}
switch ($Profile) {
    'rawmask'  { $profileKeys['rt_denoise'] = '0' }
    'noshadow' { $profileKeys['rt_shadows'] = '0' }
    'gbuffer1' { $profileKeys['gbuffer'] = '1' }
}

Log ("=== bench-inproc tag={0} profile={1} {2} ===" -f $Tag, $Profile, (Get-Date -Format s))
if (Test-Path $outJson) { Remove-Item $outJson -Force }
if (Test-Path $outPng) { Remove-Item $outPng -Force }

foreach ($k in $profileKeys.Keys) { Set-ConfigKey $k $profileKeys[$k] }
Set-ConfigKey 'dx12_bench' '1'
Set-ConfigKey 'bench_tag' $Tag
Set-ConfigKey 'bench_world' $World
Set-ConfigKey 'bench_warmup' "$Warmup"
Set-ConfigKey 'bench_frames' "$Frames"
Set-ConfigKey 'bench_quit' '0'
Set-ConfigKey 'rt_mask_arm' '0'
$cfgLine = (($profileKeys.Keys | ForEach-Object { "$_=$($profileKeys[$_])" }) -join ' ')
Log ("config: " + $cfgLine + " dx12_bench=1 bench_warmup=$Warmup bench_frames=$Frames")

if (-not $NoRelaunch) {
    Get-Process javaw -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.Id -Force }
    Get-Process prismlauncher -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.Id -Force }
    Start-Sleep -Seconds 2
    # Clear Prism's own quickplay: the mod opens the world itself now, and two
    # mechanisms racing is exactly what made the old harness flaky.
    $icfg = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4\instance.cfg'
    if (Test-Path $icfg) {
        $t = [IO.File]::ReadAllText($icfg)
        $t = [regex]::Replace($t, '(?m)^JoinWorldOnLaunch=.*$', 'JoinWorldOnLaunch=')
        [IO.File]::WriteAllText($icfg, $t, (New-Object Text.UTF8Encoding($false)))
    }
    Log "launching the client; the mod opens '$World' in-process ..."
    $dep = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File `
        (Join-Path $ws 'deploy-dx12-26.4.ps1') -SkipBuild 2>&1
    if (-not ($dep -join "`n" -match 'STATE: DX12 RUNNING')) { throw 'client did not reach DX12 RUNNING' }
}

$deadline = (Get-Date).AddSeconds($TimeoutSec)
while ((Get-Date) -lt $deadline) {
    if (Test-Path $outJson) { break }
    Start-Sleep -Seconds 3
}
if (-not (Test-Path $outJson)) {
    throw ("in-process bench artifact not produced within {0}s: {1}" -f $TimeoutSec, $outJson)
}
Start-Sleep -Seconds 2   # let the screenshot land
$res = Get-Content $outJson -Raw | ConvertFrom-Json
Log ("fps={0} frames={1} seconds={2} pose={3} sunDeg={4}" -f $res.fps, $res.frames,
    $res.seconds, $res.pose, $res.sunDeg)
Log ("mask raw      : " + $res.maskRaw)
Log ("mask hand     : " + $res.maskHand)
Log ("mask resolved : " + $res.maskResolved)
Log ("radiance      : " + $res.radiance)

# ---- no-regression evidence (from the native/Java logs) --------------------
function Find-Last([string]$path, [string]$pattern) {
    $m = Select-String -Path $path -Pattern $pattern -ErrorAction SilentlyContinue |
        Select-Object -Last 1
    if ($m) { return $m.Line.Trim() } else { return '' }
}
$fsr = Find-Last $diag 'blit-path dispatch ok.*src=\d+x\d+ out=\d+x\d+'
$hud = Find-Last $log '\[dx12-hud\] gui-target=\d+x\d+ main-target=\d+x\d+ window=\d+x\d+'
$water = Find-Last $log 'WaterMaskSampler RESOLVED'
$outRes = if ($fsr -match 'out=(\d+x\d+)') { $Matches[1] } else { '1280x720' }
$fsrOk = [bool]($fsr -match ('src=\d+x\d+ out=' + [regex]::Escape($outRes)))
$hudOk = [bool]($hud -match ('gui-target=' + [regex]::Escape($outRes) + '.*window=' + [regex]::Escape($outRes)))
$waterOk = if ($water) { [bool]($water -match 'fmt=R32_FLOAT') } else { 'n/a' }
Log ("fsr   : " + $fsr)
Log ("hud   : " + $hud)
Log ("water : " + $(if ($water) { $water } else { '(no water in this pose - n/a)' }))

$imgMean = 0.0
if (Test-Path $outPng) {
    $stats = & 'C:\Users\ShibbityShwab\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe' `
        (Join-Path $ws 'bench-image-stats.py') $outPng --flip
    if ($stats -match 'mean=([0-9.]+)') { $imgMean = [double]$Matches[1] }
    Log ("image : " + $stats)
}

$result = [ordered]@{
    tag = $Tag
    profile = $Profile
    timestamp = (Get-Date -Format s)
    fps = [double]$res.fps
    frames = $res.frames
    seconds = $res.seconds
    pose = $res.pose
    sunDeg = $res.sunDeg
    imageMean = $imgMean
    maskRaw = $res.maskRaw
    maskHand = $res.maskHand
    maskResolved = $res.maskResolved
    radiance = $res.radiance
    fsrOk = $fsrOk
    hudOk = $hudOk
    waterOk = $waterOk
    fsrLine = $fsr
    hudLine = $hud
    waterLine = $water
}
$combined = Join-Path $benchDir ("result-$Tag.json")
$result | ConvertTo-Json -Depth 5 | Set-Content -Path $combined -Encoding utf8
Log ("wrote " + $combined)

# ---- compare against baseline ---------------------------------------------
if ($UpdateBaseline) {
    $result | ConvertTo-Json -Depth 5 | Set-Content -Path $baseJson -Encoding utf8
    Log ("baseline updated: " + $baseJson)
} elseif (Test-Path $baseJson) {
    $base = Get-Content $baseJson -Raw | ConvertFrom-Json
    function Mean-OfSeries($s) {
        if (-not $s) { return 0.0 }
        $vals = @($s -split '\s+' | ForEach-Object { if ($_ -match '=([-0-9.]+)$') { [double]$Matches[1] } })
        if ($vals.Count -eq 0) { return 0.0 }
        return ($vals | Measure-Object -Average).Average
    }
    $rows = @()
    function Add-Row($name, $cur, $ref, $tolPct) {
        $delta = if ($ref -ne 0) { 100.0 * ($cur - $ref) / $ref } else { 0.0 }
        $verdict = if ([Math]::Abs($delta) -le $tolPct) { 'PASS' } else { 'CHECK' }
        $script:rows += [pscustomobject]@{
            metric = $name; current = [Math]::Round($cur, 4); baseline = [Math]::Round($ref, 4)
            deltaPct = [Math]::Round($delta, 2); tolPct = $tolPct; verdict = $verdict
        }
    }
    Add-Row 'fps' $result.fps $base.fps 5.0
    Add-Row 'imageMean' $result.imageMean $base.imageMean 3.0
    Add-Row 'maskRawMean' (Mean-OfSeries $result.maskRaw) (Mean-OfSeries $base.maskRaw) 10.0
    Add-Row 'maskResolvedMean' (Mean-OfSeries $result.maskResolved) (Mean-OfSeries $base.maskResolved) 20.0
    $rows | Format-Table -AutoSize | Out-String -Width 200 | ForEach-Object { Log $_ }
    $checks = @()
    if (-not $result.fsrOk) { $checks += 'FSR src/out mismatch' }
    if (-not $result.hudOk) { $checks += 'HUD target mismatch' }
    if ($result.waterOk -eq $false) { $checks += 'water mask format mismatch' }
    foreach ($r in $rows) { if ($r.verdict -ne 'PASS') { $checks += "$($r.metric) moved $($r.deltaPct)%" } }
    if ($checks.Count -eq 0) {
        Log "BENCH RESULT: PASS (no regression vs baseline)"
    } else {
        Log ("BENCH RESULT: CHECK -> " + ($checks -join '; '))
    }
} else {
    Log "no baseline yet; run with -UpdateBaseline to create one"
}

# Leave the fixture clean: manual launches should not run the bench by accident.
Set-ConfigKey 'dx12_bench' '0'
if (-not $KeepClient) {
    Get-Process javaw -ErrorAction SilentlyContinue | ForEach-Object { Stop-Process -Id $_.Id -Force }
    Log "client stopped (use -KeepClient to leave it in-world)"
}
