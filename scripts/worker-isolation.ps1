#requires -Version 5.1
<#
.SYNOPSIS
  Per-worker Gradle/Loom/Cargo cache isolation for parallel Redstone Renderer work.

.DESCRIPTION
  Each worker id owns a persistent directory under <repo>/.agents/workers/<worker>/:

    gradle-user/     unique GRADLE_USER_HOME, seeded from <repo>/.gradle
    project-gradle/  unique --project-cache-dir, seeded from <repo>/java-mod/.gradle
    cargo-target/    default per-worker CARGO_TARGET_DIR
    tmp/             TMP/TEMP for worker builds
    logs/            captured build logs
    env.json         paths, branch, commit, seed state, and action history

  The repository-level caches <repo>/.gradle and <repo>/java-mod/.gradle are
  golden seed inputs only. This script never targets them for writes.

  Run the script from the main checkout while passing -Worktree for the worker's
  git worktree. Worker state always lives under the main checkout's .agents tree,
  so it persists when a worker moves to another worktree.

.PARAMETER Action
  init        create worker dirs and seed absent caches (or force a reseed)
  status      report paths, directory sizes, and env.json state (read-only)
  build-java  run Gradle "build" (or -Mode tasks) in the worker worktree
  test-java   run Gradle "test" (or -Mode tasks) in the worker worktree
  build-rust  run cargo build in the worker worktree and stage renderer/out
  clean       remove this worker's .agents/workers/<worker> directory

.PARAMETER Worker
  Worker id. Must match ^[a-z0-9_-]{1,64}$.

.PARAMETER Worktree
  Git worktree root to operate on. Defaults to the main repository root. It must
  be the root of a git working tree, not a subdirectory and not a plain folder.

.PARAMETER RepoRoot
  Optional override for the main checkout that owns .agents/workers and the
  golden .gradle caches. Defaults to the main checkout containing this script.
  It is canonicalized through the git common directory, so passing a linked
  worktree still resolves to the main checkout.

.PARAMETER Mode
  build-java/test-java: optional space-separated Gradle task names
                        (defaults: "build" / "test").
  build-rust:           "release" (default) or "debug".

.PARAMETER JdkHome
  Full JDK 25 home (must contain bin\java.exe and bin\javac.exe).
  Resolution: -JdkHome > DX12_JDK_HOME env var > DX12_JDK_HOME in
  factory/env.local.json (or FACTORY_ENV_FILE).

.PARAMETER VcVars
  Optional vcvars64.bat for build-rust. Resolution is handled by scripts/common.ps1
  (parameter > DX12_VCVARS > installed Visual Studio 2022 locations).

.PARAMETER DryRun
  Validate and print the planned work without creating, copying, deleting, or
  building anything.

.PARAMETER SkipSeed
  init only: create the worker skeleton/env.json but do not copy golden caches.
  build-java/test-java refuse to run until the caches are seeded.

.PARAMETER SeedSmoke
  init only: seed tiny synthetic fixture trees instead of golden caches. Intended
  for offline tooling tests; env.json marks them and build-java/test-java refuse
  to run against them.

.PARAMETER ForceReseed
  init only: replace existing seed directories from the current golden caches
  (or from synthetic fixtures when combined with -SeedSmoke). Staged first so a
  failed copy does not destroy the existing worker cache.

.PARAMETER ShareRustTarget
  Use <repo>/renderer/target as CARGO_TARGET_DIR instead of the isolated
  per-worker cargo-target. Opt-in only: Cargo serializes writes to that target,
  but different worktrees/profiles can thrash or overwrite each other's outputs.

.EXAMPLE
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
    -Action init -Worker alice -Worktree .agents\worktrees\alice

.EXAMPLE
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
    -Action build-java -Worker alice -Worktree .agents\worktrees\alice
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('init', 'status', 'build-java', 'test-java', 'build-rust', 'clean')]
    [string]$Action,

    [Parameter(Mandatory = $true)]
    [ValidateScript({
        if ($_ -notmatch '^[a-z0-9_-]{1,64}$') {
            throw "Worker must match ^[a-z0-9_-]{1,64}$ (lowercase letters, digits, underscore, hyphen)."
        }
        return $true
    })]
    [string]$Worker,

    [string]$Worktree = '',
    [string]$RepoRoot = '',
    [string]$Mode = '',
    [string]$JdkHome = '',
    [string]$VcVars = '',
    [switch]$ForceReseed,
    [switch]$DryRun,
    [switch]$SkipSeed,
    [switch]$SeedSmoke,
    [switch]$ShareRustTarget
)

$ErrorActionPreference = 'Stop'

# Resolve-Dx12VcVars lives here; dot-sourcing defines functions only.
. (Join-Path $PSScriptRoot 'common.ps1')

function Write-Step {
    param([string]$Message)
    Write-Host ("[worker-isolation] " + $Message)
}

function Get-UtcTimestamp {
    return (Get-Date).ToUniversalTime().ToString('o')
}

function Get-NormalizedPath {
    param([string]$Path, [string]$Base)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "A non-empty path is required."
    }
    $expanded = [Environment]::ExpandEnvironmentVariables($Path.Trim().Trim('"'))
    if (-not [IO.Path]::IsPathRooted($expanded)) {
        $expanded = Join-Path $Base $expanded
    }
    $full = [IO.Path]::GetFullPath($expanded)
    if ($full.Length -gt 3) {
        $full = $full.TrimEnd([char[]]@('\', '/'))
    }
    return $full
}

function Invoke-Git {
    param([string[]]$GitArgs, [string]$Directory)
    $previousEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& git.exe -C $Directory @GitArgs 2>&1 | ForEach-Object { [string]$_ })
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousEap
    }
    return [pscustomobject]@{ ExitCode = [int]$code; Lines = $lines }
}

function Resolve-CanonicalRepoRoot {
    param([string]$Explicit)
    $cwd = (Get-Location).Path
    if ($Explicit) {
        $candidate = Get-NormalizedPath -Path $Explicit -Base $cwd
    } else {
        $candidate = Get-NormalizedPath -Path (Join-Path $PSScriptRoot '..') -Base $cwd
    }
    if (-not (Test-Path -LiteralPath $candidate -PathType Container)) {
        throw "RepoRoot does not exist or is not a directory: $candidate"
    }
    $inside = Invoke-Git -GitArgs @('rev-parse', '--is-inside-work-tree') -Directory $candidate
    if ($inside.ExitCode -ne 0 -or ($inside.Lines -join '').Trim() -ne 'true') {
        throw "RepoRoot is not inside a git working tree: $candidate. Pass -RepoRoot <main-checkout>."
    }
    $common = Invoke-Git -GitArgs @('rev-parse', '--git-common-dir') -Directory $candidate
    if ($common.ExitCode -ne 0 -or $common.Lines.Count -eq 0) {
        throw "Could not resolve the git common directory for RepoRoot: $candidate"
    }
    $commonRaw = ([string]$common.Lines[0]).Trim()
    $commonPath = Get-NormalizedPath -Path $commonRaw -Base $candidate
    if ((Split-Path -Leaf $commonPath) -ine '.git') {
        throw "RepoRoot must be a normal git checkout with a .git directory (got common dir '$commonPath')."
    }
    return (Split-Path -Parent $commonPath)
}

