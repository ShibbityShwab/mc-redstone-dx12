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
//! * the frame-generation callback — `frameGenCallback:1248-1333`: one interpolated frame per
//!   rendered frame, dispatched on FFX's present thread into the swapchain's interpolation
//!   texture, with the per-frame reset decision shared through an atomic ring (the callback can
//!   never lock the process bridge without deadlocking the presenting thread);
//! * [`hud`] — the present-callback/HUD **decision** scaffolding (route selection, arm-after-first-
//!   success, shadow-ring rotation). The live UI draw is not wired in this milestone; see
//!   `renderer/docs/FFX.md` §9.2 for the exact remaining callback step.
//!
//! **Honesty rules.** `is_active()` means "a FrameInterpolation swapchain *and* an FG context
//! exist and the config enables the feature". A loaded DLL, a queried provider version or a
//! pushed config never claims activity on its own. `rendered` counts configured frames,
//! `generated` counts successful interpolation dispatches from the callback, and
//! `presented = rendered + generated` (the oracle's `gRendered + gGenerated`); app-level
//! `Present` calls are counted separately and are never reported as presented frames.
//!
//! **HUD hazard (hard rule).** Never call `GetBuffer` or any other swapchain method from inside
//! the FFX present callback. The frozen host proved it hangs the present thread on generated
//! frames (`amd_fg.cpp:1097-1105`); the shadow ring exists so the callback samples an already
//! copied HUD texture instead of touching the swapchain.

#![allow(unsafe_code)] // raw COM pointers cross the FFX ABI; every use has a safety note.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use redstone_diag::evidence;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT, DXGI_SWAP_CHAIN_DESC1,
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
use crate::motion::{CameraOrientation, rotation_delta_deg, translation_delta};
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

/// Whether this frame may enable frame generation. Real non-synthetic capture inputs, ready
/// callbacks and a valid motion metric below the (render-height scaled) gate are required.
/// `None` estimate keeps legacy probes/tests on the pre-gate path.
#[must_use]
pub fn interpolation_allowed(
    have_capture: bool,
    callbacks_ready: bool,
    gate_px: f32,
    estimate: Option<crate::motion::MotionEstimate>,
    synthetic_capture: bool,
) -> bool {
    if !have_capture || !callbacks_ready || synthetic_capture {
        return false;
    }
    let Some(estimate) = estimate else {
        return true;
    };
    if !estimate.valid {
        return false;
    }
    if gate_px <= 0.0 {
        return true;
    }
    let render_h = estimate.render_h.max(1) as f32;
    let threshold = gate_px * (render_h / 720.0);
    estimate.p99_px < threshold
}

/// Default per-frame camera rotation above which the interactive-stability guard suspends
/// interpolation. 0.05 degrees is well below one pixel of camera pan at 1080p / 80 degree FOV, so
/// even a gentle look-around is treated as interaction rather than a still frame.
pub const DEFAULT_INTERACTIVE_GUARD_ANGLE_DEG: f32 = 0.05;
/// Default per-frame camera translation above which the guard suspends interpolation. 0.01 blocks
/// is below a single render pixel of parallax for a surface 8 blocks away; walking always crosses it.
pub const DEFAULT_INTERACTIVE_GUARD_TRANSLATE_BLOCKS: f32 = 0.01;
/// Number of consecutive still rendered frames required before interpolation resumes. Two keeps
/// both endpoints of the next interpolated pair stationary: the first still frame's previous frame
/// was still moving, so enabling generation there would interpolate across the motion boundary.
pub const DEFAULT_INTERACTIVE_GUARD_SETTLE_FRAMES: u32 = 2;
/// Upper bound for `DX12_FG_INTERACTIVE_GUARD_SETTLE_FRAMES`.
pub const MAX_INTERACTIVE_GUARD_SETTLE_FRAMES: u32 = 30;

/// Whether the interactive-stability guard is enabled from `DX12_FG_INTERACTIVE_GUARD`.
///
/// The guard is **on by default**; an explicit `0`/`f`/`n`/`off` opts out for A/B diagnosis.
pub fn interactive_guard_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|raw| {
        let value = raw.trim();
        value.eq_ignore_ascii_case("off")
            || value
                .chars()
                .next()
                .is_some_and(|first| matches!(first, '0' | 'f' | 'F' | 'n' | 'N'))
    })
}

/// Interactive-stability guard thresholds (read once from the environment).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InteractiveGuardConfig {
    /// Default `true`; `DX12_FG_INTERACTIVE_GUARD=0` opts out.
    pub enabled: bool,
    /// Rotation above this many degrees per rendered frame suspends interpolation.
    pub max_rotation_deg: f32,
    /// Camera translation above this many blocks per rendered frame suspends interpolation.
    pub max_translation_blocks: f32,
    /// Consecutive still rendered frames required before interpolation is enabled again.
    pub settle_frames: u32,
}

impl Default for InteractiveGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_rotation_deg: DEFAULT_INTERACTIVE_GUARD_ANGLE_DEG,
            max_translation_blocks: DEFAULT_INTERACTIVE_GUARD_TRANSLATE_BLOCKS,
            settle_frames: DEFAULT_INTERACTIVE_GUARD_SETTLE_FRAMES,
        }
    }
}

impl InteractiveGuardConfig {
    /// Replace invalid thresholds with defaults and clamp the remaining inputs to bounded ranges.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let default = Self::default();
        let max_rotation_deg = if self.max_rotation_deg.is_finite() && self.max_rotation_deg > 0.0 {
            self.max_rotation_deg.clamp(0.001, 45.0)
        } else {
            default.max_rotation_deg
        };
        let max_translation_blocks =
            if self.max_translation_blocks.is_finite() && self.max_translation_blocks > 0.0 {
                self.max_translation_blocks.clamp(0.0001, 16.0)
            } else {
                default.max_translation_blocks
            };
        Self {
            enabled: self.enabled,
            max_rotation_deg,
            max_translation_blocks,
            settle_frames: self
                .settle_frames
                .clamp(1, MAX_INTERACTIVE_GUARD_SETTLE_FRAMES),
        }
    }
}

/// One frame's interactive-stability measurement and decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InteractiveGuardDecision {
    /// True when this frame had a previous valid pose to compare against.
    pub measured: bool,
    /// Camera rotation or translation exceeded a guard threshold this frame.
    pub moving: bool,
    /// Rotation since the previous rendered frame, in degrees.
    pub rotation_deg: f32,
    /// Camera translation since the previous rendered frame, in blocks.
    pub translation_blocks: f32,
    /// Consecutive still frames observed (saturates at `settle_frames`).
    pub still_frames: u32,
    /// Whether frame generation may interpolate this frame.
    pub interpolation_allowed: bool,
}

impl Default for InteractiveGuardDecision {
    fn default() -> Self {
        Self {
            measured: false,
            moving: false,
            rotation_deg: 0.0,
            translation_blocks: 0.0,
            still_frames: 0,
            interpolation_allowed: true,
        }
    }
}

/// Cross-frame state for the interactive-stability guard.
///
/// The guard is deliberately outside the motion-vector/projection path: it compares the camera
/// orientation and position the renderer already sends to FFX between consecutive rendered frames.
/// It does not alter MVs, the reset decision, or the provider configuration beyond choosing
/// `frameGenerationEnabled = false` while the camera is moving. Once motion is detected,
/// interpolation stays off until [`InteractiveGuardConfig::settle_frames`] consecutive still frames
/// have been observed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct InteractiveGuardState {
    previous_orientation: Option<CameraOrientation>,
    previous_position: Option<[f32; 3]>,
    still_frames: u32,
}

