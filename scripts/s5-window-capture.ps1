# s5-window-capture.ps1 - capture the presented Minecraft window (task-5 leg 2).
#
# The harness PNG (`matrix-*.png`) is the DX12 render target *before* the FSR upscale,
# so it cannot answer "is the presented frame darker than OpenGL?". This script
# captures the actual presented window instead: the window's client area is brought
# to the foreground and copied off the desktop with GDI CopyFromScreen. That is the
# only reliable route for OpenGL content on Windows (PrintWindow commonly returns
# black for a GL swap chain).
#
# It records the exact client-area screen rect next to the PNG (for cropping) and a
# luma mean/stddev of a 64x36 downsample so a black/mispositioned capture is caught
# immediately instead of being analysed as if it were a frame.
#
# Usage:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\s5-window-capture.ps1 `
#       -ProcessId <javaw pid> -Out <png path> [-NoBring] [-SettleMs 1500]
param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [Parameter(Mandatory = $true)][string]$Out,
    [switch]$NoBring,
    [int]$SettleMs = 1500
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
if (-not ('S5Win32' -as [type])) {
    $cs = @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class S5Win32 {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool attach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT p);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lParam);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowTextLength(IntPtr hWnd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder s, int n);

    public static bool Focus(IntPtr hwnd) {
        if (hwnd == IntPtr.Zero) return false;
        if (IsIconic(hwnd)) ShowWindow(hwnd, 9);   // SW_RESTORE
        else ShowWindow(hwnd, 5);                  // SW_SHOW
        uint fgPid;
        uint fgThread = GetWindowThreadProcessId(GetForegroundWindow(), out fgPid);
        uint myThread = GetCurrentThreadId();
        bool attached = false;
        if (fgThread != 0 && fgThread != myThread) attached = AttachThreadInput(myThread, fgThread, true);
        bool ok = SetForegroundWindow(hwnd);
        BringWindowToTop(hwnd);
        if (attached) AttachThreadInput(myThread, fgThread, false);
        return ok;
    }

    // First visible top-level window owned by pid with a title.
    public static IntPtr FindWindow(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr h, IntPtr l) {
            uint wpid;
            GetWindowThreadProcessId(h, out wpid);
            if (wpid == pid && IsWindowVisible(h) && GetWindowTextLength(h) > 0) {
                found = h;
                return false;
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static string Title(IntPtr h) {
        int n = GetWindowTextLength(h);
        if (n <= 0) return "";
        var sb = new StringBuilder(n + 1);
        GetWindowText(h, sb, sb.Capacity);
        return sb.ToString();
    }
}
'@
    Add-Type -TypeDefinition $cs -Language CSharp
}
[void][S5Win32]::SetProcessDPIAware()

$outFull = [IO.Path]::GetFullPath($Out)
$outDir = Split-Path -Parent $outFull
if ($outDir) { New-Item -ItemType Directory -Force -Path $outDir | Out-Null }

$proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
if (-not $proc) { Write-Host ("ERROR: no process with pid {0}" -f $ProcessId); exit 2 }
$hwnd = $proc.MainWindowHandle
if ($hwnd -eq [IntPtr]::Zero) { $hwnd = [S5Win32]::FindWindow([uint32]$ProcessId) }
if ($hwnd -eq [IntPtr]::Zero) { Write-Host ("ERROR: no visible window for pid {0}" -f $ProcessId); exit 2 }
$title = [S5Win32]::Title($hwnd)
Write-Host ("window: pid={0} hwnd=0x{1:x} title='{2}'" -f $ProcessId, $hwnd.ToInt64(), $title)
if ([S5Win32]::IsIconic($hwnd)) { Write-Host 'ERROR: window is minimized; cannot capture'; exit 2 }

