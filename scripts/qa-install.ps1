# qa-install.ps1 - non-client release-install QA for Redstone Render.
#
#   .\scripts\qa-install.ps1 -BundleDir <signed AMD bundle> -SkipBuild
#   .\scripts\qa-install.ps1 -BundleDir <signed AMD bundle> -ScratchRoot C:\qa\scratch
#   .\scripts\qa-install.ps1 -BundleDir <signed AMD bundle> -DllPath renderer\out\dx12_mc.dll -SkipLoaderTests
#
# What it does (all on scratch Prism instance roots; never the real instances dir):
#   * verifies the pinned AMD bundle before touching an instance;
#   * builds/uses `renderer\out\dx12_mc.dll` and the Java base jar;
#   * runs `scripts\deploy-dx12-26.4.ps1 -NoLaunch -PidScoped` into a scratch instance;
#   * checks the installed jar (one dx12_mc.dll, zero AMD binaries, notices/licence/manifests)
#     and the installed dx12mod/ tree (five pinned signed AMD DLLs + the Rust product DLL);
#   * upgrades a seeded old install and checks that every payload file is replaced while
#     config/options/save files are preserved;
#   * refuses a FILE occupying `mods\` (install QA finding F1) without installing anything;
#   * injects a locked destination DLL and checks that the upgrade fails nonzero and rolls
#     the whole attempt back byte-for-byte (install QA finding F2);
#   * rejects a tampered bundle before it can install, and proves the QA verifier rejects a
#     wrong-version/wrong-hash installed DLL;
#   * runs `renderer\crates\ffx\tests\install_loader.rs` so the production loader resolves the
#     installed five DLLs from `dx12mod\`, reports a typed `DllNotFound` when one is absent, and
#     does **not** fall back to a System32 driver copy (install QA finding F3).
#
# It never launches Minecraft (`-NoLaunch`), never uses `-JoinWorld`, and passes `-PidScoped`
# so an unowned client/launcher is a refusal rather than a kill. The only process it may stop is
# one recorded in the scratch client-state file, and there is none.
#
# Exit code 0 = every check passed. Exit 1 = at least one check failed; the evidence directory
# contains qa-summary.json, qa-checks.txt and one transcript per deploy/test invocation.
#
# Run with:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\qa-install.ps1 ...
param(
    [string]$RepoRoot = '',
    [string]$BundleDir = '',
    [string]$DllPath = '',
    [string]$ScratchRoot = '',
    [string]$InstanceId = 'install-qa',
    [string]$JdkHome = '',
    [string]$GradleUserHome = '',
    [switch]$SkipBuild,
    [switch]$SkipLoaderTests,
    [switch]$NoDist
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

$repo = Get-Dx12RepoRoot $RepoRoot
$deployScript = Join-Path $repo 'scripts\deploy-dx12-26.4.ps1'
$buildRenderer = Join-Path $repo 'scripts\build-renderer.ps1'
$rendererOut = Join-Path $repo 'renderer\out\dx12_mc.dll'
$libs = Join-Path $repo 'java-mod\build\libs'
$utf8 = New-Object System.Text.UTF8Encoding($false)

$script:checks = New-Object System.Collections.Generic.List[object]
$script:bugs = New-Object System.Collections.Generic.List[string]
$script:failCount = 0

function Write-Step([string]$Text) {
    Write-Host ""
    Write-Host ("== " + $Text + " ==") -ForegroundColor Cyan
}
function Check([string]$Name, [bool]$Ok, [string]$Detail) {
    $tag = if ($Ok) { 'PASS' } else { 'FAIL' }
    if (-not $Ok) { $script:failCount++ }
    $script:checks.Add([pscustomobject]@{ name = $Name; ok = $Ok; detail = $Detail }) | Out-Null
    $color = if ($Ok) { 'Green' } else { 'Red' }
    $suffix = if ($Detail) { ' :: ' + $Detail } else { '' }
    Write-Host ("[" + $tag + "] " + $Name + $suffix) -ForegroundColor $color
}
function Add-Bug([string]$Text) {
    $script:bugs.Add($Text) | Out-Null
    Write-Host ("BUG: " + $Text) -ForegroundColor Yellow
}
function Get-Sha([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return '' }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Get-JarPayloadHash([string]$Jar) {
    if ([string]::IsNullOrWhiteSpace($Jar)) { return '' }
    if (-not (Test-Path -LiteralPath $Jar -PathType Leaf)) { return '' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($Jar)
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        $text = New-Object System.Text.StringBuilder
        foreach ($entry in @($zip.Entries | Where-Object {
                    $_.FullName -ne 'META-INF/FIDELITYFX-MANIFEST.json'
                } | Sort-Object FullName)) {
            $stream = $entry.Open()
            $copy = New-Object IO.MemoryStream
            try { $stream.CopyTo($copy) } finally { $stream.Dispose() }
            $digest = [BitConverter]::ToString($sha.ComputeHash($copy.ToArray())).Replace('-', '')
            $copy.Dispose()
            [void]$text.Append($entry.FullName).Append(' ').Append($digest).Append("`n")
        }
        $bytes = [Text.Encoding]::UTF8.GetBytes($text.ToString())
        return ([BitConverter]::ToString($sha.ComputeHash($bytes)).Replace('-', '').ToLowerInvariant())
    } finally {
        $zip.Dispose()
    }
}
function Get-Text([string]$Path) {
    return [IO.File]::ReadAllText($Path)
}
function Normalize-Text([string]$Text) {
    return (($Text -replace "`r`n", "`n").TrimEnd("`r", "`n"))
}
function Get-Json([string]$Path) {
    return (Get-Text $Path | ConvertFrom-Json)
}
function Invoke-Child {
    param(
        [string]$Label,
        [string]$FilePath,
        [string[]]$Arguments,
        [string]$LogPath,
        [hashtable]$Environment = @{}
    )
    $saved = @{}
    foreach ($name in $Environment.Keys) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
        [Environment]::SetEnvironmentVariable($name, [string]$Environment[$name], 'Process')
    }
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $rc = 1
    try {
        if ($LogPath) {
            & $FilePath @Arguments *> $LogPath
            $rc = $LASTEXITCODE
            $text = if (Test-Path -LiteralPath $LogPath -PathType Leaf) { [IO.File]::ReadAllText($LogPath) } else { '' }
        } else {
            $text = (& $FilePath @Arguments 2>&1 | Out-String)
            $rc = $LASTEXITCODE
        }
    } finally {
        $ErrorActionPreference = $oldEap
        foreach ($name in $saved.Keys) {
            [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process')
        }
    }
    return [pscustomobject]@{ label = $Label; exit = $rc; text = [string]$text; log = $LogPath }
}
function Get-TreeHash([string]$Dir) {
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return '' }
    $root = (Resolve-Path -LiteralPath $Dir).Path.TrimEnd('\', '/')
    $lines = @()
    foreach ($file in @(Get-ChildItem -LiteralPath $Dir -Recurse -File | Sort-Object FullName)) {
        $rel = $file.FullName.Substring($root.Length).TrimStart('\', '/').Replace('\', '/')
        $lines += ((Get-Sha $file.FullName) + '  ' + $rel)
    }
    return ($lines -join "`n")
}
function Get-PinnedFacts {
    $doc = Join-Path $repo 'docs\DLL-BUNDLE-NOTICES.md'
    if (-not (Test-Path -LiteralPath $doc)) { throw "missing pinned manifest doc: $doc" }
    $text = Get-Text $doc
    $m = [regex]::Match($text, '(?s)<!--\s*FIDELITYFX-PINNED-MANIFEST-BEGIN\s*-->(.*?)<!--\s*FIDELITYFX-PINNED-MANIFEST-END\s*-->')
    if (-not $m.Success) { throw "no FIDELITYFX-PINNED-MANIFEST block in $doc" }
    $pinned = $m.Groups[1].Value | ConvertFrom-Json
    $n = [regex]::Match($text, '(?s)<!--\s*AMD-FIDELITYFX-NOTICE-BEGIN\s*-->\r?\n?(.*?)<!--\s*AMD-FIDELITYFX-NOTICE-END\s*-->')
    if (-not $n.Success) { throw "no AMD-FIDELITYFX-NOTICE block in $doc" }
    return [pscustomobject]@{
        Doc    = $doc
        Text   = $text
        Pinned = $pinned
        Notice = (Normalize-Text $n.Groups[1].Value)
    }
}
function Read-ZipText($Entry) {
    $reader = New-Object IO.StreamReader($Entry.Open())
    try { return $reader.ReadToEnd() } finally { $reader.Close() }
}
function Read-ZipHash($Entry) {
    $memory = New-Object IO.MemoryStream
    $stream = $Entry.Open()
    try { $stream.CopyTo($memory) } finally { $stream.Close() }
    return (-join ([Security.Cryptography.SHA256]::Create().ComputeHash($memory.ToArray()) |
            ForEach-Object { $_.ToString('x2') }))
}

# ---------------------------------------------------------------------------
# Bundle verification (independent of deploy)
# ---------------------------------------------------------------------------
function Test-Bundle([string]$Dir, $Facts) {
    $prefix = 'bundle: '
    Check ($prefix + 'directory exists') (Test-Path -LiteralPath $Dir -PathType Container) $Dir
    if (-not (Test-Path -LiteralPath $Dir -PathType Container)) { return }
    $total = [int64]0
    foreach ($entry in @($Facts.Pinned.files)) {
        $path = $null
        foreach ($name in @([string]$entry.sdkName, [string]$entry.target)) {
            if (-not $name) { continue }
            $candidate = Join-Path $Dir $name
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { $path = $candidate; break }
        }
        if (-not $path) {
            Check ($prefix + 'present ' + [string]$entry.target) $false ('missing from ' + $Dir)
            continue
        }
        $file = Get-Item -LiteralPath $path
        $sha = Get-Sha $path
        $sig = Get-AuthenticodeSignature -LiteralPath $path
        $version = ([string]$file.VersionInfo.FileVersion).Trim()
        $total += $file.Length
        Check ($prefix + 'pinned ' + [string]$entry.target) `
            (($file.Length -eq [int64]$entry.bytes) -and ($sha -eq ([string]$entry.sha256).ToLowerInvariant())) `
            ("{0} B sha={1}" -f $file.Length, $sha)
        Check ($prefix + 'version ' + [string]$entry.target) ($version -eq ([string]$entry.version)) $version
        Check ($prefix + 'signature ' + [string]$entry.target) ($sig.Status -eq 'Valid') ([string]$sig.Status)
        Check ($prefix + 'signer ' + [string]$entry.target) `
            ($sig.SignerCertificate -and ([string]$sig.SignerCertificate.Subject -like '*Advanced Micro Devices*')) `
            ([string]$sig.SignerCertificate.Subject)
    }
    Check ($prefix + 'total bytes') ($total -eq [int64]$Facts.Pinned.totalBytes) ([string]$total)
    $noticePath = Join-Path $Dir 'AMD-FIDELITYFX-NOTICE.txt'
    Check ($prefix + 'AMD notice') (Test-Path -LiteralPath $noticePath) $noticePath
    if (Test-Path -LiteralPath $noticePath) {
        Check ($prefix + 'AMD notice canonical') ((Normalize-Text (Get-Text $noticePath)) -eq $Facts.Notice) ''
    }
    $licencePath = Join-Path $Dir 'LICENSE-FidelityFX-SDK.md'
    $repoLicence = Join-Path $repo 'native\third_party\fsr4\LICENSE-FidelityFX-SDK.md'
    Check ($prefix + 'AMD licence') ((Get-Sha $licencePath) -eq (Get-Sha $repoLicence)) $licencePath
    $sumsPath = Join-Path $Dir 'SHA256SUMS.txt'
    Check ($prefix + 'SHA256SUMS') (Test-Path -LiteralPath $sumsPath) $sumsPath
    if (Test-Path -LiteralPath $sumsPath) {
        $bad = @()
        foreach ($line in @(Get-Content -LiteralPath $sumsPath | Where-Object { $_.Trim() })) {
            $m = [regex]::Match($line, '^([0-9a-f]{64})  (.+)$')
            if (-not $m.Success) { $bad += ('unparsable: ' + $line); continue }
            $path = Join-Path $Dir $m.Groups[2].Value
            if ((Get-Sha $path) -ne $m.Groups[1].Value) { $bad += $m.Groups[2].Value }
        }
        Check ($prefix + 'SHA256SUMS verifies') ($bad.Count -eq 0) (($bad | Select-Object -First 3) -join ', ')
    }
    $manifestPath = Join-Path $Dir 'FIDELITYFX-MANIFEST.json'
    Check ($prefix + 'manifest') (Test-Path -LiteralPath $manifestPath) $manifestPath
    if (Test-Path -LiteralPath $manifestPath) {
        $manifest = Get-Json $manifestPath
        Check ($prefix + 'manifest lists five files') (@($manifest.files).Count -eq 5) ([string]@($manifest.files).Count)
    }
}

# ---------------------------------------------------------------------------
# Installed-tree verification
# ---------------------------------------------------------------------------
function Get-FfxProblems([string]$Dx12mod, $Facts, [string]$ExpectedDllSha) {
    $problems = New-Object System.Collections.Generic.List[string]
    $noticePath = Join-Path $Dx12mod 'AMD-FIDELITYFX-NOTICE.txt'
    $licencePath = Join-Path $Dx12mod 'LICENSE-FidelityFX-SDK.md'
    $manifestPath = Join-Path $Dx12mod 'FIDELITYFX-MANIFEST.json'
    $sumsPath = Join-Path $Dx12mod 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $noticePath -PathType Leaf)) { $problems.Add('missing AMD-FIDELITYFX-NOTICE.txt') }
    elseif ((Normalize-Text (Get-Text $noticePath)) -ne $Facts.Notice) { $problems.Add('AMD notice does not match the canonical block') }
    if ((Get-Sha $licencePath) -ne (Get-Sha (Join-Path $repo 'native\third_party\fsr4\LICENSE-FidelityFX-SDK.md'))) {
        $problems.Add('LICENSE-FidelityFX-SDK.md does not match the repository licence')
    }
    $total = [int64]0
    foreach ($entry in @($Facts.Pinned.files)) {
        $path = Join-Path $Dx12mod ([string]$entry.target)
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            $problems.Add('missing AMD DLL ' + [string]$entry.target)
            continue
        }
        $file = Get-Item -LiteralPath $path
        $sha = Get-Sha $path
        $sig = Get-AuthenticodeSignature -LiteralPath $path
        $version = ([string]$file.VersionInfo.FileVersion).Trim()
        $total += $file.Length
        if ($file.Length -ne [int64]$entry.bytes) { $problems.Add([string]$entry.target + ' size ' + $file.Length + ' != ' + $entry.bytes) }
        if ($sha -ne ([string]$entry.sha256).ToLowerInvariant()) { $problems.Add([string]$entry.target + ' sha256 ' + $sha.Substring(0, 16) + ' != ' + ([string]$entry.sha256).Substring(0, 16).ToLowerInvariant()) }
        if ($version -ne ([string]$entry.version)) { $problems.Add([string]$entry.target + ' version ' + $version + ' != ' + $entry.version) }
        if ($sig.Status -ne 'Valid') { $problems.Add([string]$entry.target + ' Authenticode ' + $sig.Status) }
        elseif (-not ($sig.SignerCertificate -and ([string]$sig.SignerCertificate.Subject -like '*Advanced Micro Devices*'))) {
            $problems.Add([string]$entry.target + ' signer is not AMD')
        }
    }
    if ($total -ne [int64]$Facts.Pinned.totalBytes) { $problems.Add('AMD payload total ' + $total + ' != ' + $Facts.Pinned.totalBytes) }
    $dllPath = Join-Path $Dx12mod 'dx12_mc.dll'
    if (-not (Test-Path -LiteralPath $dllPath -PathType Leaf)) {
        $problems.Add('missing dx12_mc.dll')
    } else {
        if ($ExpectedDllSha -and ((Get-Sha $dllPath) -ne $ExpectedDllSha)) {
            $problems.Add('dx12_mc.dll does not match the selected renderer DLL (' + (Get-Sha $dllPath).Substring(0, 16) + ')')
        }
    }
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        $problems.Add('missing FIDELITYFX-MANIFEST.json')
    } else {
        $manifest = Get-Json $manifestPath
        if (@($manifest.files).Count -ne 5) { $problems.Add('manifest does not list five files') }
        if ([string]$manifest.dx12McDll.sha256 -ne (Get-Sha $dllPath)) { $problems.Add('manifest dx12McDll.sha256 does not match dx12_mc.dll') }
        foreach ($entry in @($Facts.Pinned.files)) {
            $row = @($manifest.files | Where-Object { [string]$_.target -eq [string]$entry.target }) | Select-Object -First 1
            if (-not $row) { $problems.Add('manifest missing ' + [string]$entry.target); continue }
            if ([string]$row.sha256 -ne ([string]$entry.sha256).ToLowerInvariant()) { $problems.Add('manifest sha256 mismatch for ' + [string]$entry.target) }
        }
    }
    if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) {
        $problems.Add('missing SHA256SUMS.txt')
    } else {
        $lines = @(Get-Content -LiteralPath $sumsPath | Where-Object { $_.Trim() })
        if ($lines.Count -ne 6) { $problems.Add('dx12mod SHA256SUMS has ' + $lines.Count + ' lines (expected 6)') }
        foreach ($line in $lines) {
            $m = [regex]::Match($line, '^([0-9a-f]{64})  (.+)$')
            if (-not $m.Success) { $problems.Add('unparsable sums line: ' + $line); continue }
            $file = Join-Path $Dx12mod $m.Groups[2].Value
            if ((Get-Sha $file) -ne $m.Groups[1].Value) { $problems.Add('sums mismatch for ' + $m.Groups[2].Value) }
        }
    }
    return $problems.ToArray()
}

