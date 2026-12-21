# check.ps1 - one command that answers "is this checkout still good?".
#
#   .\scripts\check.ps1                 # build Rust DLL + java, then full matrix vs baseline
#   .\scripts\check.ps1 -Fast           # build, then 3 same-build smoke launches; gate median fps
#   .\scripts\check.ps1 -Fast -SmokeFpsRepeats 5   # same, with 5 launches (allowed range 3..9)
#   .\scripts\check.ps1 -SkipBuild      # gate the already-built payload
#   .\scripts\check.ps1 -KeepClient     # leave the client in-world when done
#   .\scripts\check.ps1 -Fast -DryRun   # print the planned launches; no build/client/writes
#   .\scripts\check.ps1 -SelfTest       # exercise the mask gate + log patterns on fixtures;
#                                       # no build, no client, no launch, no file writes
#   .\scripts\check.ps1 -SkipBuild -InstanceId DX12-26.4-factory -PidScoped `
#       -ClientStateFile bench\check-client-state.json
#
# Exit code 0 = PASS, 1 = FAIL (build, launch, missing rows, regression, missing
# no-regression log lines, dropped mask coverage). This is the gate a swarm runs
# before declaring main green.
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
# Mask gate (W7 audit gate G8): a mask field is compared only when both sides have a
# parseable series. A baseline row that HAS a mask series and a current row that has
# none is now a hard FAIL, and so is a run with zero comparable mask series (e.g. a
# new Rust baseline recorded while the mask readback was diagnostic-only). The only
# opt-out is the explicit, documented reduced gate
#     -AllowMaskDrop -MaskDropReason "<owner-approved reason>"
# which prints the waiver plus covered/dropped/missing counts on every run, so a
# reduced gate can never pass silently.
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
    [string]$ClientStateFile = '',
    # -Fast fps robustness: 0 = auto (3 launches), otherwise 3..9 launches. Each
    # launch warms up 600 frames and measures a 600-frame window at maxFps=240;
    # the committed baseline fps is compared with the median, never refreshed.
    [int]$SmokeFpsRepeats = 0,
    # Documented reduced mask gate (owner-approved). An unparsable/absent baseline mask
    # series is a hard failure unless this pair is supplied, and the waiver is printed.
    [switch]$AllowMaskDrop,
    [string]$MaskDropReason = '',
    # Print the build/bench launch plan and exit; no build, client, GPU or writes.
    [switch]$DryRun,
    # Fixture-only gate self-check: no build, no client, no launch, no writes.
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 'smoke-fps-lib.ps1')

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

# ---------------------------------------------------------------------------
# Gate helpers. Keep the parsing/verdict/pattern logic in functions: -SelfTest
# exercises exactly these on fixtures (no build, no client, no launch).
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

# Classify one mask field for one row.
#   ok / regression            both sides comparable
#   dropped                    baseline has a series, current row has none  -> FAIL by default
#   missing                    neither side has a series                    -> FAIL by default
#   added                      only the current row has a series (new coverage, cannot compare)
#   not-applicable             current/baseline row ran with rt_shadows=0
#   baseline-zero              baseline series parses to mean 0 (unusable relative anchor)
# The old gate `continue`d on every non-comparable case, which is how a Rust baseline
# with empty mask series could pass with zero mask coverage (W7 gate G8).
function Get-MaskVerdict($Row, $Base, [string]$Field, [double]$Tolerance) {
    $cm = Get-SeriesMean ([string]$Row.$Field)
    $bm = Get-SeriesMean ([string]$Base.$Field)
    if ($null -ne $bm -and $bm -ne 0) {
        if ($null -eq $cm) {
            return [pscustomobject]@{ Kind = 'dropped'; Current = $null; Base = $bm; DeltaPct = $null }
        }
        $d = 100.0 * ($cm - $bm) / $bm
        $kind = if ([Math]::Abs($d) -gt $Tolerance) { 'regression' } else { 'ok' }
        return [pscustomobject]@{ Kind = $kind; Current = $cm; Base = $bm; DeltaPct = $d }
    }
    if ($null -ne $bm -and $bm -eq 0) {
        return [pscustomobject]@{ Kind = 'baseline-zero'; Current = $cm; Base = $bm; DeltaPct = $null }
    }
    if ($null -ne $cm) {
        return [pscustomobject]@{ Kind = 'added'; Current = $cm; Base = $null; DeltaPct = $null }
    }
    $rtShadows = $null
    if ($null -ne $Row.effectiveConfig) { $rtShadows = $Row.effectiveConfig.rt_shadows }
    if ($null -ne $rtShadows -and [string]$rtShadows -eq '0') {
        return [pscustomobject]@{ Kind = 'not-applicable'; Current = $null; Base = $null; DeltaPct = $null }
    }
    return [pscustomobject]@{ Kind = 'missing'; Current = $null; Base = $null; DeltaPct = $null }
}

# Aggregate coverage decision. Zero comparable series is a failure unless the
# documented opt-out is active; a partial baseline (some rows with masks) fails too.
function Get-MaskCoverageResult([int]$Compared, [int]$Dropped, [int]$Missing, [int]$Added, [bool]$Waived) {
    $zero = ($Compared -eq 0 -and $Added -eq 0)
    $fail = (-not $Waived) -and (($Dropped -gt 0) -or ($Missing -gt 0) -or $zero)
    return [pscustomobject]@{ Fail = $fail; ZeroCoverage = $zero; Waived = $Waived }
}

