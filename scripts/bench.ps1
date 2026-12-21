# bench.ps1 - the benchmark harness for DX12-26.4: scenario matrix + parallel instances.
#
# The one benchmark entrypoint. With -Mode matrix a single client launch runs N
# scenarios in-process (config overrides, pose, sun, TLAS settle, steady-state
# series, fps, capture, one JSONL row each); -Mode parallel runs up to 3
# instances with their own game directory / save copy / config file for
# build-variant image comparison only: it refuses to report fps or timing
# because GPU contention makes them meaningless.
#
# The deprecated single-pass wrapper was removed on 2026-12-13; its spec is
# archived at docs/archive/HARNESS-26.4.md.
#
#   .\bench.ps1 -Mode matrix -Scenarios bench\scenarios\sun-sweep.json -Tag sun1
#   .\bench.ps1 -Mode matrix -Scenarios ... -Tag sun1 -UpdateBaseline
#   .\bench.ps1 -Mode matrix -Scenarios ... -Determinism -Tag det
#   .\bench.ps1 -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -StableSettle -Tag parity
#   .\bench.ps1 -Mode matrix -Scenarios ... -GpuTiming -Tag gputiming
#   .\bench.ps1 -Mode matrix -Scenarios bench\scenarios\smoke-fps.json -WarmupFrames 600 -FpsFrames 600 -MaxFps 240 -Tag smoke-med
#   .\bench.ps1 -Mode matrix -Scenarios ... -NoBuild -DllPath renderer\out\dx12_mc.dll -PidScoped -InstanceId DX12-26.4-factory
#   .\bench.ps1 -Mode parallel -Instances 2 -Scenarios bench\scenarios\s3-p2.json
#   .\bench.ps1 -Mode matrix -Scenarios ... -DryRun
#
# Rules baked in (see docs/HARNESS.md):
#   * matrix mode may compare fps and images; parallel mode may compare images
#     only and says so out loud.
#   * every row carries the effective config read back from the file after the
#     setters ran, plus the DLL/jar hashes and the adapter name.
#   * the VRAM guard reads the adapter's live DXGI budget before launching and
#     refuses to over-subscribe instead of collecting DEVICE_REMOVED.
param(
    [ValidateSet('matrix', 'parallel')]
    [string]$Mode = 'matrix',
    [string]$Scenarios = '',
    [int]$Instances = 2,
    [ValidateSet('shipped', 'rawmask', 'denoise1', 'noshadow')]
    [string]$Profile = 'shipped',
    [string]$Tag = '',
    # Opt-lane A/B support: semicolon-separated profile overrides applied on top of
    # -Profile (e.g. "amd_fg=0;render_scale=100"), and an uncapped options.txt maxFps
    # for paired performance measurements (default 120 = shipped cap).
    [string]$Overrides = '',
    [int]$MaxFps = 120,
    # Warm-up/sample/fps-window knobs written to redstonerender.properties. These
    # are the fallback when the scenario row does not set its own "warmup"/"samples";
    # use a scenario without those per-row overrides (e.g. smoke-fps.json) for them
    # to take effect. Ranges mirror Dx12BenchEntrypoint's clamps, but reject instead
    # of silently clamping.
    [int]$WarmupFrames = 120,
    [int]$FpsFrames = 75,
    [int]$Samples = 5,
    [int]$SampleStride = 14,
    # Window size for matrix runs (default 1280x720). Opt-lane paired measurements
    # need a heavier operating point than the 120 fps cap to expose real cost.
    [int]$WinWidth = 1280,
    [int]$WinHeight = 720,
    [switch]$KeepClient,
    [switch]$UpdateBaseline,
    [switch]$Determinism,
    # Opt-in stable settle: wait until every RT scene counter the bench can see
    # (sections/built/tris/TLAS + RT upload counters) stops moving for K checks
    # before warm-up. Default off = the historic 3-check `built` contract.
    [switch]$StableSettle,
    # Opt-in async GPU pass timing (X-033): sets DX12_GPU_TIMING=1 for the bench client
    # process (native Session::create and Dx12BenchEntrypoint readGate both gate on the exact
    # value "1"). Without this switch the variable is removed from this script's environment
    # before any child is launched, so an inherited value can never turn timing on.
    [switch]$GpuTiming,
    [int]$SettleK = 5,
    [int]$SettleEpsilon = 0,
    [int]$SettleTimeoutFrames = 1800,
    [int]$SettleWallSec = 30,
    [switch]$NoBuild,
    # Keep the instance's cloud options for interactive/playable launches; benchmark
    # captures pin clouds off for deterministic sky-build arenas (see Set-Options).
    [switch]$NoCloudPin,
    [string]$DllPath = '',
    [switch]$DryRun,
    [switch]$NoReport,
    # Factory lane: deploy/launch/stop through scripts\factory-client.ps1 so no
    # unowned javaw/PrismLauncher can ever be killed by a factory run.
    [switch]$PidScoped,
    [string]$ClientStateFile = '',
    [int]$TimeoutSec = 900,
    [int]$PerInstanceVramMb = 1800,
    [string]$Baseline = '',
    # Everything below is repo-relative by default; override for a non-standard layout.
    [string]$RepoRoot = '',
    [string]$BenchDir = '',
    [string]$InstanceId = '',
    [string]$PrismInstances = '',
    [string]$Python = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')
$repo     = Get-Dx12RepoRoot $RepoRoot
if (-not $BenchDir) { $BenchDir = Join-Path $repo 'bench' }
$benchDir = $BenchDir
$instRoot = Resolve-Dx12PrismInstances $PrismInstances
$primaryId = Resolve-Dx12Instance $InstanceId
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null
# Factory PID-scoped bench runs are offline by default: never sign in to Prism
# unless the caller explicitly sets DX12_OFFLINE=0 for a diagnostic run.
if ($PidScoped -and -not $env:DX12_OFFLINE) {
    $env:DX12_OFFLINE = '1'
    $offlineTpl = Join-Path $repo 'factory\offline-launch.json'
    if (-not $env:DX12_OFFLINE_TEMPLATE -and (Test-Path -LiteralPath $offlineTpl)) {
        $env:DX12_OFFLINE_TEMPLATE = $offlineTpl
    }
}
# Native diagnostics (dll-diag.log, PGM dumps) land in the workspace root; default it to
# the repo (the Rust diag sink in renderer/crates/diag obeys the same contract).
# Inherited by every client this script launches.
if (-not $env:DX12_WORKSPACE) { $env:DX12_WORKSPACE = $repo }
# Harness runs arm DRED (auto-breadcrumbs + page faults) so a device removal leaves
# a breadcrumb chain naming the last recorded op. The play client launched by the
# deploy script stays DRED-free (no overhead).
if (-not $env:DX12_DRED) { $env:DX12_DRED = '1' }
# -GpuTiming is the single bench gate for the opt-in async timestamp ring. `Start-Process`
# launches (Prism directly, the factory helper, and parallel slots) inherit this process
# environment, so the exact value "1" reaches prismlauncher -> javaw -> dx12_mc.dll and the
# Java bench; Dx12BenchEntrypoint.readGate logs `gpuTiming=on(DX12_GPU_TIMING=1)` when it does.
if ($GpuTiming) {
    $env:DX12_GPU_TIMING = '1'
} else {
    Remove-Item Env:DX12_GPU_TIMING -ErrorAction SilentlyContinue
}

function Log([string]$s) { Write-Host $s }
function Die([string]$s) { Write-Host ("REFUSED: " + $s); exit 2 }

if (-not $Tag) {
    $Tag = if ($Mode -eq 'parallel') { 'par' } else { 'matrix' }
}
if ($Mode -eq 'matrix' -and $PSBoundParameters.ContainsKey('Instances') -and $Instances -gt 1) {
    Log "note: -Instances is ignored in matrix mode (fps is only valid serially)"
}
if ($Mode -eq 'matrix') { $Instances = 1 }
if ($Mode -eq 'parallel' -and ($PSBoundParameters.ContainsKey('WinWidth') -or $PSBoundParameters.ContainsKey('WinHeight'))) {
    Log "parallel note: -WinWidth/-WinHeight are ignored; parallel capture uses the supported 640x360 small window (two concurrent 2560x1440 clients produced invalid slot-1 frames in the 2026-12-21 showcase probe)"
}
if ($Mode -eq 'parallel' -and $PidScoped) {
    Die "-Mode parallel cannot run -PidScoped: the factory lane is one instance; slot copies have no verified client state"
}
if ($Mode -eq 'parallel') {
    if ($Instances -lt 2) { Die "-Mode parallel needs -Instances >= 2 (got $Instances)" }
    if ($Instances -gt 3) {
        Log "note: -Instances $Instances capped at 3 (capture serialisation + VRAM)"
        $Instances = 3
    }
}
if (-not $Scenarios) {
    $Scenarios = Join-Path $repo 'bench\scenarios\sun-sweep.json'
}
if (-not (Test-Path $Scenarios)) { Die "scenario file not found: $Scenarios" }
$Scenarios = (Resolve-Path $Scenarios).Path
if ($WarmupFrames -lt 20 -or $WarmupFrames -gt 900) {
    Die "-WarmupFrames must be 20..900 (got $WarmupFrames; Dx12BenchEntrypoint clamps to this range)"
}
if ($FpsFrames -lt 30 -or $FpsFrames -gt 900) {
    Die "-FpsFrames must be 30..900 (got $FpsFrames; Dx12BenchEntrypoint clamps to this range)"
}
if ($Samples -lt 1 -or $Samples -gt 8) {
    Die "-Samples must be 1..8 (got $Samples; Dx12BenchEntrypoint clamps to this range)"
}
if ($SampleStride -lt 4 -or $SampleStride -gt 240) {
    Die "-SampleStride must be 4..240 (got $SampleStride; Dx12BenchEntrypoint clamps to this range)"
}

# ---------------------------------------------------------------------------
# Shipped profile. All AMD Redstone SDK features are ON as of 2026-12-09 late
# (owner decision): FSR 4 upscaling (render_scale=67 + FSR4 blit path),
# Ray Regeneration (rt_denoise=1, direct-diffuse G-buffer contract),
# Frame Generation (amd_fg=1, FI swapchain at startup), Radiance Caching
# (rt_nrc=1), plus the hand denoiser. rt_sun_cone_live is 1 in the shipped
# config, but the harness turns the live poller OFF for the run: the scenario
# runner owns sun/G-buffer pushes and a 1 s poller racing it would re-arm the
# mask series inside a measured window. It is restored afterwards.
# ---------------------------------------------------------------------------
$profileKeys = [ordered]@{
    'render_scale'       = '67'
    'hud_native'         = '1'
    'rt_shadows'         = '1'
    'rt_samples'         = '4'
    'rt_sun_angle'       = '0.267'
    'rt_denoise'         = '1'
    'rt_hand_denoise'    = '1'
    'amd_fg'             = '1'
    'fg_interp_gate_px'  = '0'
    'upscale_mode'       = '0'
    'upscale_sharpness'  = '60'
    'rt_nrc'             = '1'
    'nrc_res_div'        = '2'
    'nrc_gain'           = '100'
    'rt_hand_denoise_strength' = '60'
    'rt_shadow_strength' = '55'
    'rt_sun_cone_live'   = '1'
    # HDR10 presentation. Default 1 = auto (the shipped default): HDR only when
    # Windows HDR is on for the window's monitor, SDR otherwise. Override with
    # -Overrides "hdr=0" for an SDR control or "hdr=2" to force. The swapchain
    # format is fixed at surface creation, so a change applies to the next launch.
    'hdr'                = '1'
    'hdr_paper_white_nits' = '203'
    # Distant LOD is an opt-in quality feature outside the shipped baseline; pin it off so a
    # previously tuned max-quality instance cannot silently change the benchmark scene/gate.
    'lod_enabled'        = '0'
    'lod_distance'       = '256'
    'lod_quality'        = '1'
    # Experimental RTGI selectors are NOT part of the shipped profile. They are
    # pinned here so a leftover value from an A/B probe can never silently turn
    # the gate into a radiance-mode measurement (2026-12-10: the instance file
    # kept rt_lighting=1 from a probe and the gate measured the wrong path).
    # Scenario rows override them live through Dx12BenchEntrypoint.
    'rt_lighting'        = '0'
    'rtx_lights'         = '0'
    'rtx_sky'            = '0'
    'rtx_reflections'    = '0'
    'rt_path_trace'      = '0'
}
switch ($Profile) {
    'rawmask'  { $profileKeys['rt_denoise'] = '0' }
    'denoise1' { $profileKeys['rt_denoise'] = '1' }
    'noshadow' { $profileKeys['rt_shadows'] = '0' }
}
$runProfile = [ordered]@{}
foreach ($k in $profileKeys.Keys) { $runProfile[$k] = $profileKeys[$k] }
# Harness session overrides (not the shipped profile).
$runProfile['rt_sun_cone_live'] = '0'
if ($Mode -eq 'parallel') {
    $runProfile['render_scale'] = '50'
}
if ($Overrides) {
    foreach ($part in ($Overrides -split ';')) {
        if (-not $part.Trim()) { continue }
        if ($part -notmatch '^\s*([A-Za-z0-9_]+)\s*=\s*(\S+)\s*$') {
            Die "bad -Overrides entry: $part (expected key=value)"
        }
        $k = $Matches[1]
        if (-not $profileKeys.Contains($k)) {
            Die "unsupported -Overrides key: $k"
        }
        $runProfile[$k] = $Matches[2]
    }
    Log ("overrides: " + (($runProfile.GetEnumerator() | Where-Object { $_.Name -in ($Overrides -replace '\s','' -split ';' | ForEach-Object { ($_ -split '=')[0] }) } | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '))
}
if ($StableSettle) {
    if ($SettleK -lt 2 -or $SettleK -gt 60) { Die "-SettleK must be 2..60 (got $SettleK)" }
    if ($SettleEpsilon -lt 0) { Die "-SettleEpsilon must be >= 0 (got $SettleEpsilon)" }
    if ($SettleTimeoutFrames -lt 40 -or $SettleTimeoutFrames -gt 20000) {
        Die "-SettleTimeoutFrames must be 40..20000 (got $SettleTimeoutFrames)"
    }
    if ($SettleWallSec -lt 1) { Die "-SettleWallSec must be >= 1 (got $SettleWallSec)" }
}
# Harness knobs handed to Write-Profile through script scope (same style as
# $script:adapterName). Written on EVERY run so a leftover bench_settle=stable
# from an earlier run can never silently change a default run.
$script:settleMode = if ($StableSettle) { 'stable' } else { 'built' }
$script:settleK = $SettleK
$script:settleEpsilon = $SettleEpsilon
$script:settleTimeoutFrames = $SettleTimeoutFrames
$script:settleWallSec = $SettleWallSec

function Set-KeyFile([string]$path, [string]$key, [string]$value, [string]$sep = '=') {
    if (-not (Test-Path $path)) { return }
    $lines = [IO.File]::ReadAllLines($path)
    $found = $false
    $re = '^(\s*' + [regex]::Escape($key) + '\s*)([=:])(.*)$'
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $m = [regex]::Match($lines[$i], $re)
        if ($m.Success) {
            # Keep the file's own separator: options.txt uses ':', properties '='.
            $lines[$i] = $m.Groups[1].Value + $m.Groups[2].Value + $value
            $found = $true
        }
    }
    if (-not $found) { $lines = @($lines) + @("$key$sep$value") }
    [IO.File]::WriteAllLines($path, $lines, (New-Object Text.UTF8Encoding($false)))
}

function Remove-KeyFile([string]$path, [string]$key) {
    if (-not (Test-Path $path)) { return }
    $lines = [IO.File]::ReadAllLines($path)
    $re = '^\s*' + [regex]::Escape($key) + '\s*[=:]'
    $kept = @($lines | Where-Object { $_ -notmatch $re })
    [IO.File]::WriteAllLines($path, $kept, (New-Object Text.UTF8Encoding($false)))
}

function Resolve-ConfigPath([string]$mcDir) {
    # The mod reads config\redstonerender.properties. On an instance that still only
    # has the pre-rebrand file, mirror it first (the mod performs the same one-time
    # migration on launch) so the profile edit below lands in the file actually read.
    $cfgDir = Join-Path $mcDir 'config'
    $cfg = Join-Path $cfgDir 'redstonerender.properties'
    if (-not (Test-Path -LiteralPath $cfg)) {
        $legacy = Join-Path $cfgDir 'gl4dx12.properties'
        if (Test-Path -LiteralPath $legacy) {
            New-Item -ItemType Directory -Force -Path $cfgDir | Out-Null
            Copy-Item -LiteralPath $legacy -Destination $cfg -Force
        }
    }
    return $cfg
}

function Write-Profile([string]$cfg, $profileMap, [string]$tagValue, [int]$instance,
    [int]$parallel, [string]$scenarioPath, [string]$outDir) {
    # Forward slashes: Java Properties treats '\' as an escape, so Windows paths
    # written with backslashes would be mangled the first time the mod saves.
    $outFwd = $outDir.Replace('\', '/')
    $scFwd = $scenarioPath.Replace('\', '/')
    foreach ($k in $profileMap.Keys) { Set-KeyFile $cfg $k $profileMap[$k] }
    Set-KeyFile $cfg 'dx12_bench' '0'
    Set-KeyFile $cfg 'bench_matrix' '1'
    Set-KeyFile $cfg 'bench_parallel' "$parallel"
    Set-KeyFile $cfg 'bench_instance' "$instance"
    Set-KeyFile $cfg 'bench_tag' $tagValue
    Set-KeyFile $cfg 'bench_world' 'FrozenAB2'
    Set-KeyFile $cfg 'bench_scenarios' $scFwd
    Set-KeyFile $cfg 'bench_out' $outFwd
    Set-KeyFile $cfg 'bench_capture' '1'
    Set-KeyFile $cfg 'bench_warmup' "$WarmupFrames"
    Set-KeyFile $cfg 'bench_frames' "$FpsFrames"
    Set-KeyFile $cfg 'bench_samples' "$Samples"
    Set-KeyFile $cfg 'bench_sample_stride' "$SampleStride"
    Set-KeyFile $cfg 'bench_adapter' $script:adapterName
    Set-KeyFile $cfg 'bench_settle' $script:settleMode
    Set-KeyFile $cfg 'bench_settle_check' '10'
    Set-KeyFile $cfg 'bench_settle_k' "$script:settleK"
    Set-KeyFile $cfg 'bench_settle_epsilon' "$script:settleEpsilon"
    Set-KeyFile $cfg 'bench_settle_timeout' "$script:settleTimeoutFrames"
    Set-KeyFile $cfg 'bench_settle_wall_sec' "$script:settleWallSec"
}

$script:origInactivity = @{}
$script:origCloudOptions = @{}
function Set-Options([string]$mcDir, [int]$width, [int]$height, [int]$guiScale,
    [bool]$audioOff) {
    $opt = Join-Path $mcDir 'options.txt'
    if (-not (Test-Path $opt)) { return }
    Set-KeyFile $opt 'overrideWidth' "$width" ':'
    Set-KeyFile $opt 'overrideHeight' "$height" ':'
    Set-KeyFile $opt 'guiScale' "$guiScale" ':'
    Set-KeyFile $opt 'pauseOnLostFocus' 'false' ':'
    Set-KeyFile $opt 'maxFps' "$MaxFps" ':'
    # Skip first-run/accessibility UI that costs launch time and gives no benchmark signal.
    Set-KeyFile $opt 'onboardAccessibility' 'false' ':'
    Set-KeyFile $opt 'tutorialStep' 'none' ':'
    Set-KeyFile $opt 'narrator' '0' ':'
    Set-KeyFile $opt 'skipMultiplayerWarning' 'true' ':'
    Set-KeyFile $opt 'skipRealms32bitWarning' 'true' ':'
    # 26.4's vanilla AFK throttle ("inactivityFpsLimit":"afk" -> 30 fps after ~1 min
    # without input) silently caps long automated runs; with Frame Generation on it
    # shows up as rendered=30/presented=60. Force "minimized" for the run and restore
    # the player's value afterwards (see the restore block at the end).
    $m = Select-String -Path $opt -Pattern '^inactivityFpsLimit:(.*)$' | Select-Object -First 1
    if ($m) { $script:origInactivity[$opt] = $m.Matches[0].Groups[1].Value }
    Set-KeyFile $opt 'inactivityFpsLimit' '"minimized"' ':'
    # Vanilla clouds are camera/time dependent and intersect the showcase sky-build arenas
    # (Atrium glass vault, Cavern ceiling, Vista rings), making serial captures non-reproducible
    # across runs/world resets. Pin them off for benchmark captures and restore the user's
    # values at the end, like inactivityFpsLimit above.
    if (-not $NoCloudPin) {
        $cloudSaved = @{}
        # MC 26.4 actually reads cloudStatus (OFF/FAST/FANCY); the legacy renderClouds
        # key is ignored. Pin both so the intended no-cloud benchmark is real.
        foreach ($cloudKey in @('renderClouds', 'cloudStatus', 'cloudRange')) {
            $cm = Select-String -Path $opt -Pattern ("^{0}:(.*)$" -f [regex]::Escape($cloudKey)) |
                Select-Object -First 1
            if ($cm) { $cloudSaved[$cloudKey] = $cm.Matches[0].Groups[1].Value }
            else { $cloudSaved[$cloudKey] = $null }
        }
        $script:origCloudOptions[$opt] = $cloudSaved
        Set-KeyFile $opt 'renderClouds' '"false"' ':'
        Set-KeyFile $opt 'cloudStatus' '"false"' ':'
        Set-KeyFile $opt 'cloudRange' '64' ':'
    }
    if ($audioOff) {
        foreach ($k in @('soundCategory_master', 'soundCategory_music', 'soundCategory_record',
                'soundCategory_weather', 'soundCategory_block', 'soundCategory_hostile',
                'soundCategory_neutral', 'soundCategory_player', 'soundCategory_ambient',
                'soundCategory_voice', 'soundCategory_ui')) {
            Set-KeyFile $opt $k '0.0' ':'
        }
    }
}

# ---------------------------------------------------------------------------
# VRAM guard: read the adapter's live budget through DXGI before launching.
# IDXGIAdapter3::QueryVideoMemoryInfo(LOCAL) gives Budget (what the OS will let
# this process use) and CurrentUsage; DedicatedVideoMemory is the raw size.
# ---------------------------------------------------------------------------
function Get-GpuMemory {
    if (-not ('DxgiVram' -as [type])) {
        $cs = @'
using System;
using System.Runtime.InteropServices;
public static class DxgiVram {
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
        }
        return string.Format("{0}|{1}|{2}|{3}", (d.Description ?? "?").Trim(),
            (ulong)d.DedicatedVideoMemory, budget, usage);
    }
}
'@
        Add-Type -TypeDefinition $cs -Language CSharp -ErrorAction Stop
    }
    $raw = [DxgiVram]::Query()
    if ($raw -like 'ERR:*') { return $null }
    $p = $raw -split '\|'
    return [pscustomobject]@{
        Name    = $p[0]
        Dedicated = [double]$p[1]
        Budget  = [double]$p[2]
        Usage   = [double]$p[3]
    }
}

function Get-RegistryVram {
    # Fallback when DXGI cannot be queried: the adapter's own qwMemorySize.
    try {
        $base = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
        $best = 0.0
        foreach ($k in Get-ChildItem $base -ErrorAction Stop) {
            $v = (Get-ItemProperty $k.PSPath -Name 'HardwareInformation.qwMemorySize' -ErrorAction SilentlyContinue)
            if ($v -and $v.'HardwareInformation.qwMemorySize' -gt $best) { $best = [double]$v.'HardwareInformation.qwMemorySize' }
        }
        if ($best -gt 0) { return $best }
    } catch { }
    return 0.0
}

$gpu = Get-GpuMemory
$script:adapterName = 'unknown'
$budgetBytes = 0.0; $usageBytes = 0.0; $dedicatedBytes = 0.0
if ($gpu) {
    $script:adapterName = $gpu.Name
    $budgetBytes = $gpu.Budget
    $usageBytes = $gpu.Usage
    $dedicatedBytes = $gpu.Dedicated
    if ($budgetBytes -le 0) { $budgetBytes = $gpu.Dedicated }
} else {
    $dedicatedBytes = Get-RegistryVram
    $budgetBytes = $dedicatedBytes * 0.9
    $usageBytes = 0.0
}
if ($budgetBytes -le 0) {
    Log "WARN: could not read the adapter budget (DXGI + registry both failed); skipping the VRAM guard"
    $budgetBytes = 6GB   # conservative floor, guard still runs
}

$needBytes = [double]$Instances * [double]$PerInstanceVramMb * 1MB
$availBytes = [Math]::Max(0.0, $budgetBytes - $usageBytes)
$maxFit = if ($PerInstanceVramMb -gt 0) { [Math]::Floor(($availBytes * 0.90) / ($PerInstanceVramMb * 1MB)) } else { 0 }
Log ("adapter   : {0}" -f $script:adapterName)
Log ("vram      : dedicated={0:N2} GiB  live budget={1:N2} GiB  in use={2:N2} GiB  available={3:N2} GiB" -f `
        ($dedicatedBytes / 1GB), ($budgetBytes / 1GB), ($usageBytes / 1GB), ($availBytes / 1GB))
Log ("vram plan : {0} instance(s) x {1} MB = {2:N2} GiB ; {3:N0} instance(s) would fit at 90% of available" -f `
        $Instances, $PerInstanceVramMb, ($needBytes / 1GB), $maxFit)
if ($needBytes -gt ($availBytes * 0.90)) {
    Die ("{0} instance(s) x {1} MB ({2:N2} GiB) does not fit in {3:N2} GiB of available adapter budget. " -f `
            $Instances, $PerInstanceVramMb, ($needBytes / 1GB), ($availBytes / 1GB) +
        "Reduce -Instances to $([Math]::Max(1,[int]$maxFit)) or lower -PerInstanceVramMb only if you have measured the real per-instance peak. " +
        "Starting anyway is how a run earns DEVICE_REMOVED and gets blamed on the renderer.")
}
if ($Mode -eq 'parallel' -and $Instances -gt 1) {
    Log "parallel : capture is serialised by a lock file; instance timing is NOT comparable (GPU contention)"
}

# ---------------------------------------------------------------------------
# Instance directory for each slot. Slot 1 is the Prism instance the deploy
# script owns; slots 2-3 are full copies with their own game directory, their
# own copy of the FrozenAB2 save and their own redstonerender.properties.
# ---------------------------------------------------------------------------
function Get-Slot([int]$n) {
    $id = if ($n -eq 1) { $primaryId } else { "$primaryId-p$n" }
    return [pscustomobject]@{ N = $n; Id = $id; Dir = (Join-Path $instRoot $id); Mc = (Join-Path (Join-Path $instRoot $id) '.minecraft') }
}

function New-InstanceCopy($slot) {
    $src = Join-Path $instRoot $primaryId
    # Rebuild the slot from the primary every parallel run. Refreshing only mods/dll/save
    # on an old copy left stale instance-side visual state: p2 rendered valid-looking
    # frames with wrong block textures versus slot 1 (round 37). The harness-owned p2
    # launcher console can hold its directory after javaw stops, so close that wrapper
    # first, retry removal, then copy fresh.
    if (Test-Path $slot.Dir) {
        Log ("refreshing instance copy {0}" -f $slot.Id)
        Get-Process prismlauncher -ErrorAction SilentlyContinue |
            Where-Object { $_.MainWindowTitle -and $_.MainWindowTitle.Contains($slot.Id) } |
            ForEach-Object {
                $null = $_.CloseMainWindow()
                if (-not $_.WaitForExit(5000)) {
                    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
                    $null = $_.WaitForExit(3000)
                }
            }
        # The previous slot javaw may still be exiting after the harness stop; deleting
        # or copying underneath it can leave a half-updated save/texture state (the
        # intermittent purple Vista wing in q-settle5). Wait for it to be gone first.
        for ($w = 0; $w -lt 32; $w++) {
            $alive = Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction SilentlyContinue |
                Where-Object { $_.CommandLine -and $_.CommandLine -like "*$($slot.Id)*" }
            if (-not $alive) { break }
            if ($w -eq 31) {
                $alive | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
            }
            Start-Sleep -Milliseconds 250
        }
        for ($try = 0; $try -lt 10 -and (Test-Path $slot.Dir); $try++) {
            Remove-Item $slot.Dir -Recurse -Force -ErrorAction SilentlyContinue
            if (Test-Path $slot.Dir) { Start-Sleep -Milliseconds 400 }
        }
        if (Test-Path $slot.Dir) { Die "could not replace stale slot copy $($slot.Dir)" }
    }
    Log ("creating instance copy {0}" -f $slot.Id)
    $null = robocopy $src $slot.Dir /E /NFL /NDL /NJH /NJS /XD logs crash-reports screenshots saves
    if ($LASTEXITCODE -ge 8) { Die "robocopy failed for $($slot.Id) (exit $LASTEXITCODE)" }
    Set-KeyFile (Join-Path $slot.Dir 'instance.cfg') 'name' $slot.Id
    Set-KeyFile (Join-Path $slot.Dir 'instance.cfg') 'JoinWorldOnLaunch' ''
    # Own copy of the test save. The user's "New World" is never read. Refresh it on
    # every run: an older p2 copy otherwise kept a stale world/palette and rendered
    # valid-looking but different blocks versus slot 1 in parallel quality passes.
    $srcSave = Join-Path (Join-Path $instRoot $primaryId) '.minecraft\saves\FrozenAB2'
    $dstSave = Join-Path $slot.Mc 'saves\FrozenAB2'
    Log ("refreshing test save -> {0}" -f $dstSave)
    # robocopy, not Copy-Item: the primary client may still be exiting and holding
    # session.lock; mirror every other file and skip that per-process lock.
    $null = robocopy $srcSave $dstSave /MIR /XF session.lock /NFL /NDL /NJH /NJS
    if ($LASTEXITCODE -ge 8) { Die "robocopy test save failed for $($slot.Id) (exit $LASTEXITCODE)" }
    # session.lock must be per-copy: a stale lock from a killed client would block open.
    $lock = Join-Path $dstSave 'session.lock'
    if (Test-Path $lock) { Remove-Item $lock -Force -ErrorAction SilentlyContinue }
    $lock1 = Join-Path $srcSave 'session.lock'
    if (Test-Path $lock1) { Remove-Item $lock1 -Force -ErrorAction SilentlyContinue }
    return $slot
}

function Stop-InstanceClient([string]$id) {
    # Only processes launched for THIS instance: another agent's client (or the
    # primary while a parallel run owns it) must not be collateral.
    Get-CimInstance Win32_Process -Filter "Name='javaw.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine -like "*$id*" } |
        ForEach-Object {
            Log ("stopping {0} (pid {1})" -f $id, $_.ProcessId)
            Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
        }
}

function Wait-Done([string]$path, [int]$timeoutSec) {
    $deadline = (Get-Date).AddSeconds($timeoutSec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path $path) { return $true }
        Start-Sleep -Milliseconds 500
    }
    return $false
}

function Clear-Artifacts([string]$t) {
    foreach ($pat in @("matrix-$t.jsonl", "matrix-$t.done", '*.capture.lock', '.capture.lock')) {
        Get-ChildItem (Join-Path $benchDir $pat) -ErrorAction SilentlyContinue |
            Remove-Item -Force -ErrorAction SilentlyContinue
    }
}

function Invoke-DeployRun([bool]$build) {
    $deployArgs = @('-SkipBuild')
    if ($build) { $deployArgs = @() }
    if ($DllPath) {
        $deployArgs += @('-DllPath', (Resolve-Path -LiteralPath $DllPath).Path)
    }
    $deployArgs += @('-RepoRoot', $repo, '-InstanceId', $primaryId, '-PrismInstances', $instRoot)
    if ($PidScoped) {
        $deployArgs += @('-PidScoped')
        if ($ClientStateFile) { $deployArgs += @('-ClientStateFile', $ClientStateFile) }
    }
    # PS 5.1 turns a native child's stderr into a terminating error when the
    # caller's ErrorActionPreference is Stop (known pitfall; see check.ps1). The
    # deploy child legitimately writes step progress there, so keep it
    # non-terminating and use its exit code + STATE marker as the signal.
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $dep = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File `
            (Join-Path $PSScriptRoot 'deploy-dx12-26.4.ps1') @deployArgs 2>&1
        $depRc = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $oldEap
    }
    $text = $dep -join "`n"
    if ($text -notmatch 'STATE: DX12 RUNNING' -or $depRc -ne 0) {
        Log $text
        Die "client did not reach DX12 RUNNING (deploy/launch failed, exit $depRc)"
    }
    return $text
}

# ---------------------------------------------------------------------------
# Launch plan
# ---------------------------------------------------------------------------
$slots = @()
for ($i = 1; $i -le $Instances; $i++) { $slots += (Get-Slot $i) }

Log ("=== bench mode={0} profile={1} tag={2} scenarios={3} {4} ===" -f `
        $Mode, $Profile, $Tag, (Split-Path $Scenarios -Leaf), (Get-Date -Format s))
Log ("profile   : " + (($runProfile.Keys | ForEach-Object { "$_=$($runProfile[$_])" }) -join ' '))
Log ("settle    : " + $(if ($script:settleMode -eq 'stable') {
            "stable (k=$SettleK eps=$SettleEpsilon timeout=${SettleTimeoutFrames}f/${SettleWallSec}s; scenario rows may override via settle/settleStable)"
        } else {
            "built-count (legacy; pass -StableSettle to wait for RT scene quiescence)"
        }))
Log ("gpu timing: " + $(if ($GpuTiming) {
            "on (-GpuTiming; DX12_GPU_TIMING=1 inherited by the bench client)"
        } else {
            "off (DX12_GPU_TIMING cleared from the bench client environment)"
        }))
if ($Mode -eq 'parallel') {
    Log "mode note : parallel rows are valid for IMAGE/MASK comparison only. fps is not measured and"
    Log "            must not be compared between instances: they share one GPU, so any timing delta"
    Log "            is contention, not the build."
}

if ($DryRun) {
    foreach ($s in $slots) {
        Log ("slot {0}: id={1} dir={2} cfg={3}" -f $s.N, $s.Id, $s.Dir,
            (Join-Path $s.Mc 'config\redstonerender.properties'))
    }
    Log "dry run: no build, no launch"
    exit 0
}

# ---------------------------------------------------------------------------
# Configure, launch, wait
# ---------------------------------------------------------------------------
foreach ($s in $slots) {
    if ($s.N -gt 1) { New-InstanceCopy $s | Out-Null }
}

$runTagFor = {
    param($slot)
    if ($Mode -eq 'parallel') { return ("{0}-i{1}" -f $Tag, $slot.N) }
    return $Tag
}

if (-not $NoBuild) {
    # Build through the deploy script's own path so a compile error fails here,
    # before the client is disturbed.
    Log "building (gradlew build via deploy-dx12-26.4.ps1) ..."
}

foreach ($s in $slots) {
    $cfg = Resolve-ConfigPath $s.Mc
    $rt = & $runTagFor $s
    Clear-Artifacts $rt
    Write-Profile $cfg $runProfile $rt $s.N $([int]($Mode -eq 'parallel')) $Scenarios $benchDir
    if ($Mode -eq 'parallel') {
        Set-Options $s.Mc 640 360 2 $true
    } else {
        Set-Options $s.Mc $WinWidth $WinHeight 0 $false
    }
    Log ("configured {0}: tag={1} cfg={2}" -f $s.Id, $rt, $cfg)
}

# Deploy + launch slot 1 (the deploy script packages the jar and launches).
$null = Invoke-DeployRun (-not $NoBuild)

# Parallel slots 2..N: payload came from the deploy; launch them directly.
for ($i = 1; $i -lt $slots.Count; $i++) {
    $s = $slots[$i]
    $null = robocopy (Join-Path $slots[0].Mc 'mods') (Join-Path $s.Mc 'mods') /MIR /NFL /NDL /NJH /NJS
    $null = robocopy (Join-Path $slots[0].Mc 'dx12mod') (Join-Path $s.Mc 'dx12mod') /MIR /NFL /NDL /NJH /NJS
    Log ("launching {0} ..." -f $s.Id)
    Start-Process -FilePath (Join-Path $env:LOCALAPPDATA 'Programs\PrismLauncher\prismlauncher.exe') `
        -ArgumentList '--launch', $s.Id | Out-Null
}

# Wait for every instance's done file.
$allOk = $true
$results = @()
foreach ($s in $slots) {
    $rt = & $runTagFor $s
    $done = Join-Path $benchDir ("matrix-{0}.done" -f $rt)
    $jsonl = Join-Path $benchDir ("matrix-{0}.jsonl" -f $rt)
    $ok = Wait-Done $done $TimeoutSec
    if (-not $ok) {
        Log ("TIMEOUT waiting for {0}" -f $done)
        $allOk = $false
        continue
    }
    $d = Get-Content $done -Raw | ConvertFrom-Json
    Log ("{0}: rows={1}/{2} ok={3} jsonl={4}" -f $s.Id, $d.rows, $d.scenarios, $d.ok, $jsonl)
    if ($d.error) { Log ("  error: " + $d.error); $allOk = $false }
    if (-not $d.ok) { $allOk = $false }
    $results += [pscustomobject]@{ Slot = $s; Tag = $rt; Done = $d; Jsonl = $jsonl }
}

# ---------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------
$reportPy = Join-Path $PSScriptRoot 'bench-matrix-report.py'
$py = Resolve-Dx12Python $Python

if (-not $NoReport -and (Test-Path $reportPy) -and $results.Count -gt 0) {
    foreach ($r in $results) {
        if (-not (Test-Path $r.Jsonl)) { continue }
        $pyArgs = @($reportPy, '--current', $r.Jsonl)
        if ($Baseline) { $pyArgs += @('--baseline', $Baseline) }
        elseif (Test-Path (Join-Path $benchDir ("baseline-{0}.jsonl" -f $Mode))) {
            $pyArgs += @('--baseline', (Join-Path $benchDir ("baseline-{0}.jsonl" -f $Mode)))
        }
        Log ("--- report {0} ---" -f (Split-Path $r.Jsonl -Leaf))
        & $py @pyArgs
    }
    if ($UpdateBaseline -and $Mode -eq 'matrix' -and $results.Count -eq 1) {
        Copy-Item $results[0].Jsonl (Join-Path $benchDir 'baseline-matrix.jsonl') -Force
        Log ("baseline updated: " + (Join-Path $benchDir 'baseline-matrix.jsonl'))
    }
}

# ---------------------------------------------------------------------------
# Leave the fixture clean
# ---------------------------------------------------------------------------
function Restore-Shipped([string]$cfg) {
    foreach ($k in $profileKeys.Keys) { Set-KeyFile $cfg $k $profileKeys[$k] }
    Set-KeyFile $cfg 'dx12_bench' '0'
    Set-KeyFile $cfg 'bench_matrix' '0'
    Set-KeyFile $cfg 'bench_settle' 'built'
}
foreach ($s in $slots) { Restore-Shipped (Resolve-ConfigPath $s.Mc) }
foreach ($k in $script:origInactivity.Keys) {
    Set-KeyFile $k 'inactivityFpsLimit' $script:origInactivity[$k] ':'
}
foreach ($opt in $script:origCloudOptions.Keys) {
    foreach ($cloudKey in $script:origCloudOptions[$opt].Keys) {
        $savedValue = $script:origCloudOptions[$opt][$cloudKey]
        if ($null -eq $savedValue) { Remove-KeyFile $opt $cloudKey }
        else { Set-KeyFile $opt $cloudKey $savedValue ':' }
    }
}

if (-not $KeepClient) {
    if ($PidScoped) {
        $stopArgs = @('-Action', 'stop', '-InstanceId', $primaryId, '-PrismInstances', $instRoot, '-RepoRoot', $repo)
        if ($ClientStateFile) { $stopArgs += @('-StateFile', $ClientStateFile) }
        $stopOut = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File `
            (Join-Path $PSScriptRoot 'factory-client.ps1') @stopArgs 2>&1
        $stopRc = $LASTEXITCODE
        $stopOut | ForEach-Object { Log ([string]$_) }
        if ($stopRc -ne 0) {
            Log "WARN: PID-scoped stop exited $stopRc; a stale factory client may remain (client status shows ownership)"
        }
    } else {
        foreach ($s in $slots) { Stop-InstanceClient $s.Id }
    }
    Log "clients stopped (use -KeepClient to leave one in-world)"
} else {
    Log "client(s) left running; shipped profile restored (rt_sun_cone_live applies next launch)"
}

if (-not $allOk) { Log "BENCH RESULT: CHECK -> at least one instance did not finish cleanly"; exit 1 }
Log "BENCH RESULT: PASS (artifacts written under $benchDir)"
