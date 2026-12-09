# Builds the 26.4 DirectXmod port, bundles our native dx12_mc.dll, installs it into
# Prism instance DX12-26.4 and launches. The 26.3 instance is never touched.
# Usage: .\deploy-dx12-26.4.ps1 [-SkipBuild] [-TimeoutSec 300]
param(
    [switch]$SkipBuild,
    [int]$TimeoutSec = 300,
    # Verification only: Prism treats JoinWorldOnLaunch as one-shot and clears it after a launch,
    # so it has to be re-applied before every staged test. Left empty for normal use.
    [string]$JoinWorld = ""
)
$ErrorActionPreference = 'Continue'
$ws     = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace'
$proj   = Join-Path $ws 'dx12port-loom-26.4'
$ourDll = Join-Path $ws 'dx12native\out\dx12_mc.dll'
$outJar = Join-Path $ws 'DirectXmod-1.6-mc26.4-ourDLL.jar'
$mc     = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4\.minecraft'
$mods   = Join-Path $mc 'mods'
$log    = Join-Path $mc 'logs\latest.log'

if (-not $SkipBuild) {
    $env:JAVA_HOME = (Get-ChildItem (Join-Path $ws 'remixfeas\jdk') -Directory | Select-Object -First 1).FullName
    $env:GRADLE_USER_HOME = Join-Path $ws '.gradle'
    Push-Location $proj
    & (Join-Path $proj 'gradlew.bat') build --no-daemon --console=plain *> (Join-Path $ws 'portbuild-26.4.log')
    $rc = $LASTEXITCODE
    Pop-Location
    $ok = Select-String -Path (Join-Path $ws 'portbuild-26.4.log') -Pattern 'BUILD SUCCESSFUL' -Quiet
    Write-Output ("build exit: {0}  successful: {1}" -f $rc, $ok)
    if (-not $ok) {
        Select-String -Path (Join-Path $ws 'portbuild-26.4.log') -Pattern 'error:' | Select-Object -First 15 | ForEach-Object { "  " + $_.Line.Trim() }
        exit 1
    }
}

Add-Type -AssemblyName System.IO.Compression.FileSystem
Copy-Item (Join-Path $proj 'build\libs\DirectXmod-1.6.jar') $outJar -Force
$zip = [System.IO.Compression.ZipFile]::Open($outJar, 'Update')
$e = $zip.Entries | Where-Object { $_.FullName -eq 'fabric.mod.json' }
$rd = New-Object System.IO.StreamReader($e.Open()); $json = $rd.ReadToEnd(); $rd.Close(); $e.Delete()
$obj = $json | ConvertFrom-Json
if ($obj.entrypoints.PSObject.Properties.Name -contains 'modmenu') { $obj.entrypoints.PSObject.Properties.Remove('modmenu') }
$obj.depends.minecraft = '>=26.4'
$newJson = $obj | ConvertTo-Json -Depth 12
$null = $newJson | ConvertFrom-Json
$ne = $zip.CreateEntry('fabric.mod.json'); $sw = New-Object System.IO.StreamWriter($ne.Open()); $sw.Write($newJson); $sw.Close()

# All 33 mixins were audited against the 26.4 client jar (methods, fields, descriptors,
# injection handler arity), so none are stripped here.
$mx = $zip.Entries | Where-Object { $_.FullName -eq 'gl4dx12.mixins.json' }
$rd = New-Object System.IO.StreamReader($mx.Open()); $mxJson = $rd.ReadToEnd(); $rd.Close()
$mxObj = $mxJson | ConvertFrom-Json
Write-Output ("mixins in config: {0}" -f $mxObj.client.Count)

$d = $zip.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' }; if ($d) { $d.Delete() }
$ne2 = $zip.CreateEntry('dx12_mc.dll'); $fs = $ne2.Open()
$b = [System.IO.File]::ReadAllBytes($ourDll); $fs.Write($b, 0, $b.Length); $fs.Close()
$zip.Dispose()
Write-Output "jar packaged: $((Get-Item $outJar).Length) bytes"

# Kill only a running 26.4 client: the mod jar is memory-mapped while the game runs.
# The DX12-26.3 fallback (or any other instance) must never be touched.
Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -EA SilentlyContinue |
    Where-Object { $_.CommandLine -like '*DX12-26.4*' } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -EA SilentlyContinue }
