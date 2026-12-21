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
//! This module ports the **provider, context, config contract, worker prewarm, the 44/12/4 buffer
//! contract and the live stages A–D frame path** (`nrc_gi.cpp:1426-2106`) plus the synthetic
//! context/contract/inference/readback probe retained as the offscreen gate. The seven kernels are
//! the build-time `cs_6_5` artifacts from `renderer/crates/shaders/hlsl/nrc_gi.hlsl` (see
//! `renderer/docs/FFX.md` §8.7/§9.4).
//!
//! # Oracle parity notes
//!
//! * `native/src/nrc_gi_hlsl.h` — the shader text the frozen DLL compiles at runtime — is **stale**:
//!   it declares source SHA-256 `eba62f2b…`, while `native/shaders/nrc_gi.hlsl` and this crate's copy
//!   are `ba30a880…` (LF-normalised) and contain the 2026-12-11 unbounded-prediction guards. A/B
//!   parity therefore compares *statistics*, not shader bit-identity; the port follows the source,
//!   as `PORTING-MANIFEST-ffx.md` §8 requires, and never the generated header.
//! * The live path reproduces the frozen host's one-time provider-buffer promotion
//!   (`providerBuffersPromoted`, `nrc_gi.cpp:1899-1909`) and resets the cache when a learning-rate
//!   knob changes (`nrcGiConfigure`, `nrc_gi.cpp:902-920`).
//!
//! # Honesty rules
//!
//! * A context only counts as ready when `ffxCreateContext` returned OK **and** the handle is
//!   non-null **and** the five buffers were allocated and bound through
//!   [`crate::contract::BufferContract`].
//! * [`NrcRuntime::prewarm`] starts the worker and reports only "started"; it never waits. The frame
//!   path polls [`NrcRuntime::ensure`], which returns `Ok(false)` while the context is compiling.
//! * `dx12NrcFrame` records the A–D chain on the game command list. A recording or dispatch failure
//!   is still a hard `false` with one evidence line (Java latches NRC off), never a silent partial
//!   frame.
//! * The synthetic probe destroys its own context before returning, so it cannot leave the live
//!   runtime claiming to be ready.
//! * The create flags are **0**: no `TRY_FORCE_WMMA` (`nrc_gi.cpp:752`; the frozen smoke test
//!   showed the forced-WMMA create is a separate, riskier path and is not what ships).

#![allow(unsafe_code)] // D3D12 resources, the SEH-guarded dispatch and the offscreen GPU probe.

use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use redstone_diag::evidence;
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::{
    CommandSync, Device, GpuFormat, ResourceUse, Texture, TextureDescription, TextureUsage,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_BUFFER_UAV, D3D12_BUFFER_UAV_FLAGS,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_CPU_DESCRIPTOR_HANDLE,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_RANGE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATES, D3D12_ROOT_DESCRIPTOR, D3D12_ROOT_DESCRIPTOR_TABLE,
    D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_CBV,
    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
    D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_BYTECODE, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV, D3D12_TEX2D_UAV,
    D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_UAV_DIMENSION_BUFFER, D3D12_UAV_DIMENSION_TEXTURE2D,
    D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC_0,
    D3D12SerializeRootSignature, ID3D12CommandAllocator, ID3D12CommandList, ID3D12DescriptorHeap,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
    ID3D12RootSignature,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0, D3D12_ELEMENTS_LAYOUT_ARRAY,
    D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL, D3D12_RAYTRACING_GEOMETRY_DESC,
    D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
    D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
    D3D12_RAYTRACING_INSTANCE_DESC, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
    D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION_0,
    D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    ID3D12GraphicsCommandList4,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use crate::FfxError;
use crate::api::FfxApiMatrix4x4;
use crate::api::{
    self, DispatchDescRadianceCache, FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE,
    FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE, FFX_API_EFFECT_ID_RADIANCECACHE,
    FFX_RADIANCE_CACHE_DISPATCH_INFERENCE, FFX_RADIANCE_CACHE_DISPATCH_TRAINING,
    FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE, FFX_RADIANCE_CACHE_RESET, FFX_RADIANCECACHE_VERSION,
    FfxApiHeader, FfxApiResource, RadianceCacheOverrides,
};
use crate::barrier::record_global_uav_barrier;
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
    /// The frozen host's `providerBuffersPromoted` latch (`nrc_gi.cpp:1899-1909`): the five
    /// provider buffers are created in `COMMON` and promoted to `UNORDERED_ACCESS` once, on the
    /// first recorded frame, before any kernel or provider dispatch touches them.
    provider_promoted: bool,
    capacity_inference: u32,
    capacity_training: u32,
    render: Option<(u32, u32)>,
    grid: Option<(u32, u32)>,
    prewarm: Option<Prewarm>,
    last_synthetic: Option<String>,
    /// Live frame resources, one state per render size ever dispatched.
    ///
    /// Old sizes stay alive so a command list recorded before a resize can still reference them
    /// (the same rule as the RR live ring). The provider buffers are shared and capacity-sized.
    live: Vec<NrcLiveState>,
    /// Session-global live state: bounding box, reset/lr schedules, calibration constants.
    frame_state: NrcFrameState,
    /// The last completed diagnostic readback (non-blocking; updated one-to-two frames behind).
    diag: NrcDiag,
    /// Why the live frame path cannot run (missing build-time artifacts), latched once.
    live_error: Option<String>,
    live_frames: u64,
    last_frame_log: Option<String>,
    /// Whether the previous live frame was fed by the path-trace indirect bridge.
    /// A mode change forces a cache reset so hybrid-trained state never leaks into
    /// the bridged route (or the other way round).
    path_bridge_active: bool,
    /// Cumulative host-side pass counters for the live frame path (the closed-gate inference
    /// cadence and idle-skip experiments). Not part of the frozen 33-float JNI diagnostics.
    update_counters: NrcUpdateCounters,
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
            provider_promoted: false,
            capacity_inference: 0,
            capacity_training: 0,
            render: None,
            grid: None,
            prewarm: None,
            last_synthetic: None,
            live: Vec::new(),
            frame_state: NrcFrameState::default(),
            diag: NrcDiag::default(),
            live_error: None,
            live_frames: 0,
            last_frame_log: None,
            path_bridge_active: false,
            update_counters: NrcUpdateCounters::default(),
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
            .or(self.live_error.as_deref())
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
    /// change restarts the schedule and resets the cache in the frozen host (`nrc_gi.cpp:902-920`);
    /// the reset is scheduled here and fires on the next recorded frame through the explicit-reset
    /// branch of [`decide_reset`], exactly like the frozen `g.resetNext = true`.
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
            // The frozen host keeps the weights but declares a phase boundary: reset the cache and
            // restart the half-life clock, so "rate A for N frames, then rate B" is two clean,
            // comparable runs instead of one state shaped by both (`nrc_gi.cpp:895-920`).
            self.frame_state.reset_next = true;
            self.frame_state.train_steps = 0;
            evidence(
                "[dx12-nrc-gi] learning-rate knobs changed -> cache reset scheduled for the next \
                 frame, schedule restarted",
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
            // The live frame path records seven build-time DXIL kernels. A build without dxc.exe
            // has an empty artifact table; say so here instead of failing after Java allocated its
            // prediction/composite targets and marked the stage ready.
            if let Some(missing) = self.missing_artifact() {
                let message = format!(
                    "NRC live shader artifact '{missing}' is unavailable (the build ran without \
                     dxc.exe); the provider/contract are ready but the A-D frame path cannot run"
                );
                evidence(format!("[dx12-nrc-gi] {message}"));
                self.live_error = Some(message.clone());
                return Err(FfxError::Argument { message });
            }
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
            self.provider_promoted = false;
            self.frame_state = NrcFrameState::default();
            self.diag = NrcDiag::default();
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
            let live = if self.live_frames > 0 {
                let d = &self.diag;
                format!(
                    " | live frames={} counters={}/{} canary=0x{:08X} relL1={:.4} kAmb={:.4} \
                     kSun={:.4} ratio={:.4}",
                    self.live_frames,
                    d.counter_inference,
                    d.counter_training,
                    d.canary_clear,
                    d.rel_l1_heldout,
                    d.gi_k_amb,
                    d.gi_k_sun,
                    d.gi_ratio
                )
            } else if self.live_error.is_some() {
                " | live frame path unavailable (see the error above)".to_owned()
            } else {
                " | live A-D frame path ready".to_owned()
            };
            format!(
                "NrcCache: provider/context/contract ready | provider='{}' maxInference={} \
                 maxTraining={} | {shape} holdout={} train={}/{}{live}",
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
        self.provider_promoted = false;
        self.live.clear();
        self.provider = None;
        self.render = None;
        self.grid = None;
        self.capacity_inference = 0;
        self.capacity_training = 0;
        self.create_error = None;
        self.live_error = None;
        self.live_frames = 0;
        self.diag = NrcDiag::default();
        self.frame_state = NrcFrameState::default();
        self.last_frame_log = None;
        self.path_bridge_active = false;
        self.update_counters = NrcUpdateCounters::default();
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

// ---------------------------------------------------------------------------------------------
// Live Radiance Caching frame path (W5.7): stages A-D on the caller's command list
// ---------------------------------------------------------------------------------------------

/// The seven frozen NRC entry points, in record order (`nrc_gi.cpp:413-416`).
pub const NRC_ENTRY_NAMES: [&str; 7] = [
    "NrcClearCounters",
    "NrcEmitGrid",
    "NrcTraceSamples",
    "NrcMetric",
    "NrcCopyPredictions",
    "NrcGiCalib",
    "NrcGiModulate",
];
const PSO_CLEAR: usize = 0;
const PSO_EMIT: usize = 1;
const PSO_TRACE: usize = 2;
const PSO_METRIC: usize = 3;
const PSO_COPY_PREDICTIONS: usize = 4;
const PSO_CALIB: usize = 5;
const PSO_MODULATE: usize = 6;

// t0 depth, t1 TLAS, t2 scene colour, t3 path-trace indirect diffuse (bridge only),
// t4/t5 path-primary guide normal+a and albedo+roughness (bridge only, F-013-A).
const NRC_SRV_COUNT: u32 = 6;
/// Heap slot / HLSL register of the path-primary normal guide (`PathGuideNormal`, t4).
const NRC_GUIDE_NORMAL_SRV: u32 = 4;
/// Heap slot / HLSL register of the path-primary albedo/roughness guide (`PathGuideAlbedo`, t5).
const NRC_GUIDE_ALBEDO_SRV: u32 = 5;
// u0..u16: the 16 frozen provider/working UAVs plus u16 = GridTarget, the
// per-cell filtered path-trace target of the opt-in bridge (see nrc_gi.hlsl).
const NRC_UAV_COUNT: u32 = 17;
const NRC_DESCRIPTOR_COUNT: u32 = NRC_SRV_COUNT + NRC_UAV_COUNT;
/// `NRC_CAL_GROUPS * NRC_CAL_ACC` partial sums, after the 24-float header (`nrc_gi.hlsl:895-920`).
const NRC_CAL_GROUPS: u32 = 16;
const NRC_CAL_ACC: u32 = 20;
const NRC_CAL_OUT: u32 = 24;
const NRC_CAL_ELEMENTS: u32 = NRC_CAL_OUT + NRC_CAL_GROUPS * NRC_CAL_ACC; // 344
/// `kHeldRing` (`nrc_gi.cpp`): the held-out error rolling window.
const NRC_HELD_RING: usize = 192;
/// The frozen readback map: counters 16 B, metric 64 B, predOut0 16 B, predIn0 48 B, then the
/// calibration partials at offset 144 (`nrc_gi.cpp:1292-1305`).
const NRC_READBACK_CAL_OFFSET: u64 = 144;
const NRC_READBACK_BYTES: u64 = NRC_READBACK_CAL_OFFSET + (NRC_CAL_GROUPS * NRC_CAL_ACC) as u64 * 4;

/// The 544-byte `NrcParams` cbuffer (`nrc_gi.hlsl:72-93`, `NrcGpuParams` in `nrc_gi.cpp:421-447`).
///
/// Every member is a `float4`; the first 17 blocks are `InvViewProj` (one 16-float matrix, laid out
/// as four float4 rows) through `Misc5`, followed by the 8-light Remix block. The frame path always
/// writes `light_misc[0] = 0` in this milestone (local block lights are deferred), which the shader
/// treats as "disabled".
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NrcGpuParams {
    pub inv_view_proj: [f32; 16],
    pub camera_pos: [f32; 4],
    pub sun_dir: [f32; 4],
    pub sun_color: [f32; 4],
    pub sky_color: [f32; 4],
    pub bounds_lower: [f32; 4],
    pub bounds_upper: [f32; 4],
    pub dims: [f32; 4],
    pub misc0: [f32; 4],
    pub misc1: [f32; 4],
    pub misc2: [f32; 4],
    pub misc3: [f32; 4],
    pub misc4: [f32; 4],
    pub misc5: [f32; 4],
    pub light_pos_range: [[f32; 4]; 8],
    pub light_color_int: [[f32; 4]; 8],
    pub light_misc: [f32; 4],
}

/// The camera inputs the NRC frame path consumes (the first 86 floats of Java's shared block).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NrcLiveCamera {
    /// Column-major `invViewProj` exactly as Java pushes it (`[16,32)` of the block); the shader
    /// multiplies `mul(float4(ndc, depth, 1), InvViewProj)` like the frozen host.
    pub inv_view_proj: [f32; 16],
    /// Camera world position (`[80,83)`).
    pub position: [f32; 3],
    /// Unit direction **towards** the sun (`-block[83..86]`, like `nrc_gi.cpp:1742-1747`).
    pub sun_direction: [f32; 3],
}

impl NrcLiveCamera {
    /// Normalise the sun and leave a fallback for a degenerate block.
    #[must_use]
    pub fn sanitised(self) -> Self {
        let mut sun = self.sun_direction;
        let length = (sun[0] * sun[0] + sun[1] * sun[1] + sun[2] * sun[2]).sqrt();
        if length > 1e-6 && length.is_finite() {
            sun = [sun[0] / length, sun[1] / length, sun[2] / length];
        } else {
            sun = [0.0, 1.0, 0.0];
        }
        let mut matrix = self.inv_view_proj;
        if !matrix.iter().all(|value| value.is_finite()) {
            matrix = FfxApiMatrix4x4::identity().to_row_major();
        }
        Self {
            inv_view_proj: matrix,
            position: self.position,
            sun_direction: sun,
        }
    }
}

/// The pair of full-resolution path-primary guide textures produced by the path-trace dispatch.
///
/// `normal` is `u4` of `rt_path_trace.hlsl`: rgb = shading normal, a = 1 for a covered primary
/// hit / 0 for primary sky. `albedo` is `u5`: rgb = linear diffuse albedo, a = roughness.
#[derive(Clone, Copy)]
pub struct NrcPathGuides<'a> {
    pub normal: &'a Texture,
    pub albedo: &'a Texture,
}

/// Everything one live `dx12NrcFrame` needs.
pub struct NrcFrameInputs<'a> {
    /// The game's open command list, owned by the W2 command context (the runtime records into the
    /// same list and uses the context's state tracker for the caller-owned textures).
    pub context: &'a mut CommandContext,
    /// World depth (R32_FLOAT / D32_FLOAT / R32_TYPELESS), sampled as `DepthTex` (t0).
    pub depth: &'a Texture,
    /// Reduced-resolution RGBA16F prediction target (u7), caller-owned.
    pub prediction: &'a Texture,
    /// Full-resolution RGBA16F composite terms (u15), caller-owned.
    pub composite: &'a Texture,
    /// RGBA8_UNORM display-encoded world colour copy (t2), caller-owned; left in `COMMON`.
    pub scene_color: &'a Texture,
    /// FidelityFX path-tracer indirect-diffuse signal (RGBA16F, render size), when this
    /// frame follows a successful `dx12RtDispatchPathTrace`. `Some` switches the cache into
    /// the path-trace bridge: training/hold-out targets come from this signal and Stage D2
    /// emits the additive correction (prediction - path signal) instead of an in-place GI
    /// composite. `None` keeps the original hybrid route unchanged.
    pub path_indirect: Option<&'a Texture>,
    /// Path-primary guide pair (`t4`/`t5`) written by the same path-trace dispatch that produced
    /// `path_indirect`. Required whenever `path_indirect` is `Some`: the bridge NRC inputs then
    /// use the path primary hit's normal/albedo/roughness (invalid cells fall back to the
    /// raster-derived inputs). `None` with `path_indirect == None` is the unchanged hybrid route.
    pub path_guides: Option<NrcPathGuides<'a>>,
    /// GPU virtual address of the chunk TLAS (t1). No TLAS → the caller must not call this.
    pub tlas_gpu_va: u64,
    /// Chunk scene AABB; the cache's position-normalisation box (camera ±48 without it).
    pub scene_bounds: Option<([f32; 3], [f32; 3])>,
    /// The shared motion policy's pulse for the NRC stage (`ngxDlssMotionTakeReset(NGX_MOTION_STAGE_NRC)`).
    ///
    /// `true` when the shared capture's camera-motion metric crossed its threshold this frame.
    /// The frozen decision requires `motion_reset && camera_delta > 4` blocks, so a fast
    /// look-around (a pulse with no translation) never invalidates the world-space cache.
    pub motion_reset: bool,
    pub camera: NrcLiveCamera,
    pub render_size: (u32, u32),
}

/// One live frame's shape and counters, for the evidence line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NrcFrameStats {
    pub frame: u64,
    pub grid: (u32, u32),
    pub grid_count: u32,
    /// Full-grid inference records actually submitted to the provider this frame (0 when the
    /// closed-gate inference skip or cadence omitted the INFERENCE pass).
    pub inference: u32,
    pub training: u32,
    pub reset: bool,
    pub millis: f64,
    /// Whether the provider dispatch happened at all this frame (false on an idle closed gate).
    pub provider_dispatched: bool,
    /// Whether the provider INFERENCE flag was passed this frame.
    pub inference_dispatched: bool,
    /// Whether the provider TRAINING flag was passed this frame.
    pub training_dispatched: bool,
}

/// Cumulative host-side counts of the live NRC frame path's provider work.
///
/// These are deliberately host counters, not provider timestamps: they measure how many frames
/// asked the provider for inference/training and how many closed-gate frames skipped work, so an
/// A/B can state exactly how much dispatch work the cadence removed before looking at GPU timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NrcUpdateCounters {
    pub frames: u64,
    pub provider_dispatches: u64,
    pub inference_passes: u64,
    pub training_passes: u64,
    /// Closed-gate frames where full-grid inference was skipped (training may still have run).
    pub inference_skipped_closed_gate: u64,
    /// Closed-gate frames where the provider dispatch itself was skipped (no inference, no
    /// training, no reset).
    pub provider_skipped_idle: u64,
}

/// The measured diagnostics the frozen `dx12NrcDiag` array exposes (`jni_bridge_nrc.cpp:243-270`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NrcDiag {
    pub valid: bool,
    pub frame: u64,
    pub counter_inference: u32,
    pub counter_training: u32,
    pub canary_clear: u32,
    pub canary_grid_count: u32,
    pub shader_grid_count: i32,
    pub shader_grid_w: i32,
    pub shader_render_w: i32,
    pub pred_out0: [f32; 4],
    pub pred_in0: [f32; 12],
    pub grid_samples: i32,
    pub train_samples: i32,
    pub holdout_samples: i32,
    pub n_heldout: i32,
    pub rel_l1_heldout: f32,
    pub abs_l1_heldout: f32,
    pub mean_target_heldout: f32,
    pub rel_l1_train: f32,
    pub abs_l1_train: f32,
    pub mean_target_train: f32,
    pub n_train: i32,
    pub resets: i64,
    pub learning_rate: f32,
    pub rel_l1_heldout_rolling: f32,
    pub n_rolling: i32,
    pub rel_drift_heldout: f32,
    pub n_drift: i32,
    pub gi_ratio: f32,
    pub gi_k_amb: f32,
    pub gi_k_sun: f32,
    pub gi_term_flat: f32,
    pub gi_scene_flat: f32,
    pub gi_term_shadow: f32,
    pub gi_scene_shadow: f32,
    pub gi_term_side: f32,
    pub gi_scene_side: f32,
    pub gi_term_corner: f32,
    pub gi_scene_corner: f32,
    pub gi_mean_scene_lit: f32,
    pub gi_mean_scene_shadow: f32,
    pub gi_cal_samples: i32,
    pub gi_cal_groups: i32,
}

impl NrcDiag {
    /// The frozen 33-float JNI array (index 32 is unused and stays 0).
    #[must_use]
    pub fn array(&self) -> [f32; 33] {
        let mut out = [0.0f32; 33];
        out[0] = self.counter_inference as f32;
        out[1] = self.counter_training as f32;
        out[2] = self.grid_samples as f32;
        out[3] = self.n_heldout as f32;
        out[4] = self.rel_l1_heldout;
        out[5] = self.abs_l1_heldout;
        out[6] = self.mean_target_heldout;
        out[7] = self.rel_l1_train;
        out[8] = self.abs_l1_train;
        out[9] = self.mean_target_train;
        out[10] = self.n_train as f32;
        out[11] = self.canary_clear as f32;
        out[12] = self.resets as f32;
        out[13] = self.learning_rate;
        out[14] = self.rel_l1_heldout_rolling;
        out[15] = self.rel_drift_heldout;
        out[16] = self.n_drift as f32;
        out[17] = self.gi_ratio;
        out[18] = self.gi_k_amb;
        out[19] = self.gi_k_sun;
        out[20] = self.gi_term_flat;
        out[21] = self.gi_scene_flat;
        out[22] = self.gi_term_shadow;
        out[23] = self.gi_scene_shadow;
        out[24] = self.gi_term_side;
        out[25] = self.gi_scene_side;
        out[26] = self.gi_term_corner;
        out[27] = self.gi_scene_corner;
        out[28] = self.gi_mean_scene_lit;
        out[29] = self.gi_mean_scene_shadow;
        out[30] = self.gi_cal_samples as f32;
        out[31] = self.gi_cal_groups as f32;
        out
    }

    /// One-line summary for `dll-diag.log` (mirrors the frozen `metric f=` / `gi f=` split).
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "frame={} counters={}/{} canary=0x{:08X} grid={} metric[held relL1={:.4} roll={:.4} \
             n={} train relL1={:.4} n={}] lr={:.6} resets={} | gi ratio={:.4} kAmb={:.4} \
             kSun={:.4} n={} term/scene flat={:.3}/{:.3} sh={:.3}/{:.3} side={:.3}/{:.3} \
             corner={:.3}/{:.3}",
            self.frame,
            self.counter_inference,
            self.counter_training,
            self.canary_clear,
            self.grid_samples,
            self.rel_l1_heldout,
            self.rel_l1_heldout_rolling,
            self.n_heldout,
            self.rel_l1_train,
            self.n_train,
            self.learning_rate,
            self.resets,
            self.gi_ratio,
            self.gi_k_amb,
            self.gi_k_sun,
            self.gi_cal_samples,
            self.gi_term_flat,
            self.gi_scene_flat,
            self.gi_term_shadow,
            self.gi_scene_shadow,
            self.gi_term_side,
            self.gi_scene_side,
            self.gi_term_corner,
            self.gi_scene_corner
        )
    }
}

/// The session-global mutable state of the live stage (everything that is not a GPU resource).
#[derive(Debug, Clone)]
struct NrcFrameState {
    frame: u64,
    bbox_lower: [f32; 3],
    bbox_upper: [f32; 3],
    bbox_init: bool,
    prev_camera: [f32; 3],
    prev_camera_valid: bool,
    prev_sun: [f32; 3],
    prev_sun_valid: bool,
    resets: i64,
    last_reset_frame: i64,
    reset_next: bool,
    /// `DX12_NRC_FIXED_GATE` reset lock: armed after the bridge-entry reset and held until
    /// the bridge route ends. While true, no reset class reaches the provider or restarts
    /// `train_steps` (the forced gate does not depend on either).
    fixed_gate_locked: bool,
    /// Non-explicit resets suppressed by the cooldown (`g.resetSuppressed`).
    reset_suppressed: i64,
    train_steps: i64,
    cal_k_amb: f32,
    cal_k_sun: f32,
    cal_ratio: f32,
    cal_valid: bool,
    /// Values for the `gi f=` evidence line (the frozen `NrcGiDiag` gi block).
    gi_term_flat: f32,
    gi_scene_flat: f32,
    gi_term_shadow: f32,
    gi_scene_shadow: f32,
    gi_term_side: f32,
    gi_scene_side: f32,
    gi_term_corner: f32,
    gi_scene_corner: f32,
    gi_mean_scene_lit: f32,
    gi_mean_scene_shadow: f32,
    gi_cal_samples: i32,
    held_ring: [f32; NRC_HELD_RING],
    held_ring_pos: usize,
    held_ring_count: usize,
    last_do_train: bool,
    last_lr: f32,
    last_reset_reason: Option<&'static str>,
    /// Last measured scene-change inputs, echoed in the periodic `metric f=` line so an A/B run
    /// can see why a reset did or did not fire (the frozen host logs the same block).
    last_bbox_shift: f32,
    last_camera_delta: f32,
    last_sun_deg: f32,
    last_motion_reset: bool,
    /// Frame shape echoed into the diagnostic array (the readback itself arrives one frame later).
    grid_count: u32,
    holdout_samples: u32,
    train_samples: u32,
}

impl Default for NrcFrameState {
    fn default() -> Self {
        Self {
            frame: 0,
            bbox_lower: [0.0; 3],
            bbox_upper: [0.0; 3],
            bbox_init: false,
            prev_camera: [0.0; 3],
            prev_camera_valid: false,
            prev_sun: [0.0; 3],
            prev_sun_valid: false,
            resets: 0,
            last_reset_frame: -1_000_000,
            reset_next: true,
            fixed_gate_locked: false,
            reset_suppressed: 0,
            train_steps: 0,
            cal_k_amb: 0.20,
            cal_k_sun: 0.55,
            cal_ratio: 0.0,
            cal_valid: false,
            gi_term_flat: 0.0,
            gi_scene_flat: 0.0,
            gi_term_shadow: 0.0,
            gi_scene_shadow: 0.0,
            gi_term_side: 0.0,
            gi_scene_side: 0.0,
            gi_term_corner: 0.0,
            gi_scene_corner: 0.0,
            gi_mean_scene_lit: 0.0,
            gi_mean_scene_shadow: 0.0,
            gi_cal_samples: 0,
            held_ring: [0.0; NRC_HELD_RING],
            held_ring_pos: 0,
            held_ring_count: 0,
            last_do_train: false,
            last_lr: 0.0,
            last_reset_reason: None,
            last_bbox_shift: 0.0,
            last_camera_delta: 0.0,
            last_sun_deg: 0.0,
            last_motion_reset: false,
            grid_count: 0,
            holdout_samples: 0,
            train_samples: 0,
        }
    }
}

