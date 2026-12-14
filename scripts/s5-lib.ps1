# s5-lib.ps1 - shared helpers for the S5 measurement stream (soak / exposure / render-distance).
#
# MEASUREMENT ONLY. Nothing here changes the renderer, the mod or the save; the legs it
# supports read counters, launch the existing bench harness and restore options.txt.
#
# Dot-source from a script in this directory:
#     . (Join-Path $PSScriptRoot 's5-lib.ps1')
#
# Evidence channels (see AGENTS.md section 2 item 4):
#   * dll-diag.log   - native diag (Rust renderer; same file-sink contract as the frozen C++ tree)
#   * latest.log     - Java System.err ([dx12-diag] draws=, bench rows, configureSurface)
#   * WDDM perf counters - per-process GPU memory + per-engine 3D utilisation for the javaw PID
#   * DXGI QueryVideoMemoryInfo - adapter budget/available. NOTE: this query is process-scoped
#     (it reports the CALLING process's usage), so it is used for the adapter budget only;
#     the client's per-process VRAM comes from the GPU Process Memory counters, which is the
#     same WDDM accounting Task Manager displays. See docs/archive/MEASURE-S5-2026-12-09.md.

function Get-S5JavawPid([string]$InstanceId, [datetime]$SinceUtc = [datetime]::MinValue) {
    # Identify the client by the game directory embedded in javaw's command line.
    # PrismLauncher writes those paths with FORWARD slashes (".../instances/DX12-26.4/
    # .minecraft"), so normalise separators before matching - a backslash-only pattern
    # never matched and silently produced pid=0 (no VRAM/WS samples) on the first soak.
    # "DX12-26.4" is a prefix of "DX12-26.4-ogl", hence the full .minecraft suffix.
    $procs = @(Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction SilentlyContinue)
    if ($procs.Count -eq 0) { return 0 }
    $want = ('\' + $InstanceId + '\.minecraft')
    foreach ($p in $procs) {
        $cl = [string]$p.CommandLine
        if (-not $cl) { continue }
        $norm = $cl.Replace('/', '\')
        if ($norm.IndexOf($want, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            return [int]$p.ProcessId
        }
    }
    # Fallback: one client at a time is a repo rule, so a single javaw is ours. Still
    # respect the launch timestamp so a client from an earlier window is never grabbed.
    if ($procs.Count -eq 1) {
        $p = $procs[0]
        if ($SinceUtc -eq [datetime]::MinValue) { return [int]$p.ProcessId }
        try {
            $st = ([datetime]$p.CreationDate).ToUniversalTime()
            if ($st -ge $SinceUtc.AddSeconds(-15)) { return [int]$p.ProcessId }
        } catch { }
    }
    return 0
}

function Get-S5FileText([string]$Path) {
    # Robust read of a log another process is appending to (dll-diag.log, latest.log).
    if (-not (Test-Path -LiteralPath $Path)) { return '' }
    $fs = $null
    try {
        $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
        $sr = New-Object System.IO.StreamReader($fs)
        $text = $sr.ReadToEnd()
        $sr.Dispose()
        return $text
    } catch {
        return ''
    } finally {
        if ($fs) { try { $fs.Dispose() } catch { } }
    }
}

function Get-S5FileTextFrom([string]$Path, [long]$Offset) {
    # Read only the bytes appended since $Offset. Offsets are BYTE offsets from
    # Get-Item .Length, so a character-index Substring on the decoded text would
    # be wrong for any non-ASCII line - this seeks on the byte stream instead.
    if (-not (Test-Path -LiteralPath $Path)) { return '' }
    $fs = $null
    try {
        $fs = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
        if ($Offset -ge $fs.Length) { return '' }
        if ($Offset -gt 0) { [void]$fs.Seek($Offset, [System.IO.SeekOrigin]::Begin) }
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        $text = $sr.ReadToEnd()
        $sr.Dispose()
        return $text
    } catch {
        return ''
    } finally {
        if ($fs) { try { $fs.Dispose() } catch { } }
    }
}

# ---------------------------------------------------------------------------
# DXGI adapter budget (QueryVideoMemoryInfo). Process-scoped usage, so only the
# budget/available figures are meaningful from an out-of-process sampler.
# ---------------------------------------------------------------------------
function Get-S5DxgiAdapter {
    if (-not ('S5DxgiVram' -as [type])) {
        $cs = @'
using System;
using System.Runtime.InteropServices;
public static class S5DxgiVram {
    [StructLayout(LayoutKind.Sequential)] public struct LUID { public uint Low; public int High; }
    [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)] public struct DXGI_ADAPTER_DESC1 {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst=128)] public string Description;
        public uint VendorId; public uint DeviceId; public uint SubSysId; public uint Revision;
        public UIntPtr DedicatedVideoMemory; public UIntPtr DedicatedSystemMemory; public UIntPtr SharedSystemMemory;
        public LUID AdapterLuid; public uint Flags;
    }
    [StructLayout(LayoutKind.Sequential)] public struct DXGI_QUERY_VIDEO_MEMORY_INFO {
        public ulong Budget; public ulong CurrentUsage; public ulong AvailableForReservation; public ulong CurrentReservation;
    }
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int FnEnumAdapters1(IntPtr self, uint i, out IntPtr a);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int FnGetDesc1(IntPtr self, out DXGI_ADAPTER_DESC1 d);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)] delegate int FnQuery(IntPtr self, uint node, uint group, out DXGI_QUERY_VIDEO_MEMORY_INFO i);
    [DllImport("dxgi.dll")] static extern int CreateDXGIFactory1(ref Guid iid, out IntPtr f);
    static Delegate Slot(IntPtr p, int i, Type t) {
        IntPtr v = Marshal.ReadIntPtr(p);
        return Marshal.GetDelegateForFunctionPointer(Marshal.ReadIntPtr(v, i * IntPtr.Size), t);
    }
    public static string Query() {
        Guid iid = new Guid("770aae78-f26f-4dba-a829-253c83d1b387");
        IntPtr fac;
        if (CreateDXGIFactory1(ref iid, out fac) != 0) return "ERR:factory";
        IntPtr ad;
        var enumA = (FnEnumAdapters1)Slot(fac, 12, typeof(FnEnumAdapters1));
        if (enumA(fac, 0, out ad) != 0) return "ERR:enum";
        DXGI_ADAPTER_DESC1 d;
        var getDesc1 = (FnGetDesc1)Slot(ad, 10, typeof(FnGetDesc1));
        if (getDesc1(ad, out d) != 0) return "ERR:desc1";
        ulong budget = 0, usage = 0;
        Guid iid3 = new Guid("645967A4-1392-4310-A798-8053CE3E93FD");
        IntPtr ad3;
        if (Marshal.QueryInterface(ad, ref iid3, out ad3) == 0) {
            DXGI_QUERY_VIDEO_MEMORY_INFO mi;
            var q = (FnQuery)Slot(ad3, 14, typeof(FnQuery));
            if (q(ad3, 0, 0, out mi) == 0) { budget = mi.Budget; usage = mi.CurrentUsage; }
            Marshal.Release(ad3);
        }
        Marshal.Release(ad);
        Marshal.Release(fac);
        return string.Format("{0}|{1}|{2}|{3}|{4}|{5}", (d.Description ?? "?").Trim(),
            (ulong)d.DedicatedVideoMemory, budget, usage, d.AdapterLuid.Low, d.AdapterLuid.High);
    }
}
'@
        Add-Type -TypeDefinition $cs -Language CSharp -ErrorAction Stop
    }
    $raw = [S5DxgiVram]::Query()
    if ($raw -like 'ERR:*') { return $null }
    $p = $raw -split '\|'
    # Adapter LUID. NOTE the DXGI/perf-counter field order: on this machine DXGI reports
    # Low=0x00014631 High=0x00000000 while the WDDM counter instance name is
    # luid_0x00000000_0x00014631, i.e. the instance name is luid_0x<High>_0x<Low>.
    $luidLow = [uint32][Convert]::ToUInt32($p[4])
    $luidHigh = [uint32][Convert]::ToUInt32($p[5])
    return [pscustomobject]@{
        Name       = $p[0]
        Dedicated  = [double]$p[1]
        Budget     = [double]$p[2]
        Usage      = [double]$p[3]   # calling process's usage: ~0 from an external sampler
        LuidLow    = $luidLow
        LuidHigh   = $luidHigh
        LuidKey    = ('luid_0x{0:x8}_0x{1:x8}' -f $luidHigh, $luidLow)
    }
}