function New-FixtureRow([string]$Id, [string]$Raw, [string]$Hand, [string]$Resolved, [string]$RtShadows) {
    return [pscustomobject]@{
        id = $Id
        maskRaw = $Raw
        maskHand = $Hand
        maskResolved = $Resolved
        effectiveConfig = [pscustomobject]@{ rt_shadows = $RtShadows }
    }
}

# No-regression log contract (AGENTS.md section 5). Patterns must match both the frozen
# C++ oracle text and the Rust renderer text without weakening the assertion:
#   * rt-hand:    C++ `rt-hand ok #N: ... depth=REAL mv=REAL`, Rust `[rt-hand] ok #N: ...
#                 depth=REAL mv=DERIVED` (Rust derives motion from the real reversed-Z depth;
#                 mv=NONE is the no-reprojection fallback and still fails).
#   * rt-denoise: C++ `rt-denoise ok #N: ... signal=direct-diffuse`, Rust
#                 `[rt-denoise] dispatch ok: ... route=direct-diffuse signal=RGBA16F(radiance)`.
#   * present callback: C++ `presentCallback stats: ... fails=0`, Rust `[dx12-fg] ... stats:
#                 ... hudFailures=0` (Rust's equivalent HUD-callback failure counter).
#   * HUD composite: the frozen C++ oracle and the Rust renderer both emit
#                 `[dx12-hud] composite ok ...` from the BLIT route only. With the shipped
#                 all-on profile the FG present callback owns the HUD (the blit route is
#                 skipped; C++ logs `composite skipped in blit: HUD is composited after FG
#                 interpolation`), so the gate also accepts the callback's own success
#                 evidence: `hudRoute=callback ... hudCbDraws=N (N>0) ... hudFailures=0`.
#                 A callback with zero draws, a failed route, or `hudRoute=blit` without the
#                 blit composite line is still a failure.
function Get-NoRegressionChecks([bool]$FastOnly) {
    $checks = @(
        @{ Name = 'latest.log: dx12 backend up'; Source = 'latest'; Pattern = 'configureSurface: .* ok=true\b' },
        @{ Name = 'latest.log: RT first dispatch'; Source = 'latest'; Pattern = '\[rt-shadow\] first dispatch ok' },
        @{ Name = 'latest.log: hand denoise deferred for G-buffer RR'; Source = 'latest'; Pattern = '\[rt-shadow\] hand denoise deferred: shared G-buffer' },
        @{ Name = 'latest.log: sun cone ratio=1.00'; Source = 'latest'; Pattern = 'sun cone: rt_sun_angle=.*ratio=1\.00\b' },
        @{ Name = 'dll-diag: FSR4 blit-path dispatch'; Source = 'diag'; Pattern = '\[dx12-fsr\] blit-path dispatch ok' },
        @{ Name = 'dll-diag: HUD composite'; Source = 'diag'; Pattern = '(?:\[dx12-hud\] composite ok|\[dx12-fg\] stats: .*\bhudRoute=callback\b.*\bhudCbDraws=[1-9]\d*\b.*\bhudFailures=0\b)' },
        @{ Name = 'dll-diag: TLAS built, tlasFail=0'; Source = 'diag'; Pattern = 'rt-shadow scene: .*tlasFail=0\b' }
    )
    if (-not $FastOnly) {
        # The per-5s periodic lines only appear once the client has been in-world for more
        # than one log interval. -Fast is a ~10 s smoke run, so it gates the first-dispatch
        # lines instead; the full matrix run must show the periodic ones.
        $checks += @{ Name = 'dll-diag: rt-shadow ok (spp/built)'; Source = 'diag'; Pattern = 'rt-shadow ok #\d+: .*spp=4\b.*sunAngle=' }
        $checks += @{ Name = 'latest.log: hand denoise deferred for G-buffer RR (full)'; Source = 'latest'; Pattern = '\[rt-shadow\] hand denoise deferred: shared G-buffer' }
        # The shipped profile is all-Redstone-on since 2026-12-09: every AMD feature must
        # actually be active in a normal run, not just enabled in the config file.
        $checks += @{ Name = 'dll-diag: Ray Regeneration direct-diffuse'; Source = 'diag'; Pattern = '(?:\[rt-denoise\] dispatch ok:|rt-denoise ok #\d+:).*direct-diffuse\b' }
        $checks += @{ Name = 'dll-diag: Frame Generation 2.00x'; Source = 'diag'; Pattern = '\[dx12-fg\] stats: .*uplift=2\.00x\b' }
        $checks += @{ Name = 'dll-diag: FG HUD callback fails=0'; Source = 'diag'; Pattern = '(?:presentCallback stats: .*\bfails=0\b|\[dx12-fg\][^\n]*\bhudFailures=0\b)' }
        $checks += @{ Name = 'dll-diag: Radiance Caching active'; Source = 'diag'; Pattern = '\[dx12-nrc-gi\] metric' }
    }
    return $checks
}

function Test-CheckLine($Check, [string]$Line) {
    if ($null -eq $Check) { throw 'self-test: a fixture names a check that Get-NoRegressionChecks does not define' }
    return (@($Line | Select-String -Pattern $Check.Pattern -ErrorAction SilentlyContinue).Count -gt 0)
}

