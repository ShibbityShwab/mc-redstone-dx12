//! FSR4 upscaling runtime: config, context lifecycle and the `ffxDispatchDescUpscale` port.
//!
//! Ported from `native/src/fsr4_upscale.cpp`:
//!
//! * [`Fsr4Runtime::set_config`] — `fsr4SetConfig:733-769` (quality clamped 0-4, explicit config
//!   overrides the environment default);
//! * [`choose_create_flags`] — `chooseCreateFlags:237-260` (the 26.4 world target is RGBA8, so
//!   `NON_LINEAR_COLORSPACE` is the shipped mode);
//! * [`Fsr4Runtime::ensure_context`] — `ensureContext:614-705` (version chain upscale → version →
//!   backend DX12, one context per device, resize/flags change returns
//!   [`FfxError::ContextRecreateRequired`] instead of recreating under an open command list);
//! * [`Fsr4Runtime::dispatch`] — `fsr4Dispatch:843-996` (field-for-field descriptor, jitter sign
//!   −1, pixel-space MVs, 16.667 ms frame delta, camera fallbacks) through the SEH shim;
//! * [`Fsr4Runtime::probe`] — `fsr4IsAvailable:776-808` and `logAvailableVersions:349-393`.
//!
//! **Activation is honest:** `is_active()` is `enabled && context.is_some()`. A loaded DLL, a
//! reported version or a pushed config never claims activity without a context.

#![allow(unsafe_code)] // raw COM pointers cross the FFX ABI; every use has a safety note.

use std::ptr;
use std::time::Instant;

use redstone_diag::evidence;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
use windows::core::Interface;

use crate::FfxError;
use crate::api::{
    self, DispatchDescUpscale, FFX_API_DISPATCH_DESC_TYPE_UPSCALE,
    FFX_API_RESOURCE_STATE_COMPUTE_READ, FFX_UPSCALE_ENABLE_AUTO_EXPOSURE,
    FFX_UPSCALE_ENABLE_DEBUG_CHECKING, FFX_UPSCALE_ENABLE_DEPTH_INVERTED,
    FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE, FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE,
    FfxApiDimensions2D, FfxApiFloatCoords2D, FfxApiHeader, FfxApiResource, UpscaleQuality,
};
use crate::guarded;
use crate::loader::{
    FfxLibrary, ProviderVersion, UpscaleContext, VersionInfo, provider_id_text, versions_text,
};
use crate::provider_tuning::{Fsr4Tuning, UpscaleKey, apply_fsr4_tuning_with};

/// The conservative capability-probe size `fsr4IsAvailable` used (`fsr4_upscale.cpp:797`).
pub const PROBE_MAX_RENDER: (u32, u32) = (1920, 1080);
/// The matching output size for the capability probe.
pub const PROBE_MAX_UPSCALE: (u32, u32) = (1920, 1080);

/// Maximum value of `ffxDispatchDescUpscale::sharpness` in FidelityFX SDK 2.4.0
/// (`ffx_upscale.h`, `FFX_UPSCALER_VERSION` 4.1.2): "The sharpness value between 0 and 1, where
/// 0 is no additional sharpness and 1 is maximum additional sharpness."
pub const FSR4_SHARPNESS_MAX: f32 = 1.0;

/// Resolved sharpening fields of `ffxDispatchDescUpscale`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SharpeningConfig {
    /// `ffxDispatchDescUpscale::enableSharpening`.
    pub enable_sharpening: bool,
    /// `ffxDispatchDescUpscale::sharpness`, in the SDK's 0..=1 range.
    pub sharpness: f32,
}

impl Default for SharpeningConfig {
    fn default() -> Self {
        Self {
            enable_sharpening: false,
            sharpness: 0.0,
        }
    }
}

/// How a requested sharpening value reaches a live FSR4 runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharpeningApply {
    /// The current provider config already matches the request.
    Unchanged,
    /// `enableSharpening` and `sharpness` are per-dispatch inputs of
    /// `ffxDispatchDescUpscale`. FFX 4.1.2 has no `ffxConfigure` key for sharpening (the five
    /// upscale keys cover velocity/reactiveness/shading-change/accumulation only), so a change
    /// is carried by the next `ffxDispatch` and never requires a context recreate.
    NextDispatch,
}

/// Map the normalized sharpness fraction (`0.0..=1.0`, which Java derives from its 0..100
/// `upscale_sharpness` slider by dividing by 100) onto the FFX 4.1.2 upscale dispatch contract.
///
/// * `0` (or below, or NaN) -> `enable_sharpening=false`, `sharpness=0.0` (provider-neutral);
/// * `(0, 1]` -> `enable_sharpening=true`, `sharpness` clamped to `0..=1`;
/// * `+inf` clamps to the maximum, `-inf` to zero.
#[must_use]
pub fn fsr4_sharpening_from_fraction(fraction: f32) -> SharpeningConfig {
    let value = if fraction.is_nan() {
        0.0
    } else {
        fraction.clamp(0.0, FSR4_SHARPNESS_MAX)
    };
    SharpeningConfig {
        enable_sharpening: value > 0.0,
        sharpness: value,
    }
}

/// The Java slider (`upscale_sharpness`, integer `0..=100`) mapped to the SDK's 0..1 range.
/// Java pushes `slider / 100.0` through `dx12SetUpscaleParams`; this helper pins that mapping
/// for tests and documentation.
#[must_use]
pub fn fsr4_sharpening_from_slider(percent: f32) -> SharpeningConfig {
    fsr4_sharpening_from_fraction(percent / 100.0)
}

/// The apply-or-recreate decision for sharpening: a differing request is a `NextDispatch`
/// descriptor update, never a context recreation.
#[must_use]
pub fn sharpening_apply_decision(
    current: SharpeningConfig,
    requested: SharpeningConfig,
) -> SharpeningApply {
    if current == requested {
        SharpeningApply::Unchanged
    } else {
        SharpeningApply::NextDispatch
    }
}

/// The FSR4 upscaler configuration. Sharpening stays provider-neutral (off, 0.0) until the
/// shared Java sharpness slider pushes a positive value through `dx12SetUpscaleParams`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fsr4Config {
    pub enabled: bool,
    pub quality: UpscaleQuality,
    pub enable_sharpening: bool,
    pub sharpness: f32,
}

impl Default for Fsr4Config {
    fn default() -> Self {
        Self {
            enabled: false,
            quality: UpscaleQuality::Quality,
            enable_sharpening: false,
            sharpness: 0.0,
        }
    }
}

