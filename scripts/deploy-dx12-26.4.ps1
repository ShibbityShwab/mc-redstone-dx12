# Builds the Java mod from THIS repo's java-mod\ tree, packages it with the Rust
# renderer's dx12_mc.dll, installs into a Prism instance and launches it.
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
# The instance install is transactional (docs\INSTALL-QA-2026-12-14.md F1/F2):
#   * `mods\` and `dx12mod\` are created when missing; a FILE occupying either path is a
#     refusal (a fresh instance used to get a file named `mods` holding the packaged jar);
#   * every payload file is staged in `<instance>\.minecraft\.dx12-install\staging`,
#     hash-verified there, then moved into place file by file, with the previous file moved
#     to `...\backup` first;
#   * any failure rolls every completed rename back, restores the old jars, removes the
#     staging area and exits nonzero - the script never prints "packaged and installed"
#     unless the installed bytes re-hash to the payload it staged;
#   * `<...\.dx12-install\journal.json>` makes a deploy that was killed mid-commit
#     recoverable: the next run restores the previous install (state=committing) or
#     finishes it (state=verified).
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
    #   auto   = newest of renderer\out (the product copy) and the cargo
    #            target\release output. W7 deleted the frozen C++ tree, so the
    #            Rust renderer is the only build lane.
    #   rust   = require renderer\out\dx12_mc.dll (the product).
    #   oracle = accepted for CLI compatibility, then refused: the frozen C++
    #            tree was deleted at W7 (tag cpp-reference-2026-12-13).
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
$rustOut   = Join-Path $repo 'renderer\out\dx12_mc.dll'
$cargoOut  = Join-Path $repo 'renderer\target\release\redstone_native.dll'
if (-not $DllPath) {
    if ($DllSource -eq 'oracle') {
        throw ("-DllSource oracle: the frozen C++ tree was deleted at W7. Build the product with " +
            "scripts\build-renderer.ps1, or pass -DllPath. The C++ reference is tag cpp-reference-2026-12-13.")
    }
    # Newest build wins, so the DLL that was just produced is the one packaged.
    $candidates = @(@($rustOut, $cargoOut) | Where-Object { Test-Path -LiteralPath $_ })
    if ($candidates.Count -eq 0) {
        throw ("no dx12_mc.dll: build the product with scripts\build-renderer.ps1 (renderer\out), " +
            "or pass -DllPath")
    }
    $pick = $candidates |
        Sort-Object -Property @{ Expression = { (Get-Item -LiteralPath $_).LastWriteTimeUtc }; Descending = $true } |
        Select-Object -First 1
    $DllPath = $pick
    $DllSourceResolved = 'rust'
} else {
    $DllSourceResolved = 'explicit'
}
if (-not (Test-Path -LiteralPath $DllPath)) {
    throw "no dx12_mc.dll at ${DllPath}: run scripts\build-renderer.ps1, or pass -DllPath"
}
$ourDll = (Resolve-Path -LiteralPath $DllPath).Path
$ourDllFile = Get-Item -LiteralPath $ourDll
# Reproducible provenance timestamp: repackaging the same DLL must produce the same manifests
# (and therefore the same jar hash) across bench launches.
$provenanceStamp = $ourDllFile.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ssZ')
$ourDllSha = (Get-FileHash -LiteralPath $ourDll -Algorithm SHA256).Hash.ToLowerInvariant()
$encNoBom = New-Object System.Text.UTF8Encoding($false)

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
            generatedAtUtc = $provenanceStamp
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
    # F6 provenance gate: SHA-256 proves the bytes are the pinned SDK 2.4.0
    # payload; this additionally proves the Windows Authenticode signature on
    # every shipped AMD DLL is valid and was issued to the signer recorded in
    # docs/DLL-BUNDLE-NOTICES.md.  Never waived by -SkipFfxVerify for a release.
    $pinnedSigner = ([string]$ffxManifest.signer).Trim()
    $badSignatures = @($ffxPayload | Where-Object {
            $_.signature -ne 'Valid' -or ([string]$_.signer).Trim() -ne $pinnedSigner
        })
    if ($badSignatures.Count -gt 0) {
        throw ("release packaging requires a Valid Authenticode signature from the pinned AMD signer '" +
            $pinnedSigner + "': " + (($badSignatures | ForEach-Object {
                $_.target + " (status=" + $_.signature + ", signer=" + $_.signer + ")"
            }) -join '; '))
    }
    Write-Output ("release provenance: 5/5 AMD DLLs pinned by size+SHA-256 and Authenticode Valid; signer=" + $pinnedSigner)
}

