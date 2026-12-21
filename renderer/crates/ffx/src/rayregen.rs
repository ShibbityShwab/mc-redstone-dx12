//! Ray Regeneration — AMD FidelityFX Denoiser 1.2.1 (`denoisers/include/ffx_denoiser.h`).
//!
//! The frozen host (`native/src/fsr_ray_regeneration.cpp`) feeds the single-spp sun-visibility
//! mask through AMD's ML denoiser, either as:
//!
//! * `FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY` (the fallback): input is ray **hit distance**
//!   with `FP16_MAX` meaning fully exposed, output is visibility in `[0,1]`, and `angularRadius`
//!   sets the penumbra width;
//! * `FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE` (the shipped G-buffer route): input/output are RGBA16F
//!   radiance, resolved back to a visibility multiplier by a second compute pass. The default
//!   keeps the oracle-aligned albedo-modulated pair; `DX12_RT_COMPOSITE=1` selects the unmodulated
//!   AMD contract (the first-bounce albedo is only a separate guide, `denoising.md` 5.1.1).
//!
//! W5.6 lands the **live route**: the three prepare/resolve compute passes are build-time DXIL
//! artifacts in `redstone-shaders`, the runtime records prepare → SEH-guarded denoiser → resolve
//! on the game's open command list (legacy visibility when only the FSR4 capture exists, the
//! direct-diffuse/radiance contract when the shared G-buffer is ready), and the blocking radiance
//! readback feeds `dx12RtDenoiseRadianceStats`. The synthetic probes in this module and
//! `tests/rayregen*_gpu.rs` are the offscreen evidence; the in-game gate is the client command in
//! `renderer/docs/FFX.md` §8.6.
//!
//! # Honesty rules
//!
//! * A context only counts as ready when `ffxCreateContext` returned OK **and** the returned handle
//!   is non-null. [`RayRegenRuntime::is_active`] additionally requires the Java config to have
//!   enabled the feature; [`RayRegenRuntime::status_text`] never claims readiness without a context.
//! * Depth-aspect guides (`D32_FLOAT`, `D24_UNORM_S8_UINT`, …) are rejected in Rust **before** the
//!   FFX call: the provider access-violates on them (the known AV,
//!   `PORTING-MANIFEST-ffx.md` §7), and Rust cannot catch that outside the SEH shim.
//! * A synthetic probe destroys its own context before returning, so it cannot leave the live
//!   runtime claiming to be active.

#![allow(unsafe_code)] // D3D12 resource descriptors + the offscreen GPU probe.

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::{Duration, Instant};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::{
    CommandSync, Device, GpuFormat, ResourceUse, Texture, TextureDescription, TextureUsage,
};
use redstone_shaders::ShaderId;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RANGE, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
    D3D12_ROOT_SIGNATURE_DESC, D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_BYTECODE,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC_0,
    D3D12_SHADER_VISIBILITY_ALL, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV, D3D12_TEX2D_UAV,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_UAV_DIMENSION_TEXTURE2D,
    D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC_0,
    D3D12SerializeRootSignature, ID3D12CommandAllocator, ID3D12CommandList, ID3D12DescriptorHeap,
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
    ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::api::{
    self, DispatchDescDenoiser, DispatchDescDenoiserAmbientOcclusion,
    DispatchDescDenoiserDirectDiffuse, DispatchDescDenoiserDirectSpecular,
    DispatchDescDenoiserDominantLight, DispatchDescDenoiserIndirectDiffuse,
    DispatchDescDenoiserIndirectSpecular, DispatchDescDenoiserSpecularOcclusion,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER, FFX_API_DISPATCH_DESC_TYPE_DENOISER,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_SPECULAR,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_DIFFUSE,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION, FFX_API_EFFECT_ID_DENOISER,
    FFX_API_RESOURCE_STATE_COMPUTE_READ, FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
    FFX_API_RESOURCE_TYPE_TEXTURE2D, FFX_API_SURFACE_FORMAT_UNKNOWN,
    FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO, FFX_DENOISER_DISPATCH_RESET,
    FFX_DENOISER_ENABLE_DEBUGGING, FFX_DENOISER_ENABLE_VALIDATION,
    FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION, FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE,
    FFX_DENOISER_SIGNAL_DIRECT_SPECULAR, FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY,
    FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE, FFX_DENOISER_SIGNAL_INDIRECT_SPECULAR,
    FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION, FFX_DENOISER_VERSION, FfxApiDenoiserSignal,
    FfxApiDimensions2D, FfxApiFloatBounds, FfxApiFloatCoords2D, FfxApiFloatCoords3D, FfxApiHeader,
    FfxApiMatrix4x4, FfxApiResource, denoiser_version_text,
};
use crate::barrier::{record_transition, record_uav_barrier};
use crate::loader::{
    DenoiserContext, FfxLibrary, ProviderVersion, VersionInfo, provider_id_text, versions_text,
};
use crate::provider_tuning::{
    DenoiserKey, RrDefaults, RrTuning, apply_rr_tuning_with, query_rr_defaults_with,
};
use crate::{FfxError, guarded};

/// The sun's angular radius in radians: `0.00465` (`fsr_ray_regeneration.h:72`).
pub const DEFAULT_ANGULAR_RADIUS: f32 = 0.00465;
/// The default stochastic penumbra radius in render pixels (`fsr_ray_regeneration.h:98`).
pub const DEFAULT_PENUMBRA_PIXELS: f32 = 2.5;
/// The frozen host's synthesised albedo for the legacy visibility route.
pub const DEFAULT_DIFFUSE_ALBEDO: f32 = 0.25;
/// The frozen host's synthesised specular albedo for the legacy visibility route.
pub const DEFAULT_SPECULAR_ALBEDO: f32 = 0.04;
/// `d.linearDepthBounds = { 0.05f, 2048.0f }` (`fsr_ray_regeneration.cpp:2028-2029`).
pub const LINEAR_DEPTH_BOUNDS: FfxApiFloatBounds = FfxApiFloatBounds {
    min: 0.05,
    max: 2048.0,
};

/// Which standalone visibility contract the denoiser context is created with.
///
/// The shipped G-buffer route (`DIRECT_DIFFUSE`) is a *fourth* contract selected automatically by
/// the frozen host when the shared G-buffer exists; it is not exposed here until the G-buffer
/// guides/ABI land (next step).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RtDenoiseSignal {
    /// `FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION` (single-channel visibility).
    SpecularOcclusion,
    /// `FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION` (single-channel visibility).
    AmbientOcclusion,
    /// `FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY` (hit distance in, visibility out).
    #[default]
    DominantLight,
}

impl RtDenoiseSignal {
    /// The Java ordinal (`dx12RtDenoiseConfigure(enabled, signal, penumbraTenths)`):
    /// `0` specular occlusion, `1` ambient occlusion, `2` dominant light. Anything else is the
    /// frozen host's clamp to dominant light (`fsr_ray_regeneration.cpp:2413-2421`).
    #[must_use]
    pub const fn from_ordinal(raw: i32) -> Self {
        match raw {
            0 => Self::SpecularOcclusion,
            1 => Self::AmbientOcclusion,
            _ => Self::DominantLight,
        }
    }

    #[must_use]
    pub const fn ordinal(self) -> i32 {
        match self {
            Self::SpecularOcclusion => 0,
            Self::AmbientOcclusion => 1,
            Self::DominantLight => 2,
        }
    }

    /// The single `FFX_DENOISER_SIGNAL_*` flag the context is created with.
    #[must_use]
    pub const fn signal_flags(self) -> u32 {
        match self {
            Self::SpecularOcclusion => FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION,
            Self::AmbientOcclusion => FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION,
            Self::DominantLight => FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY,
        }
    }

    /// The frozen host's log spelling (`signalName`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SpecularOcclusion => "specular-occlusion",
            Self::AmbientOcclusion => "ambient-occlusion",
            Self::DominantLight => "dominant-light-visibility",
        }
    }

    /// Env spelling accepted by `DX12_RT_DENOISE_SIGNAL` (`specular|ao|dominant`).
    #[must_use]
    pub fn from_env(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "specular" | "specular-occlusion" => Some(Self::SpecularOcclusion),
            "ao" | "ambient" | "ambient-occlusion" => Some(Self::AmbientOcclusion),
            "dominant" | "dominant-light" | "dominant-light-visibility" => {
                Some(Self::DominantLight)
            }
            _ => None,
        }
    }
}

/// `RtDenoiseConfig` (`fsr_ray_regeneration.h:66-99`), restricted to the fields this milestone
/// dispatches. Direct-diffuse/G-buffer settings are not configurable until that route exists.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtDenoiseConfig {
    pub enabled: bool,
    pub signal: RtDenoiseSignal,
    pub angular_radius: f32,
    /// Stochastic disk radius applied to the binary mask by the prepare pass (render pixels).
    pub penumbra_pixels: f32,
    /// Direct-diffuse `resolve` gain (diagnostics only): `visibility = gain * denoisedRad /
    /// expectedLit`. The shipped value is exactly `1.0`; `DX12_RT_GBUF_RESOLVE_GAIN` can measure
    /// a residual scale bias without rebuilding (`fsr_ray_regeneration.h:83-88`).
    pub gbuf_resolve_gain: f32,
    /// Opt-in `DX12_RT_COMPOSITE`: the RR G-buffer prepare/resolve pair switches to AMD's
    /// unmodulated DIRECT_DIFFUSE contract (default **off** keeps the shipped albedo-modulated
    /// pair). Read from the shared environment switch once in [`Self::from_env`].
    pub rt_composite: bool,
    pub diffuse_albedo: f32,
    pub specular_albedo: f32,
}

impl Default for RtDenoiseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            signal: RtDenoiseSignal::DominantLight,
            angular_radius: DEFAULT_ANGULAR_RADIUS,
            penumbra_pixels: DEFAULT_PENUMBRA_PIXELS,
            gbuf_resolve_gain: 1.0,
            rt_composite: false,
            diffuse_albedo: DEFAULT_DIFFUSE_ALBEDO,
            specular_albedo: DEFAULT_SPECULAR_ALBEDO,
        }
    }
}

impl RtDenoiseConfig {
    /// Read the frozen host's startup overrides (`fsr_ray_regeneration.cpp:63-120`).
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Ok(value) = std::env::var("DX12_RT_DENOISE_SIGNAL") {
            if let Some(signal) = RtDenoiseSignal::from_env(&value) {
                config.signal = signal;
            }
        }
        if let Ok(value) = std::env::var("DX12_RT_DENOISE_ANGULAR_RADIUS") {
            if let Ok(radius) = value.trim().parse::<f32>() {
                if radius.is_finite() && radius > 0.0 {
                    config.angular_radius = radius;
                }
            }
        }
        if let Ok(value) = std::env::var("DX12_RT_DENOISE_PENUMBRA") {
            if let Ok(pixels) = value.trim().parse::<f32>() {
                if pixels.is_finite() && pixels >= 0.0 {
                    config.penumbra_pixels = pixels;
                }
            }
        }
        if let Ok(value) = std::env::var("DX12_RT_GBUF_RESOLVE_GAIN") {
            if let Ok(gain) = value.trim().parse::<f32>() {
                if gain.is_finite() && gain > 0.0 {
                    config.gbuf_resolve_gain = gain;
                }
            }
        }
        config.rt_composite = redstone_shaders::options::rt_composite_enabled();
        config
    }

    /// Clamp exactly like the frozen host: unknown signal → dominant, non-positive radius → the
    /// sun, negative penumbra → the shipped 2.5 px (`fsr_ray_regeneration.cpp:2413-2424`).
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            signal: self.signal,
            angular_radius: if self.angular_radius.is_finite() && self.angular_radius > 0.0 {
                self.angular_radius
            } else {
                DEFAULT_ANGULAR_RADIUS
            },
            penumbra_pixels: if self.penumbra_pixels.is_finite() && self.penumbra_pixels >= 0.0 {
                self.penumbra_pixels
            } else {
                DEFAULT_PENUMBRA_PIXELS
            },
            gbuf_resolve_gain: if self.gbuf_resolve_gain.is_finite() && self.gbuf_resolve_gain > 0.0
            {
                self.gbuf_resolve_gain
            } else {
                1.0
            },
            rt_composite: self.rt_composite,
            diffuse_albedo: if self.diffuse_albedo.is_finite() && self.diffuse_albedo > 0.0 {
                self.diffuse_albedo
            } else {
                DEFAULT_DIFFUSE_ALBEDO
            },
            specular_albedo: if self.specular_albedo.is_finite() && self.specular_albedo > 0.0 {
                self.specular_albedo
            } else {
                DEFAULT_SPECULAR_ALBEDO
            },
        }
    }

    /// `penumbraTenths` → render pixels (the Java ABI carries tenths of a pixel).
    #[must_use]
    pub fn penumbra_pixels_from_tenths(tenths: i32) -> f32 {
        if tenths <= 0 {
            0.0
        } else {
            tenths as f32 / 10.0
        }
    }

    /// Render pixels → the Java ABI's tenths (rounded, non-negative).
    #[must_use]
    pub fn penumbra_tenths(self) -> i32 {
        if self.penumbra_pixels <= 0.0 {
            0
        } else {
            (self.penumbra_pixels * 10.0).round() as i32
        }
    }
}

/// The per-frame camera/light block the denoiser descriptor needs (`RtDenoiseCamera`,
/// `fsr_ray_regeneration.h:104-115`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtDenoiseCamera {
    /// World → view, row-major (the SDK's direct byte copy of a column-major JOML matrix).
    pub view: FfxApiMatrix4x4,
    /// View → clip (unjittered), row-major.
    pub projection: FfxApiMatrix4x4,
    /// World → clip for the current frame; the legacy prepare pass rebuilds world positions from
    /// the reversed-Z depth with it. Stored as the raw 16 floats (JOML column-major order), which
    /// is exactly the byte copy the frozen host makes into its `row_major` cbuffer.
    pub view_proj: FfxApiMatrix4x4,
    /// Clip → world for the current frame (raw 16-float order, see [`Self::view_proj`]).
    pub inv_view_proj: FfxApiMatrix4x4,
    /// World → clip for the previous frame (raw 16-float order, see [`Self::view_proj`]).
    pub prev_view_proj: FfxApiMatrix4x4,
    /// World-space camera position.
    pub position: [f32; 3],
    /// Direction from the light source to the target (`-sunDir`); drives the penumbra cone.
    pub light_direction: [f32; 3],
}

impl Default for RtDenoiseCamera {
    fn default() -> Self {
        Self {
            view: FfxApiMatrix4x4::identity(),
            projection: FfxApiMatrix4x4::identity(),
            view_proj: FfxApiMatrix4x4::identity(),
            inv_view_proj: FfxApiMatrix4x4::identity(),
            prev_view_proj: FfxApiMatrix4x4::identity(),
            position: [0.0; 3],
            light_direction: [0.0, -1.0, 0.0],
        }
    }
}

impl RtDenoiseCamera {
    /// Build from 16-float row-major matrices (the FFX convention) and sanitize non-finite values.
    #[must_use]
    pub fn new(
        view_row_major: [f32; 16],
        projection_row_major: [f32; 16],
        position: [f32; 3],
        light_direction: [f32; 3],
    ) -> Self {
        let finite = |values: &[f32; 16]| values.iter().all(|value| value.is_finite());
        let position = if position.iter().all(|value| value.is_finite()) {
            position
        } else {
            [0.0; 3]
        };
        let light = if light_direction.iter().all(|value| value.is_finite())
            && light_direction.iter().any(|value| value.abs() > 1e-6)
        {
            light_direction
        } else {
            [0.0, -1.0, 0.0]
        };
        Self {
            view: if finite(&view_row_major) {
                FfxApiMatrix4x4::from_row_major(&view_row_major)
            } else {
                FfxApiMatrix4x4::identity()
            },
            projection: if finite(&projection_row_major) {
                FfxApiMatrix4x4::from_row_major(&projection_row_major)
            } else {
                FfxApiMatrix4x4::identity()
            },
            view_proj: FfxApiMatrix4x4::identity(),
            inv_view_proj: FfxApiMatrix4x4::identity(),
            prev_view_proj: FfxApiMatrix4x4::identity(),
            position,
            light_direction: light,
        }
    }

    /// Attach the three camera-history matrices the legacy prepare pass needs. Non-finite input
    /// falls back to identity (the prepare pass then produces a flat guide rather than NaNs).
    #[must_use]
    pub fn with_history(
        mut self,
        view_proj: [f32; 16],
        inv_view_proj: [f32; 16],
        prev_view_proj: [f32; 16],
    ) -> Self {
        let finite = |values: &[f32; 16]| values.iter().all(|value| value.is_finite());
        if finite(&view_proj) {
            self.view_proj = FfxApiMatrix4x4::from_row_major(&view_proj);
        }
        if finite(&inv_view_proj) {
            self.inv_view_proj = FfxApiMatrix4x4::from_row_major(&inv_view_proj);
        }
        if finite(&prev_view_proj) {
            self.prev_view_proj = FfxApiMatrix4x4::from_row_major(&prev_view_proj);
        }
        self
    }
}

/// The resources one denoise dispatch binds.
///
/// The caller owns state transitions: every guide must already be in
/// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE` (the FFX descriptor says `COMPUTE_READ`) and
/// `output` in `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`. The frozen host performs the same
/// transitions in its prepare step (`fsr_ray_regeneration.cpp:1833-1868`).
pub struct RtDenoiseInputs<'a> {
    pub command_list: &'a ID3D12GraphicsCommandList,
    /// R32_FLOAT signed linear view depth; **never** a D32/D24 resource (see module docs).
    pub linear_depth: &'a ID3D12Resource,
    /// RGBA16F: `RG` UV-space motion (`PreviousUV - CurrentUV`), `B` linear depth delta.
    pub motion_vectors: &'a ID3D12Resource,
    /// RGBA16F: octahedral normal in `RG`, roughness in `B`, material in `A`.
    pub normals: &'a ID3D12Resource,
    /// RGBA16F: `sqrt(diffuse albedo)` by default (identity with `NON_ENCODED_ALBEDO`).
    pub diffuse_albedo: &'a ID3D12Resource,
    /// RGBA16F: `sqrt(specular albedo)`.
    pub specular_albedo: &'a ID3D12Resource,
    /// R16_FLOAT noisy signal: ray hit distance (`FP16_MAX` = exposed) for dominant light.
    pub signal: &'a ID3D12Resource,
    /// R16_FLOAT denoised visibility output (UAV).
    pub output: &'a ID3D12Resource,
    pub render_size: (u32, u32),
    pub camera: RtDenoiseCamera,
    pub jitter: (f32, f32),
    /// Request a temporal-history reset on this dispatch (history is also reset after a config
    /// change or a context create).
    pub reset: bool,
}

/// The last dispatch's shape, for evidence lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DispatchStats {
    pub millis: f64,
    pub frame_index: u32,
    pub reset: bool,
    pub dispatches: u64,
}

/// Ray Regeneration provider/context/config state machine.
///
/// The runtime owns one denoiser context per signal set and max render size, exactly like the
/// frozen host's `gContext`/`gContextSignalFlags` pair. It never creates a context implicitly from
/// `status_text`, and it latches a failed load/create so a missing DLL is one log line, not a
/// per-frame retry.
pub struct RayRegenRuntime {
    config: RtDenoiseConfig,
    /// Environment-selected Ray Regeneration key/value overrides, read once in [`Self::new`].
    tuning: RrTuning,
    /// True when the requested overrides differ from what the current context received.
    tuning_pending: bool,
    /// Summary of the overrides applied to the current context, or `None` when no context exists.
    tuning_applied: Option<String>,
    /// Provider defaults queried after the current context was created; cleared on shutdown.
    rr_defaults: Option<RrDefaults>,
    config_explicit: bool,
    library: Option<FfxLibrary>,
    load_error: Option<String>,
    context: Option<DenoiserContext>,
    create_error: Option<String>,
    disabled: Option<String>,
    versions: Vec<VersionInfo>,
    versions_logged: bool,
    provider: Option<ProviderVersion>,
    needs_reset: bool,
    frame_index: u32,
    dispatches: u64,
    last_dispatch_log: Option<String>,
    last_synthetic: Option<String>,
    previous_position: Option<[f32; 3]>,
    /// Live prepare/resolve resources, one entry per (route, size) ever used. Old entries stay
    /// alive so a resize never frees a texture a command list in flight may still reference.
    live: Vec<LiveState>,
    /// The last live dispatch's resources, for the blocking radiance readback.
    last_live: Option<LastLiveDispatch>,
    /// Last live `(width, height)`/route, so a resize or mode change resets the temporal history.
    last_live_size: Option<(u32, u32)>,
    last_live_route: Option<LiveRoute>,
    /// Last four-signal path-trace dispatch size, so a resize (or skipped frame after one)
    /// cannot silently reuse history from an incompatible render target.
    last_path_trace_size: Option<(u32, u32)>,
    /// Bit 0/1: the path-primary/raster path-trace RR guide source has already produced its
    /// one-shot `RR guides=...` evidence line.
    path_trace_guide_source_logged: u8,
}

impl Default for RayRegenRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl RayRegenRuntime {
    pub fn new() -> Self {
        let config = RtDenoiseConfig::from_env();
        let (tuning, tuning_warnings) = RrTuning::from_env();
        for warning in &tuning_warnings {
            evidence(format!("[rt-denoise] tuning: {warning}"));
        }
        if !tuning.is_empty() {
            evidence(format!(
                "[rt-denoise] tuning requested (opt-in): {}",
                tuning.summary()
            ));
        }
        evidence(format!(
            "[rt-denoise] config defaults: enabled={} legacy-signal={} angularRadius={:.5} rad \
             penumbra={:.1}px rt-composite={} (env \
             DX12_RT_DENOISE_SIGNAL/ANGULAR_RADIUS/PENUMBRA override; DX12_RT_COMPOSITE=1 \
             selects the unmodulated RR direct-diffuse contract)",
            u8::from(config.enabled),
            config.signal.name(),
            config.angular_radius,
            config.penumbra_pixels,
            if config.rt_composite { "OPT-IN" } else { "off" },
        ));
        Self {
            config,
            tuning,
            tuning_pending: false,
            tuning_applied: None,
            rr_defaults: None,
            config_explicit: false,
            library: None,
            load_error: None,
            context: None,
            create_error: None,
            disabled: None,
            versions: Vec::new(),
            versions_logged: false,
            provider: None,
            needs_reset: true,
            frame_index: 0,
            dispatches: 0,
            last_dispatch_log: None,
            last_synthetic: None,
            previous_position: None,
            live: Vec::new(),
            last_live: None,
            last_live_size: None,
            last_live_route: None,
            last_path_trace_size: None,
            path_trace_guide_source_logged: 0,
        }
    }

    #[must_use]
    pub fn config(&self) -> RtDenoiseConfig {
        self.config
    }