impl Fsr4Config {
    /// The resolved, clamped sharpening fields handed to `ffxDispatch`.
    #[must_use]
    pub fn sharpening(&self) -> SharpeningConfig {
        let resolved = fsr4_sharpening_from_fraction(self.sharpness);
        SharpeningConfig {
            enable_sharpening: self.enable_sharpening && resolved.enable_sharpening,
            sharpness: resolved.sharpness,
        }
    }
}

/// The `[dx12-fsr]` context-creation line. Kept as a pure formatter so tests can pin that the
/// resolved sharpening fields are part of the creation evidence without a GPU context.
fn context_creation_line(
    config: &Fsr4Config,
    max_render: (u32, u32),
    max_upscale: (u32, u32),
    flags: u32,
) -> String {
    let sharpening = config.sharpening();
    format!(
        "[dx12-fsr] creating context maxRender={}x{} maxUpscale={}x{} quality={}({}) \
         sharpen={} sharpness={:.2} flags=0x{:x} ({})",
        max_render.0,
        max_render.1,
        max_upscale.0,
        max_upscale.1,
        config.quality.name(),
        config.quality.ordinal(),
        u8::from(sharpening.enable_sharpening),
        sharpening.sharpness,
        flags,
        create_flags_text(flags)
    )
}

/// The `[dx12-fsr]` line emitted when the shared Java sharpness slider changes the resolved
/// FSR4 dispatch fields.
fn sharpness_change_line(sharpening: SharpeningConfig) -> String {
    format!(
        "[dx12-fsr] sharpness changed: sharpen={} sharpness={:.2} \
         (source=dx12SetUpscaleParams; ffxDispatchDescUpscale fields; applies=next FSR4 \
         dispatch; context_recreate=0; legacy CAS fallback predicate unchanged)",
        u8::from(sharpening.enable_sharpening),
        sharpening.sharpness
    )
}

/// The environment/default enable policy (`fsr4EnabledByEnv:713-731`).
///
/// `DX12_UPSCALER=fsr4...` and `DX12_FSR4=1` force it on; with no override FSR4 is **on** by
/// default (the oracle's late-2026 change) and a missing DLL degrades to the normal blit path.
pub fn enabled_by_env(upscaler: Option<&str>, fsr4: Option<&str>) -> bool {
    if let Some(value) = upscaler {
        if value.to_ascii_lowercase().starts_with("fsr4") {
            return true;
        }
    }
    if let Some(value) = fsr4 {
        if value.starts_with('1') {
            return true;
        }
    }
    true
}

/// Inputs to [`choose_create_flags`], split out so the decision is unit-testable.
#[derive(Debug, Clone, Copy, Default)]
pub struct CreateFlagInputs {
    /// `DX12_FSR4_FLAGS` (decimal or `0x` hex), which wins over everything.
    pub forced_flags: Option<u32>,
    /// `DX12_FSR4_HDR=1`: treat an 8-bit target as linear HDR.
    pub hdr: bool,
    /// `DX12_FSR4_DEBUG=1`: add `FFX_UPSCALE_ENABLE_DEBUG_CHECKING`.
    pub debug: bool,
}

/// `chooseCreateFlags` (`fsr4_upscale.cpp:237-260`).
///
/// The world target is RGBA8 and not linearised, so the default is
/// `AUTO_EXPOSURE | DEPTH_INVERTED | NON_LINEAR_COLORSPACE`; floating-point colour and the
/// explicit HDR override get `HIGH_DYNAMIC_RANGE` instead.
pub fn choose_create_flags(color_format: u32, inputs: CreateFlagInputs) -> u32 {
    if let Some(flags) = inputs.forced_flags {
        evidence(format!(
            "[dx12-fsr] create flags forced by DX12_FSR4_FLAGS=0x{flags:x}"
        ));
        return flags;
    }
    let eight_bit = matches!(
        color_format,
        // R8G8B8A8_UNORM / SRGB, B8G8R8A8_UNORM / SRGB, R8G8B8A8_TYPELESS
        28 | 29 | 87 | 91 | 27
    );
    let mut flags = FFX_UPSCALE_ENABLE_AUTO_EXPOSURE | FFX_UPSCALE_ENABLE_DEPTH_INVERTED;
    if eight_bit && !inputs.hdr {
        flags |= FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE;
    } else {
        flags |= FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE;
    }
    if inputs.debug {
        flags |= FFX_UPSCALE_ENABLE_DEBUG_CHECKING;
    }
    flags
}

/// Human-readable create flags for the `[dx12-fsr]` context line.
pub fn create_flags_text(flags: u32) -> String {
    let mut parts = Vec::new();
    if flags & FFX_UPSCALE_ENABLE_AUTO_EXPOSURE != 0 {
        parts.push("auto-exposure");
    }
    if flags & FFX_UPSCALE_ENABLE_DEPTH_INVERTED != 0 {
        parts.push("depth-inverted");
    }
    if flags & FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE != 0 {
        parts.push("non-linear");
    }
    if flags & FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE != 0 {
        parts.push("hdr");
    }
    if flags & FFX_UPSCALE_ENABLE_DEBUG_CHECKING != 0 {
        parts.push("debug-checking");
    }
    if parts.is_empty() {
        "(none)".to_owned()
    } else {
        parts.join("|")
    }
}

/// Camera parameters the dispatch contract expects from the shared capture
/// (`fsr4_upscale.cpp:1076-1080`, `:934-944`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraParams {
    pub near: f32,
    pub far: f32,
    pub fov_y: f32,
}

impl Default for CameraParams {
    fn default() -> Self {
        Self {
            near: 0.05,
            far: 1024.0,
            fov_y: 1.221_730_5,
        }
    }
}

impl CameraParams {
    /// The oracle's fallbacks: a non-finite/negative near, a far behind near and a FOV outside
    /// `(0.05, 3.1)` fall back to the documented defaults; NaN never reaches the provider.
    pub fn sanitized(self) -> Self {
        let near = if self.near.is_finite() && self.near > 0.0 {
            self.near
        } else {
            0.05
        };
        let far = if self.far.is_finite() && self.far > near {
            self.far
        } else {
            1024.0
        };
        let fov_y = if self.fov_y.is_finite() && self.fov_y > 0.05 && self.fov_y < 3.1 {
            self.fov_y
        } else {
            1.221_730_5
        };
        Self { near, far, fov_y }
    }
}

