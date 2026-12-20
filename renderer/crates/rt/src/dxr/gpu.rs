//! The device half of the W4.0 DXR smoke path: resources, RTPSO, recording, readback.
//!
//! W2 does the object creation and the command core (`redstone-gpu`), and this module adds only
//! what W2 has no contract for yet: acceleration-structure resources, the state object, the
//! shader-binding table and `DispatchRays`. The rules it follows:
//!
//! * **Acceleration structures are creation-time AS resources.** D3D12 does not allow a barrier
//!   *into* `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` (the debug layer reports
//!   ERROR 526 and the list then fails `Close` with `E_INVALIDARG`), and the W2 [`Buffer`] always
//!   starts in `COMMON`. The BLAS/TLAS therefore use [`AccelerationStructure`], a small wrapper
//!   around the same `CreateCommittedResource` contract (`Height == 1`, explicit size,
//!   `ALLOW_UNORDERED_ACCESS`) with the AS initial state. This is the documented W2 gap in
//!   `renderer/docs/RT.md` §8.
//! * **Everything W2 can represent stays W2.** The vertex/instance/SBT uploads and the scratch
//!   buffer are [`Buffer`]s (`BufferDescription` is the only stride/size contract), the output
//!   UAV's `UNORDERED_ACCESS` transition and the `copy_buffer_to_buffer` to the READBACK heap go
//!   through [`CommandContext`], and the submission waits on the context's own fence ticket.
//! * **The SBT start addresses are checked.** [`rtpso::SbtPlan`] validates the upload buffer's GPU
//!   address against the 64-byte table-start rule before a single ray is dispatched.
//!
//! The descriptor heap is private to the smoke (two slots: TLAS SRV then output UAV), so running
//! the probe cannot evict a shipped profile's persistent descriptors.

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use redstone_diag::{Level, counter, diag};
use redstone_gpu::cmd::{CommandContext, CommandError, CommandSync, ForeignDispatch};
use redstone_gpu::contracts::{BufferDescription, StrideBytes};
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::pipeline::RootSignature;
use redstone_gpu::resource::{Buffer, BufferUsage, MapAccess, ResourceUse, UavViewDescription};
use redstone_gpu::{Device, GpuError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DISPATCH_RAYS_DESC, D3D12_DXIL_LIBRARY_DESC,
    D3D12_ELEMENTS_LAYOUT_ARRAY, D3D12_EXPORT_DESC, D3D12_EXPORT_FLAGS,
    D3D12_GLOBAL_ROOT_SIGNATURE, D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE, D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_HIT_GROUP_DESC,
    D3D12_HIT_GROUP_TYPE_TRIANGLES,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL, D3D12_RAYTRACING_GEOMETRY_DESC,
    D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
    D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
    D3D12_RAYTRACING_PIPELINE_CONFIG, D3D12_RAYTRACING_SHADER_CONFIG, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_SHADER_BYTECODE,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC_0,
    D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE, D3D12_STATE_OBJECT_DESC,
    D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE, D3D12_STATE_SUBOBJECT, D3D12_STATE_SUBOBJECT_TYPE,
    D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE,
    D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG,
    D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG,
    D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION,
    D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device5,
    ID3D12GraphicsCommandList4, ID3D12Resource, ID3D12RootSignature, ID3D12StateObject,
    ID3D12StateObjectProperties,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, PCWSTR};

use super::rtpso::{self, SbtPlan};
use super::{DxrError, OUTPUT_BYTES, SMOKE_GRID};
use crate::raw::uav_barrier;

/// Bytes of one `float3` vertex in the BLAS geometry (the oracle's `R32G32B32_FLOAT`).
const VERTEX_STRIDE: u64 = 12;

/// Bytes of the BLAS vertex buffer: six vertices, two triangles.
const VERTEX_BYTES: u64 = VERTEX_STRIDE * 6;

/// Bytes of `D3D12_RAYTRACING_INSTANCE_DESC`: 12 `f32` transform + two `u32` bitfields + `u64`.
const INSTANCE_DESC_BYTES: u64 = 64;

/// The `BufferUsage` value that adds `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`.
const UAV_BUFFER: BufferUsage = BufferUsage::from_raw(BufferUsage::UAV);

