//! AMD FSR Frame Generation 4.0.2 (`ffx-api`, swapchain variant).
//!
//! Ported from `native/src/amd_fg.cpp`:
//!
//! * [`FramegenRuntime::set_config`] / [`FramegenRuntime::set_interp_gate_px`] —
//!   `amdFgSetConfig:1346-1356` and `amdFgSetInterpGatePx:1362-1372`, including the
//!   `DX12_AMD_FG` / `DX12_FG_INTERP_GATE_PX` environment overrides and the config latch
//!   (turning `amd_fg` off destroys both contexts);
//! * [`FramegenRuntime::probe`] — the provider/effect version queries (`logAvailableVersions`
//!   `:467-509`), for the FrameGeneration effect **and** the FrameGenerationSwapchain effect;
//! * [`build_create_flags`] — `buildCreateFlags:1774-1808` (`DEPTH_INVERTED` always,
//!   `ASYNC_WORKLOAD_SUPPORT` on by default, `HIGH_DYNAMIC_RANGE` for a 10-bit target, env
//!   overrides);
//! * [`FramegenRuntime::create_swapchain`] — the **ForHwnd-first** model:
//!   `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12` with the swapchain version desc
//!   chained (`amdFgCreateSwapchainForHwnd:1586-1730`). The wrap-then-fallback path is
//!   deliberately absent: on FG 4.0.2 + Adrenalin 26.11.2 the wrap provider returns a runtime
//!   error and crashes the host (`amd_fg.cpp:1526-1549`), and the manifest forbids silently
//!   falling back;
//! * [`FramegenRuntime::ensure_context`] — `amdFgEnsureContext:1812-1934` (display/maxRender,
//!   back-buffer format, version chain, provider-version query, recreate on size/format change);
//! * [`FramegenRuntime::prepare`] — `amdFgPrepare:2048-2417`: strict `frameID + 1`, frame time
//!   clamped to 0.5..250 ms, `ffxConfigureDescFrameGeneration`, `PrepareV2` through the SEH shim,
//!   honest counters;
//! * [`hud`] — the present-callback/HUD **decision** scaffolding (route selection, arm-after-first-
//!   success, shadow-ring rotation). The live UI draw is not wired in this milestone; see
//!   `renderer/docs/FFX.md` §10.2 for the exact surface changes it needs.
//!
//! **Honesty rules.** `is_active()` means "a FrameInterpolation swapchain *and* an FG context
//! exist and the config enables the feature". A loaded DLL, a queried provider version or a
//! pushed config never claims activity on its own. The per-frame configure currently keeps
//! `frameGenerationEnabled = false` because the interpolation callback (which dispatches
//! `ffxDispatchDescFrameGeneration`) is not wired yet; the probe therefore proves swapchain +
//! context + `PrepareV2`, not frame uplift.
//!
//! **HUD hazard (hard rule).** Never call `GetBuffer` or any other swapchain method from inside
//! the FFX present callback. The frozen host proved it hangs the present thread on generated
//! frames (`amd_fg.cpp:1097-1105`); the shadow ring exists so the callback samples an already
//! copied HUD texture instead of touching the swapchain.

#![allow(unsafe_code)] // raw COM pointers cross the FFX ABI; every use has a safety note.

use std::ffi::c_void;
use std::ptr;
use std::time::Instant;

use redstone_diag::evidence;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory4, IDXGISwapChain3,
    IDXGISwapChain4,
};
use windows::core::Interface;

use crate::FfxError;
use crate::api::{
    self, ConfigureDescFrameGeneration, CreateBackendDx12Desc, CreateContextDescFrameGeneration,
    CreateContextDescFrameGenerationSwapChainForHwndDx12,
    CreateContextDescFrameGenerationSwapChainVersionDx12, CreateContextDescFrameGenerationVersion,
    DispatchDescFrameGenerationPrepareV2, FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_VERSION,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12,
    FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION_PREPARE_V2, FFX_API_RESOURCE_STATE_COMPUTE_READ,
    FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT, FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING,
    FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE, FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED,
    FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS,
    FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE,
    FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION,
    FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION, FFX_FRAMEGENERATION_VERSION, FfxApiDimensions2D,
    FfxApiFloatCoords2D, FfxApiHeader, FfxApiRect2D, FfxApiResource,
};
use crate::guarded;
use crate::loader::{FfxLibrary, ProviderVersion, VersionInfo, provider_id_text, versions_text};
use crate::upscale::CameraParams;

/// The SDR swapchain format the FI swapchain uses by default.
pub const DEFAULT_BACK_BUFFER_FORMAT: u32 = DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32;

// ---------------------------------------------------------------------------------------------
// Config and environment policy
// ---------------------------------------------------------------------------------------------

/// The Java-pushed configuration (`Dx12Config.amd_fg` and `fg_interp_gate_px`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FramegenConfig {
    pub enabled: bool,
    /// Per-frame displacement threshold in pixels above which no generated frame is presented.
    /// `0` = gate off (`amd_fg.cpp:209-214`).
    pub interp_gate_px: f32,
}

impl Default for FramegenConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interp_gate_px: 0.0,
        }
    }
}

/// `DX12_AMD_FG=1` enables frame generation independently of Java (`amdFgEnvOn:1341-1344`).
pub fn enabled_by_env(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        value
            .chars()
            .next()
            .is_some_and(|first| matches!(first, '1' | 't' | 'T' | 'y' | 'Y'))
    })
}

/// The oracle's `envFlagOff` (`amd_fg.cpp:141-147`): unset keeps the default, an explicit
/// `0/f/n` turns a default-on flag off.
fn env_flag_off(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        value
            .chars()
            .next()
            .is_some_and(|first| matches!(first, '0' | 'f' | 'F' | 'n' | 'N'))
    })
}

/// `fgInterpGatePx` (`amd_fg.cpp:209-214`): a non-negative `DX12_FG_INTERP_GATE_PX` overrides the
/// Java value; the config value is clamped to `0..=512`.
pub fn interp_gate_px(config: f32, env: Option<f32>) -> f32 {
    if let Some(value) = env.filter(|value| value.is_finite() && *value >= 0.0) {
        return value.min(512.0);
    }
    if config.is_finite() && config > 0.0 {
        config.min(512.0)
    } else {
        0.0
    }
}

/// Environment inputs to [`build_create_flags`], split out so the decision is unit-testable.
#[derive(Debug, Clone, Copy, Default)]
pub struct CreateFlagInputs {
    /// `DX12_FG_FLAGS` (decimal or `0x` hex) wins over everything except the HDR bit.
    pub forced_flags: Option<u32>,
    /// `DX12_FG_DEBUG=1`: add `FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING`.
    pub debug: bool,
    /// `DX12_FG_ASYNC=0`: remove the async-workload bit (on by default).
    pub async_off: bool,
    /// `DX12_FG_MV_JITTER_CANCEL=1` (default off: our MVs are already jitter-free).
    pub mv_jitter_cancel: bool,
    /// `DX12_FG_MV_DISPLAY_RES=1` (default off: our MVs are render-resolution).
    pub mv_display_res: bool,
    /// `DX12_FG_DEPTH_INFINITE=1` (default off: the projection has a finite far plane).
    pub depth_infinite: bool,
}

/// `buildCreateFlags` (`amd_fg.cpp:1774-1808`).
///
/// `DEPTH_INVERTED` is always present (the renderer is reverse-Z `[1..0]`).
/// `ASYNC_WORKLOAD_SUPPORT` is on unless `DX12_FG_ASYNC` is an explicit off, matching the shipped
/// 2026-12-13 policy. `HIGH_DYNAMIC_RANGE` is a correctness bit for a 10-bit (PQ) back buffer and
/// survives `DX12_FG_FLAGS`.
pub fn build_create_flags(back_buffer_format: u32, inputs: CreateFlagInputs) -> u32 {
    let hdr = back_buffer_format == api::FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM;
    if let Some(flags) = inputs.forced_flags {
        let flags = if hdr {
            flags | FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE
        } else {
            flags
        };
        evidence(format!(
            "[dx12-fg] create flags forced by DX12_FG_FLAGS=0x{flags:x} (hdr={})",
            u8::from(hdr)
        ));
        return flags;
    }
    let mut flags = FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED;
    if hdr {
        flags |= FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE;
    }
    if !inputs.async_off {
        flags |= FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT;
    }
    if inputs.mv_jitter_cancel {
        flags |= FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION;
    }
    if inputs.mv_display_res {
        flags |= FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS;
    }
    if inputs.debug {
        flags |= FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING;
    }
    if inputs.depth_infinite {
        flags |= FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE;
    }
    flags
}