    /// `rtDenoiseIsActive`: the config enabled the feature **and** a context exists.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.config.enabled && self.context.is_some() && self.disabled.is_none()
    }

    /// A context exists (the provider was created for the current signal set).
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.context.is_some()
    }

    #[must_use]
    pub fn provider(&self) -> Option<&ProviderVersion> {
        self.provider.as_ref()
    }

    /// The seven provider defaults queried for the current context, or `None` before a context
    /// exists / after it was destroyed.
    #[must_use]
    pub fn provider_defaults(&self) -> Option<&RrDefaults> {
        self.rr_defaults.as_ref()
    }

    /// Store or clear one Ray Regeneration provider tuning override pushed by Java
    /// (`dx12FfxSetProviderTuning`). `value = None` (JNI `NaN`) removes the override.
    ///
    /// The running provider context is left untouched: FFX contexts may have GPU work in flight
    /// and are recreated on resolution/signal changes, so the requested overrides are applied by
    /// [`Self::tune_new_context`] when a context is next created. An unchanged value is a no-op,
    /// and the default (no overrides) never calls `ffxConfigure`.
    pub fn set_provider_tuning(&mut self, key: i32, value: Option<f32>) -> Result<(), FfxError> {
        let key = DenoiserKey::from_index(key).ok_or_else(|| FfxError::Argument {
            message: format!(
                "RayRegen tuning key {key} is outside 0..={}",
                DenoiserKey::ALL.len() - 1
            ),
        })?;
        let changed = self.tuning.set_float(key, value)?;
        if changed {
            self.tuning_pending = true;
            evidence(format!(
                "[rt-denoise] tuning requested (applies when the provider context is next \
                 created): {}",
                self.tuning.summary()
            ));
        }
        Ok(())
    }

    /// Requested Ray Regeneration overrides, for honest status text and tests.
    #[must_use]
    pub fn provider_tuning(&self) -> &RrTuning {
        &self.tuning
    }

    #[must_use]
    pub fn versions(&self) -> &[VersionInfo] {
        &self.versions
    }

    #[must_use]
    pub fn dispatches(&self) -> u64 {
        self.dispatches
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.disabled
            .as_deref()
            .or(self.create_error.as_deref())
            .or(self.load_error.as_deref())
    }

    /// `dx12RtDenoiseConfigure`: clamp, remember the Java push, reset history on change.
    ///
    /// Returns whether anything changed (the frozen host logs only on change). A signal change
    /// makes the existing context unusable; the next [`Self::ensure_context`] reports
    /// `ContextRecreateRequired` so the caller can wait for GPU idle and shut the runtime down
    /// instead of destroying a context under an open command list.
    pub fn set_config(&mut self, enabled: bool, signal: i32, penumbra_tenths: i32) -> bool {
        let signal = RtDenoiseSignal::from_ordinal(signal);
        let penumbra = RtDenoiseConfig::penumbra_pixels_from_tenths(penumbra_tenths);
        let changed = !self.config_explicit
            || enabled != self.config.enabled
            || signal != self.config.signal
            || (penumbra - self.config.penumbra_pixels).abs() > f32::EPSILON;
        self.config.enabled = enabled;
        self.config.signal = signal;
        self.config.penumbra_pixels = penumbra;
        self.config_explicit = true;
        if changed {
            self.needs_reset = true;
            self.frame_index = 0;
            self.previous_position = None;
            evidence(format!(
                "[rt-denoise] config enabled={} legacy-fallback-signal={} penumbra={:.1}px \
                 angularRadius={:.5} rad (direct-diffuse is automatic when the shared G-buffer \
                 is ready; not ported yet)",
                u8::from(enabled),
                signal.name(),
                penumbra,
                self.config.angular_radius
            ));
            if self
                .context
                .as_ref()
                .is_some_and(|context| context.signal_flags != signal.signal_flags())
            {
                evidence(
                    "[rt-denoise] signal changed: the current context cannot serve it; caller must \
                     wait for device idle, shutdown the runtime, then dispatch again",
                );
            }
        }
        changed
    }

    /// Next dispatch carries `FFX_DENOISER_DISPATCH_RESET` and frame index 0.
    pub fn reset(&mut self) {
        self.needs_reset = true;
        self.frame_index = 0;
        self.previous_position = None;
    }

    /// Load the signed denoiser runtime and enumerate the versions the device reports.
    ///
    /// This is the provider/version evidence the milestone requires; it does not create a context.
    pub fn load(&mut self, device: &ID3D12Device) -> Result<(), FfxError> {
        if self.library.is_some() {
            return Ok(());
        }
        if let Some(reason) = self.disabled.clone() {
            return Err(FfxError::Disabled { reason });
        }
        if let Some(error) = self.load_error.clone() {
            evidence(format!(
                "[rt-denoise] runtime load already failed: {error}; not retrying"
            ));
            return Err(FfxError::NotLoaded);
        }
        match FfxLibrary::load_denoiser() {
            Ok(library) => {
                self.library = Some(library);
                self.log_versions_once(device);
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                evidence(format!("[rt-denoise] unavailable: {message}"));
                self.load_error = Some(message);
                Err(error)
            }
        }
    }

    fn log_versions_once(&mut self, device: &ID3D12Device) {
        if self.versions_logged {
            return;
        }
        self.versions_logged = true;
        // Keep the denoiser provider's own meassages in the file sink when the loader exposes
        // `ffxConfigure`; the frozen host does the same before creating the context.
        if let Some(library) = &self.library {
            if let Err(error) = library.configure_global_debug(FFX_API_EFFECT_ID_DENOISER) {
                evidence(format!(
                    "[rt-denoise] global debug configure failed: {error}"
                ));
            }
        }
        let Some(library) = self.library.as_ref() else {
            return;
        };
        match library.query_versions_for(FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER, device) {
            Ok(versions) if versions.is_empty() => {
                evidence("[rt-denoise] no denoiser versions reported for this device");
                self.versions = versions;
            }
            Ok(versions) => {
                evidence(format!(
                    "[rt-denoise] available denoiser versions ({}): {}",
                    versions.len(),
                    versions_text(&versions)
                ));
                self.versions = versions;
            }
            Err(error) => {
                evidence(format!(
                    "[rt-denoise] ffxQuery(GetVersions) failed: {error}"
                ));
            }
        }
    }

    /// Create the context when none exists; reuse it when it covers the size and signal set.
    ///
    /// A too-small context or a different signal set is `ContextRecreateRequired`: the caller must
    /// wait for the GPU to idle and call [`Self::shutdown`] first, exactly like the frozen host's
    /// `deviceWaitIdle` before `ffxDestroyContext` (`fsr_ray_regeneration.cpp:548-569`).
    pub fn ensure_context(
        &mut self,
        device: &ID3D12Device,
        max_render: (u32, u32),
    ) -> Result<bool, FfxError> {
        let signal_flags = self.config.signal.signal_flags();
        self.ensure_context_flags(device, max_render, signal_flags)
    }

    /// [`Self::ensure_context`] for an explicit signal set: the live route picks
    /// `DIRECT_DIFFUSE` when the shared G-buffer is available and the configured standalone
    /// signal otherwise. A different set on the live context is `ContextRecreateRequired`.
    pub(crate) fn ensure_context_flags(
        &mut self,
        device: &ID3D12Device,
        max_render: (u32, u32),
        signal_flags: u32,
    ) -> Result<bool, FfxError> {
        if max_render.0 == 0 || max_render.1 == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen: render size must be non-zero".to_owned(),
            });
        }
        if let Some(context) = &self.context {
            if context.covers(max_render) && context.signal_flags == signal_flags {
                return Ok(false);
            }
            let reason = format!(
                "context maxRender={}x{} signal=0x{:x} cannot serve render={}x{} signal=0x{:x}",
                context.max_render.0,
                context.max_render.1,
                context.signal_flags,
                max_render.0,
                max_render.1,
                signal_flags
            );
            evidence(format!(
                "[rt-denoise] recreate required: {reason}; caller must device-wait-idle first"
            ));
            return Err(FfxError::ContextRecreateRequired { reason });
        }
        if let Some(reason) = &self.disabled {
            return Err(FfxError::Disabled {
                reason: reason.clone(),
            });
        }
        self.load(device)?;
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
        let flags = denoiser_create_flags_from_env();
        evidence(format!(
            "[rt-denoise] creating context version={} maxRender={}x{} signal={}(0x{:x}) flags=0x{:x}",
            denoiser_version_text(FFX_DENOISER_VERSION),
            max_render.0,
            max_render.1,
            denoise_signal_name(signal_flags, self.config.signal),
            signal_flags,
            flags
        ));
        let started = Instant::now();
        let context = match library.create_denoiser_context(device, max_render, signal_flags, flags)
        {
            Ok(context) => context,
            Err(error) => {
                let message = error.to_string();
                evidence(format!(
                    "[rt-denoise] ffxCreateContext failed after {:.1} ms: {message} - \
                         denoiser disabled, raw composite stays in use",
                    started.elapsed().as_secs_f64() * 1000.0
                ));
                self.create_error = Some(message.clone());
                self.disabled = Some(message);
                return Err(error);
            }
        };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let context_raw = context.raw();
        // The denoiser provider returns OK from `ffxQuery(GetProviderVersion)` but never fills the
        // descriptor (the frozen host logged `'(null)' (id=0)` too, `dll-diag.log:8711760`).
        // `ffxQuery(GetVersions)` *does* report the provider, so use that as the honest evidence
        // and label the source instead of pretending the query worked.
        self.provider = match context.provider.clone() {
            Some(provider) if provider.id != 0 => {
                evidence(format!(
                    "[rt-denoise] provider='{}' id={} (GetProviderVersion)",
                    provider.name,
                    provider_id_text(provider.id)
                ));
                Some(provider)
            }
            _ => match self.versions.first() {
                Some(version) => {
                    evidence(format!(
                        "[rt-denoise] provider version from ffxQuery(GetVersions): '{}' id={} \
                         (GetProviderVersion returned no data; the frozen host logged '(null)' \
                         id=0 for the same provider)",
                        version.name,
                        provider_id_text(version.id)
                    ));
                    Some(ProviderVersion {
                        id: version.id,
                        name: version.name.clone(),
                    })
                }
                None => None,
            },
        };
        evidence(format!(
            "[rt-denoise] context created in {millis:.1} ms (signal={} maxRender={}x{})",
            denoise_signal_name(context.signal_flags, self.config.signal),
            context.max_render.0,
            context.max_render.1
        ));
        self.context = Some(context);
        self.create_error = None;
        self.needs_reset = true;
        self.frame_index = 0;
        self.previous_position = None;
        self.tune_new_context(context_raw);
        Ok(true)
    }

    /// Query and log all seven provider defaults on a freshly created context, then apply the
    /// opt-in `DX12_RR_*` overrides.
    ///
    /// The default query never changes provider state and runs once per created context (so both
    /// the single-signal and four-signal contexts report their own defaults). With no override
    /// variable set, no `ffxConfigure` call is made. A rejected override is logged with the
    /// provider error and leaves the denoiser running on its defaults.
    fn tune_new_context(&mut self, context: api::FfxContext) {
        let Some(library) = self.library.as_ref() else {
            evidence("[rt-denoise] tuning skipped: runtime library is not loaded");
            return;
        };
        let defaults =
            query_rr_defaults_with(|_, desc| library.query_context(context, &mut desc.header));
        evidence(format!(
            "[rt-denoise] provider defaults (ffxQuery GetDefaultKeyValue): {}",
            defaults.summary()
        ));
        let report = apply_rr_tuning_with(&self.tuning, |_, desc| {
            library.configure(context, &desc.header)
        });
        if report.attempted == 0 {
            evidence(
                "[rt-denoise] tuning: off (no DX12_RR_* key overrides; provider defaults kept)",
            );
            self.tuning_applied = Some("off (provider defaults kept)".to_owned());
        } else {
            evidence(format!("[rt-denoise] tuning applied: {}", report.summary()));
            self.tuning_applied = Some(report.summary());
        }
        self.tuning_pending = false;
        self.rr_defaults = Some(defaults);
    }

    /// One denoise dispatch through the SEH guard.
    ///
    /// The caller has already opened `inputs.command_list` and transitioned the resources. On
    /// success the denoised visibility is in `inputs.output`; a provider fault becomes
    /// [`FfxError::DispatchCrashed`] and disables the runtime for the process (the frozen host's
    /// failure contract).
    pub fn dispatch(
        &mut self,
        device: &ID3D12Device,
        inputs: &RtDenoiseInputs<'_>,
    ) -> Result<DispatchStats, FfxError> {
        if inputs.render_size.0 == 0 || inputs.render_size.1 == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen: zero render size".to_owned(),
            });
        }
        self.ensure_context(device, inputs.render_size)?;
        let context = self.context.as_ref().ok_or(FfxError::NotLoaded)?;
        let signal_flags = self.config.signal.signal_flags();
        if context.signal_flags != signal_flags {
            return Err(FfxError::ContextRecreateRequired {
                reason: "the denoiser context was created for a different signal set".to_owned(),
            });
        }
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;

        // Build the guide descriptors first: the depth-aspect guard must reject before any FFX
        // call (the provider AVs on a D32/D24 guide and Rust cannot catch it outside the shim).
        // SAFETY: every resource is a live caller-owned D3D12 resource for this call; the helper
        // does not retain the pointer and only reads GetDesc.
        let linear_depth = unsafe {
            guide_resource(
                "linearDepth",
                inputs.linear_depth,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let motion_vectors = unsafe {
            guide_resource(
                "motionVectors",
                inputs.motion_vectors,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let normals = unsafe {
            guide_resource(
                "normals",
                inputs.normals,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let diffuse_albedo = unsafe {
            guide_resource(
                "diffuseAlbedo",
                inputs.diffuse_albedo,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let specular_albedo = unsafe {
            guide_resource(
                "specularAlbedo",
                inputs.specular_albedo,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let signal_in = unsafe {
            guide_resource("signal", inputs.signal, FFX_API_RESOURCE_STATE_COMPUTE_READ)
        }?;
        let signal_out = unsafe {
            guide_resource(
                "output",
                inputs.output,
                FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
            )
        }?;

        let reset = inputs.reset || self.needs_reset;
        if reset {
            self.frame_index = 0;
            self.previous_position = None;
        } else {
            self.frame_index = self.frame_index.saturating_add(1);
        }

        let previous = self.previous_position.unwrap_or(inputs.camera.position);
        self.previous_position = Some(inputs.camera.position);
        let camera_position_delta = if reset {
            FfxApiFloatCoords3D {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            }
        } else {
            FfxApiFloatCoords3D {
                x: previous[0] - inputs.camera.position[0],
                y: previous[1] - inputs.camera.position[1],
                z: previous[2] - inputs.camera.position[2],
            }
        };

        let signal_defaults = FfxApiDenoiserSignal {
            input: signal_in,
            output: signal_out,
            checkerboard_origin: 0,
        };
        let mut desc = DispatchDescDenoiser {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER,
                next: ptr::null_mut(),
            },
            command_list: Interface::as_raw(inputs.command_list),
            linear_depth,
            motion_vectors,
            normals,
            // The dominant-light contract needs both albedos; AO/specular-occlusion must pass a
            // zeroed resource (`ffx_denoiser.h:221,246`). The structs stay alive below.
            specular_albedo: if self.config.signal == RtDenoiseSignal::DominantLight {
                specular_albedo
            } else {
                FfxApiResource::default()
            },
            diffuse_albedo: if self.config.signal == RtDenoiseSignal::DominantLight {
                diffuse_albedo
            } else {
                FfxApiResource::default()
            },
            motion_vector_scale: FfxApiFloatCoords3D {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
            jitter_offsets: FfxApiFloatCoords2D {
                x: inputs.jitter.0,
                y: inputs.jitter.1,
            },
            camera_position_delta,
            view: inputs.camera.view,
            projection: inputs.camera.projection,
            linear_depth_bounds: LINEAR_DEPTH_BOUNDS,
            render_size: FfxApiDimensions2D {
                width: inputs.render_size.0,
                height: inputs.render_size.1,
            },
            frame_index: self.frame_index,
            flags: if reset {
                FFX_DENOISER_DISPATCH_RESET
            } else {
                0
            },
        };
        if self.config.signal == RtDenoiseSignal::DominantLight {
            // The synthesised albedo is authored raw, so it is explicitly not sqrt-encoded
            // (`fsr_ray_regeneration.cpp:2041-2045`).
            desc.flags |= FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO;
        }

        let mut dominant = DispatchDescDenoiserDominantLight {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT,
                next: ptr::null_mut(),
            },
            signal: signal_defaults,
            direction: FfxApiFloatCoords3D {
                x: inputs.camera.light_direction[0],
                y: inputs.camera.light_direction[1],
                z: inputs.camera.light_direction[2],
            },
            emission: FfxApiFloatCoords3D {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
            angular_radius: self.config.angular_radius,
        };
        let mut ambient = DispatchDescDenoiserAmbientOcclusion {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION,
                next: ptr::null_mut(),
            },
            signal: signal_defaults,
        };
        let mut specular = DispatchDescDenoiserSpecularOcclusion {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION,
                next: ptr::null_mut(),
            },
            signal: signal_defaults,
        };
        let signal_header: *mut FfxApiHeader = match self.config.signal {
            RtDenoiseSignal::DominantLight => &mut dominant.header,
            RtDenoiseSignal::AmbientOcclusion => &mut ambient.header,
            RtDenoiseSignal::SpecularOcclusion => &mut specular.header,
        };
        desc.header.next = signal_header;

        let started = Instant::now();
        // SAFETY: `library` owns the resolved `ffxDispatch`, `context.raw()` is the live context
        // from `create_denoiser_context`, and `desc` (with its chained signal descriptor) is a
        // fully initialised `repr(C)` chain that outlives the call. The shim catches native faults.
        let outcome = unsafe { guarded::dispatch_guarded(library, context.raw(), &desc.header) };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => {
                self.needs_reset = false;
                self.dispatches = self.dispatches.saturating_add(1);
                let line = format!(
                    "[rt-denoise] dispatch ok: {w}x{h} signal={} in={} frame={} reset={} \
                     provider='{}' ({millis:.2} ms, dispatches={})",
                    self.config.signal.name(),
                    if self.config.signal == RtDenoiseSignal::DominantLight {
                        "R16_FLOAT(hitDistance)"
                    } else {
                        "R16_FLOAT(visibility)"
                    },
                    desc.frame_index,
                    u8::from(reset),
                    self.provider
                        .as_ref()
                        .map_or("(unknown)", |provider| provider.name.as_str()),
                    self.dispatches,
                    w = inputs.render_size.0,
                    h = inputs.render_size.1,
                );
                if (self.dispatches == 1 || self.dispatches % 600 == 0)
                    && self.last_dispatch_log.as_deref() != Some(&line)
                {
                    evidence(&line);
                    self.last_dispatch_log = Some(line);
                }
                Ok(DispatchStats {
                    millis,
                    frame_index: desc.frame_index,
                    reset,
                    dispatches: self.dispatches,
                })
            }
            Err(FfxError::DispatchCrashed) => {
                let reason = "ffxDispatch raised a native exception (SEH)".to_owned();
                self.disabled = Some(reason.clone());
                self.needs_reset = true;
                evidence(format!(
                    "[rt-denoise] {reason}; render={}x{} -> Ray Regeneration disabled for this \
                     process (raw composite stays in use)",
                    inputs.render_size.0, inputs.render_size.1
                ));
                Err(FfxError::DispatchCrashed)
            }
            Err(error) => {
                self.needs_reset = true;
                let line = format!("[rt-denoise] dispatch failed: {error}");
                if self.last_dispatch_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.last_dispatch_log = Some(line);
                }
                Err(error)
            }
        }
    }

    /// One four-signal path-trace RR dispatch through the SEH guard.
    ///
    /// Requires the shared G-buffer guides for linear depth and motion vectors (and as the
    /// fallback for normals/albedo). When `inputs.path_guides` is present at the render size,
    /// its path-primary normals (octa RG, roughness B, material type A), sqrt-encoded diffuse
    /// albedo and sqrt-encoded specular albedo replace the shared G-buffer's normal/albedo
    /// views. The path-trace dispatch deliberately does not set `NON_ENCODED_ALBEDO`: both the
    /// path-primary and raster albedo guides use FFX's default sqrt encoding. The caller opens
    /// the command list, transitions the guide/signal textures and owns the lifetime of every
    /// resource on the same command list. A provider fault is latched by the runtime exactly
    /// like the single-signal route.
    ///
    /// The path shader emits first-bounce-albedo-free signals (AMD RR 1.2.1 `denoising.md`
    /// 5.1.1) and carries its primary-hit guide in the preserved direct-signal alpha channels;
    /// `Dx12PathTracePass.COMPOSITE_PS` decodes that guide and multiplies the denoised signals
    /// once after this dispatch. This function does not modify the returned RGB signals.
    #[allow(unused_assignments)]
    pub fn dispatch_path_trace(
        &mut self,
        device: &ID3D12Device,
        inputs: &mut PathTraceDenoiseInputs<'_>,
    ) -> Result<DispatchStats, FfxError> {
        let (w, h) = inputs.render_size;
        if w == 0 || h == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen path trace: zero render size".to_owned(),
            });
        }
        self.ensure_context_flags(device, inputs.render_size, PATH_TRACE_RR_SIGNAL_FLAGS)?;
        let context = self.context.as_ref().ok_or(FfxError::NotLoaded)?;
        if context.signal_flags != PATH_TRACE_RR_SIGNAL_FLAGS {
            return Err(FfxError::ContextRecreateRequired {
                reason: "the denoiser context was created for a different signal set".to_owned(),
            });
        }
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
        let list = open_list(inputs.context)?;

        // PT-01 guide selection: normals/diffuse/specular come from the path raygen's
        // full-resolution guides when they exist and match this render size. Depth and motion
        // are not path-primary outputs and always come from the shared G-buffer. An absent or
        // size-mismatched path set falls back to the raster G-buffer views for all three.
        let path_primary = inputs.path_guides.as_ref();
        let path_primary_size = path_primary.and_then(|guides| {
            common_guide_extent([
                guides.normals,
                guides.diffuse_albedo,
                guides.specular_albedo,
            ])
        });
        let raster_guide_size = common_guide_extent([
            inputs.guides.normals,
            inputs.guides.diffuse_albedo,
            inputs.guides.specular_albedo,
            inputs.guides.linear_depth,
            inputs.guides.motion,
        ]);
        // A/B control: DX12_RR_PATH_GUIDES=0 forces the pre-PT-01 raster G-buffer guide trio
        // without changing depth/motion. Default (unset/1/on) prefers path-primary guides.
        let guide_source = if path_rr_guides_disabled() {
            choose_path_trace_guide_source((w, h), None, raster_guide_size)?
        } else {
            choose_path_trace_guide_source((w, h), path_primary_size, raster_guide_size)?
        };
        let (guide_normals, guide_diffuse, guide_specular) = match (guide_source, path_primary) {
            (PathTraceGuideSource::PathPrimary, Some(guides)) => (
                guides.normals,
                guides.diffuse_albedo,
                guides.specular_albedo,
            ),
            _ => (
                inputs.guides.normals,
                inputs.guides.diffuse_albedo,
                inputs.guides.specular_albedo,
            ),
        };
        let source_bit = match guide_source {
            PathTraceGuideSource::PathPrimary => 1u8,
            PathTraceGuideSource::RasterFallback => 2u8,
        };
        if self.path_trace_guide_source_logged & source_bit == 0 {
            self.path_trace_guide_source_logged |= source_bit;
            match guide_source {
                PathTraceGuideSource::PathPrimary => evidence(format!(
                    "[rt-denoise] path-trace RR guides=path-primary {w}x{h}: normals=u7 RGBA16F \
                     (octa RG|roughness B|normalised material A), diffuseAlbedo=u8 RGBA16F \
                     (sqrt RGB), specularAlbedo=u9 RGBA16F (sqrt RGB); depth/motion=shared \
                     G-buffer"
                )),
                PathTraceGuideSource::RasterFallback => evidence(format!(
                    "[rt-denoise] path-trace RR guides=raster {w}x{h}: path-primary guides \
                     unavailable or size-mismatched; using shared G-buffer normals/diffuseAlbedo/\
                     specularAlbedo (depth/motion are always shared G-buffer)"
                )),
            };
        }
        match guide_source {
            PathTraceGuideSource::PathPrimary => {
                counter!("rt.path_trace.rr_guides.path_primary").inc();
            }
            PathTraceGuideSource::RasterFallback => {
                counter!("rt.path_trace.rr_guides.raster").inc();
            }
        }

        let linear_depth = unsafe {
            guide_resource(
                "linearDepth",
                inputs.guides.linear_depth.raw(),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let motion_vectors = unsafe {
            guide_resource(
                "motionVectors",
                inputs.guides.motion.raw(),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let normals = unsafe {
            guide_resource(
                "normals",
                guide_normals.raw(),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let diffuse_albedo = unsafe {
            guide_resource(
                "diffuseAlbedo",
                guide_diffuse.raw(),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;
        let specular_albedo = unsafe {
            guide_resource(
                "specularAlbedo",
                guide_specular.raw(),
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )
        }?;

        let mut signal_in = [FfxApiResource::default(); 4];
        let mut signal_out = [FfxApiResource::default(); 4];
        let roles_in = [
            "pathDirectDiffuseIn",
            "pathDirectSpecularIn",
            "pathIndirectDiffuseIn",
            "pathIndirectSpecularIn",
        ];
        let roles_out = [
            "pathDirectDiffuseOut",
            "pathDirectSpecularOut",
            "pathIndirectDiffuseOut",
            "pathIndirectSpecularOut",
        ];
        for index in 0..4 {
            signal_in[index] = unsafe {
                guide_resource(
                    roles_in[index],
                    inputs.signals_in[index].raw(),
                    FFX_API_RESOURCE_STATE_COMPUTE_READ,
                )
            }?;
            signal_out[index] = unsafe {
                guide_resource(
                    roles_out[index],
                    inputs.signals_out[index].raw(),
                    FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
                )
            }?;
        }

        let graph_changed = self.last_path_trace_size != Some((w, h));
        if graph_changed {
            self.last_path_trace_size = Some((w, h));
            self.needs_reset = true;
        }
        let reset = inputs.reset || self.needs_reset || graph_changed;
        if reset {
            self.frame_index = 0;
            self.previous_position = None;
        } else {
            self.frame_index = self.frame_index.saturating_add(1);
        }
        let previous = self.previous_position.unwrap_or(inputs.camera.position);
        self.previous_position = Some(inputs.camera.position);
        let camera_position_delta = if reset {
            FfxApiFloatCoords3D {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            }
        } else {
            FfxApiFloatCoords3D {
                x: previous[0] - inputs.camera.position[0],
                y: previous[1] - inputs.camera.position[1],
                z: previous[2] - inputs.camera.position[2],
            }
        };
        let signal = |index: usize| FfxApiDenoiserSignal {
            input: signal_in[index],
            output: signal_out[index],
            checkerboard_origin: 0,
        };
        let mut direct_diffuse = DispatchDescDenoiserDirectDiffuse {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE,
                next: ptr::null_mut(),
            },
            signal: signal(0),
        };
        let mut direct_specular = DispatchDescDenoiserDirectSpecular {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_SPECULAR,
                next: ptr::null_mut(),
            },
            signal: signal(1),
        };
        let mut indirect_diffuse = DispatchDescDenoiserIndirectDiffuse {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_DIFFUSE,
                next: ptr::null_mut(),
            },
            signal: signal(2),
        };
        let mut indirect_specular = DispatchDescDenoiserIndirectSpecular {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR,
                next: ptr::null_mut(),
            },
            signal: signal(3),
        };
        direct_diffuse.header.next = &mut direct_specular.header;
        direct_specular.header.next = &mut indirect_diffuse.header;
        indirect_diffuse.header.next = &mut indirect_specular.header;
        indirect_specular.header.next = ptr::null_mut();

        #[allow(unused_assignments)]
        let desc = DispatchDescDenoiser {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER,
                next: &mut direct_diffuse.header,
            },
            command_list: Interface::as_raw(&list),
            linear_depth,
            motion_vectors,
            normals,
            specular_albedo,
            diffuse_albedo,
            motion_vector_scale: FfxApiFloatCoords3D {
                x: 1.0,
                y: 1.0,
                z: 1.0,
            },
            jitter_offsets: FfxApiFloatCoords2D {
                x: inputs.jitter.0,
                y: inputs.jitter.1,
            },
            camera_position_delta,
            view: inputs.camera.view,
            projection: inputs.camera.projection,
            linear_depth_bounds: LINEAR_DEPTH_BOUNDS,
            render_size: FfxApiDimensions2D {
                width: w,
                height: h,
            },
            frame_index: self.frame_index,
            // Only RESET is ever set here. Both the path-primary (u8/u9) and shared G-buffer
            // albedo guides are sqrt-encoded, so `FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO`
            // must stay clear. The path shader's separate first-bounce preview guide lives in
            // u6 and is decoded by the Java composite, never by the denoiser.
            flags: if reset {
                FFX_DENOISER_DISPATCH_RESET
            } else {
                0
            },
        };
        let started = Instant::now();
        let outcome = unsafe { guarded::dispatch_guarded(library, context.raw(), &desc.header) };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => {
                self.needs_reset = false;
                self.dispatches = self.dispatches.saturating_add(1);
                let line = format!(
                    "[rt-denoise] path-trace 4-signal dispatch ok: {w}x{h} \
                     signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular \
                     in/out=RGBA16F frame={} reset={} guides={} provider='{}' ({millis:.2} ms, \
                     dispatches={})",
                    desc.frame_index,
                    u8::from(reset),
                    guide_source.name(),
                    self.provider
                        .as_ref()
                        .map_or("(unknown)", |provider| provider.name.as_str()),
                    self.dispatches,
                );
                if (self.dispatches == 1 || self.dispatches % 600 == 0)
                    && self.last_dispatch_log.as_deref() != Some(&line)
                {
                    evidence(&line);
                    self.last_dispatch_log = Some(line);
                }
                Ok(DispatchStats {
                    millis,
                    frame_index: desc.frame_index,
                    reset,
                    dispatches: self.dispatches,
                })
            }
            Err(FfxError::DispatchCrashed) => {
                let reason = "ffxDispatch raised a native exception (SEH)".to_owned();
                self.disabled = Some(reason.clone());
                self.needs_reset = true;
                evidence(format!(
                    "[rt-denoise] path-trace 4-signal dispatch crashed: {reason}; disabled for this process"
                ));
                Err(FfxError::DispatchCrashed)
            }
            Err(error) => {
                self.needs_reset = true;
                let line = format!("[rt-denoise] path-trace 4-signal dispatch failed: {error}");
                if self.last_dispatch_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.last_dispatch_log = Some(line);
                }
                Err(error)
            }
        }
    }

    /// `rtDenoiseStatusText`: one line for the settings page / `dll-diag.log`, never claiming a
    /// context that does not exist.
    #[must_use]
    pub fn status_text(&self) -> String {
        let mut line = if let Some(context) = &self.context {
            format!(
                "RayRegen: ready | signal={} maxRender={}x{} provider='{}' enabled={} active={} \
                 dispatches={}",
                denoise_signal_name(context.signal_flags, self.config.signal),
                context.max_render.0,
                context.max_render.1,
                self.provider
                    .as_ref()
                    .map_or("(unknown)", |provider| provider.name.as_str()),
                u8::from(self.config.enabled),
                u8::from(self.is_active()),
                self.dispatches
            )
        } else if let Some(reason) = &self.disabled {
            format!("RayRegen: disabled: {reason}")
        } else if let Some(error) = &self.create_error {
            format!("RayRegen: context create failed: {error}")
        } else if let Some(error) = &self.load_error {
            format!("RayRegen: unavailable: {error}")
        } else if self.library.is_some() {
            format!(
                "RayRegen: runtime loaded; no context (enabled={} signal={} penumbra={:.1}px)",
                u8::from(self.config.enabled),
                self.config.signal.name(),
                self.config.penumbra_pixels
            )
        } else {
            format!(
                "RayRegen: not initialized (enabled={} signal={} penumbra={:.1}px \
                 angularRadius={:.5} rad)",
                u8::from(self.config.enabled),
                self.config.signal.name(),
                self.config.penumbra_pixels,
                self.config.angular_radius
            )
        };
        if let Some(synthetic) = &self.last_synthetic {
            line.push_str(" | last synthetic probe: ");
            line.push_str(synthetic);
        }
        line.push_str(&format!(
            " | tuning_requested={} pending_next_context={} applied_to_current_context={}",
            self.tuning.summary(),
            u8::from(self.tuning_pending),
            self.tuning_applied.as_deref().unwrap_or("(no context)")
        ));
        line
    }

    /// Record a synthetic probe's summary (the probe itself is not the live context).
    pub fn record_synthetic_probe(&mut self, summary: &SyntheticSummary) {
        self.provider = summary.provider.clone();
        self.last_synthetic = Some(summary.summary_line());
    }

    /// Release the context (the caller must have waited for the GPU to idle) and clear the
    /// temporal state. The library HMODULE stays loaded on purpose (`PORTING-MANIFEST-ffx.md` §8).
    pub fn shutdown(&mut self) {
        if let Some(mut context) = self.context.take() {
            if let Some(library) = &self.library {
                library.destroy_denoiser_context(&mut context);
            }
        }
        self.provider = None;
        self.rr_defaults = None;
        self.tuning_applied = None;
        self.needs_reset = true;
        self.frame_index = 0;
        self.dispatches = 0;
        self.previous_position = None;
        self.last_live_size = None;
        self.last_live_route = None;
        self.last_path_trace_size = None;
        evidence("[rt-denoise] context destroyed (runtime DLL intentionally stays loaded)");
    }
}

/// `DX12_RT_DENOISE_VALIDATE=1` enables the provider's debugging + validation flags
/// (`fsr_ray_regeneration.cpp:595-601`).
fn denoiser_create_flags_from_env() -> u32 {
    match std::env::var("DX12_RT_DENOISE_VALIDATE") {
        Ok(value) if value.trim() == "1" => {
            FFX_DENOISER_ENABLE_DEBUGGING | FFX_DENOISER_ENABLE_VALIDATION
        }
        _ => 0,
    }
}

/// A guide resource that is safe to hand to the denoiser, or a clear error before the FFX call.
///
/// # Safety
///
/// `resource` must be a live `ID3D12Resource` owned by the caller for the duration of the call.
unsafe fn guide_resource(
    role: &'static str,
    resource: &ID3D12Resource,
    state: u32,
) -> Result<FfxApiResource, FfxError> {
    let raw = Interface::as_raw(resource);
    // SAFETY: the caller promises a live COM pointer; GetDesc writes a POD description.
    let desc: D3D12_RESOURCE_DESC = unsafe { resource.GetDesc() };
    let dxgi_format = desc.Format.0 as u32;
    if api::is_depth_aspect_format(dxgi_format) {
        return Err(FfxError::DepthGuide {
            role,
            format: dxgi_format,
        });
    }
    // SAFETY: as above; `resource_from_dx12` only calls GetDesc and copies the description.
    let mapped = unsafe { api::resource_from_dx12(raw, state) };
    if mapped.description.resource_type != FFX_API_RESOURCE_TYPE_TEXTURE2D {
        return Err(FfxError::Argument {
            message: format!("RayRegen guide '{role}' is not a 2D texture"),
        });
    }
    if mapped.description.format == FFX_API_SURFACE_FORMAT_UNKNOWN {
        return Err(FfxError::Argument {
            message: format!(
                "RayRegen guide '{role}' has an unsupported DXGI format {dxgi_format}"
            ),
        });
    }
    Ok(mapped)
}

// ---------------------------------------------------------------------------------------------
// Synthetic prepare/dispatch/readback probe
// ---------------------------------------------------------------------------------------------

/// Result of [`run_synthetic_probe`].
#[derive(Debug, Clone)]
pub struct SyntheticSummary {
    pub adapter: String,
    pub provider: Option<ProviderVersion>,
    pub signal: RtDenoiseSignal,
    pub size: (u32, u32),
    pub frames: u32,
    /// Readback after the fully-exposed phase (`FP16_MAX` hit distance): visibility should be ≈1.
    pub mean: f64,
    pub min: f32,
    pub max: f32,
    /// Readback after the fully-occluded phase (hit distance 0) with a fresh history: ≈0.
    pub occluded_mean: f64,
    pub non_finite: u64,
    pub device_removed: u32,
    pub debug_layer: bool,
    pub validation_errors: usize,
    pub millis: f64,
}

impl SyntheticSummary {
    /// PASS requires a finite, visible output: the packed half values decode to finite floats and
    /// the fully-exposed synthetic signal converges to visibility ≈ 1.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.non_finite == 0
            && self.device_removed == 0
            && self.mean >= 0.90
            && self.mean <= 1.10
            && self.occluded_mean <= 0.10
            && self.frames > 0
            && (self.validation_errors == 0 || !self.debug_layer)
    }

    /// One-line PASS/WEAK summary for `dll-diag.log` and the JNI export.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "{} adapter='{}' provider='{}' signal={} size={}x{} frames={} \
             output{{litMean={:.4} litMin={:.4} litMax={:.4} occludedMean={:.4} nonFinite={}}} \
             deviceRemoved=0x{:08X} \
             debugLayer={} validationErrors={} ({:.1} ms)",
            if self.passed() { "PASS" } else { "WEAK" },
            self.adapter,
            self.provider
                .as_ref()
                .map_or("(unknown)", |provider| provider.name.as_str()),
            self.signal.name(),
            self.size.0,
            self.size.1,
            self.frames,
            self.mean,
            self.min,
            self.max,
            self.occluded_mean,
            self.non_finite,
            self.device_removed,
            u8::from(self.debug_layer),
            self.validation_errors,
            self.millis
        )
    }
}

