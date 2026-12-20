//! Optional, opt-in provider tuning for FSR 4.1.2 (upscaler) and FSR Ray Regeneration 1.2.1
//! (denoiser).
//!
//! The live renderer keeps every provider-visible default unchanged unless the operator explicitly
//! sets one of the environment variables listed on [`DenoiserKey`] / [`UpscaleKey`] or pushes a
//! key from the Java settings screen (`dx12FfxSetProviderTuning`). Overrides are stored on the
//! runtime and only handed to `ffxConfigure` for keys that were actually supplied, when the
//! provider context is next created. Ray Regeneration defaults are queried with
//! `ffxQueryDescDenoiserGetDefaultKeyValue` after each context creation and logged once; that query
//! does not alter provider state.
//!
//! This module also holds the pure request builders the runtime uses. Each request owns its value
//! and exposes it through [`DenoiserConfigureRequest::with_desc`] /
//! [`UpscaleConfigureRequest::with_desc`], so the pointer embedded in the FFX descriptor can never
//! outlive the four-byte float (or eight-byte bounds) it names. The tests pin the key IDs, counts,
//! C layouts and data-pointer alignment against `ffx_denoiser.h` (1.2.1) and `ffx_upscale.h`
//! (4.1.2).
//!
//! Debug surface: [`GlobalDebugRequest`] builds `ffxConfigureDescGlobalDebug`, and
//! [`DenoiserDebugViewRequest`] builds `ffxDispatchDescDenoiserDebugView` (overview or fullscreen
//! viewport, viewport index clamped to 0..12). The live host keeps the validation-only mode
//! (`DX12_RT_DENOISE_VALIDATE=1` adds `FFX_DENOISER_ENABLE_DEBUGGING | VALIDATION` and routes
//! provider messages through global debug). This module does not submit a debug-view dispatch
//! into the game's command stream.

use std::ffi::c_void;
use std::ptr;

use crate::FfxError;
use crate::api::{
    self, ConfigureDescDenoiserKeyValue, ConfigureDescGlobalDebug, ConfigureDescUpscaleKeyValue,
    DispatchDescDenoiserDebugView, FfxApiDimensions2D, FfxApiFloatBounds, FfxApiHeader,
    FfxApiMessage, FfxApiResource, QueryDescDenoiserGetDefaultKeyValue,
};

/// `dx12FfxSetProviderTuning` effect selector for FSR 4 upscaling.
pub const FFX_TUNING_EFFECT_FSR4: i32 = 0;
/// `dx12FfxSetProviderTuning` effect selector for Ray Regeneration.
pub const FFX_TUNING_EFFECT_RR: i32 = 1;

// ---------------------------------------------------------------------------------------------
// Denoiser (Ray Regeneration 1.2.1)
// ---------------------------------------------------------------------------------------------

/// The seven `FfxApiConfigureDenoiserKey` entries (`ffx_denoiser.h:562-585`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenoiserKey {
    CrossBilateralNormalStrength,
    StabilityBias,
    MaxRadiance,
    RadianceClipStdK,
    GaussianKernelRelaxation,
    DisocclusionThreshold,
    DebugViewLinearDepthBounds,
}

impl DenoiserKey {
    /// All keys in SDK enum order. Every key is queried for its default and, if overridden,
    /// configured exactly once per live context.
    pub const ALL: [Self; 7] = [
        Self::CrossBilateralNormalStrength,
        Self::StabilityBias,
        Self::MaxRadiance,
        Self::RadianceClipStdK,
        Self::GaussianKernelRelaxation,
        Self::DisocclusionThreshold,
        Self::DebugViewLinearDepthBounds,
    ];

    #[must_use]
    pub const fn id(self) -> u64 {
        match self {
            Self::CrossBilateralNormalStrength => {
                api::FFX_API_CONFIGURE_DENOISER_KEY_CROSS_BILATERAL_NORMAL_STRENGTH
            }
            Self::StabilityBias => api::FFX_API_CONFIGURE_DENOISER_KEY_STABILITY_BIAS,
            Self::MaxRadiance => api::FFX_API_CONFIGURE_DENOISER_KEY_MAX_RADIANCE,
            Self::RadianceClipStdK => api::FFX_API_CONFIGURE_DENOISER_KEY_RADIANCE_CLIP_STD_K,
            Self::GaussianKernelRelaxation => {
                api::FFX_API_CONFIGURE_DENOISER_KEY_GAUSSIAN_KERNEL_RELAXATION
            }
            Self::DisocclusionThreshold => {
                api::FFX_API_CONFIGURE_DENOISER_KEY_DISOCCLUSION_THRESHOLD
            }
            Self::DebugViewLinearDepthBounds => {
                api::FFX_API_CONFIGURE_DENOISER_KEY_DEBUG_VIEW_LINEAR_DEPTH_BOUNDS
            }
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        (self.id() - 1) as usize
    }

    /// Map the Java/native tuning key ordinal (SDK enum order, 0..=6) back to a key.
    #[must_use]
    pub const fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::CrossBilateralNormalStrength),
            1 => Some(Self::StabilityBias),
            2 => Some(Self::MaxRadiance),
            3 => Some(Self::RadianceClipStdK),
            4 => Some(Self::GaussianKernelRelaxation),
            5 => Some(Self::DisocclusionThreshold),
            6 => Some(Self::DebugViewLinearDepthBounds),
            _ => None,
        }
    }

    /// Log spelling (matches the SDK key suffix in lower kebab case).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CrossBilateralNormalStrength => "cross-bilateral-normal-strength",
            Self::StabilityBias => "stability-bias",
            Self::MaxRadiance => "max-radiance",
            Self::RadianceClipStdK => "radiance-clip-std-k",
            Self::GaussianKernelRelaxation => "gaussian-kernel-relaxation",
            Self::DisocclusionThreshold => "disocclusion-threshold",
            Self::DebugViewLinearDepthBounds => "debug-view-linear-depth-bounds",
        }
    }

    /// Environment variable for the six float keys. The bounds key uses the explicit min/max pair
    /// in [`RR_DEPTH_BOUNDS_MIN_ENV`] / [`RR_DEPTH_BOUNDS_MAX_ENV`].
    #[must_use]
    pub const fn env_name(self) -> &'static str {
        match self {
            Self::CrossBilateralNormalStrength => "DX12_RR_CROSS_BILATERAL_NORMAL_STRENGTH",
            Self::StabilityBias => "DX12_RR_STABILITY_BIAS",
            Self::MaxRadiance => "DX12_RR_MAX_RADIANCE",
            Self::RadianceClipStdK => "DX12_RR_RADIANCE_CLIP_STD_K",
            Self::GaussianKernelRelaxation => "DX12_RR_GAUSSIAN_KERNEL_RELAXATION",
            Self::DisocclusionThreshold => "DX12_RR_DISOCCLUSION_THRESHOLD",
            Self::DebugViewLinearDepthBounds => RR_DEPTH_BOUNDS_MIN_ENV,
        }
    }

    #[must_use]
    pub const fn is_bounds(self) -> bool {
        matches!(self, Self::DebugViewLinearDepthBounds)
    }

    /// Size in bytes of the single element `data` points at for this key.
    #[must_use]
    pub const fn element_size(self) -> usize {
        if self.is_bounds() {
            std::mem::size_of::<FfxApiFloatBounds>()
        } else {
            std::mem::size_of::<f32>()
        }
    }
}

pub const RR_DEPTH_BOUNDS_MIN_ENV: &str = "DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MIN";
pub const RR_DEPTH_BOUNDS_MAX_ENV: &str = "DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MAX";

