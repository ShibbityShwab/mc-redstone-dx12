//! Shared D3D12 compute pipeline for the RT guide/denoise passes (W4.7/W4.8).
//!
//! Each pipeline owns a global root signature with exactly three parameters:
//!
//! ```text
//! 0: 32-bit constants (48 DWORDs for both guide sets)
//! 1: SRV descriptor table, range t0..t(N-1)   (N = srv_count)
//! 2: UAV descriptor table, range u0..u(M-1)   (M = uav_count)
//! ```
//!
//! Two named tables is deliberate: the C++ oracle merged both ranges into one table with the
//! UAVs based at offset 5 (`kUavBase = kSrvCount`), which is the bug class that wrote guide
//! outputs into SRV slots when the arithmetic drifted. Here the SRV range always starts at table
//! offset 0 and the UAV range at its own table, so a slot is addressed by name/index, never by a
//! base offset that can collide.
//!
//! The DXIL comes from `redstone-shaders` build-time compute artifacts (`cs_6_0`, `-E CSMain`);
//! a build without DXC falls back to an in-process DXC compile with the same target and entry.

#![allow(unsafe_code)] // D3D12 compute recording; the blocks carry SAFETY notes.

use std::mem::ManuallyDrop;

use redstone_diag::evidence;
use redstone_gpu::Device;
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::resource::Texture;
use redstone_shaders::ShaderId;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_DESCRIPTOR_RANGE,
    D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_PIPELINE_STATE_FLAGS,
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_UAV, D3D12_RESOURCE_UAV_BARRIER, D3D12_ROOT_DESCRIPTOR_TABLE,
    D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
    D3D12_ROOT_SIGNATURE_DESC, D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_BYTECODE,
    D3D12_SHADER_VISIBILITY_ALL, D3D12SerializeRootSignature, ID3D12PipelineState,
    ID3D12RootSignature,
};

use crate::dxr::DxrError;
use crate::rtpso::{ResolvedShader, resolve_compute};

/// Descriptor sets in a compute heap (one per uniform/frame ring slot).
pub const COMPUTE_HEAP_SETS: u32 = redstone_shaders::UNIFORM_FRAMES;

/// Root-constant DWORDs reserved by the shared compute signature (both guide sets).
pub const COMPUTE_CONSTANT_DWORDS: u32 = 48;

/// A created compute pipeline plus its descriptor heap.
pub struct ComputePipeline {
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    heap: DescriptorHeap,
    srv_count: u32,
    uav_count: u32,
    constant_dwords: u32,
    provenance: String,
    dxil_bytes: usize,
}

impl std::fmt::Debug for ComputePipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ComputePipeline")
            .field("srv_count", &self.srv_count)
            .field("uav_count", &self.uav_count)
            .field("constant_dwords", &self.constant_dwords)
            .field("dxil_bytes", &self.dxil_bytes)
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

impl ComputePipeline {
    /// Resolve the build-time artifact (or runtime fallback) and create the root signature/PSO/heap.
    pub fn create(
        device: &Device,
        shader: ShaderId,
        srv_count: u32,
        uav_count: u32,
        constant_dwords: u32,
    ) -> Result<Self, DxrError> {
        if constant_dwords == 0 || constant_dwords > 64 {
            return Err(DxrError::ComputePipeline {
                reason: format!("root constant block must be 1..=64 DWORDs, not {constant_dwords}"),
            });
        }
        let ResolvedShader {
            dxil,
            note,
            source_sha256,
        } = resolve_compute(shader)?;
        let root = create_root_signature(device, srv_count, uav_count, constant_dwords)?;
        // SAFETY: the DXIL bytes and root signature are alive for the call; `CS` describes them.
        let state = unsafe {
            device
                .raw_device()
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: dxil.as_ptr().cast(),
                        BytecodeLength: dxil.len(),
                    },
                    NodeMask: 0,
                    CachedPSO: Default::default(),
                    Flags: D3D12_PIPELINE_STATE_FLAGS(0),
                })
        }
        .map_err(|error| DxrError::StateObject {
            hr: error.code().0 as u32,
            detail: "CreateComputePipelineState".to_owned(),
        })?;
        let heap = DescriptorHeap::create(
            device,
            DescriptorHeapType::CbvSrvUav,
            (srv_count + uav_count) * COMPUTE_HEAP_SETS,
            true,
        )?;
        evidence(format!(
            "[rt-compute] pipeline ready: shader={} target={} entry={} DXIL={} B rootSig=\
             b0/t0..t{}/u0..u{} constants={}D srv={} uav={} sets={} note={} sha256:{} heap={}",
            shader.slug(),
            crate::rtpso::COMPUTE_TARGET,
            crate::rtpso::COMPUTE_ENTRY,
            dxil.len(),
            srv_count.saturating_sub(1),
            uav_count.saturating_sub(1),
            constant_dwords,
            srv_count,
            uav_count,
            COMPUTE_HEAP_SETS,
            note,
            source_sha256.chars().take(16).collect::<String>(),
            heap.slots()
        ));
        Ok(Self {
            root,
            state,
            heap,
            srv_count,
            uav_count,
            constant_dwords,
            provenance: note,
            dxil_bytes: dxil.len(),
        })
    }

    /// The global root signature.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The compute PSO.
    pub fn state(&self) -> &ID3D12PipelineState {
        &self.state
    }

    /// The SRV/UAV descriptor heap (3 ring sets).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.heap
    }

    /// SRV count in the table.
    pub const fn srv_count(&self) -> u32 {
        self.srv_count
    }

    /// UAV count in the table.
    pub const fn uav_count(&self) -> u32 {
        self.uav_count
    }

    /// Root-constant DWORDs this pipeline's global root signature declares.
    pub const fn constant_dwords(&self) -> u32 {
        self.constant_dwords
    }

    /// Compiler/source provenance.
    pub fn provenance(&self) -> &str {
        &self.provenance
    }

    /// DXIL artifact size.
    pub const fn dxil_bytes(&self) -> usize {
        self.dxil_bytes
    }

    /// The heap slot of SRV `index` in ring `set`.
    pub fn srv_slot(&self, set: u32, index: u32) -> HeapSlot {
        self.slot(set, index)
    }

    /// The heap slot of UAV `index` in ring `set` (SRVs occupy the first slots).
    pub fn uav_slot(&self, set: u32, index: u32) -> HeapSlot {
        self.slot(set, self.srv_count + index)
    }

    fn slot(&self, set: u32, offset: u32) -> HeapSlot {
        let per_set = self.srv_count + self.uav_count;
        HeapSlot::new(set % COMPUTE_HEAP_SETS * per_set + offset % per_set)
    }
}

