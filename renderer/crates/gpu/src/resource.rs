//! Typed D3D12 resources: textures, buffers, samplers and view descriptions (W2, manifest C3),
//! plus the resource-state/barrier contract (W2, manifest C4 thin form).
//!
//! The oracle is `native/src/dx12_device.cpp` `createTexture` 1631, `createBuffer` 1717,
//! `createSampler` 1792, `createTextureView` 1830, `map/unmapBuffer` 1953/1989 and the state
//! tracker `transitionTo`/`transitionBufferTo`/`transitionTextureTo` 2388/2444/2476. Each hazard this
//! module encodes is a live incident, mapped in `renderer/docs/RESOURCES.md`:
//!
//! * **Optimized clear values are derived, never caller-supplied.** The oracle builds a matching
//!   `D3D12_CLEAR_VALUE` from the resource flags (`:1666-1683`), which removed the 23k
//!   `ClearRTV/ClearDSV` perf advisories under the validation layer. [`TextureDescription::clear_hint`]
//!   has no setter: the hint is a function of `(flags, format)` only.
//! * **Reverse-Z depth clears to 0**, the far plane (`:1677`). [`ClearHint::REVERSED_Z_FAR`] is the
//!   only depth hint this layer can produce.
//! * **Buffers are `Height == 1` with an explicit stride** and a 256-byte-aligned allocation width
//!   (`:1744-1754`). The stride/declared-size contract itself is [`crate::contracts::BufferDescription`];
//!   this module only turns it into a `D3D12_RESOURCE_DESC`.
//! * **A destroyed resource must outlive the fence of every command list that may reference it**
//!   (`:1911-1947`, the `kFenceBlockedByOpenList` sentinel): [`retire_required_fence`].
//! * **UPLOAD/READBACK heaps are never transitioned**; the oracle's suppression counter
//!   (`:2444-2473`, the S3 guard) is a typed outcome here, not an `if` at every call site.
//!
//! # What this module does *not* do
//!
//! It never submits GPU work and never opens a command list. `Barrier` values are a *plan*: W2
//! `cmd` owns the `ID3D12GraphicsCommandList` and encodes them (see [`Barrier`] for the
//! `ManuallyDrop` pitfall that encoding must avoid). Descriptor writes live in
//! [`crate::descriptor`]; heap budgets in [`crate::heap`].

#![allow(unsafe_code)] // CreateCommittedResource / Map / Unmap / SetName / view-description unions.

use std::collections::HashMap;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use thiserror::Error;

use std::ffi::c_void;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUFFER_SRV, D3D12_BUFFER_SRV_FLAG_NONE, D3D12_BUFFER_UAV, D3D12_BUFFER_UAV_FLAG_NONE,
    D3D12_CLEAR_VALUE, D3D12_CLEAR_VALUE_0, D3D12_COMPARISON_FUNC_NEVER,
    D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
    D3D12_DEPTH_STENCIL_VALUE, D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_DEPTH_STENCIL_VIEW_DESC_0,
    D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_DSV_DIMENSION_TEXTURE2DARRAY, D3D12_DSV_FLAG_NONE,
    D3D12_FILTER, D3D12_FILTER_ANISOTROPIC, D3D12_FILTER_MIN_MAG_MIP_LINEAR,
    D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
    D3D12_MEMORY_POOL_UNKNOWN, D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RENDER_TARGET_VIEW_DESC_0,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAGS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATES, D3D12_RTV_DIMENSION_TEXTURE2D,
    D3D12_RTV_DIMENSION_TEXTURE2DARRAY, D3D12_SAMPLER_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION, D3D12_SRV_DIMENSION_BUFFER,
    D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_SRV_DIMENSION_TEXTURE3D, D3D12_SRV_DIMENSION_TEXTURECUBE,
    D3D12_TEX2D_ARRAY_DSV, D3D12_TEX2D_ARRAY_RTV, D3D12_TEX2D_ARRAY_UAV, D3D12_TEX2D_DSV,
    D3D12_TEX2D_RTV, D3D12_TEX2D_SRV, D3D12_TEX2D_UAV, D3D12_TEX3D_SRV, D3D12_TEX3D_UAV,
    D3D12_TEXCUBE_SRV, D3D12_TEXTURE_ADDRESS_MODE, D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
    D3D12_TEXTURE_ADDRESS_MODE_WRAP, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    D3D12_UAV_DIMENSION, D3D12_UAV_DIMENSION_BUFFER, D3D12_UAV_DIMENSION_TEXTURE2D,
    D3D12_UAV_DIMENSION_TEXTURE2DARRAY, D3D12_UAV_DIMENSION_TEXTURE3D,
    D3D12_UNORDERED_ACCESS_VIEW_DESC, D3D12_UNORDERED_ACCESS_VIEW_DESC_0, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT,
    DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};

use windows::core::HSTRING;

use redstone_diag::{Level, counter, diag, evidence};

use crate::contracts::{BufferDescription, ContractError, D3D12_BUFFER_HEIGHT, StrideBytes};
use crate::device::{Device, formats};
use crate::error::{GpuError, Hr, hr_code};
use crate::footprint::{self, DxgiFormat};
use crate::heap::FENCE_BLOCKED_BY_OPEN_LIST;

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

static NEXT_RESOURCE_ID: AtomicU64 = AtomicU64::new(1);

/// A process-unique resource identity.
///
/// The oracle keyed transient-view caches on the `ID3D12Resource*` (`RtvDsvKey`,
/// `dx12_device.h:252-265`). A pointer is only unique while the object is alive: a freed resource's
/// address can be reused by the next allocation, which would let a stale cache entry return another
/// resource's descriptor. A monotonic id cannot alias, so [`crate::descriptor::FrameViewKey`] uses
/// this instead of the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceId(u64);

impl ResourceId {
    fn next() -> Self {
        Self(NEXT_RESOURCE_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// The numeric id.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Deterministic id for unit tests of the descriptor caches.
    #[cfg(test)]
    pub(crate) const fn for_test(value: u64) -> Self {
        Self(value)
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "id{}", self.0)
    }
}

static NEXT_TEXTURE_SERIAL: AtomicU64 = AtomicU64::new(0);
static NEXT_BUFFER_SERIAL: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A rejected resource creation, mapping or transition.
#[derive(Debug, Error)]
pub enum ResourceError {
    /// A D3D12 call failed.
    #[error(transparent)]
    Gpu(#[from] GpuError),

    /// A contract type rejected the value.
    #[error(transparent)]
    Contract(#[from] ContractError),

    /// The texture-copy footprint table rejected the format.
    #[error(transparent)]
    Footprint(#[from] footprint::FootprintError),

    /// The ordinal is outside the Java `GpuFormat` enum.
    #[error("GpuFormat ordinal {ordinal} is outside 0..={last}")]
    FormatOrdinalOutOfRange {
        /// Requested ordinal.
        ordinal: u32,
        /// Highest ordinal (`formats::LAST_ORDINAL`).
        last: u32,
    },

    /// A JNI `int` ordinal was negative.
    #[error("GpuFormat ordinal {ordinal} is negative")]
    NegativeFormatOrdinal {
        /// Requested ordinal.
        ordinal: i32,
    },

    /// The ordinal has no standalone DXGI texture format (`S8_UINT`).
    #[error("GpuFormat ordinal {ordinal} has no standalone DXGI texture format")]
    NoTextureFormat {
        /// Requested ordinal.
        ordinal: u32,
    },

    /// A D3D12 creation call reported success but returned no resource interface.
    #[error("{context} succeeded but returned no ID3D12Resource")]
    MissingResource {
        /// Static call-site label.
        context: &'static str,
    },

    /// A texture dimension was zero.
    #[error("{dimension} texture needs non-zero width/height/depth, got {width}x{height}x{depth}")]
    ZeroTextureDimension {
        /// Texture dimension.
        dimension: TextureDimension,
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
        /// Requested depth or array layers.
        depth: u32,
    },

    /// A texture was requested with zero mip levels.
    #[error("texture mip level count must be at least 1")]
    ZeroMipLevels,

    /// A texture was requested with more mip levels than its dimensions allow.
    #[error(
        "texture {width}x{height} allows at most {max} mip levels; {mip_levels} were requested"
    )]
    MipLevelsExceedDimensions {
        /// Requested mip levels.
        mip_levels: u32,
        /// Largest legal count.
        max: u32,
        /// Texture width.
        width: u32,
        /// Texture height.
        height: u32,
    },

    /// A dimension count did not fit the `u16` D3D12 field.
    #[error("{field} = {value} does not fit D3D12's u16 field (max {max})")]
    DimensionCountTooLarge {
        /// Field name.
        field: &'static str,
        /// Requested value.
        value: u32,
        /// Largest legal value.
        max: u32,
    },

    /// A cubemap-compatible texture was declared as a 3D volume.
    #[error("a CUBEMAP_COMPATIBLE texture must be a 2D texture, not a volume")]
    CubemapRequiresTexture2d,

    /// The usage bits and the declared dimension disagree.
    #[error(
        "texture dimension {dimension} disagrees with usage 0x{usage:03x}: VOLUME_3D is the only \
         bit that selects a dimension"
    )]
    UsageDimensionMismatch {
        /// Declared dimension.
        dimension: TextureDimension,
        /// Raw usage bits.
        usage: u32,
    },

    /// A UAV buffer was requested on a non-DEFAULT heap.
    #[error("a buffer with ALLOW_UNORDERED_ACCESS must live in the DEFAULT heap, not {heap}")]
    UavRequiresDefaultHeap {
        /// Requested heap.
        heap: HeapKind,
    },

    /// A map was requested without the matching usage bit.
    #[error("map for {access} needs {needed}, which this buffer's usage 0x{usage:03x} lacks")]
    MissingMapUsage {
        /// Requested access.
        access: MapAccess,
        /// Missing usage bit name.
        needed: &'static str,
        /// Raw buffer usage bits.
        usage: u32,
    },

    /// A buffer on a GPU-only heap was mapped.
    #[error("buffer lives in the {heap} heap; only UPLOAD and READBACK heaps are host visible")]
    NotHostVisible {
        /// Buffer heap.
        heap: HeapKind,
    },

    /// A map range was outside the declared buffer size.
    #[error("map range {offset}+{length} is outside the {size}-byte buffer")]
    MapRangeOutOfBounds {
        /// Requested offset.
        offset: u64,
        /// Requested length.
        length: u64,
        /// Declared buffer size.
        size: u64,
    },

    /// `ID3D12Resource::Map` returned a null pointer.
    #[error("ID3D12Resource::Map succeeded but returned a null pointer")]
    MapReturnedNull,

    /// A view mip range was empty or outside the texture.
    #[error("view mip range {base_mip}+{mip_levels} is outside a {texture_mip_levels}-mip texture")]
    ViewMipRangeOutOfBounds {
        /// First mip of the view.
        base_mip: u32,
        /// Mip count of the view.
        mip_levels: u32,
        /// Mip count of the texture.
        texture_mip_levels: u32,
    },

    /// A view was requested at a mip the texture does not have.
    #[error("view mip {mip} is outside a {texture_mip_levels}-mip texture")]
    ViewMipOutOfBounds {
        /// Requested mip.
        mip: u32,
        /// Mip count of the texture.
        texture_mip_levels: u32,
    },

    /// A single-mip view was requested with a zero mip count.
    #[error("a view must cover at least one mip level")]
    ZeroViewMipLevels,

    /// An RTV was requested for a depth texture.
    #[error("a depth-format texture (DXGI {format}) needs a DSV, not an RTV")]
    RtvOnDepthTexture {
        /// Texture DXGI format ordinal.
        format: i32,
    },

    /// A DSV was requested for a colour texture.
    #[error("a colour-format texture (DXGI {format}) cannot have a DSV")]
    DsvOnColorTexture {
        /// Texture DXGI format ordinal.
        format: i32,
    },

    /// An RTV was requested for a 3D volume.
    #[error("a 3D volume has no RTV dimension in this renderer; render into a 2D slice")]
    RtvOnVolumeTexture,

    /// A UAV was requested for a depth-format texture.
    #[error(
        "a depth-format texture (DXGI {format}) cannot be a UAV without a TYPELESS resource; \
         create the texture as a colour format instead"
    )]
    UavOnDepthTexture {
        /// Texture DXGI format ordinal.
        format: i32,
    },

    /// A UAV view was requested on a texture created without `ALLOW_UNORDERED_ACCESS`.
    #[error("texture usage 0x{usage:03x} lacks the UAV bit; CreateUnorderedAccessView would fail")]
    UavUsageMissing {
        /// Raw usage bits.
        usage: u32,
    },

    /// A buffer view's element count did not fit `u32`.
    #[error("buffer view spans {elements} elements, which does not fit D3D12's u32 field")]
    BufferViewTooLarge {
        /// Requested element count.
        elements: u64,
    },

    /// The row pitch of an upload layout did not fit `u32`.
    #[error("upload row pitch {pitch} does not fit D3D12's u32 RowPitch")]
    RowPitchTooLarge {
        /// Rounded pitch in bytes.
        pitch: u64,
    },

    /// A row write did not fit the compact row.
    #[error("row data is {provided} B but one row is {row_bytes} B")]
    RowDataTooLong {
        /// Bytes supplied.
        provided: usize,
        /// Bytes in one compact row.
        row_bytes: u32,
    },

    /// A row index was outside the upload layout.
    #[error("row {row} is outside the {rows}-row upload layout")]
    RowOutOfRange {
        /// Requested row.
        row: u32,
        /// Rows in the layout.
        rows: u32,
    },

    /// The upload layout does not fit the mapped buffer.
    #[error("upload layout needs {needed} B but the buffer is {size} B")]
    UploadLayoutTooLarge {
        /// Bytes the layout needs.
        needed: u64,
        /// Declared buffer size.
        size: u64,
    },
}

impl ResourceError {
    /// The raw HRESULT, when the error came from D3D12.
    pub fn hr(&self) -> Option<Hr> {
        match self {
            Self::Gpu(error) => error.hr(),
            _ => None,
        }
    }

    /// Whether the device was removed/hung/reset.
    pub fn is_device_lost(&self) -> bool {
        match self {
            Self::Gpu(error) => error.is_device_lost(),
            _ => false,
        }
    }
}

/// A rejected state transition (the resource cannot be in the requested state at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionError {
    /// A buffer was asked for a texture-only state.
    BufferUse {
        /// Rejected target.
        target: ResourceUse,
    },
    /// A colour texture was asked for a depth-only state.
    ColorTextureUse {
        /// Rejected target.
        target: ResourceUse,
    },
    /// A depth texture was asked for a colour-only state.
    DepthTextureUse {
        /// Rejected target.
        target: ResourceUse,
    },
    /// A transition targeted the acceleration-structure state.
    ///
    /// D3D12 only accepts `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` as a creation
    /// state; transitioning into it is invalid (debug layer ERROR 526 and a failed `Close`).
    AccelerationStructureTarget {
        /// The state the resource reported before the rejected transition.
        from: ResourceState,
    },
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferUse { target } => write!(
                f,
                "a buffer cannot be transitioned to {} (render-attachment state)",
                target.name()
            ),
            Self::ColorTextureUse { target } => {
                write!(
                    f,
                    "a colour texture cannot be transitioned to {}",
                    target.name()
                )
            }
            Self::DepthTextureUse { target } => {
                write!(
                    f,
                    "a depth texture cannot be transitioned to {}",
                    target.name()
                )
            }
            Self::AccelerationStructureTarget { from } => write!(
                f,
                "cannot transition from {from} into the acceleration-structure state: it is a \
                 creation-time state (create the buffer with \
                 BufferUsage::RAYTRACING_ACCELERATION)"
            ),
        }
    }
}

impl std::error::Error for TransitionError {}

/// Wrap a failed D3D12 creation call, appending the device-lost report when applicable.
fn resource_failure(
    device: &Device,
    context: &'static str,
    error: windows::core::Error,
) -> ResourceError {
    let hr = hr_code(&error);
    if redstone_diag::dred::is_device_lost_hr(hr) {
        let report = device.report_device_lost(context, hr);
        ResourceError::Gpu(GpuError::device_lost(context, hr, report))
    } else {
        ResourceError::Gpu(GpuError::Hresult { context, hr })
    }
}

/// Write an `ID3D12Object` debug name (the validation layer prints it, so a message can be traced to
/// a creation site — the ERROR 538 attribution path, `dx12_device.cpp:1697-1705`).
fn set_object_name(resource: &ID3D12Resource, name: &str) {
    // SAFETY: `ID3D12Resource` derefs to `ID3D12Object`; SetName copies the string and cannot fail
    // in a way that affects rendering.
    if let Err(error) = unsafe { resource.SetName(&HSTRING::from(name)) } {
        diag!(
            Level::Debug,
            "[dx12-gpu] SetName({name}) failed: HRESULT 0x{:08X}",
            hr_code(&error)
        );
    }
}

// ---------------------------------------------------------------------------
// Format ordinals
// ---------------------------------------------------------------------------

/// A Java `GpuFormat` ordinal, validated against the oracle's map.
///
/// [`crate::device::formats`] owns the ordinal → DXGI tables; this type only adds the "which range is
/// valid" contract so a bad ordinal fails here instead of silently becoming `DXGI_FORMAT_UNKNOWN`
/// (`createBuffer`'s caller would then create a typeless buffer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GpuFormat(u32);

impl GpuFormat {
    /// Highest valid ordinal (inclusive).
    pub const LAST_ORDINAL: u32 = formats::LAST_ORDINAL;

    /// Validate an ordinal.
    pub fn try_new(ordinal: u32) -> Result<Self, ResourceError> {
        if ordinal > Self::LAST_ORDINAL {
            return Err(ResourceError::FormatOrdinalOutOfRange {
                ordinal,
                last: Self::LAST_ORDINAL,
            });
        }
        Ok(Self(ordinal))
    }

    /// Validate a JNI `int` ordinal.
    pub fn from_java(ordinal: i32) -> Result<Self, ResourceError> {
        if ordinal < 0 {
            return Err(ResourceError::NegativeFormatOrdinal { ordinal });
        }
        Self::try_new(ordinal as u32)
    }

    /// The raw ordinal.
    pub const fn ordinal(self) -> u32 {
        self.0
    }

    /// The DXGI format for textures and views.
    pub fn texture_format(self) -> Result<DXGI_FORMAT, ResourceError> {
        formats::dxgi_format(self.0).ok_or(ResourceError::NoTextureFormat { ordinal: self.0 })
    }

    /// The DXGI format for vertex input elements (`RGB32_*` stays three-component, the P25 fix).
    pub fn vertex_format(self) -> Result<DXGI_FORMAT, ResourceError> {
        formats::vertex_dxgi_format(self.0)
            .ok_or(ResourceError::NoTextureFormat { ordinal: self.0 })
    }

    /// Whether the ordinal has a depth aspect.
    pub fn has_depth_aspect(self) -> bool {
        formats::has_depth_aspect(self.0)
    }
}

/// The SRV format for a depth-format texture.
///
/// A depth format cannot be used directly as an SRV format (the debug layer: "The format cannot be
/// used with a ShaderResource view"). The oracle remaps to the read-only member of the same family
/// (`dx12_device.cpp:1863-1870`); the resource keeps its depth format for DSV use.
pub fn depth_srv_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D16_UNORM => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Heaps, usage bits and clear hints
// ---------------------------------------------------------------------------