# ---------------------------------------------------------------------------
# One GPU/perf-counter snapshot. GPU Process Memory / GPU Engine / GPU Adapter
# Memory are the WDDM counters behind Task Manager's per-process GPU columns.
# Every value is best-effort: a missing counter yields 0 and never fails a leg.
# ---------------------------------------------------------------------------
function Get-S5GpuSnapshot([int]$ProcessId, $Adapter) {
    $out = [ordered]@{
        gpu_ded_mb          = 0.0
        gpu_local_mb        = 0.0
        gpu_shared_mb       = 0.0
        gpu3d_util_pct      = 0.0
        adapter_ded_mb      = 0.0
        adapter_ded_sum_mb  = 0.0
        gpu_counters_ok     = 0
    }
    $paths = @(
        '\GPU Process Memory(*)\Dedicated Usage',
        '\GPU Process Memory(*)\Local Usage',
        '\GPU Process Memory(*)\Shared Usage',
        '\GPU Engine(*)\Utilization Percentage',
        '\GPU Adapter Memory(*)\Dedicated Usage'
    )
    $samples = $null
    try {
        $counter = Get-Counter -Counter $paths -ErrorAction Stop
        $samples = $counter.CounterSamples
    } catch {
        try {
            $samples = (Get-Counter -Counter $paths[0] -ErrorAction Stop).CounterSamples
        } catch { $samples = $null }
    }
    if ($null -eq $samples) { return [pscustomobject]$out }
    $out.gpu_counters_ok = 1
    $pidTag = 'pid_' + $ProcessId + '_'
    $sumAdapter = 0.0
    $maxAdapter = 0.0
    foreach ($s in $samples) {
        $inst = [string]$s.InstanceName
        $path = [string]$s.Path
        $val = [double]$s.CookedValue
        if ($path -like '*GPU Process Memory*' -and $inst.StartsWith($pidTag, [StringComparison]::OrdinalIgnoreCase)) {
            if ($path -like '*Dedicated Usage*') { $out.gpu_ded_mb = $val / 1MB }
            elseif ($path -like '*Local Usage*') { $out.gpu_local_mb = $val / 1MB }
            elseif ($path -like '*Shared Usage*') { $out.gpu_shared_mb = $val / 1MB }
        } elseif ($path -like '*GPU Engine*' -and $inst.StartsWith($pidTag, [StringComparison]::OrdinalIgnoreCase) -and
                  $inst -like '*engtype_3d*') {
            $out.gpu3d_util_pct += $val
        } elseif ($path -like '*GPU Adapter Memory*' -and $path -like '*Dedicated Usage*') {
            $sumAdapter += $val
            if ($val -gt $maxAdapter) { $maxAdapter = $val }
        }
    }
    $out.adapter_ded_mb = $maxAdapter / 1MB
    $out.adapter_ded_sum_mb = $sumAdapter / 1MB
    return [pscustomobject]$out
}