/// The GPU side of a successful smoke dispatch.
pub(super) struct SmokeOutcome {
    /// The readback words (`SMOKE_GRID²` `u32`s).
    pub words: Vec<u32>,
    /// Queue-fence value the submission was signalled with.
    pub fence_value: u64,
}

/// Create the resources, dispatch one 64×64 ray grid and read the result back.
pub(super) fn execute(device: &Device, dxil: &[u8]) -> Result<SmokeOutcome, DxrError> {
    let caps = device.caps();
    let device5 = device.device5().ok_or(DxrError::Unavailable {
        tier: caps.raytracing_tier,
        device5: caps.device5,
    })?;

    // -- BLAS geometry: one quad (two triangles), upload heap --------------------------------
    let mut vertices = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(VERTEX_STRIDE as u32, VERTEX_BYTES)?,
    )?;
    {
        let image = vertex_bytes(&rtpso::quad_vertices());
        let mut mapped = vertices.map(MapAccess::Write, 0, VERTEX_BYTES)?;
        mapped.as_mut_slice().copy_from_slice(&image);
    }
    vertices.unmap();

    // The geometry descriptor the inputs point at must outlive the recording, so it lives in
    // `blas_geometry` in this scope (not in `SmokeResources`, which only borrows the inputs).
    let blas_geometry = BlasInputs::new(vertices.gpu_virtual_address());
    let mut blas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: the inputs point at a live geometry descriptor for the duration of the call and
    // `blas_info` is a correctly sized out-struct.
    unsafe {
        device5
            .GetRaytracingAccelerationStructurePrebuildInfo(&blas_geometry.inputs, &mut blas_info)
    };
    if blas_info.ResultDataMaxSizeInBytes == 0 || blas_info.ScratchDataSizeInBytes == 0 {
        return Err(DxrError::EmptyPrebuild {
            what: "BLAS",
            result: blas_info.ResultDataMaxSizeInBytes,
            scratch: blas_info.ScratchDataSizeInBytes,
        });
    }
    let blas = AccelerationStructure::create(device, blas_info.ResultDataMaxSizeInBytes, "blas")?;

    // -- TLAS: one instance, identity transform, culling disabled ----------------------------
    let mut instance_buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(INSTANCE_DESC_BYTES as u32, INSTANCE_DESC_BYTES)?,
    )?;
    {
        let image = instance_desc_bytes(blas.gpu_virtual_address());
        let mut mapped = instance_buffer.map(MapAccess::Write, 0, INSTANCE_DESC_BYTES)?;
        mapped.as_mut_slice().copy_from_slice(&image);
    }
    instance_buffer.unmap();

    let tlas_inputs = tlas_inputs(instance_buffer.gpu_virtual_address());
    let mut tlas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: as for the BLAS query; `tlas_info` is a correctly sized out-struct.
    unsafe { device5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_info) };
    if tlas_info.ResultDataMaxSizeInBytes == 0 {
        return Err(DxrError::EmptyPrebuild {
            what: "TLAS",
            result: tlas_info.ResultDataMaxSizeInBytes,
            scratch: tlas_info.ScratchDataSizeInBytes,
        });
    }
    let tlas = AccelerationStructure::create(device, tlas_info.ResultDataMaxSizeInBytes, "tlas")?;

    // The builds are recorded sequentially with a UAV barrier between them, so one scratch
    // allocation of the larger size is legal (the build desc only requires that the scratch does
    // not overlap the destination). Scratch is plain UAV storage: COMMON is the correct creation
    // state for a buffer (`dx12_rt_scene.cpp:1430-1437`, the WARNING-1328 fix).
    let scratch_bytes = blas_info
        .ScratchDataSizeInBytes
        .max(tlas_info.ScratchDataSizeInBytes);
    let scratch = Buffer::create(
        device,
        UAV_BUFFER,
        BufferDescription::for_buffer(1, scratch_bytes)?,
    )?;

    // -- output UAV + READBACK buffer -------------------------------------------------------
    let output = Buffer::create(
        device,
        UAV_BUFFER,
        BufferDescription::for_buffer(4, OUTPUT_BYTES)?,
    )?;
    let mut readback = Buffer::create(
        device,
        BufferUsage::READBACK,
        BufferDescription::for_buffer(4, OUTPUT_BYTES)?,
    )?;

    // -- global root signature + private descriptor heap ------------------------------------
    let root = RootSignature::create_compute(device, rtpso::root_plan()?)?;
    let heap = DescriptorHeap::create(
        device,
        DescriptorHeapType::CbvSrvUav,
        rtpso::HEAP_SLOTS,
        true,
    )?;
    write_tlas_srv(device, &heap, &tlas)?;
    {
        let writer = DescriptorWriter::new(device, &heap);
        let view =
            UavViewDescription::for_structured_buffer(StrideBytes::new(4)?, 0, OUTPUT_BYTES)?;
        writer.write_buffer_uav(HeapSlot::new(rtpso::HEAP_SLOT_OUTPUT), &output, &view)?;
    }

    // -- RTPSO + SBT ------------------------------------------------------------------------
    let pipeline = create_state_object(
        device5,
        dxil,
        root.raw(),
        rtpso::PAYLOAD_BYTES,
        rtpso::ATTRIBUTE_BYTES,
        rtpso::RAYGEN,
    )?;
    let properties: ID3D12StateObjectProperties = pipeline
        .cast()
        .map_err(|error| GpuError::hresult("cast ID3D12StateObjectProperties", &error))?;
    let identifiers = [
        shader_identifier(&properties, rtpso::RAYGEN)?,
        shader_identifier(&properties, rtpso::MISS)?,
        shader_identifier(&properties, rtpso::HIT_GROUP)?,
    ];
    let mut sbt = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, rtpso::SBT_BYTES)?,
    )?;
    let sbt_plan = SbtPlan::build(sbt.gpu_virtual_address(), identifiers)?;
    {
        let mut mapped = sbt.map(MapAccess::Write, 0, rtpso::SBT_BYTES)?;
        mapped.as_mut_slice().copy_from_slice(&sbt_plan.image);
    }
    sbt.unmap();

    let resources = SmokeResources {
        root: &root,
        heap: &heap,
        pipeline: &pipeline,
        blas: &blas,
        tlas: &tlas,
        scratch: &scratch,
        output: &output,
        blas_inputs: &blas_geometry.inputs,
        tlas_inputs,
        sbt: &sbt_plan,
    };

    let mut context = CommandContext::new(device, CommandSync::new())?;
    let recorded = record_and_wait(device, &mut context, &resources, &readback);
    if let Err(error) = context.destroy(device) {
        if recorded.is_ok() {
            return Err(error.into());
        }
        diag!(
            Level::Warn,
            "[dx12-rt] DXR smoke context teardown after a failed recording: {error}"
        );
    }
    let ticket = recorded?;

    let words = read_words(&mut readback)?;
    Ok(SmokeOutcome {
        words,
        fence_value: ticket,
    })
}

