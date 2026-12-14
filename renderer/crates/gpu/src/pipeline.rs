//! D3D12 pipelines: root-signature plans and cache, graphics/compute PSO builders, the
//! CreateInfo-identity pipeline cache and the draw descriptor ring (W2 unit C8 + the C9
//! contract half).
//!
//! The frozen oracle is `native/src/dx12_device.cpp`: blend/compare/topology maps 3851-3922,
//! `createGraphicsPipeline` 4078-4894, the compute pipeline 4911-5031, `setPipeline` 5157 and
//! `pushDescriptors` 5250-5558. The behaviour that matters for this port is not the C++ code
//! shape but four contracts that each cost a production incident:
//!
//! 1. **The PSO cache is keyed by `CreateInfo` identity, never by a pipeline name or a
//!    pointer.** A name-keyed cache built the same pipeline twice with different binding
//!    tables (`CHECK_WATER_MASK` vanished from the water shader; `setUniform(9)` out of
//!    range, `renderer/docs/CONTRACTS.md` §4). [`PipelineKey`] is a digest of the whole
//!    descriptor, and every hit is verified against the stored descriptor, so a digest
//!    collision cannot hand back a different pipeline.
//! 2. **The vertex stride comes from the input layout, never from the caller.** The Java
//!    `getVertexSize()` was wrong; the oracle recomputes the stride from the element formats
//!    (4412-4479). [`VertexElement`] has no stride field and [`GraphicsPipeline::vertex_stride`]
//!    is what `set_vertex_buffer` reads.
//! 3. **The ERROR 690 pair moves in lockstep.** The oracle appends one 1-descriptor SRV/UAV
//!    range per *reflected* register the binding table does not declare, and writes a NULL
//!    descriptor at the matching table slot on every push (4177-4275 + 5498-5518). Here the
//!    ranges live in [`RootSignaturePlan`] and the NULL tail in
//!    [`PushTableLayout`](crate::heap::PushTableLayout); both are derived from the same
//!    `extra_*_registers` list.
//! 4. **`CreateRootSignature` has a 64-DWORD budget for the whole signature.** Constants cost 1
//!    DWORD each, descriptor tables 1 and root descriptors 2, so 64 constants *plus* a table is
//!    65 and fails. Both plans go through [`root_signature_cost`] so that `E_INVALIDARG` (no
//!    message, `0x80070057`) cannot be expressed; the GPU tier measured the boundary.
//!
//! What this module does **not** do: compile HLSL. `redstone-shaders` owns DXC/D3DCompile and
//! the DXBC reflection that produces the extra registers; the builders consume finished
//! bytecode (`renderer/docs/PORTING-MANIFEST-core.md` §7 edge `gpu::pipeline ← cmd + shaders`).

#![allow(unsafe_code)] // D3D12 root-signature/PSO/descriptor calls; every block has a `SAFETY:` note.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard};

use thiserror::Error;

use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY, D3D_PRIMITIVE_TOPOLOGY_LINELIST, D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
    D3D_PRIMITIVE_TOPOLOGY_POINTLIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLEFAN,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::{Interface, PCSTR, PCWSTR};

use redstone_diag::{Level, counter, diag};

use crate::contracts::{
    ContractError, ROOT_CONSTANT_DWORD_LIMIT, ROOT_SIGNATURE_DWORD_LIMIT, RootConstantLayout,
    StrideBytes, root_signature_cost,
};
use crate::descriptor::{DescriptorError, TextureView};
use crate::device::Device;
use crate::error::{GpuError, Hr, hr_code};
use crate::heap::{
    DescriptorHeap, DescriptorHeapType, HeapError, HeapSlot, PushAllocation, PushRing,
    PushRingConfig, PushTableLayout,
};
use crate::pso_cache::{PsoCacheConfig, PsoCacheStats, PsoLibrary, graphics_library_name};
use crate::resource::{Buffer, ClearHint, GpuFormat, ResourceError, Texture};

/// Maximum colour attachments a D3D12 graphics PSO can declare.
pub const MAX_RENDER_TARGETS: usize = 8;

/// Maximum vertex input slots (`IASetVertexBuffers` takes a slot index in 0..16).
pub const MAX_VERTEX_SLOTS: u32 = 16;

/// Ring depth of a compute pipeline's per-slot binding table (`kComputeRing`, oracle 4908).
///
/// It mirrors the command ring depth: a dispatch writes only its own slot's descriptors, so
/// two in-flight frames cannot overwrite each other's table.
pub const COMPUTE_RING_SLOTS: u32 = 3;

/// A rejected pipeline creation or cache operation.
#[derive(Debug, Error)]
pub enum PipelineError {
    /// A D3D12 call failed.
    #[error(transparent)]
    Gpu(#[from] GpuError),

    /// A resource-layer contract rejected a view or description.
    #[error(transparent)]
    Resource(#[from] ResourceError),

    /// A contract type rejected a value.
    #[error(transparent)]
    Contract(#[from] ContractError),

    /// The descriptor ring rejected a reservation or a handle lookup.
    #[error(transparent)]
    Heap(#[from] HeapError),

    /// The descriptor layer rejected a write.
    #[error(transparent)]
    Descriptor(#[from] DescriptorError),

    /// `D3D12SerializeRootSignature` failed; `detail` is the serialiser's error blob.
    #[error("D3D12SerializeRootSignature failed: HRESULT 0x{hr:08X}{detail}")]
    RootSignatureSerialization {
        /// Raw HRESULT code.
        hr: Hr,
        /// Error blob text, prefixed with a newline when present (may be empty).
        detail: String,
    },

    /// `ID3D12Device::CreateRootSignature` failed.
    #[error("CreateRootSignature failed: HRESULT 0x{hr:08X} ({key})")]
    RootSignatureCreation {
        /// Raw HRESULT code.
        hr: Hr,
        /// Which plan was being created.
        key: String,
    },

    /// `ID3D12Device::CreateGraphicsPipelineState` failed for one variant.
    #[error("CreateGraphicsPipelineState({variant}) failed: HRESULT 0x{hr:08X} ({key})")]
    GraphicsPipelineState {
        /// `withDepth` or `withoutDepth`.
        variant: &'static str,
        /// Raw HRESULT code.
        hr: Hr,
        /// Pipeline identity digest (hex), for triage without pointers.
        key: String,
    },

    /// `ID3D12Device::CreateComputePipelineState` failed.
    #[error("CreateComputePipelineState failed: HRESULT 0x{hr:08X}")]
    ComputePipelineState {
        /// Raw HRESULT code.
        hr: Hr,
    },

    /// A shader bytecode blob was empty.
    #[error("pipeline {stage} bytecode is empty (shader compilation belongs to redstone-shaders)")]
    EmptyShaderBytecode {
        /// `vertex`, `pixel` or `compute`.
        stage: &'static str,
    },

    /// More colour targets than D3D12 can declare.
    #[error("{count} colour targets requested, D3D12 allows at most {max}")]
    TooManyColorTargets {
        /// Requested count.
        count: usize,
        /// [`MAX_RENDER_TARGETS`].
        max: usize,
    },

    /// A vertex element names a slot outside `0..16`.
    #[error("vertex element {index} uses input slot {slot}, outside 0..{max}")]
    VertexSlotOutOfRange {
        /// Element index.
        index: usize,
        /// Requested slot.
        slot: u32,
        /// [`MAX_VERTEX_SLOTS`].
        max: u32,
    },

    /// A vertex element format is not a valid input format.
    #[error("vertex element {index} uses format ordinal {ordinal}, which has no byte size")]
    VertexFormat {
        /// Element index.
        index: usize,
        /// `GpuFormat` ordinal.
        ordinal: u32,
    },

    /// The same shader register was bound twice in one table.
    #[error("{kind} register {register} is declared more than once")]
    DuplicateRegister {
        /// `SRV`, `UAV` or `CBV`.
        kind: &'static str,
        /// Shader register.
        register: u32,
    },

    /// A compute pipeline's binding table would be illegal.
    #[error("compute pipeline binding counts srv={srv} uav={uav} are out of range")]
    ComputeBindings {
        /// SRV count.
        srv: u32,
        /// UAV count.
        uav: u32,
    },

    /// The compute constant block exceeds the D3D12 64-DWORD budget.
    #[error("compute pipeline requests {dwords} root-constant DWORDs, limit is {limit}")]
    ComputeConstants {
        /// Requested DWORDs.
        dwords: u32,
        /// [`ROOT_CONSTANT_DWORD_LIMIT`].
        limit: u32,
    },

    /// The whole root signature exceeds the D3D12 64-DWORD budget.
    ///
    /// Constants, descriptor tables and root descriptors share one budget, so a plan whose
    /// constants alone fit can still be illegal. Returning this instead of the `E_INVALIDARG`
    /// propagates the reason: `CreateRootSignature` failures carry no message.
    #[error("root signature costs {dwords} DWORDs ({breakdown}), limit is {limit}")]
    RootSignatureBudget {
        /// Total cost in DWORDs.
        dwords: u32,
        /// Where the DWORDs go, e.g. `constants=64 tables=1 root_descriptors=0`.
        breakdown: String,
        /// [`ROOT_SIGNATURE_DWORD_LIMIT`].
        limit: u32,
    },

    /// A depth attachment format has no depth aspect.
    #[error("depth attachment format ordinal {ordinal} has no depth aspect")]
    DepthFormat {
        /// `GpuFormat` ordinal.
        ordinal: u32,
    },

    /// The pipeline has no root signature plan entry for a requested root parameter.
    #[error("root signature has no {0} root parameter")]
    MissingRootParameter(&'static str),
}

impl PipelineError {
    /// Whether the underlying failure is a removed/hung/reset device.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Gpu(error) => error.is_device_lost(),
            Self::Resource(error) => error.is_device_lost(),
            Self::Descriptor(error) => error.is_device_lost(),
            Self::RootSignatureCreation { hr, .. }
            | Self::GraphicsPipelineState { hr, .. }
            | Self::ComputePipelineState { hr, .. } => redstone_diag::dred::is_device_lost_hr(*hr),
            _ => false,
        }
    }
}

fn hr_text(hr: Hr) -> String {
    format!("0x{hr:08X}")
}

// ---------------------------------------------------------------------------
// Enum maps (oracle 3851-3922)
// ---------------------------------------------------------------------------

/// The client's `PrimitiveTopology` ordinals (`toTopologyType` / `toPrimitiveTopology`).
///
/// `QUADS` has no native D3D12 topology and falls back to a triangle list, exactly like the
/// oracle (3918).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimitiveTopology {
    /// `LINES` (ordinal 0) → `LINELIST`.
    Lines,
    /// `DEBUG_LINES` (ordinal 1) → `LINELIST`.
    DebugLines,
    /// `DEBUG_LINE_STRIP` (ordinal 2) → `LINESTRIP`.
    DebugLineStrip,
    /// `POINTS` (ordinal 3) → `POINTLIST`.
    Points,
    /// `TRIANGLES` (ordinal 4) → `TRIANGLELIST`.
    Triangles,
    /// `TRIANGLE_STRIP` (ordinal 5).
    TriangleStrip,
    /// `TRIANGLE_FAN` (ordinal 6).
    TriangleFan,
    /// `QUADS` (ordinal 7), unsupported: rendered as a triangle list.
    Quads,
}

impl PrimitiveTopology {
    /// Total number of client topology ordinals.
    pub const COUNT: i32 = 8;

    /// Decode the client ordinal; `None` when it is outside `0..8`.
    pub const fn from_ordinal(ordinal: i32) -> Option<Self> {
        match ordinal {
            0 => Some(Self::Lines),
            1 => Some(Self::DebugLines),
            2 => Some(Self::DebugLineStrip),
            3 => Some(Self::Points),
            4 => Some(Self::Triangles),
            5 => Some(Self::TriangleStrip),
            6 => Some(Self::TriangleFan),
            7 => Some(Self::Quads),
            _ => None,
        }
    }

    /// The client ordinal.
    pub const fn ordinal(self) -> i32 {
        match self {
            Self::Lines => 0,
            Self::DebugLines => 1,
            Self::DebugLineStrip => 2,
            Self::Points => 3,
            Self::Triangles => 4,
            Self::TriangleStrip => 5,
            Self::TriangleFan => 6,
            Self::Quads => 7,
        }
    }

    /// `D3D12_GRAPHICS_PIPELINE_STATE_DESC::PrimitiveTopologyType`.
    pub const fn topology_type(self) -> D3D12_PRIMITIVE_TOPOLOGY_TYPE {
        match self {
            Self::Lines | Self::DebugLines | Self::DebugLineStrip => {
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE
            }
            Self::Points => D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            Self::Triangles | Self::TriangleStrip | Self::TriangleFan | Self::Quads => {
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
            }
        }
    }

    /// The command-list topology `IASetPrimitiveTopology` must be given.
    ///
    /// D3D12 starts a list at `UNDEFINED`; without this call the GPU drops every primitive
    /// (the "clear colour only" black-screen incident, oracle 3908-3921).
    pub const fn d3d12(self) -> D3D_PRIMITIVE_TOPOLOGY {
        match self {
            Self::Lines | Self::DebugLines => D3D_PRIMITIVE_TOPOLOGY_LINELIST,
            Self::DebugLineStrip => D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
            Self::Points => D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
            Self::TriangleStrip => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            Self::TriangleFan => D3D_PRIMITIVE_TOPOLOGY_TRIANGLEFAN,
            Self::Triangles | Self::Quads => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
        }
    }
}

/// Client `BlendFactor` ordinal → `D3D12_BLEND` (`toD3d12BlendFactor`, 3851-3870).
///
/// `CONSTANT_ALPHA` and `CONSTANT_COLOR` both map to `BLEND_FACTOR`: D3D12 has a single blend
/// constant pair, so the alpha/colour distinction cannot be expressed and the oracle accepted
/// that.
pub const fn blend_factor(ordinal: u8) -> D3D12_BLEND {
    match ordinal {
        0 | 1 => D3D12_BLEND_BLEND_FACTOR,
        2 => D3D12_BLEND_DEST_ALPHA,
        3 => D3D12_BLEND_DEST_COLOR,
        4 => D3D12_BLEND_ONE,
        5 | 6 => D3D12_BLEND_INV_BLEND_FACTOR,
        7 => D3D12_BLEND_INV_DEST_ALPHA,
        8 => D3D12_BLEND_INV_DEST_COLOR,
        9 => D3D12_BLEND_INV_SRC_ALPHA,
        10 => D3D12_BLEND_INV_SRC_COLOR,
        11 => D3D12_BLEND_SRC_ALPHA,
        12 => D3D12_BLEND_SRC_ALPHA_SAT,
        13 => D3D12_BLEND_SRC_COLOR,
        14 => D3D12_BLEND_ZERO,
        _ => D3D12_BLEND_ONE,
    }
}

/// Client `BlendOp` ordinal → `D3D12_BLEND_OP` (`toD3d12BlendOp`, 3873-3882).
pub const fn blend_op(ordinal: u8) -> D3D12_BLEND_OP {
    match ordinal {
        0 => D3D12_BLEND_OP_ADD,
        1 => D3D12_BLEND_OP_SUBTRACT,
        2 => D3D12_BLEND_OP_REV_SUBTRACT,
        3 => D3D12_BLEND_OP_MIN,
        4 => D3D12_BLEND_OP_MAX,
        _ => D3D12_BLEND_OP_ADD,
    }
}

/// Client `CompareOp` ordinal → `D3D12_COMPARISON_FUNC` (`toD3d12Compare`, 3885-3897).
pub const fn comparison(ordinal: u8) -> D3D12_COMPARISON_FUNC {
    match ordinal {
        0 => D3D12_COMPARISON_FUNC_ALWAYS,
        1 => D3D12_COMPARISON_FUNC_LESS,
        2 => D3D12_COMPARISON_FUNC_LESS_EQUAL,
        3 => D3D12_COMPARISON_FUNC_EQUAL,
        4 => D3D12_COMPARISON_FUNC_NOT_EQUAL,
        5 => D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        6 => D3D12_COMPARISON_FUNC_GREATER,
        7 => D3D12_COMPARISON_FUNC_NEVER,
        _ => D3D12_COMPARISON_FUNC_ALWAYS,
    }
}

/// Whether D3D12 accepts `BlendEnable` on `format` (`isBlendableFormat`, 4020-4044).
///
/// Integer and 32-bit-float render targets cannot blend; a PSO that enables blending on one
/// returns `E_INVALIDARG`, which is why 26.4's OIT/depth-bounds pipelines failed to create.
pub const fn is_blendable_format(format: DXGI_FORMAT) -> bool {
    // The DXGI ordinal table, exactly the oracle's list: the 32-bit float colour formats plus
    // every integer format. Everything else (UNORM/SNORM/16F/sRGB) may blend.
    !matches!(
        format.0,
        // R32G32B32A32_FLOAT, R32G32B32A32_UINT, R32G32B32A32_SINT
        2 | 3 | 4
        // R32G32B32_FLOAT
        | 6
        // R16G16B16A16_UINT, R16G16B16A16_SINT
        | 12 | 14
        // R32G32_FLOAT, R32G32_UINT, R32G32_SINT
        | 16 | 17 | 18
        // R10G10B10A2_UINT
        | 25
        // R8G8B8A8_UINT, R8G8B8A8_SINT
        | 30 | 32
        // R16G16_UINT, R16G16_SINT
        | 36 | 38
        // R32_FLOAT, R32_UINT, R32_SINT
        | 41 | 42 | 43
        // R8G8_UINT, R8G8_SINT
        | 50 | 52
        // R16_UINT, R16_SINT
        | 57 | 59
        // R8_UINT, R8_SINT
        | 62 | 64
    )
}

/// Byte size of one texel of a non-block-compressed DXGI format, for vertex-input strides.
///
/// The client's vertex formats are the plain `R8..R32G32B32A32` families plus the depth
/// formats; block-compressed formats are never vertex input and return `None`.
pub const fn dxgi_texel_bytes(format: DXGI_FORMAT) -> Option<u32> {
    // `DXGI_FORMAT` groups each component layout into contiguous ordinals (typeless, float,
    // unorm, uint, snorm, sint), so a range match is the table. `CONTRACTS.md` §1 keeps the
    // size explicit: nothing derives a stride from a height or a name.
    match format.0 {
        2..=4 => Some(16),  // R32G32B32A32_{FLOAT,UINT,SINT}
        6..=8 => Some(12),  // R32G32B32_*
        10..=14 => Some(8), // R16G16B16A16_*
        16..=18 => Some(8), // R32G32_*
        24..=26 => Some(4), // R10G10B10A2_{UNORM,UINT}, R11G11B10_FLOAT
        28..=32 => Some(4), // R8G8B8A8_*
        34..=38 => Some(4), // R16G16_*
        40..=43 => Some(4), // D32_FLOAT / R32_*
        45 => Some(4),      // D24_UNORM_S8_UINT
        49..=52 => Some(2), // R8G8_*
        54..=59 => Some(2), // R16_*/D16_UNORM
        61..=65 => Some(1), // R8_*/A8_UNORM
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Captured CreateInfo
// ---------------------------------------------------------------------------

/// One render-target blend state (`PipelineDesc::ColorTarget`, oracle 625-632).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendState {
    /// Source colour factor ordinal.
    pub src_color: u8,
    /// Destination colour factor ordinal.
    pub dst_color: u8,
    /// Colour blend operation ordinal.
    pub color_op: u8,
    /// Source alpha factor ordinal.
    pub src_alpha: u8,
    /// Destination alpha factor ordinal.
    pub dst_alpha: u8,
    /// Alpha blend operation ordinal.
    pub alpha_op: u8,
}

impl BlendState {
    /// The client's additive alpha blend (`SRC_ALPHA`, `ONE_MINUS_SRC_ALPHA`, `ADD`).
    pub const ALPHA: Self = Self {
        src_color: 11,
        dst_color: 9,
        color_op: 0,
        src_alpha: 4,
        dst_alpha: 9,
        alpha_op: 0,
    };
}

/// One colour attachment of a captured `CreateInfo`.
///
/// `format: None` is the oracle's "unused slot" (`format < 0`, 4543): the PSO declares
/// `DXGI_FORMAT_UNKNOWN` there and `NumRenderTargets` stops at the last used slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorTargetDescription {
    /// Attachment format, or `None` for an unused slot.
    pub format: Option<GpuFormat>,
    /// `RenderTargetWriteMask`; the client's bit order is R=1 G=2 B=4 A=8, as in D3D12.
    pub write_mask: u8,
    /// Blend state, or `None` when blending is disabled.
    pub blend: Option<BlendState>,
}

impl ColorTargetDescription {
    /// A write-only attachment with no blending (the common opaque case).
    pub const fn opaque(format: GpuFormat) -> Self {
        Self {
            format: Some(format),
            write_mask: 0x0F,
            blend: None,
        }
    }

    /// A blended attachment.
    pub const fn blended(format: GpuFormat, blend: BlendState) -> Self {
        Self {
            format: Some(format),
            write_mask: 0x0F,
            blend: Some(blend),
        }
    }
}

/// One vertex-input element of a captured `CreateInfo`.
///
/// There is deliberately **no `stride` field**: the client's `getVertexSize()` was wrong and
/// the oracle overrides it from the element formats (`PORTING-MANIFEST-core.md` §4). The
/// stride is [`GraphicsPipeline::vertex_stride`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VertexElement {
    /// Shader location (`D3D11_INPUT_ELEMENT_DESC` semantic index when no name is given).
    pub location: u32,
    /// Input slot.
    pub binding: u32,
    /// Element format.
    pub format: GpuFormat,
    /// `AlignedByteOffset`.
    pub offset: u32,
    /// `InstanceDataStepRate`; `0` means per-vertex data.
    pub step_rate: u32,
    /// HLSL semantic name such as `POSITION` or `TEXCOORD0`; `None` falls back to
    /// `TEXCOORD<location>`.
    pub semantic: Option<String>,
}

impl VertexElement {
    /// A per-vertex element with an explicit semantic.
    pub fn new(
        location: u32,
        binding: u32,
        format: GpuFormat,
        offset: u32,
        semantic: impl Into<String>,
    ) -> Self {
        Self {
            location,
            binding,
            format,
            offset,
            step_rate: 0,
            semantic: Some(semantic.into()),
        }
    }

    /// A per-vertex element without a semantic name (the oracle's `TEXCOORD<location>` fallback).
    pub const fn positional(location: u32, binding: u32, format: GpuFormat, offset: u32) -> Self {
        Self {
            location,
            binding,
            format,
            offset,
            step_rate: 0,
            semantic: None,
        }
    }

    /// The `(SemanticName, SemanticIndex)` pair D3D12 wants.
    ///
    /// D3D12 requires the numeric suffix to live in `SemanticIndex`, not in the name
    /// (`POSITION0` is illegal; `POSITION` + index 0 is correct), so the name is split here
    /// once (oracle 4337-4359).
    pub fn semantic_split(&self) -> (String, u32) {
        match self.semantic.as_deref() {
            None => ("TEXCOORD".to_owned(), self.location),
            Some(name) => {
                let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
                if trimmed.is_empty() {
                    // A name made only of digits carries no semantic text; keep the fallback.
                    return ("TEXCOORD".to_owned(), self.location);
                }
                let index = name[trimmed.len()..].parse::<u32>().unwrap_or(0);
                (trimmed.to_owned(), index)
            }
        }
    }

    /// Bytes this element occupies, from its DXGI vertex format.
    pub fn byte_size(&self) -> Result<u32, PipelineError> {
        let format = self.format.vertex_format()?;
        dxgi_texel_bytes(format).ok_or(PipelineError::VertexFormat {
            index: 0,
            ordinal: self.format.ordinal(),
        })
    }
}

/// The corrected per-slot vertex stride, from the input layout (oracle 4412-4480).
///
/// The oracle derives one stride (`max(offset + element size)`) and assigns it to every slot
/// that appears in the layout. That is exactly right for the interleaved single-slot layouts
/// the client uses and is preserved so a two-slot layout keeps the oracle's behaviour.
pub fn corrected_vertex_strides(
    elements: &[VertexElement],
) -> Result<HashMap<u32, u32>, PipelineError> {
    let mut stride = 0u32;
    for (index, element) in elements.iter().enumerate() {
        if element.binding >= MAX_VERTEX_SLOTS {
            return Err(PipelineError::VertexSlotOutOfRange {
                index,
                slot: element.binding,
                max: MAX_VERTEX_SLOTS,
            });
        }
        let size = element.byte_size().map_err(|error| match error {
            PipelineError::VertexFormat { ordinal, .. } => {
                PipelineError::VertexFormat { index, ordinal }
            }
            other => other,
        })?;
        let end = element
            .offset
            .checked_add(size)
            .ok_or(PipelineError::VertexFormat {
                index,
                ordinal: element.format.ordinal(),
            })?;
        stride = stride.max(end);
    }
    let mut strides = HashMap::new();
    for element in elements {
        strides.insert(element.binding, stride);
    }
    Ok(strides)
}

/// The static-sampler preset a binding kind selects (oracle 4146-4174).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticSamplerPreset {
    /// `MIN_MAG_MIP_POINT` + `WRAP` (texture type 1: the vanilla path).
    PointWrap,
    /// `MIN_MAG_MIP_LINEAR` + `CLAMP` (sample-image type 3: post-process input).
    LinearClamp,
    /// `MIN_MAG_POINT_MIP_LINEAR` + `CLAMP` (voxel LOD type 4).
    PointMipLinearClamp,
    /// `MIN_MAG_MIP_LINEAR` + `WRAP` (3D noise type 7).
    LinearWrap,
}

impl StaticSamplerPreset {
    /// The `D3D12_STATIC_SAMPLER_DESC` for `register`.
    pub fn to_d3d12(self, register: u32) -> D3D12_STATIC_SAMPLER_DESC {
        let (filter, address) = match self {
            Self::PointWrap => (
                D3D12_FILTER_MIN_MAG_MIP_POINT,
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            ),
            Self::LinearClamp => (
                D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ),
            Self::PointMipLinearClamp => (
                D3D12_FILTER_MIN_MAG_POINT_MIP_LINEAR,
                D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ),
            Self::LinearWrap => (
                D3D12_FILTER_MIN_MAG_MIP_LINEAR,
                D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            ),
        };
        D3D12_STATIC_SAMPLER_DESC {
            Filter: filter,
            AddressU: address,
            AddressV: address,
            AddressW: address,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
            MinLOD: 0.0,
            // `D3D12_FLOAT32_MAX`.
            MaxLOD: f32::MAX,
            ShaderRegister: register,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }
    }
}

/// What a captured `CreateInfo` binding does (`PipelineDesc::Binding::type`, oracle 638-643).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingKind {
    /// `0`: constant buffer, bound as a root CBV (`SetGraphicsRootConstantBufferView`).
    ConstantBuffer,
    /// `1`: texture SRV with a `POINT`/`WRAP` static sampler.
    Texture,
    /// `2`: texel-buffer SRV (`Buffer<float4>`); the texel format comes from the draw binding.
    TexelBuffer,
    /// `3`: texture SRV with a `LINEAR`/`CLAMP` static sampler (post-process input).
    SampledImage,
    /// `4`: texture SRV with `MIN_MAG_POINT_MIP_LINEAR`/`CLAMP` (voxel LOD).
    VoxelLod,
    /// `5`: structured-buffer UAV.
    StorageBuffer,
    /// `6`: structured-buffer SRV.
    BufferView,
    /// `7`: texture SRV with a `LINEAR`/`WRAP` static sampler (3D noise volume).
    Noise3d,
}