# Fixture-only self-check. Proves the two W7 fixes (mask coverage cannot silently
# disappear; the three C++-only log patterns now match the Rust emit sites) without
# building, launching, or writing anything.
if ($SelfTest) {
    Write-Host "== check.ps1 self-test (fixtures only; no build, no client, no launch) ==" -ForegroundColor Cyan
    $script:testCount = 0
    function Check-That([bool]$Condition, [string]$What) {
        $script:testCount++
        if ($Condition) { Pass $What } else { Fail ("self-test: " + $What) }
    }

    # -- mask gate verdicts (W7 gate G8) --
    $baseOn = New-FixtureRow 'base' '668=0.5 686=0.5' '668=0.5 686=0.5' '668=0.5 686=0.5' '1'
    $curSame = New-FixtureRow 'cur' '668=0.5 686=0.5' '' '' '1'
    $curWorse = New-FixtureRow 'cur' '668=0.6 686=0.6' '' '' '1'
    $curNone = New-FixtureRow 'cur' '' '' '' '1'
    $baseNone = New-FixtureRow 'base' '' '' '' '1'
    $curNoneRtOff = New-FixtureRow 'cur' '' '' '' '0'
    $baseZero = New-FixtureRow 'base' '668=0 686=0' '' '' '1'

    Check-That ((Get-MaskVerdict $curSame $baseOn 'maskRaw' 10.0).Kind -eq 'ok') `
        'mask: baseline + current series within tolerance -> ok'
    Check-That ((Get-MaskVerdict $curWorse $baseOn 'maskRaw' 10.0).Kind -eq 'regression') `
        'mask: 20% off baseline -> regression'
    Check-That ((Get-MaskVerdict $curSame $baseOn 'maskHand' 10.0).Kind -eq 'dropped') `
        'mask: baseline series but current row empty -> dropped (hard fail by default)'
    Check-That ((Get-MaskVerdict $curNone $baseNone 'maskRaw' 10.0).Kind -eq 'missing') `
        'mask: neither side has a series -> missing (hard fail by default)'
    Check-That ((Get-MaskVerdict $curNoneRtOff $baseNone 'maskRaw' 10.0).Kind -eq 'not-applicable') `
        'mask: rt_shadows=0 on both sides -> not applicable (not a silent skip)'
    Check-That ((Get-MaskVerdict $curSame $baseNone 'maskRaw' 10.0).Kind -eq 'added') `
        'mask: current-only series -> added coverage (reported, not compared)'
    Check-That ((Get-MaskVerdict $curWorse $baseZero 'maskRaw' 10.0).Kind -eq 'baseline-zero') `
        'mask: zero-mean baseline series -> unusable baseline, reported'

    $cov = Get-MaskCoverageResult -Compared 0 -Dropped 0 -Missing 27 -Added 0 -Waived $false
    Check-That ($cov.Fail -and $cov.ZeroCoverage) `
        'coverage: a new baseline with no mask series fails (zero coverage)'
    $cov = Get-MaskCoverageResult -Compared 6 -Dropped 3 -Missing 0 -Added 0 -Waived $false
    Check-That $cov.Fail 'coverage: partially dropped mask series fails'
    $cov = Get-MaskCoverageResult -Compared 9 -Dropped 0 -Missing 0 -Added 0 -Waived $false
    Check-That (-not $cov.Fail) 'coverage: full comparison passes'
    $cov = Get-MaskCoverageResult -Compared 0 -Dropped 0 -Missing 0 -Added 9 -Waived $false
    Check-That (-not $cov.Fail) 'coverage: current-only coverage does not count as a drop'
    $cov = Get-MaskCoverageResult -Compared 0 -Dropped 27 -Missing 0 -Added 0 -Waived $true
    Check-That (-not $cov.Fail) 'coverage: documented opt-out waives dropped coverage'

    # -- smoke fps median helpers (same functions the factory smoke gate uses) --
    Check-That ((Get-SmokeFpsMedian @(40.0, 100.0, 60.0)) -eq 60.0) `
        'smoke fps: median of 3 ignores launch order'
    Check-That ((Get-SmokeFpsMedian @(10.0, 20.0, 30.0, 40.0)) -eq 25.0) `
        'smoke fps: even-count median averages the middle pair'

    # -- log-pattern contract, both implementations --
    $byName = @{}
    foreach ($c in Get-NoRegressionChecks $false) { $byName[$c.Name] = $c }
    Check-That ($byName.Count -eq 13) 'pattern table: 13 checks in a full run'
    Check-That ((Get-NoRegressionChecks $true).Count -eq 7) 'pattern table: 7 checks in -Fast'

    $positive = @(
        @{ N = 'latest.log: dx12 backend up'; L = '[dx12-java] configureSurface: 1280x720 mode=FIFO ok=true' },
        @{ N = 'latest.log: RT first dispatch'; L = '[rt-shadow] first dispatch ok: 1280x720 depthView=0x1 visibility=0x2 strength=55%' },
        @{ N = 'latest.log: hand denoise deferred for G-buffer RR'; L = '[rt-shadow] hand denoise deferred: shared G-buffer + Ray Regeneration own the filter chain (two redundant full-resolution passes skipped)' },
        @{ N = 'latest.log: sun cone ratio=1.00'; L = '[rt-shadow] sun cone: rt_sun_angle=0.2670deg rt_samples=4 | denoiser angularRadius=0.0023rad=0.1345deg -> ratio=1.00 (must be ~1.0)' },
        @{ N = 'dll-diag: FSR4 blit-path dispatch'; L = '[dx12-fsr] blit-path dispatch ok #3000: src=857x482 out=1280x720 inputs=depth=REAL mv=REAL slot=2 capture_slot=2 reset=0' },
        @{ N = 'dll-diag: HUD composite'; L = '[dx12-hud] composite ok #3000: hud=1280x720 backbuf=1280x720' },
        @{ N = 'dll-diag: HUD composite'; L = '[dx12-fg] stats: rendered=179 generated=195 presented=374 appPresents=196 frameID=179 prepareOk=179 prepareFail=0 uplift=2.09x hudRouteCfg=callback gatePx=0.0 interpolation=on hudRoute=callback hudCbPresents=388 hudCbCopies=388 hudCbDraws=388 hudShadowCopies=179 hudFailures=0 hudMismatch=0.00% hudArmed=1 hudFailed=0' },
        @{ N = 'dll-diag: TLAS built, tlasFail=0'; L = 'rt-shadow scene: sections=1196 built=2026 tris=1276706 tlasSlot=0 tlasFail=0' },
        @{ N = 'dll-diag: rt-shadow ok (spp/built)'; L = 'rt-shadow ok #600: 857x482 tlasSlot=0 built=2026 tris=1276706 shader=authored spp=4 sunAngle=0.27deg' },
        @{ N = 'latest.log: hand denoise deferred for G-buffer RR (full)'; L = '[rt-shadow] hand denoise deferred: shared G-buffer + Ray Regeneration own the filter chain (two redundant full-resolution passes skipped)' },
        @{ N = 'dll-diag: Ray Regeneration direct-diffuse'; L = 'rt-denoise ok #600: 857x482 signal=direct-diffuse in=R16_FLOAT(visibility) frame=8 reset=0' },
        @{ N = 'dll-diag: Ray Regeneration direct-diffuse'; L = "[rt-denoise] dispatch ok: 857x482 route=direct-diffuse signal=RGBA16F(radiance) frame=8 reset=0 slot=0 provider='FSR Ray Regeneration - 1.2.1' (1.11 ms, dispatches=1)" },
        @{ N = 'dll-diag: Frame Generation 2.00x'; L = '[dx12-fg] stats: rendered=100 presented=200 in 5.0s (20.0/s rendered vs 40.0/s presented, uplift=2.00x) frameID=5 prepareFail=0 hudRoute=callback' },
        @{ N = 'dll-diag: FG HUD callback fails=0'; L = '[dx12-fg] presentCallback stats: calls=300 rendered=158 generated=142 copies=300 hudDraws=300 sameBuffer=0 fails=0 armed=1 shadowCopies=127' },
        @{ N = 'dll-diag: FG HUD callback fails=0'; L = '[dx12-fg] stats: rendered=100 generated=100 presented=200 appPresents=100 frameID=5 prepareOk=1 prepareFail=0 uplift=2.00x hudRouteCfg=callback gatePx=0.0 interpolation=on hudRoute=callback hudCbPresents=200 hudCbCopies=200 hudCbDraws=200 hudShadowCopies=100 hudFailures=0 hudMismatch=0.00% hudArmed=1 hudFailed=0' },
        @{ N = 'dll-diag: Radiance Caching active'; L = '[dx12-nrc-gi] metric f=120 | state shift=0.0100 dcam=0.50' }
    )
    $negative = @(
        @{ N = 'latest.log: dx12 backend up'; L = '[dx12-java] configureSurface: 1280x720 mode=FIFO ok=false' },
        @{ N = 'latest.log: sun cone ratio=1.00'; L = '[rt-shadow] sun cone: rt_sun_angle=1.5000deg rt_samples=4 -> ratio=5.62' },
        @{ N = 'dll-diag: TLAS built, tlasFail=0'; L = 'rt-shadow scene: sections=1196 built=2026 tris=1276706 tlasSlot=0 tlasFail=3' },
        @{ N = 'dll-diag: rt-shadow ok (spp/built)'; L = 'rt-shadow ok #600: 857x482 spp=1 sunAngle=0.27deg' },
        @{ N = 'latest.log: hand denoise deferred for G-buffer RR (full)'; L = '[rt-shadow] hand denoise deferred' },
        @{ N = 'dll-diag: Ray Regeneration direct-diffuse'; L = '[rt-denoise] dispatch failed: ffxDispatch raised a native exception (SEH)' },
        @{ N = 'dll-diag: Ray Regeneration direct-diffuse'; L = '[rt-denoise] dispatch ok: 857x482 route=legacy signal=R16_FLOAT(visibility) frame=8' },
        @{ N = 'dll-diag: Frame Generation 2.00x'; L = '[dx12-fg] stats: rendered=100 presented=150 uplift=1.50x prepareFail=0' },
        @{ N = 'dll-diag: FG HUD callback fails=0'; L = '[dx12-fg] stats: rendered=1 generated=1 presented=2 hudFailures=2 hudFailed=1' },
        @{ N = 'dll-diag: FG HUD callback fails=0'; L = '[dx12-fg] presentCallback stats: calls=300 copies=300 fails=2 armed=1' },
        @{ N = 'dll-diag: HUD composite'; L = '[dx12-fg] stats: rendered=179 generated=195 presented=374 frameID=179 prepareFail=0 hudRoute=callback hudCbPresents=388 hudCbCopies=388 hudCbDraws=0 hudShadowCopies=179 hudFailures=0 hudArmed=1 hudFailed=0' },
        @{ N = 'dll-diag: HUD composite'; L = '[dx12-fg] stats: rendered=179 generated=195 presented=374 frameID=179 prepareFail=0 hudRoute=callback hudCbPresents=388 hudCbCopies=388 hudCbDraws=388 hudShadowCopies=179 hudFailures=2 hudArmed=1 hudFailed=1' },
        @{ N = 'dll-diag: HUD composite'; L = '[dx12-fg] stats: rendered=179 generated=195 presented=374 frameID=179 prepareFail=0 hudRoute=blit hudCbPresents=0 hudCbCopies=0 hudCbDraws=388 hudShadowCopies=179 hudFailures=0 hudArmed=0 hudFailed=0' }
    )
    foreach ($p in $positive) {
        Check-That (Test-CheckLine $byName[$p.N] $p.L) ("pattern matches: " + $p.N + " :: " + $p.L.Substring(0, [Math]::Min(60, $p.L.Length)))
    }
    foreach ($n in $negative) {
        Check-That (-not (Test-CheckLine $byName[$n.N] $n.L)) ("pattern rejects: " + $n.N + " :: " + $n.L.Substring(0, [Math]::Min(60, $n.L.Length)))
    }

    Write-Host ""
    if ($failures.Count -gt 0) {
        Write-Host ("SELF-TEST FAIL (" + $failures.Count + " failure(s) of " + $script:testCount + " checks)") -ForegroundColor Red
        exit 1
    }
    Write-Host ("SELF-TEST PASS (" + $script:testCount + " checks; no build, no client, no launch)") -ForegroundColor Green
    exit 0
}

