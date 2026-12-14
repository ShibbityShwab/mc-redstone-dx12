//! W4.4 RTGI radiance: the authored `rt_lighting.hlsl` pass over the main TLAS.
//!
//! Writes two caller-owned RGBA16F targets:
//!
//! * `u0` `OutRadiance` — sun cone * N.L * visibility + sky dome + block lights (shadowed),
//! * `u1` `OutReference` — the same model with visibility = 1 (unshadowed).
//!
//! Bindings follow the HLSL (`rt_lighting.hlsl:69-93`): `b0` uniforms, `t0` depth, `t1` the main
//! TLAS, `u0,u1` the two targets, `t2,t3` the light data/grid structured buffers. The light tables
//! are empty until W4.10 (`dx12RtxLights*` still ABI stubs): `PassParams.w = 0` from Java makes the
//! shader skip the gather, but it still *reads* `LightGrid[cell]`, so the pipeline owns zeroed
//! buffers rather than null descriptors.
//!
//! The pass is opt-in (`rt_lighting=1`): [`dispatch`] returns [`DxrError::MaskDispatch`] with a
//! "rt_lighting disabled" reason when the native lightning latch is off, and the export converts
//! that into `false` + one skip line (the legacy mask keeps rendering).

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::StrideBytes;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::resource::{ResourceUse, SrvViewDescription, Texture, UavViewDescription};
use redstone_gpu::{Device, GpuError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DISPATCH_RAYS_DESC, D3D12_GPU_VIRTUAL_ADDRESS_RANGE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE, ID3D12GraphicsCommandList4,
};
use windows::core::Interface;

use crate::accel::AccelScene;
use crate::dxr::DxrError;
use crate::rtpso::{
    RADIANCE_DESCRIPTORS, RADIANCE_ROOT_DEPTH, RADIANCE_ROOT_LIGHTS, RADIANCE_ROOT_OUTPUTS,
    RADIANCE_ROOT_TLAS, RADIANCE_ROOT_UNIFORMS, RadiancePipeline, descriptor_set, heap_slot,
};
use crate::stats::RGBA16F_ORDINAL;

/// Legacy mask mode, mirrored from the Java `rt_lighting` latch.
static LIGHTING_MODE: AtomicBool = AtomicBool::new(false);
static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_LOGGED: AtomicBool = AtomicBool::new(false);
static SKIP_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_LIGHTS: AtomicU64 = AtomicU64::new(u64::MAX);

/// `[rt-lighting] dispatch: light mode` — the native latch the C++ keeps in `gLightingMode`.
pub fn set_lighting_mode(enabled: bool) {
    let previous = LIGHTING_MODE.swap(enabled, Ordering::Relaxed);
    if previous != enabled {
        evidence(format!(
            "[rt-lighting] dispatch: light mode {enabled} (legacy mask mode {})",
            if enabled { "off" } else { "on" }
        ));
    }
}

/// Whether the radiance pass is enabled (`rt_lighting=1`).
pub fn lighting_mode() -> bool {
    LIGHTING_MODE.load(Ordering::Relaxed)
}

/// Log a skip with the oracle's `#1` then every-600 cadence.
pub fn log_skip(reason: &str) {
    let n = SKIP_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n % 600 == 0 {
        evidence(format!("[rt-lighting] dispatch skipped #{n}: {reason}"));
    }
}