$ffxSumsText = ((@($ffxPayload | ForEach-Object { $_.sha256.ToLowerInvariant() + "  " + $_.target }) +
        @($ourDllSha + "  dx12_mc.dll")) -join "`n") + "`n"
$ffxInstallManifestJson = ([ordered]@{
        schema         = [string]$ffxManifest.schema
        sdk            = [string]$ffxManifest.sdk
        sdkVersion     = [string]$ffxManifest.sdkVersion
        generatedAtUtc = $provenanceStamp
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
# Deterministic repack stamp: newly created entries otherwise get the wall-clock time, so
# every bench launch produces a different jar file hash for identical code (breaking
# deadband/build comparability). Existing copied entries keep their base-jar timestamps.
$jarEntryStamp = [DateTimeOffset]::new(2026, 12, 21, 0, 0, 0, [TimeSpan]::Zero)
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
    $ne = $zip.CreateEntry('fabric.mod.json'); $ne.LastWriteTime = $jarEntryStamp
    $sw = New-Object System.IO.StreamWriter($ne.Open()); $sw.Write($newJson); $sw.Close()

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
    $ne2 = $zip.CreateEntry('dx12_mc.dll'); $ne2.LastWriteTime = $jarEntryStamp
    $fs = $ne2.Open()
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
        $metaEntry = $zip.CreateEntry($metaName); $metaEntry.LastWriteTime = $jarEntryStamp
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
        $docEntry = $zip.CreateEntry($doc.Entry); $docEntry.LastWriteTime = $jarEntryStamp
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
# Findings F1/F2 (docs\INSTALL-QA-2026-12-14.md): a fresh instance without `mods\`
# made Copy-Item write the packaged jar to a FILE named `mods`, and a locked
# destination DLL left a mixed `dx12mod\` tree while the script still exited 0.
# Both are impossible now:
#   * `mods\` and `dx12mod\` are created, and a FILE occupying either path is a
#     refusal before anything (including the client stop) happens;
#   * every payload file is staged under `.dx12-install\staging` and hash-verified
#     there; the commit then moves the old file to `.dx12-install\backup` and renames
#     the staged file into place (same volume, atomic per file, bounded retry for a
#     DLL that is still mapped during client shutdown);
#   * every installed byte is re-hashed afterwards, together with the installed
#     FIDELITYFX-MANIFEST.json and SHA256SUMS.txt; any mismatch rolls every rename
#     back, restores the removed old jars and exits nonzero;
#   * journal.json makes a killed deploy recoverable on the next run.
function Assert-Dx12Directory([string]$Path, [string]$Label) {
    if (Test-Path -LiteralPath $Path -PathType Container) { return }
    if (Test-Path -LiteralPath $Path) {
        $item = Get-Item -LiteralPath $Path
        throw ("refusing to install: " + $Path + " is a FILE (" + $item.Length + " bytes), not a directory; " +
            "remove it so the " + $Label + " directory can be created")
    }
    New-Item -ItemType Directory -Force -Path $Path -ErrorAction Stop | Out-Null
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        throw ("could not create the " + $Label + " directory: " + $Path)
    }
    Write-Dx12Step ("created " + $Label + " directory: " + $Path)
}

# `true` when a journal entry names a file directly inside `mods\` or `dx12mod\`.
# Rollback and crash recovery reconstruct every path from this relative entry, so a
# corrupt journal cannot make them touch anything else in (or outside) the instance:
# the name may not contain a separator and the directory may only be one of the two.
function Test-Dx12InstallRel([string]$Rel) {
    return ($Rel -match '(?i)^(mods|dx12mod)\\[^\\/]+$')
}

# One deploy per instance. The handle is held for the whole transaction; a second
# deploy fails immediately instead of interleaving renames. The lock lives beside
# the state directory (not inside it) so recovery can delete that directory.
function Enter-Dx12InstallLock([string]$LockPath) {
    $parent = Split-Path -Parent $LockPath
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent -ErrorAction Stop | Out-Null }
    try {
        return [IO.File]::Open($LockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    } catch {
        throw ("another deploy is already installing into this instance (" + $LockPath + " is held): " +
            $_.Exception.Message)
    }
}

# Hash a file, or `$null` when it cannot be read (e.g. still mapped by a shutting-down
# client). Callers treat `$null` as "not the payload this deploy staged".
function Get-Dx12FileSha([string]$Path) {
    try {
        return (Get-FileHash -LiteralPath $Path -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
    } catch {
        return $null
    }
}

# Rename within the same volume, retrying while a just-stopped client/AV still holds
# the destination. Rename is what makes the swap atomic; a copy would not be.
function Move-Dx12File([string]$Source, [string]$Destination, [string]$What) {
    if (-not (Test-Path -LiteralPath $Source -PathType Leaf)) {
        throw ("install: " + $What + " is missing from staging: " + $Source)
    }
    $attempts = 12
    for ($i = 1; $i -le $attempts; $i++) {
        try {
            Move-Item -LiteralPath $Source -Destination $Destination -Force -ErrorAction Stop
            return
        } catch {
            if ($i -eq $attempts) {
                throw ("install: cannot move " + $What + " (" + $Source + " -> " + $Destination + ") after " +
                    $attempts + " attempts: " + $_.Exception.Message)
            }
            Start-Sleep -Milliseconds 500
        }
    }
}

function Write-Dx12InstallJournal([string]$Path, [string]$State, [string]$Mc, $Ops) {
    # NOTE: never wrap a generic List in @(...) here - Windows PowerShell 5.1 throws
    # "Argument types do not match" for `@($list)` when the list is List[object].
    $entries = New-Object System.Collections.Generic.List[object]
    foreach ($op in $Ops) {
        $entries.Add([ordered]@{ action = $op.action; rel = $op.rel; sha256 = $op.sha256
                bytes = $op.bytes; existed = [bool]$op.existed })
    }
    $record = [ordered]@{
        schema = 'redstone-install-journal/1'
        state  = $State
        mc     = $Mc
        ops    = $entries.ToArray()
    }
    [IO.File]::WriteAllText($Path, (($record | ConvertTo-Json -Depth 6) + "`n"), $encNoBom)
}

# Undo the planned ops in reverse. Idempotent: an op that never ran is a no-op, an
# op that replaced a file restores its backup, and a file this deploy *created*
# (it did not exist when the commit was planned) is removed again. A file that
# already existed with identical bytes is never deleted - `existed` is recorded
# before the first rename for exactly that reason.
function Invoke-Dx12InstallRollback([string]$Mc, $Ops) {
    $list = New-Object System.Collections.Generic.List[object]
    foreach ($op in $Ops) { $list.Add($op) }
    $backupRoot = Join-Path $Mc '.dx12-install\backup'
    $restored = 0
    $removed = 0
    for ($i = $list.Count - 1; $i -ge 0; $i--) {
        $op = $list[$i]
        if (-not $op) { continue }
        $rel = [string]$op.rel
        if (-not (Test-Dx12InstallRel $rel)) {
            throw ("install: rollback refused an unexpected journal entry: " + $rel)
        }
        $dest = Join-Path $Mc $rel
        $backup = Join-Path $backupRoot $rel
        if ($backup -and (Test-Path -LiteralPath $backup -PathType Leaf)) {
            if (Test-Path -LiteralPath $dest -PathType Leaf) {
                Remove-Item -LiteralPath $dest -Force -ErrorAction Stop
            }
            Move-Dx12File $backup $dest ('rollback ' + $rel)
            $restored++
        } elseif ($op.action -eq 'install' -and -not [bool]$op.existed -and
            (Test-Path -LiteralPath $dest -PathType Leaf)) {
            Remove-Item -LiteralPath $dest -Force -ErrorAction Stop
            $removed++
        }
    }
    return [pscustomobject]@{ restored = $restored; removed = $removed }
}

# A deploy killed mid-commit leaves journal.json behind: finish a verified commit,
# undo a partial one. Runs before the client stop, under the transaction lock.
function Restore-Dx12InstallJournal([string]$Mc, [string]$State) {
    $journal = Join-Path $State 'journal.json'
    if (-not (Test-Path -LiteralPath $journal -PathType Leaf)) {
        if (Test-Path -LiteralPath $State) {
            Remove-Item -LiteralPath $State -Recurse -Force -ErrorAction SilentlyContinue
            Write-Dx12Step "install: removed leftover staging from an interrupted deploy (no journal)"
        }
        return
    }
    $record = [IO.File]::ReadAllText($journal) | ConvertFrom-Json
    $state = [string]$record.state
    $ops = @()
    if ($record.ops) { $ops = @($record.ops) }
    if ($state -eq 'verified') {
        Remove-Item -LiteralPath $State -Recurse -Force -ErrorAction SilentlyContinue
        Write-Dx12Step "install: previous deploy committed and verified; cleaned its staging"
        return
    }
    $result = Invoke-Dx12InstallRollback $Mc $ops
    Remove-Item -LiteralPath $State -Recurse -Force -ErrorAction SilentlyContinue
    Write-Output ("install: recovered an interrupted deploy (state=committing): restored {0} file(s), removed {1} new file(s)" -f
        $result.restored, $result.removed)
}

# The installed tree must be the payload we staged: every file re-hashes, and the
# manifest/sums actually describe the bytes on disk (F2's stale-provider symptom).
function Get-Dx12InstalledProblems($Ops, [string]$Dx12mod) {
    $problems = New-Object System.Collections.Generic.List[string]
    foreach ($op in $Ops) {
        if ($op.action -eq 'delete') {
            if (Test-Path -LiteralPath $op.dest -PathType Leaf) {
                $problems.Add('stale file survived the upgrade: ' + [string]$op.rel)
            }
            continue
        }
        if (-not (Test-Path -LiteralPath $op.dest -PathType Leaf)) {
            $problems.Add('missing after install: ' + [string]$op.rel)
            continue
        }
        $length = (Get-Item -LiteralPath $op.dest).Length
        if ($length -ne [int64]$op.bytes) {
            $problems.Add(([string]$op.rel + ' is ' + $length + ' bytes, expected ' + $op.bytes))
        }
        $sha = Get-Dx12FileSha $op.dest
        if (-not $sha) {
            $problems.Add([string]$op.rel + ' cannot be read back (locked or unreadable)')
        } elseif ($sha -ne [string]$op.sha256) {
            $problems.Add(([string]$op.rel + ' sha256=' + $sha.Substring(0, 16) + ', expected ' +
                    ([string]$op.sha256).Substring(0, 16)))
        }
    }
    $sums = Join-Path $Dx12mod 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $sums -PathType Leaf)) {
        $problems.Add('missing dx12mod\SHA256SUMS.txt')
    } else {
        foreach ($line in @(Get-Content -LiteralPath $sums | Where-Object { $_.Trim() })) {
            $m = [regex]::Match($line, '^([0-9a-f]{64})  (.+)$')
            if (-not $m.Success) { $problems.Add('unparsable SHA256SUMS line: ' + $line); continue }
            $path = Join-Path $Dx12mod $m.Groups[2].Value
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                $problems.Add('SHA256SUMS names a missing file: ' + $m.Groups[2].Value)
            } elseif ((Get-Dx12FileSha $path) -ne $m.Groups[1].Value) {
                $problems.Add('SHA256SUMS mismatch: ' + $m.Groups[2].Value)
            }
        }
    }
    $manifestPath = Join-Path $Dx12mod 'FIDELITYFX-MANIFEST.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        $problems.Add('missing dx12mod\FIDELITYFX-MANIFEST.json')
    } else {
        $manifest = [IO.File]::ReadAllText($manifestPath) | ConvertFrom-Json
        $dll = Join-Path $Dx12mod 'dx12_mc.dll'
        if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
            $problems.Add('missing dx12mod\dx12_mc.dll')
        } elseif ([string]$manifest.dx12McDll.sha256 -ne (Get-Dx12FileSha $dll)) {
            $problems.Add('manifest dx12McDll.sha256 does not match the installed dx12_mc.dll')
        }
        foreach ($row in @($manifest.files)) {
            $path = Join-Path $Dx12mod ([string]$row.target)
            if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
                $problems.Add('manifest names a missing file: ' + [string]$row.target)
            } elseif ((Get-Dx12FileSha $path) -ne ([string]$row.sha256).ToLowerInvariant()) {
                $problems.Add('manifest sha256 mismatch: ' + [string]$row.target)
            }
        }
    }
    return $problems
}

