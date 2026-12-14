# Builds the Java mod from THIS repo's java-mod\ tree, packages it with the native
# dx12_mc.dll, installs into a Prism instance and launches it.
#
#   .\scripts\deploy-dx12-26.4.ps1                 # build + package + install + launch
#   .\scripts\deploy-dx12-26.4.ps1 -SkipBuild      # reuse the last build
#   .\scripts\deploy-dx12-26.4.ps1 -InstanceId DX12-26.4-p2
#   .\scripts\deploy-dx12-26.4.ps1 -NoLaunch       # package + install only
#   .\scripts\deploy-dx12-26.4.ps1 -JoinWorld FrozenAB2
#   .\scripts\deploy-dx12-26.4.ps1 -StageBundle    # verify + stage the pinned AMD DLL payload
#   .\scripts\deploy-dx12-26.4.ps1 -ReleaseDistDir .\dist\redstonerender-1.6  # release tree
#   .\scripts\deploy-dx12-26.4.ps1 -DllSource oracle   # package the frozen C++ oracle DLL
#
# Everything machine-specific is resolved by scripts\common.ps1:
#   JDK           -JdkHome       / DX12_JDK_HOME / JAVA_HOME / auto-detect
#   Gradle cache  -GradleUserHome/ GRADLE_USER_HOME / <repo>\.gradle
#   Prism         -PrismInstances/ PRISM_INSTANCES / %APPDATA%\PrismLauncher\instances
#   Instance      -InstanceId    / DX12_INSTANCE / DX12-26.4
#   FSR DLLs      -FsrDllDir     / DX12_FSR_DLL_DIR / FSR SDK + legacy locations
#   fabric-api    -FabricApiJar  / DX12_FABRIC_API_JAR / instance mods / legacy .tmp
#   AMD bundle    -BundleDir     / DX12_FSR_BUNDLE_DIR / vendor\fidelityfx-sdk-2.4.0\signedbin
# Nothing under the user's saves is touched. The client is killed before launch and
# Prism is restarted, so the environment (e.g. DX12_DEBUG_LAYER) reaches the JVM.
#
# The five AMD-signed FidelityFX DX12 DLLs are bundled with releases but never
# committed to git. docs\DLL-BUNDLE-NOTICES.md records the pinned versions,
# sizes, SHA-256 and the canonical AMD notice text; this script reads that file
# so the shipped notice/checksums cannot drift from what the repository records.
# The factory lane is unchanged: with DX12_FSR_DLL_DIR pointing at the instance's
# own dx12mod\, the installed files are kept (and hash-checked), not re-copied.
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
    # Which built dx12_mc.dll to package when -DllPath is not given.
    #   auto   = newest of renderer\out (Rust product), native\out and
    #            native\build-native\bin (frozen C++ oracle). That keeps
    #            "build-native then deploy" on the oracle and "build-renderer
    #            then deploy" on the product without hard-coding a lane.
    #   rust   = require renderer\out\dx12_mc.dll (the product).
    #   oracle = require the frozen C++ build.
    [ValidateSet('auto', 'rust', 'oracle')]
    [string]$DllSource = 'auto',
    [string]$BundleDir = '',
    [switch]$StageBundle,
    [switch]$StrictFfxVerify,
    [switch]$SkipFfxVerify,
    [string]$ReleaseDistDir = '',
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
$nativeOut = Join-Path $repo 'native\out\dx12_mc.dll'
$buildOut  = Join-Path $repo 'native\build-native\bin\dx12_mc.dll'
$rustOut   = Join-Path $repo 'renderer\out\dx12_mc.dll'
if (-not $DllPath) {
    # Newest build wins, so the DLL that was just produced is the one packaged:
    # building native/ (the frozen oracle) then deploying keeps the oracle;
    # building renderer/ (the product) then deploying packages the product.
    # Before this, the script always preferred the C++ oracle when it existed.
    $candidates = @(
        @{ Kind = 'rust';   Path = $rustOut },
        @{ Kind = 'oracle'; Path = $nativeOut },
        @{ Kind = 'oracle'; Path = $buildOut }
    ) | Where-Object { Test-Path -LiteralPath $_.Path }
    $candidates = @($candidates)
    if ($DllSource -eq 'rust') { $candidates = @($candidates | Where-Object { $_.Kind -eq 'rust' }) }
    if ($DllSource -eq 'oracle') { $candidates = @($candidates | Where-Object { $_.Kind -eq 'oracle' }) }
    if ($candidates.Count -eq 0) {
        throw ("no dx12_mc.dll for -DllSource " + $DllSource +
            ": build the product with scripts\build-renderer.ps1 (renderer\out) or the frozen C++ oracle with " +
            "scripts\build-native-26.4.ps1 (native\out), or pass -DllPath")
    }
    $pick = $candidates |
        Sort-Object -Property @{ Expression = { (Get-Item -LiteralPath $_.Path).LastWriteTimeUtc }; Descending = $true },
                              @{ Expression = { if ($_.Kind -eq 'rust') { 0 } else { 1 } } } |
        Select-Object -First 1
    $DllPath = $pick.Path
    $DllSourceResolved = $pick.Kind
} else {
    $DllSourceResolved = 'explicit'
}
if (-not (Test-Path -LiteralPath $DllPath)) {
    throw "no dx12_mc.dll at ${DllPath}: run scripts\build-renderer.ps1 (product) or scripts\build-native-26.4.ps1 (oracle), or pass -DllPath"
}
$ourDll = (Resolve-Path -LiteralPath $DllPath).Path
$ourDllFile = Get-Item -LiteralPath $ourDll
$ourDllSha = (Get-FileHash -LiteralPath $ourDll -Algorithm SHA256).Hash.ToLowerInvariant()
$encNoBom = New-Object System.Text.UTF8Encoding($false)