# ---------------------------------------------------------------------------
# Cheap single-counter GPU 3D utilisation read for the per-frame-sensitive legs.
# The full snapshot above costs ~1 s; during a timing leg that polling overhead is
# itself noise, so this reads only the engine counter (~200-400 ms).
# ---------------------------------------------------------------------------
function Get-S5GpuUtilFast([int]$ProcessId) {
    try {
        $c = Get-Counter -Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction Stop
        $tag = 'pid_' + $ProcessId + '_'
        $sum = 0.0
        $found = 0
        foreach ($s in $c.CounterSamples) {
            $inst = [string]$s.InstanceName
            if ($inst.StartsWith($tag, [StringComparison]::OrdinalIgnoreCase) -and $inst -like '*engtype_3d*') {
                $sum += [double]$s.CookedValue
                $found = 1
            }
        }
        if ($found -eq 0) { return 0.0 }
        return $sum
    } catch {
        return -1.0
    }
}

# ---------------------------------------------------------------------------
# Native diag census. Parses dll-diag.log content from a byte offset so rows from
# earlier sessions (the log is append-only) cannot leak into this leg's numbers.
# ---------------------------------------------------------------------------
function Get-S5DiagSummary([string]$Text) {
    $out = [ordered]@{
        scene_lines         = 0
        scene_sections      = -1
        scene_built         = -1
        scene_tris          = -1
        scene_tlasfail      = -1
        shadow_ok_count     = 0
        hand_ok_count       = 0
        tlas_rebuild_failed = 0
        device_removed      = 0
        device_hung         = 0
        blit_count          = 0
        mask_series_count   = 0
    }
    if (-not $Text) { return [pscustomobject]$out }
    $m = [regex]::Matches($Text, 'rt-shadow scene: sections=(\d+) built=(\d+) tris=(\d+) tlasSlot=(-?\d+) tlasFail=(\d+)')
    $out.scene_lines = $m.Count
    if ($m.Count -gt 0) {
        $last = $m[$m.Count - 1]
        $out.scene_sections = [int]$last.Groups[1].Value
        $out.scene_built = [int]$last.Groups[2].Value
        $out.scene_tris = [long]$last.Groups[3].Value
        $out.scene_tlasfail = [long]$last.Groups[5].Value
    }
    $out.shadow_ok_count = ([regex]::Matches($Text, 'rt-shadow ok #')).Count
    $out.hand_ok_count = ([regex]::Matches($Text, 'rt-hand ok #')).Count
    $out.tlas_rebuild_failed = ([regex]::Matches($Text, 'TLAS rebuild FAILED')).Count
    $out.device_removed = ([regex]::Matches($Text, 'DEVICE_REMOVED|DXGI_ERROR_DEVICE_REMOVED')).Count
    $out.device_hung = ([regex]::Matches($Text, 'DEVICE_HUNG|DXGI_ERROR_DEVICE_HUNG')).Count
    $m2 = [regex]::Matches($Text, 'blit-path dispatch ok #(\d+)')
    if ($m2.Count -gt 0) { $out.blit_count = [int]$m2[$m2.Count - 1].Groups[1].Value }
    $out.mask_series_count = ([regex]::Matches($Text, 'rt-shadow mask stats: bench')).Count
    return [pscustomobject]$out
}

