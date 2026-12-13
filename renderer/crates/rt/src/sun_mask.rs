//! W4.1 sun-visibility mask: dispatch a screen grid of sun rays over the built TLAS and read the
//! result back.
//!
//! The authored mask (`rt_sun_cone_shadow.hlsl`: depth unprojection, the 336-byte
//! `ShaderPackUniforms` prefix, `RT_SUN_CONE_SAMPLES`/`RT_SUN_ANGLE_DEG` defines, RGBA16F
//! `.r` visibility + `.g` miss probe + `.b` N·L) is **W4.3** and needs the `redstone-shaders`
//! define-set plumbing (`PORTING-MANIFEST-rt.md` §6). What this module proves now is the dispatch
//! mechanics against the real scene:
//!
//! ```text
//! DXC (lib_6_3) -> RTPSO (RayGen/ClosestHit/Miss + HitGroup) -> 64-byte SBT
//!   -> DispatchRays over the W4.1 TLAS -> copy_texture_to_buffer -> map -> classify
//! ```
//!
//! The probe kernel is deliberately synthetic and self-describing:
//!
//! * receivers sit on a world-space grid `(u*scale, origin_y, v*scale)`,
//! * every receiver casts one ray toward a fixed sun direction,
//! * `ClosestHit` writes 0 (shadowed), `Miss` writes 1 (lit) into an `R32_FLOAT` UAV.
//!
//! The probe's CPU model in [`expected_probe`] mirrors the shader exactly, so the readback is
//! checked against an analytic expectation (a vertical wall at `x = scale/2` shadows exactly half
//! the grid) instead of "some pixels were non-zero".

#![allow(unsafe_code)] // DXR COM calls; every `unsafe` block carries a SAFETY note.

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::cmd::{CommandContext, CommandSync, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::pipeline::{ComputeRootPlan, RootSignature};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, Texture, TextureDescription, TextureUsage,
    UavViewDescription,
};
use redstone_gpu::{Device, GpuError, GpuFormat};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DXIL_LIBRARY_DESC, D3D12_EXPORT_DESC, D3D12_EXPORT_FLAGS, D3D12_GLOBAL_ROOT_SIGNATURE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE, D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE,
    D3D12_HIT_GROUP_DESC, D3D12_HIT_GROUP_TYPE_TRIANGLES, D3D12_RAYTRACING_PIPELINE_CONFIG,
    D3D12_RAYTRACING_SHADER_CONFIG, D3D12_STATE_OBJECT_DESC,
    D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE, D3D12_STATE_SUBOBJECT, D3D12_STATE_SUBOBJECT_TYPE,
    D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE,
    D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG,
    D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG,
    D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION,
    D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION, ID3D12Device5, ID3D12GraphicsCommandList4,
    ID3D12RootSignature, ID3D12StateObject, ID3D12StateObjectProperties,
};
use windows::core::{Interface, PCWSTR};

use crate::accel::AccelScene;
use crate::dxr::rtpso::{self, SbtPlan};
use crate::dxr::{DxcRuntime, DxrError, TARGET_PROFILE};

/// `GpuFormat` ordinal of `DXGI_FORMAT_R32_FLOAT` in the oracle's ordinal table.
pub const R32_FLOAT_ORDINAL: u32 = 44;

/// Payload bytes of the probe kernel (`{ uint shadowed; }`).
pub const PAYLOAD_BYTES: u32 = 4;

/// Attribute bytes (`BuiltInTriangleIntersectionAttributes`).
pub const ATTRIBUTE_BYTES: u32 = 8;

/// The define-set/HLSL source of the synthetic kernel (authored HLSL is W4.3).
const KERNEL_SOURCE: &str = include_str!("sun_mask.hlsl");

/// Descriptor-heap slots: 0 = TLAS SRV, 1 = output UAV.
const HEAP_SLOT_TLAS: u32 = 0;
const HEAP_SLOT_OUTPUT: u32 = 1;
const HEAP_SLOTS: u32 = 2;

/// Root parameter indices from `ComputeRootPlan::new(1, 1, 8)`.
const ROOT_CONSTANTS: u32 = 0;
const DESCRIPTOR_TABLE: u32 = 1;

/// The probe's receiver grid is dispatched at this default resolution (the real mask is 64×64 too
/// in the smoke, 857×482 in game).
pub const DEFAULT_GRID: u32 = 64;

