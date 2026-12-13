# s5-selftest.ps1 - offline self-test for the S5 measurement helpers.
#
# Runs without a client and without touching the game instance: exercises the
# options.txt editing/restore, the dll-diag census parser, the draws parser, the
# DXGI adapter query and one WDDM GPU snapshot for this PowerShell process.
# Use it to catch a broken helper before a granted client window is spent on it.
#
# Usage: powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-selftest.ps1
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$fail = 0
function Check([string]$Name, $Actual, $Expected) {
    if ([string]$Actual -eq [string]$Expected) {
        Write-Host ("PASS {0,-34} {1}" -f $Name, $Actual)
    } else {
        Write-Host ("FAIL {0,-34} got '{1}' expected '{2}'" -f $Name, $Actual, $Expected)
        $script:fail++
    }
}

$tmp = Join-Path $env:TEMP ('s5-selftest-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    # ---- options.txt round trip ('=' style and ':' style)
    $opt = Join-Path $tmp 'options.txt'
    [IO.File]::WriteAllText($opt, "version:5136`r`nrenderDistance:16`r`nmaxFps:120`r`n", (New-Object Text.UTF8Encoding($false)))
    $bak = Join-Path $tmp 'backup.txt'
    Check 'options snapshot' (Get-S5OptionsSnapshot $opt $bak) 'True'
    Check 'options set :' (Set-S5KeyFile $opt 'renderDistance' '8' ':') 'True'
    Check 'options read :' (Get-S5OptionsKey $opt 'renderDistance') '8'
    Check 'options read missing' (Get-S5OptionsKey $opt 'nope') ''
    Check 'options restore' (Restore-S5Options $opt $bak) 'True'
    Check 'options restored value' (Get-S5OptionsKey $opt 'renderDistance') '16'
    $props = Join-Path $tmp 'redstonerender.properties'
    [IO.File]::WriteAllText($props, "render_scale=67`r`nrt_denoise=0`r`n", (New-Object Text.UTF8Encoding($false)))
    Check 'properties set =' (Set-S5KeyFile $props 'rt_denoise' '1') 'True'
    $txt = Get-S5FileText $props
    Check 'properties contains' ($txt -match 'rt_denoise=1') 'True'

    # ---- slope
    Check 'slope 10/unit' (Get-S5Slope @(0.0, 1.0, 2.0, 3.0) @(10.0, 20.0, 30.0, 40.0)) '10'

    # ---- dll-diag census
    $diag = @(
        'rt-shadow scene: sections=1856 built=1856 tris=1481544 tlasSlot=3 tlasFail=0',
        'rt-shadow scene: sections=2000 built=1900 tris=1500000 tlasSlot=4 tlasFail=2',
        'rt-shadow ok #4200: 857x482 tlasSlot=3',
        'rt-hand ok #4200: in=857x482',
        'rt-shadow TLAS rebuild FAILED #3: out of memory'
    ) -join "`r`n"
    $ds = Get-S5DiagSummary $diag
    Check 'diag scene lines' $ds.scene_lines 2
    Check 'diag last sections' $ds.scene_sections 2000
    Check 'diag last built' $ds.scene_built 1900
    Check 'diag last tris' $ds.scene_tris 1500000
    Check 'diag last tlasFail' $ds.scene_tlasfail 2
    Check 'diag shadow_ok' $ds.shadow_ok_count 1
    Check 'diag hand_ok' $ds.hand_ok_count 1
    Check 'diag tlas failed' $ds.tlas_rebuild_failed 1
    Check 'diag device_removed 0' $ds.device_removed 0
    $ds2 = Get-S5DiagSummary 'DXGI_ERROR_DEVICE_REMOVED at presentSurface'
    Check 'diag device_removed 1' $ds2.device_removed 1

    # ---- draws counter
    $dr = Get-S5DrawCounter '[20:37:13] [Render thread/INFO]: [STDERR]: [dx12-diag] draws=1084461 indexed=1084461 pipeline=x'
    Check 'draws value' $dr.draws 1084461
    Check 'draws clock' $dr.clock '20:37:13'

    # ---- file slice reader (byte offset, not char index)
    $f = Join-Path $tmp 'slice.log'
    [IO.File]::WriteAllText($f, ('A' * 10) + "`r`nS5-MARKER`r`n", (New-Object Text.UTF8Encoding($false)))
    $lenA = 12
    $slice = Get-S5FileTextFrom $f $lenA
    Check 'slice from offset' ($slice -match 'S5-MARKER') 'True'
    Check 'slice excludes head' ($slice.StartsWith('A')) 'False'

    # ---- DXGI adapter + GPU snapshot (informational; not fatal if counters are missing)
    $ad = Get-S5DxgiAdapter
    if ($ad) {
        Write-Host ("INFO adapter: {0} dedicated={1:N2} GiB budget={2:N2} GiB luid={3}" -f `
                $ad.Name, ($ad.Dedicated / 1GB), ($ad.Budget / 1GB), $ad.LuidKey)
    } else {
        Write-Host 'INFO DXGI adapter query failed (counters-only mode still works)'
    }
    $snap = Get-S5GpuSnapshot ([int]$PID) $ad
    Write-Host ("INFO self GPU snapshot: ded={0:N1}MB 3d_util={1:N2}% adapter_ded={2:N1}MB counters_ok={3}" -f `
            $snap.gpu_ded_mb, $snap.gpu3d_util_pct, $snap.adapter_ded_mb, $snap.gpu_counters_ok)

    # ---- javaw lookup must not match the OGL copy when asked for the primary
    Check 'javaw pid (none running)' (Get-S5JavawPid 'DX12-26.4') 0
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

if ($fail -gt 0) { Write-Host ("SELFTEST FAILED: {0} check(s)" -f $fail); exit 1 }
Write-Host 'SELFTEST PASS'
exit 0