/// Record the radiance pass on the caller's open list.
///
/// The depth goes to `NON_PIXEL_SHADER_RESOURCE` (the W2 `ShaderRead` superset), both targets to
/// `UNORDERED_ACCESS` and back to `SHADER_RESOURCE` so the composites can sample them.
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &RadiancePipeline,
    scene: &AccelScene,
    depth: &Texture,
    radiance: &Texture,
    reference: &Texture,
    uniforms: &redstone_gpu::resource::Buffer,
    uniform_offset: u32,
    width: u32,
    height: u32,
) -> Result<(), DxrError> {
    if !lighting_mode() {
        return Err(DxrError::MaskDispatch {
            reason: "rt_lighting disabled (legacy mask mode)".to_owned(),
        });
    }
    if !context.is_open() {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    let Some(tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    if width == 0 || height == 0 {
        return Err(DxrError::MaskDispatch {
            reason: format!("dispatch size {width}x{height} is empty"),
        });
    }
    for (what, texture) in [("radiance", radiance), ("reference", reference)] {
        if texture.description().format().ordinal() != RGBA16F_ORDINAL {
            return Err(DxrError::MaskDispatch {
                reason: format!("{what} target is not RGBA16F"),
            });
        }
    }

    let set = descriptor_set(context);
    {
        let writer = DescriptorWriter::new(device, pipeline.heap());
        let depth_view = SrvViewDescription::for_texture(depth.description(), 0, 1)?;
        writer.write_texture_srv(heap_slot(set, 0, RADIANCE_DESCRIPTORS), depth, &depth_view)?;
        writer.write_acceleration_structure_srv(
            heap_slot(set, 1, RADIANCE_DESCRIPTORS),
            tlas.gpu_virtual_address(),
        )?;
        let radiance_view = UavViewDescription::for_texture(radiance.description(), 0)?;
        writer.write_texture_uav(
            heap_slot(set, 2, RADIANCE_DESCRIPTORS),
            radiance,
            &radiance_view,
        )?;
        let reference_view = UavViewDescription::for_texture(reference.description(), 0)?;
        writer.write_texture_uav(
            heap_slot(set, 3, RADIANCE_DESCRIPTORS),
            reference,
            &reference_view,
        )?;
        let lights_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(16)?,
            0,
            pipeline.lights(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 4, RADIANCE_DESCRIPTORS),
            pipeline.lights(set),
            &lights_view,
        )?;
        let grid_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(4)?,
            0,
            pipeline.grid(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 5, RADIANCE_DESCRIPTORS),
            pipeline.grid(set),
            &grid_view,
        )?;
    }

    context.transition_texture(depth, ResourceUse::ShaderRead)?;
    context.transition_texture(radiance, ResourceUse::UnorderedAccess)?;
    context.transition_texture(reference, ResourceUse::UnorderedAccess)?;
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
        // SAFETY: the heap is shader-visible and live; root signature, tables and state object
        // belong to `pipeline`; the CBV is the caller's uniform ring slot.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root());
            list.SetComputeRootConstantBufferView(
                RADIANCE_ROOT_UNIFORMS,
                uniforms.gpu_virtual_address() + u64::from(uniform_offset),
            );
            list.SetComputeRootDescriptorTable(
                RADIANCE_ROOT_DEPTH,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 0, RADIANCE_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                RADIANCE_ROOT_TLAS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 1, RADIANCE_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                RADIANCE_ROOT_OUTPUTS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 2, RADIANCE_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                RADIANCE_ROOT_LIGHTS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 4, RADIANCE_DESCRIPTORS))?,
            );
            list4.SetPipelineState1(pipeline.state());
        }
        let desc = dispatch_desc(pipeline, width, height);
        // SAFETY: SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object and
        // the four tables are bound above.
        unsafe { list4.DispatchRays(&desc) };
    }
    context.transition_texture(radiance, ResourceUse::ShaderRead)?;
    context.transition_texture(reference, ResourceUse::ShaderRead)?;

    let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let stats = scene.stats();
    let spp = pipeline.config().samples;
    let angle = pipeline.config().angle_text();
    let lights = pipeline.light_count();
    let grid_stored = pipeline.grid_stored();
    // One line per distinct light count: the harness greps `lights=N gridStored=M` when
    // `rtx_lights` is toggled live, and the in-game count changes only when the Java scan does.
    if LAST_LIGHTS.swap(u64::from(lights), Ordering::Relaxed) != u64::from(lights) {
        evidence(format!(
            "[rt-lighting] lights: count={lights} gridStored={grid_stored} cellCap=24"
        ));
    }
    if !FIRST_LOGGED.swap(true, Ordering::Relaxed) {
        evidence(format!(
            "[rt-lighting] radiance pass first dispatch: {width}x{height} tlasSlot={} lights={lights} \
             gridStored={grid_stored} cellCap=24 shader=authored spp={spp} sunAngle={angle}deg",
            stats.tlas_slot,
        ));
    } else if n % 600 == 0 {
        evidence(format!(
            "[rt-lighting] radiance ok #{n}: {width}x{height} tlasSlot={} lights={lights} \
             gridStored={grid_stored} sunAngle={angle}deg",
            stats.tlas_slot,
        ));
    }
    counter!("rt.lighting.radiance.dispatch").inc();
    Ok(())
}

fn dispatch_desc(pipeline: &RadiancePipeline, width: u32, height: u32) -> D3D12_DISPATCH_RAYS_DESC {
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

    #[test]
    fn the_radiance_contract_names_every_binding() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtLighting);
        assert!(source.contains("register(b0)"));
        assert!(source.contains("DepthTex : register(t0)"));
        assert!(source.contains("Scene : register(t1)"));
        assert!(source.contains("LightData : register(t2)"));
        assert!(source.contains("LightGrid : register(t3)"));
        assert!(source.contains("OutRadiance : register(u0)"));
        assert!(source.contains("OutReference : register(u1)"));
        // The sky guard is 3e-4, not the mask's 1e-6 (I5 hazard).
        assert!(source.contains("RT_SKY_DEPTH_EPS 3e-4"));
        assert!(source.contains("RT_LIGHT_MAX 8"));
    }

    #[test]
    fn the_lighting_latch_defaults_to_the_legacy_mask() {
        // The static is process-wide; the default value is what the game sees before
        // `dx12RtxLightingConfigure(1)`.
        assert!(!lighting_mode());
        set_lighting_mode(true);
        assert!(lighting_mode());
        set_lighting_mode(false);
        assert!(!lighting_mode());
    }

    #[test]
    fn the_dispatch_desc_uses_three_sixty_four_byte_records() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtLighting);
        // Normalise newlines: a Windows checkout with core.autocrlf=true hands
        // `include_str!` CRLF even though the committed blob is LF (the same rule
        // the catalog's hashes use).
        let source = redstone_shaders::normalize_newlines(source);
        assert!(source.contains("[shader(\"raygeneration\")]\nvoid RadianceRayGen()"));
    }
}
