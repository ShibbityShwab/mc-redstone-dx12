#Requires -Version 5.1
<#
perf-throughput.ps1 - throughput A/B legs and band verdicts for the LOD axis and the shipped
all-on profile. The contract is docs/PERFORMANCE-GUARDRAILS-2026-12-14.md; this script runs it.

    -Mode plan       print every leg, the exact bench.ps1 command it issues, and the thresholds.
                     Reads only. Never launches a client.
    -Mode run        snapshot options.txt + redstonerender.properties, seed lod_enabled and the
                     limiter/vsync options, run one `bench.ps1 -Mode matrix` launch per leg, then
                     restore the snapshot in `finally`.
    -Mode summarize  read bench/matrix-<tag>*.jsonl, print per-arm median/min/max/spread, the A/A
                     check, the LOD cost (or fps ratio) and the band verdicts.

Why the wrapper is needed (all verified in the tree):
  * `bench.ps1 -Overrides` validates against $profileKeys (scripts/bench.ps1:166-179) and
    `lod_enabled` is not in that table -> `-Overrides "lod_enabled=1"` is REFUSED.
  * the scenario `profile` whitelist has no `lod_enabled` either (docs/HARNESS.md:81-87) and an
    unknown key is warned + ignored (Dx12BenchEntrypoint.java:634-635).
  * Dx12Config reads it once at load (Dx12Config.java:1109) and Dx12LodRenderer.renderFrame gates
    on it (Dx12LodRenderer.java:1013), so the axis is launch-latched.
  * bench.ps1 never writes `lod_enabled`, so a leftover 1 would silently turn every later run into
    a LOD run. Hence seed -> snapshot -> restore here, always.
  * no row records maxFps/vsync/HDR-display state, so the runner writes bench/perf-state-<tag>.json
    next to the rows.

`run` goes through scripts\bench.ps1 (the only benchmark entrypoint) and never launches
PrismLauncher itself. plan/summarize never launch anything.

Examples (repo root):
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 -Mode plan -Lane lod
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 `
      -Mode run -Lane lod -Sides rust,cpp -Launches 3 -MaxFps 240 -NoBuild
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\perf-throughput.ps1 `
      -Mode summarize -Lane lod
#>

param(
    [ValidateSet('plan', 'run', 'summarize')]
    [string]$Mode = 'plan',
    [ValidateSet('lod', 'shipped')]
    [string]$Lane = 'lod',
    # Comma list: rust, cpp, or both. `cpp` needs -CppDllPath (the frozen C++ reference build).
    [string]$Sides = 'rust',
    [int]$Launches = 3,
    # Empty -> the lane default (perf-lod.json / perf-shipped.json).
    [string]$Scenario = '',
    # 0 -> the lane default.
    [int]$WinWidth = 0,
    [int]$WinHeight = 0,
    [int]$Warmup = 0,
    [int]$MaxFps = 240,
    [string]$DllPath = 'renderer\out\dx12_mc.dll',
    [string]$CppDllPath = '',
    [string]$InstanceId = '',
    [string]$PrismInstances = '',
    [string]$RepoRoot = '',
    [string]$BenchDir = '',
    # Artifact prefix. Leg tags are "<Tag>-<arm>-r<round>"; summarize globs "matrix-<Tag>*.jsonl".
    [string]$Tag = '',
    [switch]$NoBuild,
    [int]$TimeoutSec = 900
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')
# Summarize treats -Sides as a filter only when it was actually passed.
$script:sidesExplicit = $PSBoundParameters.ContainsKey('Sides')

# ---------------------------------------------------------------------------
# Lane defaults (docs/PERFORMANCE-GUARDRAILS-2026-12-14.md section 3)
# ---------------------------------------------------------------------------
$laneDefaults = @{
    lod     = @{
        Scenarios = 'bench\scenarios\perf-lod.json'
        Width     = 1920
        Height    = 1080
        Warmup    = 600
        Overrides = 'hdr=0;render_scale=100;hud_native=0'
        Vsync     = $false   # tuning lane: the present path must not bind
        Lods      = @(0, 1)
    }
    shipped = @{
        Scenarios = 'bench\scenarios\perf-shipped.json'
        Width     = 1280
        Height    = 720
        Warmup    = 1800
        Overrides = 'hdr=1'
        Vsync     = $null     # owner lane: leave the player's setting, record it
        Lods      = @($null)  # not seeded; the shipped default 0 is the arm
    }
}

# Verdict accumulator. Script-scoped on purpose: Add-Check is called from inside Show-Summary,
# and a plain local there would be shadowed on assignment (PowerShell dynamic scoping).
$script:checks = @()

function Save-Utf8NoBom([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding($false)))
}