/// The D3D12 heap a resource lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapKind {
    /// GPU-exclusive (textures and UAV/vertex/uniform buffers).
    Default,
    /// CPU-writable staging heap (`GENERIC_READ` forever).
    Upload,
    /// CPU-readable staging heap (`COPY_DEST` forever).
    Readback,
}

impl HeapKind {
    /// The `D3D12_HEAP_TYPE` value.
    pub const fn d3d12(self) -> D3D12_HEAP_TYPE {
        match self {
            Self::Default => D3D12_HEAP_TYPE_DEFAULT,
            Self::Upload => D3D12_HEAP_TYPE_UPLOAD,
            Self::Readback => D3D12_HEAP_TYPE_READBACK,
        }
    }

    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Upload => "upload",
            Self::Readback => "readback",
        }
    }

    /// Whether resources in this heap may be transitioned.
    ///
    /// The oracle's `heapAllowsTransition` is DEFAULT-only (`dx12_device.cpp:2064-2066`): UPLOAD and
    /// READBACK resources are implicitly usable by every operation and a transition barrier on them is
    /// an ERROR at `Close` with the debug layer on.
    pub const fn allows_transition(self) -> bool {
        matches!(self, Self::Default)
    }

    /// The state a freshly created resource of this heap starts in
    /// (`initialStateFor`, `dx12_device.cpp:1603-1609`).
    pub const fn initial_state(self) -> ResourceState {
        match self {
            Self::Upload => ResourceState::GENERIC_READ,
            Self::Readback => ResourceState::COPY_DEST,
            Self::Default => ResourceState::COMMON,
        }
    }
}

impl fmt::Display for HeapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A texture dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureDimension {
    /// `D3D12_RESOURCE_DIMENSION_TEXTURE2D`; `DepthOrArraySize` is the array layer count.
    Texture2d,
    /// `D3D12_RESOURCE_DIMENSION_TEXTURE3D`; `DepthOrArraySize` is the volume depth.
    Volume3d,
}

impl TextureDimension {
    /// The `D3D12_RESOURCE_DIMENSION` value.
    pub const fn d3d12(self) -> D3D12_RESOURCE_DIMENSION {
        match self {
            Self::Texture2d => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Self::Volume3d => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        }
    }

    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Texture2d => "2d",
            Self::Volume3d => "3d",
        }
    }
}

impl fmt::Display for TextureDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Raw Java `GpuTexture` usage bits as the oracle receives them.
///
/// Bits 4/8/16 are the Java usage flags; bits 32/64 are the shadow-pack extensions the oracle added
/// (`dx12_device.cpp:1611-1623`, `:1642`). Bits 1/2 are transfer-use bits that D3D12 has no creation
/// flag for; they are accepted and ignored exactly like the oracle did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextureUsage(u32);

impl TextureUsage {
    /// Transfer-source bit (inert for creation).
    pub const COPY_SRC: u32 = 1;
    /// Transfer-destination bit (inert for creation).
    pub const COPY_DST: u32 = 2;
    /// `TEXTURE_BINDING`: the texture may be sampled.
    pub const TEXTURE_BINDING: u32 = 4;
    /// `RENDER_ATTACHMENT`: colour render target, or depth-stencil when the format has a depth aspect.
    pub const RENDER_ATTACHMENT: u32 = 8;
    /// `CUBEMAP_COMPATIBLE`: the SRV is a `TextureCube`.
    pub const CUBEMAP_COMPATIBLE: u32 = 16;
    /// Shadow-pack UAV bit (bit 32 of the Java int).
    pub const UAV: u32 = 32;
    /// Shadow-pack volume bit (bit 64 of the Java int): `sampler3D` noise volumes.
    pub const VOLUME_3D: u32 = 64;
    /// Every bit this layer interprets.
    pub const KNOWN_BITS: u32 = Self::COPY_SRC
        | Self::COPY_DST
        | Self::TEXTURE_BINDING
        | Self::RENDER_ATTACHMENT
        | Self::CUBEMAP_COMPATIBLE
        | Self::UAV
        | Self::VOLUME_3D;

    /// No usage flags.
    pub const NONE: Self = Self(0);
    /// Sampleable colour render target (`TEXTURE_BINDING | RENDER_ATTACHMENT`).
    pub const RENDER_TARGET: Self = Self(Self::TEXTURE_BINDING | Self::RENDER_ATTACHMENT);

    /// Wrap raw Java usage bits.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw Java usage bits.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Add usage bits.
    pub const fn with(self, bits: u32) -> Self {
        Self(self.0 | bits)
    }

    /// Whether every bit in `bits` is set.
    pub const fn contains(self, bits: u32) -> bool {
        self.0 & bits == bits
    }

    /// Bits this layer does not interpret (a future Java flag that would silently change creation).
    pub const fn unknown_bits(self) -> u32 {
        self.0 & !Self::KNOWN_BITS
    }

    /// `TEXTURE_BINDING`.
    pub const fn texture_binding(self) -> bool {
        self.contains(Self::TEXTURE_BINDING)
    }

    /// `RENDER_ATTACHMENT`.
    pub const fn render_attachment(self) -> bool {
        self.contains(Self::RENDER_ATTACHMENT)
    }

    /// `CUBEMAP_COMPATIBLE`.
    pub const fn cubemap_compatible(self) -> bool {
        self.contains(Self::CUBEMAP_COMPATIBLE)
    }

    /// `ALLOW_UNORDERED_ACCESS` is needed.
    pub const fn uav(self) -> bool {
        self.contains(Self::UAV)
    }

    /// `D3D12_RESOURCE_DIMENSION_TEXTURE3D`.
    pub const fn volume_3d(self) -> bool {
        self.contains(Self::VOLUME_3D)
    }
}

/// Raw Java `GpuBuffer` usage bits as the oracle receives them.
///
/// Only three bits affect creation: `MAP_READ`/`MAP_WRITE` choose the heap (`pickBufferHeapType`,
/// `dx12_device.cpp:1597-1601`) and `UAV` adds `ALLOW_UNORDERED_ACCESS` (`:1723-1726`). Every other
/// bit is preserved in [`Self::raw`] and never interpreted — the oracle did the same, so a Java bit
/// this port does not model cannot change how a buffer is created.
///
/// [`Self::RAYTRACING_ACCELERATION`] is a **Rust-side** bit with no Java caller: the W4 scene
/// creates BLAS/TLAS storage, and D3D12 requires both `ALLOW_UNORDERED_ACCESS` and the
/// `RAYTRACING_ACCELERATION_STRUCTURE` *creation* state (a transition into that state is invalid).
/// The bit is deliberately outside the Java flag range the ABI forwards (1/2/8/32/1024), so a
/// future Java usage flag cannot silently create an acceleration structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct BufferUsage(u32);

impl BufferUsage {
    /// `MAP_READ`: CPU read-back (`READBACK` heap when `MAP_WRITE` is absent).
    pub const MAP_READ: u32 = 1;
    /// `MAP_WRITE`: CPU writable (`UPLOAD` heap).
    pub const MAP_WRITE: u32 = 2;
    /// Copy-use bit (the oracle's `usage & 8`; its own comments call it both `COPY_SRC` and
    /// `COPY_DST`, and creation never branches on it).
    pub const COPY: u32 = 8;
    /// Vertex-buffer bit (inert for creation).
    pub const VERTEX: u32 = 32;
    /// UAV bit (`kBufferUsageUav = 1024`, `dx12_device.h:675`).
    pub const UAV: u32 = 1024;
    /// Rust-only: the buffer is a BLAS/TLAS, created in the AS state (`0x400000`).
    pub const RAYTRACING_ACCELERATION: u32 = 2048;

    /// No usage flags.
    pub const NONE: Self = Self(0);
    /// CPU-writable staging buffer.
    pub const UPLOAD: Self = Self(Self::MAP_WRITE | Self::COPY);
    /// CPU-readable staging buffer.
    pub const READBACK: Self = Self(Self::MAP_READ | Self::COPY);

    /// Wrap raw Java usage bits.
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw Java usage bits.
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// Add usage bits.
    pub const fn with(self, bits: u32) -> Self {
        Self(self.0 | bits)
    }

    /// Whether every bit in `bits` is set.
    pub const fn contains(self, bits: u32) -> bool {
        self.0 & bits == bits
    }

    /// `MAP_READ`.
    pub const fn map_read(self) -> bool {
        self.contains(Self::MAP_READ)
    }

    /// `MAP_WRITE`.
    pub const fn map_write(self) -> bool {
        self.contains(Self::MAP_WRITE)
    }

    /// `kBufferUsageUav`.
    pub const fn uav(self) -> bool {
        // An acceleration structure is a UAV resource in D3D12
        // (`D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS` is required), so the flag derivation below
        // treats both bits the same. `raw()` still reports exactly what the caller passed.
        self.contains(Self::UAV) || self.contains(Self::RAYTRACING_ACCELERATION)
    }

    /// Whether this buffer is a BLAS/TLAS.
    pub const fn raytracing(self) -> bool {
        self.contains(Self::RAYTRACING_ACCELERATION)
    }

    /// The bits this layer interprets for creation.
    pub const fn known_bits(self) -> u32 {
        self.0
            & (Self::MAP_READ
                | Self::MAP_WRITE
                | Self::COPY
                | Self::VERTEX
                | Self::UAV
                | Self::RAYTRACING_ACCELERATION)
    }

    /// The heap the oracle picks for these bits (`pickBufferHeapType`).
    pub const fn heap_kind(self) -> HeapKind {
        if self.map_write() {
            HeapKind::Upload
        } else if self.map_read() {
            HeapKind::Readback
        } else {
            HeapKind::Default
        }
    }
}

/// The `D3D12_CLEAR_VALUE` hint a render-target/depth-stencil texture is created with.
///
/// This is a *performance* hint only (the debug layer's WARNING 820/821 slow-clear path), but the
/// value must match the format and, for depth, the reverse-Z convention. It is derived from
/// `(flags, format)` inside [`TextureDescription`]; there is no caller setter, which is the contract
/// that keeps the 23k-advisory incident closed (`PORTING-MANIFEST-core.md` §4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClearHint {
    /// Colour hint, all-zero.
    Color([f32; 4]),
    /// Depth/stencil hint; the renderer is reverse-Z, so the only depth value it produces is 0.0.
    Depth {
        /// Depth clear value.
        depth: f32,
        /// Stencil clear value.
        stencil: u8,
    },
}

impl ClearHint {
    /// The colour hint the oracle uses for render targets (`dx12_device.cpp:1669-1673`).
    pub const COLOR_ZERO: Self = Self::Color([0.0, 0.0, 0.0, 0.0]);

    /// The depth hint the oracle uses: reverse-Z far plane, depth 0 (`dx12_device.cpp:1677`).
    pub const REVERSED_Z_FAR: Self = Self::Depth {
        depth: 0.0,
        stencil: 0,
    };

    /// The colour value, when this is a colour hint.
    pub const fn color_value(self) -> Option<[f32; 4]> {
        match self {
            Self::Color(color) => Some(color),
            Self::Depth { .. } => None,
        }
    }

    /// The depth value, when this is a depth hint.
    pub const fn depth_value(self) -> Option<f32> {
        match self {
            Self::Color(_) => None,
            Self::Depth { depth, .. } => Some(depth),
        }
    }

    /// The stencil value, when this is a depth hint.
    pub const fn stencil_value(self) -> Option<u8> {
        match self {
            Self::Color(_) => None,
            Self::Depth { stencil, .. } => Some(stencil),
        }
    }

    /// The `D3D12_CLEAR_VALUE` to pass to `CreateCommittedResource`.
    pub fn to_d3d12(self, format: DXGI_FORMAT) -> D3D12_CLEAR_VALUE {
        let anonymous = match self {
            Self::Color(color) => D3D12_CLEAR_VALUE_0 { Color: color },
            // SAFETY: writing a union variant is safe; the value is fully initialised.
            Self::Depth { depth, stencil } => D3D12_CLEAR_VALUE_0 {
                DepthStencil: D3D12_DEPTH_STENCIL_VALUE {
                    Depth: depth,
                    Stencil: stencil,
                },
            },
        };
        D3D12_CLEAR_VALUE {
            Format: format,
            Anonymous: anonymous,
        }
    }
}

// ---------------------------------------------------------------------------
// Texture description and creation
// ---------------------------------------------------------------------------

/// The typed form of the oracle's `createTexture(usage, format, width, height, depthOrLayers,
/// mipLevels)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDescription {
    dimension: TextureDimension,
    format: GpuFormat,
    width: u32,
    height: u32,
    depth_or_layers: u32,
    mip_levels: u32,
    usage: TextureUsage,
}

impl TextureDescription {
    /// A 2D texture, one layer, one mip.
    pub fn texture_2d(format: GpuFormat, width: u32, height: u32) -> Result<Self, ResourceError> {
        let description = Self {
            dimension: TextureDimension::Texture2d,
            format,
            width,
            height,
            depth_or_layers: 1,
            mip_levels: 1,
            usage: TextureUsage::NONE,
        };
        description.validate()?;
        Ok(description)
    }

    /// A 3D volume texture (`sampler3D` noise volumes), one mip.
    pub fn volume_3d(
        format: GpuFormat,
        width: u32,
        height: u32,
        depth: u32,
    ) -> Result<Self, ResourceError> {
        let description = Self {
            dimension: TextureDimension::Volume3d,
            format,
            width,
            height,
            depth_or_layers: depth,
            mip_levels: 1,
            usage: TextureUsage::from_raw(TextureUsage::VOLUME_3D),
        };
        description.validate()?;
        Ok(description)
    }

    /// The oracle's JNI entry point, ordinal and raw bits included.
    ///
    /// `depth_or_layers` is the array layer count for 2D and the volume depth for 3D, exactly as in
    /// `createTexture` (`dx12_device.cpp:1642-1649`). Zero dimensions and a zero mip count are clamped
    /// to 1 like the oracle's `std::max(1u, …)`: this is the ABI compatibility boundary, so it must
    /// not fail where the C++ build succeeded. The typed constructors (`texture_2d`, `volume_3d`,
    /// `with_*`) are the strict interface for Rust callers.
    pub fn from_java(
        format: i32,
        width: i32,
        height: i32,
        depth_or_layers: i32,
        mip_levels: i32,
        usage: i32,
    ) -> Result<Self, ResourceError> {
        let format = GpuFormat::from_java(format)?;
        let usage = TextureUsage::from_raw(usage.max(0) as u32);
        let dimension = if usage.volume_3d() {
            TextureDimension::Volume3d
        } else {
            TextureDimension::Texture2d
        };
        let description = Self {
            dimension,
            format,
            width: width.max(1) as u32,
            height: height.max(1) as u32,
            depth_or_layers: depth_or_layers.max(1) as u32,
            mip_levels: mip_levels.max(1) as u32,
            usage,
        };
        description.validate()?;
        Ok(description)
    }

    /// Replace the usage bits.
    ///
    /// The `VOLUME_3D` bit must agree with the declared dimension; a mismatch is an error rather than
    /// a silent strip, because `VOLUME_3D` is the only usage bit that selects a resource dimension
    /// (`createTexture`, `dx12_device.cpp:1642-1645`).
    pub fn with_usage(mut self, usage: TextureUsage) -> Result<Self, ResourceError> {
        self.usage = usage;
        self.validate()?;
        Ok(self)
    }

    /// Set the array layer count (2D) or volume depth (3D).
    pub fn with_depth_or_layers(mut self, depth_or_layers: u32) -> Result<Self, ResourceError> {
        self.depth_or_layers = depth_or_layers;
        self.validate()?;
        Ok(self)
    }

    /// Set the mip level count.
    pub fn with_mip_levels(mut self, mip_levels: u32) -> Result<Self, ResourceError> {
        self.mip_levels = mip_levels;
        self.validate()?;
        Ok(self)
    }

    /// Texture dimension.
    pub const fn dimension(&self) -> TextureDimension {
        self.dimension
    }

    /// Format ordinal.
    pub const fn format(&self) -> GpuFormat {
        self.format
    }

    /// Width in texels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in texels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Array layers (2D) or volume depth (3D).
    pub const fn depth_or_layers(&self) -> u32 {
        self.depth_or_layers
    }

    /// Mip levels.
    pub const fn mip_levels(&self) -> u32 {
        self.mip_levels
    }

    /// Usage bits.
    pub const fn usage(&self) -> TextureUsage {
        self.usage
    }

    /// Whether the format has a depth aspect.
    pub fn has_depth_aspect(&self) -> bool {
        self.format.has_depth_aspect()
    }

    /// The DXGI format, or the ordinal's typed rejection.
    pub fn dxgi_format(&self) -> Result<DXGI_FORMAT, ResourceError> {
        self.format.texture_format()
    }

    /// The largest mip count the dimensions allow (full chain down to 1x1).
    pub const fn max_mip_levels(&self) -> u32 {
        let mut largest = if self.width > self.height {
            self.width
        } else {
            self.height
        };
        if self.depth_or_layers > largest {
            largest = self.depth_or_layers;
        }
        if largest == 0 {
            0
        } else {
            u32::BITS - largest.leading_zeros()
        }
    }

    /// The `D3D12_RESOURCE_FLAGS` implied by the usage bits and the format.
    ///
    /// Mirrors `textureFlags` (`dx12_device.cpp:1611-1623`): a render attachment becomes
    /// `ALLOW_DEPTH_STENCIL` when the format has a depth aspect and `ALLOW_RENDER_TARGET` otherwise —
    /// never both.
    pub fn resource_flags(&self) -> D3D12_RESOURCE_FLAGS {
        let mut bits = 0i32;
        if self.usage.render_attachment() {
            if self.has_depth_aspect() {
                bits |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0;
            } else {
                bits |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0;
            }
        }
        if self.usage.uav() {
            bits |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        }
        if bits == 0 {
            D3D12_RESOURCE_FLAG_NONE
        } else {
            D3D12_RESOURCE_FLAGS(bits)
        }
    }

    /// The optimized-clear hint derived from the flags and the format, or `None`.
    ///
    /// This is the whole point of the type: a render target or depth target *always* gets a matching
    /// hint, and no caller can pass a different one.
    pub fn clear_hint(&self) -> Option<ClearHint> {
        if !self.usage.render_attachment() {
            return None;
        }
        if self.has_depth_aspect() {
            Some(ClearHint::REVERSED_Z_FAR)
        } else {
            Some(ClearHint::COLOR_ZERO)
        }
    }