/// Everything the recording needs; keeps the argument count honest.
struct SmokeResources<'a> {
    root: &'a RootSignature,
    heap: &'a DescriptorHeap,
    pipeline: &'a ID3D12StateObject,
    blas: &'a AccelerationStructure,
    tlas: &'a AccelerationStructure,
    scratch: &'a Buffer,
    output: &'a Buffer,
    blas_inputs: &'a D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    tlas_inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    sbt: &'a SbtPlan,
}

/// Record, submit and wait for one dispatch; returns the awaited queue-fence value.
fn record_and_wait(
    device: &Device,
    context: &mut CommandContext,
    resources: &SmokeResources<'_>,
    readback: &Buffer,
) -> Result<u64, DxrError> {
    context.begin(device)?;
    // The output buffer is the only state the W2 tracker owns on this path:
    // UNORDERED_ACCESS in, COPY_SOURCE out (the copy below transitions it), COMMON restored by
    // `end`. The AS resources are already in their one legal state.
    context.transition_buffer(resources.output, ResourceUse::UnorderedAccess)?;
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(CommandError::NoOpenList { op: "dxr smoke" }.into());
        };
        let list4: ID3D12GraphicsCommandList4 = list
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;

        let blas_build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            Inputs: *resources.blas_inputs,
            DestAccelerationStructureData: resources.blas.gpu_virtual_address(),
            ScratchAccelerationStructureData: resources.scratch.gpu_virtual_address(),
            ..Default::default()
        };
        // SAFETY: the list is open (guarded), both addresses belong to live resources and the
        // geometry descriptor the inputs point at is alive for the call.
        unsafe { list4.BuildRaytracingAccelerationStructure(&blas_build, None) };
        // The TLAS build reads the finished BLAS: a UAV barrier is the documented ordering.
        uav_barrier(list, resources.blas.raw());

        let tlas_build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            Inputs: resources.tlas_inputs,
            DestAccelerationStructureData: resources.tlas.gpu_virtual_address(),
            ScratchAccelerationStructureData: resources.scratch.gpu_virtual_address(),
            ..Default::default()
        };
        // SAFETY: as for the BLAS build; the instance descriptor it reads is alive.
        unsafe { list4.BuildRaytracingAccelerationStructure(&tlas_build, None) };
        // DispatchRays reads the TLAS: same rule.
        uav_barrier(list, resources.tlas.raw());

        let heaps = [Some(resources.heap.raw().clone())];
        // SAFETY: our private heap is shader-visible and live; the root signature, descriptor
        // table, state object and SBT all belong to live objects. The table starts at the heap's
        // first slot, where `write_tlas_srv` wrote t0 and the writer wrote u0.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(resources.root.raw());
            list.SetComputeRootDescriptorTable(
                rtpso::DESCRIPTOR_TABLE_PARAMETER,
                resources
                    .heap
                    .gpu_handle(HeapSlot::new(rtpso::HEAP_SLOT_TLAS))?,
            );
            list4.SetPipelineState1(resources.pipeline);
        }
        let dispatch = dispatch_desc(resources.sbt);
        // SAFETY: the SBT plan validated every table start as 64-byte aligned, the state object
        // is bound, and `dispatch` describes exactly the three one-record tables.
        unsafe { list4.DispatchRays(&dispatch) };
    }

    // The copy transitions the output UAV -> COPY_SOURCE and the readback buffer -> COPY_DEST
    // (a no-op for the READBACK heap, whose creation state is COPY_DEST).
    context.copy_buffer_to_buffer(resources.output, 0, readback, 0, OUTPUT_BYTES)?;
    let ticket = context.submit(device)?;
    context.wait_for_fence(device, ticket, None)?;
    counter!("rt.dxr.dispatch").inc();
    diag!(
        Level::Info,
        "[dx12-rt] DXR smoke dispatch: grid={SMOKE_GRID}x{SMOKE_GRID} fence={}",
        ticket.value()
    );
    Ok(ticket.value())
}

