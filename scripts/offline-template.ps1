# offline-template.ps1 - capture a launch template for the factory's offline lane.
#
# Prism launches Minecraft through org.prismlauncher.EntryPoint: the JVM args and
# classpath are on javaw's command line, while the Minecraft arguments (username,
# uuid, token, gameDir, assets...) are piped to the process on stdin as
# "key value" lines. This script captures the JVM args from the live factory
# javaw and constructs the stdin parameter file with DUMMY credentials, derived
# from the instance's mmc-pack.json + Prism meta (loader main class, MC version,
# asset index). factory-client.ps1 with DX12_OFFLINE=1 replays both, so later
# runs need no Microsoft sign-in and never touch the user's account/tokens.
#
# The template is machine-specific and git-ignored (factory/offline-launch.json).
param(
    [Parameter(Mandatory = $true)][string]$InstanceId,
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [Parameter(Mandatory = $true)][string]$OutFile,
    [switch]$ListArgs
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath $RepoRoot).Path
$prismRoot = Join-Path $env:APPDATA 'PrismLauncher'
$instDir = Join-Path $prismRoot ('instances\' + $InstanceId)
$mcDir = Join-Path $instDir '.minecraft'
if (-not (Test-Path -LiteralPath $mcDir)) {
    Write-Output ("TEMPLATE-ERROR: factory instance not found at {0}" -f $mcDir)
    exit 1
}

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
$row = $rows | Sort-Object { ([string]$_.CommandLine).Length } -Descending | Select-Object -First 1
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
$launchArgs = @($tokens[1..($tokens.Count - 1)])
$entryPoint = @($launchArgs | Where-Object { $_ -match 'org\.prismlauncher\.EntryPoint' } | Select-Object -First 1)
if (-not $entryPoint) {
    Write-Output 'TEMPLATE-ERROR: live javaw is not a Prism EntryPoint launch'
    exit 1
}

# Derive the Minecraft arguments Prism would pipe on stdin.
$packPath = Join-Path $instDir 'mmc-pack.json'
if (-not (Test-Path -LiteralPath $packPath)) {
    Write-Output 'TEMPLATE-ERROR: instance mmc-pack.json missing'
    exit 1
}
$pack = Get-Content -Raw -LiteralPath $packPath | ConvertFrom-Json
$mcVersion = ''; $loaderVersion = ''
foreach ($component in $pack.components) {
    if ($component.uid -eq 'net.minecraft') { $mcVersion = [string]$component.version }
    if ($component.uid -eq 'net.fabricmc.fabric-loader') { $loaderVersion = [string]$component.version }
}
if (-not $mcVersion -or -not $loaderVersion) {
    Write-Output 'TEMPLATE-ERROR: mmc-pack.json is missing net.minecraft or fabric-loader'
    exit 1
}
$mcMeta = Join-Path $prismRoot ('meta\net.minecraft\' + $mcVersion + '.json')
$loaderMeta = Join-Path $prismRoot ('meta\net.fabricmc.fabric-loader\' + $loaderVersion + '.json')
if (-not (Test-Path -LiteralPath $mcMeta) -or -not (Test-Path -LiteralPath $loaderMeta)) {
    Write-Output 'TEMPLATE-ERROR: Prism meta for the version/loader is missing'
    exit 1
}
$mcJson = Get-Content -Raw -LiteralPath $mcMeta | ConvertFrom-Json
$loaderJson = Get-Content -Raw -LiteralPath $loaderMeta | ConvertFrom-Json
$assetIndex = [string]$mcJson.assetIndex.id
$mainClass = [string]$loaderJson.mainClass
$assetsDir = Join-Path $prismRoot 'assets'
if (-not $assetIndex -or -not $mainClass) {
    Write-Output 'TEMPLATE-ERROR: could not derive assetIndex/mainClass from Prism meta'
    exit 1
}

$stdinLines = @(
    'launcher standard',
    ('mainClass ' + $mainClass),
    'param --username', 'param FactoryBench',
    'param --version', ('param ' + $mcVersion),
    'param --gameDir', ('param ' + $mcDir),
    'param --assetsDir', ('param ' + $assetsDir),
    'param --assetIndex', ('param ' + $assetIndex),
    'param --uuid', 'param 00000000-0000-0000-0000-000000000000',
    'param --accessToken', 'param 0',
    'param --userType', 'param legacy',
    'param --versionType', 'param release',
    'launch'
)

if ($ListArgs) {
    Write-Output ("TEMPLATE-ARGS rows={0} total={1} entryPoint={2} mc={3} loader={4} assetIndex={5} main={6} stdinLines={7}" -f `
            $rows.Count, $tokens.Count, $entryPoint, $mcVersion, $loaderVersion, $assetIndex, $mainClass, $stdinLines.Count)
    exit 0
}

$template = [ordered]@{
    schema     = 'mc-redstone-dx12/offline-launch/2'
    instance   = $InstanceId
    capturedAt = (Get-Date).ToUniversalTime().ToString('o')
    javaExe    = [string]$row.ExecutablePath
    workingDir = $mcDir
    args       = $launchArgs
    stdin      = $stdinLines
    meta       = [ordered]@{
        minecraft = $mcVersion; loader = $loaderVersion
        assetIndex = $assetIndex; mainClass = $mainClass; assetsDir = $assetsDir
    }
    note       = 'stdin carries DUMMY credentials (FactoryBench/0); no account/token data is stored'
}
$outDir = Split-Path -Parent $OutFile
if ($outDir -and -not (Test-Path -LiteralPath $outDir)) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }
[IO.File]::WriteAllText($OutFile, ($template | ConvertTo-Json -Depth 6) + "`n", (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("TEMPLATE-OK args={0} stdinLines={1} mc={2} loader={3} assetIndex={4} out={5}" -f `
        $launchArgs.Count, $stdinLines.Count, $mcVersion, $loaderVersion, $assetIndex, $OutFile)
exit 0