function Resolve-WorktreeContext {
    param([string]$Explicit, [string]$DefaultRoot)
    if ($Explicit) {
        $candidate = Get-NormalizedPath -Path $Explicit -Base (Get-Location).Path
    } else {
        $candidate = $DefaultRoot
    }
    if (-not (Test-Path -LiteralPath $candidate -PathType Container)) {
        throw "Worktree directory not found: $candidate. Create it with: git worktree add <path> -b <branch>"
    }
    $inside = Invoke-Git -GitArgs @('rev-parse', '--is-inside-work-tree') -Directory $candidate
    if ($inside.ExitCode -ne 0 -or ($inside.Lines -join '').Trim() -ne 'true') {
        throw "Worktree is not a git working tree: $candidate. Use 'git worktree add' to create one; plain directories and non-repository folders are rejected."
    }
    $top = Invoke-Git -GitArgs @('rev-parse', '--show-toplevel') -Directory $candidate
    if ($top.ExitCode -ne 0 -or $top.Lines.Count -eq 0) {
        throw "Could not resolve the git worktree root for: $candidate"
    }
    $topPath = Get-NormalizedPath -Path ([string]$top.Lines[0]).Trim() -Base $candidate
    if ($topPath -ine $candidate) {
        throw "Worktree must be the root of a git working tree, not a subdirectory: $candidate (root is $topPath)."
    }
    $branchResult = Invoke-Git -GitArgs @('rev-parse', '--abbrev-ref', 'HEAD') -Directory $candidate
    $branch = if ($branchResult.ExitCode -eq 0 -and $branchResult.Lines.Count -gt 0) { ([string]$branchResult.Lines[0]).Trim() } else { '(unknown)' }
    $commitResult = Invoke-Git -GitArgs @('rev-parse', 'HEAD') -Directory $candidate
    $commit = if ($commitResult.ExitCode -eq 0 -and $commitResult.Lines.Count -gt 0) { ([string]$commitResult.Lines[0]).Trim() } else { '(unknown)' }
    return [pscustomobject]@{ Path = $candidate; Branch = $branch; Commit = $commit }
}

function Get-WorkerLayout {
    param([string]$RepoRootPath, [string]$WorkerId, $WorktreeContext)
    $workersRoot = Join-Path (Join-Path $RepoRootPath '.agents') 'workers'
    $workerRoot = Join-Path $workersRoot $WorkerId
    return [pscustomobject]@{
        RepoRoot              = $RepoRootPath
        Worker                = $WorkerId
        Worktree              = $WorktreeContext.Path
        Branch                = $WorktreeContext.Branch
        Commit                = $WorktreeContext.Commit
        WorkersRoot           = $workersRoot
        WorkerRoot            = $workerRoot
        GradleUserHome        = Join-Path $workerRoot 'gradle-user'
        ProjectGradleDir      = Join-Path $workerRoot 'project-gradle'
        CargoTargetPerWorker  = Join-Path $workerRoot 'cargo-target'
        SharedCargoTarget     = Join-Path (Join-Path $RepoRootPath 'renderer') 'target'
        TmpDir                = Join-Path $workerRoot 'tmp'
        LogsDir               = Join-Path $workerRoot 'logs'
        EnvFile               = Join-Path $workerRoot 'env.json'
        GradleUserSource      = Join-Path $RepoRootPath '.gradle'
        ProjectGradleSource   = Join-Path (Join-Path $RepoRootPath 'java-mod') '.gradle'
    }
}