/// Read the readback buffer's words (little-endian `u32`).
fn read_words(readback: &mut Buffer) -> Result<Vec<u32>, DxrError> {
    let mapped = readback.map(MapAccess::Read, 0, OUTPUT_BYTES)?;
    let bytes = mapped.as_slice();
    if bytes.len() < OUTPUT_BYTES as usize {
        return Err(DxrError::ShortReadback {
            bytes: bytes.len(),
            expected: OUTPUT_BYTES as usize,
        });
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

/// A DXR acceleration structure: a DEFAULT-heap buffer created *in* the AS state.
///
/// D3D12 only accepts `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` as a
/// **creation-time** state; a transition into it is invalid (debug layer ERROR 526, and the list
/// then fails `Close`). The W2 [`Buffer`] cannot express that initial state, so this wrapper
/// reproduces the same resource contract W2's `buffer_resource_desc` uses (`Height == 1`, explicit
/// `Width`, `ALLOW_UNORDERED_ACCESS`) with the AS state, and owns the COM reference for the
/// lifetime of one smoke run. W2 gap: `RT.md` §8.
struct AccelerationStructure {
    resource: ID3D12Resource,
    size: u64,
}

impl AccelerationStructure {
    fn create(device: &Device, size: u64, what: &str) -> Result<Self, DxrError> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: windows::Win32::Graphics::Direct3D12::D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: windows::Win32::Graphics::Direct3D12::D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let description = D3D12_RESOURCE_DESC {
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
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: the heap/resource descriptors are fully initialised, the size is the prebuild
        // result (256-byte aligned by D3D12) and AS resources have no optimized clear value.
        unsafe {
            device.raw_device().CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &description,
                D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                None,
                &mut resource,
            )
        }
        .map_err(|error| {
            GpuError::hresult(
                match what {
                    "blas" => "CreateCommittedResource(BLAS)",
                    _ => "CreateCommittedResource(TLAS)",
                },
                &error,
            )
        })?;
        let resource = resource.ok_or(DxrError::Gpu(GpuError::Hresult {
            context: "CreateCommittedResource(acceleration structure)",
            hr: 0,
        }))?;
        counter!("rt.dxr.accel.created").inc();
        Ok(Self { resource, size })
    }

    fn raw(&self) -> &ID3D12Resource {
        &self.resource
    }

    fn gpu_virtual_address(&self) -> u64 {
        // SAFETY: the resource is live and `GetGPUVirtualAddress` takes no pointers.
        unsafe { self.resource.GetGPUVirtualAddress() }
    }

    /// Declared byte span (evidence and the debug-layer's size check).
    const fn size(&self) -> u64 {
        self.size
    }
}

/// The BLAS geometry descriptor for the smoke quad.
fn blas_geometry(vertex_address: u64) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        // OPAQUE: the closest-hit shader is the only hit shader; there is no any-hit.
        Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: 6,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: vertex_address,
                    StrideInBytes: VERTEX_STRIDE,
                },
            },
        },
    }
}