$foregroundOk = $false
if (-not $NoBring) {
    for ($i = 0; $i -lt 3 -and -not $foregroundOk; $i++) {
        [void][S5Win32]::Focus($hwnd)
        Start-Sleep -Milliseconds 400
        $fg = [S5Win32]::GetForegroundWindow()
        if ($fg -eq $hwnd) { $foregroundOk = $true }
    }
} else {
    $fg = [S5Win32]::GetForegroundWindow()
    $foregroundOk = ($fg -eq $hwnd)
}
Write-Host ("foreground: ok={0} fg=0x{1:x}" -f $foregroundOk, ([S5Win32]::GetForegroundWindow()).ToInt64())

Start-Sleep -Milliseconds $SettleMs

$cr = New-Object S5Win32+RECT
if (-not [S5Win32]::GetClientRect($hwnd, [ref]$cr)) { Write-Host 'ERROR: GetClientRect failed'; exit 2 }
$w = $cr.Right - $cr.Left
$h = $cr.Bottom - $cr.Top
$pt = New-Object S5Win32+POINT
$pt.X = 0; $pt.Y = 0
if (-not [S5Win32]::ClientToScreen($hwnd, [ref]$pt)) { Write-Host 'ERROR: ClientToScreen failed'; exit 2 }
Write-Host ("client rect: left={0} top={1} {2}x{3}" -f $pt.X, $pt.Y, $w, $h)
if ($w -lt 100 -or $h -lt 100) { Write-Host 'ERROR: implausible client size'; exit 2 }
if ($w -ne 1280 -or $h -ne 720) { Write-Host ("WARN: client size is {0}x{1}, expected 1280x720" -f $w, $h) }

$bmp = New-Object System.Drawing.Bitmap($w, $h)
try {
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    try {
        $g.CopyFromScreen($pt.X, $pt.Y, 0, 0, (New-Object System.Drawing.Size($w, $h)),
            [System.Drawing.CopyPixelOperation]::SourceCopy)
    } finally { $g.Dispose() }
    $bmp.Save($outFull, [System.Drawing.Imaging.ImageFormat]::Png)
    # Cheap blank/misposition detector: 64x36 luma statistics.
    $small = New-Object System.Drawing.Bitmap($bmp, 64, 36)
    $sum = 0.0; $sum2 = 0.0; $n = 0
    try {
        for ($y = 0; $y -lt 36; $y++) {
            for ($x = 0; $x -lt 64; $x++) {
                $c = $small.GetPixel($x, $y)
                $l = (0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B) / 255.0
                $sum += $l; $sum2 += $l * $l; $n++
            }
        }
    } finally { $small.Dispose() }
} finally {
    $bmp.Dispose()
}
$mean = $sum / $n
$std = [Math]::Sqrt([Math]::Max(0.0, ($sum2 / $n) - ($mean * $mean)))
$side = [ordered]@{
    schema = 's5-window-capture/1'
    processId = $ProcessId
    hwnd = ('0x{0:x}' -f $hwnd.ToInt64())
    title = $title
    foregroundOk = $foregroundOk
    left = $pt.X
    top = $pt.Y
    width = $w
    height = $h
    lumaMean64x36 = [Math]::Round($mean, 5)
    lumaStd64x36 = [Math]::Round($std, 5)
    out = $outFull
    captureUtc = (Get-Date).ToUniversalTime().ToString('o')
}
$sidePath = $outFull + '.rect.json'
[IO.File]::WriteAllText($sidePath, ($side | ConvertTo-Json -Depth 6), (New-Object Text.UTF8Encoding($false)))
Write-Host ("capture: {0} bytes  luma mean={1:N4} std={2:N4}  rect={3}x{4}+{5}+{6}" -f `
        (Get-Item $outFull).Length, $mean, $std, $w, $h, $pt.X, $pt.Y)
Write-Host ("sidecar: {0}" -f $sidePath)
if ($std -lt 0.01) { Write-Host 'WARN: capture looks blank (std < 0.01) - window may be occluded or hardware-overlay content'; exit 3 }
if (-not $foregroundOk) { Write-Host 'WARN: window was not foreground; capture may include an occluding window'; exit 4 }
Write-Host 'CAPTURE OK'
exit 0