    /// Validate the description.
    pub fn validate(&self) -> Result<(), ResourceError> {
        if self.width == 0 || self.height == 0 || self.depth_or_layers == 0 {
            return Err(ResourceError::ZeroTextureDimension {
                dimension: self.dimension,
                width: self.width,
                height: self.height,
                depth: self.depth_or_layers,
            });
        }
        if self.mip_levels == 0 {
            return Err(ResourceError::ZeroMipLevels);
        }
        let max_mips = self.max_mip_levels();
        if self.mip_levels > max_mips {
            return Err(ResourceError::MipLevelsExceedDimensions {
                mip_levels: self.mip_levels,
                max: max_mips,
                width: self.width,
                height: self.height,
            });
        }
        if self.depth_or_layers > u32::from(u16::MAX) {
            return Err(ResourceError::DimensionCountTooLarge {
                field: "DepthOrArraySize",
                value: self.depth_or_layers,
                max: u32::from(u16::MAX),
            });
        }
        if self.mip_levels > u32::from(u16::MAX) {
            return Err(ResourceError::DimensionCountTooLarge {
                field: "MipLevels",
                value: self.mip_levels,
                max: u32::from(u16::MAX),
            });
        }
        if self.dimension == TextureDimension::Volume3d {
            if !self.usage.volume_3d() {
                return Err(ResourceError::UsageDimensionMismatch {
                    dimension: self.dimension,
                    usage: self.usage.raw(),
                });
            }
            if self.usage.cubemap_compatible() {
                return Err(ResourceError::CubemapRequiresTexture2d);
            }
        } else if self.usage.volume_3d() {
            return Err(ResourceError::UsageDimensionMismatch {
                dimension: self.dimension,
                usage: self.usage.raw(),
            });
        }
        Ok(())
    }

    /// The `D3D12_RESOURCE_DESC` for `CreateCommittedResource`.
    pub fn to_d3d12(&self) -> Result<D3D12_RESOURCE_DESC, ResourceError> {
        self.validate()?;
        let format = self.dxgi_format()?;
        let depth_or_layers = u16::try_from(self.depth_or_layers).map_err(|_| {
            ResourceError::DimensionCountTooLarge {
                field: "DepthOrArraySize",
                value: self.depth_or_layers,
                max: u32::from(u16::MAX),
            }
        })?;
        let mip_levels =
            u16::try_from(self.mip_levels).map_err(|_| ResourceError::DimensionCountTooLarge {
                field: "MipLevels",
                value: self.mip_levels,
                max: u32::from(u16::MAX),
            })?;
        Ok(D3D12_RESOURCE_DESC {
            Dimension: self.dimension.d3d12(),
            Alignment: 0,
            Width: u64::from(self.width),
            Height: self.height,
            DepthOrArraySize: depth_or_layers,
            MipLevels: mip_levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: self.resource_flags(),
        })
    }
}

/// A committed texture.
#[derive(Debug)]
pub struct Texture {
    id: ResourceId,
    serial: u64,
    resource: ID3D12Resource,
    description: TextureDescription,
    dxgi_format: DXGI_FORMAT,
    debug_name: String,
}

impl Texture {
    /// Create a committed `DEFAULT`-heap texture.
    ///
    /// The only texture creation path: the `D3D12_CLEAR_VALUE` hint and the resource flags are both
    /// derived from the description, so the optimized-clear contract cannot be bypassed.
    pub fn create(
        device: &Device,
        description: &TextureDescription,
    ) -> Result<Self, ResourceError> {
        description.validate()?;
        if description.usage.unknown_bits() != 0 {
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                diag!(
                    Level::Warn,
                    "[dx12-gpu] texture usage 0x{:03x} has bits this layer does not interpret \
                     (0x{:03x}); they are ignored exactly like the C++ oracle",
                    description.usage.raw(),
                    description.usage.unknown_bits()
                );
                counter!("gpu.texture.unknown_usage_bits").inc();
            }
        }
        let format = description.dxgi_format()?;
        let desc = description.to_d3d12()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let clear = description.clear_hint().map(|hint| hint.to_d3d12(format));
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: `desc`, `heap` and `clear` outlive the call; D3D12 returns an owned reference into
        // `resource` and the initial state is the oracle's COMMON for every texture.
        unsafe {
            device
                .raw_device()
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    clear
                        .as_ref()
                        .map(|value| value as *const D3D12_CLEAR_VALUE),
                    &mut resource,
                )
                .map_err(|error| {
                    resource_failure(device, "CreateCommittedResource(texture)", error)
                })?;
        }
        let resource = resource.ok_or(ResourceError::MissingResource {
            context: "CreateCommittedResource(texture)",
        })?;
        let serial = NEXT_TEXTURE_SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        let debug_name = format!(
            "dx12-tex#{serial} {}x{} fmt={} usage=0x{:x} mips={} layers={}",
            description.width,
            description.height,
            description.format.ordinal(),
            description.usage.raw(),
            description.mip_levels,
            description.depth_or_layers
        );
        set_object_name(&resource, &debug_name);
        counter!("gpu.texture.created").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] {debug_name} ({} heap, {})",
            HeapKind::Default.name(),
            if clear.is_some() {
                "optimized clear hint"
            } else {
                "no clear hint"
            }
        );
        if description.usage.render_attachment() {
            counter!("gpu.texture.render_attachment.created").inc();
        }
        Ok(Self {
            id: ResourceId::next(),
            serial,
            resource,
            description: *description,
            dxgi_format: format,
            debug_name,
        })
    }

    /// The raw resource, for the W2 command/copy/swapchain layers.
    pub fn raw(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// Process-unique identity.
    pub const fn id(&self) -> ResourceId {
        self.id
    }

    /// Creation serial (`gTextureSerial`, used by the `RTTEX#N` diagnostics).
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    /// The creation description.
    pub const fn description(&self) -> &TextureDescription {
        &self.description
    }

    /// The resolved DXGI format.
    pub const fn dxgi_format(&self) -> DXGI_FORMAT {
        self.dxgi_format
    }

    /// The `ID3D12Object` debug name written at creation.
    pub fn debug_name(&self) -> &str {
        &self.debug_name
    }

    /// Texture dimension.
    pub const fn dimension(&self) -> TextureDimension {
        self.description.dimension
    }

    /// Width in texels.
    pub const fn width(&self) -> u32 {
        self.description.width
    }

    /// Height in texels.
    pub const fn height(&self) -> u32 {
        self.description.height
    }

    /// Array layers (2D) or volume depth (3D).
    pub const fn depth_or_layers(&self) -> u32 {
        self.description.depth_or_layers
    }

    /// Mip levels.
    pub const fn mip_levels(&self) -> u32 {
        self.description.mip_levels
    }

    /// Usage bits.
    pub const fn usage(&self) -> TextureUsage {
        self.description.usage
    }

    /// Whether the resource is a 3D volume.
    pub const fn is_volume(&self) -> bool {
        matches!(self.description.dimension, TextureDimension::Volume3d)
    }

    /// The state/legality shape this texture has.
    pub fn shape(&self) -> ResourceShape {
        if self.description.has_depth_aspect() {
            ResourceShape::DepthTexture
        } else {
            ResourceShape::ColorTexture
        }
    }

    /// The state a fresh texture starts in (`COMMON`, `dx12_device.cpp:1682`).
    pub const fn initial_state(&self) -> ResourceState {
        ResourceState::COMMON
    }
}

// ---------------------------------------------------------------------------
// Buffers
// ---------------------------------------------------------------------------

/// How a buffer is mapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MapAccess {
    /// CPU reads.
    Read,
    /// CPU writes.
    Write,
    /// CPU reads and writes.
    ReadWrite,
}

impl MapAccess {
    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::ReadWrite => "read+write",
        }
    }

    /// Whether CPU reads are part of the access.
    pub const fn needs_read(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    /// Whether CPU writes are part of the access.
    pub const fn needs_write(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }
}

impl fmt::Display for MapAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The `D3D12_RESOURCE_DESC` for a buffer.
///
/// `Height == 1`, `DepthOrArraySize == 1`, `MipLevels == 1`, `Layout = ROW_MAJOR`, and
/// `Width = description.allocation_width()` (the declared size rounded up to 256 B), exactly like
/// `createBuffer` (`dx12_device.cpp:1744-1754`). `Width` is the allocation, not the declared span:
/// [`BufferDescription::ffx_size`] stays the contract at the FFX boundary.
pub fn buffer_resource_desc(
    description: BufferDescription,
    flags: D3D12_RESOURCE_FLAGS,
) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: description.allocation_width(),
        Height: D3D12_BUFFER_HEIGHT,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    }
}

/// The `D3D12_RESOURCE_FLAGS` for a buffer (`createBuffer`, `dx12_device.cpp:1724-1726`).
pub fn buffer_resource_flags(usage: BufferUsage) -> D3D12_RESOURCE_FLAGS {
    if usage.uav() {
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
    } else {
        D3D12_RESOURCE_FLAG_NONE
    }
}

/// Validate a buffer map request without a device (the oracle's `mapBuffer` checks,
/// `dx12_device.cpp:1958-1965`).
pub fn validate_map_range(
    usage: BufferUsage,
    heap: HeapKind,
    size: u64,
    offset: u64,
    length: u64,
    access: MapAccess,
) -> Result<(), ResourceError> {
    if access.needs_read() && !usage.map_read() {
        return Err(ResourceError::MissingMapUsage {
            access,
            needed: "MAP_READ",
            usage: usage.raw(),
        });
    }
    if access.needs_write() && !usage.map_write() {
        return Err(ResourceError::MissingMapUsage {
            access,
            needed: "MAP_WRITE",
            usage: usage.raw(),
        });
    }
    if !matches!(heap, HeapKind::Upload | HeapKind::Readback) {
        return Err(ResourceError::NotHostVisible { heap });
    }
    let end = offset
        .checked_add(length)
        .ok_or(ResourceError::MapRangeOutOfBounds {
            offset,
            length,
            size,
        })?;
    if end > size {
        return Err(ResourceError::MapRangeOutOfBounds {
            offset,
            length,
            size,
        });
    }
    Ok(())
}

/// A committed buffer with an explicit stride/size contract.
#[derive(Debug)]
pub struct Buffer {
    id: ResourceId,
    serial: u64,
    resource: ID3D12Resource,
    description: BufferDescription,
    usage: BufferUsage,
    heap: HeapKind,
    initial_state: ResourceState,
    mapped_base: Option<*mut c_void>,
    debug_name: String,
}

impl Buffer {
    /// Create a committed buffer on the heap the usage bits select.
    pub fn create(
        device: &Device,
        usage: BufferUsage,
        description: BufferDescription,
    ) -> Result<Self, ResourceError> {
        let heap = usage.heap_kind();
        if usage.uav() && heap != HeapKind::Default {
            return Err(ResourceError::UavRequiresDefaultHeap { heap });
        }
        // D3D12 has exactly one creation-time acceleration-structure state; a transition into it
        // is invalid (debug layer ERROR 526). `BufferUsage::RAYTRACING_ACCELERATION` therefore
        // overrides the heap's default initial state. The declared size is the prebuild's
        // `ResultDataMaxSizeInBytes`, which is **not** guaranteed to be 256-aligned (the real
        // driver returns values like 5820); the 256-byte rule applies to the GPU virtual address,
        // which the allocation width (`allocation_width`, 256-aligned) already guarantees.
        let initial_state = if usage.raytracing() {
            ResourceState::RAYTRACING_ACCELERATION_STRUCTURE
        } else {
            heap.initial_state()
        };
        let desc = buffer_resource_desc(description, buffer_resource_flags(usage));
        let heap_properties = D3D12_HEAP_PROPERTIES {
            Type: heap.d3d12(),
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: the descriptors outlive the call; the initial state comes from `initialStateFor`
        // and there is no optimized clear value for buffers.
        unsafe {
            device
                .raw_device()
                .CreateCommittedResource(
                    &heap_properties,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    initial_state.d3d12(),
                    None,
                    &mut resource,
                )
                .map_err(|error| {
                    resource_failure(device, "CreateCommittedResource(buffer)", error)
                })?;
        }
        let resource = resource.ok_or(ResourceError::MissingResource {
            context: "CreateCommittedResource(buffer)",
        })?;
        let serial = NEXT_BUFFER_SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        let debug_name = format!(
            "dx12-buf#{serial} {}B usage=0x{:x} heap={}",
            description.size_bytes(),
            usage.raw(),
            heap.name()
        );
        set_object_name(&resource, &debug_name);
        counter!("gpu.buffer.created").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] {debug_name} stride={} alloc={} initial=0x{:x}",
            description.stride().get(),
            description.allocation_width(),
            initial_state.bits()
        );
        Ok(Self {
            id: ResourceId::next(),
            serial,
            resource,
            description,
            usage,
            heap,
            initial_state,
            mapped_base: None,
            debug_name,
        })
    }

    /// The raw resource.
    pub fn raw(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// Process-unique identity.
    pub const fn id(&self) -> ResourceId {
        self.id
    }

    /// Creation serial.
    pub const fn serial(&self) -> u64 {
        self.serial
    }

    /// The stride/size contract.
    pub const fn description(&self) -> BufferDescription {
        self.description
    }

    /// Usage bits.
    pub const fn usage(&self) -> BufferUsage {
        self.usage
    }

    /// Heap the buffer lives in.
    pub const fn heap(&self) -> HeapKind {
        self.heap
    }

    /// Declared byte span (`FfxApiResourceDescription::size`).
    pub const fn size(&self) -> u64 {
        self.description.size_bytes()
    }

    /// The `ID3D12Object` debug name written at creation.
    pub fn debug_name(&self) -> &str {
        &self.debug_name
    }

    /// State/legality shape.
    pub const fn shape(&self) -> ResourceShape {
        ResourceShape::Buffer
    }

    /// The state this buffer was created in.
    ///
    /// Normally the heap's `initialStateFor` (COMMON for DEFAULT, GENERIC_READ for UPLOAD,
    /// COPY_DEST for READBACK). A [`BufferUsage::RAYTRACING_ACCELERATION`] buffer is the one
    /// exception: it is created in
    /// [`ResourceState::RAYTRACING_ACCELERATION_STRUCTURE`], because D3D12 has no transition into
    /// that state.
    pub const fn initial_state(&self) -> ResourceState {
        self.initial_state
    }

    /// `ID3D12Resource::GetGPUVirtualAddress`. UPLOAD buffers have one too; READBACK buffers
    /// report 0 and must never be bound to a shader.
    pub fn gpu_virtual_address(&self) -> u64 {
        // SAFETY: the resource is live and GetGPUVirtualAddress takes no pointers.
        unsafe { self.resource.GetGPUVirtualAddress() }
    }

    /// Whether the buffer is currently mapped.
    pub const fn is_mapped(&self) -> bool {
        self.mapped_base.is_some()
    }

    /// Map `[offset, offset+length)` and return a CPU view of it.
    ///
    /// The mapping itself persists until [`Buffer::unmap`] or `Drop` (the oracle kept the base pointer
    /// in the object, `dx12_device.cpp:1967-1986`); the returned slice borrows `self` exclusively, so
    /// no second map can alias it in safe code.
    pub fn map<'a>(
        &'a mut self,
        access: MapAccess,
        offset: u64,
        length: u64,
    ) -> Result<MappedRange<'a>, ResourceError> {
        validate_map_range(
            self.usage,
            self.heap,
            self.description.size_bytes(),
            offset,
            length,
            access,
        )?;
        let base = self.ensure_mapped()?;
        debug_assert!(offset <= usize::MAX as u64 && length <= usize::MAX as u64);
        // SAFETY: `Map` returned a pointer to at least the resource's declared size; `offset+length`
        // was checked against that size above and the returned slice borrows `&mut self`, so no other
        // Rust reference to the mapping exists.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(base.cast::<u8>().add(offset as usize), length as usize)
        };
        counter!("gpu.buffer.map").inc();
        Ok(MappedRange { bytes })
    }

    /// Map an upload buffer as `height` rows of `width` texels and expose the 256-byte-pitched rows.
    ///
    /// This is the row-pitch contract of the S4/S5 upload path: a compact row of `row_bytes_for` bytes
    /// is written at `row * 256`, which is the only legal `D3D12_PLACED_SUBRESOURCE_FOOTPRINT` layout
    /// (`D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`, see [`crate::footprint`]).
    pub fn map_upload<'a>(
        &'a mut self,
        format: DxgiFormat,
        width: u32,
        height: u32,
    ) -> Result<MappedUpload<'a>, ResourceError> {
        let rows = UploadRows::new(format, width, height)?;
        if rows.byte_size() > self.description.size_bytes() {
            return Err(ResourceError::UploadLayoutTooLarge {
                needed: rows.byte_size(),
                size: self.description.size_bytes(),
            });
        }
        let range = self.map(MapAccess::Write, 0, rows.byte_size())?;
        Ok(MappedUpload { range, rows })
    }

    /// Unmap the buffer.
    pub fn unmap(&mut self) {
        if self.mapped_base.take().is_some() {
            // SAFETY: the buffer is live and was mapped by this object.
            unsafe { self.resource.Unmap(0, None) };
            counter!("gpu.buffer.unmap").inc();
        }
    }

    fn ensure_mapped(&mut self) -> Result<*mut c_void, ResourceError> {
        if let Some(base) = self.mapped_base {
            return Ok(base);
        }
        let mut base: *mut c_void = std::ptr::null_mut();
        // SAFETY: subresource 0 of a buffer; `None` read range matches the oracle's `Map(0, nullptr)`.
        //
        // A device-lost HRESULT surfaces here first after a TDR. This type does not own the `Device`
        // (only resources it created do), so the caller must convert it at its own submit site:
        // `Device::report_device_lost("mapBuffer", hr)` fills in the DRED breadcrumbs, exactly the
        // rule `renderer/docs/DEVICE.md` §5 states for `Queue`/`Fence` too.
        match unsafe {
            self.resource
                .Map(0, None, Some(&mut base as *mut *mut c_void))
        } {
            Ok(()) => {}
            Err(error) => {
                return Err(ResourceError::Gpu(GpuError::Hresult {
                    context: "ID3D12Resource::Map",
                    hr: hr_code(&error),
                }));
            }
        }
        if base.is_null() {
            return Err(ResourceError::MapReturnedNull);
        }
        self.mapped_base = Some(base);
        Ok(base)
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if self.mapped_base.is_some() {
            // SAFETY: the buffer is live and still mapped.
            unsafe { self.resource.Unmap(0, None) };
            self.mapped_base = None;
        }
    }
}

/// A mapped region of a [`Buffer`].
#[derive(Debug)]
pub struct MappedRange<'a> {
    bytes: &'a mut [u8],
}

impl MappedRange<'_> {
    /// The mapped bytes.
    pub fn as_slice(&self) -> &[u8] {
        self.bytes
    }

    /// The mapped bytes, mutably.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.bytes
    }

    /// Byte length of the mapping.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the mapping is zero bytes long.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl Deref for MappedRange<'_> {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.bytes
    }
}

impl DerefMut for MappedRange<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.bytes
    }
}

/// The row geometry of a compact texture upload staged in an UPLOAD buffer.
///
/// `row_bytes` is one compact row (`footprint::row_bytes_for`), `pitch` is that rounded up to
/// [`footprint::D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`], and `rows` is the number of *block* rows for a
/// BC format (`footprint::row_count_for`). The S4 incident was `row_bytes = texel_width *
/// blockSizeFor`, a 4x pitch for BC; using this type makes the wrong formula unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadRows {
    format: DxgiFormat,
    width: u32,
    height: u32,
    row_bytes: u32,
    pitch: u32,
    rows: u32,
    byte_size: u64,
}