$instance = Resolve-Dx12Instance $InstanceId
$instRoot = Resolve-Dx12PrismInstances $PrismInstances
$instDir  = Join-Path $instRoot $instance
$mc       = Join-Path $instDir '.minecraft'
$mods     = Join-Path $mc 'mods'
$dx12mod  = Join-Path $mc 'dx12mod'
$log      = Join-Path $mc 'logs\latest.log'
if (-not (Test-Path -LiteralPath $mc)) { throw "Prism instance '$instance' has no .minecraft: $mc" }

Write-Dx12Step ("instance : " + $instance)
Write-Dx12Step ("dll      : " + $ourDll + "  [" + $DllSourceResolved + "]  " + $ourDllFile.Length + " bytes  sha256=" + $ourDllSha.Substring(0, 16))
if ($DllSourceResolved -eq 'oracle') {
    Write-Dx12Step "dll note : frozen C++ oracle DLL, not the Rust product; pass -DllSource rust or -DllPath renderer\out\dx12_mc.dll to ship the product"
}

# ---------------------------------------------------------------------------
# AMD FidelityFX signed-DLL bundle (owner decision D8)
# ---------------------------------------------------------------------------
# The five AMD-signed DX12 DLLs ship with a release but never in git.
# docs\DLL-BUNDLE-NOTICES.md holds the pinned manifest and the canonical AMD
# notice; it is parsed here so the shipped notice and checksums cannot drift
# from the repository record.
function Get-Dx12FfxManifest([string]$RepoRoot) {
    $doc = Join-Path $RepoRoot 'docs\DLL-BUNDLE-NOTICES.md'
    if (-not (Test-Path -LiteralPath $doc)) {
        throw "missing $doc (the pinned AMD DLL manifest and notice text live there)"
    }
    $text = [IO.File]::ReadAllText($doc)
    $m = [regex]::Match($text, '(?s)<!--\s*FIDELITYFX-PINNED-MANIFEST-BEGIN\s*-->(.*?)<!--\s*FIDELITYFX-PINNED-MANIFEST-END\s*-->')
    if (-not $m.Success) { throw "no FIDELITYFX-PINNED-MANIFEST block in $doc" }
    $obj = $m.Groups[1].Value | ConvertFrom-Json
    if (-not $obj.files -or @($obj.files).Count -ne 5) {
        throw "the pinned manifest in $doc must list exactly five files"
    }
    return $obj
}

