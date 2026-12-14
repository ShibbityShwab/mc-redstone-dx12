# check.ps1 - one command that answers "is this checkout still good?".
#
#   .\scripts\check.ps1                 # build Rust DLL + java, then full matrix vs baseline
#   .\scripts\check.ps1 -Fast           # build, then one smoke scenario (~15 s in-world)
#   .\scripts\check.ps1 -SkipBuild      # gate the already-built payload
#   .\scripts\check.ps1 -KeepClient     # leave the client in-world when done
#
# Exit code 0 = PASS, 1 = FAIL (build, launch, missing rows, regression, missing
# no-regression log lines). This is the gate a swarm runs before declaring main green.
#
# Why the numbers are compared here instead of trusting the harness report verdict:
# the report deliberately marks every row CHECK when the DLL or jar hash differs
# from the baseline ("baseline invalidated"). Any rebuild produces a new PE
# timestamp, so that verdict is expected after a rebuild and cannot be a pass/fail
# gate. The renderer numbers (mask means, fps) are the regression signal and are
# compared here with the same tolerances the report uses. Determinism is reported
# by the harness (the raw RT mask has a documented sample-level noise floor), not
# gated here.
#
# Run with powershell.exe -NoProfile -ExecutionPolicy Bypass -File on a machine
# whose execution policy is Restricted (see scripts\common.ps1).
param(
    [switch]$SkipBuild,
    [switch]$Fast,
    [switch]$KeepClient,
    [string]$Scenarios = '',
    [string]$Tag = 'check',
    [int]$TimeoutSec = 900,
    [string]$RepoRoot = '',
    # Factory lane: target a dedicated instance and never kill an unowned client.
    [string]$InstanceId = '',
    [switch]$PidScoped,
    [string]$ClientStateFile = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$benchDir = Join-Path $repo 'bench'
$baselinePath = Join-Path $benchDir 'baseline-matrix.jsonl'
$ps = 'powershell.exe'
$psCommon = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File')

$failures = New-Object System.Collections.Generic.List[string]
function Fail([string]$m) { Write-Host ("FAIL: " + $m) -ForegroundColor Red; $failures.Add($m) | Out-Null }
function Pass([string]$m) { Write-Host ("ok:   " + $m) -ForegroundColor Green }

function Invoke-Step([string]$label, [string]$script, [string[]]$arguments) {
    Write-Host ""
    Write-Host ("== " + $label + " ==") -ForegroundColor Cyan
    # Windows PowerShell 5.1 turns a native child's stderr into a terminating
    # NativeCommandError when the caller's ErrorActionPreference is Stop, and the
    # harness python emits a harmless DeprecationWarning on stderr. Keep this call
    # non-terminating; the child's exit code is the signal.
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $out = & $ps @psCommon $script @arguments 2>&1
    } finally {
        $ErrorActionPreference = $oldEap
    }
    $rc = $LASTEXITCODE
    $out | ForEach-Object { Write-Host ("  " + [string]$_) }
    if ($rc -ne 0) { Fail ("$label exited $rc") }
    return [pscustomobject]@{ Exit = $rc; Output = ($out -join "`n") }
}

if ($Fast -and -not $Scenarios) { $Scenarios = Join-Path $benchDir 'scenarios\smoke.json' }
if (-not $Scenarios) { $Scenarios = Join-Path $benchDir 'scenarios\sun-times.json' }
if (-not (Test-Path $Scenarios)) { throw "scenario file not found: $Scenarios" }
if (-not (Test-Path $baselinePath)) {
    throw ("no committed baseline at " + $baselinePath +
        "`n       Record one with: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 " +
        "-Mode matrix -Scenarios .\bench\scenarios\sun-times.json -Tag baseline -UpdateBaseline")
}

Write-Host ("=== check.ps1  repo=" + $repo)
Write-Host ("scenarios: " + $Scenarios)
Write-Host ("baseline : " + $baselinePath)

# ---------------------------------------------------------------------------
# 1. Build (Rust renderer from renderer/, java from java-mod/) unless -SkipBuild.
# ---------------------------------------------------------------------------
if (-not $SkipBuild) {
    $null = Invoke-Step 'build renderer' (Join-Path $PSScriptRoot 'build-renderer.ps1') @('-RepoRoot', $repo)
    $deployArgs = @('-NoLaunch', '-RepoRoot', $repo)
    if ($InstanceId) { $deployArgs += @('-InstanceId', $InstanceId) }
    if ($PidScoped) { $deployArgs += @('-PidScoped') }
    if ($ClientStateFile) { $deployArgs += @('-ClientStateFile', $ClientStateFile) }
    $null = Invoke-Step 'build + package java' (Join-Path $PSScriptRoot 'deploy-dx12-26.4.ps1') $deployArgs
}