impl NrcFrameState {
    fn push_heldout(&mut self, value: f32) {
        self.held_ring[self.held_ring_pos] = value;
        self.held_ring_pos = (self.held_ring_pos + 1) % NRC_HELD_RING;
        if self.held_ring_count < NRC_HELD_RING {
            self.held_ring_count += 1;
        }
    }

    fn heldout_rolling(&self) -> f32 {
        if self.held_ring_count == 0 {
            return 0.0;
        }
        let sum: f32 = self.held_ring[..self.held_ring_count].iter().sum();
        sum / self.held_ring_count as f32
    }
}

/// One size's live GPU resources (the working buffers are grid-sized; provider buffers are shared).
struct NrcLiveState {
    width: u32,
    height: u32,
    grid_w: u32,
    grid_h: u32,
    grid_count: u32,
    holdout: u32,
    train_cap: u32,
    root: ID3D12RootSignature,
    pso: Vec<ID3D12PipelineState>,
    heap: ID3D12DescriptorHeap,
    increment: u32,
    params: ID3D12Resource,
    params_ptr: *mut u8,
    held_target: ID3D12Resource,
    held_prev: ID3D12Resource,
    grid_slot: ID3D12Resource,
    held_slot: ID3D12Resource,
    train_slot: ID3D12Resource,
    metric: ID3D12Resource,
    grid_geom: ID3D12Resource,
    grid_vis: ID3D12Resource,
    /// Per-cell filtered path-trace target `(rgb, valid)` for the bridge (u16).
    grid_target: ID3D12Resource,
    gi_calib: ID3D12Resource,
    readback: ID3D12Resource,
    copy_allocator: ID3D12CommandAllocator,
    copy_list: ID3D12GraphicsCommandList,
    read_fence: ID3D12Fence,
    read_value: u64,
    read_pending: bool,
    /// The frame whose kernels the pending copy read.
    copied_frame: u64,
    /// Whether the engine-owned working buffers have been promoted `COMMON` →
    /// `UNORDERED_ACCESS` once (the `providerBuffersPromoted` analogue). D3D12 ignores a
    /// buffer's creation-time UAV state and creates it in `COMMON`, so the promotion must be an
    /// explicit transition before the first kernel — otherwise the readback's
    /// `UAV → COPY_SOURCE → UAV` barriers name a state the buffer was never in.
    working_promoted: bool,
    /// Whether the most recent frame recorded on this size ran the provider INFERENCE pass.
    /// Only such a frame's metric/readback may feed the gate confidence (see
    /// [`readback_copy_due`]).
    last_inference: bool,
}

// SAFETY: `params_ptr` is a persistent mapping owned by `params`, which the state owns; every use
// is serialized through the bridge mutex like the rest of the renderer's COM objects.
unsafe impl Send for NrcLiveState {}

impl NrcGpuParams {
    /// Copy the block into the persistently mapped cbuffer.
    ///
    /// # Safety
    ///
    /// `pointer` must be a writable mapping of at least 544 bytes.
    pub(crate) unsafe fn write_to(&self, pointer: *mut u8) {
        debug_assert_eq!(std::mem::size_of::<Self>(), 544);
        // SAFETY: the caller's contract covers the mapping; the struct is plain old data (no
        // padding: every member is a float4 block).
        unsafe {
            std::ptr::copy_nonoverlapping(
                self as *const Self as *const u8,
                pointer,
                std::mem::size_of::<Self>(),
            )
        };
    }
}

fn create_nrc_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature, FfxError> {
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: NRC_SRV_COUNT,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: NRC_UAV_COUNT,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
    ];
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[0],
                },
            },
            ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[1],
                },
            },
            ShaderVisibility: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let description = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    let mut errors: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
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
        call: "NRC D3D12SerializeRootSignature",
        code: error.code().0 as u32,
    })?;
    let blob = blob.ok_or(FfxError::Argument {
        message: "NRC: root-signature serialiser returned no blob".to_owned(),
    })?;
    // SAFETY: the blob owns a valid serialised signature until it drops after the create.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `bytes` is a valid serialised root signature and the device is live.
    unsafe { device.CreateRootSignature(0, bytes) }.map_err(|error| FfxError::Hresult {
        call: "NRC CreateRootSignature",
        code: error.code().0 as u32,
    })
}

fn create_nrc_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    entry: &str,
) -> Result<ID3D12PipelineState, FfxError> {
    let artifact = redstone_shaders::find_shader_entry(redstone_shaders::ShaderId::NrcGi, entry)
        .ok_or_else(|| FfxError::Argument {
            message: format!(
                "NRC: shader artifact '{entry}' is unavailable (build without dxc.exe?)"
            ),
        })?;
    // SAFETY: the DXIL bytes and root signature outlive the call; `CS` describes them.
    unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: artifact.bytes.as_ptr().cast(),
                BytecodeLength: artifact.bytes.len(),
            },
            ..Default::default()
        })
    }
    .map_err(|error| FfxError::Hresult {
        call: "NRC CreateComputePipelineState",
        code: error.code().0 as u32,
    })
}

fn create_nrc_heap(device: &ID3D12Device) -> Result<ID3D12DescriptorHeap, FfxError> {
    let description = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: NRC_DESCRIPTOR_COUNT,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: POD descriptor heap; the returned object owns its reference.
    unsafe {
        device
            .CreateDescriptorHeap(&description)
            .map_err(|error| FfxError::Hresult {
                call: "NRC CreateDescriptorHeap",
                code: error.code().0 as u32,
            })
    }
}

impl NrcLiveState {
    fn create(
        device: &Device,
        render: (u32, u32),
        grid: (u32, u32),
        grid_count: u32,
        holdout: u32,
        train_cap: u32,
    ) -> Result<Self, FfxError> {
        let raw = device.raw_device();
        let working = |label: &'static str, bytes: u64| -> Result<ID3D12Resource, FfxError> {
            create_buffer(
                device,
                bytes.max(4),
                D3D12_HEAP_TYPE_DEFAULT,
                // D3D12 creates every buffer in COMMON and *ignores* a UAV creation state (debug
                // layer warning 1328, which failed GPU run RUN-20261214-141420-d69ea3 for all
                // nine of these buffers). Creating in COMMON states what really happens; the
                // one-time COMMON -> UNORDERED_ACCESS promotion in `record_frame` then makes the
                // readback's UAV -> COPY_SOURCE -> UAV barriers truthful from frame one. The
                // frozen host asked for UAV here and got the same COMMON resource.
                D3D12_RESOURCE_STATE_COMMON,
                windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            )
            .map_err(|error| FfxError::Argument {
                message: format!("NRC live working buffer '{label}': {error}"),
            })
        };
        let holdout_records = u64::from(holdout.max(1));
        let held_target = working("heldTarget", holdout_records * 12)?;
        let held_prev = working("heldPrev", holdout_records * 12)?;
        let grid_slot = working("gridSlot", u64::from(grid_count) * 4)?;
        let held_slot = working("heldSlot", holdout_records * 4)?;
        let train_slot = working("trainSlot", u64::from(train_cap) * 4)?;
        let metric = working("metric", 16 * 4)?;
        let grid_geom = working("gridGeom", u64::from(grid_count) * 32)?;
        let grid_vis = working("gridVis", u64::from(grid_count) * 4)?;
        let grid_target = working("gridTarget", u64::from(grid_count) * 16)?;
        let gi_calib = working("giCalib", u64::from(NRC_CAL_ELEMENTS) * 4)?;
        let params = create_buffer(
            device,
            544,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let params_ptr = map_range(&params, 544)?;
        let readback = create_buffer(
            device,
            NRC_READBACK_BYTES,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let root = create_nrc_root_signature(raw)?;
        let pso = NRC_ENTRY_NAMES
            .iter()
            .map(|entry| create_nrc_pipeline(raw, &root, entry))
            .collect::<Result<Vec<_>, _>>()?;
        let heap = create_nrc_heap(raw)?;
        // SAFETY: a live device only reads the descriptor increment.
        let increment =
            unsafe { raw.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        // SAFETY: POD command objects; the allocator is only reset after the previous submission's
        // fence completed (checked in `submit_readback_copy`).
        let (copy_allocator, copy_list) = unsafe {
            let allocator: ID3D12CommandAllocator = raw
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|error| FfxError::Hresult {
                    call: "NRC copy CreateCommandAllocator",
                    code: error.code().0 as u32,
                })?;
            let list: ID3D12GraphicsCommandList = raw
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|error| FfxError::Hresult {
                    call: "NRC copy CreateCommandList",
                    code: error.code().0 as u32,
                })?;
            // `CreateCommandList` returns the list open; close it so the first
            // `submit_readback_copy` can reset the allocator (a reset fails while a list is open).
            list.Close().map_err(|error| FfxError::Hresult {
                call: "NRC copy initial Close",
                code: error.code().0 as u32,
            })?;
            (allocator, list)
        };
        // SAFETY: typed fence creation; the fence is owned by the returned state.
        let read_fence: ID3D12Fence = unsafe {
            raw.CreateFence::<ID3D12Fence>(
                0,
                windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE,
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC readback CreateFence",
                code: error.code().0 as u32,
            })?
        };
        evidence(format!(
            "[dx12-nrc-gi] live state ready: render {}x{} grid {}x{} ({} cells) holdout={} \
             train={} shaders={} DXIL={{",
            render.0,
            render.1,
            grid.0,
            grid.1,
            grid_count,
            holdout,
            train_cap,
            NRC_ENTRY_NAMES.join(",")
        ));
        let state = Self {
            width: render.0,
            height: render.1,
            grid_w: grid.0,
            grid_h: grid.1,
            grid_count,
            holdout,
            train_cap,
            root,
            pso,
            heap,
            increment,
            params,
            params_ptr,
            held_target,
            held_prev,
            grid_slot,
            held_slot,
            train_slot,
            metric,
            grid_geom,
            grid_vis,
            grid_target,
            gi_calib,
            readback,
            copy_allocator,
            copy_list,
            read_fence,
            read_value: 0,
            read_pending: false,
            copied_frame: 0,
            working_promoted: false,
            last_inference: false,
        };
        evidence(
            "[dx12-nrc-gi] live pipeline ready: rootSig=CBV(b0)/SRV(t0..t5)/UAV(u0..u16) slots=23",
        );
        Ok(state)
    }

    /// The engine-owned working buffers, in creation order.
    ///
    /// They are the resources the seven kernels write through UAVs and the readback copies
    /// source. `metric` and `gi_calib` are also copied in `submit_readback_copy`.
    fn working_resources(&self) -> [&ID3D12Resource; 10] {
        [
            &self.held_target,
            &self.held_prev,
            &self.grid_slot,
            &self.held_slot,
            &self.train_slot,
            &self.metric,
            &self.grid_geom,
            &self.grid_vis,
            &self.grid_target,
            &self.gi_calib,
        ]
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

    fn write_srv_texture(
        &self,
        device: &ID3D12Device,
        index: u32,
        format: DXGI_FORMAT,
        texture: &Texture,
    ) {
        let description = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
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
        // SAFETY: the heap/descriptor are live and `texture` is a 2D resource in a compatible state.
        unsafe {
            device.CreateShaderResourceView(
                Some(texture.raw()),
                Some(&description),
                self.cpu_handle(index),
            );
        }
    }

    fn write_srv_tlas(&self, device: &ID3D12Device, index: u32, gpu_va: u64) {
        let description = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                    Location: gpu_va,
                },
            },
        };
        // SAFETY: a TLAS SRV takes no resource pointer; the heap/descriptor are live.
        unsafe {
            device.CreateShaderResourceView(None, Some(&description), self.cpu_handle(index))
        };
    }

    fn write_uav_texture(
        &self,
        device: &ID3D12Device,
        index: u32,
        format: DXGI_FORMAT,
        texture: &Texture,
    ) {
        let description = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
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
            device.CreateUnorderedAccessView(
                texture.raw(),
                None,
                Some(&description),
                self.cpu_handle(index),
            );
        }
    }

    fn write_uav_buffer(
        &self,
        device: &ID3D12Device,
        index: u32,
        resource: &ID3D12Resource,
        stride: u32,
        elements: u32,
    ) {
        let description = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: elements.max(1),
                    StructureByteStride: stride,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAGS(0),
                },
            },
        };
        // SAFETY: the heap/descriptor/resource are live; the view is a structured UAV.
        unsafe {
            device.CreateUnorderedAccessView(
                resource,
                None,
                Some(&description),
                self.cpu_handle(index),
            );
        }
    }

    /// Write all 23 descriptors for this frame (the provider buffers are shared; the textures are
    /// caller-owned/pipeline-owned and can change when the render size changes).
    fn write_descriptors(
        &self,
        device: &ID3D12Device,
        buffers: &NrcBuffers,
        inputs: &NrcFrameInputs<'_>,
    ) {
        // t0 depth, t1 TLAS, t2 scene colour, t3 path-trace indirect diffuse, t4/t5 path guides.
        self.write_srv_texture(device, 0, DXGI_FORMAT_R32_FLOAT, inputs.depth);
        self.write_srv_tlas(device, 1, inputs.tlas_gpu_va);
        self.write_srv_texture(device, 2, DXGI_FORMAT_R8G8B8A8_UNORM, inputs.scene_color);
        // Bridge inactive: bind scene colour as a harmless dummy so t3 is always a valid view;
        // the shader only reads t3 when Misc5.w says the bridge is on.
        self.write_srv_texture(
            device,
            3,
            if inputs.path_indirect.is_some() {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_R8G8B8A8_UNORM
            },
            inputs.path_indirect.unwrap_or(inputs.scene_color),
        );
        // t4/t5 path-primary guides (RGBA16F). Bridge inactive: bind scene colour as a harmless
        // dummy so both slots are always valid views; the shader reads them only when Misc5.w
        // says the bridge is on, and even then falls back per cell when the guide is invalid.
        let (guide_normal, guide_albedo, guide_format) = match inputs.path_guides {
            Some(guides) => (guides.normal, guides.albedo, DXGI_FORMAT_R16G16B16A16_FLOAT),
            None => (
                inputs.scene_color,
                inputs.scene_color,
                DXGI_FORMAT_R8G8B8A8_UNORM,
            ),
        };
        self.write_srv_texture(device, NRC_GUIDE_NORMAL_SRV, guide_format, guide_normal);
        self.write_srv_texture(device, NRC_GUIDE_ALBEDO_SRV, guide_format, guide_albedo);
        // u0..u4 / heap slots 6..10: the five provider buffers (contract-bound descriptions).
        self.write_uav_buffer(device, 6, buffers.sample_counters.raw(), 4, 4);
        self.write_uav_buffer(
            device,
            7,
            buffers.prediction_inputs.raw(),
            crate::contract::NRC_INPUT_RECORD_BYTES,
            buffers.capacity_inference,
        );
        self.write_uav_buffer(
            device,
            8,
            buffers.train_inputs.raw(),
            crate::contract::NRC_INPUT_RECORD_BYTES,
            buffers.capacity_training,
        );
        self.write_uav_buffer(
            device,
            9,
            buffers.prediction_outputs.raw(),
            crate::contract::NRC_OUTPUT_RECORD_BYTES,
            buffers.capacity_inference,
        );
        self.write_uav_buffer(
            device,
            10,
            buffers.train_targets.raw(),
            crate::contract::NRC_OUTPUT_RECORD_BYTES,
            buffers.capacity_training,
        );
        // u5 = heldTarget (11), u6 = metric (12), u7 = predTex (13).
        self.write_uav_buffer(device, 11, &self.held_target, 12, self.holdout);
        self.write_uav_buffer(device, 12, &self.metric, 4, 16);
        self.write_uav_texture(
            device,
            13,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            inputs.prediction,
        );
        // u8..u14 / heap slots 14..20: engine-owned working buffers.
        self.write_uav_buffer(device, 14, &self.grid_slot, 4, self.grid_count);
        self.write_uav_buffer(device, 15, &self.held_slot, 4, self.holdout);
        self.write_uav_buffer(device, 16, &self.train_slot, 4, self.train_cap);
        self.write_uav_buffer(device, 17, &self.held_prev, 12, self.holdout);
        self.write_uav_buffer(device, 18, &self.grid_geom, 16, self.grid_count * 2);
        self.write_uav_buffer(device, 19, &self.grid_vis, 4, self.grid_count);
        self.write_uav_buffer(device, 20, &self.gi_calib, 4, NRC_CAL_ELEMENTS);
        // u15 = giTex (21).
        self.write_uav_texture(device, 21, DXGI_FORMAT_R16G16B16A16_FLOAT, inputs.composite);
        // u16 = gridTarget (22): per-cell filtered path target, bridge only.
        self.write_uav_buffer(device, 22, &self.grid_target, 16, self.grid_count);
    }

    fn bind(&self, list: &ID3D12GraphicsCommandList) {
        let heaps = [Some(self.heap.clone())];
        let srv = self.gpu_handle(0);
        let uav = self.gpu_handle(NRC_SRV_COUNT);
        // SAFETY: every object is live; the heap/root signature/PSO match and the cbuffer mapping
        // is persistent for the state's lifetime.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(&self.root);
            // SAFETY: the buffer is an upload resource with a GPU virtual address.
            list.SetComputeRootConstantBufferView(0, self.params.GetGPUVirtualAddress());
            list.SetComputeRootDescriptorTable(1, srv);
            list.SetComputeRootDescriptorTable(2, uav);
        }
    }

    fn dispatch(&self, list: &ID3D12GraphicsCommandList, pso: usize, groups_x: u32, groups_y: u32) {
        // SAFETY: the PSO belongs to this state's root signature, the list is open, and the global
        // UAV barrier after it is the frozen host's `barrierUav(l, nullptr)`.
        unsafe {
            list.SetPipelineState(&self.pso[pso]);
            list.Dispatch(groups_x.max(1), groups_y.max(1), 1);
        }
        record_global_uav_barrier(list);
    }

    fn readback_complete(&self) -> bool {
        // SAFETY: GetCompletedValue reads the fence's current value.
        unsafe { self.read_fence.GetCompletedValue() >= self.read_value }
    }

    /// Record the previous frame's counters/metric/predictions/calibration into the READBACK
    /// buffer and submit the copy list.
    ///
    /// The copy runs at the *start* of a frame, i.e. after the previous frame's game list was
    /// submitted, so the queue order is "frame N kernels → copy list → frame N+1 kernels". This is
    /// the frozen host's readback without its queue-signal-at-record-time bug: the signal is
    /// queued behind the copy and polled, never waited on.
    fn submit_readback_copy(
        &mut self,
        device: &Device,
        buffers: &NrcBuffers,
        copied_frame: u64,
    ) -> Result<(), FfxError> {
        if self.read_pending {
            return Ok(());
        }
        // SAFETY: the previous copy (if any) completed or a fence wait below would be needed; the
        // allocator/list are only reset when not pending.
        unsafe {
            self.copy_allocator
                .Reset()
                .map_err(|error| FfxError::Hresult {
                    call: "NRC readback allocator Reset",
                    code: error.code().0 as u32,
                })?;
            self.copy_list
                .Reset(&self.copy_allocator, None::<&ID3D12PipelineState>)
                .map_err(|error| FfxError::Hresult {
                    call: "NRC readback list Reset",
                    code: error.code().0 as u32,
                })?;
        }
        let list = &self.copy_list;
        // (source, readback offset, source offset, bytes).
        let pairs: [(&ID3D12Resource, u64, u64, u64); 5] = [
            (buffers.sample_counters.raw(), 0, 0, 16),
            (&self.metric, 16, 0, 64),
            (buffers.prediction_outputs.raw(), 80, 0, 16),
            (buffers.prediction_inputs.raw(), 96, 0, 48),
            (
                &self.gi_calib,
                NRC_READBACK_CAL_OFFSET,
                u64::from(NRC_CAL_OUT) * 4,
                u64::from(NRC_CAL_GROUPS * NRC_CAL_ACC) * 4,
            ),
        ];
        for (source, destination_offset, source_offset, bytes) in pairs {
            record_transition(
                list,
                source,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            // SAFETY: source is in COPY_SOURCE and the READBACK buffer is in COPY_DEST; both are
            // live and the copy stays inside their allocations.
            unsafe {
                list.CopyBufferRegion(
                    &self.readback,
                    destination_offset,
                    source,
                    source_offset,
                    bytes,
                )
            };
            record_transition(
                list,
                source,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }
        // SAFETY: the list is open and holds only copy work; the queue accepts it while the game
        // list is still being recorded.
        unsafe {
            list.Close().map_err(|error| FfxError::Hresult {
                call: "NRC readback Close",
                code: error.code().0 as u32,
            })?;
            let command_lists = [Some(list.cast::<ID3D12CommandList>().map_err(|error| {
                FfxError::Hresult {
                    call: "NRC readback cast",
                    code: error.code().0 as u32,
                }
            })?)];
            device.queue().raw().ExecuteCommandLists(&command_lists);
        }
        self.read_value = self.read_value.wrapping_add(1);
        // SAFETY: `raw` is the live device's queue and fence; the signal is queued after the copy.
        unsafe {
            device
                .queue()
                .raw()
                .Signal(&self.read_fence, self.read_value)
                .map_err(|error| FfxError::Hresult {
                    call: "NRC readback fence Signal",
                    code: error.code().0 as u32,
                })?;
        }
        self.read_pending = true;
        self.copied_frame = copied_frame;
        Ok(())
    }

    /// Map the readback buffer if the copy completed. Returns the bytes and clears the pending bit.
    fn poll_readback(&mut self) -> Option<Vec<u8>> {
        if !self.read_pending || !self.readback_complete() {
            return None;
        }
        let bytes = match map_bytes(&self.readback, NRC_READBACK_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                evidence(format!("[dx12-nrc-gi] readback map failed: {error}"));
                return None;
            }
        };
        self.read_pending = false;
        Some(bytes)
    }

    fn copied_frame(&self) -> u64 {
        self.copied_frame
    }
}

fn map_bytes(resource: &ID3D12Resource, bytes: u64) -> Result<Vec<u8>, FfxError> {
    let mut mapped: *mut c_void = ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: bytes as usize,
    };
    // SAFETY: a READBACK resource whose copy completed; the range is its exact size.
    unsafe {
        resource
            .Map(
                0,
                Some(&range as *const D3D12_RANGE),
                Some(&mut mapped as *mut _),
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC diag Map",
                code: error.code().0 as u32,
            })?;
    }
    if mapped.is_null() {
        return Err(FfxError::Argument {
            message: "NRC diag: Map returned null".to_owned(),
        });
    }
    // SAFETY: the mapping covers `bytes` and the Vec copies before the unmap.
    let out = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), bytes as usize).to_vec() };
    // SAFETY: no read happens after this call.
    unsafe {
        let no_write = D3D12_RANGE { Begin: 0, End: 0 };
        resource.Unmap(0, Some(&no_write as *const D3D12_RANGE));
    }
    Ok(out)
}

fn open_nrc_list(context: &mut CommandContext) -> Result<ID3D12GraphicsCommandList, FfxError> {
    // The guard snapshots the list and invalidates the cached draw state on drop, i.e. the
    // manifest's `rebindOwnDrawState` discipline; our own binds after the provider re-establish the
    // compute state, and the next `setPipeline` re-issues everything because the cache is invalid.
    let guard = ForeignDispatch::begin(context);
    guard
        .command_list()
        .cloned()
        .ok_or_else(|| FfxError::Argument {
            message: "NRC: no open command list".to_owned(),
        })
}

fn nrc_transition(
    context: &mut CommandContext,
    texture: &Texture,
    usage: ResourceUse,
) -> Result<(), FfxError> {
    context
        .transition_texture(texture, usage)
        .map_err(|error| FfxError::Argument {
            message: format!("NRC: transition '{}': {error}", texture.debug_name()),
        })
}

fn snap_lo(value: f32, step: f32) -> f32 {
    if step <= 0.0 || !step.is_finite() {
        return value;
    }
    (value / step).floor() * step
}

fn snap_hi(value: f32, step: f32) -> f32 {
    if step <= 0.0 || !step.is_finite() {
        return value;
    }
    (value / step).ceil() * step
}

fn nrc_norm_coord(position: f32, lower: f32, upper: f32) -> f32 {
    let extent = upper - lower;
    let normalised = if extent > 1e-6 {
        (position - lower) / extent
    } else {
        0.5
    };
    (normalised - 0.5) / 1.05 + 0.5
}

/// The furthest any scene position's encoding moves under a box change (`nrc_gi.cpp:684-700`).
fn bbox_encoding_shift(
    old_lower: [f32; 3],
    old_upper: [f32; 3],
    new_lower: [f32; 3],
    new_upper: [f32; 3],
) -> f32 {
    let mut worst = 0.0f32;
    for corner in 0..8 {
        for axis in 0..3 {
            let position = if (corner >> axis) & 1 == 1 {
                old_upper[axis]
            } else {
                old_lower[axis]
            };
            let before = nrc_norm_coord(position, old_lower[axis], old_upper[axis]);
            let after = nrc_norm_coord(position, new_lower[axis], new_upper[axis]);
            worst = worst.max((after - before).abs());
        }
    }
    worst
}

