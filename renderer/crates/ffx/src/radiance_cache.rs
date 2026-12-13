//! Radiance Caching — AMD FidelityFX Radiance Caching (NRC) 0.9.0.
//!
//! The frozen host is split across two files:
//!
//! * `native/src/nrc_gi.cpp` — the in-engine stage: provider+loader loaded side by side, the ffx
//!   context created on a **worker thread** (the first create in a process compiles the provider's
//!   unrolled kernels and costs ~20 s), the five provider buffers bound through the documented
//!   44/12/4 record contract, and the per-frame A–D recording loop;
//! * `native/src/fsr_radiance_cache.cpp` — the offscreen de-risk probes: `ffxQuery(GetVersions)`,
//!   the create (with and without `TRY_FORCE_WMMA`), one inference dispatch, and the stride proof
//!   (`predictionOutputs` writes exactly `3 * N` words, deterministically, with a clean guard).
//!
//! This module ports the **provider, context, config contract, worker prewarm and the 44/12/4
//! buffer contract** plus the synthetic context/contract/inference/readback probe. The live frame
//! path (`dx12NrcFrame`, stages A–D) is the next milestone: it needs the five compute kernels from
//! `renderer/crates/shaders/hlsl/nrc_gi.hlsl` compiled to DXIL, the caller-owned `predTex`/`giTex`
//! textures and the shared TLAS/depth accessors (see `renderer/docs/FFX.md` §9.4).
//!
//! # Honesty rules
//!
//! * A context only counts as ready when `ffxCreateContext` returned OK **and** the handle is
//!   non-null **and** the five buffers were allocated and bound through
//!   [`crate::contract::BufferContract`].
//! * [`NrcRuntime::prewarm`] starts the worker and reports only "started"; it never waits. The frame
//!   path polls [`NrcRuntime::ensure`], which returns `Ok(false)` while the context is compiling.
//! * There is no "active" answer in this module. `dx12NrcFrame` is deferred and returns `false`
//!   with one evidence line naming the exact missing stage; Java then latches NRC off for the
//!   session exactly as it does after any frame failure.
//! * The synthetic probe destroys its own context before returning, so it cannot leave the live
//!   runtime claiming to be ready.
//! * The create flags are **0**: no `TRY_FORCE_WMMA` (`nrc_gi.cpp:752`; the frozen smoke test
//!   showed the forced-WMMA create is a separate, riskier path and is not what ships).

#![allow(unsafe_code)] // D3D12 resources, the SEH-guarded dispatch and the offscreen GPU probe.

use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use redstone_diag::evidence;
use redstone_gpu::Device;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE,
    D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_RANGE, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATES, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12CommandAllocator,
    ID3D12CommandList, ID3D12Device, ID3D12GraphicsCommandList, ID3D12PipelineState,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::FfxError;
use crate::api::{
    self, DispatchDescRadianceCache, FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE,
    FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE, FFX_API_EFFECT_ID_RADIANCECACHE,
    FFX_RADIANCE_CACHE_DISPATCH_INFERENCE, FFX_RADIANCECACHE_VERSION, FfxApiHeader, FfxApiResource,
    RadianceCacheOverrides,
};
use crate::barrier::{record_transition, record_uav_barrier};
use crate::contract::{BufferContract, ProviderBuffer};
use crate::guarded;
use crate::loader::{
    FfxLibrary, ProviderVersion, RadianceCacheContext, VersionInfo, provider_id_text, versions_text,
};

/// `nrcRoundUp128` (`nrc_contract.h:70-72`): the provider rounds processing capacity up to a
/// multiple of 128 records (1 -> 128, 129 -> 256, 1000 -> 1024).
#[must_use]
pub const fn round_up_128(records: u32) -> u32 {
    records.div_ceil(128) * 128
}

/// Grid geometry for a render size: `resDiv` render pixels per sample, so `resDiv = 2` is the
/// quarter-res grid (one sample per 2x2 render-pixel block). `nrc_gi.cpp:634-642`.
#[must_use]
pub fn plan_grid(render_w: u32, render_h: u32, res_div: u32) -> (u32, u32, u32) {
    let div = res_div.max(1);
    let grid_w = render_w.div_ceil(div).max(1);
    let grid_h = render_h.div_ceil(div).max(1);
    (grid_w, grid_h, grid_w.saturating_mul(grid_h))
}

/// Record capacity for the ffx context (`nrc_gi.cpp:644-661`).
///
/// The grid term gets 5/2 headroom so a later window/`render_scale` growth still fits without a new
/// context (the provider's budgets are fixed at create time); the hold-out and training counts are
/// exact. The result is rounded up to 128 records and capped at the frozen 200M ceiling.
#[must_use]
pub fn plan_capacity(render_w: u32, render_h: u32, config: &NrcConfig) -> (u32, u32) {
    let (_, _, grid_count) = plan_grid(render_w, render_h, config.res_div);
    let headroom = u64::from(grid_count) * 5 / 2;
    let wanted = headroom + u64::from(config.holdout_samples) + u64::from(config.train_samples);
    let inference = round_up_128(wanted.min(200_000_000) as u32);
    let training = round_up_128(config.train_samples.max(1));
    (inference, training)
}

/// The planned shape of one NRC session, for status lines and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NrcPlan {
    pub render: (u32, u32),
    pub grid: (u32, u32),
    pub grid_count: u32,
    /// `grid_count + holdout + train`: what the context must be able to hold this frame.
    pub required_inference: u32,
    pub capacity_inference: u32,
    pub capacity_training: u32,
}

impl NrcPlan {
    /// Plan for a render size with the frozen engine's capacity formula.
    #[must_use]
    pub fn new(render: (u32, u32), config: &NrcConfig) -> Self {
        let (grid_w, grid_h, grid_count) = plan_grid(render.0, render.1, config.res_div);
        let required_inference = grid_count
            .saturating_add(config.holdout_samples)
            .saturating_add(config.train_samples);
        let (capacity_inference, capacity_training) = plan_capacity(render.0, render.1, config);
        Self {
            render,
            grid: (grid_w, grid_h),
            grid_count,
            required_inference,
            capacity_inference,
            capacity_training,
        }
    }

    /// Whether this plan's prediction records fit its own create-time capacity.
    #[must_use]
    pub fn fits(&self) -> bool {
        self.required_inference <= self.capacity_inference
    }
}

/// The frozen host's `NrcGiConfig` (`nrc_gi.h:31-110`), including the 2026-12-09 learning-rate and
/// scene-change knobs.
///
/// The defaults are exactly the frozen struct defaults. The tunable block is pushed by Java through
/// `dx12NrcConfigure` (22 values); capacity-defining values (`res_div`, `train_samples`,
/// `holdout_samples`) are read from the config object before the context is created, because the
/// provider bakes its budgets in at `ffxCreateContext` time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NrcConfig {
    pub enabled: bool,
    /// Render pixels per grid sample (2 = quarter-res).
    pub res_div: u32,
    /// Training samples traced per training frame.
    pub train_samples: u32,
    /// Frames between TRAINING dispatches.
    pub train_every: u32,
    /// Held-out samples used for the error metric.
    pub holdout_samples: u32,
    /// Frames a held-out set stays fixed.
    pub holdout_epoch: u32,
    /// 0 = composite, 1..=9 = debug views (see `nrc_gi.hlsl`).
    pub debug_view: u32,
    /// Constant perceptual roughness handed to the network.
    pub roughness: f32,
    /// Constant diffuse albedo handed to the network.
    pub albedo: f32,
    /// Composite blend (0 = untouched image, 1 = calibrated).
    pub gain: f32,
    /// Fraction of the image's energy the GI term replaces.
    pub gi_fraction: f32,
    /// Bilateral-upsample relative depth tolerance (0.06 = 6%).
    pub gi_mask_depth: f32,
    /// Bilateral-upsample normal threshold (dot).
    pub gi_mask_normal: f32,
    /// Gamma of the composited colour (the composite de-gammas, adds, re-encodes).
    pub display_gamma: f32,
    /// Mean albedo the illuminant calibration targets.
    pub albedo_prior: f32,
    /// AMD's firefly clamp.
    pub max_radiance: f32,
    /// Maximum traced ray distance in blocks.
    pub max_ray_dist: f32,
    /// Shadow-ray origin bias in blocks.
    pub normal_offset: f32,
    /// Sun irradiance/pi scale.
    pub sun_strength: f32,
    /// Sky radiance scale.
    pub sky_strength: f32,
    /// 0 = keep the provider's own rate; positive values are pushed with
    /// `FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE`.
    pub learning_rate: f32,
    /// Training frames per halving of the rate (0 = constant).
    pub lr_half_life: u32,
    /// Lowest fraction of the base rate.
    pub lr_floor: f32,
    /// Quantise the scene box outward to this many blocks (0 = off).
    pub bbox_snap_blocks: f32,
    /// Reset when the box moves an input by more than this (normalised units).
    pub reset_bbox_norm: f32,
    /// Reset when the camera translates more than this in one frame (blocks).
    pub reset_camera_blocks: f32,
    /// Reset when the sun jumps more than this in one frame (degrees).
    pub reset_sun_deg: f32,
    /// Minimum frames between two resets.
    pub reset_cooldown: u32,
}

impl Default for NrcConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            res_div: 2,
            train_samples: 2048,
            train_every: 1,
            holdout_samples: 256,
            holdout_epoch: 96,
            debug_view: 0,
            roughness: 0.9,
            albedo: 0.6,
            gain: 1.0,
            gi_fraction: 0.35,
            gi_mask_depth: 0.06,
            gi_mask_normal: 0.75,
            display_gamma: 2.2,
            albedo_prior: 0.45,
            max_radiance: 10.0,
            max_ray_dist: 128.0,
            normal_offset: 0.05,
            sun_strength: 3.0,
            sky_strength: 0.9,
            learning_rate: 0.002,
            lr_half_life: 0,
            lr_floor: 0.05,
            bbox_snap_blocks: 64.0,
            reset_bbox_norm: 0.05,
            reset_camera_blocks: 16.0,
            reset_sun_deg: 5.0,
            reset_cooldown: 30,
        }
    }
}