/// Human-readable FG create flags for the `[dx12-fg]` context line.
pub fn create_flags_text(flags: u32) -> String {
    let mut parts = Vec::new();
    if flags & FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED != 0 {
        parts.push("depth-inverted");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE != 0 {
        parts.push("hdr");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT != 0 {
        parts.push("async");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION != 0 {
        parts.push("mv-jitter-cancel");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 {
        parts.push("mv-display-res");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING != 0 {
        parts.push("debug-checking");
    }
    if flags & FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE != 0 {
        parts.push("depth-infinite");
    }
    if parts.is_empty() {
        "(none)".to_owned()
    } else {
        parts.join("|")
    }
}

/// The environment read once at runtime creation.
#[derive(Debug, Clone)]
struct EnvInputs {
    enabled: bool,
    gate: Option<f32>,
    flags: CreateFlagInputs,
    /// `DX12_FG_JITTER_SIGN` (default −1, the AMD sample convention).
    jitter_sign: f32,
    /// `DX12_FG_MV_SCALE` (default 1: pixel-space render-resolution MVs).
    mv_scale: f32,
    /// `DX12_FG_DEBUG_FLAGS` OR-ed into `PrepareV2.flags` (0 = off).
    debug_flags: u32,
}

impl EnvInputs {
    fn read() -> Self {
        let async_value = std::env::var("DX12_FG_ASYNC").ok();
        Self {
            enabled: enabled_by_env(std::env::var("DX12_AMD_FG").ok().as_deref()),
            gate: env_f32("DX12_FG_INTERP_GATE_PX"),
            flags: CreateFlagInputs {
                forced_flags: env_u32("DX12_FG_FLAGS"),
                debug: env_flag_on("DX12_FG_DEBUG"),
                async_off: env_flag_off(async_value.as_deref()),
                mv_jitter_cancel: env_flag_on("DX12_FG_MV_JITTER_CANCEL"),
                mv_display_res: env_flag_on("DX12_FG_MV_DISPLAY_RES"),
                depth_infinite: env_flag_on("DX12_FG_DEPTH_INFINITE"),
            },
            jitter_sign: env_f32("DX12_FG_JITTER_SIGN").unwrap_or(-1.0),
            mv_scale: env_f32("DX12_FG_MV_SCALE").unwrap_or(1.0),
            debug_flags: env_u32("DX12_FG_DEBUG_FLAGS").unwrap_or(0),
        }
    }
}

fn env_flag_on(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|value| {
        value
            .chars()
            .next()
            .is_some_and(|first| matches!(first, '1' | 't' | 'T' | 'y' | 'Y'))
    })
}

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
}

fn env_u32(name: &str) -> Option<u32> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .map_or_else(|| value.parse::<u32>(), |hex| u32::from_str_radix(hex, 16))
        .ok()
}

// ---------------------------------------------------------------------------------------------
// Swapchain request / handle
// ---------------------------------------------------------------------------------------------

/// The DXGI desc the FI swapchain is created with (`amdFgCreateSwapchainForHwnd:1599-1641`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapChainRequest {
    /// `HWND` as an integer (the ABI carries it as `jlong`).
    pub hwnd: usize,
    pub width: u32,
    pub height: u32,
    /// DXGI format ordinal; SDR uses RGBA8, HDR10 uses R10G10B10A2.
    pub format: u32,
    pub buffer_count: u32,
    /// DXGI_SCALING ordinal: `0` STRETCH (shipped), `1` NONE.
    pub scaling: u32,
    /// Extra `DXGI_SWAP_CHAIN_FLAG_*` bits (`DX12_FG_SC_FLAGS`).
    pub flags: u32,
}

impl Default for SwapChainRequest {
    fn default() -> Self {
        Self {
            hwnd: 0,
            width: 1920,
            height: 1080,
            format: DEFAULT_BACK_BUFFER_FORMAT,
            buffer_count: 4,
            scaling: DXGI_SCALING_STRETCH.0 as u32,
            flags: 0,
        }
    }
}

impl SwapChainRequest {
    fn desc1(self) -> DXGI_SWAP_CHAIN_DESC1 {
        DXGI_SWAP_CHAIN_DESC1 {
            Width: self.width,
            Height: self.height,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(self.format as i32),
            Stereo: windows::core::BOOL(0),
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: self.buffer_count,
            Scaling: DXGI_SCALING(self.scaling as i32),
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_UNSPECIFIED,
            Flags: self.flags,
        }
    }
}

/// The swapchain FFX created for frame interpolation (`s->swapChain` after the ForHwnd path).
///
/// The `IDXGISwapChain4` reference is owned: FFX transfers one reference to the caller, and it
/// must be released only after the swapchain context is destroyed (`amd_fg.cpp:1761-1765`).
pub struct FramegenSwapChain {
    raw: IDXGISwapChain4,
    width: u32,
    height: u32,
    format: u32,
}

impl FramegenSwapChain {
    pub fn raw(&self) -> &IDXGISwapChain4 {
        &self.raw
    }

    pub fn as_swapchain3(&self) -> Option<IDXGISwapChain3> {
        self.raw.cast::<IDXGISwapChain3>().ok()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The DXGI format the provider actually created (may differ from the request for HDR).
    pub fn format(&self) -> u32 {
        self.format
    }

    /// `GetDesc1`, returning the real buffer count/format after creation
    /// (`amd_fg.cpp:1691-1701`).
    pub fn desc1(&self) -> Option<DXGI_SWAP_CHAIN_DESC1> {
        // SAFETY: the swapchain is live; GetDesc1 returns a POD descriptor.
        unsafe { self.raw.GetDesc1() }.ok()
    }

    pub fn buffer_count(&self) -> u32 {
        self.desc1().map_or(0, |desc| desc.BufferCount)
    }

    pub fn current_back_buffer_index(&self) -> u32 {
        // SAFETY: the swapchain is live; the call takes no pointers.
        unsafe { self.raw.GetCurrentBackBufferIndex() }
    }

    /// Fetch one back-buffer resource. **Never call this from the FFX present callback**
    /// (`amd_fg.cpp:1097-1105`).
    pub fn get_buffer(&self, index: u32) -> Result<ID3D12Resource, FfxError> {
        // SAFETY: the swapchain is live; GetBuffer returns an owned ID3D12Resource or an error.
        unsafe { self.raw.GetBuffer::<ID3D12Resource>(index) }.map_err(|error| FfxError::Hresult {
            call: "IDXGISwapChain::GetBuffer",
            code: error.code().0 as u32,
        })
    }

    /// `Present`; success HRESULTs (including `DXGI_STATUS_OCCLUDED`) are reported as `0`.
    pub fn present(&self, sync_interval: u32) -> u32 {
        // SAFETY: the swapchain is live; Present takes scalar arguments.
        let hr = unsafe { self.raw.Present(sync_interval, DXGI_PRESENT(0)) };
        hr.0 as u32
    }
}

// ---------------------------------------------------------------------------------------------
// Per-frame inputs
// ---------------------------------------------------------------------------------------------

/// Camera basis vectors the `PrepareV2` descriptor carries (`amd_fg.cpp:2329-2332`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraBasis {
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
}

impl Default for CameraBasis {
    fn default() -> Self {
        Self {
            position: [0.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            right: [1.0, 0.0, 0.0],
            forward: [0.0, 0.0, 1.0],
        }
    }
}

impl CameraBasis {
    /// Replace any non-finite vector with its default; NaN never reaches the provider.
    pub fn sanitized(self) -> Self {
        let default = Self::default();
        let fix = |value: [f32; 3], fallback: [f32; 3]| {
            if value.iter().all(|component| component.is_finite()) {
                value
            } else {
                fallback
            }
        };
        Self {
            position: fix(self.position, default.position),
            up: fix(self.up, default.up),
            right: fix(self.right, default.right),
            forward: fix(self.forward, default.forward),
        }
    }
}

/// One prepared frame.
pub struct PrepareInputs<'a> {
    /// The game's open command list; FFX records prepare work into it.
    pub command_list: &'a ID3D12GraphicsCommandList,
    /// Render-resolution depth (R32_FLOAT), `None` when the capture did not produce one.
    pub depth: Option<&'a ID3D12Resource>,
    /// Render-resolution pixel-space motion vectors (R16G16_FLOAT), jitter-free.
    pub motion_vectors: Option<&'a ID3D12Resource>,
    pub render_size: (u32, u32),
    /// Pixel-space camera jitter; the runtime applies the jitter sign like the oracle.
    pub jitter: (f32, f32),
    pub camera: CameraParams,
    pub camera_basis: CameraBasis,
    /// Measured frame time in ms; `None` uses the runtime's QPC delta.
    pub frame_time_ms: Option<f32>,
    /// Scene cut / resize / config change pulse.
    pub reset: bool,
}

impl PrepareInputs<'_> {
    fn has_capture(&self) -> bool {
        self.depth.is_some()
            && self.motion_vectors.is_some()
            && self.render_size.0 > 0
            && self.render_size.1 > 0
    }
}