/// Update the cache's normalisation box and return how far the encoding moved.
fn update_scene_box(
    state: &mut NrcFrameState,
    config: &NrcConfig,
    camera: [f32; 3],
    bounds: Option<([f32; 3], [f32; 3])>,
    frame: u64,
) -> f32 {
    let old_lower = state.bbox_lower;
    let old_upper = state.bbox_upper;
    let had_box = state.bbox_init;
    let step = config.bbox_snap_blocks;
    match bounds {
        Some((lower, upper)) => {
            if !state.bbox_init {
                for axis in 0..3 {
                    state.bbox_lower[axis] = snap_lo(lower[axis] - 1.0, step);
                    state.bbox_upper[axis] = snap_hi(upper[axis] + 1.0, step);
                }
                state.bbox_init = true;
            } else {
                let mut grew = false;
                for axis in 0..3 {
                    let want_lower = snap_lo(lower[axis] - 1.0, step);
                    let want_upper = snap_hi(upper[axis] + 1.0, step);
                    if want_lower < state.bbox_lower[axis] {
                        state.bbox_lower[axis] = want_lower;
                        grew = true;
                    }
                    if want_upper > state.bbox_upper[axis] {
                        state.bbox_upper[axis] = want_upper;
                        grew = true;
                    }
                }
                if !grew && frame % 240 == 0 {
                    let mut oversized = false;
                    for axis in 0..3 {
                        let want = upper[axis] - lower[axis] + 2.0;
                        if state.bbox_upper[axis] - state.bbox_lower[axis] > want * 2.5 + 32.0 {
                            oversized = true;
                        }
                    }
                    if oversized {
                        for axis in 0..3 {
                            state.bbox_lower[axis] = snap_lo(lower[axis] - 1.0, step);
                            state.bbox_upper[axis] = snap_hi(upper[axis] + 1.0, step);
                        }
                    }
                }
            }
        }
        None => {
            if !state.bbox_init {
                for axis in 0..3 {
                    state.bbox_lower[axis] = snap_lo(camera[axis] - 48.0, step);
                    state.bbox_upper[axis] = snap_hi(camera[axis] + 48.0, step);
                }
                state.bbox_init = true;
            }
        }
    }
    if had_box {
        bbox_encoding_shift(old_lower, old_upper, state.bbox_lower, state.bbox_upper)
    } else {
        0.0
    }
}

/// Camera/sun frame-to-frame deltas, updating the previous values.
fn measure_motion(state: &mut NrcFrameState, camera: [f32; 3], sun: [f32; 3]) -> (f32, f32) {
    let camera_delta = if state.prev_camera_valid {
        let d = [
            camera[0] - state.prev_camera[0],
            camera[1] - state.prev_camera[1],
            camera[2] - state.prev_camera[2],
        ];
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    } else {
        0.0
    };
    state.prev_camera = camera;
    state.prev_camera_valid = true;
    let sun_deg = if state.prev_sun_valid {
        let dot =
            (state.prev_sun[0] * sun[0] + state.prev_sun[1] * sun[1] + state.prev_sun[2] * sun[2])
                .clamp(-1.0, 1.0);
        dot.acos().to_degrees()
    } else {
        0.0
    };
    state.prev_sun = sun;
    state.prev_sun_valid = true;
    (camera_delta, sun_deg)
}

/// One frame's reset decision outcome.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ResetOutcome {
    /// The cache is reset this frame (a phase boundary or a genuine function change).
    Reset { reason: &'static str, detail: f32 },
    /// A real reset condition fired but the cooldown suppressed it (`g.resetSuppressed`).
    Suppressed { reason: &'static str, detail: f32 },
}

/// The frozen reset decision (`nrc_gi.cpp:1651-1711`), including the shared motion pulse.
///
/// Order is load-bearing: explicit > scene-box > camera-jump > sun-jump > `teleport(motion)`.
/// The motion branch requires BOTH the shared pulse and a real camera translation (`> 4` blocks);
/// the frozen comment explains why: a fast look-around produces the pulse but no translation and
/// must not invalidate a world-space cache. The cooldown applies to every non-explicit reset.
fn decide_reset(
    state: &NrcFrameState,
    config: &NrcConfig,
    bbox_shift: f32,
    camera_delta: f32,
    sun_deg: f32,
    motion_reset: bool,
    frame: u64,
) -> Option<ResetOutcome> {
    let explicit = state.reset_next;
    let (reason, detail) = if explicit {
        ("init", 0.0)
    } else if bbox_shift > config.reset_bbox_norm {
        ("scene-box", bbox_shift)
    } else if camera_delta > config.reset_camera_blocks {
        ("camera-jump", camera_delta)
    } else if sun_deg > config.reset_sun_deg {
        ("sun-jump", sun_deg)
    } else if motion_reset && camera_delta > 4.0 {
        // The shared motion policy fired AND the camera really translated: a teleport that
        // landed inside an unchanged box. C++ `nrc_gi.cpp:1675-1680`.
        ("teleport(motion)", camera_delta)
    } else {
        return None;
    };
    if !explicit
        && state.resets > 0
        && frame.saturating_sub(state.last_reset_frame as u64) < u64::from(config.reset_cooldown)
    {
        return Some(ResetOutcome::Suppressed { reason, detail });
    }
    Some(ResetOutcome::Reset { reason, detail })
}

/// The frozen learning-rate schedule (`nrc_gi.cpp:1717-1725`).
///
/// `lr = base * 0.5^(completedTrainingFrames / halfLife)`, floored at `base * lrFloor`. A
/// non-positive base means "keep the provider's own rate", and a zero half-life keeps the base rate
/// for the whole phase. The caller passes the count *before* this frame's training step is counted,
/// which is what the frozen host does.
fn scheduled_learning_rate(config: &NrcConfig, train_steps: i64) -> f32 {
    if config.learning_rate <= 0.0 {
        return 0.0;
    }
    let mut scale = 1.0f32;
    if config.lr_half_life > 0 {
        scale = 0.5f32
            .powf(train_steps as f32 / config.lr_half_life as f32)
            .max(config.lr_floor);
    }
    config.learning_rate * scale
}

/// Minimum warm-up (in training frames) for the path-trace bridge correction.
///
/// The ramp is driven by the fraction of the grid the training batches have covered,
/// not by wall-clock frames: the correction opens only once, on average, every grid
/// cell has been drawn into the training set at least once
/// (`ceil(grid_count / train_samples)` training frames; 1800 at 2560x1440,
/// res_div=1, train_samples=2048).  `PATH_BRIDGE_WARMUP_TRAIN` is the floor for
/// tiny grids. `train_steps` is the session's completed-training-frame counter
/// (reset to 0 by the cache reset a bridge mode change forces); 16 frames was the
/// old wave-1 ramp and 240 the old fixed warm-up (~4 s at 60 fps), both of which
/// opened the correction while most cells had never been supervised.
pub const PATH_BRIDGE_WARMUP_TRAIN: i64 = 240;

/// Training frames after which every grid cell has been trained once on average.
#[must_use]
pub fn path_bridge_full_coverage_train_steps(grid_count: u32, train_samples: u32) -> i64 {
    let per_frame = u64::from(train_samples.max(1));
    let needed = u64::from(grid_count).div_ceil(per_frame).max(1);
    needed.max(PATH_BRIDGE_WARMUP_TRAIN as u64) as i64
}

/// Smoothstep over training coverage `train_steps * train_samples / grid_count`.
fn path_bridge_ramp(train_steps: i64, grid_count: u32, train_samples: u32) -> f32 {
    let full = path_bridge_full_coverage_train_steps(grid_count, train_samples).max(1) as f32;
    let t = (train_steps.max(0) as f32 / full).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Measured confidence of the bridge prediction, from the last completed readback.
///
/// The path-trace target is stochastic, so a perfect predictor still has a non-zero
/// hold-out error: the per-slot frame-to-frame target drift (`rel_drift_heldout`) is the
/// irreducible Monte-Carlo noise floor. `rel_l1_heldout` is the prediction error against
/// the same targets with the same denominator. Their ratio says how much of the measured
/// error is noise rather than predictor bias:
///
///   confidence = (noise / error)^2   (clamped; 1 when error <= noise, 0 without data)
///
/// A cache that is far from converged therefore gets a proportionally smaller correction
/// even after the warmup ramp has finished, and an unreadable diagnostics buffer (no
/// completed readback, no drift pairs, non-finite values) disables the correction.
fn path_bridge_confidence(diag: NrcDiag) -> f32 {
    if !diag.valid || diag.n_heldout <= 0 || diag.n_drift <= 0 {
        return 0.0;
    }
    let error = diag.rel_l1_heldout;
    let noise = diag.rel_drift_heldout;
    if !error.is_finite() || !noise.is_finite() || error <= 0.0 || noise <= 0.0 {
        return 0.0;
    }
    let ratio = (noise / error).clamp(0.0, 1.0);
    ratio * ratio
}

/// Environment variable for the opt-in deterministic gate test control (F-013-A).
///
/// Unset (or empty) leaves the production gate path completely unchanged. A finite value in
/// `[0, 1]` forces the path-trace bridge correction gate (`Misc5.z`) to that value on every
/// bridge frame and holds the cache state reset-free after the bridge-entry reset, so two
/// separate runs that differ only in this value (for example `1` vs `0`) can be compared
/// frame-for-frame without the coverage ramp or the confidence readback moving the gate. See
/// `renderer/docs/NRC-PATH-BRIDGE-TUNING.md` for the semantics and bench invocation.
pub const NRC_FIXED_GATE_ENV: &str = "DX12_NRC_FIXED_GATE";

/// Parsed value of [`NRC_FIXED_GATE_ENV`]. `Invalid` is kept distinct from `Unset` so a typo
/// can be reported once instead of silently looking like a default run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FixedGateEnv {
    Unset,
    Invalid,
    Fixed(f32),
}

/// Parse the raw environment value without touching the process environment.
///
/// Only finite values in `[0, 1]` are accepted; surrounding whitespace is ignored and an empty
/// value means "unset". `-0.0` is canonicalised to `0.0` so it matches the shader's `> 0.0`
/// closed-gate test the same way a textual `0` does.
fn parse_fixed_gate(raw: Option<&str>) -> FixedGateEnv {
    let Some(raw) = raw else {
        return FixedGateEnv::Unset;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return FixedGateEnv::Unset;
    }
    match trimmed.parse::<f32>() {
        Ok(value) if value.is_finite() && (0.0..=1.0).contains(&value) => {
            FixedGateEnv::Fixed(if value == 0.0 { 0.0 } else { value })
        }
        _ => FixedGateEnv::Invalid,
    }
}

/// Read [`NRC_FIXED_GATE_ENV`] once per process. An unparseable value is logged once and
/// treated as unset, so the default behaviour is preserved for any bad input.
fn fixed_gate_override() -> Option<f32> {
    static PARSED: OnceLock<FixedGateEnv> = OnceLock::new();
    static INVALID_LOGGED: OnceLock<()> = OnceLock::new();
    let parsed =
        *PARSED.get_or_init(|| parse_fixed_gate(std::env::var(NRC_FIXED_GATE_ENV).ok().as_deref()));
    match parsed {
        FixedGateEnv::Fixed(value) => Some(value),
        FixedGateEnv::Unset => None,
        FixedGateEnv::Invalid => {
            if INVALID_LOGGED.set(()).is_ok() {
                evidence(format!(
                    "[dx12-nrc-gi] ignoring {NRC_FIXED_GATE_ENV}: expected a finite number in \
                     [0,1]; the default ramp*confidence gate path is unchanged"
                ));
            }
            None
        }
    }
}

/// Effective path-trace bridge correction gate written to `Misc5.z`.
///
/// With no test control this is the production `coverage ramp * measured confidence`; with
/// `DX12_NRC_FIXED_GATE` set it is the fixed value, independent of training progress and of
/// the (possibly stale or still-warming) hold-out diagnostics.
fn bridge_gate_value(
    train_steps: i64,
    grid_count: u32,
    train_samples: u32,
    bridge_confidence: f32,
    fixed_gate: Option<f32>,
) -> f32 {
    match fixed_gate {
        Some(value) => {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        None => path_bridge_ramp(train_steps, grid_count, train_samples) * bridge_confidence,
    }
}

/// Apply the fixed-gate reset lock to one frame's raw reset decision.
///
/// Returns `(effective, suppressed_by_lock)`. While the lock is held the effective outcome is
/// always `None` (the provider never sees `FFX_RADIANCE_CACHE_RESET`, `train_steps` and the
/// scene box keep running) and the raw outcome is returned as suppressed so the caller can
/// clear `reset_next` and log it. With the lock off, the raw outcome passes through unchanged.
fn fixed_gate_lock_outcome(
    outcome: Option<ResetOutcome>,
    lock_active: bool,
) -> (Option<ResetOutcome>, Option<ResetOutcome>) {
    if lock_active {
        (None, outcome)
    } else {
        (outcome, None)
    }
}

/// Whether the fixed-gate reset lock drops this frame's reset decision.
///
/// The control only exists on the path-trace bridge route; hybrid NRC keeps the frozen reset
/// logic. `locked` is false on the bridge-entry frame (so that frame's one init reset is
/// applied) and becomes true only after that frame has been recorded.
fn fixed_gate_lock_active(bridge: bool, control_active: bool, locked: bool) -> bool {
    bridge && control_active && locked
}

/// Whether this is the bridge-entry frame on which the fixed-gate lock arms.
///
/// Arming is evaluated after the bridge-entry reset has been handled, so the entry frame itself
/// is never locked (its `reset_next = true` init reset still reaches the provider and gives the
/// NRC cache a clean start) and every following frame of the bridge session is reset-free.
fn fixed_gate_should_arm(
    bridge: bool,
    bridge_entered: bool,
    control_active: bool,
    locked: bool,
) -> bool {
    bridge && bridge_entered && control_active && !locked
}

/// Which NRC stages are actually consumed this frame.
///
/// In path-trace bridge mode at the normal composite view (`debug_view == 0`)
/// the only output the path composite reads is `GiTex` (the bridge correction).
/// Two hybrid-only stages are then dead work over the whole grid and are
/// skipped on the host:
///
/// * `NrcGiCalib` — the per-cell albedo/energy calibration that feeds the
///   hybrid in-place blend (`prediction * albedo * ratio`). The bridge
///   correction is a display-relative residual and never reads `cal_k_amb`,
///   `cal_k_sun` or `cal_ratio`.
/// * `NrcCopyPredictions` — the prediction texture for the hybrid composite.
///   The path-trace composite (`NRC_PATH_ADD_PS`) samples only `GiTex`; the
///   hybrid path runs the copy again on the first non-bridge frame.
///
/// `emit_full_grid_targets` mirrors `NrcBridgeDeferredTargets()` in the shader:
/// with the correction gate closed (`Misc5.z = ramp * confidence <= 0` at the
/// normal view) Stage D2 writes zero and reads no per-cell target, so only the
/// hold-out/training cells need a filtered target and `NrcEmitGrid` skips
/// `PathBridgeCellTarget` for the rest of the grid.  With the gate open every
/// cell is read by the upsampler and the full grid is filtered.  Debug views
/// keep every stage and the full target grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BridgeStagePlan {
    calibration: bool,
    copy_predictions: bool,
    emit_full_grid_targets: bool,
}

fn bridge_stage_plan(bridge: bool, debug_view: u32, bridge_gate: f32) -> BridgeStagePlan {
    if !bridge || debug_view != 0 {
        return BridgeStagePlan {
            calibration: true,
            copy_predictions: true,
            emit_full_grid_targets: true,
        };
    }
    BridgeStagePlan {
        calibration: false,
        copy_predictions: false,
        // `!(gate > 0)` matches the shader's `!(Misc5.z > 0.0)`, including NaN.
        emit_full_grid_targets: bridge_gate > 0.0,
    }
}

/// Environment variable for the experimental closed-gate inference cadence.
///
/// Unset, empty or `1` keeps full-grid inference on every frame where the bridge correction gate
/// is closed (the frozen behaviour, except for the semantics-preserving idle skip in
/// [`provider_pass_plan`]). A value `N` in `2..=600` runs full-grid inference only when
/// `frame % N == 0` while the normal-view bridge gate is at or below
/// [`NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV`] (default `0`, i.e. exactly closed). Training,
/// hold-out tracing, the coverage ramp and the gate computation continue on every frame, and
/// the first frame with a gate above the threshold runs full inference again. This is an
/// experiment switch, default off, until an in-world A/B validates it.
pub const NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV: &str = "DX12_NRC_CLOSED_GATE_INFERENCE_CADENCE";

/// Upper bound accepted by [`NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV`]. Large enough to suppress
/// nearly all warm-up inference, small enough that the counter and log formatting stay bounded.
const NRC_CLOSED_GATE_INFERENCE_CADENCE_MAX: u32 = 600;

/// Parsed value of [`NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV`]. `Invalid` is kept distinct from
/// `Unset` so a typo is reported once instead of silently looking like a default run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InferenceCadenceEnv {
    Unset,
    Invalid,
    Cadence(u32),
}

/// Parse the raw environment value without touching the process environment.
///
/// Empty/whitespace means unset. Only decimal integers in `1..=600` are accepted; every other
/// value (including `0`, negatives, fractions and non-numeric text) is rejected.
fn parse_inference_cadence(raw: Option<&str>) -> InferenceCadenceEnv {
    let Some(raw) = raw else {
        return InferenceCadenceEnv::Unset;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return InferenceCadenceEnv::Unset;
    }
    match trimmed.parse::<u32>() {
        Ok(value) if (1..=NRC_CLOSED_GATE_INFERENCE_CADENCE_MAX).contains(&value) => {
            InferenceCadenceEnv::Cadence(value)
        }
        _ => InferenceCadenceEnv::Invalid,
    }
}

/// Read [`NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV`] once per process. An unparseable value is
/// logged once and treated as `1`, so the default behaviour is preserved for any bad input.
fn closed_gate_inference_cadence() -> u32 {
    static PARSED: OnceLock<InferenceCadenceEnv> = OnceLock::new();
    static INVALID_LOGGED: OnceLock<()> = OnceLock::new();
    let parsed = *PARSED.get_or_init(|| {
        parse_inference_cadence(
            std::env::var(NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV)
                .ok()
                .as_deref(),
        )
    });
    match parsed {
        InferenceCadenceEnv::Unset => 1,
        InferenceCadenceEnv::Cadence(value) => value,
        InferenceCadenceEnv::Invalid => {
            if INVALID_LOGGED.set(()).is_ok() {
                evidence(format!(
                    "[dx12-nrc-gi] ignoring {NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV}: expected an \
                     integer in [1,{NRC_CLOSED_GATE_INFERENCE_CADENCE_MAX}]; closed-gate inference \
                     cadence stays 1 (every frame)"
                ));
            }
            1
        }
    }
}

/// Environment variable for the experimental "effectively closed" correction-gate threshold.
///
/// Unset, empty or `0` preserves the exact-zero semantics: only `!(gate > 0.0)` counts as closed
/// for the cadence. A finite value in `0..=0.1` treats `gate <= threshold` as effectively closed
/// for cadence skipping; any gate above the threshold runs full inference. Values outside the
/// range, non-finite values and non-numeric text are rejected and treated as `0`, with one log
/// line. This is an experiment switch, default off; it pairs with
/// [`NRC_CLOSED_GATE_INFERENCE_CADENCE_ENV`] (with cadence `1` a training frame still runs full
/// inference).
pub const NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV: &str = "DX12_NRC_CLOSED_GATE_INFERENCE_MAX_GATE";

/// Largest accepted value of [`NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV`]. At `0.1` the shader's
/// bounded bridge correction is at most `0.04 * 0.1 = 0.004` of the display-linear pixel value
/// (0.4 %), and the experiment is explicitly opt-in.
const NRC_CLOSED_GATE_INFERENCE_MAX_GATE_LIMIT: f32 = 0.1;

/// Parsed value of [`NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV`]. `Invalid` is kept distinct from
/// `Unset` so a typo is reported once instead of silently looking like a default run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum InferenceMaxGateEnv {
    Unset,
    Invalid,
    MaxGate(f32),
}

/// Parse the raw environment value without touching the process environment.
///
/// Empty/whitespace means unset. Only finite values in `0..=0.1` are accepted; `-0.0` is
/// canonicalised to `0.0`. Anything else is rejected rather than clamped into use.
fn parse_inference_max_gate(raw: Option<&str>) -> InferenceMaxGateEnv {
    let Some(raw) = raw else {
        return InferenceMaxGateEnv::Unset;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return InferenceMaxGateEnv::Unset;
    }
    match trimmed.parse::<f32>() {
        Ok(value)
            if value.is_finite()
                && (0.0..=NRC_CLOSED_GATE_INFERENCE_MAX_GATE_LIMIT).contains(&value) =>
        {
            InferenceMaxGateEnv::MaxGate(if value == 0.0 { 0.0 } else { value })
        }
        _ => InferenceMaxGateEnv::Invalid,
    }
}

/// Read [`NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV`] once per process. An unparseable value is
/// logged once and treated as `0.0`, so the default exact-zero behaviour is preserved.
fn closed_gate_inference_max_gate() -> f32 {
    static PARSED: OnceLock<InferenceMaxGateEnv> = OnceLock::new();
    static INVALID_LOGGED: OnceLock<()> = OnceLock::new();
    let parsed = *PARSED.get_or_init(|| {
        parse_inference_max_gate(
            std::env::var(NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV)
                .ok()
                .as_deref(),
        )
    });
    match parsed {
        InferenceMaxGateEnv::Unset => 0.0,
        InferenceMaxGateEnv::MaxGate(value) => value,
        InferenceMaxGateEnv::Invalid => {
            if INVALID_LOGGED.set(()).is_ok() {
                evidence(format!(
                    "[dx12-nrc-gi] ignoring {NRC_CLOSED_GATE_INFERENCE_MAX_GATE_ENV}: expected a \
                     finite number in [0,{NRC_CLOSED_GATE_INFERENCE_MAX_GATE_LIMIT}]; closed-gate \
                     threshold stays 0 (exact-zero semantics)"
                ));
            }
            0.0
        }
    }
}

/// Effective bridge correction gate after the opt-in "effectively closed" deadband.
///
/// The default `max_gate = 0.0` returns `raw_gate` unchanged, preserving the exact-zero
/// semantics. With a positive threshold, a normal-view bridge gate in `(0, max_gate]` is
/// written to `Misc5.z` as `0.0`: the shader takes its exact-zero early-out, and the host's
/// stage/pass plans see a closed gate. Any gate above the threshold is returned unchanged and
/// restores full inference and the full shader correction. Hybrid NRC and debug views are never
/// clamped, nor are non-positive/NaN gates (which the shader already treats as closed).
///
/// The deadband means a cadence-skipped frame never asks the shader to read a stale `PredOut`
/// or stale per-cell grid tables: the frame renders exactly the closed-gate zero correction.
/// The largest clamped-away correction is bounded by the shader's `PATH_BRIDGE_MAX_REL = 0.04`
/// times the gate, i.e. at most `0.04 * max_gate` of the display-linear pixel value (`0.0008`
/// at the default A/B suggestion `0.02`, `0.004` at the accepted maximum `0.1`).
fn effective_bridge_gate(bridge: bool, debug_view: u32, raw_gate: f32, max_gate: f32) -> f32 {
    let max_gate = if max_gate.is_finite() {
        max_gate.clamp(0.0, NRC_CLOSED_GATE_INFERENCE_MAX_GATE_LIMIT)
    } else {
        0.0
    };
    if bridge
        && debug_view == 0
        && max_gate > 0.0
        && raw_gate.is_finite()
        && raw_gate > 0.0
        && raw_gate <= max_gate
    {
        0.0
    } else {
        raw_gate
    }
}

/// The provider work actually dispatched for one frame.
///
/// `training` is independent of `inference`: the provider's TRAINING pass consumes the
/// hold-out/training records written by `NrcTraceSamples` (`TrainIn`, `TrainTarget`,
/// `Counters[1]`), not the full-grid `PredIn` batch that only the INFERENCE pass evaluates.
/// `dispatch` is false only when none of inference, training or reset is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProviderPassPlan {
    dispatch: bool,
    inference: bool,
    training: bool,
}

/// Decide the provider and full-grid inference work for one frame.
///
/// `bridge_gate` is the **effective** gate after [`effective_bridge_gate`]. In path-trace bridge
/// mode at the normal composite view with that gate closed (`!(gate > 0.0)`, matching the
/// shader's `!(Misc5.z > 0.0)`):
///
/// * a reset frame still runs full inference (reset is rare and must not depend on a cadence);
/// * with the default cadence (`1`) a training frame keeps the frozen full inference pass, while
///   a frame with no training queued skips inference and the provider dispatch entirely — the
///   provider output is provably unread because `NrcModulate` writes the closed-gate early-out;
/// * with a cadence `N > 1` full inference runs only when `frame % N == 0`; every other closed
///   gate frame still runs TRAINING if it is a training frame.
///
/// Hybrid NRC, debug views, any positive effective gate and any reset frame keep the frozen
/// full-grid inference. NaN and negative gates count as closed exactly like the shader.
#[allow(clippy::too_many_arguments)]
fn provider_pass_plan(
    bridge: bool,
    debug_view: u32,
    bridge_gate: f32,
    do_train: bool,
    reset: bool,
    closed_gate_cadence: u32,
    frame: u64,
) -> ProviderPassPlan {
    let closed_gate = bridge && debug_view == 0 && !(bridge_gate > 0.0);
    let cadence = u64::from(closed_gate_cadence.max(1));
    let inference = if !closed_gate || reset {
        true
    } else if cadence > 1 {
        frame % cadence == 0
    } else {
        // Default cadence: preserve the frozen full inference on every training frame and skip
        // only a genuinely idle closed-gate frame (no training queued, no reset).
        do_train
    };
    let training = do_train;
    ProviderPassPlan {
        dispatch: inference || training || reset,
        inference,
        training,
    }
}

/// Whether the previous frame's readback should be submitted.
///
/// A frame recorded without provider inference leaves `PredOut` stale; its metric must never
/// become the diagnostic/confidence input that opens the correction gate. Only a frame that ran
/// inference (`previous_inference`) and has not already got a copy in flight is submitted.
fn readback_copy_due(previous_frame: u64, read_pending: bool, previous_inference: bool) -> bool {
    previous_frame > 0 && !read_pending && previous_inference
}