// Application-side sanity clamps. The SDK header does not publish per-key ranges for the denoiser
// beyond the element type, so these are deliberately broad finite bounds that reject NaN/infinity
// and values outside the documented meaning of each control. They are wrapper policy, not claims
// about provider-internal limits.
pub const RR_NORMAL_STRENGTH_RANGE: (f32, f32) = (0.0, 1.0);
pub const RR_STABILITY_BIAS_RANGE: (f32, f32) = (0.0, 1.0);
pub const RR_MAX_RADIANCE_RANGE: (f32, f32) = (0.0, 1_000_000.0);
pub const RR_RADIANCE_CLIP_STD_K_RANGE: (f32, f32) = (0.0, 100.0);
pub const RR_GAUSSIAN_KERNEL_RELAXATION_RANGE: (f32, f32) = (0.0, 1.0);
pub const RR_DISOCCLUSION_THRESHOLD_RANGE: (f32, f32) = (0.0, 1.0);
pub const RR_DEBUG_DEPTH_BOUNDS_RANGE: (f32, f32) = (0.0, 1_000_000.0);

/// One denoiser tuning value in the format the SDK expects for its key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DenoiserValue {
    Float(f32),
    Bounds(FfxApiFloatBounds),
}

impl DenoiserValue {
    /// Human text for the provider-default log line.
    #[must_use]
    pub fn display(self) -> String {
        match self {
            Self::Float(value) => format!("{value:.6}"),
            Self::Bounds(bounds) => format!("[{:.3},{:.3}]", bounds.min, bounds.max),
        }
    }
}

/// A validated, clamped denoiser key/value pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DenoiserConfigureRequest {
    key: DenoiserKey,
    value: DenoiserValue,
}

impl DenoiserConfigureRequest {
    /// Clamp `value` to the wrapper's safe range for `key`, rejecting a value with the wrong type
    /// (bounds for a float key, a float for the bounds key) or a non-finite number.
    pub fn new(key: DenoiserKey, value: DenoiserValue) -> Result<Self, FfxError> {
        let clamped = match (key.is_bounds(), value) {
            (false, DenoiserValue::Float(raw)) => {
                if !raw.is_finite() {
                    return Err(FfxError::Argument {
                        message: format!("RayRegen tuning '{}' must be finite", key.name()),
                    });
                }
                let (low, high) = denoiser_float_range(key);
                DenoiserValue::Float(raw.clamp(low, high))
            }
            (true, DenoiserValue::Bounds(raw)) => {
                if !raw.min.is_finite() || !raw.max.is_finite() {
                    return Err(FfxError::Argument {
                        message: format!("RayRegen tuning '{}' must be finite", key.name()),
                    });
                }
                let (low, high) = RR_DEBUG_DEPTH_BOUNDS_RANGE;
                let min = raw.min.clamp(low, high - 0.001);
                let max = raw.max.clamp(min + 0.001, high);
                DenoiserValue::Bounds(FfxApiFloatBounds { min, max })
            }
            _ => {
                return Err(FfxError::Argument {
                    message: format!("RayRegen tuning '{}' has the wrong value type", key.name()),
                });
            }
        };
        Ok(Self {
            key,
            value: clamped,
        })
    }

    /// Convenience constructor for the six float keys.
    pub fn float(key: DenoiserKey, raw: f32) -> Result<Self, FfxError> {
        Self::new(key, DenoiserValue::Float(raw))
    }

    /// Convenience constructor for the debug-view depth bounds key.
    pub fn depth_bounds(raw: FfxApiFloatBounds) -> Result<Self, FfxError> {
        Self::new(
            DenoiserKey::DebugViewLinearDepthBounds,
            DenoiserValue::Bounds(raw),
        )
    }

    #[must_use]
    pub const fn key(&self) -> DenoiserKey {
        self.key
    }

    #[must_use]
    pub const fn value(&self) -> DenoiserValue {
        self.value
    }

    /// Build the SDK descriptor with `count = 1` and a correctly aligned pointer to this request's
    /// owned value, and run `f` while that pointer is valid. The descriptor is stack-local and is
    /// never stored; `ffxConfigure` copies the single element synchronously.
    pub fn with_desc<R>(&self, f: impl FnOnce(&ConfigureDescDenoiserKeyValue) -> R) -> R {
        let header = FfxApiHeader {
            r#type: api::FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE,
            next: ptr::null_mut(),
        };
        match self.value {
            DenoiserValue::Float(value) => {
                // `value` is a local f32: four-byte aligned and alive for the whole call.
                let data = (&value as *const f32).cast::<c_void>();
                let desc = ConfigureDescDenoiserKeyValue {
                    header,
                    key: self.key.id(),
                    count: 1,
                    data,
                };
                f(&desc)
            }
            DenoiserValue::Bounds(value) => {
                // `FfxApiFloatBounds` is two f32s: four-byte aligned, eight bytes long.
                let data = (&value as *const FfxApiFloatBounds).cast::<c_void>();
                let desc = ConfigureDescDenoiserKeyValue {
                    header,
                    key: self.key.id(),
                    count: 1,
                    data,
                };
                f(&desc)
            }
        }
    }
}

fn denoiser_float_range(key: DenoiserKey) -> (f32, f32) {
    match key {
        DenoiserKey::CrossBilateralNormalStrength => RR_NORMAL_STRENGTH_RANGE,
        DenoiserKey::StabilityBias => RR_STABILITY_BIAS_RANGE,
        DenoiserKey::MaxRadiance => RR_MAX_RADIANCE_RANGE,
        DenoiserKey::RadianceClipStdK => RR_RADIANCE_CLIP_STD_K_RANGE,
        DenoiserKey::GaussianKernelRelaxation => RR_GAUSSIAN_KERNEL_RELAXATION_RANGE,
        DenoiserKey::DisocclusionThreshold => RR_DISOCCLUSION_THRESHOLD_RANGE,
        DenoiserKey::DebugViewLinearDepthBounds => RR_DEBUG_DEPTH_BOUNDS_RANGE,
    }
}

/// Provider defaults returned by `ffxQueryDescDenoiserGetDefaultKeyValue`, one slot per key.
#[derive(Debug, Clone, PartialEq)]
pub struct RrDefaults {
    values: [Option<DenoiserValue>; 7],
    errors: [Option<String>; 7],
}

impl Default for RrDefaults {
    fn default() -> Self {
        Self {
            values: [None; 7],
            errors: std::array::from_fn(|_| None),
        }
    }
}

impl RrDefaults {
    /// The queried default, or `None` if that key's query failed.
    #[must_use]
    pub fn get(&self, key: DenoiserKey) -> Option<DenoiserValue> {
        self.values[key.index()]
    }

    /// The failure text for a key whose default query did not succeed.
    #[must_use]
    pub fn error(&self, key: DenoiserKey) -> Option<&str> {
        self.errors[key.index()].as_deref()
    }

    #[must_use]
    pub fn queried_count(&self) -> usize {
        self.values.iter().filter(|value| value.is_some()).count()
    }

    #[must_use]
    pub fn failed_count(&self) -> usize {
        self.errors.iter().filter(|error| error.is_some()).count()
    }

    /// One-line evidence: every key either carries its queried provider default or its failure.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = Vec::with_capacity(DenoiserKey::ALL.len());
        for key in DenoiserKey::ALL {
            let part = match (
                self.values[key.index()],
                self.errors[key.index()].as_deref(),
            ) {
                (Some(value), _) => format!("{}={}", key.name(), value.display()),
                (None, Some(error)) => format!("{}=ERROR({error})", key.name()),
                (None, None) => format!("{}=(not queried)", key.name()),
            };
            parts.push(part);
        }
        format!(
            "queried={}/7 failed={} | {}",
            self.queried_count(),
            self.failed_count(),
            parts.join("; ")
        )
    }
}

