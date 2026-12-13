//! W4.5 water reflections: the authored `rt_reflections.hlsl` pass.
//!
//! The shader finds the water surface itself: one primary ray per pixel against the **water
//! TLAS**, then a reflection ray against the **main** TLAS (`rt_reflections.hlsl:1-16`). Its
//! bindings are `b0` uniforms, `t0` depth (declared, unused), `t1` main TLAS, `t2` `WaterScene`
//! (a TLAS, not the C++ comment's "water mask"), `t3` `SceneColor`, `u0` the output. The raygen
//! builds its primary direction from the camera basis in `Options[0..3]` (right/up/forward and the
//! half-FOV tangents) rather than inverting `InvViewProj`.
//!
//! Output: `rgb = reflected display colour`, `a = Fresnel weight` (0 = not water / no reflection).
//! The shader never writes `SKY` sentinels here; a non-water pixel is `(0,0,0,0)`.
//!
//! Preconditions are skip-logged, not fatal: no main TLAS, no water TLAS, or no reflection RTPSO
//! each return a typed error that the export turns into `false` + one `[rt-reflection] dispatch
//! skipped #N` line.

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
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
    REFLECTION_DESCRIPTORS, REFLECTION_ROOT_DEPTH, REFLECTION_ROOT_INPUTS, REFLECTION_ROOT_OUTPUT,
    REFLECTION_ROOT_TLAS, REFLECTION_ROOT_UNIFORMS, ReflectionPipeline, descriptor_set, heap_slot,
};
use crate::stats::RGBA16F_ORDINAL;

static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_LOGGED: AtomicBool = AtomicBool::new(false);
static SKIP_COUNT: AtomicU64 = AtomicU64::new(0);

/// Log a skip with the oracle's `#1` then every-600 cadence.
pub fn log_skip(reason: &str) {
    let n = SKIP_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n % 600 == 0 {
        evidence(format!("[rt-reflection] dispatch skipped #{n}: {reason}"));
    }
}

/// Record the reflection pass on the caller's open list.
///
/// `depth` is bound at `t0` (the HLSL declares it even though the raygen does not load it),
/// `scene_color` at `t3`, the water TLAS at `t2`, the main TLAS at `t1`, the output at `u0`.
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &ReflectionPipeline,
    scene: &AccelScene,
    depth: &Texture,
    output: &Texture,
    scene_color: &Texture,
    uniforms: &redstone_gpu::resource::Buffer,
    uniform_offset: u32,
    width: u32,
    height: u32,
) -> Result<(), DxrError> {
    if !context.is_open() {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    let Some(main_tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    let Some(water_tlas) = scene.active_water_tlas() else {
        return Err(DxrError::NoWaterTlas);
    };
    if width == 0 || height == 0 {
        return Err(DxrError::MaskDispatch {
            reason: format!("dispatch size {width}x{height} is empty"),
        });
    }
    if output.description().format().ordinal() != RGBA16F_ORDINAL {
        return Err(DxrError::MaskDispatch {
            reason: "reflection target is not RGBA16F".to_owned(),
        });
    }
    if scene_color.description().format().ordinal() != RGBA16F_ORDINAL {
        return Err(DxrError::MaskDispatch {
            reason: "scene colour input is not RGBA16F".to_owned(),
        });
    }

    let set = descriptor_set(context);
    {
        let writer = DescriptorWriter::new(device, pipeline.heap());
        let depth_view = SrvViewDescription::for_texture(depth.description(), 0, 1)?;
        writer.write_texture_srv(
            heap_slot(set, 0, REFLECTION_DESCRIPTORS),
            depth,
            &depth_view,
        )?;
        writer.write_acceleration_structure_srv(
            heap_slot(set, 1, REFLECTION_DESCRIPTORS),
            main_tlas.gpu_virtual_address(),
        )?;
        writer.write_acceleration_structure_srv(
            heap_slot(set, 2, REFLECTION_DESCRIPTORS),
            water_tlas.gpu_virtual_address(),
        )?;
        let colour_view = SrvViewDescription::for_texture(scene_color.description(), 0, 1)?;
        writer.write_texture_srv(
            heap_slot(set, 3, REFLECTION_DESCRIPTORS),
            scene_color,
            &colour_view,
        )?;
        let output_view = UavViewDescription::for_texture(output.description(), 0)?;
        writer.write_texture_uav(
            heap_slot(set, 4, REFLECTION_DESCRIPTORS),
            output,
            &output_view,
        )?;
    }

    context.transition_texture(depth, ResourceUse::ShaderRead)?;
    context.transition_texture(scene_color, ResourceUse::ShaderRead)?;
    context.transition_texture(output, ResourceUse::UnorderedAccess)?;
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
                REFLECTION_ROOT_UNIFORMS,
                uniforms.gpu_virtual_address() + u64::from(uniform_offset),
            );
            list.SetComputeRootDescriptorTable(
                REFLECTION_ROOT_DEPTH,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 0, REFLECTION_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                REFLECTION_ROOT_TLAS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 1, REFLECTION_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                REFLECTION_ROOT_INPUTS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 2, REFLECTION_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                REFLECTION_ROOT_OUTPUT,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 4, REFLECTION_DESCRIPTORS))?,
            );
            list4.SetPipelineState1(pipeline.state());
        }
        let desc = dispatch_desc(pipeline, width, height);
        // SAFETY: SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object and
        // the four tables are bound above.
        unsafe { list4.DispatchRays(&desc) };
    }
    context.transition_texture(output, ResourceUse::ShaderRead)?;

    let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let stats = scene.stats();
    if !FIRST_LOGGED.swap(true, Ordering::Relaxed) {
        evidence(format!(
            "[rt-reflection] first dispatch ok: {width}x{height} tlasSlot={} waterSlot={} \
             payload=8B (water TLAS primary ray + scene-colour probe)",
            stats.tlas_slot, stats.water_tlas_slot
        ));
    } else if n % 600 == 0 {
        evidence(format!(
            "[rt-reflection] ok #{n}: {width}x{height} tlasSlot={}",
            stats.tlas_slot
        ));
    }
    counter!("rt.reflection.dispatch").inc();
    Ok(())
}

fn dispatch_desc(
    pipeline: &ReflectionPipeline,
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
    #[test]
    fn the_reflection_contract_ports_the_hlsl_not_the_cpp_comment() {
        let source = redstone_shaders::source(redstone_shaders::ShaderId::RtReflections);
        // `t2` is a TLAS named WaterScene; the C++ comment calls it a "water mask".
        assert!(source.contains("RaytracingAccelerationStructure WaterScene : register(t2);"));
        assert!(source.contains("Texture2D<float4> SceneColor : register(t3);"));
        assert!(source.contains("Texture2D<float> DepthTex : register(t0);"));
        assert!(source.contains("RaytracingAccelerationStructure Scene : register(t1);"));
        assert!(source.contains("RWTexture2D<float4> OutReflection : register(u0);"));
        assert!(source.contains("float hit;"));
        assert!(source.contains("float t;"));
        // The camera basis comes from Options[0..3], not InvViewProj.
        assert!(source.contains("const float3 camRight = Options[0].xyz;"));
        assert!(source.contains("const float3 camUp = Options[1].xyz;"));
        assert!(source.contains("const float3 camForward = Options[2].xyz;"));
        assert!(source.contains("const float2 tanHalf = Options[3].xy;"));
        assert!(source.contains("waterRay.TMin = 0.05;"));
    }
}