impl BindingKind {
    /// Decode the client's binding-type ordinal.
    pub const fn from_ordinal(ordinal: u8) -> Option<Self> {
        match ordinal {
            0 => Some(Self::ConstantBuffer),
            1 => Some(Self::Texture),
            2 => Some(Self::TexelBuffer),
            3 => Some(Self::SampledImage),
            4 => Some(Self::VoxelLod),
            5 => Some(Self::StorageBuffer),
            6 => Some(Self::BufferView),
            7 => Some(Self::Noise3d),
            _ => None,
        }
    }

    /// The client ordinal.
    pub const fn ordinal(self) -> u8 {
        match self {
            Self::ConstantBuffer => 0,
            Self::Texture => 1,
            Self::TexelBuffer => 2,
            Self::SampledImage => 3,
            Self::VoxelLod => 4,
            Self::StorageBuffer => 5,
            Self::BufferView => 6,
            Self::Noise3d => 7,
        }
    }

    /// Whether this binding is the root CBV class.
    pub const fn is_constant_buffer(self) -> bool {
        matches!(self, Self::ConstantBuffer)
    }

    /// Whether this binding is a UAV.
    pub const fn is_uav(self) -> bool {
        matches!(self, Self::StorageBuffer)
    }

    /// Whether this binding is an SRV (texture or buffer).
    pub const fn is_srv(self) -> bool {
        !self.is_constant_buffer() && !self.is_uav()
    }

    /// Whether the SRV is a buffer view whose format/stride comes from the draw binding.
    pub const fn is_buffer_view(self) -> bool {
        matches!(self, Self::TexelBuffer | Self::BufferView)
    }

    /// Whether the SRV is a texel (typed) buffer.
    pub const fn is_texel_buffer(self) -> bool {
        matches!(self, Self::TexelBuffer)
    }

    /// The static sampler this binding kind declares, if any.
    pub const fn static_sampler(self) -> Option<StaticSamplerPreset> {
        match self {
            Self::Texture => Some(StaticSamplerPreset::PointWrap),
            Self::SampledImage => Some(StaticSamplerPreset::LinearClamp),
            Self::VoxelLod => Some(StaticSamplerPreset::PointMipLinearClamp),
            Self::Noise3d => Some(StaticSamplerPreset::LinearWrap),
            Self::ConstantBuffer | Self::TexelBuffer | Self::StorageBuffer | Self::BufferView => {
                None
            }
        }
    }

    /// The binding *class* a draw-time [`DrawBinding`] must match.
    pub const fn class(self) -> BindingClass {
        match self {
            Self::ConstantBuffer => BindingClass::ConstantBuffer,
            Self::Texture | Self::SampledImage | Self::VoxelLod | Self::Noise3d => {
                BindingClass::Texture
            }
            Self::TexelBuffer => BindingClass::TexelBuffer,
            Self::BufferView => BindingClass::StructuredBuffer,
            Self::StorageBuffer => BindingClass::StorageBuffer,
        }
    }
}

/// The descriptor class one draw binding fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindingClass {
    /// Root CBV.
    ConstantBuffer,
    /// Texture SRV copied from a `TextureView`.
    Texture,
    /// Texel-buffer SRV.
    TexelBuffer,
    /// Structured-buffer SRV.
    StructuredBuffer,
    /// Structured-buffer UAV.
    StorageBuffer,
}

/// One shader binding declared by a captured `CreateInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShaderBinding {
    /// What the binding is.
    pub kind: BindingKind,
    /// Shader register (`bN`/`tN`/`uN`).
    pub register: u32,
}

impl ShaderBinding {
    /// A binding of `kind` at `register`.
    pub const fn new(kind: BindingKind, register: u32) -> Self {
        Self { kind, register }
    }
}

/// The renderer's depth convention: reversed-Z, `GREATER_EQUAL`, far plane cleared to `0`.
///
/// `PORTING-MANIFEST-core.md` §4 requires one named convention referenced by both the PSO and
/// the clear path, so no public signature takes a bare depth `f32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepthConvention;

impl DepthConvention {
    /// The only convention the product ships.
    pub const REVERSED_Z: Self = Self;

    /// The clear hint for a reversed-Z depth attachment (depth `0.0`, stencil `0`).
    pub const CLEAR: ClearHint = ClearHint::REVERSED_Z_FAR;

    /// The client `CompareOp` ordinal for `GREATER_THAN_OR_EQUAL`.
    pub const COMPARE_ORDINAL: u8 = 5;

    /// The D3D12 comparison function.
    pub const fn compare(self) -> D3D12_COMPARISON_FUNC {
        comparison(Self::COMPARE_ORDINAL)
    }

    /// A depth state that follows the convention.
    pub const fn state(self, format: GpuFormat, write: bool) -> DepthState {
        DepthState {
            format,
            write,
            compare: Self::COMPARE_ORDINAL,
        }
    }
}

/// Depth attachment state of a captured `CreateInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DepthState {
    /// Depth attachment format.
    pub format: GpuFormat,
    /// Whether depth writes are enabled.
    pub write: bool,
    /// Client `CompareOp` ordinal.
    pub compare: u8,
}

// ---------------------------------------------------------------------------
// Pipeline description
// ---------------------------------------------------------------------------

/// Rasterizer fill mode (the client's `PolygonMode.FILL` / `PolygonMode.WIREFRAME`).
///
/// The frozen oracle maps `polygonMode == 1` to `D3D12_FILL_MODE_WIREFRAME` and every other
/// value to `D3D12_FILL_MODE_SOLID` (`dx12_device.cpp:4570`); the ABI only ever sends the two
/// legal `PolygonMode` ordinals (`Dx12Device.buildNativeDesc`), so this type has exactly two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FillMode {
    /// `PolygonMode.FILL` (ordinal 0).
    #[default]
    Solid,
    /// `PolygonMode.WIREFRAME` (ordinal 1).
    Wireframe,
}

impl FillMode {
    /// Number of legal client `PolygonMode` ordinals.
    pub const COUNT: i32 = 2;

    /// Decode the client `PolygonMode` ordinal; `None` outside `0..2`.
    pub const fn from_ordinal(ordinal: i32) -> Option<Self> {
        match ordinal {
            0 => Some(Self::Solid),
            1 => Some(Self::Wireframe),
            _ => None,
        }
    }

    /// The client ordinal.
    pub const fn ordinal(self) -> i32 {
        match self {
            Self::Solid => 0,
            Self::Wireframe => 1,
        }
    }

    /// `D3D12_RASTERIZER_DESC::FillMode` (oracle 4570).
    pub const fn d3d12(self) -> D3D12_FILL_MODE {
        match self {
            Self::Solid => D3D12_FILL_MODE_SOLID,
            Self::Wireframe => D3D12_FILL_MODE_WIREFRAME,
        }
    }
}