impl InteractiveGuardState {
    /// Forget the previous pose (context teardown, config change, caller reset).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Observe one rendered frame and decide whether interpolation is stable for it.
    ///
    /// `reset` is the same reset pulse sent to FFX this frame. On a reset frame the provider
    /// discards its history, so there is no previous rendered pair to interpolate and the guard
    /// does not block the frame; it clears its own history and lets the settle window start on the
    /// following frame. A missing or degenerate camera pose fails closed (no interpolation) unless
    /// the guard is disabled.
    #[must_use]
    pub fn observe(
        &mut self,
        config: InteractiveGuardConfig,
        orientation: Option<CameraOrientation>,
        position: [f32; 3],
        reset: bool,
    ) -> InteractiveGuardDecision {
        let config = config.sanitized();
        if !config.enabled {
            self.reset();
            return InteractiveGuardDecision {
                interpolation_allowed: true,
                ..InteractiveGuardDecision::default()
            };
        }
        let position_finite = position.iter().all(|value| value.is_finite());
        let Some(orientation) = orientation.filter(|_| position_finite) else {
            self.reset();
            return InteractiveGuardDecision {
                interpolation_allowed: false,
                ..InteractiveGuardDecision::default()
            };
        };

        let (Some(previous_orientation), Some(previous_position)) =
            (self.previous_orientation, self.previous_position)
        else {
            // First frame after a (re)start: there is no previous rendered frame to compare, so do
            // not invent motion; establish the reference for the next frame.
            self.previous_orientation = Some(orientation);
            self.previous_position = Some(position);
            self.still_frames = 0;
            return InteractiveGuardDecision {
                interpolation_allowed: true,
                ..InteractiveGuardDecision::default()
            };
        };

        if reset {
            self.previous_orientation = Some(orientation);
            self.previous_position = Some(position);
            self.still_frames = 0;
            return InteractiveGuardDecision {
                interpolation_allowed: true,
                ..InteractiveGuardDecision::default()
            };
        }

        let rotation_deg = rotation_delta_deg(&previous_orientation, &orientation).unwrap_or(180.0);
        let translation_blocks =
            translation_delta(previous_position, position).unwrap_or(f32::INFINITY);
        let moving = rotation_deg > config.max_rotation_deg
            || translation_blocks > config.max_translation_blocks;
        if moving {
            self.still_frames = 0;
        } else {
            self.still_frames = self
                .still_frames
                .saturating_add(1)
                .min(config.settle_frames);
        }
        let interpolation_allowed = !moving && self.still_frames >= config.settle_frames;
        self.previous_orientation = Some(orientation);
        self.previous_position = Some(position);
        InteractiveGuardDecision {
            measured: true,
            moving,
            rotation_deg,
            translation_blocks,
            still_frames: self.still_frames,
            interpolation_allowed,
        }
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
    /// Interactive-stability guard (default on; `DX12_FG_INTERACTIVE_GUARD=0` opts out).
    guard: InteractiveGuardConfig,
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
        let guard = InteractiveGuardConfig {
            enabled: interactive_guard_enabled(
                std::env::var("DX12_FG_INTERACTIVE_GUARD").ok().as_deref(),
            ),
            max_rotation_deg: env_f32("DX12_FG_INTERACTIVE_GUARD_ANGLE_DEG")
                .unwrap_or(DEFAULT_INTERACTIVE_GUARD_ANGLE_DEG),
            max_translation_blocks: env_f32("DX12_FG_INTERACTIVE_GUARD_TRANSLATE_BLOCKS")
                .unwrap_or(DEFAULT_INTERACTIVE_GUARD_TRANSLATE_BLOCKS),
            settle_frames: env_u32("DX12_FG_INTERACTIVE_GUARD_SETTLE_FRAMES")
                .unwrap_or(DEFAULT_INTERACTIVE_GUARD_SETTLE_FRAMES),
        }
        .sanitized();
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
            guard,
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
#[derive(Debug, Clone, Copy, PartialEq)]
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
    /// The PQ peak the FG dispatch converts PQ codes back with (`minMaxLuminance[1]`,
    /// `amd_fg.cpp:1256-1261`); the oracle uses `max(displayPeak, paperWhite)`.
    pub hdr_max_nits: f32,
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
            hdr_max_nits: 1000.0,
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

/// Apply `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` (PQ / Rec.2020, value **12**) to the
/// swapchain FFX created.
///
/// The provider does not set a colour space on an FI swapchain it owns, so a 10-bit back buffer
/// would be treated as sRGB and present visibly dark (`amdFgCreateSwapchainForHwnd`'s
/// `hdrApplyColorSpace(sc3, true, …)`, `dx12_hdr.cpp:287-320`). The support check is the oracle's:
/// a swapchain that cannot present PQ is a hard failure, and the caller latches HDR FG off rather
/// than presenting a mis-tagged image. SDR never calls this (the default sRGB space stays).
fn apply_pq_color_space(swapchain: &IDXGISwapChain4) -> Result<u32, FfxError> {
    let sc3: IDXGISwapChain3 = swapchain.cast().map_err(|error| FfxError::Hresult {
        call: "FI swapchain QueryInterface(IDXGISwapChain3)",
        code: error.code().0 as u32,
    })?;
    // SAFETY: the swapchain is live; the call only reads colour-space support.
    let support = unsafe {
        sc3.CheckColorSpaceSupport(DXGI_COLOR_SPACE_TYPE(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0,
        ))
    }
    .map_err(|error| FfxError::Hresult {
        call: "IDXGISwapChain3::CheckColorSpaceSupport(PQ/P2020)",
        code: error.code().0 as u32,
    })?;
    if support & (DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32) == 0 {
        return Err(FfxError::ContextCreate {
            code: api::FFX_API_RETURN_ERROR_RUNTIME_ERROR,
            text: "FI swapchain cannot present PQ/P2020 (CheckColorSpaceSupport lacks PRESENT)",
        });
    }
    // SAFETY: the swapchain is live and the support check passed.
    unsafe {
        sc3.SetColorSpace1(DXGI_COLOR_SPACE_TYPE(
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0,
        ))
    }
    .map_err(|error| FfxError::Hresult {
        call: "IDXGISwapChain3::SetColorSpace1(PQ/P2020)",
        code: error.code().0 as u32,
    })?;
    Ok(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32)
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
    /// Shared per-frame motion estimate (p99 displacement in render pixels). `None` keeps the
    /// legacy unit-test behaviour; the live bridge always passes `Some(capture.motion_estimate())`.
    pub motion_estimate: Option<crate::motion::MotionEstimate>,
    /// The capture used synthetic zero MVs; interpolation must not run on it.
    pub synthetic_capture: bool,
    /// The caller's present callback (the native HUD composite).
    ///
    /// `None` leaves `presentCallback` unregistered: FFX copies the presented image itself, and
    /// the caller keeps compositing the HUD into the back buffer before `PrepareV2`. `Some` means
    /// the callback owns the final image for every presented frame (copy + HUD after
    /// interpolation), so the caller must stop compositing the HUD in its blit path.
    pub present_callback: Option<PresentCallback>,
}

impl PrepareInputs<'_> {
    fn has_capture(&self) -> bool {
        self.depth.is_some()
            && self.motion_vectors.is_some()
            && self.render_size.0 > 0
            && self.render_size.1 > 0
    }
}

/// The FFX present-callback registration (`ffxConfigureDescFrameGeneration.presentCallback`).
#[derive(Clone, Copy)]
pub struct PresentCallback {
    pub callback: api::PfnPresentCallback,
    pub user_context: *mut c_void,
}

/// What one `prepare` call did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrepareStats {
    pub frame_id: u64,
    pub reset: bool,
    /// `true` when the depth/MV inputs existed and `PrepareV2` was dispatched.
    pub dispatched: bool,
    /// Whether this frame's `Configure` enabled frame generation (the interpolation callback will
    /// run during `Present`).
    pub interpolating: bool,
    pub millis: f64,
    pub rendered: u64,
    pub presented: u64,
}

// ---------------------------------------------------------------------------------------------
// Frame-generation callback
// ---------------------------------------------------------------------------------------------

/// Depth of the per-frame reset ring (`kResetRingCount`, `amd_fg.cpp:644`).
const RESET_RING: usize = 8;

/// The callback's cross-thread state.
///
/// `ffxConfigureDescFrameGeneration`'s frame-generation callback runs on **FFX's present thread**,
/// while `prepare` runs on the render thread; a per-frame decision therefore cannot be read from
/// the runtime directly (the bridge mutex is held by the presenting thread and taking it from the
/// callback would deadlock). The oracle solved this with an atomic ring keyed by `frameID`
/// (`amd_fg.cpp:644-657`); this is the same mechanism plus the counters and the pointers the
/// callback needs to dispatch.
///
/// The box is owned by [`FramegenRuntime`] and its address is stable across moves, so the provider
/// may hold it for the whole context lifetime. It is cleared **after** the contexts are destroyed,
/// which is the point after which the provider can no longer call back.
struct CallbackContext {
    /// Packed `frameID << 1 | reset`, one slot per frame in flight.
    reset: [AtomicU64; RESET_RING],
    generated: AtomicU64,
    callback_calls: AtomicU64,
    dispatch_failures: AtomicU64,
    failure_logged: AtomicBool,
    /// `PfnFfxDispatch` as an integer (the callback thread cannot borrow the library).
    dispatch: AtomicUsize,
    fg_context: AtomicUsize,
    /// `PfnFfxQuery` as an integer, for the interpolation-texture query.
    query: AtomicUsize,
    swapchain_context: AtomicUsize,
    hdr: AtomicBool,
    /// HDR peak in nits (f32 bits), used for `minMaxLuminance[1]`.
    max_nits: AtomicU32,
    display_width: AtomicU32,
    display_height: AtomicU32,
}

impl Default for CallbackContext {
    fn default() -> Self {
        Self {
            reset: std::array::from_fn(|_| AtomicU64::new(0)),
            generated: AtomicU64::new(0),
            callback_calls: AtomicU64::new(0),
            dispatch_failures: AtomicU64::new(0),
            failure_logged: AtomicBool::new(false),
            dispatch: AtomicUsize::new(0),
            fg_context: AtomicUsize::new(0),
            query: AtomicUsize::new(0),
            swapchain_context: AtomicUsize::new(0),
            hdr: AtomicBool::new(false),
            max_nits: AtomicU32::new(1000.0f32.to_bits()),
            display_width: AtomicU32::new(0),
            display_height: AtomicU32::new(0),
        }
    }
}

impl CallbackContext {
    fn store_reset(&self, frame_id: u64, reset: bool) {
        let slot = (frame_id as usize) % RESET_RING;
        self.reset[slot].store((frame_id << 1) | u64::from(reset), Ordering::Release);
    }

    fn lookup_reset(&self, frame_id: u64) -> Option<bool> {
        let slot = (frame_id as usize) % RESET_RING;
        let packed = self.reset[slot].load(Ordering::Acquire);
        if (packed >> 1) != frame_id {
            return None;
        }
        Some(packed & 1 != 0)
    }

    fn set_swapchain(&self, query: api::PfnFfxQuery, context: api::FfxContext, format_dxgi: u32) {
        self.query.store(query as usize, Ordering::Release);
        self.swapchain_context
            .store(context as usize, Ordering::Release);
        self.hdr.store(
            api::surface_format_from_dxgi(format_dxgi)
                == api::FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
            Ordering::Release,
        );
    }

    fn set_fg_context(&self, dispatch: api::PfnFfxDispatch, context: api::FfxContext) {
        self.dispatch.store(dispatch as usize, Ordering::Release);
        self.fg_context.store(context as usize, Ordering::Release);
    }

    fn update_display(&self, width: u32, height: u32) {
        self.display_width.store(width, Ordering::Release);
        self.display_height.store(height, Ordering::Release);
    }

    /// The PQ peak for `minMaxLuminance[1]` (`gHdrMaxNits`, `amd_fg.cpp:1706-1707`).
    fn set_max_nits(&self, nits: f32) {
        let nits = if nits.is_finite() && nits > 0.0 {
            nits
        } else {
            1000.0
        };
        self.max_nits.store(nits.to_bits(), Ordering::Release);
    }

    fn clear(&self) {
        self.dispatch.store(0, Ordering::Release);
        self.fg_context.store(0, Ordering::Release);
        self.query.store(0, Ordering::Release);
        self.swapchain_context.store(0, Ordering::Release);
    }

    /// Clear only the FG context/dispatch pointers, keeping the live swapchain pointers.
    ///
    /// Used by the FG-only quiesce before an `ensure_context` recreate: the swapchain context and
    /// its interpolation-texture query stay live, and `set_fg_context` after the recreate restores
    /// readiness. The full [`Self::clear`] is used when the swapchain is going away too.
    fn clear_fg(&self) {
        self.dispatch.store(0, Ordering::Release);
        self.fg_context.store(0, Ordering::Release);
    }

    fn is_ready(&self) -> bool {
        self.dispatch.load(Ordering::Acquire) != 0
            && self.fg_context.load(Ordering::Acquire) != 0
            && self.query.load(Ordering::Acquire) != 0
            && self.swapchain_context.load(Ordering::Acquire) != 0
    }