enum DefaultSlot {
    Float(f32),
    Bounds(FfxApiFloatBounds),
}

impl DefaultSlot {
    fn for_key(key: DenoiserKey) -> Self {
        if key.is_bounds() {
            Self::Bounds(FfxApiFloatBounds::default())
        } else {
            Self::Float(0.0)
        }
    }

    fn ptr_mut(&mut self) -> *mut c_void {
        match self {
            Self::Float(value) => (value as *mut f32).cast::<c_void>(),
            Self::Bounds(value) => (value as *mut FfxApiFloatBounds).cast::<c_void>(),
        }
    }

    fn read(&self) -> DenoiserValue {
        match self {
            Self::Float(value) => DenoiserValue::Float(*value),
            Self::Bounds(value) => DenoiserValue::Bounds(*value),
        }
    }
}

/// Query all seven provider defaults through `call`. Each call receives the key and a live
/// [`QueryDescDenoiserGetDefaultKeyValue`] with `count = 1` and an aligned data pointer; the
/// closure is responsible for invoking `ffxQuery` with that descriptor. A failed query is recorded
/// per key and never stops the remaining six.
pub fn query_rr_defaults_with<F>(mut call: F) -> RrDefaults
where
    F: FnMut(DenoiserKey, &mut QueryDescDenoiserGetDefaultKeyValue) -> Result<(), FfxError>,
{
    let mut defaults = RrDefaults::default();
    for key in DenoiserKey::ALL {
        let mut slot = DefaultSlot::for_key(key);
        let mut desc = QueryDescDenoiserGetDefaultKeyValue {
            header: FfxApiHeader {
                r#type: api::FFX_API_QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE,
                next: ptr::null_mut(),
            },
            key: key.id(),
            count: 1,
            data: slot.ptr_mut(),
        };
        match call(key, &mut desc) {
            Ok(()) => {
                defaults.values[key.index()] = Some(slot.read());
            }
            Err(error) => {
                defaults.errors[key.index()] = Some(error.to_string());
            }
        }
    }
    defaults
}

/// Environment-selected denoiser overrides. Empty by default: no key is configured and the
/// provider's own defaults remain in force.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RrTuning {
    overrides: [Option<DenoiserValue>; 7],
}

impl RrTuning {
    /// Parse a lookup function (the environment in production, a map in tests). Invalid values are
    /// ignored and reported once in the returned warning list; out-of-range finite values are
    /// clamped and the clamp is reported.
    pub fn from_lookup<F>(mut lookup: F) -> (Self, Vec<String>)
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut tuning = Self::default();
        let mut warnings = Vec::new();
        for key in DenoiserKey::ALL {
            if key.is_bounds() {
                let raw_min = read_env(&mut lookup, RR_DEPTH_BOUNDS_MIN_ENV);
                let raw_max = read_env(&mut lookup, RR_DEPTH_BOUNDS_MAX_ENV);
                match (raw_min, raw_max) {
                    (None, None) => {}
                    (Some(min_text), Some(max_text)) => {
                        let min = match min_text.parse::<f32>() {
                            Ok(value) => value,
                            Err(_) => {
                                warnings.push(format!(
                                    "RayRegen tuning {RR_DEPTH_BOUNDS_MIN_ENV}='{min_text}' is \
                                     not a number; ignored"
                                ));
                                continue;
                            }
                        };
                        let max = match max_text.parse::<f32>() {
                            Ok(value) => value,
                            Err(_) => {
                                warnings.push(format!(
                                    "RayRegen tuning {RR_DEPTH_BOUNDS_MAX_ENV}='{max_text}' is \
                                     not a number; ignored"
                                ));
                                continue;
                            }
                        };
                        let raw = FfxApiFloatBounds { min, max };
                        match DenoiserConfigureRequest::depth_bounds(raw) {
                            Ok(request) => {
                                if request.value() != DenoiserValue::Bounds(raw) {
                                    warnings.push(format!(
                                        "RayRegen tuning {} clamped {} -> {}",
                                        key.name(),
                                        DenoiserValue::Bounds(raw).display(),
                                        request.value().display()
                                    ));
                                }
                                tuning.overrides[key.index()] = Some(request.value());
                            }
                            Err(error) => warnings.push(error.to_string()),
                        }
                    }
                    _ => warnings.push(format!(
                        "RayRegen tuning {} requires both {RR_DEPTH_BOUNDS_MIN_ENV} and \
                         {RR_DEPTH_BOUNDS_MAX_ENV}; ignored",
                        key.name()
                    )),
                }
                continue;
            }
            let Some(text) = read_env(&mut lookup, key.env_name()) else {
                continue;
            };
            let raw = match text.parse::<f32>() {
                Ok(value) => value,
                Err(_) => {
                    warnings.push(format!(
                        "RayRegen tuning {}='{text}' is not a number; ignored",
                        key.env_name()
                    ));
                    continue;
                }
            };
            match DenoiserConfigureRequest::float(key, raw) {
                Ok(request) => {
                    let DenoiserValue::Float(clamped) = request.value() else {
                        continue;
                    };
                    if clamped != raw {
                        warnings.push(format!(
                            "RayRegen tuning {}={raw} clamped to {clamped}",
                            key.env_name()
                        ));
                    }
                    tuning.overrides[key.index()] = Some(request.value());
                }
                Err(error) => warnings.push(error.to_string()),
            }
        }
        (tuning, warnings)
    }

    /// Read the process environment once. The caller stores the result; the runtime never re-reads
    /// these variables per frame.
    #[must_use]
    pub fn from_env() -> (Self, Vec<String>) {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    #[must_use]
    pub fn get(&self, key: DenoiserKey) -> Option<DenoiserValue> {
        self.overrides[key.index()]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overrides.iter().all(Option::is_none)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.overrides
            .iter()
            .filter(|value| value.is_some())
            .count()
    }

    /// Store or clear one float-key override. `None` removes the override, so the next provider
    /// context keeps its own default for that key. A supplied value is validated and clamped
    /// exactly like an environment override. Returns whether the stored override changed; an
    /// unchanged repeat must not call `ffxConfigure` again.
    ///
    /// The debug-view depth-bounds key needs a two-float value and is therefore not reachable
    /// through this single-float setter.
    pub fn set_float(&mut self, key: DenoiserKey, raw: Option<f32>) -> Result<bool, FfxError> {
        if key.is_bounds() {
            return Err(FfxError::Argument {
                message: format!(
                    "RayRegen tuning '{}' is a bounds key and is not exposed through the \
                     single-float setter",
                    key.name()
                ),
            });
        }
        let next = match raw {
            Some(raw) => {
                let request = DenoiserConfigureRequest::float(key, raw)?;
                Some(request.value())
            }
            None => None,
        };
        if self.overrides[key.index()] == next {
            return Ok(false);
        }
        self.overrides[key.index()] = next;
        Ok(true)
    }

    /// Set overrides in SDK enum order, ready for `ffxConfigure`.
    pub fn entries(&self) -> impl Iterator<Item = (DenoiserKey, DenoiserValue)> + '_ {
        DenoiserKey::ALL
            .into_iter()
            .filter_map(|key| self.overrides[key.index()].map(|value| (key, value)))
    }

    /// One-line description of the requested overrides (never includes provider defaults).
    #[must_use]
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .entries()
            .map(|(key, value)| format!("{}={}", key.name(), value.display()))
            .collect();
        if parts.is_empty() {
            "off (no RayRegen tuning overrides; provider defaults kept)".to_owned()
        } else {
            parts.join("; ")
        }
    }
}

/// Outcome of one tuning application pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TuningApplyReport {
    pub attempted: usize,
    pub applied: Vec<&'static str>,
    pub failures: Vec<(&'static str, String)>,
}