/// Back-face culling (`RenderPipeline.isCull()` / the ABI's `cullEnabled`).
///
/// The oracle maps the flag directly: `cullEnabled = true` → `D3D12_CULL_MODE_BACK`,
/// `false` → `D3D12_CULL_MODE_NONE` (`dx12_device.cpp:4571`). Front-face culling is not
/// expressible in the client descriptor and is not offered here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CullMode {
    /// `cullEnabled = false`: draw both windings.
    None,
    /// `cullEnabled = true`: drop back faces.
    #[default]
    Back,
}

impl CullMode {
    /// The mode a `cullEnabled` flag selects (oracle 4571).
    pub const fn from_enabled(enabled: bool) -> Self {
        if enabled { Self::Back } else { Self::None }
    }

    /// Whether back faces are culled.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Back)
    }

    /// `D3D12_RASTERIZER_DESC::CullMode`.
    pub const fn d3d12(self) -> D3D12_CULL_MODE {
        match self {
            Self::None => D3D12_CULL_MODE_NONE,
            Self::Back => D3D12_CULL_MODE_BACK,
        }
    }
}

/// The rasterizer half of a captured `CreateInfo`.
///
/// **Default:** solid fill, back-face culling, counter-clockwise front faces — exactly the
/// `D3D12_RASTERIZER_DESC` this layer hard-coded before the type existed (and the oracle's for
/// every `cullEnabled = true` pipeline). A descriptor that never calls
/// [`GraphicsPipelineDesc::with_rasterizer`] therefore keeps its old PSO. The identity digest
/// now hashes the field, so its *value* moves, but identity semantics (same content → same
/// pipeline, a name never splits an entry) are unchanged.
///
/// The ABI's `cullEnabled` / `polygonMode` map through [`CullMode::from_enabled`] and
/// [`FillMode::from_ordinal`]; the JNI-BRIDGE §7.2 gap 1 (parsed-but-ignored rasterizer state)
/// is closed by this type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RasterizerState {
    /// Fill mode (`PolygonMode`).
    pub fill: FillMode,
    /// Cull mode (`cullEnabled`).
    pub cull: CullMode,
    /// `FrontCounterClockwise`.
    pub front_counter_clockwise: bool,
}

impl RasterizerState {
    /// The pre-rasterizer-state W2 PSO: solid, cull back, counter-clockwise front faces.
    pub const DEFAULT: Self = Self {
        fill: FillMode::Solid,
        cull: CullMode::Back,
        front_counter_clockwise: true,
    };

    /// The `D3D12_RASTERIZER_DESC` this state produces (oracle 4569-4581).
    ///
    /// Every other field is the oracle's constant: depth bias 0, clipping on, multisample and
    /// antialiased lines off, no forced samples, conservative rasterization off.
    pub fn to_d3d12(self) -> D3D12_RASTERIZER_DESC {
        D3D12_RASTERIZER_DESC {
            FillMode: self.fill.d3d12(),
            CullMode: self.cull.d3d12(),
            FrontCounterClockwise: self.front_counter_clockwise.into(),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: true.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
            ForcedSampleCount: 0,
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
        }
    }
}

impl Default for RasterizerState {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The captured `CreateInfo` this module builds a pipeline from.
///
/// The descriptor is the cache identity: [`PipelineKey`] is a digest of every field except
/// [`Self::name`], and a cache hit re-compares the whole descriptor, so two `CreateInfo`s
/// that differ in anything that reaches the PSO cannot share one.
#[derive(Debug, Clone)]
pub struct GraphicsPipelineDesc {
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    color_targets: Vec<ColorTargetDescription>,
    depth: Option<DepthState>,
    topology: PrimitiveTopology,
    rasterizer: RasterizerState,
    vertex_elements: Vec<VertexElement>,
    bindings: Vec<ShaderBinding>,
    extra_srv_registers: Vec<u32>,
    extra_uav_registers: Vec<u32>,
    name: Option<String>,
}

/// Identity equality: every field that reaches the PSO, and **not** the diagnostic name.
///
/// This is the comparison that makes [`IdentityCache`] a `CreateInfo`-identity cache: two
/// `CreateInfo`s that differ only by name are the same pipeline, which is exactly what the
/// client-side cache does at `RenderPipeline` identity level. Deriving `PartialEq` instead
/// would compare the name and silently create the second PSO the incident was about.
impl PartialEq for GraphicsPipelineDesc {
    fn eq(&self, other: &Self) -> bool {
        self.vs_bytecode == other.vs_bytecode
            && self.ps_bytecode == other.ps_bytecode
            && self.color_targets == other.color_targets
            && self.depth == other.depth
            && self.topology == other.topology
            && self.rasterizer == other.rasterizer
            && self.vertex_elements == other.vertex_elements
            && self.bindings == other.bindings
            && self.extra_srv_registers == other.extra_srv_registers
            && self.extra_uav_registers == other.extra_uav_registers
    }
}

impl Eq for GraphicsPipelineDesc {}

impl GraphicsPipelineDesc {
    /// A pipeline with the default state: a triangle list, no attachments and no bindings.
    pub fn new(vs_bytecode: Vec<u8>, ps_bytecode: Vec<u8>) -> Self {
        Self {
            vs_bytecode,
            ps_bytecode,
            color_targets: Vec::new(),
            depth: None,
            topology: PrimitiveTopology::Triangles,
            rasterizer: RasterizerState::DEFAULT,
            vertex_elements: Vec::new(),
            bindings: Vec::new(),
            extra_srv_registers: Vec::new(),
            extra_uav_registers: Vec::new(),
            name: None,
        }
    }

    /// Replace the colour attachments.
    pub fn with_color_targets(mut self, targets: Vec<ColorTargetDescription>) -> Self {
        self.color_targets = targets;
        self
    }

    /// Add a depth attachment state.
    pub fn with_depth(mut self, depth: DepthState) -> Self {
        self.depth = Some(depth);
        self
    }

    /// Replace the primitive topology.
    pub fn with_topology(mut self, topology: PrimitiveTopology) -> Self {
        self.topology = topology;
        self
    }

    /// Replace the rasterizer state.
    ///
    /// [`RasterizerState::DEFAULT`] is what a descriptor starts with, so only a pipeline that
    /// needs `cull = false` or `fill = Wireframe` has to call this.
    pub fn with_rasterizer(mut self, rasterizer: RasterizerState) -> Self {
        self.rasterizer = rasterizer;
        self
    }

    /// Replace the vertex input layout.
    pub fn with_vertex_elements(mut self, elements: Vec<VertexElement>) -> Self {
        self.vertex_elements = elements;
        self
    }

    /// Replace the shader binding table.
    pub fn with_bindings(mut self, bindings: Vec<ShaderBinding>) -> Self {
        self.bindings = bindings;
        self
    }

    /// Add the reflected SRV/UAV registers the binding table does not declare (ERROR 690 pair).
    pub fn with_extra_registers(mut self, srv: Vec<u32>, uav: Vec<u32>) -> Self {
        self.extra_srv_registers = srv;
        self.extra_uav_registers = uav;
        self
    }

    /// Attach a diagnostic name.
    ///
    /// The name is **not** part of the pipeline identity: two descriptors that differ only by
    /// name resolve to the same cached pipeline.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Vertex bytecode.
    pub fn vs_bytecode(&self) -> &[u8] {
        &self.vs_bytecode
    }

    /// Pixel bytecode.
    pub fn ps_bytecode(&self) -> &[u8] {
        &self.ps_bytecode
    }

    /// Colour attachments, in slot order.
    pub fn color_targets(&self) -> &[ColorTargetDescription] {
        &self.color_targets
    }

    /// Depth state, when the pipeline declares one.
    pub const fn depth(&self) -> Option<DepthState> {
        self.depth
    }

    /// Primitive topology.
    pub const fn topology(&self) -> PrimitiveTopology {
        self.topology
    }

    /// Rasterizer state (fill mode, cull mode, front-face winding).
    pub const fn rasterizer(&self) -> RasterizerState {
        self.rasterizer
    }

    /// Vertex input layout.
    pub fn vertex_elements(&self) -> &[VertexElement] {
        &self.vertex_elements
    }

    /// Shader binding table.
    pub fn bindings(&self) -> &[ShaderBinding] {
        &self.bindings
    }

    /// Reflected SRV registers appended to the SRV table.
    pub fn extra_srv_registers(&self) -> &[u32] {
        &self.extra_srv_registers
    }

    /// Reflected UAV registers appended to the UAV table.
    pub fn extra_uav_registers(&self) -> &[u32] {
        &self.extra_uav_registers
    }

    /// The diagnostic name, never an identity.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Number of used colour slots (`NumRenderTargets`).
    pub fn render_target_count(&self) -> u32 {
        let mut count = 0;
        for (index, target) in self.color_targets.iter().enumerate() {
            if target.format.is_some() {
                count = index as u32 + 1;
            }
        }
        count
    }

    /// Validate the descriptor before any D3D12 call.
    pub fn validate(&self) -> Result<(), PipelineError> {
        if self.vs_bytecode.is_empty() {
            return Err(PipelineError::EmptyShaderBytecode { stage: "vertex" });
        }
        if self.ps_bytecode.is_empty() {
            return Err(PipelineError::EmptyShaderBytecode { stage: "pixel" });
        }
        if self.color_targets.len() > MAX_RENDER_TARGETS {
            return Err(PipelineError::TooManyColorTargets {
                count: self.color_targets.len(),
                max: MAX_RENDER_TARGETS,
            });
        }
        if let Some(depth) = self.depth {
            if !depth.format.has_depth_aspect() {
                return Err(PipelineError::DepthFormat {
                    ordinal: depth.format.ordinal(),
                });
            }
        }
        corrected_vertex_strides(&self.vertex_elements)?;
        self.root_signature_plan()?;
        Ok(())
    }

    /// The root signature plan this descriptor needs.
    pub fn root_signature_plan(&self) -> Result<RootSignaturePlan, PipelineError> {
        RootSignaturePlan::graphics(
            &self.bindings,
            &self.extra_srv_registers,
            &self.extra_uav_registers,
        )
    }
}

// ---------------------------------------------------------------------------
// Root signature plans
// ---------------------------------------------------------------------------

/// The parameter plan of a graphics root signature.
///
/// `[0..cbv)` are CBV root descriptors (b0.. dense, in binding order), then one SRV
/// descriptor table, then one UAV descriptor table — the oracle's layout (4102-4312). Each
/// table entry is a one-descriptor range in binding order with
/// `OffsetInDescriptorsFromTableStart = APPEND`, so table slot `i` is the `i`-th declared SRV
/// (and the reflected NULL tail is exactly the extra registers appended after them).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RootSignaturePlan {
    cbv_registers: Vec<u32>,
    srv_registers: Vec<u32>,
    uav_registers: Vec<u32>,
    static_samplers: Vec<(u32, StaticSamplerPreset)>,
}

impl RootSignaturePlan {
    /// Build the plan from a binding table plus the reflected extra registers.
    pub fn graphics(
        bindings: &[ShaderBinding],
        extra_srv: &[u32],
        extra_uav: &[u32],
    ) -> Result<Self, PipelineError> {
        let mut cbv_registers = Vec::new();
        let mut srv_registers = Vec::new();
        let mut uav_registers = Vec::new();
        let mut static_samplers = Vec::new();
        for binding in bindings {
            if binding.kind.is_constant_buffer() {
                if cbv_registers.contains(&binding.register) {
                    return Err(PipelineError::DuplicateRegister {
                        kind: "CBV",
                        register: binding.register,
                    });
                }
                cbv_registers.push(binding.register);
            } else if binding.kind.is_uav() {
                if uav_registers.contains(&binding.register) {
                    return Err(PipelineError::DuplicateRegister {
                        kind: "UAV",
                        register: binding.register,
                    });
                }
                uav_registers.push(binding.register);
            } else {
                if srv_registers.contains(&binding.register) {
                    return Err(PipelineError::DuplicateRegister {
                        kind: "SRV",
                        register: binding.register,
                    });
                }
                srv_registers.push(binding.register);
                if let Some(preset) = binding.kind.static_sampler() {
                    static_samplers.push((binding.register, preset));
                }
            }
        }
        for register in extra_srv {
            if srv_registers.contains(register) {
                return Err(PipelineError::DuplicateRegister {
                    kind: "SRV",
                    register: *register,
                });
            }
            srv_registers.push(*register);
        }
        for register in extra_uav {
            if uav_registers.contains(register) {
                return Err(PipelineError::DuplicateRegister {
                    kind: "UAV",
                    register: *register,
                });
            }
            uav_registers.push(*register);
        }
        // The graphics plan spends 2 DWORDs per root CBV descriptor and 1 per descriptor table;
        // there are no root constants here. Over budget is `E_INVALIDARG` at create time.
        let tables = u32::from(!srv_registers.is_empty()) + u32::from(!uav_registers.is_empty());
        let cost = root_signature_cost(0, tables, cbv_registers.len() as u32);
        if cost > ROOT_SIGNATURE_DWORD_LIMIT {
            return Err(PipelineError::RootSignatureBudget {
                dwords: cost,
                breakdown: format!(
                    "constants=0 tables={tables} root_descriptors={}",
                    cbv_registers.len()
                ),
                limit: ROOT_SIGNATURE_DWORD_LIMIT,
            });
        }
        Ok(Self {
            cbv_registers,
            srv_registers,
            uav_registers,
            static_samplers,
        })
    }

    /// CBV registers, in root-parameter order.
    pub fn cbv_registers(&self) -> &[u32] {
        &self.cbv_registers
    }

    /// SRV registers, in table order (declared then reflected extras).
    pub fn srv_registers(&self) -> &[u32] {
        &self.srv_registers
    }

    /// UAV registers, in table order (declared then reflected extras).
    pub fn uav_registers(&self) -> &[u32] {
        &self.uav_registers
    }

    /// Static samplers as `(register, preset)`.
    pub fn static_samplers(&self) -> &[(u32, StaticSamplerPreset)] {
        &self.static_samplers
    }

    /// Number of root CBV parameters.
    pub fn cbv_count(&self) -> u32 {
        self.cbv_registers.len() as u32
    }

    /// Total SRV descriptors the SRV table declares (real + reflected NULL tail).
    pub fn srv_count(&self) -> u32 {
        self.srv_registers.len() as u32
    }

    /// Total UAV descriptors the UAV table declares.
    pub fn uav_count(&self) -> u32 {
        self.uav_registers.len() as u32
    }

    /// The root signature layout (`None` tables are omitted exactly like the oracle).
    pub fn layout(&self) -> RootLayout {
        let cbv_count = self.cbv_count();
        let srv_table = (!self.srv_registers.is_empty()).then_some(cbv_count);
        let uav_table =
            (!self.uav_registers.is_empty()).then(|| cbv_count + u32::from(srv_table.is_some()));
        RootLayout {
            cbv_count,
            srv_table,
            uav_table,
            root_constants: None,
        }
    }
}

/// The parameter plan of a compute root signature (oracle 4911-4973).
///
/// `[0]` is the `b0` 32-bit constant block when `const_count > 0`, then one merged SRV/UAV
/// descriptor table. The constant block goes through [`RootConstantLayout`], so the 64-DWORD
/// budget is enforced before `CreateRootSignature` can fail with an unlabelled
/// `E_INVALIDARG`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ComputeRootPlan {
    srv_count: u32,
    uav_count: u32,
    const_count: u32,
}

impl ComputeRootPlan {
    /// The largest `srv + uav` the oracle accepted (`createComputePipeline`, 4915).
    pub const MAX_BINDINGS: u32 = 60;

    /// Validate and build a compute plan.
    pub fn new(srv_count: u32, uav_count: u32, const_count: u32) -> Result<Self, PipelineError> {
        let total = srv_count.saturating_add(uav_count);
        if total > Self::MAX_BINDINGS {
            return Err(PipelineError::ComputeBindings {
                srv: srv_count,
                uav: uav_count,
            });
        }
        let const_layout =
            RootConstantLayout::new(const_count).map_err(|_| PipelineError::ComputeConstants {
                dwords: const_count,
                limit: ROOT_CONSTANT_DWORD_LIMIT,
            })?;
        // The constants and the merged SRV/UAV table share one 64-DWORD budget. The plan used to
        // accept `consts=64` regardless of the table and then fail inside `CreateRootSignature`
        // with an unlabelled `E_INVALIDARG` (GPU run `RUN-20261214-141420-d69ea3`).
        let tables = u32::from(srv_count.saturating_add(uav_count) > 0);
        let cost = root_signature_cost(const_layout.dword_count(), tables, 0);
        if cost > ROOT_SIGNATURE_DWORD_LIMIT {
            return Err(PipelineError::RootSignatureBudget {
                dwords: cost,
                breakdown: format!(
                    "constants={} tables={tables} root_descriptors=0",
                    const_layout.dword_count()
                ),
                limit: ROOT_SIGNATURE_DWORD_LIMIT,
            });
        }
        Ok(Self {
            srv_count,
            uav_count,
            const_count: const_layout.dword_count(),
        })
    }

    /// SRV count.
    pub const fn srv_count(self) -> u32 {
        self.srv_count
    }