function Get-Knob([string]$Key) {
    # Explicit parameter > lane default > hard default.
    $d = $laneDefaults[$Lane]
    switch ($Key) {
        'Scenarios' { if ($Scenario) { return $Scenario } else { return $d.Scenarios } }
        'Width' { if ($WinWidth -gt 0) { return $WinWidth } else { return $d.Width } }
        'Height' { if ($WinHeight -gt 0) { return $WinHeight } else { return $d.Height } }
        'Warmup' { if ($Warmup -gt 0) { return $Warmup } else { return $d.Warmup } }
        'Overrides' { return $d.Overrides }
        'Vsync' { return $d.Vsync }
        'Lods' { return $d.Lods }
    }
    throw "internal: unknown knob $Key"
}

$repo = Get-Dx12RepoRoot $RepoRoot
if (-not $BenchDir) { $BenchDir = Join-Path $repo 'bench' }
$benchDir = $BenchDir
$scenarioPath = (Join-Path $repo (Get-Knob 'Scenarios'))
if (-not $Tag) { $Tag = "perf-$Lane" }
$width = Get-Knob 'Width'
$height = Get-Knob 'Height'
$warmup = Get-Knob 'Warmup'
$overrides = Get-Knob 'Overrides'
$vsync = Get-Knob 'Vsync'
$lodStates = @(Get-Knob 'Lods')   # @() keeps the shipped lane's single $null element iterable

# Arms: side x lod state. Arm names are stable: rust0, rust1, cpp0, cpp1 / rust, cpp.
$armList = @()
foreach ($side in ($Sides -split ',' | ForEach-Object { $_.Trim().ToLowerInvariant() } | Where-Object { $_ })) {
    if ($side -notin @('rust', 'cpp')) { Write-Host "FATAL unknown side '$side' (rust|cpp)"; exit 2 }
    foreach ($lod in $lodStates) {
        $name = if ($null -eq $lod) { $side } else { "$side$lod" }
        $armList += [pscustomobject]@{ Name = $name; Side = $side; Lod = $lod }
    }
}
if ($armList.Count -eq 0) { Write-Host 'FATAL -Sides resolved to no arms'; exit 2 }
if (($Sides -match 'cpp') -and -not $CppDllPath) {
    Write-Host 'REFUSED: -Sides includes cpp but -CppDllPath is empty (the frozen C++ reference DLL).'
    exit 2
}

# ---------------------------------------------------------------------------
# Paths
# ---------------------------------------------------------------------------
$instance = Resolve-Dx12Instance $InstanceId
$mcDir = $null
try {
    $instRoot = Resolve-Dx12PrismInstances $PrismInstances
    $mcDir = Join-Path (Join-Path $instRoot $instance) '.minecraft'
} catch {
    Write-Host ("WARN: Prism instances not resolvable ({0}); paths will be shown as <instance>" -f $_.Exception.Message)
}
$cfgPath = if ($mcDir) { Join-Path $mcDir 'config\redstonerender.properties' } else { '<instance>\.minecraft\config\redstonerender.properties' }
$optPath = if ($mcDir) { Join-Path $mcDir 'options.txt' } else { '<instance>\.minecraft\options.txt' }

# ---------------------------------------------------------------------------
# Small helpers (Windows PowerShell 5.1 compatible)
# ---------------------------------------------------------------------------
function Get-KeyValue([string]$Path, [string]$Key) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $m = [regex]::Match((Get-Content -LiteralPath $Path -Raw), '(?m)^\s*' + [regex]::Escape($Key) + '\s*[=:]\s*(.*)$')
    if ($m.Success) { return $m.Groups[1].Value.Trim() }
    return $null
}