/// Fill the 544-byte cbuffer exactly like `nrc_gi.cpp:1734-1791`.
#[allow(clippy::too_many_arguments)]
fn build_params(
    config: &NrcConfig,
    camera: NrcLiveCamera,
    state: &NrcFrameState,
    render: (u32, u32),
    grid: (u32, u32),
    grid_count: u32,
    holdout: u32,
    effective_train: u32,
    train_base: f32,
    frame: u64,
    do_train: bool,
) -> NrcGpuParams {
    let mut params = NrcGpuParams {
        inv_view_proj: camera.inv_view_proj,
        ..NrcGpuParams::default()
    };
    params.camera_pos = [
        camera.position[0],
        camera.position[1],
        camera.position[2],
        1.0,
    ];
    params.sun_dir = [
        camera.sun_direction[0],
        camera.sun_direction[1],
        camera.sun_direction[2],
        0.0,
    ];
    params.sun_color = [
        1.00 * config.sun_strength,
        0.96 * config.sun_strength,
        0.88 * config.sun_strength,
        0.0,
    ];
    params.sky_color = [
        0.62 * config.sky_strength,
        0.74 * config.sky_strength,
        0.98 * config.sky_strength,
        0.0,
    ];
    params.bounds_lower = [
        state.bbox_lower[0],
        state.bbox_lower[1],
        state.bbox_lower[2],
        0.0,
    ];
    params.bounds_upper = [
        state.bbox_upper[0],
        state.bbox_upper[1],
        state.bbox_upper[2],
        0.0,
    ];
    params.dims = [
        render.0 as f32,
        render.1 as f32,
        grid.0 as f32,
        grid.1 as f32,
    ];
    params.misc0 = [
        config.roughness,
        config.albedo,
        (frame & 0x00FF_FFFF) as f32,
        config.max_ray_dist,
    ];
    params.misc1 = [
        grid_count as f32,
        holdout as f32,
        effective_train as f32,
        train_base,
    ];
    let epoch_seed = (((frame / u64::from(config.holdout_epoch.max(1))) as u32)
        .wrapping_mul(2_654_435_761))
        & 0x00FF_FFFF;
    params.misc2 = [
        config.normal_offset,
        config.max_radiance,
        epoch_seed as f32,
        if do_train { 1.0 } else { 0.0 },
    ];
    params.misc3 = [
        config.gi_fraction,
        config.gi_mask_depth.max(1e-5),
        config.gi_mask_normal.clamp(0.0, 0.999),
        config.display_gamma.max(1.0),
    ];
    params.misc4 = [
        config.gain.max(0.0),
        config.albedo_prior.clamp(0.02, 1.0),
        config.debug_view as f32,
        state.cal_k_amb,
    ];
    params.misc5 = [
        state.cal_k_sun,
        state.cal_ratio,
        if state.cal_valid { 1.0 } else { 0.0 },
        0.0,
    ];
    // Local block lights are deferred in this milestone: LightMisc.x = 0 disables the block and
    // the shader's `LocalLights` returns 0. Allocated block stays zeroed.
    params.light_misc = [0.0, 0.0, 0.0, 0.0];
    params
}

/// Parse the frozen readback layout and reduce the Stage-D2 calibration sums
/// (`nrc_gi.cpp:1288-1424`). This is pure so the CPU tests can pin it.
fn consume_readback(
    bytes: &[u8],
    frame: u64,
    state: &mut NrcFrameState,
    config: &NrcConfig,
) -> NrcDiag {
    let u32_at = |offset: usize| -> u32 {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    let f32_at = |offset: usize| -> f32 { f32::from_bits(u32_at(offset)) };
    let words = [u32_at(0), u32_at(4), u32_at(8), u32_at(12)];
    let mut metric = [0.0f32; 16];
    for (index, value) in metric.iter_mut().enumerate() {
        *value = f32_at(16 + index * 4);
    }
    let mut pred_out0 = [0.0f32; 4];
    for (index, value) in pred_out0.iter_mut().enumerate() {
        *value = f32_at(80 + index * 4);
    }
    let mut pred_in0 = [0.0f32; 12];
    for (index, value) in pred_in0.iter_mut().enumerate() {
        *value = f32_at(96 + index * 4);
    }
    let mut cal = [0.0f32; (NRC_CAL_GROUPS * NRC_CAL_ACC) as usize];
    for (index, value) in cal.iter_mut().enumerate() {
        *value = f32_at(NRC_READBACK_CAL_OFFSET as usize + index * 4);
    }

    let mut diag = NrcDiag {
        valid: true,
        frame,
        counter_inference: words[0],
        counter_training: words[1],
        canary_clear: words[2],
        canary_grid_count: words[3],
        grid_samples: state.grid_count as i32,
        train_samples: state.train_samples as i32,
        holdout_samples: state.holdout_samples as i32,
        shader_grid_count: metric[8] as i32,
        shader_grid_w: metric[9] as i32,
        shader_render_w: metric[10] as i32,
        pred_out0,
        pred_in0,
        n_heldout: metric[3] as i32,
        n_train: metric[7] as i32,
        n_drift: metric[12] as i32,
        resets: state.resets,
        learning_rate: state.last_lr,
        ..NrcDiag::default()
    };
    if diag.n_heldout > 0 {
        diag.rel_l1_heldout = metric[0] / diag.n_heldout as f32;
        diag.abs_l1_heldout = metric[1] / diag.n_heldout as f32;
        diag.mean_target_heldout = metric[2] / diag.n_heldout as f32;
        state.push_heldout(diag.rel_l1_heldout);
    }
    if diag.n_train > 0 {
        diag.rel_l1_train = metric[4] / diag.n_train as f32;
        diag.abs_l1_train = metric[5] / diag.n_train as f32;
        diag.mean_target_train = metric[6] / diag.n_train as f32;
    }
    if diag.n_drift > 0 {
        diag.rel_drift_heldout = metric[11] / diag.n_drift as f32;
    }
    diag.rel_l1_heldout_rolling = state.heldout_rolling();
    diag.n_rolling = state.held_ring_count as i32;

    // ---- Stage D2 calibration reduction ---------------------------------
    let mut sum = [0.0f32; NRC_CAL_ACC as usize];
    for group in 0..NRC_CAL_GROUPS as usize {
        for index in 0..NRC_CAL_ACC as usize {
            sum[index] += cal[group * NRC_CAL_ACC as usize + index];
        }
    }
    let prior = config.albedo_prior.clamp(0.02, 1.0);
    let n_lit = sum[4];
    let n_sh = sum[7];
    let mean_lit = if n_lit > 0.5 { sum[3] / n_lit } else { 0.0 };
    let mean_sh = if n_sh > 0.5 { sum[6] / n_sh } else { 0.0 };
    let mut k_amb = state.cal_k_amb;
    let mut k_sun = state.cal_k_sun;
    if mean_sh > 1e-4 {
        k_amb = mean_sh / prior;
        if n_lit > 0.5 {
            let mean_ndl = sum[5] / n_lit;
            let sun = mean_lit / prior - k_amb;
            if mean_ndl > 0.05 && sun > 0.0 {
                k_sun = sun / mean_ndl;
            }
        }
    }
    state.cal_k_amb = k_amb.clamp(1e-3, 8.0);
    state.cal_k_sun = k_sun.clamp(0.0, 32.0);
    let sum_a = sum[0];
    let n_a = sum[1];
    let sum_s = sum[2];
    if sum_a > 1e-5 && n_a > 16.0 {
        let fraction = config.gi_fraction.clamp(0.0, 1.0);
        let raw = fraction * sum_s / sum_a;
        state.cal_ratio = if state.cal_valid {
            state.cal_ratio * 0.9 + raw * 0.1
        } else {
            raw
        };
        state.cal_valid = true;
    }
    let mean = |sum: f32, count: f32| if count > 0.5 { sum / count } else { 0.0 };
    state.gi_term_flat = mean(sum[8], sum[9]);
    state.gi_scene_flat = mean(sum[10], sum[9]);
    state.gi_term_shadow = mean(sum[11], sum[12]);
    state.gi_scene_shadow = mean(sum[13], sum[12]);
    state.gi_term_side = mean(sum[14], sum[15]);
    state.gi_scene_side = mean(sum[16], sum[15]);
    state.gi_term_corner = mean(sum[17], sum[18]);
    state.gi_scene_corner = mean(sum[19], sum[18]);
    state.gi_mean_scene_lit = mean_lit;
    state.gi_mean_scene_shadow = mean_sh;
    state.gi_cal_samples = (n_a + 0.5) as i32;
    diag.gi_ratio = state.cal_ratio;
    diag.gi_k_amb = state.cal_k_amb;
    diag.gi_k_sun = state.cal_k_sun;
    diag.gi_term_flat = state.gi_term_flat;
    diag.gi_scene_flat = state.gi_scene_flat;
    diag.gi_term_shadow = state.gi_term_shadow;
    diag.gi_scene_shadow = state.gi_scene_shadow;
    diag.gi_term_side = state.gi_term_side;
    diag.gi_scene_side = state.gi_scene_side;
    diag.gi_term_corner = state.gi_term_corner;
    diag.gi_scene_corner = state.gi_scene_corner;
    diag.gi_mean_scene_lit = state.gi_mean_scene_lit;
    diag.gi_mean_scene_shadow = state.gi_mean_scene_shadow;
    diag.gi_cal_samples = state.gi_cal_samples;
    diag.gi_cal_groups = NRC_CAL_GROUPS as i32;
    diag
}

impl NrcRuntime {
    /// The first NRC entry whose build-time DXIL artifact is missing (a DXC-less build).
    fn missing_artifact(&self) -> Option<&'static str> {
        NRC_ENTRY_NAMES
            .iter()
            .find(|entry| {
                redstone_shaders::find_shader_entry(redstone_shaders::ShaderId::NrcGi, entry)
                    .is_none()
            })
            .copied()
    }

    /// Find or create the live GPU state for `render`, checking the context's create-time budgets.
    ///
    /// Old sizes are retained so a command list recorded before a resize can still reference their
    /// resources; the number of distinct sizes in a session is small.
    fn ensure_live_state(
        &mut self,
        device: &Device,
        render: (u32, u32),
    ) -> Result<usize, FfxError> {
        let (grid_w, grid_h, grid_count) = plan_grid(render.0, render.1, self.config.res_div);
        let required = grid_count
            .saturating_add(self.config.holdout_samples)
            .saturating_add(self.config.train_samples);
        let (capacity_inference, capacity_training) = self.capacities();
        if required > capacity_inference {
            let reason = format!(
                "render {}x{} needs {required} prediction records but the context was created for \
                 {capacity_inference}",
                render.0, render.1
            );
            evidence(format!("[dx12-nrc-gi] {reason}"));
            return Err(FfxError::ContextRecreateRequired { reason });
        }
        if let Some(index) = self
            .live
            .iter()
            .position(|state| state.width == render.0 && state.height == render.1)
        {
            return Ok(index);
        }
        if let Some(missing) = self.missing_artifact() {
            let message = format!(
                "NRC live shader artifact '{missing}' is unavailable (the build ran without \
                 dxc.exe); the live frame path cannot run"
            );
            evidence(format!("[dx12-nrc-gi] {message}"));
            self.live_error = Some(message.clone());
            return Err(FfxError::Argument { message });
        }
        let state = NrcLiveState::create(
            device,
            render,
            (grid_w, grid_h),
            grid_count,
            self.config.holdout_samples.max(1),
            capacity_training,
        )?;
        self.live.push(state);
        self.live_error = None;
        Ok(self.live.len() - 1)
    }

    /// Record one whole NRC frame: stages A–D and the provider inference/training on `inputs`.
    ///
    /// The seven kernels run in the frozen order (`nrc_gi.cpp:1910-2017`): clear counters → emit
    /// grid → trace samples → provider dispatch → UAV barrier → rebind → metric → copy predictions
    /// → calib → modulate. The caller owns all four textures and the command list; the runtime only
    /// records. Readback is polled, never waited on.
    pub fn record_frame(
        &mut self,
        device: &Device,
        inputs: &mut NrcFrameInputs<'_>,
    ) -> Result<NrcFrameStats, FfxError> {
        let (width, height) = inputs.render_size;
        if width == 0 || height == 0 {
            return Err(FfxError::Argument {
                message: "NRC frame: render size must be non-zero".to_owned(),
            });
        }
        if inputs.tlas_gpu_va == 0 {
            return Err(FfxError::Argument {
                message: "NRC frame: no TLAS available (no chunk geometry built yet)".to_owned(),
            });
        }
        let depth_format = inputs.depth.dxgi_format().0 as u32;
        // D32_FLOAT, R32_FLOAT, R32_TYPELESS — the frozen depth contract.
        if !matches!(depth_format, 39..=41) {
            return Err(FfxError::Argument {
                message: format!(
                    "NRC frame: depth buffer is DXGI {depth_format}, not a 32-bit float depth"
                ),
            });
        }
        if inputs.scene_color.dxgi_format().0 as u32 != DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32 {
            return Err(FfxError::Argument {
                message: "NRC frame: scene colour is not RGBA8_UNORM".to_owned(),
            });
        }
        let prediction_format = inputs.prediction.dxgi_format().0 as u32;
        let composite_format = inputs.composite.dxgi_format().0 as u32;
        let half_float = DXGI_FORMAT_R16G16B16A16_FLOAT.0 as u32;
        if prediction_format != half_float || composite_format != half_float {
            return Err(FfxError::Argument {
                message: format!(
                    "NRC frame: prediction/composite must be RGBA16_FLOAT (got \
                     {prediction_format}/{composite_format})"
                ),
            });
        }
        if let Some(path_indirect) = inputs.path_indirect {
            if path_indirect.dxgi_format().0 as u32 != half_float {
                return Err(FfxError::Argument {
                    message: "NRC frame: path-trace indirect signal must be RGBA16_FLOAT"
                        .to_owned(),
                });
            }
            if path_indirect.width() != width || path_indirect.height() != height {
                return Err(FfxError::Argument {
                    message: format!(
                        "NRC frame: path-trace indirect signal is {}x{}, render size is \
                         {width}x{height}",
                        path_indirect.width(),
                        path_indirect.height()
                    ),
                });
            }
        }
        if let Some(guides) = inputs.path_guides {
            for (what, guide) in [
                ("normal", guides.normal),
                ("albedo/roughness", guides.albedo),
            ] {
                if guide.dxgi_format().0 as u32 != half_float {
                    return Err(FfxError::Argument {
                        message: format!(
                            "NRC frame: path-primary {what} guide must be RGBA16_FLOAT"
                        ),
                    });
                }
                if guide.width() != width || guide.height() != height {
                    return Err(FfxError::Argument {
                        message: format!(
                            "NRC frame: path-primary {what} guide is {}x{}, render size is \
                             {width}x{height}",
                            guide.width(),
                            guide.height()
                        ),
                    });
                }
            }
        }
        if inputs.path_indirect.is_some() && inputs.path_guides.is_none() {
            return Err(FfxError::Argument {
                message: "NRC frame: the path-trace bridge requires both path-primary guide \
                          textures (t4/t5); refusing to mix path targets with raster-only inputs"
                    .to_owned(),
            });
        }
        if !self.is_ready() {
            return Err(FfxError::NrcNotReady {
                reason: self.status_text(),
            });
        }
        let state_index = self.ensure_live_state(device, (width, height))?;
        // Parse any completed readback before this frame's parameters are built: the calibration
        // constants it derives are the ones this frame's GiCalib/GiModulate consume (one-frame lag,
        // exactly like the frozen host).
        self.poll_diag();
        // Bridge confidence from the diagnostics just parsed (one-frame lag as well). It is
        // only consumed when `inputs.path_indirect` is present below; hybrid NRC ignores it.
        let bridge_confidence = path_bridge_confidence(self.diag);
        // Opt-in `DX12_NRC_FIXED_GATE` test control: `None` (unset/invalid) keeps the production
        // gate and reset logic bit-for-bit unchanged.
        let fixed_gate = fixed_gate_override();

        let NrcRuntime {
            config,
            library,
            context,
            buffers,
            live,
            frame_state,
            live_frames,
            last_frame_log,
            disabled,
            provider,
            provider_promoted,
            path_bridge_active,
            update_counters,
            ..
        } = self;
        let cfg = *config;
        let buffers = buffers.as_ref().ok_or_else(|| FfxError::NrcNotReady {
            reason: "no provider buffers".to_owned(),
        })?;
        let library = library.as_ref().ok_or(FfxError::NotLoaded)?;
        let context = context.as_ref().ok_or(FfxError::NotLoaded)?;
        let state = &mut live[state_index];

        // Path-trace bridge mode is driven purely by the caller handing us this frame's path
        // indirect-diffuse signal. A route change (hybrid <-> path trace) invalidates the cache:
        // hybrid targets and path targets are different distributions and mixing them would make
        // the prediction (and the additive correction) meaningless for a warm-up window.
        let bridge = inputs.path_indirect.is_some();
        let bridge_entered = bridge && !*path_bridge_active;
        if bridge != *path_bridge_active {
            *path_bridge_active = bridge;
            frame_state.reset_next = true;
            if bridge {
                evidence(
                    "[dx12-nrc-gi] path-trace bridge ON: training/hold-out targets = path-traced \
                     indirect diffuse; Stage D2 = additive correction (prediction - path signal); \
                     forcing cache reset",
                );
            } else {
                evidence(
                    "[dx12-nrc-gi] path-trace bridge OFF: back to the hybrid traced-target route; \
                     forcing cache reset",
                );
            }
        }
        if !bridge {
            // The bridge session ended: the next bridge entry gets its normal one reset and
            // re-arms the fixed-gate reset lock.
            frame_state.fixed_gate_locked = false;
        }

        // Copy the previous frame's counters/metric/predictions into the readback buffer. The copy
        // list executes between the previous frame's submitted list and this frame's list.
        if readback_copy_due(frame_state.frame, state.read_pending, state.last_inference) {
            state.submit_readback_copy(device, buffers, frame_state.frame)?;
        }

        frame_state.frame += 1;
        let frame = frame_state.frame;
        let camera = inputs.camera.sanitised();
        let bbox_shift = update_scene_box(
            frame_state,
            &cfg,
            camera.position,
            inputs.scene_bounds,
            frame,
        );
        let (camera_delta, sun_deg) =
            measure_motion(frame_state, camera.position, camera.sun_direction);
        frame_state.last_bbox_shift = bbox_shift;
        frame_state.last_camera_delta = camera_delta;
        frame_state.last_sun_deg = sun_deg;
        frame_state.last_motion_reset = inputs.motion_reset;
        let raw_outcome = decide_reset(
            frame_state,
            &cfg,
            bbox_shift,
            camera_delta,
            sun_deg,
            inputs.motion_reset,
            frame,
        );
        // Fixed-gate reset lock: only in bridge mode with the control active and only after the
        // bridge-entry reset has been applied. Any reset the frozen decision asks for from then
        // on (init/config/camera-jump/scene-box/sun-jump/teleport, or a cooldown suppression)
        // is dropped before it reaches the provider or restarts `train_steps`.
        let lock_active =
            fixed_gate_lock_active(bridge, fixed_gate.is_some(), frame_state.fixed_gate_locked);
        let (outcome, lock_suppressed) = fixed_gate_lock_outcome(raw_outcome, lock_active);
        let reset = matches!(outcome, Some(ResetOutcome::Reset { .. }));
        if let Some(ResetOutcome::Reset { reason, detail }) = outcome {
            frame_state.reset_next = false;
            frame_state.train_steps = 0;
            frame_state.last_reset_frame = frame as i64;
            frame_state.resets += 1;
            frame_state.last_reset_reason = Some(reason);
            evidence(format!(
                "[dx12-nrc-gi] RESET #{} at frame {frame}: reason={reason} detail={detail:.4} \
                 (thresholds box={:.4} cam={:.1}blk sun={:.2}deg) | bbox=[{:.0},{:.0},{:.0}]..\
                 [{:.0},{:.0},{:.0}] cam=({:.1},{:.1},{:.1}) sunJump={sun_deg:.3}deg motion={}",
                frame_state.resets,
                cfg.reset_bbox_norm,
                cfg.reset_camera_blocks,
                cfg.reset_sun_deg,
                frame_state.bbox_lower[0],
                frame_state.bbox_lower[1],
                frame_state.bbox_lower[2],
                frame_state.bbox_upper[0],
                frame_state.bbox_upper[1],
                frame_state.bbox_upper[2],
                camera.position[0],
                camera.position[1],
                camera.position[2],
                u8::from(inputs.motion_reset)
            ));
        }
        if let Some(ResetOutcome::Suppressed { reason, detail }) = outcome {
            // The frozen host counts and logs suppressed resets (once every 60) so a scene-change
            // burst cannot hide a reset storm behind the cooldown.
            frame_state.reset_suppressed += 1;
            if frame_state.reset_suppressed % 60 == 1 {
                evidence(format!(
                    "[dx12-nrc-gi] reset suppressed ({reason}, {detail:.4}) - only {} frames \
                     since reset #{} (cooldown {}); {} suppressed so far",
                    frame as i64 - frame_state.last_reset_frame,
                    frame_state.resets,
                    cfg.reset_cooldown,
                    frame_state.reset_suppressed
                ));
            }
        }
        if let Some(suppressed) = lock_suppressed {
            let (reason, detail) = match suppressed {
                ResetOutcome::Reset { reason, detail }
                | ResetOutcome::Suppressed { reason, detail } => (reason, detail),
            };
            frame_state.reset_next = false;
            frame_state.reset_suppressed += 1;
            if frame_state.reset_suppressed % 60 == 1 {
                evidence(format!(
                    "[dx12-nrc-gi] reset suppressed by fixed-gate lock at frame {frame}: would \
                     have been {reason} ({detail:.4}); {} suppressed so far \
                     ({NRC_FIXED_GATE_ENV} active)",
                    frame_state.reset_suppressed
                ));
            }
        }
        if fixed_gate_should_arm(
            bridge,
            bridge_entered,
            fixed_gate.is_some(),
            frame_state.fixed_gate_locked,
        ) {
            // Arm the lock *after* the bridge-entry reset was handled above, so the provider
            // cache starts from a clean init exactly once; every later frame in this bridge
            // session is reset-free.
            frame_state.fixed_gate_locked = true;
            evidence(format!(
                "[dx12-nrc-gi] fixed-gate control ARMED ({NRC_FIXED_GATE_ENV}={:.4}): \
                 bridgeGate is pinned for this bridge session; coverage ramp/confidence bypassed; \
                 cache resets suppressed after the bridge-entry reset (#{} at frame {frame})",
                fixed_gate.unwrap_or(0.0),
                frame_state.resets
            ));
        }
        let do_train = cfg.train_samples > 0 && frame % u64::from(cfg.train_every.max(1)) == 0;
        let effective_train = if do_train { cfg.train_samples } else { 0 };
        // The frozen host computes this frame's rate from the *completed* training-frame count and
        // increments the clock afterwards (`nrc_gi.cpp:1717-1731`), so a half-life is measured in
        // training frames that have already run.
        let learning_rate = scheduled_learning_rate(&cfg, frame_state.train_steps);
        if do_train {
            frame_state.train_steps += 1;
        }
        frame_state.last_lr = learning_rate;
        frame_state.last_do_train = do_train;
        frame_state.grid_count = state.grid_count;
        frame_state.holdout_samples = state.holdout;
        frame_state.train_samples = cfg.train_samples;
        // `((frame * max(trainSamples,1)) % max(gridCount,1))` — exact in f32 at these sizes.
        let train_base = ((u128::from(frame) * u128::from(cfg.train_samples.max(1)))
            % u128::from(state.grid_count.max(1))) as f32;
        let mut params = build_params(
            &cfg,
            camera,
            frame_state,
            (width, height),
            (state.grid_w, state.grid_h),
            state.grid_count,
            state.holdout,
            effective_train,
            train_base,
            frame,
            do_train,
        );
        let mut raw_bridge_gate = 0.0f32;
        if bridge {
            // Misc5.w = bridge flag, Misc5.z = correction gate = training-coverage ramp *
            // measured confidence. The ramp holds the correction at zero until every grid
            // cell has been drawn into the training set once on average (ceil(grid_count /
            // train_samples) frames, min 240); the confidence term additionally fades it while
            // the hold-out error is far above the target's own Monte-Carlo noise.
            params.misc5[3] = 1.0;
            params.misc5[2] = bridge_gate_value(
                frame_state.train_steps,
                state.grid_count,
                cfg.train_samples,
                bridge_confidence,
                fixed_gate,
            );
            raw_bridge_gate = params.misc5[2];
        }
        let closed_gate_cadence = closed_gate_inference_cadence();
        let closed_gate_max_gate = closed_gate_inference_max_gate();
        // Opt-in deadband: a tiny positive gate at or below the threshold is written to the
        // shader as exact zero (closed-gate early-out) and treated as closed by the plans.
        // Default max_gate = 0 leaves raw_bridge_gate byte-for-byte unchanged.
        let effective_gate = effective_bridge_gate(
            bridge,
            cfg.debug_view,
            raw_bridge_gate,
            closed_gate_max_gate,
        );
        params.misc5[2] = effective_gate;
        let stage_plan = bridge_stage_plan(bridge, cfg.debug_view, params.misc5[2]);
        let pass_plan = provider_pass_plan(
            bridge,
            cfg.debug_view,
            params.misc5[2],
            do_train,
            reset,
            closed_gate_cadence,
            frame,
        );
        // SAFETY: `state.params` was mapped for 544 bytes at creation and stays mapped.
        unsafe { params.write_to(state.params_ptr) };

        let list = open_nrc_list(inputs.context)?;
        nrc_transition(inputs.context, inputs.depth, ResourceUse::ShaderRead)?;
        nrc_transition(inputs.context, inputs.scene_color, ResourceUse::ShaderRead)?;
        if let Some(path_indirect) = inputs.path_indirect {
            nrc_transition(inputs.context, path_indirect, ResourceUse::ShaderRead)?;
        }
        // The path-primary guides are written by the path-trace dispatch and left in
        // SHADER_RESOURCE; re-assert that use on the shared state tracker (a no-op in the steady
        // state) and leave them there for the next path-trace dispatch to reclaim as UAV.
        if let Some(guides) = inputs.path_guides {
            nrc_transition(inputs.context, guides.normal, ResourceUse::ShaderRead)?;
            nrc_transition(inputs.context, guides.albedo, ResourceUse::ShaderRead)?;
        }
        nrc_transition(
            inputs.context,
            inputs.prediction,
            ResourceUse::UnorderedAccess,
        )?;
        nrc_transition(
            inputs.context,
            inputs.composite,
            ResourceUse::UnorderedAccess,
        )?;
        state.write_descriptors(device.raw_device(), buffers, inputs);
        state.bind(&list);

        // The five provider buffers are created in COMMON and handed to the provider as UAVs. The
        // frozen host promotes them once, on the first recorded frame (`nrc_gi.cpp:1899-1909`), so
        // the provider's own barriers are the only ones it has to reason about after that. This is
        // the `providerBuffersPromoted` latch, not a per-frame transition.
        if !*provider_promoted {
            *provider_promoted = true;
            for buffer in buffers.all() {
                record_transition(
                    &list,
                    buffer.raw(),
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
            }
            evidence(format!(
                "[dx12-nrc-gi] frame {frame}: promoted the five provider buffers COMMON -> \
                 UNORDERED_ACCESS"
            ));
        }

        // The ten working buffers are created in COMMON for the same reason and need the same
        // one-time promotion: their first kernel is a UAV write and the readback copy asserts
        // `UAV -> COPY_SOURCE`. Creating them in UAV only *looked* right because D3D12 ignores a
        // buffer's UAV creation state (debug layer warning 1328, GPU run
        // RUN-20261214-141420-d69ea3). `submit_readback_copy` only runs once a frame has been
        // recorded, so this transition is always ordered before the first copy.
        if !state.working_promoted {
            state.working_promoted = true;
            for resource in state.working_resources() {
                record_transition(
                    &list,
                    resource,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
            }
            evidence(format!(
                "[dx12-nrc-gi] frame {frame}: promoted the ten live working buffers COMMON -> \
                 UNORDERED_ACCESS"
            ));
        }

        // Stage A: counters + metric, then the grid emission. When the closed-gate plan omits
        // provider inference, the effective shader gate is zero (exact zero, or an opt-in
        // deadband-clamped tiny gate), so the full-grid emission has no consumer: NrcModulate
        // takes its closed-gate early-out and NrcTraceSamples samples its own hold-out/training
        // cells directly.
        state.dispatch(&list, PSO_CLEAR, 1, 1);
        if pass_plan.inference {
            state.dispatch(&list, PSO_EMIT, state.grid_count.div_ceil(64), 1);
        }
        let trace_count = state.holdout + effective_train;
        if trace_count > 0 {
            state.dispatch(&list, PSO_TRACE, trace_count.div_ceil(64), 1);
        }

        // Stage C: the provider (inference, plus training on a training frame).
        let ffx = buffers.ffx();
        let mut flags = 0u32;
        if pass_plan.inference {
            flags |= FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
        }
        if pass_plan.training {
            flags |= FFX_RADIANCE_CACHE_DISPATCH_TRAINING;
        }
        if reset {
            flags |= FFX_RADIANCE_CACHE_RESET;
        }
        if learning_rate > 0.0 {
            flags |= FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE;
        }
        // SAFETY: `library` owns the resolved `ffxDispatch`, `context` is the live NRC context, and
        // `desc` (with the contract-bound buffer records) outlives the call. The SEH shim catches
        // a provider fault. With no inference, training or reset queued there is no dispatch.
        let outcome = if pass_plan.dispatch {
            let desc = DispatchDescRadianceCache {
                header: FfxApiHeader {
                    r#type: FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE,
                    next: ptr::null_mut(),
                },
                command_list: Interface::as_raw(&list),
                prediction_inputs: ffx.prediction_inputs,
                prediction_outputs: ffx.prediction_outputs,
                train_inputs: ffx.train_inputs,
                train_targets: ffx.train_targets,
                sample_counters: ffx.sample_counters,
                flags,
                overrides: RadianceCacheOverrides {
                    learning_rate,
                    weight_smoothing: 0.0,
                },
            };
            unsafe {
                guarded::dispatch_guarded(
                    library,
                    context.raw(),
                    &desc.header as *const FfxApiHeader,
                )
            }
        } else {
            Ok(())
        };
        match outcome {
            Ok(()) => {}
            Err(FfxError::DispatchCrashed) => {
                let reason = "ffxDispatch raised a native exception (SEH)".to_owned();
                *disabled = Some(reason.clone());
                evidence(format!(
                    "[dx12-nrc-gi] {reason}; render={width}x{height} grid={}x{} -> NRC disabled \
                     for this process",
                    state.grid_w, state.grid_h
                ));
                return Err(FfxError::DispatchCrashed);
            }
            Err(error) => {
                evidence(format!(
                    "[dx12-nrc-gi] provider dispatch failed (frame {frame}): {error}"
                ));
                return Err(error);
            }
        }
        if pass_plan.dispatch {
            record_global_uav_barrier(&list);
            // ffxDispatch leaves the provider's root signature and heap bound; take ours back
            // before the remaining kernels (the frozen `bindOurs()`).
            state.bind(&list);
        }

        // Stage B/D: measured error, predictions → reduced-res texture, calibration, composite.
        if pass_plan.inference {
            state.dispatch(&list, PSO_METRIC, 1, 1);
        }
        if stage_plan.copy_predictions {
            state.dispatch(
                &list,
                PSO_COPY_PREDICTIONS,
                state.grid_count.div_ceil(64),
                1,
            );
        }
        if stage_plan.calibration {
            state.dispatch(&list, PSO_CALIB, NRC_CAL_GROUPS, 1);
        }
        state.dispatch(&list, PSO_MODULATE, width.div_ceil(8), height.div_ceil(8));

        nrc_transition(inputs.context, inputs.prediction, ResourceUse::ShaderRead)?;
        nrc_transition(inputs.context, inputs.composite, ResourceUse::ShaderRead)?;
        nrc_transition(inputs.context, inputs.scene_color, ResourceUse::Common)?;
        if let Some(path_indirect) = inputs.path_indirect {
            nrc_transition(inputs.context, path_indirect, ResourceUse::Common)?;
        }

        state.last_inference = pass_plan.inference;
        update_counters.frames = update_counters.frames.saturating_add(1);
        if pass_plan.dispatch {
            update_counters.provider_dispatches =
                update_counters.provider_dispatches.saturating_add(1);
        } else {
            update_counters.provider_skipped_idle =
                update_counters.provider_skipped_idle.saturating_add(1);
        }
        if pass_plan.inference {
            update_counters.inference_passes = update_counters.inference_passes.saturating_add(1);
        } else {
            update_counters.inference_skipped_closed_gate = update_counters
                .inference_skipped_closed_gate
                .saturating_add(1);
        }
        if pass_plan.training {
            update_counters.training_passes = update_counters.training_passes.saturating_add(1);
        }

        *live_frames = live_frames.saturating_add(1);
        let stats = NrcFrameStats {
            frame,
            grid: (state.grid_w, state.grid_h),
            grid_count: state.grid_count,
            inference: if pass_plan.inference {
                state.grid_count
            } else {
                0
            },
            training: effective_train,
            reset,
            millis: 0.0,
            provider_dispatched: pass_plan.dispatch,
            inference_dispatched: pass_plan.inference,
            training_dispatched: pass_plan.training,
        };
        // Bridge work plan in the periodic evidence line: bridgeGate = effective Misc5.z
        // (raw ramp * confidence after the opt-in deadband; gateRaw carries the raw value),
        // targets = full grid in EmitGrid or only the sampled cells on demand, plus whether
        // the two hybrid-only stages ran.
        let bridge_note = if bridge {
            let lock_note = if fixed_gate.is_some() {
                " gateLock=fixed"
            } else {
                ""
            };
            let provider_note = if closed_gate_cadence > 1
                || closed_gate_max_gate > 0.0
                || !pass_plan.inference
                || update_counters.inference_skipped_closed_gate > 0
            {
                let mode = match (pass_plan.inference, pass_plan.training) {
                    (true, true) => "infer+train",
                    (true, false) => "infer-only",
                    (false, true) => "train-only",
                    (false, false) => "skip",
                };
                format!(
                    " provider={mode} cadence={closed_gate_cadence} maxGate={closed_gate_max_gate:.4} \
                     gateRaw={raw_bridge_gate:.4} inferPass={} trainPass={} skippedInfer={} \
                     skippedIdle={}",
                    update_counters.inference_passes,
                    update_counters.training_passes,
                    update_counters.inference_skipped_closed_gate,
                    update_counters.provider_skipped_idle,
                )
            } else {
                String::new()
            };
            format!(
                " bridgeGate={:.4} targets={} calib={} predCopy={} guides={}{lock_note}{provider_note}",
                params.misc5[2],
                if stage_plan.emit_full_grid_targets {
                    "full-grid"
                } else {
                    "sampled-only"
                },
                u8::from(stage_plan.calibration),
                u8::from(stage_plan.copy_predictions),
                if inputs.path_guides.is_some() {
                    "path-primary"
                } else {
                    "raster-fallback"
                },
            )
        } else {
            String::new()
        };
        let line = format!(
            "[dx12-nrc-gi] frame {frame}: {width}x{height} grid={}x{} ({}) inference~{}{} reset={} \
             lr={learning_rate:.6} provider='{}' frames={}{bridge_note}",
            state.grid_w,
            state.grid_h,
            state.grid_count,
            stats.inference,
            if do_train {
                format!(" train={effective_train}")
            } else {
                String::new()
            },
            u8::from(reset),
            provider
                .as_ref()
                .map_or("(unknown)", |provider| provider.name.as_str()),
            *live_frames,
        );
        if (frame == 1 || frame % 60 == 0) && last_frame_log.as_deref() != Some(&line) {
            evidence(&line);
            *last_frame_log = Some(line);
        }
        Ok(stats)
    }

    /// Consume a completed readback (if any) and return the newest diagnostics.
    ///
    /// Never waits: a frame whose copy has not completed returns the previous diagnostic (or
    /// `None` before the first one). This is what `dx12NrcDiag` exposes.
    pub fn poll_diag(&mut self) -> Option<NrcDiag> {
        let mut consumed = None;
        for state in &mut self.live {
            if let Some(bytes) = state.poll_readback() {
                let frame = state.copied_frame();
                let diag = consume_readback(&bytes, frame, &mut self.frame_state, &self.config);
                if diag.frame > 0 && diag.frame % 10 == 0 {
                    // Echo the last measured scene-change inputs (the frozen `giLog` line): the
                    // `motion=`/`dcam=` pair is what makes the reset cadence diagnosable in an A/B.
                    let frame_state = &self.frame_state;
                    evidence(format!(
                        "[dx12-nrc-gi] metric f={} | state shift={:.4} dcam={:.2} \
                         sunJump={:.3} motion={} box=[{:.0},{:.0},{:.0}..{:.0},{:.0},{:.0}]",
                        diag.summary_line(),
                        frame_state.last_bbox_shift,
                        frame_state.last_camera_delta,
                        frame_state.last_sun_deg,
                        u8::from(frame_state.last_motion_reset),
                        frame_state.bbox_lower[0],
                        frame_state.bbox_lower[1],
                        frame_state.bbox_lower[2],
                        frame_state.bbox_upper[0],
                        frame_state.bbox_upper[1],
                        frame_state.bbox_upper[2]
                    ));
                }
                self.diag = diag;
                consumed = Some(diag);
                break;
            }
        }
        match consumed {
            Some(diag) => Some(diag),
            None if self.diag.valid => Some(self.diag),
            None => None,
        }
    }

    /// The last diagnostic without polling (the JNI export calls [`Self::poll_diag`] first).
    #[must_use]
    pub fn diag(&self) -> Option<NrcDiag> {
        self.diag.valid.then_some(self.diag)
    }

    /// The composite gain knob (`nrcGiIndirectGain`): the user value; the Stage-D2 terms already
    /// bake it in, so the Java composite must not scale by it a second time.
    #[must_use]
    pub fn indirect_gain(&self) -> f32 {
        self.config.gain
    }

    /// Live frames recorded since the last shutdown/ensure.
    #[must_use]
    pub fn live_frames(&self) -> u64 {
        self.live_frames
    }

    /// Cumulative provider/inference/training pass counters since construction or the last
    /// shutdown reset. Intended for tests and the experimental closed-gate cadence A/B; the
    /// frozen 33-float JNI diagnostics are unchanged.
    #[must_use]
    pub fn update_counters(&self) -> NrcUpdateCounters {
        self.update_counters
    }
}

// ---------------------------------------------------------------------------------------------
// GPU probe: the live A-D frame path with a synthetic TLAS, depth and composite targets
// ---------------------------------------------------------------------------------------------

/// Render size of the live probe: small enough that the grid/working buffers are cheap, large
/// enough that the calib/modulate passes see a real 2D domain.
pub const LIVE_PROBE_RENDER: (u32, u32) = (320, 180);
/// Frames recorded by the live probe: the first readback is consumed at the second frame, and the
/// calibration constants it derives feed the third frame's composite terms.
pub const LIVE_PROBE_FRAMES: u32 = 3;

/// Channel statistics of one RGBA16F probe target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeTargetStats {
    pub mean_rgba: f64,
    pub max_rgba: f32,
    pub max_rgb: f32,
    pub non_finite: u64,
    pub pixels: u64,
}

impl ProbeTargetStats {
    fn of(values: &[f32]) -> Self {
        let mut sum = 0.0f64;
        let mut max_rgba = 0.0f32;
        let mut max_rgb = 0.0f32;
        let mut non_finite = 0u64;
        let pixels = (values.len() / 4) as u64;
        for pixel in values.chunks_exact(4) {
            for (channel, value) in pixel.iter().enumerate() {
                if !value.is_finite() {
                    non_finite += 1;
                    continue;
                }
                sum += f64::from(*value);
                max_rgba = max_rgba.max(*value);
                if channel < 3 {
                    max_rgb = max_rgb.max(*value);
                }
            }
        }
        let channels = values.len().max(1) as f64;
        Self {
            mean_rgba: sum / channels,
            max_rgba,
            max_rgb,
            non_finite,
            pixels,
        }
    }
}

/// Result of [`run_live_probe`].
#[derive(Debug, Clone)]
pub struct NrcLiveProbeSummary {
    pub adapter: String,
    pub provider: Option<ProviderVersion>,
    pub render: (u32, u32),
    pub grid: (u32, u32),
    pub grid_count: u32,
    pub holdout: u32,
    pub train_per_frame: u32,
    pub frames: u32,
    /// The `dx12NrcStatus` text after the probe frames (the live branch of the state machine).
    pub status: String,
    pub diag: NrcDiag,
    pub prediction: ProbeTargetStats,
    pub composite: ProbeTargetStats,
    pub device_removed: u32,
    pub debug_layer: bool,
    pub validation_errors: usize,
    pub millis: f64,
}

impl NrcLiveProbeSummary {
    /// PASS requires: the seven kernels ran (`0x00C0FFEE` canary), the shader saw the intended
    /// grid (canary + shader-side echo), the counters equal grid + hold-out + training, both
    /// caller-owned targets are finite with non-zero content, and the device/validation state is
    /// clean.
    #[must_use]
    pub fn passed(&self) -> bool {
        let expected_inference = self.grid_count + self.holdout + self.train_per_frame;
        self.diag.valid
            && self.diag.canary_clear == 0x00C0_FFEE
            // `Counters[3]` is `asuint(Misc1.x)`: the shader-side gridCount as a float bit pattern.
            && f32::from_bits(self.diag.canary_grid_count) == self.grid_count as f32
            && self.diag.counter_inference == expected_inference
            && self.diag.counter_training == self.train_per_frame
            && self.diag.shader_grid_count == self.grid_count as i32
            && self.prediction.non_finite == 0
            && self.prediction.max_rgba > 0.0
            && self.composite.non_finite == 0
            && self.composite.max_rgba > 0.0
            && self.device_removed == 0
            && (self.validation_errors == 0 || !self.debug_layer)
    }

    /// One-line PASS/WEAK summary.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "{} adapter='{}' provider='{}' render={}x{} grid={}x{} ({}) holdout={} \
             train/frame={} frames={} | counters={}/{} canary=0x{:08X} gridEcho={} relL1={:.4} \
             kAmb={:.4} kSun={:.4} ratio={:.4} | prediction{{mean={:.5} max={:.5} maxRGB={:.5} \
             nonFinite={} pixels={}}} composite{{mean={:.5} max={:.5} maxRGB={:.5} nonFinite={} \
             pixels={}}} deviceRemoved=0x{:08X} debugLayer={} validationErrors={} ({:.1} ms)",
            if self.passed() { "PASS" } else { "WEAK" },
            self.adapter,
            self.provider
                .as_ref()
                .map_or("(unknown)", |provider| provider.name.as_str()),
            self.render.0,
            self.render.1,
            self.grid.0,
            self.grid.1,
            self.grid_count,
            self.holdout,
            self.train_per_frame,
            self.frames,
            self.diag.counter_inference,
            self.diag.counter_training,
            self.diag.canary_clear,
            self.diag.shader_grid_count,
            self.diag.rel_l1_heldout,
            self.diag.gi_k_amb,
            self.diag.gi_k_sun,
            self.diag.gi_ratio,
            self.prediction.mean_rgba,
            self.prediction.max_rgba,
            self.prediction.max_rgb,
            self.prediction.non_finite,
            self.prediction.pixels,
            self.composite.mean_rgba,
            self.composite.max_rgba,
            self.composite.max_rgb,
            self.composite.non_finite,
            self.composite.pixels,
            self.device_removed,
            u8::from(self.debug_layer),
            self.validation_errors,
            self.millis
        )
    }
}

