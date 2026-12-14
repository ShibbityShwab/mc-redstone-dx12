# common.ps1 - shared path / environment resolution for the DX12-26.4 scripts.
#
# Dot-source it from a script in this directory:
#     . (Join-Path $PSScriptRoot 'common.ps1')
#
# Why this file exists: the scripts used to hardcode
#   C:\Users\<user>\...\default-workspace            (the author's machine)
# and its live build trees (dx12native\, dx12port-loom-26.4\, bench\).  The repo
# now owns the sources (native\, java-mod\, scripts\), so every path is derived
# from THIS checkout.  Anything that cannot live in the repo (JDK, MSVC, CMake,
# Ninja, the NVIDIA NGX SDK, AMD's signed FSR runtime DLLs, the Prism instance)
# is resolved in this order:
#
#     1. explicit script parameter
#     2. environment variable (see the name in each resolver)
#     3. repo-relative location, or a program on PATH
#     4. legacy machine layout beside the repo (documented fallback, logged)
#     5. a thrown error that says what to set
#
# Nothing here writes outside the repo.  Keep it dependency-free: it is dot-sourced
# by build, deploy and bench scripts and must parse on stock Windows PowerShell 5.1.

function Write-Dx12Step([string]$Message) {
    Write-Host ("[dx12] " + $Message)
}

function Get-Dx12RepoRoot([string]$Explicit) {
    if ($Explicit) {
        if (-not (Test-Path $Explicit)) { throw "repo root not found: $Explicit" }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    # scripts\common.ps1 -> scripts -> repo root
    return (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
}

function Get-Dx12LegacyWorkspace([string]$RepoRoot) {
    # The pre-repo layout kept dx12native\, dx12port-loom-26.4\, bench\, tools\ and
    # .tmp\ as siblings of the checkout.  Only used as a last-resort fallback for
    # assets that cannot be committed (SDKs, signed binaries); never for sources.
    return [IO.Path]::GetDirectoryName($RepoRoot)
}

function Find-Dx12Existing([string[]]$Candidates) {
    foreach ($c in $Candidates) {
        if ($c -and (Test-Path -LiteralPath $c)) {
            return (Resolve-Path -LiteralPath $c).Path
        }
    }
    return $null
}

function Get-Dx12VersionedChild([string[]]$Globs) {
    # Highest-sorting match wins, so jdk-25.0.5.1+2 beats jdk-25.0.1.
    foreach ($g in $Globs) {
        $hits = @(Get-ChildItem -Path $g -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
        if ($hits.Count -gt 0) { return $hits[0].FullName }
    }
    return $null
}

function Resolve-Dx12Jdk([string]$Explicit, [string]$RepoRoot) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_JDK_HOME) { $candidates += $env:DX12_JDK_HOME }
    if ($env:JAVA_HOME) { $candidates += $env:JAVA_HOME }
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }

    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $hit = Get-Dx12VersionedChild @(
        (Join-Path $env:ProgramFiles 'Java\jdk-25*'),
        (Join-Path $env:ProgramFiles 'Eclipse Adoptium\jdk-25*'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Eclipse Adoptium\jdk-25*'),
        (Join-Path $legacy 'remixfeas\jdk\jdk-25*'),
        (Join-Path $legacy 'jdk\jdk-25*'),
        (Join-Path $legacy 'jdk-25*')
    )
    if ($hit) {
        Write-Dx12Step ("JDK not set explicitly; using auto-detected " + $hit)
        return $hit
    }
    throw ("JDK 25 not found. Pass -JdkHome <path>, or set DX12_JDK_HOME / JAVA_HOME. " +
        "(Searched Program Files, Eclipse Adoptium, and the legacy layout beside the repo.)")
}

function Resolve-Dx12Ngx([string]$Explicit, [string]$RepoRoot) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_NGX_ROOT) { $candidates += $env:DX12_NGX_ROOT }
    $candidates += (Join-Path $RepoRoot 'native\third_party\dlss')
    $candidates += (Join-Path $RepoRoot 'DLSS')
    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $candidates += (Join-Path $legacy 'dx12native\DLSS')
    foreach ($c in $candidates) {
        if (-not $c) { continue }
        $header = Join-Path $c 'include\nvsdk_ngx.h'
        $lib = Join-Path $c 'lib\Windows_x86_64\x64\nvsdk_ngx_d.lib'
        if ((Test-Path -LiteralPath $header) -and (Test-Path -LiteralPath $lib)) {
            return (Resolve-Path -LiteralPath $c).Path
        }
    }
    throw ("NVIDIA NGX (DLSS) SDK not found. Pass -NgxRoot <sdk-root> or set DX12_NGX_ROOT; " +
        "the directory must contain include\nvsdk_ngx.h and lib\Windows_x86_64\x64\nvsdk_ngx_d.lib. " +
        "It is not committed to the repo (NVIDIA SDK).")
}

function Resolve-Dx12Cmake([string]$Explicit, [string]$RepoRoot) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_CMAKE) { $candidates += $env:DX12_CMAKE }
    $cmd = Get-Command cmake.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $candidates += (Get-Dx12VersionedChild @((Join-Path $legacy 'tools\cmake\*\bin\cmake.exe')))
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    throw "cmake.exe not found. Add CMake to PATH, or pass -CmakeExe / set DX12_CMAKE."
}