impl NrcConfig {
    /// `dx12NrcConfigure`'s 22 arguments, mapped without clamping.
    ///
    /// The frozen host stores the pushed values first and then clamps them in `nrcGiConfigure`
    /// (`nrc_gi.cpp:892-935`); [`Self::clamped`] is that second step. Negative `int`s become 0
    /// before the clamp so the mapping is not platform-dependent (`as u32` would wrap).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn from_jni(
        enabled: i32,
        res_div: i32,
        train_samples: i32,
        train_every: i32,
        holdout: i32,
        debug_view: i32,
        gain: f32,
        albedo: f32,
        roughness: f32,
        learning_rate: f32,
        lr_half_life: i32,
        lr_floor: f32,
        bbox_snap: f32,
        reset_bbox: f32,
        reset_camera: f32,
        reset_sun: f32,
        reset_cooldown: i32,
        gi_fraction: f32,
        gi_mask_depth: f32,
        gi_mask_normal: f32,
        display_gamma: f32,
        albedo_prior: f32,
    ) -> Self {
        Self {
            enabled: enabled != 0,
            res_div: non_negative(res_div),
            train_samples: non_negative(train_samples),
            train_every: non_negative(train_every),
            holdout_samples: non_negative(holdout),
            // Not in the JNI surface; the frozen default stays.
            holdout_epoch: 96,
            debug_view: non_negative(debug_view),
            roughness,
            albedo,
            gain,
            gi_fraction,
            gi_mask_depth,
            gi_mask_normal,
            display_gamma,
            albedo_prior,
            max_radiance: 10.0,
            max_ray_dist: 128.0,
            normal_offset: 0.05,
            sun_strength: 3.0,
            sky_strength: 0.9,
            learning_rate,
            lr_half_life: non_negative(lr_half_life),
            lr_floor,
            bbox_snap_blocks: bbox_snap,
            reset_bbox_norm: reset_bbox,
            reset_camera_blocks: reset_camera,
            reset_sun_deg: reset_sun,
            reset_cooldown: non_negative(reset_cooldown),
        }
    }

    /// `nrcGiConfigure`'s clamps (`nrc_gi.cpp:902-923`).
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.res_div = self.res_div.max(1);
        self.train_every = self.train_every.max(1);
        self.holdout_epoch = self.holdout_epoch.max(1);
        self.learning_rate = if self.learning_rate > 0.0 {
            self.learning_rate
        } else {
            0.0
        };
        self.lr_floor = self.lr_floor.clamp(0.0, 1.0);
        self.bbox_snap_blocks = self.bbox_snap_blocks.max(0.0);
        self.reset_bbox_norm = self.reset_bbox_norm.clamp(0.0, 1.0);
        self.reset_camera_blocks = self.reset_camera_blocks.max(0.0);
        self.reset_sun_deg = self.reset_sun_deg.clamp(0.0, 180.0);
        self.debug_view = self.debug_view.min(9);
        self.gain = self.gain.max(0.0);
        self.gi_fraction = self.gi_fraction.clamp(0.0, 1.0);
        self.gi_mask_depth = self.gi_mask_depth.max(1e-5);
        self.gi_mask_normal = self.gi_mask_normal.clamp(0.0, 0.999);
        self.display_gamma = self.display_gamma.max(1.0);
        self.albedo_prior = self.albedo_prior.clamp(0.02, 1.0);
        self
    }
}

fn non_negative(value: i32) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

/// The five provider buffers, all permanently `UNORDERED_ACCESS` (`nrc_gi.cpp:363-368`).
///
/// Every buffer is created by [`ProviderBuffer`], the only constructor that carries the documented
/// [`BufferContract`], so the `ffxApiGetResourceDX12` stride-1 default cannot reach the provider.
///
/// The D3D12 resources are created in `COMMON` and every FFX description says
/// `UNORDERED_ACCESS` (the state they must be in at dispatch). The live frame path must emit the
/// one-time `COMMON -> UNORDERED_ACCESS` transition before its first dispatch, exactly like the
/// frozen host's `providerBuffersPromoted` latch (`nrc_gi.cpp:1899-1909`). The probe does that
/// explicitly during its upload, which is why it can dispatch immediately.
pub struct NrcBuffers {
    pub prediction_inputs: ProviderBuffer,
    pub prediction_outputs: ProviderBuffer,
    pub train_inputs: ProviderBuffer,
    pub train_targets: ProviderBuffer,
    pub sample_counters: ProviderBuffer,
    pub capacity_inference: u32,
    pub capacity_training: u32,
}

impl NrcBuffers {
    /// Allocate the five buffers for a context whose create-time capacities are given.
    ///
    /// Buffer sizes follow the documented contract exactly (`nrc_gi.cpp:1073-1091`): the four data
    /// buffers get a 64 KiB guard region (rounded to 256 B), the counters get 8 B of spare.
    pub fn create(
        device: &ID3D12Device,
        capacity_inference: u32,
        capacity_training: u32,
    ) -> Result<Self, FfxError> {
        if capacity_inference == 0 || capacity_training == 0 {
            return Err(FfxError::Argument {
                message: "NRC buffers need non-zero sample capacities".to_owned(),
            });
        }
        let prediction_inputs = ProviderBuffer::create(
            device,
            BufferContract::prediction_inputs(capacity_inference)?,
        )?;
        let prediction_outputs = ProviderBuffer::create(
            device,
            BufferContract::prediction_outputs(capacity_inference)?,
        )?;
        let train_inputs =
            ProviderBuffer::create(device, BufferContract::train_inputs(capacity_training)?)?;
        let train_targets =
            ProviderBuffer::create(device, BufferContract::train_targets(capacity_training)?)?;
        let sample_counters = ProviderBuffer::create(device, BufferContract::sample_counters()?)?;
        Ok(Self {
            prediction_inputs,
            prediction_outputs,
            train_inputs,
            train_targets,
            sample_counters,
            capacity_inference,
            capacity_training,
        })
    }

    /// Every provider buffer, in the frozen slot order.
    #[must_use]
    pub fn all(&self) -> [&ProviderBuffer; 5] {
        [
            &self.prediction_inputs,
            &self.prediction_outputs,
            &self.train_inputs,
            &self.train_targets,
            &self.sample_counters,
        ]
    }

    /// Sum of the provider-visible documented regions.
    #[must_use]
    pub fn documented_bytes(&self) -> u64 {
        self.all()
            .into_iter()
            .map(|buffer| buffer.contract().documented_bytes())
            .sum()
    }

    /// Sum of the D3D12 allocations (documented records + guard/spare).
    #[must_use]
    pub fn alloc_bytes(&self) -> u64 {
        self.all()
            .into_iter()
            .map(|buffer| buffer.contract().alloc_bytes())
            .sum()
    }

    /// The FFX resource handles for `ffxDispatchDescRadianceCache`.
    #[must_use]
    pub fn ffx(&self) -> NrcFfxBuffers {
        NrcFfxBuffers {
            prediction_inputs: self.prediction_inputs.ffx(),
            prediction_outputs: self.prediction_outputs.ffx(),
            train_inputs: self.train_inputs.ffx(),
            train_targets: self.train_targets.ffx(),
            sample_counters: self.sample_counters.ffx(),
        }
    }
}

/// The five provider-visible buffer descriptions, already stride/size-bound.
#[derive(Debug, Clone, Copy)]
pub struct NrcFfxBuffers {
    pub prediction_inputs: FfxApiResource,
    pub prediction_outputs: FfxApiResource,
    pub train_inputs: FfxApiResource,
    pub train_targets: FfxApiResource,
    pub sample_counters: FfxApiResource,
}

/// One queued context creation. The receiver owns the result; the worker never touches runtime
/// state, which is why no lock is needed between the two.
struct Prewarm {
    handle: JoinHandle<()>,
    rx: Receiver<Result<SendContext, String>>,
    started: Instant,
    capacity_inference: u32,
    capacity_training: u32,
}

/// A created context being handed from the worker thread to the runtime.
///
/// The context owns its descriptor chain and a COM reference to the device, so both stay valid
/// after the worker exits; the FFX context handle is opaque and only used by the receiving thread
/// from then on (the frozen host creates on a worker and dispatches on the render thread). Moving
/// it across the channel is therefore sound; the same reasoning does not apply to a context still
/// being created.
struct SendContext(RadianceCacheContext);

// SAFETY: the value is produced on one thread and consumed on another with an mpsc channel (a
// happens-before edge). It holds only a leaked-module FFX handle, a heap descriptor chain whose
// device pointer stays alive via the stored COM reference, and plain integers.
unsafe impl Send for SendContext {}

/// Radiance Caching provider/context/config state machine.
///
/// The runtime owns at most one context and one set of provider buffers. It never creates a
/// context implicitly from `status_text`, and it latches a failed DLL load so a missing signed
/// binary is one log line, not a per-frame retry.
pub struct NrcRuntime {
    config: NrcConfig,
    config_explicit: bool,
    library: Option<FfxLibrary>,
    load_error: Option<String>,
    context: Option<RadianceCacheContext>,
    create_error: Option<String>,
    disabled: Option<String>,
    versions: Vec<VersionInfo>,
    versions_logged: bool,
    provider: Option<ProviderVersion>,
    buffers: Option<NrcBuffers>,
    capacity_inference: u32,
    capacity_training: u32,
    render: Option<(u32, u32)>,
    grid: Option<(u32, u32)>,
    prewarm: Option<Prewarm>,
    last_synthetic: Option<String>,
}

impl Default for NrcRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl NrcRuntime {
    #[must_use]
    pub fn new() -> Self {
        let config = NrcConfig::default();
        evidence(format!(
            "[dx12-nrc-gi] config defaults: enabled={} resDiv={} train={}/every {} holdout={} \
             epoch={} gain={:.2} giFraction={:.2} masks(depth={:.3} normal={:.3}) gamma={:.2} \
             prior={:.2} albedo={:.2} roughness={:.2} lr={:.6} bboxSnap={:.0} resets(bbox={:.3} \
             cam={:.1}blk sun={:.1}deg cooldown={})",
            u8::from(config.enabled),
            config.res_div,
            config.train_samples,
            config.train_every,
            config.holdout_samples,
            config.holdout_epoch,
            config.gain,
            config.gi_fraction,
            config.gi_mask_depth,
            config.gi_mask_normal,
            config.display_gamma,
            config.albedo_prior,
            config.albedo,
            config.roughness,
            config.learning_rate,
            config.bbox_snap_blocks,
            config.reset_bbox_norm,
            config.reset_camera_blocks,
            config.reset_sun_deg,
            config.reset_cooldown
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
            buffers: None,
            capacity_inference: 0,
            capacity_training: 0,
            render: None,
            grid: None,
            prewarm: None,
            last_synthetic: None,
        }
    }

    #[must_use]
    pub fn config(&self) -> &NrcConfig {
        &self.config
    }

    /// A context exists **and** the five provider buffers are allocated and contract-bound.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.context.is_some() && self.buffers.is_some() && self.disabled.is_none()
    }