function Get-S5DrawCounter([string]$Text) {
    # [dx12-diag] draws=<cumulative> ... emitted by Dx12RenderPassBackend every 5 s.
    $out = [ordered]@{ draws = -1; clock = '' }
    if (-not $Text) { return [pscustomobject]$out }
    $m = [regex]::Matches($Text, '\[dx12-diag\] draws=(\d+)')
    if ($m.Count -gt 0) { $out.draws = [long]$m[$m.Count - 1].Groups[1].Value }
    # last wall clock seen in latest.log, so draws can be paired with a time
    $t = [regex]::Matches($Text, '\[(\d\d:\d\d:\d\d)\] \[Render thread/INFO\]: \[STDERR\]: \[dx12-diag\] draws=(\d+)')
    if ($t.Count -gt 0) { $out.clock = $t[$t.Count - 1].Groups[1].Value }
    return [pscustomobject]$out
}

function Get-S5CrashFlag([string]$Text) {
    if (-not $Text) { return 0 }
    if ($Text -match 'DEVICE_REMOVED|DEVICE_HUNG|DXGI_ERROR_DEVICE_') { return 1 }
    if ($Text -match 'crash report|Crash report|crash-report') { return 1 }
    return 0
}

# ---------------------------------------------------------------------------
# options.txt editing with restore. options.txt uses ':' as separator, keeps every
# other line untouched and is written UTF-8 without a BOM (a BOM has broken
# Minecraft's options parser before).
# ---------------------------------------------------------------------------
function Set-S5KeyFile([string]$Path, [string]$Key, [string]$Value, [string]$Sep = '=') {
    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    $lines = [IO.File]::ReadAllLines($Path)
    $found = $false
    $re = '^(\s*' + [regex]::Escape($Key) + '\s*)([=:])(.*)$'
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $m = [regex]::Match($lines[$i], $re)
        if ($m.Success) {
            $lines[$i] = $m.Groups[1].Value + $m.Groups[2].Value + $Value
            $found = $true
        }
    }
    if (-not $found) { $lines = @($lines) + @("$Key$Sep$Value") }
    [IO.File]::WriteAllLines($Path, $lines, (New-Object Text.UTF8Encoding($false)))
    return $true
}