    fn generated(&self) -> u64 {
        self.generated.load(Ordering::Acquire)
    }
}

/// `frameGenCallback` (`amd_fg.cpp:1248-1333`): generate one interpolated frame into the swapchain's
/// interpolation texture.
///
/// Runs on FFX's present thread. It must never touch the swapchain (the S4 `GetBuffer` hang) and
/// never lock the process bridge (the presenting thread already holds it); everything it needs is
/// in [`CallbackContext`] and the descriptor FFX hands it.
unsafe extern "system" fn frame_generation_callback(
    params: *mut api::DispatchDescFrameGeneration,
    user_context: *mut c_void,
) -> u32 {
    if params.is_null() || user_context.is_null() {
        return api::FFX_API_RETURN_ERROR_PARAMETER;
    }
    // SAFETY: the provider passes the pointer registered with this context in
    // `ffxConfigureDescFrameGeneration`; it is the stable `Box<CallbackContext>` owned by the
    // runtime, which outlives the context.
    let ctx: &CallbackContext = unsafe { &*(user_context as *const CallbackContext) };
    // SAFETY: the provider owns the descriptor for the duration of the callback.
    let params: &mut api::DispatchDescFrameGeneration = unsafe { &mut *params };
    let call = ctx.callback_calls.fetch_add(1, Ordering::Relaxed) + 1;

    params.num_generated_frames = 1;
    if ctx.hdr.load(Ordering::Acquire) {
        params.backbuffer_transfer_function = api::FFX_API_BACKBUFFER_TRANSFER_FUNCTION_PQ;
        params.min_max_luminance[0] = 0.0;
        params.min_max_luminance[1] = f32::from_bits(ctx.max_nits.load(Ordering::Acquire));
    } else {
        params.backbuffer_transfer_function = api::FFX_API_BACKBUFFER_TRANSFER_FUNCTION_SRGB;
        params.min_max_luminance = [0.0, 1.0];
    }
    if params.generation_rect.width == 0 || params.generation_rect.height == 0 {
        params.generation_rect.left = 0;
        params.generation_rect.top = 0;
        params.generation_rect.width = ctx.display_width.load(Ordering::Acquire) as i32;
        params.generation_rect.height = ctx.display_height.load(Ordering::Acquire) as i32;
    }
    // The same per-frame decision `prepare` stored for this frameID; a missing entry (first frame,
    // or a frame prepared before the ring was written) falls back to "no reset", the oracle's
    // expression minus the pending latch.
    params.reset = u8::from(ctx.lookup_reset(params.frame_id).unwrap_or(false));
    if call == 1 {
        evidence(format!(
            "[dx12-fg] frameGenCallback first call: frameID={} reset={} transfer={}",
            params.frame_id, params.reset, params.backbuffer_transfer_function
        ));
    }

    let dispatch_bits = ctx.dispatch.load(Ordering::Acquire);
    let fg_bits = ctx.fg_context.load(Ordering::Acquire);
    if dispatch_bits == 0 || fg_bits == 0 {
        ctx.dispatch_failures.fetch_add(1, Ordering::Relaxed);
        if !ctx.failure_logged.swap(true, Ordering::Relaxed) {
            evidence(
                "[dx12-fg] frameGenCallback: FG context/dispatch not attached yet; \
                 returning without generating",
            );
        }
        return api::FFX_API_RETURN_ERROR_PARAMETER;
    }

    // The swapchain usually prefills the interpolation texture; query it on the **swapchain**
    // context only when it did not (`amd_fg.cpp:1292-1307`).
    if params.outputs[0].resource.is_null() {
        let query_bits = ctx.query.load(Ordering::Acquire);
        let sc_bits = ctx.swapchain_context.load(Ordering::Acquire);
        if query_bits == 0 || sc_bits == 0 {
            return fail_callback(
                ctx,
                api::FFX_API_RETURN_ERROR_PARAMETER,
                "no interpolation query",
            );
        }
        // SAFETY: the integer came from a `PfnFfxQuery` stored by `set_swapchain`; the context is
        // the live swapchain context for this runtime.
        let query: api::PfnFfxQuery =
            unsafe { std::mem::transmute::<usize, api::PfnFfxQuery>(query_bits) };
        let mut sc_context = sc_bits as api::FfxContext;
        let mut texture = api::FfxApiResource::default();
        let mut descriptor = api::QueryDescFrameGenerationSwapChainInterpolationTextureDx12 {
            header: api::FfxApiHeader {
                r#type:
                    api::FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12,
                next: ptr::null_mut(),
            },
            output_texture: &mut texture,
        };
        // SAFETY: live context + live descriptor; the provider writes the resource.
        let code = unsafe { query(&mut sc_context, &mut descriptor.header) };
        if code != api::FFX_API_RETURN_OK || texture.resource.is_null() {
            return fail_callback(ctx, code, "interpolation texture query returned nothing");
        }
        params.outputs[0] = texture;
    }

    // SAFETY: the integer came from a `PfnFfxDispatch` stored by `set_fg_context`; the context is
    // the live FG context. The SEH shim catches a provider fault.
    let dispatch: api::PfnFfxDispatch =
        unsafe { std::mem::transmute::<usize, api::PfnFfxDispatch>(dispatch_bits) };
    let outcome = unsafe {
        crate::guarded::dispatch_guarded_raw(dispatch, fg_bits as api::FfxContext, &params.header)
    };
    let code = match outcome {
        Ok(()) => api::FFX_API_RETURN_OK,
        Err(crate::FfxError::Dispatch { code, .. }) => code,
        Err(crate::FfxError::DispatchCrashed) => api::FFX_API_RETURN_ERROR_RUNTIME_ERROR,
        Err(_) => api::FFX_API_RETURN_ERROR_RUNTIME_ERROR,
    };
    if code == api::FFX_API_RETURN_OK {
        let generated = ctx.generated.fetch_add(1, Ordering::Relaxed) + 1;
        if generated <= 3 || generated % 600 == 0 {
            evidence(format!(
                "[dx12-fg] interpolation dispatch #{generated} frameID={} reset={} -> OK",
                params.frame_id, params.reset
            ));
        }
        code
    } else {
        fail_callback(ctx, code, "interpolation dispatch failed")
    }
}

/// Count and (once, plus every 600th) log a callback failure; returns the provider code.
fn fail_callback(ctx: &CallbackContext, code: u32, reason: &str) -> u32 {
    let failures = ctx.dispatch_failures.fetch_add(1, Ordering::Relaxed) + 1;
    let first = !ctx.failure_logged.swap(true, Ordering::Relaxed);
    if first || failures % 600 == 0 {
        evidence(format!(
            "[dx12-fg] frameGenCallback #{failures} {reason}: {} ({code})",
            api::return_code_text(code)
        ));
    }
    if code == api::FFX_API_RETURN_OK {
        // A failure path must never report OK (the provider would present an empty frame).
        api::FFX_API_RETURN_ERROR
    } else {
        code
    }
}

// ---------------------------------------------------------------------------------------------
// Teardown order (quiesce)
// ---------------------------------------------------------------------------------------------

/// One step of the documented AMD Frame Generation teardown order.
///
/// The order mirrors `frame-interpolation-api.md` "Shutdown" and the FSR sample's
/// `UpdateFSRContext(false)` (`fsrapirendermodule.cpp:1422-1456`): disable frame generation with
/// `ffxConfigure` (that call internally waits for the proxy swapchain's interpolation and UI
/// composition work), flush the proxy swapchain with `WaitForPresents`, clear the callback state,
/// then destroy the FG context, destroy the swapchain context and release the COM swapchain. A
/// missing flush is the documented `EXECUTION ERROR #921: OBJECT_DELETED_WHILE_STILL_IN_USE` in
/// the `ffxDestroyContext` callstack; the callback clear must happen **before** the contexts are
/// destroyed, never after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuiesceStep {
    /// `ffxConfigure(FG ctx)`: `frameGenerationEnabled=false`, both callbacks unregistered,
    /// `HUDLessColor` empty, the current proxy swapchain and the last accepted `frameID`.
    DisableFrameGeneration,
    /// Zero the callback atomics so a late provider callback cannot dispatch into a context that
    /// is about to be destroyed.
    ClearCallbacks,
    /// `ffxDispatch(WaitForPresents)` on the swapchain context: the explicit flush that makes the
    /// following destroys a safe teardown point with async workloads enabled.
    WaitForPresents,
    /// `ffxDestroyContext(FG)`.
    DestroyFrameGenerationContext,
    /// `ffxDestroyContext(swapchain)`.
    DestroySwapChainContext,
    /// Drop the owned `IDXGISwapChain4` reference FFX transferred to us.
    ReleaseSwapChain,
}

impl QuiesceStep {
    /// Stable lower-case name for evidence lines and probe assertions.
    pub const fn name(self) -> &'static str {
        match self {
            Self::DisableFrameGeneration => "configure-disable",
            Self::ClearCallbacks => "clear-callbacks",
            Self::WaitForPresents => "wait-presents",
            Self::DestroyFrameGenerationContext => "destroy-fg",
            Self::DestroySwapChainContext => "destroy-swapchain",
            Self::ReleaseSwapChain => "release-com",
        }
    }
}

/// How much of the Frame Generation pair a quiesce tears down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuiesceScope {
    /// Both contexts and the COM swapchain (shutdown, swapchain recreate).
    Pair,
    /// Only the FG context (an `ensure_context` size/format recreate). The proxy swapchain and its
    /// callback pointers stay live because the surface still presents through them.
    FrameGenerationOnly,
}

impl QuiesceScope {
    const fn name(self) -> &'static str {
        match self {
            Self::Pair => "pair",
            Self::FrameGenerationOnly => "fg-only",
        }
    }
}