function Assert-SafeWorkerRoot {
    param($Layout)
    $root = [IO.Path]::GetFullPath($Layout.WorkerRoot)
    $prefix = [IO.Path]::GetFullPath($Layout.WorkersRoot).TrimEnd([char[]]@('\', '/')) + [IO.Path]::DirectorySeparatorChar
    if (-not $root.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to operate on a worker path outside the workers root: $root"
    }
    if ((Split-Path -Leaf $root) -ine $Layout.Worker) {
        throw "Refusing to operate on a worker path whose leaf does not match the worker id: $root"
    }
}

function Get-DirStats {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) {
        return [pscustomobject]@{ Exists = $false; Files = 0; Bytes = [int64]0 }
    }
    $measure = Get-ChildItem -LiteralPath $Path -Recurse -Force -File -ErrorAction SilentlyContinue |
        Measure-Object -Property Length -Sum
    $files = 0
    $bytes = [int64]0
    if ($null -ne $measure) {
        $files = [int]$measure.Count
        if ($null -ne $measure.Sum) { $bytes = [int64]$measure.Sum }
    }
    return [pscustomobject]@{ Exists = $true; Files = $files; Bytes = $bytes }
}

function Read-WorkerEnv {
    param([string]$EnvFile)
    if (-not (Test-Path -LiteralPath $EnvFile -PathType Leaf)) { return $null }
    $raw = Get-Content -LiteralPath $EnvFile -Raw
    if ([string]::IsNullOrWhiteSpace($raw)) {
        throw "env.json is empty: $EnvFile. Run -Action clean for this worker and init again."
    }
    try {
        $obj = $raw | ConvertFrom-Json
    } catch {
        throw "env.json is not valid JSON: $EnvFile ($($_.Exception.Message)). Run -Action clean for this worker and init again."
    }
    if ($null -eq $obj) {
        throw "env.json did not contain a JSON object: $EnvFile"
    }
    return $obj
}

function Save-WorkerEnv {
    param(
        [string]$EnvFile,
        [string]$WorkerId,
        $Layout,
        $Seed,
        $Rust,
        [string]$ActionName,
        [int]$ExitCode,
        [string]$Detail = ''
    )
    $now = Get-UtcTimestamp
    $existing = Read-WorkerEnv -EnvFile $EnvFile
    $createdAt = $now
    $history = @()
    if ($null -ne $existing) {
        if ($existing.createdAt) { $createdAt = [string]$existing.createdAt }
        if ($existing.history) { $history = @($existing.history) }
    }
    $history += [ordered]@{ at = $now; action = $ActionName; exitCode = $ExitCode; detail = $Detail }
    while ($history.Count -gt 30) {
        $history = @($history[1..($history.Count - 1)])
    }
    $effectiveCargoTarget = $Layout.CargoTargetPerWorker
    if ($null -ne $Rust -and $Rust.cargoTargetDir) { $effectiveCargoTarget = [string]$Rust.cargoTargetDir }
    $envObject = [ordered]@{
        schemaVersion = 1
        worker        = $WorkerId
        repoRoot      = $Layout.RepoRoot
        worktree      = $Layout.Worktree
        branch        = $Layout.Branch
        commit        = $Layout.Commit
        createdAt     = $createdAt
        updatedAt     = $now
        lastAction    = $ActionName
        lastExitCode  = $ExitCode
        paths         = [ordered]@{
            workerRoot             = $Layout.WorkerRoot
            gradleUserHome         = $Layout.GradleUserHome
            projectGradleDir       = $Layout.ProjectGradleDir
            cargoTargetDir         = $effectiveCargoTarget
            perWorkerCargoTargetDir = $Layout.CargoTargetPerWorker
            sharedCargoTargetDir   = $Layout.SharedCargoTarget
            tmpDir                 = $Layout.TmpDir
            logsDir                = $Layout.LogsDir
            envFile                = $EnvFile
        }
        seed          = $Seed
        rust          = $Rust
        history       = $history
    }
    $json = $envObject | ConvertTo-Json -Depth 10
    $envDir = Split-Path -Parent $EnvFile
    if (-not (Test-Path -LiteralPath $envDir -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $envDir | Out-Null
    }
    $tempFile = $EnvFile + '.tmp-' + $PID
    try {
        [IO.File]::WriteAllText($tempFile, $json + "`n", (New-Object System.Text.UTF8Encoding($false)))
        Move-Item -LiteralPath $tempFile -Destination $EnvFile -Force
    } finally {
        if (Test-Path -LiteralPath $tempFile) {
            Remove-Item -LiteralPath $tempFile -Force -ErrorAction SilentlyContinue
        }
    }
}

function Copy-SeedTree {
    param(
        [string]$Source,
        [string]$Destination,
        [string]$Label,
        [string]$ParentDir
    )
    if (-not (Test-Path -LiteralPath $Source -PathType Container)) {
        throw "Seed source for $Label is missing: $Source"
    }
    $sourceItems = @(Get-ChildItem -LiteralPath $Source -Force -ErrorAction Stop)
    if ($sourceItems.Count -eq 0) {
        throw "Seed source for $Label is empty: $Source"
    }
    if ((Test-Path -LiteralPath $Destination) -and -not (Test-Path -LiteralPath $Destination -PathType Container)) {
        throw "Seed destination for $Label exists but is not a directory: $Destination. Run -Action clean for this worker, then init."
    }
    $id = [guid]::NewGuid().ToString('N')
    $staging = Join-Path $ParentDir ('.seed-' + $Label + '-' + $id)
    $backup = $null
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $robocopy = (Get-Command robocopy.exe -ErrorAction Stop).Source
        $robocopyArgs = @(
            $Source, $staging, '/E', '/COPY:DAT', '/DCOPY:DAT',
            '/R:2', '/W:1', '/MT:8', '/NFL', '/NDL', '/NJH', '/NJS', '/NP'
        )
        $previousEap = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            & $robocopy @robocopyArgs | Out-Null
            $rc = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $previousEap
        }
        if ($null -eq $rc -or [int]$rc -ge 8) {
            throw "robocopy failed seeding $Label (exit $rc) from $Source. Quiesce Gradle builds and verify the golden cache, then retry."
        }
        if (Test-Path -LiteralPath $Destination) {
            $backup = Join-Path $ParentDir ('.old-' + $Label + '-' + $id)
            Move-Item -LiteralPath $Destination -Destination $backup -Force
        }
        try {
            Move-Item -LiteralPath $staging -Destination $Destination -Force
        } catch {
            if ($backup -and (Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $Destination)) {
                Move-Item -LiteralPath $backup -Destination $Destination -Force
            }
            throw
        }
        if ($backup -and (Test-Path -LiteralPath $backup)) {
            try {
                Remove-Item -LiteralPath $backup -Recurse -Force -ErrorAction Stop
            } catch {
                Write-Warning "Seeded $Label but could not remove the previous copy at $backup : $($_.Exception.Message)"
            }
        }
    } finally {
        $watch.Stop()
        if (Test-Path -LiteralPath $staging) {
            Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    return [math]::Round($watch.Elapsed.TotalSeconds, 3)
}

function New-SmokeFixtureTree {
    param([string]$BaseDir)
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $gu = Join-Path $BaseDir 'gradle-user'
    $pg = Join-Path $BaseDir 'project-gradle'
    $guLoom = Join-Path $gu 'caches\fabric-loom\26.4'
    $guWrapper = Join-Path $gu 'wrapper\dists\gradle-9.9.3-bin'
    $pgHashes = Join-Path $pg '9.9.3\fileHashes'
    $pgLoom = Join-Path $pg 'loom-cache\minecraftMaven\net\minecraft\minecraft-client-11758013b2\26.4'
    New-Item -ItemType Directory -Force -Path $guLoom, $guWrapper, $pgHashes, $pgLoom | Out-Null
    [IO.File]::WriteAllText((Join-Path $gu 'gradle.properties'), "smokeFixture=true`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $guLoom 'minecraft-CLIENT-only.jar'), "SYNTHETIC SMOKE FIXTURE - NOT A MINECRAFT JAR`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $guWrapper 'fixture.marker'), "synthetic gradle wrapper distribution marker`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $pg 'gradle.properties'), "smokeFixture=true`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $pgHashes 'fileHashes.bin'), "synthetic project cache marker`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $pgLoom 'minecraft-client-11758013b2-26.4.jar'), "SYNTHETIC SMOKE FIXTURE - NOT A MINECRAFT JAR`n", $utf8)
}

function Resolve-FullJdk {
    param([string]$Explicit, [string]$RepoRootPath)
    if ($Explicit) {
        $explicitPath = Get-NormalizedPath -Path $Explicit -Base (Get-Location).Path
        if (-not ((Test-Path -LiteralPath (Join-Path $explicitPath 'bin\java.exe') -PathType Leaf) -and
                  (Test-Path -LiteralPath (Join-Path $explicitPath 'bin\javac.exe') -PathType Leaf))) {
            throw "-JdkHome must be a full JDK containing bin\java.exe and bin\javac.exe: $explicitPath"
        }
        return $explicitPath
    }
    $candidates = @()
    if ($env:DX12_JDK_HOME) { $candidates += [string]$env:DX12_JDK_HOME }
    $envFile = Join-Path (Join-Path $RepoRootPath 'factory') 'env.local.json'
    if ($env:FACTORY_ENV_FILE) { $envFile = $env:FACTORY_ENV_FILE }
    if (Test-Path -LiteralPath $envFile -PathType Leaf) {
        try {
            $factoryEnv = Get-Content -LiteralPath $envFile -Raw | ConvertFrom-Json
        } catch {
            throw "Could not parse factory environment file $envFile : $($_.Exception.Message)"
        }
        if ($null -ne $factoryEnv -and $factoryEnv.DX12_JDK_HOME) {
            $candidates += [string]$factoryEnv.DX12_JDK_HOME
        }
    }
    $tried = @()
    foreach ($candidate in $candidates) {
        if ([string]::IsNullOrWhiteSpace($candidate)) { continue }
        $jdkPath = Get-NormalizedPath -Path $candidate -Base $RepoRootPath
        $tried += $jdkPath
        if ((Test-Path -LiteralPath (Join-Path $jdkPath 'bin\java.exe') -PathType Leaf) -and
            (Test-Path -LiteralPath (Join-Path $jdkPath 'bin\javac.exe') -PathType Leaf)) {
            return $jdkPath
        }
    }
    $triedText = if ($tried.Count -gt 0) { $tried -join '; ' } else { '(none)' }
    throw "Full JDK 25 not found (need bin\java.exe and bin\javac.exe). Pass -JdkHome <full-jdk> or set DX12_JDK_HOME in $envFile. Tried: $triedText. Do not use the JRE-only DX12_GRADLE_JDK_HOME for this lane."
}

function Format-Arg {
    param([string]$Value)
    if ($Value -match '[\s"]') {
        return '"' + ($Value -replace '"', '\"') + '"'
    }
    return $Value
}

function Save-ProcessEnvSnapshot {
    $snapshot = @{}
    foreach ($name in @('GRADLE_USER_HOME', 'JAVA_HOME', 'CARGO_TARGET_DIR', 'TMP', 'TEMP', 'PATH')) {
        $item = Get-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
        if ($null -eq $item) { $snapshot[$name] = $null } else { $snapshot[$name] = [string]$item.Value }
    }
    return $snapshot
}

function Restore-ProcessEnvSnapshot {
    param([hashtable]$Snapshot)
    foreach ($name in @($Snapshot.Keys)) {
        if ($null -eq $Snapshot[$name]) {
            Remove-Item -LiteralPath ("Env:" + $name) -ErrorAction SilentlyContinue
        } else {
            Set-Item -LiteralPath ("Env:" + $name) -Value ([string]$Snapshot[$name])
        }
    }
}

function Invoke-WorkerInit {
    param($Layout, [string]$RepoRootPath, [bool]$DoDryRun)
    if ($SkipSeed -and $SeedSmoke) { throw "-SkipSeed and -SeedSmoke are mutually exclusive." }
    if ($ForceReseed -and $SkipSeed) { throw "-ForceReseed cannot be combined with -SkipSeed." }
    if ($SeedSmoke -and $Mode) { throw "-Mode is not valid with -Action init." }

    $existing = Read-WorkerEnv -EnvFile $Layout.EnvFile
    $existingSeed = $null
    if ($null -ne $existing -and $existing.seed) { $existingSeed = $existing.seed }
    $guPresent = Test-Path -LiteralPath $Layout.GradleUserHome -PathType Container
    $pgPresent = Test-Path -LiteralPath $Layout.ProjectGradleDir -PathType Container
    $seedGu = (-not $SkipSeed) -and ((-not $guPresent) -or $ForceReseed)
    $seedPg = (-not $SkipSeed) -and ((-not $pgPresent) -or $ForceReseed)

    if ($DoDryRun) {
        Write-Output ("dry-run: worker           : " + $Worker)
        Write-Output ("dry-run: repoRoot         : " + $RepoRootPath)
        Write-Output ("dry-run: worktree         : " + $Layout.Worktree + " [" + $Layout.Branch + " @ " + $Layout.Commit + "]")
        Write-Output ("dry-run: workerRoot       : " + $Layout.WorkerRoot)
        foreach ($entry in @(
            @{ Label = 'gradle-user'; Source = $Layout.GradleUserSource; Dest = $Layout.GradleUserHome; Present = $guPresent; Seed = $seedGu },
            @{ Label = 'project-gradle'; Source = $Layout.ProjectGradleSource; Dest = $Layout.ProjectGradleDir; Present = $pgPresent; Seed = $seedPg }
        )) {
            if ([bool]$entry.Seed) {
                if ($SeedSmoke) {
                    Write-Output ("dry-run: would seed  {0} at {1} from a synthetic -SeedSmoke fixture" -f $entry.Label, $entry.Dest)
                } else {
                    Write-Output ("dry-run: would seed  {0} at {1} from {2}" -f $entry.Label, $entry.Dest, $entry.Source)
                }
            } elseif ($SkipSeed) {
                Write-Output ("dry-run: would skip  {0} (-SkipSeed)" -f $entry.Label)
            } else {
                Write-Output ("dry-run: would reuse {0} at {1}" -f $entry.Label, $entry.Dest)
            }
        }
        Write-Output ("dry-run: would write env.json at " + $Layout.EnvFile)
        Write-Output "dry-run: no directories, caches, or env.json were created or modified."
        return
    }

    Assert-SafeWorkerRoot -Layout $Layout
    if ((Test-Path -LiteralPath $Layout.GradleUserHome) -and -not $guPresent) {
        throw "Worker gradle-user exists but is not a directory: $($Layout.GradleUserHome). Run -Action clean, then init."
    }
    if ((Test-Path -LiteralPath $Layout.ProjectGradleDir) -and -not $pgPresent) {
        throw "Worker project-gradle exists but is not a directory: $($Layout.ProjectGradleDir). Run -Action clean, then init."
    }

    foreach ($dir in @($Layout.WorkerRoot, $Layout.TmpDir, $Layout.LogsDir, $Layout.CargoTargetPerWorker)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }

    $now = Get-UtcTimestamp
    $durationGu = $null
    $durationPg = $null
    if ($seedGu -or $seedPg) {
        if ($SeedSmoke) {
            $fixtureRoot = Join-Path $Layout.WorkerRoot ('.smoke-fixture-' + [guid]::NewGuid().ToString('N'))
            New-Item -ItemType Directory -Force -Path $fixtureRoot | Out-Null
            try {
                New-SmokeFixtureTree -BaseDir $fixtureRoot
                if ($seedGu) {
                    Write-Step "seeding gradle-user from synthetic smoke fixture"
                    $durationGu = Copy-SeedTree -Source (Join-Path $fixtureRoot 'gradle-user') -Destination $Layout.GradleUserHome -Label 'gradle-user' -ParentDir $Layout.WorkerRoot
                }
                if ($seedPg) {
                    Write-Step "seeding project-gradle from synthetic smoke fixture"
                    $durationPg = Copy-SeedTree -Source (Join-Path $fixtureRoot 'project-gradle') -Destination $Layout.ProjectGradleDir -Label 'project-gradle' -ParentDir $Layout.WorkerRoot
                }
            } finally {
                if (Test-Path -LiteralPath $fixtureRoot) {
                    Remove-Item -LiteralPath $fixtureRoot -Recurse -Force -ErrorAction SilentlyContinue
                }
            }
        } else {
            if ($seedGu) {
                Write-Step ("seeding gradle-user from " + $Layout.GradleUserSource)
                $durationGu = Copy-SeedTree -Source $Layout.GradleUserSource -Destination $Layout.GradleUserHome -Label 'gradle-user' -ParentDir $Layout.WorkerRoot
            }
            if ($seedPg) {
                Write-Step ("seeding project-gradle from " + $Layout.ProjectGradleSource)
                $durationPg = Copy-SeedTree -Source $Layout.ProjectGradleSource -Destination $Layout.ProjectGradleDir -Label 'project-gradle' -ParentDir $Layout.WorkerRoot
            }
        }
    }

    $guPresent = Test-Path -LiteralPath $Layout.GradleUserHome -PathType Container
    $pgPresent = Test-Path -LiteralPath $Layout.ProjectGradleDir -PathType Container
    $complete = $guPresent -and $pgPresent
    $smoke = $false
    if ($seedGu -or $seedPg) {
        $smoke = [bool]$SeedSmoke
    } elseif ($null -ne $existingSeed -and $existingSeed.smokeFixtures) {
        $smoke = [bool]$existingSeed.smokeFixtures
    }
    $seedMode = if (-not $complete) { 'skipped' } elseif ($smoke) { 'smoke' } else { 'copied' }

    $previousDuration = $null
    $previousSeededAt = $null
    $previousGuAt = $null
    $previousPgAt = $null
    if ($null -ne $existingSeed) {
        if ($existingSeed.durationSeconds) { $previousDuration = $existingSeed.durationSeconds }
        if ($existingSeed.seededAt) { $previousSeededAt = [string]$existingSeed.seededAt }
        if ($existingSeed.gradleUserSeededAt) { $previousGuAt = [string]$existingSeed.gradleUserSeededAt }
        if ($existingSeed.projectGradleSeededAt) { $previousPgAt = [string]$existingSeed.projectGradleSeededAt }
    }
    $prevDurGu = $null
    $prevDurPg = $null
    if ($null -ne $previousDuration) {
        if ($previousDuration.gradleUser -ne $null) { $prevDurGu = $previousDuration.gradleUser }
        if ($previousDuration.projectGradle -ne $null) { $prevDurPg = $previousDuration.projectGradle }
    }
    $guSeededAt = $now
    if (-not $seedGu) { $guSeededAt = if ($previousGuAt) { $previousGuAt } elseif ($previousSeededAt) { $previousSeededAt } else { $null } }
    $pgSeededAt = $now
    if (-not $seedPg) { $pgSeededAt = if ($previousPgAt) { $previousPgAt } elseif ($previousSeededAt) { $previousSeededAt } else { $null } }
    $seededAt = $now
    if (-not ($seedGu -or $seedPg)) { $seededAt = $previousSeededAt }

    $seed = [ordered]@{
        mode                     = $seedMode
        complete                 = [bool]$complete
        smokeFixtures            = [bool]$smoke
        skipped                  = [bool]$SkipSeed
        seededAt                 = $seededAt
        gradleUserSeededAt       = $guSeededAt
        projectGradleSeededAt    = $pgSeededAt
        sourceRepoRoot           = $RepoRootPath
        gradleUserSource         = if ($smoke) { '<synthetic fixture>' } else { $Layout.GradleUserSource }
        projectGradleSource      = if ($smoke) { '<synthetic fixture>' } else { $Layout.ProjectGradleSource }
        durationSeconds          = [ordered]@{
            gradleUser    = if ($seedGu) { $durationGu } else { $prevDurGu }
            projectGradle = if ($seedPg) { $durationPg } else { $prevDurPg }
        }
        seededThisRun            = [ordered]@{
            gradleUser    = [bool]$seedGu
            projectGradle = [bool]$seedPg
        }
    }
    $rust = [ordered]@{
        isolated        = (-not [bool]$ShareRustTarget)
        cargoTargetDir  = if ($ShareRustTarget) { $Layout.SharedCargoTarget } else { $Layout.CargoTargetPerWorker }
        sharedTargetDir = if ($ShareRustTarget) { $Layout.SharedCargoTarget } else { $null }
    }
    Save-WorkerEnv -EnvFile $Layout.EnvFile -WorkerId $Worker -Layout $Layout -Seed $seed -Rust $rust `
        -ActionName 'init' -ExitCode 0 -Detail ("seedMode=$seedMode complete=$complete gradleUser=$seedGu projectGradle=$seedPg")

    Write-Output ("worker           : " + $Worker)
    Write-Output ("workerRoot       : " + $Layout.WorkerRoot)
    Write-Output ("worktree         : " + $Layout.Worktree + " [" + $Layout.Branch + " @ " + $Layout.Commit + "]")
    Write-Output ("gradle-user      : " + $(if ($seedGu) { 'seeded' } elseif ($guPresent) { 'reused' } else { 'absent (-SkipSeed)' }) + " -> " + $Layout.GradleUserHome)
    Write-Output ("project-gradle   : " + $(if ($seedPg) { 'seeded' } elseif ($pgPresent) { 'reused' } else { 'absent (-SkipSeed)' }) + " -> " + $Layout.ProjectGradleDir)
    if ($null -ne $durationGu) { Write-Output ("gradle-user copy : {0:N3} s" -f $durationGu) }
    if ($null -ne $durationPg) { Write-Output ("project-gradle copy: {0:N3} s" -f $durationPg) }
    Write-Output ("seed mode        : " + $seedMode + " (complete=" + $complete + ", smokeFixtures=" + $smoke + ")")
    Write-Output ("cargoTargetDir   : " + $rust.cargoTargetDir + " (isolated=" + $rust.isolated + ")")
    Write-Output ("env.json         : " + $Layout.EnvFile)
    if (-not $complete) {
        Write-Warning "Worker skeleton is initialized but caches are not seeded; build-java/test-java will refuse to run. Re-run init without -SkipSeed."
    }
}

function Invoke-WorkerStatus {
    param($Layout)
    $exists = Test-Path -LiteralPath $Layout.WorkerRoot -PathType Container
    $envObj = Read-WorkerEnv -EnvFile $Layout.EnvFile
    Write-Output ("worker           : " + $Worker)
    if (-not $exists) { $state = 'not initialized' }
    elseif ($null -eq $envObj) { $state = 'directory present but env.json missing (incomplete init)' }
    else { $state = 'initialized' }
    Write-Output ("state            : " + $state)
    Write-Output ("repoRoot         : " + $Layout.RepoRoot)
    Write-Output ("worktree         : " + $Layout.Worktree)
    Write-Output ("branch           : " + $Layout.Branch)
    Write-Output ("commit           : " + $Layout.Commit)
    Write-Output ("workerRoot       : " + $Layout.WorkerRoot)
    Write-Output ("env.json         : " + $Layout.EnvFile)
    Write-Output "sizes:"
    foreach ($entry in @(
        @{ Label = 'gradle-user'; Path = $Layout.GradleUserHome },
        @{ Label = 'project-gradle'; Path = $Layout.ProjectGradleDir },
        @{ Label = 'cargo-target'; Path = $Layout.CargoTargetPerWorker },
        @{ Label = 'tmp'; Path = $Layout.TmpDir },
        @{ Label = 'logs'; Path = $Layout.LogsDir },
        @{ Label = 'worker-total'; Path = $Layout.WorkerRoot }
    )) {
        $stats = Get-DirStats -Path $entry.Path
        $sizeText = '{0:N2} MiB / {1} bytes / {2} files' -f ($stats.Bytes / 1MB), $stats.Bytes, $stats.Files
        Write-Output ("  {0,-14}: {1} [{2}]" -f $entry.Label, $entry.Path, $sizeText)
    }
    if ($null -eq $envObj) {
        Write-Output "env: missing env.json (run -Action init)"
        return
    }
    Write-Output "env:"
    Write-Output ("  schemaVersion  : " + $envObj.schemaVersion)
    Write-Output ("  worker         : " + $envObj.worker)
    Write-Output ("  createdAt      : " + $envObj.createdAt)
    Write-Output ("  updatedAt      : " + $envObj.updatedAt)
    Write-Output ("  lastAction     : " + $envObj.lastAction + " (exit " + $envObj.lastExitCode + ")")
    Write-Output ("  env.worktree   : " + $envObj.worktree)
    Write-Output ("  env.branch     : " + $envObj.branch)
    Write-Output ("  env.commit     : " + $envObj.commit)
    if ($null -ne $envObj.paths) {
        Write-Output ("  gradleUserHome : " + $envObj.paths.gradleUserHome)
        Write-Output ("  projectGradleDir: " + $envObj.paths.projectGradleDir)
        Write-Output ("  cargoTargetDir : " + $envObj.paths.cargoTargetDir)
        Write-Output ("  tmpDir         : " + $envObj.paths.tmpDir)
        Write-Output ("  logsDir        : " + $envObj.paths.logsDir)
    }
    if ($null -ne $envObj.seed) {
        Write-Output ("  seed.mode      : " + $envObj.seed.mode + " (complete=" + $envObj.seed.complete + ", smokeFixtures=" + $envObj.seed.smokeFixtures + ", skipped=" + $envObj.seed.skipped + ")")
        Write-Output ("  seed.seededAt  : " + $envObj.seed.seededAt)
        Write-Output ("  seed.gradleUser: " + $envObj.seed.gradleUserSource)
        Write-Output ("  seed.projectGradle: " + $envObj.seed.projectGradleSource)
        if ($null -ne $envObj.seed.durationSeconds) {
            Write-Output ("  seed.durationSeconds: gradleUser=" + $envObj.seed.durationSeconds.gradleUser + ", projectGradle=" + $envObj.seed.durationSeconds.projectGradle)
        }
    }
    if ($null -ne $envObj.rust) {
        Write-Output ("  rust.isolated  : " + $envObj.rust.isolated)
        Write-Output ("  rust.targetDir : " + $envObj.rust.cargoTargetDir)
    }
}

function Invoke-WorkerClean {
    param($Layout, [bool]$DoDryRun)
    Assert-SafeWorkerRoot -Layout $Layout
    if (-not (Test-Path -LiteralPath $Layout.WorkerRoot)) {
        Write-Output ("worker           : " + $Worker)
        Write-Output ("workerRoot       : " + $Layout.WorkerRoot)
        Write-Output "clean            : nothing to remove"
        return
    }
    if ($DoDryRun) {
        Write-Output ("dry-run: would remove worker directory: " + $Layout.WorkerRoot)
        return
    }
    try {
        Remove-Item -LiteralPath $Layout.WorkerRoot -Recurse -Force -ErrorAction Stop
    } catch {
        throw "Could not remove worker directory $($Layout.WorkerRoot): $($_.Exception.Message). Ensure no build/Java process is using it and retry."
    }
    Write-Output ("worker           : " + $Worker)
    Write-Output ("removed          : " + $Layout.WorkerRoot)
}

function Invoke-JavaGradle {
    param($Layout, [string]$Kind, [bool]$DoDryRun)
    $taskLine = $Mode
    if (-not $taskLine) {
        if ($Kind -eq 'test-java') { $taskLine = 'test' } else { $taskLine = 'build' }
    }
    if ($taskLine -notmatch '^[A-Za-z0-9_.:-]+( +[A-Za-z0-9_.:-]+)*$') {
        throw "Mode for $Kind must be a space-separated list of Gradle task names (for example 'build' or 'test'); got '$taskLine'."
    }
    $tasks = @($taskLine -split '\s+' | Where-Object { $_ -ne '' })
    $jdk = Resolve-FullJdk -Explicit $JdkHome -RepoRootPath $Layout.RepoRoot
    $javaMod = Join-Path $Layout.Worktree 'java-mod'
    $gradlew = Join-Path $javaMod 'gradlew.bat'
    if (-not (Test-Path -LiteralPath $gradlew -PathType Leaf)) {
        throw "No Gradle wrapper at $gradlew. Check that -Worktree is the Redstone Renderer checkout."
    }
    $gradleArgs = @(
        '--offline', '--no-daemon', '--console=plain',
        '--gradle-user-home', $Layout.GradleUserHome,
        '--project-cache-dir', $Layout.ProjectGradleDir,
        '-Dorg.gradle.java.installations.auto-detect=false',
        '-Dorg.gradle.java.installations.auto-download=false',
        ('-Dorg.gradle.java.installations.paths=' + $jdk)
    ) + $tasks
    $displayCommand = (Format-Arg $gradlew) + ' ' + (($gradleArgs | ForEach-Object { Format-Arg ([string]$_) }) -join ' ')

    if ($DoDryRun) {
        Write-Output ("dry-run: action          : " + $Kind)
        Write-Output ("dry-run: java-mod        : " + $javaMod)
        Write-Output ("dry-run: JAVA_HOME       : " + $jdk)
        Write-Output ("dry-run: GRADLE_USER_HOME: " + $Layout.GradleUserHome)
        Write-Output ("dry-run: project cache   : " + $Layout.ProjectGradleDir)
        Write-Output ("dry-run: command         : " + $displayCommand)
        Write-Output "dry-run: no build was run and no env.json was modified."
        return
    }

    $envObj = Read-WorkerEnv -EnvFile $Layout.EnvFile
    if ($null -eq $envObj) {
        throw "Worker '$Worker' is not initialized (missing $($Layout.EnvFile)). Run -Action init -Worker '$Worker' -Worktree '$($Layout.Worktree)' first."
    }
    if ($null -ne $envObj.seed -and $envObj.seed.smokeFixtures) {
        throw "Worker '$Worker' holds synthetic -SeedSmoke fixtures, not real Gradle caches. Refusing to run Gradle. Run -Action clean, then init without -SeedSmoke."
    }
    if ($null -ne $envObj.seed -and $envObj.seed.complete -eq $false) {
        throw "Worker '$Worker' has no complete seeded Gradle caches (seed.complete=false). Run -Action init -Worker '$Worker' without -SkipSeed first."
    }
    if (-not (Test-Path -LiteralPath $Layout.GradleUserHome -PathType Container) -or
        -not (Test-Path -LiteralPath $Layout.ProjectGradleDir -PathType Container)) {
        throw "Worker '$Worker' cache directories are missing. Run -Action init -Worker '$Worker' (without -SkipSeed) first."
    }
    New-Item -ItemType Directory -Force -Path $Layout.LogsDir, $Layout.TmpDir | Out-Null
    $stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss-fff')
    $log = Join-Path $Layout.LogsDir ($Kind + '-' + $stamp + '.log')

    $snapshot = Save-ProcessEnvSnapshot
    $oldEap = $ErrorActionPreference
    $rc = 1
    try {
        $env:GRADLE_USER_HOME = $Layout.GradleUserHome
        $env:JAVA_HOME = $jdk
        $env:TMP = $Layout.TmpDir
        $env:TEMP = $Layout.TmpDir
        $env:PATH = (Join-Path $jdk 'bin') + ';' + $env:PATH
        Write-Step ("running Gradle in " + $javaMod)
        Write-Step ("JAVA_HOME=" + $jdk)
        Write-Step ("GRADLE_USER_HOME=" + $Layout.GradleUserHome + " ; project cache=" + $Layout.ProjectGradleDir)
        Write-Step ("log=" + $log)
        Push-Location -LiteralPath $javaMod
        try {
            $ErrorActionPreference = 'Continue'
            & $gradlew @gradleArgs 2>&1 | ForEach-Object {
                # PowerShell 5.1 wraps native stderr in ErrorRecord objects. Unwrap
                # them so the console/log contain the program's actual line, not
                # NativeCommandError / RemoteException formatting noise.
                if ($_ -is [System.Management.Automation.ErrorRecord]) {
                    Write-Output ([string]$_.Exception.Message)
                } else {
                    Write-Output ([string]$_)
                }
            } | Tee-Object -FilePath $log | ForEach-Object { Write-Host $_ }
            $rc = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $oldEap
            Pop-Location
        }
    } finally {
        $ErrorActionPreference = $oldEap
        Restore-ProcessEnvSnapshot -Snapshot $snapshot
    }
    if ($null -eq $rc) { $rc = 1 } else { $rc = [int]$rc }

    Save-WorkerEnv -EnvFile $Layout.EnvFile -WorkerId $Worker -Layout $Layout -Seed $envObj.seed -Rust $envObj.rust `
        -ActionName $Kind -ExitCode $rc -Detail ("tasks=" + ($tasks -join ' ') + " log=" + $log)
    Write-Output ("action           : " + $Kind)
    Write-Output ("tasks            : " + ($tasks -join ' '))
    Write-Output ("exitCode         : " + $rc)
    Write-Output ("log              : " + $log)
    if ($rc -ne 0) {
        Write-Host ("[worker-isolation] Gradle failed with exit code " + $rc)
        exit $rc
    }
    Write-Output "Gradle completed successfully."
}

function Invoke-RustBuild {
    param($Layout, [bool]$DoDryRun)
    $profile = 'release'
    if ($Mode) { $profile = $Mode.ToLowerInvariant() }
    if ($profile -ne 'release' -and $profile -ne 'debug') {
        throw "Mode for build-rust must be 'release' or 'debug' (default release); got '$Mode'."
    }
    $effectiveTarget = if ($ShareRustTarget) { $Layout.SharedCargoTarget } else { $Layout.CargoTargetPerWorker }
    $rustState = [ordered]@{
        isolated        = (-not [bool]$ShareRustTarget)
        cargoTargetDir  = $effectiveTarget
        sharedTargetDir = if ($ShareRustTarget) { $Layout.SharedCargoTarget } else { $null }
    }
    $renderer = Join-Path $Layout.Worktree 'renderer'
    $manifest = Join-Path $renderer 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) {
        throw "No renderer/Cargo.toml in worktree $($Layout.Worktree). Check -Worktree."
    }
    $cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
    if ($null -eq $cargoCommand) { throw "cargo.exe was not found on PATH. Install the pinned Rust toolchain first." }
    $cargo = $cargoCommand.Source
    $vcvars = Resolve-Dx12VcVars $VcVars
    $profileFlag = ''
    if ($profile -eq 'release') { $profileFlag = '--release' }
    $lockedFlag = ''
    if (Test-Path -LiteralPath (Join-Path $renderer 'Cargo.lock') -PathType Leaf) { $lockedFlag = '--locked' }
    $stamp = (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss-fff')
    $log = Join-Path $Layout.LogsDir ('build-rust-' + $stamp + '.log')
    $cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $renderer + '" && "' + $cargo + '" build ' +
        $profileFlag + ' ' + $lockedFlag + ' --manifest-path "' + $manifest + '" > "' + $log + '" 2>&1'
    $built = Join-Path (Join-Path $effectiveTarget $profile) 'redstone_native.dll'
    $outDir = Join-Path $renderer 'out'
    $dll = Join-Path $outDir 'dx12_mc.dll'

    if ($DoDryRun) {
        Write-Output ("dry-run: action            : build-rust")
        Write-Output ("dry-run: profile           : " + $profile)
        Write-Output ("dry-run: renderer          : " + $renderer)
        Write-Output ("dry-run: CARGO_TARGET_DIR  : " + $effectiveTarget + " (isolated=" + $rustState.isolated + ")")
        Write-Output ("dry-run: TMP/TEMP          : " + $Layout.TmpDir)
        Write-Output ("dry-run: vcvars            : " + $vcvars)
        Write-Output ("dry-run: command           : " + $cmdLine)
        Write-Output ("dry-run: would stage       : " + $built + " -> " + $dll)
        Write-Output "dry-run: no build was run and no env.json was modified."
        return
    }

    $envObj = Read-WorkerEnv -EnvFile $Layout.EnvFile
    if ($null -eq $envObj) {
        throw "Worker '$Worker' is not initialized (missing $($Layout.EnvFile)). Run -Action init -Worker '$Worker' -Worktree '$($Layout.Worktree)' first."
    }
    New-Item -ItemType Directory -Force -Path $Layout.LogsDir, $Layout.TmpDir, $effectiveTarget | Out-Null
    $snapshot = Save-ProcessEnvSnapshot
    $oldEap = $ErrorActionPreference
    $rc = 1
    try {
        $env:CARGO_TARGET_DIR = $effectiveTarget
        $env:TMP = $Layout.TmpDir
        $env:TEMP = $Layout.TmpDir
        Write-Step ("running cargo build (" + $profile + ") in " + $renderer)
        Write-Step ("CARGO_TARGET_DIR=" + $effectiveTarget)
        Write-Step ("log=" + $log)
        $ErrorActionPreference = 'Continue'
        & cmd.exe /d /c $cmdLine | Out-Null
        $rc = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $oldEap
        Restore-ProcessEnvSnapshot -Snapshot $snapshot
    }
    if ($null -eq $rc) { $rc = 1 } else { $rc = [int]$rc }

    $out = Get-Content -LiteralPath $log -ErrorAction SilentlyContinue
    $out | ForEach-Object {
        $line = [string]$_
        if ($line -match 'error|warning|Compiling redstone|Finished') { Write-Host ("  " + $line) }
    }
    if ($rc -ne 0) {
        if ($out) { $out | Select-Object -Last 40 | ForEach-Object { Write-Host ("  " + [string]$_) } }
        Save-WorkerEnv -EnvFile $Layout.EnvFile -WorkerId $Worker -Layout $Layout -Seed $envObj.seed -Rust $rustState `
            -ActionName 'build-rust' -ExitCode $rc -Detail ("profile=" + $profile + " log=" + $log)
        Write-Output ("action           : build-rust")
        Write-Output ("profile          : " + $profile)
        Write-Output ("exitCode         : " + $rc)
        Write-Output ("log              : " + $log)
        Write-Host ("[worker-isolation] cargo build failed with exit code " + $rc)
        exit $rc
    }
    if (-not (Test-Path -LiteralPath $built -PathType Leaf)) {
        throw "cargo reported success but no DLL was produced at $built (CARGO_TARGET_DIR=$effectiveTarget, profile=$profile)."
    }
    New-Item -ItemType Directory -Force -Path $outDir | Out-Null
    Copy-Item -LiteralPath $built -Destination $dll -Force
    $pdb = Join-Path (Join-Path $effectiveTarget $profile) 'redstone_native.pdb'
    if (Test-Path -LiteralPath $pdb -PathType Leaf) {
        Copy-Item -LiteralPath $pdb -Destination (Join-Path $outDir 'dx12_mc.pdb') -Force
    }
    $dllItem = Get-Item -LiteralPath $dll
    $dllSha = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant()
    $shaSidecar = Join-Path $outDir 'dx12_mc.sha256'
    [IO.File]::WriteAllText($shaSidecar, ($dllSha + "  dx12_mc.dll`n"), (New-Object System.Text.UTF8Encoding($false)))

    Save-WorkerEnv -EnvFile $Layout.EnvFile -WorkerId $Worker -Layout $Layout -Seed $envObj.seed -Rust $rustState `
        -ActionName 'build-rust' -ExitCode 0 -Detail ("profile=" + $profile + " log=" + $log)
    Write-Output ("action           : build-rust")
    Write-Output ("profile          : " + $profile)
    Write-Output ("CARGO_TARGET_DIR : " + $effectiveTarget + " (isolated=" + $rustState.isolated + ")")
    Write-Output ("dll              : " + $dll + " (" + $dllItem.Length + " bytes, sha256=" + $dllSha + ")")
    Write-Output ("sha256 sidecar   : " + $shaSidecar)
    Write-Output ("log              : " + $log)
}

try {
    $resolvedRepoRoot = Resolve-CanonicalRepoRoot -Explicit $RepoRoot
    $worktreeContext = Resolve-WorktreeContext -Explicit $Worktree -DefaultRoot $resolvedRepoRoot
    $layout = Get-WorkerLayout -RepoRootPath $resolvedRepoRoot -WorkerId $Worker -WorktreeContext $worktreeContext

    if ($Action -ne 'init' -and ($ForceReseed -or $SkipSeed -or $SeedSmoke)) {
        throw "-ForceReseed, -SkipSeed, and -SeedSmoke are only valid with -Action init."
    }
    if ($Action -ne 'init' -and $Action -ne 'build-rust' -and $ShareRustTarget) {
        throw "-ShareRustTarget is only valid with -Action init or -Action build-rust."
    }
    if ($Action -eq 'init' -and $Mode) {
        throw "-Mode is not valid with -Action init."
    }
    if (($Action -eq 'status' -or $Action -eq 'clean') -and $Mode) {
        throw "-Mode is only valid with -Action build-java, test-java, or build-rust."
    }

    switch ($Action) {
        'init' {
            Invoke-WorkerInit -Layout $layout -RepoRootPath $resolvedRepoRoot -DoDryRun ([bool]$DryRun)
        }
        'status' {
            Invoke-WorkerStatus -Layout $layout
        }
        'clean' {
            Invoke-WorkerClean -Layout $layout -DoDryRun ([bool]$DryRun)
        }
        'build-java' {
            Invoke-JavaGradle -Layout $layout -Kind 'build-java' -DoDryRun ([bool]$DryRun)
        }
        'test-java' {
            Invoke-JavaGradle -Layout $layout -Kind 'test-java' -DoDryRun ([bool]$DryRun)
        }
        'build-rust' {
            Invoke-RustBuild -Layout $layout -DoDryRun ([bool]$DryRun)
        }
    }
} catch {
    Write-Host ("[worker-isolation] ERROR: " + $_.Exception.Message)
    exit 1
}