# Clear the previous client before launch. Prism
# hands --launch to an already-running process, which was started without this
# session's environment (DX12_DEBUG_LAYER never reaches the JVM otherwise).
# -PidScoped: the factory lane. Any unowned javaw/PrismLauncher (user playing,
# another instance, an unrelated launcher) is a refusal, never a kill. Only the
# exact PIDs recorded by scripts\factory-client.ps1 are stopped, after their
# identity is re-verified. The user client is sacred.
# ---------------------------------------------------------------------------

# The directories are asserted before the client stop: a doomed install must not
# take the user's in-world session with it.
Assert-Dx12Directory $mods 'mods'
Assert-Dx12Directory $dx12mod 'dx12mod'
$installState = Join-Path $mc '.dx12-install'
$installLockPath = Join-Path $mc '.dx12-install.lock'
$stageRoot = Join-Path $installState 'staging'
$backupRoot = Join-Path $installState 'backup'
$journalPath = Join-Path $installState 'journal.json'
$installLock = Enter-Dx12InstallLock $installLockPath
$journalWritten = $false
# A previous deploy that was killed mid-commit is finished or undone before anything
# else touches the instance (and before the client is stopped).
try {
    Restore-Dx12InstallJournal $mc $installState
} catch {
    if ($installLock) { $installLock.Dispose(); $installLock = $null }
    throw
}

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

