//! The true surface-class mask: `rt_surface_class.hlsl` + its dispatch and ring.
//!
//! The G-buffer's no-surface rule used to be the raw reversed-Z depth:
//! `depth <= SkyDepth::FAR_EPSILON` (3e-4). In a `near/z` reversed-Z convention that is also a
//! **distance cutoff** — `0.05 / 3e-4 = 166.7` blocks — so the far-plane sky band, the cloud
//! layer and far terrain are all written with the `linearDepth = 0` sentinel. AMD's Ray
//! Regeneration passthrough then neutralises those texels and the composite removes the direct
//! sun shadow there, even though the sun-cone mask traced rays to 256 blocks
//! (`docs/PRIOR-ART-RT-2026-12-14.md` §5.2/§9.1).
//!
//! This module produces the replacement the G-buffer consumes: a 1-channel class map written by
//! one primary-coverage ray for the **ambiguous band only** (`depth <= 3e-4`). The class is
//! decided from geometry, not from a depth epsilon:
//!
//! * `depth > 0` and `depth > band` -> [`SurfaceClass::Opaque`] without a ray. The old rule called
//!   the same texels surfaces, so this branch cannot change an image.
//! * ambiguous -> trace one ray from the camera to the depth-reconstructed point:
//!   * water TLAS hit -> [`SurfaceClass::Water`] (the water surface is always in front of the
//!     opaque depth sample it is drawn over);
//!   * scene TLAS hit -> [`SurfaceClass::Opaque`] (a real surface keeps its real linear depth);
//!   * miss -> [`SurfaceClass::None`] (sky, cloud, or geometry the RT scene does not hold).
//!
//! The class values are [`SurfaceClass`] (`0/1/2`); the Rust side and the HLSL share them
//! and `the_hlsl_declares_the_class_values` pins the pair.
//!
//! # Exact classifier inputs (the contract this module ships)
//!
//! | Input | Source | Why it is the right one |
//! |---|---|---|
//! | depth `t0` | `Session::rt_depth` (the mask's depth texture) | the surface the forward pass wrote |
//! | main TLAS `t1` | `AccelScene::active_tlas` | the *same* geometry the sun mask traces |
//! | water TLAS `t2` | `AccelScene::active_water_tlas` | water is excluded from the main TLAS |
//! | camera `b0` | `CameraBlock` (`InvVP`, camera position, size) | camera-relative reconstruction |
//!
//! # Risk (reported, not hidden)
//!
//! The class is only as complete as the RT scene. A surface that is not in the TLAS (an unloaded
//! section, an entity, a block entity, a cloud that the scene does not hold) is classified
//! `None` — the guide passes it through. Relative to the old rule this is a strict improvement
//! (far terrain that the TLAS holds becomes a surface; nothing that was a surface becomes
//! `None`), but it is not a coverage guarantee. Everything the sun mask cannot see is also
//! invisible here, so the two passes agree about which geometry exists.

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::contracts::SkyDepth;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, SrvViewDescription, Texture, TextureDescription,
    TextureUsage, UavViewDescription,
};
use redstone_gpu::{Device, GpuError, GpuFormat};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DISPATCH_RAYS_DESC, D3D12_GPU_VIRTUAL_ADDRESS_RANGE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE, ID3D12GraphicsCommandList4,
};
use windows::core::Interface;

use crate::accel::AccelScene;
use crate::dxr::DxrError;
use crate::gbuffer::CameraBlock;
use crate::rtpso::{
    SURFACE_CLASS_DESCRIPTORS, SURFACE_CLASS_ROOT_DEPTH, SURFACE_CLASS_ROOT_OUTPUT,
    SURFACE_CLASS_ROOT_TLAS, SURFACE_CLASS_ROOT_UNIFORMS, SURFACE_CLASS_ROOT_WATER_TLAS,
    SurfaceClassPipeline, descriptor_set, heap_slot,
};
use crate::stats::R32F_ORDINAL;

/// `GpuFormat` ordinal of `DXGI_FORMAT_R32_FLOAT` (the class target).
pub const CLASS_ORDINAL: u32 = R32F_ORDINAL;