/// The exact ordered steps a quiesce executes for the objects that currently exist.
///
/// Pure and CPU-testable so the order contract is asserted without a provider or a GPU. The
/// runtime executes this list verbatim (see [`FramegenRuntime::quiesce_scoped`]), so a test of the
/// plan is a test of the teardown order.
fn quiesce_plan(
    has_fg_context: bool,
    has_swapchain: bool,
    scope: QuiesceScope,
) -> Vec<QuiesceStep> {
    let mut plan = Vec::with_capacity(6);
    if has_fg_context {
        plan.push(QuiesceStep::DisableFrameGeneration);
        plan.push(QuiesceStep::ClearCallbacks);
    }
    if has_swapchain {
        plan.push(QuiesceStep::WaitForPresents);
    }
    if has_fg_context {
        plan.push(QuiesceStep::DestroyFrameGenerationContext);
    }
    if has_swapchain && scope == QuiesceScope::Pair {
        plan.push(QuiesceStep::DestroySwapChainContext);
        plan.push(QuiesceStep::ReleaseSwapChain);
    }
    plan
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
    /// FFX `FfxApiSurfaceFormat` of the back buffer (10 SDR / 17 HDR10).
    back_buffer_format: u32,
    /// The DXGI ordinal the caller supplied (28 SDR / 24 HDR10).
    dxgi_format: u32,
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
    /// Cross-thread state for [`frame_generation_callback`]. Boxed so the pointer registered with
    /// the provider is stable even if this runtime moves inside the bridge.
    callback: Box<CallbackContext>,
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
    /// App-level `Present` calls (one per rendered frame; the FI swapchain presents the generated
    /// frames internally and does not call back into this counter).
    app_presents: u64,
    prepare_ok: u64,
    prepare_fail: u64,
    /// Whether the last `Configure` enabled generation (the callback will run during Present).
    interpolation_enabled: bool,
    /// Last logged state of the motion gate (for one-shot evidence on transitions).
    gate_active: bool,
    /// Cross-frame camera pose state for the interactive-stability guard.
    guard: InteractiveGuardState,
    /// Last guard measurement (diagnostics / status / tests).
    last_guard: InteractiveGuardDecision,
    /// Last logged engagement state of the guard.
    guard_blocked: bool,
    /// Number of guard state transitions seen (transition logging is rate-limited).
    guard_transition_logs: u64,
    /// The DXGI colour space applied to the FI swapchain (`12` = PQ/P2020 when HDR10);
    /// `None` for SDR (the swapchain keeps its default sRGB space).
    color_space: Option<u32>,
    /// Session latch: the FI swapchain rejected the PQ colour space, so HDR10 FG stays off
    /// (`amdFgHdrUnsupported`, `amd_fg.cpp:1379`). SDR is unaffected.
    hdr_rejected: bool,
    /// One-shot evidence that a capture frame could not enable generation (callbacks not ready).
    callback_missing_logged: bool,
    last_status_log: Option<String>,
    last_prepare: Option<Instant>,
    last_legacy_params: Option<(i32, f32)>,
    /// The steps the last [`Self::quiesce`] executed, in order (empty when it had nothing to tear
    /// down). CPU tests and probes assert the AMD shutdown order from this.
    quiesce_log: Vec<QuiesceStep>,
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
        evidence(format!(
            "[dx12-fg] interactive guard: {} (rotation>{:.3}deg or translation>{:.3} blocks \
             suspends interpolation; settle={} consecutive still frames; \
             DX12_FG_INTERACTIVE_GUARD=0 opts out)",
            if env.guard.enabled { "ON" } else { "OFF" },
            env.guard.max_rotation_deg,
            env.guard.max_translation_blocks,
            env.guard.settle_frames
        ));
        Self {
            config: FramegenConfig::default(),
            config_explicit: false,
            env,
            callback: Box::<CallbackContext>::default(),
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
            app_presents: 0,
            prepare_ok: 0,
            prepare_fail: 0,
            interpolation_enabled: false,
            gate_active: false,
            guard: InteractiveGuardState::default(),
            last_guard: InteractiveGuardDecision::default(),
            guard_blocked: false,
            guard_transition_logs: 0,
            color_space: None,
            hdr_rejected: false,
            callback_missing_logged: false,
            last_status_log: None,
            last_prepare: None,
            last_legacy_params: None,
            quiesce_log: Vec::new(),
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

    /// The DXGI colour space applied to the FI swapchain (`Some(12)` = PQ/P2020, HDR10);
    /// `None` for SDR or before a swapchain exists.
    pub fn color_space(&self) -> Option<u32> {
        self.color_space
    }

    /// Whether the live FI swapchain is the HDR10 (`R10G10B10A2` + PQ) variant.
    pub fn hdr_active(&self) -> bool {
        self.color_space == Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32)
    }

    /// Whether this session's FI swapchain rejected PQ (`amdFgHdrUnsupported`).
    pub fn hdr_rejected(&self) -> bool {
        self.hdr_rejected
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

    /// `(rendered, generated, presented)`.
    ///
    /// `presented` is `rendered + generated` — the FI swapchain's generated frames are presented
    /// internally, so they are not app-level `Present` calls.
    pub fn frames(&self) -> (u64, u64, u64) {
        let generated = self.callback.generated();
        (
            self.rendered,
            generated,
            self.rendered.saturating_add(generated),
        )
    }

    /// App-level `Present` calls (one per rendered frame).
    pub fn app_presents(&self) -> u64 {
        self.app_presents
    }

    /// Successful interpolation dispatches from the frame-generation callback.
    pub fn generated(&self) -> u64 {
        self.callback.generated()
    }

    /// Whether the last `Configure` enabled generation.
    pub fn interpolation_enabled(&self) -> bool {
        self.interpolation_enabled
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
        self.apply_config(enabled, true)
    }

    /// `amdFgSetConfig` while a live surface presents through the FI swapchain.
    ///
    /// Only the latch changes: the contexts/swapchain stay alive because their lifetime belongs to
    /// the surface (destroying them here would leave it presenting through a released object). The
    /// next [`Self::prepare`] sees the disabled latch and configures `frameGenerationEnabled=false`;
    /// the actual shutdown happens on the next surface reconfigure (device idle).
    pub fn set_config_while_attached(&mut self, enabled: bool) -> bool {
        self.apply_config(enabled, false)
    }

    fn apply_config(&mut self, enabled: bool, destroy_on_off: bool) -> bool {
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
            self.guard.reset();
            self.last_guard = InteractiveGuardDecision::default();
            self.guard_blocked = false;
        }
        if !on && destroy_on_off {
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
        let requests_hdr = request.format == DXGI_FORMAT_R10G10B10A2_UNORM.0 as u32;
        if requests_hdr && self.hdr_rejected {
            return Err(FfxError::Disabled {
                reason: "HDR10 FG unavailable: this session's FI swapchain rejected the PQ \
                         colour space (hdr latch); SDR FG is unaffected"
                    .to_owned(),
            });
        }
        self.ensure_library(device)?;
        // A swapchain recreate must not leave the old pair alive behind the new one: the FG context
        // holds a reference to the swapchain it was configured for. Quiesce the pair in the AMD
        // shutdown order (disable configure -> clear callbacks -> WaitForPresents -> destroy FG ->
        // destroy swapchain -> release COM) instead of destroying it cold (PRIOR-ART-FFX P0.3;
        // `frame-interpolation-api.md` "Shutdown").
        self.quiesce();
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
        // FFX does not tag the swapchain it created; PQ must be applied before the FG context and
        // the first present (`amd_fg.cpp:1708-1728`). A rejection is a hard failure: the context is
        // destroyed, the latch is set and the caller falls back to the plain HDR10 swapchain.
        if real_format == DXGI_FORMAT_R10G10B10A2_UNORM.0 as u32 {
            match apply_pq_color_space(swapchain.raw()) {
                Ok(space) => {
                    self.color_space = Some(space);
                    self.callback.set_max_nits(request.hdr_max_nits);
                    evidence(format!(
                        "[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 (colourSpace={space}, \
                         frame generation HDR ready, peak={:.0} nits)",
                        request.hdr_max_nits
                    ));
                }
                Err(error) => {
                    let cause = error.to_string();
                    if let Some(library) = self.library.as_ref() {
                        let mut handle = context;
                        library.destroy_context(&mut handle);
                    }
                    self.hdr_rejected = true;
                    self.color_space = None;
                    let error = FfxError::ContextCreate {
                        code: api::FFX_API_RETURN_ERROR_RUNTIME_ERROR,
                        text: "FI swapchain rejected the PQ/P2020 colour space",
                    };
                    self.create_error = Some(error.to_string());
                    evidence(format!(
                        "[dx12-fg] FI swapchain PQ colour space FAILED: {error} ({cause}) -> HDR \
                         FG unavailable (the plain HDR10 swapchain is used)"
                    ));
                    return Err(error);
                }
            }
        } else {
            self.color_space = None;
        }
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
        // The callback queries the interpolation texture on the swapchain context; attach the raw
        // pointers now (the FG context attaches in `ensure_context`).
        if let Some(library) = self.library.as_ref() {
            self.callback
                .set_swapchain(library.query_pointer(), context, request.format);
        }
        self.callback.update_display(request.width, request.height);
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
    /// max render size and back-buffer **DXGI** format; reuse it while it covers the request.
    ///
    /// The create descriptor wants an FFX `FfxApiSurfaceFormat`, not a DXGI ordinal; the oracle
    /// converted through `ffxApiGetSurfaceFormatDX12` (`amdFgEnsureContextForSurface:1734-1741`).
    /// Taking DXGI here makes the wrong-unit mistake unrepresentable at the call site.
    ///
    /// Returns `Ok(true)` when a context was created. A size/format change quiesces (disable
    /// configure, clear callbacks, `WaitForPresents`) and destroys the old FG context before the
    /// recreate; the caller must still have waited for the GPU to idle (the oracle's
    /// `deviceWaitIdle` before recreate, `:1824-1829`), which is why this returns instead of
    /// waiting itself. The proxy swapchain is **not** destroyed here: an FI swapchain has no
    /// `ResizeBuffers`, so a display-size change goes through `create_swapchain`, which quiesces
    /// the whole pair.
    pub fn ensure_context(
        &mut self,
        device: &ID3D12Device,
        display: (u32, u32),
        max_render: (u32, u32),
        dxgi_format: u32,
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
        let back_buffer_format = api::surface_format_from_dxgi(dxgi_format);
        if back_buffer_format == api::FFX_API_SURFACE_FORMAT_UNKNOWN {
            return Err(FfxError::Argument {
                message: format!(
                    "FG context: DXGI format {dxgi_format} is not an FFX surface format \
                     (expected R8G8B8A8_UNORM=28 or R10G10B10A2_UNORM=24)"
                ),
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
                 {}x{} fmt={} -> fmt={}); quiescing the old FG context",
                context.display.0,
                context.display.1,
                display.0,
                display.1,
                context.max_render.0,
                context.max_render.1,
                context.back_buffer_format,
                back_buffer_format
            ));
            // A size/format change recreates only the FG context here; the proxy swapchain has no
            // ResizeBuffers and is recreated by `create_swapchain` when its size changes (that path
            // quiesces the whole pair). This scoped quiesce still disables generation, clears the FG
            // callback pointers and drains outstanding presents before the destroy.
            self.quiesce_fg_context();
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
            "[dx12-fg] context create begin: display={}x{} maxRender={}x{} dxgi={dxgi_format} \
             fmt={back_buffer_format} flags=0x{flags:x} ({}) version=0x{:08x} (first create may \
             compile driver shaders; this must stay off the first rendered frame)",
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
        // The frame-generation callback dispatches on this context from FFX's present thread; the
        // raw pointers go into the atomics (it cannot borrow the library there).
        self.callback
            .set_fg_context(library.dispatch_pointer(), context);
        self.context = Some(ContextState {
            context,
            display,
            max_render,
            back_buffer_format,
            dxgi_format,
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
        // Generation is enabled only when this frame has real depth/MV inputs and the callback
        // pointers are attached; the callback then dispatches the interpolated frame during
        // Present. Without capture the swapchain still presents the real frames
        // (`frameGenerationEnabled=false`, the oracle's no-input path).
        let callbacks_ready = self.callback.is_ready();
        let gate_px = self.interp_gate_px();
        let estimate = inputs.motion_estimate;
        let render_h = estimate.map_or(inputs.render_size.1, |m| m.render_h).max(1) as f32;
        let scaled_gate = gate_px * (render_h / 720.0);
        let motion_invalid = estimate.is_some_and(|m| !m.valid);
        let allowed = interpolation_allowed(
            have_capture,
            callbacks_ready,
            gate_px,
            estimate,
            inputs.synthetic_capture,
        );
        let gate_engaged =
            gate_px > 0.0 && estimate.is_some_and(|m| m.valid && m.p99_px >= scaled_gate);
        if gate_engaged != self.gate_active {
            self.gate_active = gate_engaged;
            evidence(format!(
                "[dx12-fg] motion gate {} — p99Px={:.1} gatePx={:.1} (threshold {:.1} px at render height {:.0}), synthetic={}",
                if gate_engaged {
                    "ENGAGED: interpolation disabled"
                } else {
                    "released"
                },
                estimate.map_or(0.0, |m| m.p99_px),
                gate_px,
                scaled_gate,
                render_h,
                inputs.synthetic_capture
            ));
        }
        // Interactive-stability guard: camera-only MVs cannot describe moving geometry or a
        // shading signal that is itself accumulating over time (path-trace/RR history, particles,
        // foliage). While the camera rotates or translates, suspend generated frames and present
        // only rendered frames; a still camera keeps the full interpolation path. This is
        // independent of (and composes with) the optional fg_interp_gate_px pixel-displacement gate.
        let orientation = if inputs.synthetic_capture {
            None
        } else {
            CameraOrientation::from_basis(basis.right, basis.up, basis.forward)
        };
        let guard_config = self.env.guard;
        let guard_decision = self
            .guard
            .observe(guard_config, orientation, basis.position, reset);
        self.last_guard = guard_decision;
        let guard_blocked = guard_config.enabled && !guard_decision.interpolation_allowed;
        if guard_config.enabled && guard_blocked != self.guard_blocked {
            self.guard_blocked = guard_blocked;
            self.guard_transition_logs = self.guard_transition_logs.saturating_add(1);
            if self.guard_transition_logs <= 20 || self.guard_transition_logs % 600 == 0 {
                evidence(format!(
                    "[dx12-fg] interactive guard {} — rot={:.3}deg (limit {:.3}) trans={:.3} \
                     blocks (limit {:.3}) stillFrames={} settle={} frameID={frame_id}",
                    if guard_blocked {
                        "ENGAGED: interpolation suspended"
                    } else {
                        "released"
                    },
                    guard_decision.rotation_deg,
                    guard_config.max_rotation_deg,
                    guard_decision.translation_blocks,
                    guard_config.max_translation_blocks,
                    guard_decision.still_frames,
                    guard_config.settle_frames
                ));
            }
        } else if !guard_config.enabled {
            self.guard_blocked = false;
        }
        // Generation requires real (non-synthetic, finite-metric) capture inputs, ready
        // callbacks, a frame below the configured motion gate, and a still camera under the
        // interactive-stability guard. The guard is the default-on mitigation for camera-motion
        // ghosts; `DX12_FG_INTERACTIVE_GUARD=0` restores the previous always-interpolate policy.
        let enable_interpolation = allowed && !motion_invalid && !gate_engaged && !guard_blocked;
        if have_capture && !callbacks_ready && !self.callback_missing_logged {
            self.callback_missing_logged = true;
            evidence(
                "[dx12-fg] prepare: the interpolation callback is not attached yet; the FI \
                 swapchain presents real frames only",
            );
        }
        // Store the per-frame reset decision the callback will read by this exact frameID.
        self.callback.store_reset(frame_id, reset);
        let configure = ConfigureDescFrameGeneration {
            header: FfxApiHeader {
                r#type: FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION,
                next: ptr::null_mut(),
            },
            swapchain: swapchain_ptr,
            present_callback: inputs.present_callback.map(|present| present.callback),
            present_callback_user_context: inputs
                .present_callback
                .map_or(ptr::null_mut(), |present| present.user_context),
            // The HUD/present callback stays deferred (the blit still composites the HUD before
            // interpolation); the generation callback is what makes the FI swapchain interpolate.
            frame_generation_callback: if callbacks_ready {
                Some(frame_generation_callback)
            } else {
                None
            },
            frame_generation_callback_user_context: if callbacks_ready {
                self.callback_ptr()
            } else {
                ptr::null_mut()
            },
            frame_generation_enabled: u8::from(enable_interpolation),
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
        self.interpolation_enabled = enable_interpolation;
        if !have_capture {
            return Ok(PrepareStats {
                frame_id,
                reset,
                dispatched: false,
                interpolating: false,
                millis: started.elapsed().as_secs_f64() * 1000.0,
                rendered: self.rendered,
                presented: self.rendered.saturating_add(self.callback.generated()),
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
                    interpolating: enable_interpolation,
                    millis,
                    rendered: self.rendered,
                    presented: self.rendered.saturating_add(self.callback.generated()),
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

    /// Count one app-level `Present` call.
    ///
    /// This is **not** the presented-frame count: with frame generation the FI swapchain presents
    /// `rendered + generated` frames internally, and only the app frames reach this counter.
    /// [`Self::frames`] is the honest source for status/stats.
    pub fn note_presented(&mut self) -> u64 {
        self.app_presents = self.app_presents.saturating_add(1);
        self.app_presents
    }

    /// The stable pointer the provider stores in `frameGenerationCallbackUserContext`.
    fn callback_ptr(&self) -> *mut c_void {
        self.callback.as_ref() as *const CallbackContext as *mut c_void
    }

    /// One-word interactive-guard state for status and stats lines.
    fn guard_state_text(&self) -> &'static str {
        if !self.env.guard.enabled {
            "off"
        } else if !self.last_guard.interpolation_allowed {
            "engaged"
        } else {
            "released"
        }
    }

    /// The active interactive-stability guard configuration (diagnostics / tests).
    pub fn interactive_guard_config(&self) -> InteractiveGuardConfig {
        self.env.guard
    }

    /// The last guard measurement (diagnostics / tests).
    pub fn last_interactive_guard(&self) -> InteractiveGuardDecision {
        self.last_guard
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
            let (rendered, generated, presented) = self.frames();
            return format!(
                "AMD FG: ready provider='{provider}' (id={id}) display={}x{} maxRender={}x{} \
                 fmt={}(dxgi={}) flags=0x{:x} frameID={} rendered={rendered} generated={generated} \
                 presented={presented} appPresents={} prepareOk={} prepareFail={} enabled={} \
                 active={} interpolation={} guard={}",
                context.display.0,
                context.display.1,
                context.max_render.0,
                context.max_render.1,
                context.back_buffer_format,
                context.dxgi_format,
                context.flags,
                self.frame_id,
                self.app_presents,
                self.prepare_ok,
                self.prepare_fail,
                u8::from(self.effective_enabled()),
                u8::from(self.is_active()),
                if self.interpolation_enabled {
                    "on"
                } else {
                    "off"
                },
                self.guard_state_text(),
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
        let (rendered, generated, presented) = self.frames();
        let uplift = if rendered > 0 {
            presented as f64 / rendered as f64
        } else {
            0.0
        };
        format!(
            "stats: rendered={} generated={} presented={} appPresents={} frameID={} prepareOk={} \
             prepareFail={} uplift={uplift:.2}x hudRouteCfg={} gatePx={:.1} interpolation={} \
             guard={} guardRotDeg={:.3} guardTransBlocks={:.3}",
            rendered,
            generated,
            presented,
            self.app_presents,
            self.frame_id,
            self.prepare_ok,
            self.prepare_fail,
            hud::route_name(hud::route_from_env(
                std::env::var("DX12_FG_HUD").ok().as_deref()
            )),
            self.interp_gate_px(),
            if self.interpolation_enabled {
                "on"
            } else {
                "off"
            },
            self.guard_state_text(),
            self.last_guard.rotation_deg,
            self.last_guard.translation_blocks
        )
    }

    /// Quiesce and destroy the Frame Generation pair; the runtime DLL stays loaded (never
    /// `FreeLibrary`).
    ///
    /// This is the single teardown path for shutdown, a swapchain recreate and any caller that
    /// must release the pair. It executes [`QuiesceStep`] in the documented AMD order:
    ///
    /// 1. `ffxConfigure(FG ctx)`: `frameGenerationEnabled=false`, **both** callbacks unregistered,
    ///    `HUDLessColor` empty, the current proxy swapchain and the last accepted `frameID`. The SDK
    ///    documents that this call waits for the proxy swapchain's interpolation and UI-composition
    ///    work to complete (`frame-interpolation-api.md` "Shutdown";
    ///    `fsrapirendermodule.cpp:1433-1440` disables before `:1448` destroys).
    /// 2. Clear the callback atomics: after this point no provider callback can dispatch into a
    ///    context that is about to be destroyed. **Never after the destroy** — that leaves a window
    ///    in which a late present callback touches freed provider state.
    /// 3. `ffxDispatch(WaitForPresents)` on the swapchain context: the explicit DX12 flush.
    /// 4. `ffxDestroyContext(FG)`.
    /// 5. `ffxDestroyContext(swapchain)`.
    /// 6. Drop the owned `IDXGISwapChain4` reference (release COM) after the context created it.
    ///
    /// A missing flush is the documented `EXECUTION ERROR #921:
    /// OBJECT_DELETED_WHILE_STILL_IN_USE` inside `ffxDestroyContext`; a race on the proxy swapchain
    /// is the documented infinite wait in the `Dx12CommandPool` destructor. A live caller must
    /// still be at a GPU-idle point for its **own** queue (the oracle's `deviceWaitIdle` in
    /// `amdFgShutdown:1941-1943`); FFX's internal queues are what steps 1-3 drain.
    ///
    /// Returns `true` when the two fallible steps (the disable configure and the explicit
    /// `WaitForPresents`) succeeded. `ffxDestroyContext`'s own status is logged by the loader and
    /// does not change the flag. An idle runtime returns `true` with an empty
    /// [`Self::last_quiesce_steps`].
    pub fn quiesce(&mut self) -> bool {
        self.quiesce_scoped(QuiesceScope::Pair)
    }

    /// The steps the last [`Self::quiesce`] executed, in order (empty when nothing was live).
    ///
    /// The probe asserts the AMD teardown order from this instead of parsing log text.
    pub fn last_quiesce_steps(&self) -> &[QuiesceStep] {
        &self.quiesce_log
    }

    /// Destroy both contexts and the owned swapchain. Kept as the public teardown entry point the
    /// call sites already use; it is [`Self::quiesce`] with the full documented order.
    pub fn shutdown(&mut self) {
        self.quiesce();
    }

    /// Quiesce and destroy only the FG context, leaving the live FrameInterpolation swapchain
    /// context, its interpolation-texture query and the COM swapchain attached.
    ///
    /// `ensure_context` uses this before a size/format recreate: the caller still presents through
    /// the same proxy swapchain, so destroying it here would free the object under the surface. The
    /// full [`Self::quiesce`] is used whenever a new proxy swapchain is created.
    fn quiesce_fg_context(&mut self) -> bool {
        self.quiesce_scoped(QuiesceScope::FrameGenerationOnly)
    }

    /// Execute [`quiesce_plan`] verbatim and record what ran.
    fn quiesce_scoped(&mut self, scope: QuiesceScope) -> bool {
        let plan = quiesce_plan(self.context.is_some(), self.swapchain.is_some(), scope);
        self.quiesce_log.clear();
        let mut clean = true;
        if !plan.is_empty() {
            let order = plan
                .iter()
                .map(|step| step.name())
                .collect::<Vec<_>>()
                .join(",");
            evidence(format!(
                "[dx12-fg] quiesce begin: scope={} fgContext={} fiSwapchain={} frameID={} \
                 order=[{order}]",
                scope.name(),
                u8::from(self.context.is_some()),
                u8::from(self.swapchain.is_some()),
                self.last_configured_id
            ));
            for step in plan {
                self.quiesce_log.push(step);
                match step {
                    QuiesceStep::DisableFrameGeneration => {
                        clean &= self.disable_frame_generation();
                    }
                    QuiesceStep::ClearCallbacks => {
                        if scope == QuiesceScope::Pair {
                            self.callback.clear();
                        } else {
                            self.callback.clear_fg();
                        }
                        evidence(
                            "[dx12-fg] quiesce: callback state cleared before any destroy \
                             (no frame-generation callback can dispatch past this point)",
                        );
                    }
                    QuiesceStep::WaitForPresents => {
                        clean &= self.drain_presents();
                    }
                    QuiesceStep::DestroyFrameGenerationContext => self.destroy_context(),
                    QuiesceStep::DestroySwapChainContext => self.destroy_swapchain_context(),
                    QuiesceStep::ReleaseSwapChain => self.release_swapchain(),
                }
            }
        }
        self.reset_after_teardown(scope);
        if !self.quiesce_log.is_empty() {
            let executed = self
                .quiesce_log
                .iter()
                .map(|step| step.name())
                .collect::<Vec<_>>()
                .join(",");
            evidence(format!(
                "[dx12-fg] quiesce done: scope={} clean={} executed=[{executed}]",
                scope.name(),
                u8::from(clean)
            ));
        }
        clean
    }

    /// Step 1 of [`Self::quiesce`]: the documented pre-destroy disable.
    ///
    /// `ffxConfigure` with `frameGenerationEnabled=false` and both callbacks unregistered. AMD
    /// documents that this call internally waits for the proxy swapchain's interpolation and UI
    /// composition GPU work; the explicit `WaitForPresents` step is the second, independent flush.
    fn disable_frame_generation(&self) -> bool {
        let Some(context) = self.context.as_ref() else {
            return true;
        };
        let Some(library) = self.library.as_ref() else {
            evidence(
                "[dx12-fg] quiesce: no FFX library loaded; cannot issue the disable configure \
                 (the explicit WaitForPresents below is the remaining flush)",
            );
            return false;
        };
        let swapchain = self.swapchain.as_ref().map_or(ptr::null_mut(), |state| {
            Interface::as_raw(state.swapchain.raw())
        });
        let display = context.display;
        let configure = ConfigureDescFrameGeneration {
            header: FfxApiHeader {
                r#type: FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION,
                next: ptr::null_mut(),
            },
            swapchain,
            present_callback: None,
            present_callback_user_context: ptr::null_mut(),
            frame_generation_callback: None,
            frame_generation_callback_user_context: ptr::null_mut(),
            frame_generation_enabled: 0,
            allow_async_workloads: u8::from(
                context.flags & FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT != 0,
            ),
            hud_less_color: FfxApiResource::default(),
            flags: 0,
            only_present_generated: 0,
            generation_rect: FfxApiRect2D {
                left: 0,
                top: 0,
                width: display.0 as i32,
                height: display.1 as i32,
            },
            // The last frameID the provider accepted for this context; the disable is not a frame.
            frame_id: self.last_configured_id,
        };
        match library.configure(context.context, &configure.header) {
            Ok(()) => {
                evidence(format!(
                    "[dx12-fg] quiesce: configure frameGenerationEnabled=false callbacks=null \
                     HUDLessColor=empty swapchain={} frameID={} -> OK (waits for proxy presents)",
                    if swapchain.is_null() {
                        "none".to_owned()
                    } else {
                        format!("{swapchain:p}")
                    },
                    self.last_configured_id
                ));
                true
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-fg] quiesce: disable configure FAILED: {error}; the explicit \
                     WaitForPresents below is the remaining flush"
                ));
                false
            }
        }
    }

    /// Reset the per-context lifecycle fields after a teardown. The library stays loaded and the
    /// config latch stays Java-owned.
    fn reset_after_teardown(&mut self, scope: QuiesceScope) {
        self.provider = None;
        self.frame_id = 0;
        self.last_configured_id = 0;
        self.last_prepare = None;
        self.needs_reset = true;
        self.interpolation_enabled = false;
        self.guard.reset();
        self.last_guard = InteractiveGuardDecision::default();
        self.guard_blocked = false;
        self.callback_missing_logged = false;
        self.last_status_log = None;
        if scope == QuiesceScope::Pair {
            // The FI swapchain (and the colour space applied to it) is gone; a recreate re-applies
            // it. `hdr_rejected` is a session latch and deliberately survives.
            self.color_space = None;
        }
    }

    /// `ffxDispatchDescFrameGenerationSwapChainWaitForPresentsDX12` on the swapchain context.
    ///
    /// Blocks until the FI swapchain's outstanding presents (and the present callbacks they
    /// trigger) are done. [`Self::quiesce`] calls it before destroying the contexts; probes call it
    /// to reach a quiescent counter snapshot. A provider error is logged and reported as `false`.
    pub fn drain_presents(&self) -> bool {
        let Some(state) = self.swapchain.as_ref() else {
            return false;
        };
        let Some(library) = self.library.as_ref() else {
            return false;
        };
        let descriptor = api::DispatchDescFrameGenerationSwapChainWaitForPresentsDx12 {
            header: FfxApiHeader {
                r#type:
                    api::FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_WAIT_FOR_PRESENTS_DX12,
                next: ptr::null_mut(),
            },
        };
        // SAFETY: the swapchain context is live and the descriptor is a fully initialised POD;
        // the shim catches a provider fault.
        let outcome = unsafe {
            crate::guarded::dispatch_guarded_raw(
                library.dispatch_pointer(),
                state.context,
                &descriptor.header,
            )
        };
        match outcome {
            Ok(()) => {
                evidence("[dx12-fg] WaitForPresents dispatch ok (safe teardown point)");
                true
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-fg] WaitForPresents dispatch: {error}; destroying the contexts anyway"
                ));
                false
            }
        }
    }

    fn destroy_context(&mut self) {
        let Some(state) = self.context.take() else {
            return;
        };
        evidence("[dx12-fg] DestroyContext(FG) begin");
        if let Some(library) = &self.library {
            let mut handle = state.context;
            library.destroy_context(&mut handle);
        }
        evidence("[dx12-fg] DestroyContext(FG) done");
    }

    /// Destroy the swapchain context but keep the owned `IDXGISwapChain4` reference alive for
    /// [`Self::release_swapchain`] (release COM is the last step).
    fn destroy_swapchain_context(&mut self) {
        let Some(state) = self.swapchain.as_mut() else {
            return;
        };
        if state.context.is_null() {
            return;
        }
        evidence("[dx12-fg] DestroyContext(swapchain) begin");
        let mut handle = state.context;
        if let Some(library) = &self.library {
            library.destroy_context(&mut handle);
        }
        state.context = handle;
        evidence("[dx12-fg] DestroyContext(swapchain) done");
    }

    /// Release the COM swapchain reference FFX transferred to us. The context is destroyed first
    /// (defensively checked here as well).
    fn release_swapchain(&mut self) {
        let Some(mut state) = self.swapchain.take() else {
            return;
        };
        if !state.context.is_null() {
            evidence(
                "[dx12-fg] quiesce: swapchain context was still live at release; destroying it \
                 before dropping the COM reference",
            );
            if let Some(library) = &self.library {
                library.destroy_context(&mut state.context);
            }
        }
        // The owned IDXGISwapChain4 reference is dropped *after* the context that created it.
        drop(state.swapchain);
        evidence("[dx12-fg] quiesce: FI swapchain COM reference released (release-com)");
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
    fn interpolation_gate_and_synthetic_capture_disable_generation() {
        let estimate = |p99: f32, valid: bool, h: u32| crate::motion::MotionEstimate {
            valid,
            max_px: p99 * 1.1,
            p99_px: p99,
            mean_px: p99 * 0.5,
            nearest_plane: 4.0,
            samples: 273,
            planes: 3,
            render_h: h,
        };
        // 48 px gate at 720p: 47 px interpolates, 48/64 blocks.
        assert!(interpolation_allowed(
            true,
            true,
            48.0,
            Some(estimate(47.0, true, 720)),
            false
        ));
        assert!(!interpolation_allowed(
            true,
            true,
            48.0,
            Some(estimate(48.0, true, 720)),
            false
        ));
        // The gate scales with render height (964p -> ~64 px).
        assert!(interpolation_allowed(
            true,
            true,
            48.0,
            Some(estimate(63.0, true, 964)),
            false
        ));
        assert!(!interpolation_allowed(
            true,
            true,
            48.0,
            Some(estimate(65.0, true, 964)),
            false
        ));
        // Synthetic / invalid / missing capture or callbacks are never safe to interpolate.
        assert!(!interpolation_allowed(
            true,
            true,
            0.0,
            Some(estimate(0.0, true, 720)),
            true
        ));
        assert!(!interpolation_allowed(
            true,
            true,
            0.0,
            Some(estimate(0.0, false, 720)),
            false
        ));
        assert!(!interpolation_allowed(false, true, 0.0, None, false));
        assert!(!interpolation_allowed(true, false, 0.0, None, false));
        // Gate 0 disables only the threshold check, not safety checks.
        assert!(interpolation_allowed(
            true,
            true,
            0.0,
            Some(estimate(900.0, true, 720)),
            false
        ));
    }

    fn test_camera_orientation(yaw_deg: f32) -> CameraOrientation {
        let angle = yaw_deg.to_radians();
        let (sin, cos) = angle.sin_cos();
        CameraOrientation::from_basis([cos, 0.0, -sin], [0.0, 1.0, 0.0], [sin, 0.0, cos])
            .expect("rotated cardinal axes are orthonormal")
    }

    #[test]
    fn interactive_guard_defaults_on_with_env_opt_out_and_bounded_thresholds() {
        assert!(interactive_guard_enabled(None), "guard is on by default");
        assert!(interactive_guard_enabled(Some("1")));
        assert!(interactive_guard_enabled(Some("true")));
        assert!(interactive_guard_enabled(Some(" ")));
        assert!(!interactive_guard_enabled(Some("0")));
        assert!(!interactive_guard_enabled(Some("false")));
        assert!(!interactive_guard_enabled(Some("off")));
        assert!(!interactive_guard_enabled(Some("No")));

        let defaults = InteractiveGuardConfig::default();
        assert!(defaults.enabled);
        assert_eq!(
            defaults.max_rotation_deg,
            DEFAULT_INTERACTIVE_GUARD_ANGLE_DEG
        );
        assert_eq!(
            defaults.max_translation_blocks,
            DEFAULT_INTERACTIVE_GUARD_TRANSLATE_BLOCKS
        );
        assert_eq!(
            defaults.settle_frames,
            DEFAULT_INTERACTIVE_GUARD_SETTLE_FRAMES
        );
        assert_eq!(defaults.sanitized(), defaults);

        let repaired = InteractiveGuardConfig {
            enabled: true,
            max_rotation_deg: -1.0,
            max_translation_blocks: f32::NAN,
            settle_frames: 0,
        }
        .sanitized();
        assert_eq!(repaired.max_rotation_deg, defaults.max_rotation_deg);
        assert_eq!(
            repaired.max_translation_blocks,
            defaults.max_translation_blocks
        );
        assert_eq!(repaired.settle_frames, 1);

        let clamped = InteractiveGuardConfig {
            enabled: true,
            max_rotation_deg: 900.0,
            max_translation_blocks: 900.0,
            settle_frames: 900,
        }
        .sanitized();
        assert_eq!(clamped.max_rotation_deg, 45.0);
        assert_eq!(clamped.max_translation_blocks, 16.0);
        assert_eq!(clamped.settle_frames, MAX_INTERACTIVE_GUARD_SETTLE_FRAMES);
    }

    #[test]
    fn interactive_guard_suspends_interpolation_on_rotation_and_translation() {
        let config = InteractiveGuardConfig::default();
        let base = test_camera_orientation(0.0);
        let turned = test_camera_orientation(1.0);
        let mut guard = InteractiveGuardState::default();

        // First frame establishes the reference; no previous pair exists, so it is not blocked.
        let first = guard.observe(config, Some(base), [1.0, 2.0, 3.0], false);
        assert!(!first.measured && !first.moving);
        assert!(first.interpolation_allowed);

        // Settle window: the first still frame's previous frame was the reference frame, so wait
        // for two consecutive still frames before enabling interpolation.
        let still_one = guard.observe(config, Some(base), [1.0, 2.0, 3.0], false);
        assert!(still_one.measured && !still_one.moving);
        assert_eq!(still_one.still_frames, 1);
        assert!(!still_one.interpolation_allowed);
        assert_eq!(still_one.rotation_deg, 0.0);
        let still_two = guard.observe(config, Some(base), [1.0, 2.0, 3.0], false);
        assert_eq!(still_two.still_frames, 2);
        assert!(still_two.interpolation_allowed);

        // Motion below both thresholds still counts as still.
        let subpixel = guard.observe(config, Some(base), [1.001, 2.0, 3.0], false);
        assert!(subpixel.measured && !subpixel.moving);
        assert!(subpixel.interpolation_allowed);
        assert!((subpixel.translation_blocks - 0.001).abs() < 1e-5);

        // One degree of rotation suspends interpolation immediately and clears the settle count.
        let rotated = guard.observe(config, Some(turned), [1.0, 2.0, 3.0], false);
        assert!(rotated.measured && rotated.moving);
        assert!(!rotated.interpolation_allowed);
        assert!((rotated.rotation_deg - 1.0).abs() < 1e-3);
        assert_eq!(rotated.still_frames, 0);

        // Returning to still needs the settle window again.
        let settle_one = guard.observe(config, Some(turned), [1.0, 2.0, 3.0], false);
        assert!(settle_one.measured && !settle_one.moving);
        assert_eq!(settle_one.still_frames, 1);
        assert!(!settle_one.interpolation_allowed);
        let settle_two = guard.observe(config, Some(turned), [1.0, 2.0, 3.0], false);
        assert_eq!(settle_two.still_frames, 2);
        assert!(settle_two.interpolation_allowed);

        // Translation above 0.01 blocks suspends interpolation even with an unchanged orientation.
        let translated = guard.observe(config, Some(turned), [1.02, 2.0, 3.0], false);
        assert!(translated.measured && translated.moving);
        assert!(!translated.interpolation_allowed);
        assert!((translated.translation_blocks - 0.02).abs() < 1e-5);
        assert_eq!(translated.still_frames, 0);

        // A reset frame is handed to FFX's own reset path and is not blocked by stale history;
        // the settle window restarts on the following frame.
        let reset = guard.observe(config, Some(base), [1.0, 2.0, 3.0], true);
        assert!(!reset.measured && !reset.moving && reset.interpolation_allowed);
        let after_reset_one = guard.observe(config, Some(base), [1.0, 2.0, 3.0], false);
        assert!(after_reset_one.measured && !after_reset_one.moving);
        assert_eq!(after_reset_one.still_frames, 1);
        assert!(!after_reset_one.interpolation_allowed);
        let after_reset_two = guard.observe(config, Some(base), [1.0, 2.0, 3.0], false);
        assert!(after_reset_two.interpolation_allowed);
    }

    #[test]
    fn interactive_guard_fails_closed_on_missing_pose_and_honours_opt_out() {
        let config = InteractiveGuardConfig::default();
        let mut guard = InteractiveGuardState::default();
        let missing = guard.observe(config, None, [0.0; 3], false);
        assert!(!missing.measured && !missing.moving);
        assert!(
            !missing.interpolation_allowed,
            "no pose cannot prove stillness"
        );

        // A degenerate basis never becomes a CameraOrientation, so it takes the missing-pose path.
        let degenerate = CameraOrientation::from_basis([0.0; 3], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        assert!(degenerate.is_none());
        let missing_again = guard.observe(config, degenerate, [0.0; 3], false);
        assert!(!missing_again.interpolation_allowed);

        let off = InteractiveGuardConfig {
            enabled: false,
            ..config
        };
        let bypassed = guard.observe(off, None, [f32::NAN, 0.0, 0.0], false);
        assert!(!bypassed.measured && !bypassed.moving);
        assert!(
            bypassed.interpolation_allowed,
            "DX12_FG_INTERACTIVE_GUARD=0 restores the pre-guard policy"
        );

        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        assert!(runtime.stats_line().contains("guard="));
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
    fn the_reset_ring_is_keyed_by_frame_id_like_the_oracle() {
        let context = CallbackContext::default();
        assert_eq!(context.lookup_reset(1), None, "no decision stored yet");
        context.store_reset(1, true);
        context.store_reset(2, false);
        assert_eq!(context.lookup_reset(1), Some(true));
        assert_eq!(context.lookup_reset(2), Some(false));
        // The slot for frame 1 is reused by frame 1 + RESET_RING; the old entry must be
        // recognised as stale instead of returning the previous decision.
        let wrapped = 1 + RESET_RING as u64;
        context.store_reset(wrapped, false);
        assert_eq!(context.lookup_reset(1), None, "stale slot is invalidated");
        assert_eq!(context.lookup_reset(wrapped), Some(false));
        // Ring neighbours are untouched.
        assert_eq!(context.lookup_reset(2), Some(false));
    }

    #[test]
    fn the_callback_context_tracks_attachment_and_clears() {
        unsafe extern "system" fn dummy_query(
            _context: *mut api::FfxContext,
            _desc: *mut FfxApiHeader,
        ) -> u32 {
            api::FFX_API_RETURN_OK
        }
        unsafe extern "system" fn dummy_dispatch(
            _context: *mut api::FfxContext,
            _desc: *const FfxApiHeader,
        ) -> u32 {
            api::FFX_API_RETURN_OK
        }
        let context = CallbackContext::default();
        assert!(!context.is_ready(), "no pointers attached");
        let fake_context = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        context.set_swapchain(dummy_query, fake_context, 28);
        context.set_fg_context(dummy_dispatch, fake_context);
        assert!(context.is_ready());
        assert!(!context.hdr.load(Ordering::Acquire), "RGBA8 is SDR");
        context.set_swapchain(dummy_query, fake_context, 24);
        assert!(context.hdr.load(Ordering::Acquire), "R10G10B10A2 is HDR10");
        context.clear();
        assert!(!context.is_ready(), "shutdown detaches every pointer");
    }

    #[test]
    fn presented_is_rendered_plus_generated_and_app_presents_are_separate() {
        let mut runtime = FramegenRuntime::new();
        runtime.rendered = 5;
        runtime.callback.generated.store(3, Ordering::Release);
        assert_eq!(runtime.frames(), (5, 3, 8));
        runtime.note_presented();
        runtime.note_presented();
        assert_eq!(runtime.app_presents(), 2);
        assert_eq!(
            runtime.frames().2,
            8,
            "app presents must not inflate the presented-frame count"
        );
        assert!(!runtime.interpolation_enabled());
        assert!(
            !runtime.callback.is_ready(),
            "no swapchain/context attached"
        );
        assert!(!runtime.callback_ptr().is_null(), "boxed context is stable");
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

    /// A synthetic `ContextState`; the raw context is null and no library is loaded, so the
    /// executor runs every step the plan contains without calling into a provider. This is enough
    /// to prove the *sequence* (which step runs in which order) on the CPU; the real FFX calls are
    /// the GPU probes' job.
    fn synthetic_fg_context() -> ContextState {
        ContextState {
            context: ptr::null_mut(),
            display: (1280, 720),
            max_render: (1280, 720),
            back_buffer_format: FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
            dxgi_format: DEFAULT_BACK_BUFFER_FORMAT,
            flags: 0,
            _descs: Box::new(FgContextDescs {
                create: CreateContextDescFrameGeneration {
                    header: FfxApiHeader {
                        r#type: FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION,
                        next: ptr::null_mut(),
                    },
                    flags: 0,
                    display_size: FfxApiDimensions2D {
                        width: 1280,
                        height: 720,
                    },
                    max_render_size: FfxApiDimensions2D {
                        width: 1280,
                        height: 720,
                    },
                    back_buffer_format: FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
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
                    device: ptr::null_mut(),
                },
            }),
        }
    }

    #[test]
    fn the_quiesce_plan_is_the_documented_amd_shutdown_order() {
        use QuiesceStep::{
            ClearCallbacks, DestroyFrameGenerationContext, DestroySwapChainContext,
            DisableFrameGeneration, ReleaseSwapChain, WaitForPresents,
        };
        assert_eq!(
            quiesce_plan(true, true, QuiesceScope::Pair),
            vec![
                DisableFrameGeneration,
                ClearCallbacks,
                WaitForPresents,
                DestroyFrameGenerationContext,
                DestroySwapChainContext,
                ReleaseSwapChain,
            ],
            "configure-disable -> clear callbacks -> WaitForPresents -> destroy FG -> destroy \
             swapchain -> release COM"
        );
        assert_eq!(
            quiesce_plan(true, true, QuiesceScope::FrameGenerationOnly),
            vec![
                DisableFrameGeneration,
                ClearCallbacks,
                WaitForPresents,
                DestroyFrameGenerationContext,
            ],
            "an ensure_context recreate keeps the live swapchain context and COM object"
        );
        assert_eq!(
            quiesce_plan(false, true, QuiesceScope::Pair),
            vec![WaitForPresents, DestroySwapChainContext, ReleaseSwapChain],
            "a swapchain-only state still drains and releases"
        );
        assert_eq!(
            quiesce_plan(true, false, QuiesceScope::Pair),
            vec![
                DisableFrameGeneration,
                ClearCallbacks,
                DestroyFrameGenerationContext
            ],
            "a context without a swapchain still disables/clears/destroys"
        );
        assert!(quiesce_plan(false, false, QuiesceScope::Pair).is_empty());
        assert!(quiesce_plan(false, false, QuiesceScope::FrameGenerationOnly).is_empty());
    }

    #[test]
    fn the_quiesce_step_names_are_stable_for_evidence_and_probe_assertions() {
        assert_eq!(
            [
                QuiesceStep::DisableFrameGeneration.name(),
                QuiesceStep::ClearCallbacks.name(),
                QuiesceStep::WaitForPresents.name(),
                QuiesceStep::DestroyFrameGenerationContext.name(),
                QuiesceStep::DestroySwapChainContext.name(),
                QuiesceStep::ReleaseSwapChain.name(),
            ],
            [
                "configure-disable",
                "clear-callbacks",
                "wait-presents",
                "destroy-fg",
                "destroy-swapchain",
                "release-com",
            ]
        );
    }

    #[test]
    fn the_quiesce_order_clears_callbacks_before_destroy_and_releases_com_last() {
        for scope in [QuiesceScope::Pair, QuiesceScope::FrameGenerationOnly] {
            for (fg, swapchain) in [(true, true), (true, false), (false, true)] {
                let plan = quiesce_plan(fg, swapchain, scope);
                let position = |step: QuiesceStep| plan.iter().position(|item| *item == step);
                if let Some(clear) = position(QuiesceStep::ClearCallbacks) {
                    for destroy in [
                        QuiesceStep::DestroyFrameGenerationContext,
                        QuiesceStep::DestroySwapChainContext,
                    ] {
                        if let Some(destroy) = position(destroy) {
                            assert!(
                                clear < destroy,
                                "{scope:?} ({fg},{swapchain}) clears callbacks after a destroy: \
                                 {plan:?}"
                            );
                        }
                    }
                }
                if let Some(wait) = position(QuiesceStep::WaitForPresents) {
                    for destroy in [
                        QuiesceStep::DestroyFrameGenerationContext,
                        QuiesceStep::DestroySwapChainContext,
                    ] {
                        if let Some(destroy) = position(destroy) {
                            assert!(
                                wait < destroy,
                                "{scope:?} ({fg},{swapchain}) destroys before the flush: {plan:?}"
                            );
                        }
                    }
                }
                if let Some(release) = position(QuiesceStep::ReleaseSwapChain) {
                    assert_eq!(
                        release,
                        plan.len() - 1,
                        "release-com must be the final step: {plan:?}"
                    );
                    if let Some(destroy) = position(QuiesceStep::DestroySwapChainContext) {
                        assert!(destroy < release, "context destroy precedes COM release");
                    }
                }
            }
        }
    }

    #[test]
    fn quiesce_without_a_live_pair_is_a_clean_no_op_and_keeps_the_latch() {
        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        assert!(runtime.quiesce());
        assert!(
            runtime.last_quiesce_steps().is_empty(),
            "nothing was live, so no step ran"
        );
        assert!(!runtime.has_context());
        assert!(!runtime.has_swapchain());
        assert!(!runtime.is_active());
        assert!(
            runtime.effective_enabled(),
            "quiesce must not change Java's config latch"
        );
        // Idempotent: a second teardown at an already-quiescent point is another clean no-op.
        assert!(runtime.quiesce());
        assert!(runtime.last_quiesce_steps().is_empty());
        runtime.set_config(false);
        assert!(!runtime.effective_enabled());
        assert!(runtime.last_quiesce_steps().is_empty());
    }

    #[test]
    fn the_fg_only_quiesce_executes_the_plan_and_never_clears_after_destroy() {
        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        runtime.context = Some(synthetic_fg_context());
        assert!(runtime.has_context());
        let clean = runtime.quiesce_fg_context();
        assert!(
            !clean,
            "the synthetic context has no library, so the disable cannot be confirmed"
        );
        assert_eq!(
            runtime.last_quiesce_steps(),
            [
                QuiesceStep::DisableFrameGeneration,
                QuiesceStep::ClearCallbacks,
                QuiesceStep::DestroyFrameGenerationContext,
            ],
            "the executor runs exactly the plan it was given"
        );
        assert!(!runtime.has_context(), "the FG context was destroyed");
        let steps = runtime.last_quiesce_steps();
        let clear = steps
            .iter()
            .position(|step| *step == QuiesceStep::ClearCallbacks)
            .expect("the plan clears callbacks");
        let destroy = steps
            .iter()
            .position(|step| *step == QuiesceStep::DestroyFrameGenerationContext)
            .expect("the plan destroys the FG context");
        assert!(
            clear < destroy,
            "the callback clear must never follow the destroy: {steps:?}"
        );
    }

    #[test]
    fn turning_the_latch_off_quiesces_a_live_fg_context_through_the_shutdown_path() {
        let mut runtime = FramegenRuntime::new();
        runtime.set_config(true);
        runtime.context = Some(synthetic_fg_context());
        runtime.set_config(false);
        assert!(!runtime.effective_enabled());
        assert!(!runtime.has_context());
        assert_eq!(
            runtime.last_quiesce_steps(),
            [
                QuiesceStep::DisableFrameGeneration,
                QuiesceStep::ClearCallbacks,
                QuiesceStep::DestroyFrameGenerationContext,
            ],
            "amd_fg=0 goes through the same quiesce path as shutdown"
        );
    }

    #[test]
    fn the_fg_only_callback_clear_keeps_the_live_swapchain_pointers() {
        unsafe extern "system" fn dummy_query(
            _context: *mut api::FfxContext,
            _desc: *mut FfxApiHeader,
        ) -> u32 {
            api::FFX_API_RETURN_OK
        }
        unsafe extern "system" fn dummy_dispatch(
            _context: *mut api::FfxContext,
            _desc: *const FfxApiHeader,
        ) -> u32 {
            api::FFX_API_RETURN_OK
        }
        let context = CallbackContext::default();
        let fake = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        context.set_swapchain(dummy_query, fake, 28);
        context.set_fg_context(dummy_dispatch, fake);
        assert!(context.is_ready());
        context.clear_fg();
        assert!(
            !context.is_ready(),
            "the FG pointers are gone until the recreate re-attaches"
        );
        assert_ne!(
            context.query.load(Ordering::Acquire),
            0,
            "the live swapchain query must survive an FG-only quiesce"
        );
        assert_ne!(context.swapchain_context.load(Ordering::Acquire), 0);
        context.set_fg_context(dummy_dispatch, fake);
        assert!(
            context.is_ready(),
            "set_fg_context after the recreate restores readiness"
        );
        context.clear();
        assert!(!context.is_ready(), "the pair clear detaches every pointer");
        assert_eq!(context.query.load(Ordering::Acquire), 0);
        assert_eq!(context.swapchain_context.load(Ordering::Acquire), 0);
    }
}