# ---------------------------------------------------------------------------
# Stage the payload (never into the live directories), then commit it
# ---------------------------------------------------------------------------
$stageFiles = New-Object System.Collections.Generic.List[object]
$ops = New-Object System.Collections.Generic.List[object]

function Add-Dx12StageFile([string]$Source, [string]$Rel, [string]$Sha256, [int64]$Bytes, [string]$Label) {
    $stagePath = Join-Path $stageRoot $Rel
    $parent = Split-Path -Parent $stagePath
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent -ErrorAction Stop | Out-Null }
    Copy-Item -LiteralPath $Source -Destination $stagePath -Force -ErrorAction Stop
    $got = Get-Dx12FileSha $stagePath
    if ($got -ne $Sha256) {
        throw ("staging failed for " + $Label + ": " + $Source + " copied as sha256=" + $got + ", expected " +
            $Sha256)
    }
    $stageFiles.Add([pscustomobject]@{
            label  = $Label
            rel    = $Rel
            staged = $stagePath
            dest   = (Join-Path $mc $Rel)
            sha256 = $Sha256
            bytes  = [int64]$Bytes
        })
    Write-Output ("stage: {0,-52} {1,12} B  sha256={2}" -f $Label, $Bytes, $Sha256.Substring(0, 16))
}

