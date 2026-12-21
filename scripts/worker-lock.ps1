#requires -Version 5.1
<#
.SYNOPSIS
  Named-mutex wrapper for exclusive, non-cache resources (GPU/bench, live client, etc.).

.DESCRIPTION
  Acquires a Windows named mutex "Global\DX12.WorkerLock.<Name>" and holds it while
  the optional -FilePath command runs. The mutex is released in a finally block,
  including when the child command fails. If the previous owner crashed, the
  abandoned mutex is acquired with a warning rather than deadlocking the fleet.

  This helper is advisory: it complements, and never replaces, the factory GPU /
  client lease (factory/cli.py lease) or the one-agent-owns-the-client rule. Do
  not wrap Gradle/Loom builds in a global lock to avoid corrupting caches; use
  scripts/worker-isolation.ps1 per-worker copies for those.

  Exit codes:
    0   lock acquired and command succeeded (or HoldSeconds completed)
    3   timed out waiting for the named mutex
    other
        exit code of the child -FilePath command
    1   usage/lock error or unhandled exception

.PARAMETER Name
  Safe lock name, ^[a-z0-9_-]{1,64}$. Examples: gpu, client, gpu-client, bench.

.PARAMETER TimeoutSeconds
  Seconds to wait for the mutex before failing with exit code 3. Default 30.
  Use 0 to fail immediately when another agent holds the lock.

.PARAMETER FilePath
  Optional script/executable to run while holding the lock. A .ps1 file is run
  in a child Windows PowerShell process with -NoProfile -ExecutionPolicy Bypass
  -File, so its exit code is preserved and its 'exit' cannot skip mutex release.

.PARAMETER ArgumentLine
  Optional Windows command-line arguments for -FilePath, passed as one string.
  Example: -ArgumentLine '-Mode matrix -Tag ab'
  Arguments are parsed with CommandLineToArgvW rules; quote values with spaces.
  When calling worker-lock.ps1 through "powershell.exe -File", this one-string
  form avoids PowerShell's array-parameter binding behavior.

.PARAMETER HoldSeconds
  With no -FilePath, hold the mutex for this many seconds and exit. Useful for
  manual windows and for testing contention. Not valid together with -FilePath.

.PARAMETER DryRun
  Validate and print the mutex name/command without waiting for or acquiring it.

.EXAMPLE
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-lock.ps1 `
    -Name gpu -TimeoutSeconds 300 -FilePath .\scripts\bench.ps1 `
    -ArgumentLine '-Mode matrix -Scenarios bench\scenarios\sun-times.json -Tag alice'