/// The class value the HLSL writes for "no surface" (sky/cloud/not in the RT scene).
pub const CLASS_NONE: f32 = 0.0;
/// A real opaque surface.
pub const CLASS_OPAQUE: f32 = 1.0;
/// A water surface (the water TLAS has coverage in front of the depth sample).
pub const CLASS_WATER: f32 = 2.0;

/// The reversed-Z band that is ambiguous between sky/cloud and far terrain.
///
/// This is the shared [`SkyDepth::FAR_EPSILON`] value; here it only selects the texels that need
/// a primary ray. It is **not** the class rule any more.
pub const AMBIGUOUS_BAND: f32 = SkyDepth::FAR_EPSILON;

/// Blocks added to the traced ray's `TMax` to absorb depth-buffer quantisation.
pub const RAY_SLACK_BLOCKS: f32 = 0.05;

/// Floats in the classifier's constant block (`InvVP` 16, camera 4, size 4, params 4).
pub const CONSTANT_FLOATS: usize = 28;

/// The class values the G-buffer consumes, in the same order as the HLSL `#define`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceClass {
    /// Sky, cloud, or geometry the RT scene does not hold: no guide surface.
    None,
    /// A real opaque surface: the guide keeps its real linear depth.
    Opaque,
    /// A water surface: the guide keeps the real depth and the water material class.
    Water,
}

impl SurfaceClass {
    /// The value written to the R32F class target.
    #[must_use]
    pub const fn value(self) -> f32 {
        match self {
            Self::None => CLASS_NONE,
            Self::Opaque => CLASS_OPAQUE,
            Self::Water => CLASS_WATER,
        }
    }

    /// Decode a class target sample (`> 1.5` = water, `> 0.5` = opaque, else none).
    #[must_use]
    pub fn from_value(value: f32) -> Self {
        if value > (CLASS_OPAQUE + CLASS_WATER) * 0.5 {
            Self::Water
        } else if value > (CLASS_NONE + CLASS_OPAQUE) * 0.5 {
            Self::Opaque
        } else {
            Self::None
        }
    }

    /// Whether the class is a real surface for the guide.
    #[must_use]
    pub const fn is_surface(self) -> bool {
        !matches!(self, Self::None)
    }

    /// `true` when the class needs an opaque/wet primary ray instead of an early-out.
    ///
    /// This is the CPU mirror of the HLSL's `depth > Params.x` branch; the depth rule and the
    /// shader are pinned together by `the_ambiguous_band_is_the_shared_sky_depth_epsilon`.
    #[must_use]
    pub fn needs_primary_ray(reversed_z: f32) -> bool {
        (reversed_z > 0.0) && (reversed_z <= AMBIGUOUS_BAND)
    }
}

/// The classifier's constant block, in the shader's declaration order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceClassConstants {
    /// Floats in the documented order (`InvVP`, camera position, size, params).
    pub floats: [f32; CONSTANT_FLOATS],
}

impl SurfaceClassConstants {
    /// Build from the camera block. `water_bound` is `false` when the scene has no water TLAS;
    /// the shader then skips the water trace and the main TLAS is bound at `t2` as a placeholder.
    #[must_use]
    pub fn new(camera: &CameraBlock, width: u32, height: u32, water_bound: bool) -> Self {
        let mut floats = [0.0f32; CONSTANT_FLOATS];
        floats[0..16].copy_from_slice(&camera.inv_view_proj);
        floats[16..19].copy_from_slice(&camera.position);
        floats[19] = 1.0;
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        floats[20] = w;
        floats[21] = h;
        floats[22] = 1.0 / w;
        floats[23] = 1.0 / h;
        floats[24] = AMBIGUOUS_BAND;
        floats[25] = RAY_SLACK_BLOCKS;
        floats[26] = if water_bound { 1.0 } else { 0.0 };
        floats[27] = 0.0;
        Self { floats }
    }