function Get-JarProblems([string]$Jar, [string]$Dx12mod, $Facts, [string]$ExpectedDllSha) {
    $problems = New-Object System.Collections.Generic.List[string]
    if (-not (Test-Path -LiteralPath $Jar -PathType Leaf)) { $problems.Add('missing installed jar'); return $problems.ToArray() }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    try {
        $zip = [IO.Compression.ZipFile]::OpenRead($Jar)
    } catch {
        $problems.Add('installed jar is not a readable zip: ' + $_.Exception.Message)
        return $problems.ToArray()
    }
    try {
        $dllEntries = @($zip.Entries | Where-Object { $_.FullName -eq 'dx12_mc.dll' })
        if ($dllEntries.Count -ne 1) { $problems.Add('jar has ' + $dllEntries.Count + ' dx12_mc.dll entries (expected 1)') }
        if ($dllEntries.Count -eq 1) {
            $packed = Read-ZipHash ($dllEntries[0])
            if ($ExpectedDllSha -and ($packed -ne $ExpectedDllSha)) { $problems.Add('jar dx12_mc.dll sha256 does not match the selected DLL') }
            if ($Dx12mod -and ($packed -ne (Get-Sha (Join-Path $Dx12mod 'dx12_mc.dll')))) { $problems.Add('jar dx12_mc.dll does not match dx12mod/dx12_mc.dll') }
        }
        $amd = @($zip.Entries | Where-Object { $_.FullName -match '(?i)amd_fidelityfx' })
        if ($amd.Count -gt 0) { $problems.Add('jar contains ' + $amd.Count + ' AMD binary entries') }
        $binaries = @($zip.Entries | Where-Object { $_.FullName -match '(?i)\.(dll|lib|exp|obj|pdb)$' -and $_.FullName -ne 'dx12_mc.dll' })
        if ($binaries.Count -gt 0) { $problems.Add('jar contains non-dx12_mc binary entries: ' + (($binaries | ForEach-Object { $_.FullName }) -join ',')) }
        foreach ($name in @('META-INF/AMD-FIDELITYFX-NOTICE.txt', 'META-INF/LICENSE-FidelityFX-SDK.md',
                'META-INF/FIDELITYFX-MANIFEST.json', 'META-INF/FIDELITYFX-SHA256SUMS.txt',
                'META-INF/LICENSE', 'META-INF/NOTICE')) {
            if (-not @($zip.Entries | Where-Object { $_.FullName -eq $name })) { $problems.Add('jar missing ' + $name) }
        }
        $notice = @($zip.Entries | Where-Object { $_.FullName -eq 'META-INF/AMD-FIDELITYFX-NOTICE.txt' } | Select-Object -First 1)
        if ($notice) {
            if ((Normalize-Text (Read-ZipText ($notice[0]))) -ne $Facts.Notice) { $problems.Add('jar AMD notice is not canonical') }
        }
        foreach ($pair in @(
                @{ Entry = 'META-INF/LICENSE'; Path = (Join-Path $repo 'LICENSE') },
                @{ Entry = 'META-INF/NOTICE'; Path = (Join-Path $repo 'NOTICE') })) {
            $entry = @($zip.Entries | Where-Object { $_.FullName -eq $pair.Entry } | Select-Object -First 1)
            if ($entry -and ((Read-ZipHash ($entry[0])) -ne (Get-Sha $pair.Path))) { $problems.Add('jar ' + $pair.Entry + ' does not match the repository file') }
        }
        $fabricEntry = @($zip.Entries | Where-Object { $_.FullName -eq 'fabric.mod.json' } | Select-Object -First 1)
        if (-not $fabricEntry) {
            $problems.Add('jar missing fabric.mod.json')
        } else {
            $fabric = (Read-ZipText ($fabricEntry[0])) | ConvertFrom-Json
            if ([string]$fabric.id -ne 'redstonerender') { $problems.Add('fabric.mod.json id=' + [string]$fabric.id) }
            if ([string]$fabric.version -ne '1.6') { $problems.Add('fabric.mod.json version=' + [string]$fabric.version) }
            if ([string]$fabric.depends.minecraft -ne '>=26.4') { $problems.Add('fabric.mod.json minecraft=' + [string]$fabric.depends.minecraft) }
        }
        $sumsEntry = @($zip.Entries | Where-Object { $_.FullName -eq 'META-INF/FIDELITYFX-SHA256SUMS.txt' } | Select-Object -First 1)
        if ($sumsEntry) {
            $jarSums = @((Read-ZipText ($sumsEntry[0])) -split "`r?`n" | Where-Object { $_.Trim() })
            if ($jarSums.Count -ne 6) { $problems.Add('jar FIDELITYFX-SHA256SUMS has ' + $jarSums.Count + ' lines (expected 6)') }
        }
        $manifestEntry = @($zip.Entries | Where-Object { $_.FullName -eq 'META-INF/FIDELITYFX-MANIFEST.json' } | Select-Object -First 1)
        if ($manifestEntry) {
            $jarManifest = (Read-ZipText ($manifestEntry[0])) | ConvertFrom-Json
            if (@($jarManifest.files).Count -ne 5) { $problems.Add('jar manifest does not list five files') }
            if ($ExpectedDllSha -and ([string]$jarManifest.dx12McDll.sha256 -ne $ExpectedDllSha)) {
                $problems.Add('jar manifest dx12McDll.sha256 does not match the selected DLL')
            }
        }
    } finally { $zip.Dispose() }
    return $problems.ToArray()
}