function Add-Dx12StageText([string]$Rel, [string]$Text, [string]$Label) {
    $stagePath = Join-Path $stageRoot $Rel
    $parent = Split-Path -Parent $stagePath
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent -ErrorAction Stop | Out-Null }
    [IO.File]::WriteAllText($stagePath, $Text, $encNoBom)
    $bytes = (Get-Item -LiteralPath $stagePath).Length
    $sha = Get-Dx12FileSha $stagePath
    $stageFiles.Add([pscustomobject]@{
            label  = $Label
            rel    = $Rel
            staged = $stagePath
            dest   = (Join-Path $mc $Rel)
            sha256 = $sha
            bytes  = [int64]$bytes
        })
    Write-Output ("stage: {0,-52} {1,12} B  sha256={2}" -f $Label, $bytes, $sha.Substring(0, 16))
}

try {
    $jarName = Split-Path $outJar -Leaf
    $jarSha = Get-Dx12FileSha $outJar
    $ourDllSha = Get-Dx12FileSha $ourDll
    Add-Dx12StageFile $outJar ('mods\' + $jarName) $jarSha (Get-Item -LiteralPath $outJar).Length ('mods\' + $jarName)
    Add-Dx12StageFile $ourDll 'dx12mod\dx12_mc.dll' $ourDllSha $ourDllFile.Length 'dx12mod\dx12_mc.dll'

    $keptInstalled = New-Object System.Collections.Generic.List[string]
    foreach ($p in $ffxPayload) {
        if ([string]::Equals((Split-Path -Parent $p.path), $dx12mod, [StringComparison]::OrdinalIgnoreCase)) {
            # The factory instance is already the FSR source directory: the file is in
            # place and hash-checked, so it is verified after the commit, not re-copied.
            Write-Dx12Step ("dx12mod: keeping installed " + $p.target)
            $keptInstalled.Add((Join-Path $dx12mod $p.target))
            continue
        }
        Add-Dx12StageFile $p.path ('dx12mod\' + $p.target) ([string]$p.sha256).ToLowerInvariant() `
            ([int64]$p.bytes) ('dx12mod\' + $p.target)
    }
    foreach ($m in $ffxMissing) {
        Write-Dx12Step ("dx12mod: WARNING missing " + $m + " (pass -FsrDllDir / DX12_FSR_DLL_DIR, or -BundleDir)")
    }
    # Notices and checksums beside the DLLs: bundled binaries must never travel
    # without AMD's copyright/permission notice and the full AMD licence.
    Add-Dx12StageText 'dx12mod\AMD-FIDELITYFX-NOTICE.txt' $ffxNotice 'dx12mod\AMD-FIDELITYFX-NOTICE.txt'
    Add-Dx12StageFile $sdkLicencePath 'dx12mod\LICENSE-FidelityFX-SDK.md' (Get-Dx12FileSha $sdkLicencePath) `
        (Get-Item -LiteralPath $sdkLicencePath).Length 'dx12mod\LICENSE-FidelityFX-SDK.md'
    Add-Dx12StageText 'dx12mod\FIDELITYFX-MANIFEST.json' ($ffxInstallManifestJson + "`r`n") `
        'dx12mod\FIDELITYFX-MANIFEST.json'
    Add-Dx12StageText 'dx12mod\SHA256SUMS.txt' $ffxSumsText 'dx12mod\SHA256SUMS.txt'
    Write-Output ("dx12mod: AMD notice, licence, manifest and SHA256SUMS staged (" + @($ffxPayload).Count + "/5 pinned DLLs)")

    $fabricApi = Resolve-Dx12FabricApi $FabricApiJar $repo $mc
    if ($fabricApi) {
        if ([string]::Equals((Split-Path -Parent $fabricApi), $mods, [StringComparison]::OrdinalIgnoreCase)) {
            # Resolve-Dx12FabricApi returns the instance's own copy when one is installed.
            Write-Dx12Step ("fabric-api: already installed: " + $fabricApi)
        } else {
            $fabricRel = 'mods\' + (Split-Path $fabricApi -Leaf)
            Add-Dx12StageFile $fabricApi $fabricRel (Get-Dx12FileSha $fabricApi) `
                (Get-Item -LiteralPath $fabricApi).Length $fabricRel
        }
        Write-Dx12Step ("fabric-api: " + $fabricApi)
    } else {
        Write-Dx12Step "fabric-api: no source found; relying on the copy already in the instance"
    }

    # Plan: install every staged file, then remove the previous build and any
    # pre-rebrand jar (two jars would register the same entrypoints under different
    # mod ids). Removals are renames into the backup directory, so a rollback
    # restores them too.
    foreach ($entry in $stageFiles) {
        $ops.Add([pscustomobject]@{
                action = 'install'
                rel    = $entry.rel
                dest   = $entry.dest
                staged = $entry.staged
                backup = (Join-Path $backupRoot $entry.rel)
                sha256 = $entry.sha256
                bytes  = $entry.bytes
                label  = $entry.label
                # Recorded before the first rename: rollback must not delete a file that
                # was already installed with byte-identical content.
                existed = [bool](Test-Path -LiteralPath $entry.dest -PathType Leaf)
            })
    }
    # Compare by file name: the installed jar may be reported with a different spelling of
    # the same path (a %TEMP% under an 8.3 short name), and a same-named jar is replaced by
    # its install op, not removed twice.
    $newJarNames = @($stageFiles | Where-Object { $_.rel -like 'mods\*' } |
            ForEach-Object { Split-Path $_.rel -Leaf })
    foreach ($existing in @(Get-ChildItem -LiteralPath $mods -File -Filter '*.jar' -ErrorAction Stop)) {
        if ($existing.Name -notlike 'redstonerender*' -and $existing.Name -notlike 'DirectXmod*') { continue }
        if ($newJarNames -contains $existing.Name) { continue }
        $rel = 'mods\' + $existing.Name
        $ops.Add([pscustomobject]@{
                action = 'delete'
                rel    = $rel
                dest   = $existing.FullName
                staged = ''
                backup = (Join-Path $backupRoot $rel)
                sha256 = (Get-Dx12FileSha $existing.FullName)
                bytes  = [int64]$existing.Length
                label  = $rel
                existed = $true
            })
    }

    $replaceCount = @($ops | Where-Object { $_.action -eq 'install' }).Count
    $removeCount = @($ops | Where-Object { $_.action -eq 'delete' }).Count
    Write-Dx12Step ("install: committing {0} file(s) ({1} replace, {2} remove) from {3}" -f
        $ops.Count, $replaceCount, $removeCount, $stageRoot)
    Write-Dx12InstallJournal $journalPath 'committing' $mc $ops
    $journalWritten = $true

    foreach ($op in $ops) {
        if (Test-Path -LiteralPath $op.dest -PathType Leaf) {
            $backupParent = Split-Path -Parent $op.backup
            New-Item -ItemType Directory -Force -Path $backupParent -ErrorAction Stop | Out-Null
            Move-Dx12File $op.dest $op.backup ('previous ' + $op.rel)
        }
        if ($op.action -ne 'install') { continue }
        Move-Dx12File $op.staged $op.dest $op.rel
        Write-Output ("installed: {0} ({1} bytes, sha256={2})" -f $op.label, $op.bytes, $op.sha256.Substring(0, 16))
    }

    $problems = @(Get-Dx12InstalledProblems $ops $dx12mod)
    if ($problems.Count -gt 0) {
        throw ("post-install verification failed: " + (($problems | Select-Object -First 6) -join '; '))
    }
    foreach ($kept in $keptInstalled) {
        $expected = @($ffxPayload | Where-Object { (Join-Path $dx12mod $_.target) -eq $kept })[0]
        if ((Get-Dx12FileSha $kept) -ne ([string]$expected.sha256).ToLowerInvariant()) {
            throw ("post-install verification failed: installed " + $kept + " is not the pinned file")
        }
    }
    Write-Dx12InstallJournal $journalPath 'verified' $mc $ops
    Write-Output ("install: verified {0} file(s) against the staged payload; {1} replaced, {2} removed" -f
        $replaceCount, $replaceCount, $removeCount)
} catch {
    $failure = $_.Exception.Message
    $failureType = $_.Exception.GetType().Name
    $failureSite = Split-Path -Leaf $_.InvocationInfo.ScriptName
    Write-Output ("install: FAILED [{0}] {1} (at {2}:{3})" -f $failureType, $failure,
        $failureSite, $_.InvocationInfo.ScriptLineNumber)
    $rollbackOk = $true
    $rollback = [pscustomobject]@{ restored = 0; removed = 0 }
    if ($journalWritten) {
        try {
            $rollback = Invoke-Dx12InstallRollback $mc $ops
            Write-Output ("install: rolled back the partial install (restored {0} file(s), removed {1} new file(s))" -f
                $rollback.restored, $rollback.removed)
        } catch {
            $rollbackOk = $false
            Write-Output ("install: ROLLBACK FAILED: " + $_.Exception.Message + " (at " +
                (Split-Path -Leaf $_.InvocationInfo.ScriptName) + ":" + $_.InvocationInfo.ScriptLineNumber + ")")
            Write-Output ("install: backups kept in " + $backupRoot + "; re-run this script to recover")
        }
    } else {
        Write-Output "install: no file was installed (failure before or during staging)"
    }
    if ($installLock) { $installLock.Dispose(); $installLock = $null }
    if ($rollbackOk) {
        Remove-Item -LiteralPath $installState -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $installLockPath -Force -ErrorAction SilentlyContinue
    }
    Write-Output "STATE: INSTALL FAILED"
    exit 1
}
if ($installLock) { $installLock.Dispose(); $installLock = $null }
Remove-Item -LiteralPath $installState -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath $installLockPath -Force -ErrorAction SilentlyContinue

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
    New-Item -ItemType Directory -Force -Path $distMods -ErrorAction Stop | Out-Null
    New-Item -ItemType Directory -Force -Path $distDx12mod -ErrorAction Stop | Out-Null
    Copy-Item -LiteralPath $outJar -Destination (Join-Path $distMods (Split-Path $outJar -Leaf)) -Force -ErrorAction Stop
    foreach ($name in @('dx12_mc.dll', 'AMD-FIDELITYFX-NOTICE.txt', 'LICENSE-FidelityFX-SDK.md',
            'FIDELITYFX-MANIFEST.json', 'SHA256SUMS.txt')) {
        Copy-Item -LiteralPath (Join-Path $dx12mod $name) -Destination (Join-Path $distDx12mod $name) -Force -ErrorAction Stop
    }
    foreach ($entry in $ffxManifest.files) {
        $name = [string]$entry.target
        Copy-Item -LiteralPath (Join-Path $dx12mod $name) -Destination (Join-Path $distDx12mod $name) -Force -ErrorAction Stop
    }
    foreach ($name in @('LICENSE', 'NOTICE')) {
        Copy-Item -LiteralPath (Join-Path $repo $name) -Destination (Join-Path $dist $name) -Force -ErrorAction Stop
    }
    Copy-Item -LiteralPath (Join-Path $repo 'docs\DLL-BUNDLE-NOTICES.md') -Destination (Join-Path $dist 'DLL-BUNDLE-NOTICES.md') -Force -ErrorAction Stop
    Copy-Item -LiteralPath $sdkLicencePath -Destination (Join-Path $dist 'LICENSE-FidelityFX-SDK.md') -Force -ErrorAction Stop
    Copy-Item -LiteralPath (Join-Path $dx12mod 'AMD-FIDELITYFX-NOTICE.txt') -Destination (Join-Path $dist 'AMD-FIDELITYFX-NOTICE.txt') -Force -ErrorAction Stop
    Copy-Item -LiteralPath (Join-Path $dx12mod 'FIDELITYFX-MANIFEST.json') -Destination (Join-Path $dist 'FIDELITYFX-MANIFEST.json') -Force -ErrorAction Stop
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
