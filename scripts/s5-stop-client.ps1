# s5-stop-client.ps1 - stop the client launched for an S5 leg and restore the fixture.
#
# Stops ONLY javaw processes whose game directory belongs to the given instance and the
# Prism launcher process, then restores options.txt from the S5 snapshot and reports the
# restored DX12 config keys + the user's "New World" level.dat hash vs the baseline taken
# before the S5 legs (AGENTS.md ground rule 5: the user save must be untouched).
#
# Usage:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-stop-client.ps1
param(
    [string]$InstanceId = '',
    [string]$RepoRoot = '',
    [switch]$RestoreOptions,
    [string]$OptionsBackup = '',
    [switch]$KeepPrism
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances
$mc = Join-Path (Join-Path $instRoot $instance) '.minecraft'
$benchDir = Join-Path $repo 'bench'
if (-not $OptionsBackup) { $OptionsBackup = Join-Path $benchDir 's5-options-shipped.txt' }

$pidGame = Get-S5JavawPid $instance
if ($pidGame -gt 0) {
    Write-Host ('stopping javaw pid {0} (instance {1})' -f $pidGame, $instance)
    Stop-Process -Id $pidGame -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 2
} else {
    Write-Host ('no javaw for instance {0}' -f $instance)
}
if (-not $KeepPrism) {
    $prism = Get-Process prismlauncher -ErrorAction SilentlyContinue
    if ($prism) {
        Write-Host ('stopping prismlauncher pid(s) ' + (($prism | ForEach-Object { $_.Id }) -join ','))
        $prism | Stop-Process -Force -ErrorAction SilentlyContinue
    }
}

$optionsPath = Join-Path $mc 'options.txt'
$optionsRestored = $false
$optionsMatch = $false
if ($RestoreOptions) {
    $optionsRestored = Restore-S5Options $optionsPath $OptionsBackup
    if ($optionsRestored) {
        $a = (Get-FileHash -LiteralPath $optionsPath -Algorithm SHA256).Hash
        $b = (Get-FileHash -LiteralPath $OptionsBackup -Algorithm SHA256).Hash
        $optionsMatch = ($a -eq $b)
        Write-Host ('options.txt restored from {0}: {1}' -f $OptionsBackup, $optionsMatch)
        Write-Host ('renderDistance={0} maxFps={1} guiScale={2} overrideWidth={3}' -f `
                (Get-S5OptionsKey $optionsPath 'renderDistance'), (Get-S5OptionsKey $optionsPath 'maxFps'),
                (Get-S5OptionsKey $optionsPath 'guiScale'), (Get-S5OptionsKey $optionsPath 'overrideWidth'))
    } else {
        Write-Host ('WARN options backup missing: {0}' -f $OptionsBackup)
    }
}

# ---- restored DX12 profile (the bench's Restore-Shipped is the writer; verify it here)
$cfgPath = Join-Path $mc 'config\redstonerender.properties'
if (-not (Test-Path -LiteralPath $cfgPath)) { $cfgPath = Join-Path $mc 'config\gl4dx12.properties' }
$shipped = [ordered]@{}
if (Test-Path -LiteralPath $cfgPath) {
    $text = Get-S5FileText $cfgPath
    foreach ($k in @('render_scale', 'hud_native', 'rt_shadows', 'rt_samples', 'rt_sun_angle', 'rt_denoise',
            'rt_hand_denoise', 'amd_fg', 'rt_nrc', 'dx12_bench', 'bench_matrix', 'bench_tag')) {
        $m = [regex]::Match($text, '(?m)^\s*' + [regex]::Escape($k) + '\s*=\s*(.*)$')
        $shipped[$k] = if ($m.Success) { $m.Groups[1].Value.Trim() } else { 'absent' }
    }
}

# ---- user save integrity
$newWorldLevel = Join-Path $mc 'saves\New World\level.dat'
$baselinePath = Join-Path $benchDir 's5-user-save-baseline.json'
$nowHash = if (Test-Path $newWorldLevel) { (Get-FileHash -LiteralPath $newWorldLevel -Algorithm SHA256).Hash } else { 'missing' }
$baseline = Read-S5Json $baselinePath
if (-not $baseline) {
    $baseline = [ordered]@{
        schema = 's5-user-save-baseline/1'
        path = $newWorldLevel
        sha256 = $nowHash
        recordedUtc = (Get-Date).ToUniversalTime().ToString('o')
    }
    Save-S5Json $baseline $baselinePath
    Write-Host ('user save baseline recorded: ' + $nowHash.Substring(0, 16))
} 
$saveUnchanged = ($baseline.sha256 -eq $nowHash)

$state = [ordered]@{
    schema = 's5-stop-state/1'
    instance = $instance
    stoppedPid = $pidGame
    optionsRestored = $optionsRestored
    optionsMatchSnapshot = $optionsMatch
    restoredConfig = $shipped
    userSaveLevelDatSha = $nowHash
    userSaveUnchanged = $saveUnchanged
    stoppedUtc = (Get-Date).ToUniversalTime().ToString('o')
}
$outPath = Join-Path $benchDir ("s5-stop-state-{0}.json" -f $instance)
Save-S5Json $state $outPath
Write-Host ('restored DX12 profile: ' + (($shipped.Keys | ForEach-Object { "$_=$($shipped[$_])" }) -join ' '))
Write-Host ('user "New World" level.dat unchanged: {0} (sha {1})' -f $saveUnchanged, $nowHash.Substring(0, 16))
Write-Host ('wrote {0}' -f $outPath)
if (-not $saveUnchanged) { Write-Host 'ERROR: user save changed - investigate before reporting'; exit 5 }
Write-Host 'STOP OK'
exit 0