function Resolve-Dx12Ninja([string]$Explicit, [string]$RepoRoot) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_NINJA) { $candidates += $env:DX12_NINJA }
    $cmd = Get-Command ninja.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $candidates += (Join-Path $legacy 'tools\ninja\ninja.exe')
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    throw "ninja.exe not found. Add Ninja to PATH, or pass -NinjaExe / set DX12_NINJA."
}

function Resolve-Dx12VcVars([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_VCVARS) { $candidates += $env:DX12_VCVARS }
    $candidates += 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
    $candidates += 'C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
    $candidates += 'C:\Program Files (x86)\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat'
    $candidates += 'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat'
    $candidates += 'C:\Program Files (x86)\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat'
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    throw ("vcvars64.bat not found (MSVC 2022 Build Tools). Install the C++ toolchain, " +
        "or pass -VcVars / set DX12_VCVARS.")
}

function Resolve-Dx12PrismInstances([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:PRISM_INSTANCES) { $candidates += $env:PRISM_INSTANCES }
    $candidates += (Join-Path $env:APPDATA 'PrismLauncher\instances')
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    throw "Prism Launcher instances directory not found. Pass -PrismInstances or set PRISM_INSTANCES."
}

function Resolve-Dx12Instance([string]$Explicit) {
    if ($Explicit) { return $Explicit }
    if ($env:DX12_INSTANCE) { return $env:DX12_INSTANCE }
    return 'DX12-26.4'
}

function Resolve-Dx12PrismExe([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_PRISMLAUNCHER) { $candidates += $env:DX12_PRISMLAUNCHER }
    $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\PrismLauncher\prismlauncher.exe')
    $candidates += (Join-Path $env:ProgramFiles 'PrismLauncher\prismlauncher.exe')
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    throw "prismlauncher.exe not found. Pass -PrismExe or set DX12_PRISMLAUNCHER."
}

function Resolve-Dx12Python([string]$Explicit) {
    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:DX12_PYTHON) { $candidates += $env:DX12_PYTHON }
    $cmd = Get-Command python.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates += (Join-Path $env:USERPROFILE '.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe')
    $hit = Find-Dx12Existing $candidates
    if ($hit) { return $hit }
    return 'python'   # let the caller fail with the shell's own message
}

# AMD's signed FSR runtime DLLs cannot be committed.  Map the instance filename to
# the filename a downloaded FSR SDK arranges it as, and look in the usual places.
function Find-Dx12FsrDll([string]$InstanceName, [string]$SdkName, [string]$RepoRoot, [string]$ExplicitDir) {
    $dirs = @()
    if ($ExplicitDir) { $dirs += $ExplicitDir }
    if ($env:DX12_FSR_DLL_DIR) { $dirs += $env:DX12_FSR_DLL_DIR }
    $dirs += (Join-Path $RepoRoot 'native\runtime')
    $dirs += (Join-Path $RepoRoot 'tools\fsr-sdk-2.4\signedbin')
    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $dirs += (Join-Path $legacy 'tools\fsr-sdk-2.4\signedbin')
    $dirs += (Join-Path $legacy '.tmp\fsr4test')
    $dirs += (Join-Path $legacy '.tmp\rrprobe')
    $dirs += (Join-Path $legacy 'remixfeas\opti')
    foreach ($d in $dirs) {
        if (-not $d) { continue }
        foreach ($n in @($SdkName, $InstanceName)) {
            $p = Join-Path $d $n
            if (Test-Path -LiteralPath $p) { return (Resolve-Path -LiteralPath $p).Path }
        }
    }
    return $null
}

function Resolve-Dx12FabricApi([string]$Explicit, [string]$RepoRoot, [string]$McDir) {
    if ($Explicit) {
        if (-not (Test-Path -LiteralPath $Explicit)) { throw "fabric-api jar not found: $Explicit" }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    if ($env:DX12_FABRIC_API_JAR) {
        if (-not (Test-Path -LiteralPath $env:DX12_FABRIC_API_JAR)) {
            throw "DX12_FABRIC_API_JAR points at a missing file: $($env:DX12_FABRIC_API_JAR)"
        }
        return (Resolve-Path -LiteralPath $env:DX12_FABRIC_API_JAR).Path
    }
    # Only a real mods\ directory is searched. Passing a FILE to Get-ChildItem used to return
    # that file, so a jar that had been written to a file named `mods` was reported as the
    # installed Fabric API (install QA finding F1).
    $modsDir = Join-Path $McDir 'mods'
    if (Test-Path -LiteralPath $modsDir -PathType Container) {
        $installed = Get-ChildItem -LiteralPath $modsDir -File -Filter 'fabric-api-*.jar' -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($installed) { return $installed.FullName }
    }
    $legacy = Get-Dx12LegacyWorkspace $RepoRoot
    $cands = @(
        (Join-Path $RepoRoot 'native\runtime\fabric-api-0.169.2+26.4.jar'),
        (Join-Path $legacy '.tmp\fabric-api-26.4\fabric-api-0.169.2+26.4.jar')
    )
    $hit = Find-Dx12Existing $cands
    if ($hit) { return $hit }
    return $null
}

function Get-Dx12ShortHash([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return 'missing' }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.Substring(0, 16).ToLowerInvariant()
}
