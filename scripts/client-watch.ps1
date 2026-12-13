# client-watch.ps1 - watchdog for a factory client run.
#
# Samples the running client (PID-scoped by instance command line) every
# IntervalSec seconds and records: process liveness, latest.log size/mtime/frame
# counter, dll-diag size + DEVICE LOST, window hung state, working set, and a PNG
# screenshot of the game window (periodic and on anomaly). It writes
# <OutDir>/watch.jsonl and <OutDir>/watch.json.
#
# It never kills anything. The factory runner starts it around client steps and
# classifies the summary (freeze/device-lost/runaway -> run fails), so a frozen
# client is visible in the report instead of just timing out quietly.
#
# Run: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\client-watch.ps1 `
#        -InstanceId DX12-26.4-factory -RepoRoot <repo> -OutDir factory\runs\<run>\watch `
#        -StopFile factory\runs\<run>\watch\stop.flag -IntervalSec 5 -FreezeSec 45 -MaxMinutes 40
param(
    [Parameter(Mandatory = $true)][string]$InstanceId,
    [Parameter(Mandatory = $true)][string]$RepoRoot,
    [Parameter(Mandatory = $true)][string]$OutDir,
    [Parameter(Mandatory = $true)][string]$StopFile,
    [int]$IntervalSec = 5,
    [int]$FreezeSec = 45,
    [int]$MaxMinutes = 40,
    [int]$ScreenshotEverySec = 30,
    [int]$MemoryLimitMb = 12288
)

$ErrorActionPreference = 'Continue'
$repo = (Resolve-Path -LiteralPath $RepoRoot).Path
$out = $OutDir
New-Item -ItemType Directory -Force -Path $out | Out-Null
$jsonl = Join-Path $out 'watch.jsonl'
$summaryPath = Join-Path $out 'watch.json'
$latest = Join-Path $env:APPDATA ("PrismLauncher\instances\{0}\.minecraft\logs\latest.log" -f $InstanceId)
$diag = Join-Path $repo 'dll-diag.log'
$startedAt = (Get-Date).ToUniversalTime()

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class ClientWatchNative {
    [DllImport("user32.dll")] public static extern bool IsHungAppWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
}
"@ -ErrorAction SilentlyContinue

function Write-JsonLine([string]$path, $obj) {
    $line = ($obj | ConvertTo-Json -Compress -Depth 5) + "`n"
    [IO.File]::AppendAllText($path, $line, (New-Object System.Text.UTF8Encoding($false)))
}

function Get-InstanceJavaw {
    Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine -like ("*" + $InstanceId + "*") } |
        Select-Object -First 1
}

function Get-FrameCount {
    if (-not (Test-Path -LiteralPath $latest)) { return $null }
    try {
        $fs = [IO.File]::Open($latest, 'Open', 'Read', 'ReadWrite')
        try {
            $len = $fs.Length
            $take = [Math]::Min($len, 262144)
            $fs.Seek($len - $take, 'Begin') | Out-Null
            $buf = New-Object byte[] $take
            $fs.Read($buf, 0, $take) | Out-Null
            $text = [Text.Encoding]::UTF8.GetString($buf)
        } finally { $fs.Dispose() }
        $matches = [regex]::Matches($text, 'frames=(\d+)')
        if ($matches.Count -gt 0) { return [int]$matches[$matches.Count - 1].Groups[1].Value }
    } catch { return $null }
    return $null
}

function Get-DeviceLost([long]$offset) {
    if (-not (Test-Path -LiteralPath $diag)) { return $false }
    try {
        $fs = [IO.File]::Open($diag, 'Open', 'Read', 'ReadWrite')
        try {
            if ($fs.Length -le $offset) { return $false }
            $fs.Seek($offset, 'Begin') | Out-Null
            $buf = New-Object byte[] ([Math]::Min($fs.Length - $offset, 1048576))
            $fs.Read($buf, 0, $buf.Length) | Out-Null
            $text = [Text.Encoding]::UTF8.GetString($buf)
            return $text.Contains('DEVICE LOST') -or $text.Contains('GetDeviceRemovedReason')
        } finally { $fs.Dispose() }
    } catch { return $false }
}

function Save-Screenshot([IntPtr]$hwnd, [string]$name) {
    if ($hwnd -eq [IntPtr]::Zero) { return $null }
    try {
        $rect = New-Object ClientWatchNative+RECT
        if (-not [ClientWatchNative]::GetWindowRect($hwnd, [ref]$rect)) { return $null }
        $w = $rect.Right - $rect.Left
        $h = $rect.Bottom - $rect.Top
        if ($w -le 0 -or $h -le 0) { return $null }
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, $bmp.Size)
        $path = Join-Path $out $name
        $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        return $path
    } catch { return $null }
}

$diagOffset = 0
if (Test-Path -LiteralPath $diag) { $diagOffset = (Get-Item -LiteralPath $diag).Length }
$lastFrames = $null
$lastLogLen = -1
$lastProgressAt = Get-Date
$firstFrameAt = $null
$clientSeen = $false
$clientExited = $false
$wasAlive = $false
$frozen = $false
$deviceLost = $false
$runaway = $false
$maxStallSec = 0.0
$maxWorkingSetMb = 0
$screenshots = @()
$samples = 0
$lastShotAt = Get-Date
$hwnd = [IntPtr]::Zero
$pidSeen = 0