.EXAMPLE
  # Probe only: exit 0 when free, exit 3 when held.
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-lock.ps1 `
    -Name client -TimeoutSeconds 0
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateScript({
        if ($_ -notmatch '^[a-z0-9_-]{1,64}$') {
            throw "Name must match ^[a-z0-9_-]{1,64}$ (lowercase letters, digits, underscore, hyphen)."
        }
        return $true
    })]
    [string]$Name,

    [string]$FilePath = '',
    [string]$ArgumentLine = '',
    [ValidateRange(0, 86400)]
    [int]$TimeoutSeconds = 30,
    [ValidateRange(0, 86400)]
    [int]$HoldSeconds = 0,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'

function Write-LockStep {
    param([string]$Message)
    Write-Host ("[worker-lock] " + $Message)
}

function ConvertFrom-ArgumentLine {
    param([string]$Line)
    if ([string]::IsNullOrWhiteSpace($Line)) { return @() }
    if (-not ('Dx12WorkerLock.Argv' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
namespace Dx12WorkerLock {
    public static class Argv {
        [DllImport("shell32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        private static extern IntPtr CommandLineToArgvW(string lpCmdLine, out int pNumArgs);
        [DllImport("kernel32.dll")]
        private static extern IntPtr LocalFree(IntPtr hLocal);
        public static string[] Split(string argumentLine) {
            int argc;
            IntPtr argv = CommandLineToArgvW("worker-lock.exe " + argumentLine, out argc);
            if (argv == IntPtr.Zero) {
                throw new Win32Exception(Marshal.GetLastWin32Error(), "CommandLineToArgvW failed");
            }
            try {
                if (argc <= 1) { return new string[0]; }
                string[] result = new string[argc - 1];
                for (int i = 1; i < argc; i++) {
                    IntPtr p = Marshal.ReadIntPtr(argv, i * IntPtr.Size);
                    result[i - 1] = Marshal.PtrToStringUni(p);
                }
                return result;
            } finally {
                LocalFree(argv);
            }
        }
    }
}
'@
    }
    return @([Dx12WorkerLock.Argv]::Split($Line))
}

$mutexName = 'Global\DX12.WorkerLock.' + $Name
$resolvedFile = $null
$childArgs = @()

if ($FilePath) {
    if ($HoldSeconds -gt 0) {
        Write-LockStep "ERROR: -HoldSeconds cannot be combined with -FilePath."
        exit 1
    }
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        Write-LockStep ("ERROR: -FilePath not found: " + $FilePath)
        exit 1
    }
    $resolvedFile = (Resolve-Path -LiteralPath $FilePath).Path
    try {
        $childArgs = @(ConvertFrom-ArgumentLine -Line $ArgumentLine)
    } catch {
        Write-LockStep ("ERROR: could not parse -ArgumentLine: " + $_.Exception.Message)
        exit 1
    }
} elseif ($ArgumentLine) {
    Write-LockStep "ERROR: -ArgumentLine requires -FilePath."
    exit 1
}

$describeCommand = ''
if ($resolvedFile) {
    $describeCommand = $resolvedFile
    if ($childArgs.Count -gt 0) {
        $describeCommand = $describeCommand + ' ' + (($childArgs | ForEach-Object {
            if ([string]$_ -match '[\s"]') { '"' + ([string]$_ -replace '"', '\"') + '"' } else { [string]$_ }
        }) -join ' ')
    }
}
if ($DryRun) {
    Write-LockStep ("dry-run: mutex   : " + $mutexName)
    Write-LockStep ("dry-run: timeout : " + $TimeoutSeconds + " s")
    if ($describeCommand) { Write-LockStep ("dry-run: command : " + $describeCommand) }
    elseif ($HoldSeconds -gt 0) { Write-LockStep ("dry-run: would hold for " + $HoldSeconds + " s") }
    else { Write-LockStep "dry-run: probe only (would try to acquire and release immediately)" }
    exit 0
}

$mutex = $null
$held = $false
$exitCode = 0
try {
    $mutex = New-Object System.Threading.Mutex($false, $mutexName)
    try {
        $held = $mutex.WaitOne([TimeSpan]::FromSeconds($TimeoutSeconds))
    } catch [System.Threading.AbandonedMutexException] {
        # Ownership transfers to the waiter when the previous owner dies.
        $held = $true
        Write-Warning ("[worker-lock] previous owner of " + $mutexName + " exited without releasing; acquired the abandoned mutex.")
    }
    if (-not $held) {
        Write-LockStep ("TIMEOUT after " + $TimeoutSeconds + " s waiting for " + $mutexName + " (holder still active).")
        $exitCode = 3
    } else {
        Write-LockStep ("ACQUIRED " + $mutexName + " (pid=" + $PID + ", timeout=" + $TimeoutSeconds + "s)")
        if ($resolvedFile) {
            Write-LockStep ("RUN " + $describeCommand)
            $global:LASTEXITCODE = 0
            try {
                if ([IO.Path]::GetExtension($resolvedFile) -ieq '.ps1') {
                    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $resolvedFile @childArgs
                } else {
                    & $resolvedFile @childArgs
                }
                if ($null -ne $LASTEXITCODE) { $exitCode = [int]$LASTEXITCODE } else { $exitCode = 0 }
            } catch {
                Write-LockStep ("ERROR: child command failed to run: " + $_.Exception.Message)
                $exitCode = 1
            }
            Write-LockStep ("child exit " + $exitCode)
        } elseif ($HoldSeconds -gt 0) {
            Write-LockStep ("holding for " + $HoldSeconds + " s")
            Start-Sleep -Seconds $HoldSeconds
        }
    }
} catch {
    Write-LockStep ("ERROR: " + $_.Exception.Message)
    $exitCode = 1
} finally {
    if ($held -and $null -ne $mutex) {
        try { $mutex.ReleaseMutex() } catch { Write-Warning ("[worker-lock] ReleaseMutex: " + $_.Exception.Message) }
    }
    if ($null -ne $mutex) {
        try { $mutex.Dispose() } catch { }
    }
}
if ($held) { Write-LockStep ("RELEASED " + $mutexName) }
exit $exitCode