    /// UAV count.
    pub const fn uav_count(self) -> u32 {
        self.uav_count
    }

    /// Root-constant DWORD count.
    pub const fn const_count(self) -> u32 {
        self.const_count
    }

    /// Whether the plan declares a `b0` constant block.
    pub const fn has_constants(self) -> bool {
        self.const_count > 0
    }

    /// Descriptors per binding slot (`srv + uav`).
    pub const fn descriptors_per_slot(self) -> u32 {
        self.srv_count + self.uav_count
    }

    /// Root signature layout.
    pub fn layout(self) -> RootLayout {
        let has_constants = self.has_constants();
        let root_constants = has_constants.then_some(0);
        let table = (self.descriptors_per_slot() > 0).then(|| u32::from(has_constants));
        RootLayout {
            cbv_count: 0,
            srv_table: table,
            uav_table: None,
            root_constants,
        }
    }
}

/// The root-parameter indices a pipeline's command recording needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RootLayout {
    /// Number of root CBV parameters (graphics only).
    pub cbv_count: u32,
    /// Root parameter index of the SRV descriptor table.
    pub srv_table: Option<u32>,
    /// Root parameter index of the UAV descriptor table.
    pub uav_table: Option<u32>,
    /// Root parameter index of the `b0` 32-bit constant block.
    pub root_constants: Option<u32>,
}

/// A cache key for [`RootSignatureCache`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RootSignatureKey {
    /// A graphics plan.
    Graphics(RootSignaturePlan),
    /// A compute plan.
    Compute(ComputeRootPlan),
}

/// A created `ID3D12RootSignature` plus the layout its consumers index by.
#[derive(Debug)]
pub struct RootSignature {
    raw: ID3D12RootSignature,
    layout: RootLayout,
    key: RootSignatureKey,
}

impl RootSignature {
    /// The raw signature, for `SetGraphicsRootSignature`/`SetComputeRootSignature`.
    pub fn raw(&self) -> &ID3D12RootSignature {
        &self.raw
    }

    /// The root parameter layout.
    pub const fn layout(&self) -> RootLayout {
        self.layout
    }

    /// The cache key this signature was created from.
    pub fn key(&self) -> &RootSignatureKey {
        &self.key
    }

    /// Create a graphics root signature from `plan`.
    pub fn create_graphics(
        device: &Device,
        plan: &RootSignaturePlan,
    ) -> Result<Self, PipelineError> {
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> =
            Vec::with_capacity(plan.cbv_registers.len() + usize::from(plan.srv_count() > 0) + 1);
        for register in &plan.cbv_registers {
            parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: *register,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        // The ranges must outlive the desc pointer, so they are built before the parameters
        // that point at them (the oracle's "srvRanges must be full before data()" rule, 4276).
        let srv_ranges: Vec<D3D12_DESCRIPTOR_RANGE> =
            descriptor_ranges(&plan.srv_registers, D3D12_DESCRIPTOR_RANGE_TYPE_SRV);
        let uav_ranges: Vec<D3D12_DESCRIPTOR_RANGE> =
            descriptor_ranges(&plan.uav_registers, D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
        if !srv_ranges.is_empty() {
            parameters.push(descriptor_table_parameter(
                srv_ranges.len(),
                srv_ranges.as_ptr(),
            ));
        }
        if !uav_ranges.is_empty() {
            parameters.push(descriptor_table_parameter(
                uav_ranges.len(),
                uav_ranges.as_ptr(),
            ));
        }
        let static_samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = plan
            .static_samplers
            .iter()
            .map(|(register, preset)| preset.to_d3d12(*register))
            .collect();
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: static_samplers.len() as u32,
            pStaticSamplers: static_samplers.as_ptr(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let layout = plan.layout();
        let raw = create_root_signature(device, &desc, &RootSignatureKey::Graphics(plan.clone()))?;
        // `srv_ranges`/`uav_ranges`/`parameters` are still alive here: `desc` points into them
        // and `create_root_signature` returned before they go out of scope.
        Ok(Self {
            raw,
            layout,
            key: RootSignatureKey::Graphics(plan.clone()),
        })
    }

    /// Create a compute root signature from `plan`.
    pub fn create_compute(device: &Device, plan: ComputeRootPlan) -> Result<Self, PipelineError> {
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::with_capacity(2);
        if plan.has_constants() {
            parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: plan.const_count(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        let mut ranges: Vec<D3D12_DESCRIPTOR_RANGE> = Vec::with_capacity(2);
        if plan.srv_count > 0 {
            ranges.push(D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: plan.srv_count,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            });
        }
        if plan.uav_count > 0 {
            ranges.push(D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: plan.uav_count,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: plan.srv_count,
            });
        }
        if !ranges.is_empty() {
            parameters.push(descriptor_table_parameter(ranges.len(), ranges.as_ptr()));
        }
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let layout = plan.layout();
        let raw = create_root_signature(device, &desc, &RootSignatureKey::Compute(plan))?;
        // `ranges`/`parameters` outlive the serialisation call above; `desc` points into them.
        Ok(Self {
            raw,
            layout,
            key: RootSignatureKey::Compute(plan),
        })
    }
}

fn descriptor_ranges(
    registers: &[u32],
    kind: D3D12_DESCRIPTOR_RANGE_TYPE,
) -> Vec<D3D12_DESCRIPTOR_RANGE> {
    registers
        .iter()
        .map(|register| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: *register,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        })
        .collect()
}

fn descriptor_table_parameter(
    count: usize,
    ranges: *const D3D12_DESCRIPTOR_RANGE,
) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: count as u32,
                pDescriptorRanges: ranges,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn blob_text(blob: Option<&ID3DBlob>) -> String {
    let Some(blob) = blob else {
        return String::new();
    };
    // SAFETY: the blob is alive for this call; `GetBufferPointer`/`GetBufferSize` describe its
    // own allocation and the slice is only read while `blob` is borrowed.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    let text = String::from_utf8_lossy(bytes).trim().to_owned();
    if text.is_empty() {
        String::new()
    } else {
        format!("\n{text}")
    }
}

fn create_root_signature(
    device: &Device,
    desc: &D3D12_ROOT_SIGNATURE_DESC,
    key: &RootSignatureKey,
) -> Result<ID3D12RootSignature, PipelineError> {
    let mut blob: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;
    // SAFETY: `desc` and every array it points at outlive the call; both out blobs are owned
    // `ID3DBlob` references that this scope drops.
    unsafe {
        D3D12SerializeRootSignature(
            desc,
            D3D_ROOT_SIGNATURE_VERSION_1_0,
            &mut blob,
            Some(&mut error_blob),
        )
    }
    .map_err(|error| PipelineError::RootSignatureSerialization {
        hr: hr_code(&error),
        detail: blob_text(error_blob.as_ref()),
    })?;
    let Some(blob) = blob else {
        return Err(PipelineError::RootSignatureSerialization {
            hr: 0,
            detail: String::new(),
        });
    };
    // SAFETY: the blob owns its bytes until it is dropped after the call below.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `bytes` is a valid serialised root signature blob and the device is live.
    unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
        PipelineError::RootSignatureCreation {
            hr: hr_code(&error),
            key: format!("{key:?}"),
        }
    })
}

/// Root signatures created by this process, keyed by their plan.
///
/// Two pipelines that need the same parameters share one `ID3D12RootSignature`, exactly like
/// the client sharing a `RenderPipeline`'s pipeline layout across passes. The key is the plan
/// (registers, sampler presets, constants), never a name.
#[derive(Debug, Default)]
pub struct RootSignatureCache {
    entries: HashMap<RootSignatureKey, Arc<RootSignature>>,
    stats: RootSignatureCacheStats,
}

/// Counters for [`RootSignatureCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RootSignatureCacheStats {
    /// Lookups served from the cache.
    pub hits: u64,
    /// Signatures created.
    pub misses: u64,
}

impl RootSignatureCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached signatures.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Counters.
    pub const fn stats(&self) -> RootSignatureCacheStats {
        self.stats
    }

    /// Look up `key` without creating.
    pub fn get(&self, key: &RootSignatureKey) -> Option<&Arc<RootSignature>> {
        self.entries.get(key)
    }

    /// Drop every cached signature (device teardown, or after a device-lost reset).
    pub fn clear(&mut self) -> usize {
        let removed = self.entries.len();
        self.entries.clear();
        removed
    }

    /// Get or create the signature for `key`.
    pub fn get_or_create(
        &mut self,
        device: &Device,
        key: &RootSignatureKey,
    ) -> Result<Arc<RootSignature>, PipelineError> {
        if let Some(signature) = self.entries.get(key) {
            self.stats.hits += 1;
            return Ok(Arc::clone(signature));
        }
        let created = match key {
            RootSignatureKey::Graphics(plan) => RootSignature::create_graphics(device, plan)?,
            RootSignatureKey::Compute(plan) => RootSignature::create_compute(device, *plan)?,
        };
        self.stats.misses += 1;
        let created = Arc::new(created);
        self.entries.insert(key.clone(), Arc::clone(&created));
        Ok(created)
    }
}

// ---------------------------------------------------------------------------
// Pipeline identity and cache
// ---------------------------------------------------------------------------

/// A digest of a captured `CreateInfo`, used to bucket [`IdentityCache`] entries.
///
/// Two independent 64-bit FNV-1a passes (different offsets) over a canonical byte stream:
/// the fields are hashed explicitly so a `Vec` length change cannot alias a field change.
/// The digest is a *bucket* key only; every candidate is re-compared against the full
/// descriptor, so a collision costs one extra comparison and never a wrong pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PipelineKey {
    first: u64,
    second: u64,
}

impl PipelineKey {
    /// Digest `desc` (every field except the name).
    pub fn of(desc: &GraphicsPipelineDesc) -> Self {
        let mut first = FNV_OFFSET_A;
        let mut second = FNV_OFFSET_B;
        // VS then PS bytecode.
        hash_bytes(&mut first, &mut second, &desc.vs_bytecode);
        hash_bytes(&mut first, &mut second, &desc.ps_bytecode);
        hash_u64(&mut first, &mut second, desc.color_targets.len() as u64);
        for target in &desc.color_targets {
            hash_u64(
                &mut first,
                &mut second,
                u64::from(target.format.map_or(u32::MAX, |format| format.ordinal())),
            );
            hash_u64(&mut first, &mut second, u64::from(target.write_mask));
            match target.blend {
                None => hash_u64(&mut first, &mut second, 0),
                Some(blend) => {
                    hash_u64(&mut first, &mut second, 1);
                    for ordinal in [
                        blend.src_color,
                        blend.dst_color,
                        blend.color_op,
                        blend.src_alpha,
                        blend.dst_alpha,
                        blend.alpha_op,
                    ] {
                        hash_u64(&mut first, &mut second, u64::from(ordinal));
                    }
                }
            }
        }
        match desc.depth {
            None => hash_u64(&mut first, &mut second, 0),
            Some(depth) => {
                hash_u64(&mut first, &mut second, 1);
                hash_u64(&mut first, &mut second, u64::from(depth.format.ordinal()));
                hash_u64(&mut first, &mut second, u64::from(depth.write));
                hash_u64(&mut first, &mut second, u64::from(depth.compare));
            }
        }
        hash_u64(&mut first, &mut second, desc.topology.ordinal() as u64);
        // Rasterizer state reaches the PSO, so it must separate cache entries: a cull=false
        // GUI pipeline and a cull=true pipeline cannot share one PSO (JNI-BRIDGE §7.2 gap 1).
        hash_u64(
            &mut first,
            &mut second,
            desc.rasterizer.fill.ordinal() as u64,
        );
        hash_u64(
            &mut first,
            &mut second,
            u64::from(desc.rasterizer.cull.is_enabled()),
        );
        hash_u64(
            &mut first,
            &mut second,
            u64::from(desc.rasterizer.front_counter_clockwise),
        );
        hash_u64(&mut first, &mut second, desc.vertex_elements.len() as u64);
        for element in &desc.vertex_elements {
            hash_u64(&mut first, &mut second, u64::from(element.location));
            hash_u64(&mut first, &mut second, u64::from(element.binding));
            hash_u64(&mut first, &mut second, u64::from(element.format.ordinal()));
            hash_u64(&mut first, &mut second, u64::from(element.offset));
            hash_u64(&mut first, &mut second, u64::from(element.step_rate));
            match &element.semantic {
                None => hash_u64(&mut first, &mut second, 0),
                Some(semantic) => {
                    hash_u64(&mut first, &mut second, 1);
                    hash_bytes(&mut first, &mut second, semantic.as_bytes());
                }
            }
        }
        hash_u64(&mut first, &mut second, desc.bindings.len() as u64);
        for binding in &desc.bindings {
            hash_u64(&mut first, &mut second, u64::from(binding.kind.ordinal()));
            hash_u64(&mut first, &mut second, u64::from(binding.register));
        }
        for register in &desc.extra_srv_registers {
            hash_u64(&mut first, &mut second, u64::from(*register));
        }
        hash_u64(
            &mut first,
            &mut second,
            desc.extra_srv_registers.len() as u64,
        );
        for register in &desc.extra_uav_registers {
            hash_u64(&mut first, &mut second, u64::from(*register));
        }
        hash_u64(
            &mut first,
            &mut second,
            desc.extra_uav_registers.len() as u64,
        );
        Self { first, second }
    }

    /// The 128-bit digest as `hi:lo` hex, for evidence lines.
    pub fn hex(self) -> String {
        format!("{:016x}:{:016x}", self.first, self.second)
    }

    /// The 128-bit digest as 32 hex characters without a separator.
    ///
    /// This is the stable token used in `ID3D12PipelineLibrary` names
    /// ([`pso_cache::graphics_library_name`](crate::pso_cache::graphics_library_name)): it
    /// contains no character that a debug name or a log line treats specially, and it is the
    /// same value across runs for the same `CreateInfo`.
    pub fn compact_hex(self) -> String {
        format!("{:016x}{:016x}", self.first, self.second)
    }
}

const FNV_OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_OFFSET_B: u64 = 0x8422_2325_cbf2_9ce4;
const FNV_PRIME: u64 = 0x1000_0000_01b3;

fn hash_bytes(first: &mut u64, second: &mut u64, bytes: &[u8]) {
    hash_u64(first, second, bytes.len() as u64);
    for byte in bytes {
        *first = (*first ^ u64::from(*byte)).wrapping_mul(FNV_PRIME);
        // The second accumulator is mixed with a rotation so a prefix/suffix swap in the
        // first pass cannot collapse both digests to the same pair.
        *second = (*second ^ u64::from(*byte))
            .wrapping_mul(FNV_PRIME)
            .rotate_left(17);
    }
}

fn hash_u64(first: &mut u64, second: &mut u64, value: u64) {
    *first = (*first ^ value).wrapping_mul(FNV_PRIME);
    *second = (*second ^ value.rotate_left(29))
        .wrapping_mul(FNV_PRIME)
        .wrapping_add(0x9e37_79b9_7f4a_7c15);
}

/// Counters for [`IdentityCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdentityCacheStats {
    /// Lookups that resolved to an existing entry with an identical descriptor.
    pub hits: u64,
    /// Lookups with no entry (a creation followed).
    pub misses: u64,
    /// Lookups that found a different descriptor in the same digest bucket.
    pub digest_collisions: u64,
    /// Entries removed by [`IdentityCache::remove`] or [`IdentityCache::clear`].
    pub evictions: u64,
}

/// A value cache keyed by a captured `CreateInfo` identity.
///
/// The map is `digest -> [entries]` and every entry keeps its full descriptor, so a hit is
/// only reported when the whole descriptor compares equal. That is the difference from the
/// oracle's name-keyed cache: renaming a pipeline cannot create a second PSO, and two
/// pipelines that differ in one binding cannot share one.
/// The digest bucket: every entry keeps its full descriptor so a hit re-compares it.
type IdentityEntries<V> = HashMap<PipelineKey, Vec<(Arc<GraphicsPipelineDesc>, Arc<V>)>>;

#[derive(Debug)]
pub struct IdentityCache<V> {
    entries: IdentityEntries<V>,
    stats: IdentityCacheStats,
}

impl<V> Default for IdentityCache<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            stats: IdentityCacheStats::default(),
        }
    }
}

impl<V> IdentityCache<V> {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of cached values.
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    /// Whether the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of digest buckets.
    pub fn bucket_count(&self) -> usize {
        self.entries.len()
    }

    /// Counters.
    pub const fn stats(&self) -> IdentityCacheStats {
        self.stats
    }

    /// Look up `desc`; updates the hit counter on success.
    pub fn lookup(&mut self, desc: &GraphicsPipelineDesc) -> Option<Arc<V>> {
        let key = PipelineKey::of(desc);
        let Some(bucket) = self.entries.get(&key) else {
            self.stats.misses += 1;
            return None;
        };
        for (candidate, value) in bucket {
            if candidate.as_ref() == desc {
                self.stats.hits += 1;
                return Some(Arc::clone(value));
            }
        }
        self.stats.digest_collisions += 1;
        self.stats.misses += 1;
        None
    }

