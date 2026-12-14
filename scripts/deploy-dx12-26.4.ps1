# Builds the Java mod from THIS repo's java-mod\ tree, packages it with the Rust
# renderer's dx12_mc.dll, installs into a Prism instance and launches it.
#
#   .\scripts\deploy-dx12-26.4.ps1                 # build + package + install + launch
#   .\scripts\deploy-dx12-26.4.ps1 -SkipBuild      # reuse the last build
#   .\scripts\deploy-dx12-26.4.ps1 -InstanceId DX12-26.4-p2
#   .\scripts\deploy-dx12-26.4.ps1 -NoLaunch       # package + install only
#   .\scripts\deploy-dx12-26.4.ps1 -JoinWorld FrozenAB2
#
# Everything machine-specific is resolved by scripts\common.ps1:
#   JDK           -JdkHome       / DX12_JDK_HOME / JAVA_HOME / auto-detect
#   Gradle cache  -GradleUserHome/ GRADLE_USER_HOME / <repo>\.gradle
#   Prism         -PrismInstances/ PRISM_INSTANCES / %APPDATA%\PrismLauncher\instances
#   Instance      -InstanceId    / DX12_INSTANCE / DX12-26.4
#   FSR DLLs      -FsrDllDir     / DX12_FSR_DLL_DIR / FSR SDK + legacy locations
#   fabric-api    -FabricApiJar  / DX12_FABRIC_API_JAR / instance mods / legacy .tmp
# Nothing under the user's saves is touched. The client is killed before launch and
# Prism is restarted, so the environment (e.g. DX12_DEBUG_LAYER) reaches the JVM.
param(
    [switch]$SkipBuild,
    [int]$TimeoutSec = 300,
    # Verification only: Prism treats JoinWorldOnLaunch as one-shot and clears it after a launch,
    # so it has to be re-applied before every staged test. Left empty for normal use.
    [string]$JoinWorld = "",
    [string]$RepoRoot = '',
    [string]$InstanceId = '',
    [string]$PrismInstances = '',
    [string]$JdkHome = '',
    # JVM that runs Gradle (Java compilation still uses the toolchain JDK). Lets a
    # host whose full JDK is unsuitable for Gradle (e.g. a patched java.base)
    # run the daemon on a standard runtime without changing the toolchain.
    [string]$GradleJdkHome = '',
    [string]$GradleUserHome = '',
    [string]$FsrDllDir = '',
    [string]$FabricApiJar = '',
    [string]$DllPath = '',
    [string]$PrismExe = '',
    # Factory lane: never kill an unowned javaw/PrismLauncher. Only processes
    # recorded in ClientStateFile by scripts\factory-client.ps1 are stopped, and
    # the launcher runs behind the same PID-verifying path.
    [switch]$PidScoped,
    [string]$ClientStateFile = '',
    [switch]$NoLaunch
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo     = Get-Dx12RepoRoot $RepoRoot
$proj     = Join-Path $repo 'java-mod'
$libs     = Join-Path $proj 'build\libs'
$outDir     = Join-Path $repo 'renderer\out'
$buildOut   = Join-Path $repo 'renderer\target\release\redstone_native.dll'
if (-not $DllPath) {
    $built = Join-Path $outDir 'dx12_mc.dll'
    if (Test-Path -LiteralPath $built) { $DllPath = $built }
    elseif (Test-Path -LiteralPath $buildOut) { $DllPath = $buildOut }
}
if (-not $DllPath -or -not (Test-Path -LiteralPath $DllPath)) {
    throw "no dx12_mc.dll: run scripts\build-renderer.ps1 first, or pass -DllPath"
}
$ourDll = (Resolve-Path -LiteralPath $DllPath).Path

# AMD's FidelityFX licence travels with the signed runtime DLLs. The frozen C++
# tree used to vendor it under native\third_party\fsr4\; W7 deleted that tree and
# the licence now lives in renderer\LICENSES\. Security audit 2026-12-14 F2:
# never read the deleted path. (The integration release branch also stages this
# text into the bundle / release dist; this branch ships it in the jar and beside
# the installed DLL so the payload is never licence-less.)
$sdkLicencePath = Join-Path $repo 'renderer\LICENSES\AMD-FIDELITYFX-SDK.md'
if (-not (Test-Path -LiteralPath $sdkLicencePath)) {
    throw "missing AMD licence text: $sdkLicencePath (restore renderer/LICENSES/AMD-FIDELITYFX-SDK.md)"
}

$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances $PrismInstances
$instDir  = Join-Path $instRoot $instance
$mc       = Join-Path $instDir '.minecraft'
$mods     = Join-Path $mc 'mods'
$log      = Join-Path $mc 'logs\latest.log'
if (-not (Test-Path -LiteralPath $mc)) { throw "Prism instance '$instance' has no .minecraft: $mc" }

Write-Dx12Step ("instance : " + $instance)
Write-Dx12Step ("dll      : " + $ourDll + "  sha256=" + (Get-Dx12ShortHash $ourDll))

# ---------------------------------------------------------------------------
# Build the Java mod
# ---------------------------------------------------------------------------
if (-not $SkipBuild) {
    $gradleJdk = if ($GradleJdkHome) { $GradleJdkHome }
        elseif ($env:DX12_GRADLE_JDK_HOME) { $env:DX12_GRADLE_JDK_HOME }
        else { '' }
    $jdk = Resolve-Dx12Jdk $gradleJdk $repo
    if (-not $GradleUserHome) {
        $GradleUserHome = if ($env:GRADLE_USER_HOME) { $env:GRADLE_USER_HOME } else { Join-Path $repo '.gradle' }
    }
    New-Item -ItemType Directory -Force -Path $GradleUserHome | Out-Null
    $env:JAVA_HOME = $jdk
    $env:GRADLE_USER_HOME = $GradleUserHome
    $buildLog = Join-Path $proj 'build\portbuild-26.4.log'
    New-Item -ItemType Directory -Force -Path (Split-Path $buildLog -Parent) | Out-Null
    Write-Dx12Step ("gradle jdk: " + $jdk)
    Write-Dx12Step ("gradle   : " + $GradleUserHome)
    Write-Dx12Step "building java-mod ..."
    Push-Location -LiteralPath $proj
    try {
        & (Join-Path $proj 'gradlew.bat') build --no-daemon --console=plain *> $buildLog
    } finally {
        Pop-Location
    }
    $ok = Select-String -Path $buildLog -Pattern 'BUILD SUCCESSFUL' -Quiet
    Write-Output ("build successful: {0}" -f $ok)
    if (-not $ok) {
        Select-String -Path $buildLog -Pattern 'error:' | Select-Object -First 15 | ForEach-Object { "  " + $_.Line.Trim() }
        exit 1
    }
}

$baseJar = Get-ChildItem -LiteralPath $libs -Filter 'redstonerender-*.jar' -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -notlike '*-ourDLL*' } |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $baseJar) { throw "no redstonerender-*.jar under $libs (run without -SkipBuild)" }
$outJar = Join-Path $libs ($baseJar.BaseName + '-ourDLL.jar')
Write-Dx12Step ("jar      : " + $baseJar.Name + " -> " + (Split-Path $outJar -Leaf))