/// One dispatch's resources and per-frame parameters.
pub struct UpscaleInputs<'a> {
    pub command_list: &'a ID3D12GraphicsCommandList,
    /// Render-resolution colour (RGBA8 for the 26.4 world target).
    pub color: &'a ID3D12Resource,
    /// Render-resolution depth, already an FFX-compatible 32-bit format (R32_FLOAT).
    pub depth: &'a ID3D12Resource,
    /// Render-resolution pixel-space motion vectors (R16G16_FLOAT), jitter-free.
    pub motion_vectors: &'a ID3D12Resource,
    /// Display-resolution output with `ALLOW_UNORDERED_ACCESS`.
    pub output: &'a ID3D12Resource,
    pub render_size: (u32, u32),
    pub upscale_size: (u32, u32),
    /// Pixel-space jitter from the shared capture; the sign is applied by the runtime.
    pub jitter: (f32, f32),
    /// Scene cut / first frame / reset pulse.
    pub reset: bool,
    pub camera: CameraParams,
    /// DXGI format ordinal of `color` (the create-flag decision needs it).
    pub color_format: u32,
}

/// What one successful dispatch reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DispatchStats {
    pub millis: f64,
    pub reset: bool,
    pub frames: u64,
    /// `ffxDispatchDescUpscale::enableSharpening` sent with this dispatch.
    pub enable_sharpening: bool,
    /// `ffxDispatchDescUpscale::sharpness` sent with this dispatch (SDK range 0..=1).
    pub sharpness: f32,
}

/// The FSR4 state machine. One per process (held by the JNI bridge), never one per frame.
pub struct Fsr4Runtime {
    config: Fsr4Config,
    /// Environment-selected FSR4 provider key/value overrides, read once in [`Self::new`].
    tuning: Fsr4Tuning,
    /// True when the requested overrides differ from what the current context received.
    tuning_pending: bool,
    /// Summary of the overrides applied to the current context, or `None` when no context exists.
    tuning_applied: Option<String>,
    config_explicit: bool,
    env_enabled: bool,
    library: Option<FfxLibrary>,
    load_error: Option<String>,
    context: Option<UpscaleContext>,
    create_error: Option<String>,
    disabled: Option<String>,
    versions: Vec<VersionInfo>,
    versions_logged: bool,
    provider: Option<ProviderVersion>,
    needs_reset: bool,
    frames: u64,
    last_availability: Option<String>,
    last_dispatch_log: Option<String>,
}

impl Default for Fsr4Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl Fsr4Runtime {
    pub fn new() -> Self {
        let upscaler = std::env::var("DX12_UPSCALER").ok();
        let fsr4 = std::env::var("DX12_FSR4").ok();
        let env_enabled = enabled_by_env(upscaler.as_deref(), fsr4.as_deref());
        evidence(format!(
            "[dx12-fsr] enable policy: env_default={} (DX12_UPSCALER='{}' DX12_FSR4='{}'); FSR4 \
             is on by default, missing DLLs degrade to the native blit",
            u8::from(env_enabled),
            upscaler.as_deref().unwrap_or("(unset)"),
            fsr4.as_deref().unwrap_or("(unset)")
        ));
        let (tuning, tuning_warnings) = Fsr4Tuning::from_env();
        for warning in &tuning_warnings {
            evidence(format!("[dx12-fsr] tuning: {warning}"));
        }
        if !tuning.is_empty() {
            evidence(format!(
                "[dx12-fsr] tuning requested (opt-in): {}",
                tuning.summary()
            ));
        }
        Self {
            config: Fsr4Config::default(),
            tuning,
            tuning_pending: false,
            tuning_applied: None,
            config_explicit: false,
            env_enabled,
            library: None,
            load_error: None,
            context: None,
            create_error: None,
            disabled: None,
            versions: Vec::new(),
            versions_logged: false,
            provider: None,
            needs_reset: true,
            frames: 0,
            last_availability: None,
            last_dispatch_log: None,
        }
    }

    pub fn config(&self) -> Fsr4Config {
        self.config
    }

    /// Store or clear one FSR4 provider tuning override pushed by Java
    /// (`dx12FfxSetProviderTuning`). `value = None` (JNI `NaN`) removes the override.
    ///
    /// The running provider context is left untouched: FFX contexts are created rarely and a
    /// context may have GPU work in flight, so the requested overrides are applied by
    /// [`Self::apply_tuning_to_context`] when the context is next created. An unchanged value is
    /// a no-op, and the default (no overrides) never calls `ffxConfigure`.
    pub fn set_provider_tuning(&mut self, key: i32, value: Option<f32>) -> Result<(), FfxError> {
        let key = UpscaleKey::from_index(key).ok_or_else(|| FfxError::Argument {
            message: format!(
                "FSR4 tuning key {key} is outside 0..={}",
                UpscaleKey::ALL.len() - 1
            ),
        })?;
        let changed = self.tuning.set(key, value)?;
        if changed {
            self.tuning_pending = true;
            evidence(format!(
                "[dx12-fsr] tuning requested (applies when the provider context is next created): \
                 {}",
                self.tuning.summary()
            ));
        }
        Ok(())
    }

    /// Requested FSR4 overrides, for honest status text and tests.
    #[must_use]
    pub fn provider_tuning(&self) -> &Fsr4Tuning {
        &self.tuning
    }

    /// Whether the current policy enables FSR4 (explicit Java config, else the env default).
    pub fn effective_enabled(&self) -> bool {
        if self.config_explicit {
            self.config.enabled
        } else {
            self.env_enabled
        }
    }

    /// `fsr4IsActive`: the context exists **and** the config enables the feature.
    pub fn is_active(&self) -> bool {
        self.effective_enabled() && self.context.is_some()
    }

    pub fn is_available(&self) -> bool {
        self.context.is_some()
    }

    pub fn provider(&self) -> Option<&ProviderVersion> {
        self.provider.as_ref()
    }