while ($true) {
    if (Test-Path -LiteralPath $StopFile) { break }
    $now = Get-Date
    $elapsedMin = ($now.ToUniversalTime() - $startedAt).TotalMinutes
    if ($elapsedMin -gt $MaxMinutes) { $runaway = $true; break }

    $proc = Get-InstanceJavaw
    $alive = $null -ne $proc
    if ($alive -and -not $wasAlive) {
        # A client tier may stop the gate client and later launch the soak client.
        # Reset the progress baseline so the second launch is not reported as a
        # freeze and keep watching until the runner writes the stop flag.
        $lastProgressAt = Get-Date
        $firstFrameAt = $null
        $lastFrames = $null
        $lastLogLen = -1
    }
    $wasAlive = $alive
    $hung = $false
    if ($alive) {
        $clientSeen = $true
        $clientExited = $false
        $pidSeen = [int]$proc.ProcessId
        $gp = Get-Process -Id $pidSeen -ErrorAction SilentlyContinue
        if ($gp) {
            $hwnd = $gp.MainWindowHandle
            if ($hwnd -ne [IntPtr]::Zero) { $hung = [ClientWatchNative]::IsHungAppWindow($hwnd) }
            try { $maxWorkingSetMb = [Math]::Max($maxWorkingSetMb, [int]($gp.WorkingSet64 / 1MB)) } catch { }
        }
    } elseif ($clientSeen) {
        # Keep running: the runner decides when the tier is done (StopFile). A
        # short client-free phase between gate and soak is normal, not an exit.
        $clientExited = $true
    }

    $logLen = -1; $mtime = $null
    if (Test-Path -LiteralPath $latest) {
        $fi = Get-Item -LiteralPath $latest
        $logLen = $fi.Length
        $mtime = $fi.LastWriteTimeUtc.ToString('o')
    }
    $frames = Get-FrameCount
    if ($frames -ne $null -and $firstFrameAt -eq $null) { $firstFrameAt = Get-Date }
    $lost = Get-DeviceLost $diagOffset
    if ($lost) { $deviceLost = $true }

    $progress = ($frames -ne $lastFrames) -or ($logLen -ne $lastLogLen)
    if ($progress) { $lastProgressAt = Get-Date }
    if ($frames -ne $null) { $lastFrames = $frames }
    if ($logLen -ge 0) { $lastLogLen = $logLen }
    $stall = ((Get-Date) - $lastProgressAt).TotalSeconds
    if ($alive -and $clientSeen -and -not $frozen -and $stall -gt $maxStallSec) { $maxStallSec = $stall }
    if ($alive -and $clientSeen -and $firstFrameAt -ne $null -and $stall -ge $FreezeSec -and -not $frozen) {
        $frozen = $true
        $shot = Save-Screenshot $hwnd ("freeze-{0:yyyyMMdd-HHmmss}.png" -f (Get-Date))
        if ($shot) { $screenshots += $shot }
    }

    $sample = [ordered]@{
        ts = (Get-Date).ToUniversalTime().ToString('o')
        elapsedSec = [Math]::Round((((Get-Date).ToUniversalTime()) - $startedAt).TotalSeconds, 1)
        clientAlive = $alive
        clientPid = $pidSeen
        hung = $hung
        frames = $frames
        logBytes = $logLen
        logMtime = $mtime
        dllDeviceLost = $lost
        stallSec = [Math]::Round($stall, 1)
        workingSetMb = $maxWorkingSetMb
        frozen = $frozen
    }
    Write-JsonLine $jsonl $sample
    $samples++

    $wantsShot = $false
    if ($clientSeen -and ((Get-Date) - $lastShotAt).TotalSeconds -ge $ScreenshotEverySec) { $wantsShot = $true }
    if ($hung -or ($frozen -and $samples -le 2)) { $wantsShot = $true }
    if ($wantsShot) {
        $shot = Save-Screenshot $hwnd ("sample-{0:yyyyMMdd-HHmmss}.png" -f (Get-Date))
        if ($shot) { $screenshots += $shot; $lastShotAt = Get-Date }
    }

    if ($frozen -or $deviceLost) { break }
    Start-Sleep -Seconds $IntervalSec
}

$endedAt = (Get-Date).ToUniversalTime()
$summary = [ordered]@{
    schema = 'mc-redstone-dx12/client-watch/1'
    instance = $InstanceId
    startedAt = $startedAt.ToString('o')
    endedAt = $endedAt.ToString('o')
    durationSec = [Math]::Round(($endedAt - $startedAt).TotalSeconds, 1)
    samples = $samples
    clientSeen = $clientSeen
    clientExited = $clientExited
    clientPid = $pidSeen
    frozen = $frozen
    deviceLost = $deviceLost
    runaway = $runaway
    maxStallSec = [Math]::Round($maxStallSec, 1)
    maxWorkingSetMb = $maxWorkingSetMb
    memoryLimitMb = $MemoryLimitMb
    screenshots = $screenshots
    lastFrames = $lastFrames
    reason = $(if ($frozen) { 'no log/frame progress' } elseif ($deviceLost) { 'device lost' } elseif ($runaway) { 'runaway duration' } elseif ($clientExited) { 'client exited' } else { 'stopped' })
}
[IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 5) + "`n",
    (New-Object System.Text.UTF8Encoding($false)))
if ($frozen -or $deviceLost -or $runaway) { exit 2 }
exit 0