# ---------------------------------------------------------------------------
# Package: update fabric.mod.json, replace dx12_mc.dll
# ---------------------------------------------------------------------------
Add-Type -AssemblyName System.IO.Compression.FileSystem
Copy-Item -LiteralPath $baseJar.FullName -Destination $outJar -Force
$zip = [System.IO.Compression.ZipFile]::Open($outJar, 'Update')
try {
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
    $mx = $zip.Entries | Where-Object { $_.FullName -eq 'redstonerender.mixins.json' }
    if ($mx) {
        $rd = New-Object System.IO.StreamReader($mx.Open()); $mxJson = $rd.ReadToEnd(); $rd.Close()
        $mxObj = $mxJson | ConvertFrom-Json
        Write-Output ("mixins in config: {0}" -f $mxObj.client.Count)
    }

    $d = $zip.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' }; if ($d) { $d.Delete() }
    $ne2 = $zip.CreateEntry('dx12_mc.dll'); $fs = $ne2.Open()
    $b = [System.IO.File]::ReadAllBytes($ourDll); $fs.Write($b, 0, $b.Length); $fs.Close()

    # AMD licence in the jar, matching the release-bundle path's META-INF entry.
    $old = $zip.Entries | Where-Object { $_.FullName -eq 'META-INF/LICENSE-FidelityFX-SDK.md' }
    if ($old) { $old.Delete() }
    $le = $zip.CreateEntry('META-INF/LICENSE-FidelityFX-SDK.md'); $ls = $le.Open()
    $lb = [System.IO.File]::ReadAllBytes($sdkLicencePath); $ls.Write($lb, 0, $lb.Length); $ls.Close()
} finally {
    $zip.Dispose()
}
Write-Output ("jar packaged: {0} bytes  sha256={1}" -f (Get-Item -LiteralPath $outJar).Length, (Get-Dx12ShortHash $outJar))