    /// Insert `value` for `desc`; returns `false` when an identical descriptor already exists.
    pub fn insert(&mut self, desc: Arc<GraphicsPipelineDesc>, value: Arc<V>) -> bool {
        let key = PipelineKey::of(&desc);
        let bucket = self.entries.entry(key).or_default();
        for (candidate, _) in bucket.iter() {
            if candidate.as_ref() == desc.as_ref() {
                return false;
            }
        }
        bucket.push((desc, value));
        true
    }

    /// Remove every entry whose descriptor equals `desc`; returns the removed count.
    pub fn remove(&mut self, desc: &GraphicsPipelineDesc) -> usize {
        let key = PipelineKey::of(desc);
        let mut removed = 0;
        let mut empty = false;
        if let Some(bucket) = self.entries.get_mut(&key) {
            let before = bucket.len();
            bucket.retain(|(candidate, _)| candidate.as_ref() != desc);
            removed = before - bucket.len();
            empty = bucket.is_empty();
        }
        if empty {
            self.entries.remove(&key);
        }
        self.stats.evictions += removed as u64;
        removed
    }

    /// Drop every entry; returns the removed count.
    pub fn clear(&mut self) -> usize {
        let removed = self.len();
        self.entries.clear();
        self.stats.evictions += removed as u64;
        removed
    }

    /// Iterate over the cached values (diagnostics).
    pub fn values(&self) -> impl Iterator<Item = &Arc<V>> {
        self.entries
            .values()
            .flat_map(|bucket| bucket.iter().map(|(_, value)| value))
    }
}

/// The graphics pipeline cache plus the optional persistent `ID3D12PipelineLibrary`.
///
/// The in-memory half is exactly [`IdentityCache<GraphicsPipeline>`](IdentityCache); the
/// `Deref`/`DerefMut` impls keep the historical `lookup`/`remove`/`stats`/... call sites
/// source-compatible. [`Self::get_or_create`] adds the disk path: a library hit returns the
/// driver's stored PSO without `CreateGraphicsPipelineState`; a miss creates and stores it.
///
/// With no library (feature unsupported, `DX12_PSO_CACHE=0`, or any open/write failure) the
/// behaviour is bit-for-bit the pre-persistence identity cache.
#[derive(Debug, Default)]
pub struct PipelineCache {
    entries: IdentityCache<GraphicsPipeline>,
    library: Option<PsoLibrary>,
}

impl PipelineCache {
    /// An empty in-memory cache with no persistent library.
    pub fn new() -> Self {
        Self::default()
    }

    /// Open the persistent library with the shipped environment policy and attach it.
    ///
    /// This is the session's one-liner; an unsupported/disabled/unusable cache yields an
    /// in-memory-only cache (the open path logs exactly one evidence line).
    pub fn with_persistent_library(device: &Device) -> Self {
        let library = PsoLibrary::open(device, PsoCacheConfig::from_env());
        Self {
            entries: IdentityCache::new(),
            library,
        }
    }

    /// Attach an already-opened library (tests and explicit configurations).
    pub fn with_library(library: PsoLibrary) -> Self {
        Self {
            entries: IdentityCache::new(),
            library: Some(library),
        }
    }

    /// The persistent library, when one is open.
    pub fn library(&self) -> Option<&PsoLibrary> {
        self.library.as_ref()
    }

    /// Mutable access for an explicit flush.
    pub fn library_mut(&mut self) -> Option<&mut PsoLibrary> {
        self.library.as_mut()
    }

    /// Detach and return the library (drops it, flushing anything still dirty).
    pub fn take_library(&mut self) -> Option<PsoLibrary> {
        self.library.take()
    }

    /// Serialize the library now; `true` when there is nothing left to write.
    pub fn flush_library(&mut self) -> bool {
        self.library.as_mut().is_none_or(PsoLibrary::flush)
    }

    /// A copy of the persistent-cache counters, when a library is attached.
    pub fn pso_cache_stats(&self) -> Option<PsoCacheStats> {
        self.library.as_ref().map(PsoLibrary::stats)
    }

    /// Resolve `desc` to a pipeline, using the persistent library before creating each PSO.
    ///
    /// The root signature is always created/reused through [`RootSignatureCache`] (a pipeline
    /// library stores PSOs, not root signatures). The library compares the full
    /// `D3D12_GRAPHICS_PIPELINE_STATE_DESC` on load, so a descriptor change is a miss even if
    /// the digest bucket is shared.
    pub fn get_or_create(
        &mut self,
        device: &Device,
        desc: &GraphicsPipelineDesc,
        roots: &mut RootSignatureCache,
    ) -> Result<Arc<GraphicsPipeline>, PipelineError> {
        if let Some(pipeline) = self.entries.lookup(desc) {
            counter!("gpu.pipeline.cache.hit").inc();
            return Ok(pipeline);
        }
        counter!("gpu.pipeline.cache.miss").inc();
        desc.validate()?;
        let plan = desc.root_signature_plan()?;
        let root = roots.get_or_create(device, &RootSignatureKey::Graphics(plan))?;
        let pipeline = Arc::new(build_graphics_pipeline(
            device,
            desc,
            root,
            &mut self.library,
        )?);
        let key = pipeline.key;
        let stored = Arc::new(desc.clone());
        if !self.entries.insert(stored, Arc::clone(&pipeline)) {
            // Another descriptor with identical content won the race (single-threaded today,
            // possible once W6 adds the render thread); return the cached one instead.
            if let Some(existing) = self.entries.lookup(desc) {
                return Ok(existing);
            }
        }
        diag!(
            Level::Debug,
            "[dx12-gpu] pipeline created key={} vs={}B ps={}B rts={} bindings={} extra_srv={} \
             extra_uav={} variants={}",
            key.hex(),
            desc.vs_bytecode.len(),
            desc.ps_bytecode.len(),
            desc.render_target_count(),
            desc.bindings.len(),
            desc.extra_srv_registers.len(),
            desc.extra_uav_registers.len(),
            if pipeline.without_depth_is_distinct() {
                2
            } else {
                1
            }
        );
        Ok(pipeline)
    }
}

impl std::ops::Deref for PipelineCache {
    type Target = IdentityCache<GraphicsPipeline>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl std::ops::DerefMut for PipelineCache {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

// ---------------------------------------------------------------------------
// Graphics pipeline
// ---------------------------------------------------------------------------

/// A created graphics pipeline: one root signature and the two depth variants.
#[derive(Debug)]
pub struct GraphicsPipeline {
    root: Arc<RootSignature>,
    with_depth: ID3D12PipelineState,
    without_depth: ID3D12PipelineState,
    without_depth_owned: bool,
    topology: PrimitiveTopology,
    vertex_strides: HashMap<u32, u32>,
    extra_srv_registers: Vec<u32>,
    extra_uav_registers: Vec<u32>,
    desc: Arc<GraphicsPipelineDesc>,
    key: PipelineKey,
}

impl GraphicsPipeline {
    /// The root signature (shared with every pipeline built from the same plan).
    pub fn root(&self) -> &Arc<RootSignature> {
        &self.root
    }

    /// The root parameter layout.
    pub fn layout(&self) -> RootLayout {
        self.root.layout()
    }

    /// The PSO for a pass, with the oracle's fallback (`hasDepth` but no `withoutDepth`
    /// variant built → use the depth variant, 5160-5161).
    pub fn pso(&self, with_depth: bool) -> &ID3D12PipelineState {
        if with_depth {
            &self.with_depth
        } else {
            &self.without_depth
        }
    }

    /// Whether [`Self::pso`]`(false)` is a distinct PSO or a clone of the depth variant.
    ///
    /// The oracle reuses `withDepth` when the pipeline declares no colour attachments
    /// (`numRT == 0`, 4878-4886): a PSO with neither RTV nor DSV is illegal, and no pass that
    /// binds no attachment can exist.
    pub const fn without_depth_is_distinct(&self) -> bool {
        self.without_depth_owned
    }

    /// A stable identity for the PSO pointer (`set_pipeline`'s fast path compares these).
    pub fn pso_identity(&self, with_depth: bool) -> *const c_void {
        Interface::as_raw(self.pso(with_depth))
    }

    /// Primitive topology the command list must set.
    pub const fn topology(&self) -> PrimitiveTopology {
        self.topology
    }

    /// The corrected stride for input slot `slot` (from the input layout).
    pub fn vertex_stride(&self, slot: u32) -> Option<u32> {
        self.vertex_strides.get(&slot).copied()
    }

    /// The corrected strides, keyed by input slot.
    pub fn vertex_strides(&self) -> &HashMap<u32, u32> {
        &self.vertex_strides
    }

    /// The reflected SRV registers whose table slots must be filled with NULL descriptors.
    pub fn extra_srv_registers(&self) -> &[u32] {
        &self.extra_srv_registers
    }

    /// The reflected UAV registers whose table slots must be filled with NULL descriptors.
    pub fn extra_uav_registers(&self) -> &[u32] {
        &self.extra_uav_registers
    }

    /// The captured descriptor this pipeline was built from.
    pub fn description(&self) -> &Arc<GraphicsPipelineDesc> {
        &self.desc
    }

    /// The identity digest.
    pub const fn key(&self) -> PipelineKey {
        self.key
    }

    /// The diagnostic name, if the descriptor set one.
    pub fn name(&self) -> Option<&str> {
        self.desc.name()
    }
}

fn build_graphics_pipeline(
    device: &Device,
    desc: &GraphicsPipelineDesc,
    root: Arc<RootSignature>,
    library: &mut Option<PsoLibrary>,
) -> Result<GraphicsPipeline, PipelineError> {
    let key = PipelineKey::of(desc);
    let key_text = key.hex();
    // Stable library names: the digest is name-independent, and the two PSO variants must not
    // overwrite each other in the library.
    let depth_library_name = graphics_library_name(key, true);
    let no_depth_library_name = graphics_library_name(key, false);

    // 1) Input layout. The semantic store must outlive `D3D12_INPUT_ELEMENT_DESC::SemanticName`.
    let mut elements: Vec<D3D12_INPUT_ELEMENT_DESC> =
        Vec::with_capacity(desc.vertex_elements.len());
    let mut semantic_store: Vec<Vec<u8>> = Vec::with_capacity(desc.vertex_elements.len());
    for element in &desc.vertex_elements {
        let (name, _index) = element.semantic_split();
        let mut bytes = name.into_bytes();
        bytes.push(0);
        semantic_store.push(bytes);
    }
    for (element, semantic) in desc.vertex_elements.iter().zip(&semantic_store) {
        let (_, semantic_index) = element.semantic_split();
        let format = element.format.vertex_format()?;
        let slot_class = if element.step_rate > 0 {
            D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA
        } else {
            D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA
        };
        elements.push(D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR::from_raw(semantic.as_ptr()),
            SemanticIndex: semantic_index,
            Format: format,
            InputSlot: element.binding,
            AlignedByteOffset: element.offset,
            InputSlotClass: slot_class,
            InstanceDataStepRate: element.step_rate,
        });
    }
    let vertex_strides = corrected_vertex_strides(&desc.vertex_elements)?;

    // 2) Blend state. Blending on a non-blendable format would make PSO creation fail, so it
    // is disabled per target with the oracle's one-line note (4548-4557). The translation lives
    // in a pure function so the PSO's blend half is pinned without a device.
    let blend = blend_state_descriptor(desc)?;

    // 3) Rasterizer state: the descriptor's fill/cull/winding. The default is the oracle's
    //    solid + cull-back + counter-clockwise PSO; the ABI's `cullEnabled`/`polygonMode`
    //    arrive here through `RasterizerState` (JNI-BRIDGE §7.2 gap 1).
    let rasterizer = desc.rasterizer.to_d3d12();

    let render_target_count = desc.render_target_count();
    let has_depth_variant = desc.depth;
    let depth_stencil = depth_stencil_state(has_depth_variant);
    let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; MAX_RENDER_TARGETS];
    for (index, target) in desc
        .color_targets
        .iter()
        .take(MAX_RENDER_TARGETS)
        .enumerate()
    {
        rtv_formats[index] = match target.format {
            Some(format) => format.texture_format()?,
            None => DXGI_FORMAT_UNKNOWN,
        };
    }
    let dsv_format = match has_depth_variant {
        Some(depth) => depth.format.texture_format()?,
        None => DXGI_FORMAT_UNKNOWN,
    };

    let vs = D3D12_SHADER_BYTECODE {
        pShaderBytecode: desc.vs_bytecode.as_ptr().cast(),
        BytecodeLength: desc.vs_bytecode.len(),
    };
    let ps = D3D12_SHADER_BYTECODE {
        pShaderBytecode: desc.ps_bytecode.as_ptr().cast(),
        BytecodeLength: desc.ps_bytecode.len(),
    };

    // 4) The depth variant.
    let with_depth = create_graphics_pso(
        device,
        root.raw(),
        vs,
        ps,
        &blend,
        &rasterizer,
        &depth_stencil,
        &elements,
        desc.topology,
        render_target_count,
        &rtv_formats,
        dsv_format,
        "withDepth",
        &key_text,
        &depth_library_name,
        library.as_mut(),
    )?;

    // 5) The no-depth variant. A PSO with neither RTV nor DSV is illegal, so a pipeline with
    // no colour attachments reuses the depth variant (oracle 4878-4886).
    let without_depth_owned = render_target_count > 0;
    let without_depth = if without_depth_owned {
        let no_depth = depth_stencil_state(None);
        create_graphics_pso(
            device,
            root.raw(),
            vs,
            ps,
            &blend,
            &rasterizer,
            &no_depth,
            &elements,
            desc.topology,
            render_target_count,
            &rtv_formats,
            DXGI_FORMAT_UNKNOWN,
            "withoutDepth",
            &key_text,
            &no_depth_library_name,
            library.as_mut(),
        )?
    } else {
        with_depth.clone()
    };

    if let Some(name) = desc.name() {
        set_object_name(&root.raw, name);
        set_object_name(&with_depth, name);
        if without_depth_owned {
            set_object_name(&without_depth, name);
        }
    }
    counter!("gpu.pipeline.created").inc();
    if !desc.extra_srv_registers.is_empty() || !desc.extra_uav_registers.is_empty() {
        counter!("gpu.pipeline.reflected_extra_registers").inc();
        diag!(
            Level::Info,
            "[dx12-gpu] pipeline key={} root signature extended with extra_srv={:?} \
             extra_uav={:?}; the table tail is filled with NULL descriptors on every push \
             (690 fix)",
            key_text,
            desc.extra_srv_registers,
            desc.extra_uav_registers
        );
    }
    let _ = (semantic_store, elements, vertex_strides.clone());
    Ok(GraphicsPipeline {
        root,
        with_depth,
        without_depth,
        without_depth_owned,
        topology: desc.topology,
        vertex_strides,
        extra_srv_registers: desc.extra_srv_registers.clone(),
        extra_uav_registers: desc.extra_uav_registers.clone(),
        desc: Arc::new(desc.clone()),
        key,
    })
}

/// The `D3D12_BLEND_DESC` half of a graphics PSO (oracle 4520-4570).
///
/// Pure so it can be asserted without a device: `AlphaToCoverageEnable` is **always false** (the
/// client's `ColorTargetState` has no alpha-to-coverage input and the oracle never enabled it) and
/// `IndependentBlendEnable` is **always true**, with each used colour target carrying its own
/// factors. A non-blendable target format silently loses its blend, exactly like the oracle
/// (4548-4557) — otherwise `CreateGraphicsPipelineState` fails with `E_INVALIDARG`.
fn blend_state_descriptor(desc: &GraphicsPipelineDesc) -> Result<D3D12_BLEND_DESC, PipelineError> {
    let mut blend = D3D12_BLEND_DESC {
        AlphaToCoverageEnable: false.into(),
        // Each colour target carries its own blend state, exactly like the client's per-slot
        // `ColorTarget` list.
        IndependentBlendEnable: true.into(),
        RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC::default(); MAX_RENDER_TARGETS],
    };
    for (index, target) in desc
        .color_targets
        .iter()
        .take(MAX_RENDER_TARGETS)
        .enumerate()
    {
        let Some(format) = target.format else {
            continue;
        };
        let rtv_format = format.texture_format()?;
        let entry = &mut blend.RenderTarget[index];
        let mut blend_enabled = target.blend.is_some();
        if blend_enabled && !is_blendable_format(rtv_format) {
            diag!(
                Level::Warn,
                "[dx12-gpu] pipeline rtv[{index}] format 0x{:X} is not blendable in D3D12; blend \
                 disabled for this PSO",
                rtv_format.0
            );
            counter!("gpu.pipeline.blend_disabled_non_blendable").inc();
            blend_enabled = false;
        }
        entry.BlendEnable = blend_enabled.into();
        entry.LogicOpEnable = false.into();
        match target.blend {
            Some(state) => {
                entry.SrcBlend = blend_factor(state.src_color);
                entry.DestBlend = blend_factor(state.dst_color);
                entry.BlendOp = blend_op(state.color_op);
                entry.SrcBlendAlpha = blend_factor(state.src_alpha);
                entry.DestBlendAlpha = blend_factor(state.dst_alpha);
                entry.BlendOpAlpha = blend_op(state.alpha_op);
            }
            None => {
                entry.SrcBlend = D3D12_BLEND_ONE;
                entry.DestBlend = D3D12_BLEND_ZERO;
                entry.BlendOp = D3D12_BLEND_OP_ADD;
                entry.SrcBlendAlpha = D3D12_BLEND_ONE;
                entry.DestBlendAlpha = D3D12_BLEND_ZERO;
                entry.BlendOpAlpha = D3D12_BLEND_OP_ADD;
            }
        }
        entry.LogicOp = D3D12_LOGIC_OP_NOOP;
        entry.RenderTargetWriteMask = target.write_mask;
    }
    Ok(blend)
}