const PROBE_WIDTH: u32 = 640;
const PROBE_HEIGHT: u32 = 360;
/// Frames dispatched with the fully-exposed signal (`FP16_MAX` hit distance).
const PROBE_EXPOSED_FRAMES: u32 = 8;
/// Frames dispatched after rewriting the signal to 0 (fully occluded) with fresh history.
const PROBE_OCCLUDED_FRAMES: u32 = 8;
/// Descriptor index of the signal texture (see [`ProbeScene::resources`]).
const SIGNAL_INDEX: u32 = 5;

/// One synthetic phase's readback statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ProbeReadback {
    mean: f64,
    min: f32,
    max: f32,
    non_finite: u64,
}

/// Run the denoiser chain on a synthetic guide set and read the output back.
///
/// # What is real
///
/// A real `amd_fidelityfx_denoiser_dx12.dll` context, real D3D12 textures, the real
/// `ffxDispatchDescDenoiser` chain, the real SEH guard, a real submission and a real readback.
///
/// # What is synthesised
///
/// The guide textures are CPU-initialised constants instead of the frozen host's prepare compute
/// shader (the `kPrepareShader`/`kGbPrepareShader` ports are the next step; see
/// `renderer/docs/FFX.md`). The signal is a constant `FP16_MAX` hit distance, i.e. "fully
/// exposed"; a converged context must return visibility ≈ 1. This validates formats, flags, the
/// descriptor contract, provider creation and the readback path without needing a G-buffer.
///
/// The probe owns and destroys its context before returning, so it never leaves the process in a
/// false "active" state.
pub fn run_synthetic_probe(device: &Device) -> Result<SyntheticSummary, FfxError> {
    let started = Instant::now();
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[rt-denoise] synthetic probe begin: adapter='{adapter}' target={PROBE_WIDTH}x{PROBE_HEIGHT} \
         exposedFrames={PROBE_EXPOSED_FRAMES} occludedFrames={PROBE_OCCLUDED_FRAMES} \
         debug_layer={} dred={}",
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    let mut scene = ProbeScene::create(device)?;
    let mut runtime = RayRegenRuntime::new();
    runtime.set_config(true, RtDenoiseSignal::DominantLight.ordinal(), 25);
    runtime.ensure_context(device.raw_device(), (PROBE_WIDTH, PROBE_HEIGHT))?;
    let provider = runtime.provider().cloned();

    let result = scene.run(device, &mut runtime);
    // Release the context even when the run failed: the caller must wait for the GPU first.
    let _ = device.wait_idle(Some(Duration::from_secs(60)));
    runtime.shutdown();
    let (lit, occluded) = result?;
    let removed = device.removed_reason();
    let (debug_layer, validation_errors) = probe_validation_state(device);
    let summary = SyntheticSummary {
        adapter,
        provider,
        signal: RtDenoiseSignal::DominantLight,
        size: (PROBE_WIDTH, PROBE_HEIGHT),
        frames: PROBE_EXPOSED_FRAMES + PROBE_OCCLUDED_FRAMES,
        mean: lit.mean,
        min: lit.min,
        max: lit.max,
        occluded_mean: occluded.mean,
        non_finite: lit.non_finite.saturating_add(occluded.non_finite),
        device_removed: removed,
        debug_layer,
        validation_errors,
        millis: started.elapsed().as_secs_f64() * 1000.0,
    };
    evidence(format!(
        "[rt-denoise] synthetic probe: {}",
        summary.summary_line()
    ));
    Ok(summary)
}
/// The probe's guide/output textures and the two descriptor heaps its UAV clears use.
struct ProbeScene {
    linear_depth: Texture,
    motion_vectors: Texture,
    normals: Texture,
    diffuse_albedo: Texture,
    specular_albedo: Texture,
    signal: Texture,
    output: Texture,
    gpu_heap: ID3D12DescriptorHeap,
    cpu_heap: ID3D12DescriptorHeap,
    descriptor_increment: u32,
}

impl ProbeScene {
    fn create(device: &Device) -> Result<Self, FfxError> {
        let make = |ordinal: u32, label: &'static str| -> Result<Texture, FfxError> {
            let format = GpuFormat::try_new(ordinal).map_err(|error| FfxError::Argument {
                message: format!(
                    "probe: unknown GPU format ordinal {ordinal} for {label}: {error}"
                ),
            })?;
            let description = TextureDescription::texture_2d(format, PROBE_WIDTH, PROBE_HEIGHT)
                .map_err(|error| FfxError::Argument {
                    message: format!("probe: {label} description: {error}"),
                })?
                .with_usage(TextureUsage::NONE.with(TextureUsage::UAV))
                .map_err(|error| FfxError::Argument {
                    message: format!("probe: {label} UAV usage: {error}"),
                })?;
            Texture::create(device, &description).map_err(|error| FfxError::Argument {
                message: format!("probe: create {label}: {error}"),
            })
        };
        let linear_depth = make(44, "linearDepth(R32_FLOAT)")?;
        let motion_vectors = make(43, "motionVectors(RGBA16F)")?;
        let normals = make(43, "normals(RGBA16F)")?;
        let diffuse_albedo = make(43, "diffuseAlbedo(RGBA16F)")?;
        let specular_albedo = make(43, "specularAlbedo(RGBA16F)")?;
        let signal = make(40, "signal(R16_FLOAT)")?;
        let output = make(40, "output(R16_FLOAT)")?;