# ---------------------------------------------------------------------------
# Install into the instance
# ---------------------------------------------------------------------------
# Clear the previous client before launch. Prism
# hands --launch to an already-running process, which was started without this
# session's environment (DX12_DEBUG_LAYER never reaches the JVM otherwise).
# -PidScoped: the factory lane. Any unowned javaw/PrismLauncher (user playing,
# another instance, an unrelated launcher) is a refusal, never a kill. Only the
# exact PIDs recorded by scripts\factory-client.ps1 are stopped, after their
# identity is re-verified. The user client is sacred.
# ---------------------------------------------------------------------------
$clientScript = Join-Path $PSScriptRoot 'factory-client.ps1'
$clientArgs = @('-InstanceId', $instance, '-PrismInstances', $instRoot, '-RepoRoot', $repo)
if ($ClientStateFile) { $clientArgs += @('-StateFile', $ClientStateFile) }
if ($PidScoped) {
    if (-not (Test-Path -LiteralPath $clientScript)) { throw "PID-scoped launch requested but $clientScript is missing" }
    $preOut = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $clientScript -Action preflight @clientArgs 2>&1
    $preRc = $LASTEXITCODE
    $preText = (@($preOut) -join "`n")
    Write-Dx12Step ("pid-scoped preflight: exit " + $preRc)
    if ($preRc -eq 2) {
        Write-Output ("REFUSED: " + $preText)
        exit 2
    }
    if ($preRc -ne 0) { throw ("factory-client preflight failed (exit " + $preRc + "): " + $preText) }
    $stopOut = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $clientScript -Action stop @clientArgs 2>&1
    $stopRc = $LASTEXITCODE
    if ($stopRc -ne 0) {
        throw ("factory-client stop failed (exit " + $stopRc + "): " + (@($stopOut) -join "`n"))
    }
    Start-Sleep -Seconds 1
} else {
    Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine -like ("*" + $instance + "*") } |
        ForEach-Object {
            Write-Dx12Step ("stopping javaw pid " + $_.ProcessId)
            Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
    $prism = Get-Process prismlauncher -ErrorAction SilentlyContinue
    if ($prism) {
        Write-Dx12Step ("stopping prismlauncher pid(s) " + (($prism | ForEach-Object { $_.Id }) -join ','))
        $prism | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Seconds 2
}

# Drop the previous build and any pre-rebrand jar: two jars would register the same
# entrypoints under different mod ids, so the old identity must not survive an update.
Get-ChildItem -LiteralPath $mods -Filter '*.jar' -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like 'redstonerender*' -or $_.Name -like 'DirectXmod*' } |
    ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
Copy-Item -LiteralPath $outJar -Destination $mods -Force

$fabricApi = Resolve-Dx12FabricApi $FabricApiJar $repo $mc
if ($fabricApi) {
    # Resolve-Dx12FabricApi returns the instance's own copy when one is installed;
    # copying a file onto itself throws, and the jar is already in place.
    if (-not [string]::Equals((Split-Path -Parent $fabricApi), $mods, [StringComparison]::OrdinalIgnoreCase)) {
        Copy-Item -LiteralPath $fabricApi -Destination $mods -Force
    }
    Write-Dx12Step ("fabric-api: " + $fabricApi)
} else {
    Write-Dx12Step "fabric-api: no source found; relying on the copy already in the instance"
}