function Get-Dx12FfxNoticeText([string]$RepoRoot) {
    $doc = Join-Path $RepoRoot 'docs\DLL-BUNDLE-NOTICES.md'
    if (-not (Test-Path -LiteralPath $doc)) {
        throw "missing $doc (the AMD notice text lives there)"
    }
    $text = [IO.File]::ReadAllText($doc)
    $m = [regex]::Match($text, '(?s)<!--\s*AMD-FIDELITYFX-NOTICE-BEGIN\s*-->\r?\n?(.*?)<!--\s*AMD-FIDELITYFX-NOTICE-END\s*-->')
    if (-not $m.Success) { throw "no AMD-FIDELITYFX-NOTICE block in $doc" }
    return ($m.Groups[1].Value.TrimEnd("`r", "`n") + "`r`n")
}

function Find-Dx12FfxFile([string]$Dir, $Entry) {
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir)) { return $null }
    foreach ($n in @($Entry.sdkName, $Entry.target)) {
        if (-not $n) { continue }
        $p = Join-Path $Dir $n
        if (Test-Path -LiteralPath $p) { return (Resolve-Path -LiteralPath $p).Path }
    }
    return $null
}

function Get-Dx12FfxFacts([string]$Path, $Entry, [string]$Source) {
    $fi = Get-Item -LiteralPath $Path
    $sha = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToUpperInvariant()
    $sigStatus = 'unavailable'; $signer = ''
    try {
        $sig = Get-AuthenticodeSignature -LiteralPath $Path
        $sigStatus = [string]$sig.Status
        if ($sig.SignerCertificate) { $signer = [string]$sig.SignerCertificate.Subject }
    } catch { }
    $expectedSha = ([string]$Entry.sha256).ToUpperInvariant()
    [pscustomobject]@{
        target       = [string]$Entry.target
        sdkName      = [string]$Entry.sdkName
        role         = [string]$Entry.role
        version      = [string]$fi.VersionInfo.FileVersion
        bytes        = [int64]$fi.Length
        sha256       = $sha
        expectedSize = [int64]$Entry.bytes
        expectedSha  = $expectedSha
        sizeMatch    = ($fi.Length -eq [int64]$Entry.bytes)
        hashMatch    = ($sha -eq $expectedSha)
        signature    = $sigStatus
        signer       = $signer
        source       = $Source
        path         = $Path
    }
}

function Write-Dx12FfxRecord($Record) {
    $ok = if ($Record.hashMatch -and $Record.sizeMatch) { 'pinned ' } else { 'OTHER  ' }
    Write-Output ("ffx  {0}  {1,-42} {2,12} B  v{3,-12} {4}" -f $ok,
        $Record.target, $Record.bytes, $Record.version, $Record.sha256.Substring(0, 16).ToLowerInvariant())
}

$ffxManifest = Get-Dx12FfxManifest $repo
$ffxNotice = Get-Dx12FfxNoticeText $repo
$sdkLicencePath = Join-Path $repo 'native\third_party\fsr4\LICENSE-FidelityFX-SDK.md'
if (-not (Test-Path -LiteralPath $sdkLicencePath)) { throw "missing AMD licence text: $sdkLicencePath" }
$ffxLicenceText = [IO.File]::ReadAllText($sdkLicencePath)

if ($BundleDir) { $bundleDir = [IO.Path]::GetFullPath($BundleDir) }
elseif ($env:DX12_FSR_BUNDLE_DIR) { $bundleDir = [IO.Path]::GetFullPath($env:DX12_FSR_BUNDLE_DIR) }
else { $bundleDir = Join-Path $repo 'vendor\fidelityfx-sdk-2.4.0\signedbin' }
$bundlePresent = Test-Path -LiteralPath $bundleDir
$bundleState = if ($bundlePresent) { 'present' } else { 'not staged' }
Write-Dx12Step ("ffx bundle: " + $bundleDir + "  (" + $bundleState + ")")