    #[must_use]
    pub fn is_context_ready(&self) -> bool {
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
    pub fn last_error(&self) -> Option<&str> {
        self.disabled
            .as_deref()
            .or(self.create_error.as_deref())
            .or(self.load_error.as_deref())
    }

    /// The last render size the stage was ensured for.
    #[must_use]
    pub fn render_size(&self) -> Option<(u32, u32)> {
        self.render
    }

    /// The planned grid for the last ensured render size.
    #[must_use]
    pub fn grid(&self) -> Option<(u32, u32)> {
        self.grid
    }

    /// The context's create-time capacities, or 0 before a context exists.
    #[must_use]
    pub fn capacities(&self) -> (u32, u32) {
        (self.capacity_inference, self.capacity_training)
    }

    #[must_use]
    pub fn last_synthetic(&self) -> Option<&str> {
        self.last_synthetic.as_deref()
    }

    /// `dx12NrcConfigure`: clamp the Java push and log a change.
    ///
    /// Returns whether anything changed (the frozen host logs only on change). A learning-rate
    /// change restarts the schedule and resets the cache in the frozen host; here the reset is
    /// recorded for the (deferred) frame path, because nothing is dispatched yet.
    pub fn set_config(&mut self, config: NrcConfig) -> bool {
        let clamped = config.clamped();
        let was_enabled = self.config.enabled;
        let lr_changed = clamped.learning_rate != self.config.learning_rate
            || clamped.lr_half_life != self.config.lr_half_life
            || clamped.lr_floor != self.config.lr_floor;
        let changed = !self.config_explicit || clamped != self.config;
        self.config = clamped;
        self.config_explicit = true;
        if !changed {
            return false;
        }
        evidence(format!(
            "[dx12-nrc-gi] config enabled={} resDiv={} train={} every={} holdout={} epoch={} \
             debugView={} gain={:.2} albedo={:.2} roughness={:.2} lr={:.6} lrHalfLife={} \
             lrFloor={:.3} bboxSnap={:.0} resets(bbox={:.3} cam={:.1} sun={:.1} cooldown={}) \
             giFraction={:.2} masks(depth={:.3} normal={:.3}) gamma={:.2} prior={:.2}",
            u8::from(self.config.enabled),
            self.config.res_div,
            self.config.train_samples,
            self.config.train_every,
            self.config.holdout_samples,
            self.config.holdout_epoch,
            self.config.debug_view,
            self.config.gain,
            self.config.albedo,
            self.config.roughness,
            self.config.learning_rate,
            self.config.lr_half_life,
            self.config.lr_floor,
            self.config.bbox_snap_blocks,
            self.config.reset_bbox_norm,
            self.config.reset_camera_blocks,
            self.config.reset_sun_deg,
            self.config.reset_cooldown,
            self.config.gi_fraction,
            self.config.gi_mask_depth,
            self.config.gi_mask_normal,
            self.config.display_gamma,
            self.config.albedo_prior
        ));
        if was_enabled && !self.config.enabled {
            evidence(
                "[dx12-nrc-gi] configured off (rt_nrc=0) - the NRC stage will release on the next \
                 shutdown",
            );
        }
        if was_enabled && lr_changed {
            evidence(
                "[dx12-nrc-gi] learning-rate knobs changed -> cache reset, schedule restarted \
                 (recorded; stage C/D dispatch is deferred)",
            );
        }
        changed
    }

    /// Load the signed radiance-cache runtime and enumerate the provider versions.
    ///
    /// This is the provider/version evidence the milestone requires; it creates no context.
    pub fn load(&mut self, device: &ID3D12Device) -> Result<(), FfxError> {
        if self.library.is_some() {
            return Ok(());
        }
        if let Some(reason) = &self.disabled {
            return Err(FfxError::Disabled {
                reason: reason.clone(),
            });
        }
        if let Some(error) = &self.load_error {
            evidence(format!(
                "[dx12-nrc-gi] runtime load already failed: {error}; not retrying"
            ));
            return Err(FfxError::NotLoaded);
        }
        match FfxLibrary::load_radiancecache() {
            Ok(library) => {
                self.library = Some(library);
                self.log_versions_once(device);
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                evidence(format!("[dx12-nrc-gi] unavailable: {message}"));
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
        if let Some(library) = &self.library {
            if let Err(error) = library.configure_global_debug(FFX_API_EFFECT_ID_RADIANCECACHE) {
                evidence(format!(
                    "[dx12-nrc-gi] global debug configure failed: {error}"
                ));
            }
        }
        let Some(library) = self.library.as_ref() else {
            return;
        };
        match library.query_versions_for(FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE, device) {
            Ok(versions) if versions.is_empty() => {
                evidence("[dx12-nrc-gi] no radiance-cache versions reported for this device");
                self.versions = versions;
            }
            Ok(versions) => {
                evidence(format!(
                    "[dx12-nrc-gi] available radiance-cache versions ({}): {}",
                    versions.len(),
                    versions_text(&versions)
                ));
                self.versions = versions;
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-nrc-gi] ffxQuery(GetVersions) failed: {error}"
                ));
            }
        }
    }

    /// Kick off module load + `ffxCreateContext` on a worker thread. Idempotent, never waits.
    ///
    /// The capacity is planned before the worker starts because the provider bakes its dispatch
    /// budgets in at create time (`nrc_gi.cpp:948-966`). A disabled config, a bad size, an existing
    /// context or an already-queued create returns `false` without side effects.
    pub fn prewarm(&mut self, device: &ID3D12Device, render: (u32, u32)) -> bool {
        if !self.config.enabled || render.0 == 0 || render.1 == 0 {
            return false;
        }
        if self.context.is_some() || self.prewarm.is_some() || self.disabled.is_some() {
            return false;
        }
        if self.library.is_none() && self.load(device).is_err() {
            return false;
        }
        let Some(library) = self.library.as_ref() else {
            return false;
        };
        let (capacity_inference, capacity_training) =
            plan_capacity(render.0, render.1, &self.config);
        let create = library.create_context_pointer();
        let device = device.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("nrc-prewarm".to_owned())
            .spawn(move || {
                let result = crate::loader::create_radiance_cache_context_raw(
                    create,
                    &device,
                    capacity_inference,
                    capacity_training,
                    0,
                )
                .map(SendContext)
                .map_err(|error| error.to_string());
                let _ = tx.send(result);
            });
        let handle = match handle {
            Ok(handle) => handle,
            Err(error) => {
                let message = format!("could not spawn the NRC context worker: {error}");
                evidence(format!("[dx12-nrc-gi] {message}"));
                self.create_error = Some(message);
                return false;
            }
        };
        evidence(format!(
            "[dx12-nrc-gi] prewarm: planned capacity prediction={capacity_inference} \
             training={capacity_training} for {}x{} (resDiv={}, 5/2 grid headroom); creating the \
             ffx context on a worker thread (the first one in a process can cost ~20 s of driver \
             shader compile)",
            render.0, render.1, self.config.res_div
        ));
        self.prewarm = Some(Prewarm {
            handle,
            rx,
            started: Instant::now(),
            capacity_inference,
            capacity_training,
        });
        true
    }

    /// True while a worker create is outstanding.
    #[must_use]
    pub fn prewarm_pending(&self) -> bool {
        self.prewarm.is_some()
    }

    /// Take a finished worker result. Returns `true` when a context is now available.
    fn poll_prewarm(&mut self) -> bool {
        let Some(prewarm) = self.prewarm.take() else {
            return self.context.is_some();
        };
        match prewarm.rx.try_recv() {
            Ok(Ok(SendContext(context))) => {
                let millis = prewarm.started.elapsed().as_secs_f64() * 1000.0;
                self.capacity_inference = context.max_inference_samples;
                self.capacity_training = context.max_training_samples;
                self.context = Some(context);
                self.create_error = None;
                evidence(format!(
                    "[dx12-nrc-gi] context ready after {millis:.1} ms (NRC {} \
                     maxInferenceSamples={} maxTrainingSamples={})",
                    api::radiance_cache_version_text(FFX_RADIANCECACHE_VERSION),
                    prewarm.capacity_inference,
                    prewarm.capacity_training
                ));
                self.log_provider_version();
                true
            }
            Ok(Err(message)) => {
                evidence(format!(
                    "[dx12-nrc-gi] ffxCreateContext failed after {:.1} ms: {message} - NRC \
                     disabled for this session",
                    prewarm.started.elapsed().as_secs_f64() * 1000.0
                ));
                if message.contains("native exception") {
                    self.disabled = Some(message.clone());
                }
                self.create_error = Some(message);
                false
            }
            Err(TryRecvError::Empty) => {
                self.prewarm = Some(prewarm);
                false
            }
            Err(TryRecvError::Disconnected) => {
                let message = "the NRC context worker disconnected without a result".to_owned();
                evidence(format!("[dx12-nrc-gi] {message}"));
                self.create_error = Some(message);
                false
            }
        }
    }

    /// Poll the worker without requiring a render size (the status path).
    pub fn poll(&mut self) {
        if self.prewarm.is_some() {
            let _ = self.poll_prewarm();
        }
    }

    fn log_provider_version(&mut self) {
        let (Some(library), Some(context)) = (self.library.as_ref(), self.context.as_ref()) else {
            return;
        };
        match library.provider_version(context.raw()) {
            Ok(provider) if provider.id != 0 => {
                evidence(format!(
                    "[dx12-nrc-gi] provider='{}' id={} (GetProviderVersion)",
                    provider.name,
                    provider_id_text(provider.id)
                ));
                self.provider = Some(provider);
            }
            _ => match self.versions.first() {
                Some(version) => {
                    evidence(format!(
                        "[dx12-nrc-gi] provider version from ffxQuery(GetVersions): '{}' id={} \
                         (GetProviderVersion returned no data, like the frozen host)",
                        version.name,
                        provider_id_text(version.id)
                    ));
                    self.provider = Some(ProviderVersion {
                        id: version.id,
                        name: version.name.clone(),
                    });
                }
                None => self.provider = None,
            },
        }
    }