/// One probe dispatch's readback.
#[derive(Debug, Clone)]
pub struct MaskProbeReport {
    /// Dispatch width/height.
    pub grid: u32,
    /// Pixels with visibility 1.0.
    pub lit_pixels: u32,
    /// Pixels with visibility 0.0.
    pub shadowed_pixels: u32,
    /// Pixels with an unexpected value (NaN, or neither 0 nor 1).
    pub unexpected_pixels: u32,
    /// Mean visibility over the grid.
    pub mean_visibility: f32,
    /// Queue-fence value the dispatch waited on.
    pub fence_value: u64,
}

impl MaskProbeReport {
    /// The one-line evidence string (`rt-shadow mask probe: …`).
    pub fn line(&self) -> String {
        format!(
            "rt-shadow mask probe: grid={}x{} lit={} shadowed={} unexpected={} mean={:.4} fence={}",
            self.grid,
            self.grid,
            self.lit_pixels,
            self.shadowed_pixels,
            self.unexpected_pixels,
            self.mean_visibility,
            self.fence_value
        )
    }

    /// Whether the readback equals the analytic model.
    pub fn matches_expected(&self) -> bool {
        let expected = expected_probe(self.grid);
        self.lit_pixels == expected.lit
            && self.shadowed_pixels == expected.shadowed
            && self.unexpected_pixels == 0
    }
}

/// The analytic probe model: a fixed sun direction and a receiver grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeModel {
    /// World-space sun direction (normalized).
    pub sun: [f32; 3],
    /// Receiver-plane height.
    pub origin_y: f32,
    /// Receiver grid extent in world units.
    pub scale: f32,
    /// `RayDesc::TMax`.
    pub t_max: f32,
    /// Expected lit pixels.
    pub lit: u32,
    /// Expected shadowed pixels.
    pub shadowed: u32,
}

/// The probe scene's analytic model.
///
/// The W4.1 scene probe builds one wall quad in the plane `x = scale/2`, spanning `y ∈ [0, 4]` and
/// `z ∈ [0, scale]`. Receivers sit at `y = 0.5` on `[0, scale]²`, and the sun points along `+x`, so
/// every receiver with `x < scale/2` is shadowed and every receiver with `x > scale/2` is lit. No
/// pixel centre lands exactly on the wall (`x = (i + 0.5) / N * scale` for a 64-wide grid), so the
/// expected counts are exact.
pub fn probe_model(grid: u32, scale: f32) -> ProbeModel {
    let mut lit = 0;
    let mut shadowed = 0;
    for y in 0..grid {
        for x in 0..grid {
            let wx = (x as f32 + 0.5) / grid as f32 * scale;
            let wz = (y as f32 + 0.5) / grid as f32 * scale;
            // The ray travels +x from (wx, 0.5, wz): it hits the wall iff wx < scale/2 and the
            // wall covers y=0.5 and z=wz.
            let hits = wx < scale * 0.5 && wz >= 0.0 && wz <= scale;
            if hits {
                shadowed += 1;
            } else {
                lit += 1;
            }
        }
    }
    ProbeModel {
        sun: [1.0, 0.0, 0.0],
        origin_y: 0.5,
        scale,
        t_max: 100.0,
        lit,
        shadowed,
    }
}

/// Shorthand for [`probe_model`] with the probe's default scale (16 world units = one section).
pub fn expected_probe(grid: u32) -> ProbeModel {
    probe_model(grid, 16.0)
}

/// Create the mask RTPSO once per call (the shipped path will cache it).
struct MaskPipeline {
    root: RootSignature,
    state: ID3D12StateObject,
    identifiers: [[u8; rtpso::IDENTIFIER_BYTES]; 3],
}