# The opt-out must be documented, or it is just a silent skip with extra steps.
if ($AllowMaskDrop -and -not $MaskDropReason) {
    throw ("REFUSED: -AllowMaskDrop is the documented reduced mask gate and requires " +
        "-MaskDropReason '<why this run may pass without mask coverage>'.")
}

if ($Fast) {
    if ($SmokeFpsRepeats -eq 0) { $SmokeFpsRepeats = 3 }
    if ($SmokeFpsRepeats -lt 3 -or $SmokeFpsRepeats -gt 9) {
        throw ("-SmokeFpsRepeats must be 3..9 for -Fast (got $SmokeFpsRepeats). " +
            "The smoke fps gate never falls back to a single-launch measurement.")
    }
} else {
    if ($SmokeFpsRepeats -gt 1) {
        throw ("-SmokeFpsRepeats is only valid with -Fast (got $SmokeFpsRepeats). " +
            "A non-Fast run still executes one full matrix.")
    }
    $SmokeFpsRepeats = 1
}

if ($Fast -and -not $Scenarios) { $Scenarios = Join-Path $benchDir 'scenarios\smoke-fps.json' }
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

# fps tolerance is 15% (see the numeric gate comment); masks stay at 10%.
$tolFps = 15.0
$tolMask = 10.0
$smokeWarmupFrames = 600
$smokeFpsFrames = 600
$smokeMaxFps = 240
$smokeMinWindowSec = 2.0