    /// Allocate buffers + bind the 44/12/4 contract for this render size.
    ///
    /// `Ok(false)` means "the context is still compiling, call again"; `Err` is terminal for this
    /// configuration. A context exists only after the worker create returned; the frame path
    /// (`dx12NrcFrame`, stages A–D) is still deferred and is reported by [`Self::status_text`].
    pub fn ensure(&mut self, device: &ID3D12Device, render: (u32, u32)) -> Result<bool, FfxError> {
        if render.0 == 0 || render.1 == 0 {
            return Err(FfxError::Argument {
                message: "NRC ensure: render size must be non-zero".to_owned(),
            });
        }
        if !self.config.enabled {
            return Err(FfxError::Disabled {
                reason: "dx12NrcConfigure pushed enabled=0 (rt_nrc=0)".to_owned(),
            });
        }
        self.load(device)?;
        if self.context.is_none() {
            if self.prewarm.is_none() {
                evidence(
                    "[dx12-nrc-gi] prewarm was never requested - creating the context now (this \
                     can take ~20 s and will stall the frame)",
                );
                if !self.prewarm(device, render) {
                    return Err(FfxError::NrcNotReady {
                        reason: self.last_error().map_or_else(
                            || "the context prewarm did not start".to_owned(),
                            str::to_owned,
                        ),
                    });
                }
            }
            if !self.poll_prewarm() {
                return if let Some(reason) = &self.disabled {
                    Err(FfxError::Disabled {
                        reason: reason.clone(),
                    })
                } else if self.prewarm.is_some() {
                    // Still compiling: the Java caller retries every frame until ready.
                    Ok(false)
                } else {
                    Err(FfxError::NrcNotReady {
                        reason: self
                            .create_error
                            .clone()
                            .unwrap_or_else(|| "the context worker produced no context".to_owned()),
                    })
                };
            }
        }
        let context = self.context.as_ref().ok_or_else(|| FfxError::NrcNotReady {
            reason: "no context after prewarm".to_owned(),
        })?;
        let (grid_w, grid_h, grid_count) = plan_grid(render.0, render.1, self.config.res_div);
        let required = grid_count
            .saturating_add(self.config.holdout_samples)
            .saturating_add(self.config.train_samples);
        if required > context.max_inference_samples {
            let reason = format!(
                "render {}x{} needs {required} prediction records but the context was created for \
                 {} (resDiv={}, holdout={}, train={})",
                render.0,
                render.1,
                context.max_inference_samples,
                self.config.res_div,
                self.config.holdout_samples,
                self.config.train_samples
            );
            evidence(format!("[dx12-nrc-gi] {reason}"));
            return Err(FfxError::ContextRecreateRequired { reason });
        }
        if self.config.train_samples > context.max_training_samples {
            let reason = format!(
                "trainSamples={} exceeds the context's training capacity {}",
                self.config.train_samples, context.max_training_samples
            );
            evidence(format!("[dx12-nrc-gi] {reason}"));
            return Err(FfxError::ContextRecreateRequired { reason });
        }
        self.capacity_inference = context.max_inference_samples;
        self.capacity_training = context.max_training_samples;
        self.render = Some(render);
        self.grid = Some((grid_w, grid_h));
        if self.buffers.is_none() {
            let buffers = NrcBuffers::create(
                device,
                context.max_inference_samples,
                context.max_training_samples,
            )?;
            evidence(format!(
                "[dx12-nrc-gi] ready: render {}x{} -> grid {}x{} = {} samples (1 per {}x{} px); \
                 prediction={} records, training={} records, holdout={}",
                render.0,
                render.1,
                grid_w,
                grid_h,
                grid_count,
                self.config.res_div,
                self.config.res_div,
                context.max_inference_samples,
                context.max_training_samples,
                self.config.holdout_samples
            ));
            evidence(format!(
                "[dx12-nrc-gi] ready: provider buffers documented={:.2} MiB, allocated with guard \
                 {:.2} MiB; 44/12/4 B contract bound (see [dx12-nrc] nrc: buffer lines)",
                buffers.documented_bytes() as f64 / 1_048_576.0,
                buffers.alloc_bytes() as f64 / 1_048_576.0
            ));
            self.buffers = Some(buffers);
        }
        Ok(true)
    }

    /// `dx12NrcStatus`: one line for the settings page / `dll-diag.log`.
    ///
    /// It never claims a context that does not exist, and it names the deferred frame stages when
    /// the provider side is ready. Call [`Self::poll`] first if a worker create may have finished.
    #[must_use]
    pub fn status_text(&self) -> String {
        let mut line = if self.is_ready() {
            let shape = self.render.map(|render| NrcPlan::new(render, &self.config));
            let shape = shape.map_or_else(
                || "(render size not ensured yet)".to_owned(),
                |plan| {
                    format!(
                        "grid={}x{}({}) render={}x{} resDiv={}",
                        plan.grid.0,
                        plan.grid.1,
                        plan.grid_count,
                        plan.render.0,
                        plan.render.1,
                        self.config.res_div
                    )
                },
            );
            format!(
                "NrcCache: provider/context/contract ready | provider='{}' \
                 maxInference={} maxTraining={} | {shape} holdout={} train={}/{} | frame stages \
                 A-D deferred: dx12NrcFrame returns false (no kernels, no caller textures)",
                self.provider
                    .as_ref()
                    .map_or("(unknown)", |provider| provider.name.as_str()),
                self.capacity_inference,
                self.capacity_training,
                self.config.holdout_samples,
                self.config.train_samples,
                self.config.train_every
            )
        } else if let Some(reason) = &self.disabled {
            format!("NrcCache: disabled: {reason}")
        } else if let Some(error) = &self.create_error {
            format!("NrcCache: context create failed: {error}")
        } else if let Some(error) = &self.load_error {
            format!("NrcCache: unavailable: {error}")
        } else if let Some(prewarm) = &self.prewarm {
            format!(
                "NrcCache: context compiling on a worker thread ({:.1} s elapsed, capacity \
                 prediction={} training={}; the first create in a process can take ~20 s)",
                prewarm.started.elapsed().as_secs_f64(),
                prewarm.capacity_inference,
                prewarm.capacity_training
            )
        } else if let Some(context) = &self.context {
            format!(
                "NrcCache: context ready, buffers pending (maxInference={} maxTraining={})",
                context.max_inference_samples, context.max_training_samples
            )
        } else if self.library.is_some() {
            format!(
                "NrcCache: runtime loaded; no context (enabled={} resDiv={} train={})",
                u8::from(self.config.enabled),
                self.config.res_div,
                self.config.train_samples
            )
        } else {
            format!(
                "NrcCache: not initialized (enabled={} resDiv={} train={}; no context, no buffers)",
                u8::from(self.config.enabled),
                self.config.res_div,
                self.config.train_samples
            )
        };
        if let Some(synthetic) = &self.last_synthetic {
            line.push_str(" | last synthetic probe: ");
            line.push_str(synthetic);
        }
        line
    }

    /// Record the synthetic probe's provider/summary (the probe is not the live context).
    pub fn record_synthetic_probe(&mut self, summary: &NrcProbeSummary) {
        self.provider = summary.provider.clone();
        self.last_synthetic = Some(summary.summary_line());
    }

    /// Release the context and the provider buffers.
    ///
    /// The caller must have waited for the GPU to be idle first: the frozen host destroys the
    /// context only at device recreation / stage teardown (`nrc_gi.cpp:2139-2151`). The runtime
    /// DLLs stay loaded on purpose (`PORTING-MANIFEST-ffx.md` §8).
    pub fn shutdown(&mut self) {
        // A worker create that already finished may still hold a context: never leak it when the
        // result is one channel read away.
        if let Some(prewarm) = self.prewarm.take() {
            if prewarm.handle.is_finished() {
                let _ = prewarm.handle.join();
                if let Ok(Ok(SendContext(mut context))) = prewarm.rx.try_recv() {
                    self.destroy_context(&mut context);
                }
            } else {
                evidence(
                    "[dx12-nrc-gi] shutdown while the context worker is still creating the \
                     context: the worker keeps its own device reference and its result is discarded",
                );
            }
        }
        if let Some(mut context) = self.context.take() {
            self.destroy_context(&mut context);
        }
        self.buffers = None;
        self.provider = None;
        self.render = None;
        self.grid = None;
        self.capacity_inference = 0;
        self.capacity_training = 0;
        self.create_error = None;
        evidence("[dx12-nrc-gi] context destroyed (runtime DLL intentionally stays loaded)");
    }