# ---------------------------------------------------------------------------
# 2. Run the matrix (this launches the client; it owns it for the run).
# ---------------------------------------------------------------------------
$benchArgs = @('-Mode', 'matrix', '-Scenarios', $Scenarios, '-Tag', $Tag, '-NoBuild', '-RepoRoot', $repo)
if ($InstanceId) { $benchArgs += @('-InstanceId', $InstanceId) }
if ($PidScoped) { $benchArgs += @('-PidScoped') }
if ($ClientStateFile) { $benchArgs += @('-ClientStateFile', $ClientStateFile) }
if ($KeepClient) { $benchArgs += '-KeepClient' }
$bench = Invoke-Step 'bench matrix' (Join-Path $PSScriptRoot 'bench.ps1') $benchArgs
if ($bench.Exit -ne 0) { $failures.Add('bench failed') | Out-Null }

$jsonl = Join-Path $benchDir ("matrix-$Tag.jsonl")
if (-not (Test-Path $jsonl)) {
    throw "bench run produced no $jsonl"
}

# ---------------------------------------------------------------------------
# 3. Compare renderer numbers with the committed baseline.
# ---------------------------------------------------------------------------
function Get-SeriesMean($text) {
    if (-not $text) { return $null }
    $vals = @()
    foreach ($tok in ([string]$text).Split(' ', [StringSplitOptions]::RemoveEmptyEntries)) {
        $eq = $tok.IndexOf('=')
        if ($eq -lt 0) { continue }
        $v = 0.0
        if ([double]::TryParse($tok.Substring($eq + 1), [ref]$v)) { $vals += $v }
    }
    if ($vals.Count -eq 0) { return $null }
    return ($vals | Measure-Object -Average).Average
}

$current = @(Get-Content $jsonl | ForEach-Object { if ($_ -and $_.Trim()) { $_ | ConvertFrom-Json } })
$baseline = @(Get-Content $baselinePath | ForEach-Object { if ($_ -and $_.Trim()) { $_ | ConvertFrom-Json } })
Write-Host ""
Write-Host ("== numeric gate: " + $current.Count + " current row(s), " + $baseline.Count + " baseline row(s) ==") -ForegroundColor Cyan

function Find-BaselineRow($row, [int]$index) {
    if ($Fast) {
        # smoke.json has one row; compare it with the baseline's first t-09000 row.
        return $baseline | Where-Object { $_.id -eq 't-09000' } | Select-Object -First 1
    }
    if ($index -lt $baseline.Count) { return $baseline[$index] }
    return $null
}

# With the all-Redstone-on shipped profile the Frame-Generation present path makes the
# rendered-fps series noisier than before: measured run-to-run spread is up to ~9% on the
# same build (matrix-allon/allon3/gate1/gate2). Masks are unaffected, so the fps gate is
# 10% for this profile while masks stay at 10%. Documented in docs/ALL-REDSTONE-ON-2026-12-09.md.
# 2026-12-10: this host also shows occasional 10-15% slow rows from background
# processes (Chrome/Discord/DSH GUI and orchestration jobs); a single random row
# would flip the gate half the time. Mitigations: the baseline is recorded as a
# per-row median of 3 runs (scripts/baseline-median.ps1) and the fps tolerance is
# 15% here (masks/images stay at 10%). A real fps regression must exceed 15% to
# count; correctness still comes from the mask/image rows and the log lines.
$tolFps = 15.0
$tolMask = 10.0
$checked = 0
for ($i = 0; $i -lt $current.Count; $i++) {
    $row = $current[$i]
    $base = Find-BaselineRow $row $i
    if ($null -eq $base) { Fail ("row $i (" + $row.id + ") has no baseline counterpart"); continue }
    $bits = @()
    if ($null -ne $row.fps -and $null -ne $base.fps -and [double]$base.fps -gt 0) {
        $d = 100.0 * ([double]$row.fps - [double]$base.fps) / [double]$base.fps
        $bits += ("fps {0:N1} ({1:+0.0;-0.0}%)" -f [double]$row.fps, $d)
        if ([Math]::Abs($d) -gt $tolFps) { Fail ("$($row.id): fps $([Math]::Round($d,1))% off baseline") }
    }
    foreach ($field in @('maskRaw', 'maskHand', 'maskResolved')) {
        $cm = Get-SeriesMean $row.$field
        $bm = Get-SeriesMean $base.$field
        if ($null -eq $cm -or $null -eq $bm -or $bm -eq 0) { continue }
        $d = 100.0 * ($cm - $bm) / $bm
        $bits += ("$field {0:N3} ({1:+0.0;-0.0}%)" -f $cm, $d)
        if ([Math]::Abs($d) -gt $tolMask) { Fail ("$($row.id): $field $([Math]::Round($d,1))% off baseline") }
    }
    Write-Host ("  [" + $i + "] " + $row.id + "  " + ($bits -join '  '))
    $checked++
}
if ($checked -eq 0) { Fail 'no rows compared against the baseline' } else { Pass ("$checked row(s) within tolerance") }

