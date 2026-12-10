# Records bench/baseline-matrix.jsonl as the per-row MEDIAN of N matrix runs.
#
# Why: on this host individual bench rows intermittently measure 10-15% slow
# (background apps), so a single-run baseline freezes a transient and makes any
# later single-launch verification fail on a random row. The median per row is
# robust to one bad run. Only `fps` is medianised; mask/image fields are taken
# from the first run (they are stable).
#
#   powershell -ExecutionPolicy Bypass -File .\scripts\baseline-median.ps1 [-Runs 3]
param([int]$Runs = 3, [string]$RepoRoot = '')
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $RepoRoot) { $RepoRoot = Split-Path -Parent $here }
$bench = Join-Path $here 'bench-v2.ps1'
$scen  = Join-Path $RepoRoot 'bench\scenarios\sun-times.json'
$out   = Join-Path $RepoRoot 'bench\baseline-matrix.jsonl'
$jsonls = @()
for ($i = 1; $i -le $Runs; $i++) {
    $tag = 'baseline-med-' + $i
    Write-Host ("=== median baseline run {0}/{1} (tag {2}) ===" -f $i, $Runs, $tag)
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $bench -Mode matrix -Scenarios $scen -Tag $tag -NoReport | Out-Host
    Get-Process javaw,prismlauncher -EA SilentlyContinue | Stop-Process -Force -EA SilentlyContinue
    Start-Sleep -Seconds 2
    $p = Join-Path $RepoRoot ("bench\matrix-{0}.jsonl" -f $tag)
    if (-not (Test-Path $p)) { throw "missing $p" }
    $jsonls += @(Get-Content $p | Where-Object { $_ -match '^\s*\{' } | ForEach-Object { $_ | ConvertFrom-Json })
}
# Group by row index (scenario order is identical across runs).
$n = ($jsonls.Count / $Runs)
if ($n * $Runs -ne $jsonls.Count) { throw 'row count mismatch across runs' }
$rows = New-Object System.Collections.Generic.List[object]
for ($r = 0; $r -lt $n; $r++) {
    $sample = $jsonls[$r]                      # first run: non-fps fields
    $fps = @()
    for ($k = 0; $k -lt $Runs; $k++) { $fps += [double]$jsonls[$k * $n + $r].fps }
    $sorted = $fps | Sort-Object
    $median = if ($Runs % 2 -eq 1) { $sorted[[int]($Runs / 2)] } else { ($sorted[$Runs/2 - 1] + $sorted[$Runs/2]) / 2.0 }
    $sample.fps = [math]::Round($median, 6)
    $rows.Add($sample)
}
$lines = $rows | ForEach-Object { $_ | ConvertTo-Json -Compress -Depth 20 }
[IO.File]::WriteAllLines($out, $lines, (New-Object System.Text.UTF8Encoding($false)))
Write-Host ("baseline updated (median of {0} runs): {1}" -f $Runs, $out)
Write-Host ("rows={0} fps: {1}" -f $rows.Count, (($rows | ForEach-Object { '{0:N1}' -f $_.fps }) -join ' '))