function Set-KeyValue([string]$Path, [string]$Key, [string]$Value, [string]$Sep = '=') {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $lines = [IO.File]::ReadAllLines($Path)
    $re = '^(\s*' + [regex]::Escape($Key) + '\s*)([=:])(.*)$'
    $found = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $m = [regex]::Match($lines[$i], $re)
        if ($m.Success) {
            $lines[$i] = $m.Groups[1].Value + $m.Groups[2].Value + $Value
            $found = $true
        }
    }
    if (-not $found) { $lines = @($lines) + @("$Key$Sep$Value") }
    [IO.File]::WriteAllLines($Path, $lines, (New-Object Text.UTF8Encoding($false)))
}

function Get-Stats([object[]]$Values) {
    $s = @($Values | Sort-Object)
    $n = $s.Count
    if ($n -eq 0) { return $null }
    $med = if ($n % 2 -eq 1) { [double]$s[[int](($n - 1) / 2)] } else { ([double]$s[$n / 2 - 1] + [double]$s[$n / 2]) / 2.0 }
    $min = [double]$s[0]
    $max = [double]$s[$n - 1]
    $spread = if ($med -gt 0) { 100.0 * ($max - $min) / $med } else { 0.0 }
    return [pscustomobject]@{
        N         = $n
        Median    = [math]::Round($med, 2)
        Min       = [math]::Round($min, 2)
        Max       = [math]::Round($max, 2)
        SpreadPct = [math]::Round($spread, 2)
    }
}

function Format-Stats($Stats) {
    if (-not $Stats) { return 'n=0' }
    return ('n={0} median={1:N2} [{2:N2}..{3:N2}] spread={4:N2}%' -f $Stats.N, $Stats.Median, $Stats.Min, $Stats.Max, $Stats.SpreadPct)
}

function New-LegTag([string]$Arm, [int]$Round) { return ("{0}-{1}-r{2}" -f $Tag, $Arm, $Round) }

function Get-ArmsForRound([int]$Round) {
    # Interleave arms inside a round; reverse the order on alternate rounds so clock/thermal
    # drift cannot favour one arm (docs/PERFORMANCE-GUARDRAILS-2026-12-14.md section 3).
    if ($Round % 2 -eq 0) {
        $rev = @()
        for ($i = $armList.Count - 1; $i -ge 0; $i--) { $rev += $armList[$i] }
        return $rev
    }
    return $armList
}

function Resolve-RepoPath([string]$Path) {
    if (-not $Path) { return $Path }
    if ([IO.Path]::IsPathRooted($Path)) { return $Path }
    return (Join-Path $repo $Path)
}

function Get-BenchArgs([string]$LegTag, [object]$Arm) {
    # NOT $args: that is a PowerShell automatic variable.
    $benchArgs = @(
        '-Mode', 'matrix',
        '-Scenarios', $scenarioPath,
        '-Tag', $LegTag,
        '-Overrides', $overrides,
        '-WinWidth', "$width",
        '-WinHeight', "$height",
        '-MaxFps', "$MaxFps",
        '-BenchDir', $benchDir,
        '-RepoRoot', $repo,
        '-InstanceId', $instance,
        '-TimeoutSec', "$TimeoutSec"
    )
    if ($Arm.Side -eq 'cpp') {
        $benchArgs += @('-DllPath', (Resolve-RepoPath $CppDllPath))
    } elseif ($DllPath) {
        $benchArgs += @('-DllPath', (Resolve-RepoPath $DllPath))
    }
    if ($NoBuild) { $benchArgs += '-NoBuild' }
    return $benchArgs
}