    pub fn versions(&self) -> &[VersionInfo] {
        &self.versions
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn last_error(&self) -> Option<&str> {
        self.disabled
            .as_deref()
            .or(self.create_error.as_deref())
            .or(self.load_error.as_deref())
    }

    /// `fsr4SetConfig`: clamp, remember that Java is authoritative, reset history on change.
    ///
    /// Returns whether anything changed (the oracle logs only on change).
    pub fn set_config(&mut self, enabled: bool, quality: i32) -> bool {
        let quality = UpscaleQuality::from_ordinal(quality);
        let changed = !self.config_explicit
            || enabled != self.config.enabled
            || quality != self.config.quality;
        self.config.enabled = enabled;
        self.config.quality = quality;
        self.config_explicit = true;
        if changed {
            self.needs_reset = true;
            let sharpening = self.config.sharpening();
            evidence(format!(
                "[dx12-fsr] config enabled={} quality={}({}) sharpen={} sharpness={:.2} \
                 (quality is display-only; FSR selects its mode from renderSize/upscaleSize; \
                 sharpening is the shared Java sharpness slider via dx12SetUpscaleParams)",
                u8::from(enabled),
                quality.name(),
                quality.ordinal(),
                u8::from(sharpening.enable_sharpening),
                sharpening.sharpness
            ));
        }
        changed
    }

    /// Store the FSR4 sharpening requested by the shared Java sharpness slider
    /// (`dx12SetUpscaleParams`, value already normalized to 0..1).
    ///
    /// Sharpening is not one of the five `ffxConfigure` upscale keys: FFX 4.1.2 carries
    /// `enableSharpening`/`sharpness` in `ffxDispatchDescUpscale` on every frame. A change
    /// therefore applies from the next FSR4 dispatch without touching the context, command
    /// lists, or FG/RR ordering. Returns whether the resolved provider config changed.
    pub fn set_sharpness(&mut self, fraction: f32) -> bool {
        let requested = fsr4_sharpening_from_fraction(fraction);
        let current = self.config.sharpening();
        if sharpening_apply_decision(current, requested) == SharpeningApply::Unchanged {
            return false;
        }
        self.config.enable_sharpening = requested.enable_sharpening;
        self.config.sharpness = requested.sharpness;
        evidence(sharpness_change_line(requested));
        true
    }

    /// `fsr4Reset`: next dispatch carries `reset=true`.
    pub fn reset(&mut self) {
        self.needs_reset = true;
    }

    /// Ensure a context can serve this dispatch **before** the caller records transitions.
    ///
    /// Returns `Ok(true)` when a context was created, `Ok(false)` when it was reused. A
    /// [`FfxError::ContextRecreateRequired`] tells the caller to wait for device idle,
    /// [`Self::shutdown`], and retry (the native blit path does exactly that).
    pub fn prepare_dispatch(
        &mut self,
        device: &ID3D12Device,
        render: (u32, u32),
        upscale: (u32, u32),
        color_format: u32,
    ) -> Result<bool, FfxError> {
        let flags = choose_create_flags(color_format, read_create_flag_inputs());
        self.ensure_context(device, render, upscale, flags)
    }

    /// Load the signed runtime on first use, so a direct `dispatch` (without the JNI
    /// `dx12Fsr4IsAvailable` probe) behaves like the oracle's `ensureLibrary` call.
    fn ensure_library(&mut self, device: &ID3D12Device) -> Result<(), FfxError> {
        if self.library.is_some() {
            return Ok(());
        }
        if let Some(reason) = self.disabled.clone() {
            return Err(FfxError::Disabled { reason });
        }
        if let Some(error) = self.load_error.clone() {
            evidence(format!(
                "[dx12-fsr] runtime load already failed: {error}; not retrying"
            ));
            return Err(FfxError::NotLoaded);
        }
        match FfxLibrary::load() {
            Ok(library) => {
                self.library = Some(library);
                self.log_versions_once(device);
                Ok(())
            }
            Err(error) => {
                self.load_error = Some(error.to_string());
                evidence(format!("[dx12-fsr] unavailable: {error}"));
                Err(error)
            }
        }
    }

    /// `fsr4IsAvailable`: load the runtime and create the capability context.
    ///
    /// This is the only place that creates the 1920x1080 probe context. It logs one availability
    /// line per distinct outcome and never panics on a missing DLL/symbol/device.
    pub fn probe(&mut self, device: &ID3D12Device) -> bool {
        if let Some(reason) = self.disabled.clone() {
            self.log_availability(false, &reason);
            return false;
        }
        if self.context.is_some() {
            self.log_availability(true, "");
            return true;
        }
        if self.library.is_none() && self.load_error.is_none() {
            match FfxLibrary::load() {
                Ok(library) => {
                    self.library = Some(library);
                    self.log_versions_once(device);
                }
                Err(error) => {
                    self.load_error = Some(error.to_string());
                    evidence(format!("[dx12-fsr] unavailable: {error}"));
                    self.log_availability(false, &error.to_string());
                    return false;
                }
            }
        }
        if let Some(error) = self.load_error.clone() {
            self.log_availability(false, &error);
            return false;
        }
        let flags = choose_create_flags(
            DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32,
            read_create_flag_inputs(),
        );
        match self.ensure_context(device, PROBE_MAX_RENDER, PROBE_MAX_UPSCALE, flags) {
            Ok(_) => {
                self.log_availability(true, "");
                true
            }
            Err(error) => {
                self.log_availability(false, &error.to_string());
                false
            }
        }
    }

    /// Create the context when none exists; reuse when it covers the request and flags match.
    ///
    /// A too-small context or a different colour-space flag set is a *recreate required* error:
    /// the caller must wait for the GPU to idle (the native session owns that wait) and call
    /// [`Self::shutdown`] before dispatching again. Recreating under an open list is exactly the
    /// hazard the oracle's `deviceWaitIdle` prevented.
    pub fn ensure_context(
        &mut self,
        device: &ID3D12Device,
        max_render: (u32, u32),
        max_upscale: (u32, u32),
        flags: u32,
    ) -> Result<bool, FfxError> {
        if let Some(context) = &self.context {
            if context.covers(max_render, max_upscale) && context.flags == flags {
                return Ok(false);
            }
            let reason = format!(
                "context max render={}x{} upscale={}x{} flags=0x{:x} cannot serve render={}x{} \
                 upscale={}x{} flags=0x{:x}",
                context.max_render.0,
                context.max_render.1,
                context.max_upscale.0,
                context.max_upscale.1,
                context.flags,
                max_render.0,
                max_render.1,
                max_upscale.0,
                max_upscale.1,
                flags
            );
            evidence(format!(
                "[dx12-fsr] recreate required: {reason}; caller must device-wait-idle first"
            ));
            return Err(FfxError::ContextRecreateRequired { reason });
        }
        if let Some(reason) = &self.disabled {
            return Err(FfxError::Disabled {
                reason: reason.clone(),
            });
        }
        self.ensure_library(device)?;
        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
        evidence(context_creation_line(
            &self.config,
            max_render,
            max_upscale,
            flags,
        ));
        let started = Instant::now();
        let context = match library.create_upscale_context(device, max_render, max_upscale, flags) {
            Ok(context) => context,
            Err(error) => {
                let message = error.to_string();
                evidence(format!("[dx12-fsr] {message}"));
                self.create_error = Some(message.clone());
                self.disabled = Some(message.clone());
                return Err(error);
            }
        };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let context_raw = context.raw();
        self.provider = context.provider.clone();
        if let Some(provider) = &self.provider {
            evidence(format!(
                "[dx12-fsr] provider='{}' id={}",
                provider.name,
                provider_id_text(provider.id)
            ));
        }
        evidence(format!(
            "[dx12-fsr] context created maxRender={}x{} maxUpscale={}x{} in {:.1} ms",
            context.max_render.0,
            context.max_render.1,
            context.max_upscale.0,
            context.max_upscale.1,
            millis
        ));
        self.context = Some(context);
        self.create_error = None;
        self.needs_reset = true;
        self.apply_tuning_to_context(context_raw);
        Ok(true)
    }

    /// Apply the environment-selected FSR4 key/value overrides to a freshly created context.
    ///
    /// With no `DX12_FSR4_*` tuning variable set this is a no-op: no `ffxConfigure` call and no
    /// provider-visible change. Each supplied key is attempted exactly once per context; a
    /// rejected key is logged with its provider error and leaves upscaling enabled.
    fn apply_tuning_to_context(&mut self, context: api::FfxContext) {
        if self.tuning.is_empty() {
            self.tuning_pending = false;
            self.tuning_applied = Some("off (provider defaults kept)".to_owned());
            return;
        }
        let Some(library) = self.library.as_ref() else {
            evidence("[dx12-fsr] tuning skipped: runtime library is not loaded");
            self.tuning_applied = None;
            return;
        };
        let report = apply_fsr4_tuning_with(&self.tuning, |_, desc| {
            library.configure(context, &desc.header)
        });
        evidence(format!("[dx12-fsr] tuning applied: {}", report.summary()));
        self.tuning_pending = false;
        self.tuning_applied = Some(report.summary());
    }

    /// `fsr4Dispatch`: build the descriptor, run through the SEH shim, keep the reset latch.
    pub fn dispatch(
        &mut self,
        device: &ID3D12Device,
        inputs: &UpscaleInputs<'_>,
    ) -> Result<DispatchStats, FfxError> {
        validate_sizes(inputs.render_size, inputs.upscale_size)?;
        let flags = choose_create_flags(inputs.color_format, read_create_flag_inputs());
        self.ensure_context(device, inputs.render_size, inputs.upscale_size, flags)?;
        let context = self.context.as_ref().ok_or(FfxError::NotLoaded)?;
        let reset = inputs.reset || self.needs_reset;
        let camera = inputs.camera.sanitized();
        let sharpening = self.config.sharpening();
        let jitter_sign =
            jitter_sign_from_env(std::env::var("DX12_FSR4_JITTER_SIGN").ok().as_deref());

        let mut desc = DispatchDescUpscale {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_UPSCALE,
                next: ptr::null_mut(),
            },
            command_list: Interface::as_raw(inputs.command_list),
            // SAFETY: every pointer is a live caller-owned D3D12 resource for this call; the
            // helper does not retain it and only calls GetDesc.
            color: unsafe {
                api::resource_from_dx12(
                    Interface::as_raw(inputs.color),
                    FFX_API_RESOURCE_STATE_COMPUTE_READ,
                )
            },
            depth: unsafe {
                api::resource_from_dx12(
                    Interface::as_raw(inputs.depth),
                    FFX_API_RESOURCE_STATE_COMPUTE_READ,
                )
            },
            motion_vectors: unsafe {
                api::resource_from_dx12(
                    Interface::as_raw(inputs.motion_vectors),
                    FFX_API_RESOURCE_STATE_COMPUTE_READ,
                )
            },
            exposure: FfxApiResource::default(),
            reactive: FfxApiResource::default(),
            transparency_and_composition: FfxApiResource::default(),
            // SAFETY: as above; the output must be created with ALLOW_UNORDERED_ACCESS.
            output: unsafe {
                api::resource_from_dx12(
                    Interface::as_raw(inputs.output),
                    api::FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
                )
            },
            jitter_offset: FfxApiFloatCoords2D {
                x: jitter_sign * inputs.jitter.0,
                y: jitter_sign * inputs.jitter.1,
            },
            // Pixel-space motion vectors at render resolution.
            motion_vector_scale: FfxApiFloatCoords2D { x: 1.0, y: 1.0 },
            render_size: FfxApiDimensions2D {
                width: inputs.render_size.0,
                height: inputs.render_size.1,
            },
            upscale_size: FfxApiDimensions2D {
                width: inputs.upscale_size.0,
                height: inputs.upscale_size.1,
            },
            enable_sharpening: u8::from(sharpening.enable_sharpening),
            sharpness: sharpening.sharpness,
            // Fixed 60 Hz approximation, exactly like the oracle: FSR uses it for temporal weight.
            frame_time_delta: 16.667,
            pre_exposure: 1.0,
            reset: u8::from(reset),
            camera_near: camera.near,
            camera_far: camera.far,
            camera_fov_angle_vertical: camera.fov_y,
            view_space_to_meters_factor: 1.0,
            flags: 0,
        };
        // The optional inputs are null resources with the state the oracle supplied (the
        // description is zeroed, which is what `ffxApiGetResourceDX12(nullptr, …)` did).
        desc.exposure.state = FFX_API_RESOURCE_STATE_COMPUTE_READ;
        desc.reactive.state = FFX_API_RESOURCE_STATE_COMPUTE_READ;
        desc.transparency_and_composition.state = FFX_API_RESOURCE_STATE_COMPUTE_READ;

        let library = self.library.as_ref().ok_or(FfxError::NotLoaded)?;
        let started = Instant::now();
        // SAFETY: `library` owns the resolved `ffxDispatch`, `context.raw()` is the live context
        // created by that library, and `desc` is a fully initialised `repr(C)` descriptor that
        // outlives the call. The shim catches native faults.
        let outcome = unsafe { guarded::dispatch_guarded(library, context.raw(), &desc.header) };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        match outcome {
            Ok(()) => {
                self.needs_reset = false;
                self.frames = self.frames.saturating_add(1);
                if self.frames == 1 || self.frames % 600 == 0 {
                    let provider = self
                        .provider
                        .as_ref()
                        .map_or("(unknown)", |provider| provider.name.as_str());
                    let line = format!(
                        "[dx12-fsr] dispatch ok: src={}x{} out={}x{} quality={}({}) reset={} \
                         camera(near={:.3} far={:.1} fov={:.2}deg) provider='{}' ({:.2} ms, \
                         frames={})",
                        inputs.render_size.0,
                        inputs.render_size.1,
                        inputs.upscale_size.0,
                        inputs.upscale_size.1,
                        self.config.quality.name(),
                        self.config.quality.ordinal(),
                        u8::from(reset),
                        camera.near,
                        camera.far,
                        camera.fov_y.to_degrees(),
                        provider,
                        millis,
                        self.frames
                    );
                    if self.last_dispatch_log.as_deref() != Some(&line) {
                        evidence(&line);
                        self.last_dispatch_log = Some(line);
                    }
                }
                Ok(DispatchStats {
                    millis,
                    reset,
                    frames: self.frames,
                    enable_sharpening: sharpening.enable_sharpening,
                    sharpness: sharpening.sharpness,
                })
            }
            Err(FfxError::DispatchCrashed) => {
                self.needs_reset = true;
                let reason = "ffxDispatch raised a native exception (SEH)".to_owned();
                self.disabled = Some(reason.clone());
                evidence(format!(
                    "[dx12-fsr] {reason}; render={}x{} out={}x{} -> FSR4 disabled for this process",
                    inputs.render_size.0,
                    inputs.render_size.1,
                    inputs.upscale_size.0,
                    inputs.upscale_size.1
                ));
                Err(FfxError::DispatchCrashed)
            }
            Err(error) => {
                self.needs_reset = true;
                let line = format!("[dx12-fsr] dispatch failed: {error}");
                if self.last_dispatch_log.as_deref() != Some(&line) {
                    evidence(&line);
                    self.last_dispatch_log = Some(line);
                }
                Err(error)
            }
        }
    }

