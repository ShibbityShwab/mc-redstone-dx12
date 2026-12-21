# Smoke fps environment monitor (read-only): starts a factory smoke run, then samples
# total CPU, top CPU process, javaw CPU, GPU 3D/compute utilisation, display refresh and
# the javaw/prism PID set once per second until the run's report.json appears.
param(
    [string]$Out = (Join-Path $PSScriptRoot 'smoke-fps-monitor.csv'),
    [int]$MaxSeconds = 360
)
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $repo
$start = & python factory/cli.py run start --tier smoke --json | Out-String
Write-Host $start
$runId = ($start | ConvertFrom-Json).runId
if (-not $runId) { Write-Host 'no runId'; exit 2 }
$report = Join-Path $repo "factory\runs\$runId\report.json"
"timestamp,totalCpuPct,topProc,topProcCores,javawCores,gpu3dPct,gpuComputePct,javawMB,refreshHz,procs" | Set-Content $Out -Encoding UTF8
$prev = @{}
Get-Process | ForEach-Object { if ($_.CPU -ne $null) { $prev[$_.Id] = $_.CPU } }
$t0 = Get-Date
$tick = 0
while (((Get-Date) - $t0).TotalSeconds -lt $MaxSeconds -and -not (Test-Path $report)) {
    Start-Sleep -Milliseconds 1000
    $tick++
    $now = Get-Process
    $rows = @()
    foreach ($p in $now) {
        if ($p.CPU -eq $null) { continue }
        if ($prev.ContainsKey($p.Id)) {
            $rows += [pscustomobject]@{ Name = $p.ProcessName; Id = $p.Id; Cores = [math]::Round($p.CPU - $prev[$p.Id], 2) }
        }
        $prev[$p.Id] = $p.CPU
    }
    $top = $rows | Sort-Object Cores -Descending | Select-Object -First 1
    $jw = ($rows | Where-Object Name -eq 'javaw' | Measure-Object Cores -Sum).Sum
    $jwp = $now | Where-Object ProcessName -eq 'javaw' | Select-Object -First 1
    $tot = (Get-Counter '\Processor(_Total)\% Processor Time' -ErrorAction SilentlyContinue).CounterSamples.CookedValue
    $g = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
    $g3d = ($g | Where-Object InstanceName -match 'engtype_3d' | Measure-Object CookedValue -Sum).Sum
    $gc = ($g | Where-Object InstanceName -match 'engtype_compute' | Measure-Object CookedValue -Sum).Sum
    $refresh = ''
    if ($tick % 5 -eq 0) {
        $refresh = (Get-CimInstance Win32_VideoController | Select-Object -First 1).CurrentRefreshRate
    }
    $procs = (($now | Where-Object { $_.ProcessName -match 'javaw|prism' } | ForEach-Object { "$($_.ProcessName):$($_.Id)" }) -join ' ')
    $line = "{0},{1:N1},{2},{3},{4},{5:N1},{6:N1},{7},{8},{9}" -f (Get-Date -Format 'HH:mm:ss'), [double]$tot, $top.Name, $top.Cores, [double]$jw, [double]$g3d, [double]$gc, ([math]::Round(($jwp.WorkingSet64 / 1MB), 0)), $refresh, $procs
    Add-Content $Out $line -Encoding UTF8
}
Write-Host "monitor done runId=$runId samples=$tick"
& python factory/cli.py run wait --id $runId --json | Out-String | Write-Host