impl TuningApplyReport {
    #[must_use]
    pub fn all_ok(&self) -> bool {
        self.failures.is_empty()
    }

    /// One-line evidence with each attempted key and its provider result.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut parts = Vec::with_capacity(self.attempted);
        for name in &self.applied {
            parts.push(format!("{name}=OK"));
        }
        for (name, error) in &self.failures {
            parts.push(format!("{name}=FAILED({error})"));
        }
        format!(
            "attempted={} applied={} failed={} | {}",
            self.attempted,
            self.applied.len(),
            self.failures.len(),
            if parts.is_empty() {
                "(none)".to_owned()
            } else {
                parts.join(", ")
            }
        )
    }
}

/// Configure each override exactly once through `call`. `call` invokes `ffxConfigure` on the live
/// denoiser context with the supplied descriptor; failures are collected per key and logged by the
/// runtime without disabling the denoiser.
pub fn apply_rr_tuning_with<F>(tuning: &RrTuning, mut call: F) -> TuningApplyReport
where
    F: FnMut(DenoiserKey, &ConfigureDescDenoiserKeyValue) -> Result<(), FfxError>,
{
    let mut report = TuningApplyReport::default();
    for (key, value) in tuning.entries() {
        let request = match DenoiserConfigureRequest::new(key, value) {
            Ok(request) => request,
            Err(error) => {
                report.failures.push((key.name(), error.to_string()));
                continue;
            }
        };
        report.attempted += 1;
        let result = request.with_desc(|desc| call(key, desc));
        match result {
            Ok(()) => report.applied.push(key.name()),
            Err(error) => report.failures.push((key.name(), error.to_string())),
        }
    }
    report
}

// ---------------------------------------------------------------------------------------------
// Upscaler (FSR 4.1.2)
// ---------------------------------------------------------------------------------------------

/// The five `FfxApiConfigureUpscaleKey` float entries (`ffx_upscale.h:176-183`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpscaleKey {
    VelocityFactor,
    ReactivenessScale,
    ShadingChangeScale,
    AccumulationAddedPerFrame,
    MinDisocclusionAccumulation,
}

impl UpscaleKey {
    pub const ALL: [Self; 5] = [
        Self::VelocityFactor,
        Self::ReactivenessScale,
        Self::ShadingChangeScale,
        Self::AccumulationAddedPerFrame,
        Self::MinDisocclusionAccumulation,
    ];

    #[must_use]
    pub const fn id(self) -> u64 {
        match self {
            Self::VelocityFactor => api::FFX_API_CONFIGURE_UPSCALE_KEY_FVELOCITYFACTOR,
            Self::ReactivenessScale => api::FFX_API_CONFIGURE_UPSCALE_KEY_FREACTIVENESSSCALE,
            Self::ShadingChangeScale => api::FFX_API_CONFIGURE_UPSCALE_KEY_FSHADINGCHANGESCALE,
            Self::AccumulationAddedPerFrame => {
                api::FFX_API_CONFIGURE_UPSCALE_KEY_FACCUMULATIONADDEDPERFRAME
            }
            Self::MinDisocclusionAccumulation => {
                api::FFX_API_CONFIGURE_UPSCALE_KEY_FMINDISOCCLUSIONACCUMULATION
            }
        }
    }

    #[must_use]
    pub const fn index(self) -> usize {
        self.id() as usize
    }

    /// Map the Java/native tuning key ordinal (SDK enum order, 0..=4) back to a key.
    #[must_use]
    pub const fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::VelocityFactor),
            1 => Some(Self::ReactivenessScale),
            2 => Some(Self::ShadingChangeScale),
            3 => Some(Self::AccumulationAddedPerFrame),
            4 => Some(Self::MinDisocclusionAccumulation),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VelocityFactor => "velocity-factor",
            Self::ReactivenessScale => "reactiveness-scale",
            Self::ShadingChangeScale => "shading-change-scale",
            Self::AccumulationAddedPerFrame => "accumulation-added-per-frame",
            Self::MinDisocclusionAccumulation => "min-disocclusion-accumulation",
        }
    }

    #[must_use]
    pub const fn env_name(self) -> &'static str {
        match self {
            Self::VelocityFactor => "DX12_FSR4_VELOCITY_FACTOR",
            Self::ReactivenessScale => "DX12_FSR4_REACTIVENESS_SCALE",
            Self::ShadingChangeScale => "DX12_FSR4_SHADING_CHANGE_SCALE",
            Self::AccumulationAddedPerFrame => "DX12_FSR4_ACCUMULATION_ADDED_PER_FRAME",
            Self::MinDisocclusionAccumulation => "DX12_FSR4_MIN_DISOCCLUSION_ACCUMULATION",
        }
    }

    /// Range documented by `ffx_upscale.h` (with a finite wrapper cap for the two `+infinity`
    /// keys).
    #[must_use]
    pub const fn range(self) -> (f32, f32) {
        match self {
            Self::VelocityFactor => (0.0, 1.0),
            Self::ReactivenessScale => (0.0, 1_000_000.0),
            Self::ShadingChangeScale => (0.0, 1_000_000.0),
            Self::AccumulationAddedPerFrame => (0.0, 1.0),
            Self::MinDisocclusionAccumulation => (-1.0, 1.0),
        }
    }
}

/// A validated, clamped upscaler key/value pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpscaleConfigureRequest {
    key: UpscaleKey,
    value: f32,
}

impl UpscaleConfigureRequest {
    pub fn new(key: UpscaleKey, raw: f32) -> Result<Self, FfxError> {
        if !raw.is_finite() {
            return Err(FfxError::Argument {
                message: format!("FSR4 tuning '{}' must be finite", key.name()),
            });
        }
        let (low, high) = key.range();
        Ok(Self {
            key,
            value: raw.clamp(low, high),
        })
    }

    #[must_use]
    pub const fn key(&self) -> UpscaleKey {
        self.key
    }

    #[must_use]
    pub const fn value(&self) -> f32 {
        self.value
    }

    /// Build `ffxConfigureDescUpscaleKeyValue` with `ptr` naming this request's owned `f32` and
    /// `value = 0` (the SDK's integer slot is unused by these five float keys). `f` runs while the
    /// pointer is valid.
    pub fn with_desc<R>(&self, f: impl FnOnce(&ConfigureDescUpscaleKeyValue) -> R) -> R {
        let value = self.value;
        let desc = ConfigureDescUpscaleKeyValue {
            header: FfxApiHeader {
                r#type: api::FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE,
                next: ptr::null_mut(),
            },
            key: self.key.id(),
            value: 0,
            ptr: (&value as *const f32).cast_mut().cast::<c_void>(),
        };
        f(&desc)
    }
}

/// Environment-selected FSR4 overrides. Empty by default: no `ffxConfigure` call is made and the
/// provider's own defaults remain in force.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Fsr4Tuning {
    overrides: [Option<f32>; 5],
}