impl UploadRows {
    /// Compute the staged row layout for a `width x height` texture.
    pub fn new(format: DxgiFormat, width: u32, height: u32) -> Result<Self, ResourceError> {
        if width == 0 || height == 0 {
            return Err(ResourceError::ZeroTextureDimension {
                dimension: TextureDimension::Texture2d,
                width,
                height,
                depth: 1,
            });
        }
        let row_bytes = footprint::row_bytes_for(format, width)?;
        let rows = footprint::row_count_for(format, height);
        let pitch = footprint::align_up_64(
            u64::from(row_bytes),
            u64::from(footprint::D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
        )?;
        let pitch = u32::try_from(pitch).map_err(|_| ResourceError::RowPitchTooLarge { pitch })?;
        let byte_size = u64::from(pitch) * u64::from(rows);
        Ok(Self {
            format,
            width,
            height,
            row_bytes,
            pitch,
            rows,
            byte_size,
        })
    }

    /// The staged format.
    pub const fn format(&self) -> DxgiFormat {
        self.format
    }

    /// Texel width.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Texel height.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Bytes in one compact row.
    pub const fn row_bytes(&self) -> u32 {
        self.row_bytes
    }

    /// 256-byte-aligned row pitch.
    pub const fn pitch(&self) -> u32 {
        self.pitch
    }

    /// Number of staged rows (block rows for BC formats).
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Total staged byte span (`pitch * rows`).
    pub const fn byte_size(&self) -> u64 {
        self.byte_size
    }

    /// Byte offset of `row` inside the staged buffer.
    pub fn row_offset(&self, row: u32) -> Result<u64, ResourceError> {
        if row >= self.rows {
            return Err(ResourceError::RowOutOfRange {
                row,
                rows: self.rows,
            });
        }
        Ok(u64::from(row) * u64::from(self.pitch))
    }

    /// Copy one compact row into `staging` at `row * pitch`, leaving the row padding untouched.
    pub fn write_row(
        &self,
        staging: &mut [u8],
        row: u32,
        data: &[u8],
    ) -> Result<(), ResourceError> {
        if data.len() > self.row_bytes as usize {
            return Err(ResourceError::RowDataTooLong {
                provided: data.len(),
                row_bytes: self.row_bytes,
            });
        }
        let offset = self.row_offset(row)? as usize;
        let end = offset + data.len();
        if end > staging.len() {
            return Err(ResourceError::UploadLayoutTooLarge {
                needed: end as u64,
                size: staging.len() as u64,
            });
        }
        staging[offset..end].copy_from_slice(data);
        Ok(())
    }
}

/// A mapped upload buffer plus its [`UploadRows`] geometry.
#[derive(Debug)]
pub struct MappedUpload<'a> {
    range: MappedRange<'a>,
    rows: UploadRows,
}

impl MappedUpload<'_> {
    /// The staged row geometry.
    pub const fn rows(&self) -> &UploadRows {
        &self.rows
    }

    /// The whole mapped byte span.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.range.as_mut_slice()
    }

    /// Write one compact row at its 256-byte-pitched offset.
    pub fn write_row(&mut self, row: u32, data: &[u8]) -> Result<(), ResourceError> {
        self.rows.write_row(self.range.as_mut_slice(), row, data)
    }
}

// ---------------------------------------------------------------------------
// Samplers
// ---------------------------------------------------------------------------

/// Texture address mode as the Java side expresses it (0 = repeat, anything else = clamp).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AddressMode {
    /// `D3D12_TEXTURE_ADDRESS_MODE_WRAP` (Java value 0).
    #[default]
    Repeat,
    /// `D3D12_TEXTURE_ADDRESS_MODE_CLAMP`.
    ClampToEdge,
}

impl AddressMode {
    /// The Java-encoding conversion (`createSampler`, `dx12_device.cpp:1799-1800`).
    pub const fn from_java(value: i32) -> Self {
        if value == 0 {
            Self::Repeat
        } else {
            Self::ClampToEdge
        }
    }

    /// The `D3D12_TEXTURE_ADDRESS_MODE` value.
    pub const fn d3d12(self) -> D3D12_TEXTURE_ADDRESS_MODE {
        match self {
            Self::Repeat => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            Self::ClampToEdge => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        }
    }

    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Repeat => "repeat",
            Self::ClampToEdge => "clamp",
        }
    }
}

/// Minification/magnification filter as the Java side expresses it (0 = nearest, 1 = linear).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FilterMode {
    /// Point sampling.
    #[default]
    Nearest,
    /// Linear sampling.
    Linear,
}

impl FilterMode {
    /// The Java-encoding conversion (`minFilter == 1`, `dx12_device.cpp:1809`).
    pub const fn from_java(value: i32) -> Self {
        if value == 1 {
            Self::Linear
        } else {
            Self::Nearest
        }
    }

    /// Lower-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Linear => "linear",
        }
    }
}

/// Default `MaxLOD` when the Java value is not positive (`dx12_device.cpp:1804`).
pub const DEFAULT_SAMPLER_MAX_LOD: f32 = 16.0;

/// `D3D12_REQ_MAXANISOTROPY`: the largest legal `MaxAnisotropy`.
pub const MAX_SAMPLER_ANISOTROPY: u32 = 16;

/// The typed form of `createSampler(addressU, addressV, minFilter, magFilter, maxAnisotropy, maxLod)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SamplerDescription {
    address_u: AddressMode,
    address_v: AddressMode,
    min_filter: FilterMode,
    mag_filter: FilterMode,
    max_anisotropy: u32,
    max_lod: f32,
}

impl SamplerDescription {
    /// A sampler with the given addressing and filters, isotropic and with the default max LOD.
    pub const fn new(
        address_u: AddressMode,
        address_v: AddressMode,
        min_filter: FilterMode,
        mag_filter: FilterMode,
    ) -> Self {
        Self {
            address_u,
            address_v,
            min_filter,
            mag_filter,
            max_anisotropy: 1,
            max_lod: DEFAULT_SAMPLER_MAX_LOD,
        }
    }

    /// The closest-filtering, repeat-addressed sampler.
    pub const fn nearest_repeat() -> Self {
        Self::new(
            AddressMode::Repeat,
            AddressMode::Repeat,
            FilterMode::Nearest,
            FilterMode::Nearest,
        )
    }

    /// The oracle's JNI entry point.
    pub fn from_java(
        address_u: i32,
        address_v: i32,
        min_filter: i32,
        mag_filter: i32,
        max_anisotropy: u32,
        max_lod: f32,
    ) -> Self {
        Self {
            address_u: AddressMode::from_java(address_u),
            address_v: AddressMode::from_java(address_v),
            min_filter: FilterMode::from_java(min_filter),
            mag_filter: FilterMode::from_java(mag_filter),
            max_anisotropy: max_anisotropy.max(1),
            max_lod: if max_lod > 0.0 {
                max_lod
            } else {
                DEFAULT_SAMPLER_MAX_LOD
            },
        }
    }

    /// U addressing.
    pub const fn address_u(&self) -> AddressMode {
        self.address_u
    }

    /// V addressing (`AddressW` is always clamp, like the oracle).
    pub const fn address_v(&self) -> AddressMode {
        self.address_v
    }

    /// Minification filter.
    pub const fn min_filter(&self) -> FilterMode {
        self.min_filter
    }

    /// Magnification filter.
    pub const fn mag_filter(&self) -> FilterMode {
        self.mag_filter
    }

    /// Requested anisotropy (0/1 = isotropic).
    pub const fn max_anisotropy(&self) -> u32 {
        self.max_anisotropy
    }

    /// Requested max LOD.
    pub const fn max_lod(&self) -> f32 {
        self.max_lod
    }

    /// The `D3D12_FILTER` the oracle derives (`dx12_device.cpp:1805-1811`).
    pub const fn filter(&self) -> D3D12_FILTER {
        if self.max_anisotropy > 1 {
            D3D12_FILTER_ANISOTROPIC
        } else if matches!(self.min_filter, FilterMode::Linear)
            || matches!(self.mag_filter, FilterMode::Linear)
        {
            D3D12_FILTER_MIN_MAG_MIP_LINEAR
        } else {
            D3D12_FILTER_MIN_MAG_MIP_POINT
        }
    }

    /// `MaxAnisotropy` clamped into `1..=16` (D3D12 rejects anything else).
    pub const fn effective_max_anisotropy(&self) -> u32 {
        if self.max_anisotropy > MAX_SAMPLER_ANISOTROPY {
            MAX_SAMPLER_ANISOTROPY
        } else if self.max_anisotropy == 0 {
            1
        } else {
            self.max_anisotropy
        }
    }

    /// `MaxLOD`, defaulting to 16 when the Java value is not positive.
    pub const fn effective_max_lod(&self) -> f32 {
        if self.max_lod > 0.0 {
            self.max_lod
        } else {
            DEFAULT_SAMPLER_MAX_LOD
        }
    }

    /// The `D3D12_SAMPLER_DESC` for `CreateSampler`.
    pub const fn to_d3d12(&self) -> D3D12_SAMPLER_DESC {
        D3D12_SAMPLER_DESC {
            Filter: self.filter(),
            AddressU: self.address_u.d3d12(),
            AddressV: self.address_v.d3d12(),
            // The oracle pins W to clamp; a 3D noise volume must not wrap in Z.
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: self.effective_max_anisotropy(),
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: self.effective_max_lod(),
        }
    }
}

impl Default for SamplerDescription {
    fn default() -> Self {
        Self::nearest_repeat()
    }
}

// ---------------------------------------------------------------------------
// View descriptions
// ---------------------------------------------------------------------------

/// A shader-resource view description (texture or buffer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SrvViewDescription {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    most_detailed_mip: u32,
    mip_levels: u32,
    first_element: u64,
    num_elements: u32,
    structure_stride: u32,
}

impl SrvViewDescription {
    /// A texture SRV over `[base_mip, base_mip+mip_levels)`.
    ///
    /// Depth formats are remapped to their read-only view format (`depth_srv_format`), a 3D volume
    /// becomes `Texture3D`, a cubemap-compatible texture becomes `TextureCube`, and everything else is
    /// `Texture2D` — the oracle's branch order (`dx12_device.cpp:1863-1897`).
    ///
    /// Takes the texture *description* rather than the texture so the view contract is unit-testable
    /// without a device; call sites pass `texture.description()`.
    pub fn for_texture(
        description: &TextureDescription,
        base_mip: u32,
        mip_levels: u32,
    ) -> Result<Self, ResourceError> {
        if mip_levels == 0 {
            return Err(ResourceError::ZeroViewMipLevels);
        }
        let texture_mips = description.mip_levels();
        let end =
            base_mip
                .checked_add(mip_levels)
                .ok_or(ResourceError::ViewMipRangeOutOfBounds {
                    base_mip,
                    mip_levels,
                    texture_mip_levels: texture_mips,
                })?;
        if base_mip >= texture_mips || end > texture_mips {
            return Err(ResourceError::ViewMipRangeOutOfBounds {
                base_mip,
                mip_levels,
                texture_mip_levels: texture_mips,
            });
        }
        let dimension = if description.dimension() == TextureDimension::Volume3d {
            D3D12_SRV_DIMENSION_TEXTURE3D
        } else if description.usage().cubemap_compatible() {
            D3D12_SRV_DIMENSION_TEXTURECUBE
        } else {
            D3D12_SRV_DIMENSION_TEXTURE2D
        };
        Ok(Self {
            format: depth_srv_format(description.dxgi_format()?),
            dimension,
            most_detailed_mip: base_mip,
            mip_levels,
            first_element: 0,
            num_elements: 0,
            structure_stride: 0,
        })
    }

    /// A texel-buffer SRV (`pushDescriptors` type 2, `dx12_device.cpp:5426-5437`).
    ///
    /// `element_bytes` comes from [`crate::footprint::DxgiFormat::block_size`] so the texel-buffer
    /// path and the copy path share one format table (`FOOTPRINT.md` §9).
    pub fn for_texel_buffer(
        format: GpuFormat,
        offset: u64,
        length: u64,
    ) -> Result<Self, ResourceError> {
        let dxgi = format.texture_format()?;
        let table = DxgiFormat::try_from_dxgi(dxgi.0 as u32)?;
        let element_bytes = u64::from(table.block_size().max(1));
        let num_elements = length / element_bytes;
        Ok(Self {
            format: dxgi,
            dimension: D3D12_SRV_DIMENSION_BUFFER,
            most_detailed_mip: 0,
            mip_levels: 0,
            first_element: offset / element_bytes,
            num_elements: u32::try_from(num_elements).map_err(|_| {
                ResourceError::BufferViewTooLarge {
                    elements: num_elements,
                }
            })?,
            structure_stride: 0,
        })
    }

    /// A structured-buffer SRV (`pushDescriptors` type 6, `dx12_device.cpp:5481-5490`).
    pub fn for_structured_buffer(
        stride: StrideBytes,
        offset: u64,
        length: u64,
    ) -> Result<Self, ResourceError> {
        let stride = u64::from(stride.get());
        let num_elements = length / stride;
        Ok(Self {
            format: DXGI_FORMAT_UNKNOWN,
            dimension: D3D12_SRV_DIMENSION_BUFFER,
            most_detailed_mip: 0,
            mip_levels: 0,
            first_element: offset / stride,
            num_elements: u32::try_from(num_elements).map_err(|_| {
                ResourceError::BufferViewTooLarge {
                    elements: num_elements,
                }
            })?,
            structure_stride: stride as u32,
        })
    }

    /// The view format.
    pub const fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    /// The SRV dimension.
    pub const fn dimension(&self) -> D3D12_SRV_DIMENSION {
        self.dimension
    }

    /// `MostDetailedMip`.
    pub const fn most_detailed_mip(&self) -> u32 {
        self.most_detailed_mip
    }

    /// `MipLevels`.
    pub const fn mip_levels(&self) -> u32 {
        self.mip_levels
    }

    /// `Buffer.FirstElement`.
    pub const fn first_element(&self) -> u64 {
        self.first_element
    }

    /// `Buffer.NumElements`.
    pub const fn num_elements(&self) -> u32 {
        self.num_elements
    }

    /// `Buffer.StructureByteStride`.
    pub const fn structure_stride(&self) -> u32 {
        self.structure_stride
    }

    /// The `D3D12_SHADER_RESOURCE_VIEW_DESC`.
    pub const fn to_d3d12(&self) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        let anonymous = if self.dimension.0 == D3D12_SRV_DIMENSION_TEXTURE3D.0 {
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_SRV {
                    MostDetailedMip: self.most_detailed_mip,
                    MipLevels: self.mip_levels,
                    ResourceMinLODClamp: 0.0,
                },
            }
        } else if self.dimension.0 == D3D12_SRV_DIMENSION_TEXTURECUBE.0 {
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D12_TEXCUBE_SRV {
                    MostDetailedMip: self.most_detailed_mip,
                    MipLevels: self.mip_levels,
                    ResourceMinLODClamp: 0.0,
                },
            }
        } else if self.dimension.0 == D3D12_SRV_DIMENSION_BUFFER.0 {
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: self.first_element,
                    NumElements: self.num_elements,
                    StructureByteStride: self.structure_stride,
                    Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                },
            }
        } else {
            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: self.most_detailed_mip,
                    MipLevels: self.mip_levels,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            }
        };
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: self.format,
            ViewDimension: self.dimension,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: anonymous,
        }
    }
}

/// An unordered-access view description (texture or buffer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UavViewDescription {
    format: DXGI_FORMAT,
    dimension: D3D12_UAV_DIMENSION,
    mip_slice: u32,
    first_array_slice: u32,
    array_size: u32,
    first_w_slice: u32,
    w_size: u32,
    first_element: u64,
    num_elements: u32,
    structure_stride: u32,
}

impl UavViewDescription {
    /// A texture UAV at `mip`.
    ///
    /// Depth formats are rejected: a depth texture can only be a UAV through a TYPELESS resource with
    /// a colour-format view, which this renderer does not create.
    ///
    /// Takes the texture *description* so the view contract is unit-testable without a device.
    pub fn for_texture(description: &TextureDescription, mip: u32) -> Result<Self, ResourceError> {
        if !description.usage().uav() {
            return Err(ResourceError::UavUsageMissing {
                usage: description.usage().raw(),
            });
        }
        if description.has_depth_aspect() {
            return Err(ResourceError::UavOnDepthTexture {
                format: description.dxgi_format()?.0,
            });
        }
        if mip >= description.mip_levels() {
            return Err(ResourceError::ViewMipOutOfBounds {
                mip,
                texture_mip_levels: description.mip_levels(),
            });
        }
        let layers = description.depth_or_layers();
        let (dimension, first_array_slice, array_size, first_w_slice, w_size) =
            if description.dimension() == TextureDimension::Volume3d {
                (D3D12_UAV_DIMENSION_TEXTURE3D, 0, 0, 0, layers)
            } else if layers > 1 {
                (D3D12_UAV_DIMENSION_TEXTURE2DARRAY, 0, layers, 0, 0)
            } else {
                (D3D12_UAV_DIMENSION_TEXTURE2D, 0, 0, 0, 0)
            };
        Ok(Self {
            format: description.dxgi_format()?,
            dimension,
            mip_slice: mip,
            first_array_slice,
            array_size,
            first_w_slice,
            w_size,
            first_element: 0,
            num_elements: 0,
            structure_stride: 0,
        })
    }

    /// A structured-buffer UAV (`pushDescriptors` type 5, `dx12_device.cpp:5455-5465`).
    pub fn for_structured_buffer(
        stride: StrideBytes,
        offset: u64,
        length: u64,
    ) -> Result<Self, ResourceError> {
        let stride = u64::from(stride.get());
        let num_elements = length / stride;
        Ok(Self {
            format: DXGI_FORMAT_UNKNOWN,
            dimension: D3D12_UAV_DIMENSION_BUFFER,
            mip_slice: 0,
            first_array_slice: 0,
            array_size: 0,
            first_w_slice: 0,
            w_size: 0,
            first_element: offset / stride,
            num_elements: u32::try_from(num_elements).map_err(|_| {
                ResourceError::BufferViewTooLarge {
                    elements: num_elements,
                }
            })?,
            structure_stride: stride as u32,
        })
    }

    /// The view format.
    pub const fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    /// The UAV dimension.
    pub const fn dimension(&self) -> D3D12_UAV_DIMENSION {
        self.dimension
    }

    /// `MipSlice`.
    pub const fn mip_slice(&self) -> u32 {
        self.mip_slice
    }

    /// `FirstArraySlice`.
    pub const fn first_array_slice(&self) -> u32 {
        self.first_array_slice
    }

    /// `ArraySize`.
    pub const fn array_size(&self) -> u32 {
        self.array_size
    }

    /// `Buffer.FirstElement`.
    pub const fn first_element(&self) -> u64 {
        self.first_element
    }

    /// `Buffer.NumElements`.
    pub const fn num_elements(&self) -> u32 {
        self.num_elements
    }

    /// `Buffer.StructureByteStride`.
    pub const fn structure_stride(&self) -> u32 {
        self.structure_stride
    }