/// What one `prepare` call did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrepareStats {
    pub frame_id: u64,
    pub reset: bool,
    /// `true` when the depth/MV inputs existed and `PrepareV2` was dispatched.
    pub dispatched: bool,
    pub millis: f64,
    pub rendered: u64,
    pub presented: u64,
}

// ---------------------------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------------------------

/// One created swapchain context plus its owned swapchain.
struct SwapChainState {
    context: api::FfxContext,
    swapchain: FramegenSwapChain,
    /// The create-descriptor chain must outlive the context (`ffx_framegeneration.h:132-133`).
    _descs: Box<SwapChainContextDescs>,
    requested: SwapChainRequest,
}

/// One created FG context.
struct ContextState {
    context: api::FfxContext,
    display: (u32, u32),
    max_render: (u32, u32),
    back_buffer_format: u32,
    flags: u32,
    _descs: Box<FgContextDescs>,
}

struct SwapChainContextDescs {
    for_hwnd: CreateContextDescFrameGenerationSwapChainForHwndDx12,
    version: CreateContextDescFrameGenerationSwapChainVersionDx12,
}

struct FgContextDescs {
    create: CreateContextDescFrameGeneration,
    version: CreateContextDescFrameGenerationVersion,
    backend: CreateBackendDx12Desc,
}

/// The FG state machine. One per process (held by the JNI bridge), never one per frame.
pub struct FramegenRuntime {
    config: FramegenConfig,
    config_explicit: bool,
    env: EnvInputs,
    library: Option<FfxLibrary>,
    load_error: Option<String>,
    swapchain: Option<SwapChainState>,
    context: Option<ContextState>,
    create_error: Option<String>,
    /// A failed create/parameter combination is latched until a config/size change
    /// (`PORTING-MANIFEST-ffx.md` §13 R5).
    disabled: Option<String>,
    versions: Vec<VersionInfo>,
    swapchain_versions: Vec<VersionInfo>,
    versions_logged: bool,
    provider: Option<ProviderVersion>,
    needs_reset: bool,
    frame_id: u64,
    last_configured_id: u64,
    rendered: u64,
    generated: u64,
    presented: u64,
    prepare_ok: u64,
    prepare_fail: u64,
    last_status_log: Option<String>,
    last_prepare: Option<Instant>,
    last_legacy_params: Option<(i32, f32)>,
}

impl Default for FramegenRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl FramegenRuntime {
    pub fn new() -> Self {
        let env = EnvInputs::read();
        evidence(format!(
            "[dx12-fg] enable policy: config=off env_default={} (DX12_AMD_FG='{}'); the config \
             latch is Java's amd_fg push, the env override stays honoured",
            u8::from(env.enabled),
            std::env::var("DX12_AMD_FG").unwrap_or_else(|_| "(unset)".to_owned())
        ));
        if let Some(gate) = env.gate {
            evidence(format!(
                "[dx12-fg] interp gate forced by DX12_FG_INTERP_GATE_PX={gate:.1}px (overrides the \
                 Java config)"
            ));
        }
        Self {
            config: FramegenConfig::default(),
            config_explicit: false,
            env,
            library: None,
            load_error: None,
            swapchain: None,
            context: None,
            create_error: None,
            disabled: None,
            versions: Vec::new(),
            swapchain_versions: Vec::new(),
            versions_logged: false,
            provider: None,
            needs_reset: true,
            frame_id: 0,
            last_configured_id: 0,
            rendered: 0,
            generated: 0,
            presented: 0,
            prepare_ok: 0,
            prepare_fail: 0,
            last_status_log: None,
            last_prepare: None,
            last_legacy_params: None,
        }
    }

    pub fn config(&self) -> FramegenConfig {
        self.config
    }

    /// `amdFgConfiguredOn`: the explicit Java value OR the environment latch.
    pub fn effective_enabled(&self) -> bool {
        (self.config_explicit && self.config.enabled) || self.env.enabled
    }

    /// `amdFgIsActive`: both contexts exist AND the feature is enabled. Never true on a DLL
    /// load, a config push or a swapchain alone.
    pub fn is_active(&self) -> bool {
        self.effective_enabled() && self.swapchain.is_some() && self.context.is_some()
    }

    pub fn has_swapchain(&self) -> bool {
        self.swapchain.is_some()
    }

    pub fn has_context(&self) -> bool {
        self.context.is_some()
    }

    pub fn provider(&self) -> Option<&ProviderVersion> {
        self.provider.as_ref()
    }

    pub fn versions(&self) -> &[VersionInfo] {
        &self.versions
    }

    pub fn swapchain_versions(&self) -> &[VersionInfo] {
        &self.swapchain_versions
    }

    pub fn frames(&self) -> (u64, u64, u64) {
        (self.rendered, self.generated, self.presented)
    }

    pub fn prepare_counts(&self) -> (u64, u64) {
        (self.prepare_ok, self.prepare_fail)
    }

    /// The last legacy `dx12SetFrameGenParams` push (recorded, no GPU effect).
    pub fn legacy_params(&self) -> Option<(i32, f32)> {
        self.last_legacy_params
    }

    pub fn last_error(&self) -> Option<&str> {
        self.disabled
            .as_deref()
            .or(self.create_error.as_deref())
            .or(self.load_error.as_deref())
    }

    /// `amdFgSetConfig` (`amd_fg.cpp:1346-1356`): turning the feature off destroys both
    /// contexts immediately so the present path is identical to `amd_fg=0`. If the runtime is
    /// live, the caller must be GPU-idle first (the oracle's `deviceWaitIdle` inside
    /// `amdFgShutdown`).
    pub fn set_config(&mut self, enabled: bool) -> bool {
        let on = enabled || self.env.enabled;
        let changed = !self.config_explicit || on != self.effective_enabled();
        self.config.enabled = enabled;
        self.config_explicit = true;
        if changed {
            evidence(format!(
                "[dx12-fg] config: amd_fg={} (env={})",
                u8::from(on),
                u8::from(self.env.enabled)
            ));
        }
        if !on {
            self.shutdown();
        }
        changed
    }

    /// `amdFgSetInterpGatePx` (`amd_fg.cpp:1362-1372`): invalid values are ignored, `> 512`
    /// clamps, and the environment value (when set) keeps overriding.
    pub fn set_interp_gate_px(&mut self, px: f32) -> bool {
        if !px.is_finite() || px < 0.0 {
            return false;
        }
        let px = px.min(512.0);
        let changed = self.config.interp_gate_px != px;
        self.config.interp_gate_px = px;
        if changed {
            evidence(format!(
                "[dx12-fg] config: fg_interp_gate_px={px:.1} ({}; env override {}) — above this \
                 per-frame displacement no generated frames are presented",
                if px > 0.0 { "enabled" } else { "disabled" },
                if self.env.gate.is_some() {
                    "ACTIVE"
                } else {
                    "off"
                }
            ));
        }
        changed
    }

    /// The gate actually applied this frame (environment override, else the config value).
    pub fn interp_gate_px(&self) -> f32 {
        interp_gate_px(self.config.interp_gate_px, self.env.gate)
    }

    /// `dx12SetFrameGenParams`: the legacy CPU frame-interpolation knobs are **not** ported
    /// (`PORTING-MANIFEST-core.md` C14); record and log once instead of pretending to act.
    pub fn set_legacy_frame_gen_params(&mut self, mode: i32, weight: f32) {
        let value = (mode, weight);
        if self.last_legacy_params == Some(value) {
            return;
        }
        self.last_legacy_params = Some(value);
        evidence(format!(
            "[dx12-fg] dx12SetFrameGenParams mode={mode} weight={weight:.2}: legacy CPU frame \
             interpolation is superseded by AMD FG; recorded, no GPU effect"
        ));
    }