    /// One-line status for `dx12GetFsr4Status` (settings page / evidence).
    pub fn status_text(&self) -> String {
        let mut line = if let Some(context) = &self.context {
            let provider = self
                .provider
                .as_ref()
                .map_or_else(|| "(unknown)".to_owned(), |p| p.name.clone());
            let id = self
                .provider
                .as_ref()
                .map_or_else(|| "0x0".to_owned(), |p| provider_id_text(p.id));
            format!(
                "FSR4: ready provider='{provider}' (id={id}) maxUpscale={}x{} flags=0x{:x} \
                 enabled={} active={} frames={}",
                context.max_upscale.0,
                context.max_upscale.1,
                context.flags,
                u8::from(self.effective_enabled()),
                u8::from(self.is_active()),
                self.frames
            )
        } else if let Some(reason) = self.last_error() {
            format!("FSR4: unavailable: {reason}")
        } else if self.library.is_some() {
            "FSR4: loader loaded; no context (call dx12Fsr4IsAvailable with a device)".to_owned()
        } else {
            "FSR4: not initialised (no FidelityFX runtime probe yet)".to_owned()
        };
        let sharpening = self.config.sharpening();
        line.push_str(&format!(
            " | sharpening: sharpen={} sharpness={:.2} apply=next-fsr4-dispatch",
            u8::from(sharpening.enable_sharpening),
            sharpening.sharpness
        ));
        line.push_str(&format!(
            " | tuning_requested={} pending_next_context={} applied_to_current_context={}",
            self.tuning.summary(),
            u8::from(self.tuning_pending),
            self.tuning_applied.as_deref().unwrap_or("(no context)")
        ));
        line
    }