    /// The `D3D12_UNORDERED_ACCESS_VIEW_DESC`.
    pub const fn to_d3d12(&self) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
        let anonymous = if self.dimension.0 == D3D12_UAV_DIMENSION_TEXTURE3D.0 {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_UAV {
                    MipSlice: self.mip_slice,
                    FirstWSlice: self.first_w_slice,
                    WSize: self.w_size,
                },
            }
        } else if self.dimension.0 == D3D12_UAV_DIMENSION_TEXTURE2DARRAY.0 {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_UAV {
                    MipSlice: self.mip_slice,
                    FirstArraySlice: self.first_array_slice,
                    ArraySize: self.array_size,
                    PlaneSlice: 0,
                },
            }
        } else if self.dimension.0 == D3D12_UAV_DIMENSION_BUFFER.0 {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: self.first_element,
                    NumElements: self.num_elements,
                    StructureByteStride: self.structure_stride,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                },
            }
        } else {
            D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: self.mip_slice,
                    PlaneSlice: 0,
                },
            }
        };
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: self.format,
            ViewDimension: self.dimension,
            Anonymous: anonymous,
        }
    }
}

/// A render-target view description.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtvViewDescription {
    format: DXGI_FORMAT,
    array_size: u32,
    mip_slice: u32,
}

impl RtvViewDescription {
    /// An RTV for `mip` (all array slices, like the oracle's `makeRtvDesc`, `:3046-3064`).
    ///
    /// Takes the texture *description* so the view contract is unit-testable without a device.
    pub fn for_texture(description: &TextureDescription, mip: u32) -> Result<Self, ResourceError> {
        if description.has_depth_aspect() {
            return Err(ResourceError::RtvOnDepthTexture {
                format: description.dxgi_format()?.0,
            });
        }
        if description.dimension() == TextureDimension::Volume3d {
            return Err(ResourceError::RtvOnVolumeTexture);
        }
        if mip >= description.mip_levels() {
            return Err(ResourceError::ViewMipOutOfBounds {
                mip,
                texture_mip_levels: description.mip_levels(),
            });
        }
        Ok(Self {
            format: description.dxgi_format()?,
            array_size: description.depth_or_layers(),
            mip_slice: mip,
        })
    }

    /// The view format.
    pub const fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    /// `ArraySize` (0 when the view is a single 2D slice).
    pub const fn array_size(&self) -> u32 {
        self.array_size
    }

    /// `MipSlice`.
    pub const fn mip_slice(&self) -> u32 {
        self.mip_slice
    }

    /// The `D3D12_RENDER_TARGET_VIEW_DESC`.
    pub const fn to_d3d12(&self) -> D3D12_RENDER_TARGET_VIEW_DESC {
        let (dimension, anonymous) = if self.array_size > 1 {
            (
                D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
                D3D12_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_RTV {
                        MipSlice: self.mip_slice,
                        FirstArraySlice: 0,
                        ArraySize: self.array_size,
                        PlaneSlice: 0,
                    },
                },
            )
        } else {
            (
                D3D12_RTV_DIMENSION_TEXTURE2D,
                D3D12_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_RTV {
                        MipSlice: self.mip_slice,
                        PlaneSlice: 0,
                    },
                },
            )
        };
        D3D12_RENDER_TARGET_VIEW_DESC {
            Format: self.format,
            ViewDimension: dimension,
            Anonymous: anonymous,
        }
    }
}

/// A depth-stencil view description.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DsvViewDescription {
    format: DXGI_FORMAT,
    array_size: u32,
    mip_slice: u32,
}

impl DsvViewDescription {
    /// A DSV for `mip` (all array slices, like the oracle's `makeDsvDesc`, `:3067-3083`).
    ///
    /// Takes the texture *description* so the view contract is unit-testable without a device.
    pub fn for_texture(description: &TextureDescription, mip: u32) -> Result<Self, ResourceError> {
        if !description.has_depth_aspect() {
            return Err(ResourceError::DsvOnColorTexture {
                format: description.dxgi_format()?.0,
            });
        }
        if mip >= description.mip_levels() {
            return Err(ResourceError::ViewMipOutOfBounds {
                mip,
                texture_mip_levels: description.mip_levels(),
            });
        }
        Ok(Self {
            format: description.dxgi_format()?,
            array_size: description.depth_or_layers(),
            mip_slice: mip,
        })
    }

    /// The view format.
    pub const fn format(&self) -> DXGI_FORMAT {
        self.format
    }

    /// `MipSlice`.
    pub const fn mip_slice(&self) -> u32 {
        self.mip_slice
    }

    /// The `D3D12_DEPTH_STENCIL_VIEW_DESC`.
    pub const fn to_d3d12(&self) -> D3D12_DEPTH_STENCIL_VIEW_DESC {
        let (dimension, anonymous) = if self.array_size > 1 {
            (
                D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: self.mip_slice,
                        FirstArraySlice: 0,
                        ArraySize: self.array_size,
                    },
                },
            )
        } else {
            (
                D3D12_DSV_DIMENSION_TEXTURE2D,
                D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_DSV {
                        MipSlice: self.mip_slice,
                    },
                },
            )
        };
        D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: self.format,
            ViewDimension: dimension,
            Flags: D3D12_DSV_FLAG_NONE,
            Anonymous: anonymous,
        }
    }
}

// ---------------------------------------------------------------------------
// Resource state and the transition contract (C4 thin form)
// ---------------------------------------------------------------------------

/// A D3D12 resource state bit set.
///
/// The numeric values are `D3D12_RESOURCE_STATES`; [`ResourceState::bits`] is what a validation line
/// prints and `d3d12()` is what `CreateCommittedResource`/the state tracker hands to D3D12. The
/// oracle's `stateNameFor` is [`ResourceState::name`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceState(u32);

impl ResourceState {
    /// `D3D12_RESOURCE_STATE_COMMON`.
    pub const COMMON: Self = Self(0);
    /// `D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER`.
    pub const VERTEX_AND_CONSTANT_BUFFER: Self = Self(1);
    /// `D3D12_RESOURCE_STATE_INDEX_BUFFER`.
    pub const INDEX_BUFFER: Self = Self(2);
    /// `D3D12_RESOURCE_STATE_RENDER_TARGET`.
    pub const RENDER_TARGET: Self = Self(4);
    /// `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`.
    pub const UNORDERED_ACCESS: Self = Self(8);
    /// `D3D12_RESOURCE_STATE_DEPTH_WRITE`.
    pub const DEPTH_WRITE: Self = Self(16);
    /// `D3D12_RESOURCE_STATE_DEPTH_READ`.
    pub const DEPTH_READ: Self = Self(32);
    /// `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`.
    pub const NON_PIXEL_SHADER_RESOURCE: Self = Self(64);
    /// `D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE`.
    pub const PIXEL_SHADER_RESOURCE: Self = Self(128);
    /// `D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT`.
    pub const INDIRECT_ARGUMENT: Self = Self(512);
    /// `D3D12_RESOURCE_STATE_COPY_DEST`.
    pub const COPY_DEST: Self = Self(1024);
    /// `D3D12_RESOURCE_STATE_COPY_SOURCE`.
    pub const COPY_SOURCE: Self = Self(2048);
    /// `NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE`, the oracle's `SHADER_RESOURCE`.
    pub const SHADER_RESOURCE: Self =
        Self(Self::NON_PIXEL_SHADER_RESOURCE.0 | Self::PIXEL_SHADER_RESOURCE.0);
    /// `D3D12_RESOURCE_STATE_GENERIC_READ` (UPLOAD-heap initial state).
    pub const GENERIC_READ: Self = Self(2755);
    /// `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` (4194304).
    ///
    /// This is a **creation-time** state only: D3D12 rejects a transition *into* it (debug layer
    /// ERROR 526, and the command list then fails `Close` with `E_INVALIDARG`), while transitions
    /// *out* of it are legal. It is created by [`BufferUsage::RAYTRACING_ACCELERATION`] and also
    /// does not decay at the end of a command list, so an AS stays traversable across frames.
    pub const RAYTRACING_ACCELERATION_STRUCTURE: Self = Self(0x0040_0000);

    /// The raw D3D12 bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// The `D3D12_RESOURCE_STATES` value.
    pub const fn d3d12(self) -> D3D12_RESOURCE_STATES {
        D3D12_RESOURCE_STATES(self.0 as i32)
    }

    /// The oracle's `stateNameFor` spelling (`dx12_device.cpp:2076-2095`).
    ///
    /// The match arms are the `D3D12_RESOURCE_STATES` literals because a `const` field access cannot
    /// be a pattern; the unit test `resource_state_bits_match_the_d3d12_constants` pins every value
    /// against the `windows` bindings.
    pub const fn name(self) -> &'static str {
        match self.0 {
            0 => "COMMON",
            1 => "VB_CB",
            2 => "IB",
            4 => "RT",
            8 => "UA",
            16 => "DEPTH_W",
            32 => "DEPTH_R",
            64 => "NPSR",
            128 => "PSR",
            192 => "SHADER_READ",
            1024 => "COPY_D",
            2048 => "COPY_S",
            512 => "INDIRECT",
            2755 => "GENERIC_READ",
            0x0040_0000 => "AS",
            _ => "COMBINED",
        }
    }

    /// Whether the state promotes implicitly to `COMMON` when a command list finishes.
    ///
    /// `RENDER_TARGET` and `DEPTH_WRITE` do not, which is why `endCommandList` must return them
    /// explicitly (`dx12_device.cpp:2713-2739`).
    pub const fn decays_to_common(self) -> bool {
        // RENDER_TARGET (4) and DEPTH_WRITE (16) are the only states the oracle restores
        // explicitly. Acceleration-structure state is sticky: the BLAS/TLAS built in one frame is
        // traversed by `DispatchRays` many frames later without a barrier, so treating it as
        // decaying would force a (rejected) transition back into the AS state.
        !matches!(self.0, 4 | 16 | 0x0040_0000)
    }

    /// Whether this is the ray-tracing acceleration-structure state.
    pub const fn is_raytracing_acceleration(self) -> bool {
        self.0 == Self::RAYTRACING_ACCELERATION_STRUCTURE.0
    }
}

impl fmt::Display for ResourceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What a pass wants to do with a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceUse {
    /// No binding: `COMMON`.
    Common,
    /// Sampled by any shader stage: `NON_PIXEL | PIXEL_SHADER_RESOURCE`.
    ShaderRead,
    /// Colour attachment: `RENDER_TARGET`.
    RenderTarget,
    /// Depth attachment with writes: `DEPTH_WRITE`.
    DepthWrite,
    /// Depth attachment, read-only: `DEPTH_READ`.
    DepthRead,
    /// Storage/UAV binding: `UNORDERED_ACCESS`.
    UnorderedAccess,
    /// Vertex or constant buffer: `VERTEX_AND_CONSTANT_BUFFER`.
    VertexOrConstant,
    /// Index buffer: `INDEX_BUFFER`.
    Index,
    /// Indirect argument buffer: `INDIRECT_ARGUMENT`.
    IndirectArgument,
    /// Copy source: `COPY_SOURCE`.
    CopySource,
    /// Copy destination: `COPY_DEST`.
    CopyDest,
    /// Acceleration-structure state: creation-time only (see
    /// [`ResourceState::RAYTRACING_ACCELERATION_STRUCTURE`]).
    AccelerationStructure,
    /// Present: `PRESENT` (numeric 0, distinct from `COMMON` only by intent).
    Present,
}

impl ResourceUse {
    /// The D3D12 state this use requires.
    pub const fn state(self) -> ResourceState {
        match self {
            Self::Common => ResourceState::COMMON,
            Self::ShaderRead => ResourceState::SHADER_RESOURCE,
            Self::RenderTarget => ResourceState::RENDER_TARGET,
            Self::DepthWrite => ResourceState::DEPTH_WRITE,
            Self::DepthRead => ResourceState::DEPTH_READ,
            Self::UnorderedAccess => ResourceState::UNORDERED_ACCESS,
            Self::VertexOrConstant => ResourceState::VERTEX_AND_CONSTANT_BUFFER,
            Self::Index => ResourceState::INDEX_BUFFER,
            Self::IndirectArgument => ResourceState::INDIRECT_ARGUMENT,
            Self::CopySource => ResourceState::COPY_SOURCE,
            Self::CopyDest => ResourceState::COPY_DEST,
            Self::AccelerationStructure => ResourceState::RAYTRACING_ACCELERATION_STRUCTURE,
            Self::Present => ResourceState::COMMON,
        }
    }

    /// Upper-case name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Common => "COMMON",
            Self::ShaderRead => "SHADER_READ",
            Self::RenderTarget => "RENDER_TARGET",
            Self::DepthWrite => "DEPTH_WRITE",
            Self::DepthRead => "DEPTH_READ",
            Self::UnorderedAccess => "UNORDERED_ACCESS",
            Self::VertexOrConstant => "VERTEX_OR_CONSTANT",
            Self::Index => "INDEX",
            Self::IndirectArgument => "INDIRECT_ARGUMENT",
            Self::CopySource => "COPY_SOURCE",
            Self::CopyDest => "COPY_DEST",
            Self::AccelerationStructure => "ACCELERATION_STRUCTURE",
            Self::Present => "PRESENT",
        }
    }
}

impl fmt::Display for ResourceUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The kind of resource a transition targets, for legality checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceShape {
    /// A buffer.
    Buffer,
    /// A texture whose format has no depth aspect.
    ColorTexture,
    /// A texture whose format has a depth aspect.
    DepthTexture,
}

impl ResourceShape {
    /// Whether `target` is a legal state for this shape.
    ///
    /// D3D12 would accept the illegal combinations at `CreateCommittedResource` time and fail (or
    /// silently misbehave) at draw time; the compile-time-free check keeps the invalid pairs out of
    /// the renderer's state tracker.
    pub const fn check_use(self, target: ResourceUse) -> Result<(), TransitionError> {
        match self {
            Self::Buffer => match target {
                ResourceUse::RenderTarget
                | ResourceUse::DepthWrite
                | ResourceUse::DepthRead
                | ResourceUse::Present => Err(TransitionError::BufferUse { target }),
                // AS state is a legal *state* for a buffer (its creation state), so the shape
                // check accepts it; `ResourceStateTracker::transition` rejects it as a transition
                // target when the resource is not already in it.
                ResourceUse::AccelerationStructure => Ok(()),
                _ => Ok(()),
            },
            Self::ColorTexture => match target {
                ResourceUse::DepthWrite
                | ResourceUse::DepthRead
                | ResourceUse::VertexOrConstant
                | ResourceUse::Index
                | ResourceUse::IndirectArgument
                | ResourceUse::AccelerationStructure => {
                    Err(TransitionError::ColorTextureUse { target })
                }
                _ => Ok(()),
            },
            Self::DepthTexture => match target {
                ResourceUse::RenderTarget
                | ResourceUse::VertexOrConstant
                | ResourceUse::Index
                | ResourceUse::IndirectArgument
                | ResourceUse::AccelerationStructure
                | ResourceUse::Present => Err(TransitionError::DepthTextureUse { target }),
                _ => Ok(()),
            },
        }
    }
}

static SUPPRESSION_LOGGED_UPLOAD: AtomicBool = AtomicBool::new(false);
static SUPPRESSION_LOGGED_READBACK: AtomicBool = AtomicBool::new(false);

/// One D3D12 barrier the command layer must encode.
///
/// `Barrier` is a *plan*: the W2 `cmd` module owns the open command list and the resource table, and
/// it is the only place a `D3D12_RESOURCE_BARRIER` is built. Note for that layer: in `windows` 0.101
/// `D3D12_RESOURCE_TRANSITION_BARRIER::pResource` is `ManuallyDrop<Option<ID3D12Resource>>`, so the
/// obvious `ManuallyDrop::new(Some(resource.clone()))` form leaks one `AddRef` per barrier if the
/// struct is simply dropped. Hold one owned reference for the call and recover it afterwards, or
/// keep the resource alive by other means; do not leak one reference per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    kind: BarrierKind,
    resource: ResourceId,
    before: ResourceState,
    after: ResourceState,
    subresource: u32,
}

/// What kind of barrier this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarrierKind {
    /// A transition barrier.
    Transition,
    /// A UAV barrier (write-after-read/write hazards inside `UNORDERED_ACCESS`).
    Uav,
}

impl Barrier {
    /// `D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES`: every transition this layer plans covers the whole
    /// resource (the oracle always passes the all-subresources sentinel, `dx12_device.cpp:2108-2110`).
    pub const ALL_SUBRESOURCES: u32 = u32::MAX;

    fn transition(resource: ResourceId, before: ResourceState, after: ResourceState) -> Self {
        debug_assert_ne!(before, after, "D3D12 rejects StateBefore == StateAfter");
        Self {
            kind: BarrierKind::Transition,
            resource,
            before,
            after,
            subresource: Self::ALL_SUBRESOURCES,
        }
    }

    fn uav(resource: ResourceId) -> Self {
        Self {
            kind: BarrierKind::Uav,
            resource,
            before: ResourceState::UNORDERED_ACCESS,
            after: ResourceState::UNORDERED_ACCESS,
            subresource: Self::ALL_SUBRESOURCES,
        }
    }

    /// Barrier kind.
    pub const fn kind(self) -> BarrierKind {
        self.kind
    }

    /// The resource this barrier targets.
    pub const fn resource(self) -> ResourceId {
        self.resource
    }

    /// `StateBefore` (equal to `StateAfter` for a UAV barrier).
    pub const fn before(self) -> ResourceState {
        self.before
    }

    /// `StateAfter` (equal to `StateBefore` for a UAV barrier).
    pub const fn after(self) -> ResourceState {
        self.after
    }

    /// `Subresource`.
    pub const fn subresource(self) -> u32 {
        self.subresource
    }

    /// Whether this is a UAV barrier.
    pub const fn is_uav(self) -> bool {
        matches!(self.kind, BarrierKind::Uav)
    }
}

/// A queue of planned barriers awaiting the command layer.
///
/// The oracle emits one `ResourceBarrier(1, &b)` per transition — there is no batching anywhere in
/// `dx12_device.cpp` — so "immediate flush" is [`BarrierQueue::take`] after a push. A multi-barrier
/// [`BarrierQueue::drain`] is legal D3D12 as long as no resource between them is read or written, and
/// is only a convenience for adjacent transitions.
#[derive(Debug, Default)]
pub struct BarrierQueue {
    pending: Vec<Barrier>,
}

impl BarrierQueue {
    /// Empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one barrier.
    pub fn push(&mut self, barrier: Barrier) {
        self.pending.push(barrier);
    }

    /// Queue several barriers.
    pub fn extend(&mut self, barriers: impl IntoIterator<Item = Barrier>) {
        self.pending.extend(barriers);
    }

    /// Queued barriers, in submission order.
    pub fn pending(&self) -> &[Barrier] {
        &self.pending
    }

    /// Number of queued barriers.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Remove and return the oldest barrier (the oracle's one-at-a-time flush).
    pub fn take(&mut self) -> Option<Barrier> {
        if self.pending.is_empty() {
            None
        } else {
            Some(self.pending.remove(0))
        }
    }

    /// Remove and return every queued barrier in submission order.
    pub fn drain(&mut self) -> Vec<Barrier> {
        std::mem::take(&mut self.pending)
    }
}