if ($StageBundle) {
    New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null
    $stagedBytes = [int64]0
    foreach ($entry in $ffxManifest.files) {
        $src = Find-Dx12FsrDll $entry.target $entry.sdkName $repo $FsrDllDir
        if (-not $src) {
            $installed = Join-Path $dx12mod $entry.target
            if (Test-Path -LiteralPath $installed) { $src = (Resolve-Path -LiteralPath $installed).Path }
        }
        if (-not $src) {
            throw ("cannot stage the AMD bundle: " + $entry.target +
                " not found. Pass -FsrDllDir <official SDK 2.4.0 signedbin> or set DX12_FSR_DLL_DIR.")
        }
        $facts = Get-Dx12FfxFacts $src $entry 'stage-source'
        if (-not ($facts.sizeMatch -and $facts.hashMatch)) {
            throw ("refusing to stage " + $entry.target + ": " + $src + " is " + $facts.bytes + " B / " + $facts.sha256 +
                " but the pinned SDK 2.4.0 file is " + $entry.bytes + " B / " + $entry.sha256 +
                ". Obtain the official SDK 2.4.0 copy; do not re-pin the manifest to a local file.")
        }
        Copy-Item -LiteralPath $src -Destination (Join-Path $bundleDir ([string]$entry.sdkName)) -Force
        $stagedBytes += $facts.bytes
    }
    # Make the bundle self-describing: notice, full AMD licence, manifest, sums.
    [IO.File]::WriteAllText((Join-Path $bundleDir 'AMD-FIDELITYFX-NOTICE.txt'), $ffxNotice, $encNoBom)
    Copy-Item -LiteralPath $sdkLicencePath -Destination (Join-Path $bundleDir 'LICENSE-FidelityFX-SDK.md') -Force
    $bundleManifest = ([ordered]@{
            schema         = [string]$ffxManifest.schema
            sdk            = [string]$ffxManifest.sdk
            sdkVersion     = [string]$ffxManifest.sdkVersion
            signer         = [string]$ffxManifest.signer
            payloadKind    = 'bundled-signed-amd-dlls'
            generatedAtUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
            totalBytes     = $stagedBytes
            files          = @($ffxManifest.files | ForEach-Object {
                    [ordered]@{ target = $_.target; sdkName = $_.sdkName; version = $_.version; bytes = [int64]$_.bytes; sha256 = $_.sha256; role = $_.role }
                })
        } | ConvertTo-Json -Depth 8)
    [IO.File]::WriteAllText((Join-Path $bundleDir 'FIDELITYFX-MANIFEST.json'), ($bundleManifest + "`r`n"), $encNoBom)
    $bundleSums = foreach ($entry in $ffxManifest.files) {
        (([string]$entry.sha256).ToLowerInvariant() + "  " + [string]$entry.sdkName)
    }
    [IO.File]::WriteAllText((Join-Path $bundleDir 'SHA256SUMS.txt'), (($bundleSums -join "`n") + "`n"), $encNoBom)
    $bundlePresent = $true
    Write-Output ("ffx bundle staged: {0} files, {1} bytes -> {2}" -f @($ffxManifest.files).Count, $stagedBytes, $bundleDir)
}

