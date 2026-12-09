# PrintWindow capture for the item-icon-size bug (HUD/hotbar).
#   - captures the Minecraft window with PrintWindow(PW_RENDERFULLCONTENT=2) so the window
#     does not have to be foreground (occluded DX12 flip-model windows still capture)
#   - writes <Out>.json next to the PNG with the window rect + client-area offset, so the
#     measuring script maps GUI-logical pixels onto the bitmap exactly
# Usage: .\hud-icon-shot.ps1 -Out hud-before.png
#        .\hud-icon-shot.ps1 -Out hud-before.png -Key e     # also posts a key first
param(
    [string]$Out = 'hud-shot.png',
    [string]$RepoRoot = '',
    [string]$Key = '',              # optional: post this key (e.g. e = inventory) before the shot
    [int]$WaitMs = 700,
    [string]$TitleLike = ''         # optional window-title filter (e.g. '26.4')
)
$ErrorActionPreference = 'Stop'
$repo = if ($RepoRoot) { (Resolve-Path -LiteralPath $RepoRoot).Path } else { (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path }
if (-not [System.IO.Path]::IsPathRooted($Out)) { $Out = Join-Path $repo $Out }

Add-Type -AssemblyName System.Drawing
if (-not ('HudWin' -as [type])) {
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class HudWin {
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint code, uint mapType);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, System.Text.StringBuilder s, int n);
  public struct RECT { public int Left, Top, Right, Bottom; }
  public struct POINT { public int X, Y; }
}
'@
}

function Get-GameWindow([string]$titleLike) {
    $procs = Get-Process javaw -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 }
    if (-not $procs) { throw 'Minecraft (javaw) window not found' }
    if ($titleLike -ne '') {
        $f = $procs | Where-Object { $_.MainWindowTitle -like "*$titleLike*" }
        if ($f) { $procs = @($f) }
    }
    $p = $procs | Select-Object -First 1
    return $p
}

$p = Get-GameWindow $TitleLike
$hwnd = $p.MainWindowHandle

if ($Key -ne '') {
    $vkMap = @{ 'e' = 0x45; 'escape' = 0x1B; 't' = 0x54; 'enter' = 0x0D; 'f3' = 0x72; 'tab' = 0x09; 'f1' = 0x70 }
    $vk = $vkMap[$Key.ToLower()]
    if (-not $vk) { throw "key '$Key' not in map" }
    $scan = [HudWin]::MapVirtualKeyW([uint32]$vk, 0)
    $down = 1 -bor ($scan -shl 16)
    $up = 1 -bor ($scan -shl 16) -bor (1 -shl 30) -bor (1 -shl 31)
    [void][HudWin]::PostMessageW($hwnd, 0x0100, [IntPtr]$vk, [IntPtr]$down)
    Start-Sleep -Milliseconds 60
    [void][HudWin]::PostMessageW($hwnd, 0x0101, [IntPtr]$vk, [IntPtr]$up)
    Start-Sleep -Milliseconds $WaitMs
}

$wr = New-Object HudWin+RECT
[void][HudWin]::GetWindowRect($hwnd, [ref]$wr)
$cr = New-Object HudWin+RECT
[void][HudWin]::GetClientRect($hwnd, [ref]$cr)
$origin = New-Object HudWin+POINT
[void][HudWin]::ClientToScreen($hwnd, [ref]$origin)

$w = $wr.Right - $wr.Left
$h = $wr.Bottom - $wr.Top
$bmp = New-Object System.Drawing.Bitmap($w, $h)
$gr = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $gr.GetHdc()
$ok = [HudWin]::PrintWindow($hwnd, $hdc, 2)
$gr.ReleaseHdc($hdc)
$gr.Dispose()
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()

$meta = [ordered]@{
    png            = $Out
    printWindowOk  = $ok
    windowPid      = $p.Id
    windowTitle    = $p.MainWindowTitle
    windowRect     = @{ left = $wr.Left; top = $wr.Top; width = $w; height = $h }
    clientOffset   = @{ x = ($origin.X - $wr.Left); y = ($origin.Y - $wr.Top) }
    clientSize     = @{ width = $cr.Right - $cr.Left; height = $cr.Bottom - $cr.Top }
    capturedAt     = (Get-Date).ToString('o')
}
$jsonPath = [System.IO.Path]::ChangeExtension($Out, '.json')
$meta | ConvertTo-Json -Depth 6 | Set-Content -Encoding UTF8 $jsonPath
Write-Output ("shot: {0}  {1}x{2}  printWindow={3}  client={4}x{5}  clientOffset={6},{7}  title='{8}'" -f `
    $Out, $w, $h, $ok, $meta.clientSize.width, $meta.clientSize.height, `
    $meta.clientOffset.x, $meta.clientOffset.y, $p.MainWindowTitle)