        let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 8,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        let cpu_heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 8,
            Flags: Default::default(),
            NodeMask: 0,
        };
        // SAFETY: POD descriptor heaps; both live in the returned scene.
        let (gpu_heap, cpu_heap, descriptor_increment) = unsafe {
            let gpu_heap: ID3D12DescriptorHeap = device
                .raw_device()
                .CreateDescriptorHeap(&heap_desc)
                .map_err(|error| FfxError::Hresult {
                    call: "probe CreateDescriptorHeap(gpu)",
                    code: error.code().0 as u32,
                })?;
            let cpu_heap: ID3D12DescriptorHeap = device
                .raw_device()
                .CreateDescriptorHeap(&cpu_heap_desc)
                .map_err(|error| FfxError::Hresult {
                    call: "probe CreateDescriptorHeap(cpu)",
                    code: error.code().0 as u32,
                })?;
            (
                gpu_heap,
                cpu_heap,
                device
                    .raw_device()
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            )
        };
        let scene = Self {
            linear_depth,
            motion_vectors,
            normals,
            diffuse_albedo,
            specular_albedo,
            signal,
            output,
            gpu_heap,
            cpu_heap,
            descriptor_increment,
        };
        scene.create_views(device)?;
        Ok(scene)
    }

    fn resources(&self) -> [&Texture; 7] {
        [
            &self.linear_depth,
            &self.motion_vectors,
            &self.normals,
            &self.diffuse_albedo,
            &self.specular_albedo,
            &self.signal,
            &self.output,
        ]
    }

    /// Create the default UAV view for every probe texture in both descriptor heaps.
    fn create_views(&self, device: &Device) -> Result<(), FfxError> {
        let (gpu_cpu_start, cpu_start, increment) = self.cpu_handles();
        // SAFETY: eight descriptors were allocated; each resource is live. A null view desc
        // creates the default full-resource UAV view.
        unsafe {
            for (index, texture) in self.resources().into_iter().enumerate() {
                device.raw_device().CreateUnorderedAccessView(
                    texture.raw(),
                    None,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: gpu_cpu_start.ptr + index * increment as usize,
                    },
                );
                device.raw_device().CreateUnorderedAccessView(
                    texture.raw(),
                    None,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: cpu_start.ptr + index * increment as usize,
                    },
                );
            }
        }
        Ok(())
    }

    fn cpu_handles(
        &self,
    ) -> (
        D3D12_CPU_DESCRIPTOR_HANDLE,
        D3D12_CPU_DESCRIPTOR_HANDLE,
        u32,
    ) {
        // SAFETY: both heaps are live; the getters only read handle values.
        unsafe {
            (
                self.gpu_heap.GetCPUDescriptorHandleForHeapStart(),
                self.cpu_heap.GetCPUDescriptorHandleForHeapStart(),
                self.descriptor_increment,
            )
        }
    }

    fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: the heap is live; the getter only reads a handle value.
        let start = unsafe { self.gpu_heap.GetGPUDescriptorHandleForHeapStart() };
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: start.ptr + u64::from(index * self.descriptor_increment),
        }
    }

    fn bind_heap(&self, list: &ID3D12GraphicsCommandList) {
        // SAFETY: the heap is live and shader-visible; the list is open.
        unsafe { list.SetDescriptorHeaps(&[Some(self.gpu_heap.clone())]) };
    }

    fn clear_texture(
        &self,
        list: &ID3D12GraphicsCommandList,
        index: u32,
        texture: &Texture,
        values: [f32; 4],
    ) {
        let (_, cpu_start, increment) = self.cpu_handles();
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: cpu_start.ptr + (index * increment) as usize,
        };
        // SAFETY: the heap is bound, the descriptor is live and the texture is a UAV.
        unsafe {
            list.ClearUnorderedAccessViewFloat(
                self.gpu_handle(index),
                cpu,
                texture.raw(),
                &values,
                &[],
            );
        }
    }

    fn run(
        &mut self,
        device: &Device,
        runtime: &mut RayRegenRuntime,
    ) -> Result<(ProbeReadback, ProbeReadback), FfxError> {
        // SAFETY: POD creation calls; the returned COM objects own their references.
        let allocator: ID3D12CommandAllocator = unsafe {
            device
                .raw_device()
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| FfxError::Hresult {
                    call: "probe CreateCommandAllocator",
                    code: error.code().0 as u32,
                })?
        };
        let list: ID3D12GraphicsCommandList = unsafe {
            device
                .raw_device()
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|error| FfxError::Hresult {
                    call: "probe CreateCommandList",
                    code: error.code().0 as u32,
                })?
        };

        // Descriptor views were created in `create`; a command-list Reset restores the default
        // state, so the shader-visible heap is bound again before every recorded batch.
        self.bind_heap(&list);
        for texture in self.resources() {
            record_transition(
                &list,
                texture.raw(),
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }
        // Constant guide payloads: all finite and inside LINEAR_DEPTH_BOUNDS.
        let clears: [(&Texture, [f32; 4]); 7] = [
            // R32_FLOAT linear view depth 0.5.
            (&self.linear_depth, [0.5, 0.0, 0.0, 0.0]),
            // RGBA16F UV motion + depth delta: static camera.
            (&self.motion_vectors, [0.0, 0.0, 0.0, 0.0]),
            // RGBA16F octa normal (0.5,0.5) = +Z, roughness 0.7, material 0.
            (&self.normals, [0.5, 0.5, 1.0, 0.7]),
            // RGBA16F sqrt-encoded diffuse/specular albedo.
            (&self.diffuse_albedo, [0.25, 0.25, 0.25, 1.0]),
            (&self.specular_albedo, [0.04, 0.04, 0.04, 1.0]),
            // R16_FLOAT dominant-light signal: FP16_MAX hit distance = fully exposed.
            (&self.signal, [65504.0, 0.0, 0.0, 0.0]),
            // R16_FLOAT output cleared so a provider no-op cannot read as a pass.
            (&self.output, [0.0, 0.0, 0.0, 0.0]),
        ];
        for (index, (texture, values)) in clears.iter().enumerate() {
            self.clear_texture(&list, index as u32, texture, *values);
        }
        // Guides are read-only for the provider; the output stays a UAV.
        for texture in [
            &self.linear_depth,
            &self.motion_vectors,
            &self.normals,
            &self.diffuse_albedo,
            &self.specular_albedo,
            &self.signal,
        ] {
            record_transition(
                &list,
                texture.raw(),
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            );
        }
        submit_and_wait(device, &allocator, &list, "probe prepare")?;

        let lit = self.dispatch_phase(
            device,
            runtime,
            &allocator,
            &list,
            PROBE_EXPOSED_FRAMES,
            "exposed",
        )?;

        // Occluded phase: rewrite the signal to hit distance 0 with a fresh temporal history. A
        // provider that ignored the signal would return the exposed mean again, so the pair
        // (≈1, ≈0) is the evidence that the dispatch really consumed its input.
        self.bind_heap(&list);
        record_transition(
            &list,
            self.output.raw(),
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        record_transition(
            &list,
            self.signal.raw(),
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        self.clear_texture(&list, SIGNAL_INDEX, &self.signal, [0.0, 0.0, 0.0, 0.0]);
        record_uav_barrier(&list, self.signal.raw());
        record_transition(
            &list,
            self.signal.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
        submit_and_wait(device, &allocator, &list, "probe occluded prepare")?;
        let occluded = self.dispatch_phase(
            device,
            runtime,
            &allocator,
            &list,
            PROBE_OCCLUDED_FRAMES,
            "occluded",
        )?;
        Ok((lit, occluded))
    }

    fn dispatch_phase(
        &self,
        device: &Device,
        runtime: &mut RayRegenRuntime,
        allocator: &ID3D12CommandAllocator,
        list: &ID3D12GraphicsCommandList,
        frames: u32,
        phase: &'static str,
    ) -> Result<ProbeReadback, FfxError> {
        let camera = RtDenoiseCamera::default();
        for frame in 0..frames {
            let inputs = RtDenoiseInputs {
                command_list: list,
                linear_depth: self.linear_depth.raw(),
                motion_vectors: self.motion_vectors.raw(),
                normals: self.normals.raw(),
                diffuse_albedo: self.diffuse_albedo.raw(),
                specular_albedo: self.specular_albedo.raw(),
                signal: self.signal.raw(),
                output: self.output.raw(),
                render_size: (PROBE_WIDTH, PROBE_HEIGHT),
                camera,
                jitter: (0.0, 0.0),
                reset: frame == 0,
            };
            runtime.dispatch(device.raw_device(), &inputs)?;
            record_uav_barrier(list, self.output.raw());
            submit_and_wait(device, allocator, list, "probe dispatch")?;
        }
        self.readback(device, allocator, list, phase)
    }

    fn readback(
        &self,
        device: &Device,
        allocator: &ID3D12CommandAllocator,
        list: &ID3D12GraphicsCommandList,
        phase: &'static str,
    ) -> Result<ProbeReadback, FfxError> {
        // SAFETY: the output texture is live; GetDesc writes a POD description.
        let desc = unsafe { self.output.raw().GetDesc() };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut rows = 0u32;
        let mut row_bytes = 0u64;
        let mut total_bytes = 0u64;
        // SAFETY: `footprint`/`rows`/`row_bytes`/`total_bytes` are valid out pointers.
        unsafe {
            device.raw_device().GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut total_bytes),
            );
        }
        if total_bytes == 0 {
            return Err(FfxError::Argument {
                message: "probe: GetCopyableFootprints returned a zero-size readback".to_owned(),
            });
        }
        let readback = readback_buffer(device, total_bytes)?;
        record_transition(
            list,
            self.output.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(readback.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(self.output.raw().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        // SAFETY: both locations name live resources in the states just recorded; no box copies
        // the whole subresource.
        unsafe {
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        // SAFETY: the two locations are no longer used and each holds one owned reference.
        unsafe {
            drop(ManuallyDrop::into_inner(ptr::read(&dst.pResource)));
            drop(ManuallyDrop::into_inner(ptr::read(&src.pResource)));
        }
        submit_and_wait(device, allocator, list, "probe readback")?;

        let mut mapped: *mut std::ffi::c_void = ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: total_bytes as usize,
        };
        // SAFETY: the READBACK resource is complete (fence waited) and mapped once.
        unsafe {
            readback
                .Map(
                    0,
                    Some(&range as *const D3D12_RANGE),
                    Some(&mut mapped as *mut _),
                )
                .map_err(|error| FfxError::Hresult {
                    call: "probe Map readback",
                    code: error.code().0 as u32,
                })?;
        }
        if mapped.is_null() {
            return Err(FfxError::Argument {
                message: "probe: readback Map returned null".to_owned(),
            });
        }
        let pitch = footprint.Footprint.RowPitch as usize;
        let offset0 = footprint.Offset as usize;
        let span = offset0
            .saturating_add(pitch.saturating_mul(PROBE_HEIGHT as usize))
            .min(total_bytes as usize);
        // SAFETY: the READBACK resource is mapped for `total_bytes` and the span is clamped to it.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (mapped as *const u8).add(offset0),
                span.saturating_sub(offset0),
            )
        };
        let mut sum = 0.0f64;
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        let mut non_finite = 0u64;
        for y in 0..PROBE_HEIGHT as usize {
            for x in 0..PROBE_WIDTH as usize {
                let offset = y * pitch + x * 2;
                if offset + 2 > bytes.len() {
                    non_finite += 1;
                    continue;
                }
                let bits = u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
                let value = half_to_f32(bits);
                if !value.is_finite() {
                    non_finite += 1;
                    continue;
                }
                sum += f64::from(value);
                min = min.min(value);
                max = max.max(value);
            }
        }
        let _ = row_bytes;
        let _ = rows;
        // SAFETY: the mapping is no longer read after this call.
        unsafe {
            let no_write = D3D12_RANGE { Begin: 0, End: 0 };
            readback.Unmap(0, Some(&no_write as *const D3D12_RANGE));
        }
        let count = f64::from(PROBE_WIDTH * PROBE_HEIGHT);
        let mean = sum / count;
        if non_finite == u64::from(PROBE_WIDTH * PROBE_HEIGHT) {
            min = 0.0;
            max = 0.0;
        }
        evidence(format!(
            "[rt-denoise] synthetic {phase} readback: mean={mean:.4} min={min:.4} max={max:.4} \
             nonFinite={non_finite} pixels={}",
            PROBE_WIDTH * PROBE_HEIGHT
        ));
        Ok(ProbeReadback {
            mean,
            min,
            max,
            non_finite,
        })
    }
}

fn probe_validation_state(device: &Device) -> (bool, usize) {
    if !device.debug_layer_enabled() {
        return (false, 0);
    }
    let log = std::fs::read_to_string(redstone_diag::validation_log_path()).unwrap_or_default();
    // The sink is append-only across sessions; inspect only this run's window.
    let session = log.rsplit("[val-session] begin").next().unwrap_or_default();
    let errors = session
        .lines()
        .filter(|line| {
            line.contains("[val] first sev=ERROR")
                || line.contains("[val] first sev=CORRUPTION")
                || line.contains("[val-count] sev=ERROR")
                || line.contains("[val-count] sev=CORRUPTION")
        })
        .count();
    (true, errors)
}

fn readback_buffer(device: &Device, size: u64) -> Result<ID3D12Resource, FfxError> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: heap/desc are POD and outlive the call; READBACK heaps require COPY_DEST.
    unsafe {
        device
            .raw_device()
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut resource,
            )
            .map_err(|error| FfxError::Hresult {
                call: "probe CreateCommittedResource(readback)",
                code: error.code().0 as u32,
            })?;
    }
    resource.ok_or(FfxError::Argument {
        message: "probe: readback resource was not created".to_owned(),
    })
}

fn submit_and_wait(
    device: &Device,
    allocator: &ID3D12CommandAllocator,
    list: &ID3D12GraphicsCommandList,
    what: &'static str,
) -> Result<(), FfxError> {
    // SAFETY: the list is open and was recorded against `allocator`; the copies of the interface
    // only extend its lifetime across the call.
    unsafe {
        list.Close().map_err(|error| FfxError::Hresult {
            call: what,
            code: error.code().0 as u32,
        })?;
        let command_lists = [Some(list.cast::<ID3D12CommandList>().map_err(|error| {
            FfxError::Hresult {
                call: what,
                code: error.code().0 as u32,
            }
        })?)];
        device.queue().raw().ExecuteCommandLists(&command_lists);
    }
    let value = device
        .fence()
        .signal_next(device.queue())
        .map_err(|error| FfxError::Argument {
            message: format!("{what}: fence signal failed: {error}"),
        })?;
    device
        .fence()
        .wait(value, Some(Duration::from_secs(120)))
        .map_err(|error| FfxError::Argument {
            message: format!("{what}: fence wait failed: {error}"),
        })?;
    // SAFETY: the GPU is idle for this list; reset it for the next submission.
    unsafe {
        allocator.Reset().map_err(|error| FfxError::Hresult {
            call: what,
            code: error.code().0 as u32,
        })?;
        list.Reset(allocator, None::<&ID3D12PipelineState>)
            .map_err(|error| FfxError::Hresult {
                call: what,
                code: error.code().0 as u32,
            })?;
    }
    Ok(())
}

/// IEEE half → `f32` (the probe's readback decoding; the provider output is R16_FLOAT).
#[must_use]
pub fn half_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) & 1;
    let exponent = u32::from(bits >> 10) & 0x1f;
    let mantissa = u32::from(bits & 0x3ff);
    let value = if exponent == 0 {
        // Subnormal (or zero): mantissa * 2^-24.
        (mantissa as f32) * (1.0 / 16_777_216.0)
    } else if exponent == 0x1f {
        if mantissa == 0 {
            f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        // (1 + mantissa/1024) * 2^(exponent-15)
        let scale = f32::from_bits((exponent + 112) << 23);
        (1.0 + (mantissa as f32) / 1024.0) * scale
    };
    if sign == 1 { -value } else { value }
}

// ---------------------------------------------------------------------------------------------
// Live Ray Regeneration (W5.6): prepare/resolve compute passes on caller-owned textures
// ---------------------------------------------------------------------------------------------

/// Ring depth of the RR guide textures (the frozen host's `kSlots = 3`).
pub const LIVE_SLOTS: usize = 3;
/// The synthesised roughness the legacy prepare pass writes (`kSynthRoughness`).
pub const SYNTH_ROUGHNESS: f32 = 0.7;
/// `epsilon` the G-buffer resolve uses for the expected-radiance inverse
/// (`fsr_ray_regeneration.cpp:1713, 2205`).
pub const GBUF_RESOLVE_EPSILON: f32 = 1e-4;

const LEGACY_PREPARE_SRV: u32 = 3;
const LEGACY_PREPARE_UAV: u32 = 6;
const LEGACY_PREPARE_CONSTANTS: u32 = 60;
const GBUF_SRV: u32 = 8;
const GBUF_UAV: u32 = 2;
const GBUF_CONSTANTS: u32 = 16;

/// Which prepare/resolve contract a live frame uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRoute {
    /// No shared G-buffer: the frozen `kPrepareShader` derives the guides from the FSR4 capture
    /// depth/MVs and the configured standalone visibility signal (dominant light by default).
    Legacy,
    /// Shared G-buffer present: `kGbPrepareShader` builds direct-diffuse radiance from the guides,
    /// the denoiser runs `FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE`, and `kGbResolveShader` turns the
    /// denoised radiance back into the visibility multiplier the Java composite reads.
    DirectDiffuse,
    /// Same G-buffer contract, but the signal is the RTGI pass's shadowed radiance and the resolve
    /// divides by `dot(albedo, reference)` (`rt_lighting=1` + `rt_denoise=1`).
    Radiance,
}

impl LiveRoute {
    #[must_use]
    pub const fn is_gbuffer(self) -> bool {
        matches!(self, Self::DirectDiffuse | Self::Radiance)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Legacy => "legacy-visibility",
            Self::DirectDiffuse => "direct-diffuse",
            Self::Radiance => "radiance",
        }
    }

    fn signal_flags(self, config: &RtDenoiseConfig) -> u32 {
        if self.is_gbuffer() {
            FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
        } else {
            config.signal.signal_flags()
        }
    }
}

/// The shared G-buffer guide textures the direct-diffuse route consumes
/// (`redstone-rt::gbuffer::GuideSlot`).
pub struct GbufferGuides<'a> {
    pub normals: &'a Texture,
    pub diffuse_albedo: &'a Texture,
    pub specular_albedo: &'a Texture,
    pub linear_depth: &'a Texture,
    pub motion: &'a Texture,
}

/// Path-primary guide views handed to the four-signal path-trace RR dispatch. All three are
/// RGBA16F at the path-trace render size; the raygen writes them in the layouts documented on
/// `FfxApiResource` (`ffx_denoiser.h`):
/// * normals: octahedral normal in RG (0..1), linear roughness in B, normalised material type A;
/// * diffuse_albedo: sqrt-encoded linear diffuse albedo RGB;
/// * specular_albedo: sqrt-encoded linear specular F0 RGB (replicated for scalar-F0).
///
/// Linear depth and motion vectors are not produced by the path raygen; those two always come
/// from the shared G-buffer passed alongside this set.
fn path_rr_guides_disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED.get_or_init(|| {
        std::env::var("DX12_RR_PATH_GUIDES")
            .map(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                )
            })
            .unwrap_or(false)
    })
}

/// Env-switch vocabulary shared with the Java preview switches (`Dx12PathTracePass.flag`):
/// trimmed, case-insensitive `1`, `on`, `true` or `yes` is on; unset or anything else is off.
fn preview_env_flag(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Why the path-trace four-signal RR dispatch is bypassed for this process, or `None` to run it.
///
/// The guided-preview modulation (`DX12_PT_GUIDED_MODULATION=1`) multiplies the raster carrier by
/// a gain/tint derived from the four path buckets. The flatbox A/B showed that this is clean on
/// the raw path signals (RR off, same G-buffer/Stage-C) but ghosts when the RR-denoised buckets
/// feed it: RR's spatially structured output is re-applied as a carrier modulation
/// (`docs/RR-PATH-GHOST-AUDIT-2026-12-21.md`). The default guided composite is a passthrough
/// (`DX12_PT_GUIDED_MODULATION` unset): it displays neither the RR-denoised buckets nor any
/// modulation of them, so running the 4-signal RR dispatch costs ~7.3 ms/frame on the GPU
/// profile (`docs/evidence/fleet-forest-perf-profile-20261221.json`) with no visual consumer.
/// The dispatch is therefore skipped by default as well as for the raw guided-modulation opt-in.
/// `DX12_PT_FULL_PRIMARY=1` (which does display the denoised buckets) and the explicit experiment
/// switch `DX12_PT_RR_ALLOW=1` still run RR. NRC's raw `path_trace_indirect` handoff and the
/// emission add do not depend on the RR outputs. `DX12_PT_RR_BYPASS=1` forces raw for any mode.
pub fn path_trace_rr_bypass_decision(
    guided_modulation: bool,
    full_primary: bool,
    rr_allow: bool,
    force_bypass: bool,
) -> Option<&'static str> {
    if force_bypass {
        return Some(
            "DX12_PT_RR_BYPASS is set: explicit raw-signal diagnostic (path-trace RR skipped)",
        );
    }
    // Full-primary displays the RR-denoised buckets; DX12_PT_RR_ALLOW explicitly asks for them.
    if full_primary || rr_allow {
        return None;
    }
    if guided_modulation {
        return Some(
            "DX12_PT_GUIDED_MODULATION runs the guided preview on the raw path signals \
             (RR-denoised buckets ghosted the raster carrier in the flatbox A/B); set \
             DX12_PT_RR_ALLOW=1 to include RR in the guided preview again",
        );
    }
    Some(
        "guided modulation is off (default passthrough): the 4-signal RR-denoised buckets have \
         no displayed consumer; skipping the path-trace RR dispatch. Set DX12_PT_RR_ALLOW=1 to \
         force RR-denoised signals, or DX12_PT_FULL_PRIMARY=1 for the full-primary preview",
    )
}

/// Process-cached [`path_trace_rr_bypass_decision`] evaluated from the environment. Read once:
/// the preview switches are fixed at class init on the Java side as well.
pub fn path_trace_rr_bypass() -> Option<&'static str> {
    static CACHED: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| {
        let flag = |name: &str| preview_env_flag(std::env::var(name).ok().as_deref());
        path_trace_rr_bypass_decision(
            flag("DX12_PT_GUIDED_MODULATION"),
            flag("DX12_PT_FULL_PRIMARY"),
            flag("DX12_PT_RR_ALLOW"),
            flag("DX12_PT_RR_BYPASS"),
        )
    })
}

pub struct PathPrimaryGuides<'a> {
    pub normals: &'a Texture,
    pub diffuse_albedo: &'a Texture,
    pub specular_albedo: &'a Texture,
}

/// Which guide set the path-trace RR dispatch binds for normals/diffuse/specular albedo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTraceGuideSource {
    /// Full-resolution path-primary hit guides (`u7..u9`), written by the same command list's
    /// path-trace raygen immediately before RR.
    PathPrimary,
    /// Shared raster-derived G-buffer views: the documented fallback when the path guides are
    /// absent, not yet created, or size-mismatched.
    RasterFallback,
}

impl PathTraceGuideSource {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::PathPrimary => "path-primary",
            Self::RasterFallback => "raster",
        }
    }
}

/// Pick the path-trace RR guide source before any FFX call. `path_primary_size` is `Some` only
/// when all three path guide textures exist and agree on one extent; `raster_guide_size` is the
/// common extent of the five shared G-buffer guides. A matching path-primary set wins; a
/// missing/mismatched set falls back to a size-matching raster set; neither matching is an error
/// rather than handing FFX a wrong-size guide.
pub fn choose_path_trace_guide_source(
    render_size: (u32, u32),
    path_primary_size: Option<(u32, u32)>,
    raster_guide_size: Option<(u32, u32)>,
) -> Result<PathTraceGuideSource, FfxError> {
    if path_primary_size == Some(render_size) {
        Ok(PathTraceGuideSource::PathPrimary)
    } else if raster_guide_size == Some(render_size) {
        Ok(PathTraceGuideSource::RasterFallback)
    } else {
        Err(FfxError::Argument {
            message: format!(
                "RayRegen path trace: no guide set at {}x{} (path-primary={path_primary_size:?}, \
                 raster={raster_guide_size:?})",
                render_size.0, render_size.1
            ),
        })
    }
}

/// Common extent of a guide set, or `None` if the set is empty or its textures disagree.
fn common_guide_extent<'a>(textures: impl IntoIterator<Item = &'a Texture>) -> Option<(u32, u32)> {
    let mut textures = textures.into_iter();
    let first = textures.next()?;
    let extent = (first.width(), first.height());
    textures
        .all(|texture| texture.width() == extent.0 && texture.height() == extent.1)
        .then_some(extent)
}

/// Everything one live `dx12RtDenoiseDispatch` needs.
pub struct LiveDispatchInputs<'a> {
    /// The game's open command list, owned by the W2 command context (the runtime records the
    /// prepare/resolve passes into the same list and uses the context's state tracker).
    pub context: &'a mut CommandContext,
    /// The RT visibility mask the Java composite would read (RGBA16F raw mask, or the R16F
    /// hand-denoised signal when `rt_hand_denoise=1`).
    pub visibility: &'a Texture,
    /// FSR4 capture depth (R32_FLOAT) for the legacy prepare. `None` without a capture.
    pub raw_depth: Option<&'a Texture>,
    /// FSR4 capture camera MVs (R16G16_FLOAT) for the legacy prepare.
    pub raw_motion: Option<&'a Texture>,
    /// Shared G-buffer guides; `Some` selects the direct-diffuse/radiance route.
    pub gbuffer: Option<GbufferGuides<'a>>,
    /// RTGI shadowed radiance (radiance mode only).
    pub radiance: Option<&'a Texture>,
    /// RTGI unshadowed reference (radiance mode only).
    pub reference: Option<&'a Texture>,
    /// R16_FLOAT resolved-visibility output (`denoised` in Java).
    pub output: &'a Texture,
    pub render_size: (u32, u32),
    pub camera: RtDenoiseCamera,
    /// This frame's subpixel projection jitter in render pixels (the FSR4 capture's
    /// `jitterPx/jitterPy`), fed to the denoiser as `jitterOffsets` so temporal history is
    /// reprojected through the projection that actually rendered the frame. Zero when no
    /// capture exists (the legacy probe path).
    pub jitter: (f32, f32),
    pub frame_phase: u32,
    pub reset: bool,
}

/// One live dispatch's route/shape, for logs and the radiance readback.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveDispatchStats {
    pub route: LiveRoute,
    pub frame_index: u32,
    pub reset: bool,
    pub slot: usize,
    pub millis: f64,
    pub dispatches: u64,
}

/// Inputs for the four-signal path-tracing RR dispatch.
///
/// `signals_in` / `signals_out` are in AMD's canonical order:
/// `[DIRECT_DIFFUSE, DIRECT_SPECULAR, INDIRECT_DIFFUSE, INDIRECT_SPECULAR]`. All eight textures
/// are RGBA16F at `render_size`. The shared G-buffer guide slot supplies linear depth and motion
/// vectors and is also the fallback for normals/albedo; when `path_guides` is present at
/// `render_size`, its path-primary views replace the G-buffer normals, diffuse albedo and
/// specular albedo guides (PT-01). The signal RGB is the
/// first-bounce-albedo-free radiance contract (AMD RR 1.2.1 `denoising.md` 5.1.1): the path
/// shader removes first-bounce diffuse albedo and first-bounce specular F0 from every signal,
/// keeps subsequent-bounce albedo, and carries its primary-hit guide
/// (`diffuse R8|G8|B8, scalar F0 7 bits`) in the preserved direct-signal alphas:
/// `DirectDiffuse.a` = low binary16 word, `DirectSpecular.a` = high word, `0x7FFFFFFF` = sky.
/// `Dx12PathTracePass.COMPOSITE_PS` decodes that payload and multiplies `(direct + indirect)`
/// by `diffuseAlbedo` / `(directSpecular + indirectSpecular)` by `specularF0` after RR.
///
/// Indirect signals use alpha as the first-continuation ray hit distance; `0.0` is the
/// documented miss/sky and no-continuation sentinel (water/glass primary hits and
/// `maxBounces == 0` never trace a continuation). FFX preserves alpha on both indirect outputs.
/// Direct alpha is "undefined" to FFX and preserved on output, which is why the guide payload
/// can live there without adding a fifth resource or a new ABI.
pub struct PathTraceDenoiseInputs<'a> {
    pub context: &'a mut CommandContext,
    pub guides: GbufferGuides<'a>,
    /// Path-primary normals/diffuse/specular guide views (`u7..u9` in the path pipeline), or
    /// `None` to use the shared G-buffer views for all three. Size mismatches also fall back.
    pub path_guides: Option<PathPrimaryGuides<'a>>,
    pub signals_in: [&'a Texture; 4],
    pub signals_out: [&'a Texture; 4],
    pub render_size: (u32, u32),
    pub camera: RtDenoiseCamera,
    pub jitter: (f32, f32),
    pub reset: bool,
}

/// The four signal flags used by the path-tracing RR context.
pub const PATH_TRACE_RR_SIGNAL_FLAGS: u32 = FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
    | FFX_DENOISER_SIGNAL_DIRECT_SPECULAR
    | FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE
    | FFX_DENOISER_SIGNAL_INDIRECT_SPECULAR;

fn denoise_signal_name(flags: u32, fallback: RtDenoiseSignal) -> &'static str {
    if flags & FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE != 0 {
        "direct-diffuse"
    } else {
        fallback.name()
    }
}