$dx12mod = Join-Path $mc 'dx12mod'
New-Item -ItemType Directory -Force -Path $dx12mod | Out-Null
$fsrMap = @(
    @{ Target = 'amd_fidelityfx_dx12.dll';                 Sdk = 'amd_fidelityfx_loader_dx12.dll' },
    @{ Target = 'amd_fidelityfx_upscaler_dx12.dll';         Sdk = 'amd_fidelityfx_upscaler_dx12.dll' },
    @{ Target = 'amd_fidelityfx_denoiser_dx12.dll';         Sdk = 'amd_fidelityfx_denoiser_dx12.dll' },
    @{ Target = 'amd_fidelityfx_framegeneration_dx12.dll';  Sdk = 'amd_fidelityfx_framegeneration_dx12.dll' },
    @{ Target = 'amd_fidelityfx_radiancecache_dx12.dll';    Sdk = 'amd_fidelityfx_radiancecache_dx12.dll' }
)
foreach ($m in $fsrMap) {
    $src = Find-Dx12FsrDll $m.Target $m.Sdk $repo $FsrDllDir
    $dest = Join-Path $dx12mod $m.Target
    if ($src) {
        if ([string]::Equals((Split-Path -Parent $src), $dx12mod, [StringComparison]::OrdinalIgnoreCase)) {
            # The factory instance is already the FSR source directory; copying a
            # file onto itself throws. It is already in place.
            Write-Dx12Step ("dx12mod: keeping installed " + $m.Target)
        } else {
            Copy-Item -LiteralPath $src -Destination $dest -Force
            Write-Output ("dx12mod: {0} ({1} bytes)" -f $m.Target, (Get-Item -LiteralPath $src).Length)
        }
    } elseif (Test-Path -LiteralPath $dest) {
        Write-Dx12Step ("dx12mod: keeping existing " + $m.Target + " (no source found)")
    } else {
        Write-Dx12Step ("dx12mod: WARNING missing " + $m.Target + " (pass -FsrDllDir / DX12_FSR_DLL_DIR)")
    }
}
Copy-Item -LiteralPath $ourDll -Destination (Join-Path $dx12mod 'dx12_mc.dll') -Force
Copy-Item -LiteralPath $sdkLicencePath -Destination (Join-Path $dx12mod 'LICENSE-FidelityFX-SDK.md') -Force
Write-Dx12Step ("dx12mod: LICENSE-FidelityFX-SDK.md (AMD, from renderer\LICENSES)")

# ---------------------------------------------------------------------------
# Optional quick-play world
# ---------------------------------------------------------------------------
if ($JoinWorld -ne "") {
    $cfgPath = Join-Path $instDir 'instance.cfg'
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

if ($NoLaunch) {
    Write-Dx12Step "packaged and installed; -NoLaunch given"
    exit 0
}

# Native diagnostics (dll-diag.log, PGM/BIN dumps, the validation sink) resolve their
# workspace from this env var; default it to the repo so evidence lands beside the code.
# The variable is inherited by prismlauncher -> javaw -> dx12_mc.dll.
if (-not $env:DX12_WORKSPACE) { $env:DX12_WORKSPACE = $repo }
Write-Dx12Step ("diag workspace: " + $env:DX12_WORKSPACE)

if ($PidScoped) {
    # Factory lane: the verified state file is the only thing allowed to stop a
    # client, and the launcher is outside this script's kill surface.
    $launchArgs = $clientArgs + @('-Action', 'launch', '-TimeoutSec', "$TimeoutSec")
    $launchOut = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $clientScript @launchArgs 2>&1
    $launchRc = $LASTEXITCODE
    $launchOut | ForEach-Object { Write-Output ([string]$_) }
    if ($launchRc -eq 0) { Write-Output "STATE: DX12 RUNNING"; exit 0 }
    if ($launchRc -eq 2) { Write-Output "STATE: REFUSED"; exit 2 }
    $crash = Get-ChildItem (Join-Path $mc 'crash-reports') -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($crash) { Write-Output "crash report: $($crash.Name)" }
    Write-Output "STATE: ERROR"
    exit 1
}

$prismExe = Resolve-Dx12PrismExe $PrismExe
Write-Dx12Step ("launching: " + $prismExe + " --launch " + $instance)
Start-Process -FilePath $prismExe -ArgumentList '--launch', $instance | Out-Null

$deadline = (Get-Date).AddSeconds($TimeoutSec)
$state = 'unknown'
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 10
    if (-not (Test-Path -LiteralPath $log)) { continue }
    $tail = Get-Content -LiteralPath $log -Tail 200 -ErrorAction SilentlyContinue
    if ($tail -match 'COMPILE OK|configureSurface') { $state = 'DX12 RUNNING'; break }
    if ($tail -match 'InvalidInjectionException|BackendCreationException|MalformedJson|Could not execute entrypoint|NoSuchMethod|NoSuchField|MixinApplyError') { $state = 'ERROR'; break }
}
Write-Output "STATE: $state"
if (Test-Path -LiteralPath $log) {
    Select-String -Path $log -Pattern 'InvalidInjectionException|BackendCreationException|NoSuchMethodError|NoSuchFieldError|COMPILE OK|configureSurface|Mixin' |
        Select-Object -First 10 | ForEach-Object { "  " + $_.Line.Trim() }
}
$crash = Get-ChildItem (Join-Path $mc 'crash-reports') -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($crash) { Write-Output "crash report: $($crash.Name)" }
if ($state -ne 'DX12 RUNNING') { exit 1 }