impl MaskPipeline {
    fn create(device: &Device, device5: &ID3D12Device5) -> Result<Self, DxrError> {
        let dxc = DxcRuntime::discover()?;
        let library = dxc.compile(KERNEL_SOURCE, TARGET_PROFILE)?;
        evidence(format!(
            "[rt-shadow] mask shader: dxc={} path=\"{}\" target={} hlsl={}B dxil={}B payload={}B",
            dxc.version_text(),
            dxc.location().display(),
            TARGET_PROFILE,
            KERNEL_SOURCE.len(),
            library.dxil.len(),
            PAYLOAD_BYTES
        ));
        let plan = ComputeRootPlan::new(1, 1, 8)?;
        let root = RootSignature::create_compute(device, plan)?;
        let state = create_mask_state_object(device5, &library.dxil, root.raw())?;
        let properties: ID3D12StateObjectProperties = state
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12StateObjectProperties", &error))?;
        let identifiers = [
            shader_identifier(&properties, rtpso::RAYGEN)?,
            shader_identifier(&properties, rtpso::MISS)?,
            shader_identifier(&properties, rtpso::HIT_GROUP)?,
        ];
        Ok(Self {
            root,
            state,
            identifiers,
        })
    }
}

/// Validate the probe grid.
///
/// The compact readback below reads `grid * grid` contiguous floats, which is only the
/// `copy_texture_to_buffer` layout when an R32_FLOAT row is 256-byte aligned (a grid multiple of
/// 64). The shipped mask path is W4.3 and will use the real five-band readback plan.
fn probe_grid(grid: u32) -> Result<u32, DxrError> {
    let grid = grid.max(1);
    if grid % 64 != 0 {
        return Err(DxrError::MaskGrid {
            grid,
            row_bytes: grid * 4,
        });
    }
    Ok(grid)
}

/// Dispatch the synthetic sun-mask kernel over `scene`'s active TLAS and read the grid back.
///
/// Creates its own command context, output texture, SBT and readback buffer, submits once and
/// waits the queue fence (an offscreen probe, like the DXR smoke). The scene must already have a
/// built TLAS (`scene.build(...)` + a submit/wait), otherwise [`DxrError::NoActiveTlas`].
pub fn probe(device: &Device, scene: &AccelScene, grid: u32) -> Result<MaskProbeReport, DxrError> {
    let grid = probe_grid(grid)?;
    let device5 = device.device5().ok_or(DxrError::Unavailable {
        tier: device.caps().raytracing_tier,
        device5: device.caps().device5,
    })?;
    let Some(tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    let model = probe_model(grid, 16.0);

    let output = Texture::create(
        device,
        &TextureDescription::texture_2d(GpuFormat::try_new(R32_FLOAT_ORDINAL)?, grid, grid)?
            .with_usage(TextureUsage::from_raw(TextureUsage::UAV))?,
    )?;
    let output_bytes = u64::from(grid) * u64::from(grid) * 4;
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(4, output_bytes)?,
    )?;
    let pipeline = MaskPipeline::create(device, device5)?;
    let mut sbt = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, rtpso::SBT_BYTES)?,
    )?;
    let sbt_plan = SbtPlan::build(sbt.gpu_virtual_address(), pipeline.identifiers)?;
    {
        let mut mapped = sbt.map(MapAccess::Write, 0, rtpso::SBT_BYTES)?;
        mapped.as_mut_slice().copy_from_slice(&sbt_plan.image);
    }
    sbt.unmap();

    let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, HEAP_SLOTS, true)?;
    {
        let writer = DescriptorWriter::new(device, &heap);
        writer.write_acceleration_structure_srv(
            HeapSlot::new(HEAP_SLOT_TLAS),
            tlas.gpu_virtual_address(),
        )?;
        let view = UavViewDescription::for_texture(output.description(), 0)?;
        writer.write_texture_uav(HeapSlot::new(HEAP_SLOT_OUTPUT), &output, &view)?;
    }

    let mut context = CommandContext::new(device, CommandSync::new())?;
    let recorded = record_and_wait(
        device,
        &mut context,
        &heap,
        &pipeline,
        &sbt_plan,
        &output,
        &mut readback,
        &model,
        grid,
    );
    if let Err(error) = context.destroy(device) {
        if recorded.is_ok() {
            return Err(error.into());
        }
        diag!(
            Level::Warn,
            "[rt-shadow] mask probe context teardown after failure: {error}"
        );
    }
    let fence_value = recorded?;
    let report = classify_readback(grid, &read_grid(&mut readback, grid)?, fence_value);
    evidence(report.line());
    counter!("rt.shadow.mask.probe").inc();
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn record_and_wait(
    device: &Device,
    context: &mut CommandContext,
    heap: &DescriptorHeap,
    pipeline: &MaskPipeline,
    sbt: &SbtPlan,
    output: &Texture,
    readback: &mut Buffer,
    model: &ProbeModel,
    grid: u32,
) -> Result<u64, DxrError> {
    context.begin(device)?;
    context.transition_texture(output, ResourceUse::UnorderedAccess)?;
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(DxrError::Command(
                redstone_gpu::cmd::CommandError::NoOpenList {
                    op: "sun mask probe",
                },
            ));
        };
        let list4: ID3D12GraphicsCommandList4 = list
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;
        let mut constants = [0u32; 8];
        for (index, value) in model.sun.iter().enumerate() {
            constants[index] = value.to_bits();
        }
        constants[4] = model.origin_y.to_bits();
        constants[5] = model.scale.to_bits();
        constants[6] = model.t_max.to_bits();
        let heaps = [Some(heap.raw().clone())];
        // SAFETY: the heap is shader-visible and live; the root signature, descriptor table,
        // constants, state object and SBT all belong to live objects.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root.raw());
            list.SetComputeRoot32BitConstants(
                ROOT_CONSTANTS,
                constants.len() as u32,
                constants.as_ptr().cast(),
                0,
            );
            list.SetComputeRootDescriptorTable(
                DESCRIPTOR_TABLE,
                heap.gpu_handle(HeapSlot::new(HEAP_SLOT_TLAS))?,
            );
            list4.SetPipelineState1(&pipeline.state);
        }
        let dispatch = dispatch_desc(sbt, grid);
        // SAFETY: the SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object is
        // bound, and the descriptor table holds t0=TLAS / u0=output.
        unsafe { list4.DispatchRays(&dispatch) };
    }
    context.copy_texture_to_buffer(output, 0, 0, 0, 0, grid, grid, readback, 0)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    Ok(ticket.value())
}