fn live_route(inputs: &LiveDispatchInputs<'_>) -> Result<LiveRoute, FfxError> {
    if let Some(guides) = inputs.gbuffer.as_ref() {
        let size_ok = |texture: &Texture| {
            texture.width() == inputs.render_size.0 && texture.height() == inputs.render_size.1
        };
        if [
            guides.normals,
            guides.diffuse_albedo,
            guides.specular_albedo,
            guides.linear_depth,
            guides.motion,
        ]
        .iter()
        .all(|texture| size_ok(texture))
        {
            return choose_route(
                true,
                inputs.radiance.is_some() && inputs.reference.is_some(),
                false,
            );
        }
    }
    choose_route(
        false,
        false,
        inputs.raw_depth.is_some() && inputs.raw_motion.is_some(),
    )
}

/// Pure route rule (CPU-testable): G-buffer → direct-diffuse (radiance mode with the RTGI pair),
/// otherwise the capture depth+MV → legacy, otherwise the raw composite.
fn choose_route(
    has_gbuffer: bool,
    has_radiance_pair: bool,
    has_capture: bool,
) -> Result<LiveRoute, FfxError> {
    if has_gbuffer {
        return Ok(if has_radiance_pair {
            LiveRoute::Radiance
        } else {
            LiveRoute::DirectDiffuse
        });
    }
    if has_capture {
        return Ok(LiveRoute::Legacy);
    }
    Err(FfxError::Argument {
        message: "RayRegen: no usable guide set (need a ready shared G-buffer or the FSR4 \
                  capture depth+MV)"
            .to_owned(),
    })
}

fn transition_to(
    context: &mut CommandContext,
    texture: &Texture,
    target: ResourceUse,
) -> Result<(), FfxError> {
    context
        .transition_texture(texture, target)
        .map_err(|error| FfxError::Argument {
            message: format!("RayRegen: transition '{}': {error}", texture.debug_name()),
        })
}

/// Open the context's current list without keeping a mutable borrow (the clone owns a COM
/// reference; `ForeignDispatch`'s drop invalidates the cached draw state exactly like the
/// oracle's `rebindOwnDrawState`).
fn open_list(context: &mut CommandContext) -> Result<ID3D12GraphicsCommandList, FfxError> {
    let guard = ForeignDispatch::begin(context);
    guard
        .command_list()
        .cloned()
        .ok_or_else(|| FfxError::Argument {
            message: "RayRegen: no open command list".to_owned(),
        })
}

fn live_texture(
    device: &Device,
    ordinal: u32,
    width: u32,
    height: u32,
    label: &'static str,
) -> Result<Texture, FfxError> {
    let format = GpuFormat::try_new(ordinal).map_err(|error| FfxError::Argument {
        message: format!("RayRegen: GPU format {ordinal} for {label}: {error}"),
    })?;
    let description = TextureDescription::texture_2d(format, width, height)
        .map_err(|error| FfxError::Argument {
            message: format!("RayRegen: {label} description: {error}"),
        })?
        .with_usage(TextureUsage::NONE.with(TextureUsage::UAV))
        .map_err(|error| FfxError::Argument {
            message: format!("RayRegen: {label} UAV usage: {error}"),
        })?;
    Texture::create(device, &description).map_err(|error| FfxError::Argument {
        message: format!("RayRegen: create {label}: {error}"),
    })
}

fn create_counted_heap(device: &Device, count: u32) -> Result<ID3D12DescriptorHeap, FfxError> {
    let description = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: count,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: POD descriptor heap; the returned object owns its reference.
    unsafe {
        device
            .raw_device()
            .CreateDescriptorHeap(&description)
            .map_err(|error| FfxError::Hresult {
                call: "RayRegen CreateDescriptorHeap",
                code: error.code().0 as u32,
            })
    }
}

fn create_compute_root_signature(
    device: &Device,
    srv_count: u32,
    uav_count: u32,
    constants: u32,
) -> Result<ID3D12RootSignature, FfxError> {
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: srv_count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: uav_count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
    ];
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: windows::Win32::Graphics::Direct3D12::D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: constants,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[0],
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[1],
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let description = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the description and the ranges it points at outlive the call.
    unsafe {
        D3D12SerializeRootSignature(
            &description,
            D3D_ROOT_SIGNATURE_VERSION_1_0,
            &mut blob,
            Some(&mut errors),
        )
    }
    .map_err(|error| FfxError::Hresult {
        call: "RayRegen D3D12SerializeRootSignature",
        code: error.code().0 as u32,
    })?;
    let blob = blob.ok_or_else(|| FfxError::Argument {
        message: "RayRegen: root-signature serialiser returned no blob".to_owned(),
    })?;
    // SAFETY: the blob owns a valid serialized signature until it drops after the create.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `bytes` is a valid serialized root signature and the device is live.
    unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
        FfxError::Hresult {
            call: "RayRegen CreateRootSignature",
            code: error.code().0 as u32,
        }
    })
}

/// One compute PSO plus its descriptor heap (one ring slot per LIVE_SLOTS).
struct LivePass {
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    increment: u32,
    srv_count: u32,
    uav_count: u32,
    constants: u32,
    label: &'static str,
}

impl LivePass {
    fn create(
        device: &Device,
        shader: ShaderId,
        srv_count: u32,
        uav_count: u32,
        constants: u32,
        label: &'static str,
    ) -> Result<Self, FfxError> {
        let artifact =
            redstone_shaders::find_artifact(shader, None).ok_or_else(|| FfxError::Argument {
                message: format!(
                    "RayRegen: {} artifact unavailable (build without dxc.exe?); the live route \
                     falls back to the raw composite",
                    shader.slug()
                ),
            })?;
        let root = create_compute_root_signature(device, srv_count, uav_count, constants)?;
        // SAFETY: the DXIL bytes and root signature are alive for the call; `CS` describes them.
        let state = unsafe {
            device
                .raw_device()
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: artifact.bytes.as_ptr().cast(),
                        BytecodeLength: artifact.bytes.len(),
                    },
                    ..Default::default()
                })
        }
        .map_err(|error| FfxError::Hresult {
            call: "RayRegen CreateComputePipelineState",
            code: error.code().0 as u32,
        })?;
        let heap = create_counted_heap(device, (srv_count + uav_count) * LIVE_SLOTS as u32)?;
        // SAFETY: a live device only reads the descriptor increment.
        let increment = unsafe {
            device
                .raw_device()
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
        };
        evidence(format!(
            "[rt-denoise] live pipeline ready: shader={} entry=CSMain DXIL={} B rootSig=\
             b0/t0..t{}/u0..u{} constants={}D slots={} sha256:{}",
            shader.slug(),
            artifact.bytes.len(),
            srv_count.saturating_sub(1),
            uav_count.saturating_sub(1),
            constants,
            LIVE_SLOTS,
            &redstone_shaders::source_sha256(shader)[..16]
        ));
        Ok(Self {
            root,
            state,
            heap,
            increment,
            srv_count,
            uav_count,
            constants,
            label,
        })
    }

    fn base(&self, slot: usize) -> u32 {
        slot as u32 * (self.srv_count + self.uav_count)
    }

    fn cpu_handle(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: the heap is live; the getter only reads a handle value.
        let start = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() };
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: start.ptr + (index * self.increment) as usize,
        }
    }

    fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: the heap is live; the getter only reads a handle value.
        let start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() };
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: start.ptr + u64::from(index * self.increment),
        }
    }

    fn write_srv(&self, device: &Device, index: u32, texture: &Texture) {
        let description = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: texture.dxgi_format(),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        // SAFETY: the heap/descriptor are live and `texture` is a 2D SRV-capable resource.
        unsafe {
            device.raw_device().CreateShaderResourceView(
                texture.raw(),
                Some(&description),
                self.cpu_handle(index),
            );
        }
    }

    fn write_uav(&self, device: &Device, index: u32, texture: &Texture) {
        let description = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: texture.dxgi_format(),
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        };
        // SAFETY: the heap/descriptor are live and `texture` was created with UAV usage.
        unsafe {
            device.raw_device().CreateUnorderedAccessView(
                texture.raw(),
                None,
                Some(&description),
                self.cpu_handle(index),
            );
        }
    }

    fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        slot: usize,
        constants: &[f32],
        width: u32,
        height: u32,
    ) {
        debug_assert_eq!(constants.len(), self.constants as usize, "{}", self.label);
        let base = self.base(slot);
        let srv = self.gpu_handle(base);
        let uav = self.gpu_handle(base + self.srv_count);
        let heaps = [Some(self.heap.clone())];
        // SAFETY: every object is live; the heap/root signature/PSO match; the constant slice is
        // `len * 4` bytes and the runtime copies it before returning.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(&self.root);
            list.SetComputeRoot32BitConstants(
                0,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(1, srv);
            list.SetComputeRootDescriptorTable(2, uav);
            list.SetPipelineState(&self.state);
            list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
        }
    }
}

struct LegacySlot {
    linear_depth: Texture,
    normals: Texture,
    motion: Texture,
    signal: Texture,
    diffuse_albedo: Texture,
    specular_albedo: Texture,
}

impl LegacySlot {
    fn create(device: &Device, width: u32, height: u32) -> Result<Self, FfxError> {
        Ok(Self {
            linear_depth: live_texture(device, 44, width, height, "rr linearDepth")?,
            normals: live_texture(device, 43, width, height, "rr normals")?,
            motion: live_texture(device, 43, width, height, "rr motion")?,
            signal: live_texture(device, 40, width, height, "rr signal")?,
            diffuse_albedo: live_texture(device, 43, width, height, "rr diffuseAlbedo")?,
            specular_albedo: live_texture(device, 43, width, height, "rr specularAlbedo")?,
        })
    }
}

struct LegacyLive {
    pass: LivePass,
    slots: Vec<LegacySlot>,
}

struct GbufSlot {
    signal_rad: Texture,
    denoised_rad: Texture,
}

impl GbufSlot {
    fn create(device: &Device, width: u32, height: u32) -> Result<Self, FfxError> {
        Ok(Self {
            signal_rad: live_texture(device, 43, width, height, "rr signalRad")?,
            denoised_rad: live_texture(device, 43, width, height, "rr denoisedRad")?,
        })
    }
}

struct GbufLive {
    prepare: LivePass,
    resolve: LivePass,
    slots: Vec<GbufSlot>,
}

struct LiveState {
    route: LiveRoute,
    width: u32,
    height: u32,
    legacy: Option<LegacyLive>,
    gbuf: Option<GbufLive>,
}

impl LiveState {
    fn create(
        device: &Device,
        route: LiveRoute,
        width: u32,
        height: u32,
    ) -> Result<Self, FfxError> {
        if route.is_gbuffer() {
            let prepare = LivePass::create(
                device,
                ShaderId::RrGbufferPrepare,
                GBUF_SRV,
                GBUF_UAV,
                GBUF_CONSTANTS,
                "rr_gbuffer_prepare",
            )?;
            let resolve = LivePass::create(
                device,
                ShaderId::RrGbufferResolve,
                GBUF_SRV,
                GBUF_UAV,
                GBUF_CONSTANTS,
                "rr_gbuffer_resolve",
            )?;
            let mut slots = Vec::with_capacity(LIVE_SLOTS);
            for _ in 0..LIVE_SLOTS {
                slots.push(GbufSlot::create(device, width, height)?);
            }
            // Prepare owns u0 = signalRad, u1 = denoisedRad; both are fixed per slot.
            for (slot_index, slot) in slots.iter().enumerate() {
                let base = prepare.base(slot_index);
                prepare.write_uav(device, base + GBUF_SRV, &slot.signal_rad);
                prepare.write_uav(device, base + GBUF_SRV + 1, &slot.denoised_rad);
                let base = resolve.base(slot_index);
                resolve.write_uav(device, base + GBUF_SRV, &slot.signal_rad);
                resolve.write_uav(device, base + GBUF_SRV + 1, &slot.denoised_rad);
            }
            Ok(Self {
                route,
                width,
                height,
                legacy: None,
                gbuf: Some(GbufLive {
                    prepare,
                    resolve,
                    slots,
                }),
            })
        } else {
            let pass = LivePass::create(
                device,
                ShaderId::RrPrepare,
                LEGACY_PREPARE_SRV,
                LEGACY_PREPARE_UAV,
                LEGACY_PREPARE_CONSTANTS,
                "rr_prepare",
            )?;
            let mut slots = Vec::with_capacity(LIVE_SLOTS);
            for _ in 0..LIVE_SLOTS {
                slots.push(LegacySlot::create(device, width, height)?);
            }
            for (slot_index, slot) in slots.iter().enumerate() {
                let base = pass.base(slot_index);
                const UAVS: [&str; 6] = [
                    "linearDepth",
                    "normals",
                    "motion",
                    "signal",
                    "diffuseAlbedo",
                    "specularAlbedo",
                ];
                let _ = UAVS;
                pass.write_uav(device, base + LEGACY_PREPARE_SRV, &slot.linear_depth);
                pass.write_uav(device, base + LEGACY_PREPARE_SRV + 1, &slot.normals);
                pass.write_uav(device, base + LEGACY_PREPARE_SRV + 2, &slot.motion);
                pass.write_uav(device, base + LEGACY_PREPARE_SRV + 3, &slot.signal);
                pass.write_uav(device, base + LEGACY_PREPARE_SRV + 4, &slot.diffuse_albedo);
                pass.write_uav(device, base + LEGACY_PREPARE_SRV + 5, &slot.specular_albedo);
            }
            Ok(Self {
                route,
                width,
                height,
                legacy: Some(LegacyLive { pass, slots }),
                gbuf: None,
            })
        }
    }
}

/// The last live dispatch, used by the blocking radiance readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LastLiveDispatch {
    state: usize,
    slot: usize,
    route: LiveRoute,
}

impl RayRegenRuntime {
    /// Find or create the live resources for `(route family, size)`.
    ///
    /// Old states are kept in `self.live` (never freed eagerly): a resize or a route switch
    /// allocates a new set, so a command list still in flight can never reference a freed
    /// texture. The cost is bounded by the number of distinct sizes/routes in a session.
    fn ensure_live_state(
        &mut self,
        device: &Device,
        route: LiveRoute,
        size: (u32, u32),
    ) -> Result<usize, FfxError> {
        if let Some(index) = self.live.iter().position(|state| {
            state.width == size.0
                && state.height == size.1
                && state.route.is_gbuffer() == route.is_gbuffer()
        }) {
            return Ok(index);
        }
        let state = LiveState::create(device, route, size.0, size.1)?;
        self.live.push(state);
        Ok(self.live.len() - 1)
    }

    /// One live Ray Regeneration frame: prepare → denoiser → (resolve).
    ///
    /// The route is selected automatically: a ready shared G-buffer (and matching render size)
    /// selects the direct-diffuse/radiance contract; otherwise the FSR4 capture depth+MV select
    /// the frozen legacy visibility contract. Both record into `inputs.context`'s open list and
    /// leave the resolved visibility in `inputs.output` (`PIXEL|NON_PIXEL_SHADER_RESOURCE`).
    ///
    /// `Err(ContextRecreateRequired)` means the caller must wait for the GPU to idle, call
    /// [`Self::shutdown`], and retry — a route switch changes the denoiser's signal set, and the
    /// frozen host destroys/recreates its context for that under `deviceWaitIdle`.
    pub fn dispatch_live(
        &mut self,
        device: &Device,
        inputs: &mut LiveDispatchInputs<'_>,
    ) -> Result<LiveDispatchStats, FfxError> {
        if !self.config.enabled {
            return Err(FfxError::Disabled {
                reason: "rt_denoise is not enabled".to_owned(),
            });
        }
        let (width, height) = inputs.render_size;
        if width == 0 || height == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen: zero render size".to_owned(),
            });
        }
        let route = live_route(inputs)?;
        self.ensure_context_flags(
            device.raw_device(),
            (width, height),
            route.signal_flags(&self.config),
        )?;
        let state_index = self.ensure_live_state(device, route, (width, height))?;
        let slot = inputs.context.current_slot() % LIVE_SLOTS;

        // A resize or a route/mode change invalidates the denoiser history exactly like the
        // frozen host's guide-resource reset; without it the first frame reprojects the old mask.
        let graph_changed =
            self.last_live_size != Some((width, height)) || self.last_live_route != Some(route);
        self.last_live_size = Some((width, height));
        self.last_live_route = Some(route);
        let reset = inputs.reset || self.needs_reset || graph_changed;
        if reset {
            self.frame_index = 0;
            self.previous_position = None;
        } else {
            self.frame_index = self.frame_index.saturating_add(1);
        }
        let frame_index = self.frame_index;
        let previous = self.previous_position.unwrap_or(inputs.camera.position);
        self.previous_position = Some(inputs.camera.position);
        let camera_position_delta = if reset {
            [0.0; 3]
        } else {
            [
                previous[0] - inputs.camera.position[0],
                previous[1] - inputs.camera.position[1],
                previous[2] - inputs.camera.position[2],
            ]
        };
        let config = self.config;
        let started = Instant::now();

        let RayRegenRuntime {
            live,
            library,
            context,
            needs_reset,
            dispatches,
            last_dispatch_log,
            disabled,
            provider,
            last_live,
            ..
        } = self;
        let denoiser = context.as_ref().ok_or(FfxError::NotLoaded)?;
        let library = library.as_ref().ok_or(FfxError::NotLoaded)?;
        let state = &mut live[state_index];
        let list = open_list(inputs.context)?;
        let outcome = match route {
            LiveRoute::Legacy => record_legacy_frame(
                device,
                config,
                state,
                inputs,
                &list,
                slot,
                frame_index,
                reset,
                camera_position_delta,
                library,
                denoiser,
                (width, height),
            ),
            LiveRoute::DirectDiffuse | LiveRoute::Radiance => record_gbuffer_frame(
                device,
                config,
                state,
                inputs,
                &list,
                slot,
                frame_index,
                reset,
                camera_position_delta,
                library,
                denoiser,
                (width, height),
            ),
        };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => {
                *needs_reset = false;
                *dispatches = dispatches.saturating_add(1);
                *last_live = Some(LastLiveDispatch {
                    state: state_index,
                    slot,
                    route,
                });
                let signal = match route {
                    LiveRoute::Legacy => match self.config.signal {
                        RtDenoiseSignal::DominantLight => "R16_FLOAT(hitDistance)",
                        _ => "R16_FLOAT(visibility)",
                    },
                    _ => "RGBA16F(radiance)",
                };
                let line = format!(
                    "[rt-denoise] dispatch ok: {width}x{height} route={} signal={} frame={} \
                     reset={} jitter=({:.2},{:.2}) slot={} provider='{}' ({millis:.2} ms, \
                     dispatches={})",
                    route.name(),
                    signal,
                    frame_index,
                    u8::from(reset),
                    inputs.jitter.0,
                    inputs.jitter.1,
                    slot,
                    provider
                        .as_ref()
                        .map_or("(unknown)", |provider| provider.name.as_str()),
                    *dispatches
                );
                if (*dispatches == 1 || *dispatches % 600 == 0)
                    && last_dispatch_log.as_deref() != Some(&line)
                {
                    evidence(&line);
                    *last_dispatch_log = Some(line);
                }
                Ok(LiveDispatchStats {
                    route,
                    frame_index,
                    reset,
                    slot,
                    millis,
                    dispatches: *dispatches,
                })
            }
            Err(FfxError::DispatchCrashed) => {
                let reason = "ffxDispatch raised a native exception (SEH)".to_owned();
                *disabled = Some(reason.clone());
                *needs_reset = true;
                evidence(format!(
                    "[rt-denoise] {reason}; render={width}x{height} route={} -> Ray Regeneration \
                     disabled for this process (raw composite stays in use)",
                    route.name()
                ));
                Err(FfxError::DispatchCrashed)
            }
            Err(error) => {
                *needs_reset = true;
                let line = format!(
                    "[rt-denoise] live dispatch failed (route={}): {error}",
                    route.name()
                );
                if last_dispatch_log.as_deref() != Some(&line) {
                    evidence(&line);
                    *last_dispatch_log = Some(line);
                }
                Err(error)
            }
        }
    }
}

fn live_guide(
    role: &'static str,
    texture: &Texture,
    state: u32,
) -> Result<FfxApiResource, FfxError> {
    // SAFETY: the texture is live for this call; `guide_resource` only reads GetDesc and rejects
    // depth-aspect formats before the provider can see them.
    unsafe { guide_resource(role, texture.raw(), state) }
}

