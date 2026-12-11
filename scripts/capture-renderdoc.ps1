# Launch the bench under RenderDoc and capture a D3D12 frame.
#
# RenderDoc hooks child processes, so this wraps the whole chain:
#   connect-renderdoc -> powershell (bench) -> prismlauncher -> javaw (the game).
# The bench enters the world and leaves the client running (-KeepClient), so you
# can press F12 in the game window at any time after the world is up.
#
# Usage:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\capture-renderdoc.ps1
#   ... -Scenario bench\scenarios\water-pose.json -Tag water -NoBuild
#
# After a capture: open the .rdc in qrenderdoc, or extract its thumbnail with
#   & 'C:\Program Files\RenderDoc\renderdoccmd.exe' thumb <capture.rdc> <out.png>
param(
    [string] $Scenario = 'bench\scenarios\smoke.json',
    [string] $Tag = 'rdoc',
    [string] $CaptureDir = (Join-Path $PSScriptRoot '..\bench\renderdoc'),
    [switch] $NoBuild,
    [switch] $NoReport = $true,
    [switch] $DryRun,
    [string] $RenderDocCmd = 'C:\Program Files\RenderDoc\renderdoccmd.exe'
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$bench = Join-Path $repo 'scripts\bench-v2.ps1'
New-Item -ItemType Directory -Force -Path $CaptureDir | Out-Null
$captureDirFull = (Resolve-Path -LiteralPath $CaptureDir).Path
$captureTemplate = Join-Path $captureDirFull ("{0}-frame" -f $Tag)

if (-not (Test-Path -LiteralPath $RenderDocCmd)) {
    throw "renderdoccmd not found at $RenderDocCmd (install RenderDoc)"
}
$scenarioPath = (Resolve-Path -LiteralPath $Scenario).Path
if (-not (Test-Path -LiteralPath $scenarioPath)) {
    throw "scenario not found: $scenarioPath"
}

$benchArgs = @(
    '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $bench,
    '-Mode', 'matrix', '-Scenarios', $scenarioPath, '-Tag', $Tag, '-KeepClient'
)
if ($NoReport) { $benchArgs += '-NoReport' }
if ($NoBuild) { $benchArgs += '-NoBuild' }

Write-Host "RenderDoc capture template: $captureTemplate`_NNN.rdc"
Write-Host "Launching: renderdoccmd capture --opt-hook-children ... powershell bench ..."
if ($DryRun) {
    Write-Host "DRY RUN: powershell.exe $($benchArgs -join ' ')"
    return
}
Write-Host "Wait for the world, then press F12 in the Minecraft window (repeat for more frames)."
& $RenderDocCmd capture --opt-hook-children -c $captureTemplate -w powershell.exe @benchArgs
Write-Host "Bench finished. The client stays in-world; any capture taken while it ran is in:"
Write-Host "  $captureDirFull"
Get-ChildItem -LiteralPath $captureDirFull -Filter '*.rdc' -ErrorAction SilentlyContinue |
    Sort-Object LastWriteTime |
    Select-Object Name, Length, LastWriteTime