fn depth_stencil_state(depth: Option<DepthState>) -> D3D12_DEPTH_STENCIL_DESC {
    let enabled = depth.is_some();
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: enabled.into(),
        DepthWriteMask: if depth.is_some_and(|state| state.write) {
            D3D12_DEPTH_WRITE_MASK_ALL
        } else {
            D3D12_DEPTH_WRITE_MASK_ZERO
        },
        DepthFunc: match depth {
            Some(state) => comparison(state.compare),
            None => D3D12_COMPARISON_FUNC_ALWAYS,
        },
        StencilEnable: false.into(),
        StencilReadMask: D3D12_DEFAULT_STENCIL_READ_MASK as u8,
        StencilWriteMask: D3D12_DEFAULT_STENCIL_WRITE_MASK as u8,
        FrontFace: D3D12_DEPTH_STENCILOP_DESC::default(),
        BackFace: D3D12_DEPTH_STENCILOP_DESC::default(),
    }
}

#[allow(clippy::too_many_arguments)]
fn create_graphics_pso(
    device: &Device,
    root: &ID3D12RootSignature,
    vs: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    blend: &D3D12_BLEND_DESC,
    rasterizer: &D3D12_RASTERIZER_DESC,
    depth_stencil: &D3D12_DEPTH_STENCIL_DESC,
    elements: &[D3D12_INPUT_ELEMENT_DESC],
    topology: PrimitiveTopology,
    render_target_count: u32,
    rtv_formats: &[DXGI_FORMAT; MAX_RENDER_TARGETS],
    dsv_format: DXGI_FORMAT,
    variant: &'static str,
    key: &str,
    library_name: &str,
    mut library: Option<&mut PsoLibrary>,
) -> Result<ID3D12PipelineState, PipelineError> {
    let input_layout = D3D12_INPUT_LAYOUT_DESC {
        pInputElementDescs: if elements.is_empty() {
            std::ptr::null()
        } else {
            elements.as_ptr()
        },
        NumElements: elements.len() as u32,
    };
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        VS: vs,
        PS: ps,
        BlendState: *blend,
        RasterizerState: *rasterizer,
        DepthStencilState: *depth_stencil,
        InputLayout: input_layout,
        PrimitiveTopologyType: topology.topology_type(),
        NumRenderTargets: render_target_count,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        SampleMask: u32::MAX,
        DSVFormat: dsv_format,
        ..Default::default()
    };
    desc.RTVFormats = *rtv_formats;
    // The PSO desc's root signature field is `ManuallyDrop<Option<..>>`; one AddRef is taken
    // for the call and recovered afterwards so no reference leaks per created variant.
    desc.pRootSignature = std::mem::ManuallyDrop::new(Some(root.clone()));

    // 1) Persistent library first. A hit skips CreateGraphicsPipelineState entirely; the
    //    runtime compared the full descriptor (including the root signature content), so this
    //    can only return a PSO this renderer stored for this exact CreateInfo.
    if let Some(pso) = library
        .as_mut()
        .and_then(|library| library.load_graphics(library_name, &desc))
    {
        // SAFETY: the field was set exactly once above.
        let _owned_root = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
        counter!("gpu.pipeline.variant.from_library").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] pso library hit variant={variant} key={key}"
        );
        return Ok(pso);
    }

    // SAFETY: every pointer in `desc` (bytecode, input elements, root signature) outlives the
    // call and the out parameter is a valid writable Option for ID3D12PipelineState.
    let created = unsafe {
        device
            .raw_device()
            .CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc)
    };
    // SAFETY: the field was set exactly once above.
    let _owned_root = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
    let pso = created.map_err(|error| PipelineError::GraphicsPipelineState {
        variant,
        hr: hr_code(&error),
        key: key.to_owned(),
    })?;
    // 2) Persist the freshly created variant. Any library failure is already counted/logged and
    //    must not fail pipeline creation; the in-memory cache is authoritative.
    if let Some(library) = library {
        library.store_graphics(library_name, &pso);
    }
    counter!("gpu.pipeline.variant.created").inc();
    Ok(pso)
}

fn set_object_name<T>(object: &T, name: &str)
where
    T: Interface,
{
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let object: ID3D12Object = match object.cast() {
        Ok(object) => object,
        Err(_) => return,
    };
    // SAFETY: `wide` is NUL-terminated and outlives the call; SetName only copies the string.
    let _ = unsafe { object.SetName(PCWSTR::from_raw(wide.as_ptr())) };
}

// ---------------------------------------------------------------------------
// Compute pipeline
// ---------------------------------------------------------------------------

/// The captured `CreateInfo` of a compute pipeline (oracle `createComputePipeline`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputePipelineDesc {
    cs_bytecode: Vec<u8>,
    srv_count: u32,
    uav_count: u32,
    const_count: u32,
}

impl ComputePipelineDesc {
    /// A compute pipeline with `srv_count` SRVs, `uav_count` UAVs and `const_count` root DWORDs.
    pub fn new(cs_bytecode: Vec<u8>, srv_count: u32, uav_count: u32, const_count: u32) -> Self {
        Self {
            cs_bytecode,
            srv_count,
            uav_count,
            const_count,
        }
    }

    /// The bytecode.
    pub fn cs_bytecode(&self) -> &[u8] {
        &self.cs_bytecode
    }

    /// The root plan, validating the 64-DWORD budget and the binding counts.
    pub fn plan(&self) -> Result<ComputeRootPlan, PipelineError> {
        ComputeRootPlan::new(self.srv_count, self.uav_count, self.const_count)
    }
}

/// A created compute pipeline plus its per-slot binding heap.
#[derive(Debug)]
pub struct ComputePipeline {
    root: Arc<RootSignature>,
    pso: ID3D12PipelineState,
    plan: ComputeRootPlan,
    heap: Option<DescriptorHeap>,
    increment: u32,
}

impl ComputePipeline {
    /// Build the pipeline, its root signature and (when it has bindings) its heap.
    pub fn create(
        device: &Device,
        desc: &ComputePipelineDesc,
        roots: &mut RootSignatureCache,
    ) -> Result<Self, PipelineError> {
        if desc.cs_bytecode.is_empty() {
            return Err(PipelineError::EmptyShaderBytecode { stage: "compute" });
        }
        let plan = desc.plan()?;
        let root = roots.get_or_create(device, &RootSignatureKey::Compute(plan))?;
        let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: desc.cs_bytecode.as_ptr().cast(),
                BytecodeLength: desc.cs_bytecode.len(),
            },
            ..Default::default()
        };
        pso_desc.pRootSignature = std::mem::ManuallyDrop::new(Some(root.raw().clone()));
        // SAFETY: the bytecode and root signature outlive the call; the out parameter is a
        // valid writable Option for ID3D12PipelineState.
        let created = unsafe {
            device
                .raw_device()
                .CreateComputePipelineState::<ID3D12PipelineState>(&pso_desc)
        };
        // SAFETY: the field was set exactly once above.
        let _owned_root = std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature);
        let pso = created.map_err(|error| PipelineError::ComputePipelineState {
            hr: hr_code(&error),
        })?;

        let descriptors = plan.descriptors_per_slot();
        let (heap, increment) = if descriptors > 0 {
            let slots = descriptors.checked_mul(COMPUTE_RING_SLOTS).ok_or(
                PipelineError::ComputeBindings {
                    srv: plan.srv_count(),
                    uav: plan.uav_count(),
                },
            )?;
            let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, slots, true)?;
            let increment = heap.increment();
            (Some(heap), increment)
        } else {
            (None, 0)
        };
        counter!("gpu.compute_pipeline.created").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] compute pipeline created srv={} uav={} consts={} ring_slots={}",
            plan.srv_count(),
            plan.uav_count(),
            plan.const_count(),
            descriptors * COMPUTE_RING_SLOTS
        );
        Ok(Self {
            root,
            pso,
            plan,
            heap,
            increment,
        })
    }

    /// The root signature.
    pub fn root(&self) -> &Arc<RootSignature> {
        &self.root
    }

    /// The root parameter layout.
    pub fn layout(&self) -> RootLayout {
        self.root.layout()
    }

    /// The PSO.
    pub fn pso(&self) -> &ID3D12PipelineState {
        &self.pso
    }

    /// The validated plan.
    pub const fn plan(&self) -> ComputeRootPlan {
        self.plan
    }

    /// The per-slot binding heap, when the pipeline has bindings.
    pub fn heap(&self) -> Option<&DescriptorHeap> {
        self.heap.as_ref()
    }

    /// Descriptor increment of the binding heap (0 without a heap).
    pub const fn descriptor_increment(&self) -> u32 {
        self.increment
    }

    /// The first absolute heap slot of the table for command-ring `slot`.
    pub fn slot_base(&self, slot: u32) -> u32 {
        slot % COMPUTE_RING_SLOTS * self.plan.descriptors_per_slot()
    }

    /// A stable identity for the PSO pointer.
    pub fn pso_identity(&self) -> *const c_void {
        Interface::as_raw(&self.pso)
    }
}

// ---------------------------------------------------------------------------
// Draw-time binding description
// ---------------------------------------------------------------------------

/// One descriptor a draw pushes (the oracle's `DrawBinding`, 801-837).
#[derive(Debug, Clone, Copy)]
pub enum DrawBinding<'a> {
    /// A root CBV at `offset` in `buffer`.
    ConstantBuffer {
        /// The constant buffer.
        buffer: &'a Buffer,
        /// Byte offset of the view.
        offset: u64,
    },
    /// A texture SRV copied from a persistent [`TextureView`].
    Texture {
        /// The sampled texture; the command layer transitions it to `SHADER_RESOURCE`.
        texture: &'a Texture,
        /// The persistent view whose descriptor is copied into the push ring.
        view: &'a TextureView,
    },
    /// A typed (texel) buffer SRV.
    TexelBuffer {
        /// The buffer.
        buffer: &'a Buffer,
        /// Byte offset.
        offset: u64,
        /// View length in bytes.
        length: u64,
        /// Texel format.
        format: GpuFormat,
    },
    /// A structured-buffer SRV.
    StructuredBuffer {
        /// The buffer.
        buffer: &'a Buffer,
        /// Byte offset.
        offset: u64,
        /// View length in bytes.
        length: u64,
        /// Structure stride in bytes.
        stride: StrideBytes,
    },
    /// A structured-buffer UAV.
    StorageBuffer {
        /// The buffer.
        buffer: &'a Buffer,
        /// Byte offset.
        offset: u64,
        /// View length in bytes.
        length: u64,
        /// Structure stride in bytes.
        stride: StrideBytes,
    },
}

impl DrawBinding<'_> {
    /// The descriptor class this binding fills.
    pub const fn class(&self) -> BindingClass {
        match self {
            Self::ConstantBuffer { .. } => BindingClass::ConstantBuffer,
            Self::Texture { .. } => BindingClass::Texture,
            Self::TexelBuffer { .. } => BindingClass::TexelBuffer,
            Self::StructuredBuffer { .. } => BindingClass::StructuredBuffer,
            Self::StorageBuffer { .. } => BindingClass::StorageBuffer,
        }
    }
}

// ---------------------------------------------------------------------------
// Draw descriptor ring
// ---------------------------------------------------------------------------

/// The shader-visible per-frame descriptor ring used by `push_descriptors`.
///
/// The oracle's `gCtx.drawHeap`: 4 sections × (131072 sync + 24576 worker) slots, section
/// selected by `fenceValue % 4`, bump-allocated inside the section. A context creates one
/// lazily (most one-shot contexts never draw) and a higher layer may share one heap across
/// contexts with [`CommandContext::set_draw_heap`](crate::cmd::CommandContext::set_draw_heap),
/// which is what W6's render thread will do.
#[derive(Debug)]
pub struct DrawHeap {
    heap: DescriptorHeap,
    ring: Mutex<PushRing>,
    config: PushRingConfig,
}

impl DrawHeap {
    /// Create the shipped 622,592-slot ring (≈20 MiB of descriptors).
    pub fn oracle(device: &Device) -> Result<Self, PipelineError> {
        Self::with_config(device, PushRingConfig::ORACLE)
    }