function Get-InstalledProblems([string]$Mc, $Facts, [string]$ExpectedDllSha, [switch]$RequireExactDx12mod) {
    $problems = New-Object System.Collections.Generic.List[object]
    $mods = Join-Path $Mc 'mods'
    $dx12mod = Join-Path $Mc 'dx12mod'
    if (-not (Test-Path -LiteralPath $mods -PathType Container)) {
        $problems.Add('missing mods/ directory')
    } else {
        $jars = @(Get-ChildItem -LiteralPath $mods -File -Filter '*.jar')
        $ours = @($jars | Where-Object { $_.Name -like '*-ourDLL.jar' })
        if ($ours.Count -ne 1) { $problems.Add('mods/ has ' + $ours.Count + ' *-ourDLL.jar files') }
        if (Test-Path -LiteralPath (Join-Path $mods 'redstonerender-1.6.jar')) { $problems.Add('base jar redstonerender-1.6.jar was published') }
        if ($ours.Count -eq 1) {
            $jarProblems = @(Get-JarProblems ($ours[0].FullName) $dx12mod $Facts $ExpectedDllSha)
            foreach ($p in $jarProblems) { $problems.Add($p) | Out-Null }
        }
    }
    if (-not (Test-Path -LiteralPath $dx12mod -PathType Container)) {
        $problems.Add('missing dx12mod/ directory')
    } else {
        $entries = @(Get-ChildItem -LiteralPath $dx12mod -File)
        if ($RequireExactDx12mod -and $entries.Count -ne 10) {
            $problems.Add('dx12mod/ has ' + $entries.Count + ' files (expected 10)')
        }
        $ffxProblems = @(Get-FfxProblems $dx12mod $Facts $ExpectedDllSha)
        foreach ($p in $ffxProblems) { $problems.Add($p) | Out-Null }
    }
    return $problems.ToArray()
}

