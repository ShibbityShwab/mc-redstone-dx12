# Direct bench.ps1 run with an environment sampler (read-only monitor).
# Usage: powershell -File docs\evidence\smoke-fps-bench-monitor.ps1 -Tag smoke-fps-dirty2 [-DllPath <path>] [-Scenarios bench\scenarios\smoke.json]
param(
    [Parameter(Mandatory = $true)][string]$Tag,
    [string]$Scenarios = 'bench\scenarios\smoke.json',
    [string]$DllPath = '',
    [string]$ExtraArgs = ''
)
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$mon = Join-Path $PSScriptRoot ("smoke-fps-monitor-$Tag.csv")
$stdout = Join-Path $PSScriptRoot ("smoke-fps-bench-$Tag.stdout.log")
$stderr = Join-Path $PSScriptRoot ("smoke-fps-bench-$Tag.stderr.log")
$benchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $repo 'scripts\bench.ps1'),
    '-Mode', 'matrix', '-Scenarios', $Scenarios, '-Tag', $Tag, '-NoBuild', '-PidScoped',
    '-InstanceId', 'DX12-26.4-factory', '-ClientStateFile', 'bench\smoke-fps-client-state.json')
if ($DllPath) { $benchArgs += @('-DllPath', $DllPath) }
if ($ExtraArgs) { $benchArgs += ($ExtraArgs -split ' ') }
Set-Location $repo
. (Join-Path $PSScriptRoot 'smoke-fps-adl.ps1')
$p = Start-Process -FilePath 'powershell.exe' -ArgumentList $benchArgs -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr
"timestamp,totalCpuPct,topProc,topCores,javawCores,javawMB,gpu3dPct,gpuComputePct,gpuCopyPct,javawThreads,handleCount,refreshHz,gfxclkMHz,memclkMHz,gpuVoltageMv,gpuPowerW,procs" | Set-Content $mon -Encoding UTF8
$clkLog = Join-Path $PSScriptRoot ("smoke-fps-gpuclock-$Tag.csv")
"timestamp,gfxclkMHz,memclkMHz,gpuVoltageMv,gpuPowerW" | Set-Content $clkLog -Encoding UTF8
$null = [AdlPm]::Init()
$prev = @{}
Get-Process | ForEach-Object { if ($_.CPU -ne $null) { $prev[$_.Id] = $_.CPU } }
$t0 = Get-Date
$tick = 0
while (-not $p.HasExited -and ((Get-Date) - $t0).TotalSeconds -lt 280) {
    for ($i = 0; $i -lt 4; $i++) {
        Start-Sleep -Milliseconds 250
        Add-Content $clkLog ("{0},{1}" -f (Get-Date -Format 'HH:mm:ss.fff'), (Get-AdlPmSample)) -Encoding UTF8
    }
    $p.Refresh()
    $tick++
    $now = Get-Process
    $rows = @()
    foreach ($q in $now) {
        if ($q.CPU -eq $null) { continue }
        if ($prev.ContainsKey($q.Id)) {
            $rows += [pscustomobject]@{ Name = $q.ProcessName; Id = $q.Id; Cores = [math]::Round($q.CPU - $prev[$q.Id], 2) }
        }
        $prev[$q.Id] = $q.CPU
    }
    $top = $rows | Sort-Object Cores -Descending | Select-Object -First 1
    $jw = ($rows | Where-Object Name -eq 'javaw' | Measure-Object Cores -Sum).Sum
    $jwp = $now | Where-Object ProcessName -eq 'javaw' | Select-Object -First 1
    $tot = (Get-Counter '\Processor(_Total)\% Processor Time' -ErrorAction SilentlyContinue).CounterSamples.CookedValue
    $g = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
    $g3d = ($g | Where-Object InstanceName -match 'engtype_3d' | Measure-Object CookedValue -Sum).Sum
    $gc = ($g | Where-Object InstanceName -match 'engtype_compute' | Measure-Object CookedValue -Sum).Sum
    $gcopy = ($g | Where-Object InstanceName -match 'engtype_copy' | Measure-Object CookedValue -Sum).Sum
    $refresh = ''
    if ($tick % 5 -eq 0) { $refresh = (Get-CimInstance Win32_VideoController | Select-Object -First 1).CurrentRefreshRate }
    $jwThreads = if ($jwp) { $jwp.Threads.Count } else { '' }
    $jwHandles = if ($jwp) { $jwp.HandleCount } else { '' }
    $jwMB = if ($jwp) { [math]::Round($jwp.WorkingSet64 / 1MB, 0) } else { '' }
    $procs = (($now | Where-Object { $_.ProcessName -match 'javaw|prism' } | ForEach-Object { "$($_.ProcessName):$($_.Id)" }) -join ' ')
    $clk = Get-AdlPmSample
    $line = "{0},{1:N1},{2},{3},{4},{5},{6:N1},{7:N1},{8:N1},{9},{10},{11},{12},{13}" -f (Get-Date -Format 'HH:mm:ss'), [double]$tot, $top.Name, $top.Cores, [double]$jw, $jwMB, [double]$g3d, [double]$gc, [double]$gcopy, $jwThreads, $jwHandles, $refresh, $clk, $procs
    Add-Content $mon $line -Encoding UTF8
}
if (-not $p.HasExited) { Write-Host "bench still running after timeout"; }
else { Write-Host "bench exited code=$($p.ExitCode) ticks=$tick" }
Get-Content $stdout -ErrorAction SilentlyContinue | Select-String -Pattern 'profile   :|rows=|^\s*\|\s*`|BENCH RESULT|REFUSED|error' | ForEach-Object { $_.Line.Trim() }
if (Test-Path $stderr) { Get-Content $stderr -ErrorAction SilentlyContinue | Select-Object -Last 5 }
$jsonl = Join-Path $repo "bench\matrix-$Tag.jsonl"
if (Test-Path $jsonl) {
    $j = Get-Content $jsonl -Raw | ConvertFrom-Json
    "ROW tag=$Tag fps=$($j.fps) frames=$($j.frames) seconds=$($j.seconds) p50=$($j.frameTimesMs.p50) p95=$($j.frameTimesMs.p95) p99=$($j.frameTimesMs.p99) max=$($j.frameTimesMs.max) dll=$($j.build.dllSha256) focus=$($j.windowFocus.atStart)/$($j.windowFocus.atEnd) focusedFrames=$($j.windowFocus.focusedFrames)"
}