# ---------------------------------------------------------------------------
# 4. No-regression log lines (AGENTS.md §5), from this run's channels only.
# ---------------------------------------------------------------------------
$instRoot = Resolve-Dx12PrismInstances ''
$mc = Join-Path (Join-Path $instRoot (Resolve-Dx12Instance $InstanceId)) '.minecraft'
$latest = Join-Path $mc 'logs\latest.log'
$diagPath = Join-Path $repo 'dll-diag.log'
$diagLines = @()
if (Test-Path $diagPath) {
    $all = @(Get-Content $diagPath)
    $start = 0
    for ($i = $all.Count - 1; $i -ge 0; $i--) {
        if ($all[$i] -match 'diag log opened') { $start = $i; break }
    }
    if ($all.Count -gt $start) { $diagLines = @($all[$start..($all.Count - 1)]) }
}
$latestLines = if (Test-Path $latest) { @(Get-Content $latest) } else { @() }
Write-Host ""
Write-Host "== no-regression log lines ==" -ForegroundColor Cyan
$checks = @(
    @{ Name = 'latest.log: dx12 backend up';      Lines = $latestLines; Pattern = 'configureSurface: .* ok=true' },
    @{ Name = 'latest.log: RT first dispatch';    Lines = $latestLines; Pattern = '\[rt-shadow\] first dispatch ok' },
    @{ Name = 'latest.log: hand-denoise dispatch'; Lines = $latestLines; Pattern = '\[rt-shadow\] first hand-denoised dispatch ok' },
    @{ Name = 'latest.log: sun cone ratio=1.00';  Lines = $latestLines; Pattern = 'sun cone: rt_sun_angle=.*ratio=1\.00' },
    @{ Name = 'dll-diag: FSR4 blit-path dispatch'; Lines = $diagLines; Pattern = '\[dx12-fsr\] blit-path dispatch ok' },
    @{ Name = 'dll-diag: HUD composite';            Lines = $diagLines; Pattern = '\[dx12-hud\] composite ok' },
    @{ Name = 'dll-diag: TLAS built, tlasFail=0';   Lines = $diagLines; Pattern = 'rt-shadow scene: .*tlasFail=0' }
)
# The per-5s periodic lines (`rt-shadow ok #N`, `rt-hand ok #N` — note: no square brackets in
# the native log; latest.log adds [rt-shadow] for the Java lines) only appear once the client
# has been in-world for more than one log interval. -Fast is a ~10 s smoke run, so it gates the
# first-dispatch lines instead; the full matrix run must show the periodic ones.
if (-not $Fast) {
    $checks += @{ Name = 'dll-diag: rt-shadow ok (spp/built)'; Lines = $diagLines; Pattern = 'rt-shadow ok #\d+: .*spp=4.*sunAngle=' }
    $checks += @{ Name = 'dll-diag: rt-hand ok depth/mv REAL'; Lines = $diagLines; Pattern = 'rt-hand ok #\d+: .*depth=REAL.*mv=REAL' }
    # The shipped profile is all-Redstone-on since 2026-12-09: every AMD feature must
    # actually be active in a normal run, not just enabled in the config file.
    $checks += @{ Name = 'dll-diag: Ray Regeneration direct-diffuse'; Lines = $diagLines; Pattern = 'rt-denoise ok #\d+: .*signal=direct-diffuse' }
    $checks += @{ Name = 'dll-diag: Frame Generation 2.00x'; Lines = $diagLines; Pattern = '\[dx12-fg\] stats: .*uplift=2\.00x' }
    $checks += @{ Name = 'dll-diag: FG presentCallback fails=0'; Lines = $diagLines; Pattern = 'presentCallback stats: .*fails=0' }
    $checks += @{ Name = 'dll-diag: Radiance Caching active'; Lines = $diagLines; Pattern = '\[dx12-nrc-gi\] metric' }
}
foreach ($c in $checks) {
    $hit = @($c.Lines | Select-String -Pattern $c.Pattern -ErrorAction SilentlyContinue)
    if ($hit.Count -gt 0) { Pass $c.Name } else { Fail ($c.Name + ' (pattern: ' + $c.Pattern + ')') }
}
# Water surface visibility is pose-dependent; report it, do not gate on it here.
$water = @($latestLines | Select-String -Pattern 'WaterMaskSampler RESOLVED')
if ($water.Count -gt 0) { Pass 'water: WaterMaskSampler RESOLVED' }
else { Write-Host 'note: water mask RESOLVED line absent (this pose shows no water surface); S1 sweep re-checks it' -ForegroundColor Yellow }

# ---------------------------------------------------------------------------
Write-Host ""
if ($failures.Count -gt 0) {
    Write-Host ("CHECK RESULT: FAIL (" + $failures.Count + " item(s))") -ForegroundColor Red
    exit 1
}
Write-Host "CHECK RESULT: PASS" -ForegroundColor Green
exit 0