$ffxPayload = @()
$ffxMissing = @()
foreach ($entry in $ffxManifest.files) {
    $dest = Join-Path $dx12mod $entry.target
    $src = $null; $kind = ''
    if ($bundlePresent) {
        $src = Find-Dx12FfxFile $bundleDir $entry
        if ($src) { $kind = 'bundle' }
    }
    if (-not $src) {
        $found = Find-Dx12FsrDll $entry.target $entry.sdkName $repo $FsrDllDir
        if ($found) { $src = $found; $kind = 'search' }
    }
    if ($src) {
        $facts = Get-Dx12FfxFacts $src $entry $kind
        if (-not ($facts.sizeMatch -and $facts.hashMatch)) {
            if (-not $SkipFfxVerify -and ($kind -eq 'bundle' -or $StrictFfxVerify)) {
                throw ("AMD FidelityFX DLL " + $entry.target + " does not match the pinned SDK 2.4.0 manifest: expected " +
                    $entry.bytes + " B / " + $entry.sha256 + ", got " + $facts.bytes + " B / " + $facts.sha256 +
                    " (" + $src + ", source=" + $kind + "). Re-stage with -StageBundle from an official SDK 2.4.0 copy, " +
                    "or pass -SkipFfxVerify deliberately (never for a release).")
            }
            Write-Dx12Step ("WARNING " + $entry.target + " is not the pinned SDK 2.4.0 file (source=" + $kind +
                "); it will be installed unverified. Use -StrictFfxVerify to fail closed.")
        }
        $ffxPayload += $facts
    } elseif (Test-Path -LiteralPath $dest) {
        $facts = Get-Dx12FfxFacts $dest $entry 'installed'
        if (-not ($facts.sizeMatch -and $facts.hashMatch)) {
            if (-not $SkipFfxVerify -and $StrictFfxVerify) {
                throw ("the installed " + $entry.target + " does not match the pinned SDK 2.4.0 manifest: " + $dest)
            }
            Write-Dx12Step ("WARNING installed " + $entry.target + " is not the pinned SDK 2.4.0 file: " + $dest)
        }
        $ffxPayload += $facts
    } else {
        $ffxMissing += $entry.target
    }
}
$ffxVerifiedCount = @($ffxPayload | Where-Object { $_.sizeMatch -and $_.hashMatch }).Count
$ffxPayloadBytes = [int64]0
foreach ($p in $ffxPayload) { $ffxPayloadBytes += $p.bytes }
foreach ($p in $ffxPayload) { Write-Dx12FfxRecord $p }
foreach ($m in $ffxMissing) {
    Write-Dx12Step ("WARNING missing AMD FidelityFX DLL " + $m + " (pass -FsrDllDir / DX12_FSR_DLL_DIR, or stage the bundle)")
}
Write-Output ("ffx payload: {0}/5 resolved, {1} bytes, {2} match the pinned manifest" -f @($ffxPayload).Count, $ffxPayloadBytes, $ffxVerifiedCount)

if ($ReleaseDistDir) {
    if (@($ffxPayload).Count -ne 5 -or $ffxVerifiedCount -ne 5) {
        throw ("release packaging needs the five verified AMD DLLs: resolved " + @($ffxPayload).Count + "/5, verified " +
            $ffxVerifiedCount + "/5. Stage them with -StageBundle -FsrDllDir <SDK 2.4.0 signedbin> and re-run.")
    }
    $unbundled = @($ffxPayload | Where-Object { $_.source -ne 'bundle' })
    if ($unbundled.Count -gt 0 -and -not $SkipFfxVerify) {
        throw ("release packaging must use the pinned bundle, not search-path/installed copies: " +
            (($unbundled | ForEach-Object { $_.target + " (" + $_.source + ")" }) -join ', ') +
            ". Stage it with -StageBundle or pass -BundleDir.")
    }
}

$ffxSumsText = ((@($ffxPayload | ForEach-Object { $_.sha256.ToLowerInvariant() + "  " + $_.target }) +
        @($ourDllSha + "  dx12_mc.dll")) -join "`n") + "`n"
