# Pure unit tests for scripts/smoke-fps-lib.ps1. No build, client, GPU or writes.
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\smoke-fps-lib.tests.ps1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'smoke-fps-lib.ps1')

$script:passed = 0
$script:failed = 0
function Assert-True([bool]$Condition, [string]$What) {
    if ($Condition) {
        $script:passed++
        Write-Host ("ok:   " + $What)
    } else {
        $script:failed++
        Write-Host ("FAIL: " + $What) -ForegroundColor Red
    }
}
function Assert-Approximately([double]$Actual, [double]$Expected, [double]$Epsilon, [string]$What) {
    Assert-True ([Math]::Abs($Actual - $Expected) -le $Epsilon) `
        ("{0} (got {1}, expected {2})" -f $What, $Actual, $Expected)
}

function New-Row {
    param(
        [double]$Fps = 100.0,
        [double]$Seconds = 12.0,
        [int]$Warmup = 600,
        [string]$Dll = 'dll-same',
        [string]$Jar = 'redstonerender-1.6-ourDLL.jar',
        [string]$JarSha = 'jar-sha-a',
        [bool]$Focused = $false,
        [double]$P50 = 8.0,
        [string]$ProfileScale = '67',
        [string]$Id = 'smoke',
        [bool]$Valid = $true,
        $FpsOverride = $null
    )
    $fpsValue = if ($null -ne $FpsOverride) { $FpsOverride } else { $Fps }
    return [pscustomobject]@{
        id = $Id
        fps = $fpsValue
        fpsValid = $Valid
        seconds = $Seconds
        frames = 700
        warmupFrames = $Warmup
        frameTimesMs = [pscustomobject]@{ p50 = $P50; p95 = $P50; count = 600 }
        windowFocused = $Focused
        windowFocus = [pscustomobject]@{
            method = 'fixture'
            atStart = $Focused
            atEnd = $Focused
            allFrames = $Focused
            focusedFrames = if ($Focused) { 600 } else { 0 }
            unfocusedFrames = if ($Focused) { 0 } else { 600 }
            unknownFrames = 0
        }
        build = [pscustomobject]@{
            dllSha256 = $Dll
            jarName = $Jar
            jarSha256 = $JarSha
            adapter = 'fixture'
            java = '25'
        }
        effectiveConfig = [pscustomobject]@{ render_scale = $ProfileScale; rt_nrc = '1' }
    }
}

Assert-Approximately (Get-SmokeFpsMedian @(40.0, 100.0, 60.0)) 60.0 0.0001 'median: odd count ignores direction'
Assert-Approximately (Get-SmokeFpsMedian @(1.0, 4.0, 2.0, 3.0)) 2.5 0.0001 'median: even count averages middle pair'
Assert-Approximately (Get-SmokeFpsMedian @(77.5)) 77.5 0.0001 'median: single sample'
$threw = $false
try { Get-SmokeFpsMedian @() | Out-Null } catch { $threw = $true }
Assert-True $threw 'median: empty input is rejected'

$rows = @(
    (New-Row -Fps 100.0 -Focused $false -P50 8.0 -JarSha 'jar-a'),
    (New-Row -Fps 50.0 -Focused $true -P50 20.0 -JarSha 'jar-b'),
    (New-Row -Fps 75.0 -Focused $false -P50 12.0 -JarSha 'jar-c')
)
$summary = Get-SmokeFpsSummary -Rows $rows -Tags @('run-r1', 'run-r2', 'run-r3') `
    -JsonlPaths @('a.jsonl', 'b.jsonl', 'c.jsonl') -BaselineFps 80.0 -TolerancePct 15.0
Assert-True $summary.Valid 'aggregate: three healthy launches are valid'
Assert-Approximately $summary.MedianFps 75.0 0.0001 'aggregate: median fps is 75'
Assert-Approximately $summary.MinFps 50.0 0.0001 'aggregate: minimum fps is retained'
Assert-Approximately $summary.ObservedMaxFps 100.0 0.0001 'aggregate: maximum observed fps is retained'
Assert-Approximately $summary.RangeFps 50.0 0.0001 'aggregate: range is max - min'
Assert-Approximately $summary.SpreadPct (100.0 * 50.0 / 75.0) 0.0001 'aggregate: spread is range / median'
Assert-Approximately $summary.P50MsMedian 12.0 0.0001 'aggregate: p50 is the median of launch p50s'
Assert-Approximately $summary.BaselineDeltaPct (-6.25) 0.0001 'aggregate: median is compared with baseline'
Assert-True ([bool]$summary.FpsWithinTolerance) 'aggregate: median inside 15% tolerance passes'
Assert-True (-not $summary.JarHashStable) 'aggregate: repackaged jar hash churn is recorded, not treated as a mixed build'
Assert-True ($summary.Samples.Count -eq 3) 'aggregate: all three samples are recorded'
Assert-True ($summary.Samples[1].WindowFocused -eq $true -and $summary.Samples[1].FocusLabel -eq 'True/allFrames=True') `
    'aggregate: per-launch focus is preserved'
Assert-True ($summary.Samples[0].MaxFps -eq 240) 'aggregate: maxFps cap is recorded on every sample'
Assert-True ($summary.DllSha256 -eq 'dll-same') 'aggregate: shared DLL hash is recorded'

$rowsFail = @(
    (New-Row -Fps 70.0), (New-Row -Fps 60.0), (New-Row -Fps 50.0)
)
$failing = Get-SmokeFpsSummary -Rows $rowsFail -BaselineFps 100.0 -TolerancePct 15.0
Assert-True $failing.Valid 'tolerance: measurement validity is separate from the fps gate'
Assert-True (-not [bool]$failing.FpsWithinTolerance) 'tolerance: median 60 vs baseline 100 fails the 15% gate'
Assert-Approximately $failing.BaselineDeltaPct (-40.0) 0.0001 'tolerance: delta is -40%'

$even = Get-SmokeFpsSummary -Rows @(
    (New-Row -Fps 100.0), (New-Row -Fps 50.0), (New-Row -Fps 80.0), (New-Row -Fps 70.0)
)
Assert-Approximately $even.MedianFps 75.0 0.0001 'aggregate: even launch count averages middle values'
Assert-True $even.Valid 'aggregate: four healthy launches are valid'

$short = Get-SmokeFpsSummary -Rows @(
    (New-Row -Fps 100.0 -Seconds 1.0), (New-Row -Fps 100.0 -Seconds 1.0), (New-Row -Fps 100.0 -Seconds 1.0)
)
Assert-True (-not $short.Valid) 'window: sub-2s windows are rejected'
Assert-True (@($short.Errors | Where-Object { $_ -match 'shorter than 2s' }).Count -eq 3) `
    'window: each short window is named'

$fewFrames = Get-SmokeFpsSummary -Rows @(
    (New-Row -Fps 100.0 -Seconds 3.0), (New-Row -Fps 100.0 -Seconds 3.0), (New-Row -Fps 100.0 -Seconds 3.0)
) -MinMeasuredFrames 600
Assert-True (-not $fewFrames.Valid) 'window: 300 measured frames is rejected when the floor requires 600'
$fewFramesStrict = Get-SmokeFpsSummary -Rows @(
    (New-Row -Fps 100.0 -Seconds 3.0), (New-Row -Fps 100.0 -Seconds 3.0), (New-Row -Fps 100.0 -Seconds 3.0)
) -MinMeasuredFrames 600 -MinWindowSeconds 0
Assert-True (-not $fewFramesStrict.Valid) 'window: measured-frame floor also rejects a short window'

$cold = Get-SmokeFpsSummary -Rows @(
    (New-Row -Warmup 120), (New-Row -Warmup 120), (New-Row -Warmup 120)
)
Assert-True (-not $cold.Valid) 'warmup: 120-frame warmup is below the 600-frame smoke floor'
Assert-True (@($cold.Errors | Where-Object { $_ -match 'warmup 120' }).Count -eq 3) `
    'warmup: each short warmup is named'

$two = Get-SmokeFpsSummary -Rows @((New-Row), (New-Row))
Assert-True (-not $two.Valid) 'repeats: fewer than three launches are rejected'
Assert-True (@($two.Errors | Where-Object { $_ -match 'at least 3' }).Count -eq 1) `
    'repeats: the minimum launch count is explicit'

$mixedDll = Get-SmokeFpsSummary -Rows @(
    (New-Row -Dll 'dll-a'), (New-Row -Dll 'dll-b'), (New-Row -Dll 'dll-a')
)
Assert-True (-not $mixedDll.Valid) 'identity: a different DLL hash in any launch is rejected'
Assert-True (@($mixedDll.Errors | Where-Object { $_ -match 'DLL hash differs' }).Count -eq 1) `
    'identity: the mixed DLL launch is named'

$mixedProfile = Get-SmokeFpsSummary -Rows @(
    (New-Row -ProfileScale '67'), (New-Row -ProfileScale '100'), (New-Row -ProfileScale '67')
)
Assert-True (-not $mixedProfile.Valid) 'profile: a different effective profile in any launch is rejected'
Assert-True (@($mixedProfile.Errors | Where-Object { $_ -match 'effective profile differs' }).Count -eq 1) `
    'profile: the mixed-profile launch is named'

$mixedJarName = Get-SmokeFpsSummary -Rows @(
    (New-Row -Jar 'jar-a.jar'), (New-Row -Jar 'jar-b.jar'), (New-Row -Jar 'jar-a.jar')
)
Assert-True (-not $mixedJarName.Valid) 'identity: a different jar name in any launch is rejected'

$invalidFps = Get-SmokeFpsSummary -Rows @(
    (New-Row -Fps 100.0), (New-Row -Fps 100.0 -FpsOverride $null -Valid $false), (New-Row -Fps 100.0)
)
Assert-True (-not $invalidFps.Valid) 'validity: an invalid fps flag in any launch is rejected'

$missingFocus = Get-SmokeFpsSummary -Rows @(
    ([pscustomobject]@{ id = 'smoke'; fps = 100.0; fpsValid = $true; seconds = 3.0; warmupFrames = 600;
        frameTimesMs = [pscustomobject]@{ p50 = 8.0 }; build = [pscustomobject]@{
            dllSha256 = 'd'; jarName = 'j'; jarSha256 = 's' };
        effectiveConfig = [pscustomobject]@{ render_scale = '67' } }),
    (New-Row), (New-Row)
)
Assert-True (-not $missingFocus.Valid) 'focus: missing focus fields are rejected, not silently dropped'

# Robust smoke baseline reader (owner-approved 2026-12-21): same-protocol baseline wins,
# matrix t-09000 is only a fallback, malformed robust JSON falls back safely.
$robustDoc = '{"schema":"factory/smoke-fps-baseline/1","baselineFps":213.0}'
$matrixDoc = "{`"id`":`"t-09000`",`"fps`":118.797}`n{`"id`":`"t-09000`",`"fps`":119.609}`n"
Assert-Approximately (Get-SmokeBaselineFpsFromJson -RobustJson $robustDoc -MatrixJsonl $matrixDoc) 213.0 0.0001 'robust baseline wins over matrix row'
Assert-Approximately (Get-SmokeBaselineFpsFromJson -RobustJson '' -MatrixJsonl $matrixDoc) 118.797 0.0001 'matrix first t-09000 row is fallback'
Assert-Approximately (Get-SmokeBaselineFpsFromJson -RobustJson '{not json' -MatrixJsonl $matrixDoc) 118.797 0.0001 'malformed robust baseline falls back to matrix'
Assert-Approximately (Get-SmokeBaselineFpsFromJson -RobustJson '{"baselineFps":0}' -MatrixJsonl $matrixDoc) 118.797 0.0001 'non-positive robust baseline falls back'
Assert-Approximately (Get-SmokeBaselineFpsFromJson -RobustJson '{}' -MatrixJsonl '') 0.0 0.0001 'no baseline sources -> zero'

Write-Host ''
if ($script:failed -gt 0) {
    Write-Host ("SMOKE FPS LIB TESTS FAIL ({0} failed, {1} passed)" -f $script:failed, $script:passed) -ForegroundColor Red
    exit 1
}
Write-Host ("SMOKE FPS LIB TESTS PASS ({0} checks)" -f $script:passed) -ForegroundColor Green
exit 0