/// Build the CPU-side denoiser descriptor (everything except the command list).
///
/// Split out so a CPU test can pin the contract fields (`jitterOffsets`, the linear depth
/// bounds, the reset flag and the camera delta) without a D3D12 device.
fn live_denoiser_desc(
    guides: &[FfxApiResource; 5],
    camera: &RtDenoiseCamera,
    render_size: (u32, u32),
    frame_index: u32,
    reset: bool,
    camera_position_delta: [f32; 3],
    jitter: (f32, f32),
) -> DispatchDescDenoiser {
    DispatchDescDenoiser {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER,
            next: ptr::null_mut(),
        },
        command_list: ptr::null_mut(),
        linear_depth: guides[0],
        motion_vectors: guides[1],
        normals: guides[2],
        specular_albedo: guides[3],
        diffuse_albedo: guides[4],
        motion_vector_scale: FfxApiFloatCoords3D {
            x: 1.0,
            y: 1.0,
            z: 1.0,
        },
        // `ffx_denoiser.h`: "The subpixel jitter offset applied to the camera projection.
        // (Expressed in screen pixels)". The frame IS jittered (the FSR4 Halton jitter mutates
        // the world projection), so a constant (0,0) misstates the projection the denoiser
        // must reproject history with. The frozen C++ host passes the capture's `jitterPx/Py`;
        // this is the same quantity.
        jitter_offsets: FfxApiFloatCoords2D {
            x: jitter.0,
            y: jitter.1,
        },
        camera_position_delta: FfxApiFloatCoords3D {
            x: camera_position_delta[0],
            y: camera_position_delta[1],
            z: camera_position_delta[2],
        },
        view: camera.view,
        projection: camera.projection,
        linear_depth_bounds: LINEAR_DEPTH_BOUNDS,
        render_size: FfxApiDimensions2D {
            width: render_size.0,
            height: render_size.1,
        },
        frame_index,
        flags: if reset {
            FFX_DENOISER_DISPATCH_RESET
        } else {
            0
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn live_common_desc(
    list: &ID3D12GraphicsCommandList,
    guides: &[FfxApiResource; 5],
    camera: &RtDenoiseCamera,
    render_size: (u32, u32),
    frame_index: u32,
    reset: bool,
    camera_position_delta: [f32; 3],
    jitter: (f32, f32),
) -> DispatchDescDenoiser {
    let mut desc = live_denoiser_desc(
        guides,
        camera,
        render_size,
        frame_index,
        reset,
        camera_position_delta,
        jitter,
    );
    desc.command_list = Interface::as_raw(list);
    desc
}

fn run_guarded(
    context: &mut CommandContext,
    library: &FfxLibrary,
    denoiser: &DenoiserContext,
    desc: &mut DispatchDescDenoiser,
) -> Result<(), FfxError> {
    // The guard snapshots the list and invalidates the cached draw state on drop, i.e. the
    // manifest's `rebindOwnDrawState` discipline, even when the provider faults.
    let guard = ForeignDispatch::begin(context);
    // SAFETY: `library` owns the resolved `ffxDispatch`, `denoiser` is the live context created by
    // that library, and `desc` (with its chained signal descriptor) is a fully initialised
    // `repr(C)` chain that outlives the call. The SEH shim catches native faults.
    let outcome = unsafe { guarded::dispatch_guarded(library, denoiser.raw(), &desc.header) };
    drop(guard);
    outcome
}

fn sun_towards(light_direction: [f32; 3]) -> [f32; 3] {
    let mut direction = [
        -light_direction[0],
        -light_direction[1],
        -light_direction[2],
    ];
    let length =
        (direction[0] * direction[0] + direction[1] * direction[1] + direction[2] * direction[2])
            .sqrt();
    if length < 1e-6 {
        [0.0, 1.0, 0.0]
    } else {
        direction[0] /= length;
        direction[1] /= length;
        direction[2] /= length;
        direction
    }
}

fn transition_guides(
    context: &mut CommandContext,
    textures: &[&Texture],
    target: ResourceUse,
) -> Result<(), FfxError> {
    for texture in textures {
        transition_to(context, texture, target)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_legacy_frame(
    device: &Device,
    config: RtDenoiseConfig,
    state: &mut LiveState,
    inputs: &mut LiveDispatchInputs<'_>,
    list: &ID3D12GraphicsCommandList,
    slot: usize,
    frame_index: u32,
    reset: bool,
    camera_position_delta: [f32; 3],
    library: &FfxLibrary,
    denoiser: &DenoiserContext,
    render_size: (u32, u32),
) -> Result<(), FfxError> {
    let legacy = state.legacy.as_mut().ok_or_else(|| FfxError::Argument {
        message: "RayRegen: legacy live state missing".to_owned(),
    })?;
    let (Some(raw_depth), Some(raw_motion)) = (inputs.raw_depth, inputs.raw_motion) else {
        return Err(FfxError::Argument {
            message: "RayRegen: legacy route needs the FSR4 capture depth and MVs".to_owned(),
        });
    };
    let guides = &legacy.slots[slot];
    let uav_guides: [&Texture; 6] = [
        &guides.linear_depth,
        &guides.normals,
        &guides.motion,
        &guides.signal,
        &guides.diffuse_albedo,
        &guides.specular_albedo,
    ];
    {
        let context = &mut *inputs.context;
        transition_to(context, inputs.visibility, ResourceUse::ShaderRead)?;
        transition_to(context, raw_depth, ResourceUse::ShaderRead)?;
        transition_to(context, raw_motion, ResourceUse::ShaderRead)?;
        transition_guides(context, &uav_guides, ResourceUse::UnorderedAccess)?;
        transition_to(context, inputs.output, ResourceUse::UnorderedAccess)?;
    }
    let base = legacy.pass.base(slot);
    legacy.pass.write_srv(device, base, raw_depth);
    legacy.pass.write_srv(device, base + 1, raw_motion);
    legacy.pass.write_srv(device, base + 2, inputs.visibility);

    let mut constants = [0.0f32; LEGACY_PREPARE_CONSTANTS as usize];
    constants[0..16].copy_from_slice(&inputs.camera.view_proj.to_row_major());
    constants[16..32].copy_from_slice(&inputs.camera.inv_view_proj.to_row_major());
    constants[32..48].copy_from_slice(&inputs.camera.prev_view_proj.to_row_major());
    constants[48..51].copy_from_slice(&inputs.camera.position);
    constants[51] = 1.0;
    constants[52] = render_size.0 as f32;
    constants[53] = render_size.1 as f32;
    constants[54] = SYNTH_ROUGHNESS;
    constants[55] = if config.signal == RtDenoiseSignal::DominantLight {
        1.0
    } else {
        0.0
    };
    constants[56] = config.diffuse_albedo;
    constants[57] = config.specular_albedo;
    constants[58] = config.penumbra_pixels;
    constants[59] = inputs.frame_phase as f32;
    legacy
        .pass
        .record(list, slot, &constants, render_size.0, render_size.1);
    for texture in uav_guides {
        record_uav_barrier(list, texture.raw());
    }
    {
        let context = &mut *inputs.context;
        transition_guides(context, &uav_guides, ResourceUse::ShaderRead)?;
    }

    let signal_in = live_guide(
        "signal",
        &guides.signal,
        FFX_API_RESOURCE_STATE_COMPUTE_READ,
    )?;
    let output = live_guide(
        "output",
        inputs.output,
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
    )?;
    let desc_guides = [
        live_guide(
            "linearDepth",
            &guides.linear_depth,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "motionVectors",
            &guides.motion,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "normals",
            &guides.normals,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "specularAlbedo",
            &guides.specular_albedo,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "diffuseAlbedo",
            &guides.diffuse_albedo,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
    ];
    let mut desc = live_common_desc(
        list,
        &desc_guides,
        &inputs.camera,
        render_size,
        frame_index,
        reset,
        camera_position_delta,
        inputs.jitter,
    );
    let signal = FfxApiDenoiserSignal {
        input: signal_in,
        output,
        checkerboard_origin: 0,
    };
    let mut dominant = DispatchDescDenoiserDominantLight {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT,
            next: ptr::null_mut(),
        },
        signal,
        direction: FfxApiFloatCoords3D {
            x: inputs.camera.light_direction[0],
            y: inputs.camera.light_direction[1],
            z: inputs.camera.light_direction[2],
        },
        emission: FfxApiFloatCoords3D {
            x: 1.0,
            y: 1.0,
            z: 1.0,
        },
        angular_radius: config.angular_radius,
    };
    let mut ambient = DispatchDescDenoiserAmbientOcclusion {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION,
            next: ptr::null_mut(),
        },
        signal,
    };
    let mut specular = DispatchDescDenoiserSpecularOcclusion {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION,
            next: ptr::null_mut(),
        },
        signal,
    };
    match config.signal {
        RtDenoiseSignal::DominantLight => {
            // The synthesised albedo is raw, so the descriptor explicitly disables the default
            // sqrt encoding (`fsr_ray_regeneration.cpp:2041-2045`).
            desc.flags |= FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO;
            desc.header.next = &mut dominant.header;
        }
        RtDenoiseSignal::AmbientOcclusion => {
            desc.specular_albedo = FfxApiResource::default();
            desc.diffuse_albedo = FfxApiResource::default();
            desc.header.next = &mut ambient.header;
        }
        RtDenoiseSignal::SpecularOcclusion => {
            desc.specular_albedo = FfxApiResource::default();
            desc.diffuse_albedo = FfxApiResource::default();
            desc.header.next = &mut specular.header;
        }
    }
    let context = &mut *inputs.context;
    run_guarded(context, library, denoiser, &mut desc)?;
    transition_to(context, inputs.output, ResourceUse::ShaderRead)?;
    Ok(())
}

/// Pack the 16-DWORD RR G-buffer prepare/resolve constant block.
///
/// Layout shared by `rr_gbuffer_prepare.hlsl` and `rr_gbuffer_resolve.hlsl`: `gSize` (4),
/// `gSun` (4), `gParams` (4: mode, epsilon, gain, radiance mode) and `gPad` (4). `gPad.x` is the
/// `DX12_RT_COMPOSITE` opt-in word (1 = unmodulated DIRECT_DIFFUSE contract, 0 = shipped
/// albedo-modulated path); `gPad.yzw` stay zero.
#[allow(clippy::too_many_arguments)]
fn gbuf_pass_constants(
    width: u32,
    height: u32,
    sun: [f32; 3],
    mode: f32,
    epsilon: f32,
    gain: f32,
    radiance_mode: f32,
    rt_composite: bool,
) -> [f32; 16] {
    let inv_w = 1.0 / width as f32;
    let inv_h = 1.0 / height as f32;
    [
        width as f32,
        height as f32,
        inv_w,
        inv_h,
        sun[0],
        sun[1],
        sun[2],
        1.0,
        mode,
        epsilon,
        gain,
        radiance_mode,
        if rt_composite { 1.0 } else { 0.0 },
        0.0,
        0.0,
        0.0,
    ]
}

#[allow(clippy::too_many_arguments)]
fn record_gbuffer_frame(
    device: &Device,
    config: RtDenoiseConfig,
    state: &mut LiveState,
    inputs: &mut LiveDispatchInputs<'_>,
    list: &ID3D12GraphicsCommandList,
    slot: usize,
    frame_index: u32,
    reset: bool,
    camera_position_delta: [f32; 3],
    library: &FfxLibrary,
    denoiser: &DenoiserContext,
    render_size: (u32, u32),
) -> Result<(), FfxError> {
    let gbuf = state.gbuf.as_mut().ok_or_else(|| FfxError::Argument {
        message: "RayRegen: G-buffer live state missing".to_owned(),
    })?;
    let Some(shared) = inputs.gbuffer.as_ref() else {
        return Err(FfxError::Argument {
            message: "RayRegen: G-buffer route needs the shared guide textures".to_owned(),
        });
    };
    let radiance_mode = inputs.radiance.is_some() && inputs.reference.is_some();
    let guides = &gbuf.slots[slot];
    let shared_textures = [
        shared.normals,
        shared.diffuse_albedo,
        shared.specular_albedo,
        shared.linear_depth,
        shared.motion,
        inputs.visibility,
    ];
    {
        let context = &mut *inputs.context;
        transition_guides(context, &shared_textures, ResourceUse::ShaderRead)?;
        if let (Some(radiance), Some(reference)) = (inputs.radiance, inputs.reference) {
            transition_to(context, radiance, ResourceUse::ShaderRead)?;
            transition_to(context, reference, ResourceUse::ShaderRead)?;
        }
        transition_to(context, &guides.signal_rad, ResourceUse::UnorderedAccess)?;
        transition_to(context, &guides.denoised_rad, ResourceUse::UnorderedAccess)?;
        transition_to(context, inputs.output, ResourceUse::UnorderedAccess)?;
    }
    let sun = sun_towards(inputs.camera.light_direction);
    let (width, height) = render_size;
    let radiance_mode_value = f32::from(u8::from(radiance_mode));

    // ---- 1) direct-diffuse radiance prepare ----
    let base = gbuf.prepare.base(slot);
    gbuf.prepare.write_srv(device, base, shared.normals);
    gbuf.prepare
        .write_srv(device, base + 1, shared.diffuse_albedo);
    gbuf.prepare.write_srv(device, base + 2, inputs.visibility);
    gbuf.prepare.write_srv(device, base + 3, shared.normals);
    gbuf.prepare
        .write_srv(device, base + 4, shared.diffuse_albedo);
    gbuf.prepare
        .write_srv(device, base + 5, shared.linear_depth);
    gbuf.prepare.write_srv(
        device,
        base + 6,
        inputs.radiance.unwrap_or(shared.diffuse_albedo),
    );
    gbuf.prepare.write_srv(
        device,
        base + 7,
        inputs.reference.unwrap_or(shared.specular_albedo),
    );
    let prepare_constants = gbuf_pass_constants(
        width,
        height,
        sun,
        0.0,
        GBUF_RESOLVE_EPSILON,
        config.gbuf_resolve_gain,
        radiance_mode_value,
        config.rt_composite,
    );
    gbuf.prepare
        .record(list, slot, &prepare_constants, width, height);
    record_uav_barrier(list, guides.signal_rad.raw());
    {
        let context = &mut *inputs.context;
        transition_to(context, &guides.signal_rad, ResourceUse::ShaderRead)?;
    }

    // ---- 2) AMD denoiser, DIRECT_DIFFUSE radiance contract ----
    let desc_guides = [
        live_guide(
            "linearDepth",
            shared.linear_depth,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "motionVectors",
            shared.motion,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "normals",
            shared.normals,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "specularAlbedo",
            shared.specular_albedo,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
        live_guide(
            "diffuseAlbedo",
            shared.diffuse_albedo,
            FFX_API_RESOURCE_STATE_COMPUTE_READ,
        )?,
    ];
    let mut desc = live_common_desc(
        list,
        &desc_guides,
        &inputs.camera,
        render_size,
        frame_index,
        reset,
        camera_position_delta,
        inputs.jitter,
    );
    let mut direct = DispatchDescDenoiserDirectDiffuse {
        header: FfxApiHeader {
            r#type: FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE,
            next: ptr::null_mut(),
        },
        signal: FfxApiDenoiserSignal {
            input: live_guide(
                "signal",
                &guides.signal_rad,
                FFX_API_RESOURCE_STATE_COMPUTE_READ,
            )?,
            output: live_guide(
                "output",
                &guides.denoised_rad,
                FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
            )?,
            checkerboard_origin: 0,
        },
    };
    desc.header.next = &mut direct.header;
    {
        let context = &mut *inputs.context;
        run_guarded(context, library, denoiser, &mut desc)?;
    }

    // ---- 3) radiance -> visibility resolve into the caller's output ----
    {
        let context = &mut *inputs.context;
        transition_to(context, &guides.denoised_rad, ResourceUse::ShaderRead)?;
        transition_to(context, inputs.output, ResourceUse::UnorderedAccess)?;
    }
    let base = gbuf.resolve.base(slot);
    gbuf.resolve.write_srv(device, base, shared.normals);
    gbuf.resolve
        .write_srv(device, base + 1, shared.diffuse_albedo);
    gbuf.resolve.write_srv(device, base + 2, inputs.visibility);
    gbuf.resolve.write_srv(device, base + 3, &guides.signal_rad);
    gbuf.resolve
        .write_srv(device, base + 4, &guides.denoised_rad);
    gbuf.resolve
        .write_srv(device, base + 5, shared.linear_depth);
    gbuf.resolve.write_srv(device, base + 6, &guides.signal_rad);
    gbuf.resolve.write_srv(
        device,
        base + 7,
        inputs.reference.unwrap_or(shared.diffuse_albedo),
    );
    gbuf.resolve
        .write_uav(device, base + GBUF_SRV + 1, inputs.output);
    let resolve_constants = gbuf_pass_constants(
        width,
        height,
        sun,
        1.0,
        GBUF_RESOLVE_EPSILON,
        config.gbuf_resolve_gain,
        radiance_mode_value,
        config.rt_composite,
    );
    gbuf.resolve
        .record(list, slot, &resolve_constants, width, height);
    record_uav_barrier(list, inputs.output.raw());
    let context = &mut *inputs.context;
    transition_to(context, inputs.output, ResourceUse::ShaderRead)?;
    Ok(())
}

/// Blocking summary of the direct-diffuse radiance ring (`dx12RtDenoiseRadianceStats`).
///
/// The frozen host reads the current slot's `signalRad`/`denoisedRad` RGBA16F textures back and
/// reports the mean radiance, the per-pixel transfer ratio and the covered population
/// (`fsr_ray_regeneration.cpp:2558-2729`). The Java mask series calls this from the diagnostics
/// path only; it waits for the GPU, so it must never run inside a sampled window.
#[derive(Debug, Clone, PartialEq)]
pub struct RadianceStats {
    pub slot: usize,
    pub width: u32,
    pub height: u32,
    pub mean_raw: f64,
    pub mean_denoised: f64,
    pub max_raw: f64,
    pub max_denoised: f64,
    /// `mean(denoised) / mean(raw)` — the denoiser's scale preservation.
    pub ratio_means: f64,
    /// Mean of the per-pixel `denoised/raw` ratio over lit pixels.
    pub mean_ratio: f64,
    pub within_5_percent: f64,
    pub coverage_percent: f64,
    pub preserves_scale: bool,
}

impl RadianceStats {
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "rt-radiance slot={} {}x{} meanRaw={:.4} meanDen={:.4} maxRaw={:.3} maxDen={:.3} | \
             ratio(means)={:.3} mean(den/raw)={:.3} within5%={:.1}% coverage={:.1}% -> {}",
            self.slot,
            self.width,
            self.height,
            self.mean_raw,
            self.mean_denoised,
            self.max_raw,
            self.max_denoised,
            self.ratio_means,
            self.mean_ratio,
            self.within_5_percent,
            self.coverage_percent,
            if self.preserves_scale {
                "denoiser preserves radiance scale"
            } else {
                "SCALE MISMATCH/ warm-up"
            }
        )
    }
}

impl RayRegenRuntime {
    /// Read the last direct-diffuse radiance ring back (blocking; diagnostics only).
    pub fn readback_radiance_stats(&self, device: &Device) -> Result<RadianceStats, FfxError> {
        let last = self.last_live.ok_or_else(|| FfxError::Argument {
            message: "no direct-diffuse dispatch yet (legacy visibility path)".to_owned(),
        })?;
        if !last.route.is_gbuffer() {
            return Err(FfxError::Argument {
                message: "no direct-diffuse dispatch yet (legacy visibility path)".to_owned(),
            });
        }
        let state = self
            .live
            .get(last.state)
            .ok_or_else(|| FfxError::Argument {
                message: "radiance ring state missing".to_owned(),
            })?;
        let gbuf = state.gbuf.as_ref().ok_or_else(|| FfxError::Argument {
            message: "radiance ring not allocated".to_owned(),
        })?;
        let slot = gbuf
            .slots
            .get(last.slot)
            .ok_or_else(|| FfxError::Argument {
                message: "radiance ring slot missing".to_owned(),
            })?;
        let width = slot.signal_rad.width();
        let height = slot.signal_rad.height();
        let (raw, denoised) = read_rgba16_pair(device, &slot.signal_rad, &slot.denoised_rad)?;
        let pixels = f64::from(width) * f64::from(height);
        let mut sum_raw = 0.0f64;
        let mut sum_denoised = 0.0f64;
        let mut max_raw = 0.0f64;
        let mut max_denoised = 0.0f64;
        let mut covered = 0u64;
        let mut ratio_count = 0u64;
        let mut close_count = 0u64;
        let mut ratio_sum = 0.0f64;
        const COVERED_EPSILON: f64 = 1.0 / 512.0;
        for (raw, denoised) in raw.iter().zip(denoised.iter()) {
            let raw = f64::from(*raw);
            let denoised = f64::from(*denoised);
            sum_raw += raw;
            sum_denoised += denoised;
            max_raw = max_raw.max(raw);
            max_denoised = max_denoised.max(denoised);
            if raw > COVERED_EPSILON {
                covered += 1;
                let ratio = denoised / raw;
                ratio_sum += ratio;
                ratio_count += 1;
                if (0.95..1.05).contains(&ratio) {
                    close_count += 1;
                }
            }
        }
        let mean_raw = sum_raw / pixels;
        let mean_denoised = sum_denoised / pixels;
        let ratio_means = if mean_raw > 1e-6 {
            mean_denoised / mean_raw
        } else {
            0.0
        };
        Ok(RadianceStats {
            slot: last.slot,
            width,
            height,
            mean_raw,
            mean_denoised,
            max_raw,
            max_denoised,
            ratio_means,
            mean_ratio: if ratio_count > 0 {
                ratio_sum / ratio_count as f64
            } else {
                0.0
            },
            within_5_percent: if covered > 0 {
                100.0 * close_count as f64 / covered as f64
            } else {
                0.0
            },
            coverage_percent: if pixels > 0.0 {
                100.0 * covered as f64 / pixels
            } else {
                0.0
            },
            preserves_scale: (0.9..1.1).contains(&ratio_means),
        })
    }
}

/// Copy two RGBA16F textures into readback memory and return the per-pixel RGB sums.
fn read_rgba16_pair(
    device: &Device,
    first: &Texture,
    second: &Texture,
) -> Result<(Vec<f32>, Vec<f32>), FfxError> {
    let width = first.width();
    let height = first.height();
    if second.width() != width || second.height() != height {
        return Err(FfxError::Argument {
            message: "RayRegen: radiance ring size mismatch".to_owned(),
        });
    }
    device
        .wait_idle(Some(Duration::from_secs(60)))
        .map_err(|error| FfxError::Argument {
            message: format!("RayRegen: radiance readback wait_idle: {error}"),
        })?;
    // SAFETY: POD command objects; the allocator/list outlive the submission below.
    let allocator: ID3D12CommandAllocator = unsafe {
        device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(|error| FfxError::Hresult {
                call: "RayRegen radiance allocator",
                code: error.code().0 as u32,
            })?
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|error| FfxError::Hresult {
                call: "RayRegen radiance list",
                code: error.code().0 as u32,
            })?
    };
    let mut staging = Vec::with_capacity(2);
    for texture in [first, second] {
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut rows = 0u32;
        let mut row_bytes = 0u64;
        let mut total_bytes = 0u64;
        let desc = unsafe { texture.raw().GetDesc() };
        // SAFETY: the out pointers are valid for the call.
        unsafe {
            device.raw_device().GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut total_bytes),
            );
        }
        let _ = rows;
        let _ = row_bytes;
        if total_bytes == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen: radiance footprint is zero".to_owned(),
            });
        }
        let staging_resource = readback_buffer(device, total_bytes)?;
        record_transition(
            &list,
            texture.raw(),
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(staging_resource.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(texture.raw().clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        // SAFETY: both locations name live resources in the states just recorded.
        unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
        // SAFETY: the two location structs are no longer used; each owns one reference.
        unsafe {
            drop(ManuallyDrop::into_inner(ptr::read(&dst.pResource)));
            drop(ManuallyDrop::into_inner(ptr::read(&src.pResource)));
        }
        // Restore the texture to `COMMON`, the state the live path's W2 tracker believes it is in
        // between frames: the end-of-list restore returns every tracked resource to `COMMON`, and
        // this diagnostic list is not part of that context. Leaving it in `SHADER_RESOURCE` here
        // made the **next** poll (same list shape, `COMMON -> COPY_SOURCE`) a debug-layer ERROR 527
        // (`Before COMMON` vs the SRV this list left behind), twice per poll — the in-game
        // `dx12-tex#4030..#4033 fmt=43 usage=0x20` errors. The RR dispatch of the next frame also
        // transitions from the tracker's `COMMON`, so `COMMON` is the consistent end state.
        record_transition(
            &list,
            texture.raw(),
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        );
        staging.push((staging_resource, footprint, total_bytes));
    }
    submit_and_wait(device, &allocator, &list, "radiance readback")?;
    let mut outputs = Vec::with_capacity(2);
    for (resource, footprint, total_bytes) in staging {
        let mut mapped: *mut std::ffi::c_void = ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: total_bytes as usize,
        };
        // SAFETY: the readback resource is complete (fence waited) and mapped once.
        unsafe {
            resource
                .Map(
                    0,
                    Some(&range as *const D3D12_RANGE),
                    Some(&mut mapped as *mut _),
                )
                .map_err(|error| FfxError::Hresult {
                    call: "RayRegen radiance Map",
                    code: error.code().0 as u32,
                })?;
        }
        let pitch = footprint.Footprint.RowPitch as usize;
        let offset = footprint.Offset as usize;
        let span = offset
            .saturating_add(pitch.saturating_mul(height as usize))
            .min(total_bytes as usize);
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (mapped as *const u8).add(offset),
                span.saturating_sub(offset),
            )
        };
        let mut sums = vec![0.0f32; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let index = y * pitch + x * 8;
                if index + 8 > bytes.len() {
                    continue;
                }
                let mut sum = 0.0f32;
                for channel in 0..3 {
                    let bits = u16::from_le_bytes([
                        bytes[index + channel * 2],
                        bytes[index + channel * 2 + 1],
                    ]);
                    sum += half_to_f32(bits);
                }
                sums[y * width as usize + x] = if sum >= 0.0 { sum } else { 0.0 };
            }
        }
        // SAFETY: the mapping is no longer read after this call.
        unsafe {
            let no_write = D3D12_RANGE { Begin: 0, End: 0 };
            resource.Unmap(0, Some(&no_write as *const D3D12_RANGE));
        }
        outputs.push(sums);
    }
    let second_output = outputs.pop().unwrap_or_default();
    let first_output = outputs.pop().unwrap_or_default();
    Ok((first_output, second_output))
}