    /// The block's bytes (little-endian f32 words).
    #[must_use]
    pub fn to_bytes(self) -> [u8; CONSTANT_FLOATS * 4] {
        let mut bytes = [0u8; CONSTANT_FLOATS * 4];
        for (index, value) in self.floats.iter().enumerate() {
            bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

impl Default for SurfaceClassConstants {
    fn default() -> Self {
        Self {
            floats: [0.0; CONSTANT_FLOATS],
        }
    }
}

static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_LOGGED: AtomicBool = AtomicBool::new(false);
static SKIP_COUNT: AtomicU64 = AtomicU64::new(0);

/// Log a skip with the oracle's `#1` then every-600 cadence.
pub fn log_skip(reason: &str) {
    let n = SKIP_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n % 600 == 0 {
        evidence(format!(
            "[rt-surface-class] dispatch skipped #{n}: {reason}"
        ));
    }
}

/// Ring slots: one class target and one constant buffer per in-flight frame.
pub const RING_SLOTS: u32 = crate::rtpso::HEAP_SETS;

/// The surface-class pass state: the RTPSO, its ring targets and constants.
#[derive(Debug, Default)]
pub struct SurfaceClassRuntime {
    pipeline: Option<SurfaceClassPipeline>,
    targets: Vec<Texture>,
    constants: Vec<Buffer>,
    width: u32,
    height: u32,
    frames: u64,
    failures: u64,
}

impl SurfaceClassRuntime {
    /// A runtime with no pipeline or targets yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Frames dispatched since creation.
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// Failed dispatches reported by [`Self::dispatch`].
    pub const fn failures(&self) -> u64 {
        self.failures
    }

    /// The pipeline once built (the probe asserts the artifact provenance).
    pub fn pipeline(&self) -> Option<&SurfaceClassPipeline> {
        self.pipeline.as_ref()
    }

    /// The ring targets, in creation order.
    pub fn targets(&self) -> &[Texture] {
        &self.targets
    }

    /// Record the classifier dispatch and return the class target for this ring slot.
    ///
    /// `Ok(None)` means the pass skipped for a documented reason (no TLAS, no pipeline, an empty
    /// size) and the G-buffer must use its depth fallback. `Err` is a real recording failure.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
        scene: &AccelScene,
        depth: &Texture,
        camera: &CameraBlock,
        width: u32,
        height: u32,
    ) -> Result<Option<&Texture>, DxrError> {
        if !context.is_open() {
            return Err(DxrError::MaskDispatch {
                reason: "no open command list".to_owned(),
            });
        }
        if width == 0 || height == 0 {
            log_skip("zero dispatch size");
            return Ok(None);
        }
        let Some(tlas) = scene.active_tlas() else {
            log_skip("no active TLAS (scene not built yet)");
            return Ok(None);
        };
        self.ensure(device, width, height)?;
        let pipeline = self.pipeline.as_ref().expect("ensured above");
        let water = scene.active_water_tlas();
        // Without a water TLAS the shader skips the water trace; bind the main TLAS at t2 so the
        // table is always a valid acceleration-structure descriptor.
        let water_address = water.as_ref().map_or_else(
            || tlas.gpu_virtual_address(),
            |water| water.gpu_virtual_address(),
        );
        let set = descriptor_set(context);
        {
            let writer = DescriptorWriter::new(device, pipeline.heap());
            let depth_view = SrvViewDescription::for_texture(depth.description(), 0, 1)?;
            writer.write_texture_srv(
                heap_slot(set, 0, SURFACE_CLASS_DESCRIPTORS),
                depth,
                &depth_view,
            )?;
            writer.write_acceleration_structure_srv(
                heap_slot(set, 1, SURFACE_CLASS_DESCRIPTORS),
                tlas.gpu_virtual_address(),
            )?;
            writer.write_acceleration_structure_srv(
                heap_slot(set, 2, SURFACE_CLASS_DESCRIPTORS),
                water_address,
            )?;
            let target = &self.targets[set as usize];
            let view = UavViewDescription::for_texture(target.description(), 0)?;
            writer.write_texture_uav(
                heap_slot(set, 3, SURFACE_CLASS_DESCRIPTORS),
                target,
                &view,
            )?;
        }
        // The classifier's own constants go through a per-ring UPLOAD buffer: the previous frames'
        // dispatches may still be in flight, and rewriting one buffer would race them.
        let constants = SurfaceClassConstants::new(camera, width, height, water.is_some());
        {
            let bytes = constants.to_bytes();
            let buffer = &mut self.constants[set as usize];
            let mut mapped = buffer.map(MapAccess::Write, 0, bytes.len() as u64)?;
            mapped.as_mut_slice().copy_from_slice(&bytes);
            buffer.unmap();
        }

        let target = &self.targets[set as usize];
        context.transition_texture(depth, ResourceUse::ShaderRead)?;
        context.transition_texture(target, ResourceUse::UnorderedAccess)?;
        {
            let guard = ForeignDispatch::begin(context);
            let Some(list) = guard.command_list() else {
                return Err(DxrError::MaskDispatch {
                    reason: "no open command list".to_owned(),
                });
            };
            let list4: ID3D12GraphicsCommandList4 = list
                .cast()
                .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;
            let heaps = [Some(pipeline.heap().raw().clone())];
            // SAFETY: the heap is shader-visible and live; the root signature, tables and state
            // object belong to `pipeline`; the CBV is this ring slot's UPLOAD buffer.
            unsafe {
                list.SetDescriptorHeaps(&heaps);
                list.SetComputeRootSignature(pipeline.root());
                list.SetComputeRootConstantBufferView(
                    SURFACE_CLASS_ROOT_UNIFORMS,
                    self.constants[set as usize].gpu_virtual_address(),
                );
                list.SetComputeRootDescriptorTable(
                    SURFACE_CLASS_ROOT_DEPTH,
                    pipeline
                        .heap()
                        .gpu_handle(heap_slot(set, 0, SURFACE_CLASS_DESCRIPTORS))?,
                );
                list.SetComputeRootDescriptorTable(
                    SURFACE_CLASS_ROOT_TLAS,
                    pipeline
                        .heap()
                        .gpu_handle(heap_slot(set, 1, SURFACE_CLASS_DESCRIPTORS))?,
                );
                list.SetComputeRootDescriptorTable(
                    SURFACE_CLASS_ROOT_WATER_TLAS,
                    pipeline
                        .heap()
                        .gpu_handle(heap_slot(set, 2, SURFACE_CLASS_DESCRIPTORS))?,
                );
                list.SetComputeRootDescriptorTable(
                    SURFACE_CLASS_ROOT_OUTPUT,
                    pipeline
                        .heap()
                        .gpu_handle(heap_slot(set, 3, SURFACE_CLASS_DESCRIPTORS))?,
                );
                list4.SetPipelineState1(pipeline.state());
            }
            let desc = dispatch_desc(pipeline, width, height);
            // SAFETY: the SBT table starts are 64-byte aligned (validated by `SbtPlan`), and the
            // state object plus the four tables are bound above.
            unsafe { list4.DispatchRays(&desc) };
        }
        let target = &self.targets[set as usize];
        context.transition_texture(target, ResourceUse::ShaderRead)?;

        self.frames += 1;
        counter!("rt.surface_class.dispatch").inc();
        let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        let stats = scene.stats();
        if !FIRST_LOGGED.swap(true, Ordering::Relaxed) {
            evidence(format!(
                "[rt-surface-class] first dispatch ok: {width}x{height} class=0/1/2 \
                 band={:.1e} slack={:.2} water={} tlasSlot={}",
                AMBIGUOUS_BAND,
                RAY_SLACK_BLOCKS,
                if water.is_some() { "TLAS" } else { "absent" },
                stats.tlas_slot
            ));
        } else if n % 600 == 0 {
            evidence(format!(
                "[rt-surface-class] ok #{n}: {width}x{height} tlasSlot={}",
                stats.tlas_slot
            ));
        }
        Ok(self.targets.get(set as usize))
    }

    fn ensure(&mut self, device: &Device, width: u32, height: u32) -> Result<(), DxrError> {
        if self.pipeline.is_none() {
            match SurfaceClassPipeline::create(device) {
                Ok(pipeline) => self.pipeline = Some(pipeline),
                Err(error) => {
                    self.failures += 1;
                    return Err(error);
                }
            }
        }
        if self.width == width && self.height == height && self.targets.len() == RING_SLOTS as usize
        {
            return Ok(());
        }
        // A resize reallocates the ring; the previous targets must not be bound while the new
        // ones are created (the same rule the G-buffer ring follows).
        if self.width != 0 {
            device.wait_idle(None)?;
        }
        self.targets.clear();
        self.constants.clear();
        for _ in 0..RING_SLOTS {
            let description =
                TextureDescription::texture_2d(GpuFormat::try_new(CLASS_ORDINAL)?, width, height)?
                    .with_usage(TextureUsage::from_raw(
                        TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
                    ))?;
            self.targets.push(Texture::create(device, &description)?);
            self.constants.push(Buffer::create(
                device,
                BufferUsage::UPLOAD,
                BufferDescription::for_buffer(4, (CONSTANT_FLOATS * 4) as u64)?,
            )?);
        }
        self.width = width;
        self.height = height;
        evidence(format!(
            "rt-surface-class: class ring allocated {width}x{height} slots={RING_SLOTS} R32F \
             constants={CONSTANT_FLOATS} floats"
        ));
        Ok(())
    }
}

fn dispatch_desc(
    pipeline: &SurfaceClassPipeline,
    width: u32,
    height: u32,
) -> D3D12_DISPATCH_RAYS_DESC {
    let sbt = pipeline.sbt_layout();
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit = sbt.layout.hit_group();
    D3D12_DISPATCH_RAYS_DESC {
        RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
            StartAddress: raygen.start().get(),
            SizeInBytes: raygen.size_in_bytes(),
        },
        MissShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: miss.start().get(),
            SizeInBytes: miss.size_in_bytes(),
            StrideInBytes: u64::from(miss.record_stride().get()),
        },
        HitGroupTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: hit.start().get(),
            SizeInBytes: hit.size_in_bytes(),
            StrideInBytes: u64::from(hit.record_stride().get()),
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: width,
        Height: height,
        Depth: 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera_with_view_proj(view_proj: [f32; 16]) -> CameraBlock {
        let mut inv = [0.0f32; 16];
        // Any finite inverse is accepted by the parser; the classifier test only pins the layout.
        inv[0] = 1.0;
        inv[5] = 1.0;
        inv[10] = 1.0;
        inv[15] = 1.0;
        CameraBlock {
            view_proj,
            inv_view_proj: inv,
            prev_view_proj: [0.0; 16],
            view: [0.0; 16],
            projection: [0.0; 16],
            position: [20.0, 70.0, -381.0],
            light_direction: [0.0, -1.0, 0.0],
        }
    }

    #[test]
    fn the_ambiguous_band_is_the_shared_sky_depth_epsilon() {
        assert_eq!(AMBIGUOUS_BAND, SkyDepth::FAR_EPSILON);
        // The audit's arithmetic: `near / z <= 3e-4` <=> `z >= 0.05 / 3e-4 = 166.7` blocks.
        let near = 0.05f32;
        assert!((near / AMBIGUOUS_BAND - 166.666_66).abs() < 1e-2);
        // The ambiguity band selects rays; it is not a class. 0 is sky; the far band needs a
        // ray; anything nearer is a surface without one.
        assert!(!SurfaceClass::needs_primary_ray(0.0));
        assert!(!SurfaceClass::needs_primary_ray(-1.0));
        assert!(SurfaceClass::needs_primary_ray(SkyDepth::MEASURED_FAR_SKY));
        assert!(SurfaceClass::needs_primary_ray(1.569e-4));
        assert!(SurfaceClass::needs_primary_ray(AMBIGUOUS_BAND));
        assert!(!SurfaceClass::needs_primary_ray(2.5e-4 + 1e-4));
        assert!(!SurfaceClass::needs_primary_ray(0.5));
        assert!(!SurfaceClass::needs_primary_ray(f32::NAN));
    }

    #[test]
    fn the_class_values_round_trip() {
        assert_eq!(SurfaceClass::None.value(), 0.0);
        assert_eq!(SurfaceClass::Opaque.value(), 1.0);
        assert_eq!(SurfaceClass::Water.value(), 2.0);
        for class in [
            SurfaceClass::None,
            SurfaceClass::Opaque,
            SurfaceClass::Water,
        ] {
            assert_eq!(SurfaceClass::from_value(class.value()), class);
        }
        assert_eq!(SurfaceClass::from_value(0.49), SurfaceClass::None);
        assert_eq!(SurfaceClass::from_value(0.51), SurfaceClass::Opaque);
        assert_eq!(SurfaceClass::from_value(1.9), SurfaceClass::Water);
        assert!(!SurfaceClass::None.is_surface());
        assert!(SurfaceClass::Opaque.is_surface());
        assert!(SurfaceClass::Water.is_surface());
    }

    #[test]
    fn the_constants_block_matches_the_shader_layout() {
        let view_proj = {
            let mut m = [0.0f32; 16];
            m[0] = 1.0;
            m[5] = 1.0;
            m[10] = 1.0;
            m[15] = 1.0;
            m
        };
        let mut camera = camera_with_view_proj(view_proj);
        camera.position = [1.5, 2.5, 3.5];
        let constants = SurfaceClassConstants::new(&camera, 1280, 720, true);
        assert_eq!(constants.floats.len(), CONSTANT_FLOATS);
        assert_eq!(&constants.floats[0..16], &camera.inv_view_proj);
        assert_eq!(&constants.floats[16..20], &[1.5, 2.5, 3.5, 1.0]);
        assert_eq!(
            &constants.floats[20..24],
            &[1280.0, 720.0, 1.0 / 1280.0, 1.0 / 720.0]
        );
        assert_eq!(constants.floats[24], AMBIGUOUS_BAND);
        assert_eq!(constants.floats[25], RAY_SLACK_BLOCKS);
        assert_eq!(constants.floats[26], 1.0);
        // The block is a multiple of 4 bytes per float and 112 bytes total: a CBV requires a
        // 256-byte-aligned *buffer*, which the UPLOAD ring provides.
        assert_eq!(constants.to_bytes().len(), 28 * 4);
    }

    #[test]
    fn the_water_bound_flag_is_zero_without_a_water_tlas() {
        let camera = camera_with_view_proj([0.0; 16]);
        assert_eq!(
            SurfaceClassConstants::new(&camera, 64, 64, false).floats[26],
            0.0
        );
        assert_eq!(
            SurfaceClassConstants::new(&camera, 64, 64, true).floats[26],
            1.0
        );
    }

    #[test]
    fn the_hlsl_declares_the_class_values_and_the_ray_contract() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtSurfaceClass);
        assert!(source.contains("#define SURFACE_CLASS_NONE 0.0"));
        assert!(source.contains("#define SURFACE_CLASS_OPAQUE 1.0"));
        assert!(source.contains("#define SURFACE_CLASS_WATER 2.0"));
        assert!(source.contains("Texture2D<float> DepthTex : register(t0);"));
        assert!(source.contains("RaytracingAccelerationStructure Scene : register(t1);"));
        assert!(source.contains("RaytracingAccelerationStructure WaterScene : register(t2);"));
        assert!(source.contains("RWTexture2D<float> ClassOut : register(u0);"));
        // The near band early-out is the only depth decision; everything else is a ray.
        assert!(source.contains("if (depth > Params.x)"));
        assert!(source.contains("ClassOut[pix] = SURFACE_CLASS_OPAQUE;"));
        // The ray ends at the depth sample, never beyond it.
        assert!(source.contains("ray.TMax = distance + max(Params.y, 0.0);"));
        // No depth-epsilon classification smuggled back in: the only depth decisions are the
        // clear-value guard and the near-band early-out, and the shader never writes the guide's
        // linear depth (it writes a class).
        assert!(!source.contains("GBUF_SKY_EPS"));
        assert!(!source.contains("LinearDepthOut"));
    }
}