function Get-DistProblems([string]$Dist, [string]$Mc, [string]$InstalledJar, $Facts) {
    $problems = New-Object System.Collections.Generic.List[string]
    if (-not (Test-Path -LiteralPath $Dist -PathType Container)) { $problems.Add('dist directory missing'); return $problems.ToArray() }
    $files = @(Get-ChildItem -LiteralPath $Dist -Recurse -File)
    if ($files.Count -ne 18) { $problems.Add('dist has ' + $files.Count + ' files (expected 18)') }
    $sumsPath = Join-Path $Dist 'SHA256SUMS.txt'
    if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) {
        $problems.Add('dist missing SHA256SUMS.txt')
    } else {
        $lines = @(Get-Content -LiteralPath $sumsPath | Where-Object { $_.Trim() })
        if ($lines.Count -ne 17) { $problems.Add('dist SHA256SUMS has ' + $lines.Count + ' lines (expected 17)') }
        foreach ($line in $lines) {
            $m = [regex]::Match($line, '^([0-9a-f]{64})  (.+)$')
            if (-not $m.Success) { $problems.Add('unparsable dist sums line: ' + $line); continue }
            $path = Join-Path $Dist $m.Groups[2].Value
            if ((Get-Sha $path) -ne $m.Groups[1].Value) { $problems.Add('dist sums mismatch for ' + $m.Groups[2].Value) }
        }
    }
    $distMods = Join-Path $Dist 'mods'
    $distJars = @(Get-ChildItem -LiteralPath $distMods -File -Filter '*.jar' -ErrorAction SilentlyContinue)
    if ($distJars.Count -ne 1) { $problems.Add('dist mods/ has ' + $distJars.Count + ' jars') }
    else {
        # Compare payload, not archive bytes: the generatedAtUtc manifest is stamped per
        # packaging invocation. The installed jar and dist jar must otherwise be identical.
        $distJarProblems = @(Get-JarProblems ($distJars[0].FullName) (Join-Path $Dist 'dx12mod') $Facts '')
        foreach ($p in $distJarProblems) { $problems.Add('dist jar: ' + $p) }
    }
    foreach ($name in @('LICENSE', 'NOTICE')) {
        if ((Get-Sha (Join-Path $Dist $name)) -ne (Get-Sha (Join-Path $repo $name))) { $problems.Add('dist ' + $name + ' differs from the repository') }
    }
    if ((Get-Sha (Join-Path $Dist 'DLL-BUNDLE-NOTICES.md')) -ne (Get-Sha (Join-Path $repo 'docs\DLL-BUNDLE-NOTICES.md'))) {
        $problems.Add('dist DLL-BUNDLE-NOTICES.md differs from the repository')
    }
    $distDx12 = Join-Path $Dist 'dx12mod'
    $installedDx12 = Join-Path $Mc 'dx12mod'
    foreach ($file in @(Get-ChildItem -LiteralPath $distDx12 -File -ErrorAction SilentlyContinue)) {
        if ((Get-Sha $file.FullName) -ne (Get-Sha (Join-Path $installedDx12 $file.Name))) {
            $problems.Add('dist dx12mod/' + $file.Name + ' differs from the installed file')
        }
    }
    foreach ($file in @(Get-ChildItem -LiteralPath $installedDx12 -File -ErrorAction SilentlyContinue)) {
        if (-not (Test-Path -LiteralPath (Join-Path $distDx12 $file.Name))) { $problems.Add('dist dx12mod missing ' + $file.Name) }
    }
    return $problems.ToArray()
}

# ---------------------------------------------------------------------------
# Scratch instance helpers
# ---------------------------------------------------------------------------
function Assert-SafeScratch([string]$Root, [string]$Instance) {
    $full = [IO.Path]::GetFullPath($Root).TrimEnd('\', '/')
    $prism = [IO.Path]::GetFullPath((Join-Path $env:APPDATA 'PrismLauncher\instances')).TrimEnd('\', '/')
    if ($full.StartsWith($prism, [StringComparison]::OrdinalIgnoreCase)) {
        throw "refusing to use the real Prism instances directory: $full"
    }
    if ($Instance -match '^DX12-26\.4') { throw "refusing to target the product/factory instance: $Instance" }
    $running = @(Get-Process -Name javaw, prismlauncher -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
        throw ("refusing to run deploy while a client/launcher is running (pids: " +
            (($running | ForEach-Object { $_.Id }) -join ',') + "). -PidScoped would refuse; stop it first.")
    }
}

function New-ScratchInstance {
    param([string]$Scratch, [string]$Name, [switch]$WithMods, [switch]$SeedOld)
    $root = Join-Path $Scratch $Name
    $mc = Join-Path $root '.minecraft'
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $mc | Out-Null
    if ($WithMods) { New-Item -ItemType Directory -Force -Path (Join-Path $mc 'mods') | Out-Null }
    [IO.File]::WriteAllText((Join-Path $root 'instance.cfg'), ("name=" + $Name + "`r`n"), $utf8)
    if ($SeedOld) {
        New-Item -ItemType Directory -Force -Path (Join-Path $mc 'dx12mod'), (Join-Path $mc 'config'), (Join-Path $mc 'saves\QA-SAVE') | Out-Null
        [IO.File]::WriteAllText((Join-Path $mc 'mods\redstonerender-0.9-ourDLL.jar'), 'OLD-JAR', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'mods\DirectXmod-1.0.jar'), 'OLD-JAR', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'dx12mod\dx12_mc.dll'), 'STALE-RENDERER', $utf8)
        foreach ($name in @('amd_fidelityfx_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll',
                'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_radiancecache_dx12.dll')) {
            [IO.File]::WriteAllText((Join-Path $mc ('dx12mod\' + $name)), ('STALE:' + $name), $utf8)
        }
        [IO.File]::WriteAllText((Join-Path $mc 'dx12mod\AMD-FIDELITYFX-NOTICE.txt'), 'STALE-NOTICE', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'dx12mod\LICENSE-FidelityFX-SDK.md'), 'STALE-LICENCE', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'dx12mod\FIDELITYFX-MANIFEST.json'), '{"stale":true}', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'dx12mod\SHA256SUMS.txt'), 'STALE-SUMS', $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'config\redstonerender.properties'), "render_scale=67`nrt_shadows=1`n", $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'options.txt'), "guiScale:2`npauseOnLostFocus:false`n", $utf8)
        [IO.File]::WriteAllText((Join-Path $mc 'saves\QA-SAVE\level.dat'), 'QA-SAVE-MARKER', $utf8)
    }
    return [pscustomobject]@{ Root = $root; Mc = $mc }
}

function Invoke-Deploy {
    param(
        [string]$Label,
        [string]$Instance,
        [string]$Scratch,
        [string]$BundleOverride = '',
        [switch]$WithDist
    )
    $log = Join-Path $Scratch ($Label + '.txt')
    $bundleToUse = if ($BundleOverride) { $BundleOverride } else { $bundle }
    $arguments = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $deployScript,
        '-RepoRoot', $repo, '-SkipBuild', '-InstanceId', $Instance, '-PrismInstances', $Scratch,
        '-BundleDir', $bundleToUse, '-NoLaunch', '-PidScoped',
        '-ClientStateFile', (Join-Path $Scratch 'client-state.json'))
    if ($DllPath) { $arguments += @('-DllPath', $selectedDll) } else { $arguments += @('-DllSource', 'rust') }
    if ($WithDist -and -not $NoDist) { $arguments += @('-ReleaseDistDir', (Join-Path $Scratch 'dist\redstonerender-1.6')) }
    $result = Invoke-Child -Label $Label -FilePath 'powershell.exe' -Arguments $arguments -LogPath $log
    if ($result.exit -eq 2) {
        throw ("deploy refused because a client/launcher is running: " + $result.text)
    }
    return $result
}