// ---------------------------------------------------------------------------------------------
// Synthetic live G-buffer probe
// ---------------------------------------------------------------------------------------------

const LIVE_PROBE_WIDTH: u32 = 640;
const LIVE_PROBE_HEIGHT: u32 = 360;
const LIVE_PROBE_FRAMES: u32 = 12;

/// The synthetic G-buffer/mask the live probe uploads.
struct SyntheticScene {
    normals: Vec<u16>,
    diffuse_albedo: Vec<u16>,
    specular_albedo: Vec<u16>,
    linear_depth: Vec<f32>,
    motion: Vec<u16>,
    visibility: Vec<u16>,
    /// Mean of the raw visibility values (0/1 per pixel, sky = 1).
    raw_mean: f64,
    /// First row of the sky region (0 = sky).
    sky_rows: u32,
}

fn hash_unit(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2545_F491);
    h ^= h >> 13;
    (h & 0x00ff_ffff) as f32 / 16_777_215.0
}

fn f32_to_half_bits(value: f32) -> u16 {
    if value <= 0.0 {
        return 0;
    }
    if value >= 1.0 {
        return 0x3c00;
    }
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mut mantissa = ((bits >> 13) & 0x3ff) as u16;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7c00;
    }
    mantissa &= 0x3ff;
    sign | ((exponent as u16) << 10) | mantissa
}

fn normal_to_octa(normal: [f32; 3]) -> [f32; 2] {
    let length = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    let mut normal = [
        normal[0] / length.max(1e-6),
        normal[1] / length.max(1e-6),
        normal[2] / length.max(1e-6),
    ];
    let divisor = normal[0].abs() + normal[1].abs() + normal[2].abs();
    normal[0] /= divisor;
    normal[1] /= divisor;
    let sign_x = if normal[0] >= 0.0 { 1.0 } else { -1.0 };
    let sign_y = if normal[1] >= 0.0 { 1.0 } else { -1.0 };
    if normal[2] < 0.0 {
        let x = normal[0];
        let y = normal[1];
        normal[0] = (1.0 - y.abs()) * sign_x;
        normal[1] = (1.0 - x.abs()) * sign_y;
    }
    [normal[0] * 0.5 + 0.5, normal[1] * 0.5 + 0.5]
}

fn build_synthetic_scene(width: u32, height: u32) -> SyntheticScene {
    let sky_rows = height / 5;
    let normal = [0.15f32, 0.55, 1.0];
    let octa = normal_to_octa(normal);
    let mut normals = Vec::with_capacity((width * height * 4) as usize);
    let mut diffuse_albedo = Vec::with_capacity((width * height * 4) as usize);
    let mut specular_albedo = Vec::with_capacity((width * height * 4) as usize);
    let mut motion = Vec::with_capacity((width * height * 4) as usize);
    let mut visibility = Vec::with_capacity((width * height * 4) as usize);
    let mut linear_depth = Vec::with_capacity((width * height) as usize);
    let mut raw_sum = 0.0f64;
    let sqrt_diffuse = 0.35f32.sqrt();
    let sqrt_specular = 0.04f32.sqrt();
    for y in 0..height {
        for x in 0..width {
            let sky = y < sky_rows;
            normals.extend_from_slice(&[
                f32_to_half_bits(octa[0]),
                f32_to_half_bits(octa[1]),
                f32_to_half_bits(1.0),
                f32_to_half_bits(SYNTH_ROUGHNESS),
            ]);
            diffuse_albedo.extend_from_slice(&[
                f32_to_half_bits(sqrt_diffuse),
                f32_to_half_bits(sqrt_diffuse),
                f32_to_half_bits(sqrt_diffuse),
                f32_to_half_bits(1.0),
            ]);
            specular_albedo.extend_from_slice(&[
                f32_to_half_bits(sqrt_specular),
                f32_to_half_bits(sqrt_specular),
                f32_to_half_bits(sqrt_specular),
                f32_to_half_bits(1.0),
            ]);
            motion.extend_from_slice(&[0, 0, 0, 0]);
            linear_depth.push(if sky {
                0.0
            } else {
                8.0 + 0.5 * (x as f32 / width as f32)
            });
            let value = if sky {
                1.0f32
            } else {
                let target = 0.55 + 0.25 * (std::f32::consts::PI * x as f32 / width as f32).sin();
                if hash_unit(x, y) < target { 1.0 } else { 0.0 }
            };
            raw_sum += f64::from(value);
            visibility.extend_from_slice(&[
                f32_to_half_bits(value),
                f32_to_half_bits(value),
                f32_to_half_bits(value),
                f32_to_half_bits(1.0),
            ]);
        }
    }
    SyntheticScene {
        normals,
        diffuse_albedo,
        specular_albedo,
        linear_depth,
        motion,
        visibility,
        raw_mean: raw_sum / f64::from(width * height),
        sky_rows,
    }
}

fn create_upload_buffer(device: &Device, size: u64) -> Result<ID3D12Resource, FfxError> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_UPLOAD,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: heap/desc are POD; UPLOAD heaps require GENERIC_READ at creation.
    unsafe {
        device
            .raw_device()
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )
            .map_err(|error| FfxError::Hresult {
                call: "probe CreateCommittedResource(upload)",
                code: error.code().0 as u32,
            })?;
    }
    resource.ok_or_else(|| FfxError::Argument {
        message: "probe: upload buffer was not created".to_owned(),
    })
}

fn upload_texture(
    device: &Device,
    texture: &Texture,
    width: u32,
    height: u32,
    bytes: &[u8],
    bytes_per_pixel: u32,
) -> Result<(), FfxError> {
    let desc = unsafe { texture.raw().GetDesc() };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total_bytes = 0u64;
    // SAFETY: the out pointers are valid for the call.
    unsafe {
        device.raw_device().GetCopyableFootprints(
            &desc,
            0,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut total_bytes),
        );
    }
    let _ = rows;
    if total_bytes == 0 || row_bytes == 0 {
        return Err(FfxError::Argument {
            message: "probe: upload footprint is zero".to_owned(),
        });
    }
    let source_row = (width * bytes_per_pixel) as usize;
    if bytes.len() < source_row * height as usize {
        return Err(FfxError::Argument {
            message: "probe: upload payload is short".to_owned(),
        });
    }
    let staging = create_upload_buffer(device, total_bytes)?;
    let mut mapped: *mut std::ffi::c_void = ptr::null_mut();
    // SAFETY: the upload resource is mappable for its whole size; the pointer is used below.
    unsafe {
        staging
            .Map(0, None, Some(&mut mapped as *mut _))
            .map_err(|error| FfxError::Hresult {
                call: "probe Map(upload)",
                code: error.code().0 as u32,
            })?;
    }
    let pitch = footprint.Footprint.RowPitch as usize;
    for y in 0..height as usize {
        let destination = unsafe { (mapped as *mut u8).add(footprint.Offset as usize + y * pitch) };
        // SAFETY: `destination` points into the mapped upload range for one row; the source row
        // is inside `bytes` (checked above).
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr().add(y * source_row), destination, source_row);
        }
    }
    // SAFETY: the mapping is no longer used after the copies.
    unsafe { staging.Unmap(0, None) };

    let allocator: ID3D12CommandAllocator = unsafe {
        device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(|error| FfxError::Hresult {
                call: "probe upload allocator",
                code: error.code().0 as u32,
            })?
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|error| FfxError::Hresult {
                call: "probe upload list",
                code: error.code().0 as u32,
            })?
    };
    record_transition(
        &list,
        texture.raw(),
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let destination = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(texture.raw().clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let source = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(staging.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    };
    // SAFETY: both locations name live resources in the states just recorded.
    unsafe { list.CopyTextureRegion(&destination, 0, 0, 0, &source, None) };
    // SAFETY: the locations are no longer used and each owns one reference.
    unsafe {
        drop(ManuallyDrop::into_inner(ptr::read(&destination.pResource)));
        drop(ManuallyDrop::into_inner(ptr::read(&source.pResource)));
    }
    record_transition(
        &list,
        texture.raw(),
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COMMON,
    );
    submit_and_wait(device, &allocator, &list, "probe upload")
}

fn read_r16(device: &Device, texture: &Texture) -> Result<(Vec<f32>, u64), FfxError> {
    let width = texture.width();
    let height = texture.height();
    let desc = unsafe { texture.raw().GetDesc() };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total_bytes = 0u64;
    // SAFETY: the out pointers are valid for the call.
    unsafe {
        device.raw_device().GetCopyableFootprints(
            &desc,
            0,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut total_bytes),
        );
    }
    let _ = rows;
    let _ = row_bytes;
    let staging = readback_buffer(device, total_bytes)?;
    let allocator: ID3D12CommandAllocator = unsafe {
        device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(|error| FfxError::Hresult {
                call: "probe readback allocator",
                code: error.code().0 as u32,
            })?
    };
    let list: ID3D12GraphicsCommandList = unsafe {
        device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|error| FfxError::Hresult {
                call: "probe readback list",
                code: error.code().0 as u32,
            })?
    };
    record_transition(
        &list,
        texture.raw(),
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(staging.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: ManuallyDrop::new(Some(texture.raw().clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    // SAFETY: both locations name live resources in the states just recorded.
    unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
    // SAFETY: the locations are no longer used and each owns one reference.
    unsafe {
        drop(ManuallyDrop::into_inner(ptr::read(&dst.pResource)));
        drop(ManuallyDrop::into_inner(ptr::read(&src.pResource)));
    }
    record_transition(
        &list,
        texture.raw(),
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    );
    submit_and_wait(device, &allocator, &list, "probe R16 readback")?;
    let mut mapped: *mut std::ffi::c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: total_bytes as usize,
    };
    // SAFETY: the readback resource is complete and mapped once.
    unsafe {
        staging
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mapped as *mut _),
            )
            .map_err(|error| FfxError::Hresult {
                call: "probe Map(R16)",
                code: error.code().0 as u32,
            })?;
    }
    let pitch = footprint.Footprint.RowPitch as usize;
    let offset = footprint.Offset as usize;
    let span = offset
        .saturating_add(pitch.saturating_mul(height as usize))
        .min(total_bytes as usize);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (mapped as *const u8).add(offset),
            span.saturating_sub(offset),
        )
    };
    let mut values = vec![0.0f32; (width * height) as usize];
    let mut non_finite = 0u64;
    for y in 0..height as usize {
        for x in 0..width as usize {
            let index = y * pitch + x * 2;
            if index + 2 > bytes.len() {
                non_finite += 1;
                continue;
            }
            let bits = u16::from_le_bytes([bytes[index], bytes[index + 1]]);
            let value = half_to_f32(bits);
            if !value.is_finite() {
                non_finite += 1;
                continue;
            }
            values[y * width as usize + x] = value;
        }
    }
    // SAFETY: the mapping is no longer read after this call.
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        staging.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }
    Ok((values, non_finite))
}

/// Result of [`run_live_gbuffer_probe`].
#[derive(Debug, Clone)]
pub struct LiveProbeSummary {
    pub adapter: String,
    pub route: LiveRoute,
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub raw_mean: f64,
    pub resolved_mean: f64,
    pub resolved_over_raw: f64,
    pub sky_resolved_mean: f64,
    pub non_finite: u64,
    pub radiance: RadianceStats,
    pub device_removed: u32,
    pub debug_layer: bool,
    pub validation_errors: usize,
    pub millis: f64,
}

impl LiveProbeSummary {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.non_finite == 0
            && self.device_removed == 0
            && self.sky_resolved_mean >= 0.98
            && (0.85..=1.08).contains(&self.resolved_over_raw)
            && self.radiance.coverage_percent >= 50.0
            && self.radiance.preserves_scale
            && (self.validation_errors == 0 || !self.debug_layer)
    }

    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "{} adapter='{}' route={} size={}x{} frames={} rawMean={:.4} resolvedMean={:.4} \
             resolved/raw={:.3} skyMean={:.4} nonFinite={} coverage={:.1}% radianceRatio={:.3} \
             deviceRemoved=0x{:08X} debugLayer={} validationErrors={} ({:.1} ms)",
            if self.passed() { "PASS" } else { "WEAK" },
            self.adapter,
            self.route.name(),
            self.width,
            self.height,
            self.frames,
            self.raw_mean,
            self.resolved_mean,
            self.resolved_over_raw,
            self.sky_resolved_mean,
            self.non_finite,
            self.radiance.coverage_percent,
            self.radiance.ratio_means,
            self.device_removed,
            u8::from(self.debug_layer),
            self.validation_errors,
            self.millis
        )
    }
}