/// The transition the state tracker wants the command layer to encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransitionRequest {
    /// The resource.
    pub resource: ResourceId,
    /// Resource shape, for legality checks.
    pub shape: ResourceShape,
    /// Heap the resource lives in.
    pub heap: HeapKind,
    /// The state the resource was created in (texture `COMMON`, buffer `initialStateFor(heap)`).
    pub initial_state: ResourceState,
    /// What the caller is about to do.
    pub target: ResourceUse,
}

/// What the tracker decided about a transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionOutcome {
    /// Encode this barrier.
    Barrier(Barrier),
    /// The resource is already in the target state; no barrier (D3D12 rejects `from == to`).
    SuppressedSameState,
    /// The heap cannot be transitioned, so the transition was suppressed and counted (the S3 guard).
    SuppressedNonDefaultHeap {
        /// Heap that cannot be transitioned.
        heap: HeapKind,
        /// State the resource is in.
        from: ResourceState,
        /// State the caller asked for.
        to: ResourceState,
    },
}

/// Counters for [`ResourceStateTracker`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BarrierStats {
    /// Transition barriers emitted.
    pub emitted: u64,
    /// Transitions skipped because the resource was already in the target state.
    pub suppressed_same_state: u64,
    /// Transitions skipped because the heap cannot be transitioned (the S3 guard).
    pub suppressed_non_default_heap: u64,
    /// End-of-list restores to `COMMON`.
    pub end_of_list_restores: u64,
}

/// Tracks the current state of every DEFAULT-heap resource inside one command list.
///
/// The oracle keeps `ctx->resourceState`, clears it at `beginCommandList` and returns every tracked
/// resource to `COMMON` at `endCommandList` (`dx12_device.cpp:2671`, `:2713-2739`) because
/// `RENDER_TARGET`/`DEPTH_WRITE` do not decay. This type is the same machine with the S3 guard and the
/// "no barrier for `from == to`" rule built in, and with **no** public "barrier to COMMON" escape
/// hatch: the end-of-list flush is the only way back to `COMMON` (`PORTING-MANIFEST-core.md` §2).
#[derive(Debug, Default)]
pub struct ResourceStateTracker {
    states: HashMap<ResourceId, ResourceState>,
    stats: BarrierStats,
}

impl ResourceStateTracker {
    /// Empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of tracked resources.
    pub fn len(&self) -> usize {
        self.states.len()
    }

    /// Whether nothing is tracked.
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// Current tracked state, if any.
    pub fn state_of(&self, resource: ResourceId) -> Option<ResourceState> {
        self.states.get(&resource).copied()
    }

    /// Counters.
    pub const fn stats(&self) -> BarrierStats {
        self.stats
    }

    /// Start recording a new list: the previous list's states decayed, so everything starts at its
    /// creation state again (`dx12_device.cpp:2671`).
    pub fn begin_list(&mut self) {
        self.states.clear();
    }

    /// Plan a transition to `request.target`.
    pub fn transition(
        &mut self,
        request: TransitionRequest,
    ) -> Result<TransitionOutcome, TransitionError> {
        // Legality is checked even for non-DEFAULT heaps: an illegal target is a caller bug whether or
        // not the barrier can be emitted.
        request.shape.check_use(request.target)?;
        let to = request.target.state();
        // Acceleration-structure state exists only at creation: reject a transition into it from
        // any other state before it can reach the command list (debug layer ERROR 526, then
        // `Close` fails with E_INVALIDARG and the whole list is lost).
        if to.is_raytracing_acceleration() {
            let from = self
                .states
                .get(&request.resource)
                .copied()
                .unwrap_or(request.initial_state);
            if !from.is_raytracing_acceleration() {
                return Err(TransitionError::AccelerationStructureTarget { from });
            }
        }
        if !request.heap.allows_transition() {
            let from = request.initial_state;
            if from == to {
                self.stats.suppressed_same_state += 1;
                return Ok(TransitionOutcome::SuppressedSameState);
            }
            self.stats.suppressed_non_default_heap += 1;
            counter!("gpu.barrier.suppressed.non_default_heap").inc();
            note_suppressed_transition(
                request.heap,
                request.resource,
                from,
                to,
                self.stats.suppressed_non_default_heap,
            );
            return Ok(TransitionOutcome::SuppressedNonDefaultHeap {
                heap: request.heap,
                from,
                to,
            });
        }
        let from = self
            .states
            .get(&request.resource)
            .copied()
            .unwrap_or(request.initial_state);
        if from == to {
            self.stats.suppressed_same_state += 1;
            return Ok(TransitionOutcome::SuppressedSameState);
        }
        self.states.insert(request.resource, to);
        self.stats.emitted += 1;
        counter!("gpu.barrier.emitted").inc();
        diag!(
            Level::Debug,
            "[dx12-gpu] barrier res={} {} -> {}",
            request.resource,
            from.name(),
            to.name()
        );
        Ok(TransitionOutcome::Barrier(Barrier::transition(
            request.resource,
            from,
            to,
        )))
    }

    /// Queue a UAV barrier for a resource that was just written and will be read.
    ///
    /// `pushDescriptors` inserts one per UAV binding before the read (`dx12_device.cpp:5546-5555`).
    pub fn uav_barrier(&mut self, resource: ResourceId) -> Barrier {
        counter!("gpu.barrier.uav").inc();
        Barrier::uav(resource)
    }

    /// End the list: return every tracked resource that does not decay to `COMMON`.
    ///
    /// The barriers are sorted by resource id so a log/evidence comparison is deterministic.
    pub fn finish_list(&mut self) -> Vec<Barrier> {
        let mut tracked: Vec<(ResourceId, ResourceState)> = self.states.drain().collect();
        tracked.sort_unstable_by_key(|(resource, _)| *resource);
        let mut barriers = Vec::with_capacity(tracked.len());
        for (resource, state) in tracked {
            if state != ResourceState::COMMON {
                barriers.push(Barrier::transition(resource, state, ResourceState::COMMON));
                self.stats.end_of_list_restores += 1;
            }
        }
        barriers
    }
}

fn note_suppressed_transition(
    heap: HeapKind,
    resource: ResourceId,
    from: ResourceState,
    to: ResourceState,
    total: u64,
) {
    let already_logged = match heap {
        HeapKind::Upload => &SUPPRESSION_LOGGED_UPLOAD,
        HeapKind::Readback => &SUPPRESSION_LOGGED_READBACK,
        // DEFAULT heaps are never suppressed.
        HeapKind::Default => return,
    };
    if already_logged.swap(true, Ordering::Relaxed) {
        return;
    }
    // The oracle's one-time file-sink line (`dx12_device.cpp:2452-2468`), same phrase and tag so
    // existing triage notes still grep.
    evidence(format!(
        "[dx12-gpu] transitionBufferTo SKIP illegal barrier on non-DEFAULT heap (heap={} res={} \
         {} -> {}, suppressed_total={}) [S3 guard]",
        heap.name(),
        resource,
        from.name(),
        to.name(),
        total
    ));
}

// ---------------------------------------------------------------------------
// Deferred lifetime (the #921 rule)
// ---------------------------------------------------------------------------

