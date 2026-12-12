# world-template.ps1 - snapshot/install/status for the factory benchmark world.
#
# The factory client runs against a resettable, factory-owned copy of the harness
# world. The template lives beside the Prism instance (not in git) because it is
# ~75 MB; a small manifest with the deterministic tree hash IS committed. Client
# tiers install the template before launching, so a run can never mutate the
# world that later runs (and the committed mask baseline) depend on.
#
# The template excludes players/ so every install starts with a fresh creative
# player, and excludes session.lock/level.dat_old.
param(
    [Parameter(Mandatory = $true)][ValidateSet('snapshot', 'install', 'status')][string]$Action,
    [Parameter(Mandatory = $true)][string]$InstanceId,
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [string]$WorldName = 'FrozenAB2',
    [string]$ManifestPath = ''
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath $RepoRoot).Path
$prismRoot = Join-Path $env:APPDATA 'PrismLauncher'
$instanceDir = Join-Path $prismRoot ('instances\' + $InstanceId)
$mcDir = Join-Path $instanceDir '.minecraft'
$saveDir = Join-Path $mcDir ('saves\' + $WorldName)
$templateDir = Join-Path $instanceDir ('bench-template\' + $WorldName)
if (-not $ManifestPath) { $ManifestPath = Join-Path $repo ('bench\worlds\' + $WorldName + '.manifest.json') }
$excludeNames = @('session.lock', 'level.dat_old')
$excludeDirs = @('players', 'logs', 'crash-reports')

function Get-RelativeFiles([string]$root) {
    $files = Get-ChildItem -LiteralPath $root -Recurse -File -Force | Where-Object {
        $rel = $_.FullName.Substring($root.Length).TrimStart('\')
        $parts = $rel -split '\\'
        $bad = $false
        foreach ($d in $parts[0..([Math]::Max(0, $parts.Count - 2))]) {
            if ($excludeDirs -contains $d) { $bad = $true; break }
        }
        (-not $bad) -and ($excludeNames -notcontains $_.Name)
    }
    return $files
}

function Get-TreeHash([string]$root) {
    $lines = @()
    foreach ($f in (Get-RelativeFiles $root | Sort-Object FullName)) {
        $rel = $f.FullName.Substring($root.Length).TrimStart('\').Replace('\', '/')
        $sha = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $lines += ("{0} {1} {2}" -f $rel, $sha, $f.Length)
    }
    $text = ($lines -join "`n")
    $bytes = [Text.Encoding]::UTF8.GetBytes($text)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { $hash = ([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
    return [ordered]@{ treeSha256 = $hash; files = $lines.Count; bytes = ($lines | ForEach-Object { [long](($_ -split ' ')[-1]) } | Measure-Object -Sum).Sum }
}

function Write-Result($obj) {
    Write-Output ("WORLD-TEMPLATE: " + ($obj | ConvertTo-Json -Compress -Depth 5))
}

if ($Action -eq 'snapshot') {
    if (-not (Test-Path -LiteralPath $saveDir)) { Write-Error "factory save not found: $saveDir"; exit 1 }
    if (Test-Path -LiteralPath $templateDir) { Remove-Item -LiteralPath $templateDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $templateDir | Out-Null
    foreach ($f in (Get-RelativeFiles $saveDir)) {
        $rel = $f.FullName.Substring($saveDir.Length).TrimStart('\')
        $dst = Join-Path $templateDir $rel
        $parent = Split-Path -Parent $dst
        if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
        Copy-Item -LiteralPath $f.FullName -Destination $dst -Force
    }
    $t = Get-TreeHash $templateDir
    $manifest = [ordered]@{
        schema = 'mc-redstone-dx12/benchmark-world/1'
        world = $WorldName
        sourceInstance = $InstanceId
        capturedAt = (Get-Date).ToUniversalTime().ToString('o')
        treeSha256 = $t.treeSha256
        files = $t.files
        bytes = $t.bytes
        excludes = @('players/', 'session.lock', 'level.dat_old', 'logs/', 'crash-reports/')
        templateDir = $templateDir
        note = 'factory-owned resettable copy of the harness world; client tiers install before launch'
    }
    $mDir = Split-Path -Parent $ManifestPath
    if (-not (Test-Path -LiteralPath $mDir)) { New-Item -ItemType Directory -Force -Path $mDir | Out-Null }
    [IO.File]::WriteAllText($ManifestPath, ($manifest | ConvertTo-Json -Depth 5) + "`n", (New-Object System.Text.UTF8Encoding($false)))
    Write-Result $manifest
    exit 0
}

if ($Action -eq 'status') {
    $result = [ordered]@{ template = $templateDir; manifest = $ManifestPath; exists = $false; hashOk = $false }
    if (Test-Path -LiteralPath $templateDir) {
        $result.exists = $true
        $t = Get-TreeHash $templateDir
        $result.treeSha256 = $t.treeSha256
        $result.files = $t.files
        $result.bytes = $t.bytes
        if (Test-Path -LiteralPath $ManifestPath) {
            $manifest = Get-Content -Raw -LiteralPath $ManifestPath | ConvertFrom-Json
            $result.manifestSha256 = $manifest.treeSha256
            $result.hashOk = ($t.treeSha256 -eq [string]$manifest.treeSha256)
        }
    }
    Write-Result $result
    if (-not $result.exists) { exit 2 }
    if (-not $result.hashOk) { exit 1 }
    exit 0
}

if ($Action -eq 'install') {
    if (-not (Test-Path -LiteralPath $templateDir)) { Write-Error "world template missing: $templateDir"; exit 2 }
    if (-not (Test-Path -LiteralPath $ManifestPath)) { Write-Error "world template manifest missing: $ManifestPath"; exit 2 }
    $manifest = Get-Content -Raw -LiteralPath $ManifestPath | ConvertFrom-Json
    $t = Get-TreeHash $templateDir
    if ($t.treeSha256 -ne [string]$manifest.treeSha256) {
        Write-Error ("world template hash mismatch: got {0}, manifest {1}" -f $t.treeSha256, $manifest.treeSha256)
        exit 1
    }
    if (Test-Path -LiteralPath $saveDir) { Remove-Item -LiteralPath $saveDir -Recurse -Force }
    $staging = $saveDir + '.installing'
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $staging | Out-Null
    foreach ($f in (Get-RelativeFiles $templateDir)) {
        $rel = $f.FullName.Substring($templateDir.Length).TrimStart('\')
        $dst = Join-Path $staging $rel
        $parent = Split-Path -Parent $dst
        if (-not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
        Copy-Item -LiteralPath $f.FullName -Destination $dst -Force
    }
    # Fresh player each run; the template already excludes a saved player.
    $playersDir = Join-Path $staging 'players\data'
    if (Test-Path -LiteralPath $playersDir) { Remove-Item -LiteralPath $playersDir -Recurse -Force }
    Move-Item -LiteralPath $staging -Destination $saveDir
    Write-Result ([ordered]@{
            installed = $true; world = $WorldName; saveDir = $saveDir
            treeSha256 = $t.treeSha256; files = $t.files; bytes = $t.bytes
        })
    exit 0
}