/// Read the R32_FLOAT grid (row pitch is 256 B for a 64-wide R32F texture).
fn read_grid(readback: &mut Buffer, grid: u32) -> Result<Vec<f32>, DxrError> {
    let bytes = u64::from(grid) * u64::from(grid) * 4;
    let mapped = readback.map(MapAccess::Read, 0, bytes)?;
    let data = mapped.as_slice();
    if data.len() < bytes as usize {
        return Err(DxrError::ShortReadback {
            bytes: data.len(),
            expected: bytes as usize,
        });
    }
    Ok(data
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

/// Classify the read grid into lit/shadowed/unexpected counts and a mean visibility.
fn classify_readback(grid: u32, values: &[f32], fence_value: u64) -> MaskProbeReport {
    let mut lit = 0;
    let mut shadowed = 0;
    let mut unexpected = 0;
    let mut sum = 0.0f64;
    for value in values {
        if !value.is_finite() {
            unexpected += 1;
            continue;
        }
        sum += f64::from(*value);
        if (*value - 1.0).abs() <= 0.001 {
            lit += 1;
        } else if value.abs() <= 0.001 {
            shadowed += 1;
        } else {
            unexpected += 1;
        }
    }
    let mean = if values.is_empty() {
        0.0
    } else {
        (sum / values.len() as f64) as f32
    };
    MaskProbeReport {
        grid,
        lit_pixels: lit,
        shadowed_pixels: shadowed,
        unexpected_pixels: unexpected,
        mean_visibility: mean,
        fence_value,
    }
}

/// The `D3D12_DISPATCH_RAYS_DESC` for the probe's three one-record tables.
fn dispatch_desc(
    sbt: &SbtPlan,
    grid: u32,
) -> windows::Win32::Graphics::Direct3D12::D3D12_DISPATCH_RAYS_DESC {
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit = sbt.layout.hit_group();
    windows::Win32::Graphics::Direct3D12::D3D12_DISPATCH_RAYS_DESC {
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
        Width: grid,
        Height: grid,
        Depth: 1,
    }
}

/// The mask RTPSO: same six subobjects as the DXR smoke, payload/attribute 4/8.
fn create_mask_state_object(
    device5: &ID3D12Device5,
    dxil: &[u8],
    root: &ID3D12RootSignature,
) -> Result<ID3D12StateObject, DxrError> {
    let export_names: Vec<Vec<u16>> = rtpso::EXPORTS.iter().map(|name| wide(name)).collect();
    let associated_names: Vec<Vec<u16>> = rtpso::ASSOCIATED_EXPORTS
        .iter()
        .map(|name| wide(name))
        .collect();
    let hit_group_name = wide(rtpso::HIT_GROUP);
    let closest_hit_name = wide(rtpso::CLOSEST_HIT);
    let exports: Vec<D3D12_EXPORT_DESC> = export_names
        .iter()
        .map(|name| D3D12_EXPORT_DESC {
            Name: PCWSTR(name.as_ptr()),
            ExportToRename: PCWSTR(std::ptr::null()),
            Flags: D3D12_EXPORT_FLAGS(0),
        })
        .collect();
    let association_exports: Vec<PCWSTR> = associated_names
        .iter()
        .map(|name| PCWSTR(name.as_ptr()))
        .collect();
    let library = D3D12_DXIL_LIBRARY_DESC {
        DXILLibrary: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        NumExports: exports.len() as u32,
        pExports: exports.as_ptr(),
    };
    let hit_group = D3D12_HIT_GROUP_DESC {
        HitGroupExport: PCWSTR(hit_group_name.as_ptr()),
        Type: D3D12_HIT_GROUP_TYPE_TRIANGLES,
        AnyHitShaderImport: PCWSTR(std::ptr::null()),
        ClosestHitShaderImport: PCWSTR(closest_hit_name.as_ptr()),
        IntersectionShaderImport: PCWSTR(std::ptr::null()),
    };
    let shader_config = D3D12_RAYTRACING_SHADER_CONFIG {
        MaxPayloadSizeInBytes: PAYLOAD_BYTES,
        MaxAttributeSizeInBytes: ATTRIBUTE_BYTES,
    };
    let pipeline_config = D3D12_RAYTRACING_PIPELINE_CONFIG {
        MaxTraceRecursionDepth: 1,
    };
    let global_root = D3D12_GLOBAL_ROOT_SIGNATURE {
        pGlobalRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
    };
    let mut association = D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION {
        pSubobjectToAssociate: std::ptr::null(),
        NumExports: association_exports.len() as u32,
        pExports: association_exports.as_ptr(),
    };
    let mut subobjects = [D3D12_STATE_SUBOBJECT::default(); 6];
    subobjects[0] = subobject(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &library);
    subobjects[1] = subobject(D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, &hit_group);
    subobjects[2] = subobject(
        D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG,
        &shader_config,
    );
    subobjects[3] = subobject(
        D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG,
        &pipeline_config,
    );
    subobjects[4] = subobject(
        D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE,
        &global_root,
    );
    association.pSubobjectToAssociate = std::ptr::addr_of!(subobjects[2]);
    subobjects[5] = subobject(
        D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION,
        &association,
    );
    let desc = D3D12_STATE_OBJECT_DESC {
        Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE,
        NumSubobjects: subobjects.len() as u32,
        pSubobjects: subobjects.as_ptr(),
    };
    // SAFETY: every pointer in `desc` refers to a live local that outlives the call; the DXIL
    // bytes are alive and the device is the DXR-capable `ID3D12Device5`.
    unsafe { device5.CreateStateObject::<ID3D12StateObject>(&desc) }.map_err(|error| {
        DxrError::StateObject {
            hr: error.code().0 as u32,
            detail: String::new(),
        }
    })
}

/// One `D3D12_STATE_SUBOBJECT` pointing at `desc`.
fn subobject<T>(kind: D3D12_STATE_SUBOBJECT_TYPE, desc: &T) -> D3D12_STATE_SUBOBJECT {
    D3D12_STATE_SUBOBJECT {
        Type: kind,
        pDesc: (desc as *const T).cast::<std::ffi::c_void>(),
    }
}

/// Copy one export's 32-byte shader identifier.
fn shader_identifier(
    properties: &ID3D12StateObjectProperties,
    export: &'static str,
) -> Result<[u8; rtpso::IDENTIFIER_BYTES], DxrError> {
    let name = wide(export);
    // SAFETY: the state object is live and `name` is NUL-terminated UTF-16 for the call.
    let pointer = unsafe { properties.GetShaderIdentifier(PCWSTR(name.as_ptr())) };
    if pointer.is_null() {
        return Err(DxrError::MissingShaderIdentifier { export });
    }
    let mut identifier = [0u8; rtpso::IDENTIFIER_BYTES];
    // SAFETY: `GetShaderIdentifier` returns 32 bytes valid for the state object's lifetime.
    unsafe {
        std::ptr::copy_nonoverlapping(
            pointer.cast::<u8>(),
            identifier.as_mut_ptr(),
            rtpso::IDENTIFIER_BYTES,
        )
    };
    Ok(identifier)
}

/// A NUL-terminated UTF-16 string.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_analytic_model_splits_the_grid_at_the_wall() {
        let model = expected_probe(DEFAULT_GRID);
        assert_eq!(model.lit + model.shadowed, DEFAULT_GRID * DEFAULT_GRID);
        assert_eq!(
            model.shadowed, 2048,
            "x < scale/2 is exactly half the columns"
        );
        assert_eq!(model.lit, 2048);
        assert_eq!(model.sun, [1.0, 0.0, 0.0]);
        assert_eq!(model.scale, 16.0);
    }

    #[test]
    fn the_expected_split_scales_with_grid_size() {
        for grid in [1u32, 2, 3, 8, 64] {
            let model = expected_probe(grid);
            assert_eq!(model.lit + model.shadowed, grid * grid);
        }
    }

    #[test]
    fn the_probe_grid_must_keep_a_256_byte_r32_row() {
        assert_eq!(probe_grid(64).expect("64 is supported"), 64);
        assert_eq!(probe_grid(128).expect("128 is supported"), 128);
        assert!(matches!(
            probe_grid(0),
            Err(DxrError::MaskGrid {
                grid: 1,
                row_bytes: 4
            })
        ));
        assert!(matches!(
            probe_grid(32),
            Err(DxrError::MaskGrid {
                grid: 32,
                row_bytes: 128
            })
        ));
    }

    #[test]
    fn classification_counts_lit_shadowed_and_rejects_garbage() {
        let grid = 2;
        let values = [1.0f32, 0.0, 1.0, f32::NAN];
        let report = classify_readback(grid, &values, 7);
        assert_eq!(report.lit_pixels, 2);
        assert_eq!(report.shadowed_pixels, 1);
        assert_eq!(report.unexpected_pixels, 1);
        assert_eq!(report.fence_value, 7);
        assert!((report.mean_visibility - 0.5).abs() < 1e-6);
        assert!(report.line().contains("grid=2x2"));
        assert!(!report.matches_expected(), "NaN must never pass");
    }

    #[test]
    fn a_perfect_readback_matches_the_analytic_model() {
        let grid = 64;
        let model = expected_probe(grid);
        let mut values = Vec::with_capacity((grid * grid) as usize);
        for y in 0..grid {
            for x in 0..grid {
                let wx = (x as f32 + 0.5) / grid as f32 * model.scale;
                let wz = (y as f32 + 0.5) / grid as f32 * model.scale;
                values.push(if wx < model.scale * 0.5 && wz <= model.scale {
                    0.0
                } else {
                    1.0
                });
            }
        }
        let report = classify_readback(grid, &values, 1);
        assert_eq!(report.lit_pixels, model.lit);
        assert_eq!(report.shadowed_pixels, model.shadowed);
        assert!(report.matches_expected(), "{}", report.line());
        assert!((report.mean_visibility - 0.5).abs() < 1e-6);
    }

    #[test]
    fn the_kernel_source_declares_the_root_signature_contract() {
        // The CPU-side root plan is b0 constants + one merged table (t0 SRV, u0 UAV); the HLSL
        // must declare exactly those registers.
        assert!(KERNEL_SOURCE.contains("register(b0)"));
        assert!(KERNEL_SOURCE.contains("register(t0)"));
        assert!(KERNEL_SOURCE.contains("register(u0)"));
        assert!(KERNEL_SOURCE.contains("[shader(\"raygeneration\")]"));
        assert!(KERNEL_SOURCE.contains("[shader(\"closesthit\")]"));
        assert!(KERNEL_SOURCE.contains("[shader(\"miss\")]"));
        assert!(KERNEL_SOURCE.contains("void RayGen("));
        assert!(KERNEL_SOURCE.contains("void ClosestHit("));
        assert!(KERNEL_SOURCE.contains("void Miss("));
        assert!(KERNEL_SOURCE.contains("TraceRay("));
    }
}