function Get-SmokeBenchInvocation([int]$Launch) {
    $launchTag = if ($SmokeFpsRepeats -gt 1) { "$Tag-r$Launch" } else { $Tag }
    $benchArgs = @('-Mode', 'matrix', '-Scenarios', $Scenarios, '-Tag', $launchTag, '-NoBuild', '-RepoRoot', $repo)
    if ($InstanceId) { $benchArgs += @('-InstanceId', $InstanceId) }
    if ($PidScoped) { $benchArgs += @('-PidScoped') }
    if ($ClientStateFile) { $benchArgs += @('-ClientStateFile', $ClientStateFile) }
    if ($Fast) {
        $benchArgs += @('-WarmupFrames', "$smokeWarmupFrames",
            '-FpsFrames', "$smokeFpsFrames", '-MaxFps', "$smokeMaxFps")
    }
    # Leave only the final launch in-world when -KeepClient is requested; passing
    # it to an earlier launch would make the next launch race an owned client.
    if ($KeepClient -and $Launch -eq $SmokeFpsRepeats) { $benchArgs += '-KeepClient' }
    return [pscustomobject]@{
        Launch = $Launch
        Tag    = $launchTag
        Args   = $benchArgs
        Jsonl  = Join-Path $benchDir ("matrix-$launchTag.jsonl")
    }
}

if ($DryRun) {
    Write-Host ""
    Write-Host ("== dry run: {0} launch(es); no build, client, GPU or file writes ==" -f $SmokeFpsRepeats) -ForegroundColor Cyan
    $benchScript = Join-Path $PSScriptRoot 'bench.ps1'
    for ($launch = 1; $launch -le $SmokeFpsRepeats; $launch++) {
        $plan = Get-SmokeBenchInvocation $launch
        Write-Host ("would run: powershell.exe -NoProfile -ExecutionPolicy Bypass -File " +
            $benchScript + " " + ($plan.Args -join ' '))
    }
    Write-Host "dry run complete: baseline and policy untouched; no build, no client, no launch, no writes."
    exit 0
}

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
$launchTags = New-Object System.Collections.Generic.List[string]
$launchPaths = New-Object System.Collections.Generic.List[string]
$launchRows = New-Object System.Collections.Generic.List[object]
$launchMissing = $false