    fn destroy_context(&self, context: &mut RadianceCacheContext) {
        if let Some(library) = &self.library {
            library.destroy_radiance_cache_context(context);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Synthetic context + contract + one inference probe
// ---------------------------------------------------------------------------------------------

/// Arbitrary, CPU-cheap inference capacity for the probe. A multiple of 128 so the provider's
/// `nrcRoundUp128` capacity equals it exactly; `3 * N` words is ~12x the old stride-1 write law
/// (`2 + max(32, N/4)` words = 4,098 at this scale), which is what makes the readback decisive.
pub const PROBE_MAX_INFERENCE_SAMPLES: u32 = 16_384;
/// Training capacity for the probe: the frozen default `trainSamples` (no TRAINING dispatch).
pub const PROBE_MAX_TRAINING_SAMPLES: u32 = 2_048;

/// `predictionOutputs` documented region sentinel: any word still equal to it after the dispatch
/// was not written by the provider.
pub const OUTPUT_SENTINEL: u32 = 0xDEAD_BEEF;
/// Guard-region pattern: a word past the documented region that changes is an out-of-bounds write.
pub const GUARD_PATTERN: u32 = 0xA5A5_A5A5;

/// The CPU mirror of the 44 B input record (see [`crate::contract`]). Used to seed the synthetic
/// probe through a cheap memcpy path; the live path writes the same bytes from HLSL.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NrcInputRecord {
    pub position: [f32; 3],
    pub normal: [f32; 2],
    pub view_dir: [f32; 2],
    pub albedo: [f32; 3],
    pub roughness: f32,
}

/// The CPU mirror of the 12 B output record.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NrcOutputRecord {
    pub radiance: [f32; 3],
}

/// One output-buffer analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
struct OutputAnalysis {
    documented_words: u64,
    written_words: u64,
    first_word: u64,
    last_word: u64,
    contiguous: bool,
    sentinel_words: u64,
    guard_dirty_words: u64,
    finite_words: u64,
    non_finite_words: u64,
    min: f32,
    max: f32,
}

impl OutputAnalysis {
    fn analyse(words: &[u32], documented_bytes: u64) -> Self {
        let documented_words = documented_bytes / 4;
        let mut analysis = Self {
            documented_words,
            written_words: 0,
            first_word: u64::MAX,
            last_word: 0,
            contiguous: false,
            sentinel_words: 0,
            guard_dirty_words: 0,
            finite_words: 0,
            non_finite_words: 0,
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
        };
        for (index, word) in words.iter().enumerate() {
            let index = index as u64;
            if index < documented_words {
                if *word == OUTPUT_SENTINEL {
                    analysis.sentinel_words += 1;
                } else {
                    analysis.written_words += 1;
                    analysis.first_word = analysis.first_word.min(index);
                    analysis.last_word = index;
                }
                let value = f32::from_bits(*word);
                if value.is_finite() {
                    analysis.finite_words += 1;
                    analysis.min = analysis.min.min(value);
                    analysis.max = analysis.max.max(value);
                } else {
                    analysis.non_finite_words += 1;
                }
            } else if *word != GUARD_PATTERN {
                analysis.guard_dirty_words += 1;
            }
        }
        if analysis.written_words == 0 {
            analysis.first_word = 0;
        }
        analysis.contiguous = analysis.written_words > 0
            && analysis.last_word + 1 - analysis.first_word == analysis.written_words;
        if !analysis.max.is_finite() {
            analysis.min = 0.0;
            analysis.max = 0.0;
        }
        analysis
    }
}

/// Result of [`run_synthetic_probe`].
#[derive(Debug, Clone)]
pub struct NrcProbeSummary {
    pub adapter: String,
    pub provider: Option<ProviderVersion>,
    pub versions: Vec<VersionInfo>,
    pub max_inference_samples: u32,
    pub max_training_samples: u32,
    pub create_flags: u32,
    pub documented_words: u64,
    pub written_words: u64,
    pub first_word: u64,
    pub last_word: u64,
    pub contiguous: bool,
    pub sentinel_words: u64,
    pub guard_dirty_words: u64,
    pub diff_words: u64,
    pub counters_before: [u32; 2],
    pub counters_after: [u32; 2],
    pub finite_words: u64,
    pub non_finite_words: u64,
    pub min: f32,
    pub max: f32,
    pub device_removed: u32,
    pub debug_layer: bool,
    pub validation_errors: usize,
    pub context_millis: f64,
    pub dispatch_millis: f64,
    pub millis: f64,
}

impl NrcProbeSummary {
    /// PASS means: the provider wrote exactly the documented `3 * N` words, contiguously, without
    /// touching the guard region, deterministically across two identical dispatches, every value
    /// finite, the counters untouched, and no device removal or validation error.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.documented_words > 0
            && self.written_words == self.documented_words
            && self.contiguous
            && self.sentinel_words == 0
            && self.guard_dirty_words == 0
            && self.diff_words == 0
            && self.non_finite_words == 0
            && self.counters_after == self.counters_before
            && self.device_removed == 0
            && (self.validation_errors == 0 || !self.debug_layer)
    }

    /// One-line PASS/WEAK summary for `dll-diag.log`.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "{} adapter='{}' provider='{}' capacity(inference={} training={}) flags=0x{:x} \
             write{{words={}/{} first={} last={} contiguous={} sentinel={} guardDirty={}}} \
             determinism{{diffWords={}}} counters{{before=[{},{}] after=[{},{}]}} \
             values{{finite={} nonFinite={} min={:.6} max={:.6}}} deviceRemoved=0x{:08X} \
             debugLayer={} validationErrors={} ({:.1} ms, context {:.1} ms, dispatch {:.2} ms)",
            if self.passed() { "PASS" } else { "WEAK" },
            self.adapter,
            self.provider
                .as_ref()
                .map_or("(unknown)", |provider| provider.name.as_str()),
            self.max_inference_samples,
            self.max_training_samples,
            self.create_flags,
            self.written_words,
            self.documented_words,
            self.first_word,
            self.last_word,
            u8::from(self.contiguous),
            self.sentinel_words,
            self.guard_dirty_words,
            self.diff_words,
            self.counters_before[0],
            self.counters_before[1],
            self.counters_after[0],
            self.counters_after[1],
            self.finite_words,
            self.non_finite_words,
            self.min,
            self.max,
            self.device_removed,
            u8::from(self.debug_layer),
            self.validation_errors,
            self.millis,
            self.context_millis,
            self.dispatch_millis
        )
    }
}

/// Destroys the probe context on every exit path, after draining the device.
struct ContextGuard<'a> {
    device: &'a Device,
    library: &'a FfxLibrary,
    context: Option<RadianceCacheContext>,
}

impl Drop for ContextGuard<'_> {
    fn drop(&mut self) {
        let _ = self.device.wait_idle(Some(Duration::from_secs(120)));
        if let Some(mut context) = self.context.take() {
            self.library.destroy_radiance_cache_context(&mut context);
        }
    }
}

/// The probe's command objects and resources.
///
/// **Ordering hazard (`fsr_radiance_cache.cpp:894-901`):** every D3D12 object and every upload is
/// created *before* the first `ffxCreateContext` for this effect. Creating a new command list after
/// the radiance-cache provider has been initialised made `Close()` return `E_INVALIDARG` on the
/// frozen host, while the same submission code worked before the create.
struct ProbeScene {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    buffers: NrcBuffers,
    staging_prediction_inputs: ID3D12Resource,
    staging_train_inputs: ID3D12Resource,
    staging_train_targets: ID3D12Resource,
    staging_prediction_outputs: ID3D12Resource,
    staging_counters: ID3D12Resource,
    readback_prediction_outputs: ID3D12Resource,
    readback_counters: ID3D12Resource,
    staging_pointers: [*mut u8; 5],
    prediction_output_state: D3D12_RESOURCE_STATES,
    counters_state: D3D12_RESOURCE_STATES,
}