fn probe_texture(
    device: &Device,
    ordinal: u32,
    width: u32,
    height: u32,
    usage: TextureUsage,
) -> Result<Texture, FfxError> {
    let format = GpuFormat::try_new(ordinal).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: GPU format {ordinal}: {error}"),
    })?;
    let description = TextureDescription::texture_2d(format, width, height)
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: texture description: {error}"),
        })?
        .with_usage(usage)
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: texture usage: {error}"),
        })?;
    Texture::create(device, &description).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: create texture: {error}"),
    })
}

/// Build a one-triangle BLAS + one-instance TLAS and return the TLAS buffer and its GPU VA.
///
/// The live stage needs a valid acceleration structure at t1; an empty TLAS would also be legal,
/// but a real triangle makes the probe exercise the same `RayQuery` path the game uses.
///
/// The returned struct keeps the **BLAS and its vertex/index/instance inputs alive**: a TLAS
/// traverses the BLAS memory, and the BLAS stores GPU addresses of its vertex/index buffers, so
/// freeing any of them while the TLAS is bound would fault the `RayQuery`.
#[allow(dead_code)] // the resource fields exist for their lifetime, not to be read
struct ProbeTlas {
    tlas: ID3D12Resource,
    blas: ID3D12Resource,
    vertices: ID3D12Resource,
    indices: ID3D12Resource,
    instance: ID3D12Resource,
    gpu_va: u64,
}

fn create_probe_tlas(device: &Device, context: &mut CommandContext) -> Result<ProbeTlas, FfxError> {
    let device5 = device.device5().ok_or_else(|| FfxError::Argument {
        message: "NRC live probe: device has no ID3D12Device5 (DXR unavailable)".to_owned(),
    })?;
    let vertices = create_buffer(
        device,
        36,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE,
    )?;
    let indices = create_buffer(
        device,
        12,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE,
    )?;
    let instance = create_buffer(
        device,
        64,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_FLAG_NONE,
    )?;
    let vertex_ptr = map_range(&vertices, 36)?;
    let index_ptr = map_range(&indices, 12)?;
    let instance_ptr = map_range(&instance, 64)?;
    // SAFETY: the three mappings are exactly the buffer sizes written here.
    unsafe {
        let vertex_data: [[f32; 3]; 3] = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        std::ptr::copy_nonoverlapping(
            vertex_data.as_ptr().cast::<u8>(),
            vertex_ptr,
            std::mem::size_of_val(&vertex_data),
        );
        let index_data: [u32; 3] = [0, 1, 2];
        std::ptr::copy_nonoverlapping(
            index_data.as_ptr().cast::<u8>(),
            index_ptr,
            std::mem::size_of_val(&index_data),
        );
    }
    let geometry = D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_R32_UINT,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 3,
                VertexCount: 3,
                IndexBuffer: unsafe { indices.GetGPUVirtualAddress() },
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: unsafe { vertices.GetGPUVirtualAddress() },
                    StrideInBytes: 12,
                },
            },
        },
    };
    let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            pGeometryDescs: &geometry,
        },
    };
    let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: `blas_inputs` points at `geometry`, which outlives the call; `prebuild` is a valid
    // out pointer.
    unsafe { device5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut prebuild) };
    if prebuild.ResultDataMaxSizeInBytes == 0 {
        return Err(FfxError::Argument {
            message: "NRC live probe: BLAS prebuild info is empty".to_owned(),
        });
    }
    let blas = create_buffer(
        device,
        prebuild.ResultDataMaxSizeInBytes,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    let blas_scratch = create_buffer(
        device,
        prebuild.ScratchDataSizeInBytes.max(4),
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_COMMON,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    // SAFETY: the instance mapping is 64 B (one D3D12_RAYTRACING_INSTANCE_DESC).
    unsafe {
        let desc = D3D12_RAYTRACING_INSTANCE_DESC {
            Transform: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            _bitfield1: 0xFF00_0000, // InstanceID 0, InstanceMask 0xFF
            _bitfield2: 0,           // contribution 0, flags 0
            AccelerationStructure: blas.GetGPUVirtualAddress(),
        };
        std::ptr::copy_nonoverlapping(
            (&desc as *const D3D12_RAYTRACING_INSTANCE_DESC).cast::<u8>(),
            instance_ptr,
            std::mem::size_of::<D3D12_RAYTRACING_INSTANCE_DESC>(),
        );
    }
    let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            InstanceDescs: unsafe { instance.GetGPUVirtualAddress() },
        },
    };
    let mut tlas_prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: `tlas_inputs` uses the live instance buffer and `tlas_prebuild` is a valid out.
    unsafe {
        device5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_prebuild)
    };
    if tlas_prebuild.ResultDataMaxSizeInBytes == 0 {
        return Err(FfxError::Argument {
            message: "NRC live probe: TLAS prebuild info is empty".to_owned(),
        });
    }
    let tlas = create_buffer(
        device,
        tlas_prebuild.ResultDataMaxSizeInBytes,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    let tlas_scratch = create_buffer(
        device,
        tlas_prebuild.ScratchDataSizeInBytes.max(4),
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_COMMON,
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    context.begin(device).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: TLAS context begin: {error}"),
    })?;
    let list = {
        // The guard snapshots the open list and invalidates the cached draw state on drop.
        let guard = ForeignDispatch::begin(context);
        guard
            .command_list()
            .cloned()
            .ok_or_else(|| FfxError::Argument {
                message: "NRC live probe: no open command list for the TLAS build".to_owned(),
            })?
    };
    let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(|error| FfxError::Hresult {
        call: "NRC live probe: ID3D12GraphicsCommandList4",
        code: error.code().0 as u32,
    })?;
    let blas_build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: unsafe { blas.GetGPUVirtualAddress() },
        Inputs: blas_inputs,
        SourceAccelerationStructureData: 0,
        ScratchAccelerationStructureData: unsafe { blas_scratch.GetGPUVirtualAddress() },
    };
    // SAFETY: both addresses belong to live buffers; the geometry descriptor outlives the call.
    unsafe { list4.BuildRaytracingAccelerationStructure(&blas_build, None) };
    record_uav_barrier(&list, &blas);
    let tlas_build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
        DestAccelerationStructureData: unsafe { tlas.GetGPUVirtualAddress() },
        Inputs: tlas_inputs,
        SourceAccelerationStructureData: 0,
        ScratchAccelerationStructureData: unsafe { tlas_scratch.GetGPUVirtualAddress() },
    };
    // SAFETY: as above; the TLAS build reads the finished BLAS.
    unsafe { list4.BuildRaytracingAccelerationStructure(&tlas_build, None) };
    record_uav_barrier(&list, &tlas);
    // `submit` closes the list; calling end() first would make it an empty submit.
    context.submit(device).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: TLAS submit: {error}"),
    })?;
    context
        .wait_idle(device)
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: TLAS wait: {error}"),
        })?;
    let gpu_va = unsafe { tlas.GetGPUVirtualAddress() };
    Ok(ProbeTlas {
        tlas,
        blas,
        vertices,
        indices,
        instance,
        gpu_va,
    })
}

/// Read one RGBA16F texture back and decode it to f32 (RGBA order).
fn read_rgba16_texture(
    device: &Device,
    texture: &Texture,
) -> Result<(Vec<f32>, u32, u32), FfxError> {
    let width = texture.width();
    let height = texture.height();
    device
        .wait_idle(Some(Duration::from_secs(120)))
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: readback wait: {error}"),
        })?;
    let desc = unsafe { texture.raw().GetDesc() };
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total_bytes = 0u64;
    // SAFETY: the four out pointers are valid for the call.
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
    let readback = create_buffer(
        device,
        total_bytes.max(4),
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_FLAG_NONE,
    )?;
    // SAFETY: POD command objects; the list is single-use and waited on below.
    let (allocator, list) = unsafe {
        let allocator: ID3D12CommandAllocator = device
            .raw_device()
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(|error| FfxError::Hresult {
                call: "NRC live probe: readback allocator",
                code: error.code().0 as u32,
            })?;
        let list: ID3D12GraphicsCommandList = device
            .raw_device()
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|error| FfxError::Hresult {
                call: "NRC live probe: readback list",
                code: error.code().0 as u32,
            })?;
        (allocator, list)
    };
    record_transition(
        &list,
        texture.raw(),
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    let src = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(texture.raw().clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(readback.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    };
    // SAFETY: both locations name live resources in the states recorded above.
    unsafe { list.CopyTextureRegion(&dst, 0, 0, 0, &src, None) };
    // SAFETY: the two locations each own one reference and are not used afterwards.
    unsafe {
        drop(std::mem::ManuallyDrop::into_inner(std::ptr::read(
            &src.pResource,
        )));
        drop(std::mem::ManuallyDrop::into_inner(std::ptr::read(
            &dst.pResource,
        )));
    }
    // SAFETY: the list is open and holds only the copy; it is submitted and fenced below.
    unsafe {
        list.Close().map_err(|error| FfxError::Hresult {
            call: "NRC live probe: readback Close",
            code: error.code().0 as u32,
        })?;
        let command_lists = [Some(list.cast::<ID3D12CommandList>().map_err(|error| {
            FfxError::Hresult {
                call: "NRC live probe: readback cast",
                code: error.code().0 as u32,
            }
        })?)];
        device.queue().raw().ExecuteCommandLists(&command_lists);
    }
    let value = device
        .fence()
        .signal_next(device.queue())
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: readback signal: {error}"),
        })?;
    device
        .fence()
        .wait(value, Some(Duration::from_secs(120)))
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: readback wait: {error}"),
        })?;
    let _ = allocator;
    let bytes = map_bytes(&readback, total_bytes)?;
    let pitch = footprint.Footprint.RowPitch as usize;
    let offset = footprint.Offset as usize;
    let mut values = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let base = offset + y * pitch + x * 8;
            if base + 8 > bytes.len() {
                values.extend_from_slice(&[0.0; 4]);
                continue;
            }
            for channel in 0..4 {
                let bits =
                    u16::from_le_bytes([bytes[base + channel * 2], bytes[base + channel * 2 + 1]]);
                values.push(crate::rayregen::half_to_f32(bits));
            }
        }
    }
    Ok((values, width, height))
}