$ffxInstallManifestJson = ([ordered]@{
        schema         = [string]$ffxManifest.schema
        sdk            = [string]$ffxManifest.sdk
        sdkVersion     = [string]$ffxManifest.sdkVersion
        generatedAtUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        product        = 'Redstone Render'
        dx12McDll      = [ordered]@{ file = 'dx12_mc.dll'; bytes = [int64]$ourDllFile.Length; sha256 = $ourDllSha; source = $DllSourceResolved }
        files          = @($ffxPayload | ForEach-Object {
                [ordered]@{ target = $_.target; sdkName = $_.sdkName; version = $_.version; bytes = $_.bytes; sha256 = $_.sha256; signature = $_.signature; signer = $_.signer; source = $_.source }
            })
    } | ConvertTo-Json -Depth 8)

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

    # Replace every embedded dx12_mc.dll (the Gradle resource is stale) with the
    # selected build, so the shipped jar/DLL pair is one artifact.
    foreach ($old in @($zip.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' })) { $old.Delete() }
    $ne2 = $zip.CreateEntry('dx12_mc.dll'); $fs = $ne2.Open()
    $b = [System.IO.File]::ReadAllBytes($ourDll); $fs.Write($b, 0, $b.Length); $fs.Close()

    # AMD notice/licence/manifest travel inside the jar; the AMD binaries never do.
    $metaText = [ordered]@{
        'META-INF/AMD-FIDELITYFX-NOTICE.txt' = $ffxNotice
        'META-INF/LICENSE-FidelityFX-SDK.md' = $ffxLicenceText
        'META-INF/FIDELITYFX-MANIFEST.json'  = ($ffxInstallManifestJson + "`r`n")
        'META-INF/FIDELITYFX-SHA256SUMS.txt' = $ffxSumsText
    }
    foreach ($metaName in $metaText.Keys) {
        foreach ($old in @($zip.Entries | Where-Object { $_.FullName -eq $metaName })) { $old.Delete() }
        $metaEntry = $zip.CreateEntry($metaName)
        $metaStream = $metaEntry.Open()
        $metaBytes = $encNoBom.GetBytes([string]$metaText[$metaName])
        $metaStream.Write($metaBytes, 0, $metaBytes.Length)
        $metaStream.Close()
    }

    # The repository LICENSE/NOTICE are authoritative for this build (they changed
    # for the AMD bundle); refresh the Gradle-copied META-INF copies so a
    # repackaged jar cannot ship an older notice than the source tree.
    foreach ($doc in @(
            @{ Entry = 'META-INF/LICENSE'; Path = (Join-Path $repo 'LICENSE') },
            @{ Entry = 'META-INF/NOTICE'; Path = (Join-Path $repo 'NOTICE') })) {
        foreach ($old in @($zip.Entries | Where-Object { $_.FullName -eq $doc.Entry })) { $old.Delete() }
        $docEntry = $zip.CreateEntry($doc.Entry)
        $docStream = $docEntry.Open()
        $docBytes = [System.IO.File]::ReadAllBytes($doc.Path)
        $docStream.Write($docBytes, 0, $docBytes.Length)
        $docStream.Close()
    }
} finally {
    $zip.Dispose()
}
Write-Output ("jar packaged: {0} bytes  sha256={1}" -f (Get-Item -LiteralPath $outJar).Length, (Get-FileHash -LiteralPath $outJar -Algorithm SHA256).Hash.Substring(0, 16).ToLowerInvariant())

# Verify the repackaged jar: exactly one dx12_mc.dll entry that is byte-identical
# to the selected DLL, plus the AMD notice/licence/manifest. The Gradle base jar
# is not shippable (it embeds a stale resource); this artifact is.
$jarVerify = [System.IO.Compression.ZipFile]::OpenRead($outJar)
try {
    $dllEntries = @($jarVerify.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' })
    if ($dllEntries.Count -ne 1) { throw ("repackaged jar has " + $dllEntries.Count + " dx12_mc.dll entries (expected 1)") }
    $ms = New-Object System.IO.MemoryStream
    $es = $dllEntries[0].Open(); $es.CopyTo($ms); $es.Close()
    $packedSha = -join ([System.Security.Cryptography.SHA256]::Create().ComputeHash($ms.ToArray()) |
        ForEach-Object { $_.ToString('x2') })
    if ($packedSha -ne $ourDllSha) {
        throw ("repackaged jar embeds dx12_mc.dll sha256=" + $packedSha + " but the selected DLL is " + $ourDllSha)
    }
    foreach ($metaName in @('META-INF/AMD-FIDELITYFX-NOTICE.txt', 'META-INF/LICENSE-FidelityFX-SDK.md',
            'META-INF/FIDELITYFX-MANIFEST.json', 'META-INF/FIDELITYFX-SHA256SUMS.txt')) {
        if (-not ($jarVerify.Entries | Where-Object { $_.FullName -eq $metaName })) {
            throw ("repackaged jar is missing " + $metaName)
        }
    }
    foreach ($doc in @(
            @{ Entry = 'META-INF/LICENSE'; Path = (Join-Path $repo 'LICENSE') },
            @{ Entry = 'META-INF/NOTICE'; Path = (Join-Path $repo 'NOTICE') })) {
        $docEntry = $jarVerify.Entries | Where-Object { $_.FullName -eq $doc.Entry } | Select-Object -First 1
        if (-not $docEntry) { throw ("repackaged jar is missing " + $doc.Entry) }
        $dms = New-Object System.IO.MemoryStream
        $ds = $docEntry.Open(); $ds.CopyTo($dms); $ds.Close()
        $docSha = -join ([System.Security.Cryptography.SHA256]::Create().ComputeHash($dms.ToArray()) |
            ForEach-Object { $_.ToString('x2') })
        $repoSha = (Get-FileHash -LiteralPath $doc.Path -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($docSha -ne $repoSha) {
            throw ("repackaged jar " + $doc.Entry + " sha256=" + $docSha + " does not match the repository " + $doc.Path)
        }
    }
    Write-Output ("jar embedded dll: byte-identical to the selected DLL (sha256=" + $packedSha.Substring(0, 16) +
        "); META-INF carries the AMD notice, licence, manifest, sums and the current LICENSE/NOTICE")
} finally {
    $jarVerify.Dispose()
}
# The base jar still embeds java-mod\src\main\resources\dx12_mc.dll (a stale
# 505,856-byte file). Never publish it; report the difference once.
$baseJarDllSha = '<none>'
try {
    $baseZip = [System.IO.Compression.ZipFile]::OpenRead($baseJar.FullName)
    try {
        $be = $baseZip.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' } | Select-Object -First 1
        if ($be) {
            $bms = New-Object System.IO.MemoryStream
            $bs = $be.Open(); $bs.CopyTo($bms); $bs.Close()
            $baseJarDllSha = -join ([System.Security.Cryptography.SHA256]::Create().ComputeHash($bms.ToArray()) |
                ForEach-Object { $_.ToString('x2') })
        }
    } finally { $baseZip.Dispose() }
} catch { }
if ($baseJarDllSha -ne $ourDllSha) {
    Write-Output ("base jar embeds dx12_mc.dll sha256=" + $baseJarDllSha + " (stale build): not shippable; publish " +
        (Split-Path $outJar -Leaf) + " only")
}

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

New-Item -ItemType Directory -Force -Path $dx12mod | Out-Null
foreach ($p in $ffxPayload) {
    $dest = Join-Path $dx12mod $p.target
    if ([string]::Equals((Split-Path -Parent $p.path), $dx12mod, [StringComparison]::OrdinalIgnoreCase)) {
        # The factory instance is already the FSR source directory; copying a
        # file onto itself throws. It is already in place and hash-checked.
        Write-Dx12Step ("dx12mod: keeping installed " + $p.target)
    } else {
        Copy-Item -LiteralPath $p.path -Destination $dest -Force
        Write-Output ("dx12mod: {0} ({1} bytes, sha256={2})" -f $p.target, $p.bytes, $p.sha256.Substring(0, 16).ToLowerInvariant())
    }
}
foreach ($m in $ffxMissing) {
    Write-Dx12Step ("dx12mod: WARNING missing " + $m + " (pass -FsrDllDir / DX12_FSR_DLL_DIR, or -BundleDir)")
}
# Notices and checksums beside the DLLs: bundled binaries must never travel
# without AMD's copyright/permission notice and the full AMD licence.
[IO.File]::WriteAllText((Join-Path $dx12mod 'AMD-FIDELITYFX-NOTICE.txt'), $ffxNotice, $encNoBom)
Copy-Item -LiteralPath $sdkLicencePath -Destination (Join-Path $dx12mod 'LICENSE-FidelityFX-SDK.md') -Force
[IO.File]::WriteAllText((Join-Path $dx12mod 'FIDELITYFX-MANIFEST.json'), ($ffxInstallManifestJson + "`r`n"), $encNoBom)
[IO.File]::WriteAllText((Join-Path $dx12mod 'SHA256SUMS.txt'), $ffxSumsText, $encNoBom)
Write-Output ("dx12mod: AMD notice, licence, manifest and SHA256SUMS staged (" + @($ffxPayload).Count + "/5 pinned DLLs)")
Copy-Item -LiteralPath $ourDll -Destination (Join-Path $dx12mod 'dx12_mc.dll') -Force

# ---------------------------------------------------------------------------
# Release distribution tree (optional; implies -NoLaunch)
# ---------------------------------------------------------------------------
# Mirrors the install layout so the release can be unzipped over an instance:
# mods\<jar> + dx12mod\<DLLs and notices> + the licence/notice set at the root
# plus SHA256SUMS.txt over every file. Creates/overwrites; never deletes.
if ($ReleaseDistDir) {
    $dist = [IO.Path]::GetFullPath($ReleaseDistDir)
    $distMods = Join-Path $dist 'mods'
    $distDx12mod = Join-Path $dist 'dx12mod'
    New-Item -ItemType Directory -Force -Path $distMods | Out-Null
    New-Item -ItemType Directory -Force -Path $distDx12mod | Out-Null
    Copy-Item -LiteralPath $outJar -Destination (Join-Path $distMods (Split-Path $outJar -Leaf)) -Force
    foreach ($name in @('dx12_mc.dll', 'AMD-FIDELITYFX-NOTICE.txt', 'LICENSE-FidelityFX-SDK.md',
            'FIDELITYFX-MANIFEST.json', 'SHA256SUMS.txt')) {
        Copy-Item -LiteralPath (Join-Path $dx12mod $name) -Destination (Join-Path $distDx12mod $name) -Force
    }
    foreach ($entry in $ffxManifest.files) {
        $name = [string]$entry.target
        Copy-Item -LiteralPath (Join-Path $dx12mod $name) -Destination (Join-Path $distDx12mod $name) -Force
    }
    foreach ($name in @('LICENSE', 'NOTICE')) {
        Copy-Item -LiteralPath (Join-Path $repo $name) -Destination (Join-Path $dist $name) -Force
    }
    Copy-Item -LiteralPath (Join-Path $repo 'docs\DLL-BUNDLE-NOTICES.md') -Destination (Join-Path $dist 'DLL-BUNDLE-NOTICES.md') -Force
    Copy-Item -LiteralPath $sdkLicencePath -Destination (Join-Path $dist 'LICENSE-FidelityFX-SDK.md') -Force
    Copy-Item -LiteralPath (Join-Path $dx12mod 'AMD-FIDELITYFX-NOTICE.txt') -Destination (Join-Path $dist 'AMD-FIDELITYFX-NOTICE.txt') -Force
    Copy-Item -LiteralPath (Join-Path $dx12mod 'FIDELITYFX-MANIFEST.json') -Destination (Join-Path $dist 'FIDELITYFX-MANIFEST.json') -Force
    # SHA256SUMS.txt covers every file in the tree (relative, forward slashes).
    $distRoot = $dist.TrimEnd([char[]]('\', '/'))
    $sumsPath = Join-Path $dist 'SHA256SUMS.txt'
    $sumFiles = Get-ChildItem -LiteralPath $dist -Recurse -File |
        Where-Object { $_.FullName -ne $sumsPath } | Sort-Object FullName
    $sumLines = foreach ($f in $sumFiles) {
        $rel = $f.FullName.Substring($distRoot.Length).TrimStart('\', '/').Replace('\', '/')
        ((Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant() + "  " + $rel)
    }
    [IO.File]::WriteAllText($sumsPath, (($sumLines -join "`n") + "`n"), $encNoBom)
    $distBytes = (Get-ChildItem -LiteralPath $dist -Recurse -File | Measure-Object -Property Length -Sum).Sum
    Write-Output ("release dist: {0}  files={1}  sums={2}  bytes={3}" -f $dist, (@($sumFiles).Count + 1), @($sumLines).Count, $distBytes)
    Write-Output ("release dist sums: " + $sumsPath)
}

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

if ($NoLaunch -or $ReleaseDistDir) {
    $packagedOnly = if ($ReleaseDistDir) { "release dist written" } else { "-NoLaunch given" }
    Write-Dx12Step ("packaged and installed; " + $packagedOnly)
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