    /// `amdFgReset`: the next prepare carries `reset=true`.
    pub fn reset(&mut self) {
        self.needs_reset = true;
    }

    /// Probe provider/effect versions without creating a context.
    ///
    /// Needs a real device: `ffxQuery(GetVersions)` resolves the provider for that device. The
    /// FrameGeneration and FrameGenerationSwapchain effects are queried by their own create-desc
    /// type, exactly like `logAvailableVersions` (`amd_fg.cpp:467-509`).
    pub fn probe(&mut self, device: &ID3D12Device) -> bool {
        match self.ensure_library(device) {
            Ok(()) => true,
            Err(error) => {
                evidence(format!("[dx12-fg] unavailable: {error}"));
                false
            }
        }
    }

    /// Load the signed FG provider on first use; a load failure is latched (no retry loop).
    fn ensure_library(&mut self, device: &ID3D12Device) -> Result<(), FfxError> {
        if self.library.is_some() {
            return Ok(());
        }
        if let Some(reason) = self.disabled.clone() {
            return Err(FfxError::Disabled { reason });
        }
        if let Some(error) = self.load_error.clone() {
            return Err(FfxError::Disabled {
                reason: format!("framegen runtime load failed earlier: {error}"),
            });
        }
        match FfxLibrary::load_framegen() {
            Ok(library) => {
                self.library = Some(library);
                self.log_versions_once(device);
                Ok(())
            }
            Err(error) => {
                self.load_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Create the FrameInterpolation swapchain with FFX as its owner (ForHwnd path).
    ///
    /// This is the oracle's shipped model (`amdFgCreateSwapchainForHwnd:1586-1730`): the desc
    /// chain is ForHwnd → swapchain-version → (fullscreen = null) and FFX **creates** an
    /// `IDXGISwapChain4` over the hidden/game HWND. There is deliberately no wrap attempt: the
    /// wrap provider fails with a runtime error and crashes the host on this driver, and a silent
    /// fallback would hide which path is live.
    ///
    /// The previous pair (swapchain+context) is destroyed first. The caller must be at a point
    /// where no frame is in flight (surface configure, before the first frame of the size).
    pub fn create_swapchain(
        &mut self,
        device: &ID3D12Device,
        factory: &IDXGIFactory4,
        queue: &ID3D12CommandQueue,
        request: SwapChainRequest,
    ) -> Result<(), FfxError> {
        if !self.effective_enabled() {
            return Err(FfxError::Disabled {
                reason: "amd_fg is off (config latch and DX12_AMD_FG are both off)".to_owned(),
            });
        }
        if let Some(reason) = self.disabled.clone() {
            return Err(FfxError::Disabled { reason });
        }
        if request.hwnd == 0 {
            return Err(FfxError::Argument {
                message: "FG swapchain: surface has no HWND".to_owned(),
            });
        }
        if request.width == 0 || request.height == 0 {
            return Err(FfxError::Argument {
                message: format!(
                    "FG swapchain: zero size {}x{}",
                    request.width, request.height
                ),
            });
        }
        self.ensure_library(device)?;
        // A swapchain recreate must not leave the old pair alive behind the new one: the FG context
        // holds a reference to the swapchain it was configured for (the oracle's shutdown order is
        // FG context, swapchain context, swapchain).
        self.destroy_context();
        self.destroy_swapchain();
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;

        let mut desc1 = request.desc1();
        evidence(format!(
            "[dx12-fg] ForHwnd swapchain desc: {}x{} fmt={} buffers={} scaling={} flags=0x{:x} \
             (ForHwnd-first; wrap path not attempted)",
            request.width,
            request.height,
            request.format,
            request.buffer_count,
            request.scaling,
            request.flags
        ));

        let mut descs = Box::new(SwapChainContextDescs {
            for_hwnd: CreateContextDescFrameGenerationSwapChainForHwndDx12 {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12,
                    next: ptr::null_mut(),
                },
                swapchain: ptr::null_mut(),
                hwnd: request.hwnd as *mut c_void,
                desc: &mut desc1 as *mut DXGI_SWAP_CHAIN_DESC1 as *mut c_void,
                fullscreen_desc: ptr::null_mut(),
                dxgi_factory: Interface::as_raw(factory),
                game_queue: Interface::as_raw(queue),
            },
            version: CreateContextDescFrameGenerationSwapChainVersionDx12 {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12,
                    next: ptr::null_mut(),
                },
                version: FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION,
            },
        });
        // Pointers are computed after the Box allocation so the descs never move again.
        descs.for_hwnd.header.next = &mut descs.version.header;

        let mut created: *mut IDXGISwapChain4 = ptr::null_mut();
        descs.for_hwnd.swapchain = std::ptr::addr_of_mut!(created).cast::<*mut c_void>();
        evidence(format!(
            "[dx12-fg] creating FrameInterpolationSwapchain via ForHwnd: hwnd=0x{:x} {}x{} \
             bufferCount={} version=0x{:08x} ...",
            request.hwnd,
            request.width,
            request.height,
            request.buffer_count,
            FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION
        ));
        let started = Instant::now();
        // SAFETY: the descriptor chain is owned by `descs`, which is moved into the state below
        // and stays live until the swapchain context is destroyed.
        let context = unsafe { guarded::create_guarded(library, &mut descs.for_hwnd.header) };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let context = match context {
            Ok(context) => context,
            Err(error) => {
                self.create_error = Some(error.to_string());
                evidence(format!(
                    "[dx12-fg] ForHwnd create FAILED after {millis:.1} ms: {error}"
                ));
                return Err(error);
            }
        };
        if created.is_null() {
            if let Some(library) = self.library.as_ref() {
                let mut handle = context;
                library.destroy_context(&mut handle);
            }
            let error = FfxError::ContextCreate {
                code: api::FFX_API_RETURN_ERROR_RUNTIME_ERROR,
                text: "create returned no swapchain",
            };
            self.create_error = Some(error.to_string());
            evidence(format!(
                "[dx12-fg] ForHwnd create FAILED after {millis:.1} ms: {error}"
            ));
            return Err(error);
        }
        // SAFETY: FFX created the swapchain and transferred exactly one reference to us; it is
        // released only after the swapchain context is destroyed.
        // SAFETY: FFX created the swapchain and transferred exactly one reference to us; it is
        // released only after the swapchain context is destroyed.
        let swapchain = unsafe { IDXGISwapChain4::from_raw(created.cast()) };
        // SAFETY: the swapchain is live; GetDesc1 returns a POD descriptor.
        let (real_format, buffer_count) = match unsafe { swapchain.GetDesc1() } {
            Ok(desc) => (desc.Format.0 as u32, desc.BufferCount),
            Err(_) => (request.format, request.buffer_count),
        };
        let swapchain = FramegenSwapChain {
            raw: swapchain,
            width: request.width,
            height: request.height,
            format: real_format,
        };
        evidence(format!(
            "[dx12-fg] FI swapchain created in {millis:.1} ms: ctx={context:p} \
             buffers={buffer_count} fmt={real_format} effect=FLIP_DISCARD"
        ));
        self.swapchain = Some(SwapChainState {
            context,
            swapchain,
            _descs: descs,
            requested: request,
        });
        self.create_error = None;
        self.needs_reset = true;
        self.frame_id = 0;
        self.last_configured_id = 0;
        self.last_prepare = None;
        Ok(())
    }

    /// The created swapchain, for the caller's acquire/present path.
    pub fn swapchain(&self) -> Option<&FramegenSwapChain> {
        self.swapchain.as_ref().map(|state| &state.swapchain)
    }

    /// A second owned reference to the FI swapchain.
    ///
    /// The caller holds this across `prepare` (which needs `&mut self`) instead of borrowing the
    /// runtime; dropping it is a plain COM release and never affects the context's ownership.
    pub fn swapchain_handle(&self) -> Option<FramegenSwapChain> {
        self.swapchain.as_ref().map(|state| FramegenSwapChain {
            raw: state.swapchain.raw.clone(),
            width: state.swapchain.width,
            height: state.swapchain.height,
            format: state.swapchain.format,
        })
    }

    pub fn swapchain_request(&self) -> Option<SwapChainRequest> {
        self.swapchain.as_ref().map(|state| state.requested)
    }

    /// `ffxQuery(FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12)` on
    /// the **swapchain** context (the interpolation output the frame-generation callback must
    /// dispatch into, `amd_fg.cpp:1293-1307`).
    ///
    /// Queried on the swapchain context, not the FG context: the texture is owned by the
    /// FrameGenerationSwapchain effect. The provider only guarantees it after the first
    /// configure/present, so a probe should call this after a frame.
    pub fn query_interpolation_texture(&self) -> Result<FfxApiResource, FfxError> {
        let state = self.swapchain.as_ref().ok_or(FfxError::NotLoaded)?;
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
        let mut texture = FfxApiResource::default();
        let mut desc = api::QueryDescFrameGenerationSwapChainInterpolationTextureDx12 {
            header: FfxApiHeader {
                r#type:
                    api::FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12,
                next: ptr::null_mut(),
            },
            output_texture: &mut texture,
        };
        library.query_context(state.context, &mut desc.header)?;
        if texture.resource.is_null() {
            return Err(FfxError::Api {
                call: "ffxQuery(InterpolationTexture)",
                code: api::FFX_API_RETURN_ERROR,
                text: "query returned a null texture",
            });
        }
        Ok(texture)
    }

    /// `amdFgEnsureContext` (`amd_fg.cpp:1812-1934`): create the FG context for a display size,
    /// max render size and back-buffer format; reuse it while it covers the request.
    ///
    /// Returns `Ok(true)` when a context was created. A size/format change destroys and recreates
    /// the context: the caller must have waited for the GPU to idle (the oracle's
    /// `deviceWaitIdle` before recreate, `:1824-1829`), which is why this returns instead of
    /// waiting itself.
    pub fn ensure_context(
        &mut self,
        device: &ID3D12Device,
        display: (u32, u32),
        max_render: (u32, u32),
        back_buffer_format: u32,
    ) -> Result<bool, FfxError> {
        if !self.effective_enabled() {
            return Err(FfxError::Disabled {
                reason: "amd_fg is off".to_owned(),
            });
        }
        if display.0 == 0 || display.1 == 0 {
            return Err(FfxError::Argument {
                message: "FG context: zero display size".to_owned(),
            });
        }
        let max_render = (
            if max_render.0 > 0 {
                max_render.0
            } else {
                display.0
            },
            if max_render.1 > 0 {
                max_render.1
            } else {
                display.1
            },
        );
        if self.swapchain.is_none() {
            return Err(FfxError::Argument {
                message: "FG context: create the FrameInterpolation swapchain first (ForHwnd \
                          path; the oracle creates the context after the swapchain)"
                    .to_owned(),
            });
        }
        if let Some(context) = &self.context {
            if context.display == display
                && max_render.0 <= context.max_render.0
                && max_render.1 <= context.max_render.1
                && context.back_buffer_format == back_buffer_format
            {
                return Ok(false);
            }
            evidence(format!(
                "[dx12-fg] context recreate required: display {}x{} -> {}x{} (old maxRender \
                 {}x{} fmt={} -> fmt={}); destroying the old context",
                context.display.0,
                context.display.1,
                display.0,
                display.1,
                context.max_render.0,
                context.max_render.1,
                context.back_buffer_format,
                back_buffer_format
            ));
            self.destroy_context();
        }
        if let Some(reason) = self.disabled.clone() {
            return Err(FfxError::Disabled { reason });
        }
        let flags = build_create_flags(back_buffer_format, self.env.flags);
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;

        let mut descs = Box::new(FgContextDescs {
            create: CreateContextDescFrameGeneration {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION,
                    next: ptr::null_mut(),
                },
                flags,
                display_size: FfxApiDimensions2D {
                    width: display.0,
                    height: display.1,
                },
                max_render_size: FfxApiDimensions2D {
                    width: max_render.0,
                    height: max_render.1,
                },
                back_buffer_format,
            },
            version: CreateContextDescFrameGenerationVersion {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_VERSION,
                    next: ptr::null_mut(),
                },
                version: FFX_FRAMEGENERATION_VERSION,
            },
            backend: CreateBackendDx12Desc {
                header: FfxApiHeader {
                    r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12,
                    next: ptr::null_mut(),
                },
                device: Interface::as_raw(device),
            },
        });
        descs.create.header.next = &mut descs.version.header;
        descs.version.header.next = &mut descs.backend.header;