impl Fsr4Tuning {
    /// Parse a lookup function (environment in production, a map in tests). Invalid values are
    /// ignored with a warning; finite out-of-range values are clamped per `ffx_upscale.h` and the
    /// clamp is reported.
    pub fn from_lookup<F>(mut lookup: F) -> (Self, Vec<String>)
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut tuning = Self::default();
        let mut warnings = Vec::new();
        for key in UpscaleKey::ALL {
            let Some(text) = read_env(&mut lookup, key.env_name()) else {
                continue;
            };
            let raw = match text.parse::<f32>() {
                Ok(value) => value,
                Err(_) => {
                    warnings.push(format!(
                        "FSR4 tuning {}='{text}' is not a number; ignored",
                        key.env_name()
                    ));
                    continue;
                }
            };
            match UpscaleConfigureRequest::new(key, raw) {
                Ok(request) => {
                    let clamped = request.value();
                    if clamped != raw {
                        warnings.push(format!(
                            "FSR4 tuning {}={raw} clamped to {clamped}",
                            key.env_name()
                        ));
                    }
                    tuning.overrides[key.index()] = Some(clamped);
                }
                Err(error) => warnings.push(error.to_string()),
            }
        }
        (tuning, warnings)
    }

    /// Read the process environment once. The caller stores the result; the runtime never re-reads
    /// these variables per frame.
    #[must_use]
    pub fn from_env() -> (Self, Vec<String>) {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    #[must_use]
    pub fn get(&self, key: UpscaleKey) -> Option<f32> {
        self.overrides[key.index()]
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overrides.iter().all(Option::is_none)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.overrides
            .iter()
            .filter(|value| value.is_some())
            .count()
    }

    /// Store or clear one FSR4 override. `None` removes the override, so the next provider context
    /// keeps its own default for that key. A supplied value is validated and clamped exactly like
    /// an environment override. Returns whether the stored override changed; an unchanged repeat
    /// must not call `ffxConfigure` again.
    pub fn set(&mut self, key: UpscaleKey, raw: Option<f32>) -> Result<bool, FfxError> {
        let next = match raw {
            Some(raw) => Some(UpscaleConfigureRequest::new(key, raw)?.value()),
            None => None,
        };
        if self.overrides[key.index()] == next {
            return Ok(false);
        }
        self.overrides[key.index()] = next;
        Ok(true)
    }

    /// Set overrides in SDK enum order, ready for `ffxConfigure`.
    pub fn entries(&self) -> impl Iterator<Item = (UpscaleKey, f32)> + '_ {
        UpscaleKey::ALL
            .into_iter()
            .filter_map(|key| self.overrides[key.index()].map(|value| (key, value)))
    }

    /// One-line description of the requested overrides (never includes provider defaults).
    #[must_use]
    pub fn summary(&self) -> String {
        let parts: Vec<String> = self
            .entries()
            .map(|(key, value)| format!("{}={value:.6}", key.name()))
            .collect();
        if parts.is_empty() {
            "off (no FSR4 tuning overrides; provider defaults kept)".to_owned()
        } else {
            parts.join("; ")
        }
    }
}

/// Configure each FSR4 override exactly once through `call`. `call` invokes `ffxConfigure` on the
/// live upscaler context with the supplied descriptor; failures are collected per key and logged
/// by the runtime without disabling upscaling.
pub fn apply_fsr4_tuning_with<F>(tuning: &Fsr4Tuning, mut call: F) -> TuningApplyReport
where
    F: FnMut(UpscaleKey, &ConfigureDescUpscaleKeyValue) -> Result<(), FfxError>,
{
    let mut report = TuningApplyReport::default();
    for (key, value) in tuning.entries() {
        let request = match UpscaleConfigureRequest::new(key, value) {
            Ok(request) => request,
            Err(error) => {
                report.failures.push((key.name(), error.to_string()));
                continue;
            }
        };
        report.attempted += 1;
        let result = request.with_desc(|desc| call(key, desc));
        match result {
            Ok(()) => report.applied.push(key.name()),
            Err(error) => report.failures.push((key.name(), error.to_string())),
        }
    }
    report
}

// ---------------------------------------------------------------------------------------------
// Debug tuning descriptors
// ---------------------------------------------------------------------------------------------

/// Safe builder for `ffxConfigureDescGlobalDebug`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlobalDebugRequest {
    effect_id: u64,
    debug_level: u32,
}

impl GlobalDebugRequest {
    /// `debug_level` is clamped to the SDK's verbose maximum (`0x00ff_ffff`).
    #[must_use]
    pub const fn new(effect_id: u64, debug_level: u32) -> Self {
        Self {
            effect_id,
            debug_level: if debug_level > api::FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE {
                api::FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE
            } else {
                debug_level
            },
        }
    }

    #[must_use]
    pub const fn verbose(effect_id: u64) -> Self {
        Self::new(effect_id, api::FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE)
    }

    #[must_use]
    pub const fn effect_id(&self) -> u64 {
        self.effect_id
    }

    #[must_use]
    pub const fn debug_level(&self) -> u32 {
        self.debug_level
    }

    /// Build the global-debug descriptor and run `f` while it is valid. The global configure call
    /// takes a null context (not a pointer to a null handle).
    pub fn with_desc<R>(
        &self,
        fp_message: Option<FfxApiMessage>,
        f: impl FnOnce(&ConfigureDescGlobalDebug) -> R,
    ) -> R {
        let desc = ConfigureDescGlobalDebug {
            header: FfxApiHeader {
                r#type: api::FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG,
                next: ptr::null_mut(),
            },
            effect_id: self.effect_id,
            fp_message,
            debug_level: self.debug_level,
        };
        f(&desc)
    }
}

/// Safe builder for `ffxDispatchDescDenoiserDebugView`.
#[derive(Debug, Clone, Copy)]
pub struct DenoiserDebugViewRequest {
    output: FfxApiResource,
    output_size: FfxApiDimensions2D,
    mode: u32,
    viewport_index: u32,
}

impl DenoiserDebugViewRequest {
    /// A zero-sized output is rejected; a mode other than `1` selects overview (`0`); the viewport
    /// index is clamped to `0..=11` as the SDK requires. Remember that the context must have been
    /// created with [`api::FFX_DENOISER_ENABLE_DEBUGGING`] for this dispatch to be legal.
    pub fn new(
        output: FfxApiResource,
        width: u32,
        height: u32,
        mode: u32,
        viewport_index: u32,
    ) -> Result<Self, FfxError> {
        if width == 0 || height == 0 {
            return Err(FfxError::Argument {
                message: "denoiser debug view output size must be non-zero".to_owned(),
            });
        }
        Ok(Self {
            output,
            output_size: FfxApiDimensions2D { width, height },
            mode: if mode == api::FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT {
                api::FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT
            } else {
                api::FFX_API_DENOISER_DEBUG_VIEW_MODE_OVERVIEW
            },
            viewport_index: viewport_index.min(api::FFX_API_DENOISER_DEBUG_VIEW_MAX_VIEWPORTS - 1),
        })
    }

    #[must_use]
    pub const fn mode(&self) -> u32 {
        self.mode
    }

    #[must_use]
    pub const fn viewport_index(&self) -> u32 {
        self.viewport_index
    }

    /// Build the debug-view dispatch descriptor and run `f` while it is valid.
    pub fn with_desc<R>(&self, f: impl FnOnce(&DispatchDescDenoiserDebugView) -> R) -> R {
        let desc = DispatchDescDenoiserDebugView {
            header: FfxApiHeader {
                r#type: api::FFX_API_DISPATCH_DESC_TYPE_DENOISER_DEBUG_VIEW,
                next: ptr::null_mut(),
            },
            output: self.output,
            output_size: self.output_size,
            mode: self.mode,
            viewport_index: self.viewport_index,
        };
        f(&desc)
    }
}