# ---------------------------------------------------------------------------
# plan
# ---------------------------------------------------------------------------
function Show-Plan {
    Write-Host '=== perf-throughput: plan ==='
    Write-Host ("lane       : {0}   scenarios: {1}" -f $Lane, $scenarioPath)
    Write-Host ("operating  : {0}x{1}  warmup={2} frames  maxFps={3}  vsync={4}" -f `
            $width, $height, $warmup, $MaxFps, $(if ($null -eq $vsync) { 'as-is' } elseif ($vsync) { 'true' } else { 'false' }))
    Write-Host ("overrides  : {0}" -f $overrides)
    Write-Host ("instance   : {0}   config: {1}" -f $instance, $cfgPath)
    Write-Host ("arms       : {0}" -f (($armList | ForEach-Object { $_.Name }) -join ', '))
    Write-Host ("launches   : {0} per arm x {1} arms = {2} launches (~{3:N0} min)" -f `
            $Launches, $armList.Count, ($Launches * $armList.Count),
            ($Launches * $armList.Count * $(if ($Lane -eq 'lod') { 1.1 } else { 2.2 })))
    if (Test-Path -LiteralPath $scenarioPath) {
        $sha = (Get-FileHash -LiteralPath $scenarioPath -Algorithm SHA256).Hash.Substring(0, 16)
        Write-Host ("scenario   : sha256:{0}" -f $sha)
    } else {
        Write-Host 'scenario   : MISSING (fix before -Mode run)'
    }
    Write-Host ''
    for ($r = 1; $r -le $Launches; $r++) {
        foreach ($arm in (Get-ArmsForRound $r)) {
            $legTag = New-LegTag $arm.Name $r
            $seed = if ($null -ne $arm.Lod) { "lod_enabled=$($arm.Lod)" } else { 'lod_enabled untouched' }
            Write-Host ("leg r{0} {1,-6} tag={2}  seed: {3}" -f $r, $arm.Name, $legTag, $seed)
            $displayArgs = Get-BenchArgs $legTag $arm
            $quoted = @()
            foreach ($a in $displayArgs) {
                # Quote only what needs it, so the printed line is copy-pasteable.
                if ($a -match '[; ]') { $quoted += ('"{0}"' -f $a) } else { $quoted += $a }
            }
            Write-Host ('    powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 ' + ($quoted -join ' '))
        }
    }
    Write-Host ''
    Write-Host '--- acceptance bands (docs/PERFORMANCE-GUARDRAILS-2026-12-14.md section 4) ---'
    if ($Lane -eq 'lod') {
        Write-Host '  L1 validity    : both arm medians in [40, 95] fps; max(fps) < 0.85 x maxFps'
        Write-Host '  L2 repeatable  : per-arm (max-min)/median <= 3% at n=3, else n=5'
        Write-Host '  L3 LOD cost    : C_side = 1 - median(fps_on)/median(fps_off) (+/- the per-launch range)'
        Write-Host '  L4 tuning win  : abs(delta C) >= max(3 pp, measured spread of C), L2 passing on both arms'
        Write-Host '  L5 W7 wording  : fps_rust(lod=1) >= 0.90 x fps_cpp(lod=1) at the same operating point'
    } else {
        Write-Host '  S1 limiter     : max(fps) < 0.85 x maxFps (and < 95 fps for a >= 0.8 s window)'
        Write-Host '  S2 state       : same hdr value and same vsync state on both arms'
        Write-Host '  S3 repeatable  : per-arm spread <= 2.5% at n=3, else n=5'
        Write-Host '  S4 gate        : median(fps_rust)/median(fps_cpp) >= 0.95, no id-paired row < 0.90'
        Write-Host '  S5 baseline    : comparison with bench/baseline-matrix.jsonl is CHECK, never PASS/FAIL'
    }
    Write-Host ''
    Write-Host 'No client was launched. -Mode run is the only mode that does.'
}