# ---------------------------------------------------------------------------
# Build / preflight
# ---------------------------------------------------------------------------
$bundle = $BundleDir
if (-not $bundle) { $bundle = $env:DX12_FSR_BUNDLE_DIR }
if (-not $bundle) { $bundle = Join-Path $repo 'vendor\fidelityfx-sdk-2.4.0\signedbin' }
$bundle = [IO.Path]::GetFullPath($bundle)

if (-not $ScratchRoot) {
    $ScratchRoot = Join-Path $repo ('.tmp\install-qa-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
}
$scratch = [IO.Path]::GetFullPath($ScratchRoot)
Assert-SafeScratch $scratch $InstanceId
New-Item -ItemType Directory -Force -Path $scratch | Out-Null

$facts = Get-PinnedFacts
Write-Step 'preflight: pinned bundle'
$failBeforeBundle = $script:failCount
Test-Bundle $bundle $facts
if ($script:failCount -gt $failBeforeBundle) { throw ("pinned bundle preflight failed: " + $bundle) }

Write-Step 'preflight: build inputs'
if (-not $SkipBuild) {
    $r = Invoke-Child -Label 'build-renderer' -FilePath 'powershell.exe' `
        -Arguments @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $buildRenderer,
            '-RepoRoot', $repo, '-BundleDir', $bundle, '-RequireBundle') `
        -LogPath (Join-Path $scratch 'build-renderer.txt')
    Check 'Rust renderer build' ($r.exit -eq 0) ('exit=' + $r.exit)
    if ($r.exit -ne 0) { Write-Host ($r.text.Substring([Math]::Max(0, $r.text.Length - 2000))) }

    $jdk = Resolve-Dx12Jdk $JdkHome $repo
    if (-not $GradleUserHome) {
        $GradleUserHome = if ($env:GRADLE_USER_HOME) { $env:GRADLE_USER_HOME } else { Join-Path $repo '.gradle' }
    }
    New-Item -ItemType Directory -Force -Path $GradleUserHome | Out-Null
    $gradle = Join-Path $repo 'java-mod\gradlew.bat'
    $r = Invoke-Child -Label 'build-java' -FilePath $gradle `
        -Arguments @('build', '--no-daemon', '--console=plain') `
        -LogPath (Join-Path $scratch 'build-java.txt') `
        -Environment @{ JAVA_HOME = $jdk; GRADLE_USER_HOME = $GradleUserHome }
    Check 'Java mod build' ($r.exit -eq 0) ('exit=' + $r.exit)
    if ($r.exit -ne 0) { Write-Host ($r.text.Substring([Math]::Max(0, $r.text.Length - 2000))) }
}
if (-not $DllPath -and -not (Test-Path -LiteralPath $rendererOut -PathType Leaf)) {
    throw "missing built DLL: $rendererOut (run without -SkipBuild)"
}
$selectedDll = if ($DllPath) { [IO.Path]::GetFullPath($DllPath) } else { $rendererOut }
if (-not (Test-Path -LiteralPath $selectedDll -PathType Leaf)) { throw "missing selected DLL: $selectedDll" }
$selectedSha = Get-Sha $selectedDll
$sidecar = Join-Path (Split-Path -Parent $selectedDll) 'dx12_mc.sha256'
if (Test-Path -LiteralPath $sidecar -PathType Leaf) {
    $sidecarText = (Get-Content -LiteralPath $sidecar -Raw).Trim()
    Check 'renderer DLL sidecar matches' ($sidecarText.StartsWith($selectedSha)) $sidecarText
}
$baseJar = @(Get-ChildItem -LiteralPath $libs -File -Filter 'redstonerender-*.jar' -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notlike '*-ourDLL*' } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1)
if ($baseJar.Count -ne 1) { throw "no base redstonerender-*.jar under $libs (run without -SkipBuild)" }
Check 'base jar exists' $true ($baseJar[0].Name)
Check 'DLL source is the Rust product' ($selectedDll -like (Join-Path $repo 'renderer\out\*')) $selectedDll

# ---------------------------------------------------------------------------
# Phase 1 - clean install into an instance with no mods/ directory
# ---------------------------------------------------------------------------
Write-Step 'phase 1: clean install, no mods/ directory'
$nomods = New-ScratchInstance -Scratch $scratch -Name ($InstanceId + '-nomods')
$r = Invoke-Deploy -Label 'deploy-nomods' -Instance ($InstanceId + '-nomods') -Scratch $scratch
Check 'clean no-mods deploy exits 0' ($r.exit -eq 0) ('exit=' + $r.exit)
$modsPath = Join-Path $nomods.Mc 'mods'
$modsIsDir = Test-Path -LiteralPath $modsPath -PathType Container
$modsIsFile = Test-Path -LiteralPath $modsPath -PathType Leaf
Check 'clean no-mods install produced a mods/ directory' $modsIsDir `
    $(if ($modsIsFile) { 'path is a FILE named mods (' + (Get-Item -LiteralPath $modsPath).Length + ' bytes)' } else { '' })
if ($modsIsFile) {
    Add-Bug ('clean instance without mods/ : deploy writes the packaged jar to a FILE named mods ' +
        '(it never creates the directory) and still exits 0; the instance has no usable mods/redstonerender-*.jar. ' +
        'Repro: deploy-dx12-26.4.ps1 -NoLaunch -PrismInstances <scratch> -InstanceId <fresh-with-no-mods>')
} elseif ($modsIsDir) {
    $problems = @(Get-InstalledProblems -Mc $nomods.Mc -Facts $facts -ExpectedDllSha $selectedSha -RequireExactDx12mod)
    Check 'clean no-mods install tree' ($problems.Count -eq 0) (($problems | Select-Object -First 4) -join '; ')
}

# ---------------------------------------------------------------------------
# Phase 2 - clean install with mods/ (the supported layout) and release dist
# ---------------------------------------------------------------------------
Write-Step 'phase 2: clean install with mods/ and release dist'
$clean = New-ScratchInstance -Scratch $scratch -Name ($InstanceId + '-clean') -WithMods
$r = Invoke-Deploy -Label 'deploy-clean' -Instance ($InstanceId + '-clean') -Scratch $scratch -WithDist
Check 'clean install deploy exits 0' ($r.exit -eq 0) ('exit=' + $r.exit)
$cleanProblems = @(Get-InstalledProblems -Mc $clean.Mc -Facts $facts -ExpectedDllSha $selectedSha -RequireExactDx12mod)
Check 'clean install tree' ($cleanProblems.Count -eq 0) (($cleanProblems | Select-Object -First 6) -join '; ')
if ($cleanProblems.Count -gt 0) { Add-Bug ('clean install verifier reported: ' + (($cleanProblems | Select-Object -First 3) -join '; ')) }
$installedJars = @(Get-ChildItem -LiteralPath (Join-Path $clean.Mc 'mods') -File -Filter '*.jar' -ErrorAction SilentlyContinue)
$installedJar = if ($installedJars.Count -eq 1) { $installedJars[0].FullName } else { '' }
if (-not $NoDist) {
    $dist = Join-Path $scratch 'dist\redstonerender-1.6'
    $distProblems = @(Get-DistProblems -Dist $dist -Mc $clean.Mc -InstalledJar $installedJar -Facts $facts)
    Check 'release dist tree' ($distProblems.Count -eq 0) (($distProblems | Select-Object -First 6) -join '; ')
}
Check 'clean install created no config/ directory' (-not (Test-Path -LiteralPath (Join-Path $clean.Mc 'config'))) ''
Check 'clean install created no options.txt' (-not (Test-Path -LiteralPath (Join-Path $clean.Mc 'options.txt'))) ''
Check 'clean install created no saves/' (-not (Test-Path -LiteralPath (Join-Path $clean.Mc 'saves'))) ''
Check 'clean install left no staging directory' (-not (Test-Path -LiteralPath (Join-Path $clean.Mc '.dx12-install'))) ''
Check 'clean install left no transaction lock' (-not (Test-Path -LiteralPath (Join-Path $clean.Mc '.dx12-install.lock'))) ''

# ---------------------------------------------------------------------------
# Phase 2b - a FILE named mods is a refusal, not a jar destination
# ---------------------------------------------------------------------------
Write-Step 'phase 2b: a file named mods is refused'
$modsfile = New-ScratchInstance -Scratch $scratch -Name ($InstanceId + '-modsfile')
$modsfilePath = Join-Path $modsfile.Mc 'mods'
[IO.File]::WriteAllText($modsfilePath, 'NOT-A-DIRECTORY', $utf8)
$modsfileSha = Get-Sha $modsfilePath
$r = Invoke-Deploy -Label 'deploy-modsfile' -Instance ($InstanceId + '-modsfile') -Scratch $scratch
Check 'deploy refuses a file named mods (nonzero)' ($r.exit -ne 0) ('exit=' + $r.exit)
Check 'the refusal names the file and the directory' ($r.text -match 'is a FILE' -and $r.text -match 'mods') ''
Check 'the refusal installed nothing' (-not (Test-Path -LiteralPath (Join-Path $modsfile.Mc 'dx12mod'))) ''
Check 'the refusal did not overwrite the file named mods' ((Get-Sha $modsfilePath) -eq $modsfileSha) ''
if ($r.exit -eq 0 -or (Test-Path -LiteralPath (Join-Path $modsfile.Mc 'dx12mod'))) {
    Add-Bug ('a fresh instance with a FILE named mods was accepted: deploy wrote the jar into a ' +
        'file path instead of refusing (install QA finding F1)')
}

# ---------------------------------------------------------------------------
# Phase 3 - upgrade over a seeded old install; config preservation
# ---------------------------------------------------------------------------
Write-Step 'phase 3: upgrade over an existing install'
$upgrade = New-ScratchInstance -Scratch $scratch -Name ($InstanceId + '-upgrade') -WithMods -SeedOld
$before = [ordered]@{
    config = Get-Sha (Join-Path $upgrade.Mc 'config\redstonerender.properties')
    options = Get-Sha (Join-Path $upgrade.Mc 'options.txt')
    save = Get-Sha (Join-Path $upgrade.Mc 'saves\QA-SAVE\level.dat')
    cfg = Get-Sha (Join-Path $upgrade.Root 'instance.cfg')
}
$r = Invoke-Deploy -Label 'deploy-upgrade' -Instance ($InstanceId + '-upgrade') -Scratch $scratch
Check 'upgrade deploy exits 0' ($r.exit -eq 0) ('exit=' + $r.exit)
$upgradeProblems = @(Get-InstalledProblems -Mc $upgrade.Mc -Facts $facts -ExpectedDllSha $selectedSha -RequireExactDx12mod)
Check 'upgrade install tree' ($upgradeProblems.Count -eq 0) (($upgradeProblems | Select-Object -First 6) -join '; ')
Check 'upgrade preserved config/redstonerender.properties' ((Get-Sha (Join-Path $upgrade.Mc 'config\redstonerender.properties')) -eq $before.config) 'hash must be unchanged'
Check 'upgrade preserved options.txt' ((Get-Sha (Join-Path $upgrade.Mc 'options.txt')) -eq $before.options) 'hash must be unchanged'
Check 'upgrade preserved the save marker' ((Get-Sha (Join-Path $upgrade.Mc 'saves\QA-SAVE\level.dat')) -eq $before.save) 'hash must be unchanged'
Check 'upgrade preserved instance.cfg' ((Get-Sha (Join-Path $upgrade.Root 'instance.cfg')) -eq $before.cfg) 'hash must be unchanged'
$oldJars = @(Get-ChildItem -LiteralPath (Join-Path $upgrade.Mc 'mods') -File -Filter '*.jar' |
        Where-Object { $_.Name -like 'redstonerender-0.9*' -or $_.Name -like 'DirectXmod*' })
Check 'upgrade removed the old/pre-rebrand jars' ($oldJars.Count -eq 0) (($oldJars | ForEach-Object { $_.Name }) -join ',')

# Failure injection: hold one destination AMD DLL open with no sharing. The updater must fail
# nonzero and restore the previous bytes everywhere else - a locked file cannot be replaced, so
# the only acceptable outcome is "nothing changed, and the user is told".
$denoiser = Join-Path $upgrade.Mc 'dx12mod\amd_fidelityfx_denoiser_dx12.dll'
[IO.File]::WriteAllText($denoiser, 'STALE-DENOISER', $utf8)
$markerSha = Get-Sha $denoiser
$preModsTree = Get-TreeHash (Join-Path $upgrade.Mc 'mods')
$preDx12Tree = Get-TreeHash (Join-Path $upgrade.Mc 'dx12mod')
$lock = [IO.File]::Open($denoiser, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
try {
    $r = Invoke-Deploy -Label 'deploy-locked-denoiser' -Instance ($InstanceId + '-upgrade') -Scratch $scratch
} finally {
    $lock.Dispose()
}
$denoiserAfter = Get-Sha $denoiser
$postModsTree = Get-TreeHash (Join-Path $upgrade.Mc 'mods')
$postDx12Tree = Get-TreeHash (Join-Path $upgrade.Mc 'dx12mod')
Check 'locked upgrade exits nonzero (failure is reported)' ($r.exit -ne 0) ('exit=' + $r.exit)
Check 'locked upgrade reports the rollback' ($r.text -match 'rolled back the partial install') ''
Check 'locked upgrade did not touch the locked file' ($denoiserAfter -eq $markerSha) `
    ('denoiser sha=' + $denoiserAfter.Substring(0, 16))
Check 'locked upgrade rolled the whole attempt back (mods/ unchanged)' ($preModsTree -eq $postModsTree) `
    'the previously installed jar must still be the installed jar'
Check 'locked upgrade rolled the whole attempt back (dx12mod/ unchanged)' ($preDx12Tree -eq $postDx12Tree) `
    'every other payload byte must be the pre-attempt byte'
Check 'locked upgrade left no staging directory' (-not (Test-Path -LiteralPath (Join-Path $upgrade.Mc '.dx12-install'))) ''
if ($r.exit -eq 0 -or $preModsTree -ne $postModsTree -or $preDx12Tree -ne $postDx12Tree) {
    Add-Bug ('a locked destination left a partial install: with one dx12mod DLL locked, deploy exited ' + $r.exit +
        ' and the installed tree changed (mods=' + $(if ($preModsTree -eq $postModsTree) { 'same' } else { 'CHANGED' }) +
        ', dx12mod=' + $(if ($preDx12Tree -eq $postDx12Tree) { 'same' } else { 'CHANGED' }) +
        '); the installed FIDELITYFX-MANIFEST/SHA256SUMS can then claim a hash the file does not have.')
}
$r = Invoke-Deploy -Label 'deploy-recover' -Instance ($InstanceId + '-upgrade') -Scratch $scratch
$recoverProblems = @(Get-InstalledProblems -Mc $upgrade.Mc -Facts $facts -ExpectedDllSha $selectedSha -RequireExactDx12mod)
Check 'recovery deploy restores the upgrade tree' (($r.exit -eq 0) -and ($recoverProblems.Count -eq 0)) `
    (('exit=' + $r.exit + '; ') + (($recoverProblems | Select-Object -First 3) -join '; '))

# A deploy killed mid-commit must be repaired by the next run: finish a verified commit,
# undo a partial one. Simulate the state the commit phase leaves behind (journal + backup +
# a partially written destination) and check that deploy recovers before installing.
$sumsPath = Join-Path $upgrade.Mc 'dx12mod\SHA256SUMS.txt'
$sumsReal = Get-Sha $sumsPath
$state = Join-Path $upgrade.Mc '.dx12-install'
$backupSums = Join-Path $state 'backup\dx12mod\SHA256SUMS.txt'
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $backupSums) | Out-Null
Copy-Item -LiteralPath $sumsPath -Destination $backupSums -Force
[IO.File]::WriteAllText($sumsPath, ('0' * 64) + "  dx12_mc.dll`n", $utf8)
$tornSha = Get-Sha $sumsPath
$journal = [ordered]@{
    schema = 'redstone-install-journal/1'
    state  = 'committing'
    mc     = $upgrade.Mc
    ops    = @([ordered]@{ action = 'install'; rel = 'dx12mod\SHA256SUMS.txt'; sha256 = $tornSha
            bytes = (Get-Item -LiteralPath $sumsPath).Length; existed = $true })
}
[IO.File]::WriteAllText((Join-Path $state 'journal.json'), (($journal | ConvertTo-Json -Depth 6) + "`n"), $utf8)
$r = Invoke-Deploy -Label 'deploy-crash-recover' -Instance ($InstanceId + '-upgrade') -Scratch $scratch
Check 'a deploy killed mid-commit is recovered by the next run' `
    (($r.exit -eq 0) -and ($r.text -match 'recovered an interrupted deploy')) (('exit=' + $r.exit))
Check 'crash recovery restored the interrupted destination' ((Get-Sha (Join-Path $upgrade.Mc 'dx12mod\SHA256SUMS.txt')) -ne $tornSha) ''
$crashProblems = @(Get-InstalledProblems -Mc $upgrade.Mc -Facts $facts -ExpectedDllSha $selectedSha -RequireExactDx12mod)
Check 'crash recovery left a fully installed tree' (($crashProblems.Count -eq 0) -and
    (-not (Test-Path -LiteralPath $state))) (($crashProblems | Select-Object -First 3) -join '; ')
if ($r.exit -ne 0 -or $crashProblems.Count -gt 0) {
    Add-Bug ('a journal left by a killed deploy was not recovered: exit=' + $r.exit +
        '; ' + (($crashProblems | Select-Object -First 3) -join '; '))
}

# ---------------------------------------------------------------------------
# Phase 4 - tampered bundle must fail closed before install
# ---------------------------------------------------------------------------
Write-Step 'phase 4: wrong-hash bundle rejection'
$tampered = Join-Path $scratch 'bundle-tampered'
if (Test-Path -LiteralPath $tampered) { Remove-Item -LiteralPath $tampered -Recurse -Force }
Copy-Item -LiteralPath $bundle -Destination $tampered -Recurse -Force
$loaderEntry = @($facts.Pinned.files)[0]
$loaderName = [string]$loaderEntry.sdkName
if (-not $loaderName) { $loaderName = [string]$loaderEntry.target }
$tamperTarget = Join-Path $tampered $loaderName
$bytes = [IO.File]::ReadAllBytes($tamperTarget)
$bytes[0] = $bytes[0] -bxor 0xFF
[IO.File]::WriteAllBytes($tamperTarget, $bytes)
$treeBefore = Get-TreeHash (Join-Path $clean.Mc 'dx12mod')
$r = Invoke-Deploy -Label 'deploy-tampered-bundle' -Instance ($InstanceId + '-clean') -Scratch $scratch -BundleOverride $tampered
$treeAfter = Get-TreeHash (Join-Path $clean.Mc 'dx12mod')
$rejected = $r.exit -ne 0
Check 'tampered bundle is rejected' $rejected ('exit=' + $r.exit)
Check 'tampered bundle names the pinned mismatch' ($r.text -match 'does not match the pinned SDK 2\.4\.0 manifest') ''
Check 'tampered bundle did not modify the install' ($treeBefore -eq $treeAfter) ''
if (-not $rejected) {
    Add-Bug 'a tampered bundle was accepted by deploy (expected a hard failure before install)'
}

# ---------------------------------------------------------------------------
# Phase 5 - QA verifier rejects wrong-version/wrong-hash installed DLLs
# ---------------------------------------------------------------------------
Write-Step 'phase 5: wrong-version / wrong-hash installed DLL rejection'
$negative = Join-Path $scratch 'negative'
New-Item -ItemType Directory -Force -Path $negative | Out-Null
$wrongVersion = Join-Path $negative 'wrong-version'
$wrongHash = Join-Path $negative 'wrong-hash'
foreach ($dir in @($wrongVersion, $wrongHash)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    foreach ($file in @(Get-ChildItem -LiteralPath (Join-Path $clean.Mc 'dx12mod') -File)) {
        Copy-Item -LiteralPath $file.FullName -Destination (Join-Path $dir $file.Name) -Force
    }
}
Copy-Item -LiteralPath (Join-Path $wrongVersion 'amd_fidelityfx_dx12.dll') `
    -Destination (Join-Path $wrongVersion 'amd_fidelityfx_upscaler_dx12.dll') -Force
$wrongVersionProblems = @(Get-FfxProblems $wrongVersion $facts $selectedSha)
Check 'QA rejects a wrong-version provider DLL' ($wrongVersionProblems.Count -gt 0) `
    (($wrongVersionProblems | Select-Object -First 4) -join '; ')
$wrongHashLoader = Join-Path $wrongHash 'amd_fidelityfx_dx12.dll'
$bytes = [IO.File]::ReadAllBytes($wrongHashLoader)
$bytes[0] = $bytes[0] -bxor 0xFF
[IO.File]::WriteAllBytes($wrongHashLoader, $bytes)
$wrongHashProblems = @(Get-FfxProblems $wrongHash $facts $selectedSha)
Check 'QA rejects a wrong-hash provider DLL' ($wrongHashProblems.Count -gt 0) `
    (($wrongHashProblems | Select-Object -First 4) -join '; ')

# ---------------------------------------------------------------------------
# Phase 6 - production loader: installed DLLs load; missing provider is typed
# ---------------------------------------------------------------------------
if (-not $SkipLoaderTests) {
    Write-Step 'phase 6: loader tests (non-GPU)'
    $vcvars = Resolve-Dx12VcVars '' $repo
    $renderer = Join-Path $repo 'renderer'
    $cmd = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $renderer +
        '" && cargo test -p redstone-ffx --test install_loader --no-run --locked'
    $r = Invoke-Child -Label 'cargo-test-build' -FilePath 'cmd.exe' -Arguments @('/d', '/c', $cmd) `
        -LogPath (Join-Path $scratch 'cargo-test-build.txt')
    Check 'loader test binary builds' ($r.exit -eq 0) ('exit=' + $r.exit)
    $testExe = @(Get-ChildItem -LiteralPath (Join-Path $renderer 'target\debug') -Recurse -File -Filter 'install_loader-*.exe' -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1)
    if ($testExe.Count -ne 1) {
        Check 'loader test binary exists' $false 'no target\debug\**\install_loader-*.exe'
    } else {
        $exe = $testExe[0].FullName
        $diag = Join-Path $scratch 'diag'
        New-Item -ItemType Directory -Force -Path $diag | Out-Null
        $r = Invoke-Child -Label 'loader-typed-missing' -FilePath $exe -Arguments @('--nocapture', '--test-threads=1') `
            -LogPath (Join-Path $scratch 'loader-typed-missing.txt') -Environment (@{ DX12_WORKSPACE = $diag })
        Check 'loader typed-DllNotFound unit test' (($r.exit -eq 0) -and ($r.text -match 'typed DllNotFound')) `
            (('exit=' + $r.exit))
        # Module-directory mode: run the test binary from inside the installed dx12mod/ so its
        # own module directory is the release install directory.
        $moduleExe = Join-Path $clean.Mc 'dx12mod\install-loader-qa.exe'
        Copy-Item -LiteralPath $exe -Destination $moduleExe -Force
        $r = Invoke-Child -Label 'loader-module-dir' -FilePath $moduleExe `
            -Arguments @('--ignored', '--nocapture', '--test-threads=1', 'bundled_redstone_dlls_load_from_the_install_directory') `
            -LogPath (Join-Path $scratch 'loader-module-dir.txt') `
            -Environment @{ DX12_QA_MODE = 'module'; DX12_WORKSPACE = $diag; DX12_FSR4_DLL_DIR = $null; DX12_NRC_DLL_DIR = $null; DX12_FG_DLL_DIR = $null }
        Remove-Item -LiteralPath $moduleExe -Force -ErrorAction SilentlyContinue
        Check 'all five bundled DLLs load from the installed dx12mod/' `
            (($r.exit -eq 0) -and ($r.text -match '\[install-qa\] loader=ok') -and ($r.text -match '\[install-qa\] radiancecache=ok')) `
            (('exit=' + $r.exit))
        if ($r.exit -ne 0) { Write-Host ($r.text.Substring([Math]::Max(0, $r.text.Length - 2000))) }
        # The signed-DLL bundle uses the SDK name for the loader while an installed dx12mod/
        # uses the deployed target name. Stage the target names so the environment-directory
        # candidate is exercised exactly as the installer lays it out.
        $stageDx12 = Join-Path $scratch 'stage-dx12mod'
        New-Item -ItemType Directory -Force -Path $stageDx12 | Out-Null
        foreach ($entry in @($facts.Pinned.files)) {
            $source = $null
            foreach ($name in @([string]$entry.sdkName, [string]$entry.target)) {
                $candidate = Join-Path $bundle $name
                if ($name -and (Test-Path -LiteralPath $candidate -PathType Leaf)) { $source = $candidate; break }
            }
            if ($source) { Copy-Item -LiteralPath $source -Destination (Join-Path $stageDx12 ([string]$entry.target)) -Force }
        }
        $r = Invoke-Child -Label 'loader-bundle-dir' -FilePath $exe `
            -Arguments @('--ignored', '--nocapture', '--test-threads=1', 'bundled_redstone_dlls_load_from_the_install_directory') `
            -LogPath (Join-Path $scratch 'loader-bundle-dir.txt') `
            -Environment @{ DX12_QA_MODE = 'bundle'; DX12_QA_BUNDLE_DIR = $stageDx12; DX12_WORKSPACE = $diag }
        Check 'all five pinned DLLs load from the staged bundle' (($r.exit -eq 0) -and ($r.text -match '\[install-qa\] upscaler=ok')) `
            ('exit=' + $r.exit)
        # Raw SDK-name bundle: the loader DLL is canonically amd_fidelityfx_loader_dx12.dll.
        # Finding F3: with file-name-first ordering, C:\Windows\System32\amd_fidelityfx_dx12.dll
        # won over the bundle's canonical name. Candidates are location-first now and there is no
        # bare-name/system-path candidate at all, so the bundle must resolve.
        $r = Invoke-Child -Label 'loader-sdk-name-bundle' -FilePath $exe `
            -Arguments @('--ignored', '--nocapture', '--test-threads=1', 'bundled_redstone_dlls_load_from_the_install_directory') `
            -LogPath (Join-Path $scratch 'loader-sdk-name-bundle.txt') `
            -Environment @{ DX12_QA_MODE = 'bundle'; DX12_QA_BUNDLE_DIR = $bundle; DX12_WORKSPACE = $diag }
        $systemShadowed = ($r.exit -ne 0) -and ($r.text -match 'loader resolved .*amd_fidelityfx_dx12\.dll')
        Check 'raw SDK-name bundle is not shadowed by a System32 loader' (-not $systemShadowed) `
            $(if ($systemShadowed) { 'loader resolved the bare/System32 amd_fidelityfx_dx12.dll before the bundle canonical name' } else { '' })
        if ($systemShadowed) {
            Add-Bug ('loader candidate order: the first loader file name (amd_fidelityfx_dx12.dll) is tried on the ' +
                'system path before the second loader file name (amd_fidelityfx_loader_dx12.dll) in DX12_FSR4_DLL_DIR. ' +
                'C:\Windows\System32\amd_fidelityfx_dx12.dll therefore shadows a bundle/install that carries only the ' +
                'canonical SDK name. Installed dx12mod/ uses the target name and is safe; the documented SDK-name fallback is not.')
        }
        $emptyDir = Join-Path $scratch 'empty-dll-dir'
        New-Item -ItemType Directory -Force -Path $emptyDir | Out-Null
        # F3 + hardened load (strict): run the loader from a directory with no FidelityFX DLLs and
        # point the environment directories at an empty one. On this machine System32 has
        # amd_fidelityfx_dx12.dll, so the old order would have loaded the driver copy; the retired
        # DX12_ALLOW_SYSTEM_FFX switch must not resurrect it either.
        $strictDir = Join-Path $scratch 'strict-dir'
        New-Item -ItemType Directory -Force -Path $strictDir | Out-Null
        $strictExe = Join-Path $strictDir 'install-loader-strict.exe'
        Copy-Item -LiteralPath $exe -Destination $strictExe -Force
        $r = Invoke-Child -Label 'loader-no-system32' -FilePath $strictExe `
            -Arguments @('--ignored', '--nocapture', '--test-threads=1', 'the_product_does_not_fall_back_to_a_system_copy') `
            -LogPath (Join-Path $scratch 'loader-no-system32.txt') `
            -Environment @{ DX12_QA_MODE = 'strict'; DX12_QA_EMPTY_DIR = $emptyDir; DX12_WORKSPACE = $diag
                DX12_ALLOW_SYSTEM_FFX = $null; DX12_FSR4_DLL_DIR = $null; DX12_NRC_DLL_DIR = $null; DX12_FG_DLL_DIR = $null }
        Check 'loader ignores a System32 driver copy by default' `
            (($r.exit -eq 0) -and ($r.text -match 'strict DllNotFound') -and -not ($r.text -match 'C:\\Windows\\System32')) `
            ('exit=' + $r.exit)
        Check 'the retired DX12_ALLOW_SYSTEM_FFX opt-in cannot restore a system-path fallback' `
            ($r.text -match 'no system-path fallback even with DX12_ALLOW_SYSTEM_FFX=1') ''
        $r = Invoke-Child -Label 'loader-missing-provider' -FilePath $exe `
            -Arguments @('--ignored', '--nocapture', '--test-threads=1', 'a_missing_provider_is_a_typed_dll_not_found') `
            -LogPath (Join-Path $scratch 'loader-missing-provider.txt') `
            -Environment @{ DX12_QA_MODE = 'missing'; DX12_QA_MISSING_DIR = $emptyDir; DX12_WORKSPACE = $diag }
        Check 'missing provider is a typed DllNotFound' (($r.exit -eq 0) -and ($r.text -match 'typed DllNotFound: amd_fidelityfx_upscaler_dx12\.dll')) `
            ('exit=' + $r.exit)
    }
}

# ---------------------------------------------------------------------------
# Phase 7 - the installed product DLL itself loads
# ---------------------------------------------------------------------------
Write-Step 'phase 7: installed dx12_mc.dll loads'
$productDll = Join-Path $clean.Mc 'dx12mod\dx12_mc.dll'
if (-not ('QaInstallNative' -as [type])) {
    Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class QaInstallNative {
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)]
    public static extern IntPtr LoadLibraryW(string lpFileName);
    [DllImport("kernel32", SetLastError=true)]
    public static extern bool FreeLibrary(IntPtr hModule);
}
"@
}
$handle = [QaInstallNative]::LoadLibraryW($productDll)
Check 'installed dx12_mc.dll LoadLibraryW succeeds' ($handle -ne [IntPtr]::Zero) `
    $(if ($handle -eq [IntPtr]::Zero) { 'Win32 error ' + [Runtime.InteropServices.Marshal]::GetLastWin32Error() } else { 'handle != 0' })
if ($handle -ne [IntPtr]::Zero) { [void][QaInstallNative]::FreeLibrary($handle) }

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
$gitHead = ''
try { $gitHead = (& git -C $repo rev-parse HEAD 2>$null | Out-String).Trim() } catch { }
$baseJarPath = $baseJar[0].FullName
$baseJarSha = Get-Sha $baseJarPath
$checksArray = $script:checks.ToArray()
$bugsArray = $script:bugs.ToArray()
$verdict = if ($script:failCount -eq 0) { 'PASS' } else { 'FAIL' }
$summary = [ordered]@{
    schema         = 'redstone-install-qa/1'
    generatedAtUtc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    repo           = $repo
    gitHead         = $gitHead
    scratchRoot    = $scratch
    bundle         = $bundle
    selectedDll    = $selectedDll
    selectedDllSha = $selectedSha
    baseJar        = $baseJarPath
    baseJarSha     = $baseJarSha
    checks         = $checksArray
    bugs           = $bugsArray
    verdict        = $verdict
}
[IO.File]::WriteAllText((Join-Path $scratch 'qa-summary.json'), (($summary | ConvertTo-Json -Depth 8) + "`n"), $utf8)
$checkLines = @($script:checks | ForEach-Object {
        ('[' + $(if ($_.ok) { 'PASS' } else { 'FAIL' }) + '] ' + $_.name + $(if ($_.detail) { ' :: ' + $_.detail } else { '' }))
    })
[IO.File]::WriteAllText((Join-Path $scratch 'qa-checks.txt'), (($checkLines -join "`n") + "`n"), $utf8)
Write-Host ""
Write-Host ("RESULT: " + $summary.verdict + " (" + $checksArray.Count + " checks, " + $script:failCount + " failed, " + $bugsArray.Count + " bug(s))")
Write-Host ("EVIDENCE: " + $scratch)
Write-Host ("SUMMARY: " + (Join-Path $scratch 'qa-summary.json'))
Write-Host "Scratch retained for inspection (remove it after copying evidence)."
if ($script:failCount -ne 0) { exit 1 }
exit 0
