# offline-template.ps1 - capture a launch template for the factory's offline lane.
#
# Runs while a normal Prism-launched factory client is alive. Reads the javaw
# command line (classpath, natives, assets, Fabric main class, game args), parses
# it with CommandLineToArgvW and writes a template whose credential values are
# replaced with placeholders. The offline lane (factory-client.ps1 with
# DX12_OFFLINE=1) replays the template with dummy credentials, so later runs need
# no Microsoft/Prism sign-in and never touch the user's account or tokens.
#
# The template is machine-specific and git-ignored (default factory/offline-launch.json).
param(
    [Parameter(Mandatory = $true)][string]$InstanceId,
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [Parameter(Mandatory = $true)][string]$OutFile
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath $RepoRoot).Path

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class OfflineCmdLine {
    [DllImport("shell32.dll", SetLastError = true)]
    public static extern IntPtr CommandLineToArgvW([MarshalAs(UnmanagedType.LPWStr)] string lpCmdLine, out int pNumArgs);
    [DllImport("kernel32.dll")]
    public static extern IntPtr LocalFree(IntPtr hMem);
}
"@

$rows = @(Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction Stop |
    Where-Object { $_.CommandLine -and $_.CommandLine -like ("*" + $InstanceId + "*") })
if ($rows.Count -eq 0) {
    Write-Output 'TEMPLATE-ERROR: no running javaw for the factory instance; launch a client first'
    exit 1
}
$row = $rows | Select-Object -First 1
$argc = 0
$argvPtr = [OfflineCmdLine]::CommandLineToArgvW([string]$row.CommandLine, [ref]$argc)
if ($argvPtr -eq [IntPtr]::Zero -or $argc -lt 2) {
    Write-Output 'TEMPLATE-ERROR: could not parse javaw command line'
    exit 1
}
$tokens = @()
for ($i = 0; $i -lt $argc; $i++) {
    $p = [Runtime.InteropServices.Marshal]::ReadIntPtr($argvPtr, $i * [IntPtr]::Size)
    $tokens += [Runtime.InteropServices.Marshal]::PtrToStringUni($p)
}
[void][OfflineCmdLine]::LocalFree($argvPtr)

$javaExe = [string]$row.ExecutablePath
if (-not $javaExe) { $javaExe = $tokens[0] }
$launchArgs = @($tokens[1..($tokens.Count - 1)])
if ($launchArgs -notcontains '--gameDir') {
    Write-Output 'TEMPLATE-ERROR: javaw command line has no --gameDir'
    exit 1
}
$gameIndex = [Array]::IndexOf($launchArgs, '--gameDir')
$workingDir = [string]$launchArgs[$gameIndex + 1]

# Remove credentials from the template itself; the launcher also re-sanitizes.
$credentialKeys = @('--accessToken', '--uuid', '--username', '--userType', '--xuid', '--clientId', '--authSession')
$dummy = @{
    '--accessToken' = '0'
    '--uuid'        = '00000000-0000-0000-0000-000000000000'
    '--username'    = 'FactoryBench'
    '--userType'    = 'legacy'
    '--xuid'        = '0'
    '--clientId'    = '0'
    '--authSession' = ''
}
$mainClass = ''
for ($i = 0; $i -lt $launchArgs.Count; $i++) {
    $k = [string]$launchArgs[$i]
    if ($credentialKeys -contains $k -and $i + 1 -lt $launchArgs.Count) {
        $launchArgs[$i + 1] = $dummy[$k]
    }
    if ($k -match 'KnotClient|Main$' -and $i -gt 0) { $mainClass = $k }
}
if (-not $mainClass) {
    foreach ($a in $launchArgs) { if ($a -match 'KnotClient') { $mainClass = $a; break } }
}

$template = [ordered]@{
    schema      = 'mc-redstone-dx12/offline-launch/1'
    instance    = $InstanceId
    capturedAt  = (Get-Date).ToUniversalTime().ToString('o')
    javaExe     = $javaExe
    workingDir  = $workingDir
    mainClass   = $mainClass
    args        = $launchArgs
    note        = 'credential args are placeholders; factory-client.ps1 DX12_OFFLINE=1 replays with dummy creds'
}
$outDir = Split-Path -Parent $OutFile
if ($outDir -and -not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
[IO.File]::WriteAllText($OutFile, ($template | ConvertTo-Json -Depth 6) + "`n", (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("TEMPLATE-OK java={0} args={1} workDir={2} main={3} out={4}" -f `
    $javaExe, $launchArgs.Count, $workingDir, $mainClass, $OutFile)
exit 0