    /// Create a ring with an explicit partition (tests, or a context that needs less).
    pub fn with_config(device: &Device, config: PushRingConfig) -> Result<Self, PipelineError> {
        config.validate()?;
        let slots =
            u32::try_from(config.total_slots()).map_err(|_| HeapError::PushRingTooLarge {
                slots: config.total_slots(),
                max: u32::MAX,
            })?;
        let heap = DescriptorHeap::create(device, DescriptorHeapType::CbvSrvUav, slots, true)?;
        counter!("gpu.draw_heap.created").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] draw descriptor ring created slots={} sections={} sync={} worker={}",
            slots,
            config.sections,
            config.sync_slots,
            config.worker_slots
        );
        Ok(Self {
            heap,
            ring: Mutex::new(PushRing::new(config)?),
            config,
        })
    }

    fn ring(&self) -> MutexGuard<'_, PushRing> {
        // A poisoned ring only means a previous allocation panicked; the bump pointer is still
        // consistent (it is only mutated after a successful reserve), so recovering is sound.
        self.ring.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The raw shader-visible heap, for `SetDescriptorHeaps`.
    pub fn raw(&self) -> &ID3D12DescriptorHeap {
        self.heap.raw()
    }

    /// The descriptor heap behind the ring, for [`DescriptorWriter`](crate::descriptor::DescriptorWriter).
    pub fn descriptor_heap(&self) -> &DescriptorHeap {
        &self.heap
    }

    /// Heap slot count.
    pub const fn slots(&self) -> u32 {
        self.heap.slots()
    }

    /// Descriptor increment in bytes.
    pub const fn increment(&self) -> u32 {
        self.heap.increment()
    }

    /// The ring partition.
    pub const fn config(&self) -> PushRingConfig {
        self.config
    }

    /// Select the section for `fence_value` and reset the bump pointer.
    pub fn begin_frame(&self, fence_value: u64) {
        self.ring().begin_frame(fence_value);
    }

    /// Reserve `layout.total()` slots in the current section.
    pub fn reserve(&self, layout: &PushTableLayout) -> Result<PushAllocation, HeapError> {
        self.ring().reserve(layout)
    }

    /// Slots reserved in the current section.
    pub fn slots_used(&self) -> u32 {
        self.ring().slots_used()
    }

    /// CPU handle of an absolute ring slot.
    pub fn cpu_handle(&self, slot: u32) -> Result<D3D12_CPU_DESCRIPTOR_HANDLE, PipelineError> {
        self.heap
            .cpu_handle(HeapSlot::new(slot))
            .map_err(Into::into)
    }

    /// GPU handle of an absolute ring slot.
    pub fn gpu_handle(&self, slot: u32) -> Result<D3D12_GPU_DESCRIPTOR_HANDLE, PipelineError> {
        self.heap
            .gpu_handle(HeapSlot::new(slot))
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::ContractError;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_D24_UNORM_S8_UINT,
        DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R8G8B8A8_SINT, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UINT,
        DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R16_FLOAT,
        DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT,
    };

    fn rgba8() -> GpuFormat {
        GpuFormat::try_new(6).expect("RGBA8_UNORM ordinal")
    }

    fn depth32() -> GpuFormat {
        GpuFormat::try_new(51).expect("D32_FLOAT ordinal")
    }

    fn desc() -> GraphicsPipelineDesc {
        GraphicsPipelineDesc::new(vec![1, 2, 3, 4], vec![5, 6, 7, 8])
            .with_color_targets(vec![ColorTargetDescription::opaque(rgba8())])
            .with_topology(PrimitiveTopology::Triangles)
    }

    #[test]
    fn topology_ordinals_follow_the_client_and_quads_falls_back_to_triangles() {
        for ordinal in 0..PrimitiveTopology::COUNT {
            let topology = PrimitiveTopology::from_ordinal(ordinal).expect("ordinal");
            assert_eq!(topology.ordinal(), ordinal);
        }
        assert_eq!(PrimitiveTopology::from_ordinal(8), None);
        assert_eq!(PrimitiveTopology::from_ordinal(-1), None);
        // The oracle's `toTopologyType` / `toPrimitiveTopology` tables.
        assert_eq!(
            PrimitiveTopology::Lines.topology_type(),
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE
        );
        assert_eq!(
            PrimitiveTopology::DebugLineStrip.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_LINESTRIP
        );
        assert_eq!(
            PrimitiveTopology::Points.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_POINTLIST
        );
        assert_eq!(
            PrimitiveTopology::TriangleStrip.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP
        );
        assert_eq!(
            PrimitiveTopology::TriangleFan.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLEFAN
        );
        // QUADS has no D3D12 topology; the oracle renders it as a triangle list.
        assert_eq!(
            PrimitiveTopology::Quads.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST
        );
        assert_eq!(
            PrimitiveTopology::Quads.topology_type(),
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
        );
    }

    #[test]
    fn blend_and_compare_maps_match_the_oracle_tables() {
        assert_eq!(blend_factor(0), D3D12_BLEND_BLEND_FACTOR);
        assert_eq!(blend_factor(1), D3D12_BLEND_BLEND_FACTOR);
        assert_eq!(blend_factor(2), D3D12_BLEND_DEST_ALPHA);
        assert_eq!(blend_factor(4), D3D12_BLEND_ONE);
        assert_eq!(blend_factor(9), D3D12_BLEND_INV_SRC_ALPHA);
        assert_eq!(blend_factor(11), D3D12_BLEND_SRC_ALPHA);
        assert_eq!(blend_factor(14), D3D12_BLEND_ZERO);
        // Unknown ordinals fall back to ONE instead of panicking (oracle default arm).
        assert_eq!(blend_factor(200), D3D12_BLEND_ONE);
        assert_eq!(blend_op(2), D3D12_BLEND_OP_REV_SUBTRACT);
        assert_eq!(blend_op(4), D3D12_BLEND_OP_MAX);
        assert_eq!(blend_op(99), D3D12_BLEND_OP_ADD);
        assert_eq!(comparison(0), D3D12_COMPARISON_FUNC_ALWAYS);
        assert_eq!(comparison(5), D3D12_COMPARISON_FUNC_GREATER_EQUAL);
        assert_eq!(comparison(7), D3D12_COMPARISON_FUNC_NEVER);
        assert_eq!(comparison(99), D3D12_COMPARISON_FUNC_ALWAYS);
        // Reversed-Z: the convention's compare arm is the one both the PSO and the pass use.
        assert_eq!(DepthConvention::REVERSED_Z.compare(), comparison(5));
        assert_eq!(
            DepthConvention::CLEAR.depth_value(),
            Some(0.0),
            "reverse-Z clears the far plane to 0"
        );
    }

    #[test]
    fn blendable_format_table_rejects_integer_and_32_bit_float_targets() {
        assert!(!is_blendable_format(DXGI_FORMAT_R8G8B8A8_UINT));
        assert!(!is_blendable_format(DXGI_FORMAT_R8G8B8A8_SINT));
        assert!(!is_blendable_format(DXGI_FORMAT_R32_FLOAT));
        assert!(!is_blendable_format(DXGI_FORMAT_R32G32B32A32_FLOAT));
        assert!(!is_blendable_format(DXGI_FORMAT_R10G10B10A2_UINT));
        assert!(is_blendable_format(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert!(is_blendable_format(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert!(is_blendable_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
        assert!(is_blendable_format(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert!(is_blendable_format(DXGI_FORMAT_R11G11B10_FLOAT));
        assert!(is_blendable_format(DXGI_FORMAT_R8G8_UNORM));
        assert!(is_blendable_format(DXGI_FORMAT_UNKNOWN));
    }

    /// Minecraft 26.4's cloud pass (`RenderPipelines.clouds`, fancy) as the Java descriptor
    /// reaches the PSO: QUADS, `BlendFunction.TRANSLUCENT`, `DepthStencilState.DEFAULT`
    /// (GREATER_EQUAL + `writeDepth`), an RGBA8_UNORM colour target and no vertex layout (the
    /// vertex shader expands the quads from `CloudFaces` / `gl_VertexIndex`).
    ///
    /// The 2026-12-14 dynamic-pose gap was attributed to this pass as "coverage realised
    /// per-pixel instead of blended", i.e. alpha-to-coverage or a cutout alpha test creeping into
    /// the PSO. The native `createGraphicsPipeline` evidence line already proves the descriptor
    /// is faithful; this pins the blended, non-coverage PSO half without a GPU so the hypothesis
    /// cannot come back as a silent "fix".
    #[test]
    fn clouds_pso_state_is_the_264_translucent_quad_pass() {
        let cloud = GraphicsPipelineDesc::new(vec![1, 2, 3, 4], vec![5, 6, 7, 8])
            .with_color_targets(vec![ColorTargetDescription::blended(
                rgba8(),
                BlendState::ALPHA,
            )])
            .with_depth(DepthState {
                format: depth32(),
                write: true,
                compare: 5,
            })
            .with_topology(PrimitiveTopology::Quads);
        cloud.validate().expect("cloud descriptor is legal");

        let blend = blend_state_descriptor(&cloud).expect("blend state");
        // No alpha-to-coverage: coverage is realised by the blend, not by a sample mask.
        assert!(!blend.AlphaToCoverageEnable.as_bool());
        assert!(blend.IndependentBlendEnable.as_bool());
        let target = blend.RenderTarget[0];
        assert!(target.BlendEnable.as_bool());
        // TRANSLUCENT = (SRC_ALPHA, INV_SRC_ALPHA) for colour, (ONE, INV_SRC_ALPHA) for alpha.
        assert_eq!(target.SrcBlend, D3D12_BLEND_SRC_ALPHA);
        assert_eq!(target.DestBlend, D3D12_BLEND_INV_SRC_ALPHA);
        assert_eq!(target.BlendOp, D3D12_BLEND_OP_ADD);
        assert_eq!(target.SrcBlendAlpha, D3D12_BLEND_ONE);
        assert_eq!(target.DestBlendAlpha, D3D12_BLEND_INV_SRC_ALPHA);
        assert_eq!(target.BlendOpAlpha, D3D12_BLEND_OP_ADD);
        assert_eq!(target.RenderTargetWriteMask, 0x0F);
        assert!(!blend.RenderTarget[1].BlendEnable.as_bool());

        // DepthStencilState.DEFAULT for reversed-Z: GREATER_EQUAL with depth writes on.
        let depth = depth_stencil_state(cloud.depth());
        assert!(depth.DepthEnable.as_bool());
        assert_eq!(depth.DepthWriteMask, D3D12_DEPTH_WRITE_MASK_ALL);
        assert_eq!(depth.DepthFunc, D3D12_COMPARISON_FUNC_GREATER_EQUAL);
        assert!(!depth.StencilEnable.as_bool());

        assert_eq!(cloud.render_target_count(), 1);
        // QUADS has no D3D12 topology: the pass is a triangle list (as in the oracle).
        assert_eq!(
            PrimitiveTopology::Quads.topology_type(),
            D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
        );
        assert_eq!(
            PrimitiveTopology::Quads.d3d12(),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST
        );
        // The VS derives every vertex; there is no vertex buffer to fetch.
        assert!(
            corrected_vertex_strides(cloud.vertex_elements())
                .expect("empty layout")
                .is_empty()
        );
        // RGBA8_UNORM blends, so the oracle's non-blendable guard must not fire here.
        assert!(is_blendable_format(DXGI_FORMAT_R8G8B8A8_UNORM));
    }

    #[test]
    fn dxgi_texel_sizes_cover_the_vertex_formats_and_reject_block_compression() {
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R32G32B32A32_FLOAT), Some(16));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R32G32B32_FLOAT), Some(12));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R32G32_FLOAT), Some(8));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R32_FLOAT), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R16G16B16A16_FLOAT), Some(8));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R16G16_FLOAT), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R16_FLOAT), Some(2));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R8G8B8A8_UNORM), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R8G8_UNORM), Some(2));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R8_UNORM), Some(1));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R10G10B10A2_UNORM), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_R11G11B10_FLOAT), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_D32_FLOAT), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_D24_UNORM_S8_UINT), Some(4));
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_D16_UNORM), Some(2));
        // BC formats are never vertex input.
        assert_eq!(dxgi_texel_bytes(DXGI_FORMAT_BC7_UNORM), None);
    }

    #[test]
    fn vertex_stride_is_derived_from_the_element_formats_not_from_the_caller() {
        // POSITION (12 B) + COLOUR (4 B) + UV (8 B) = 24 B, the client's entity format.
        let elements = vec![
            VertexElement::new(
                0,
                0,
                GpuFormat::try_new(46).expect("RGB32_FLOAT"),
                0,
                "POSITION",
            ),
            VertexElement::new(
                1,
                0,
                GpuFormat::try_new(6).expect("RGBA8_UNORM"),
                12,
                "COLOR",
            ),
            VertexElement::new(2, 0, GpuFormat::try_new(45).expect("RG32_FLOAT"), 16, "UV"),
        ];
        let strides = corrected_vertex_strides(&elements).expect("strides");
        assert_eq!(strides.get(&0), Some(&24));
        // The Java stride is not an input to this computation at all.
        assert!(elements.iter().all(|element| element.semantic.is_some()));
    }

    #[test]
    fn semantic_names_split_the_numeric_suffix_into_the_index() {
        let element = VertexElement::new(0, 0, rgba8(), 0, "TEXCOORD2");
        assert_eq!(element.semantic_split(), ("TEXCOORD".to_owned(), 2));
        let element = VertexElement::new(0, 0, rgba8(), 0, "COLOR");
        assert_eq!(element.semantic_split(), ("COLOR".to_owned(), 0));
        let element = VertexElement::positional(3, 0, rgba8(), 0);
        assert_eq!(element.semantic_split(), ("TEXCOORD".to_owned(), 3));
        let element = VertexElement::new(0, 0, rgba8(), 0, "12");
        assert_eq!(element.semantic_split(), ("TEXCOORD".to_owned(), 0));
    }

    #[test]
    fn vertex_slot_outside_the_sixteen_slots_is_rejected() {
        let elements = vec![VertexElement::positional(0, 16, rgba8(), 0)];
        assert!(matches!(
            corrected_vertex_strides(&elements),
            Err(PipelineError::VertexSlotOutOfRange {
                slot: 16,
                max: 16,
                ..
            })
        ));
    }

    #[test]
    fn binding_kinds_round_trip_and_choose_the_static_sampler() {
        for ordinal in 0..=7u8 {
            let kind = BindingKind::from_ordinal(ordinal).expect("ordinal");
            assert_eq!(kind.ordinal(), ordinal);
        }
        assert_eq!(BindingKind::from_ordinal(8), None);
        assert_eq!(
            BindingKind::Texture.static_sampler(),
            Some(StaticSamplerPreset::PointWrap)
        );
        assert_eq!(
            BindingKind::SampledImage.static_sampler(),
            Some(StaticSamplerPreset::LinearClamp)
        );
        assert_eq!(
            BindingKind::VoxelLod.static_sampler(),
            Some(StaticSamplerPreset::PointMipLinearClamp)
        );
        assert_eq!(
            BindingKind::Noise3d.static_sampler(),
            Some(StaticSamplerPreset::LinearWrap)
        );
        assert_eq!(BindingKind::TexelBuffer.static_sampler(), None);
        assert!(BindingKind::StorageBuffer.is_uav());
        assert!(!BindingKind::BufferView.is_uav());
        assert!(BindingKind::BufferView.is_srv());
        assert_eq!(
            BindingKind::BufferView.class(),
            BindingClass::StructuredBuffer
        );
    }

    #[test]
    fn graphics_root_plan_places_cbv_then_srv_then_uav_tables() {
        let bindings = vec![
            ShaderBinding::new(BindingKind::ConstantBuffer, 0),
            ShaderBinding::new(BindingKind::ConstantBuffer, 1),
            ShaderBinding::new(BindingKind::Texture, 0),
            ShaderBinding::new(BindingKind::Texture, 1),
            ShaderBinding::new(BindingKind::StorageBuffer, 0),
        ];
        let plan = RootSignaturePlan::graphics(&bindings, &[], &[]).expect("plan");
        assert_eq!(plan.cbv_count(), 2);
        assert_eq!(plan.srv_count(), 2);
        assert_eq!(plan.uav_count(), 1);
        let layout = plan.layout();
        assert_eq!(layout.cbv_count, 2);
        assert_eq!(layout.srv_table, Some(2));
        assert_eq!(layout.uav_table, Some(3));
        assert_eq!(layout.root_constants, None);
        // Two static samplers, one per texture binding.
        assert_eq!(plan.static_samplers().len(), 2);
        assert_eq!(
            plan.static_samplers()[0],
            (0, StaticSamplerPreset::PointWrap)
        );
    }

    #[test]
    fn graphics_root_plan_appends_the_reflected_extra_registers_at_the_table_tail() {
        let bindings = vec![ShaderBinding::new(BindingKind::Texture, 0)];
        let plan = RootSignaturePlan::graphics(&bindings, &[4], &[2]).expect("plan");
        assert_eq!(plan.srv_registers(), &[0, 4]);
        assert_eq!(plan.uav_registers(), &[2]);
        // The table tail is exactly the extra registers, in the same order the filler writes
        // NULL descriptors into (`PushTableLayout`).
        let layout = PushTableLayout::new(1, 0, 1, 1).expect("layout");
        assert_eq!(layout.total(), 3);
        assert_eq!(layout.srv_range().expect("srv range").count(), 2);
        assert_eq!(layout.uav_range().expect("uav range").count(), 1);
    }

    #[test]
    fn duplicate_registers_are_rejected_in_every_table() {
        let sv = vec![
            ShaderBinding::new(BindingKind::Texture, 0),
            ShaderBinding::new(BindingKind::Texture, 0),
        ];
        assert!(matches!(
            RootSignaturePlan::graphics(&sv, &[], &[]),
            Err(PipelineError::DuplicateRegister {
                kind: "SRV",
                register: 0
            })
        ));
        let uav = vec![
            ShaderBinding::new(BindingKind::StorageBuffer, 1),
            ShaderBinding::new(BindingKind::StorageBuffer, 1),
        ];
        assert!(matches!(
            RootSignaturePlan::graphics(&uav, &[], &[]),
            Err(PipelineError::DuplicateRegister {
                kind: "UAV",
                register: 1
            })
        ));
        // A reflected register that the binding table already declares is a duplicate too:
        // the range would be emitted twice and the table would shift by one.
        let declared = vec![ShaderBinding::new(BindingKind::Texture, 0)];
        assert!(matches!(
            RootSignaturePlan::graphics(&declared, &[0], &[]),
            Err(PipelineError::DuplicateRegister {
                kind: "SRV",
                register: 0
            })
        ));
        // The same register number in different spaces (t0 and u0) is legal.
        let both = vec![
            ShaderBinding::new(BindingKind::Texture, 0),
            ShaderBinding::new(BindingKind::StorageBuffer, 0),
        ];
        assert!(RootSignaturePlan::graphics(&both, &[], &[]).is_ok());
    }

    #[test]
    fn compute_plan_budget_is_64_dwords_and_binding_count_is_capped() {
        let plan = ComputeRootPlan::new(3, 2, 48).expect("plan");
        assert_eq!(plan.descriptors_per_slot(), 5);
        assert_eq!(plan.const_count(), 48);
        let layout = plan.layout();
        assert_eq!(layout.root_constants, Some(0));
        assert_eq!(layout.srv_table, Some(1));
        assert_eq!(layout.cbv_count, 0);
        // 64 DWORDs is legal; 65 is not (`E_INVALIDARG` with no message, CONTRACTS.md §5).
        // Constants alone are not the budget: the merged SRV/UAV table costs one more DWORD, so
        // 64 constants *with* a table is 65 and must be rejected at plan time. 63 + table = 64.
        assert!(
            ComputeRootPlan::new(0, 0, 64).is_ok(),
            "64 constants, no table"
        );
        assert!(
            ComputeRootPlan::new(2, 1, 63).is_ok(),
            "63 constants + table = 64"
        );
        assert!(matches!(
            ComputeRootPlan::new(2, 1, 64),
            Err(PipelineError::RootSignatureBudget {
                dwords: 65,
                limit: 64,
                ..
            })
        ));
        // 65 constants stay rejected by the constant layout itself.
        assert!(matches!(
            ComputeRootPlan::new(0, 0, 65),
            Err(PipelineError::ComputeConstants {
                dwords: 65,
                limit: 64
            })
        ));
        assert!(matches!(
            ComputeRootPlan::new(31, 30, 0),
            Err(PipelineError::ComputeBindings { .. })
        ));
        // No constants: the merged table takes root parameter 0.
        let plan = ComputeRootPlan::new(2, 1, 0).expect("plan");
        assert_eq!(plan.layout().root_constants, None);
        assert_eq!(plan.layout().srv_table, Some(0));
    }

    #[test]
    fn root_signature_cost_counts_tables_and_root_descriptors() {
        // The cost arithmetic the two plans share (CONTRACTS.md §5).
        assert_eq!(root_signature_cost(64, 0, 0), 64);
        assert_eq!(root_signature_cost(63, 1, 0), 64);
        assert_eq!(root_signature_cost(0, 1, 1), 3);
        assert_eq!(root_signature_cost(48, 2, 0), 50);
        assert_eq!(root_signature_cost(0, 2, 20), 42);
        // Graphics: the oracle's real signatures are far below the limit (8 CBVs + 2 tables).
        let bindings = [
            ShaderBinding::new(BindingKind::ConstantBuffer, 0),
            ShaderBinding::new(BindingKind::Texture, 0),
        ];
        assert!(RootSignaturePlan::graphics(&bindings, &[1], &[0]).is_ok());
    }

    #[test]
    fn description_validation_catches_empty_bytecode_and_bad_depth() {
        let mut description = desc();
        assert!(description.validate().is_ok());
        description = GraphicsPipelineDesc::new(Vec::new(), vec![1]);
        assert!(matches!(
            description.validate(),
            Err(PipelineError::EmptyShaderBytecode { stage: "vertex" })
        ));
        description = GraphicsPipelineDesc::new(vec![1], Vec::new());
        assert!(matches!(
            description.validate(),
            Err(PipelineError::EmptyShaderBytecode { stage: "pixel" })
        ));
        let color_depth = GraphicsPipelineDesc::new(vec![1], vec![2]).with_depth(DepthState {
            format: rgba8(),
            write: true,
            compare: 5,
        });
        assert!(matches!(
            color_depth.validate(),
            Err(PipelineError::DepthFormat { ordinal: 6 })
        ));
        let mut too_many = GraphicsPipelineDesc::new(vec![1], vec![2]);
        too_many = too_many.with_color_targets(vec![
            ColorTargetDescription::opaque(rgba8());
            MAX_RENDER_TARGETS + 1
        ]);
        assert!(matches!(
            too_many.validate(),
            Err(PipelineError::TooManyColorTargets { max: 8, .. })
        ));
        // A depth state on a real depth format validates.
        let valid = desc().with_depth(DepthConvention::REVERSED_Z.state(depth32(), true));
        assert!(valid.validate().is_ok());
    }

    #[test]
    fn render_target_count_stops_at_the_last_used_slot() {
        let description = GraphicsPipelineDesc::new(vec![1], vec![2]).with_color_targets(vec![
            ColorTargetDescription::opaque(rgba8()),
            ColorTargetDescription {
                format: None,
                write_mask: 0,
                blend: None,
            },
            ColorTargetDescription::opaque(rgba8()),
        ]);
        assert_eq!(description.render_target_count(), 3);
        let unused_only = GraphicsPipelineDesc::new(vec![1], vec![2]).with_color_targets(vec![
            ColorTargetDescription {
                format: None,
                write_mask: 0,
                blend: None,
            },
        ]);
        assert_eq!(unused_only.render_target_count(), 0);
    }

    #[test]
    fn pipeline_key_is_create_info_identity_not_a_name() {
        let a = desc();
        let b = desc().with_name("world/terrain");
        let c = desc().with_name("world/water");
        assert_eq!(PipelineKey::of(&a), PipelineKey::of(&b));
        assert_eq!(PipelineKey::of(&b), PipelineKey::of(&c));
        // Any PSO-visible change moves the key.
        let other_topology = desc().with_topology(PrimitiveTopology::Lines);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&other_topology));
        let other_target = desc().with_color_targets(vec![ColorTargetDescription::opaque(
            GpuFormat::try_new(1).expect("a different GpuFormat ordinal"),
        )]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&other_target));
        let other_vs = GraphicsPipelineDesc::new(vec![9, 9, 9, 9], vec![5, 6, 7, 8]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&other_vs));
        let blended = desc().with_color_targets(vec![ColorTargetDescription::blended(
            rgba8(),
            BlendState::ALPHA,
        )]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&blended));
        let with_depth = desc().with_depth(DepthConvention::REVERSED_Z.state(depth32(), true));
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&with_depth));
        let with_elements = desc().with_vertex_elements(vec![VertexElement::new(
            0,
            0,
            GpuFormat::try_new(46).expect("RGB32_FLOAT"),
            0,
            "POSITION",
        )]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&with_elements));
        let with_bindings = desc().with_bindings(vec![ShaderBinding::new(BindingKind::Texture, 0)]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&with_bindings));
        let with_extras = desc().with_extra_registers(vec![3], vec![]);
        assert_ne!(PipelineKey::of(&a), PipelineKey::of(&with_extras));
        // The digest is stable across calls.
        assert_eq!(PipelineKey::of(&a), PipelineKey::of(&a));
        assert_eq!(PipelineKey::of(&a).hex().len(), 33);
    }

    #[test]
    fn rasterizer_state_defaults_preserve_the_existing_pso_and_map_like_the_oracle() {
        // Before `RasterizerState` existed the PSO hard-coded solid/back/counter-clockwise.
        // That is the default, so an untouched descriptor keeps the exact same PSO.
        let default = RasterizerState::default();
        assert_eq!(default, RasterizerState::DEFAULT);
        assert_eq!(default.fill, FillMode::Solid);
        assert_eq!(default.cull, CullMode::Back);
        assert!(default.front_counter_clockwise);
        assert_eq!(desc().rasterizer(), RasterizerState::DEFAULT);

        // Oracle 4569-4581: the constant fields are the oracle's, only fill/cull/winding vary.
        let raster = default.to_d3d12();
        assert_eq!(raster.FillMode, D3D12_FILL_MODE_SOLID);
        assert_eq!(raster.CullMode, D3D12_CULL_MODE_BACK);
        assert!(raster.FrontCounterClockwise.as_bool());
        assert_eq!(raster.DepthBias, 0);
        assert_eq!(raster.DepthBiasClamp, 0.0);
        assert_eq!(raster.SlopeScaledDepthBias, 0.0);
        assert!(raster.DepthClipEnable.as_bool());
        assert!(!raster.MultisampleEnable.as_bool());
        assert!(!raster.AntialiasedLineEnable.as_bool());
        assert_eq!(raster.ForcedSampleCount, 0);
        assert_eq!(
            raster.ConservativeRaster,
            D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF
        );

        // The two ABI fields this type exists for: cullEnabled=false and polygonMode=WIREFRAME.
        let gui = RasterizerState {
            fill: FillMode::Solid,
            cull: CullMode::None,
            front_counter_clockwise: true,
        };
        assert_eq!(gui.to_d3d12().CullMode, D3D12_CULL_MODE_NONE);
        assert_eq!(gui.to_d3d12().FillMode, D3D12_FILL_MODE_SOLID);
        let wireframe = RasterizerState {
            fill: FillMode::Wireframe,
            ..default
        };
        assert_eq!(wireframe.to_d3d12().FillMode, D3D12_FILL_MODE_WIREFRAME);
        // A clockwise-front-face pipeline is expressible too (FrontCounterClockwise is a field,
        // not a constant, so the oracle's CCW default cannot be silently reintroduced).
        let clockwise = RasterizerState {
            front_counter_clockwise: false,
            ..default
        };
        assert!(!clockwise.to_d3d12().FrontCounterClockwise.as_bool());
    }

    #[test]
    fn fill_mode_and_cull_mode_follow_the_client_ordinals() {
        for ordinal in 0..FillMode::COUNT {
            let fill = FillMode::from_ordinal(ordinal).expect("ordinal");
            assert_eq!(fill.ordinal(), ordinal);
        }
        assert_eq!(FillMode::from_ordinal(2), None);
        assert_eq!(FillMode::from_ordinal(-1), None);
        assert_eq!(
            FillMode::from_ordinal(0),
            Some(FillMode::Solid),
            "PolygonMode.FILL"
        );
        assert_eq!(
            FillMode::from_ordinal(1),
            Some(FillMode::Wireframe),
            "PolygonMode.WIREFRAME"
        );
        assert_eq!(CullMode::from_enabled(false), CullMode::None);
        assert_eq!(CullMode::from_enabled(true), CullMode::Back);
        assert!(!CullMode::None.is_enabled());
        assert!(CullMode::Back.is_enabled());
        assert_eq!(CullMode::None.d3d12(), D3D12_CULL_MODE_NONE);
        assert_eq!(CullMode::Back.d3d12(), D3D12_CULL_MODE_BACK);
    }

    #[test]
    fn rasterizer_state_is_part_of_the_create_info_identity() {
        let base = desc();
        let no_cull = base.clone().with_rasterizer(RasterizerState {
            cull: CullMode::None,
            ..RasterizerState::DEFAULT
        });
        let wireframe = base.clone().with_rasterizer(RasterizerState {
            fill: FillMode::Wireframe,
            ..RasterizerState::DEFAULT
        });
        let clockwise = base.clone().with_rasterizer(RasterizerState {
            front_counter_clockwise: false,
            ..RasterizerState::DEFAULT
        });
        assert_ne!(base, no_cull);
        assert_ne!(base, wireframe);
        assert_ne!(base, clockwise);
        assert_ne!(PipelineKey::of(&base), PipelineKey::of(&no_cull));
        assert_ne!(PipelineKey::of(&base), PipelineKey::of(&wireframe));
        assert_ne!(PipelineKey::of(&base), PipelineKey::of(&clockwise));
        // A descriptor that spells out the default is still the same pipeline: the field, not
        // the builder call, is the identity.
        assert_eq!(
            PipelineKey::of(&base),
            PipelineKey::of(&base.clone().with_rasterizer(RasterizerState::DEFAULT))
        );
        // The name stays diagnostic-only with a non-default rasterizer too.
        assert_eq!(
            PipelineKey::of(&no_cull),
            PipelineKey::of(&no_cull.clone().with_name("gui/atlas"))
        );
        assert_eq!(no_cull.rasterizer().cull, CullMode::None);
        assert_eq!(wireframe.rasterizer().fill, FillMode::Wireframe);
    }

    #[test]
    fn identity_cache_hits_on_equal_descriptors_and_misses_on_collisions() {
        let mut cache: IdentityCache<u32> = IdentityCache::new();
        let first = Arc::new(desc().with_name("terrain"));
        assert!(cache.insert(Arc::clone(&first), Arc::new(7)));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.bucket_count(), 1);

        let renamed = desc().with_name("terrain-renamed");
        let hit = cache.lookup(&renamed);
        assert_eq!(hit.as_deref().copied(), Some(7));
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.stats().misses, 0);

        // A different descriptor gets its own bucket and never resolves to the first value.
        let other = desc().with_topology(PrimitiveTopology::Lines);
        assert!(cache.insert(Arc::new(other.clone()), Arc::new(9)));
        assert_eq!(cache.lookup(&desc()).as_deref().copied(), Some(7));
        assert_eq!(cache.lookup(&other).as_deref().copied(), Some(9));
        assert_eq!(cache.len(), 2);

        // Re-inserting an identical descriptor is refused (the caller keeps the existing one).
        assert!(!cache.insert(Arc::new(desc()), Arc::new(11)));
        assert_eq!(cache.len(), 2);

        // Eviction by descriptor identity.
        assert_eq!(cache.remove(&other), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.stats().evictions, 1);
        assert_eq!(cache.lookup(&other), None);
        // Clearing drops the rest and counts them.
        assert_eq!(cache.clear(), 1);
        assert!(cache.is_empty());
        assert_eq!(cache.stats().evictions, 2);
    }

    #[test]
    fn identity_cache_counts_digest_collisions_without_returning_a_wrong_value() {
        // A digest collision is the only way two different descriptors share a bucket. The
        // cache must count it and report a miss rather than hand back the wrong pipeline; the
        // fabricated bucket below is exactly that situation (the real 128-bit collision is
        // not reachable in a test).
        let mut cache: IdentityCache<u32> = IdentityCache::new();
        let first = desc();
        let second = desc().with_topology(PrimitiveTopology::Points);
        assert_ne!(PipelineKey::of(&first), PipelineKey::of(&second));
        let key = PipelineKey::of(&first);
        cache
            .entries
            .entry(key)
            .or_default()
            .push((Arc::new(second), Arc::new(3)));
        assert_eq!(cache.lookup(&first), None);
        assert_eq!(cache.stats().digest_collisions, 1);
        assert_eq!(cache.stats().misses, 1);
        // A renamed copy of the stored descriptor is an ordinary hit, not a collision.
        let renamed = desc().with_name("same content, new name");
        let mut cache: IdentityCache<u32> = IdentityCache::new();
        cache.insert(Arc::new(desc()), Arc::new(1));
        assert_eq!(cache.lookup(&renamed).as_deref().copied(), Some(1));
        assert_eq!(cache.stats().digest_collisions, 0);
    }

    #[test]
    fn root_signature_cache_key_ignores_creation_order() {
        let a =
            RootSignaturePlan::graphics(&[ShaderBinding::new(BindingKind::Texture, 0)], &[], &[])
                .expect("plan");
        let b =
            RootSignaturePlan::graphics(&[ShaderBinding::new(BindingKind::Texture, 0)], &[], &[])
                .expect("plan");
        assert_eq!(
            RootSignatureKey::Graphics(a.clone()),
            RootSignatureKey::Graphics(b)
        );
        let with_extra =
            RootSignaturePlan::graphics(&[ShaderBinding::new(BindingKind::Texture, 0)], &[1], &[])
                .expect("plan");
        assert_ne!(
            RootSignatureKey::Graphics(a.clone()),
            RootSignatureKey::Graphics(with_extra)
        );
        assert_ne!(
            RootSignatureKey::Graphics(a),
            RootSignatureKey::Compute(ComputeRootPlan::new(1, 0, 0).expect("plan"))
        );
        let mut cache = RootSignatureCache::new();
        assert!(
            cache
                .get(&RootSignatureKey::Graphics(
                    RootSignaturePlan::graphics(&[], &[], &[]).expect("plan")
                ))
                .is_none()
        );
        assert_eq!(cache.clear(), 0);
    }

    #[test]
    fn draw_binding_classes_match_the_binding_they_fill() {
        // Class-only test: constructing the real buffers needs a device, so the mapping from a
        // `BindingKind` to the class a draw binding must present is asserted directly.
        let kinds = [
            (BindingKind::ConstantBuffer, BindingClass::ConstantBuffer),
            (BindingKind::Texture, BindingClass::Texture),
            (BindingKind::SampledImage, BindingClass::Texture),
            (BindingKind::VoxelLod, BindingClass::Texture),
            (BindingKind::Noise3d, BindingClass::Texture),
            (BindingKind::TexelBuffer, BindingClass::TexelBuffer),
            (BindingKind::BufferView, BindingClass::StructuredBuffer),
            (BindingKind::StorageBuffer, BindingClass::StorageBuffer),
        ];
        for (kind, class) in kinds {
            assert_eq!(kind.class(), class);
        }
    }

    #[test]
    fn stride_bytes_is_non_zero_so_a_structured_view_cannot_be_stride_one() {
        assert!(StrideBytes::new(0).is_err());
        assert!(matches!(
            StrideBytes::new(0),
            Err(ContractError::ZeroStride)
        ));
        assert_eq!(StrideBytes::new(44).expect("stride").get(), 44);
    }

    /// The root-signature half of the pipeline layer against a real device.
    ///
    /// Needs a D3D12 device (lease-gated); it does not create a PSO because that needs
    /// finished DXBC bytecode from `redstone-shaders`:
    ///
    /// ```powershell
    /// python factory/cli.py lease acquire --kind gpu --owner w2-command --ttl 600 --json
    /// $env:DX12_WORKSPACE = (Get-Location).Path
    /// cargo test -p redstone-gpu -- --ignored root_signature_creation
    /// python factory/cli.py lease release --kind gpu --id <leaseId>
    /// ```
    #[test]
    #[ignore = "creates a D3D12 device and a root signature; run under the factory GPU lease"]
    fn root_signature_creation_requires_a_lease() {
        let device = crate::device::device_smoke_test().expect("device");
        let mut cache = RootSignatureCache::new();
        let plan = RootSignaturePlan::graphics(
            &[
                ShaderBinding::new(BindingKind::ConstantBuffer, 0),
                ShaderBinding::new(BindingKind::Texture, 0),
            ],
            &[],
            &[],
        )
        .expect("plan");
        let key = RootSignatureKey::Graphics(plan);
        let signature = cache.get_or_create(&device, &key).expect("root signature");
        assert_eq!(signature.layout().cbv_count, 1);
        assert_eq!(signature.layout().srv_table, Some(1));
        assert_eq!(signature.layout().uav_table, None);
        // The cache must return the same object, not create a second signature.
        let cached = cache.get_or_create(&device, &key).expect("cached");
        assert!(Arc::ptr_eq(&signature, &cached));
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.stats().misses, 1);
        // A compute signature with the 64-DWORD budget exercised must also create. The budget is
        // the whole signature: 63 constants + the merged table = 64. 64 constants + the table
        // costs 65 and `CreateRootSignature` rejects it with E_INVALIDARG, so the plan must refuse
        // it before the device call (GPU run RUN-20261214-141420-d69ea3 found the unlabelled
        // HRESULT when this probe still asked for 64 + table).
        assert!(matches!(
            ComputeRootPlan::new(2, 1, 64),
            Err(PipelineError::RootSignatureBudget {
                dwords: 65,
                limit: 64,
                ..
            })
        ));
        let compute = ComputeRootPlan::new(2, 1, 63).expect("compute plan: 63 constants + table");
        let compute_signature = cache
            .get_or_create(&device, &RootSignatureKey::Compute(compute))
            .expect("compute root signature");
        assert_eq!(compute_signature.layout().root_constants, Some(0));
        assert_eq!(compute_signature.layout().srv_table, Some(1));
        assert_eq!(cache.len(), 2);
        println!(
            "root signature probe ok: graphics=2 params, compute srv=2 uav=1 consts=63 + table, \
             cache hits={} misses={}",
            cache.stats().hits,
            cache.stats().misses
        );
    }
}