/// The TLAS instance descriptor for the smoke scene.
fn tlas_inputs(instance_address: u64) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: 1,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            InstanceDescs: instance_address,
        },
    }
}

/// Build the RTPSO from the compiled DXIL and the smoke root signature.
pub(crate) fn create_state_object(
    device5: &ID3D12Device5,
    dxil: &[u8],
    root: &ID3D12RootSignature,
    payload_bytes: u32,
    attribute_bytes: u32,
    ray_gen: &'static str,
) -> Result<ID3D12StateObject, DxrError> {
    create_state_object_with_hit_groups(
        device5,
        dxil,
        root,
        payload_bytes,
        attribute_bytes,
        ray_gen,
        false,
    )
}

/// Build the path-trace RTPSO with an extra `CutoutHitGroup` (AnyHit `CutoutAnyHit` + shared
/// `ClosestHit`) selected by `InstanceContributionToHitGroupIndex == 1` (P-020d).
pub(crate) fn create_state_object_with_cutout(
    device5: &ID3D12Device5,
    dxil: &[u8],
    root: &ID3D12RootSignature,
    payload_bytes: u32,
    attribute_bytes: u32,
    ray_gen: &'static str,
) -> Result<ID3D12StateObject, DxrError> {
    create_state_object_with_hit_groups(
        device5,
        dxil,
        root,
        payload_bytes,
        attribute_bytes,
        ray_gen,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_state_object_with_hit_groups(
    device5: &ID3D12Device5,
    dxil: &[u8],
    root: &ID3D12RootSignature,
    payload_bytes: u32,
    attribute_bytes: u32,
    ray_gen: &'static str,
    cutout: bool,
) -> Result<ID3D12StateObject, DxrError> {
    let mut export_list = vec![ray_gen, rtpso::CLOSEST_HIT, rtpso::MISS];
    let mut associated_list = vec![ray_gen, rtpso::CLOSEST_HIT, rtpso::MISS, rtpso::HIT_GROUP];
    if cutout {
        export_list.push(rtpso::CUTOUT_ANY_HIT);
        associated_list.push(rtpso::CUTOUT_ANY_HIT);
        associated_list.push(rtpso::CUTOUT_HIT_GROUP);
    }
    let export_names: Vec<Vec<u16>> = export_list.iter().map(|name| wide(name)).collect();
    let associated_names: Vec<Vec<u16>> = associated_list.iter().map(|name| wide(name)).collect();
    let hit_group_name = wide(rtpso::HIT_GROUP);
    let cutout_hit_group_name = wide(rtpso::CUTOUT_HIT_GROUP);
    let closest_hit_name = wide(rtpso::CLOSEST_HIT);
    let cutout_any_hit_name = wide(rtpso::CUTOUT_ANY_HIT);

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
        DXILLibrary: D3D12_SHADER_BYTECODE {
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
    let cutout_hit_group = D3D12_HIT_GROUP_DESC {
        HitGroupExport: PCWSTR(cutout_hit_group_name.as_ptr()),
        Type: D3D12_HIT_GROUP_TYPE_TRIANGLES,
        AnyHitShaderImport: PCWSTR(cutout_any_hit_name.as_ptr()),
        ClosestHitShaderImport: PCWSTR(closest_hit_name.as_ptr()),
        IntersectionShaderImport: PCWSTR(std::ptr::null()),
    };
    let shader_config = D3D12_RAYTRACING_SHADER_CONFIG {
        MaxPayloadSizeInBytes: payload_bytes,
        MaxAttributeSizeInBytes: attribute_bytes,
    };
    let pipeline_config = D3D12_RAYTRACING_PIPELINE_CONFIG {
        MaxTraceRecursionDepth: rtpso::MAX_TRACE_RECURSION,
    };
    let global_root = D3D12_GLOBAL_ROOT_SIGNATURE {
        pGlobalRootSignature: ManuallyDrop::new(Some(root.clone())),
    };
    // The subobject array is the self-referential piece: the association points at the
    // shader-config entry inside it. Reserve the final capacity before pushing so the pointer
    // stays valid, then publish the association last (`native/src/dx12_raytracing.cpp:328-349`).
    let mut subobjects: Vec<D3D12_STATE_SUBOBJECT> = Vec::with_capacity(if cutout { 7 } else { 6 });
    subobjects.push(subobject(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &library));
    subobjects.push(subobject(D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, &hit_group));
    if cutout {
        subobjects.push(subobject(
            D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP,
            &cutout_hit_group,
        ));
    }
    let shader_config_index = subobjects.len();
    subobjects.push(subobject(
        D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG,
        &shader_config,
    ));
    subobjects.push(subobject(
        D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG,
        &pipeline_config,
    ));
    subobjects.push(subobject(
        D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE,
        &global_root,
    ));
    let association = D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION {
        pSubobjectToAssociate: std::ptr::addr_of!(subobjects[shader_config_index]),
        NumExports: association_exports.len() as u32,
        pExports: association_exports.as_ptr(),
    };
    subobjects.push(subobject(
        D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION,
        &association,
    ));

    let desc = D3D12_STATE_OBJECT_DESC {
        Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE,
        NumSubobjects: subobjects.len() as u32,
        pSubobjects: subobjects.as_ptr(),
    };
    // SAFETY: every pointer in `desc` refers to a live local that outlives the call, the DXIL
    // bytes are alive, and the device is the DXR-capable `ID3D12Device5`.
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
        pDesc: (desc as *const T).cast::<c_void>(),
    }
}

/// Copy one export's 32-byte shader identifier.
pub(crate) fn shader_identifier(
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
    // SAFETY: `GetShaderIdentifier` returns a pointer to `D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES`
    // (32) bytes valid for the lifetime of the state object, which is alive here.
    unsafe {
        std::ptr::copy_nonoverlapping(
            pointer.cast::<u8>(),
            identifier.as_mut_ptr(),
            rtpso::IDENTIFIER_BYTES,
        )
    };
    Ok(identifier)
}

/// The `D3D12_DISPATCH_RAYS_DESC` for the smoke's three one-record tables.
fn dispatch_desc(sbt: &SbtPlan) -> D3D12_DISPATCH_RAYS_DESC {
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit_group = sbt.layout.hit_group();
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
            StartAddress: hit_group.start().get(),
            SizeInBytes: hit_group.size_in_bytes(),
            StrideInBytes: u64::from(hit_group.record_stride().get()),
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: SMOKE_GRID,
        Height: SMOKE_GRID,
        Depth: 1,
    }
}

/// Write the TLAS SRV into the private heap's first slot.
///
/// `DescriptorWriter` has no ray-tracing-AS writer yet (W2 gap, `RT.md` §8): a TLAS SRV is the one
/// descriptor whose resource argument is `null` and whose location lives in the view description.
fn write_tlas_srv(
    device: &Device,
    heap: &DescriptorHeap,
    tlas: &AccelerationStructure,
) -> Result<(), DxrError> {
    let handle = heap.cpu_handle(HeapSlot::new(rtpso::HEAP_SLOT_TLAS))?;
    let description = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: tlas.gpu_virtual_address(),
            },
        },
    };
    // SAFETY: a TLAS SRV takes no resource argument (the address is in the description); `handle`
    // is a live slot of `heap`.
    unsafe {
        device.raw_device().CreateShaderResourceView(
            None::<&ID3D12Resource>,
            Some(&description),
            handle,
        )
    };
    counter!("rt.dxr.srv.tlas").inc();
    diag!(
        Level::Debug,
        "[dx12-rt] DXR smoke TLAS SRV: location=0x{:x} bytes={}",
        tlas.gpu_virtual_address(),
        tlas.size()
    );
    Ok(())
}