impl ProbeScene {
    fn create(device: &Device, buffers: NrcBuffers) -> Result<Self, FfxError> {
        let raw_device = device.raw_device();
        // SAFETY: POD command objects; the allocator is reset only after its list's fence has
        // completed (see `submit_and_wait`), and the list is created before any ffx context.
        let allocator: ID3D12CommandAllocator = unsafe {
            raw_device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| FfxError::Hresult {
                    call: "NRC probe CreateCommandAllocator",
                    code: error.code().0 as u32,
                })?
        };
        // SAFETY: as above; `None` means "no initial PSO".
        let list: ID3D12GraphicsCommandList = unsafe {
            raw_device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|error| FfxError::Hresult {
                    call: "NRC probe CreateCommandList",
                    code: error.code().0 as u32,
                })?
        };

        let create_staging =
            |contract: &BufferContract| -> Result<(*mut u8, ID3D12Resource), FfxError> {
                let resource = create_buffer(
                    device,
                    contract.alloc_bytes(),
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    D3D12_RESOURCE_FLAG_NONE,
                )?;
                let pointer = map_range(&resource, contract.alloc_bytes())?;
                Ok((pointer, resource))
            };
        // Staging order matches `staging_pointers` below: inputs, train inputs, train targets,
        // outputs, counters.
        let (pointer_prediction_inputs, staging_prediction_inputs) =
            create_staging(buffers.prediction_inputs.contract())?;
        let (pointer_train_inputs, staging_train_inputs) =
            create_staging(buffers.train_inputs.contract())?;
        let (pointer_train_targets, staging_train_targets) =
            create_staging(buffers.train_targets.contract())?;
        let (pointer_prediction_outputs, staging_prediction_outputs) =
            create_staging(buffers.prediction_outputs.contract())?;
        let (pointer_counters, staging_counters) =
            create_staging(buffers.sample_counters.contract())?;

        let readback_prediction_outputs = create_buffer(
            device,
            buffers.prediction_outputs.contract().alloc_bytes(),
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let readback_counters = create_buffer(
            device,
            buffers.sample_counters.contract().alloc_bytes(),
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        Ok(Self {
            allocator,
            list,
            buffers,
            staging_prediction_inputs,
            staging_train_inputs,
            staging_train_targets,
            staging_prediction_outputs,
            staging_counters,
            readback_prediction_outputs,
            readback_counters,
            staging_pointers: [
                pointer_prediction_inputs,
                pointer_train_inputs,
                pointer_train_targets,
                pointer_prediction_outputs,
                pointer_counters,
            ],
            prediction_output_state: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            counters_state: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        })
    }

    /// Fill the staging buffers with the synthetic inputs, upload them, and wait.
    ///
    /// Must run before the context create (see [`ProbeScene`]).
    fn upload_initial_state(&mut self, device: &Device) -> Result<(), FfxError> {
        let input = NrcInputRecord {
            position: [0.5, 0.5, 0.5],
            // Normalised polar coordinates: +Z is the pole (theta_enc = 0), like the frozen probe.
            normal: [0.0, 0.5],
            view_dir: [0.0, 0.5],
            albedo: [0.18, 0.18, 0.18],
            roughness: 0.5,
        };
        let target = NrcOutputRecord {
            radiance: [0.25, 0.5, 0.75],
        };
        let contracts = [
            self.buffers.prediction_inputs.contract(),
            self.buffers.train_inputs.contract(),
            self.buffers.train_targets.contract(),
            self.buffers.prediction_outputs.contract(),
            self.buffers.sample_counters.contract(),
        ];
        // Guard region first (so it is the pattern the readback compares against), then the
        // documented records.
        for (index, contract) in contracts.iter().enumerate() {
            // SAFETY: every staging mapping is exactly `alloc_bytes` long and lives as long as the
            // scene; `documented_bytes <= alloc_bytes` by the contract invariant.
            unsafe {
                write_guard(
                    self.staging_pointers[index],
                    contract.documented_bytes(),
                    contract.alloc_bytes(),
                );
            }
        }
        // SAFETY: as above; each documented region is a multiple of its record size.
        unsafe {
            write_records(
                self.staging_pointers[0],
                contracts[0].documented_bytes(),
                input,
            );
            write_records(
                self.staging_pointers[1],
                contracts[1].documented_bytes(),
                input,
            );
            write_records(
                self.staging_pointers[2],
                contracts[2].documented_bytes(),
                target,
            );
            write_sentinel(self.staging_pointers[3], contracts[3].documented_bytes());
            write_counters(
                self.staging_pointers[4],
                contracts[4].alloc_bytes(),
                self.buffers.capacity_inference,
            );
        }

        let list = &self.list;
        let copies: [(&ID3D12Resource, &ID3D12Resource, u64); 5] = [
            (
                self.buffers.prediction_inputs.raw(),
                &self.staging_prediction_inputs,
                contracts[0].alloc_bytes(),
            ),
            (
                self.buffers.prediction_outputs.raw(),
                &self.staging_prediction_outputs,
                contracts[3].alloc_bytes(),
            ),
            (
                self.buffers.train_inputs.raw(),
                &self.staging_train_inputs,
                contracts[1].alloc_bytes(),
            ),
            (
                self.buffers.train_targets.raw(),
                &self.staging_train_targets,
                contracts[2].alloc_bytes(),
            ),
            (
                self.buffers.sample_counters.raw(),
                &self.staging_counters,
                contracts[4].alloc_bytes(),
            ),
        ];
        for (destination, source, bytes) in copies {
            record_transition(
                list,
                destination,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // SAFETY: both resources are live; the destination is in COPY_DEST and the size is the
            // contract allocation. No UAV work is in flight yet (this is the first submission).
            unsafe { list.CopyBufferRegion(destination, 0, source, 0, bytes) };
            record_transition(
                list,
                destination,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }
        submit_and_wait(device, &self.allocator, list, "NRC probe upload")
    }

    /// One inference round: re-seed the output sentinel + counters, dispatch, copy both back.
    fn dispatch_round(
        &mut self,
        device: &Device,
        library: &FfxLibrary,
        context: &RadianceCacheContext,
    ) -> Result<(Vec<u32>, [u32; 4], f64), FfxError> {
        let list = &self.list;
        let prediction_bytes = self.buffers.prediction_outputs.contract().alloc_bytes();
        let counter_bytes = self.buffers.sample_counters.contract().alloc_bytes();
        // Reset the output region to the sentinel and the counters to [N, 0] through the same copy
        // path the frozen probe used, so a second dispatch starts from an identical state.
        {
            let destination = self.buffers.prediction_outputs.raw();
            record_transition(
                list,
                destination,
                self.prediction_output_state,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // SAFETY: the destination is in COPY_DEST, the staging buffer is live and in
            // GENERIC_READ; `prediction_bytes` is the contract allocation.
            unsafe {
                list.CopyBufferRegion(
                    destination,
                    0,
                    &self.staging_prediction_outputs,
                    0,
                    prediction_bytes,
                )
            };
            record_transition(
                list,
                destination,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            self.prediction_output_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        }
        {
            let destination = self.buffers.sample_counters.raw();
            record_transition(
                list,
                destination,
                self.counters_state,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            // SAFETY: as above; the counter contract allocation is 256 B.
            unsafe {
                list.CopyBufferRegion(destination, 0, &self.staging_counters, 0, counter_bytes)
            };
            record_transition(
                list,
                destination,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            self.counters_state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        }

        let ffx = self.buffers.ffx();
        let desc = DispatchDescRadianceCache {
            header: FfxApiHeader {
                r#type: FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE,
                next: ptr::null_mut(),
            },
            command_list: Interface::as_raw(list),
            prediction_inputs: ffx.prediction_inputs,
            prediction_outputs: ffx.prediction_outputs,
            train_inputs: ffx.train_inputs,
            train_targets: ffx.train_targets,
            sample_counters: ffx.sample_counters,
            // INFERENCE only. The counters are managed by the app (the frozen A–D loop clears them
            // with its own kernel so a readback shows exactly this frame's emission); the CLEAR_*
            // dispatch flags would zero them after the dispatch and hide that evidence.
            flags: FFX_RADIANCE_CACHE_DISPATCH_INFERENCE,
            overrides: RadianceCacheOverrides {
                learning_rate: 0.0,
                weight_smoothing: 0.0,
            },
        };
        let started = Instant::now();
        // SAFETY: `library` owns the resolved `ffxDispatch`, `context` is the live context from
        // this library, and `desc` (with its contract-bound resource records) outlives the call.
        // The shim turns a provider fault into `DispatchCrashed`.
        let outcome = unsafe {
            guarded::dispatch_guarded(library, context.raw(), &desc.header as *const FfxApiHeader)
        };
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        outcome?;

        // A UAV write followed by CopyBufferRegion needs a UAV barrier: without it the readback
        // races the shader and some words come back stale (the frozen "non-determinism").
        record_uav_barrier(list, self.buffers.prediction_outputs.raw());
        record_transition(
            list,
            self.buffers.prediction_outputs.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        self.prediction_output_state = D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: the source is in COPY_SOURCE, the readback resource in COPY_DEST and live.
        unsafe {
            list.CopyBufferRegion(
                &self.readback_prediction_outputs,
                0,
                self.buffers.prediction_outputs.raw(),
                0,
                prediction_bytes,
            );
        }
        record_transition(
            list,
            self.buffers.sample_counters.raw(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        self.counters_state = D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: as above; the counter copy is the contract allocation.
        unsafe {
            list.CopyBufferRegion(
                &self.readback_counters,
                0,
                self.buffers.sample_counters.raw(),
                0,
                counter_bytes,
            );
        }
        submit_and_wait(device, &self.allocator, list, "NRC probe dispatch+readback")?;

        let mut words = vec![0u32; (prediction_bytes / 4) as usize];
        copy_out(
            &self.readback_prediction_outputs,
            prediction_bytes,
            &mut words,
        )?;
        let mut counters = [0u32; 4];
        copy_out(&self.readback_counters, counter_bytes, &mut counters)?;
        Ok((words, counters, millis))
    }
}

/// Run the whole synthetic probe on `device`.
///
/// This is the W5 NRC gate as far as it can be measured without stages A–D: the signed provider and
/// loader loaded side by side, `ffxQuery(GetVersions)`, a **real** `FFX_RADIANCECACHE_VERSION`
/// context (create flags 0, heap-owned descriptors), the documented 44/12/4 buffer contract bound
/// to five provider buffers, one inference dispatch through the SEH guard (twice, for determinism),
/// and a readback of the predicted radiance, the guard region and the counters. The context is
/// destroyed and the device drained before returning.
pub fn run_synthetic_probe(device: &Device) -> Result<NrcProbeSummary, FfxError> {
    let started = Instant::now();
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-nrc] synthetic probe begin: adapter='{adapter}' inferenceCapacity={} \
         trainingCapacity={} debug_layer={} dred={}",
        PROBE_MAX_INFERENCE_SAMPLES,
        PROBE_MAX_TRAINING_SAMPLES,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));

    let library = FfxLibrary::load_radiancecache()?;
    if let Err(error) = library.configure_global_debug(FFX_API_EFFECT_ID_RADIANCECACHE) {
        evidence(format!("[dx12-nrc] global debug configure failed: {error}"));
    }
    let versions = library.query_versions_for(
        FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE,
        device.raw_device(),
    )?;
    if versions.is_empty() {
        evidence("[dx12-nrc] no radiance-cache versions reported for this device");
    } else {
        evidence(format!(
            "[dx12-nrc] available radiance-cache versions ({}): {}",
            versions.len(),
            versions_text(&versions)
        ));
    }

    // Every buffer and the command objects exist before the context (see ProbeScene).
    let capacity_inference = round_up_128(PROBE_MAX_INFERENCE_SAMPLES).max(128);
    let capacity_training = round_up_128(PROBE_MAX_TRAINING_SAMPLES).max(128);
    let buffers = NrcBuffers::create(device.raw_device(), capacity_inference, capacity_training)?;
    let mut scene = ProbeScene::create(device, buffers)?;
    scene.upload_initial_state(device)?;

    let context_started = Instant::now();
    let context = library.create_radiance_cache_context(
        device.raw_device(),
        capacity_inference,
        capacity_training,
        0,
    )?;
    let context_millis = context_started.elapsed().as_secs_f64() * 1000.0;
    if context.flags != 0 {
        return Err(FfxError::Argument {
            message: format!(
                "NRC probe created a context with flags 0x{:x}; the port must not force WMMA",
                context.flags
            ),
        });
    }
    let provider = match library.provider_version(context.raw()) {
        Ok(provider) if provider.id != 0 => {
            evidence(format!(
                "[dx12-nrc] provider='{}' id={} (GetProviderVersion)",
                provider.name,
                provider_id_text(provider.id)
            ));
            Some(provider)
        }
        _ => match versions.first() {
            Some(version) => {
                evidence(format!(
                    "[dx12-nrc] provider version from ffxQuery(GetVersions): '{}' id={} \
                     (GetProviderVersion returned no data, like the frozen host)",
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
    let guard = ContextGuard {
        device,
        library: &library,
        context: Some(context),
    };

    let (run0, counters0, dispatch_millis) = scene.dispatch_round(
        device,
        &library,
        guard.context.as_ref().expect("probe context"),
    )?;
    let (run1, counters1, _) = scene.dispatch_round(
        device,
        &library,
        guard.context.as_ref().expect("probe context"),
    )?;
    if counters0 != counters1 {
        evidence(format!(
            "[dx12-nrc] warning: the two identical dispatches left different counters {:?} vs {:?}",
            counters0, counters1
        ));
    }
    let documented_words = scene
        .buffers
        .prediction_outputs
        .contract()
        .documented_bytes();
    let analysis = OutputAnalysis::analyse(&run0, documented_words);
    let diff_words = run0
        .iter()
        .zip(&run1)
        .filter(|(first, second)| first != second)
        .count() as u64;
    let counters_before = [capacity_inference, 0];
    let counters_after = [counters0[0], counters0[1]];
    evidence(format!(
        "[dx12-nrc] readback: predictionOutputs words changed vs sentinel(0x{OUTPUT_SENTINEL:08x}): \
         {} / {} (first={} last={} contiguous={})",
        analysis.written_words,
        analysis.documented_words,
        analysis.first_word,
        analysis.last_word,
        u8::from(analysis.contiguous)
    ));
    let old_law = 2.0 + f64::from((capacity_inference / 4).max(32));
    evidence(format!(
        "[dx12-nrc] readback: word-count law -> measured={}, documented 3 x N={}, old stride-1 \
         law={:.0}",
        analysis.written_words, analysis.documented_words, old_law
    ));
    evidence(format!(
        "[dx12-nrc] readback: guard region (beyond {documented_words} B): dirty words={} ({})",
        analysis.guard_dirty_words,
        if analysis.guard_dirty_words == 0 {
            "no out-of-bounds write"
        } else {
            "OUT-OF-BOUNDS WRITE"
        }
    ));
    evidence(format!(
        "[dx12-nrc] readback: values finite={} nonFinite={} min={:.6} max={:.6}; \
         sampleCounters before=[{},{}] after=[{},{}]",
        analysis.finite_words,
        analysis.non_finite_words,
        analysis.min,
        analysis.max,
        counters_before[0],
        counters_before[1],
        counters_after[0],
        counters_after[1]
    ));

    // Drain, destroy the context, then measure the device/validation state the run left behind.
    let _ = device.wait_idle(Some(Duration::from_secs(120)));
    drop(guard);
    let removed = device.removed_reason();
    let (debug_layer, validation_errors) = probe_validation_state(device);
    let summary = NrcProbeSummary {
        adapter,
        provider,
        versions,
        max_inference_samples: capacity_inference,
        max_training_samples: capacity_training,
        create_flags: 0,
        documented_words: analysis.documented_words,
        written_words: analysis.written_words,
        first_word: analysis.first_word,
        last_word: analysis.last_word,
        contiguous: analysis.contiguous,
        sentinel_words: analysis.sentinel_words,
        guard_dirty_words: analysis.guard_dirty_words,
        diff_words,
        counters_before,
        counters_after,
        finite_words: analysis.finite_words,
        non_finite_words: analysis.non_finite_words,
        min: analysis.min,
        max: analysis.max,
        device_removed: removed,
        debug_layer,
        validation_errors,
        context_millis,
        dispatch_millis,
        millis: started.elapsed().as_secs_f64() * 1000.0,
    };
    evidence(format!(
        "[dx12-nrc] synthetic probe: {}",
        summary.summary_line()
    ));
    Ok(summary)
}

// ---------------------------------------------------------------------------------------------
// Staging fill helpers (the mapped regions are exactly `alloc_bytes` long)
// ---------------------------------------------------------------------------------------------

/// # Safety
///
/// `pointer` must be a live mapping of `alloc_bytes` bytes and `documented_bytes <= alloc_bytes`.
unsafe fn write_guard(pointer: *mut u8, documented_bytes: u64, alloc_bytes: u64) {
    let first = (documented_bytes / 4) as usize;
    let last = (alloc_bytes / 4) as usize;
    let words = pointer.cast::<u32>();
    for index in first..last {
        // SAFETY: the caller guarantees the mapping covers `last` words.
        unsafe { std::ptr::write_unaligned(words.add(index), GUARD_PATTERN) };
    }
}

/// # Safety
///
/// `pointer` must be a live mapping of at least `documented_bytes`; the record size must divide it.
unsafe fn write_records<T: Copy>(pointer: *mut u8, documented_bytes: u64, record: T) {
    let size = std::mem::size_of::<T>();
    debug_assert_ne!(size, 0);
    debug_assert_eq!(documented_bytes as usize % size, 0);
    let mut offset = 0usize;
    while offset < documented_bytes as usize {
        // SAFETY: the caller guarantees the mapping length; the offset stays inside it.
        unsafe {
            std::ptr::write_unaligned(pointer.add(offset).cast::<T>(), record);
        }
        offset += size;
    }
}

/// # Safety
///
/// `pointer` must be a live mapping of at least `documented_bytes`.
unsafe fn write_sentinel(pointer: *mut u8, documented_bytes: u64) {
    let words = pointer.cast::<u32>();
    for index in 0..(documented_bytes / 4) as usize {
        // SAFETY: the caller guarantees the mapping covers the documented words.
        unsafe { std::ptr::write_unaligned(words.add(index), OUTPUT_SENTINEL) };
    }
}

/// Zero the whole counter allocation, then write `[inference, 0]`.
///
/// # Safety
///
/// `pointer` must be a live mapping of `alloc_bytes`.
unsafe fn write_counters(pointer: *mut u8, alloc_bytes: u64, inference: u32) {
    let words = pointer.cast::<u32>();
    for index in 0..(alloc_bytes / 4) as usize {
        // SAFETY: the caller guarantees the mapping covers the allocation.
        unsafe { std::ptr::write_unaligned(words.add(index), 0) };
    }
    // SAFETY: the mapping is at least two words long (the counter contract allocation is 256 B).
    unsafe {
        std::ptr::write_unaligned(words, inference);
        std::ptr::write_unaligned(words.add(1), 0);
    }
}

// ---------------------------------------------------------------------------------------------
// D3D12 helpers (probe-only)
// ---------------------------------------------------------------------------------------------

fn create_buffer(
    device: &Device,
    size: u64,
    heap_type: D3D12_HEAP_TYPE,
    initial_state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource, FfxError> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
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
        Flags: flags,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: heap/desc are POD and outlive the call; D3D12 returns one owned reference.
    unsafe {
        device
            .raw_device()
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                initial_state,
                None,
                &mut resource,
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC probe CreateCommittedResource",
                code: error.code().0 as u32,
            })?;
    }
    resource.ok_or(FfxError::Argument {
        message: "NRC probe: CreateCommittedResource returned no resource".to_owned(),
    })
}

/// Persistently map a staging buffer and return its CPU pointer.
fn map_range(resource: &ID3D12Resource, bytes: u64) -> Result<*mut u8, FfxError> {
    let mut mapped: *mut c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: bytes as usize,
    };
    // SAFETY: the resource is an UPLOAD/READBACK resource that lives as long as the scene; the
    // range is its exact allocation (rows are not applicable to buffers).
    unsafe {
        resource
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mapped as *mut _),
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC probe Map staging",
                code: error.code().0 as u32,
            })?;
    }
    if mapped.is_null() {
        return Err(FfxError::Argument {
            message: "NRC probe: Map returned null".to_owned(),
        });
    }
    Ok(mapped.cast::<u8>())
}

/// Copy `bytes` out of a READBACK resource into `out` (`min` of the two lengths).
fn copy_out(resource: &ID3D12Resource, bytes: u64, out: &mut [u32]) -> Result<(), FfxError> {
    let mut mapped: *mut c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: bytes as usize,
    };
    // SAFETY: the resource is a READBACK resource whose copy completed (fence waited); the range is
    // its exact allocation.
    unsafe {
        resource
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mapped as *mut _),
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC probe Map readback",
                code: error.code().0 as u32,
            })?;
    }
    if mapped.is_null() {
        return Err(FfxError::Argument {
            message: "NRC probe: readback Map returned null".to_owned(),
        });
    }
    let count = ((bytes / 4) as usize).min(out.len());
    // SAFETY: the mapping is `bytes` long and the destination holds at least `count` words.
    unsafe { std::ptr::copy_nonoverlapping(mapped.cast::<u32>(), out.as_mut_ptr(), count) };
    // SAFETY: no read happens after this call.
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        resource.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }
    Ok(())
}