Start-Sleep -Seconds 2
Get-ChildItem $mods -Filter 'DirectXmod*' | ForEach-Object { Remove-Item $_.FullName -Force -EA SilentlyContinue }
Copy-Item $outJar $mods -Force
Copy-Item (Join-Path $ws '.tmp\fabric-api-26.4\fabric-api-0.169.2+26.4.jar') $mods -Force

$dx12mod = Join-Path $mc 'dx12mod'
New-Item -ItemType Directory -Force -Path $dx12mod | Out-Null
$sdkBin = Join-Path $ws 'tools\fsr-sdk-2.4\signedbin'
$src = @{
    'amd_fidelityfx_dx12.dll'                  = (Join-Path $sdkBin 'amd_fidelityfx_loader_dx12.dll')
    'amd_fidelityfx_upscaler_dx12.dll'         = (Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.3\.minecraft\dx12mod\amd_fidelityfx_upscaler_dx12.dll')
    'amd_fidelityfx_denoiser_dx12.dll'         = (Join-Path $sdkBin 'amd_fidelityfx_denoiser_dx12.dll')
    'amd_fidelityfx_framegeneration_dx12.dll'  = (Join-Path $ws 'remixfeas\opti\amd_fidelityfx_framegeneration_dx12.dll')
    'amd_fidelityfx_radiancecache_dx12.dll'    = (Join-Path $sdkBin 'amd_fidelityfx_radiancecache_dx12.dll')
}
foreach ($k in $src.Keys) {
    if (Test-Path $src[$k]) {
        Copy-Item $src[$k] (Join-Path $dx12mod $k) -Force
        Write-Output ("dx12mod: {0} ({1} bytes)" -f $k, (Get-Item $src[$k]).Length)
    } else {
        Write-Output "dx12mod: WARNING missing source for $k ($($src[$k]))"
    }
}
Copy-Item $ourDll (Join-Path $dx12mod 'dx12_mc.dll') -Force

if ($JoinWorld -ne "") {
    $cfgPath = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4\instance.cfg'
    $cfgText = [IO.File]::ReadAllText($cfgPath)
    # Replace the existing [General] entry IN PLACE (first occurrence); appending at the end
    # would land under [UI] and be ignored. Prism rewrites the key empty after every launch.
    if ($cfgText -match '(?m)^JoinWorldOnLaunch=.*$') {
        $cfgText = [regex]::Replace($cfgText, '(?m)^JoinWorldOnLaunch=.*$',
            "JoinWorldOnLaunch=$JoinWorld", 1)
        # drop any stray duplicates a previous append may have left behind
        $cfgText = [regex]::Replace($cfgText, '(?m)^JoinWorldOnLaunch=.*(?:\r?\n)?(?=.*JoinWorldOnLaunch)', '')
    } else {
        $cfgText = [regex]::Replace($cfgText, '(?m)^\[UI\]', "JoinWorldOnLaunch=$JoinWorld`r`n[UI]", 1)
    }
    [IO.File]::WriteAllText($cfgPath, $cfgText, (New-Object System.Text.UTF8Encoding($false)))
    Write-Output "quick-play world: $JoinWorld"
}

Start-Process -FilePath (Join-Path $env:LOCALAPPDATA 'Programs\PrismLauncher\prismlauncher.exe') -ArgumentList '--launch', 'DX12-26.4' | Out-Null

$deadline = (Get-Date).AddSeconds($TimeoutSec)
$state = 'unknown'
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 10
    if (-not (Test-Path $log)) { continue }
    $tail = Get-Content $log -Tail 200 -EA SilentlyContinue
    if ($tail -match 'COMPILE OK|configureSurface') { $state = 'DX12 RUNNING'; break }
    if ($tail -match 'InvalidInjectionException|BackendCreationException|MalformedJson|Could not execute entrypoint|NoSuchMethod|NoSuchField|MixinApplyError') { $state = 'ERROR'; break }
}
Write-Output "STATE: $state"
if (Test-Path $log) {
    Select-String -Path $log -Pattern 'InvalidInjectionException|BackendCreationException|NoSuchMethodError|NoSuchFieldError|COMPILE OK|configureSurface|Mixin' |
        Select-Object -First 10 | ForEach-Object { "  " + $_.Line.Trim() }
}
$crash = Get-ChildItem (Join-Path $mc 'crash-reports') -EA SilentlyContinue | Sort-Object LastWriteTime -Desc | Select-Object -First 1
if ($crash) { Write-Output "crash report: $($crash.Name)" }
