//! Ray Regeneration — AMD FidelityFX Denoiser 1.2.1 (`denoisers/include/ffx_denoiser.h`).
//!
//! The frozen host (`native/src/fsr_ray_regeneration.cpp`) feeds the single-spp sun-visibility
//! mask through AMD's ML denoiser, either as:
//!
//! * `FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY` (the fallback): input is ray **hit distance**
//!   with `FP16_MAX` meaning fully exposed, output is visibility in `[0,1]`, and `angularRadius`
//!   sets the penumbra width;
//! * `FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE` (the shipped G-buffer route): input/output are RGBA16F
//!   radiance, resolved back to a visibility multiplier by a second compute pass.
//!
//! This milestone ports the **provider, context and descriptor contract** plus a synthetic
//! prepare/dispatch/readback probe; the live route (G-buffer guides + the prepare/resolve compute
//! shaders) is the next step and is documented in `renderer/docs/FFX.md` §9.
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

use redstone_diag::evidence;
use redstone_gpu::{Device, GpuFormat, Texture, TextureDescription, TextureUsage};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RANGE,
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_TRANSITION_BARRIER,
    D3D12_RESOURCE_UAV_BARRIER, D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12CommandAllocator, ID3D12CommandList,
    ID3D12DescriptorHeap, ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::api::{
    self, DispatchDescDenoiser, DispatchDescDenoiserAmbientOcclusion,
    DispatchDescDenoiserDominantLight, DispatchDescDenoiserSpecularOcclusion,
    FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER, FFX_API_DISPATCH_DESC_TYPE_DENOISER,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT,
    FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION, FFX_API_EFFECT_ID_DENOISER,
    FFX_API_RESOURCE_STATE_COMPUTE_READ, FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
    FFX_API_RESOURCE_TYPE_TEXTURE2D, FFX_API_SURFACE_FORMAT_UNKNOWN,
    FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO, FFX_DENOISER_DISPATCH_RESET,
    FFX_DENOISER_ENABLE_DEBUGGING, FFX_DENOISER_ENABLE_VALIDATION,
    FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION, FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY,
    FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION, FFX_DENOISER_VERSION, FfxApiDenoiserSignal,
    FfxApiDimensions2D, FfxApiFloatBounds, FfxApiFloatCoords2D, FfxApiFloatCoords3D, FfxApiHeader,
    FfxApiMatrix4x4, FfxApiResource, denoiser_version_text,
};
use crate::loader::{
    DenoiserContext, FfxLibrary, ProviderVersion, VersionInfo, provider_id_text, versions_text,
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
            position,
            light_direction: light,
        }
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
}

impl Default for RayRegenRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl RayRegenRuntime {
    pub fn new() -> Self {
        let config = RtDenoiseConfig::from_env();
        evidence(format!(
            "[rt-denoise] config defaults: enabled={} legacy-signal={} angularRadius={:.5} rad \
             penumbra={:.1}px (env DX12_RT_DENOISE_SIGNAL/ANGULAR_RADIUS/PENUMBRA override)",
            u8::from(config.enabled),
            config.signal.name(),
            config.angular_radius,
            config.penumbra_pixels
        ));
        Self {
            config,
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
        if max_render.0 == 0 || max_render.1 == 0 {
            return Err(FfxError::Argument {
                message: "RayRegen: render size must be non-zero".to_owned(),
            });
        }
        let signal_flags = self.config.signal.signal_flags();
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
            self.config.signal.name(),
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
            self.config.signal.name(),
            context.max_render.0,
            context.max_render.1
        ));
        self.context = Some(context);
        self.create_error = None;
        self.needs_reset = true;
        self.frame_index = 0;
        self.previous_position = None;
        Ok(true)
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

    /// `rtDenoiseStatusText`: one line for the settings page / `dll-diag.log`, never claiming a
    /// context that does not exist.
    #[must_use]
    pub fn status_text(&self) -> String {
        let mut line = if let Some(context) = &self.context {
            format!(
                "RayRegen: ready | signal={} maxRender={}x{} provider='{}' enabled={} active={} \
                 dispatches={}",
                self.config.signal.name(),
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
        self.needs_reset = true;
        self.frame_index = 0;
        self.dispatches = 0;
        self.previous_position = None;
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
// Barrier helpers
// ---------------------------------------------------------------------------------------------

/// One `D3D12_RESOURCE_BARRIER` that owns the COM reference it holds for the call.
///
/// The `windows` bindings store `pResource` as `ManuallyDrop<Option<ID3D12Resource>>`; cloning the
/// interface would add one reference per barrier and leak it, so this wrapper recovers and drops
/// exactly that reference after the recording call.
struct OwnedBarrier {
    barrier: D3D12_RESOURCE_BARRIER,
}

impl OwnedBarrier {
    fn transition(
        resource: &ID3D12Resource,
        before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
        after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    ) -> Self {
        let transition = D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: ManuallyDrop::new(Some(resource.clone())),
            Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            StateBefore: before,
            StateAfter: after,
        };
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(transition),
                },
            },
        }
    }

    fn uav(resource: &ID3D12Resource) -> Self {
        Self {
            barrier: D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: ManuallyDrop::new(Some(resource.clone())),
                    }),
                },
            },
        }
    }

    fn as_slice(&self) -> &[D3D12_RESOURCE_BARRIER] {
        std::slice::from_ref(&self.barrier)
    }
}

impl Drop for OwnedBarrier {
    fn drop(&mut self) {
        // SAFETY: the union variant is the one constructed above; each owns exactly one AddRef.
        unsafe {
            if self.barrier.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                let transition =
                    ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.Transition));
                drop(ManuallyDrop::into_inner(transition.pResource));
            } else {
                let uav = ManuallyDrop::into_inner(ptr::read(&self.barrier.Anonymous.UAV));
                drop(ManuallyDrop::into_inner(uav.pResource));
            }
        }
    }
}

fn record_transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
    after: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES,
) {
    let barrier = OwnedBarrier::transition(resource, before, after);
    // SAFETY: the list is open; the barrier owns its reference until this function returns.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
}

fn record_uav_barrier(list: &ID3D12GraphicsCommandList, resource: &ID3D12Resource) {
    let barrier = OwnedBarrier::uav(resource);
    // SAFETY: as above.
    unsafe { list.ResourceBarrier(barrier.as_slice()) };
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
}