/// Run the full live NRC frame path on synthetic inputs.
///
/// This is the W5.7 GPU gate: a real provider context (worker prewarm + capacity plan), the seven
/// build-time `cs_6_5` kernels recorded in the frozen order on a `CommandContext`, synthetic
/// depth/scene-colour/prediction/composite targets and a real one-triangle BLAS + one-instance TLAS.
/// It runs [`LIVE_PROBE_FRAMES`] frames, consumes the first polled readback (counters + metric +
/// calibration), and reads the caller-owned prediction and composite textures back.
pub fn run_live_probe(device: &Device) -> Result<NrcLiveProbeSummary, FfxError> {
    let started = Instant::now();
    let adapter = device.adapter_info().name.clone();
    evidence(format!(
        "[dx12-nrc-gi] live probe begin: adapter='{adapter}' render={}x{} frames={} \
         debug_layer={} dred={}",
        LIVE_PROBE_RENDER.0,
        LIVE_PROBE_RENDER.1,
        LIVE_PROBE_FRAMES,
        device.debug_layer_enabled(),
        device.dred_armed()
    ));
    let mut runtime = NrcRuntime::new();
    runtime.set_config(NrcConfig {
        enabled: true,
        ..NrcConfig::default()
    });
    if !runtime.prewarm(device.raw_device(), LIVE_PROBE_RENDER) {
        return Err(FfxError::Argument {
            message: "NRC live probe: prewarm did not start".to_owned(),
        });
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match runtime.ensure(device.raw_device(), LIVE_PROBE_RENDER) {
            Ok(true) => break,
            Ok(false) => {
                if Instant::now() > deadline {
                    return Err(FfxError::Argument {
                        message: format!(
                            "NRC live probe: context not ready after 120 s: {}",
                            runtime.status_text()
                        ),
                    });
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
    let provider = runtime.provider().cloned();
    let (grid_w, grid_h, grid_count) = plan_grid(
        LIVE_PROBE_RENDER.0,
        LIVE_PROBE_RENDER.1,
        runtime.config().res_div,
    );
    let holdout = runtime.config().holdout_samples;
    let train_per_frame = runtime.config().train_samples;
    let depth = probe_texture(
        device,
        44,
        LIVE_PROBE_RENDER.0,
        LIVE_PROBE_RENDER.1,
        TextureUsage::RENDER_TARGET,
    )?;
    let scene_color = probe_texture(
        device,
        6,
        LIVE_PROBE_RENDER.0,
        LIVE_PROBE_RENDER.1,
        TextureUsage::RENDER_TARGET,
    )?;
    let prediction = probe_texture(
        device,
        43,
        grid_w,
        grid_h,
        TextureUsage::NONE.with(TextureUsage::UAV),
    )?;
    let composite = probe_texture(
        device,
        43,
        LIVE_PROBE_RENDER.0,
        LIVE_PROBE_RENDER.1,
        TextureUsage::NONE.with(TextureUsage::UAV),
    )?;
    let mut context =
        CommandContext::new(device, CommandSync::new()).map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: command context: {error}"),
        })?;
    context.begin(device).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: begin: {error}"),
    })?;
    context
        .clear_color(device, &depth, [0.5, 0.0, 0.0, 0.0])
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: clear depth: {error}"),
        })?;
    context
        .clear_color(device, &scene_color, [0.3, 0.3, 0.3, 1.0])
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: clear scene colour: {error}"),
        })?;
    // `submit` closes the list; calling end() first would make it an empty submit.
    context.submit(device).map_err(|error| FfxError::Argument {
        message: format!("NRC live probe: clear submit: {error}"),
    })?;
    context
        .wait_idle(device)
        .map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: clear wait: {error}"),
        })?;
    let probe_tlas = create_probe_tlas(device, &mut context)?;
    let tlas_gpu_va = probe_tlas.gpu_va;
    let camera = NrcLiveCamera {
        inv_view_proj: FfxApiMatrix4x4::identity().to_row_major(),
        position: [0.0, 0.0, 0.0],
        sun_direction: [0.0, 1.0, 0.0],
    };
    let mut diag = None;
    for frame in 0..LIVE_PROBE_FRAMES {
        context.begin(device).map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: frame {frame} begin: {error}"),
        })?;
        {
            let mut inputs = NrcFrameInputs {
                context: &mut context,
                depth: &depth,
                prediction: &prediction,
                composite: &composite,
                scene_color: &scene_color,
                path_indirect: None,
                path_guides: None,
                tlas_gpu_va,
                scene_bounds: None,
                motion_reset: false,
                camera,
                render_size: LIVE_PROBE_RENDER,
            };
            runtime.record_frame(device, &mut inputs)?;
        }
        // `submit` closes the list; an explicit end() would make this an empty submit.
        context.submit(device).map_err(|error| FfxError::Argument {
            message: format!("NRC live probe: frame {frame} submit: {error}"),
        })?;
        context
            .wait_idle(device)
            .map_err(|error| FfxError::Argument {
                message: format!("NRC live probe: frame {frame} wait: {error}"),
            })?;
        if let Some(current) = runtime.poll_diag() {
            diag = Some(current);
        }
    }
    // Keep the acceleration structure (and its BLAS inputs) alive until every frame has executed.
    let _keep_tlas = &probe_tlas;
    let diag = diag.ok_or_else(|| FfxError::Argument {
        message: "NRC live probe: no diagnostic readback completed".to_owned(),
    })?;
    let (prediction_values, _, _) = read_rgba16_texture(device, &prediction)?;
    let (composite_values, _, _) = read_rgba16_texture(device, &composite)?;
    let prediction = ProbeTargetStats::of(&prediction_values);
    let composite = ProbeTargetStats::of(&composite_values);
    let status = runtime.status_text();
    runtime.shutdown();
    let removed = device.removed_reason();
    let (debug_layer, validation_errors) = probe_validation_state(device);
    let summary = NrcLiveProbeSummary {
        adapter,
        provider,
        render: LIVE_PROBE_RENDER,
        grid: (grid_w, grid_h),
        grid_count,
        holdout,
        train_per_frame,
        frames: LIVE_PROBE_FRAMES,
        status,
        diag,
        prediction,
        composite,
        device_removed: removed,
        debug_layer,
        validation_errors,
        millis: started.elapsed().as_secs_f64() * 1000.0,
    };
    evidence(format!(
        "[dx12-nrc-gi] live probe: {}",
        summary.summary_line()
    ));
    evidence(format!(
        "[dx12-nrc-gi] live diag: {}",
        summary.diag.summary_line()
    ));
    evidence(format!("[dx12-nrc-gi] live status: {}", summary.status));
    Ok(summary)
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
    fn a_learning_rate_change_schedules_the_frozen_cache_reset() {
        let mut runtime = NrcRuntime::new();
        let enabled = NrcConfig {
            enabled: true,
            ..NrcConfig::default()
        };
        assert!(runtime.set_config(enabled));
        // Simulate a live session that has already consumed the init reset and trained.
        runtime.frame_state.reset_next = false;
        runtime.frame_state.train_steps = 37;

        // A push that changes only a non-learning-rate knob must not invalidate the cache.
        let gain_only = NrcConfig {
            gain: 1.5,
            ..enabled
        };
        assert!(runtime.set_config(gain_only));
        assert!(
            !runtime.frame_state.reset_next,
            "gain/debug/mask changes are not phase boundaries"
        );
        assert_eq!(runtime.frame_state.train_steps, 37);

        // Any of the three learning-rate knobs is a phase boundary in the frozen host
        // (`nrc_gi.cpp:902-920`): the cache resets and the half-life clock restarts.
        let new_rate = NrcConfig {
            learning_rate: 0.01,
            ..gain_only
        };
        assert!(runtime.set_config(new_rate));
        assert!(
            runtime.frame_state.reset_next,
            "the next recorded frame must carry FFX_RADIANCE_CACHE_RESET"
        );
        assert_eq!(runtime.frame_state.train_steps, 0);

        // The half-life and floor are part of the same phase (the frozen comparison is on all
        // three), and an unchanged push after the reset must not schedule another one.
        runtime.frame_state.reset_next = false;
        runtime.frame_state.train_steps = 12;
        let half_life = NrcConfig {
            lr_half_life: 96,
            ..new_rate
        };
        assert!(runtime.set_config(half_life));
        assert!(runtime.frame_state.reset_next);
        assert_eq!(runtime.frame_state.train_steps, 0);
        runtime.frame_state.reset_next = false;
        runtime.frame_state.train_steps = 12;
        assert!(
            !runtime.set_config(half_life),
            "identical push is not a change"
        );
        assert!(!runtime.frame_state.reset_next);
        assert_eq!(runtime.frame_state.train_steps, 12);
    }

    #[test]
    fn the_learning_rate_schedule_matches_the_frozen_half_life_math() {
        let config = NrcConfig {
            learning_rate: 0.002,
            lr_half_life: 4,
            lr_floor: 0.25,
            ..NrcConfig::default()
        };
        assert_close(scheduled_learning_rate(&config, 0), 0.002);
        assert_close(scheduled_learning_rate(&config, 4), 0.001);
        assert_close(scheduled_learning_rate(&config, 8), 0.0005);
        // At 12 steps the half-life scale would be 0.125; the 0.25 floor keeps 0.0005.
        assert_close(scheduled_learning_rate(&config, 12), 0.0005);
        assert_close(scheduled_learning_rate(&config, 16), 0.0005);
        // A zero half-life keeps the base rate for the whole phase.
        let constant = NrcConfig {
            lr_half_life: 0,
            ..config
        };
        assert_close(scheduled_learning_rate(&constant, 10_000), 0.002);
        // A non-positive base means "keep the provider's own rate".
        let provider = NrcConfig {
            learning_rate: 0.0,
            ..config
        };
        assert_close(scheduled_learning_rate(&provider, 4), 0.0);
        assert_close(scheduled_learning_rate(&provider, 0), 0.0);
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

    #[test]
    fn the_gpu_params_block_is_544_bytes_with_the_shader_offsets() {
        assert_eq!(std::mem::size_of::<NrcGpuParams>(), 544);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, inv_view_proj), 0);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, camera_pos), 64);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, dims), 10 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, misc1), 12 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, misc4), 15 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, misc5), 16 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, light_pos_range), 17 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, light_color_int), 25 * 16);
        assert_eq!(std::mem::offset_of!(NrcGpuParams, light_misc), 33 * 16);
        // The frozen static_asserts (`nrc_gi.cpp:443-447`) are the oracle for these offsets.
    }

    #[test]
    fn the_readback_parser_maps_the_frozen_layout_and_reduces_calibration() {
        // Build the 1424-byte frozen readback: counters[4], metric[16], predOut0[4],
        // predIn0[12], then 16 groups x 20 calibration sums.
        let mut bytes = vec![0u8; NRC_READBACK_BYTES as usize];
        let put_u32 = |bytes: &mut [u8], offset: usize, value: u32| {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        };
        put_u32(&mut bytes, 0, 14_400);
        put_u32(&mut bytes, 4, 2_048);
        put_u32(&mut bytes, 8, 0x00C0_FFEE);
        put_u32(&mut bytes, 12, 14_400);
        // metric[0..] = relH sum, absH, tgtH, nH, relT, absT, tgtT, nT, grid, gridW, renderW, driftH, driftN, epoch
        let metric = [
            50.0f32, 10.0, 20.0, 100.0, 5.0, 2.0, 4.0, 2_048.0, 14_400.0, 160.0, 320.0, 3.0, 30.0,
            7.0, 0.0, 0.0,
        ];
        for (index, value) in metric.iter().enumerate() {
            put_u32(&mut bytes, 16 + index * 4, value.to_bits());
        }
        for index in 0..4 {
            put_u32(
                &mut bytes,
                80 + index * 4,
                (0.1 * (index + 1) as f32).to_bits(),
            );
        }
        for index in 0..12 {
            put_u32(&mut bytes, 96 + index * 4, (index as f32).to_bits());
        }
        let cal = {
            let mut values = [0.0f32; 20];
            values[0] = 100.0; // CAL_A
            values[1] = 200.0; // CAL_N
            values[2] = 80.0; // CAL_S
            values[3] = 50.0; // CAL_LIT
            values[4] = 40.0; // CAL_NLIT
            values[5] = 20.0; // CAL_NDL
            values[6] = 30.0; // CAL_SH
            values[7] = 10.0; // CAL_NSH
            values[8] = 40.0; // flat A
            values[9] = 20.0; // flat N
            values[10] = 30.0; // flat S
            values[11] = 25.0; // shadow A
            values[12] = 10.0; // shadow N
            values[13] = 15.0; // shadow S
            values[14] = 12.0; // side A
            values[15] = 8.0; // side N
            values[16] = 16.0; // side S
            values[17] = 6.0; // corner A
            values[18] = 3.0; // corner N
            values[19] = 9.0; // corner S
            values
        };
        for (index, value) in cal.iter().enumerate() {
            put_u32(
                &mut bytes,
                NRC_READBACK_CAL_OFFSET as usize + index * 4,
                value.to_bits(),
            );
        }
        let config = NrcConfig::default();
        let mut state = NrcFrameState::default();
        let diag = consume_readback(&bytes, 7, &mut state, &config);
        assert!(diag.valid);
        assert_eq!(diag.frame, 7);
        assert_eq!(diag.counter_inference, 14_400);
        assert_eq!(diag.counter_training, 2_048);
        assert_eq!(diag.canary_clear, 0x00C0_FFEE);
        assert_eq!(diag.canary_grid_count, 14_400);
        assert_eq!(diag.shader_grid_count, 14_400);
        assert_eq!(diag.shader_grid_w, 160);
        assert_eq!(diag.shader_render_w, 320);
        assert_eq!(diag.n_heldout, 100);
        assert_close(diag.rel_l1_heldout, 0.5);
        assert_close(diag.abs_l1_heldout, 0.1);
        assert_close(diag.mean_target_heldout, 0.2);
        assert_eq!(diag.n_train, 2_048);
        assert_eq!(diag.n_drift, 30);
        assert_close(diag.rel_drift_heldout, 3.0 / 30.0);
        assert_eq!(diag.pred_out0[0], 0.1);
        assert_eq!(diag.pred_in0[11], 11.0);
        assert_eq!(diag.n_rolling, 1);
        // Calibration: kAmb = mean(shadow up-facing colour)/prior = (30/10)/0.45.
        assert_close(diag.gi_k_amb, (30.0f32 / 10.0) / 0.45);
        // The derived sun constant would be negative, so it keeps the previous value.
        assert_close(diag.gi_k_sun, 0.55);
        // ratio = giFraction * sum(scene) / sum(pred*albedo) on the first valid frame.
        assert_close(diag.gi_ratio, 0.35 * 80.0 / 100.0);
        assert_close(diag.gi_term_flat, 40.0 / 20.0);
        assert_close(diag.gi_scene_flat, 30.0 / 20.0);
        assert_eq!(diag.gi_cal_samples, 200);
        assert_eq!(diag.gi_cal_groups, 16);
        assert_close(state.cal_k_amb, diag.gi_k_amb);
        assert_close(state.cal_ratio, diag.gi_ratio);
    }

    #[test]
    fn the_reset_decision_matches_the_frozen_thresholds() {
        let config = NrcConfig::default();
        let mut state = NrcFrameState::default();
        // First frame: explicit init, never throttled.
        assert_eq!(
            decide_reset(&state, &config, 0.0, 0.0, 0.0, false, 1),
            Some(ResetOutcome::Reset {
                reason: "init",
                detail: 0.0
            })
        );
        state.reset_next = false;
        assert_eq!(decide_reset(&state, &config, 0.0, 0.0, 0.0, false, 2), None);
        // Scene box / camera / sun thresholds.
        assert_eq!(
            decide_reset(&state, &config, 0.06, 0.0, 0.0, false, 2),
            Some(ResetOutcome::Reset {
                reason: "scene-box",
                detail: 0.06
            })
        );
        assert_eq!(
            decide_reset(&state, &config, 0.0, 17.0, 0.0, false, 2),
            Some(ResetOutcome::Reset {
                reason: "camera-jump",
                detail: 17.0
            })
        );
        assert_eq!(
            decide_reset(&state, &config, 0.0, 0.0, 6.0, false, 2),
            Some(ResetOutcome::Reset {
                reason: "sun-jump",
                detail: 6.0
            })
        );

        // The shared motion pulse is only a teleport witness: a fast look (pulse, no translation)
        // must NOT invalidate the world-space cache; a pulse plus a >4 block translation does.
        assert_eq!(
            decide_reset(&state, &config, 0.0, 0.0, 0.0, true, 2),
            None,
            "a look-around produces the pulse but no translation"
        );
        assert_eq!(
            decide_reset(&state, &config, 0.0, 4.0, 0.0, true, 2),
            None,
            "the frozen branch is a strict > 4 blocks"
        );
        assert_eq!(
            decide_reset(&state, &config, 0.0, 8.4789, 0.0, true, 2),
            Some(ResetOutcome::Reset {
                reason: "teleport(motion)",
                detail: 8.4789
            })
        );
        // Without the pulse the same translation is below the 16-block camera threshold.
        assert_eq!(
            decide_reset(&state, &config, 0.0, 8.4789, 0.0, false, 2),
            None
        );

        // The cooldown suppresses a non-explicit reset too soon after the previous one and reports
        // it as suppressed (the frozen `g.resetSuppressed` counter) instead of dropping it silently.
        state.resets = 1;
        state.last_reset_frame = 10;
        assert_eq!(
            decide_reset(&state, &config, 0.06, 0.0, 0.0, false, 20),
            Some(ResetOutcome::Suppressed {
                reason: "scene-box",
                detail: 0.06
            })
        );
        assert_eq!(
            decide_reset(&state, &config, 0.06, 0.0, 0.0, false, 40),
            Some(ResetOutcome::Reset {
                reason: "scene-box",
                detail: 0.06
            }),
            "exactly 30 frames after the last reset the cooldown is over"
        );
        assert_eq!(
            decide_reset(&state, &config, 0.0, 8.5, 0.0, true, 20),
            Some(ResetOutcome::Suppressed {
                reason: "teleport(motion)",
                detail: 8.5
            }),
            "the motion branch obeys the same cooldown"
        );
        // An explicit reset bypasses the cooldown.
        state.reset_next = true;
        assert_eq!(
            decide_reset(&state, &config, 0.0, 0.0, 0.0, false, 20),
            Some(ResetOutcome::Reset {
                reason: "init",
                detail: 0.0
            })
        );
    }

    #[test]
    fn the_scene_box_snapping_and_encoding_shift_match_the_frozen_math() {
        // Outward snapping: lo floors, hi ceils, on a 64-block grid.
        assert_close(snap_lo(-1.0, 64.0), -64.0);
        assert_close(snap_hi(1.0, 64.0), 64.0);
        assert_close(snap_lo(0.0, 64.0), 0.0);
        assert_close(snap_hi(0.0, 64.0), 0.0);
        // A box that doubles maps the old corner to a different normalised coordinate.
        let shift = bbox_encoding_shift(
            [-64.0, -64.0, -64.0],
            [64.0, 64.0, 64.0],
            [-128.0, -128.0, -128.0],
            [128.0, 128.0, 128.0],
        );
        // nrc_norm_coord(-64, -64, 64) = (0 - 0.5)/1.05 + 0.5 = 0.02381;
        // nrc_norm_coord(-64, -128, 128) = (0.25 - 0.5)/1.05 + 0.5 = 0.2619;
        // the worst corner moves by exactly that difference.
        let old_corner = (0.0f32 - 0.5) / 1.05 + 0.5;
        let new_corner = (0.25f32 - 0.5) / 1.05 + 0.5;
        assert_close(shift, new_corner - old_corner);
        // A camera-only box is 96 blocks wide and snaps outward.
        let mut state = NrcFrameState::default();
        let config = NrcConfig::default();
        let shift = update_scene_box(&mut state, &config, [0.0, 64.0, 0.0], None, 1);
        assert_close(shift, 0.0);
        assert_close(state.bbox_lower[0], -64.0);
        assert_close(state.bbox_upper[0], 64.0);
        assert_close(state.bbox_lower[1], 0.0); // 64-48 = 16 flips to 0 on the 64 grid
        assert_close(state.bbox_upper[1], 128.0);
    }

    #[test]
    fn the_local_light_block_is_explicitly_disabled_in_this_milestone() {
        let config = NrcConfig::default();
        let camera = NrcLiveCamera {
            inv_view_proj: FfxApiMatrix4x4::identity().to_row_major(),
            position: [0.0; 3],
            sun_direction: [0.0, 1.0, 0.0],
        }
        .sanitised();
        let state = NrcFrameState::default();
        let params = build_params(
            &config,
            camera,
            &state,
            (640, 360),
            (320, 180),
            57_600,
            256,
            2_048,
            0.0,
            1,
            true,
        );
        assert_eq!(params.light_misc, [0.0; 4]);
        assert!(
            params
                .light_pos_range
                .iter()
                .all(|light| *light == [0.0; 4])
        );
        assert!(
            params
                .light_color_int
                .iter()
                .all(|light| *light == [0.0; 4])
        );
        // The core parameters carry the intended frame shape.
        assert_eq!(params.dims, [640.0, 360.0, 320.0, 180.0]);
        assert_eq!(params.misc1[0], 57_600.0);
        assert_eq!(params.misc1[1], 256.0);
        assert_eq!(params.misc1[2], 2_048.0);
        assert_eq!(params.misc2[3], 1.0);
        assert_close(params.misc4[0], config.gain);
    }

    /// Pure-Rust mirror of `NrcTrainingStride` in `nrc_gi.hlsl` (F-013-A, 2026-12-20
    /// second investigation). When T divides the grid, the shader picks an odd stride
    /// s coprime to both total and T so (f, k) -> (f*T + k*s) mod total is a bijection
    /// over total/T frames (every cell trained exactly once, spread across the image
    /// each frame). Otherwise it returns 1: contiguous T-blocks sliding by T cover the
    /// grid in ceil(total/T) frames.
    fn nrc_gcd(mut a: u32, mut b: u32) -> u32 {
        while b != 0 {
            let t = a % b;
            a = b;
            b = t;
        }
        a
    }

    fn path_bridge_training_stride(total: u32, train: u32) -> u32 {
        if total <= 1 || train == 0 || train >= total {
            return 1;
        }
        if total % train != 0 {
            // T contiguous cells sliding by T per frame: adjacent blocks cover the grid.
            return 1;
        }
        let mut stride = (total / train).max(1);
        if stride % 2 == 0 {
            stride += 1;
        }
        for _ in 0..64 {
            if stride < total && nrc_gcd(stride, total) == 1 && nrc_gcd(stride, train) == 1 {
                return stride;
            }
            stride += 2;
        }
        1
    }

    /// Distinct cells visited by the training schedule over `frames` training frames,
    /// mirroring `g = (trainBase + localIdx * stride) % total` with
    /// `trainBase = (frame * train) % total`.
    fn path_bridge_visited(total: u32, train: u32, stride: u32, frames: u32) -> usize {
        let mut seen = vec![false; total as usize];
        let mut count = 0usize;
        let total64 = u64::from(total);
        for frame in 1..=u64::from(frames) {
            let base = (frame * u64::from(train)) % total64;
            for k in 0..train {
                let g = ((base + u64::from(k) * u64::from(stride)) % total64) as usize;
                if !seen[g] {
                    seen[g] = true;
                    count += 1;
                }
            }
        }
        count
    }

    /// Root cause of the structured prediction error: the old
    /// `stride = max(total / T, 1)` schedule left most cells NEVER trained because
    /// the stride and the host's `trainBase` shared factors with the grid size.
    /// At 2560x1440, res_div=1, T=2048: stride=1800, trainBase=2048*frame, so every
    /// selected cell had `g % 8 == 0` - 7 of every 8 columns were never supervised.
    #[test]
    fn the_old_path_bridge_training_stride_left_most_cells_untrained() {
        let (gw, gh, total) = plan_grid(2560, 1440, 1);
        assert_eq!((gw, gh, total), (2560, 1440, 3_686_400));
        let old = total / 2048;
        assert_eq!(old, 1800);
        let visited = path_bridge_visited(total, 2048, old, 1800);
        assert_eq!(
            visited, 460_800,
            "12.5% of the grid, i.e. one column in eight"
        );
        assert_eq!(visited, (total / 8) as usize);
        // res_div=2: total = 921600, step = 450 -> only even-indexed cells.
        let (_, _, total2) = plan_grid(2560, 1440, 2);
        assert_eq!(total2, 921_600);
        assert_eq!(path_bridge_visited(total2, 2048, 450, 450), 460_800);
        // The old stride is even and shares a factor with the sample count: the
        // trainBase = 2048*frame sequence therefore only visits 225 of the 1800
        // residue classes mod 1800.
        assert_eq!(nrc_gcd(old, total), 1800);
        assert_eq!(nrc_gcd(old, 2048), 8);
    }

    /// The new stride is odd and coprime to both the grid and the sample count (or 1
    /// when T does not divide the grid), so the per-frame training sets tile the whole
    /// grid: every cell is supervised within ceil(total / T) training frames.
    #[test]
    fn path_bridge_training_schedule_covers_every_cell() {
        // (render_w, render_h, res_div, train_samples)
        let cases = [
            (2560u32, 1440u32, 1u32, 2048u32),
            (2560, 1440, 2, 2048),
            (2560, 1440, 4, 2048),
            (1920, 1080, 1, 2048),
            (1280, 720, 2, 512),
            (3840, 2160, 1, 4096),
        ];
        for (w, h, div, train) in cases {
            let (_, _, total) = plan_grid(w, h, div);
            let stride = path_bridge_training_stride(total, train);
            assert_eq!(
                stride % 2,
                1,
                "{w}x{h} div={div}: stride {stride} must be odd"
            );
            assert_eq!(
                nrc_gcd(stride, total),
                1,
                "{w}x{h} div={div}: stride {stride} must be coprime to total {total}"
            );
            let frames = total.div_ceil(train);
            let visited = path_bridge_visited(total, train, stride, frames);
            assert_eq!(
                visited, total as usize,
                "{w}x{h} div={div}: stride {stride} covered {visited}/{total} cells in {frames} frames"
            );
        }
        // Degenerate inputs still pick stride 1 and visit every cell.
        assert_eq!(path_bridge_training_stride(1, 2048), 1);
        assert_eq!(path_bridge_training_stride(16, 2048), 1);
        assert_eq!(path_bridge_visited(16, 2048, 1, 1), 16);
        // The old stride at the failing 2560x1440, res_div=1 configuration is replaced by
        // an odd, coprime stride (1800 -> 1801) that tiles the grid in total / T = 1800
        // frames (bijection). res_div=4 (T does not divide total) uses stride 1, whose
        // contiguous T-blocks cover the grid in ceil(total/T) = 113 frames.
        assert_eq!(path_bridge_training_stride(3_686_400, 2048), 1801);
        assert_eq!(path_bridge_visited(3_686_400, 2048, 1801, 1800), 3_686_400);
        assert_eq!(path_bridge_training_stride(230_400, 2048), 1);
        assert_eq!(path_bridge_visited(230_400, 2048, 1, 113), 230_400);
    }

    #[test]
    fn the_path_bridge_ramp_holds_until_full_training_coverage_then_saturates() {
        const GRID_R1: u32 = 2560 * 1440; // res_div=1
        const GRID_R2: u32 = 1280 * 720; // res_div=2
        const TRAIN: u32 = 2048;
        let full_r1 = path_bridge_full_coverage_train_steps(GRID_R1, TRAIN);
        assert_eq!(full_r1, 1800);
        assert_eq!(path_bridge_full_coverage_train_steps(GRID_R2, TRAIN), 450);
        // Tiny grid: the 240-frame floor applies. Zero train samples: never divides by 0.
        assert_eq!(
            path_bridge_full_coverage_train_steps(64, TRAIN),
            PATH_BRIDGE_WARMUP_TRAIN
        );
        assert_eq!(
            path_bridge_full_coverage_train_steps(0, 0),
            PATH_BRIDGE_WARMUP_TRAIN
        );
        assert_eq!(path_bridge_ramp(0, GRID_R1, TRAIN), 0.0);
        assert_eq!(path_bridge_ramp(-5, GRID_R1, TRAIN), 0.0);
        assert_close(path_bridge_ramp(full_r1 / 2, GRID_R1, TRAIN), 0.5);
        // Smoothstep: slow start, slow finish, never above 1.
        assert!(path_bridge_ramp(full_r1 / 4, GRID_R1, TRAIN) < 0.25);
        assert!(path_bridge_ramp(full_r1 - 1, GRID_R1, TRAIN) > 0.99);
        assert!(path_bridge_ramp(full_r1 - 1, GRID_R1, TRAIN) < 1.0);
        assert_eq!(path_bridge_ramp(full_r1, GRID_R1, TRAIN), 1.0);
        assert_eq!(path_bridge_ramp(100_000, GRID_R1, TRAIN), 1.0);
        // The 420-frame A/B at res_div=1 covered only 420*2048/3686400 = 23.3% of the
        // grid: the coverage ramp keeps the correction at smoothstep(0.2333) ~= 0.138,
        // so even at full confidence it is a fraction of the 4% relative bound.
        let r1_420 = path_bridge_ramp(420, GRID_R1, TRAIN);
        assert!(r1_420 > 0.13 && r1_420 < 0.15, "{r1_420}");
        // res_div=2 needs 450 frames; 420 frames is 93.3% covered -> 0.987 (nearly open).
        let r2_420 = path_bridge_ramp(420, GRID_R2, TRAIN);
        assert!(r2_420 > 0.98 && r2_420 < 1.0, "{r2_420}");
        // Monotonic over the whole ramp.
        let mut previous = 0.0f32;
        for step in 0..=(full_r1 + 10) {
            let value = path_bridge_ramp(step, GRID_R1, TRAIN);
            assert!(value >= previous, "ramp must not go backwards at {step}");
            previous = value;
        }
    }

    #[test]
    fn the_path_bridge_confidence_is_the_noise_fraction_of_the_measured_error() {
        fn diag(error: f32, noise: f32, heldout: i32, drift: i32, valid: bool) -> NrcDiag {
            NrcDiag {
                valid,
                n_heldout: heldout,
                n_drift: drift,
                rel_l1_heldout: error,
                rel_drift_heldout: noise,
                ..NrcDiag::default()
            }
        }
        // No completed readback, no hold-out or no drift pairs -> no confidence at all.
        assert_eq!(path_bridge_confidence(diag(0.2, 0.1, 100, 90, false)), 0.0);
        assert_eq!(path_bridge_confidence(diag(0.2, 0.1, 0, 90, true)), 0.0);
        assert_eq!(path_bridge_confidence(diag(0.2, 0.1, 100, 0, true)), 0.0);
        // Error at the noise floor -> fully confident; below it clamps to 1.
        assert_close(path_bridge_confidence(diag(0.10, 0.10, 100, 90, true)), 1.0);
        assert_close(path_bridge_confidence(diag(0.05, 0.10, 100, 90, true)), 1.0);
        // Twice the noise floor -> (1/2)^2 = 0.25; ten times -> 0.01.
        assert_close(
            path_bridge_confidence(diag(0.20, 0.10, 100, 90, true)),
            0.25,
        );
        assert_close(
            path_bridge_confidence(diag(1.00, 0.10, 100, 90, true)),
            0.01,
        );
        // Degenerate / non-finite readings disable the correction.
        assert_eq!(path_bridge_confidence(diag(0.0, 0.1, 100, 90, true)), 0.0);
        assert_eq!(path_bridge_confidence(diag(0.2, 0.0, 100, 90, true)), 0.0);
        assert_eq!(
            path_bridge_confidence(diag(f32::NAN, 0.1, 100, 90, true)),
            0.0
        );
        assert_eq!(
            path_bridge_confidence(diag(0.2, f32::INFINITY, 100, 90, true)),
            0.0
        );
    }

    #[test]
    fn fixed_gate_env_accepts_only_finite_values_in_the_unit_interval() {
        // Unset and empty mean "no control": the default gate path is untouched.
        assert_eq!(parse_fixed_gate(None), FixedGateEnv::Unset);
        assert_eq!(parse_fixed_gate(Some("")), FixedGateEnv::Unset);
        assert_eq!(parse_fixed_gate(Some("   \t")), FixedGateEnv::Unset);
        // Endpoints and a fractional value, with surrounding whitespace tolerated.
        assert_eq!(parse_fixed_gate(Some("0")), FixedGateEnv::Fixed(0.0));
        assert_eq!(parse_fixed_gate(Some(" 1 ")), FixedGateEnv::Fixed(1.0));
        assert_eq!(parse_fixed_gate(Some("0.25")), FixedGateEnv::Fixed(0.25));
        assert_eq!(parse_fixed_gate(Some("1.000")), FixedGateEnv::Fixed(1.0));
        // -0.0 is canonicalised to +0.0: the shader's `> 0.0` test treats both as closed.
        assert_eq!(parse_fixed_gate(Some("-0.0")), FixedGateEnv::Fixed(0.0));
        // Anything outside [0,1] or not a finite decimal is rejected, never clamped into use.
        for bad in [
            "-0.01", "1.01", "2", "NaN", "nan", "inf", "-inf", "infinity", "true", "one", "0,5",
            "1e400",
        ] {
            assert_eq!(
                parse_fixed_gate(Some(bad)),
                FixedGateEnv::Invalid,
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn fixed_gate_overrides_the_coverage_ramp_and_confidence_terms() {
        const GRID_R1: u32 = 2560 * 1440;
        const TRAIN: u32 = 2048;
        let no_data = NrcDiag::default();
        let confident = NrcDiag {
            valid: true,
            n_heldout: 100,
            n_drift: 90,
            rel_l1_heldout: 0.10,
            rel_drift_heldout: 0.10,
            ..NrcDiag::default()
        };
        let no_conf = path_bridge_confidence(no_data);
        let full_conf = path_bridge_confidence(confident);
        assert_eq!(no_conf, 0.0);
        assert_close(full_conf, 1.0);
        // Production path (no control): closed during warm-up / without diagnostics, open at
        // full coverage with full confidence. This is the behaviour that must not change.
        assert_eq!(bridge_gate_value(0, GRID_R1, TRAIN, no_conf, None), 0.0);
        assert_eq!(
            bridge_gate_value(1, GRID_R1, TRAIN, full_conf, None),
            path_bridge_ramp(1, GRID_R1, TRAIN)
        );
        assert_eq!(
            bridge_gate_value(1800, GRID_R1, TRAIN, full_conf, None),
            1.0
        );
        assert_eq!(bridge_gate_value(1800, GRID_R1, TRAIN, no_conf, None), 0.0);
        // Control = 1 wins with zero training and no diagnostics at all.
        assert_eq!(
            bridge_gate_value(0, GRID_R1, TRAIN, no_conf, Some(1.0)),
            1.0
        );
        // Control = 0 wins even when the production terms would open the gate completely.
        assert_eq!(
            bridge_gate_value(100_000, GRID_R1, TRAIN, full_conf, Some(0.0)),
            0.0
        );
        // A fractional forced value passes through unchanged.
        assert_eq!(
            bridge_gate_value(0, GRID_R1, TRAIN, 0.0, Some(0.375)),
            0.375
        );
        // Explicit Some values are still defensively clamped / NaN-safe.
        assert_eq!(bridge_gate_value(0, GRID_R1, TRAIN, 0.0, Some(2.0)), 1.0);
        assert_eq!(bridge_gate_value(0, GRID_R1, TRAIN, 0.0, Some(-1.0)), 0.0);
        assert_eq!(
            bridge_gate_value(0, GRID_R1, TRAIN, 0.0, Some(f32::NAN)),
            0.0
        );
        // The host stage plan follows the forced gate, so gate=1 uses the full-grid target
        // filter and gate=0 the deferred sampled-only plan, identical to a natural closed/open
        // gate. That keeps the two arms' composites consistent with their Misc5.z values.
        let forced_one = bridge_gate_value(0, GRID_R1, TRAIN, no_conf, Some(1.0));
        let forced_zero = bridge_gate_value(100_000, GRID_R1, TRAIN, full_conf, Some(0.0));
        assert!(bridge_stage_plan(true, 0, forced_one).emit_full_grid_targets);
        assert!(!bridge_stage_plan(true, 0, forced_zero).emit_full_grid_targets);
        assert!(!bridge_stage_plan(true, 0, forced_one).calibration);
        assert!(!bridge_stage_plan(true, 0, forced_zero).calibration);
    }

    #[test]
    fn fixed_gate_lock_suppresses_every_reset_class_after_the_bridge_entry_reset() {
        let jump = Some(ResetOutcome::Reset {
            reason: "camera-jump",
            detail: 20.0,
        });
        let cooldown = Some(ResetOutcome::Suppressed {
            reason: "scene-box",
            detail: 0.2,
        });
        // Locked frame: both a would-be reset and a would-be cooldown suppression become a
        // lock suppression (effective None), so no reset reaches the provider.
        assert_eq!(fixed_gate_lock_outcome(jump, true), (None, jump));
        assert_eq!(fixed_gate_lock_outcome(cooldown, true), (None, cooldown));
        assert_eq!(fixed_gate_lock_outcome(None, true), (None, None));
        // Lock off (default, or the bridge-entry frame before arming): passthrough.
        assert_eq!(fixed_gate_lock_outcome(jump, false), (jump, None));
        assert_eq!(fixed_gate_lock_outcome(cooldown, false), (cooldown, None));
        assert_eq!(fixed_gate_lock_outcome(None, false), (None, None));

        // State machine over the frames of one bridge session:
        //   entry frame: not yet locked -> reset allowed -> arm
        //   following frames: locked -> every reset suppressed, arm is a no-op
        //   bridge leaves (hybrid): lock clears; next entry re-arms after its reset
        let mut locked = false;
        assert!(!fixed_gate_lock_active(true, true, locked));
        assert!(fixed_gate_should_arm(true, true, true, locked));
        locked = true;
        assert!(fixed_gate_lock_active(true, true, locked));
        assert!(!fixed_gate_should_arm(true, false, true, locked));
        // A hybrid frame is never locked even if a stale flag were set.
        assert!(!fixed_gate_lock_active(false, true, locked));
        assert!(!fixed_gate_should_arm(false, false, true, locked));
        // Control unset: never locked, never armed, whatever the bridge state.
        assert!(!fixed_gate_lock_active(true, false, false));
        assert!(!fixed_gate_should_arm(true, true, false, false));
    }

    /// Tail closure for the 2026-12-21 fixed-gate paired capture.
    ///
    /// `record_frame` decides the raw reset first, passes it through the fixed-gate lock, and
    /// only then writes the forced gate. This model drives the real `decide_reset` plus the
    /// same fixed-gate helpers in that order over an entry -> locked frames with every reset
    /// class -> route exit -> re-entry session. It asserts that a reset condition inside a
    /// locked bridge session never reaches the provider, never clears `train_steps` or
    /// increments `resets`, and that the forced gate stays exact across that state.
    #[test]
    fn fixed_gate_session_simulation_stays_pinned_across_reset_conditions_and_reentry() {
        const GRID: u32 = 230_400; // 1280x720 at res_div=2: the fixed-gate scenario grid

        struct Sim {
            config: NrcConfig,
            state: NrcFrameState,
            bridge_active: bool,
            frame: u64,
            fixed_gate: Option<f32>,
        }

        impl Sim {
            fn step(
                &mut self,
                bridge: bool,
                bbox_shift: f32,
                camera_delta: f32,
                sun_deg: f32,
                motion_reset: bool,
            ) -> (Option<ResetOutcome>, Option<ResetOutcome>, Option<f32>) {
                self.frame += 1;
                let entered = bridge && !self.bridge_active;
                if bridge != self.bridge_active {
                    self.bridge_active = bridge;
                    self.state.reset_next = true;
                }
                if !bridge {
                    self.state.fixed_gate_locked = false;
                }
                // Same order as `record_frame`: raw frozen decision -> fixed-gate lock ->
                // apply/suppress -> arm -> forced gate value.
                let raw = decide_reset(
                    &self.state,
                    &self.config,
                    bbox_shift,
                    camera_delta,
                    sun_deg,
                    motion_reset,
                    self.frame,
                );
                let lock_active = fixed_gate_lock_active(
                    bridge,
                    self.fixed_gate.is_some(),
                    self.state.fixed_gate_locked,
                );
                let (effective, lock_suppressed) = fixed_gate_lock_outcome(raw, lock_active);
                if let Some(ResetOutcome::Reset { reason, .. }) = effective {
                    self.state.reset_next = false;
                    self.state.train_steps = 0;
                    self.state.last_reset_frame = self.frame as i64;
                    self.state.resets += 1;
                    assert_eq!(
                        reason, "init",
                        "only the entry/exit init reset may be applied in this session"
                    );
                }
                if lock_suppressed.is_some() {
                    self.state.reset_next = false;
                }
                if fixed_gate_should_arm(
                    bridge,
                    entered,
                    self.fixed_gate.is_some(),
                    self.state.fixed_gate_locked,
                ) {
                    self.state.fixed_gate_locked = true;
                }
                let gate = bridge.then(|| {
                    bridge_gate_value(
                        self.state.train_steps,
                        GRID,
                        self.config.train_samples,
                        0.0, // even without any confidence readback
                        self.fixed_gate,
                    )
                });
                // This scenario trains every frame, as `train_every=1` does.
                self.state.train_steps += 1;
                (raw, effective, gate)
            }
        }

        for fixed in [0.0f32, 1.0f32] {
            let mut sim = Sim {
                config: NrcConfig::default(),
                state: NrcFrameState::default(),
                bridge_active: false,
                frame: 0,
                fixed_gate: Some(fixed),
            };

            // Bridge entry: the one init reset is applied, then the lock arms.
            let (raw, effective, gate) = sim.step(true, 0.0, 0.0, 0.0, false);
            assert!(matches!(
                raw,
                Some(ResetOutcome::Reset { reason: "init", .. })
            ));
            assert_eq!(effective, raw);
            assert_eq!(gate, Some(fixed));
            assert_eq!(sim.state.resets, 1);
            assert!(sim.state.fixed_gate_locked);

            // Every frozen reset trigger inside the locked bridge session: the raw decision
            // still exists, the lock turns it into `None`, and the forced gate stays exact.
            let triggers = [
                (0.5f32, 0.0f32, 0.0f32, false, "scene-box"),
                (0.0, 20.0, 0.0, false, "camera-jump"),
                (0.0, 0.0, 30.0, false, "sun-jump"),
                (0.0, 8.0, 0.0, true, "teleport(motion)"),
            ];
            for (bbox, cam, sun, motion, expected_reason) in triggers {
                let before = sim.state.train_steps;
                let (raw, effective, gate) = sim.step(true, bbox, cam, sun, motion);
                let reason = match raw {
                    Some(ResetOutcome::Reset { reason, .. })
                    | Some(ResetOutcome::Suppressed { reason, .. }) => reason,
                    None => panic!("{expected_reason} must produce a raw reset decision"),
                };
                assert_eq!(reason, expected_reason);
                assert_eq!(effective, None, "lock must drop {expected_reason}");
                assert_eq!(gate, Some(fixed), "gate pinned after {expected_reason}");
                assert_eq!(sim.state.resets, 1, "{expected_reason} must not reset");
                assert_eq!(
                    sim.state.train_steps,
                    before + 1,
                    "{expected_reason} must not restart the train clock"
                );
                assert!(sim.state.fixed_gate_locked);
            }

            // Outlast the cooldown, then fire a raw (not cooldown-suppressed) camera jump.
            // The lock must still drop it: the condition is a real reset request by then.
            for _ in 0..26 {
                let (_, effective, gate) = sim.step(true, 0.0, 0.0, 0.0, false);
                assert_eq!(effective, None);
                assert_eq!(gate, Some(fixed));
            }
            let before = sim.state.train_steps;
            let (raw, effective, gate) = sim.step(true, 0.0, 20.0, 0.0, false);
            assert!(matches!(
                raw,
                Some(ResetOutcome::Reset {
                    reason: "camera-jump",
                    ..
                })
            ));
            assert_eq!(effective, None);
            assert_eq!(gate, Some(fixed));
            assert_eq!(sim.state.resets, 1);
            assert_eq!(sim.state.train_steps, before + 1);

            // An explicit reset request inside the locked session (the learning-rate config
            // change path sets `reset_next = true`) is also dropped and cleared.
            sim.state.reset_next = true;
            let (raw, effective, gate) = sim.step(true, 0.0, 0.0, 0.0, false);
            assert!(matches!(
                raw,
                Some(ResetOutcome::Reset { reason: "init", .. })
            ));
            assert_eq!(effective, None);
            assert_eq!(gate, Some(fixed));
            assert_eq!(sim.state.resets, 1);
            assert!(!sim.state.reset_next);
            assert!(sim.state.fixed_gate_locked);

            // Route exit (the observed RESET #4 at frame 4174/4180): the bridge has ended, so
            // the lock is off and the route-change init reset is applied to the hybrid route.
            let (raw, effective, gate) = sim.step(false, 0.0, 0.0, 0.0, false);
            assert!(matches!(
                raw,
                Some(ResetOutcome::Reset { reason: "init", .. })
            ));
            assert_eq!(effective, raw);
            assert_eq!(gate, None, "hybrid frames do not consume the bridge gate");
            assert_eq!(sim.state.resets, 2);
            assert!(!sim.state.fixed_gate_locked);

            // Re-entry: one clean init reset, then the lock re-arms and suppresses again.
            let (raw, effective, gate) = sim.step(true, 0.0, 0.0, 0.0, false);
            assert!(matches!(
                raw,
                Some(ResetOutcome::Reset { reason: "init", .. })
            ));
            assert_eq!(effective, raw);
            assert_eq!(gate, Some(fixed));
            assert_eq!(sim.state.resets, 3);
            assert!(sim.state.fixed_gate_locked);
            let (raw, effective, gate) = sim.step(true, 0.0, 20.0, 0.0, false);
            assert!(raw.is_some());
            assert_eq!(effective, None);
            assert_eq!(gate, Some(fixed));
            assert_eq!(sim.state.resets, 3);
        }

        // The forced gate is a pure function of the control value: reset-driven training
        // progress (0 after a reset vs. many completed training frames) and confidence cannot
        // move it. This is the second, independent reason a reset cannot unpin Misc5.z.
        let config = NrcConfig::default();
        for value in [0.0f32, 0.25, 1.0] {
            for train_steps in [0i64, 1, 1_800, 100_000] {
                for confidence in [0.0f32, 1.0] {
                    assert_eq!(
                        bridge_gate_value(
                            train_steps,
                            GRID,
                            config.train_samples,
                            confidence,
                            Some(value)
                        ),
                        value
                    );
                }
            }
        }
    }

    /// The pure helpers above are only useful if `record_frame` actually calls them. Pin the
    /// wiring and the untouched production fallback without needing a live GPU frame:
    /// env read -> gate value -> Misc5.z, the bridge-entry/arm/reset-lock call sites, and the
    /// original `ramp * confidence` expression as the no-control branch.
    #[test]
    fn fixed_gate_control_is_wired_into_record_frame_with_default_fallback() {
        let source = include_str!("radiance_cache.rs");
        // Every marker is assembled at run time from fragments, so this test's own text is
        // never a verbatim match: each assertion can only pass if the production code has it.
        let markers = [
            [
                "pub const NRC_FIXED_GATE_ENV: &str = ",
                "\"DX12_NRC_FIXED_GATE\";",
            ]
            .concat(),
            ["let fixed_gate = ", "fixed_gate_override();"].concat(),
            ["let bridge_entered = bridge ", "&& !*path_bridge_active;"].concat(),
            [
                "fixed_gate_lock_active(bridge, ",
                "fixed_gate.is_some(), frame_state.fixed_gate_locked)",
            ]
            .concat(),
            ["fixed_gate_lock_outcome(raw_outcome, ", "lock_active)"].concat(),
            ["fixed_gate_", "should_arm("].concat(),
            ["params.misc5[2] = ", "bridge_gate_value("].concat(),
            ["gateLock=", "fixed"].concat(),
            ["reset suppressed by ", "fixed-gate lock"].concat(),
            [
                "path_bridge_ramp(train_steps, grid_count, train_samples) ",
                "* bridge_confidence",
            ]
            .concat(),
        ];
        for marker in markers {
            assert!(
                source.contains(marker.as_str()),
                "fixed-gate control source lost {marker:?}"
            );
        }
        // The old inline gate expression at the record_frame call site is gone: all gate
        // computation now goes through bridge_gate_value, whose None branch is the original
        // formula pinned above. (The fragments are joined at run time so this test's own
        // source text cannot satisfy the negative check.)
        let old_inline = [
            "path_bridge_ramp(frame_state.train_steps, ",
            "state.grid_count, cfg.train_samples)",
        ]
        .concat();
        assert!(!source.contains(&old_inline));
        // The control is env-only and confined to this module: no Java/JNI/setter plumbing was
        // added for it, and the shader still reads the same Misc5.z field.
        let setter = ["set_fixed_", "gate"].concat();
        assert!(!source.contains(&setter));
    }

    #[test]
    fn closed_gate_inference_cadence_env_accepts_only_integers_in_range() {
        assert_eq!(parse_inference_cadence(None), InferenceCadenceEnv::Unset);
        assert_eq!(
            parse_inference_cadence(Some("")),
            InferenceCadenceEnv::Unset
        );
        assert_eq!(
            parse_inference_cadence(Some(" \t\n")),
            InferenceCadenceEnv::Unset
        );
        assert_eq!(
            parse_inference_cadence(Some("1")),
            InferenceCadenceEnv::Cadence(1)
        );
        assert_eq!(
            parse_inference_cadence(Some(" 16 ")),
            InferenceCadenceEnv::Cadence(16)
        );
        assert_eq!(
            parse_inference_cadence(Some("600")),
            InferenceCadenceEnv::Cadence(NRC_CLOSED_GATE_INFERENCE_CADENCE_MAX)
        );
        for bad in [
            "0", "-1", "601", "1.0", "2x", "NaN", "inf", "true", "0x10", "1e1",
        ] {
            assert_eq!(
                parse_inference_cadence(Some(bad)),
                InferenceCadenceEnv::Invalid,
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn closed_gate_inference_max_gate_env_accepts_only_values_in_range() {
        assert_eq!(parse_inference_max_gate(None), InferenceMaxGateEnv::Unset);
        assert_eq!(
            parse_inference_max_gate(Some("")),
            InferenceMaxGateEnv::Unset
        );
        assert_eq!(
            parse_inference_max_gate(Some(" \t\n")),
            InferenceMaxGateEnv::Unset
        );
        assert_eq!(
            parse_inference_max_gate(Some("0")),
            InferenceMaxGateEnv::MaxGate(0.0)
        );
        assert_eq!(
            parse_inference_max_gate(Some("-0.0")),
            InferenceMaxGateEnv::MaxGate(0.0)
        );
        assert_eq!(
            parse_inference_max_gate(Some("0.02")),
            InferenceMaxGateEnv::MaxGate(0.02)
        );
        assert_eq!(
            parse_inference_max_gate(Some(" 0.0064 ")),
            InferenceMaxGateEnv::MaxGate(0.0064)
        );
        assert_eq!(
            parse_inference_max_gate(Some("0.1")),
            InferenceMaxGateEnv::MaxGate(NRC_CLOSED_GATE_INFERENCE_MAX_GATE_LIMIT)
        );
        for bad in [
            "-0.0001", "0.1001", "0.2", "-1", "NaN", "nan", "inf", "-inf", "infinity", "true",
            "0,02", "1e-3x", "0x1p-2",
        ] {
            assert_eq!(
                parse_inference_max_gate(Some(bad)),
                InferenceMaxGateEnv::Invalid,
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn provider_pass_plan_skips_only_closed_gate_work_and_keeps_open_gate_full_inference() {
        let full = ProviderPassPlan {
            dispatch: true,
            inference: true,
            training: true,
        };
        let infer_only = ProviderPassPlan {
            dispatch: true,
            inference: true,
            training: false,
        };
        let train_only = ProviderPassPlan {
            dispatch: true,
            inference: false,
            training: true,
        };
        let idle = ProviderPassPlan {
            dispatch: false,
            inference: false,
            training: false,
        };

        // Default cadence: a training frame at a closed gate is the frozen full pass, and a
        // genuinely idle closed-gate frame (no training queued, no reset) skips the provider.
        assert_eq!(provider_pass_plan(true, 0, 0.0, true, false, 1, 1), full);
        assert_eq!(provider_pass_plan(true, 0, 0.0, false, false, 1, 1), idle);
        // Reset is never cadenced: it keeps full inference even at a closed gate.
        assert_eq!(
            provider_pass_plan(true, 0, 0.0, false, true, 16, 1),
            ProviderPassPlan {
                dispatch: true,
                inference: true,
                training: false,
            }
        );
        assert_eq!(provider_pass_plan(true, 0, 0.0, true, true, 16, 1), full);

        // Experimental cadence 4: every closed-gate training frame still trains; full inference
        // runs only on frame multiples of 4.
        for frame in 1..=8u64 {
            let plan = provider_pass_plan(true, 0, 0.0, true, false, 4, frame);
            assert!(plan.training, "training must continue on frame {frame}");
            assert!(plan.dispatch);
            assert_eq!(plan.inference, frame % 4 == 0, "frame {frame}");
            if frame % 4 == 0 {
                assert_eq!(plan, full);
            } else {
                assert_eq!(plan, train_only);
            }
        }
        // With no training queued, non-cadence frames skip even the provider dispatch.
        for frame in 1..=8u64 {
            let plan = provider_pass_plan(true, 0, 0.0, false, false, 4, frame);
            assert_eq!(plan.training, false);
            if frame % 4 == 0 {
                assert_eq!(plan, infer_only);
            } else {
                assert_eq!(plan, idle);
            }
        }

        // Any positive gate (even tiny) runs full inference on every frame.
        assert_eq!(
            provider_pass_plan(true, 0, 1.0e-6, true, false, 16, 1),
            full
        );
        assert_eq!(
            provider_pass_plan(true, 0, 1.0e-6, false, false, 16, 1),
            infer_only
        );
        // Debug views and hybrid NRC always run full inference: their consumers read PredOut /
        // GridTarget every frame even when the bridge correction gate is zero.
        assert_eq!(
            provider_pass_plan(true, 1, 0.0, false, false, 16, 1),
            infer_only
        );
        assert_eq!(
            provider_pass_plan(false, 0, 0.0, false, false, 16, 1),
            infer_only
        );
        // NaN and negative gates are closed exactly like the shader's `!(gate > 0.0)` test.
        assert_eq!(
            provider_pass_plan(true, 0, f32::NAN, true, false, 16, 1),
            train_only
        );
        assert_eq!(
            provider_pass_plan(true, 0, -1.0, true, false, 16, 1),
            train_only
        );
        assert_eq!(provider_pass_plan(true, 0, -0.0, false, false, 1, 1), idle);
        // Cadence 1 explicitly requested is the frozen every-training-frame inference path.
        for frame in 1..=8u64 {
            assert_eq!(
                provider_pass_plan(true, 0, 0.0, true, false, 1, frame),
                full
            );
        }
    }

    #[test]
    fn max_gate_deadband_zeroes_tiny_gate_only_at_normal_bridge_view() {
        const MAX_GATE: f32 = 0.02;
        // The reported forest gates 0.0014 and 0.0064, and the inclusive threshold itself, are
        // in the deadband and become exact zero for the shader and pass plans.
        for raw in [1.0e-6f32, 0.0014, 0.0064, 0.0199, MAX_GATE] {
            assert_eq!(
                effective_bridge_gate(true, 0, raw, MAX_GATE),
                0.0,
                "raw gate {raw} must clamp to exact zero"
            );
        }
        // Any gate above the threshold is returned unchanged and restores the full correction.
        for raw in [0.0201f32, 0.05, 0.1, 0.5, 1.0] {
            assert_eq!(effective_bridge_gate(true, 0, raw, MAX_GATE), raw);
        }
        // Default threshold 0 preserves the raw gate bit-for-bit at and above zero.
        for raw in [0.0f32, 1.0e-6, 0.0064, 0.02, 1.0] {
            assert_eq!(
                effective_bridge_gate(true, 0, raw, 0.0).to_bits(),
                raw.to_bits()
            );
        }
        // Exact zero, negative and NaN gates are already closed in the shader and are left
        // unchanged: only tiny positive gates are clamped away by the opt-in deadband.
        assert_eq!(effective_bridge_gate(true, 0, 0.0, MAX_GATE), 0.0);
        assert_eq!(effective_bridge_gate(true, 0, -0.5, MAX_GATE), -0.5);
        assert!(effective_bridge_gate(true, 0, f32::NAN, MAX_GATE).is_nan());
        // Hybrid NRC and debug views are never clamped.
        assert_eq!(effective_bridge_gate(false, 0, 0.0064, MAX_GATE), 0.0064);
        assert_eq!(effective_bridge_gate(true, 1, 0.0064, MAX_GATE), 0.0064);
        // Defensive sanitising of a threshold passed outside the env parser: NaN/negative -> 0,
        // >0.1 clamps to 0.1.
        assert_eq!(effective_bridge_gate(true, 0, 0.0064, f32::NAN), 0.0064);
        assert_eq!(effective_bridge_gate(true, 0, 0.0064, -1.0), 0.0064);
        assert_eq!(effective_bridge_gate(true, 0, 0.0999, 0.5), 0.0);
        assert_eq!(effective_bridge_gate(true, 0, 0.1001, 0.5), 0.1001);
    }

    #[test]
    fn max_gate_threshold_cadences_effective_closed_tiny_gate_without_grid_emission() {
        const MAX_GATE: f32 = 0.02;
        let full = ProviderPassPlan {
            dispatch: true,
            inference: true,
            training: true,
        };
        let infer_only = ProviderPassPlan {
            dispatch: true,
            inference: true,
            training: false,
        };
        let train_only = ProviderPassPlan {
            dispatch: true,
            inference: false,
            training: true,
        };
        let idle = ProviderPassPlan {
            dispatch: false,
            inference: false,
            training: false,
        };

        // Raw gates 0.0014 and 0.0064 (the reported forest timeline) are clamped to effective zero,
        // so non-cadence training frames behave exactly like the exact-zero plan: provider
        // training only, no inference, no EMIT and no metric.
        for raw in [0.0014f32, 0.0064, MAX_GATE] {
            let effective = effective_bridge_gate(true, 0, raw, MAX_GATE);
            assert_eq!(effective, 0.0);
            assert_eq!(
                provider_pass_plan(true, 0, effective, true, false, 16, 1),
                train_only
            );
            assert_eq!(
                provider_pass_plan(true, 0, effective, false, false, 16, 1),
                idle
            );
            // Cadence frames still run full inference to refresh confidence; with effective gate
            // zero the shader stage plan skips the full-grid target filtering there.
            assert_eq!(
                provider_pass_plan(true, 0, effective, true, false, 16, 16),
                full
            );
            assert_eq!(
                provider_pass_plan(true, 0, effective, false, false, 16, 16),
                infer_only
            );
        }
        // Any raw gate above the threshold survives as a positive effective gate and restores
        // full inference on every frame.
        let effective = effective_bridge_gate(true, 0, 0.0201, MAX_GATE);
        assert_eq!(effective, 0.0201);
        assert_eq!(
            provider_pass_plan(true, 0, effective, true, false, 16, 1),
            full
        );
        assert_eq!(
            provider_pass_plan(true, 0, effective, false, false, 16, 1),
            infer_only
        );
        // Hybrid NRC and debug views are not clamped by the deadband.
        for (bridge, debug) in [(false, 0u32), (true, 1u32)] {
            let effective = effective_bridge_gate(bridge, debug, 0.0064, MAX_GATE);
            assert_eq!(effective, 0.0064);
            assert_eq!(
                provider_pass_plan(bridge, debug, effective, false, false, 16, 1),
                infer_only
            );
        }
        // With cadence 1 a training frame inside the deadband still keeps the frozen full pass;
        // only a no-training idle frame uses the opt-in closed threshold.
        let effective = effective_bridge_gate(true, 0, 0.0064, MAX_GATE);
        assert_eq!(effective, 0.0);
        assert_eq!(
            provider_pass_plan(true, 0, effective, true, false, 1, 1),
            full
        );
        assert_eq!(
            provider_pass_plan(true, 0, effective, false, false, 1, 1),
            idle
        );
    }

    #[test]
    fn max_gate_threshold_keeps_training_every_frame_across_the_reported_gate_timeline() {
        const MAX_GATE: f32 = 0.02;
        const CADENCE: u32 = 16;
        for gate in [0.0f32, 0.0014, 0.0064, 0.0199, 0.02] {
            for frame in 1..=64u64 {
                let effective = effective_bridge_gate(true, 0, gate, MAX_GATE);
                assert_eq!(effective, 0.0, "gate {gate} is inside the deadband");
                let plan = provider_pass_plan(true, 0, effective, true, false, CADENCE, frame);
                assert!(plan.training, "gate {gate}, frame {frame}");
                assert!(plan.dispatch, "gate {gate}, frame {frame}");
                assert_eq!(
                    plan.inference,
                    frame % u64::from(CADENCE) == 0,
                    "gate {gate} is <= threshold on frame {frame}"
                );
            }
        }
        // Above the threshold every frame is the frozen full pass again.
        for frame in 1..=64u64 {
            let effective = effective_bridge_gate(true, 0, 0.0201, MAX_GATE);
            assert_eq!(effective, 0.0201);
            let plan = provider_pass_plan(true, 0, effective, true, false, CADENCE, frame);
            assert_eq!(
                plan,
                ProviderPassPlan {
                    dispatch: true,
                    inference: true,
                    training: true,
                }
            );
        }
    }

    #[test]
    fn closed_gate_cadence_removes_inference_from_a_full_warmup_without_losing_training() {
        const GRID_R1: u32 = 2560 * 1440;
        const TRAIN: u32 = 2048;
        const CADENCE: u32 = 16;
        let full_steps = path_bridge_full_coverage_train_steps(GRID_R1, TRAIN);
        assert_eq!(full_steps, 1800);
        let mut inference_frames = 0u64;
        let mut training_frames = 0u64;
        let mut dispatch_frames = 0u64;
        for frame in 1..=full_steps as u64 {
            let plan = provider_pass_plan(true, 0, 0.0, true, false, CADENCE, frame);
            if plan.inference {
                inference_frames += 1;
            }
            if plan.training {
                training_frames += 1;
            }
            if plan.dispatch {
                dispatch_frames += 1;
            }
        }
        assert_eq!(inference_frames, full_steps as u64 / u64::from(CADENCE));
        assert_eq!(training_frames, full_steps as u64);
        assert_eq!(dispatch_frames, full_steps as u64);
        assert!(
            inference_frames * 10 < full_steps as u64,
            "cadence 16 must remove >90% of full-grid inference frames during a clean warm-up"
        );
        // The coverage ramp is a function of train_steps only; every training frame was kept.
        assert_eq!(path_bridge_ramp(full_steps, GRID_R1, TRAIN), 1.0);
    }

    #[test]
    fn readback_copy_is_submitted_only_for_an_inference_frame_without_one_in_flight() {
        assert!(readback_copy_due(1, false, true));
        assert!(!readback_copy_due(0, false, true), "no previous frame");
        assert!(!readback_copy_due(1, true, true), "copy already pending");
        assert!(
            !readback_copy_due(1, false, false),
            "a frame without inference has stale PredOut metric"
        );
    }

    /// Pin that the new pass plan and the readback-freshness guard are actually wired into
    /// `record_frame`, not merely present as helpers. Markers are assembled at run time so this
    /// test's own source text cannot satisfy the checks.
    #[test]
    fn closed_gate_inference_plan_is_wired_into_record_frame() {
        // Git on Windows checks this file out with CRLF; normalize before matching
        // multi-line wiring markers so the pin is line-ending independent.
        let source = include_str!("radiance_cache.rs").replace("\r\n", "\n");
        for marker in [
            ["let pass_plan = ", "provider_pass_plan("].concat(),
            [
                "let closed_gate_max_gate = ",
                "closed_gate_inference_max_gate();",
            ]
            .concat(),
            ["state.last_inference = ", "pass_plan.inference;"].concat(),
            ["let outcome = if pass_plan.dispatch", " {"].concat(),
            [
                "if pass_plan.inference {",
                "\n            state.dispatch(&list, PSO_EMIT, state.grid_count.div_ceil(64), 1);",
            ]
            .concat(),
            [
                "if pass_plan.inference {",
                "\n            state.dispatch(&list, PSO_METRIC, 1, 1);",
            ]
            .concat(),
            ["maxGate={closed_gate_max_gate:", ".4}"].concat(),
            ["gateRaw={raw_bridge_gate:", ".4}"].concat(),
            ["params.misc5[2] = ", "effective_gate;"].concat(),
        ] {
            assert!(
                source.contains(marker.as_str()),
                "closed-gate inference plan source lost {marker:?}"
            );
        }
        assert!(source.contains("readback_copy_due("));
        assert!(source.contains("effective_bridge_gate("));
    }

    /// Source contract for the path-trace bridge tuning (F-013-A, 2026-12-20). The visual
    /// safety of the opt-in bridge lives in the shader, so pin the exact mechanisms here:
    /// filtered per-cell target, edge rejection, agreement gate, gain cap, ramp and bound.
    #[test]
    fn path_bridge_shader_is_cell_filtered_gated_and_bounded() {
        let source = include_str!("../../shaders/hlsl/nrc_gi.hlsl");
        for marker in [
            // u16 per-cell target buffer, written by NrcEmitGrid and read by both
            // NrcTraceSamples and the Stage-D2 bridge correction.
            "RWStructuredBuffer<float4> GridTarget : register(u16);",
            "bool PathBridgeCellTarget(uint g, float3 Pc, float3 Nc, out float3 target)",
            "GridTarget[g] = float4(0.0, 0.0, 0.0, 0.0);",
            "bridgeValid = PathBridgeCellTarget(g, P, N, bridgeTarget);",
            "const float4 cellTarget = GridTarget[g];",
            "const float4 gt = GridTarget[g];",
            // Coherent-footprint rejection: sky tap or off-plane tap drops the cell.
            "if (IsSkyDepth(dq)) return false;",
            "if (abs(dot(Pq - Pc, Nc)) / dist > tolD) return false;",
            // Firefly clamp and single-tap outlier rejection.
            "#define PATH_BRIDGE_TAP_CLAMP 8.0",
            "if (maxL > 4.0 * others + 1.0) return false;",
            // Training-sample spatial mapping (F-013-A second investigation): an odd
            // stride coprime to the grid; the old `total / T` stride left 7/8 of the
            // columns at res_div=1 never trained (trainBase and stride shared a factor).
            "uint NrcGcd(uint a, uint b)",
            "uint NrcTrainingStride(uint total, uint T)",
            "NrcGcd(stride, total) == 1u && NrcGcd(stride, T) == 1u",
            "uint step = (Misc5.w > 0.5) ? NrcTrainingStride(total, T)",
            ": max(total / max(T, 1u), 1u);",
            // Normalised correction: dimensionless residual of the indirect signal,
            // applied as a bounded relative modulation of the decoded display value.
            // Raw path-radiance units are no longer added to the display-linear target.
            "#define PATH_BRIDGE_REL_EPS 0.05",
            "#define PATH_BRIDGE_RESPONSE 0.5",
            "#define PATH_BRIDGE_MAX_REL 0.04",
            "const float3 relErr = (predB - tgtB) / (tgtB + PATH_BRIDGE_REL_EPS);",
            "float3 agree = saturate(1.0 - abs(relErr));",
            "const float gainB = clamp(gain, 0.0, 1.0);",
            "const float3 bridgeDisp = SceneColor.Load(int3(px, 0)).rgb;",
            "const float3 displayLin = pow(max(bridgeDisp, 0.0), gamma);",
            "* clamp(relErr * PATH_BRIDGE_RESPONSE, -PATH_BRIDGE_MAX_REL, PATH_BRIDGE_MAX_REL)",
            "* agree * (gainB * mask * ramp);",
            "if (any(isnan(delta)) || any(isinf(delta)))",
            "GiTex[px] = float4(delta, 1.0);",
            // GPU-cost reductions (F-013-A, 2026-12-20 performance pass).
            // Warp-aggregated inference slot allocation: one atomic per wave,
            // contiguous per-lane slots, still dense in [0, Counters[0]).
            "const uint prefix = WavePrefixCountBits(emits);",
            "const uint waveCount = WaveActiveSum(emits ? 1u : 0u);",
            "InterlockedAdd(Counters[0], waveCount, waveBase);",
            "const uint firstLane = WaveReadLaneFirst(emits ? WaveGetLaneIndex() : 0u);",
            "waveBase = WaveReadLaneAt(waveBase, firstLane);",
            "const uint slot = waveBase + prefix;",
            // Bridge-mode skipping: sun rays and calibration are hybrid/debug
            // inputs only; closed-gate frames defer target filtering to the
            // sampled cells and write an exact zero correction.
            "bool NrcBridgeDeferredTargets()",
            "return Misc5.w > 0.5 && !(Misc5.z > 0.0) && ((int)(Misc4.z + 0.5) == 0);",
            "const bool bridgeView = Misc5.w > 0.5 && ((int)(Misc4.z + 0.5) == 0);",
            "GridVis[g] = bridgeView ? 0.0 : SunVisibility(P, N, SunDir.xyz, Misc0.w);",
            "if (Misc5.w > 0.5 && !NrcBridgeDeferredTargets())",
            "cellValid = PathBridgeCellTarget(g, P, N, filteredTarget);",
            "if (debugMode == 0 && Misc5.w > 0.5 && !(Misc5.z > 0.0))",
            "GiTex[px] = float4(0.0, 0.0, 0.0, 1.0);",
            "if (debugMode == 0 && Misc5.w > 0.5)",
        ] {
            assert!(source.contains(marker), "bridge source lost {marker:?}");
        }
        // The old centre-pixel target and the unbounded 0.75*path bound must be gone.
        assert!(!source.contains("tgt = max(PathIndirect.Load"));
        assert!(!source.contains("pathId * 0.75 + 0.02"));
        // The old un-normalised radiance-domain correction must be gone: it added a
        // path-radiance delta straight to the post-tonemap display-linear value.
        assert!(!source.contains("float3 delta = (predB - tgtB) * agree"));
        assert!(!source.contains("const float3 bound = min(tgtB * 0.08 + 0.002"));
        // The bridge no longer uses the old `total / T` stride (it left cells
        // untrained); hybrid keeps it explicitly on the non-bridge branch.
        assert!(!source.contains("uint step = max(total / max(T, 1u), 1u);"));
        // The signed correction is never pre-clamped to positive in the shader: the
        // composite owns the sign (dropping the negative half would bias brightness).
        assert!(!source.contains("delta = max(delta, 0.0);"));
    }

    #[test]
    fn bridge_stage_plan_skips_only_hybrid_work_in_live_bridge_mode() {
        // Hybrid NRC: every stage and the full target grid are untouched.
        assert_eq!(
            bridge_stage_plan(false, 0, 0.0),
            BridgeStagePlan {
                calibration: true,
                copy_predictions: true,
                emit_full_grid_targets: true,
            }
        );
        // Bridge, normal view, correction gate closed (warm-up / confidence 0):
        // calibration and prediction copy are dead, targets are filtered on
        // demand for the sampled cells only.
        assert_eq!(
            bridge_stage_plan(true, 0, 0.0),
            BridgeStagePlan {
                calibration: false,
                copy_predictions: false,
                emit_full_grid_targets: false,
            }
        );
        // A NaN gate is treated like zero in both the host plan and the shader.
        assert_eq!(
            bridge_stage_plan(true, 0, f32::NAN),
            BridgeStagePlan {
                calibration: false,
                copy_predictions: false,
                emit_full_grid_targets: false,
            }
        );
        // Bridge, normal view, gate open: the upsampler reads every cell, so
        // EmitGrid must filter the full grid; the hybrid-only stages stay off.
        assert_eq!(
            bridge_stage_plan(true, 0, 1e-6),
            BridgeStagePlan {
                calibration: false,
                copy_predictions: false,
                emit_full_grid_targets: true,
            }
        );
        assert_eq!(
            bridge_stage_plan(true, 0, 0.75),
            BridgeStagePlan {
                calibration: false,
                copy_predictions: false,
                emit_full_grid_targets: true,
            }
        );
        // Debug views need the calibration tables and every target.
        for debug_view in [1u32, 2, 7, 8] {
            assert_eq!(
                bridge_stage_plan(true, debug_view, 0.0),
                BridgeStagePlan {
                    calibration: true,
                    copy_predictions: true,
                    emit_full_grid_targets: true,
                }
            );
        }
    }

    #[test]
    fn nrc_descriptor_layout_covers_the_bridge_target_uav() {
        // t0..t3 (depth, TLAS, scene colour, path indirect) + t4/t5 path-primary guides.
        assert_eq!(NRC_SRV_COUNT, 6);
        assert_eq!(NRC_GUIDE_NORMAL_SRV, 4);
        assert_eq!(NRC_GUIDE_ALBEDO_SRV, 5);
        assert_eq!(NRC_UAV_COUNT, 17);
        assert_eq!(NRC_DESCRIPTOR_COUNT, 23);
    }

    /// F-013-A round 9: bridge-mode NRC inputs take the path-primary normal/albedo/roughness
    /// from the guide textures (`t4`/`t5`), with a per-cell fallback to the frozen raster inputs
    /// and a hybrid route that never reads the guides.
    #[test]
    fn path_bridge_inputs_use_path_primary_guides_with_raster_fallback() {
        let source = include_str!("../../shaders/hlsl/nrc_gi.hlsl").replace("\r\n", "\n");
        for marker in [
            "Texture2D<float4> PathGuideNormal : register(t4);",
            "Texture2D<float4> PathGuideAlbedo : register(t5);",
            "int2 GridCellPixel(uint g, int2 maxRenderPx)",
            "bool LoadPathGuide(uint g, out float3 guideNormal, out float3 guideAlbedo, out float guideRoughness)",
            "if (!(gn.w >= 0.5) || !(len2 > 1e-8) || !(ga.a >= 0.0)) return false;",
            "guideNormal = gn.xyz * rsqrt(len2);",
            "guideAlbedo = saturate(ga.rgb);",
            "guideRoughness = saturate(ga.a);",
            "NrcInput MakeRecord(uint g, float3 P, float3 N, float3 V)",
            "float3 albedo = float3(Misc0.y, Misc0.y, Misc0.y);",
            "float roughness = Misc0.x;",
            "if (Misc5.w > 0.5)",
            "if (LoadPathGuide(g, guideNormal, guideAlbedo, guideRoughness))",
            "N = guideNormal;",
            "albedo = guideAlbedo;",
            "roughness = guideRoughness;",
            "PredIn[slot] = MakeRecord(g, P, N, V);",
            "NrcInput rec = MakeRecord(g, P, N, V);",
        ] {
            assert!(
                source.contains(marker),
                "NRC guide input source lost {marker:?}"
            );
        }
        // Both record producers (NrcEmitGrid inference inputs and NrcTraceSamples training/hold-out
        // inputs) pass the grid cell; the old 3-argument call no longer exists anywhere.
        assert!(!source.contains("MakeRecord(P, N, V)"));
        // Hybrid route is unchanged: the guide load is guarded by the bridge flag, and the
        // constants are the initial values the fallback keeps.
        let make_record = source
            .split("NrcInput MakeRecord(uint g, float3 P, float3 N, float3 V)")
            .nth(1)
            .expect("MakeRecord definition");
        let make_record = &make_record[..make_record.find("\n}").expect("MakeRecord end")];
        assert!(make_record.contains("if (Misc5.w > 0.5)"));
        assert!(make_record.contains("float3 albedo = float3(Misc0.y, Misc0.y, Misc0.y);"));
        assert!(make_record.contains("float roughness = Misc0.x;"));

        // Host side: the guide SRVs are written at t4/t5 (dummy scene colour when hybrid), the
        // descriptor-table base moved to heap slot 6, and a bridge frame without guides is
        // rejected instead of silently feeding raster-only inputs against path targets.
        let host = include_str!("radiance_cache.rs");
        for marker in [
            "const NRC_GUIDE_NORMAL_SRV: u32 = 4;",
            "const NRC_GUIDE_ALBEDO_SRV: u32 = 5;",
            "self.write_srv_texture(device, NRC_GUIDE_NORMAL_SRV, guide_format, guide_normal);",
            "self.write_srv_texture(device, NRC_GUIDE_ALBEDO_SRV, guide_format, guide_albedo);",
            "let uav = self.gpu_handle(NRC_SRV_COUNT);",
            "the path-trace bridge requires both path-primary guide \\",
            "guides={}",
        ] {
            assert!(
                host.contains(marker),
                "NRC guide host source lost {marker:?}"
            );
        }
    }

    /// The native hand-off passes the pipeline-owned guide textures to the bridge NRC frame only
    /// when that frame also receives the path-trace indirect signal (same dispatch); a hybrid
    /// frame gets `None` and never reads the guides.
    #[test]
    fn native_handoff_pairs_path_guides_with_the_path_indirect_signal() {
        let state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read native state.rs");
        for token in [
            "pub(crate) struct PathTraceIndirectSource",
            "let mut path_indirect = path_trace_source.and_then(|source| {",
            "let path_guides = if path_indirect.is_some() {",
            ".and_then(|pipeline| pipeline.path_guides())",
            "normal.width() == width as u32",
            "albedo.height() == height as u32",
            "redstone_ffx::radiance_cache::NrcPathGuides {",
            "path-trace bridge skipped: path-primary guide textures \\",
            "path_indirect,",
            "path_guides,",
        ] {
            assert!(
                state.contains(token),
                "native state missing path-guide hand-off token: {token}"
            );
        }
    }
}