    /// Destroy the context; the library stays loaded (never `FreeLibrary`).
    pub fn shutdown(&mut self) {
        if let Some(mut context) = self.context.take() {
            if let Some(library) = &self.library {
                library.destroy_upscale_context(&mut context);
            }
            self.provider = None;
            evidence("[dx12-fsr] context destroyed (runtime DLL intentionally stays loaded)");
        }
        self.needs_reset = true;
        self.tuning_applied = None;
    }

    fn log_versions_once(&mut self, device: &ID3D12Device) {
        if self.versions_logged {
            return;
        }
        self.versions_logged = true;
        let Some(library) = &self.library else {
            return;
        };
        match library.query_versions(device) {
            Ok(versions) => {
                if versions.is_empty() {
                    evidence("[dx12-fsr] no upscaler versions reported for this device");
                } else {
                    evidence(format!(
                        "[dx12-fsr] available upscaler versions ({}): {}",
                        versions.len(),
                        versions_text(&versions)
                    ));
                }
                self.versions = versions;
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-fsr] ffxQuery(GetVersions) failed: {error}; continuing without the list"
                ));
            }
        }
    }

    fn log_availability(&mut self, available: bool, reason: &str) {
        let line = if available {
            let context = self.context.as_ref();
            format!(
                "[dx12-fsr] available=1 active={} provider='{}' id={} maxRender={}x{} \
                 maxUpscale={}x{} flags=0x{:x}",
                u8::from(self.is_active()),
                self.provider
                    .as_ref()
                    .map_or("(unknown)", |provider| provider.name.as_str()),
                self.provider.as_ref().map_or_else(
                    || "0x0".to_owned(),
                    |provider| provider_id_text(provider.id)
                ),
                context.map_or(0, |context| context.max_render.0),
                context.map_or(0, |context| context.max_render.1),
                context.map_or(0, |context| context.max_upscale.0),
                context.map_or(0, |context| context.max_upscale.1),
                context.map_or(0, |context| context.flags)
            )
        } else {
            format!("[dx12-fsr] available=0 active=0 reason={reason}")
        };
        if self.last_availability.as_deref() != Some(&line) {
            evidence(&line);
            self.last_availability = Some(line);
        }
    }
}

/// Validate the sizes before any FFX call (a zero dimension is a caller bug, not a provider one).
pub fn validate_sizes(render: (u32, u32), upscale: (u32, u32)) -> Result<(), FfxError> {
    if render.0 == 0 || render.1 == 0 || upscale.0 == 0 || upscale.1 == 0 {
        return Err(FfxError::Argument {
            message: format!(
                "dispatch with a zero size (render={}x{} upscale={}x{})",
                render.0, render.1, upscale.0, upscale.1
            ),
        });
    }
    Ok(())
}