function Get-S5OptionsSnapshot([string]$OptionsPath, [string]$BackupPath) {
    if (-not (Test-Path -LiteralPath $OptionsPath)) { return $false }
    if (-not (Test-Path -LiteralPath $BackupPath)) {
        Copy-Item -LiteralPath $OptionsPath -Destination $BackupPath -Force
    }
    return (Test-Path -LiteralPath $BackupPath)
}

function Restore-S5Options([string]$OptionsPath, [string]$BackupPath) {
    if (-not (Test-Path -LiteralPath $BackupPath)) { return $false }
    Copy-Item -LiteralPath $BackupPath -Destination $OptionsPath -Force
    return $true
}

function Get-S5KeyFile([string]$Path, [string]$Key) {
    # Generic key reader for '=' files (redstonerender.properties, instance.cfg) as well as
    # ':' files (options.txt); the separator in the file itself is kept by the writer.
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $lines = [IO.File]::ReadAllLines($Path)
    $re = '^\s*' + [regex]::Escape($Key) + '\s*[=:]\s*(.*)$'
    foreach ($l in $lines) {
        $m = [regex]::Match($l, $re)
        if ($m.Success) { return $m.Groups[1].Value.Trim() }
    }
    return $null
}

function Get-S5OptionsKey([string]$Path, [string]$Key) {
    return (Get-S5KeyFile $Path $Key)
}

function Save-S5Json($Object, [string]$Path) {
    $json = $Object | ConvertTo-Json -Depth 10
    [IO.File]::WriteAllText($Path, $json, (New-Object Text.UTF8Encoding($false)))
}

function Read-S5Json([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    return (Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json)
}

# Linear regression over (x,y) pairs: returns slope per unit x.
function Get-S5Slope([double[]]$X, [double[]]$Y) {
    $n = $X.Count
    if ($n -lt 2) { return 0.0 }
    $sx = 0.0; $sy = 0.0; $sxx = 0.0; $sxy = 0.0
    for ($i = 0; $i -lt $n; $i++) {
        $sx += $X[$i]; $sy += $Y[$i]
        $sxx += $X[$i] * $X[$i]; $sxy += $X[$i] * $Y[$i]
    }
    $den = ($n * $sxx) - ($sx * $sx)
    if ([Math]::Abs($den) -lt 1e-12) { return 0.0 }
    return (($n * $sxy) - ($sx * $sy)) / $den
}