/// The queue fence value a destroyed resource must outlive.
///
/// The oracle's `destroyObject` records `kFenceBlockedByOpenList` when any command list is open,
/// because an open list may reference the resource and its submission fence is unknown; the sentinel is
/// back-filled to the real fence once every list is submitted (`dx12_device.cpp:1928-1947`, the #921
/// fix). With no open list, `queue_fence_value + 1` covers the submit racing this call.
pub fn retire_required_fence(open_lists: u32, queue_fence_value: u64) -> u64 {
    if open_lists > 0 {
        FENCE_BLOCKED_BY_OPEN_LIST
    } else {
        queue_fence_value.saturating_add(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_READ,
        D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
    };

    fn rgba8() -> GpuFormat {
        GpuFormat::try_new(6).expect("RGBA8_UNORM ordinal")
    }

    fn rgba8_variant() -> GpuFormat {
        GpuFormat::try_new(4).expect("RGB8_UNORM ordinal")
    }

    fn depth32() -> GpuFormat {
        GpuFormat::try_new(51).expect("D32_FLOAT ordinal")
    }

    fn buffer_description(stride: u32, records: u64) -> BufferDescription {
        BufferDescription::for_records(stride, records).expect("buffer description")
    }

    #[test]
    fn format_ordinals_map_to_the_oracle_texture_and_vertex_formats() {
        assert_eq!(rgba8().texture_format().expect("format").0, 28);
        // RGB8_UNORM is widened to RGBA8 for textures, exactly like `toDxgiFormat`.
        assert_eq!(rgba8_variant().texture_format().expect("format").0, 28);
        // RGB32_FLOAT (ordinal 46) is `R32G32B32_FLOAT` for textures *and* for vertex input: the
        // oracle keeps the exact 12-byte width on both paths for this ordinal (the P25 fix).
        let rgb32f = GpuFormat::try_new(46).expect("ordinal");
        assert_eq!(rgb32f.texture_format().expect("format").0, 6);
        assert_eq!(rgb32f.vertex_format().expect("format").0, 6);
        assert_eq!(
            formats::vertex_dxgi_format(rgb32f.ordinal())
                .expect("vertex")
                .0,
            6
        );
        // S8_UINT has an ordinal but no standalone texture format.
        let s8 = GpuFormat::try_new(55).expect("ordinal");
        assert!(matches!(
            s8.texture_format(),
            Err(ResourceError::NoTextureFormat { ordinal: 55 })
        ));
        assert!(matches!(
            GpuFormat::try_new(GpuFormat::LAST_ORDINAL + 1),
            Err(ResourceError::FormatOrdinalOutOfRange { .. })
        ));
        assert!(matches!(
            GpuFormat::from_java(-1),
            Err(ResourceError::NegativeFormatOrdinal { ordinal: -1 })
        ));
        assert!(depth32().has_depth_aspect());
        assert!(!rgba8().has_depth_aspect());
    }

    #[test]
    fn texture_clear_hint_is_derived_from_flags_and_format_only() {
        let color = TextureDescription::texture_2d(rgba8(), 64, 64)
            .expect("texture")
            .with_usage(TextureUsage::RENDER_TARGET)
            .expect("usage");
        assert_eq!(color.clear_hint(), Some(ClearHint::COLOR_ZERO));
        assert_eq!(
            color.clear_hint().and_then(ClearHint::color_value),
            Some([0.0; 4])
        );
        assert_eq!(
            color.resource_flags().0,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0
        );

        let depth = TextureDescription::texture_2d(depth32(), 64, 64)
            .expect("texture")
            .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))
            .expect("usage");
        assert_eq!(depth.clear_hint(), Some(ClearHint::REVERSED_Z_FAR));
        assert_eq!(
            depth.resource_flags().0,
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0
        );

        // No attachment bit: no clear hint, no creation flags. There is no API that could add one.
        let plain = TextureDescription::texture_2d(rgba8(), 64, 64).expect("texture");
        assert_eq!(plain.clear_hint(), None);
        assert_eq!(plain.resource_flags().0, 0);

        // A UAV-only texture gets the UAV flag and still no clear hint.
        let uav = TextureDescription::texture_2d(rgba8(), 64, 64)
            .expect("texture")
            .with_usage(TextureUsage::from_raw(
                TextureUsage::TEXTURE_BINDING | TextureUsage::UAV,
            ))
            .expect("usage");
        assert_eq!(uav.clear_hint(), None);
        assert_eq!(
            uav.resource_flags().0,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0
        );
    }

    #[test]
    fn reverse_z_depth_clear_hint_is_zero_not_one() {
        // The reversed-Z convention: near maps to 1, far to 0, so the depth clear is 0.0f. A 1.0
        // clear would clear the *near* plane and every depth test would invert.
        let depth = TextureDescription::texture_2d(depth32(), 8, 8)
            .expect("texture")
            .with_usage(TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT))
            .expect("usage");
        let hint = depth.clear_hint().expect("depth hint");
        assert_eq!(hint.depth_value(), Some(0.0));
        assert_eq!(hint.stencil_value(), Some(0));
        assert_eq!(hint.color_value(), None);
        // The D3D12 value carries the texture's own format.
        let value = hint.to_d3d12(depth.dxgi_format().expect("format"));
        assert_eq!(value.Format.0, 40); // DXGI_FORMAT_D32_FLOAT
        // SAFETY: the variant is the depth one by construction.
        let depth_stencil = unsafe { value.Anonymous.DepthStencil };
        assert_eq!(depth_stencil.Depth, 0.0);
        assert_eq!(depth_stencil.Stencil, 0);
    }

    #[test]
    fn texture_description_validates_dimensions_mips_and_layers() {
        assert!(matches!(
            TextureDescription::texture_2d(rgba8(), 0, 4),
            Err(ResourceError::ZeroTextureDimension { .. })
        ));
        assert!(matches!(
            TextureDescription::texture_2d(rgba8(), 4, 0),
            Err(ResourceError::ZeroTextureDimension { .. })
        ));
        assert!(matches!(
            TextureDescription::volume_3d(rgba8(), 4, 4, 0),
            Err(ResourceError::ZeroTextureDimension { .. })
        ));
        let texture = TextureDescription::texture_2d(rgba8(), 64, 32).expect("texture");
        assert_eq!(texture.max_mip_levels(), 7);
        assert!(texture.with_mip_levels(7).is_ok());
        assert!(matches!(
            texture.with_mip_levels(8),
            Err(ResourceError::MipLevelsExceedDimensions { max: 7, .. })
        ));
        assert!(matches!(
            texture.with_mip_levels(0),
            Err(ResourceError::ZeroMipLevels)
        ));
        assert!(matches!(
            TextureDescription::texture_2d(rgba8(), 1, 1)
                .expect("texture")
                .with_mip_levels(2),
            Err(ResourceError::MipLevelsExceedDimensions { max: 1, .. })
        ));
        assert!(matches!(
            texture.with_depth_or_layers(u32::from(u16::MAX) + 1),
            Err(ResourceError::DimensionCountTooLarge {
                field: "DepthOrArraySize",
                ..
            })
        ));
        // A volume cannot be cubemap compatible.
        assert!(matches!(
            TextureDescription::volume_3d(rgba8(), 4, 4, 4)
                .expect("volume")
                .with_usage(TextureUsage::from_raw(
                    TextureUsage::VOLUME_3D | TextureUsage::CUBEMAP_COMPATIBLE
                )),
            Err(ResourceError::CubemapRequiresTexture2d)
        ));
        // A 2D texture cannot carry the VOLUME_3D bit.
        assert!(matches!(
            TextureDescription::texture_2d(rgba8(), 4, 4)
                .expect("texture")
                .with_usage(TextureUsage::from_raw(TextureUsage::VOLUME_3D)),
            Err(ResourceError::UsageDimensionMismatch { .. })
        ));
        // The java entry point derives the volume dimension from the usage bit.
        let volume = TextureDescription::from_java(6, 8, 8, 16, 1, 64).expect("volume");
        assert_eq!(volume.dimension(), TextureDimension::Volume3d);
        assert_eq!(volume.depth_or_layers(), 16);
        let flat = TextureDescription::from_java(6, 8, 8, 4, 3, 4 | 8).expect("2d array");
        assert_eq!(flat.dimension(), TextureDimension::Texture2d);
        assert_eq!(flat.depth_or_layers(), 4);
        assert_eq!(flat.mip_levels(), 3);
        // Zero dimensions/mips are clamped to 1 at the JNI boundary (oracle parity: `std::max(1u, …)`),
        // while the typed constructors reject them above.
        let clamped = TextureDescription::from_java(6, 0, 0, 0, 0, 4).expect("clamped");
        assert_eq!(clamped.width(), 1);
        assert_eq!(clamped.height(), 1);
        assert_eq!(clamped.depth_or_layers(), 1);
        assert_eq!(clamped.mip_levels(), 1);
        // A mip count the dimensions cannot hold still fails: D3D12 would reject the resource anyway.
        assert!(matches!(
            TextureDescription::from_java(6, 4, 4, 1, 5, 4),
            Err(ResourceError::MipLevelsExceedDimensions { max: 3, .. })
        ));
    }

    #[test]
    fn texture_descriptor_matches_the_creation_contract() {
        let description = TextureDescription::from_java(6, 64, 32, 4, 3, 4 | 8).expect("texture");
        let desc = description.to_d3d12().expect("desc");
        assert_eq!(desc.Dimension.0, D3D12_RESOURCE_DIMENSION_TEXTURE2D.0);
        assert_eq!(desc.Width, 64);
        assert_eq!(desc.Height, 32);
        assert_eq!(desc.DepthOrArraySize, 4);
        assert_eq!(desc.MipLevels, 3);
        assert_eq!(desc.Format.0, 28);
        assert_eq!(desc.SampleDesc.Count, 1);
        assert_eq!(desc.SampleDesc.Quality, 0);
        assert_eq!(desc.Layout.0, D3D12_TEXTURE_LAYOUT_UNKNOWN.0);
        assert_eq!(desc.Flags.0, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0);
        assert_eq!(desc.Alignment, 0);
    }

    #[test]
    fn buffer_resource_desc_keeps_height_one_and_the_256_aligned_width() {
        let description = buffer_description(44, 100);
        assert_eq!(description.size_bytes(), 4_400);
        assert_eq!(description.allocation_width(), 4_608);
        assert_eq!(description.height(), 1);
        assert_eq!(description.height(), D3D12_BUFFER_HEIGHT);
        let desc = buffer_resource_desc(description, D3D12_RESOURCE_FLAG_NONE);
        assert_eq!(desc.Dimension.0, D3D12_RESOURCE_DIMENSION_BUFFER.0);
        assert_eq!(desc.Width, 4_608);
        assert_eq!(desc.Height, 1);
        assert_eq!(desc.DepthOrArraySize, 1);
        assert_eq!(desc.MipLevels, 1);
        assert_eq!(desc.Format.0, 0);
        assert_eq!(desc.SampleDesc.Count, 1);
        assert_eq!(desc.Layout.0, D3D12_TEXTURE_LAYOUT_ROW_MAJOR.0);
        assert_eq!(desc.Flags.0, 0);
        // The declared span stays the FFX contract; only the allocation width is padded.
        assert_eq!(desc.Width, (description.size_bytes() + 255) & !255);
        assert_eq!(buffer_resource_flags(BufferUsage::UPLOAD).0, 0);
        assert_eq!(
            buffer_resource_flags(BufferUsage::from_raw(
                BufferUsage::MAP_WRITE | BufferUsage::UAV
            ))
            .0,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0
        );
    }

    #[test]
    fn buffer_usage_selects_the_oracle_heap_and_initial_state() {
        assert_eq!(
            BufferUsage::from_raw(BufferUsage::MAP_WRITE).heap_kind(),
            HeapKind::Upload
        );
        assert_eq!(
            BufferUsage::from_raw(BufferUsage::MAP_READ).heap_kind(),
            HeapKind::Readback
        );
        // MAP_WRITE wins when both are set (`pickBufferHeapType` checks MAP_WRITE first).
        assert_eq!(
            BufferUsage::from_raw(BufferUsage::MAP_READ | BufferUsage::MAP_WRITE).heap_kind(),
            HeapKind::Upload
        );
        assert_eq!(
            BufferUsage::from_raw(BufferUsage::VERTEX).heap_kind(),
            HeapKind::Default
        );
        assert_eq!(
            BufferUsage::from_raw(BufferUsage::VERTEX | BufferUsage::UAV).heap_kind(),
            HeapKind::Default
        );
        assert_eq!(
            HeapKind::Upload.initial_state(),
            ResourceState::GENERIC_READ
        );
        assert_eq!(HeapKind::Readback.initial_state(), ResourceState::COPY_DEST);
        assert_eq!(HeapKind::Default.initial_state(), ResourceState::COMMON);
        assert!(HeapKind::Default.allows_transition());
        assert!(!HeapKind::Upload.allows_transition());
        assert!(!HeapKind::Readback.allows_transition());
        // The usage bit values are the Java/oracle contract.
        assert_eq!(BufferUsage::MAP_READ, 1);
        assert_eq!(BufferUsage::MAP_WRITE, 2);
        assert_eq!(BufferUsage::UAV, 1_024);
        assert_eq!(TextureUsage::RENDER_ATTACHMENT, 8);
        assert_eq!(TextureUsage::UAV, 32);
        assert_eq!(TextureUsage::VOLUME_3D, 64);
        // Only the bits this layer interprets are reported as unknown.
        assert_eq!(
            TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | 0x8000).unknown_bits(),
            0x8000
        );
        assert_eq!(
            TextureUsage::from_raw(TextureUsage::COPY_SRC).unknown_bits(),
            0
        );
    }

    #[test]
    fn acceleration_structure_usage_is_a_default_heap_uav_with_the_as_initial_state() {
        let as_usage = BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION);
        assert!(as_usage.raytracing());
        assert!(as_usage.uav(), "an AS needs ALLOW_UNORDERED_ACCESS");
        assert_eq!(as_usage.heap_kind(), HeapKind::Default);
        assert_eq!(as_usage.raw(), 2048);
        // `buffer_resource_flags` is the creation contract the AS path relies on.
        assert!(
            crate::resource::buffer_resource_flags(as_usage).0
                & windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    .0
                != 0
        );
        // A plain DEFAULT buffer keeps COMMON; only the AS bit switches the creation state.
        assert!(
            !BufferUsage::from_raw(BufferUsage::UAV).raytracing(),
            "the Java UAV bit never creates an AS"
        );
        // The AS bit is outside the Java-forwarded flag range, so a Java usage int cannot set it.
        for java_bit in [
            BufferUsage::MAP_READ,
            BufferUsage::MAP_WRITE,
            BufferUsage::COPY,
            BufferUsage::VERTEX,
            BufferUsage::UAV,
        ] {
            assert!(!BufferUsage::from_raw(java_bit).raytracing());
        }
        assert_eq!(crate::contracts::AS_BYTE_ALIGNMENT, 256);
    }

    #[test]
    fn an_acceleration_structure_prebuild_size_is_rounded_up_only_in_the_allocation() {
        // The real driver's `ResultDataMaxSizeInBytes` is not 256-aligned (measured: 5820 B for a
        // two-triangle BLAS). The declared span stays exact; the D3D12 allocation width is rounded
        // to the AS alignment, which is what makes the GPU virtual address AS-aligned.
        let description = BufferDescription::for_buffer(1, 5_820).expect("description");
        assert_eq!(description.size_bytes(), 5_820);
        assert_eq!(description.allocation_width(), 5_888);
        assert_eq!(crate::contracts::AS_BYTE_ALIGNMENT, 256);
        assert_eq!(description.allocation_width() % 256, 0);
    }

    #[test]
    fn buffer_map_range_checks_match_the_oracle() {
        let upload = BufferUsage::from_raw(BufferUsage::MAP_WRITE);
        let size = 1_024;
        assert!(
            validate_map_range(upload, HeapKind::Upload, size, 0, 1_024, MapAccess::Write).is_ok()
        );
        assert!(matches!(
            validate_map_range(upload, HeapKind::Upload, size, 0, 1_024, MapAccess::Read),
            Err(ResourceError::MissingMapUsage {
                needed: "MAP_READ",
                ..
            })
        ));
        assert!(matches!(
            validate_map_range(
                BufferUsage::from_raw(BufferUsage::VERTEX),
                HeapKind::Default,
                size,
                0,
                16,
                MapAccess::Write
            ),
            Err(ResourceError::MissingMapUsage {
                needed: "MAP_WRITE",
                ..
            })
        ));
        // A host-visible usage on a GPU-only heap is still rejected.
        assert!(matches!(
            validate_map_range(upload, HeapKind::Default, size, 0, 16, MapAccess::Write),
            Err(ResourceError::NotHostVisible {
                heap: HeapKind::Default
            })
        ));
        assert!(matches!(
            validate_map_range(upload, HeapKind::Upload, size, 1_024, 1, MapAccess::Write),
            Err(ResourceError::MapRangeOutOfBounds {
                offset: 1_024,
                length: 1,
                size: 1_024
            })
        ));
        assert!(matches!(
            validate_map_range(
                upload,
                HeapKind::Upload,
                size,
                u64::MAX,
                2,
                MapAccess::Write
            ),
            Err(ResourceError::MapRangeOutOfBounds { .. })
        ));
        // A zero-length map of an empty tail is legal, like the oracle's `offset + 0 <= size`.
        assert!(
            validate_map_range(upload, HeapKind::Upload, size, 1_024, 0, MapAccess::Write).is_ok()
        );
        // The probe regression: usage 42 (`VERTEX | COPY | MAP_WRITE`) is MAP_WRITE-only, so a
        // `ReadWrite` map is rejected even though the heap (UPLOAD) is host visible. The oracle's
        // `mapBuffer` gate is the same two checks, and the probe must map write-only.
        let probe_usage =
            BufferUsage::from_raw(BufferUsage::VERTEX | BufferUsage::COPY | BufferUsage::MAP_WRITE);
        assert_eq!(probe_usage.raw(), 42);
        assert!(
            validate_map_range(
                probe_usage,
                HeapKind::Upload,
                size,
                0,
                size,
                MapAccess::Write
            )
            .is_ok()
        );
        assert!(matches!(
            validate_map_range(
                probe_usage,
                HeapKind::Upload,
                size,
                0,
                size,
                MapAccess::ReadWrite
            ),
            Err(ResourceError::MissingMapUsage {
                access: MapAccess::ReadWrite,
                needed: "MAP_READ",
                usage: 42
            })
        ));
    }

    #[test]
    fn upload_rows_use_a_256_byte_pitch_and_block_rows() {
        let rgba = UploadRows::new(DxgiFormat::R8G8B8A8_UNORM, 8, 8).expect("rows");
        assert_eq!(rgba.row_bytes(), 32);
        assert_eq!(rgba.pitch(), 256);
        assert_eq!(rgba.rows(), 8);
        assert_eq!(rgba.byte_size(), 2_048);

        let bc7 = UploadRows::new(DxgiFormat::BC7_UNORM, 64, 64).expect("rows");
        assert_eq!(bc7.row_bytes(), 256);
        assert_eq!(bc7.pitch(), 256);
        assert_eq!(bc7.rows(), 16, "BC rows are 4x4 block rows");
        assert_eq!(bc7.byte_size(), 4_096);

        let r8 = UploadRows::new(DxgiFormat::R8_UNORM, 7, 9).expect("rows");
        assert_eq!(r8.row_bytes(), 7);
        assert_eq!(r8.pitch(), 256);
        assert_eq!(r8.rows(), 9);
        assert_eq!(r8.byte_size(), 2_304);

        // Row placement, padding and bounds.
        let mut staging = vec![0xEEu8; rgba.byte_size() as usize];
        rgba.write_row(&mut staging, 0, &[1u8; 32]).expect("row 0");
        rgba.write_row(&mut staging, 7, &[7u8; 32]).expect("row 7");
        assert_eq!(&staging[0..32], &[1u8; 32]);
        // Row 7 lives at 7 * 256 = 1792; the rows in between stay untouched.
        assert_eq!(&staging[1_792..1_824], &[7u8; 32]);
        assert_eq!(&staging[32..256], &[0xEEu8; 224], "row padding untouched");
        assert_eq!(&staging[256..288], &[0xEEu8; 32], "row 1 untouched");
        assert_eq!(rgba.row_offset(2).expect("offset"), 512);
        assert!(matches!(
            rgba.row_offset(8),
            Err(ResourceError::RowOutOfRange { row: 8, rows: 8 })
        ));
        assert!(matches!(
            rgba.write_row(&mut staging, 0, &[0u8; 33]),
            Err(ResourceError::RowDataTooLong {
                provided: 33,
                row_bytes: 32
            })
        ));
        assert!(matches!(
            rgba.write_row(&mut staging[0..16], 0, &[0u8; 32]),
            Err(ResourceError::UploadLayoutTooLarge { .. })
        ));
        // Zero-sized layouts and formats outside the ported table are rejected.
        assert!(matches!(
            UploadRows::new(DxgiFormat::R8G8B8A8_UNORM, 0, 4),
            Err(ResourceError::ZeroTextureDimension { .. })
        ));
        // D32_FLOAT is a format the footprint table rejects on purpose (FOOTPRINT.md §2).
        assert!(matches!(
            DxgiFormat::try_from_dxgi(40),
            Err(footprint::FootprintError::UnsupportedFormat { dxgi: 40 })
        ));
    }

    #[test]
    fn sampler_description_matches_the_oracle_mapping() {
        let anisotropic = SamplerDescription::from_java(0, 1, 1, 1, 8, 0.0);
        assert_eq!(anisotropic.filter().0, D3D12_FILTER_ANISOTROPIC.0);
        assert_eq!(anisotropic.effective_max_anisotropy(), 8);
        assert_eq!(anisotropic.effective_max_lod(), DEFAULT_SAMPLER_MAX_LOD);
        assert_eq!(anisotropic.address_u(), AddressMode::Repeat);
        assert_eq!(anisotropic.address_v(), AddressMode::ClampToEdge);

        let linear = SamplerDescription::from_java(7, 7, 0, 1, 1, 4.0);
        assert_eq!(linear.filter().0, D3D12_FILTER_MIN_MAG_MIP_LINEAR.0);
        assert_eq!(linear.effective_max_lod(), 4.0);
        assert_eq!(linear.address_u(), AddressMode::ClampToEdge);
        let point = SamplerDescription::from_java(0, 0, 0, 0, 0, -1.0);
        assert_eq!(point.filter().0, D3D12_FILTER_MIN_MAG_MIP_POINT.0);
        assert_eq!(point.effective_max_anisotropy(), 1);
        assert_eq!(point.effective_max_lod(), DEFAULT_SAMPLER_MAX_LOD);

        let desc = SamplerDescription::from_java(1, 0, 1, 1, 32, 8.0).to_d3d12();
        assert_eq!(desc.Filter.0, D3D12_FILTER_ANISOTROPIC.0);
        assert_eq!(desc.AddressU.0, D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0);
        assert_eq!(desc.AddressV.0, D3D12_TEXTURE_ADDRESS_MODE_WRAP.0);
        assert_eq!(desc.AddressW.0, D3D12_TEXTURE_ADDRESS_MODE_CLAMP.0);
        assert_eq!(desc.MaxAnisotropy, MAX_SAMPLER_ANISOTROPY);
        assert_eq!(desc.ComparisonFunc.0, D3D12_COMPARISON_FUNC_NEVER.0);
        assert_eq!(desc.MinLOD, 0.0);
        assert_eq!(desc.MaxLOD, 8.0);
        assert_eq!(desc.BorderColor, [0.0; 4]);
        assert_eq!(desc.MipLODBias, 0.0);
    }

    /// Build a texture description for the pure view-description tests (no device involved).
    fn describe(
        format: GpuFormat,
        width: u32,
        height: u32,
        layers: u32,
        mips: u32,
        usage: TextureUsage,
    ) -> TextureDescription {
        TextureDescription::texture_2d(format, width, height)
            .expect("texture")
            .with_depth_or_layers(layers)
            .expect("layers")
            .with_mip_levels(mips)
            .expect("mips")
            .with_usage(usage)
            .expect("usage")
    }

    #[test]
    fn srv_view_desc_remaps_depth_formats_and_picks_the_dimension() {
        // Depth-family SRV formats.
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_D32_FLOAT).0,
            DXGI_FORMAT_R32_FLOAT.0
        );
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_D16_UNORM).0,
            DXGI_FORMAT_R16_UNORM.0
        );
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_D32_FLOAT_S8X24_UINT).0,
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS.0
        );
        assert_eq!(
            depth_srv_format(DXGI_FORMAT_D24_UNORM_S8_UINT).0,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS.0
        );
        assert_eq!(
            depth_srv_format(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM).0,
            28
        );

        // Cubemap-compatible -> TextureCube, and the mip range lands on the view.
        let cube = describe(
            rgba8(),
            64,
            64,
            6,
            4,
            TextureUsage::from_raw(
                TextureUsage::TEXTURE_BINDING | TextureUsage::CUBEMAP_COMPATIBLE,
            ),
        );
        let view = SrvViewDescription::for_texture(&cube, 1, 2).expect("srv");
        assert_eq!(view.dimension().0, D3D12_SRV_DIMENSION_TEXTURECUBE.0);
        assert_eq!(view.most_detailed_mip(), 1);
        assert_eq!(view.mip_levels(), 2);
        let desc = view.to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_SRV_DIMENSION_TEXTURECUBE.0);
        assert_eq!(
            desc.Shader4ComponentMapping,
            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING
        );
        // SAFETY: the variant matches the dimension set above.
        let cube_view = unsafe { desc.Anonymous.TextureCube };
        assert_eq!(cube_view.MostDetailedMip, 1);
        assert_eq!(cube_view.MipLevels, 2);

        // 3D volume -> Texture3D.
        let volume = TextureDescription::volume_3d(rgba8(), 16, 16, 8).expect("volume");
        let view = SrvViewDescription::for_texture(&volume, 0, 1).expect("srv");
        assert_eq!(view.dimension().0, D3D12_SRV_DIMENSION_TEXTURE3D.0);

        // A plain 2D texture stays Texture2D even with layers (oracle parity, see RESOURCES.md).
        let array = describe(
            rgba8(),
            32,
            32,
            4,
            1,
            TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING),
        );
        let view = SrvViewDescription::for_texture(&array, 0, 1).expect("srv");
        assert_eq!(view.dimension().0, D3D12_SRV_DIMENSION_TEXTURE2D.0);
    }

    #[test]
    fn srv_view_desc_validates_the_mip_range() {
        let texture = describe(rgba8(), 32, 32, 1, 3, TextureUsage::NONE);
        assert!(matches!(
            SrvViewDescription::for_texture(&texture, 0, 0),
            Err(ResourceError::ZeroViewMipLevels)
        ));
        assert!(matches!(
            SrvViewDescription::for_texture(&texture, 2, 2),
            Err(ResourceError::ViewMipRangeOutOfBounds {
                base_mip: 2,
                mip_levels: 2,
                texture_mip_levels: 3
            })
        ));
        assert!(matches!(
            SrvViewDescription::for_texture(&texture, 3, 1),
            Err(ResourceError::ViewMipRangeOutOfBounds { base_mip: 3, .. })
        ));
        assert!(matches!(
            SrvViewDescription::for_texture(&texture, u32::MAX, 2),
            Err(ResourceError::ViewMipRangeOutOfBounds { .. })
        ));
        assert!(SrvViewDescription::for_texture(&texture, 2, 1).is_ok());
    }

    #[test]
    fn rtv_and_dsv_view_descs_use_mip_slices_and_array_sizes() {
        let color = describe(rgba8(), 64, 64, 4, 2, TextureUsage::RENDER_TARGET);
        let view = RtvViewDescription::for_texture(&color, 1).expect("rtv");
        assert_eq!(view.mip_slice(), 1);
        assert_eq!(view.array_size(), 4);
        let desc = view.to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_RTV_DIMENSION_TEXTURE2DARRAY.0);
        assert_eq!(desc.Format.0, 28);
        // SAFETY: the variant matches the dimension set above.
        let array = unsafe { desc.Anonymous.Texture2DArray };
        assert_eq!(array.MipSlice, 1);
        assert_eq!(array.ArraySize, 4);
        assert_eq!(array.FirstArraySlice, 0);

        // A single-layer texture uses the plain 2D view.
        let single = describe(rgba8(), 64, 64, 1, 2, TextureUsage::RENDER_TARGET);
        let desc = RtvViewDescription::for_texture(&single, 1)
            .expect("rtv")
            .to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_RTV_DIMENSION_TEXTURE2D.0);
        // SAFETY: the variant matches the dimension set above.
        assert_eq!(unsafe { desc.Anonymous.Texture2D }.MipSlice, 1);

        // DSV on a depth texture; colour/depth cross-use is rejected.
        let depth = describe(
            depth32(),
            64,
            64,
            2,
            1,
            TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT),
        );
        let desc = DsvViewDescription::for_texture(&depth, 0)
            .expect("dsv")
            .to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_DSV_DIMENSION_TEXTURE2DARRAY.0);
        assert_eq!(desc.Format.0, 40);
        assert_eq!(desc.Flags.0, D3D12_DSV_FLAG_NONE.0);
        assert!(matches!(
            DsvViewDescription::for_texture(&color, 0),
            Err(ResourceError::DsvOnColorTexture { .. })
        ));
        assert!(matches!(
            RtvViewDescription::for_texture(&depth, 0),
            Err(ResourceError::RtvOnDepthTexture { .. })
        ));
        assert!(matches!(
            RtvViewDescription::for_texture(&color, 2),
            Err(ResourceError::ViewMipOutOfBounds { mip: 2, .. })
        ));
        // A 3D volume has no RTV in this renderer.
        let volume = TextureDescription::volume_3d(rgba8(), 8, 8, 8).expect("volume");
        assert!(matches!(
            RtvViewDescription::for_texture(&volume, 0),
            Err(ResourceError::RtvOnVolumeTexture)
        ));
    }

    #[test]
    fn uav_view_desc_requires_the_uav_bit_and_rejects_depth_formats() {
        let uav = describe(
            rgba8(),
            32,
            32,
            1,
            1,
            TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV),
        );
        let desc = UavViewDescription::for_texture(&uav, 0)
            .expect("uav")
            .to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_UAV_DIMENSION_TEXTURE2D.0);
        assert_eq!(desc.Format.0, 28);

        let plain = describe(
            rgba8(),
            32,
            32,
            1,
            1,
            TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING),
        );
        assert!(matches!(
            UavViewDescription::for_texture(&plain, 0),
            Err(ResourceError::UavUsageMissing { .. })
        ));

        let depth = describe(
            depth32(),
            32,
            32,
            1,
            1,
            TextureUsage::from_raw(TextureUsage::RENDER_ATTACHMENT | TextureUsage::UAV),
        );
        assert!(matches!(
            UavViewDescription::for_texture(&depth, 0),
            Err(ResourceError::UavOnDepthTexture { .. })
        ));

        // The volume UAV covers the whole depth.
        let volume = TextureDescription::volume_3d(rgba8(), 8, 8, 8)
            .expect("volume")
            .with_usage(TextureUsage::from_raw(
                TextureUsage::UAV | TextureUsage::VOLUME_3D,
            ))
            .expect("usage");
        let desc = UavViewDescription::for_texture(&volume, 0)
            .expect("uav")
            .to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_UAV_DIMENSION_TEXTURE3D.0);
        // SAFETY: the variant matches the dimension set above.
        assert_eq!(unsafe { desc.Anonymous.Texture3D }.WSize, 8);
    }

    #[test]
    fn buffer_view_descs_use_typed_strides() {
        // Texel buffer: element size comes from the shared footprint table (R32_FLOAT = 4 B).
        let view =
            SrvViewDescription::for_texel_buffer(GpuFormat::try_new(44).expect("ordinal"), 8, 32)
                .expect("srv");
        assert_eq!(view.first_element(), 2);
        assert_eq!(view.num_elements(), 8);
        assert_eq!(view.structure_stride(), 0);
        assert_eq!(view.dimension().0, D3D12_SRV_DIMENSION_BUFFER.0);
        let desc = view.to_d3d12();
        // SAFETY: the variant matches the dimension set above.
        let buffer = unsafe { desc.Anonymous.Buffer };
        assert_eq!(buffer.FirstElement, 2);
        assert_eq!(buffer.NumElements, 8);
        assert_eq!(buffer.StructureByteStride, 0);

        // Structured buffer: the stride is the contract type, not a raw int.
        let stride = StrideBytes::new(44).expect("stride");
        let view = SrvViewDescription::for_structured_buffer(stride, 88, 44 * 4).expect("srv");
        assert_eq!(view.first_element(), 2);
        assert_eq!(view.num_elements(), 4);
        assert_eq!(view.structure_stride(), 44);

        let uav = UavViewDescription::for_structured_buffer(stride, 0, 44 * 3).expect("uav");
        assert_eq!(uav.num_elements(), 3);
        assert_eq!(uav.structure_stride(), 44);
        let desc = uav.to_d3d12();
        assert_eq!(desc.ViewDimension.0, D3D12_UAV_DIMENSION_BUFFER.0);
        // SAFETY: the variant matches the dimension set above.
        let buffer = unsafe { desc.Anonymous.Buffer };
        assert_eq!(buffer.NumElements, 3);
        assert_eq!(buffer.StructureByteStride, 44);
        assert_eq!(buffer.CounterOffsetInBytes, 0);

        // A depth format has no footprint-table entry, so a texel buffer over it is rejected instead
        // of silently using the oracle's `default: 4`.
        assert!(matches!(
            SrvViewDescription::for_texel_buffer(depth32(), 0, 16),
            Err(ResourceError::Footprint(
                footprint::FootprintError::UnsupportedFormat { dxgi: 40 }
            ))
        ));
    }

    #[test]
    fn resource_state_bits_match_the_d3d12_constants() {
        assert_eq!(
            ResourceState::COMMON.bits(),
            D3D12_RESOURCE_STATE_COMMON.0 as u32
        );
        assert_eq!(
            ResourceState::VERTEX_AND_CONSTANT_BUFFER.bits(),
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER.0 as u32
        );
        assert_eq!(
            ResourceState::INDEX_BUFFER.bits(),
            D3D12_RESOURCE_STATE_INDEX_BUFFER.0 as u32
        );
        assert_eq!(
            ResourceState::RENDER_TARGET.bits(),
            D3D12_RESOURCE_STATE_RENDER_TARGET.0 as u32
        );
        assert_eq!(
            ResourceState::UNORDERED_ACCESS.bits(),
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 as u32
        );
        assert_eq!(
            ResourceState::DEPTH_WRITE.bits(),
            D3D12_RESOURCE_STATE_DEPTH_WRITE.0 as u32
        );
        assert_eq!(
            ResourceState::DEPTH_READ.bits(),
            D3D12_RESOURCE_STATE_DEPTH_READ.0 as u32
        );
        assert_eq!(
            ResourceState::NON_PIXEL_SHADER_RESOURCE.bits(),
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 as u32
        );
        assert_eq!(
            ResourceState::PIXEL_SHADER_RESOURCE.bits(),
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 as u32
        );
        assert_eq!(
            ResourceState::COPY_DEST.bits(),
            D3D12_RESOURCE_STATE_COPY_DEST.0 as u32
        );
        assert_eq!(
            ResourceState::COPY_SOURCE.bits(),
            D3D12_RESOURCE_STATE_COPY_SOURCE.0 as u32
        );
        assert_eq!(
            ResourceState::INDIRECT_ARGUMENT.bits(),
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0 as u32
        );
        assert_eq!(
            ResourceState::GENERIC_READ.bits(),
            D3D12_RESOURCE_STATE_GENERIC_READ.0 as u32
        );
        assert_eq!(
            ResourceState::SHADER_RESOURCE.bits(),
            ResourceState::NON_PIXEL_SHADER_RESOURCE.bits()
                | ResourceState::PIXEL_SHADER_RESOURCE.bits()
        );
        // PRESENT is numerically 0 in the flip model, which is exactly why it is not a distinct value.
        assert_eq!(
            D3D12_RESOURCE_STATE_PRESENT.0,
            D3D12_RESOURCE_STATE_COMMON.0
        );
        assert_eq!(ResourceUse::Present.state(), ResourceState::COMMON);
        assert_eq!(ResourceState::SHADER_RESOURCE.name(), "SHADER_READ");
        assert_eq!(ResourceState::VERTEX_AND_CONSTANT_BUFFER.name(), "VB_CB");
        assert!(!ResourceState::RENDER_TARGET.decays_to_common());
        assert!(!ResourceState::DEPTH_WRITE.decays_to_common());
        assert!(ResourceState::UNORDERED_ACCESS.decays_to_common());
        // AS state is sticky across command lists (a TLAS built this frame is traversed later).
        assert!(!ResourceState::RAYTRACING_ACCELERATION_STRUCTURE.decays_to_common());
        assert!(ResourceState::RAYTRACING_ACCELERATION_STRUCTURE.is_raytracing_acceleration());
        assert_eq!(
            ResourceState::RAYTRACING_ACCELERATION_STRUCTURE.bits(),
            0x0040_0000
        );
        assert_eq!(
            ResourceState::RAYTRACING_ACCELERATION_STRUCTURE.name(),
            "AS"
        );
    }

    #[test]
    fn transition_legality_matrix() {
        use ResourceUse::*;
        let buffer = ResourceShape::Buffer;
        assert!(buffer.check_use(Common).is_ok());
        assert!(buffer.check_use(ShaderRead).is_ok());
        assert!(buffer.check_use(UnorderedAccess).is_ok());
        assert!(buffer.check_use(VertexOrConstant).is_ok());
        assert!(buffer.check_use(Index).is_ok());
        assert!(buffer.check_use(IndirectArgument).is_ok());
        assert!(buffer.check_use(CopySource).is_ok());
        assert!(buffer.check_use(CopyDest).is_ok());
        assert!(matches!(
            buffer.check_use(RenderTarget),
            Err(TransitionError::BufferUse { .. })
        ));
        assert!(matches!(
            buffer.check_use(DepthWrite),
            Err(TransitionError::BufferUse { .. })
        ));
        assert!(matches!(
            buffer.check_use(DepthRead),
            Err(TransitionError::BufferUse { .. })
        ));
        assert!(matches!(
            buffer.check_use(Present),
            Err(TransitionError::BufferUse { .. })
        ));
        // A buffer may be *in* AS state (its creation state); the tracker rejects transitions into
        // it, which is a different question from the shape matrix.
        assert!(buffer.check_use(AccelerationStructure).is_ok());

        let color = ResourceShape::ColorTexture;
        assert!(color.check_use(RenderTarget).is_ok());
        assert!(color.check_use(ShaderRead).is_ok());
        assert!(color.check_use(Present).is_ok());
        assert!(matches!(
            color.check_use(DepthWrite),
            Err(TransitionError::ColorTextureUse { .. })
        ));
        assert!(matches!(
            color.check_use(DepthRead),
            Err(TransitionError::ColorTextureUse { .. })
        ));
        assert!(matches!(
            color.check_use(Index),
            Err(TransitionError::ColorTextureUse { .. })
        ));
        assert!(matches!(
            color.check_use(AccelerationStructure),
            Err(TransitionError::ColorTextureUse { .. })
        ));

        let depth = ResourceShape::DepthTexture;
        assert!(depth.check_use(DepthWrite).is_ok());
        assert!(depth.check_use(DepthRead).is_ok());
        assert!(depth.check_use(ShaderRead).is_ok());
        assert!(depth.check_use(UnorderedAccess).is_ok());
        assert!(matches!(
            depth.check_use(RenderTarget),
            Err(TransitionError::DepthTextureUse { .. })
        ));
        assert!(matches!(
            depth.check_use(Present),
            Err(TransitionError::DepthTextureUse { .. })
        ));
        assert!(matches!(
            depth.check_use(AccelerationStructure),
            Err(TransitionError::DepthTextureUse { .. })
        ));
        // Every error renders a message naming the state.
        let error = depth.check_use(RenderTarget).expect_err("rejected");
        assert!(error.to_string().contains("RENDER_TARGET"));
    }

    #[test]
    fn transition_tracks_per_resource_state_and_suppresses_same_state() {
        let resource = ResourceId::for_test(7);
        let mut tracker = ResourceStateTracker::new();
        let request = TransitionRequest {
            resource,
            shape: ResourceShape::ColorTexture,
            heap: HeapKind::Default,
            initial_state: ResourceState::COMMON,
            target: ResourceUse::RenderTarget,
        };
        let first = tracker.transition(request).expect("transition");
        let TransitionOutcome::Barrier(barrier) = first else {
            panic!("expected a barrier, got {first:?}");
        };
        assert_eq!(barrier.before(), ResourceState::COMMON);
        assert_eq!(barrier.after(), ResourceState::RENDER_TARGET);
        assert_eq!(barrier.resource(), resource);
        assert_eq!(barrier.subresource(), Barrier::ALL_SUBRESOURCES);
        assert_eq!(
            tracker.state_of(resource),
            Some(ResourceState::RENDER_TARGET)
        );
        assert_eq!(tracker.len(), 1);

        // The same target again is a no-op: D3D12 rejects StateBefore == StateAfter.
        let second = tracker.transition(request).expect("transition");
        assert_eq!(second, TransitionOutcome::SuppressedSameState);
        assert_eq!(tracker.stats().suppressed_same_state, 1);
        assert_eq!(tracker.stats().emitted, 1);

        // A different resource with the same shape starts from its own initial state.
        let other = ResourceId::for_test(8);
        let outcome = tracker
            .transition(TransitionRequest {
                resource: other,
                ..request
            })
            .expect("transition");
        assert!(matches!(outcome, TransitionOutcome::Barrier(_)));
        assert_eq!(tracker.stats().emitted, 2);

        // Legality is enforced before any state is recorded.
        let illegal = tracker
            .transition(TransitionRequest {
                resource,
                shape: ResourceShape::Buffer,
                target: ResourceUse::RenderTarget,
                ..request
            })
            .expect_err("buffers cannot be render targets");
        assert!(matches!(illegal, TransitionError::BufferUse { .. }));
        assert_eq!(tracker.stats().emitted, 2);
    }

    #[test]
    fn non_default_heap_transitions_are_suppressed_and_counted() {
        let mut tracker = ResourceStateTracker::new();
        let request = TransitionRequest {
            resource: ResourceId::for_test(1),
            shape: ResourceShape::Buffer,
            heap: HeapKind::Upload,
            initial_state: HeapKind::Upload.initial_state(),
            target: ResourceUse::VertexOrConstant,
        };
        let outcome = tracker.transition(request).expect("transition");
        assert_eq!(
            outcome,
            TransitionOutcome::SuppressedNonDefaultHeap {
                heap: HeapKind::Upload,
                from: ResourceState::GENERIC_READ,
                to: ResourceState::VERTEX_AND_CONSTANT_BUFFER
            }
        );
        assert_eq!(tracker.stats().suppressed_non_default_heap, 1);
        assert_eq!(tracker.stats().emitted, 0);
        assert_eq!(tracker.len(), 0, "non-DEFAULT resources are never tracked");

        // A target that equals the creation state is a same-state suppression instead: a READBACK
        // buffer is created in COPY_DEST, so asking for COPY_DEST emits nothing and counts nothing.
        let same = tracker
            .transition(TransitionRequest {
                target: ResourceUse::CopyDest,
                heap: HeapKind::Readback,
                initial_state: HeapKind::Readback.initial_state(),
                ..request
            })
            .expect("transition");
        assert_eq!(same, TransitionOutcome::SuppressedSameState);
        assert_eq!(tracker.stats().suppressed_same_state, 1);
        assert_eq!(tracker.stats().suppressed_non_default_heap, 1);

        // READBACK to COPY_SOURCE is the other suppressed pair (the S3 guard's second case).
        let readback = tracker
            .transition(TransitionRequest {
                heap: HeapKind::Readback,
                initial_state: HeapKind::Readback.initial_state(),
                target: ResourceUse::CopySource,
                ..request
            })
            .expect("transition");
        assert!(matches!(
            readback,
            TransitionOutcome::SuppressedNonDefaultHeap {
                heap: HeapKind::Readback,
                ..
            }
        ));
        assert_eq!(tracker.stats().suppressed_non_default_heap, 2);
    }

    #[test]
    fn finish_list_restores_every_tracked_resource_to_common() {
        let mut tracker = ResourceStateTracker::new();
        let render_target = ResourceId::for_test(11);
        tracker
            .transition(TransitionRequest {
                resource: render_target,
                shape: ResourceShape::ColorTexture,
                heap: HeapKind::Default,
                initial_state: ResourceState::COMMON,
                target: ResourceUse::RenderTarget,
            })
            .expect("transition");
        let sampled = ResourceId::for_test(12);
        tracker
            .transition(TransitionRequest {
                resource: sampled,
                shape: ResourceShape::ColorTexture,
                heap: HeapKind::Default,
                initial_state: ResourceState::COMMON,
                target: ResourceUse::ShaderRead,
            })
            .expect("transition");
        let barriers = tracker.finish_list();
        assert_eq!(barriers.len(), 2);
        // Sorted by resource id for deterministic evidence.
        assert_eq!(barriers[0].resource(), render_target);
        assert_eq!(barriers[0].before(), ResourceState::RENDER_TARGET);
        assert_eq!(barriers[1].resource(), sampled);
        assert_eq!(barriers[1].before(), ResourceState::SHADER_RESOURCE);
        for barrier in &barriers {
            assert_eq!(barrier.after(), ResourceState::COMMON);
        }
        assert_eq!(tracker.stats().end_of_list_restores, 2);
        assert!(tracker.is_empty());
        // A second finish has nothing left to restore.
        assert!(tracker.finish_list().is_empty());
        // A new list starts from the creation state again.
        tracker.begin_list();
        assert!(tracker.is_empty());
    }

    #[test]
    fn barrier_queue_drains_fifo_and_supports_immediate_flush() {
        let mut tracker = ResourceStateTracker::new();
        let mut queue = BarrierQueue::new();
        assert!(queue.is_empty());
        assert_eq!(queue.take(), None);

        let resource = ResourceId::for_test(21);
        let outcome = tracker
            .transition(TransitionRequest {
                resource,
                shape: ResourceShape::ColorTexture,
                heap: HeapKind::Default,
                initial_state: ResourceState::COMMON,
                target: ResourceUse::RenderTarget,
            })
            .expect("transition");
        let TransitionOutcome::Barrier(barrier) = outcome else {
            panic!("expected a barrier");
        };
        // Immediate flush: the oracle calls ResourceBarrier(1, &b) at the transition site.
        queue.push(barrier);
        assert_eq!(queue.len(), 1);
        let taken = queue.take().expect("immediate barrier");
        assert_eq!(taken, barrier);
        assert!(queue.is_empty());

        let second = tracker
            .transition(TransitionRequest {
                resource,
                shape: ResourceShape::ColorTexture,
                heap: HeapKind::Default,
                initial_state: ResourceState::COMMON,
                target: ResourceUse::ShaderRead,
            })
            .expect("transition");
        let TransitionOutcome::Barrier(second) = second else {
            panic!("expected a barrier");
        };
        let uav = tracker.uav_barrier(resource);
        assert!(uav.is_uav());
        queue.extend([second, uav]);
        let drained = queue.drain();
        assert_eq!(drained, vec![second, uav]);
        assert!(queue.is_empty());
    }

    #[test]
    fn retire_required_fence_matches_the_921_rule() {
        // An open command list may reference the object: block until every list is submitted.
        assert_eq!(retire_required_fence(1, 53), FENCE_BLOCKED_BY_OPEN_LIST);
        assert_eq!(retire_required_fence(3, 0), FENCE_BLOCKED_BY_OPEN_LIST);
        // No open list: the next submit's fence value covers it.
        assert_eq!(retire_required_fence(0, 0), 1);
        assert_eq!(retire_required_fence(0, 53), 54);
        // Saturation instead of a wrap.
        assert_eq!(retire_required_fence(0, u64::MAX), u64::MAX);
        assert_eq!(FENCE_BLOCKED_BY_OPEN_LIST, u64::MAX);
    }

    /// The W4 AS contract on a real device: a DEFAULT-heap buffer created *in* the AS state (not
    /// transitioned into it) and a TLAS SRV written into a shader-visible heap. The full
    /// build/traverse path is proven by `redstone-rt`'s leased scene/mask probes; this probe
    /// isolates the two W2 additions so a regression is attributable.
    #[test]
    #[ignore = "requires a D3D12 GPU and the factory GPU lease; never run under plain cargo test"]
    fn acceleration_structure_buffer_and_srv_probe_require_a_lease() {
        use crate::cmd::ValidationTail;
        use crate::descriptor::DescriptorWriter;
        use crate::device::device_smoke_test;
        use crate::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};

        let device = device_smoke_test().expect("device probe");
        let mut validation = ValidationTail::open();
        // A realistic prebuild size is *not* 256-aligned (the driver returns 5820 B for a
        // two-triangle BLAS); the allocation is what gets rounded.
        let description = BufferDescription::for_buffer(1, 5_820).expect("description");
        let buffer = Buffer::create(
            &device,
            BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION),
            description,
        )
        .expect("AS buffer");
        assert!(buffer.usage().raytracing());
        assert_eq!(
            buffer.initial_state(),
            ResourceState::RAYTRACING_ACCELERATION_STRUCTURE
        );
        assert_eq!(buffer.size(), 5_820);
        assert_eq!(buffer.description().allocation_width(), 5_888);

        let heap = DescriptorHeap::create(&device, DescriptorHeapType::CbvSrvUav, 1, true)
            .expect("descriptor heap");
        let writer = DescriptorWriter::new(&device, &heap);
        writer
            .write_acceleration_structure_srv(HeapSlot::new(0), buffer.gpu_virtual_address())
            .expect("TLAS SRV");
        assert!(matches!(
            writer.write_acceleration_structure_srv(HeapSlot::new(0), 0),
            Err(crate::descriptor::DescriptorError::NullAccelerationStructure)
        ));

        let _ = device.drain_info_queue();
        if let Some(tail) = validation.as_mut() {
            tail.drain();
            assert!(
                tail.counts().is_clean(),
                "AS probe validation: {}",
                tail.counts().summary()
            );
        }
        assert_eq!(device.removed_reason(), 0);
    }
}
