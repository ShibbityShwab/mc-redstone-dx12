# smoke-fps-lib.ps1 - pure aggregation helpers for the factory smoke fps gate.
#
# Dot-sourced by scripts/check.ps1 and exercised without a client by
# scripts/smoke-fps-lib.tests.ps1. Keep this file Windows PowerShell 5.1
# compatible and side-effect free: no file, process, GPU or client access.

function Get-SmokeFpsMedian {
    param([double[]]$Values)
    if ($null -eq $Values -or $Values.Count -eq 0) {
        throw 'smoke fps median requires at least one value'
    }
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    if ($n % 2 -eq 1) {
        return [double]$sorted[[int](($n - 1) / 2)]
    }
    return ([double]$sorted[[int]($n / 2) - 1] + [double]$sorted[[int]($n / 2)]) / 2.0
}

function Get-SmokeConfigFingerprint {
    param($Row)
    if ($null -eq $Row -or $null -eq $Row.effectiveConfig) { return '' }
    $parts = @()
    foreach ($prop in @($Row.effectiveConfig.PSObject.Properties | Sort-Object Name)) {
        $parts += ([string]$prop.Name + '=' + [string]$prop.Value)
    }
    return ($parts -join ';')
}

function Get-SmokeFpsSummary {
    param(
        [object[]]$Rows,
        [string[]]$Tags = @(),
        [string[]]$JsonlPaths = @(),
        [double]$BaselineFps = 0,
        [double]$TolerancePct = 15.0,
        [int]$MaxFps = 240,
        [int]$MinWarmupFrames = 600,
        [double]$MinWindowSeconds = 2.0,
        [double]$MinMeasuredFrames = 600,
        [int]$MinSamples = 3
    )

    $errors = New-Object System.Collections.Generic.List[string]
    $rows = @($Rows | Where-Object { $null -ne $_ })
    if ($rows.Count -lt $MinSamples) {
        $errors.Add("expected at least $MinSamples same-build launches, got $($rows.Count)") | Out-Null
    }

    $samples = New-Object System.Collections.Generic.List[object]
    $fpsValues = New-Object System.Collections.Generic.List[double]
    $p50Values = New-Object System.Collections.Generic.List[double]
    $firstDll = $null
    $firstJarName = $null
    $firstConfig = $null

    for ($i = 0; $i -lt $rows.Count; $i++) {
        $row = $rows[$i]
        $launch = $i + 1
        $tag = if ($i -lt $Tags.Count) { $Tags[$i] } else { '' }
        $jsonl = if ($i -lt $JsonlPaths.Count) { $JsonlPaths[$i] } else { '' }

        $fps = if ($null -ne $row.fps) { [double]$row.fps } else { $null }
        $seconds = if ($null -ne $row.seconds) { [double]$row.seconds } else { $null }
        $warmup = if ($null -ne $row.warmupFrames) { [int]$row.warmupFrames } else { $null }
        $p50 = if ($null -ne $row.frameTimesMs -and $null -ne $row.frameTimesMs.p50) {
            [double]$row.frameTimesMs.p50
        } else { $null }
        $measuredFrames = if ($null -ne $fps -and $null -ne $seconds) { $fps * $seconds } else { $null }

        $dll = ''
        $jar = ''
        $jarSha = ''
        if ($null -ne $row.build) {
            $dll = [string]$row.build.dllSha256
            $jar = [string]$row.build.jarName
            $jarSha = [string]$row.build.jarSha256
        }
        $config = Get-SmokeConfigFingerprint $row

        if ([string]$row.id -ne 'smoke') {
            $errors.Add("launch ${launch}: row id is '$($row.id)', expected 'smoke'") | Out-Null
        }
        if ($null -eq $row.fpsValid -or -not [bool]$row.fpsValid) {
            $errors.Add("launch ${launch}: fpsValid is not true") | Out-Null
        }
        if ($null -eq $fps -or $fps -le 0) {
            $errors.Add("launch ${launch}: fps is missing or non-positive") | Out-Null
        }
        if ($null -eq $seconds -or $seconds -lt $MinWindowSeconds) {
            $errors.Add(("launch {0}: fps window {1}s is shorter than {2}s" -f `
                        $launch, $seconds, $MinWindowSeconds)) | Out-Null
        }
        if ($null -eq $measuredFrames -or $measuredFrames -lt ($MinMeasuredFrames - 0.5)) {
            $errors.Add(("launch {0}: measured {1} frames is below {2}" -f `
                        $launch, $measuredFrames, $MinMeasuredFrames)) | Out-Null
        }
        if ($null -eq $warmup -or $warmup -lt $MinWarmupFrames) {
            $errors.Add(("launch {0}: warmup {1} frames is below {2}" -f `
                        $launch, $warmup, $MinWarmupFrames)) | Out-Null
        }
        if ($null -eq $row.windowFocused -or $null -eq $row.windowFocus) {
            $errors.Add("launch ${launch}: window focus fields are missing") | Out-Null
        }
        if ([string]::IsNullOrEmpty($dll)) {
            $errors.Add("launch ${launch}: build.dllSha256 is missing") | Out-Null
        }
        if ([string]::IsNullOrEmpty($jar)) {
            $errors.Add("launch ${launch}: build.jarName is missing") | Out-Null
        }
        if ([string]::IsNullOrEmpty($config)) {
            $errors.Add("launch ${launch}: effectiveConfig is missing") | Out-Null
        }

        if ($i -eq 0) {
            $firstDll = $dll
            $firstJarName = $jar
            $firstConfig = $config
        } else {
            if ($dll -ne $firstDll) {
                $errors.Add("launch ${launch}: DLL hash differs from launch 1 (mixed build)") | Out-Null
            }
            if ($jar -ne $firstJarName) {
                $errors.Add("launch ${launch}: jar name differs from launch 1 (mixed build)") | Out-Null
            }
            if ($config -ne $firstConfig) {
                $errors.Add("launch ${launch}: effective profile differs from launch 1") | Out-Null
            }
        }

        if ($null -ne $fps) { $fpsValues.Add($fps) | Out-Null }
        if ($null -ne $p50) { $p50Values.Add($p50) | Out-Null }

        $focusAll = if ($null -ne $row.windowFocus -and $null -ne $row.windowFocus.allFrames) {
            $row.windowFocus.allFrames
        } else { $null }
        $focusLabel = if ($null -ne $row.windowFocused -and $null -ne $focusAll) {
            ("{0}/allFrames={1}" -f $row.windowFocused, $focusAll)
        } else { '?' }

        $samples.Add([pscustomobject]@{
            Launch       = $launch
            Tag          = $tag
            Jsonl        = $jsonl
            Fps          = $fps
            Seconds      = $seconds
            MeasuredFrames = $measuredFrames
            WarmupFrames = $warmup
            P50Ms        = $p50
            WindowFocused = $row.windowFocused
            WindowFocus  = $row.windowFocus
            FocusLabel   = $focusLabel
            MaxFps       = $MaxFps
            DllSha256    = $dll
            JarName      = $jar
            JarSha256    = $jarSha
        }) | Out-Null
    }

    $median = $null
    $min = $null
    $max = $null
    $range = $null
    $spreadPct = $null
    if ($fpsValues.Count -gt 0) {
        $median = Get-SmokeFpsMedian $fpsValues.ToArray()
        $min = ($fpsValues | Measure-Object -Minimum).Minimum
        $max = ($fpsValues | Measure-Object -Maximum).Maximum
        $range = [double]$max - [double]$min
        if ($median -gt 0) { $spreadPct = 100.0 * $range / $median }
    }

    $p50Median = if ($p50Values.Count -gt 0) {
        Get-SmokeFpsMedian $p50Values.ToArray()
    } else { $null }

    $deltaPct = $null
    $withinTolerance = $null
    if ($BaselineFps -gt 0 -and $null -ne $median) {
        $deltaPct = 100.0 * ($median - $BaselineFps) / $BaselineFps
        $withinTolerance = ([Math]::Abs($deltaPct) -le $TolerancePct)
    }

    $jarStable = (@($samples | ForEach-Object { $_.JarSha256 } | Select-Object -Unique).Count -le 1)
    return [pscustomobject]@{
        Schema                    = 'factory/smoke-fps-summary/1'
        Launches                  = $rows.Count
        Tags                      = @($Tags)
        JsonlPaths                = @($JsonlPaths)
        BaselineFps               = if ($BaselineFps -gt 0) { $BaselineFps } else { $null }
        TolerancePct              = $TolerancePct
        MaxFps                    = $MaxFps
        MinWarmupFrames           = $MinWarmupFrames
        MinMeasuredFrames         = $MinMeasuredFrames
        MinWindowSeconds          = $MinWindowSeconds
        MedianFps                 = $median
        MinFps                    = $min
        ObservedMaxFps            = $max
        RangeFps                  = $range
        SpreadPct                 = $spreadPct
        P50MsMedian               = $p50Median
        BaselineDeltaPct          = $deltaPct
        FpsWithinTolerance        = $withinTolerance
        DllSha256                 = $firstDll
        JarName                   = $firstJarName
        EffectiveConfigFingerprint = $firstConfig
        JarHashStable             = $jarStable
        Valid                     = ($errors.Count -eq 0)
        Errors                    = $errors.ToArray()
        Samples                   = $samples.ToArray()
    }
}

# Robust smoke fps baseline (owner-approved 2026-12-21).
# The serialized matrix baseline (baseline-matrix.jsonl, id t-09000) was recorded with
# the standard matrix sampling window (~120 warm-up frames, short fps window, default cap).
# `check.ps1 -Fast` measures three launches with warm-up 600 + 600 fps frames at maxFps 240;
# those two protocols measure different GPU/clock regimes (~119 vs ~213 fps on the same
# build), so -Fast reads its own same-protocol baseline from baseline-smoke-fps.json first.
# Falls back to the matrix t-09000 fps only when no robust baseline is present.
function Get-SmokeBaselineFpsFromJson {
    param(
        [string]$RobustJson = '',
        [string]$MatrixJsonl = ''
    )
    if ($RobustJson -and $RobustJson.Trim()) {
        try {
            $doc = $RobustJson | ConvertFrom-Json
            if ($null -ne $doc.baselineFps) {
                $v = [double]$doc.baselineFps
                if (-not [double]::IsNaN($v) -and -not [double]::IsInfinity($v) -and $v -gt 0.0) {
                    return $v
                }
            }
        } catch { }
    }
    if ($MatrixJsonl) {
        foreach ($line in ($MatrixJsonl -split "`n")) {
            if (-not $line.Trim()) { continue }
            try {
                $row = $line | ConvertFrom-Json
                if ([string]$row.id -eq 't-09000' -and $null -ne $row.fps) {
                    $v = [double]$row.fps
                    if ($v -gt 0.0) { return $v }
                }
            } catch { }
        }
    }
    return 0.0
}