for ($launch = 1; $launch -le $SmokeFpsRepeats; $launch++) {
    $plan = Get-SmokeBenchInvocation $launch
    $launchTag = $plan.Tag
    $launchLabel = if ($SmokeFpsRepeats -gt 1) { "bench matrix $launch/$SmokeFpsRepeats" } else { 'bench matrix' }
    $bench = Invoke-Step $launchLabel (Join-Path $PSScriptRoot 'bench.ps1') $plan.Args
    if ($bench.Exit -ne 0) {
        $failures.Add("bench launch $launch failed") | Out-Null
        $launchMissing = $true
    }

    $jsonl = $plan.Jsonl
    $launchTags.Add($launchTag) | Out-Null
    $launchPaths.Add($jsonl) | Out-Null
    if (-not (Test-Path -LiteralPath $jsonl)) {
        Fail ("bench launch $launch produced no " + $jsonl)
        $launchMissing = $true
        continue
    }
    $launchRowsRaw = @(Get-Content -LiteralPath $jsonl |
        Where-Object { $_ -and $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
    if ($launchRowsRaw.Count -ne 1) {
        Fail ("bench launch $launch produced $($launchRowsRaw.Count) row(s); smoke expects exactly 1")
        $launchMissing = $true
        continue
    }
    $launchRows.Add($launchRowsRaw[0]) | Out-Null
}

$baseline = @(Get-Content -LiteralPath $baselinePath |
    Where-Object { $_ -and $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
$current = @()
if (-not $launchMissing -and $launchRows.Count -eq $SmokeFpsRepeats) {
    $current = @($launchRows.ToArray())
    if ($Fast) {
        # -Fast uses the robust 600-warm-up/600-frame/maxFps240 protocol; compare against
        # the owner-approved same-protocol baseline first (falls back to matrix t-09000).
        $robustSmokeBaselinePath = Join-Path $benchDir 'baseline-smoke-fps.json'
        $robustSmokeBaselineJson = if (Test-Path -LiteralPath $robustSmokeBaselinePath) {
            Get-Content -LiteralPath $robustSmokeBaselinePath -Raw
        } else { '' }
        $matrixBaselineJsonl = Get-Content -LiteralPath $baselinePath -Raw
        $baselineFps = Get-SmokeBaselineFpsFromJson -RobustJson $robustSmokeBaselineJson `
            -MatrixJsonl $matrixBaselineJsonl
        $summary = Get-SmokeFpsSummary -Rows $current -Tags $launchTags.ToArray() `
            -JsonlPaths $launchPaths.ToArray() -BaselineFps $baselineFps -TolerancePct $tolFps `
            -MaxFps $smokeMaxFps -MinWarmupFrames $smokeWarmupFrames `
            -MinWindowSeconds $smokeMinWindowSec -MinMeasuredFrames $smokeFpsFrames `
            -MinSamples $SmokeFpsRepeats

        Write-Host ""
        Write-Host ("== smoke fps measurement ({0} launch(es), same build/profile) ==" -f $summary.Launches) -ForegroundColor Cyan
        Write-Host ("configured: warmup={0}f window={1}f minWindow={2}s maxFps={3} baseline={4:N1} tolerance={5:N1}%" -f `
                $smokeWarmupFrames, $smokeFpsFrames, $smokeMinWindowSec, $smokeMaxFps, $baselineFps, $tolFps)
        foreach ($s in $summary.Samples) {
            $p50Text = if ($null -ne $s.P50Ms) { "{0:N2}" -f $s.P50Ms } else { 'n/a' }
            $fpsText = if ($null -ne $s.Fps) { "{0:N1}" -f $s.Fps } else { 'n/a' }
            Write-Host ("  launch {0}/{1} tag={2} fps={3} p50={4}ms seconds={5:N2} frames={6:N0} warmup={7} focus={8} maxFps={9}" -f `
                    $s.Launch, $summary.Launches, $s.Tag, $fpsText, $p50Text,
                    $s.Seconds, $s.MeasuredFrames, $s.WarmupFrames, $s.FocusLabel, $s.MaxFps)
        }
        if ($null -ne $summary.MedianFps) {
            $spreadText = if ($null -ne $summary.SpreadPct) { "{0:N1}%" -f $summary.SpreadPct } else { 'n/a' }
            $deltaText = if ($null -ne $summary.BaselineDeltaPct) { "{0:+0.0;-0.0}%" -f $summary.BaselineDeltaPct } else { 'n/a' }
            $p50MedianText = if ($null -ne $summary.P50MsMedian) { "{0:N2}" -f $summary.P50MsMedian } else { 'n/a' }
            Write-Host ("  SMOKE FPS MEDIAN {0:N1} fps | min={1:N1} max={2:N1} range={3:N1} spread={4} (range/median) | p50 median={5} ms | delta={6}" -f `
                    $summary.MedianFps, $summary.MinFps, $summary.ObservedMaxFps, $summary.RangeFps,
                $spreadText, $p50MedianText, $deltaText)
        }
        foreach ($err in $summary.Errors) { Fail ("smoke fps: " + [string]$err) }

        $summaryPath = Join-Path $benchDir ("matrix-$Tag.fps-summary.json")
        try {
            $summaryJson = ($summary | ConvertTo-Json -Depth 20) + "`n"
            [IO.File]::WriteAllText($summaryPath, $summaryJson, (New-Object System.Text.UTF8Encoding($false)))
            Write-Host ("smoke fps summary: " + $summaryPath)
        } catch {
            Fail ("smoke fps summary could not be written: " + $_.Exception.Message)
        }

        if ($null -ne $summary.MedianFps) {
            # The numeric gate below sees the median fps; mask fields stay from launch 1.
            $aggregateRow = $current[0].PSObject.Copy()
            $aggregateRow.fps = [double]$summary.MedianFps
            $current = @($aggregateRow)
        }
    }
} else {
    Fail ("smoke fps: expected $SmokeFpsRepeats complete launch row(s), got $($launchRows.Count); no median gate")
}

# ---------------------------------------------------------------------------
# 3. Compare renderer numbers with the committed baseline.
# ---------------------------------------------------------------------------
Write-Host ""
Write-Host ("== numeric gate: " + $current.Count + " current row(s), " + $baseline.Count + " baseline row(s) ==") -ForegroundColor Cyan

function Find-BaselineRow($row, [int]$index) {
    if ($Fast) {
        # smoke / smoke-fps have one row; compare it with the baseline's first t-09000 row.
        # Keep the matrix row's mask references, but replace its fps with the same-protocol
        # robust smoke baseline chosen above (baseline-smoke-fps.json); the standard matrix
        # window and -Fast's 600+600/maxFps240 window are not comparable fps series.
        $b = $baseline | Where-Object { $_.id -eq 't-09000' } | Select-Object -First 1
        if ($null -ne $b -and $baselineFps -gt 0.0) {
            $b = $b.PSObject.Copy()
            $b.fps = [double]$baselineFps
        }
        return $b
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
# -Fast gates the MEDIAN of N>=3 same-build launches (not a single 75-frame row)
# against this same tolerance; the committed baseline is never refreshed here.
$checked = 0
$maskCompared = 0
$maskAdded = 0
$maskNotApplicable = 0
$maskBaselineZero = 0
$maskHandDeferred = 0
$maskDropped = New-Object System.Collections.Generic.List[string]
$maskMissing = New-Object System.Collections.Generic.List[string]
for ($i = 0; $i -lt $current.Count; $i++) {
    $row = $current[$i]
    $base = Find-BaselineRow $row $i
    if ($null -eq $base) {
        $hint = if ($Fast) {
            ' (a -Fast run compares the smoke row with baseline id t-09000; was baseline-matrix.jsonl recorded from sun-times.json?)'
        } else { '' }
        Fail ("row $i (" + $row.id + ") has no baseline counterpart" + $hint)
        continue
    }
    if (-not $Fast -and [string]$base.id -ne [string]$row.id) {
        Fail ("row $i baseline id '" + $base.id + "' does not match scenario id '" + $row.id +
            "' (was baseline-matrix.jsonl recorded from a different scenario file?)")
        continue
    }
    $bits = @()
    if ($null -ne $row.fps -and $null -ne $base.fps -and [double]$base.fps -gt 0) {
        $d = 100.0 * ([double]$row.fps - [double]$base.fps) / [double]$base.fps
        $bits += ("fps {0:N1} ({1:+0.0;-0.0}%)" -f [double]$row.fps, $d)
        if ([Math]::Abs($d) -gt $tolFps) { Fail ("$($row.id): fps $([Math]::Round($d,1))% off baseline") }
    }
    foreach ($field in @('maskRaw', 'maskHand', 'maskResolved')) {
        $v = Get-MaskVerdict $row $base $field $tolMask
        switch ($v.Kind) {
            'ok' {
                $maskCompared++
                $bits += ("$field {0:N3} ({1:+0.0;-0.0}%)" -f [double]$v.Current, [double]$v.DeltaPct)
            }
            'regression' {
                $maskCompared++
                $bits += ("$field {0:N3} ({1:+0.0;-0.0}%)" -f [double]$v.Current, [double]$v.DeltaPct)
                Fail ("$($row.id): $field $([Math]::Round($v.DeltaPct,1))% off baseline")
            }
            'dropped' {
                # Since 2026-12-20 the shipped G-buffer + Ray Regeneration route consumes the raw
                # stochastic mask directly; the hand-denoised texture is a failure fallback only.
                # An absent maskHand is therefore the intended active path, not dropped coverage:
                # raw and resolved stay mandatory and are still compared against the baseline.
                if ($field -eq 'maskHand') {
                    $maskHandDeferred++
                    $bits += 'maskHand skipped(RR uses G-buffer)'
                } else {
                    $maskDropped.Add($row.id + ':' + $field) | Out-Null
                    $bits += ("$field EMPTY(current)")
                }
            }
            'missing' {
                $maskMissing.Add($row.id + ':' + $field) | Out-Null
                $bits += ("$field EMPTY(both)")
            }
            'added' {
                $maskAdded++
                $bits += ("$field current-only")
            }
            'not-applicable' {
                $maskNotApplicable++
                $bits += ("$field n/a(rt_shadows=0)")
            }
            'baseline-zero' {
                $maskBaselineZero++
                $bits += ("$field baseline-mean=0")
            }
            default { Fail ("$($row.id): $field unexpected mask verdict '$($v.Kind)'") }
        }
    }
    Write-Host ("  [" + $i + "] " + $row.id + "  " + ($bits -join '  '))
    $checked++
}

# Mask coverage is a gate of its own: report it on every run, and fail unless the
# documented opt-out says a reduced gate is intentional.
$waived = [bool]$AllowMaskDrop
Write-Host ""
Write-Host ("mask coverage: {0} series compared, {1} current-missing, {2} both-missing, {3} current-only, {4} not applicable, {5} baseline-zero, {6} hand-skipped(intentional)" -f `
        $maskCompared, $maskDropped.Count, $maskMissing.Count, $maskAdded, $maskNotApplicable, $maskBaselineZero, $maskHandDeferred)
$coverage = Get-MaskCoverageResult -Compared $maskCompared -Dropped $maskDropped.Count `
    -Missing $maskMissing.Count -Added $maskAdded -Waived $waived
if ($waived) {
    Write-Host ("MASK COVERAGE REDUCED (documented opt-out -AllowMaskDrop): " + $MaskDropReason) -ForegroundColor Yellow
    Write-Host ("  reduced gate counts: compared={0} dropped={1} missing={2} current-only={3}" -f `
            $maskCompared, $maskDropped.Count, $maskMissing.Count, $maskAdded) -ForegroundColor Yellow
}
if ($coverage.ZeroCoverage -and -not $waived) {
    Fail ("mask regression coverage is zero: no (row, field) mask series pair was comparable " +
        "(a new baseline recorded without mask data cannot gate mask regressions)")
}
if (-not $coverage.ZeroCoverage -and -not $coverage.Fail -and -not $waived -and
    $maskDropped.Count -eq 0 -and $maskMissing.Count -eq 0) {
    Pass ("mask coverage: {0} series compared within {1}%" -f $maskCompared, $tolMask)
}
if ($maskDropped.Count -gt 0) {
    $detail = ($maskDropped | Select-Object -First 8) -join ', '
    if ($waived) {
        Write-Host ("WAIVED: {0} baseline mask series have no current counterpart (first: {1})" -f `
                $maskDropped.Count, $detail) -ForegroundColor Yellow
    } else {
        Fail (("mask coverage dropped for {0} row/field pair(s): {1} - the baseline has a mask " +
                "series and the current row is empty (is the Rust mask readback still diagnostic-only? " +
                "see gate G8 in docs/W7-CUTOVER-PLAN.md)") -f $maskDropped.Count, $detail)
    }
}
if ($maskMissing.Count -gt 0) {
    $detail = ($maskMissing | Select-Object -First 8) -join ', '
    if ($waived) {
        Write-Host ("WAIVED: {0} row/field pair(s) have no mask series on either side (first: {1})" -f `
                $maskMissing.Count, $detail) -ForegroundColor Yellow
    } else {
        Fail (("mask coverage missing for {0} row/field pair(s): {1} - neither the baseline nor " +
                "the current row has a mask series, so those rows cannot gate mask regressions") -f `
            $maskMissing.Count, $detail)
    }
}
if ($checked -eq 0) { Fail 'no rows compared against the baseline' } else { Pass ("$checked row(s) compared against the baseline") }

# ---------------------------------------------------------------------------
# 4. No-regression log lines (AGENTS.md §5), from this run's channels only.
# ---------------------------------------------------------------------------
$instRoot = Resolve-Dx12PrismInstances ''
$mc = Join-Path (Join-Path $instRoot (Resolve-Dx12Instance $InstanceId)) '.minecraft'
$latest = Join-Path $mc 'logs\latest.log'
$diagPath = Join-Path $repo 'dll-diag.log'
$diagLines = @()
if (Test-Path $diagPath) {
    # The diag file is append-only across every session and can exceed a gigabyte; reading
    # it whole in Windows PowerShell materialises a many-GB string array and leaves the
    # gate process thrashing after it has already printed CHECK RESULT. Only the latest
    # session is evidence for this run, so read a bounded tail and start at its marker.
    $all = @(Get-Content -LiteralPath $diagPath -Tail 40000)
    $start = 0
    for ($i = $all.Count - 1; $i -ge 0; $i--) {
        if ($all[$i] -match 'diag log opened') { $start = $i; break }
    }
    if ($all.Count -gt $start) { $diagLines = @($all[$start..($all.Count - 1)]) }
}
$latestLines = if (Test-Path $latest) { @(Get-Content $latest) } else { @() }
Write-Host ""
Write-Host "== no-regression log lines ==" -ForegroundColor Cyan
# The pattern table is shared with -SelfTest; patterns match both the frozen C++ oracle
# text and the Rust renderer emit sites (see Get-NoRegressionChecks).
$checks = Get-NoRegressionChecks ([bool]$Fast)
foreach ($c in $checks) {
    $lines = if ($c.Source -eq 'latest') { $latestLines } else { $diagLines }
    $hit = @($lines | Select-String -Pattern $c.Pattern -ErrorAction SilentlyContinue)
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
