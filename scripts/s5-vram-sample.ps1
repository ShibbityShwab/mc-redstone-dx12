# s5-vram-sample.ps1 - one-shot VRAM/working-set sample for a running Minecraft client.
#
# Small standalone helper (task-5 leg 1 asks for a VRAM sample script). Prints:
#   * DXGI QueryVideoMemoryInfo on adapter 0: dedicated VRAM, live budget, available,
#     and the CALLING process's CurrentUsage (DXGI's usage number is process-scoped, so
#     from this script it is ~0 for the client - it is printed to make that explicit);
#   * the client process's own VRAM through the WDDM GPU Process Memory counters
#     (Dedicated/Local/Shared) and the adapter total - the same accounting Task Manager
#     shows, and the correct way to measure another process's VRAM;
#   * working set / private bytes / CPU time and the latest dll-diag scene census.
#
# Usage:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-vram-sample.ps1
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-vram-sample.ps1 -Csv
param(
    [string]$InstanceId = '',
    [string]$RepoRoot = '',
    [switch]$Csv
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instance = Resolve-Dx12Instance $InstanceId
$diag = Join-Path $repo 'dll-diag.log'
$adapter = Get-S5DxgiAdapter
$pidGame = Get-S5JavawPid $instance

$row = [ordered]@{
    ts = (Get-Date).ToUniversalTime().ToString('o')
    instance = $instance
    client_pid = $pidGame
    adapter = if ($adapter) { $adapter.Name } else { 'unknown' }
    dedicated_vram_gb = if ($adapter) { [Math]::Round($adapter.Dedicated / 1GB, 2) } else { 0 }
    dxgi_budget_mb = if ($adapter) { [Math]::Round($adapter.Budget / 1MB, 1) } else { 0 }
    dxgi_available_mb = if ($adapter) { [Math]::Round([Math]::Max([double]0.0, [double]($adapter.Budget - $adapter.Usage)) / 1MB, 1) } else { 0 }
    dxgi_caller_usage_mb = if ($adapter) { [Math]::Round($adapter.Usage / 1MB, 1) } else { 0 }
    client_gpu_dedicated_mb = 0
    client_gpu_local_mb = 0
    client_gpu_shared_mb = 0
    client_gpu3d_util_pct = 0
    adapter_dedicated_mb = 0
    working_set_mb = 0
    private_mb = 0
    cpu_s = 0
    scene = ''
    draws = -1
}
if ($pidGame -gt 0) {
    $p = Get-Process -Id $pidGame -ErrorAction SilentlyContinue
    if ($p) {
        $row.working_set_mb = [Math]::Round($p.WorkingSet64 / 1MB, 1)
        $row.private_mb = [Math]::Round($p.PrivateMemorySize64 / 1MB, 1)
        $row.cpu_s = [Math]::Round($p.CPU, 1)
    }
    $snap = Get-S5GpuSnapshot $pidGame $adapter
    $row.client_gpu_dedicated_mb = [Math]::Round($snap.gpu_ded_mb, 1)
    $row.client_gpu_local_mb = [Math]::Round($snap.gpu_local_mb, 1)
    $row.client_gpu_shared_mb = [Math]::Round($snap.gpu_shared_mb, 1)
    $row.client_gpu3d_util_pct = [Math]::Round($snap.gpu3d_util_pct, 1)
    $row.adapter_dedicated_mb = [Math]::Round($snap.adapter_ded_mb, 1)
}
$diagText = Get-S5FileText $diag
$ds = Get-S5DiagSummary $diagText
if ($ds.scene_lines -gt 0) {
    $row.scene = ('sections={0} built={1} tris={2} tlasFail={3}' -f $ds.scene_sections, $ds.scene_built, $ds.scene_tris, $ds.scene_tlasfail)
}
$latest = Join-Path (Join-Path (Resolve-Dx12PrismInstances) $instance) '.minecraft\logs\latest.log'
$dc = Get-S5DrawCounter (Get-S5FileText $latest)
$row.draws = $dc.draws

if ($Csv) {
    Write-Output (($row.Values | ForEach-Object { $_ }) -join ',')
} else {
    foreach ($k in $row.Keys) { Write-Host ('{0,-24}= {1}' -f $k, $row[$k]) }
}
exit 0