        evidence(format!(
            "[dx12-fg] context create begin: display={}x{} maxRender={}x{} fmt={back_buffer_format} \
             flags=0x{flags:x} ({}) version=0x{:08x} (first create may compile driver shaders; \
             this must stay off the first rendered frame)",
            display.0,
            display.1,
            max_render.0,
            max_render.1,
            create_flags_text(flags),
            FFX_FRAMEGENERATION_VERSION
        ));
        let started = Instant::now();
        // SAFETY: `descs` is moved into the state below and outlives the context.
        let created = unsafe { guarded::create_guarded(library, &mut descs.create.header) };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let context = match created {
            Ok(context) => context,
            Err(error) => {
                self.create_error = Some(error.to_string());
                // `ERROR_PARAMETER` is never retried without a config/size change.
                if matches!(
                    error,
                    FfxError::ContextCreate {
                        code: api::FFX_API_RETURN_ERROR_PARAMETER,
                        ..
                    }
                ) {
                    self.disabled = Some(format!(
                        "FFX_FRAMEGENERATION create returned ERROR_PARAMETER ({error}); fix the \
                         config/size before retrying"
                    ));
                }
                evidence(format!(
                    "[dx12-fg] context create FAILED after {millis:.1} ms: {error}"
                ));
                return Err(error);
            }
        };
        let provider = library.provider_version(context).ok();
        if let Some(provider) = &provider {
            evidence(format!(
                "[dx12-fg] provider='{}' id={}",
                provider.name,
                provider_id_text(provider.id)
            ));
        }
        evidence(format!(
            "[dx12-fg] context created in {millis:.1} ms: ctx={context:p} display={}x{} \
             maxRender={}x{} flags=0x{flags:x}",
            display.0, display.1, max_render.0, max_render.1
        ));
        self.provider = provider;
        self.context = Some(ContextState {
            context,
            display,
            max_render,
            back_buffer_format,
            flags,
            _descs: descs,
        });
        self.create_error = None;
        self.needs_reset = true;
        Ok(true)
    }

    /// `amdFgPrepare` (`amd_fg.cpp:2048-2417`): configure the swapchain/FG callbacks for this
    /// frame and feed depth + motion vectors through `PrepareV2`.
    ///
    /// The caller owns the resource transitions around the dispatch (the oracle records
    /// `COMMON → NON_PIXEL` before and back after, `:2242-2349`) and must rebind its own draw
    /// state afterwards: `ffxDispatch` leaves the provider's root signature/descriptor heap/PSO
    /// bound on success and failure. In the JNI path that is `redstone_gpu::cmd::ForeignDispatch`.
    pub fn prepare(&mut self, inputs: &PrepareInputs<'_>) -> Result<PrepareStats, FfxError> {
        if !self.is_active() {
            return Err(FfxError::Disabled {
                reason: self
                    .last_error()
                    .unwrap_or("AMD FG is not active (no swapchain/context)")
                    .to_owned(),
            });
        }
        let frame_id = self.frame_id.saturating_add(1);
        self.frame_id = frame_id;
        if self.last_configured_id != 0 && frame_id != self.last_configured_id + 1 {
            evidence(format!(
                "[dx12-fg] WARNING frameID gap: last={} now={frame_id} — FG will reset",
                self.last_configured_id
            ));
        }
        let frame_time_ms = inputs.frame_time_ms.map_or_else(
            || {
                let now = Instant::now();
                let delta = self.last_prepare.map_or(16.667, |last| {
                    now.duration_since(last).as_secs_f64() * 1000.0
                });
                self.last_prepare = Some(now);
                delta.clamp(0.5, 250.0) as f32
            },
            |delta| delta.clamp(0.5, 250.0),
        );
        let reset = inputs.reset || self.needs_reset;
        let camera = inputs.camera.sanitized();
        let basis = inputs.camera_basis.sanitized();
        let have_capture = inputs.has_capture();

        let (swapchain_ptr, fg_context, allow_async, display) = {
            let swapchain = self.swapchain.as_ref().ok_or(FfxError::NotLoaded)?;
            let context = self.context.as_ref().ok_or(FfxError::NotLoaded)?;
            (
                Interface::as_raw(swapchain.swapchain.raw()),
                context.context,
                context.flags & FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT != 0,
                context.display,
            )
        };

        // ---- configure (callbacks / interp rect / frameID) -------------------------------
        // `frameGenerationEnabled` stays false until the interpolation dispatch callback is
        // wired (W5.3 live-surface step). This keeps the per-frame path proven without asking
        // the provider to generate frames nobody dispatches.
        let configure = ConfigureDescFrameGeneration {
            header: FfxApiHeader {
                r#type: FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION,
                next: ptr::null_mut(),
            },
            swapchain: swapchain_ptr,
            present_callback: None,
            present_callback_user_context: ptr::null_mut(),
            frame_generation_callback: None,
            frame_generation_callback_user_context: ptr::null_mut(),
            frame_generation_enabled: 0,
            allow_async_workloads: u8::from(allow_async),
            hud_less_color: FfxApiResource::default(),
            flags: 0,
            only_present_generated: 0,
            generation_rect: FfxApiRect2D {
                left: 0,
                top: 0,
                width: display.0 as i32,
                height: display.1 as i32,
            },
            frame_id,
        };
        let started = Instant::now();
        let configure_result = {
            let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
            library.configure(fg_context, &configure.header)
        };
        if let Err(error) = configure_result {
            self.prepare_fail = self.prepare_fail.saturating_add(1);
            self.needs_reset = true;
            let line =
                format!("[dx12-fg] prepare skipped: configure -> {error} (frameID={frame_id})");
            if self.last_status_log.as_deref() != Some(&line) {
                evidence(&line);
                self.last_status_log = Some(line);
            }
            return Err(error);
        }
        self.last_configured_id = frame_id;
        self.rendered = self.rendered.saturating_add(1);
        if !have_capture {
            return Ok(PrepareStats {
                frame_id,
                reset,
                dispatched: false,
                millis: started.elapsed().as_secs_f64() * 1000.0,
                rendered: self.rendered,
                presented: self.presented,
            });
        }

        let depth = inputs.depth.ok_or(FfxError::Argument {
            message: "prepare: depth missing".to_owned(),
        })?;
        let motion_vectors = inputs.motion_vectors.ok_or(FfxError::Argument {
            message: "prepare: motion vectors missing".to_owned(),
        })?;
        let jitter_sign = self.env.jitter_sign;
        let mv_scale = self.env.mv_scale;
        // SAFETY: both resources are live caller-owned textures; the helper only calls GetDesc.
        let depth_resource = unsafe {
            api::resource_from_dx12(
                Interface::as_raw(depth),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        };
        // SAFETY: as above.
        let motion_resource = unsafe {
            api::resource_from_dx12(
                Interface::as_raw(motion_vectors),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        };
        let prepare = DispatchDescFrameGenerationPrepareV2 {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION_PREPARE_V2,
                next: ptr::null_mut(),
            },
            frame_id,
            flags: self.env.debug_flags,
            command_list: Interface::as_raw(inputs.command_list),
            render_size: FfxApiDimensions2D {
                width: inputs.render_size.0,
                height: inputs.render_size.1,
            },
            jitter_offset: FfxApiFloatCoords2D {
                x: jitter_sign * inputs.jitter.0,
                y: jitter_sign * inputs.jitter.1,
            },
            motion_vector_scale: FfxApiFloatCoords2D {
                x: mv_scale,
                y: mv_scale,
            },
            frame_time_delta: frame_time_ms,
            reset: u8::from(reset),
            camera_near: camera.near,
            camera_far: camera.far,
            camera_fov_angle_vertical: camera.fov_y,
            view_space_to_meters_factor: 1.0,
            depth: depth_resource,
            motion_vectors: motion_resource,
            camera_position: basis.position,
            camera_up: basis.up,
            camera_right: basis.right,
            camera_forward: basis.forward,
        };
        let outcome = {
            let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
            // SAFETY: `library` owns the resolved `ffxDispatch`, `fg_context` is the live context
            // this library created, and `prepare` is a fully initialised `repr(C)` descriptor that
            // outlives the call. The shim catches native faults.
            unsafe { guarded::dispatch_guarded(library, fg_context, &prepare.header) }
        };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => {
                self.prepare_ok = self.prepare_ok.saturating_add(1);
                self.needs_reset = false;
                if self.prepare_ok == 1 || self.prepare_ok % 600 == 0 {
                    evidence(format!(
                        "[dx12-fg] prepare #{} frameID={frame_id} render={}x{} depth=REAL mv=REAL \
                         jitter=({:.2},{:.2}) mvScale={mv_scale:.3} reset={} dt={:.1}ms -> OK \
                         ({millis:.2} ms)",
                        self.prepare_ok,
                        inputs.render_size.0,
                        inputs.render_size.1,
                        prepare.jitter_offset.x,
                        prepare.jitter_offset.y,
                        u8::from(reset),
                        prepare.frame_time_delta
                    ));
                }
                Ok(PrepareStats {
                    frame_id,
                    reset,
                    dispatched: true,
                    millis,
                    rendered: self.rendered,
                    presented: self.presented,
                })
            }
            Err(error) => {
                self.prepare_fail = self.prepare_fail.saturating_add(1);
                self.needs_reset = true;
                let line = format!(
                    "[dx12-fg] prepare FAILED: dispatch(PrepareV2) -> {error} (frameID={frame_id} \
                     render={}x{})",
                    inputs.render_size.0, inputs.render_size.1
                );
                if self.last_status_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.last_status_log = Some(line);
                }
                Err(error)
            }
        }
    }

    /// Count one presented frame (rendered or generated) after a successful `Present`.
    ///
    /// Kept explicit so the caller reports what actually reached the display controller instead
    /// of counting submits.
    pub fn note_presented(&mut self) -> u64 {
        self.presented = self.presented.saturating_add(1);
        self.presented
    }

    /// One-line status for `dx12GetAmdFgStatus`. Never claims a context that does not exist.
    pub fn status_text(&self) -> String {
        if let Some(context) = &self.context {
            let provider = self
                .provider
                .as_ref()
                .map_or_else(|| "(unknown)".to_owned(), |value| value.name.clone());
            let id = self
                .provider
                .as_ref()
                .map_or_else(|| "0x0".to_owned(), |value| provider_id_text(value.id));
            return format!(
                "AMD FG: ready provider='{provider}' (id={id}) display={}x{} maxRender={}x{} \
                 fmt={} flags=0x{:x} frameID={} rendered={} generated={} presented={} \
                 prepareOk={} prepareFail={} enabled={} active={} interpolation=off (live-surface \
                 handoff pending)",
                context.display.0,
                context.display.1,
                context.max_render.0,
                context.max_render.1,
                context.back_buffer_format,
                context.flags,
                self.frame_id,
                self.rendered,
                self.generated,
                self.presented,
                self.prepare_ok,
                self.prepare_fail,
                u8::from(self.effective_enabled()),
                u8::from(self.is_active()),
            );
        }
        if let Some(state) = &self.swapchain {
            return format!(
                "AMD FG: FI swapchain attached ({}x{} fmt={} buffers={}); FG context not created \
                 (call ensure_context before the first frame)",
                state.swapchain.width(),
                state.swapchain.height(),
                state.swapchain.format(),
                state.swapchain.buffer_count()
            );
        }
        if let Some(reason) = self.last_error() {
            return format!("AMD FG: unavailable: {reason}");
        }
        if self.library.is_some() {
            return "AMD FG: provider loaded; no swapchain (surface integration pending)"
                .to_owned();
        }
        "AMD FG: not initialised (no FidelityFX provider probe yet)".to_owned()
    }

    /// `amdFgStatsLine` (`amd_fg.cpp:2423-2443`), minus the HUD counters that only the live
    /// surface path can produce.
    pub fn stats_line(&self) -> String {
        if !self.effective_enabled() {
            return String::new();
        }
        format!(
            "stats: rendered={} generated={} presented={} frameID={} prepareOk={} prepareFail={} \
             hudRoute={} gatePx={:.1} interpolation=off",
            self.rendered,
            self.generated,
            self.presented,
            self.frame_id,
            self.prepare_ok,
            self.prepare_fail,
            hud::route_name(hud::route_from_env(
                std::env::var("DX12_FG_HUD").ok().as_deref()
            )),
            self.interp_gate_px()
        )
    }

    /// Destroy the contexts; the runtime DLL stays loaded (never `FreeLibrary`).
    ///
    /// The oracle's order is FG context, then swapchain context, then the owned swapchain
    /// (`amd_fg.cpp:1749-1772`). A live caller must be at a GPU-idle point (the oracle's
    /// `deviceWaitIdle` in `amdFgShutdown:1941-1943`); this crate owns no device and cannot wait.
    pub fn shutdown(&mut self) {
        self.destroy_context();
        self.destroy_swapchain();
        self.provider = None;
        self.frame_id = 0;
        self.last_configured_id = 0;
        self.last_prepare = None;
        self.needs_reset = true;
    }

    fn destroy_context(&mut self) {
        let Some(state) = self.context.take() else {
            return;
        };
        if let Some(library) = &self.library {
            let mut handle = state.context;
            library.destroy_context(&mut handle);
        }
        evidence("[dx12-fg] DestroyContext(FG) done");
    }

    fn destroy_swapchain(&mut self) {
        let Some(state) = self.swapchain.take() else {
            return;
        };
        if let Some(library) = &self.library {
            let mut handle = state.context;
            library.destroy_context(&mut handle);
        }
        // The owned IDXGISwapChain4 reference is dropped *after* the context that created it.
        drop(state.swapchain);
        evidence("[dx12-fg] DestroyContext(swapchain) done; FI swapchain released");
    }

    fn log_versions_once(&mut self, device: &ID3D12Device) {
        if self.versions_logged {
            return;
        }
        self.versions_logged = true;
        let Some(library) = &self.library else {
            return;
        };
        match library.query_versions_for(FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION, device) {
            Ok(versions) => {
                if versions.is_empty() {
                    evidence(
                        "[dx12-fg] no framegeneration provider versions reported for this device",
                    );
                } else {
                    evidence(format!(
                        "[dx12-fg] available framegeneration versions ({}): {}",
                        versions.len(),
                        versions_text(&versions)
                    ));
                }
                self.versions = versions;
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-fg] ffxQuery(GetVersions framegeneration) failed: {error}; continuing \
                     without the list"
                ));
            }
        }
        match library.query_versions_for(
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12,
            device,
        ) {
            Ok(versions) => {
                if versions.is_empty() {
                    evidence(
                        "[dx12-fg] no framegen-swapchain provider versions reported for this device",
                    );
                } else {
                    evidence(format!(
                        "[dx12-fg] available framegen-swapchain versions ({}): {}",
                        versions.len(),
                        versions_text(&versions)
                    ));
                }
                self.swapchain_versions = versions;
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-fg] ffxQuery(GetVersions framegen-swapchain) failed: {error}; \
                     continuing without the list"
                ));
            }
        }
    }
}