/// Serialize the standard three-parameter compute signature.
fn create_root_signature(
    device: &Device,
    srv_count: u32,
    uav_count: u32,
    constants: u32,
) -> Result<ID3D12RootSignature, DxrError> {
    let srv = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: srv_count,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let uav = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: uav_count,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let ranges = [srv, uav];
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType:
                windows::Win32::Graphics::Direct3D12::D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: windows::Win32::Graphics::Direct3D12::D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: constants,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[0],
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &ranges[1],
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;
    // SAFETY: `desc` and the ranges/parameters it points at outlive the call.
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1_0,
            &mut blob,
            Some(&mut error_blob),
        )
    }
    .map_err(|error| DxrError::MaskRootSignature {
        hr: error.code().0 as u32,
        detail: String::new(),
    })?;
    let Some(blob) = blob else {
        return Err(DxrError::MaskRootSignature {
            hr: 0,
            detail: "serialiser returned no blob".to_owned(),
        });
    };
    // SAFETY: the blob owns its bytes until dropped after this call.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `bytes` is a valid serialized signature and the device is live.
    unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
        DxrError::MaskRootSignatureCreate {
            hr: error.code().0 as u32,
        }
    })
}

/// Which descriptor ring set the context is on.
pub fn compute_set(context: &CommandContext) -> u32 {
    (context.current_slot() as u32) % COMPUTE_HEAP_SETS
}

/// Record one dispatch with `constants` at root parameter 0 and the SRV/UAV tables at 1/2.
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    context: &mut CommandContext,
    pipeline: &ComputePipeline,
    set: u32,
    constants: &[u32],
    width: u32,
    height: u32,
) -> Result<(), DxrError> {
    if !context.is_open() {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    if constants.len() > pipeline.constant_dwords() as usize {
        return Err(DxrError::ComputeDispatch {
            reason: format!(
                "{} root constants exceed the signature's {} DWORDs",
                constants.len(),
                pipeline.constant_dwords()
            ),
        });
    }
    let srv = pipeline.heap().gpu_handle(pipeline.srv_slot(set, 0))?;
    let uav = pipeline.heap().gpu_handle(pipeline.uav_slot(set, 0))?;
    let guard = ForeignDispatch::begin(context);
    let Some(list) = guard.command_list() else {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    };
    let heaps = [Some(pipeline.heap().raw().clone())];
    // SAFETY: the heap/signature/PSO are live; the table handles are inside the heap; the
    // constant array is `constants.len() * 4` bytes and is copied by the runtime.
    unsafe {
        list.SetDescriptorHeaps(&heaps);
        list.SetComputeRootSignature(pipeline.root());
        list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.SetComputeRootDescriptorTable(1, srv);
        list.SetComputeRootDescriptorTable(2, uav);
        list.SetPipelineState(pipeline.state());
        list.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
    }
    Ok(())
}

/// Insert a UAV barrier for `texture` (write-after-write / write-after-read visibility).
///
/// W2 exposes `CommandContext::uav_barrier` for buffers only; the denoiser needs the texture form
/// between pass A's UAV write and pass B's SRV read. The descriptor transition that follows is also
/// a full barrier, but the oracle records the explicit UAV barrier and the probe's validation
/// window is the contract that it must stay legal.
pub fn uav_barrier_texture(
    context: &mut CommandContext,
    texture: &Texture,
) -> Result<(), DxrError> {
    if !context.is_open() {
        return Err(DxrError::ComputeDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    let guard = ForeignDispatch::begin(context);
    let Some(list) = guard.command_list() else {
        return Err(DxrError::ComputeDispatch {
            reason: "no open command list".to_owned(),
        });
    };
    let mut barriers = [D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: ManuallyDrop::new(Some(texture.raw().clone())),
            }),
        },
    }];
    // SAFETY: the list is open, the texture is live, and the barrier owns its resource reference
    // for the duration of the call.
    unsafe { list.ResourceBarrier(&barriers) };
    // SAFETY: `Type` selects the UAV variant; releasing the AddRef the barrier took is required
    // (a `D3D12_RESOURCE_BARRIER` has no destructor, so `ManuallyDrop` would leak the COM ref).
    unsafe { ManuallyDrop::drop(&mut barriers[0].Anonymous.UAV) };
    Ok(())
}
