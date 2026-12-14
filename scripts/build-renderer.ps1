# Builds the Rust native renderer (renderer/ -> renderer\out\dx12_mc.dll).
#
#   .\scripts\build-renderer.ps1
#   .\scripts\build-renderer.ps1 -Clean
#   .\scripts\build-renderer.ps1 -RepoRoot C:\repo -VcVars <vcvars64.bat>
#   .\scripts\build-renderer.ps1 -RequireBundle   # release build: require the pinned AMD payload
#   .\scripts\build-renderer.ps1 -BundleDir <dir> # explicit AMD bundle location
#   .\scripts\build-renderer.ps1 -VerifyBundle    # check the AMD payload and exit (no cargo build)
#
# The MSVC environment is resolved exactly like the C++ build (scripts\common.ps1), because the
# Windows linker needs the MSVC/Windows SDK LIB/INCLUDE variables even when cargo drives the link.
# The build writes renderer\out\dx12_mc.sha256 beside the product DLL so a release manifest can
# consume the hash, and (when the AMD bundle exists) checks it against the pinned SDK 2.4.0
# manifest in docs\DLL-BUNDLE-NOTICES.md. -RequireBundle makes a missing/mismatched bundle fatal.
param(
    [string]$RepoRoot = '',
    [string]$VcVars = '',
    [string]$BundleDir = '',
    [switch]$RequireBundle,
    [switch]$VerifyBundle,
    [switch]$Clean
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

# ---------------------------------------------------------------------------
# AMD FidelityFX signed-DLL payload (owner decision D8)
# ---------------------------------------------------------------------------
# The five AMD-signed DLLs are bundled with releases but never committed. The
# pinned versions/sizes/SHA-256 and the canonical notice text live in
# docs\DLL-BUNDLE-NOTICES.md; scripts\deploy-dx12-26.4.ps1 -StageBundle creates
# the bundle directory. A dev build may run without it; -RequireBundle is the
# release-build gate, and -VerifyBundle checks and exits without building.
function Test-Dx12FfxBundle([string]$RepoRoot, [string]$ExplicitDir, [switch]$Require) {
    $dir = $ExplicitDir
    if (-not $dir) {
        if ($env:DX12_FSR_BUNDLE_DIR) { $dir = $env:DX12_FSR_BUNDLE_DIR }
        else { $dir = Join-Path $RepoRoot 'vendor\fidelityfx-sdk-2.4.0\signedbin' }
    }
    $pinnedDoc = Join-Path $RepoRoot 'docs\DLL-BUNDLE-NOTICES.md'
    if (-not (Test-Path -LiteralPath $pinnedDoc)) {
        if ($Require) { throw "missing $pinnedDoc (the pinned AMD DLL manifest lives there)" }
        Write-Dx12Step "ffx bundle: docs\DLL-BUNDLE-NOTICES.md missing; bundle check skipped"
        return
    }
    if (-not (Test-Path -LiteralPath $dir)) {
        if ($Require) {
            throw ("-RequireBundle: no AMD bundle at " + $dir +
                ". Stage it with: scripts\deploy-dx12-26.4.ps1 -StageBundle -FsrDllDir <SDK 2.4.0 signedbin>")
        }
        Write-Dx12Step ("ffx bundle: not staged at " + $dir + " (dev build; pass -RequireBundle for a release build)")
        return
    }
    $pinnedText = [IO.File]::ReadAllText($pinnedDoc)
    $pm = [regex]::Match($pinnedText, '(?s)<!--\s*FIDELITYFX-PINNED-MANIFEST-BEGIN\s*-->(.*?)<!--\s*FIDELITYFX-PINNED-MANIFEST-END\s*-->')
    if (-not $pm.Success) { throw "no FIDELITYFX-PINNED-MANIFEST block in $pinnedDoc" }
    $pinned = $pm.Groups[1].Value | ConvertFrom-Json
    $bad = @()
    $bundleBytes = [int64]0
    foreach ($entry in $pinned.files) {
        $hit = $null
        foreach ($n in @($entry.sdkName, $entry.target)) {
            $candidate = Join-Path $dir $n
            if (Test-Path -LiteralPath $candidate) { $hit = $candidate; break }
        }
        if (-not $hit) { $bad += ($entry.target + ": missing from " + $dir); continue }
        $bfi = Get-Item -LiteralPath $hit
        $bsha = (Get-FileHash -LiteralPath $hit -Algorithm SHA256).Hash.ToUpperInvariant()
        $bundleBytes += $bfi.Length
        if ($bfi.Length -ne [int64]$entry.bytes -or $bsha -ne ([string]$entry.sha256).ToUpperInvariant()) {
            $bad += ($entry.target + ": " + $bfi.Length + " B / " + $bsha + " != pinned " + $entry.bytes + " B / " + $entry.sha256)
        }
    }
    foreach ($n in @('AMD-FIDELITYFX-NOTICE.txt', 'LICENSE-FidelityFX-SDK.md')) {
        if (-not (Test-Path -LiteralPath (Join-Path $dir $n))) { $bad += ($n + ": missing from bundle") }
    }
    if ($bad.Count -gt 0) {
        $bundleMsg = "AMD FidelityFX bundle at " + $dir + " is not the pinned SDK 2.4.0 payload:`n  " + ($bad -join "`n  ")
        if ($Require) { throw $bundleMsg }
        Write-Dx12Step ("WARNING " + $bundleMsg)
    } else {
        Write-Output ("ffx bundle: {0}/5 pinned SDK {1} files, {2} bytes, notice+licence present ({3})" -f `
                @($pinned.files).Count, $pinned.sdkVersion, $bundleBytes, $dir)
    }
}

$repo = Get-Dx12RepoRoot $RepoRoot
Test-Dx12FfxBundle $repo $BundleDir -Require:$RequireBundle
if ($VerifyBundle) { exit 0 }
$renderer = Join-Path $repo 'renderer'
$manifest = Join-Path $renderer 'Cargo.toml'
$vcvars = Resolve-Dx12VcVars $VcVars
$cargo = (Get-Command cargo.exe -ErrorAction Stop).Source

$localTmp = Join-Path $renderer '.tmp'
New-Item -ItemType Directory -Force -Path $localTmp | Out-Null
$env:TMP = $localTmp
$env:TEMP = $localTmp

Write-Dx12Step ("repo     : " + $repo)
Write-Dx12Step ("renderer : " + $renderer)
Write-Dx12Step ("vcvars   : " + $vcvars)
Write-Dx12Step ("cargo    : " + $cargo)

if ($Clean) {
    & $cargo clean --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$locked = if (Test-Path (Join-Path $renderer 'Cargo.lock')) { ' --locked' } else { '' }
$buildLog = Join-Path $renderer 'build-out.log'
$cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $renderer + '" && "' + $cargo +
    '" build --release' + $locked + ' --manifest-path "' + $manifest + '" > "' + $buildLog + '" 2>&1'
& cmd.exe /d /c $cmdLine
$rc = $LASTEXITCODE
$out = Get-Content -LiteralPath $buildLog -ErrorAction SilentlyContinue

$out | ForEach-Object {
    $line = [string]$_
    if ($line -match 'error|warning|Compiling redstone|Finished') { Write-Host ("  " + $line) }
}
Write-Output ("cargo exit: {0}" -f $rc)
if ($rc -ne 0) {
    $out | Select-Object -Last 40
    exit $rc
}

$built = Join-Path $renderer 'target\release\redstone_native.dll'
if (-not (Test-Path -LiteralPath $built)) {
    throw "cargo produced no redstone_native.dll at $built"
}
$outDir = Join-Path $renderer 'out'
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
$dll = Join-Path $outDir 'dx12_mc.dll'
Copy-Item -LiteralPath $built -Destination $dll -Force
$pdb = Join-Path $renderer 'target\release\redstone_native.pdb'
if (Test-Path -LiteralPath $pdb) {
    Copy-Item -LiteralPath $pdb -Destination (Join-Path $outDir 'dx12_mc.pdb') -Force
}
$fi = Get-Item -LiteralPath $dll
$dllSha = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant()
$shaSidecar = Join-Path $outDir 'dx12_mc.sha256'
[IO.File]::WriteAllText($shaSidecar, ($dllSha + "  dx12_mc.dll`n"), (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("dx12_mc.dll: {0} bytes  {1}  sha256={2}" -f `
        $fi.Length, $fi.LastWriteTime, $dllSha)
Write-Output ("sha256 file: " + $shaSidecar)