# ---------------------------------------------------------------------------
# run
# ---------------------------------------------------------------------------
function Invoke-Legs {
    if (-not (Test-Path -LiteralPath $scenarioPath)) { Write-Host "FATAL scenario file missing: $scenarioPath"; exit 2 }
    if ($mcDir -and -not (Test-Path -LiteralPath $cfgPath)) {
        Write-Host ("FATAL redstonerender.properties not found: {0} (launch the client once, or pass -InstanceId)" -f $cfgPath)
        exit 2
    }
    if ($mcDir -and -not (Test-Path -LiteralPath $optPath)) {
        Write-Host ("FATAL options.txt not found: {0}" -f $optPath)
        exit 2
    }
    New-Item -ItemType Directory -Force -Path $benchDir | Out-Null

    # Snapshot the two files this script edits; restore byte-for-byte in `finally`.
    $cfgBytes = if ($cfgPath -and (Test-Path -LiteralPath $cfgPath)) { [IO.File]::ReadAllBytes($cfgPath) } else { $null }
    $optBytes = if ($optPath -and (Test-Path -LiteralPath $optPath)) { [IO.File]::ReadAllBytes($optPath) } else { $null }

    $disp = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -First 1
    $state = [ordered]@{
        schema      = 'perf-throughput/1'
        lane        = $Lane
        startedAt   = (Get-Date).ToString('o')
        gitHead     = $(try { (& git -C $repo rev-parse HEAD 2>$null | Select-Object -First 1) } catch { 'unknown' })
        instance    = $instance
        scenarios   = $scenarioPath
        scenarioSha = if (Test-Path -LiteralPath $scenarioPath) { (Get-FileHash -LiteralPath $scenarioPath -Algorithm SHA256).Hash } else { 'missing' }
        width       = $width
        height      = $height
        warmup      = $warmup
        maxFps      = $MaxFps
        overrides   = $overrides
        vsyncBefore = (Get-KeyValue $optPath 'enableVsync')
        vsyncLane   = if ($null -eq $vsync) { 'as-is' } else { "$vsync" }
        display     = if ($disp) { ('{0} {1}x{2}@{3}Hz' -f $disp.Name, $disp.CurrentHorizontalResolution, $disp.CurrentVerticalResolution, $disp.CurrentRefreshRate) } else { 'unknown' }
        lodBefore   = (Get-KeyValue $cfgPath 'lod_enabled')
        dllSha      = $(if ($DllPath -and (Test-Path -LiteralPath (Resolve-RepoPath $DllPath))) { (Get-FileHash -LiteralPath (Resolve-RepoPath $DllPath) -Algorithm SHA256).Hash } else { 'missing' })
        cppDllSha   = $(if ($CppDllPath -and (Test-Path -LiteralPath (Resolve-RepoPath $CppDllPath))) { (Get-FileHash -LiteralPath (Resolve-RepoPath $CppDllPath) -Algorithm SHA256).Hash } else { 'n/a' })
        legs        = @()
    }
    Write-Host ("adapter/display : {0}" -f $state.display)
    Write-Host ("options before  : maxFps={0} enableVsync={1}" -f (Get-KeyValue $optPath 'maxFps'), $state.vsyncBefore)
    Write-Host ("config before   : lod_enabled={0}" -f $state.lodBefore)

    $failed = 0
    try {
        # Limiter/vsync for the tuning lane. The owner lane keeps whatever ships.
        if ($null -ne $vsync) {
            Set-KeyValue $optPath 'maxFps' "$MaxFps" ':'
            Set-KeyValue $optPath 'enableVsync' $(if ($vsync) { 'true' } else { 'false' }) ':'
        } else {
            Set-KeyValue $optPath 'maxFps' "$MaxFps" ':'
        }
        if ($warmup -ge 1500) { Set-KeyValue $cfgPath 'bench_phase_timeout_sec' '120' '=' }

        for ($r = 1; $r -le $Launches; $r++) {
            foreach ($arm in (Get-ArmsForRound $r)) {
                if ($null -ne $arm.Lod) { Set-KeyValue $cfgPath 'lod_enabled' "$($arm.Lod)" '=' }
                $legTag = New-LegTag $arm.Name $r
                $benchArgs = Get-BenchArgs $legTag $arm
                Write-Host ''
                Write-Host ("=== leg r{0} arm={1} tag={2} lod={3} ===" -f $r, $arm.Name, $legTag, $(if ($null -eq $arm.Lod) { 'as-is' } else { $arm.Lod }))
                & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'bench.ps1') @benchArgs
                $rc = $LASTEXITCODE
                $state.legs += [ordered]@{ round = $r; arm = $arm.Name; tag = $legTag; exit = $rc }
                if ($rc -ne 0) {
                    $failed++
                    Write-Host ("WARN leg {0} exited {1} (rows may still exist; summarize reads the JSONL)" -f $legTag, $rc)
                }
            }
        }
    } finally {
        if ($cfgBytes -and (Test-Path -LiteralPath $cfgPath)) { [IO.File]::WriteAllBytes($cfgPath, $cfgBytes) }
        if ($optBytes -and (Test-Path -LiteralPath $optPath)) { [IO.File]::WriteAllBytes($optPath, $optBytes) }
        $state.restoredAt = (Get-Date).ToString('o')
        $state.lodAfter = (Get-KeyValue $cfgPath 'lod_enabled')
        $state.vsyncAfter = (Get-KeyValue $optPath 'enableVsync')
        $statePath = Join-Path $benchDir ("perf-state-{0}.json" -f $Tag)
        Save-Utf8NoBom $statePath ($state | ConvertTo-Json -Depth 6)
        Write-Host ''
        Write-Host ("restored: lod_enabled={0} enableVsync={1} maxFps={2}" -f `
                $state.lodAfter, $state.vsyncAfter, (Get-KeyValue $optPath 'maxFps'))
        Write-Host ("state    : {0}" -f $statePath)
    }
    if ($failed -gt 0) { Write-Host ("{0} leg(s) failed; rows for the others are still usable" -f $failed) }
}

# ---------------------------------------------------------------------------
# summarize
# ---------------------------------------------------------------------------
function Read-Rows {
    $files = @(Get-ChildItem -LiteralPath $benchDir -Filter ("matrix-{0}*.jsonl" -f $Tag) -ErrorAction SilentlyContinue | Sort-Object Name)
    $rows = @()
    foreach ($f in $files) {
        $m = [regex]::Match($f.Name, '^matrix-(.+)-r(\d+)\.jsonl$')
        $tagBase = if ($m.Success) { $m.Groups[1].Value } else { $f.BaseName }
        $arm = ($tagBase -split '-')[-1]
        $round = if ($m.Success) { [int]$m.Groups[2].Value } else { 0 }
        foreach ($line in (Get-Content -LiteralPath $f.FullName)) {
            if (-not $line.Trim()) { continue }
            try { $o = $line | ConvertFrom-Json } catch { continue }
            # Presence check, not truthiness: the config writes the string "0".
            $lod = ''
            if ($o.effectiveConfig) {
                $lodProp = $o.effectiveConfig.PSObject.Properties['lod_enabled']
                if ($lodProp) { $lod = [string]$lodProp.Value }
            }
            $rows += [pscustomobject]@{
                File    = $f.Name
                Arm     = $arm
                Round   = $round
                Id      = [string]$o.id
                Fps     = $(if ($null -ne $o.fps) { [double]$o.fps } else { [double]::NaN })
                Valid   = [bool]$o.fpsValid
                Seconds = $o.seconds
                Warmup  = $o.warmupFrames
                Lod     = [string]$lod
                Hdr     = if ($o.effectiveConfig) { [string]$o.effectiveConfig.hdr } else { '' }
                Dll     = if ($o.build) { [string]$o.build.dllSha256 } else { '' }
                Warn    = (($o.warnings | ForEach-Object { [string]$_ }) -join '; ')
            }
        }
    }
    return $rows
}

function Show-Summary {
    $rows = @(Read-Rows)
    Write-Host '=== perf-throughput: summary ==='
    Write-Host ("lane/tag   : {0} / {1}   rows: {2}" -f $Lane, $Tag, $rows.Count)
    $statePath = Join-Path $benchDir ("perf-state-{0}.json" -f $Tag)
    if (Test-Path -LiteralPath $statePath) {
        $runState = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
        Write-Host ("state      : vsync={0} (before) display={1} maxFps={2} warmup={3}" -f `
                $runState.vsyncBefore, $runState.display, $runState.maxFps, $runState.warmup)
        Write-Host ("             dll={0} cpp={1}" -f `
                "$($runState.dllSha)".Substring(0, [Math]::Min(8, "$($runState.dllSha)".Length)),
                "$($runState.cppDllSha)".Substring(0, [Math]::Min(8, "$($runState.cppDllSha)".Length)))
    } else {
        Write-Host 'state      : MISSING perf-state-<tag>.json (vsync / HDR / display state unrecorded)'
    }
    if ($rows.Count -eq 0) {
        Write-Host ("no rows matched {0}\matrix-{1}*.jsonl" -f $benchDir, $Tag)
        exit 2
    }
    $bad = @($rows | Where-Object { -not $_.Valid -or [double]::IsNaN($_.Fps) })
    if ($bad.Count -gt 0) {
        Write-Host ("discarded  : {0} row(s) with fpsValid=false" -f $bad.Count)
        $rows = @($rows | Where-Object { $_.Valid -and -not [double]::IsNaN($_.Fps) })
    }

    $script:checks = @()
    function Add-Check([string]$Id, [string]$What, [bool]$Pass, [string]$Detail) {
        $script:checks += [pscustomobject]@{ Id = $Id; What = $What; Pass = $Pass; Detail = $Detail }
    }

    Write-Host ''
    # Arms come from the rows on disk, so summarize works without repeating -Sides. -Sides, when
    # given explicitly, is a filter.
    $presentArms = @($rows | ForEach-Object { $_.Arm } | Sort-Object -Unique)
    if ($script:sidesExplicit) {
        $armNames = @($armList | ForEach-Object { $_.Name } | Where-Object { $_ -in $presentArms })
    } else {
        $order = @('rust0', 'rust1', 'cpp0', 'cpp1', 'rust', 'cpp')
        $armNames = @($order | Where-Object { $_ -in $presentArms })
        foreach ($extra in $presentArms) { if ($extra -notin $armNames) { $armNames += $extra } }
    }
    $armStats = @{}
    foreach ($name in $armNames) {
        $ar = @($rows | Where-Object { $_.Arm -eq $name })
        if ($ar.Count -eq 0) { continue }
        # One value per LAUNCH (median of that launch's rows), so n is launches, not rows.
        $rounds = @($ar | ForEach-Object { $_.Round } | Sort-Object -Unique)
        $launchVals = @()
        foreach ($rd in $rounds) {
            $rv = @($ar | Where-Object { $_.Round -eq $rd } | ForEach-Object { $_.Fps })
            $launchVals += (Get-Stats $rv).Median
        }
        $st = Get-Stats $launchVals
        $st | Add-Member -NotePropertyName Launches -NotePropertyValue $rounds.Count -Force
        $armStats[$name] = $st
        Write-Host ("  {0,-6} : {1}  lod={2}  hdr={3}  dll={4}" -f `
                $name, (Format-Stats $st), (($ar | ForEach-Object { $_.Lod } | Sort-Object -Unique) -join '/'),
                (($ar | ForEach-Object { $_.Hdr } | Sort-Object -Unique) -join '/'),
                (($ar | ForEach-Object { if ($_.Dll) { $_.Dll.Substring(0, 8) } else { '?' } } | Sort-Object -Unique) -join '/'))
        if ($rounds.Count -lt 3) {
            Write-Host ("           ! {0} launch(es) < 3: this is a SAMPLE, not a verdict" -f $rounds.Count)
        }
    }

    # Limiter / operating-point validity, every arm (deterministic order).
    $capLimit = 0.85 * $MaxFps
    foreach ($k in $armNames) {
        $st = $armStats[$k]
        if (-not $st) { continue }
        Add-Check 'cap' ("max(fps) < 0.85 x maxFps ({0:N0})" -f $capLimit) ($st.Max -lt $capLimit) ("{0}: max={1:N2}" -f $k, $st.Max)
        Add-Check 'window' 'median fps <= 95 (75-frame window >= 0.8 s)' ($st.Median -le 95.0) ("{0}: median={1:N2}" -f $k, $st.Median)
    }

    if ($Lane -eq 'lod') {
        foreach ($side in @('rust', 'cpp')) {
            $off = $armStats["$($side)0"]; $on = $armStats["$($side)1"]
            if ($off -and $on) {
                Add-Check 'L2' ("{0} A/A spread <= 3%" -f $side) (($off.SpreadPct -le 3.0) -and ($on.SpreadPct -le 3.0)) `
                    ("{0}0={1:N2}% {0}1={2:N2}%" -f $side, $off.SpreadPct, $on.SpreadPct)
            }
        }
        $c = @{}
        foreach ($side in @('rust', 'cpp')) {
            $off = $armStats["$($side)0"]; $on = $armStats["$($side)1"]
            if ($off -and $on -and $off.Median -gt 0) {
                # Cost = the fraction of the off-arm frame time the LOD arm adds.
                $c[$side] = 100.0 * (1.0 - ($on.Median / $off.Median))
                Write-Host ("  LOD cost {0,-4}: {1:N1} %  (off {2:N2} / on {3:N2} fps)" -f $side, $c[$side], $off.Median, $on.Median)
            }
        }
        if ($c['rust'] -and $c['cpp']) {
            Write-Host ("  cost ratio   : {0:N2}x (rust/cpp)" -f ($c['rust'] / $c['cpp']))
            $fpsRatio = $armStats['rust1'].Median / $armStats['cpp1'].Median
            Add-Check 'L5' 'fps_rust(lod=1) >= 0.90 x fps_cpp(lod=1)' ($fpsRatio -ge 0.90) ("ratio={0:N3}" -f $fpsRatio)
        } else {
            Write-Host '  L5 not evaluable: need both sides (run -Sides rust,cpp)'
        }
    } else {
        if ($armStats['rust'] -and $armStats['cpp']) {
            $ratio = $armStats['rust'].Median / $armStats['cpp'].Median
            Add-Check 'S3' 'per-arm spread <= 2.5%' (($armStats['rust'].SpreadPct -le 2.5) -and ($armStats['cpp'].SpreadPct -le 2.5)) `
                ("rust={0:N2}% cpp={1:N2}%" -f $armStats['rust'].SpreadPct, $armStats['cpp'].SpreadPct)
            Add-Check 'S4' 'median(fps_rust)/median(fps_cpp) >= 0.95' ($ratio -ge 0.95) ("ratio={0:N3}" -f $ratio)
            $hdrRust = (@($rows | Where-Object { $_.Arm -eq 'rust' } | ForEach-Object { $_.Hdr } | Sort-Object -Unique) -join '/')
            $hdrCpp = (@($rows | Where-Object { $_.Arm -eq 'cpp' } | ForEach-Object { $_.Hdr } | Sort-Object -Unique) -join '/')
            Add-Check 'S2' 'hdr config identical on both arms' ($hdrRust -eq $hdrCpp) ("rust={0} cpp={1}" -f $hdrRust, $hdrCpp)
            foreach ($id in (@($rows | ForEach-Object { $_.Id } | Sort-Object -Unique))) {
                $r = @($rows | Where-Object { $_.Arm -eq 'rust' -and $_.Id -eq $id } | ForEach-Object { $_.Fps })
                $p = @($rows | Where-Object { $_.Arm -eq 'cpp' -and $_.Id -eq $id } | ForEach-Object { $_.Fps })
                if ($r.Count -gt 0 -and $p.Count -gt 0) {
                    $pr = (Get-Stats $r).Median / (Get-Stats $p).Median
                    Add-Check ("S4-pair {0}" -f $id) 'id-paired ratio >= 0.90' ($pr -ge 0.90) ("ratio={0:N3}" -f $pr)
                }
            }
        } else {
            Write-Host '  S3/S4 not evaluable: need both sides (run -Sides rust,cpp)'
        }
    }

    Write-Host ''
    $fail = 0
    foreach ($chk in $script:checks) {
        $tagTxt = if ($chk.Pass) { 'PASS' } else { 'FAIL'; }
        if (-not $chk.Pass) { $fail++ }
        Write-Host ("  {0,-14} {1,-4} {2}  [{3}]" -f $chk.Id, $tagTxt, $chk.What, $chk.Detail)
    }
    Write-Host ''
    if ($fail -gt 0) {
        Write-Host ("BAND RESULT: FAIL ({0} check(s)); see the doc section 4 for the band and its waiver." -f $fail)
        if (@($script:checks | Where-Object { -not $_.Pass -and $_.Id -eq 'window' }).Count -gt 0) {
            Write-Host '  window FAIL: the operating point is too light for a 0.8 s fps window.'
            Write-Host '  Step EVERY arm up the resolution ladder and re-run the lane; do not mix operating points.'
        }
    } else {
        Write-Host 'BAND RESULT: PASS (report median + spread + A/A; see the doc section 5 for what must travel with it)'
    }

    $out = [ordered]@{
        schema = 'perf-summary/1'
        lane   = $Lane
        tag    = $Tag
        rows   = $rows.Count
        arms   = $armStats
        checks = $script:checks
        fail   = $fail
    }
    $outPath = Join-Path $benchDir ("perf-summary-{0}.json" -f $Tag)
    Save-Utf8NoBom $outPath ($out | ConvertTo-Json -Depth 6)
    Write-Host ("wrote {0}" -f $outPath)
    if ($fail -gt 0) { exit 1 }
}

# ---------------------------------------------------------------------------
switch ($Mode) {
    'plan' { Show-Plan }
    'run' { Invoke-Legs }
    'summarize' { Show-Summary }
}