fn submit_and_wait(
    device: &Device,
    allocator: &ID3D12CommandAllocator,
    list: &ID3D12GraphicsCommandList,
    what: &'static str,
) -> Result<(), FfxError> {
    // SAFETY: the list is open and was recorded against `allocator`; the interface copy only
    // extends its lifetime across the call.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{
        NRC_COUNTER_ELEMENTS, NRC_COUNTER_RECORD_BYTES, NRC_INPUT_RECORD_BYTES,
        NRC_OUTPUT_RECORD_BYTES,
    };

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-6,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn the_config_defaults_match_the_frozen_host() {
        let config = NrcConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.res_div, 2);
        assert_eq!(config.train_samples, 2048);
        assert_eq!(config.train_every, 1);
        assert_eq!(config.holdout_samples, 256);
        assert_eq!(config.holdout_epoch, 96);
        assert_eq!(config.debug_view, 0);
        assert_close(config.roughness, 0.9);
        assert_close(config.albedo, 0.6);
        assert_close(config.gain, 1.0);
        assert_close(config.gi_fraction, 0.35);
        assert_close(config.gi_mask_depth, 0.06);
        assert_close(config.gi_mask_normal, 0.75);
        assert_close(config.display_gamma, 2.2);
        assert_close(config.albedo_prior, 0.45);
        assert_close(config.max_radiance, 10.0);
        assert_close(config.max_ray_dist, 128.0);
        assert_close(config.normal_offset, 0.05);
        assert_close(config.sun_strength, 3.0);
        assert_close(config.sky_strength, 0.9);
        assert_close(config.learning_rate, 0.002);
        assert_eq!(config.lr_half_life, 0);
        assert_close(config.lr_floor, 0.05);
        assert_close(config.bbox_snap_blocks, 64.0);
        assert_close(config.reset_bbox_norm, 0.05);
        assert_close(config.reset_camera_blocks, 16.0);
        assert_close(config.reset_sun_deg, 5.0);
        assert_eq!(config.reset_cooldown, 30);
    }

    #[test]
    fn the_config_clamps_like_nrc_gi_configure() {
        let clamped = NrcConfig {
            res_div: 0,
            train_every: 0,
            holdout_epoch: 0,
            learning_rate: -1.0,
            lr_floor: 4.0,
            bbox_snap_blocks: -2.0,
            reset_bbox_norm: 2.0,
            reset_camera_blocks: -1.0,
            reset_sun_deg: 400.0,
            debug_view: 99,
            gain: -3.0,
            gi_fraction: 3.0,
            gi_mask_depth: 0.0,
            gi_mask_normal: 2.0,
            display_gamma: 0.2,
            albedo_prior: 0.0,
            ..NrcConfig::default()
        }
        .clamped();
        assert_eq!(clamped.res_div, 1);
        assert_eq!(clamped.train_every, 1);
        assert_eq!(clamped.holdout_epoch, 1);
        assert_close(clamped.learning_rate, 0.0);
        assert_close(clamped.lr_floor, 1.0);
        assert_close(clamped.bbox_snap_blocks, 0.0);
        assert_close(clamped.reset_bbox_norm, 1.0);
        assert_close(clamped.reset_camera_blocks, 0.0);
        assert_close(clamped.reset_sun_deg, 180.0);
        assert_eq!(clamped.debug_view, 9);
        assert_close(clamped.gain, 0.0);
        assert_close(clamped.gi_fraction, 1.0);
        assert_close(clamped.gi_mask_depth, 1e-5);
        assert_close(clamped.gi_mask_normal, 0.999);
        assert_close(clamped.display_gamma, 1.0);
        assert_close(clamped.albedo_prior, 0.02);
    }

    #[test]
    fn the_jni_mapping_matches_the_frozen_argument_order() {
        let config = NrcConfig::from_jni(
            1, 2, 2048, 1, 256, 0, 1.0, 0.6, 0.9, 0.002, 0, 0.05, 64.0, 0.05, 16.0, 5.0, 30, 0.35,
            0.06, 0.75, 2.2, 0.45,
        );
        assert!(config.enabled);
        assert_eq!(config.res_div, 2);
        assert_eq!(config.train_samples, 2048);
        assert_eq!(config.train_every, 1);
        assert_eq!(config.holdout_samples, 256);
        assert_eq!(config.holdout_epoch, 96, "not in the JNI surface");
        assert_close(config.gain, 1.0);
        assert_close(config.albedo, 0.6);
        assert_close(config.roughness, 0.9);
        assert_close(config.learning_rate, 0.002);
        assert_eq!(config.lr_half_life, 0);
        assert_close(config.lr_floor, 0.05);
        assert_close(config.bbox_snap_blocks, 64.0);
        assert_close(config.reset_bbox_norm, 0.05);
        assert_close(config.reset_camera_blocks, 16.0);
        assert_close(config.reset_sun_deg, 5.0);
        assert_eq!(config.reset_cooldown, 30);
        assert_close(config.gi_fraction, 0.35);
        assert_close(config.gi_mask_depth, 0.06);
        assert_close(config.gi_mask_normal, 0.75);
        assert_close(config.display_gamma, 2.2);
        assert_close(config.albedo_prior, 0.45);
        // Negative ints become 0 and are then clamped, never wrapped by `as u32`.
        let negative = NrcConfig::from_jni(
            0, -2, -3, -4, -5, -6, -1.0, -1.0, -1.0, -1.0, -7, -1.0, -1.0, -1.0, -1.0, -1.0, -8,
            -1.0, -1.0, -1.0, -1.0, -1.0,
        )
        .clamped();
        assert!(!negative.enabled);
        assert_eq!(negative.res_div, 1);
        assert_eq!(negative.train_samples, 0);
        assert_eq!(negative.holdout_samples, 0);
        assert_eq!(negative.lr_half_life, 0);
        assert_eq!(negative.reset_cooldown, 0);
    }

    #[test]
    fn the_grid_and_capacity_planning_matches_the_frozen_engine() {
        // The frozen in-engine evidence (`dll-diag.log`): render 857x482, resDiv 2 ->
        // grid 429x241 = 103,389 samples, capacity prediction=260,864 training=2048.
        let config = NrcConfig::default();
        assert_eq!(plan_grid(857, 482, 2), (429, 241, 103_389));
        assert_eq!(plan_capacity(857, 482, &config), (260_864, 2_048));
        // 1280x720: 640x360 = 230,400; headroom 576,000 + 256 + 2048 = 578,304 (already 128-aligned).
        assert_eq!(plan_grid(1280, 720, 2), (640, 360, 230_400));
        assert_eq!(plan_capacity(1280, 720, &config), (578_304, 2_048));
        // A 1-pixel render still plans one cell.
        assert_eq!(plan_grid(1, 1, 2), (1, 1, 1));
        let plan = NrcPlan::new((1280, 720), &config);
        assert_eq!(plan.required_inference, 230_400 + 256 + 2_048);
        assert!(plan.fits());
        // A 4K render needs more records than a 720p context was created for.
        let big = NrcPlan::new((3840, 2160), &config);
        assert_eq!(big.grid, (1920, 1080));
        assert!(
            big.required_inference > plan.capacity_inference,
            "the capacity rejection path needs a render that does not fit"
        );
    }

    #[test]
    fn capacity_rounds_up_to_128_records_like_nrc_round_up_128() {
        assert_eq!(round_up_128(0), 0);
        assert_eq!(round_up_128(1), 128);
        assert_eq!(round_up_128(127), 128);
        assert_eq!(round_up_128(128), 128);
        assert_eq!(round_up_128(129), 256);
        assert_eq!(round_up_128(1000), 1_024);
        assert_eq!(round_up_128(2_048), 2_048);
    }

    #[test]
    fn the_cpu_record_mirrors_are_44_and_12_bytes() {
        assert_eq!(
            std::mem::size_of::<NrcInputRecord>(),
            NRC_INPUT_RECORD_BYTES as usize
        );
        assert_eq!(
            std::mem::size_of::<NrcOutputRecord>(),
            NRC_OUTPUT_RECORD_BYTES as usize
        );
        assert_eq!(NRC_COUNTER_RECORD_BYTES, 4);
        assert_eq!(NRC_COUNTER_ELEMENTS, 2);
        assert_eq!(
            std::mem::offset_of!(NrcInputRecord, normal),
            12,
            "record offsets must stay 0/12/20/28/40"
        );
        assert_eq!(std::mem::offset_of!(NrcInputRecord, view_dir), 20);
        assert_eq!(std::mem::offset_of!(NrcInputRecord, albedo), 28);
        assert_eq!(std::mem::offset_of!(NrcInputRecord, roughness), 40);
        assert_eq!(std::mem::offset_of!(NrcOutputRecord, radiance), 0);
    }

    #[test]
    fn the_output_analysis_detects_documented_guard_and_sentinel_words() {
        // Documented 2 records x 3 words = 24 B; the allocation adds one guard word of 4 B.
        let sentinel = OUTPUT_SENTINEL;
        let mut words = vec![sentinel; 6 + 1];
        for (index, value) in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0].into_iter().enumerate() {
            words[index] = value.to_bits();
        }
        words[6] = GUARD_PATTERN;
        let analysis = OutputAnalysis::analyse(&words, 24);
        assert_eq!(analysis.documented_words, 6);
        assert_eq!(analysis.written_words, 6);
        assert!(analysis.contiguous);
        assert_eq!(analysis.sentinel_words, 0);
        assert_eq!(analysis.guard_dirty_words, 0);
        assert_eq!(analysis.non_finite_words, 0);
        assert_eq!(analysis.finite_words, 6);
        assert_close(analysis.min, 1.0);
        assert_close(analysis.max, 6.0);

        // A stale sentinel, a dirty guard word and a non-finite value are all visible.
        let mut dirty = words.clone();
        dirty[0] = f32::INFINITY.to_bits();
        dirty[5] = sentinel;
        dirty[6] = 0;
        let analysis = OutputAnalysis::analyse(&dirty, 24);
        assert_eq!(analysis.written_words, 5);
        assert_eq!(analysis.sentinel_words, 1);
        assert_eq!(analysis.guard_dirty_words, 1);
        assert_eq!(analysis.non_finite_words, 1);
        assert_eq!(analysis.finite_words, 5);
        assert!(
            analysis.contiguous,
            "5 of 6 written words are still contiguous 0..4"
        );
    }

    #[test]
    fn a_fresh_runtime_never_claims_readiness() {
        let runtime = NrcRuntime::new();
        assert!(!runtime.is_ready());
        assert!(!runtime.is_context_ready());
        assert!(runtime.provider().is_none());
        assert!(runtime.render_size().is_none());
        assert!(!runtime.prewarm_pending());
        let status = runtime.status_text();
        assert!(status.starts_with("NrcCache: not initialized"), "{status}");
        assert!(!status.contains("ready"), "{status}");
        assert!(!status.contains("active"), "{status}");
        // A config push needs no device and must not create a context.
        let mut runtime = NrcRuntime::new();
        let config = NrcConfig {
            enabled: true,
            ..NrcConfig::default()
        };
        assert!(runtime.set_config(config));
        assert!(runtime.config().enabled);
        assert!(!runtime.is_ready());
        assert!(!runtime.is_context_ready());
        let status = runtime.status_text();
        assert!(status.starts_with("NrcCache: not initialized"), "{status}");
        assert!(!status.contains("ready"), "{status}");
    }

    #[test]
    fn set_config_detects_changes_and_learning_rate_restarts() {
        let mut runtime = NrcRuntime::new();
        let enabled = NrcConfig {
            enabled: true,
            ..NrcConfig::default()
        };
        assert!(runtime.set_config(enabled), "the first push always differs");
        assert!(
            !runtime.set_config(enabled),
            "an identical push is not a change"
        );
        let faster = NrcConfig {
            learning_rate: 0.01,
            ..enabled
        };
        assert!(runtime.set_config(faster));
        assert_close(runtime.config().learning_rate, 0.01);
        // A zero/negative learning rate means "keep the provider's own rate".
        let provider_rate = NrcConfig {
            learning_rate: 0.0,
            ..faster
        };
        assert!(runtime.set_config(provider_rate));
        assert_close(runtime.config().learning_rate, 0.0);
        let disabled = NrcConfig {
            enabled: false,
            ..provider_rate
        };
        assert!(runtime.set_config(disabled));
        assert!(!runtime.config().enabled);
    }

    #[test]
    fn the_probe_constants_are_multiples_of_128_and_scale_past_the_old_law() {
        assert_eq!(PROBE_MAX_INFERENCE_SAMPLES, 16_384);
        assert_eq!(round_up_128(PROBE_MAX_INFERENCE_SAMPLES), 16_384);
        assert_eq!(round_up_128(PROBE_MAX_TRAINING_SAMPLES), 2_048);
        // 3N words is ~12x the old stride-1 write law at this scale; the readback is decisive.
        let old_law = 2 + PROBE_MAX_INFERENCE_SAMPLES / 4;
        assert!(3 * PROBE_MAX_INFERENCE_SAMPLES >= 10 * old_law);
    }

    #[test]
    fn staging_writes_cover_the_guard_region_and_the_documented_records() {
        // A tiny CPU analogue of the probe staging: 2 x 44 B records + 64 B guard.
        let documented = NRC_INPUT_RECORD_BYTES as u64 * 2;
        let alloc = documented + 256;
        let mut bytes = vec![0u8; alloc as usize];
        let pointer = bytes.as_mut_ptr();
        // SAFETY: the Vec is `alloc` bytes long and outlives every write.
        unsafe {
            write_guard(pointer, documented, alloc);
            write_records(
                pointer,
                documented,
                NrcInputRecord {
                    position: [1.0, 2.0, 3.0],
                    normal: [4.0, 5.0],
                    view_dir: [6.0, 7.0],
                    albedo: [8.0, 9.0, 10.0],
                    roughness: 11.0,
                },
            );
        }
        // Every documented byte belongs to a record (the last record ends exactly at `documented`).
        assert_eq!(
            &bytes[documented as usize - 4..documented as usize],
            11.0f32.to_ne_bytes().as_slice()
        );
        for (index, byte) in bytes[documented as usize..].iter().enumerate() {
            assert_eq!(
                *byte,
                GUARD_PATTERN.to_ne_bytes()[index % 4],
                "guard byte {index} must be the guard pattern"
            );
        }
    }
}