/// `jitterSign` (`fsr4_upscale.cpp:223-231`): default −1 (AMD sample convention), `1` flips it.
pub fn jitter_sign_from_env(value: Option<&str>) -> f32 {
    if value.is_some_and(|value| value.starts_with('1')) {
        1.0
    } else {
        -1.0
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|value| {
        value
            .chars()
            .next()
            .is_some_and(|first| matches!(first, '1' | 't' | 'T' | 'y' | 'Y'))
    })
}

fn env_u32(name: &str) -> Option<u32> {
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    let parsed = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .map_or_else(|| value.parse::<u32>(), |hex| u32::from_str_radix(hex, 16));
    parsed.ok()
}

fn read_create_flag_inputs() -> CreateFlagInputs {
    CreateFlagInputs {
        forced_flags: env_u32("DX12_FSR4_FLAGS"),
        hdr: env_flag("DX12_FSR4_HDR"),
        debug: env_flag("DX12_FSR4_DEBUG"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        FFX_UPSCALE_ENABLE_AUTO_EXPOSURE, FFX_UPSCALE_ENABLE_DEPTH_INVERTED,
        FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE, FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE,
    };

    #[test]
    fn the_environment_default_is_on_but_explicit_overrides_win() {
        assert!(enabled_by_env(None, None), "no override means FSR4 on");
        assert!(enabled_by_env(Some("Fsr4"), None));
        assert!(enabled_by_env(None, Some("1")));
        assert!(enabled_by_env(Some("dlss"), Some("0")));
        // The explicit Java push overrides the env default in both directions.
        let mut runtime = Fsr4Runtime::new();
        assert!(runtime.effective_enabled());
        assert!(!runtime.is_active(), "no context yet: never claim active");
        runtime.set_config(false, 1);
        assert!(!runtime.effective_enabled());
        assert!(!runtime.is_active());
        runtime.set_config(true, 3);
        assert!(runtime.effective_enabled());
        assert!(!runtime.is_active(), "still no context");
    }

    #[test]
    fn config_quality_clamps_and_resets_only_on_change() {
        let mut runtime = Fsr4Runtime::new();
        assert!(runtime.set_config(true, 9));
        assert_eq!(runtime.config().quality, UpscaleQuality::UltraPerformance);
        assert!(
            !runtime.set_config(true, 99),
            "same clamped quality: no change"
        );
        assert!(runtime.set_config(true, -3));
        assert_eq!(runtime.config().quality, UpscaleQuality::NativeAa);
    }

    #[test]
    fn create_flags_match_the_rgba8_world_target() {
        let flags = choose_create_flags(28, CreateFlagInputs::default());
        assert_eq!(
            flags,
            FFX_UPSCALE_ENABLE_AUTO_EXPOSURE
                | FFX_UPSCALE_ENABLE_DEPTH_INVERTED
                | FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE
        );
        assert_eq!(
            choose_create_flags(10, CreateFlagInputs::default()),
            FFX_UPSCALE_ENABLE_AUTO_EXPOSURE
                | FFX_UPSCALE_ENABLE_DEPTH_INVERTED
                | FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE,
            "RGBA16F is linear HDR"
        );
        assert_eq!(
            choose_create_flags(
                28,
                CreateFlagInputs {
                    hdr: true,
                    ..CreateFlagInputs::default()
                }
            ),
            FFX_UPSCALE_ENABLE_AUTO_EXPOSURE
                | FFX_UPSCALE_ENABLE_DEPTH_INVERTED
                | FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE,
            "DX12_FSR4_HDR treats the 8-bit target as linear"
        );
        assert_eq!(
            choose_create_flags(
                28,
                CreateFlagInputs {
                    forced_flags: Some(0x42),
                    ..CreateFlagInputs::default()
                }
            ),
            0x42
        );
        assert_eq!(
            choose_create_flags(
                10,
                CreateFlagInputs {
                    debug: true,
                    ..CreateFlagInputs::default()
                }
            ) & FFX_UPSCALE_ENABLE_DEBUG_CHECKING,
            FFX_UPSCALE_ENABLE_DEBUG_CHECKING
        );
        assert!(create_flags_text(0x1a9).contains("auto-exposure|depth-inverted|non-linear"));
    }

    #[test]
    fn jitter_sign_defaults_to_minus_one_and_can_be_flipped() {
        assert_eq!(jitter_sign_from_env(None), -1.0);
        assert_eq!(jitter_sign_from_env(Some("0")), -1.0);
        assert_eq!(jitter_sign_from_env(Some("1")), 1.0);
        assert_eq!(jitter_sign_from_env(Some("-1")), -1.0);
    }

    #[test]
    fn camera_fallbacks_never_forward_nan_or_inverted_planes() {
        let camera = CameraParams {
            near: f32::NAN,
            far: 0.0,
            fov_y: 5.0,
        }
        .sanitized();
        assert_eq!(camera.near, 0.05);
        assert_eq!(camera.far, 1024.0);
        assert!((camera.fov_y - 1.221_730_5).abs() < 1e-6);

        let camera = CameraParams {
            near: 0.1,
            far: 512.0,
            fov_y: 1.2,
        }
        .sanitized();
        assert_eq!(
            camera,
            CameraParams {
                near: 0.1,
                far: 512.0,
                fov_y: 1.2
            }
        );

        let camera = CameraParams {
            near: 2.0,
            far: 1.0,
            fov_y: 0.01,
        }
        .sanitized();
        assert_eq!(camera.far, 1024.0, "far behind near must fall back");
        assert!((camera.fov_y - 1.221_730_5).abs() < 1e-6);
    }

    #[test]
    fn the_status_text_never_claims_a_context_that_does_not_exist() {
        let runtime = Fsr4Runtime::new();
        let status = runtime.status_text();
        assert!(status.contains("not initialised"), "{status}");
        assert!(!status.contains("ready"), "{status}");

        let mut runtime = Fsr4Runtime::new();
        runtime.set_config(true, 1);
        let status = runtime.status_text();
        assert!(!status.contains("ready"), "{status}");
        assert!(!status.contains("active=1"), "{status}");
    }

    #[test]
    fn provider_tuning_setter_is_default_neutral_clamped_and_reports_pending() {
        let mut runtime = Fsr4Runtime::new();
        // Neutralise any host environment overrides so this test pins the default path.
        for key in UpscaleKey::ALL {
            runtime
                .set_provider_tuning(key.index() as i32, None)
                .unwrap();
        }
        let before = runtime.provider_tuning().summary();
        assert!(runtime.provider_tuning().is_empty(), "{before}");

        // Repeating an unset key must not change the runtime or its status.
        let status_before_repeat = runtime.status_text();
        runtime
            .set_provider_tuning(UpscaleKey::VelocityFactor.index() as i32, None)
            .unwrap();
        assert_eq!(runtime.status_text(), status_before_repeat);

        runtime
            .set_provider_tuning(UpscaleKey::VelocityFactor.index() as i32, Some(2.0))
            .unwrap();
        assert_eq!(
            runtime.provider_tuning().get(UpscaleKey::VelocityFactor),
            Some(1.0),
            "the runtime stores the clamped wrapper value"
        );
        let status = runtime.status_text();
        assert!(status.contains("velocity-factor=1.000000"), "{status}");
        assert!(status.contains("pending_next_context=1"), "{status}");
        assert!(status.contains("(no context)"), "{status}");

        runtime
            .set_provider_tuning(UpscaleKey::VelocityFactor.index() as i32, None)
            .unwrap();
        assert!(runtime.provider_tuning().is_empty());
        assert!(
            runtime
                .set_provider_tuning(99, Some(0.5))
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
        assert!(
            runtime
                .set_provider_tuning(
                    UpscaleKey::ReactivenessScale.index() as i32,
                    Some(f32::INFINITY)
                )
                .is_err()
        );
    }

    #[test]
    fn zero_sizes_are_rejected_before_any_provider_call() {
        assert!(matches!(
            validate_sizes((0, 720), (1280, 720)),
            Err(FfxError::Argument { .. })
        ));
        assert!(matches!(
            validate_sizes((857, 482), (0, 720)),
            Err(FfxError::Argument { .. })
        ));
        assert!(validate_sizes((857, 482), (1280, 720)).is_ok());
    }

    #[test]
    fn sharpening_mapping_matches_the_ffx_412_dispatch_units_and_clamps() {
        // FFX 4.1.2 ffx_upscale.h: sharpness is "between 0 and 1"; 0 disables the pass.
        let off = fsr4_sharpening_from_slider(0.0);
        assert_eq!(off, SharpeningConfig::default());
        assert!(!off.enable_sharpening);
        assert_eq!(off.sharpness, 0.0);

        let half = fsr4_sharpening_from_slider(50.0);
        assert!(half.enable_sharpening);
        assert_eq!(half.sharpness, 0.5);

        let full = fsr4_sharpening_from_slider(100.0);
        assert!(full.enable_sharpening);
        assert_eq!(full.sharpness, 1.0);
        assert_eq!(
            fsr4_sharpening_from_slider(250.0),
            full,
            "above 100% clamps to the SDK maximum"
        );
        assert_eq!(
            fsr4_sharpening_from_slider(-25.0),
            off,
            "below 0% clamps to the provider-neutral value"
        );
        assert_eq!(
            fsr4_sharpening_from_fraction(f32::NAN),
            off,
            "NaN is neutral and never forwarded"
        );
        assert_eq!(fsr4_sharpening_from_fraction(f32::INFINITY), full);
        assert_eq!(fsr4_sharpening_from_fraction(f32::NEG_INFINITY), off);
        let one_percent = fsr4_sharpening_from_slider(1.0);
        assert!(one_percent.enable_sharpening);
        assert_eq!(one_percent.sharpness, 0.01);
    }

    #[test]
    fn sharpening_changes_apply_on_the_next_dispatch_without_recreating_the_context() {
        let mut runtime = Fsr4Runtime::new();
        let default = runtime.config();
        assert_eq!(default.sharpening(), SharpeningConfig::default());
        assert!(
            !runtime.set_sharpness(0.0),
            "0/default leaves the provider config untouched"
        );
        assert_eq!(runtime.config(), default);

        let requested = fsr4_sharpening_from_slider(60.0);
        assert_eq!(
            sharpening_apply_decision(default.sharpening(), requested),
            SharpeningApply::NextDispatch,
            "a differing value is a next-dispatch field update, not a context recreate"
        );
        assert_eq!(
            sharpening_apply_decision(requested, requested),
            SharpeningApply::Unchanged
        );
        assert!(runtime.set_sharpness(0.6));
        assert_eq!(runtime.config().sharpening(), requested);
        assert!(!runtime.set_sharpness(0.6), "the same value is a no-op");
        assert!(
            !runtime.is_available(),
            "changing sharpening never creates a provider context"
        );
        assert_eq!(runtime.last_error(), None);
        let status = runtime.status_text();
        assert!(status.contains("sharpen=1 sharpness=0.60"), "{status}");
        assert!(!status.contains("ready"), "{status}");

        assert!(runtime.set_sharpness(2.0));
        assert_eq!(runtime.config().sharpness, 1.0);
        assert!(runtime.config().enable_sharpening);
        assert!(runtime.set_sharpness(0.0));
        assert!(!runtime.config().enable_sharpening);
        assert_eq!(runtime.config().sharpness, 0.0);
        assert!(
            !runtime.set_sharpness(-1.0),
            "negative values clamp to the already-neutral config"
        );
    }

    #[test]
    fn creation_and_change_logs_name_the_resolved_sharpening_fields() {
        let config = Fsr4Config {
            enabled: true,
            quality: UpscaleQuality::Quality,
            enable_sharpening: true,
            sharpness: 0.5,
        };
        let creation = context_creation_line(&config, (857, 482), (1280, 720), 0x1a9);
        assert!(
            creation.starts_with("[dx12-fsr] creating context "),
            "{creation}"
        );
        assert!(creation.contains("sharpen=1 sharpness=0.50"), "{creation}");

        let neutral = context_creation_line(&Fsr4Config::default(), (857, 482), (1280, 720), 0);
        assert!(neutral.contains("sharpen=0 sharpness=0.00"), "{neutral}");

        let change = sharpness_change_line(fsr4_sharpening_from_slider(35.0));
        assert!(
            change.starts_with("[dx12-fsr] sharpness changed: "),
            "{change}"
        );
        assert!(change.contains("sharpen=1 sharpness=0.35"), "{change}");
        assert!(change.contains("context_recreate=0"), "{change}");
        assert!(
            change.contains("legacy CAS fallback predicate unchanged"),
            "{change}"
        );
    }
}