/// `jitterSign` (`amd_fg.cpp:2289`): default −1 (AMD sample convention), `1` flips it.
pub fn jitter_sign_from_env(value: Option<&str>) -> f32 {
    if value.is_some_and(|value| value.starts_with('1')) {
        1.0
    } else {
        -1.0
    }
}

// ---------------------------------------------------------------------------------------------
// HUD / present-callback decision scaffolding
// ---------------------------------------------------------------------------------------------

/// The HUD composition decision, ported from `amd_fg.cpp:761-810` and `:1386-1397`.
///
/// The live draw is not wired in this milestone (see the module docs); this module owns the
/// *decision* so the surface step cannot get the arming order wrong:
///
/// * `callback` (default) composites **after** interpolation: the callback copies
///   `currentBackBuffer → outputSwapChainBuffer` and then draws the premultiplied HUD;
/// * `ui` registers the HUD on the *swapchain* context (`ffxConfigureDescFrameGenerationSwapChain
///   RegisterUiResourceDX12`), never on the FG context;
/// * `off`/`blit` keeps the pre-interpolation composite (fallback target for both routes).
///
/// A route only counts as composite-capable after a first successful compose; any failure makes
/// [`hud::composites_hud`] false forever so the blit keeps drawing the HUD. A frame without a HUD
/// is worse than a HUD inside the interpolation.
pub mod hud {
    /// The three HUD routes (`amd_fg.cpp:761-799`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HudRoute {
        /// Old behaviour: the blit composites before interpolation (A/B control + fallback).
        Blit,
        /// After interpolation, inside FFX's present callback (default).
        Callback,
        /// Registered as the swapchain's `uiResource`; FFX composites it.
        Ui,
    }

    impl HudRoute {
        pub const fn name(self) -> &'static str {
            match self {
                Self::Blit => "blit",
                Self::Callback => "callback",
                Self::Ui => "ui",
            }
        }
    }

    /// `DX12_FG_HUD` (`callback` default, `ui`, `off`/`0`/`blit`).
    pub fn route_from_env(value: Option<&str>) -> HudRoute {
        match value {
            Some("ui") => HudRoute::Ui,
            Some("off") | Some("0") | Some("blit") => HudRoute::Blit,
            _ => HudRoute::Callback,
        }
    }

    /// HDR10 forces the callback route: FFX's UI-composition pass has no SDR→PQ conversion, so a
    /// `ui` route writes SDR values into a PQ back buffer (visibly dark, `amd_fg.cpp:773-798`).
    pub fn effective_route(requested: HudRoute, hdr_active: bool) -> HudRoute {
        if requested == HudRoute::Ui && hdr_active {
            HudRoute::Callback
        } else {
            requested
        }
    }

    /// One-line route name for logs.
    pub fn route_name(route: HudRoute) -> &'static str {
        route.name()
    }

    /// Whether the present callback must be registered this frame.
    ///
    /// The swapchain only delegates the frame copy when a present callback exists, so this stays
    /// true for the whole callback route even before the HUD arms (with no HUD texture the
    /// callback still performs the copy). A failed callback route unregisters it.
    pub fn want_present_callback(route: HudRoute, hdr_active: bool, callback_failed: bool) -> bool {
        effective_route(route, hdr_active) == HudRoute::Callback && !callback_failed
    }

    /// `amdFgCompositesHud` (`amd_fg.cpp:1386-1397`).
    ///
    /// `armed` is set only after a successful compose (copy **and** HUD draw); `failed` is the
    /// permanent fallback. The blit stops drawing the HUD only while this returns true.
    pub fn composites_hud(
        route: HudRoute,
        hdr_active: bool,
        callback: HudArming,
        ui: HudArming,
    ) -> bool {
        match effective_route(route, hdr_active) {
            HudRoute::Callback => callback.armed && !callback.failed,
            HudRoute::Ui => ui.armed && !ui.failed,
            HudRoute::Blit => false,
        }
    }

    /// The arm/fail latch shared by both HUD routes.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct HudArming {
        /// At least one compose succeeded (`gCbArmed` / `gUiArmed`).
        pub armed: bool,
        /// A failure made the route fall back for the rest of the session.
        pub failed: bool,
    }

    impl HudArming {
        /// Record a successful compose: arms the route exactly once.
        pub fn record_success(&mut self) -> bool {
            let newly_armed = !self.armed;
            self.armed = true;
            newly_armed && !self.failed
        }

        /// Record a failure: permanent fallback, never re-arms.
        pub fn record_failure(&mut self) -> bool {
            let was_usable = self.usable();
            self.failed = true;
            self.armed = false;
            was_usable
        }

        pub fn usable(self) -> bool {
            self.armed && !self.failed
        }
    }

    /// The present-callback shadow ring size (`kHudShadowCount`, `amd_fg.cpp:874`).
    pub const SHADOW_SLOTS: u32 = 4;

    /// The HUD shadow-ring rotation (`amdFgHudShadowCopy:2005-2042`).
    ///
    /// The game queue copies the HUD into the next slot; the present callback samples the last
    /// completed copy. Four slots match the frames in flight so the callback can never read a
    /// slot the render thread is rewriting.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct ShadowRing {
        next: u32,
        last: Option<u32>,
        copies: u64,
    }

    impl ShadowRing {
        pub fn copies(&self) -> u64 {
            self.copies
        }

        /// The slot the present callback samples, or `None` before the first copy.
        pub fn last_slot(&self) -> Option<u32> {
            self.last
        }

        /// Record one completed shadow copy and return the slot that was written.
        pub fn record_copy(&mut self) -> u32 {
            let slot = self.next % SHADOW_SLOTS;
            self.next = (slot + 1) % SHADOW_SLOTS;
            self.last = Some(slot);
            self.copies = self.copies.saturating_add(1);
            slot
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM, FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
    };

    #[test]
    fn the_environment_latch_is_or_ed_with_the_config() {
        assert!(!enabled_by_env(None));
        assert!(!enabled_by_env(Some("0")));
        assert!(enabled_by_env(Some("1")));
        assert!(enabled_by_env(Some("true")));
        assert!(enabled_by_env(Some("Yes")));

        let mut runtime = FramegenRuntime::new();
        assert!(!runtime.effective_enabled(), "default is amd_fg=0");
        assert!(!runtime.is_active(), "no swapchain/context: never active");
        runtime.set_config(true);
        assert!(runtime.effective_enabled());
        assert!(!runtime.is_active(), "config alone is not active");
        assert!(runtime.set_config(false), "turning off is a change");
        assert!(!runtime.effective_enabled());
    }

    #[test]
    fn the_create_flags_match_the_oracle_defaults() {
        let flags = build_create_flags(
            FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
            CreateFlagInputs::default(),
        );
        assert_eq!(
            flags,
            FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED
                | FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT,
            "SDR: depth-inverted + async (on by default)"
        );
        assert_eq!(
            flags & FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE,
            0,
            "SDR must not set the HDR bit"
        );
        assert_eq!(
            build_create_flags(
                FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
                CreateFlagInputs::default()
            ) & FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE,
            FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE,
            "10-bit target forces the HDR bit"
        );
        assert_eq!(
            build_create_flags(
                FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
                CreateFlagInputs {
                    async_off: true,
                    ..CreateFlagInputs::default()
                }
            ),
            FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED,
            "DX12_FG_ASYNC=0 removes async"
        );
        // The HDR bit survives a forced flag word, exactly like the oracle.
        let forced = build_create_flags(
            FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
            CreateFlagInputs {
                forced_flags: Some(0x1),
                ..CreateFlagInputs::default()
            },
        );
        assert_eq!(forced, 0x1 | FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE);
        assert!(create_flags_text(flags).contains("depth-inverted|async"));
    }

    #[test]
    fn the_interp_gate_prefers_the_environment_and_clamps() {
        assert_eq!(interp_gate_px(0.0, None), 0.0);
        assert_eq!(interp_gate_px(-3.0, None), 0.0);
        assert_eq!(interp_gate_px(f32::NAN, None), 0.0);
        assert_eq!(interp_gate_px(12.0, None), 12.0);
        assert_eq!(interp_gate_px(12.0, Some(4.0)), 4.0, "env overrides config");
        assert_eq!(
            interp_gate_px(12.0, Some(-1.0)),
            12.0,
            "negative env ignored"
        );
        assert_eq!(interp_gate_px(900.0, None), 512.0, "clamped");
        assert_eq!(interp_gate_px(900.0, Some(900.0)), 512.0);

        let mut runtime = FramegenRuntime::new();
        assert!(runtime.set_interp_gate_px(7.5));
        assert_eq!(runtime.config().interp_gate_px, 7.5);
        assert!(!runtime.set_interp_gate_px(7.5), "same value: no change");
        assert!(!runtime.set_interp_gate_px(f32::NAN), "invalid ignored");
        assert_eq!(runtime.config().interp_gate_px, 7.5);
    }

    #[test]
    fn the_swapchain_request_builds_a_flip_discard_desc() {
        let desc = SwapChainRequest {
            hwnd: 0x1234,
            width: 1280,
            height: 720,
            format: DEFAULT_BACK_BUFFER_FORMAT,
            buffer_count: 4,
            ..SwapChainRequest::default()
        }
        .desc1();
        assert_eq!(desc.Width, 1280);
        assert_eq!(desc.Height, 720);
        assert_eq!(desc.BufferCount, 4);
        assert_eq!(desc.SwapEffect, DXGI_SWAP_EFFECT_FLIP_DISCARD);
        assert_eq!(desc.Format.0 as u32, 28, "DXGI_FORMAT_R8G8B8A8_UNORM");
        assert_eq!(desc.SampleDesc.Count, 1);
        assert_eq!(desc.Scaling, DXGI_SCALING_STRETCH);
    }

    #[test]
    fn the_status_line_never_claims_a_readiness_it_does_not_have() {
        let runtime = FramegenRuntime::new();
        let status = runtime.status_text();
        assert!(status.contains("not initialised"), "{status}");
        assert!(!status.contains("ready"), "{status}");

        let off = FramegenRuntime::new();
        assert_eq!(off.stats_line(), "", "off means no stats line");
        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        let status = runtime.status_text();
        assert!(
            status.contains("not initialised") || status.contains("unavailable"),
            "{status}"
        );
        assert!(!status.contains("ready"), "{status}");
        assert!(off.stats_line().is_empty());
    }

    #[test]
    fn disable_destroys_the_latch_and_legacy_params_are_recorded_once() {
        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        runtime.set_legacy_frame_gen_params(1, 0.5);
        runtime.set_legacy_frame_gen_params(1, 0.5);
        assert_eq!(runtime.last_legacy_params, Some((1, 0.5)));
        runtime.set_legacy_frame_gen_params(0, 0.0);
        assert_eq!(runtime.last_legacy_params, Some((0, 0.0)));
    }

    #[test]
    fn jitter_sign_defaults_to_minus_one() {
        assert_eq!(jitter_sign_from_env(None), -1.0);
        assert_eq!(jitter_sign_from_env(Some("0")), -1.0);
        assert_eq!(jitter_sign_from_env(Some("1")), 1.0);
    }

    #[test]
    fn the_camera_basis_sanitizes_nan() {
        let basis = CameraBasis {
            position: [f32::NAN, 0.0, 0.0],
            ..CameraBasis::default()
        }
        .sanitized();
        assert_eq!(basis.position, [0.0, 0.0, 0.0]);
        assert_eq!(basis.forward, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn hud_route_defaults_to_callback_and_hdr_forces_it_off_ui() {
        use hud::{HudRoute, effective_route, route_from_env};
        assert_eq!(route_from_env(None), HudRoute::Callback);
        assert_eq!(route_from_env(Some("callback")), HudRoute::Callback);
        assert_eq!(route_from_env(Some("ui")), HudRoute::Ui);
        assert_eq!(route_from_env(Some("off")), HudRoute::Blit);
        assert_eq!(route_from_env(Some("blit")), HudRoute::Blit);
        assert_eq!(route_from_env(Some("0")), HudRoute::Blit);
        assert_eq!(effective_route(HudRoute::Ui, true), HudRoute::Callback);
        assert_eq!(effective_route(HudRoute::Ui, false), HudRoute::Ui);
    }

    #[test]
    fn hud_never_composites_before_the_first_success_or_after_a_failure() {
        use hud::{HudArming, HudRoute, composites_hud, want_present_callback};
        let mut callback = HudArming::default();
        assert!(!composites_hud(
            HudRoute::Callback,
            false,
            callback,
            HudArming::default()
        ));
        assert!(want_present_callback(HudRoute::Callback, false, false));
        // A callback failure unregisters the callback; the blit keeps the HUD.
        let mut failed = callback;
        assert!(
            !failed.record_failure(),
            "was never armed, so nothing was lost"
        );
        assert!(!want_present_callback(HudRoute::Callback, false, true));
        assert!(!composites_hud(
            HudRoute::Callback,
            false,
            failed,
            HudArming::default()
        ));
        // Success arms; a later failure permanently falls back.
        assert!(callback.record_success());
        assert!(composites_hud(
            HudRoute::Callback,
            false,
            callback,
            HudArming::default()
        ));
        assert!(
            callback.record_failure(),
            "losing an armed route is a downgrade"
        );
        assert!(!composites_hud(
            HudRoute::Callback,
            false,
            callback,
            HudArming::default()
        ));
        // The ui route arms independently and HDR ignores it.
        let ui = HudArming {
            armed: true,
            failed: false,
        };
        assert!(composites_hud(
            HudRoute::Ui,
            false,
            HudArming::default(),
            ui
        ));
        assert!(!composites_hud(
            HudRoute::Ui,
            true,
            HudArming::default(),
            ui
        ));
        assert!(!composites_hud(HudRoute::Blit, false, callback, ui));
    }

    #[test]
    fn the_hud_shadow_ring_rotates_through_all_slots() {
        use hud::{SHADOW_SLOTS, ShadowRing};
        let mut ring = ShadowRing::default();
        assert_eq!(ring.last_slot(), None);
        assert_eq!(ring.copies(), 0);
        for expected in 0..(SHADOW_SLOTS * 2 + 1) {
            assert_eq!(ring.record_copy(), expected % SHADOW_SLOTS);
            assert_eq!(ring.last_slot(), Some(expected % SHADOW_SLOTS));
        }
        assert_eq!(ring.copies(), u64::from(SHADOW_SLOTS * 2 + 1));
        assert_eq!(SHADOW_SLOTS, 4, "matches the oracle's kHudShadowCount");
    }
}