/// The BLAS geometry descriptor + inputs, kept together so the pointer stays valid.
///
/// The descriptor is boxed before the inputs take its address: moving a struct that contains a
/// raw pointer *into* one of its own fields would dangle (`pGeometryDescs` would follow the old
/// stack slot). A `Box` gives the descriptor a stable address for the whole recording.
struct BlasInputs {
    geometry: Box<D3D12_RAYTRACING_GEOMETRY_DESC>,
    inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
}

impl BlasInputs {
    fn new(vertex_address: u64) -> Self {
        let geometry = Box::new(blas_geometry(vertex_address));
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &*geometry,
            },
        };
        Self { geometry, inputs }
    }
}

/// Six `float3` vertices as little-endian bytes.
fn vertex_bytes(vertices: &[[f32; 3]; 6]) -> [u8; VERTEX_BYTES as usize] {
    let mut bytes = [0u8; VERTEX_BYTES as usize];
    for (index, vertex) in vertices.iter().enumerate() {
        let base = index * VERTEX_STRIDE as usize;
        for (component, value) in vertex.iter().enumerate() {
            let offset = base + component * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    bytes
}

/// One `D3D12_RAYTRACING_INSTANCE_DESC` as little-endian bytes.
fn instance_desc_bytes(acceleration_structure: u64) -> [u8; INSTANCE_DESC_BYTES as usize] {
    let mut bytes = [0u8; INSTANCE_DESC_BYTES as usize];
    for (index, value) in rtpso::IDENTITY_TRANSFORM.iter().enumerate() {
        let offset = index * 4;
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let (bitfield1, bitfield2) = rtpso::SMOKE_INSTANCE_WORDS;
    bytes[48..52].copy_from_slice(&bitfield1.to_le_bytes());
    bytes[52..56].copy_from_slice(&bitfield2.to_le_bytes());
    bytes[56..64].copy_from_slice(&acceleration_structure.to_le_bytes());
    bytes
}

/// A NUL-terminated UTF-16 string.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vertex_image_is_twelve_bytes_per_vertex_in_plane_z_zero() {
        let vertices = rtpso::quad_vertices();
        let bytes = vertex_bytes(&vertices);
        assert_eq!(bytes.len(), 72);
        for (index, vertex) in vertices.iter().enumerate() {
            for (component, value) in vertex.iter().enumerate() {
                let offset = index * 12 + component * 4;
                assert_eq!(
                    f32::from_le_bytes([
                        bytes[offset],
                        bytes[offset + 1],
                        bytes[offset + 2],
                        bytes[offset + 3]
                    ]),
                    *value
                );
            }
        }
    }

    #[test]
    fn the_instance_image_carries_identity_bitfields_and_the_blas_address() {
        let blas_address = 0x0000_0001_2345_6780;
        let bytes = instance_desc_bytes(blas_address);
        assert_eq!(bytes.len(), 64);
        let float_at = |offset: usize| {
            f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        assert_eq!(float_at(0), 1.0);
        assert_eq!(float_at(4), 0.0);
        assert_eq!(float_at(20), 1.0);
        assert_eq!(float_at(40), 1.0);
        assert_eq!(
            u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]),
            rtpso::SMOKE_INSTANCE_WORDS.0
        );
        assert_eq!(
            u32::from_le_bytes([bytes[52], bytes[53], bytes[54], bytes[55]]),
            rtpso::SMOKE_INSTANCE_WORDS.1
        );
        assert_eq!(
            u64::from_le_bytes([
                bytes[56], bytes[57], bytes[58], bytes[59], bytes[60], bytes[61], bytes[62],
                bytes[63]
            ]),
            blas_address
        );
    }

    #[test]
    fn the_readback_words_are_little_endian_u32s() {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&0x0000_0001u32.to_le_bytes());
        bytes[4..].copy_from_slice(&0x0000_FF02u32.to_le_bytes());
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect();
        assert_eq!(words, vec![1, 0xFF02]);
    }
}