/// Run the live direct-diffuse chain on a synthetic shared G-buffer and mask.
///
/// This is the offscreen acceptance probe for the live route: real prepare/resolve compute
/// pipelines, a real denoiser context and dispatch, and a real readback of the resolved
/// visibility, the sky sentinel and the radiance-ring statistics. The G-buffer contents are
/// synthesised (a noisy 1-spp mask over a smooth target, a depth slope and a sky region); the
/// in-game `resolved/raw = 0.93 ± 0.03` gate still requires the client run.
pub fn run_live_gbuffer_probe(device: &Device) -> Result<LiveProbeSummary, FfxError> {
    let started = Instant::now();
    let adapter = device.adapter_info().name.clone();
    let width = LIVE_PROBE_WIDTH;
    let height = LIVE_PROBE_HEIGHT;
    let scene = build_synthetic_scene(width, height);
    evidence(format!(
        "[rt-denoise] live probe begin: adapter='{adapter}' route=direct-diffuse \
         target={width}x{height} frames={LIVE_PROBE_FRAMES} rawMean={:.4} debug_layer={} dred={}",
        scene.raw_mean,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    let normals = live_texture(device, 43, width, height, "probe gbuffer normals")?;
    let diffuse = live_texture(device, 43, width, height, "probe gbuffer diffuse")?;
    let specular = live_texture(device, 43, width, height, "probe gbuffer specular")?;
    let linear_depth = live_texture(device, 44, width, height, "probe gbuffer depth")?;
    let motion = live_texture(device, 43, width, height, "probe gbuffer motion")?;
    let visibility = live_texture(device, 43, width, height, "probe visibility")?;
    let output = live_texture(device, 40, width, height, "probe output")?;
    let uploads: [(&Texture, &[u8], u32); 6] = [
        (&normals, bytemuck_cast(&scene.normals), 8),
        (&diffuse, bytemuck_cast(&scene.diffuse_albedo), 8),
        (&specular, bytemuck_cast(&scene.specular_albedo), 8),
        (&linear_depth, bytemuck_cast(&scene.linear_depth), 4),
        (&motion, bytemuck_cast(&scene.motion), 8),
        (&visibility, bytemuck_cast(&scene.visibility), 8),
    ];
    for (texture, bytes, bytes_per_pixel) in uploads {
        upload_texture(device, texture, width, height, bytes, bytes_per_pixel)?;
    }

    let camera = RtDenoiseCamera::default();
    let mut runtime = RayRegenRuntime::new();
    runtime.set_config(true, RtDenoiseSignal::DominantLight.ordinal(), 25);
    let mut context = CommandContext::new(device, CommandSync::default()).map_err(|error| {
        FfxError::Argument {
            message: format!("live probe: command context: {error}"),
        }
    })?;
    let mut resolved_route = LiveRoute::DirectDiffuse;
    for frame in 0..LIVE_PROBE_FRAMES {
        context.begin(device).map_err(|error| FfxError::Argument {
            message: format!("live probe: begin: {error}"),
        })?;
        let mut inputs = LiveDispatchInputs {
            context: &mut context,
            visibility: &visibility,
            raw_depth: None,
            raw_motion: None,
            gbuffer: Some(GbufferGuides {
                normals: &normals,
                diffuse_albedo: &diffuse,
                specular_albedo: &specular,
                linear_depth: &linear_depth,
                motion: &motion,
            }),
            radiance: None,
            reference: None,
            output: &output,
            render_size: (width, height),
            camera,
            jitter: (0.0, 0.0),
            frame_phase: frame,
            reset: frame == 0,
        };
        let stats = runtime.dispatch_live(device, &mut inputs)?;
        resolved_route = stats.route;
        context.submit(device).map_err(|error| FfxError::Argument {
            message: format!("live probe: submit: {error}"),
        })?;
        // Submit-and-wait each frame so the per-slot descriptors are never rewritten while an
        // earlier dispatch that reads them is still in flight.
        device
            .wait_idle(Some(Duration::from_secs(60)))
            .map_err(|error| FfxError::Argument {
                message: format!("live probe: wait_idle: {error}"),
            })?;
    }
    let (values, non_finite) = read_r16(device, &output)?;
    let pixels = f64::from(width) * f64::from(height);
    let resolved_mean = values.iter().map(|value| f64::from(*value)).sum::<f64>() / pixels;
    let sky_pixels = f64::from(scene.sky_rows) * f64::from(width);
    let sky_mean = values
        .iter()
        .take((scene.sky_rows * width) as usize)
        .map(|value| f64::from(*value))
        .sum::<f64>()
        / sky_pixels.max(1.0);
    // Poll twice: the client's stats hook re-reads the ring every ~1.6 s, and the second poll is
    // the one that exposes a readback which leaves the ring in a state the last submitted list left
    // behind (see `read_rgba16_pair`). One poll alone cannot see that ordering.
    let radiance = runtime.readback_radiance_stats(device)?;
    let _repeated = runtime.readback_radiance_stats(device)?;
    let removed = device.removed_reason();
    let (debug_layer, validation_errors) = probe_validation_state(device);
    let summary = LiveProbeSummary {
        adapter,
        route: resolved_route,
        width,
        height,
        frames: LIVE_PROBE_FRAMES,
        raw_mean: scene.raw_mean,
        resolved_mean,
        resolved_over_raw: if scene.raw_mean > 1e-9 {
            resolved_mean / scene.raw_mean
        } else {
            0.0
        },
        sky_resolved_mean: sky_mean,
        non_finite,
        radiance,
        device_removed: removed,
        debug_layer,
        validation_errors,
        millis: started.elapsed().as_secs_f64() * 1000.0,
    };
    evidence(format!(
        "[rt-denoise] live probe: {}",
        summary.summary_line()
    ));
    evidence(format!(
        "[rt-denoise] live probe radiance: {}",
        summary.radiance.summary_line()
    ));
    Ok(summary)
}

/// Transparent `&[u16]`/`&[f32]` → bytes for the probe uploads.
fn bytemuck_cast<T>(values: &[T]) -> &[u8] {
    // SAFETY: the caller only passes plain-old-data slices (u16/f32); the byte view has the same
    // lifetime and element alignment is not required by the row-copy callers.
    unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_ordinals_round_trip_and_clamp_like_the_oracle() {
        for signal in [
            RtDenoiseSignal::SpecularOcclusion,
            RtDenoiseSignal::AmbientOcclusion,
            RtDenoiseSignal::DominantLight,
        ] {
            assert_eq!(RtDenoiseSignal::from_ordinal(signal.ordinal()), signal);
        }
        assert_eq!(
            RtDenoiseSignal::from_ordinal(-7),
            RtDenoiseSignal::DominantLight
        );
        assert_eq!(
            RtDenoiseSignal::from_ordinal(99),
            RtDenoiseSignal::DominantLight
        );
        assert_eq!(
            RtDenoiseSignal::from_ordinal(0).signal_flags(),
            FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION
        );
        assert_eq!(
            RtDenoiseSignal::from_ordinal(1).signal_flags(),
            FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION
        );
        assert_eq!(
            RtDenoiseSignal::from_ordinal(2).signal_flags(),
            FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY
        );
        assert_eq!(
            RtDenoiseSignal::from_env("dominant-light"),
            Some(RtDenoiseSignal::DominantLight)
        );
        assert_eq!(RtDenoiseSignal::from_env("nope"), None);
    }

    #[test]
    fn config_sanitises_like_the_frozen_host() {
        let mut config = RtDenoiseConfig {
            angular_radius: 0.0,
            penumbra_pixels: -3.0,
            ..RtDenoiseConfig::default()
        };
        let sanitized = config.sanitized();
        assert_eq!(sanitized.angular_radius, DEFAULT_ANGULAR_RADIUS);
        assert_eq!(sanitized.penumbra_pixels, DEFAULT_PENUMBRA_PIXELS);
        config.angular_radius = f32::NAN;
        assert_eq!(config.sanitized().angular_radius, DEFAULT_ANGULAR_RADIUS);
        assert_eq!(RtDenoiseConfig::penumbra_pixels_from_tenths(25), 2.5);
        assert_eq!(RtDenoiseConfig::penumbra_pixels_from_tenths(0), 0.0);
        assert_eq!(RtDenoiseConfig::penumbra_pixels_from_tenths(-9), 0.0);
        let config = RtDenoiseConfig {
            penumbra_pixels: 2.5,
            ..RtDenoiseConfig::default()
        };
        assert_eq!(config.penumbra_tenths(), 25);
    }

    #[test]
    fn a_fresh_runtime_never_claims_an_active_context() {
        let mut runtime = RayRegenRuntime::new();
        assert!(!runtime.is_active());
        assert!(!runtime.is_available());
        assert!(runtime.provider().is_none());
        let status = runtime.status_text();
        assert!(status.starts_with("RayRegen: not initialized"), "{status}");
        assert!(!status.contains("ready"), "{status}");
        // Enabling the config alone still cannot make it active: no context exists.
        runtime.set_config(true, 2, 25);
        assert!(!runtime.is_active());
        assert!(runtime.status_text().contains("not initialized"));
    }

    #[test]
    fn provider_tuning_setter_is_default_neutral_clamped_and_reports_pending() {
        let mut runtime = RayRegenRuntime::new();
        for key in 0..=5 {
            runtime.set_provider_tuning(key, None).unwrap();
        }
        assert!(
            runtime.provider_tuning().is_empty(),
            "clearing every float key leaves no overrides"
        );
        let status_before_repeat = runtime.status_text();
        runtime.set_provider_tuning(1, None).unwrap();
        assert_eq!(
            runtime.status_text(),
            status_before_repeat,
            "clearing an unset key is a no-op"
        );

        runtime.set_provider_tuning(1, Some(4.0)).unwrap();
        assert_eq!(
            runtime.provider_tuning().get(DenoiserKey::StabilityBias),
            Some(crate::provider_tuning::DenoiserValue::Float(1.0)),
            "the runtime stores the clamped wrapper value"
        );
        let status = runtime.status_text();
        assert!(status.contains("stability-bias=1.000000"), "{status}");
        assert!(status.contains("pending_next_context=1"), "{status}");
        assert!(
            status.contains("applied_to_current_context=(no context)"),
            "{status}"
        );
        assert!(runtime.set_provider_tuning(6, Some(1.0)).is_err());
        assert!(runtime.set_provider_tuning(99, Some(1.0)).is_err());
        assert!(runtime.set_provider_tuning(0, Some(f32::INFINITY)).is_err());
        runtime.set_provider_tuning(1, None).unwrap();
        assert!(runtime.provider_tuning().is_empty());
        assert!(runtime.status_text().contains("(no context)"));
    }

    #[test]
    fn configure_clamps_the_signal_and_penumbra_and_logs_only_on_change() {
        let mut runtime = RayRegenRuntime::new();
        assert!(runtime.set_config(true, 2, 25));
        assert_eq!(runtime.config().signal, RtDenoiseSignal::DominantLight);
        assert_eq!(runtime.config().penumbra_pixels, 2.5);
        assert!(!runtime.set_config(true, 2, 25), "no change must not count");
        assert!(runtime.set_config(true, 0, 0));
        assert_eq!(runtime.config().signal, RtDenoiseSignal::SpecularOcclusion);
        assert_eq!(runtime.config().penumbra_pixels, 0.0);
        assert!(runtime.set_config(true, 123, 5));
        assert_eq!(runtime.config().signal, RtDenoiseSignal::DominantLight);
    }

    #[test]
    fn the_camera_sanitises_non_finite_matrices_and_directions() {
        let camera = RtDenoiseCamera::new(
            [f32::NAN; 16],
            [0.0; 16],
            [f32::INFINITY, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        );
        assert_eq!(camera.view, FfxApiMatrix4x4::identity());
        assert_eq!(camera.projection.to_row_major(), [0.0; 16]);
        assert_eq!(camera.position, [0.0; 3]);
        assert_eq!(camera.light_direction, [0.0, -1.0, 0.0]);
        let identity = FfxApiMatrix4x4::identity().to_row_major();
        let camera = RtDenoiseCamera::new(identity, identity, [1.0, 2.0, 3.0], [0.0, -1.0, 0.0]);
        assert_eq!(camera.position, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn half_decoding_covers_zero_subnormal_and_the_fp16_max_sentinel() {
        assert_eq!(half_to_f32(0x0000), 0.0);
        assert_eq!(half_to_f32(0x8000), -0.0);
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0x7bff), 65504.0);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert!(half_to_f32(0x7c00).is_infinite());
        assert!(half_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn the_synthetic_summary_only_passes_a_finite_visible_output() {
        let base = SyntheticSummary {
            adapter: "AMD Radeon RX 9070 XT".to_owned(),
            provider: None,
            signal: RtDenoiseSignal::DominantLight,
            size: (640, 360),
            frames: 16,
            mean: 0.99,
            min: 0.95,
            max: 1.0,
            occluded_mean: 0.01,
            non_finite: 0,
            device_removed: 0,
            debug_layer: false,
            validation_errors: 0,
            millis: 1.0,
        };
        assert!(base.passed());
        let mut weak = base.clone();
        weak.mean = 0.0;
        assert!(!weak.passed());
        let mut nan = base.clone();
        nan.non_finite = 1;
        assert!(!nan.passed(), "a single NaN must fail the probe");
        let mut ignored_signal = base.clone();
        ignored_signal.occluded_mean = 0.99;
        assert!(
            !ignored_signal.passed(),
            "an output that ignores the signal (same mean exposed/occluded) must fail"
        );
        let mut removed = base;
        removed.device_removed = 1;
        assert!(!removed.passed());
    }

    #[test]
    fn live_route_selection_matches_the_frozen_host() {
        assert_eq!(
            choose_route(true, false, false).expect("gbuffer route"),
            LiveRoute::DirectDiffuse
        );
        assert_eq!(
            choose_route(true, true, false).expect("radiance route"),
            LiveRoute::Radiance
        );
        assert_eq!(
            choose_route(false, false, true).expect("capture fallback"),
            LiveRoute::Legacy
        );
        assert!(choose_route(false, false, false).is_err());
        let config = RtDenoiseConfig::default();
        for gbuffer in [LiveRoute::DirectDiffuse, LiveRoute::Radiance] {
            assert!(gbuffer.is_gbuffer());
            assert_eq!(
                gbuffer.signal_flags(&config),
                FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
            );
        }
        assert!(!LiveRoute::Legacy.is_gbuffer());
        assert_eq!(
            LiveRoute::Legacy.signal_flags(&config),
            FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY
        );
    }

    #[test]
    fn sun_towards_negates_and_normalises_like_the_frozen_host() {
        assert_eq!(sun_towards([0.0, -1.0, 0.0]), [0.0, 1.0, 0.0]);
        let sun = sun_towards([3.0, 0.0, 4.0]);
        assert!((sun[0] + 0.6).abs() < 1e-6, "{sun:?}");
        assert!((sun[2] + 0.8).abs() < 1e-6, "{sun:?}");
        assert_eq!(sun_towards([0.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn radiance_stats_summary_names_the_scale_verdict() {
        let stats = RadianceStats {
            slot: 2,
            width: 64,
            height: 64,
            mean_raw: 0.7,
            mean_denoised: 0.65,
            max_raw: 1.0,
            max_denoised: 1.0,
            ratio_means: 0.929,
            mean_ratio: 0.9,
            within_5_percent: 50.0,
            coverage_percent: 51.0,
            preserves_scale: true,
        };
        let line = stats.summary_line();
        assert!(line.contains("rt-radiance slot=2 64x64"), "{line}");
        assert!(line.contains("ratio(means)=0.929"), "{line}");
        assert!(line.contains("denoiser preserves radiance scale"), "{line}");
    }

    #[test]
    fn the_live_desc_carries_the_frame_jitter_and_the_reset_contract() {
        // ffx_denoiser.h: jitterOffsets is "the subpixel jitter offset applied to the camera
        // projection (screen pixels)". The frozen host passes the FSR4 capture's jitterPx/Py; a
        // hardcoded (0,0) misstates the projection every frame and misaligns temporal history,
        // which on the cloud footprint shows up as a streaked resolved visibility.
        let guides = [FfxApiResource::default(); 5];
        let camera = RtDenoiseCamera::default();
        let desc = live_denoiser_desc(
            &guides,
            &camera,
            (1280, 720),
            7,
            false,
            [0.5, -0.25, 0.0],
            (0.11, -0.50),
        );
        assert_eq!(desc.jitter_offsets.x, 0.11);
        assert_eq!(desc.jitter_offsets.y, -0.50);
        assert_eq!(desc.frame_index, 7);
        assert_eq!(desc.flags, 0);
        assert!(desc.command_list.is_null(), "the CPU builder sets no list");
        assert_eq!(desc.linear_depth_bounds.min, 0.05);
        assert_eq!(desc.linear_depth_bounds.max, 2048.0);
        assert_eq!(desc.motion_vector_scale.z, 1.0);
        assert!((desc.camera_position_delta.x - 0.5).abs() < 1e-6);
        assert_eq!(desc.view, camera.view);
        assert_eq!(desc.projection, camera.projection);
        let reset = live_denoiser_desc(&guides, &camera, (1, 1), 0, true, [0.0; 3], (0.0, 0.0));
        assert_eq!(reset.flags, FFX_DENOISER_DISPATCH_RESET);
        assert_eq!(reset.jitter_offsets.x, 0.0);
    }

    #[test]
    fn the_resolve_sky_guard_is_the_passthrough_the_guide_relies_on() {
        // The guide writes the 0 linear-depth sentinel for sky/cloud/far texels (the shared
        // SkyDepth rule); the resolve must map that sentinel to visibility 1 untouched, or the
        // composite's `1 - s*(1-v)` term would darken the cloud footprint again.
        let resolve = redstone_shaders::source(ShaderId::RrGbufferResolve);
        assert!(resolve.contains("abs(linZ) > 1e-6"));
        assert!(resolve.contains("isSky ? 1.0 : v"));
    }

    #[test]
    fn the_direct_diffuse_pair_keeps_both_contracts_behind_the_opt_in_word() {
        // DX12_RT_COMPOSITE=1 (`gPad.x == 1`): AMD's DIRECT_DIFFUSE contract (denoising.md
        // 5.1.1) requires the first-bounce albedo to be ABSENT from the radiance signal.
        // gPad.x == 0 is the shipped oracle-parity albedo-modulated pair, unchanged.
        let prepare = redstone_shaders::source(ShaderId::RrGbufferPrepare);
        assert!(prepare.contains("float4 gPad;     // x = 1 when the DX12_RT_COMPOSITE"));
        assert!(prepare.contains("if (gPad.x > 0.5)"));
        assert!(prepare.contains("uRad[px] = float4(L, 1.0);"));
        assert!(prepare.contains("uRad[px] = float4(albedo * L, 1.0);"));
        assert!(prepare.contains("L = ndl * vis * gSun.w;"));
        assert!(prepare.contains("L = max(tRadiance.Load(int3(px, 0)).rgb, 0.0);"));
        assert!(prepare.contains("Texture2D<float4> tDiffAlb  : register(t1);"));

        let resolve = redstone_shaders::source(ShaderId::RrGbufferResolve);
        assert!(resolve.contains("float4 gPad;     // x = 1 when the DX12_RT_COMPOSITE"));
        assert!(resolve.contains("if (gPad.x > 0.5)"));
        // Opt-in unmodulated expected radiance (legacy replicated scalar and radiance mode).
        assert!(resolve.contains("expected = 3.0 * ndl * gSun.w;"));
        assert!(resolve.contains("expected = refL.r + refL.g + refL.b;"));
        // Default-off albedo-modulated expected radiance.
        assert!(
            resolve
                .contains("expected = albedo.r * refL.r + albedo.g * refL.g + albedo.b * refL.b;")
        );
        assert!(resolve.contains("expected = (albedo.r + albedo.g + albedo.b) * ndl * gSun.w;"));
        assert!(resolve.contains("const float denL = den.r + den.g + den.b;"));
    }

    #[test]
    fn the_unmodulated_resolve_recovers_the_same_visibility() {
        // Algebra check for the opt-in legacy branch: the denoised signal is the replicated
        // radiance (3 channels), so denL/expected divides back to exactly the visibility.
        let (ndl, sun, gain) = (0.8f32, 1.3f32, 1.0f32);
        for vis in [0.0f32, 0.1, 0.5, 1.0] {
            let signal = ndl * vis * sun;
            let den_l = 3.0 * signal;
            let expected = 3.0 * ndl * sun;
            let v = (gain * den_l / expected).clamp(0.0, 1.0);
            assert!((v - vis).abs() < 1e-6, "vis={vis} recovered={v}");
        }
    }

    #[test]
    fn the_rt_composite_switch_is_opt_in_and_packed_in_gpad_x() {
        let default = RtDenoiseConfig::default();
        assert!(!default.rt_composite, "DX12_RT_COMPOSITE is opt-in");
        let enabled = RtDenoiseConfig {
            rt_composite: true,
            ..default
        };
        assert!(enabled.sanitized().rt_composite);

        let sun = [0.0f32, 0.6, 0.8];
        let off = gbuf_pass_constants(1280, 720, sun, 0.0, GBUF_RESOLVE_EPSILON, 1.0, 0.0, false);
        let on = gbuf_pass_constants(1280, 720, sun, 0.0, GBUF_RESOLVE_EPSILON, 1.0, 0.0, true);
        assert_eq!(&off[..12], &on[..12], "only gPad.x differs");
        assert_eq!(off[12], 0.0, "default-off gPad.x is 0");
        assert_eq!(on[12], 1.0, "opt-in gPad.x is 1");
        assert_eq!(&off[13..], &[0.0, 0.0, 0.0]);
        assert_eq!(&on[13..], &[0.0, 0.0, 0.0]);
        assert_eq!(&off[..4], &[1280.0, 720.0, 1.0 / 1280.0, 1.0 / 720.0]);
        assert_eq!(&off[4..8], &[sun[0], sun[1], sun[2], 1.0]);
        assert_eq!(&off[8..12], &[0.0, GBUF_RESOLVE_EPSILON, 1.0, 0.0]);
        let resolve_on =
            gbuf_pass_constants(1280, 720, sun, 1.0, GBUF_RESOLVE_EPSILON, 1.0, 1.0, true);
        assert_eq!(resolve_on[8], 1.0);
        assert_eq!(resolve_on[12], 1.0);
    }

    #[test]
    fn the_path_trace_four_signal_dispatch_is_albedo_free_and_pins_the_reapply_contract() {
        // AMD RR 1.2.1 denoising.md 5.1.1: the four signals carry no first-bounce albedo/F0;
        // it travels as a separate guide and is multiplied back after denoising. On the
        // path-trace route the shader carries that guide in the preserved direct alpha and the
        // Java preview composite re-applies it. This test pins the source-level contract that
        // the GPU probe (path_trace_gpu) cannot run on CPU-only machines.
        assert_eq!(
            PATH_TRACE_RR_SIGNAL_FLAGS,
            FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
                | FFX_DENOISER_SIGNAL_DIRECT_SPECULAR
                | FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE
                | FFX_DENOISER_SIGNAL_INDIRECT_SPECULAR
        );
        let dispatch = include_str!("rayregen.rs");
        let start = dispatch
            .find("pub fn dispatch_path_trace(")
            .expect("dispatch_path_trace");
        let end = dispatch[start..]
            .find("pub fn status_text(")
            .map(|offset| start + offset)
            .expect("status_text follows dispatch_path_trace");
        let body = &dispatch[start..end];
        let code_lines: String = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code_lines.contains("NON_ENCODED_ALBEDO"),
            "path-trace RR guides stay sqrt-encoded; do not set NON_ENCODED_ALBEDO here"
        );
        assert!(body.contains("FFX_DENOISER_DISPATCH_RESET"));
        assert!(
            body.contains(
                "signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular"
            )
        );

        let shader = redstone_shaders::source(ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "void AddDirectPrimary(",
            "dDiffuse += (1.0 / RT_PATH_PI) * sunIrradiance * ndl;",
            "if (bounce > 0) weight *= FresnelSchlick(f0.x, vdoth);",
            "if (bounce > 0) throughput *= albedo / max(1.0 - pSpec, 1e-4);",
            "else throughput *= 1.0 / max(1.0 - pSpec, 1e-4);",
            "EncodePrimaryGuide(primaryDiffuseAlbedo, primarySpecularF0, guideLow, guideHigh);",
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
            "firstContinuationDistance = (next.instance != 0u) ? next.t : RT_PATH_RR_HIT_DISTANCE_MISS;",
            "OutIndirectDiffuse[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);",
            "OutDirectDiffuse[pix] = float4(sky, 0.0);",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing contract token: {token}"
            );
        }
        assert!(
            !shader.contains("directDiffuse += emission"),
            "primary emission must not be baked into an albedo-modulated RR signal"
        );

        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "bool DecodePrimaryGuide(float lowValue, float highValue,",
            "bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);",
            "float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);",
            "float3 diffuse = NonNeg(dd.rgb + id.rgb) * diffuseAlbedo;",
            "float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;",
        ] {
            assert!(
                java_pass.contains(token),
                "Java composite missing reapply token: {token}"
            );
        }
    }

    #[test]
    fn path_trace_rr_guide_selection_prefers_path_primary_and_falls_back_to_raster() {
        use super::{PathTraceGuideSource, choose_path_trace_guide_source};

        assert_eq!(
            choose_path_trace_guide_source((1280, 720), Some((1280, 720)), Some((1280, 720)))
                .expect("matching path guides"),
            PathTraceGuideSource::PathPrimary,
            "path-primary guides win when present at the render size"
        );
        assert_eq!(
            choose_path_trace_guide_source((1280, 720), Some((1280, 720)), None)
                .expect("path guides without a raster match"),
            PathTraceGuideSource::PathPrimary
        );
        assert_eq!(
            choose_path_trace_guide_source((1280, 720), None, Some((1280, 720)))
                .expect("missing path guides"),
            PathTraceGuideSource::RasterFallback,
            "before the path guides exist the shared G-buffer guides are used"
        );
        for stale in [(640, 360), (1280, 1080), (2560, 1440)] {
            assert_eq!(
                choose_path_trace_guide_source((1280, 720), Some(stale), Some((1280, 720)))
                    .expect("size-mismatched path guides"),
                PathTraceGuideSource::RasterFallback,
                "a stale path guide size must never be handed to FFX; fall back to raster"
            );
        }
        assert!(choose_path_trace_guide_source((1280, 720), None, Some((640, 360))).is_err());
        assert!(
            choose_path_trace_guide_source((1280, 720), Some((640, 360)), None).is_err(),
            "neither guide set matching the render size is a clear error"
        );
        assert_eq!(PathTraceGuideSource::PathPrimary.name(), "path-primary");
        assert_eq!(PathTraceGuideSource::RasterFallback.name(), "raster");
    }

    #[test]
    fn path_trace_rr_guide_handoff_is_pinned_across_ffx_and_native() {
        let source = include_str!("rayregen.rs");
        let start = source
            .find("pub fn dispatch_path_trace(")
            .expect("dispatch_path_trace");
        let end = source[start..]
            .find("pub fn status_text(")
            .map(|offset| start + offset)
            .expect("status_text follows dispatch_path_trace");
        let body = &source[start..end];
        let code_lines: String = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for token in [
            "inputs.path_guides.as_ref()",
            "choose_path_trace_guide_source((w, h), path_primary_size, raster_guide_size)?",
            "PathTraceGuideSource::PathPrimary",
            "PathTraceGuideSource::RasterFallback",
            "inputs.guides.normals,",
            "inputs.guides.diffuse_albedo,",
            "inputs.guides.specular_albedo,",
            "inputs.guides.linear_depth.raw()",
            "inputs.guides.motion.raw()",
            "guide_normals.raw()",
            "guide_diffuse.raw()",
            "guide_specular.raw()",
            "path-trace RR guides=path-primary",
            "path-trace RR guides=raster",
            "counter!(\"rt.path_trace.rr_guides.path_primary\").inc();",
            "counter!(\"rt.path_trace.rr_guides.raster\").inc();",
            "self.path_trace_guide_source_logged & source_bit == 0",
        ] {
            assert!(
                body.contains(token) || source.contains(token),
                "rayregen missing path-trace RR guide token: {token}"
            );
        }
        assert!(
            !code_lines.contains("NON_ENCODED_ALBEDO"),
            "path-trace RR guides stay sqrt-encoded; both path and raster albedo use sqrt"
        );
        assert!(source.contains("pub path_guides: Option<PathPrimaryGuides<'a>>,"));
        assert!(source.contains("pub struct PathPrimaryGuides<'a> {"));
        assert!(source.contains("pub normals: &'a Texture,"));
        assert!(source.contains("pub diffuse_albedo: &'a Texture,"));
        assert!(source.contains("pub specular_albedo: &'a Texture,"));

        let native = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read native state.rs");
        for token in [
            "let path_guides = pipeline",
            ".path_rr_guides()",
            "redstone_ffx::rayregen::PathPrimaryGuides {",
            "normals,",
            "diffuse_albedo,",
            "specular_albedo,",
            "path_guides,",
        ] {
            assert!(
                native.contains(token),
                "native path-trace RR handoff missing token: {token}"
            );
        }
    }

    #[test]
    fn path_trace_rr_bypass_defaults_on_and_honours_full_primary_and_allow() {
        // Default: guided passthrough does not consume the RR-denoised buckets -> skip RR cost.
        let default_reason = path_trace_rr_bypass_decision(false, false, false, false)
            .expect("default guided passthrough must skip the unused 4-signal RR dispatch");
        assert!(default_reason.contains("default passthrough"));
        assert!(default_reason.contains("DX12_PT_RR_ALLOW=1"));
        // DX12_PT_RR_ALLOW=1 with modulation off explicitly requests the RR-denoised buckets.
        assert_eq!(
            path_trace_rr_bypass_decision(false, false, true, false),
            None
        );
        // Full-primary keeps the RR-denoised buckets (it is the physics preview, not modulation).
        assert_eq!(
            path_trace_rr_bypass_decision(false, true, false, false),
            None
        );
        // Guided modulation on: raw path signals, RR skipped, unless explicitly allowed back in.
        let reason = path_trace_rr_bypass_decision(true, false, false, false)
            .expect("guided modulation must bypass RR by default");
        assert!(reason.contains("DX12_PT_GUIDED_MODULATION"));
        assert!(reason.contains("DX12_PT_RR_ALLOW=1"));
        assert_eq!(
            path_trace_rr_bypass_decision(true, false, true, false),
            None,
            "DX12_PT_RR_ALLOW=1 must restore RR-denoised guided modulation"
        );
        // A combined full-primary + guided-modulation env keeps the full-primary route intact.
        assert_eq!(
            path_trace_rr_bypass_decision(true, true, false, false),
            None
        );
        // Explicit diagnostic bypass wins over everything, including full-primary.
        let forced = path_trace_rr_bypass_decision(false, true, true, true)
            .expect("DX12_PT_RR_BYPASS must force the raw-signal route");
        assert!(forced.contains("DX12_PT_RR_BYPASS"));
        // Same vocabulary as Dx12PathTracePass.flag: trimmed, case-insensitive 1/on/true/yes.
        for on in ["1", "on", "ON", " true ", "Yes"] {
            assert!(preview_env_flag(Some(on)), "{on:?} must parse as on");
        }
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("false"),
            Some("no"),
            Some("2"),
        ] {
            assert!(!preview_env_flag(off), "{off:?} must parse as off");
        }
    }

    #[test]
    fn path_trace_rr_bypass_is_wired_into_the_native_path_handoff() {
        let source = include_str!("rayregen.rs");
        for token in [
            "pub fn path_trace_rr_bypass_decision(",
            "pub fn path_trace_rr_bypass() -> Option<&'static str>",
            "flag(\"DX12_PT_GUIDED_MODULATION\")",
            "flag(\"DX12_PT_FULL_PRIMARY\")",
            "flag(\"DX12_PT_RR_ALLOW\")",
            "flag(\"DX12_PT_RR_BYPASS\")",
            "DX12_PT_GUIDED_MODULATION runs the guided preview on the raw path signals",
        ] {
            assert!(
                source.contains(token),
                "rayregen missing bypass token: {token}"
            );
        }
        let native = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read native state.rs");
        for token in [
            "static PATH_TRACE_RR_BYPASS_LOGGED: AtomicBool = AtomicBool::new(false);",
            "if let Some(reason) = redstone_ffx::rayregen::path_trace_rr_bypass() {",
            "} else if let Some(camera) = *last_denoise_camera {",
            "path-trace 4-signal RR bypassed: {reason}; raw path",
            "PATH_TRACE_RR_BYPASS_LOGGED.swap(true, Ordering::Relaxed)",
        ] {
            assert!(
                native.contains(token),
                "native path-trace RR bypass missing token: {token}"
            );
        }
        // The bypass must sit INSIDE the successful path-dispatch arm and BEFORE the RR block,
        // so the raw targets stay as the raygen wrote them and the tlas/indirect handoff still runs.
        let bypass = native
            .find("redstone_ffx::rayregen::path_trace_rr_bypass()")
            .expect("bypass call");
        let rr_block = native
            .find("let (outputs, _, _) =")
            .expect("RR outputs block");
        assert!(
            bypass < rr_block,
            "bypass must precede the RR dispatch block"
        );
        let indirect = native
            .find("*path_trace_indirect = Some(PathTraceIndirectSource {")
            .expect("NRC indirect handoff");
        assert!(
            indirect > rr_block,
            "NRC indirect handoff must stay after RR"
        );
    }
}