fn read_env<F>(lookup: &mut F, name: &str) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    lookup(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    #![allow(unsafe_code)] // Tests read the request-owned pointee through the SDK data pointer.

    use super::*;
    use std::collections::HashMap;
    use std::mem::{align_of, offset_of, size_of};

    fn map_lookup(pairs: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    fn rr_keys_cover_the_seven_sdk_ids_with_the_right_element_sizes() {
        let ids: Vec<u64> = DenoiserKey::ALL.iter().map(|key| key.id()).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7]);
        for (index, key) in DenoiserKey::ALL.into_iter().enumerate() {
            assert_eq!(key.index(), index);
            assert_eq!(key.element_size(), if key.is_bounds() { 8 } else { 4 });
            assert!(!key.name().is_empty());
            assert!(!key.env_name().is_empty());
        }
        assert!(DenoiserKey::DebugViewLinearDepthBounds.is_bounds());
        assert_eq!(
            size_of::<ConfigureDescDenoiserKeyValue>(),
            40,
            "denoiser key-value descriptor layout is pinned by the SDK header"
        );
    }

    #[test]
    fn rr_configure_request_pins_count_key_type_and_data_alignment() {
        let float = DenoiserConfigureRequest::float(DenoiserKey::StabilityBias, 0.75).unwrap();
        assert_eq!(float.key().id(), 2);
        float.with_desc(|desc| {
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE
            );
            assert!(desc.header.next.is_null());
            assert_eq!(desc.key, 2);
            assert_eq!(desc.count, 1, "one float element");
            assert!(!desc.data.is_null());
            assert_eq!(
                desc.data as usize % align_of::<f32>(),
                0,
                "data must be 4-byte aligned for f32"
            );
            // SAFETY: `with_desc` owns the aligned f32 for the duration of this callback.
            assert_eq!(unsafe { *(desc.data as *const f32) }, 0.75);
        });

        let bounds = DenoiserConfigureRequest::depth_bounds(FfxApiFloatBounds {
            min: 0.1,
            max: 512.0,
        })
        .unwrap();
        assert_eq!(bounds.key().id(), 7);
        bounds.with_desc(|desc| {
            assert_eq!(desc.key, 7);
            assert_eq!(desc.count, 1, "one FfxApiFloatBounds element");
            assert_eq!(desc.data as usize % align_of::<FfxApiFloatBounds>(), 0);
            // SAFETY: the builder keeps the aligned bounds alive for this callback.
            let value = unsafe { *(desc.data as *const FfxApiFloatBounds) };
            assert_eq!(value.min, 0.1);
            assert_eq!(value.max, 512.0);
        });
    }

    #[test]
    fn rr_configure_request_clamps_and_rejects_wrong_types_or_non_finite_values() {
        let request = DenoiserConfigureRequest::float(DenoiserKey::StabilityBias, 4.0).unwrap();
        assert_eq!(request.value(), DenoiserValue::Float(1.0));
        let request = DenoiserConfigureRequest::float(DenoiserKey::MaxRadiance, -3.0).unwrap();
        assert_eq!(request.value(), DenoiserValue::Float(0.0));
        let request =
            DenoiserConfigureRequest::float(DenoiserKey::RadianceClipStdK, 500.0).unwrap();
        assert_eq!(request.value(), DenoiserValue::Float(100.0));
        let bounds = DenoiserConfigureRequest::depth_bounds(FfxApiFloatBounds {
            min: -5.0,
            max: 2_000_000.0,
        })
        .unwrap();
        assert_eq!(
            bounds.value(),
            DenoiserValue::Bounds(FfxApiFloatBounds {
                min: 0.0,
                max: 1_000_000.0
            })
        );
        // Inverted bounds are repaired into a non-empty interval.
        let inverted = DenoiserConfigureRequest::depth_bounds(FfxApiFloatBounds {
            min: 50.0,
            max: 20.0,
        })
        .unwrap();
        let DenoiserValue::Bounds(fixed) = inverted.value() else {
            panic!("bounds key must carry bounds");
        };
        assert!(fixed.min < fixed.max, "{fixed:?}");
        assert!(
            DenoiserConfigureRequest::float(DenoiserKey::StabilityBias, f32::NAN).is_err(),
            "NaN must never reach ffxConfigure"
        );
        assert!(
            DenoiserConfigureRequest::float(DenoiserKey::StabilityBias, f32::INFINITY).is_err()
        );
        assert!(
            DenoiserConfigureRequest::new(
                DenoiserKey::StabilityBias,
                DenoiserValue::Bounds(FfxApiFloatBounds::default())
            )
            .is_err(),
            "a bounds value on a float key is rejected"
        );
        assert!(
            DenoiserConfigureRequest::new(
                DenoiserKey::DebugViewLinearDepthBounds,
                DenoiserValue::Float(1.0)
            )
            .is_err(),
            "a float on the bounds key is rejected"
        );
    }

    #[test]
    fn rr_default_query_visits_all_seven_keys_and_records_per_key_failures() {
        let mut seen = Vec::new();
        let defaults = query_rr_defaults_with(|key, desc| {
            seen.push(key);
            assert_eq!(desc.key, key.id());
            assert_eq!(desc.count, 1);
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE
            );
            assert!(!desc.data.is_null());
            if key == DenoiserKey::DisocclusionThreshold {
                return Err(FfxError::Api {
                    call: "ffxQuery(GetDefaultKeyValue)",
                    code: api::FFX_API_RETURN_ERROR_PARAMETER,
                    text: api::return_code_text(api::FFX_API_RETURN_ERROR_PARAMETER),
                });
            }
            match key {
                DenoiserKey::DebugViewLinearDepthBounds => {
                    assert_eq!(desc.data as usize % align_of::<FfxApiFloatBounds>(), 0);
                    // SAFETY: the query helper passes an aligned, live bounds slot.
                    unsafe {
                        *(desc.data as *mut FfxApiFloatBounds) = FfxApiFloatBounds {
                            min: 0.1,
                            max: 100.0,
                        };
                    }
                }
                _ => {
                    assert_eq!(desc.data as usize % align_of::<f32>(), 0);
                    // SAFETY: the query helper passes an aligned, live f32 slot.
                    unsafe {
                        *(desc.data as *mut f32) = key.id() as f32 * 0.5;
                    }
                }
            }
            Ok(())
        });
        assert_eq!(seen, DenoiserKey::ALL);
        assert_eq!(defaults.queried_count(), 6);
        assert_eq!(defaults.failed_count(), 1);
        assert_eq!(
            defaults.get(DenoiserKey::StabilityBias),
            Some(DenoiserValue::Float(1.0))
        );
        assert_eq!(
            defaults.get(DenoiserKey::DebugViewLinearDepthBounds),
            Some(DenoiserValue::Bounds(FfxApiFloatBounds {
                min: 0.1,
                max: 100.0
            }))
        );
        let error = defaults
            .error(DenoiserKey::DisocclusionThreshold)
            .expect("failed key keeps its error");
        assert!(error.contains("invalid parameter"), "{error}");
        let summary = defaults.summary();
        assert!(summary.contains("stability-bias=1.000000"), "{summary}");
        assert!(
            summary.contains("disocclusion-threshold=ERROR("),
            "{summary}"
        );
        assert!(
            summary.contains("debug-view-linear-depth-bounds=[0.100,100.000]"),
            "{summary}"
        );
    }

    #[test]
    fn rr_tuning_is_off_by_default_and_clamps_only_supplied_variables() {
        let (off, warnings) = RrTuning::from_lookup(map_lookup(&[]));
        assert!(
            off.is_empty(),
            "no tuning variables means no configure calls"
        );
        assert_eq!(off.len(), 0);
        assert!(warnings.is_empty());
        assert!(off.summary().contains("off"));

        let (tuning, warnings) = RrTuning::from_lookup(map_lookup(&[
            ("DX12_RR_STABILITY_BIAS", "2.5"),
            ("DX12_RR_MAX_RADIANCE", "nan"),
            ("DX12_RR_RADIANCE_CLIP_STD_K", "12"),
            ("DX12_RR_DISOCCLUSION_THRESHOLD", "0.2"),
            ("DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MIN", "0.25"),
            ("DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MAX", "4096"),
        ]));
        assert_eq!(tuning.len(), 4);
        assert_eq!(
            tuning.get(DenoiserKey::StabilityBias),
            Some(DenoiserValue::Float(1.0))
        );
        assert_eq!(tuning.get(DenoiserKey::MaxRadiance), None);
        assert_eq!(
            tuning.get(DenoiserKey::RadianceClipStdK),
            Some(DenoiserValue::Float(12.0))
        );
        assert_eq!(
            tuning.get(DenoiserKey::DisocclusionThreshold),
            Some(DenoiserValue::Float(0.2))
        );
        assert_eq!(
            tuning.get(DenoiserKey::DebugViewLinearDepthBounds),
            Some(DenoiserValue::Bounds(FfxApiFloatBounds {
                min: 0.25,
                max: 4096.0
            }))
        );
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings.iter().any(|line| line.contains("clamped to 1")));
        assert!(warnings.iter().any(|line| line.contains("must be finite")));
        let names: Vec<&str> = tuning.entries().map(|(key, _)| key.name()).collect();
        assert_eq!(
            names,
            [
                "stability-bias",
                "radiance-clip-std-k",
                "disocclusion-threshold",
                "debug-view-linear-depth-bounds"
            ]
        );
    }

    #[test]
    fn rr_tuning_requires_both_depth_bounds_and_ignores_bad_pairs() {
        let (only_min, warnings) = RrTuning::from_lookup(map_lookup(&[(
            "DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MIN",
            "1.0",
        )]));
        assert!(only_min.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let (bad_max, warnings) = RrTuning::from_lookup(map_lookup(&[
            ("DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MIN", "1.0"),
            ("DX12_RR_DEBUG_VIEW_LINEAR_DEPTH_MAX", "nope"),
        ]));
        assert!(bad_max.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn rr_apply_calls_configure_once_per_override_with_the_clamped_value() {
        let (tuning, _) = RrTuning::from_lookup(map_lookup(&[
            ("DX12_RR_STABILITY_BIAS", "0.75"),
            ("DX12_RR_MAX_RADIANCE", "100000000"),
        ]));
        let mut calls = Vec::new();
        let report = apply_rr_tuning_with(&tuning, |key, desc| {
            assert_eq!(desc.key, key.id());
            assert_eq!(desc.count, 1);
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE
            );
            // SAFETY: the driver keeps the aligned element alive for this call.
            let value = unsafe { *(desc.data as *const f32) };
            calls.push((key.id(), value));
            if key == DenoiserKey::MaxRadiance {
                Err(FfxError::Api {
                    call: "ffxConfigure",
                    code: api::FFX_API_RETURN_ERROR,
                    text: api::return_code_text(api::FFX_API_RETURN_ERROR),
                })
            } else {
                Ok(())
            }
        });
        assert_eq!(calls, [(2, 0.75), (3, 1_000_000.0)]);
        assert_eq!(report.attempted, 2);
        assert_eq!(report.applied, ["stability-bias"]);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].0, "max-radiance");
        assert!(!report.all_ok());
        let summary = report.summary();
        assert!(summary.contains("stability-bias=OK"), "{summary}");
        assert!(summary.contains("max-radiance=FAILED("), "{summary}");
    }

    #[test]
    fn fsr4_keys_and_configure_request_match_the_upscaler_header() {
        let ids: Vec<u64> = UpscaleKey::ALL.iter().map(|key| key.id()).collect();
        assert_eq!(ids, [0, 1, 2, 3, 4]);
        for (index, key) in UpscaleKey::ALL.into_iter().enumerate() {
            assert_eq!(key.index(), index);
            assert!(!key.name().is_empty());
            assert!(key.env_name().starts_with("DX12_FSR4_"));
        }
        assert_eq!(size_of::<ConfigureDescUpscaleKeyValue>(), 40);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, key), 16);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, value), 24);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, ptr), 32);

        let request = UpscaleConfigureRequest::new(UpscaleKey::VelocityFactor, 0.5).unwrap();
        assert_eq!(request.key().id(), 0);
        assert_eq!(request.value(), 0.5);
        request.with_desc(|desc| {
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE
            );
            assert!(desc.header.next.is_null());
            assert_eq!(desc.key, 0);
            assert_eq!(
                desc.value, 0,
                "the SDK integer slot is unused by float keys"
            );
            assert!(!desc.ptr.is_null());
            assert_eq!(desc.ptr as usize % align_of::<f32>(), 0);
            // SAFETY: `with_desc` keeps its own aligned f32 alive for this callback.
            assert_eq!(unsafe { *(desc.ptr as *const f32) }, 0.5);
        });
    }

    #[test]
    fn fsr4_tuning_ranges_follow_the_upscaler_header_and_cap_infinity() {
        let (off, warnings) = Fsr4Tuning::from_lookup(map_lookup(&[]));
        assert!(
            off.is_empty(),
            "no tuning variables means no configure calls"
        );
        assert!(warnings.is_empty());
        assert!(off.summary().contains("off"));

        let (tuning, warnings) = Fsr4Tuning::from_lookup(map_lookup(&[
            ("DX12_FSR4_VELOCITY_FACTOR", "2.0"),
            ("DX12_FSR4_REACTIVENESS_SCALE", "100000000"),
            ("DX12_FSR4_SHADING_CHANGE_SCALE", "-4"),
            ("DX12_FSR4_ACCUMULATION_ADDED_PER_FRAME", "0.25"),
            ("DX12_FSR4_MIN_DISOCCLUSION_ACCUMULATION", "-9"),
        ]));
        assert_eq!(tuning.len(), 5);
        assert_eq!(tuning.get(UpscaleKey::VelocityFactor), Some(1.0));
        assert_eq!(tuning.get(UpscaleKey::ReactivenessScale), Some(1_000_000.0));
        assert_eq!(tuning.get(UpscaleKey::ShadingChangeScale), Some(0.0));
        assert_eq!(
            tuning.get(UpscaleKey::AccumulationAddedPerFrame),
            Some(0.25)
        );
        assert_eq!(
            tuning.get(UpscaleKey::MinDisocclusionAccumulation),
            Some(-1.0)
        );
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert!(warnings.iter().all(|line| line.contains("clamped to")));

        let (bad, warnings) = Fsr4Tuning::from_lookup(map_lookup(&[
            ("DX12_FSR4_VELOCITY_FACTOR", "NaN"),
            ("DX12_FSR4_REACTIVENESS_SCALE", "abc"),
        ]));
        assert!(bad.is_empty());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(
            UpscaleConfigureRequest::new(UpscaleKey::VelocityFactor, f32::NAN).is_err(),
            "NaN must never reach ffxConfigure"
        );
        assert!(UpscaleConfigureRequest::new(UpscaleKey::VelocityFactor, f32::INFINITY).is_err());
    }

    #[test]
    fn fsr4_apply_calls_configure_once_per_override_and_keeps_failures_explicit() {
        let (tuning, _) = Fsr4Tuning::from_lookup(map_lookup(&[
            ("DX12_FSR4_VELOCITY_FACTOR", "0.4"),
            ("DX12_FSR4_MIN_DISOCCLUSION_ACCUMULATION", "-0.5"),
        ]));
        let mut calls = Vec::new();
        let report = apply_fsr4_tuning_with(&tuning, |key, desc| {
            assert_eq!(desc.key, key.id());
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE
            );
            // SAFETY: the driver keeps the request's aligned f32 alive for this call.
            let value = unsafe { *(desc.ptr as *const f32) };
            calls.push((key.id(), value));
            if key == UpscaleKey::VelocityFactor {
                Err(FfxError::Api {
                    call: "ffxConfigure",
                    code: api::FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE,
                    text: api::return_code_text(api::FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE),
                })
            } else {
                Ok(())
            }
        });
        assert_eq!(calls, [(0, 0.4), (4, -0.5)]);
        assert_eq!(report.attempted, 2);
        assert_eq!(report.applied, ["min-disocclusion-accumulation"]);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].0, "velocity-factor");
        assert!(report.failures[0].1.contains("unknown descType"));
        assert!(report.summary().contains("velocity-factor=FAILED("));
    }

    #[test]
    fn provider_tuning_key_ordinals_match_the_sdk_enum_order() {
        let rr: Vec<DenoiserKey> = (0..7)
            .map(|index| DenoiserKey::from_index(index).expect("known RR key"))
            .collect();
        assert_eq!(rr, DenoiserKey::ALL);
        assert_eq!(DenoiserKey::from_index(-1), None);
        assert_eq!(DenoiserKey::from_index(7), None);
        let fsr4: Vec<UpscaleKey> = (0..5)
            .map(|index| UpscaleKey::from_index(index).expect("known FSR4 key"))
            .collect();
        assert_eq!(fsr4, UpscaleKey::ALL);
        assert_eq!(UpscaleKey::from_index(-1), None);
        assert_eq!(UpscaleKey::from_index(5), None);
        assert_eq!(FFX_TUNING_EFFECT_FSR4, 0);
        assert_eq!(FFX_TUNING_EFFECT_RR, 1);
    }

    #[test]
    fn setter_is_default_neutral_clamps_and_reports_only_real_changes() {
        let mut fsr4 = Fsr4Tuning::default();
        assert!(fsr4.is_empty(), "default Fsr4Tuning has no overrides");
        assert!(
            !fsr4.set(UpscaleKey::VelocityFactor, None).unwrap(),
            "clearing an unset key must be a no-op"
        );
        assert!(
            fsr4.set(UpscaleKey::VelocityFactor, Some(2.0)).unwrap(),
            "a new override is a change"
        );
        assert_eq!(fsr4.get(UpscaleKey::VelocityFactor), Some(1.0));
        assert!(
            !fsr4.set(UpscaleKey::VelocityFactor, Some(5.0)).unwrap(),
            "repeating the same clamped value must not reconfigure"
        );
        assert!(fsr4.set(UpscaleKey::VelocityFactor, Some(0.25)).unwrap());
        assert_eq!(fsr4.get(UpscaleKey::VelocityFactor), Some(0.25));
        assert!(
            fsr4.set(UpscaleKey::VelocityFactor, None).unwrap(),
            "clearing a set override is a change"
        );
        assert!(fsr4.is_empty());
        assert!(!fsr4.set(UpscaleKey::VelocityFactor, None).unwrap());
        assert!(
            fsr4.set(UpscaleKey::MinDisocclusionAccumulation, Some(f32::NAN))
                .is_err(),
            "NaN is reserved for the JNI clear protocol and must never reach the provider"
        );
        assert_eq!(
            fsr4.set(UpscaleKey::MinDisocclusionAccumulation, Some(-9.0))
                .unwrap(),
            true
        );
        assert_eq!(
            fsr4.get(UpscaleKey::MinDisocclusionAccumulation),
            Some(-1.0)
        );

        let mut rr = RrTuning::default();
        assert!(rr.is_empty());
        assert!(!rr.set_float(DenoiserKey::StabilityBias, None).unwrap());
        assert!(rr.set_float(DenoiserKey::StabilityBias, Some(4.0)).unwrap());
        assert_eq!(
            rr.get(DenoiserKey::StabilityBias),
            Some(DenoiserValue::Float(1.0))
        );
        assert!(
            !rr.set_float(DenoiserKey::StabilityBias, Some(1.0)).unwrap(),
            "same clamped value must be a no-op"
        );
        assert_eq!(
            rr.set_float(DenoiserKey::RadianceClipStdK, Some(f32::INFINITY))
                .is_err(),
            true
        );
        assert!(
            rr.set_float(DenoiserKey::RadianceClipStdK, Some(500.0))
                .unwrap()
        );
        assert_eq!(
            rr.get(DenoiserKey::RadianceClipStdK),
            Some(DenoiserValue::Float(100.0))
        );
        assert!(
            rr.set_float(DenoiserKey::DebugViewLinearDepthBounds, Some(1.0))
                .is_err(),
            "the bounds key needs two floats and is not reachable through this setter"
        );
        assert!(rr.set_float(DenoiserKey::StabilityBias, None).unwrap());
        assert_eq!(rr.get(DenoiserKey::StabilityBias), None);
        assert_eq!(rr.len(), 1);

        let mut calls = 0usize;
        let empty_fsr4 = Fsr4Tuning::default();
        let report = apply_fsr4_tuning_with(&empty_fsr4, |_, _| {
            calls += 1;
            Ok(())
        });
        assert_eq!(calls, 0, "default tuning must never call ffxConfigure");
        assert_eq!(report.attempted, 0);
        assert!(report.all_ok());
        let mut rr_calls = 0usize;
        let empty_rr = RrTuning::default();
        let report = apply_rr_tuning_with(&empty_rr, |_, _| {
            rr_calls += 1;
            Ok(())
        });
        assert_eq!(rr_calls, 0, "default tuning must never call ffxConfigure");
        assert_eq!(report.attempted, 0);
        assert!(report.all_ok());
    }

    #[test]
    fn global_debug_request_clamps_level_and_uses_the_globaldescriptor() {
        let request = GlobalDebugRequest::new(api::FFX_API_EFFECT_ID_DENOISER, u32::MAX);
        assert_eq!(
            request.debug_level(),
            api::FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE
        );
        assert_eq!(request.effect_id(), api::FFX_API_EFFECT_ID_DENOISER);
        request.with_desc(None, |desc| {
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG
            );
            assert!(desc.header.next.is_null());
            assert_eq!(desc.effect_id, api::FFX_API_EFFECT_ID_DENOISER);
            assert!(desc.fp_message.is_none());
            assert_eq!(
                desc.debug_level,
                api::FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE
            );
        });
        assert_eq!(size_of::<ConfigureDescGlobalDebug>(), 40);
        let small = GlobalDebugRequest::new(7, 3);
        assert_eq!(small.debug_level(), 3);
    }

    #[test]
    fn denoiser_debug_view_request_clamps_viewport_and_rejects_zero_size() {
        assert!(DenoiserDebugViewRequest::new(FfxApiResource::default(), 0, 64, 0, 0).is_err());
        let request =
            DenoiserDebugViewRequest::new(FfxApiResource::default(), 640, 360, 99, 999).unwrap();
        assert_eq!(
            request.mode(),
            api::FFX_API_DENOISER_DEBUG_VIEW_MODE_OVERVIEW
        );
        assert_eq!(
            request.viewport_index(),
            api::FFX_API_DENOISER_DEBUG_VIEW_MAX_VIEWPORTS - 1
        );
        request.with_desc(|desc| {
            assert_eq!(
                desc.header.r#type,
                api::FFX_API_DISPATCH_DESC_TYPE_DENOISER_DEBUG_VIEW
            );
            assert!(desc.header.next.is_null());
            assert_eq!(desc.output_size.width, 640);
            assert_eq!(desc.output_size.height, 360);
            assert_eq!(desc.mode, api::FFX_API_DENOISER_DEBUG_VIEW_MODE_OVERVIEW);
            assert_eq!(desc.viewport_index, 11);
        });
        let viewport = DenoiserDebugViewRequest::new(
            FfxApiResource::default(),
            64,
            64,
            api::FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT,
            3,
        )
        .unwrap();
        assert_eq!(
            viewport.mode(),
            api::FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT
        );
        assert_eq!(viewport.viewport_index(), 3);
        assert_eq!(size_of::<DispatchDescDenoiserDebugView>(), 80);
    }
}
