# s5-ogl-instance.ps1 - the non-DX12 (OpenGL) comparison client for task-5 leg 2.
#
# Creates a full Prism instance copy `DX12-26.4-ogl` from the primary instance,
# following the bench's New-InstanceCopy pattern (own game dir, own copy of the
# FrozenAB2 harness save, own config), then removes the DirectX mod jar from THAT
# COPY ONLY so the client falls back to vanilla OpenGL. The primary DX12-26.4
# instance and payload are never modified.
#
# Same world/pose/time as the DX12 leg is achieved without any synthetic input:
# the DX12 exposure leg ends by restoring the player to the save's original pose
# and saving with time frozen at 9000, and the OGL copy is made from that save
# afterwards, so quick-play opens on the identical camera and sky.
#
# Actions:
#   -Action prepare  create/refresh the copy, move the Redstone Render jar out, set quick-play world
#   -Action launch   kill Prism + any OGL client, launch the OGL instance, wait for world load
#   -Action kill     stop the OGL client and Prism
#   -Action status   report instance/process state
#
# Usage:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-ogl-instance.ps1 -Action prepare
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-ogl-instance.ps1 -Action launch
param(
    [ValidateSet('prepare', 'launch', 'kill', 'status')]
    [string]$Action = 'status',
    [string]$PrimaryId = 'DX12-26.4',
    [string]$OglId = 'DX12-26.4-ogl',
    [string]$RepoRoot = '',
    [int]$WorldTimeoutSec = 180,
    [int]$SettleSec = 10
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')
. (Join-Path $PSScriptRoot 's5-lib.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$instRoot = Resolve-Dx12PrismInstances
$primaryDir = Join-Path $instRoot $PrimaryId
$primaryMc = Join-Path $primaryDir '.minecraft'
$oglDir = Join-Path $instRoot $OglId
$oglMc = Join-Path $oglDir '.minecraft'
$benchDir = Join-Path $repo 'bench'
$modBackup = Join-Path $benchDir 's5-ogl-mod-backup'
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null

function Get-OglPid { return (Get-S5JavawPid $OglId) }

function Stop-Client([int]$PidToStop, [string]$Why) {
    if ($PidToStop -le 0) { return }
    $p = Get-Process -Id $PidToStop -ErrorAction SilentlyContinue
    if ($p) {
        Write-Host ("stopping javaw pid {0} ({1})" -f $PidToStop, $Why)
        Stop-Process -Id $PidToStop -Force -ErrorAction SilentlyContinue
    }
}

function Stop-Prism {
    $prism = Get-Process prismlauncher -ErrorAction SilentlyContinue
    if ($prism) {
        Write-Host ("stopping prismlauncher pid(s) " + (($prism | ForEach-Object { $_.Id }) -join ','))
        $prism | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 2
    }
}

switch ($Action) {
    'status' {
        Write-Host ("primary dir : {0} exists={1}" -f $primaryDir, (Test-Path $primaryDir))
        Write-Host ("ogl dir     : {0} exists={1}" -f $oglDir, (Test-Path $oglDir))
        $pidOgl = Get-OglPid
        $pidPri = Get-S5JavawPid $PrimaryId
        Write-Host ("pids        : primary={0} ogl={1}" -f $pidPri, $pidOgl)
        if (Test-Path (Join-Path $oglMc 'mods')) {
            Write-Host ("ogl mods    : " + (((Get-ChildItem (Join-Path $oglMc 'mods')).Name) -join ', '))
        }
    }
    'prepare' {
        if (-not (Test-Path $primaryMc)) { Write-Host "FATAL primary instance missing: $primaryDir"; exit 2 }
        if (-not (Test-Path (Join-Path $primaryMc 'saves\FrozenAB2'))) {
            Write-Host 'FATAL primary FrozenAB2 harness save missing'; exit 2
        }
        if (-not (Test-Path $oglDir)) {
            Write-Host ("creating instance copy {0} <- {1}" -f $OglId, $PrimaryId)
            $null = robocopy $primaryDir $oglDir /E /NFL /NDL /NJH /NJS /XD 'logs' 'crash-reports' 'screenshots' 'saves'
            if ($LASTEXITCODE -ge 8) { Write-Host "FATAL robocopy failed (exit $LASTEXITCODE)"; exit 2 }
        } else {
            Write-Host ("instance copy {0} exists; refreshing payload only" -f $OglId)
            $null = robocopy (Join-Path $primaryMc 'mods') (Join-Path $oglMc 'mods') /MIR /NFL /NDL /NJH /NJS
            $null = robocopy (Join-Path $primaryDir 'mmc-pack.json') (Join-Path $oglDir 'mmc-pack.json') /NFL /NDL /NJH /NJS
        }
        # Own copy of the harness save, taken AFTER the DX12 exposure leg so it holds
        # the identical frozen time / restored player pose. Never the user's save.
        $srcSave = Join-Path $primaryMc 'saves\FrozenAB2'
        $dstSave = Join-Path $oglMc 'saves\FrozenAB2'
        if (Test-Path $dstSave) { Remove-Item $dstSave -Recurse -Force -ErrorAction SilentlyContinue }
        New-Item -ItemType Directory -Force -Path (Split-Path $dstSave -Parent) | Out-Null
        Copy-Item -LiteralPath $srcSave -Destination $dstSave -Recurse -Force
        $lock = Join-Path $dstSave 'session.lock'
        if (Test-Path $lock) { Remove-Item $lock -Force -ErrorAction SilentlyContinue }

        # instance.cfg: unique name + quick-play world so the OGL client opens the world itself.
        $cfgPath = Join-Path $oglDir 'instance.cfg'
        Set-S5KeyFile $cfgPath 'name' $OglId '=' | Out-Null
        Set-S5KeyFile $cfgPath 'JoinWorldOnLaunch' 'FrozenAB2' '=' | Out-Null
        Set-S5KeyFile $cfgPath 'JoinServerOnLaunch' 'false' '=' | Out-Null

        # Remove the DX12 adapter mod from THIS COPY ONLY. Move (not delete) so the
        # payload is recoverable and it is provable the primary was untouched.
        New-Item -ItemType Directory -Force -Path $modBackup | Out-Null
        $moved = @()
        Get-ChildItem (Join-Path $oglMc 'mods') -Filter '*.jar' -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -like 'redstonerender*.jar' -or $_.Name -like 'DirectXmod*.jar' } |
            ForEach-Object {
                $dest = Join-Path $modBackup $_.Name
                Move-Item -LiteralPath $_.FullName -Destination $dest -Force
                $moved += $_.Name
            }
        $remainingMods = @()
        if (Test-Path (Join-Path $oglMc 'mods')) {
            $remainingMods = @((Get-ChildItem (Join-Path $oglMc 'mods')).Name)
        }
        $saveLevel = Join-Path $dstSave 'level.dat'
        $saveSha = if (Test-Path $saveLevel) { (Get-FileHash -LiteralPath $saveLevel -Algorithm SHA256).Hash } else { 'missing' }
        $prep = [ordered]@{
            schema = 's5-ogl-prepare/1'
            oglId = $OglId
            primaryId = $PrimaryId
            copyDir = $oglDir
            saveCopiedFrom = $srcSave
            saveLevelDatSha = $saveSha
            movedModJars = $moved
            remainingMods = $remainingMods
            quickPlayWorld = (Get-S5KeyFile $cfgPath 'JoinWorldOnLaunch')
            prepareUtc = (Get-Date).ToUniversalTime().ToString('o')
        }
        $outPath = Join-Path $benchDir 's5-ogl-prepare.json'
        Save-S5Json $prep $outPath
        Write-Host ("moved mod jar(s) out of OGL copy: {0}" -f ($(if ($moved.Count) { $moved -join ', ' } else { '(none found)' })))
        Write-Host ("OGL mods remaining: {0}" -f ($remainingMods -join ', '))
        Write-Host ("quick-play world: {0}   save level.dat sha: {1}" -f $prep.quickPlayWorld, $saveSha.Substring(0, [Math]::Min(16, $saveSha.Length)))
        Write-Host ("wrote {0}" -f $outPath)
        Write-Host 'PREPARE OK'
    }
    'launch' {
        if (-not (Test-Path (Join-Path $oglDir 'instance.cfg'))) { Write-Host 'FATAL OGL instance not prepared (run -Action prepare)'; exit 2 }
        $existing = Get-OglPid
        if ($existing -gt 0) { Write-Host ("WARN an OGL client is already running (pid {0}); stopping it" -f $existing); Stop-Client $existing 'stale OGL client'; Start-Sleep -Seconds 2 }
        Stop-Prism
        $prismExe = Resolve-Dx12PrismExe
        $latest = Join-Path $oglMc 'logs\latest.log'
        Remove-Item -LiteralPath $latest -Force -ErrorAction SilentlyContinue
        Write-Host ("launching {0} --launch {1}" -f $prismExe, $OglId)
        Start-Process -FilePath $prismExe -ArgumentList '--launch', $OglId | Out-Null
        $deadline = (Get-Date).AddSeconds($WorldTimeoutSec)
        $worldLoaded = $false
        $lastTail = ''
        while ((Get-Date) -lt $deadline) {
            Start-Sleep -Seconds 3
            $text = Get-S5FileText $latest
            if ($text) {
                $lines = $text -split "`r?`n"
                $lastTail = ($lines | Select-Object -Last 1)
                if ($text -match 'Time elapsed:' -or $text -match 'Preparing spawn area: 100%' -or
                    $text -match 'Loaded \d+ advancements') {
                    $worldLoaded = $true
                    break
                }
                if ($text -match 'Crash report|Failed to start|InvalidInjectionException|MixinApplyError') {
                    Write-Host ('ERROR: OGL client failed to start; log tail: ' + $lastTail)
                    exit 3
                }
            }
        }
        $pidOgl = Get-OglPid
        if ($pidOgl -le 0) { Write-Host 'ERROR: no OGL javaw process found after launch'; exit 3 }
        if (-not $worldLoaded) {
            Write-Host ("TIMEOUT: world-load marker not seen in {0}s; client pid={1} left running for diagnosis" -f $WorldTimeoutSec, $pidOgl)
            Write-Host ('last log line: ' + $lastTail)
            exit 4
        }
        Write-Host ("world-load marker seen; settling {0}s" -f $SettleSec)
        Start-Sleep -Seconds $SettleSec
        $title = ''
        $child = Get-Process -Id $pidOgl -ErrorAction SilentlyContinue
        if ($child) { $title = $child.MainWindowTitle }
        Write-Host ("READY pid={0} title='{1}'" -f $pidOgl, $title)
        $statePath = Join-Path $benchDir 's5-ogl-launch.json'
        $state = [ordered]@{
            schema = 's5-ogl-launch/1'
            pid = $pidOgl
            instance = $OglId
            worldLoaded = $worldLoaded
            title = $title
            launchUtc = (Get-Date).ToUniversalTime().ToString('o')
        }
        Save-S5Json $state $statePath
        Write-Host 'LAUNCH OK'
    }
    'kill' {
        $pidOgl = Get-OglPid
        Stop-Client $pidOgl 'task-5 exposure OGL leg finished'
        Stop-Prism
        Write-Host 'KILL DONE'
    }
}
exit 0
